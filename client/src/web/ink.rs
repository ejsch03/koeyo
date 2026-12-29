//! Who finds out what the parts of codes are: the helper (see [`crate::web::helper`]).

use super::{Code, Found, IDLE, Looker};
use crate::web::{
    helper::{self, Done, Job},
    workers::{self, Letter},
};
use koeyo_common::time::{Instant, sleep};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use wasm_bindgen_futures::spawn_local;

pub struct Looks;

impl Looks {
    pub fn start(found: Found) -> Self {
        helper::hear_codes(found);
        Self
    }

    pub fn at(&self, code: Code) {
        helper::tell(Letter::new(&Job::Code(code)));
    }
}

/// What the helper has for it.
pub struct Bench {
    looker: Rc<RefCell<Looker>>,
    last: Rc<Cell<Option<Instant>>>,
}

impl Bench {
    pub fn new() -> Self {
        Self {
            looker: Rc::new(RefCell::new(Looker::new())),
            last: Rc::default(),
        }
    }

    pub fn work(&self, code: Code) {
        let parts = self.looker.borrow_mut().look(&code);
        workers::answer(Letter::new(&Done::Code(code, parts)));
        let now = Instant::now();
        self.last.set(Some(now));
        let (looker, last) = (self.looker.clone(), self.last.clone());
        spawn_local(async move {
            sleep(IDLE).await;
            if last.get() == Some(now) {
                looker.borrow_mut().rest();
            }
        });
    }
}
