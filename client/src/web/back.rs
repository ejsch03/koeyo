//! The button that phones have to go back. In a browser, it goes to the page before; here, it's to
//! close what lies over the rest first. So there's always one more page "before" this one, which is
//! this one as well.

use super::{
    page,
    platform::{Page, Told},
};
use std::rc::Rc;
use tracing::warn;
use wasm_bindgen::JsValue;
use web_sys::{Event, PopStateEvent};

pub fn listen(on: &Rc<Page>) {
    // (Browsers skip pages that weren't touched when the user goes back.)
    let mut is_there = false;
    page::hear(&page::window(), "pointerup", move |_: Event| {
        if !is_there && page::is_touched() {
            is_there = true;
            again();
        }
    });
    let on = on.clone();
    page::hear(&page::window(), "popstate", move |_: PopStateEvent| {
        on.tell(Told::Back);
        on.turn();
    });
}

/// There's a page before this one again.
pub fn again() {
    let history = page::window().history();
    if let Err(e) = history.and_then(|history| history.push_state(&JsValue::NULL, "")) {
        warn!("going back leaves the page: {}", page::said(&e));
    }
}

/// There was nothing to close: it's really the page before that the user goes to.
pub fn leave() {
    let _ = page::window().history().and_then(|history| history.back());
}
