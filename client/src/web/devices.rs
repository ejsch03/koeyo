//! The microphone and the speakers, as browsers have them: the page's own thread is the only one
//! that may use them (see [`crate::web::sound`]). Samples come and go through ports of their own,
//! straight from and to the thread that the browser records and plays on.

use super::{Audio, Shared, talk::Talker};
use crate::{
    net::start::News,
    web::{
        page,
        sound::{self, Wanted},
        workers::{self, Letter},
    },
};
use js_sys::{Array, Float32Array};
use koeyo_common::{proto::VoiceState, sound::CHANNELS, time::Instant};
use std::{
    cell::{Cell, RefCell},
    io,
    sync::Arc,
};
use tracing::warn;
use wasm_bindgen::{JsCast, closure::Closure};
use web_sys::{MediaDeviceInfo, MediaDeviceKind, MessageEvent, MessagePort};

/// The browser removes what the speakers play from what the microphone hears.
pub const ECHOES: bool = false;

/// What it takes to tell voices from noise. It's not in the program: only who talks needs it, and
/// it's as large as all the rest.
const WEIGHTS: &str = "voices.bin";

/// Has whoever works on what the microphone hears tell voices from noise, as soon as what that
/// takes is there. (The browser keeps it, so it's only fetched once.)
pub fn teach(_: &mut Talker) {
    wasm_bindgen_futures::spawn_local(async {
        let weights = match workers::read(WEIGHTS).await {
            Ok(weights) => weights,
            Err(e) => return warn!("only steady noise goes: {}", page::said(&e)),
        };
        if let Some(now) = NOW.with_borrow(Clone::clone)
            && !now.wanted.audio.keep_noise
            && let Some(talker) = &mut *now.shared.talker.lock().unwrap()
        {
            talker.learn(&weights);
        }
    });
}

/// The most that the speakers are given at once, in samples: a second.
const MOST_AT_ONCE: usize = 48_000;

/// While the user is in a voice channel.
#[derive(Clone)]
struct Now {
    shared: Arc<Shared>,
    wanted: Wanted,
}

