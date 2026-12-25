//! Captures a window or a whole screen, with what Windows offers for that (Windows Graphics
//! Capture): each picture is a texture on the GPU, and comes when something changed.

pub use crate::kinds::capture::Target;
use crate::{gpu::Gpu, start_com};
use anyhow::{Context as _, Result, bail};
use std::{
    mem::size_of,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use windows::{
    Foundation::{Metadata::ApiInformation, TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{HANDLE, HWND},
        Graphics::{
            Direct3D11::ID3D11Texture2D,
            Dxgi::IDXGIDevice,
            Gdi::{
                DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR,
                MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
            },
        },
        System::{
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{CreateEventW, SetEvent, WaitForSingleObject},
            WinRT::{
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
            },
        },
        UI::WindowsAndMessaging::{
            IsWindow, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT,
        },
    },
    core::{HSTRING, Interface, Owned, PCWSTR, factory, h},
};

impl Target {
    /// Whether a viewer can be let control it.
    pub const fn can_be_controlled(self) -> bool {
        true
    }

    /// The screen it's on.
    fn monitor(self) -> HMONITOR {
        match self {
            Self::Window(window) => unsafe {
                MonitorFromWindow(HWND(window as _), MONITOR_DEFAULTTONEAREST)
            },
            Self::Screen(screen) => HMONITOR(screen as _),
        }
    }

    /// Whether it's still there.
    pub fn exists(self) -> bool {
        match self {
            Self::Window(window) => unsafe { IsWindow(Some(HWND(window as _))) }.as_bool(),
            Self::Screen(_) => self.device().is_some(),
        }
    }

    /// What Windows calls the screen it's on.
    fn device(self) -> Option<[u16; 32]> {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        let to = (&raw mut info).cast::<MONITORINFO>();
        let found = unsafe { GetMonitorInfoW(self.monitor(), to) };
        found.as_bool().then_some(info.szDevice)
    }

    /// Windows doesn't have to be told that it isn't shared anymore.
    pub const fn end(self) {}

    /// How many pictures per second that shows, if it's known.
    pub fn refresh_rate(self) -> Option<u32> {
        let device = self.device()?;
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let name = PCWSTR(device.as_ptr());
        let found = unsafe { EnumDisplaySettingsW(name, ENUM_CURRENT_SETTINGS, &mut mode) };
        // (0 and 1 stand for whatever the screen does.)
        (found.as_bool() && mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
    }

    /// The GPU that draws it: `open`, if that's the one.
    pub fn gpu(self, open: Option<Gpu>) -> Result<Gpu> {
        Gpu::of_monitor(self.monitor(), open)
    }

    fn item(self) -> Result<GraphicsCaptureItem> {
        let items = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item = match self {
            Self::Window(window) => {
                let window = HWND(window as _);
                if !unsafe { IsWindow(Some(window)) }.as_bool() {
                    bail!("the window is gone");
                }
                unsafe { items.CreateForWindow(window) }
            }
            Self::Screen(_) => unsafe { items.CreateForMonitor(self.monitor()) },
        };
        item.context("it can't be captured")
    }
}

/// Wakes the thread that waits for pictures.
#[derive(Clone)]
pub struct Waker(Arc<Event>);

struct Event(Owned<HANDLE>);

// SAFETY: events may be used from any thread.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Waker {
    pub fn new() -> Result<Self> {
        let event = unsafe { Owned::new(CreateEventW(None, false, false, None)?) };
        Ok(Self(Arc::new(Event(event))))
    }

    pub fn wake(&self) {
        let _ = unsafe { SetEvent(*self.0.0) };
    }

    /// Waits until it's woken, or has been since the last time.
    pub fn wait(&self, at_most: Duration) {
        // (Rounded up, or it would be woken just too early.)
        let millis = at_most.as_micros().div_ceil(1000);
        let millis = u32::try_from(millis).unwrap_or(u32::MAX - 1);
        unsafe { WaitForSingleObject(*self.0.0, millis) };
    }

    /// The same, or until Windows has something for the calling thread.
    pub(crate) fn wait_or_message(&self, at_most: Duration) {
        let millis = at_most.as_micros().div_ceil(1000) as u32;
        let handles = [*self.0.0];
        unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles), millis, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
    }
}

/// A captured picture.
pub struct Frame {
    /// `B8G8R8A8`, at least as large as the picture. For as long as this is there, nothing
    /// else is drawn to it.
    pub texture: ID3D11Texture2D,
    pub size: (u32, u32),
    /// How long ago it was on the screen.
    pub age: Duration,
    /// (There's none in tests.)
    frame: Option<windows::Graphics::Capture::Direct3D11CaptureFrame>,
}

// SAFETY: any thread may use textures, and close what a free-threaded pool gave.
unsafe impl Send for Frame {}
unsafe impl Sync for Frame {}

#[cfg(test)]
impl Frame {
    /// One that was drawn to this texture.
    pub const fn of(texture: ID3D11Texture2D, size: (u32, u32)) -> Self {
        Self {
            texture,
            size,
            age: Duration::ZERO,
            frame: None,
        }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        if let Some(frame) = &self.frame {
            let _ = frame.Close();
        }
    }
}

/// A capture that's going on.
pub struct Capture {
    target: Target,
    /// Tells when it closes, while it's there.
    _item: GraphicsCaptureItem,
    device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    ended: Arc<AtomicBool>,
    /// Whether the pointer is in the pictures.
    pointer: bool,
}

// SAFETY: these may be used from any thread.
unsafe impl Send for Capture {}

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

