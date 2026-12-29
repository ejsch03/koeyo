//! Plays a video that someone sent. Windows' own media engine does all of it, on the GPU: it only
//! has to be told where. (What it can't play, it doesn't: some formats have to be added in the
//! Microsoft Store.)

pub use crate::kinds::{film::State, surface::Area};
use crate::{encoder::start_media_foundation, surface::Surface};
use anyhow::{Context as _, Result, bail};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::{HWND, RECT},
        Media::{
            Audio::{DEVICE_STATE_ACTIVE, IMMDeviceEnumerator, MMDeviceEnumerator},
            MediaFoundation::*,
        },
        System::Com::{
            CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, STREAM_SEEK_SET,
            StructuredStorage::CreateStreamOnHGlobal,
        },
    },
    core::{BSTR, HSTRING, Interface, implement},
};

/// It knows how large its pictures are, how long it is, and has one to show.
const HAS_PICTURE: u16 = MF_MEDIA_ENGINE_READY_HAVE_CURRENT_DATA.0 as u16;

/// What's played.
pub struct Film {
    engine: IMFMediaEngineEx,
    /// Why it can't be played, if it can't.
    failed: Arc<Mutex<Option<String>>>,
    /// (Dropped last: the engine draws there until it's shut down.)
    surface: Surface,
}

impl Film {
    /// Plays a file of that kind (what its name ends with, as `mp4`) in a window that must belong
    /// to the calling thread, on these speakers or the system's. It doesn't show until it's
    /// [placed](Film::place).
    pub fn start(parent: HWND, content: &[u8], kind: &str, speakers: Option<&str>) -> Result<Self> {
        start_media_foundation()?;
        let surface = Surface::new(parent)?;
        let canvas = surface.canvas();
        let failed = Arc::<Mutex<Option<String>>>::default();
        let hears: IMFMediaEngineNotify = Hears(failed.clone()).into();
        let engine: IMFMediaEngineEx = unsafe {
            let mut about = None;
            MFCreateAttributes(&mut about, 4)?;
            let about = about.context("Windows says nothing")?;
            about.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &hears)?;
            about.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, canvas.window().0 as u64)?;
            // (Without a GPU, the processor does it.)
            if let Some(Ok(gpu)) = canvas.gpus()?.next() {
                let (mut token, mut manager) = (0, None);
                MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
                let manager = manager.context("Windows says nothing")?;
                manager.ResetDevice(&gpu.device, token)?;
                about.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager)?;
            }
            let maker: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)
                    .context("this Windows has nothing that plays videos")?;
            maker.CreateInstance(0, &about)?.cast()?
        };
        let film = Self {
            engine,
            failed,
            surface,
        };
        unsafe {
            if let Some(speakers) = speakers.map(HSTRING::from)
                && are_there(&speakers)
                && let Ok(chooses) = film.engine.cast::<IMFMediaEngineAudioEndpointId>()
            {
                chooses.SetAudioEndpointId(&speakers)?;
            }
            let stream = CreateStreamOnHGlobal(Default::default(), true)?;
            stream
                .Write(content.as_ptr().cast(), content.len().try_into()?, None)
                .ok()?;
            stream.Seek(0, STREAM_SEEK_SET, None)?;
            let bytes = MFCreateMFByteStreamOnStream(&stream)?;
            // (There's no such address. It's only there for its end.)
            let name = BSTR::from(format!("video.{kind}"));
            film.engine.SetSourceFromByteStream(&bytes, &name)?;
            film.engine.Play()?;
        }
        Ok(film)
    }

    /// Shows it there, once there's something to show.
    pub fn place(&self, area: Area) {
        if unsafe { self.engine.GetReadyState() } < HAS_PICTURE {
            return;
        }
        if self.surface.place(area, area, 1.0) {
            let whole = RECT {
                left: 0,
                top: 0,
                right: area.width,
                bottom: area.height,
            };
            // (It asks for a color beside the picture, but there's nothing beside it.)
            let black = MFARGB {
                rgbAlpha: 255,
                ..Default::default()
            };
            let told = unsafe {
                self.engine
                    .UpdateVideoStream(None, Some(&whole), Some(&black))
            };
            if let Err(e) = told {
                tracing::debug!("the video keeps its size: {e}");
            }
        }
    }

    pub fn play(&self) {
        // (From the start, if it was over.)
        self.done("play", unsafe { self.engine.Play() });
    }

    pub fn pause(&self) {
        self.done("pause", unsafe { self.engine.Pause() });
    }

    pub fn seek(&self, to: Duration) {
        self.done("jump", unsafe {
            self.engine.SetCurrentTime(to.as_secs_f64())
        });
    }

    /// From 0 to 1.
    pub fn set_volume(&self, volume: f32) {
        self.done("get louder", unsafe {
            self.engine.SetVolume(volume.into())
        });
    }

    fn done(&self, what: &str, done: windows::core::Result<()>) {
        if let Err(e) = done {
            tracing::debug!("the video doesn't {what}: {e}");
        }
    }

    /// How it goes, or why it doesn't.
    pub fn state(&self) -> Result<State> {
        if let Some(why) = crate::lock(&self.failed).clone() {
            bail!(why);
        }
        let engine = &self.engine;
        let secs = |secs: f64| Duration::try_from_secs_f64(secs).ok();
        unsafe {
            let is_ready = engine.GetReadyState() >= HAS_PICTURE;
            let (mut width, mut height) = (0, 0);
            if is_ready && engine.HasVideo().as_bool() {
                engine.GetNativeVideoSize(Some(&mut width), Some(&mut height))?;
                let (mut x, mut y) = (0, 0);
                // (Pixels aren't always square, and phones tell to turn it.)
                if engine
                    .GetVideoAspectRatio(Some(&mut x), Some(&mut y))
                    .is_ok()
                    && y > 0
                {
                    width = (u64::from(height) * u64::from(x) / u64::from(y)) as u32;
                }
            }
            Ok(State {
                size: is_ready.then_some((width, height)),
                length: secs(engine.GetDuration()),
                at: secs(engine.GetCurrentTime()).unwrap_or_default(),
                plays: !engine.IsPaused().as_bool() && !engine.IsEnded().as_bool(),
            })
        }
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        self.surface.hide();
        let _ = unsafe { self.engine.Shutdown() };
    }
}

/// Whether these speakers can be used now. (The engine would wait for them forever.)
fn are_there(speakers: &HSTRING) -> bool {
    let state = unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .and_then(|all| all.GetDevice(speakers))
            .and_then(|speakers| speakers.GetState())
    };
    state.is_ok_and(|state| state == DEVICE_STATE_ACTIVE)
}

/// Hears from the engine, on a thread of its own, what goes wrong.
#[implement(IMFMediaEngineNotify)]
struct Hears(Arc<Mutex<Option<String>>>);

impl IMFMediaEngineNotify_Impl for Hears_Impl {
    fn EventNotify(&self, event: u32, what: usize, code: u32) -> windows::core::Result<()> {
        if event == MF_MEDIA_ENGINE_EVENT_ERROR.0.cast_unsigned() {
            let what = match MF_MEDIA_ENGINE_ERR(what as i32) {
                MF_MEDIA_ENGINE_ERR_SRC_NOT_SUPPORTED => "Windows doesn't know this format",
                MF_MEDIA_ENGINE_ERR_DECODE => "it's broken",
                _ => "it can't be read",
            };
            *crate::lock(&self.0) = Some(format!("{what} ({code:#x})"));
        }
        Ok(())
    }
}
