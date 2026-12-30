//! The microphone and the speakers, as the system has them.

use super::{Audio, Shared, talk::Talker};
use crate::net::Event;
use anyhow::{Context, Result, anyhow};
use cpal::{
    BufferSize, Device, DeviceId, ErrorKind, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use koeyo_common::{proto::VoiceState, sound::CHANNELS, voice::RATE};
use std::{
    io,
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;
use tracing::{debug, warn};

/// The microphone hears what the speakers play, and it's koeyo that removes that.
pub const ECHOES: bool = true;

/// Has it tell voices from noise.
pub fn teach(talker: &mut Talker) {
    talker.learn(koeyo_noise::WEIGHTS);
}

/// How long until a device that doesn't work is tried again.
const RETRY: Duration = Duration::from_secs(2);

enum Order {
    State(VoiceState),
    Audio(Audio),
    /// A device stopped working.
    Broken(Side, cpal::Error),
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    Microphone,
    Speakers,
}

/// The thread that opens and closes the devices, which may take a while.
pub struct Devices {
    pub shared: Arc<Shared>,
    orders: Sender<Order>,
}

impl Devices {
    pub fn start(shared: Arc<Shared>, state: VoiceState, audio: Audio) -> io::Result<Self> {
        let (orders, inbox) = mpsc::channel();
        let keeper = Keeper {
            shared: shared.clone(),
            orders: orders.clone(),
            state,
            audio,
            microphone: None,
            speakers: None,
            off_since: None,
            trouble: String::new(),
        };
        thread::Builder::new()
            .name("sound".into())
            .spawn(move || keeper.run(&inbox))?;
        Ok(Self { shared, orders })
    }

    pub fn set_state(&self, state: VoiceState) {
        self.order(Order::State(state));
    }

    pub fn set_audio(&self, audio: Audio) {
        self.order(Order::Audio(audio));
    }

    fn order(&self, order: Order) {
        let _ = self.orders.send(order);
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        self.order(Order::Quit);
    }
}

struct Keeper {
    shared: Arc<Shared>,
    orders: Sender<Order>,
    state: VoiceState,
    audio: Audio,
    microphone: Option<Stream>,
    speakers: Option<Stream>,
    /// Since when the microphone is off, if it was on before.
    off_since: Option<Instant>,
    /// What the user knows doesn't work.
    trouble: String,
}

impl Keeper {
    fn run(mut self, orders: &Receiver<Order>) {
        loop {
            let works = self.adjust();
            let order = match works {
                true => orders.recv().map_err(|_| RecvTimeoutError::Disconnected),
                false => orders.recv_timeout(RETRY),
            };
            match order {
                Ok(Order::State(state)) => self.state = state,
                Ok(Order::Audio(audio)) => {
                    // They're opened again as they're wanted now.
                    if audio.speakers != self.audio.speakers {
                        self.speakers = None;
                    }
                    if audio.microphone != self.audio.microphone
                        || audio.keep_noise != self.audio.keep_noise
                    {
                        self.close_microphone();
                        self.shared.forget_talker();
                    }
                    self.audio = audio;
                }
                Ok(Order::Broken(side, e)) => {
                    debug!("{side:?}: {e}");
                    match side {
                        Side::Microphone => self.close_microphone(),
                        Side::Speakers => self.speakers = None,
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Ok(Order::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.close_microphone();
    }

    /// Opens what's needed, and closes what isn't. `false` if that doesn't work.
    fn adjust(&mut self) -> bool {
        let mut trouble = String::new();
        if self.state.deafened {
            self.speakers = None;
            self.shared.listener.lock().unwrap().forget_all();
        } else if self.speakers.is_none() {
            match self.open(Side::Speakers) {
                Ok(stream) => self.speakers = Some(stream),
                Err(e) => trouble = format!("{e:#}."),
            }
        }
        if self.state.muted || self.state.deafened {
            self.close_microphone();
        } else if self.microphone.is_none() {
            match self.open(Side::Microphone) {
                Ok(stream) => self.microphone = Some(stream),
                Err(e) => trouble = format!("{e:#}. Nobody can hear you."),
            }
        }
        let works = trouble.is_empty();
        if trouble != self.trouble {
            let _ = self.shared.events.send(Event::Trouble(trouble.clone()));
            self.trouble = trouble;
        }
        works
    }

    fn close_microphone(&mut self) {
        if self.microphone.take().is_none() {
            return;
        }
        self.off_since = Some(Instant::now());
        self.shared.stop();
    }

    fn open(&mut self, side: Side) -> Result<Stream> {
        let (id, what) = match side {
            Side::Microphone => (&self.audio.microphone, "microphone"),
            Side::Speakers => (&self.audio.speakers, "speakers"),
        };
        let device = find(side, id.as_deref())?;
        let stream = match side {
            Side::Microphone => self.record(&device),
            Side::Speakers => self.play(&device),
        };
        let stream = stream.and_then(|stream| {
            stream.play()?;
            Ok(stream)
        });
        stream.map_err(|e| match e.kind() {
            ErrorKind::PermissionDenied => {
                anyhow!("The system's privacy settings don't let koeyo use the {what}")
            }
            _ => anyhow!("The {what} can't be used: {e}"),
        })
    }

    fn play(&self, device: &Device) -> Result<Stream, cpal::Error> {
        let channels = device.default_output_config()?.channels();
        let config = StreamConfig {
            channels,
            sample_rate: RATE as u32,
            buffer_size: BufferSize::Default,
        };
        let shared = self.shared.clone();
        let (mut mono, mut stereo) = (Vec::new(), Vec::new());
        let play = move |out: &mut [f32], _: &_| {
            stereo.clear();
            stereo.resize(out.len() / usize::from(channels), [0.0; CHANNELS]);
            shared.play(&mut stereo, &mut mono);
            for ((frame, mono), stereo) in
                (out.chunks_exact_mut(channels.into()).zip(&mono)).zip(&stereo)
            {
                match frame {
                    [only] => *only = *mono,
                    // The others, if there are any, aren't in front.
                    [l, r, ..] => [*l, *r] = *stereo,
                    [] => {}
                }
            }
        };
        device.build_output_stream(config, play, self.broken(Side::Speakers), None)
    }

    fn record(&mut self, device: &Device) -> Result<Stream, cpal::Error> {
        let default = device.default_input_config()?;
        // The system may be able to give what's needed. If not, Talker is.
        let wanted = self.record_at(device, default.channels(), RATE as u32);
        wanted.or_else(|_| self.record_at(device, default.channels(), default.sample_rate()))
    }

    fn record_at(
        &mut self,
        device: &Device,
        channels: u16,
        rate: u32,
    ) -> Result<Stream, cpal::Error> {
        let config = StreamConfig {
            channels,
            sample_rate: rate,
            buffer_size: BufferSize::Default,
        };
        let off = self.off_since.take().map(|since| since.elapsed());
        self.shared.listen(rate, self.audio.keep_noise, off);
        let shared = self.shared.clone();
        let mut talked = false;
        let record = move |samples: &[f32], _: &_| {
            let frames = samples.chunks_exact(channels.into());
            let mono = frames.map(|frame| frame.iter().sum::<f32>() / f32::from(channels));
            shared.hear(mono, &mut talked);
        };
        device.build_input_stream(config, record, self.broken(Side::Microphone), None)
    }

    fn broken(&self, side: Side) -> impl FnMut(cpal::Error) + Send + 'static {
        let orders = self.orders.clone();
        move |e| match e.kind() {
            // It goes on.
            ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied | ErrorKind::Xrun => {
                debug!("{side:?}: {e}");
            }
            _ => {
                let _ = orders.send(Order::Broken(side, e));
            }
        }
    }
}

/// A device by its id, or the system's choice.
fn find(side: Side, id: Option<&str>) -> Result<Device> {
    let host = cpal::default_host();
    let Some(id) = id else {
        return match side {
            Side::Microphone => host.default_input_device().context("There's no microphone"),
            Side::Speakers => host
                .default_output_device()
                .context("There are no speakers"),
        };
    };
    let device = id.parse::<DeviceId>().ok();
    let device = device.and_then(|id| host.device_by_id(&id));
    device.with_context(|| match side {
        Side::Microphone => "The microphone you chose isn't connected",
        Side::Speakers => "The speakers you chose aren't connected",
    })
}

/// The microphones and the speakers that there are, each with its id and its name.
pub async fn all() -> (Vec<(String, String)>, Vec<(String, String)>) {
    let (found, devices) = oneshot::channel();
    // (That takes a while.)
    thread::spawn(move || found.send((known(true), known(false))));
    devices.await.unwrap_or_default()
}

fn known(microphones: bool) -> Vec<(String, String)> {
    let host = cpal::default_host();
    let devices: Result<Vec<Device>, _> = match microphones {
        true => host.input_devices().map(Iterator::collect),
        false => host.output_devices().map(Iterator::collect),
    };
    let devices = devices.unwrap_or_else(|e| {
        warn!("can't look for devices: {e}");
        Vec::new()
    });
    let known = |device: Device| {
        let name = device.description().ok()?.name().to_owned();
        Some((device.id().ok()?.to_string(), name))
    };
    devices.into_iter().filter_map(known).collect()
}

/// Plays something short, on these speakers (or the system's), on a thread of its own. `level` is
/// what it's multiplied with.
pub fn play_once(sound: Vec<f32>, level: f32, speakers: Option<String>) {
    let spawned = thread::Builder::new().name("chime".into()).spawn(move || {
        if let Err(e) = play_now(sound, level, speakers.as_deref()) {
            debug!("no chime: {e:#}");
        }
    });
    if let Err(e) = spawned {
        debug!("no chime: {e}");
    }
}

fn play_now(sound: Vec<f32>, level: f32, speakers: Option<&str>) -> Result<()> {
    let device = find(Side::Speakers, speakers)?;
    let channels = device.default_output_config()?.channels();
    let sound = Arc::new(sound);
    let config = StreamConfig {
        channels,
        sample_rate: RATE as u32,
        buffer_size: BufferSize::Default,
    };
    let mut at = 0;
    let playing = sound.clone();
    let stream = device.build_output_stream(
        config,
        move |out: &mut [f32], _: &_| {
            let frames = out.chunks_exact_mut(channels.into());
            for frame in frames {
                frame.fill(playing.get(at).copied().unwrap_or(0.0) * level);
                at += 1;
            }
        },
        |e| debug!("chime: {e}"),
        None,
    )?;
    stream.play()?;
    // A little longer, for what the system holds back.
    let length = Duration::from_secs_f32(sound.len() as f32 / RATE as f32);
    thread::sleep(length + Duration::from_millis(150));
    Ok(())
}
