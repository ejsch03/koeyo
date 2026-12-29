//! Who makes pictures as large as they show: the helper (see [`crate::web::helper`]).

use super::{Decoded, Movie, Pixels, Players, Still, What};
use crate::web::{
    helper::{self, Done as All, Job as Any},
    workers::{self, Letter},
};
use koeyo_common::time::{Duration, sleep};
use serde::{Deserialize, Serialize};
use slint::SharedPixelBuffer;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use tokio::sync::mpsc::UnboundedSender;
use wasm_bindgen_futures::spawn_local;

/// What there's to do. (The file comes with it.)
#[derive(Serialize, Deserialize)]
pub enum Job {
    Still {
        slot: usize,
        round: u32,
        size: (u32, u32),
    },
    Open {
        slot: usize,
        round: u32,
        size: (u32, u32),
    },
    Next(usize),
    Close(usize),
}

/// What came of it. (The pixels come with it.)
#[derive(Serialize, Deserialize)]
pub struct Done {
    slot: usize,
    round: u32,
    /// How large it is and whether it's see-through, if there's a picture.
    picture: Option<((u32, u32), bool)>,
    /// How long it shows, if it moves.
    delay: Option<Duration>,
}

pub struct Workers;

impl Workers {
    /// `decoded` takes what comes of it.
    pub fn start(decoded: UnboundedSender<Decoded>) -> Self {
        helper::hear_pictures(decoded);
        Self
    }

    pub fn decode(&self, still: Still) {
        let Still {
            slot,
            round,
            content,
            size,
        } = still;
        let job = Any::Picture(Job::Still { slot, round, size });
        helper::tell(Letter::new(&job).with_bytes(&content));
    }

    pub fn follow(&self, order: Movie) {
        helper::tell(match order {
            Movie::Open {
                slot,
                round,
                content,
                size,
            } => {
                let job = Any::Picture(Job::Open { slot, round, size });
                Letter::new(&job).with_bytes(&content)
            }
            Movie::Next(slot) => Letter::new(&Any::Picture(Job::Next(slot))),
            Movie::Close(slot) => Letter::new(&Any::Picture(Job::Close(slot))),
        });
    }
}

impl Done {
    /// With its pixels.
    pub fn unpack(self, bytes: &[u8]) -> Decoded {
        let Self {
            slot,
            round,
            picture,
            delay,
        } = self;
        let pixels = picture.map(|((width, height), clear)| match clear {
            true => Pixels::Clear(SharedPixelBuffer::clone_from_slice(bytes, width, height)),
            false => Pixels::Opaque(SharedPixelBuffer::clone_from_slice(bytes, width, height)),
        });
        let what = match (pixels, delay) {
            (Some(pixels), Some(delay)) => What::Next(pixels, delay),
            (Some(pixels), None) => What::Still(pixels),
            (None, _) => What::Only,
        };
        Decoded { slot, round, what }
    }
}

fn answer(done: Decoded) {
    let Decoded { slot, round, what } = done;
    let (pixels, delay) = match &what {
        What::Still(pixels) => (Some(pixels), None),
        What::Next(pixels, delay) => (Some(pixels), Some(*delay)),
        What::Only => (None, None),
    };
    let (picture, bytes) = match pixels {
        Some(Pixels::Opaque(pixels)) => (
            Some(((pixels.width(), pixels.height()), false)),
            pixels.as_bytes(),
        ),
        Some(Pixels::Clear(pixels)) => (
            Some(((pixels.width(), pixels.height()), true)),
            pixels.as_bytes(),
        ),
        None => (None, &[][..]),
    };
    let done = All::Picture(Done {
        slot,
        round,
        picture,
        delay,
    });
    workers::answer(Letter::new(&done).with_bytes(bytes));
}

/// What the helper has for it.
pub struct Bench {
    players: RefCell<Players>,
    /// Those that wait for it. The last goes first: it's the newest message's, which is looked at.
    stills: Rc<RefCell<Vec<Still>>>,
    is_busy: Rc<Cell<bool>>,
}

impl Bench {
    pub fn new() -> Self {
        Self {
            players: RefCell::default(),
            stills: Rc::default(),
            is_busy: Rc::default(),
        }
    }

    pub fn work(&self, job: Job, content: Vec<u8>) {
        let order = match job {
            Job::Still { slot, round, size } => {
                self.stills.borrow_mut().push(Still {
                    slot,
                    round,
                    content,
                    size,
                });
                return self.go_on();
            }
            Job::Open { slot, round, size } => Movie::Open {
                slot,
                round,
                content: content.into(),
                size,
            },
            Job::Next(slot) => Movie::Next(slot),
            Job::Close(slot) => Movie::Close(slot),
        };
        if let Some(done) = self.players.borrow_mut().follow(order) {
            answer(done);
        }
    }

    /// Makes one still picture after another, and hears what else there's to do in between.
    fn go_on(&self) {
        if self.is_busy.replace(true) {
            return;
        }
        let (stills, is_busy) = (self.stills.clone(), self.is_busy.clone());
        spawn_local(async move {
            loop {
                sleep(Duration::ZERO).await;
                let next = stills.borrow_mut().pop();
                match next {
                    Some(next) => next.decode().into_iter().for_each(answer),
                    None => break,
                }
            }
            is_busy.set(false);
        });
    }
}
