//! What's shared from a browser: whatever the user chose when it asked them. The page has the
//! browser ask, and hands what comes of it to the worker that has the connection. Both know it by
//! the same number.

use super::said;
pub use crate::kinds::capture::Target;
use anyhow::{Result, anyhow, bail};
use js_sys::{Object, Promise, Reflect};
use koeyo_common::time::{Duration, timeout};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::Arc,
};
use tokio::sync::Notify;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    MediaStream, MediaStreamTrack, ReadableStream, ReadableStreamDefaultReader, VideoFrame,
};

/// Wakes what shares.
#[derive(Clone, Default)]
pub struct Waker(Arc<Notify>);

impl Waker {
    pub fn wake(&self) {
        self.0.notify_one();
    }

    /// Waits until it's woken, but not for longer than this.
    pub async fn wait(&self, at_most: Duration) {
        let _ = timeout(at_most, self.0.notified()).await;
    }
}

thread_local! {
    /// On the page: what the user chose.
    static CHOSEN: RefCell<HashMap<Target, MediaStream>> = RefCell::default();
    /// In the worker: what of it wasn't taken yet.
    static HANDED: RefCell<HashMap<Target, Handed>> = RefCell::default();
}

/// What the page hands over: pictures, and sound if there's any.
pub struct Handed {
    pub pictures: Option<JsValue>,
    pub sound: Option<JsValue>,
}

/// What the user chose.
pub struct Chosen {
    pub target: Target,
    /// What others see it called.
    pub title: &'static str,
    /// For the worker, which has to [`keep`] it.
    pub handed: Handed,
    /// Why there's no sound with it, if there was to be some and that's worth a word.
    pub silent: Option<&'static str>,
}

/// Keeps what the page handed over.
pub fn keep(target: Target, handed: Handed) {
    HANDED.with_borrow_mut(|all| all.insert(target, handed));
}

/// Takes the pictures of that, or the sound: each can only be read by one.
fn take(target: Target, what: impl FnOnce(&mut Handed) -> Option<JsValue>) -> Option<JsValue> {
    HANDED.with_borrow_mut(|all| all.get_mut(&target).and_then(what))
}

/// Whether anything can be shared from here at all. (On phones, no browser lets pages do that.)
pub fn is_possible() -> bool {
    let has = |of: &JsValue, name: &str| Reflect::has(of, &name.into()).unwrap_or(false);
    let Some(window) = web_sys::window() else {
        return false;
    };
    let devices = window.navigator().media_devices();
    devices.is_ok_and(|devices| has(&devices, "getDisplayMedia")) && has(&window, "VideoEncoder")
}

/// Has the browser ask the user what to share, and waits until they chose. `None` if they'd rather
/// not. `ended` hears of it if they have the browser end it later. (This has to be called while
/// something that the user does is seen to: no browser asks otherwise.)
pub fn ask(
    fps: u32,
    with_sound: bool,
    ended: impl FnOnce(Target) + 'static,
) -> impl Future<Output = Result<Option<Chosen>>> {
    let asked = asked(fps, with_sound);
    async move {
        let answer = JsFuture::from(asked?).await;
        let stream = match answer {
            Ok(stream) => stream.unchecked_into::<MediaStream>(),
            // (That's also how it says that they'd rather not.)
            Err(e) if name(&e) == "NotAllowedError" => return Ok(None),
            Err(e) => return Err(said(&e)),
        };
        chosen(stream, with_sound, ended).map(Some)
    }
}

fn name(of: &JsValue) -> String {
    let name = Reflect::get(of, &"name".into()).ok();
    name.and_then(|name| name.as_string()).unwrap_or_default()
}

/// A plain object.
fn object(entries: &[(&str, JsValue)]) -> Object {
    let object = Object::new();
    for (name, value) in entries {
        let _ = Reflect::set(&object, &(*name).into(), value);
    }
    object
}

