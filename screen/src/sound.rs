//! What can be heard of what's shared, through WASAPI's process loopback: of a window, what its
//! app plays; of a screen, everything but what this program does (the others in the channel
//! would hear themselves).

use crate::{capture::Target, start_com};
use anyhow::{Context as _, Result};
use koeyo_common::{sound::CHANNELS, voice::RATE};
use std::{
    mem::ManuallyDrop,
    ptr, slice,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::HWND,
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS,
            AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
            IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
            IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX,
        },
        System::{
            Com::{
                BLOB,
                StructuredStorage::{
                    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
                },
            },
            Threading::{CreateEventW, GetCurrentProcessId, WaitForSingleObject},
            Variant::VT_BLOB,
        },
        UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId},
    },
    core::{HRESULT, IUnknown, Interface, Owned, Ref, implement, w},
};

/// How long to wait for sound before looking whether it's still wanted.
const WAIT_MS: u32 = 50;

/// What Windows keeps until it's taken, in 100 ns units. It's taken long before.
const BUFFER: i64 = 2_000_000;

/// How long Windows gets to open the capture.
const ACTIVATE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to wait before trying again when capturing fails.
const RETRY: Duration = Duration::from_secs(1);

// From mmreg.h.
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

/// Recording what can be heard. It ends when this is dropped.
pub struct Recording {
    over: Arc<AtomicBool>,
}

impl Recording {
    /// Passes what can be heard of `target` to `hear`: samples from -1 to 1 at [`RATE`], left
    /// and right in turn. While nothing plays, there may be none.
    pub fn start(target: Target, mut hear: impl FnMut(&[f32]) + Send + 'static) -> Result<Self> {
        let over = Arc::<AtomicBool>::default();
        let recording = Self { over: over.clone() };
        let is_over = move || over.load(Ordering::Relaxed);
        thread::Builder::new()
            .name("shared sound".into())
            .spawn(move || {
                let mut last = String::new();
                while !is_over() {
                    let Err(e) = record(target, &is_over, &mut hear) else {
                        return;
                    };
                    let why = format!("{e:#}");
                    if why != last {
                        tracing::warn!("can't record sound, trying again: {why}");
                        last = why;
                    }
                    thread::sleep(RETRY);
                }
            })?;
        Ok(recording)
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Relaxed);
    }
}

/// The process whose sound it is, and whether it's that, or all but that.
fn scope(target: Target) -> Option<(u32, bool)> {
    let Target::Window(window) = target else {
        return Some((unsafe { GetCurrentProcessId() }, false));
    };
    let window = HWND(window as _);
    let mut process = 0;
    unsafe {
        // Store apps' windows sit in a frame that belongs to Windows.
        let content = FindWindowExW(Some(window), None, w!("Windows.UI.Core.CoreWindow"), None);
        GetWindowThreadProcessId(content.unwrap_or(window), Some(&mut process));
    }
    (process != 0).then_some((process, true))
}

/// Tells the thread that waits for it that an activation is done.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(mpsc::SyncSender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

/// Opens a capture of what a process and its children play, or of what all others do.
fn open(process: u32, only: bool) -> Result<IAudioClient> {
    let mode = match only {
        true => PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
        false => PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    };
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process,
                ProcessLoopbackMode: mode,
            },
        },
    };
    // Never dropped: that would free `params`, which is on the stack.
    let variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of_val(&params) as u32,
                        pBlobData: (&raw mut params).cast(),
                    },
                },
            }),
        },
    });

    let (done, activated) = mpsc::sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(done).into();
    let (mut outcome, mut client) = (HRESULT(0), None::<IUnknown>);
    unsafe {
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*variant),
            &handler,
        )?;
        activated
            .recv_timeout(ACTIVATE_TIMEOUT)
            .context("Windows doesn't answer")?;
        operation.GetActivateResult(&mut outcome, &mut client)?;
    }
    outcome.ok()?;
    Ok(client.context("Windows gave no capture")?.cast()?)
}

/// Records until it's over, which is the only way that it doesn't fail.
fn record(target: Target, is_over: impl Fn() -> bool, hear: &mut impl FnMut(&[f32])) -> Result<()> {
    start_com()?;
    let (process, only) = scope(target).context("the window is gone")?;
    // Declared first, so it outlives the client that signals it.
    let event = unsafe { Owned::new(CreateEventW(None, false, false, None)?) };
    let client = open(process, only).context("this takes Windows 10 version 2004 or later")?;
    // Whatever plays, Windows converts it to this.
    let bytes = (CHANNELS * size_of::<f32>()) as u16;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: RATE as u32,
        nAvgBytesPerSec: RATE as u32 * u32::from(bytes),
        nBlockAlign: bytes,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
        | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
    let mut silence = Vec::new();
    unsafe {
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                BUFFER,
                0,
                &raw const format,
                None,
            )
            .context("opening the capture")?;
        let captured: IAudioCaptureClient = client.GetService()?;
        client.SetEventHandle(*event)?;
        client.Start()?;
        tracing::info!(only_one_app = only, "recording sound");
        while !is_over() {
            // Times out while nothing plays.
            WaitForSingleObject(*event, WAIT_MS);
            while captured.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (ptr::null_mut(), 0, 0);
                captured.GetBuffer(&raw mut data, &raw mut frames, &raw mut flags, None, None)?;
                let len = frames as usize * CHANNELS;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    silence.resize(len, 0.0);
                    hear(&silence);
                } else {
                    hear(slice::from_raw_parts(data.cast::<f32>(), len));
                }
                captured.ReleaseBuffer(frames)?;
            }
        }
        client.Stop()?;
    }
    Ok(())
}