/// One that's drawn to, one that waits, and one that's kept for as long as it's the newest (see
/// [`crate::share`]).
///
/// An encoder may still read one that was. What changes meanwhile comes as soon as it's done, if
/// there's no other left. With a fourth, less arrives next to a game that keeps the GPU busy, 86
/// pictures a second instead of 93: its few turns go to pictures that nobody gets to.
const BUFFERS: i32 = 3;

impl Capture {
    /// Pictures come once in `interval` at most. `waker` is woken for each, and when there will
    /// be no more.
    pub fn new(target: Target, gpu: &Gpu, interval: Duration, waker: &Waker) -> Result<Self> {
        start_com()?;
        let item = target.item()?;
        let device: IDirect3DDevice = unsafe {
            let device: IDXGIDevice = gpu.device.cast()?;
            CreateDirect3D11DeviceFromDXGIDevice(&device)?.cast()?
        };
        let size = at_least_one(item.Size()?);
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, FORMAT, BUFFERS, size)?;
        let wakes = waker.clone();
        pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            wakes.wake();
            Ok(())
        }))?;
        let ended = Arc::<AtomicBool>::default();
        let (wakes, over) = (waker.clone(), ended.clone());
        item.Closed(&TypedEventHandler::new(move |_, _| {
            over.store(true, Ordering::Relaxed);
            wakes.wake();
            Ok(())
        }))?;

        let session = pool.CreateCaptureSession(&item)?;
        // Without a yellow border around it, and no more often than needed, where Windows
        // offers that.
        if has(h!("IsBorderRequired")) {
            let _ = session.SetIsBorderRequired(false);
        }
        if has(h!("MinUpdateInterval")) {
            let _ = session.SetMinUpdateInterval(TimeSpan {
                Duration: (interval.as_nanos() / 100) as i64,
            });
        }
        session.StartCapture()?;
        Ok(Self {
            target,
            _item: item,
            device,
            pool,
            session,
            size,
            ended,
            pointer: true,
        })
    }

    /// Has the pointer in the pictures from now on, or not, where Windows offers that.
    pub fn show_pointer(&mut self, shown: bool) {
        if self.pointer != shown {
            self.pointer = shown;
            if can_hide_pointer() {
                let _ = self.session.SetIsCursorCaptureEnabled(shown);
            }
        }
    }

    /// Whether there will be no more pictures: the window closed. (Windows doesn't always tell.)
    pub fn has_ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed) || !self.target.exists()
    }

    /// The newest picture, if there's one that wasn't taken yet.
    pub fn take(&mut self) -> Result<Option<Frame>> {
        let mut newest = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            if let Some(older) = newest.replace(frame) {
                let _ = older.Close();
            }
        }
        let Some(frame) = newest else {
            return Ok(None);
        };
        let size = at_least_one(frame.ContentSize()?);
        // What's captured with the old size has what fits.
        let seen = (
            size.Width.min(self.size.Width) as u32,
            size.Height.min(self.size.Height) as u32,
        );
        let surface: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture = unsafe { surface.GetInterface()? };
        let age = since(frame.SystemRelativeTime()?.Duration);
        let resized = size != self.size;
        let frame = Frame {
            texture,
            size: seen,
            age,
            frame: Some(frame),
        };
        if resized {
            self.size = size;
            let old = frame;
            (self.pool).Recreate(&self.device, FORMAT, BUFFERS, size)?;
            // Another one comes at once, in the new size.
            drop(old);
            return Ok(None);
        }
        Ok(Some(frame))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn at_least_one(size: SizeInt32) -> SizeInt32 {
    SizeInt32 {
        Width: size.Width.max(1),
        Height: size.Height.max(1),
    }
}

/// Whether pictures can be had without the pointer.
pub fn can_hide_pointer() -> bool {
    has(h!("IsCursorCaptureEnabled"))
}

/// Whether this Windows' capture sessions have such a property.
fn has(property: &HSTRING) -> bool {
    let session = h!("Windows.Graphics.Capture.GraphicsCaptureSession");
    ApiInformation::IsPropertyPresent(session, property).unwrap_or(false)
}

/// How long ago it was `at`, in 100 ns units of Windows' clock.
fn since(at: i64) -> Duration {
    let (mut now, mut per_second) = (0, 1);
    unsafe {
        let _ = QueryPerformanceCounter(&mut now);
        let _ = QueryPerformanceFrequency(&mut per_second);
    }
    let now = i128::from(now) * 10_000_000 / i128::from(per_second.max(1));
    let units = (now - i128::from(at)).clamp(0, 10_000_000);
    Duration::from_nanos(units as u64 * 100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::{
        Win32::{
            Foundation::HWND,
            UI::{HiDpi::*, WindowsAndMessaging::*},
        },
        core::w,
    };

    /// Who controls a window points at places in its picture, which have to be where the window
    /// has them.
    #[test]
    fn pictures_of_windows_are_as_large_as_where_they_are() {
        start_com().unwrap();
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        // Nobody sees it, and clicks go through it.
        let quiet = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        for style in [WS_OVERLAPPEDWINDOW, WS_POPUP] {
            let name = w!("STATIC");
            let window = unsafe {
                let made = CreateWindowExW(
                    quiet, name, name, style, 60, 70, 503, 407, None, None, None, None,
                );
                let window: HWND = made.unwrap();
                SetLayeredWindowAttributes(window, Default::default(), 0, LWA_ALPHA).unwrap();
                window
            };
            let target = Target::Window(window.0 as isize);
            let _ = unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
            std::thread::sleep(Duration::from_millis(300));
            let area = target.area().unwrap();
            let size = target.item().unwrap().Size().unwrap();
            assert_eq!((size.Width, size.Height), (area.width, area.height));
            unsafe { DestroyWindow(window) }.unwrap();
        }
    }
}
