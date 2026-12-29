//! What browsers have for sharing and watching screens. The page only says what's to be shared and
//! where pictures show: the rest is done in the worker that has the connection, so that nothing
//! waits for what's drawn on the page.

mod awake;
pub mod capture;
pub mod control;
mod decoder;
pub mod encoder;
pub mod film;
pub mod share;
pub mod sound;
pub mod sources;
pub mod surface;
pub mod watch;

use js_sys::Reflect;
use wasm_bindgen::JsValue;

/// What went wrong, in the browser's words.
fn said(error: &JsValue) -> anyhow::Error {
    let message = Reflect::get(error, &"message".into()).ok();
    let message = message.and_then(|message| message.as_string());
    let message = message.filter(|message| !message.is_empty());
    anyhow::Error::msg(message.unwrap_or_else(|| format!("{error:?}")))
}