thread_local! {
    static NOW: RefCell<Option<Now>> = const { RefCell::new(None) };
    /// Where samples from the microphone come, while it's on.
    static MICROPHONE: RefCell<Option<MessagePort>> = const { RefCell::new(None) };
    static SPEAKERS: RefCell<Option<MessagePort>> = const { RefCell::new(None) };
    /// Since when the microphone is off, if it was on before.
    static OFF_SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub struct Devices {
    pub shared: Arc<Shared>,
}

impl Devices {
    pub fn start(shared: Arc<Shared>, state: VoiceState, audio: Audio) -> io::Result<Self> {
        OFF_SINCE.set(None);
        want(Some(Now {
            shared: shared.clone(),
            wanted: wanted(state, audio),
        }));
        Ok(Self { shared })
    }

    pub fn set_state(&self, state: VoiceState) {
        self.change(|now| wanted(state, now.audio.clone()));
    }

    pub fn set_audio(&self, audio: Audio) {
        self.change(|now| {
            if audio.keep_noise != now.audio.keep_noise || audio.microphone != now.audio.microphone
            {
                self.shared.forget_talker();
            }
            Wanted {
                audio,
                ..now.clone()
            }
        });
    }

    fn change(&self, change: impl FnOnce(&Wanted) -> Wanted) {
        let now = NOW.with_borrow(Clone::clone);
        if let Some(now) = now {
            let wanted = change(&now.wanted);
            want(Some(Now { wanted, ..now }));
        }
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        want(None);
    }
}

fn wanted(state: VoiceState, audio: Audio) -> Wanted {
    Wanted {
        plays: !state.deafened,
        hears: !state.deafened && !state.muted,
        audio,
    }
}

/// Has the page open what's needed, and close what isn't.
fn want(now: Option<Now>) {
    let before = NOW.replace(now.clone());
    let of = |now: &Option<Now>| {
        now.as_ref()
            .map_or_else(Wanted::default, |now| now.wanted.clone())
    };
    let (was, is) = (of(&before), of(&now));
    if was == is {
        return;
    }
    if (was.hears && !is.hears || was.audio.microphone != is.audio.microphone)
        && let Some(microphone) = MICROPHONE.take()
    {
        microphone.close();
        OFF_SINCE.set(Some(Instant::now()));
        if let Some(before) = &before {
            before.shared.stop();
        }
    }
    if !is.plays {
        if let Some(speakers) = SPEAKERS.take() {
            speakers.close();
        }
        if let Some(before) = &before {
            before.shared.listener.lock().unwrap().forget_all();
        }
    }
    // (Whatever it is, it's another microphone to who works on what it hears.)
    if is.hears
        && was.audio.keep_noise != is.audio.keep_noise
        && let Some(now) = &now
        && let Some(rate) = RATE.get()
    {
        now.shared.listen(rate, is.audio.keep_noise, None);
    }
    workers::answer(Letter::new(&News::Sound(is)));
}

thread_local! {
    /// How many samples per second the microphone has that was on last.
    static RATE: Cell<Option<u32>> = const { Cell::new(None) };
}

/// Something from a port, for as long as that's there.
fn listen(port: &MessagePort, hears: impl FnMut(MessageEvent) + 'static) {
    let hears = Closure::<dyn FnMut(MessageEvent)>::new(hears).into_js_value();
    port.set_onmessage(Some(hears.unchecked_ref()));
}

/// The way to the speakers, which say how many samples they need.
pub fn hear_speakers(way: MessagePort) {
    let (mut stereo, mut mono) = (Vec::new(), Vec::new());
    let back = way.clone();
    listen(&way, move |event| {
        let wanted = event.data().as_f64().unwrap_or(0.0) as usize;
        stereo.clear();
        stereo.resize(wanted.min(MOST_AT_ONCE), [0.0; CHANNELS]);
        NOW.with_borrow(|now| {
            if let Some(now) = now {
                now.shared.play(&mut stereo, &mut mono);
            }
        });
        let samples = Float32Array::from(stereo.as_flattened());
        let _ = back.post_message_with_transferable(&samples, &Array::of1(&samples.buffer()));
    });
    SPEAKERS.set(Some(way));
}

/// The way from the microphone, which has that many samples per second.
pub fn hear_microphone(way: MessagePort, rate: u32) {
    let Some(now) = NOW.with_borrow(Clone::clone).filter(|now| now.wanted.hears) else {
        return way.close(); // it was turned off meanwhile
    };
    RATE.set(Some(rate));
    let off = OFF_SINCE.take().map(|since| since.elapsed());
    now.shared.listen(rate, now.wanted.audio.keep_noise, off);
    let mut talked = false;
    listen(&way, move |event| {
        let samples: Float32Array = event.data().unchecked_into();
        NOW.with_borrow(|now| {
            if let Some(now) = now {
                now.shared.hear(samples.to_vec(), &mut talked);
            }
        });
    });
    MICROPHONE.set(Some(way));
}

/// The microphones and the speakers that there are, each with its id and its name. (On the page.
/// Browsers only tell their names once the user has let the page use the microphone.)
pub async fn all() -> (Vec<(String, String)>, Vec<(String, String)>) {
    let devices: Vec<MediaDeviceInfo> = sound::devices().await;
    let of = |kind: MediaDeviceKind, what: &str| {
        let these = devices.iter().filter(|device| device.kind() == kind);
        // (Those are the system's choice, by another name.)
        let these = these.filter(|device| {
            !["", "default", "communications"].contains(&device.device_id().as_str())
        });
        let named = these.zip(1..).map(|(device, number)| {
            let name = Some(device.label()).filter(|name| !name.is_empty());
            (
                device.device_id(),
                name.unwrap_or_else(|| format!("{what} {number}")),
            )
        });
        named.collect()
    };
    let speakers = match sound::can_choose_speakers() {
        true => of(MediaDeviceKind::Audiooutput, "Speakers"),
        false => Vec::new(),
    };
    (of(MediaDeviceKind::Audioinput, "Microphone"), speakers)
}

/// Plays something short. `level` is what it's multiplied with. (On the page.)
pub fn play_once(sound: Vec<f32>, level: f32, speakers: Option<String>) {
    if !page::document().hidden() || level > 0.0 {
        sound::play_once(sound, level, speakers);
    }
}
