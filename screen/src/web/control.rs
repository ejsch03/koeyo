//! The viewer's side of controlling what someone else shares, in the worker that has the
//! connection: the page tells it what the user does ([`Done`]), and it tells the sharer. (Nobody
//! can control what's shared from a browser: no page may move the mouse, or type.)

use crate::{Network, kinds::watch::Event};
use koeyo_common::{
    datagram,
    input::{Button, InputSender, Look, Pointer, Press},
    proto::{Loan, SessionId},
    time::{Instant, sleep_until},
    video::is_newer,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};
use tokio::sync::Notify;
use wasm_bindgen_futures::spawn_local;

/// What the user did with their mouse and keyboard, while those are the sharer's.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Done {
    /// The pointer is there on the picture, from 0 to 1 across it.
    Pointed(f32, f32),
    /// The mouse moved this far, right and down.
    Moved(i32, i32),
    /// The wheels turned: see [`InputSender::turn`].
    Turned(i32, i32),
    Button(Button, bool),
    /// A key by its number: see [`Press::Key`].
    Key(u8, bool),
    /// The page isn't what they're for anymore, until something else is done on it.
    Left,
}

/// The viewer may control what they watch, until this is dropped.
pub struct Controller(Rc<Hands>);

struct Hands {
    sender: RefCell<InputSender>,
    loan: Loan,
    network: Arc<dyn Network>,
    tell: Rc<dyn Fn(Event)>,
    /// The viewer wants their mouse and keyboard to be the sharer's.
    wants: Cell<bool>,
    /// The number of what the sharer said last of their pointer.
    newest: Cell<Option<u32>>,
    look: Cell<Look>,
    /// There's something to tell.
    news: Notify,
    over: Cell<bool>,
}

impl Controller {
    pub fn start(
        me: SessionId,
        loan: Loan,
        network: Arc<dyn Network>,
        tell: Rc<dyn Fn(Event)>,
    ) -> Self {
        let hands = Rc::new(Hands {
            sender: RefCell::new(InputSender::new(me, loan)),
            loan,
            network,
            tell,
            wants: Cell::new(false),
            newest: Cell::new(None),
            look: Cell::new(Look::default()),
            news: Notify::new(),
            over: Cell::new(false),
        });
        spawn_local(hands.clone().run());
        Self(hands)
    }

    /// Hands the viewer's mouse and keyboard to the sharer, or takes them back.
    pub fn hold(&self, hold: bool) {
        let hands = &self.0;
        if hands.wants.replace(hold) != hold {
            hands.sender.borrow_mut().hold(hold, Instant::now());
            hands.send();
            (hands.tell)(Event::Holds(hold));
            (hands.tell)(Event::Pointer(hands.look.get()));
        }
    }

    pub fn hand(&self, done: Done) {
        let hands = &self.0;
        if !hands.wants.get() {
            return;
        }
        let now = Instant::now();
        let mut sender = hands.sender.borrow_mut();
        // (Nothing stays pressed while they're away.)
        sender.hold(done != Done::Left, now);
        match done {
            Done::Pointed(x, y) => sender.point(x, y, now),
            Done::Moved(right, down) => sender.nudge(right, down, now),
            Done::Turned(up, right) => sender.turn(up, right, now),
            Done::Button(button, down) => sender.press(Press::Button(button), down, now),
            Done::Key(key, down) => sender.press(Press::Key(key), down, now),
            Done::Left => {}
        }
        drop(sender);
        hands.send();
    }

    /// Takes what's in a datagram of [`koeyo_common::datagram::Kind::Pointer`].
    pub fn pointer(&self, content: &[u8]) {
        let hands = &self.0;
        let pointer = datagram::decode::<Pointer>(content);
        let Some(pointer) = pointer.filter(|pointer| pointer.loan == hands.loan) else {
            return;
        };
        if (hands.newest.get()).is_none_or(|newest| is_newer(pointer.number, newest)) {
            hands.newest.set(Some(pointer.number));
            if hands.look.replace(pointer.look) != pointer.look {
                (hands.tell)(Event::Pointer(pointer.look));
            }
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.hold(false);
        self.0.over.set(true);
        self.0.news.notify_one();
    }
}

impl Hands {
    /// Tells the sharer what there is to tell by now.
    fn send(&self) {
        if let Some(datagram) = self.sender.borrow_mut().take(Instant::now()) {
            self.network.send(datagram);
        }
        self.news.notify_one();
    }

    /// Tells it again when it's time for that.
    async fn run(self: Rc<Self>) {
        while !self.over.get() {
            let due = self.sender.borrow().due(Instant::now());
            tokio::select! {
                () = self.news.notified() => continue,
                () = sleep_until(due) => {}
            }
            if let Some(datagram) = self.sender.borrow_mut().take(Instant::now()) {
                self.network.send(datagram);
            }
        }
    }
}
