//! How many messages name the user: in the page's title, and on koeyo's icon, if the user has it
//! among their apps.

use super::web::{page, title};
use crate::AppWindow;
use std::cell::Cell;
use wasm_bindgen::{JsCast, prelude::wasm_bindgen};

thread_local! {
    static SHOWN: Cell<usize> = const { Cell::new(0) };
}

#[wasm_bindgen]
extern "C" {
    /// What only some browsers have.
    type WithBadge;

    #[wasm_bindgen(method, js_name = setAppBadge)]
    fn set_app_badge(this: &WithBadge, count: u32) -> js_sys::Promise;

    #[wasm_bindgen(method, js_name = clearAppBadge)]
    fn clear_app_badge(this: &WithBadge) -> js_sys::Promise;
}

/// Shows that so many messages name the user, or nothing if none does.
pub fn show(_window: &AppWindow, count: usize) {
    if SHOWN.replace(count) == count {
        return;
    }
    title::set_calls(count);
    let navigator = page::window().navigator();
    if page::has(&navigator, "setAppBadge") {
        let badge = navigator.unchecked_ref::<WithBadge>();
        let done = match count {
            0 => badge.clear_app_badge(),
            count => badge.set_app_badge(count.try_into().unwrap_or(u32::MAX)),
        };
        // (It may not be an app here. Then there's no badge.)
        page::whatever_comes_of(done);
    }
}