fn asked(fps: u32, with_sound: bool) -> Result<Promise> {
    let devices = web_sys::window().map(|window| window.navigator().media_devices());
    let Some(Ok(devices)) = devices else {
        bail!("this browser doesn't share screens");
    };
    let rate = object(&[("ideal", fps.into()), ("max", fps.into())]);
    let pictures = object(&[("frameRate", rate.into())]);
    // As it's played, without what's meant for voices. Nor are those who watch to hear themselves.
    let sound = match with_sound {
        true => object(&[
            ("echoCancellation", false.into()),
            ("noiseSuppression", false.into()),
            ("autoGainControl", false.into()),
            ("restrictOwnAudio", true.into()),
        ])
        .into(),
        false => JsValue::FALSE,
    };
    let how = object(&[
        ("video", pictures.into()),
        ("audio", sound),
        ("systemAudio", "include".into()),
        ("windowAudio", "window".into()),
        ("surfaceSwitching", "include".into()),
        ("selfBrowserSurface", "exclude".into()),
        ("monitorTypeSurfaces", "include".into()),
    ]);
    let asks = Reflect::get(&devices, &"getDisplayMedia".into());
    let asks = asks
        .ok()
        .and_then(|asks| asks.dyn_into::<js_sys::Function>().ok());
    let Some(asks) = asks else {
        bail!("this browser doesn't share screens");
    };
    let asked = asks.call1(&devices, &how).map_err(|e| said(&e))?;
    asked
        .dyn_into()
        .map_err(|_| anyhow!("this browser doesn't share screens"))
}

/// Whether the browser leaves out what this page plays when it records all that's played.
fn leaves_out_own_sound() -> bool {
    let devices = web_sys::window().map(|window| window.navigator().media_devices());
    let Some(Ok(devices)) = devices else {
        return false;
    };
    let known = devices.get_supported_constraints();
    Reflect::get(&known, &"restrictOwnAudio".into()).is_ok_and(|known| known.is_truthy())
}

fn chosen(
    stream: MediaStream,
    with_sound: bool,
    ended: impl FnOnce(Target) + 'static,
) -> Result<Chosen> {
    thread_local! {
        static NEXT: Cell<isize> = const { Cell::new(1) };
    }
    let number = NEXT.replace(NEXT.get() + 1);
    let track = |tracks: js_sys::Array| {
        let track = tracks.iter().next();
        track.map(JsCast::unchecked_into::<MediaStreamTrack>)
    };
    let Some(pictures) = track(stream.get_video_tracks()) else {
        bail!("there are no pictures of it");
    };
    let settings = pictures.get_settings();
    let surface = Reflect::get(&settings, &"displaySurface".into()).ok();
    let surface = surface.and_then(|surface| surface.as_string());
    let (target, title) = match surface.as_deref() {
        Some("monitor") => (Target::Screen(number), "a screen"),
        Some("browser") => (Target::Window(number), "a tab"),
        Some("window") => (Target::Window(number), "a window"),
        _ => (Target::Screen(number), "their screen"),
    };
    let mut sound = track(stream.get_audio_tracks());
    let mut silent = None;
    if let Some(track) = &sound
        && matches!(target, Target::Screen(_))
        && !leaves_out_own_sound()
    {
        track.stop();
        sound = None;
        silent = Some(
            "It's shared without sound: with this browser, everyone would hear themselves. \
             (The sound of a tab can be shared.)",
        );
    } else if sound.is_none() && with_sound {
        silent = Some("It's shared without sound: your browser has none of that.");
    }
    let handed = Handed {
        pictures: Some(readable(&pictures)?),
        sound: sound.as_ref().map(readable).transpose()?,
    };
    let once = Cell::new(Some(ended));
    let ended = Closure::<dyn FnMut()>::new(move || {
        if let Some(ended) = once.take() {
            ended(target);
        }
    });
    pictures.set_onended(Some(ended.into_js_value().unchecked_ref()));
    CHOSEN.with_borrow_mut(|all| all.insert(target, stream));
    Ok(Chosen {
        target,
        title,
        handed,
        silent,
    })
}

/// What the worker can read a track from. It's the page that makes one of it, in most browsers;
/// Safari lets workers do that, which get the track itself then.
fn readable(track: &MediaStreamTrack) -> Result<JsValue> {
    match processed(track) {
        Some(readable) => readable,
        None => Ok(track.into()),
    }
}

/// What a track can be read from, if it can be done here.
fn processed(track: &JsValue) -> Option<Result<JsValue>> {
    let processor = Reflect::get(&js_sys::global(), &"MediaStreamTrackProcessor".into());
    let processor = processor.ok()?.dyn_into::<js_sys::Function>().ok()?;
    // (Only the newest is of any use.)
    let how = object(&[("track", track.clone()), ("maxBufferSize", 1.into())]);
    let made = Reflect::construct(&processor, &js_sys::Array::of1(&how));
    let readable = made.and_then(|made| Reflect::get(&made, &"readable".into()));
    Some(readable.map_err(|e| said(&e)))
}

/// What reads one of those, in the worker.
fn reader(of: JsValue) -> Result<ReadableStreamDefaultReader> {
    let stream = match of.dyn_into::<ReadableStream>() {
        Ok(stream) => stream,
        Err(track) => match processed(&track) {
            Some(readable) => readable?.unchecked_into(),
            None => bail!("this browser doesn't let koeyo read what's shared"),
        },
    };
    Ok(stream.get_reader().unchecked_into())
}

