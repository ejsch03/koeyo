//! The viewer's side: once they're lent control, their mouse and keyboard are the sharer's
//! whenever they say so, until they take them back. Ctrl+Alt+Shift+Z does either.
//!
//! Meanwhile the mouse stays on the picture, and neither it nor the keyboard does anything here:
//! that goes for Alt+Tab and the Super key too, if the desktop lets koeyo have them. When another
//! window gets in front, nothing stays pressed, and it goes on once the app is back.
//!
//! A thread of its own does it, so it waits for nothing that the app does.

mod wayland;
mod x11;

use super::{USED, keys::*};
use crate::{
    Network,
    linux::{
        signal::Signal,
        surface::{Child, Shown},
        wayland::Listening,
    },
    surface::Canvas,
};
use anyhow::Result;
use bytes::Bytes;
use koeyo_common::{
    datagram,
    input::{Button, InputSender, Look, Pointer, Press, Shape},
    proto::{Loan, SessionId},
    video::is_newer,
};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::Ordering,
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// How things are is looked at this often: where the picture is, say.
const LOOK: Duration = Duration::from_millis(50);

/// What the app tells the thread.
enum Order {
    /// The viewer hands their mouse and keyboard to the sharer, or takes them back.
    Hold(bool),
    /// The app's window heard of this key, and whether it was released.
    Typed(u8, bool),
    /// How the sharer's pointer is.
    Pointer(Bytes),
}

/// The viewer may control what they watch, until this is dropped.
pub struct Controller {
    /// Gone once it's over.
    orders: Option<Sender<Order>>,
    signal: Signal,
    thread: Option<Thread>,
}

/// What does it.
enum Thread {
    Wayland { _listening: Listening },
    X11(JoinHandle<()>),
}

impl Controller {
    /// `canvas` is where the picture shows. Whether the viewer's mouse and keyboard are the
    /// sharer's goes to `tell`.
    pub fn start(
        me: SessionId,
        loan: Loan,
        canvas: Canvas,
        network: Arc<dyn Network>,
        tell: impl Fn(bool) + Send + 'static,
    ) -> Result<Self> {
        let (orders, inbox) = mpsc::channel();
        let signal = Signal::new()?;
        let hands = Hands {
            inbox,
            canvas: canvas.clone(),
            sender: InputSender::new(me, loan),
            loan,
            network,
            tell: Box::new(tell),
            wants: false,
            is_at_work: false,
            down: HashSet::new(),
            look: Look::Own(Shape::Arrow),
            at: (0, 0),
            newest: None,
            carried: [0.0; 4],
        };
        let thread = match canvas.child() {
            Child::Wayland(child) => Thread::Wayland {
                _listening: wayland::start(child, hands, signal.clone())?,
            },
            Child::X11(child) => Thread::X11(x11::start(child, hands, signal.clone())?),
        };
        Ok(Self {
            orders: Some(orders),
            signal,
            thread: Some(thread),
        })
    }

    fn order(&self, order: Order) {
        if let Some(orders) = &self.orders {
            let _ = orders.send(order);
            self.signal.wake();
        }
    }

    /// Hands the viewer's mouse and keyboard to the sharer, or takes them back.
    pub fn hold(&self, hold: bool) {
        self.order(Order::Hold(hold));
    }

    /// The app's window heard that a key was pressed or released: the one that Linux has this
    /// code for. (On Wayland, it's heard here just as well.)
    pub fn typed(&self, code: u32, up: bool) {
        if let (Some(Thread::X11(_)), Some(key)) = (&self.thread, usage(code)) {
            self.order(Order::Typed(key, up));
        }
    }

    /// Takes what's in a datagram of [`koeyo_common::datagram::Kind::Pointer`].
    pub fn pointer(&self, content: Bytes) {
        self.order(Order::Pointer(content));
    }
}

impl Drop for Controller {
    /// The mouse and the keyboard are the viewer's own once this returns.
    fn drop(&mut self) {
        self.orders = None;
        self.signal.wake();
        match self.thread.take() {
            Some(Thread::X11(thread)) => {
                let _ = thread.join();
            }
            // (It waits for its own.)
            Some(Thread::Wayland { .. }) | None => {}
        }
    }
}

/// How each system has the mouse and the keyboard for one app only.
trait Catch {
    /// Whether the app's window is in front, so that what's typed is for it.
    fn is_in_front(&mut self) -> bool;

    /// They're only for the picture from now on, or still, wherever that is by now. The pointer
    /// looks like that, and while it's [`Look::Hidden`], only the mouse's motion counts. After
    /// that, it's to be at `back`, in the app's window.
    fn catch(&mut self, shown: &Shown, look: Look, back: (f64, f64)) -> Result<()>;

    /// The app has them again, for now, or for good if it's `over`.
    fn let_go(&mut self, over: bool);
}

/// What the thread works with, on either system.
struct Hands {
    inbox: Receiver<Order>,
    canvas: Canvas,
    sender: InputSender,
    loan: Loan,
    network: Arc<dyn Network>,
    tell: Box<dyn Fn(bool) + Send>,
    /// The viewer wants their mouse and keyboard to be the sharer's.
    wants: bool,
    /// They are, as the app is in front.
    is_at_work: bool,
    /// Keys that are held here, whoever they're for.
    down: HashSet<u8>,
    /// The sharer's pointer, as they said last.
    look: Look,
    at: (u16, u16),
    /// The number of what they said.
    newest: Option<u32>,
    /// What's less than one of what's counted: of the mouse's motion right and down, and of the
    /// wheels, away and right.
    carried: [f64; 4],
}

