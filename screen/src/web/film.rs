//! Plays a video that someone sent: the browser does all of it, in an element of its own that lies
//! on the page where it's told.

use super::said;
pub use crate::kinds::{film::State, surface::Area};
use anyhow::{Context as _, Result, anyhow, bail};
use js_sys::{Array, Function, Promise, Reflect, Uint8Array};
use std::time::Duration;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, BlobPropertyBag, Element, HtmlMediaElement, HtmlVideoElement, Url};

/// What's played.
pub struct Film {
    video: HtmlVideoElement,
    /// Where the browser finds what's played.
    address: String,
}

impl Film {
    /// Plays a file of that kind (what its name ends with, as `mp4`) on that part of the page, on
    /// these speakers or the system's. It doesn't show until it's [placed](Film::place).
    pub fn start(on: &Element, content: &[u8], kind: &str, speakers: Option<&str>) -> Result<Self> {
        let document = on.owner_document().context("there's no page")?;
        let video = document.create_element("video").map_err(|e| said(&e))?;
        let video: HtmlVideoElement = video.dyn_into().map_err(|_| anyhow!("no video"))?;
        let about = BlobPropertyBag::new();
        // (Most are what they say. Browsers look for themselves, too.)
        about.set_type(match kind {
            "webm" | "mkv" => "video/webm",
            "ogv" => "video/ogg",
            _ => "video/mp4",
        });
        let content = Array::of1(&Uint8Array::from(content));
        let blob = Blob::new_with_u8_array_sequence_and_options(&content, &about);
        let blob = blob.map_err(|e| said(&e))?;
        let address = Url::create_object_url_with_blob(&blob).map_err(|e| said(&e))?;
        let film = Self { video, address };
        film.show("display: none;");
        // (iPhones would show it in a player of their own otherwise.)
        let _ = film.video.set_attribute("playsinline", "");
        film.video.set_preload("auto");
        film.video.set_src(&film.address);
        on.append_child(&film.video).map_err(|e| said(&e))?;
        if let Some(speakers) = speakers {
            film.choose(speakers);
        }
        film.play();
        Ok(film)
    }

    /// Has it play on these speakers, if the browser can.
    fn choose(&self, speakers: &str) {
        let choose = Reflect::get(&self.video, &"setSinkId".into()).ok();
        let choose = choose.and_then(|choose| choose.dyn_into::<Function>().ok());
        let chosen = choose.map(|choose| choose.call1(&self.video, &speakers.into()));
        if let Some(Ok(chosen)) = chosen {
            whatever_comes_of(Promise::resolve(&chosen));
        }
    }

    fn show(&self, style: &str) {
        self.video.style().set_css_text(style);
    }

    /// Shows it there, once there's something to show.
    pub fn place(&self, area: Area) {
        if self.video.ready_state() < HtmlMediaElement::HAVE_CURRENT_DATA {
            return;
        }
        // (The page counts in its own pixels, which may be larger than the screen's.)
        let dots = web_sys::window().map_or(1.0, |window| window.device_pixel_ratio());
        let page = |length: i32| f64::from(length) / dots;
        self.show(&format!(
            "left: {}px; top: {}px; width: {}px; height: {}px;",
            page(area.x),
            page(area.y),
            page(area.width),
            page(area.height),
        ));
    }

    /// (Some browsers only let it when the user does something. It waits for them then.)
    pub fn play(&self) {
        if let Ok(playing) = self.video.play() {
            whatever_comes_of(playing);
        }
    }

    pub fn pause(&self) {
        let _ = self.video.pause();
    }

    pub fn seek(&self, to: Duration) {
        self.video.set_current_time(to.as_secs_f64());
    }

    /// From 0 to 1.
    pub fn set_volume(&self, volume: f32) {
        self.video.set_volume(volume.clamp(0.0, 1.0).into());
        // (iPhones only have the volume of all, but they can be silent.)
        self.video.set_muted(volume <= 0.0);
    }

    /// How it goes, or why it doesn't.
    pub fn state(&self) -> Result<State> {
        let video = &self.video;
        if let Some(e) = video.error() {
            match e.code() {
                web_sys::MediaError::MEDIA_ERR_SRC_NOT_SUPPORTED => {
                    bail!("this browser doesn't know its format")
                }
                _ => bail!("it's broken"),
            }
        }
        let is_ready = video.ready_state() >= HtmlMediaElement::HAVE_CURRENT_DATA;
        Ok(State {
            size: is_ready.then(|| (video.video_width(), video.video_height())),
            // (It isn't known of some that were recorded in a browser.)
            length: Duration::try_from_secs_f64(video.duration()).ok(),
            at: Duration::try_from_secs_f64(video.current_time()).unwrap_or_default(),
            plays: !video.paused() && !video.ended(),
        })
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        let _ = self.video.pause();
        self.video.remove();
        let _ = self.video.remove_attribute("src");
        // (What it has loaded goes once it's told to load nothing.)
        self.video.load();
        let _ = Url::revoke_object_url(&self.address);
    }
}

fn whatever_comes_of(promise: Promise) {
    wasm_bindgen_futures::spawn_local(async move {
        let _: Result<JsValue, JsValue> = JsFuture::from(promise).await;
    });
}
