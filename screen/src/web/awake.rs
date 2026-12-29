//! Keeping the screen on while there's something to see: phones would turn it off after half a
//! minute.

use std::{cell::RefCell, rc::Rc};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{WakeLockSentinel, WakeLockType};

/// Keeps the screen on while it's told to. (Not all browsers can.)
#[derive(Default)]
pub struct Awake {
    held: Rc<RefCell<Held>>,
}

#[derive(Default)]
struct Held {
    wanted: bool,
    /// The browser is being asked.
    asks: bool,
    lock: Option<WakeLockSentinel>,
}

impl Awake {
    /// To be told again now and then: the browser lets go of it when the page is out of sight.
    pub fn keep(&self, wanted: bool) {
        let mut held = self.held.borrow_mut();
        held.wanted = wanted;
        if !wanted {
            held.let_go();
            return;
        }
        let is_held = held.lock.as_ref().is_some_and(|lock| !lock.released());
        let Some(window) = web_sys::window().filter(|_| !is_held && !held.asks) else {
            return;
        };
        let is_seen = window.document().is_some_and(|document| !document.hidden());
        let can = js_sys::Reflect::has(&window.navigator(), &"wakeLock".into()).unwrap_or(false);
        if !is_seen || !can {
            return;
        }
        held.asks = true;
        let asked = window.navigator().wake_lock().request(WakeLockType::Screen);
        let held = self.held.clone();
        spawn_local(async move {
            let lock = JsFuture::from(asked).await.ok();
            let mut held = held.borrow_mut();
            (held.asks, held.lock) = (false, lock);
            if !held.wanted {
                held.let_go();
            }
        });
    }
}

impl Held {
    fn let_go(&mut self) {
        if let Some(lock) = self.lock.take() {
            let _ = lock.release();
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.keep(false);
    }
}