impl Target {
    /// No page may move the mouse, or type.
    pub const fn can_be_controlled(self) -> bool {
        false
    }

    /// Lets go of it: the browser stops telling the user that it's shared.
    pub fn end(self) {
        HANDED.with_borrow_mut(|all| all.remove(&self));
        let chosen = CHOSEN.with_borrow_mut(|all| all.remove(&self));
        for track in chosen
            .iter()
            .flat_map(|stream| stream.get_tracks().to_vec())
        {
            let track = track.unchecked_into::<MediaStreamTrack>();
            track.set_onended(None);
            track.stop();
        }
    }
}

/// Reads what comes of something that's shared, one after the other, until this is dropped.
pub struct Reading {
    reader: ReadableStreamDefaultReader,
    ended: Rc<Cell<bool>>,
    /// While nobody wants any.
    rests: Rc<Cell<bool>>,
    goes_on: Rc<Notify>,
}

impl Reading {
    fn start(of: JsValue, mut takes: impl FnMut(Option<JsValue>) + 'static) -> Result<Self> {
        let reader = reader(of)?;
        let ended = Rc::new(Cell::new(false));
        let (rests, goes_on) = (Rc::<Cell<bool>>::default(), Rc::<Notify>::default());
        let (reads, over) = (reader.clone(), ended.clone());
        let (rest, awake) = (rests.clone(), goes_on.clone());
        spawn_local(async move {
            while !over.get() {
                if rest.get() {
                    awake.notified().await;
                    continue;
                }
                let read = JsFuture::from(reads.read()).await.ok();
                let next = read.filter(|read| {
                    let done = Reflect::get(read, &"done".into());
                    done.is_ok_and(|done| !done.is_truthy())
                });
                let next = next.and_then(|read| Reflect::get(&read, &"value".into()).ok());
                let was_last = next.is_none();
                if over.get() {
                    close(next.as_ref());
                    return;
                }
                takes(next);
                if was_last {
                    return over.set(true);
                }
            }
        });
        Ok(Self {
            reader,
            ended,
            rests,
            goes_on,
        })
    }

    /// Reads nothing until it's to go on.
    fn rest(&self, rests: bool) {
        self.rests.set(rests);
        self.goes_on.notify_one();
    }

    /// The sound of something that's shared.
    pub fn sound(target: Target, takes: impl FnMut(Option<JsValue>) + 'static) -> Result<Self> {
        match take(target, |handed| handed.sound.take()) {
            Some(sound) => Self::start(sound, takes),
            None => bail!("there's no sound of it"),
        }
    }
}

/// Gives back what the browser keeps for it: there are only a few.
fn close(of: Option<&JsValue>) {
    let close = of.and_then(|it| Reflect::get(it, &"close".into()).ok());
    if let Some(close) = close.and_then(|close| close.dyn_into::<js_sys::Function>().ok()) {
        let _ = close.call0(of.unwrap_or(&JsValue::UNDEFINED));
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        if !self.ended.replace(true) {
            drop(self.reader.cancel());
        }
        self.goes_on.notify_one();
    }
}

/// The pictures of something that's shared.
pub struct Capture {
    newest: Rc<RefCell<Option<Picture>>>,
    reading: Reading,
}

/// A picture that the browser gave, for as long as it's needed.
pub struct Picture(pub VideoFrame);

impl Picture {
    pub fn size(&self) -> (u32, u32) {
        (self.0.display_width(), self.0.display_height())
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Capture {
    /// Wakes that when there's a new one.
    pub fn new(target: Target, waker: &Waker) -> Result<Self> {
        let Some(pictures) = take(target, |handed| handed.pictures.take()) else {
            bail!("it isn't shared anymore");
        };
        let newest = Rc::<RefCell<Option<Picture>>>::default();
        let (to, waker) = (newest.clone(), waker.clone());
        let reading = Reading::start(pictures, move |picture| {
            if let Some(picture) = picture {
                *to.borrow_mut() = Some(Picture(picture.unchecked_into()));
            }
            waker.wake();
        })?;
        Ok(Self { newest, reading })
    }

    /// The newest picture, if there's one that wasn't taken.
    pub fn take(&self) -> Option<Picture> {
        self.newest.borrow_mut().take()
    }

    /// Takes none until it's to go on, as nobody watches. (The last one is there then.)
    pub fn rest(&self, rests: bool) {
        self.reading.rest(rests);
    }

    pub fn has_ended(&self) -> bool {
        self.reading.ended.get()
    }
}
