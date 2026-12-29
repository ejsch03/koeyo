//! The browser's side of sound: the microphone and the speakers, which only the page itself can
//! open. What's played and heard goes straight between the browser's thread for sound (which runs
//! `sound.js`) and the worker that has the connection.

use super::{
    page::{self, said},
    workers::Letter,
};
use crate::{
    net::start::{self as network, Order},
    voice::Audio,
};
use js_sys::{Array, Object, Promise, Reflect};
use koeyo_common::{
    time::{Duration, timeout},
    voice::RATE,
};
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, rc::Rc};
use tokio::sync::Notify;
use tracing::debug;
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    AudioContext, AudioContextOptions, AudioContextState, AudioNode, AudioWorkletNode,
    AudioWorkletNodeOptions, Event, MediaDeviceInfo, MediaDevices, MediaStream,
    MediaStreamConstraints, MediaStreamTrack, MessageChannel,
};

/// What runs on the browser's thread for sound.
const SCRIPT: &str = "sound.js";

/// How long until something that doesn't work is tried again, if nothing else happens.
const RETRY: Duration = Duration::from_secs(5);

/// How long the browser has to let the page be heard. If it takes longer, it waits for the user to
/// do something on the page.
const STARTED: Duration = Duration::from_millis(700);

/// What the user is told then.
const WAITS: &str = "Click anywhere to hear and be heard: your browser waits for that.";

/// What's needed of the microphone and the speakers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Wanted {
    pub plays: bool,
    pub hears: bool,
    pub audio: Audio,
}

#[wasm_bindgen]
extern "C" {
    /// What only some browsers have.
    type WithSink;

    #[wasm_bindgen(method, catch, js_name = setSinkId)]
    fn set_sink_id(this: &WithSink, id: &str) -> Result<Promise, JsValue>;
}

/// What's open.
#[derive(Default)]
struct Sound {
    context: Option<AudioContext>,
    /// Which speakers it plays on.
    speakers: Option<String>,
    player: Option<AudioWorkletNode>,
    recorder: Option<Recorder>,
    wanted: Wanted,
    /// Hears what's wrong, or that nothing is.
    trouble: Option<Rc<dyn Fn(String)>>,
    told: String,
}

/// The microphone while it's on.
struct Recorder {
    /// Which one it is, as it was asked for.
    of: Option<String>,
    stream: MediaStream,
    source: AudioNode,
    node: AudioWorkletNode,
    /// Its own, where a microphone can't be in one with the speakers.
    context: Option<AudioContext>,
}

impl Recorder {
    fn is_live(&self) -> bool {
        let tracks = self.stream.get_audio_tracks();
        let is_live = |track: JsValue| {
            track.unchecked_into::<MediaStreamTrack>().ready_state()
                == web_sys::MediaStreamTrackState::Live
        };
        tracks.iter().any(is_live)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        for track in self.stream.get_tracks().iter() {
            track.unchecked_into::<MediaStreamTrack>().stop();
        }
        let _ = self.source.disconnect();
        end(&self.node);
        if let Some(context) = &self.context {
            let _ = context.close();
        }
    }
}

thread_local! {
    static SOUND: RefCell<Sound> = RefCell::default();
    static CHANGED: Rc<Notify> = Rc::new(Notify::new());
}

fn changed() -> Rc<Notify> {
    CHANGED.with(Clone::clone)
}

/// Opens and closes what's needed from now on. `trouble` hears what's wrong with it, or that
/// nothing is anymore.
pub fn start(trouble: impl Fn(String) + 'static) {
    SOUND.with_borrow_mut(|sound| sound.trouble = Some(Rc::new(trouble)));
    spawn_local(async {
        let changed = changed();
        loop {
            let trouble = adjust().await.err().unwrap_or_default();
            let works = trouble.is_empty();
            tell(trouble);
            match works {
                true => changed.notified().await,
                false => drop(timeout(RETRY, changed.notified()).await),
            }
        }
    });
}

/// Hears what may make a difference: that the user does something on the page, for browsers let
/// none make a sound before that, and that a device is there or gone.
pub fn listen() {
    for name in ["pointerup", "keydown", "touchend"] {
        page::hear(&page::window(), name, |_: Event| wake());
    }
    if let Some(devices) = media() {
        page::hear(&devices, "devicechange", |_: Event| changed().notify_one());
    }
}

fn wake() {
    let contexts = SOUND.with_borrow(|sound| {
        let own = sound.recorder.as_ref().and_then(|it| it.context.clone());
        [sound.context.clone(), own]
    });
    for context in contexts.into_iter().flatten() {
        // (On iPhones, another app that plays something interrupts it, which has no name here.)
        if context.state() != AudioContextState::Running
            && let Ok(resumed) = context.resume()
        {
            spawn_local(async move {
                if JsFuture::from(resumed).await.is_ok() {
                    changed().notify_one();
                }
            });
        }
    }
}

/// The worker needs something else.
pub fn want(wanted: Wanted) {
    SOUND.with_borrow_mut(|sound| sound.wanted = wanted);
    changed().notify_one();
}

