//! Where a shared picture shows: a window of its own inside the app's, which the GPU draws to
//! as soon as a picture is decoded, whatever the app is busy with.

mod seen;

pub use crate::kinds::surface::Area;
use crate::{
    control::cursor,
    decoder::{Color, Picture},
    gpu::Gpu,
    kinds::sources::Thumbnail,
    lock,
    shader::{Program, Source, whole},
};
use anyhow::{Context as _, Result};
use koeyo_common::input::Look;
use std::{
    cell::Cell,
    iter,
    sync::{Arc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{E_ACCESSDENIED, HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::{
            Direct3D::D3D11_SRV_DIMENSION_TEXTURE2D,
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::{
                ClientToScreen, CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject,
                MONITOR_DEFAULTTONEAREST, MonitorFromWindow, RGN_DIFF, SetWindowRgn,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    },
    core::{Interface, w},
};

/// What the window's size and place are, for who draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Place {
    size: (u32, u32),
    /// Where the picture goes, from the window's top left. It may be larger.
    picture: Area,
}

/// The window, for the thread that the app's window belongs to.
pub struct Surface {
    window: HWND,
    /// What's cut out of it, from its own corner.
    hole: Cell<Option<Area>>,
    place: Arc<Mutex<Place>>,
}

/// The same, for the thread that draws.
#[derive(Clone)]
pub struct Canvas {
    window: HWND,
    place: Arc<Mutex<Place>>,
}

// SAFETY: windows may be drawn to from any thread.
unsafe impl Send for Canvas {}

impl Canvas {
    /// The GPU that shows it, and then all there are. They're only opened when they're asked for.
    pub fn gpus(&self) -> Result<impl Iterator<Item = Result<Gpu>>> {
        let monitor = unsafe { MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST) };
        let first = Gpu::of_monitor(monitor, None)?;
        let others = iter::once_with(Gpu::all).flatten().flatten();
        Ok([first].into_iter().chain(others).map(Ok))
    }

    pub(crate) const fn window(&self) -> HWND {
        self.window
    }

    /// Where the window is on the screen, and the picture, which may be larger.
    pub(crate) fn on_screen(&self) -> Option<(Area, Area)> {
        let Place { size, picture } = *lock(&self.place);
        let mut corner = POINT::default();
        (unsafe { ClientToScreen(self.window, &mut corner) }.as_bool()).then(|| {
            let seen = Area {
                x: corner.x,
                y: corner.y,
                width: size.0 as i32,
                height: size.1 as i32,
            };
            let picture = Area {
                x: corner.x + picture.x,
                y: corner.y + picture.y,
                ..picture
            };
            (seen, picture)
        })
    }

    /// While the viewer's mouse is the sharer's, it's for this window, where the pointer looks
    /// like the sharer's. `None` once it's the app's again.
    pub(crate) fn look(&self, look: Option<Look>) {
        let pointer = match look {
            None => WPARAM(0),
            Some(Look::Own(shape)) => cursor(shape).map_or(NO_POINTER, |it| WPARAM(it.0 as usize)),
            Some(_) => NO_POINTER,
        };
        let _ = unsafe { PostMessageW(Some(self.window), LOOK, pointer, LPARAM(0)) };
    }
}

impl Surface {
    /// Within the app's window, which must belong to the calling thread. It's hidden until
    /// it's [placed](Surface::place).
    pub fn new(parent: HWND) -> Result<Self> {
        static CLASS: OnceLock<u16> = OnceLock::new();
        let window = unsafe {
            let module = GetModuleHandleW(None)?;
            CLASS.get_or_init(|| {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(answer),
                    hInstance: module.into(),
                    lpszClassName: w!("koeyo picture"),
                    ..Default::default()
                })
            });
            CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                w!("koeyo picture"),
                None,
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                Some(parent),
                None,
                Some(module.into()),
                None,
            )
            .context("making a window for the picture")?
        };
        Ok(Self {
            window,
            hole: Cell::default(),
            place: Arc::default(),
        })
    }

    /// Shows it at `seen`, with the picture at `picture`, of which only what's in `seen`
    /// shows. (Windows says how large everything is in pixels already, whatever its `scale`.) Who
    /// draws has to draw again if this returns `true`.
    pub fn place(&self, seen: Area, picture: Area, _scale: f32) -> bool {
        let place = Place {
            size: (seen.width.max(1) as u32, seen.height.max(1) as u32),
            picture: Area {
                x: picture.x - seen.x,
                y: picture.y - seen.y,
                ..picture
            },
        };
        let mut current = lock(&self.place);
        let changed = *current != place;
        *current = place;
        drop(current);
        let (width, height) = (seen.width.max(1), seen.height.max(1));
        let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOCOPYBITS;
        unsafe {
            let _ = SetWindowPos(
                self.window,
                Some(HWND_TOP),
                seen.x,
                seen.y,
                width,
                height,
                flags,
            );
        }
        changed
    }

    /// Cuts `hole` out of it, with round corners, for what the window has there to show. Both
    /// that and `seen`, which is what [`Surface::place`] got, are in the window. (Nobody has to
    /// draw again for that.)
    pub fn cut_out(&self, seen: Area, hole: Option<Area>, corner: i32) -> bool {
        let hole = hole.map(|hole| Area {
            x: hole.x - seen.x,
            y: hole.y - seen.y,
            ..hole
        });
        if self.hole.replace(hole) == hole {
            return false;
        }
        // More than any screen has, as it stays when the size changes.
        const ALL: i32 = 1 << 15;
        let region = hole.map(|hole| unsafe {
            let (right, bottom) = (hole.x + hole.width + 1, hole.y + hole.height + 1);
            let region = CreateRectRgn(0, 0, ALL, ALL);
            let hole = CreateRoundRectRgn(hole.x, hole.y, right, bottom, 2 * corner, 2 * corner);
            CombineRgn(Some(region), Some(region), Some(hole), RGN_DIFF);
            let _ = DeleteObject(hole.into());
            region
        });
        // (The region is Windows' from here on.)
        unsafe { SetWindowRgn(self.window, region, true) };
        false
    }

    pub fn hide(&self) {
        let _ = unsafe { ShowWindow(self.window, SW_HIDE) };
    }

    /// Whether it can be seen, as far as Windows tells: not while the app's window is minimized,
    /// say, or behind the one that's used.
    pub fn is_seen(&self) -> bool {
        seen::is_seen(self.window)
    }

    pub fn canvas(&self) -> Canvas {
        Canvas {
            window: self.window,
            place: self.place.clone(),
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.window) };
    }
}

