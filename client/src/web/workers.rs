//! Workers: this same program once more, beside the page. They have nothing in common with it,
//! so what they're told and what they say goes back and forth in [`Letter`]s.

use super::page;
use js_sys::{Array, Object, Uint8Array};
use serde::{Serialize, de::DeserializeOwned};
use std::{cell::RefCell, rc::Rc};
use tracing::error;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    DedicatedWorkerGlobalScope, ErrorEvent, MessageEvent, Response, WorkerOptions, WorkerType,
};

/// What starts a worker: a few lines that start this program there.
const SCRIPT: &str = "worker.js";

/// Something for the other side: what's to be done, and what only the browser itself can hand
/// over, such as a canvas. (Nobody has that anymore on this side.) Bytes are such things, too:
/// they're handed over without being copied.
pub struct Letter {
    said: Vec<u8>,
    pub things: Vec<JsValue>,
}

impl Letter {
    pub fn new(said: &impl Serialize) -> Self {
        Self {
            said: postcard::to_stdvec(said).expect("whatever koeyo says can be written down"),
            things: Vec::new(),
        }
    }

    pub fn with(mut self, thing: impl Into<JsValue>) -> Self {
        self.things.push(thing.into());
        self
    }

    pub fn with_bytes(self, bytes: &[u8]) -> Self {
        self.with(Uint8Array::from(bytes).buffer())
    }

    /// What was said in it.
    pub fn read<T: DeserializeOwned>(&self) -> Option<T> {
        // (Both sides are the same program.)
        postcard::from_bytes(&self.said)
            .inspect_err(|e| error!("a letter makes no sense: {e}"))
            .ok()
    }

    /// The bytes that came with it, if that's what did.
    pub fn bytes(&self) -> Vec<u8> {
        let bytes = self.things.first();
        bytes.map_or_else(Vec::new, |bytes| Uint8Array::new(bytes).to_vec())
    }

    /// As it's sent: itself, and what of it is handed over.
    fn pack(self) -> (Array, Array) {
        let said = Uint8Array::from(&self.said[..]).buffer();
        let all: Array = [said.into()].into_iter().chain(self.things).collect();
        let handed = all.slice(0, all.length());
        (all, handed)
    }

    fn unpack(event: &MessageEvent) -> Option<Self> {
        let all: Array = event.data().dyn_into().ok()?;
        let mut things = all.iter();
        Some(Self {
            said: Uint8Array::new(&things.next()?).to_vec(),
            things: things.collect(),
        })
    }
}

/// A worker that the page started.
pub struct Worker {
    worker: web_sys::Worker,
    /// What it's to be told once it's ready, until it is.
    waiting: RefCell<Option<Vec<Letter>>>,
}

impl Worker {
    /// Starts one, by the name that tells it what to do (see [`super::main`]).
    pub fn start(name: &str, mut hears: impl FnMut(Letter) + 'static) -> Rc<Self> {
        let how = WorkerOptions::new();
        how.set_name(name);
        how.set_type(WorkerType::Module);
        let worker = web_sys::Worker::new_with_options(&page::file(SCRIPT), &how)
            .unwrap_or_else(|e| panic!("there are no workers: {}", page::said(&e)));
        let this = Rc::new(Self {
            worker,
            waiting: RefCell::new(Some(Vec::new())),
        });
        let on = this.clone();
        page::hear(&this.worker, "message", move |event: MessageEvent| {
            match Letter::unpack(&event) {
                Some(letter) => hears(letter),
                // (That's all that it says otherwise: that it's ready.)
                None => on.is_ready(),
            }
        });
        let its = name.to_owned();
        page::hear(&this.worker, "error", move |event: ErrorEvent| {
            error!("{its} crashed: {}", event.message());
        });
        // (The browser has made something of the program already, which is the same for both.)
        let _ = this.worker.post_message(&wasm_bindgen::module());
        this
    }

    pub fn send(&self, letter: Letter) {
        match &mut *self.waiting.borrow_mut() {
            Some(waiting) => waiting.push(letter),
            None => self.post(letter),
        }
    }

    fn is_ready(&self) {
        for letter in self.waiting.take().into_iter().flatten() {
            self.post(letter);
        }
    }

    fn post(&self, letter: Letter) {
        let (all, handed) = letter.pack();
        if let Err(e) = self.worker.post_message_with_transfer(&all, &handed) {
            error!("a worker can't be told something: {}", page::said(&e));
        }
    }
}

/// The worker itself, when that's what this is.
fn this() -> DedicatedWorkerGlobalScope {
    js_sys::global().unchecked_into()
}

/// What's in one of the files that only this build of koeyo has. (A worker's script is among them,
/// so that's where it looks for others.)
pub async fn read(name: &str) -> Result<Vec<u8>, JsValue> {
    let answer = JsFuture::from(this().fetch_with_str(name)).await?;
    let answer: Response = answer.unchecked_into();
    if !answer.ok() {
        return Err(format!("{name} isn't there ({})", answer.status()).into());
    }
    let bytes = JsFuture::from(answer.array_buffer()?).await?;
    Ok(Uint8Array::new(&bytes).to_vec())
}

/// Hears what the page tells this worker from now on.
pub fn listen(mut hears: impl FnMut(Letter) + 'static) {
    let hears = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        if let Some(letter) = Letter::unpack(&event) {
            hears(letter);
        }
    });
    this().set_onmessage(Some(hears.into_js_value().unchecked_ref()));
    // (Anything but a letter.)
    let _ = this().post_message(&Object::new());
}

/// Tells the page something.
pub fn answer(letter: Letter) {
    let (all, handed) = letter.pack();
    if let Err(e) = this().post_message_with_transfer(&all, &handed) {
        error!("the page can't be told something: {}", page::said(&e));
    }
}