fn tell(trouble: String) {
    let tell = SOUND.with_borrow_mut(|sound| {
        let is_news = sound.told != trouble;
        sound.told.clone_from(&trouble);
        sound.trouble.clone().filter(|_| is_news)
    });
    if let Some(tell) = tell {
        tell(trouble);
    }
}

fn media() -> Option<MediaDevices> {
    // (There are none on pages that aren't encrypted.)
    let navigator = page::window().navigator();
    navigator
        .media_devices()
        .ok()
        .filter(|it| !it.is_undefined())
}

pub async fn devices() -> Vec<MediaDeviceInfo> {
    let all = media().and_then(|media| media.enumerate_devices().ok());
    let Some(all) = all else { return Vec::new() };
    let all = JsFuture::from(all).await.map(|all| Array::from(&all));
    all.map_or_else(
        |_| Vec::new(),
        |all| all.iter().map(JsCast::unchecked_into).collect(),
    )
}

pub fn can_choose_speakers() -> bool {
    let context = Reflect::get(&page::window(), &"AudioContext".into());
    let kind = context.and_then(|context| Reflect::get(&context, &"prototype".into()));
    kind.is_ok_and(|kind| page::has(&kind, "setSinkId"))
}

/// Opens what's needed, and closes what isn't. Or says what's wrong.
async fn adjust() -> Result<(), String> {
    let wanted = SOUND.with_borrow(|sound| sound.wanted.clone());
    if !wanted.plays
        && let Some(player) = SOUND.with_borrow_mut(|sound| sound.player.take())
    {
        end(&player);
    }
    let old = SOUND.with_borrow_mut(|sound| {
        sound.recorder.take_if(|recorder| {
            !wanted.hears || recorder.of != wanted.audio.microphone || !recorder.is_live()
        })
    });
    drop(old);
    if !wanted.plays && !wanted.hears {
        return Ok(());
    }

    let context = context(wanted.audio.speakers.as_deref()).await?;
    if wanted.plays && SOUND.with_borrow(|sound| sound.player.is_none()) {
        let about = AudioWorkletNodeOptions::new();
        about.set_number_of_inputs(0);
        about.set_output_channel_count(&Array::of1(&2.into()));
        let player = AudioWorkletNode::new_with_options(&context, "koeyo-speakers", &about)
            .map_err(|e| format!("The speakers can't be used: {}.", said(&e)))?;
        let _ = player.connect_with_audio_node(&context.destination());
        lead(&player, &Order::Speakers);
        SOUND.with_borrow_mut(|sound| sound.player = Some(player));
    }
    if wanted.hears && SOUND.with_borrow(|sound| sound.recorder.is_none()) {
        let recorder = record(&context, wanted.audio.microphone.clone()).await;
        let recorder = recorder.map_err(|why| format!("{why} Nobody can hear you."))?;
        let rate = recorder.context.as_ref().unwrap_or(&context).sample_rate() as u32;
        // (The user may have changed their mind while the browser asked them.)
        let is_wanted = SOUND.with_borrow(|sound| {
            sound.wanted.hears && sound.wanted.audio.microphone == wanted.audio.microphone
        });
        if is_wanted {
            lead(&recorder.node, &Order::Microphone { rate });
            SOUND.with_borrow_mut(|sound| sound.recorder = Some(recorder));
        }
    }
    match context.state() {
        AudioContextState::Running => Ok(()),
        _ => Err(WAITS.into()),
    }
}

/// Where everything is played, which is there from the first time on.
async fn context(speakers: Option<&str>) -> Result<AudioContext, String> {
    let there = SOUND.with_borrow(|sound| sound.context.clone());
    let context = match there {
        Some(there) => there,
        None => {
            let about = AudioContextOptions::new();
            about.set_sample_rate(RATE as f32);
            let new = AudioContext::new_with_context_options(&about)
                .map_err(|e| format!("There are no speakers: {}.", said(&e)))?;
            load(&new).await?;
            SOUND.with_borrow_mut(|sound| sound.context.get_or_insert(new).clone())
        }
    };
    if context.state() != AudioContextState::Running
        && let Ok(resumed) = context.resume()
    {
        // (If the user has to do something first, this may take as long as they like.)
        let _ = timeout(STARTED, JsFuture::from(resumed)).await;
    }
    let is_set = SOUND.with_borrow(|sound| sound.speakers.as_deref() == speakers);
    if !is_set && page::has(&context, "setSinkId") {
        let set = context.unchecked_ref::<WithSink>();
        let set = set.set_sink_id(speakers.unwrap_or_default());
        let set = match set {
            Ok(set) => JsFuture::from(set).await.map(drop),
            Err(e) => Err(e),
        };
        set.map_err(|_| "The speakers you chose aren't connected.".to_owned())?;
        SOUND.with_borrow_mut(|sound| sound.speakers = speakers.map(str::to_owned));
    }
    Ok(context)
}