/// Tells the window which pointer it has, until it's told 0: then it has none of its own.
const LOOK: u32 = WM_APP;

/// It doesn't show.
const NO_POINTER: WPARAM = WPARAM(1);

/// Shows the pointer that the window was told.
fn show_pointer(pointer: isize) {
    let pointer = (pointer != NO_POINTER.0 as isize).then_some(HCURSOR(pointer as _));
    unsafe { SetCursor(pointer) };
}

/// What the window does by itself: nothing. The mouse goes to the app's window, unless it's the
/// sharer's (see [`Canvas::look`]).
extern "system" fn answer(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let pointer = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) };
    match message {
        WM_NCHITTEST if pointer == 0 => LRESULT(HTTRANSPARENT as isize),
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_SETCURSOR if pointer != 0 => {
            show_pointer(pointer);
            LRESULT(1)
        }
        LOOK => {
            let mut at = POINT::default();
            unsafe {
                SetWindowLongPtrW(window, GWLP_USERDATA, w.0 as isize);
                let is_here = GetCursorPos(&mut at).is_ok() && WindowFromPoint(at) == window;
                if w.0 != 0 && is_here {
                    show_pointer(w.0 as isize);
                }
            }
            LRESULT(0)
        }
        // (It gets there if the hook that's to catch it isn't called. The app would scroll.)
        WM_MOUSEFIRST..=WM_MOUSELAST if pointer != 0 => LRESULT(0),
        WM_ERASEBKGND => LRESULT(1),
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

/// What the shader is told, as it declares it.
#[repr(C)]
struct Show {
    rgb: [[f32; 4]; 3],
    size: [f32; 2],
    room: [f32; 2],
    reach: [f32; 2],
    taps: i32,
    shift: f32,
}

static SHOW: Source = Source::new(include_str!("video.hlsl"), [c"cover", c"show"]);

/// Draws pictures on a [`Canvas`].
pub struct Painter {
    gpu: Gpu,
    canvas: Canvas,
    chain: IDXGISwapChain1,
    /// What's drawn to, and its size.
    target: Option<(ID3D11RenderTargetView, (u32, u32))>,
    program: Program,
    sampler: ID3D11SamplerState,
    shown: Option<Shown>,
}

/// The picture that was drawn last.
struct Shown {
    texture: ID3D11Texture2D,
    /// Its luma and its chroma, for shaders to read.
    planes: [Option<ID3D11ShaderResourceView>; 2],
    /// The texture's size, and the picture's.
    room: (u32, u32),
    size: (u32, u32),
    color: Color,
}

/// How long one who draws may take to make way for the next.
const HANDOVER: Duration = Duration::from_millis(500);

/// Enough that drawing never waits for the screen.
const BUFFERS: u32 = 3;

/// How large a small picture of what shows is at most.
const LOOK_SIZE: Area = Area {
    x: 0,
    y: 0,
    width: 480,
    height: 480,
};

impl Painter {
    /// Does what takes longest for the first one, and needs no GPU.
    pub fn prepare() {
        let _ = SHOW.code(); // whoever needs it hears what's wrong
    }

    pub fn new(gpu: &Gpu, canvas: &Canvas) -> Result<Self> {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: 1,
            Height: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: BUFFERS,
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let sampler = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            ..Default::default()
        };
        let mut made = None;
        let chain = unsafe {
            let adapter = gpu.device.cast::<IDXGIDevice>()?.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let began = Instant::now();
            let chain = loop {
                let window = canvas.window;
                match factory.CreateSwapChainForHwnd(&gpu.device, window, &desc, None, None) {
                    // Another one still draws to it, which is about to end.
                    Err(e) if e.code() == E_ACCESSDENIED && began.elapsed() < HANDOVER => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    made => break made.context("making pictures for the window")?,
                }
            };
            let _ = factory.MakeWindowAssociation(canvas.window, DXGI_MWA_NO_WINDOW_CHANGES);
            gpu.device
                .CreateSamplerState(&sampler, Some(&mut made))
                .context("making a sampler")?;
            chain
        };
        Ok(Self {
            gpu: gpu.clone(),
            canvas: canvas.clone(),
            chain,
            target: None,
            program: Program::new::<Show>(&gpu.device, &SHOW)?,
            sampler: made.context("CreateSamplerState returned nothing")?,
            shown: None,
        })
    }

    /// Shows a picture. Its texture must stay as it is until the next.
    pub fn paint(&mut self, picture: &Picture) -> Result<()> {
        let same = (self.shown.as_mut()).filter(|shown| shown.texture == *picture.texture);
        match same {
            Some(shown) => (shown.size, shown.color) = (picture.size, picture.color),
            None => self.shown = Some(Shown::new(&self.gpu, picture)?),
        }
        self.repaint()
    }

    /// Shows the last one again, as the window is now.
    pub fn repaint(&mut self) -> Result<()> {
        let Some(shown) = &self.shown else {
            return Ok(());
        };
        let place = *lock(&self.canvas.place);
        let context = &self.gpu.context;
        let target = match &self.target {
            Some((target, size)) if *size == place.size => target,
            _ => {
                self.target = None;
                unsafe {
                    // (It can't be resized while the last one is in use.)
                    context.ClearState();
                    context.Flush();
                    let (width, height) = place.size;
                    self.chain
                        .ResizeBuffers(
                            BUFFERS,
                            width,
                            height,
                            DXGI_FORMAT_UNKNOWN,
                            DXGI_SWAP_CHAIN_FLAG(0),
                        )
                        .context("resizing the picture")?;
                }
                let target = target(&self.gpu, &unsafe { self.chain.GetBuffer(0) }?)?;
                &self.target.insert((target, place.size)).0
            }
        };
        let Area {
            x,
            y,
            width,
            height,
        } = place.picture;
        let viewport = D3D11_VIEWPORT {
            TopLeftX: x as f32,
            TopLeftY: y as f32,
            Width: width.max(1) as f32,
            Height: height.max(1) as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let show = shown.show((width.max(1) as u32, height.max(1) as u32));
        unsafe {
            context.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0]);
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
        }
        (self.program).draw(context, target, viewport, &shown.planes, &show);
        // At once: what's shown next is the newest that's there by then.
        unsafe { self.chain.Present(0, DXGI_PRESENT(0)) }
            .ok()
            .context("showing the picture")
    }

    /// A small picture of what was shown last, if anything was.
    pub fn look(&self) -> Result<Option<Thumbnail>> {
        let Some(shown) = &self.shown else {
            return Ok(None);
        };
        let fit = LOOK_SIZE.fit(shown.size);
        let size = (fit.width.max(1) as u32, fit.height.max(1) as u32);
        let texture = self.gpu.texture(DXGI_FORMAT_B8G8R8A8_UNORM, size, None)?;
        let target = target(&self.gpu, &texture)?;
        let context = &self.gpu.context;
        unsafe { context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())])) };
        let show = shown.show(size);
        (self.program).draw(context, &target, whole(size), &shown.planes, &show);
        self.gpu.thumbnail(&texture, size).map(Some)
    }
}

