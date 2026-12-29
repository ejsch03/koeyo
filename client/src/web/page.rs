//! The page that koeyo is on: short ways to what browsers have.

use js_sys::{Function, Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue, closure::Closure, convert::FromWasmAbi};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AddEventListenerOptions, Document, EventTarget, HtmlElement, RequestCache, RequestInit,
    Response, Window,
};

/// The page's window. (There's none in a worker.)
pub fn window() -> Window {
    web_sys::window().expect("this is the page's own thread")
}

pub fn document() -> Document {
    window().document().expect("the page is there")
}

/// The part of the page with this id. `index.html` has all of them.
pub fn part<T: JsCast>(id: &str) -> T {
    let part = document().get_element_by_id(id).map(JsCast::dyn_into);
    match part {
        Some(Ok(part)) => part,
        _ => panic!("index.html has {id}"),
    }
}

/// Where one of the files is that only this build of koeyo has. (Each has a folder of its own on the
/// website, so that no browser mixes up what's of two. The page says which is this one's.)
pub fn file(name: &str) -> String {
    let page = document().document_element();
    let folder = page.and_then(|page| page.get_attribute("data-files"));
    folder.unwrap_or_default() + name
}

/// Has something heard for as long as the page is there. What hears it can keep the browser from
/// doing what it usually does.
pub fn hear<E: FromWasmAbi + 'static>(
    from: &EventTarget,
    name: &str,
    hears: impl FnMut(E) + 'static,
) {
    let hears = Closure::<dyn FnMut(E)>::new(hears).into_js_value();
    let how = AddEventListenerOptions::new();
    how.set_passive(false);
    let hears: &Function = hears.unchecked_ref();
    from.add_event_listener_with_callback_and_add_event_listener_options(name, hears, &how)
        .expect("everything on a page can be listened to");
}

/// Does something later, but soon: after what's done now.
pub fn after(ms: i32, then: impl FnOnce() + 'static) -> i32 {
    let then = Closure::once_into_js(then);
    window()
        .set_timeout_with_callback_and_timeout_and_arguments_0(then.unchecked_ref(), ms)
        .unwrap_or_default()
}

pub fn style(of: &HtmlElement, name: &str, value: &str) {
    // (What a browser doesn't know, it leaves out.)
    let _ = of.style().set_property(name, value);
}

/// Whether the browser has this.
pub fn has(of: &JsValue, name: &str) -> bool {
    Reflect::has(of, &name.into()).unwrap_or(false)
}

/// What went wrong, in the browser's words.
pub fn said(error: &JsValue) -> String {
    let message = Reflect::get(error, &"message".into()).ok();
    let message = message.and_then(|message| message.as_string());
    message
        .filter(|message| !message.is_empty())
        .or_else(|| error.as_string())
        .unwrap_or_else(|| format!("{error:?}"))
}

/// Whether it's one of Apple's: shortcuts are with another key there.
pub fn is_apple() -> bool {
    let agent = window().navigator().user_agent().unwrap_or_default();
    ["Mac", "iPhone", "iPad"]
        .iter()
        .any(|name| agent.contains(name))
}

/// Whether it's used with fingers, first of all: a phone or a tablet.
pub fn is_touched() -> bool {
    let coarse = window().match_media("(pointer: coarse)").ok().flatten();
    coarse.is_some_and(|coarse| coarse.matches())
}

/// Goes on with whatever a promise is for, and doesn't mind if that doesn't work.
pub fn whatever_comes_of(promise: Promise) {
    wasm_bindgen_futures::spawn_local(async move {
        let _ = JsFuture::from(promise).await;
    });
}

/// koeyo is there: what showed until then goes.
pub fn is_ready() {
    let _ = part::<HtmlElement>("koeyo").focus();
    part::<HtmlElement>("starting").remove();
}

/// koeyo isn't going to be there, for this reason.
pub fn fail(why: &str) {
    if let Some(says) = document().get_element_by_id("says") {
        says.set_text_content(Some(&format!("koeyo can't start here: {why}.")));
        let _ = says.set_attribute("data-done", "");
    }
}

/// What's at an address on this website, as it is now, if that's text.
pub async fn read(address: &str) -> Option<String> {
    let how = RequestInit::new();
    how.set_cache(RequestCache::NoStore);
    let answer = window().fetch_with_str_and_init(address, &how);
    let answer: Response = JsFuture::from(answer).await.ok()?.dyn_into().ok()?;
    let text = answer.text().ok().filter(|_| answer.ok())?;
    JsFuture::from(text).await.ok()?.as_string()
}

/// The page's own colors, as `0xrrggbb`: what's above it, on phones, and what's behind it.
pub fn set_colors(above: u32, behind: u32, light: bool) {
    let above = format!("#{above:06x}");
    if let Ok(Some(color)) = document().query_selector("meta[name=theme-color]") {
        let _ = color.set_attribute("content", &above);
    }
    if let Some(page) = document().document_element() {
        let page: HtmlElement = page.unchecked_into();
        style(&page, "background-color", &format!("#{behind:06x}"));
        // (Such as the browser's own menus.)
        style(&page, "color-scheme", if light { "light" } else { "dark" });
    }
}