impl Hands {
    /// Does what the app says, and goes by how things are now. Returns how long there's nothing to
    /// do if nothing happens, or `None` once it's over.
    fn keep_up(&mut self, catch: &mut impl Catch) -> Option<Duration> {
        loop {
            match self.inbox.try_recv() {
                Ok(Order::Hold(hold)) => self.hold(hold),
                Ok(Order::Typed(key, up)) if !self.is_at_work => self.press(key, !up),
                Ok(Order::Typed(..)) => {}
                Ok(Order::Pointer(content)) => self.follow(&content),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.end(catch);
                    return None;
                }
            }
        }
        let shown = self.canvas.shown().filter(|_| catch.is_in_front());
        if shown.is_none() {
            // What's released elsewhere may never be heard of here.
            self.down.clear();
        }
        let now = Instant::now();
        match shown.filter(|_| self.wants) {
            Some(shown) => {
                if !self.is_at_work {
                    self.is_at_work = true;
                    self.sender.hold(true, now);
                    self.look = Look::Own(Shape::Arrow);
                }
                let share = |at: u16| f64::from(at) / f64::from(u16::MAX);
                let back = shown.picture.spot((share(self.at.0), share(self.at.1)));
                if let Err(e) = catch.catch(&shown, self.look, back) {
                    tracing::error!("can't catch the mouse and the keyboard: {e:#}");
                    self.hold(false);
                    self.rest(catch, true);
                }
            }
            None => self.rest(catch, !self.wants),
        }
        self.send();
        let now = Instant::now();
        let due = self.sender.due(now);
        Some(due.map_or(LOOK, |due| due.saturating_duration_since(now).min(LOOK)))
    }

    fn rest(&mut self, catch: &mut impl Catch, over: bool) {
        self.is_at_work = false;
        self.sender.hold(false, Instant::now());
        catch.let_go(over);
    }

    fn end(&mut self, catch: &mut impl Catch) {
        self.rest(catch, true);
        self.send();
    }

    fn hold(&mut self, hold: bool) {
        if self.wants != hold {
            self.wants = hold;
            (self.tell)(hold);
        }
    }

    /// Takes what the sharer says of their pointer.
    fn follow(&mut self, content: &[u8]) {
        let pointer = datagram::decode::<Pointer>(content);
        let Some(pointer) = pointer.filter(|pointer| pointer.loan == self.loan) else {
            return;
        };
        if (self.newest).is_none_or(|newest| is_newer(pointer.number, newest)) {
            self.newest = Some(pointer.number);
            self.at = pointer.at;
            if self.is_at_work {
                self.look = pointer.look;
            }
        }
    }

    /// Whether what's done now is for the sharer.
    fn is_for_sharer(&self) -> bool {
        self.is_at_work && !USED.load(Ordering::Relaxed)
    }

    /// A key was pressed, or is still, or was released.
    fn press(&mut self, key: u8, down: bool) {
        let now = Instant::now();
        if !down {
            self.down.remove(&key);
            // (It's only told if it was pressed there.)
            self.sender.press(Press::Key(key), false, now);
            return self.send();
        }
        // (Some systems tell of them again and again while they're held.)
        if !self.down.insert(key) {
            return;
        }
        if key == Z && self.has_modifiers() {
            // (It's done when there's nothing more to hear for now.)
            self.hold(!self.wants);
        } else if self.is_for_sharer() {
            self.sender.press(Press::Key(key), true, now);
            self.send();
        }
    }

    /// Whether Ctrl, Alt and Shift are held.
    fn has_modifiers(&self) -> bool {
        let held = |one, other| self.down.contains(&one) || self.down.contains(&other);
        held(LEFT_CONTROL, RIGHT_CONTROL)
            && held(LEFT_ALT, RIGHT_ALT)
            && held(LEFT_SHIFT, RIGHT_SHIFT)
    }

    /// The pointer is there in the app's window.
    fn point(&mut self, at: (f64, f64)) {
        if !self.is_for_sharer() || self.look == Look::Hidden {
            return;
        }
        if let Some(shown) = self.canvas.shown() {
            let (x, y) = shown.picture.share(at);
            self.sender.point(x as f32, y as f32, Instant::now());
            self.send();
        }
    }

    /// The mouse moved so far, right and down, in its own counts.
    fn nudge(&mut self, right: f64, down: f64) {
        if self.is_for_sharer() && self.look == Look::Hidden {
            let (right, down) = (self.whole(0, right), self.whole(1, down));
            self.sender.nudge(right, down, Instant::now());
            self.send();
        }
    }

    /// The wheels turned, away from the user and right, in 120ths of a notch.
    fn turn(&mut self, vertical: f64, horizontal: f64) {
        if self.is_for_sharer() {
            let (away, right) = (self.whole(2, vertical), self.whole(3, horizontal));
            if (away, right) != (0, 0) {
                self.sender.turn(away, right, Instant::now());
                self.send();
            }
        }
    }

    /// Counts what there is by now, and keeps the rest for the next time.
    fn whole(&mut self, which: usize, more: f64) -> i32 {
        let all = self.carried[which] + more;
        self.carried[which] = all.fract();
        all.trunc() as i32
    }

    fn click(&mut self, button: Button, down: bool) {
        // (What was pressed there is always released.)
        if !down || self.is_for_sharer() {
            (self.sender).press(Press::Button(button), down, Instant::now());
            self.send();
        }
    }

    /// Tells the sharer what there is to tell by now.
    fn send(&mut self) {
        if let Some(datagram) = self.sender.take(Instant::now()) {
            self.network.send(datagram);
        }
    }
}