/// For shaders to draw to the texture by.
fn target(gpu: &Gpu, texture: &ID3D11Texture2D) -> Result<ID3D11RenderTargetView> {
    let mut target = None;
    unsafe { (gpu.device).CreateRenderTargetView(texture, None, Some(&mut target))? };
    target.context("CreateRenderTargetView returned nothing")
}

impl Shown {
    fn new(gpu: &Gpu, picture: &Picture) -> Result<Self> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { picture.texture.GetDesc(&mut desc) };
        let plane = |format| {
            let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                    },
                },
            };
            let mut view = None;
            let device = &gpu.device;
            unsafe {
                device.CreateShaderResourceView(picture.texture, Some(&desc), Some(&mut view))
            }
            .context("reading the picture")?;
            anyhow::Ok(view)
        };
        Ok(Self {
            texture: picture.texture.clone(),
            planes: [plane(DXGI_FORMAT_R8_UNORM)?, plane(DXGI_FORMAT_R8G8_UNORM)?],
            room: (desc.Width, desc.Height),
            size: picture.size,
            color: picture.color,
        })
    }

    /// What to tell the shader, to show it in that size.
    fn show(&self, to: (u32, u32)) -> Show {
        /// The filter reaches this many times as far as usual at most: pictures that are
        /// shrunk more than that lose some detail.
        const MOST: f32 = 4.0;
        let pair = |(a, b): (u32, u32)| [a as f32, b as f32];
        let reach = |from: u32, to: u32| (from as f32 / to as f32).clamp(1.0, MOST);
        let reach = [reach(self.size.0, to.0), reach(self.size.1, to.1)];
        // Without the outermost texels where they weigh next to nothing.
        let taps = 2 * (2.0 * reach[0].max(reach[1]) - 0.2).ceil() as i32;
        Show {
            rgb: self.color.to_rgb(),
            size: pair(self.size),
            room: pair(self.room),
            reach,
            taps: if self.size == to { 0 } else { taps },
            // NVENC gives the left one of two pixels three times the right one's weight: what
            // it makes of them belongs a quarter of a pixel left of their middle.
            shift: 0.125,
        }
    }
}

#[cfg(test)]
mod tests;