/// Has it know what's in `sound.js`.
async fn load(context: &AudioContext) -> Result<(), String> {
    let wrong = |e: JsValue| format!("This browser can't play sound: {}.", said(&e));
    let loaded = context
        .audio_worklet()
        .and_then(|it| it.add_module(&page::file(SCRIPT)));
    JsFuture::from(loaded.map_err(wrong)?)
        .await
        .map_err(wrong)?;
    Ok(())
}

/// Turns the microphone on: the one with that id, or the system's choice.
async fn record(context: &AudioContext, id: Option<String>) -> Result<Recorder, String> {
    let media = media().ok_or("This page can't use a microphone: it isn't encrypted.")?;
    let how = Object::new();
    let set = |name: &str, value: JsValue| drop(Reflect::set(&how, &name.into(), &value));
    if let Some(id) = &id {
        let exact = Object::new();
        let _ = Reflect::set(&exact, &"exact".into(), &id.into());
        set("deviceId", exact.into());
    }
    // koeyo does the rest, as everywhere: how loud it is, and what's noise. But it can't know
    // what else the speakers play.
    set("echoCancellation", true.into());
    set("noiseSuppression", false.into());
    set("autoGainControl", false.into());
    set("channelCount", 1.into());
    let about = MediaStreamConstraints::new();
    about.set_audio(&how);
    let stream = media.get_user_media_with_constraints(&about);
    let stream = match stream {
        Ok(stream) => JsFuture::from(stream).await,
        Err(e) => Err(e),
    };
    let stream: MediaStream = stream
        .map_err(|e| {
            let name = Reflect::get(&e, &"name".into()).ok();
            match name.and_then(|name| name.as_string()).as_deref() {
                Some("NotAllowedError" | "SecurityError") => {
                    "Your browser doesn't let koeyo use the microphone: see its settings for \
                     this page."
                        .into()
                }
                Some("OverconstrainedError") => "The microphone you chose isn't connected.".into(),
                Some("NotFoundError") => "There's no microphone.".into(),
                _ => format!("The microphone can't be used: {}.", said(&e)),
            }
        })?
        .unchecked_into();
    let wrong = |e: JsValue| format!("The microphone can't be used: {}.", said(&e));
    // (Some browsers don't have a microphone be in one that has other samples per second.)
    let (source, own) = match context.create_media_stream_source(&stream) {
        Ok(source) => (source, None),
        Err(e) => {
            debug!("the microphone needs a context of its own: {}", said(&e));
            let own = AudioContext::new().map_err(wrong)?;
            load(&own).await?;
            let source = own.create_media_stream_source(&stream).map_err(wrong)?;
            (source, Some(own))
        }
    };
    let context = own.as_ref().unwrap_or(context);
    let about = AudioWorkletNodeOptions::new();
    about.set_number_of_outputs(0);
    let node = AudioWorkletNode::new_with_options(context, "koeyo-microphone", &about);
    let node = node.map_err(wrong)?;
    source.connect_with_audio_node(&node).map_err(wrong)?;
    // It ends by itself when it's unplugged, or the user takes it from the page.
    for track in stream.get_audio_tracks().iter() {
        let track: MediaStreamTrack = track.unchecked_into();
        page::hear(&track, "ended", |_: Event| changed().notify_one());
    }
    Ok(Recorder {
        of: id,
        stream,
        source: source.unchecked_into(),
        node,
        context: own,
    })
}

/// Makes a way between what runs on the browser's thread for sound and the worker.
fn lead(node: &AudioWorkletNode, order: &Order) {
    let way = MessageChannel::new().expect("browsers have channels");
    let (here, there) = (way.port1(), way.port2());
    if let Ok(port) = node.port() {
        let _ = port.post_message_with_transferable(&here, &Array::of1(&here));
    }
    network::tell(Letter::new(order).with(there));
}

/// It has nothing to do anymore, which it says, for the browser to let go of it.
fn end(node: &AudioWorkletNode) {
    if let Ok(port) = node.port() {
        let _ = port.post_message(&JsValue::NULL);
    }
    let _ = node.disconnect();
}

/// Plays something short, multiplied with `level`.
pub fn play_once(sound: Vec<f32>, level: f32, speakers: Option<String>) {
    spawn_local(async move {
        if let Err(why) = play_now(sound, level, speakers).await {
            debug!("no chime: {why}");
        }
    });
}

async fn play_now(sound: Vec<f32>, level: f32, speakers: Option<String>) -> Result<(), String> {
    let context = context(speakers.as_deref()).await?;
    if context.state() != AudioContextState::Running {
        return Err("the browser waits for the user".into());
    }
    let wrong = |e: JsValue| said(&e);
    let sound: Vec<f32> = sound.into_iter().map(|sample| sample * level).collect();
    let buffer = context.create_buffer(1, sound.len() as u32, RATE as f32);
    let buffer = buffer.map_err(wrong)?;
    buffer.copy_to_channel(&sound, 0).map_err(wrong)?;
    let source = context.create_buffer_source().map_err(wrong)?;
    source.set_buffer(Some(&buffer));
    source
        .connect_with_audio_node(&context.destination())
        .map_err(wrong)?;
    source.start().map_err(wrong)?;
    Ok(())
}
