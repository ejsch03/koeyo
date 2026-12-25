//! The sharer's side: the mouse and keyboard of the viewer who was lent control do here what
//! they'd do there.
//!
//! No app may do that by itself on Wayland, so the desktop asks the user whether it's all right,
//! each time, and shows while it is. It's for whole screens: nobody but the desktop knows where a
//! window is, or what's over it.

use super::{
    USED,
    devices::{Devices, Ear, Screen, Way},
};
use crate::{
    Network,
    capture::Target,
    linux::{
        portal::{self, Control, Session},
        signal::Signal,
    },
    lock,
};
use anyhow::{Context as _, Result, ensure};
use bytes::Bytes;
use koeyo_common::{
    datagram::{self, Kind},
    input::{Action, InputReceiver, Look, Pointer, Press, SILENCE},
    proto::{Loan, SessionId},
};
use std::{
    collections::HashSet,
    os::fd::AsFd,
    sync::{
        Arc, Mutex,
        atomic::Ordering,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use zbus::blocking::Connection;

/// The pointer is looked at this often.
const LOOK: Duration = Duration::from_millis(15);

/// The viewer is told of the pointer at least this often.
const TOLD: Duration = Duration::from_millis(100);

/// For so long after the viewer began, the pointer may be elsewhere, such as on another screen: it
/// takes until they point somewhere, and until that's seen.
const ELSEWHERE: Duration = Duration::from_millis(500);

/// For so long after the pointer was hidden, the viewer may not have heard yet, and still put it
/// somewhere rather than move the mouse: that isn't done. A game that took the mouse would take
/// the jump for a jerk of it.
const UNHEARD: Duration = Duration::from_millis(500);

/// What takes control back: its name, what it's for, and the keys.
const SHORTCUT: (&str, &str, &str) = (
    "take-back",
    "Take back control of the screen you share",
    "CTRL+ALT+SHIFT+z",
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Whether the viewer's mouse and keyboard do something here now, rather than there.
    Held(bool),
    /// Whether the pointer is to be in the pictures. (It always is, here.)
    #[allow(dead_code)]
    Pictured(bool),
    /// The sharer pressed Ctrl+Alt+Shift+Z, which takes control back, or had the desktop do that.
    TakenBack,
    /// It can't be given, for that reason if they don't know it.
    Refused(Option<String>),
}

/// What's lent, and as whom.
#[derive(Clone, Copy, Debug)]
pub struct Terms {
    pub me: SessionId,
    pub loan: Loan,
    pub target: Target,
}

enum Order {
    Input(Bytes),
    /// The user said that it's all right.
    Allowed(Control, Way),
    /// It's over, which the app hears that way.
    End(Event),
}

/// A viewer controls what's shared, until this is dropped.
pub struct Controlled {
    orders: Sender<Order>,
    signal: Signal,
    hands: Arc<Mutex<Hands>>,
    asked: Arc<Mutex<Asked>>,
}

/// What the desktop is asked with, which ends all of that.
#[derive(Default)]
struct Asked {
    connection: Option<Connection>,
    over: bool,
}

impl Controlled {
    /// It begins once the user said to the desktop that it's all right. (Viewers' own pointers are
    /// never in the place of the one here, so nobody has to know who's `alone`.)
    pub fn start(
        terms: Terms,
        network: Arc<dyn Network>,
        _alone: impl Fn() -> bool + Send + 'static,
        tell: impl Fn(Event) + Send + 'static,
    ) -> Result<Self> {
        let session = terms.target.session().context("it isn't shared anymore")?;
        ensure!(
            session.can_be_controlled,
            "this desktop only lets others use whole screens, if any"
        );
        let screen = Screen {
            position: session.position,
            size: session.size,
            name: session.name.clone(),
        };
        let (orders, inbox) = mpsc::channel();
        let signal = Signal::new()?;
        let hands = Arc::new(Mutex::new(Hands::default()));
        let asked = Arc::<Mutex<Asked>>::default();
        let actor = Actor {
            inbox,
            signal: signal.clone(),
            hands: hands.clone(),
            receiver: InputReceiver::new(terms.loan),
            terms,
            session,
            screen,
            network,
            tell: Box::new(tell),
            heard: Instant::now(),
            began: Instant::now(),
            shown: false,
            at: (0, 0),
            number: 0,
            told: None,
        };
        thread::Builder::new()
            .name("control".into())
            .spawn(move || actor.run())?;
        let (asks, answers, wakes) = (asked.clone(), orders.clone(), signal.clone());
        thread::Builder::new()
            .name("control's desktop".into())
            .spawn(move || {
                let answer = |order| {
                    let _ = answers.send(order);
                    wakes.wake();
                };
                ask(&asks, &answer);
            })?;
        Ok(Self {
            orders,
            signal,
            hands,
            asked,
        })
    }

    /// Takes what's in a datagram of [`Kind::Input`] from the viewer.
    pub fn input(&self, content: Bytes) {
        let _ = self.orders.send(Order::Input(content));
        self.signal.wake();
    }
}

impl Drop for Controlled {
    /// Nothing happens anymore once this returns, and nothing stays pressed.
    fn drop(&mut self) {
        lock(&self.hands).give_up();
        self.signal.wake();
        let mut asked = lock(&self.asked);
        asked.over = true;
        if let Some(connection) = asked.connection.take() {
            // (That ends the question too, if it wasn't answered. It may take a moment.)
            let _ = thread::Builder::new().spawn(move || connection.close());
        }
    }
}

/// Asks the user whether it's all right, and then listens for what takes it back.
fn ask(asked: &Mutex<Asked>, answer: &impl Fn(Order)) {
    let allowed = || {
        let connection = portal::connect()?;
        {
            let mut asked = lock(asked);
            if asked.over {
                return Ok(None);
            }
            asked.connection = Some(connection.clone());
        }
        let Some((control, fd)) = Control::ask(connection.clone())? else {
            return Ok(None);
        };
        anyhow::Ok(Some((connection, control, Way::new(fd)?)))
    };
    let connection = match allowed() {
        Ok(Some((connection, control, way))) => {
            answer(Order::Allowed(control, way));
            connection
        }
        // (They know why.)
        Ok(None) => return answer(Order::End(Event::Refused(None))),
        Err(e) => return answer(Order::End(Event::Refused(Some(format!("{e:#}"))))),
    };
    let pressed = || answer(Order::End(Event::TakenBack));
    if let Err(e) = portal::listen_for(connection, SHORTCUT, pressed)
        && !lock(asked).over
    {
        tracing::info!("only koeyo's window hears what takes control back: {e:#}");
    }
}

/// The thread that does it.
struct Actor {
    inbox: Receiver<Order>,
    signal: Signal,
    hands: Arc<Mutex<Hands>>,
    receiver: InputReceiver,
    terms: Terms,
    session: Arc<Session>,
    screen: Screen,
    network: Arc<dyn Network>,
    tell: Box<dyn Fn(Event) + Send>,
    /// When the viewer was last heard, and when they last began to use it.
    heard: Instant,
    began: Instant,
    /// Whether the pointer showed since.
    shown: bool,
    /// Where they put it last.
    at: (u16, u16),
    /// Of the next [`Pointer`].
    number: u32,
    told: Option<(Instant, Look)>,
}

impl Actor {
    fn run(mut self) {
        let end = self.work();
        lock(&self.hands).give_up();
        if self.receiver.holds() {
            USED.store(false, Ordering::Relaxed);
        }
        if let Some(event) = end {
            (self.tell)(event);
        }
    }

    /// Returns what to tell the app once it's over, unless that has it end.
    fn work(&mut self) -> Option<Event> {
        let mut allowed: Option<(Control, Ear)> = None;
        let mut look = Instant::now();
        loop {
            if lock(&self.hands).over {
                return None;
            }
            while let Ok(order) = self.inbox.try_recv() {
                match order {
                    Order::Input(content) => self.act(&content),
                    Order::Allowed(control, way) => {
                        let (ear, devices) = way.open(self.screen.clone());
                        lock(&self.hands).devices = Some(devices);
                        allowed = Some((control, ear));
                    }
                    Order::End(event) => return Some(event),
                }
            }
            if let Some((control, ear)) = &mut allowed {
                if control.is_closed() {
                    return Some(Event::TakenBack);
                }
                let mut hands = lock(&self.hands);
                if let Some(devices) = &mut hands.devices
                    && let Err(e) = ear.hear(devices)
                {
                    // (That may be heard before the other.)
                    tracing::info!("nobody can control the screen anymore: {e:#}");
                    return Some(Event::TakenBack);
                }
            }
            let now = Instant::now();
            if now >= look {
                look = now + LOOK;
                if now > self.heard + SILENCE {
                    // Nothing that's held would be let go of anymore.
                    lock(&self.hands).let_go();
                }
                self.look_at_pointer(now);
            }
            let wait = Some(look.saturating_duration_since(Instant::now()));
            match &allowed {
                Some((_, ear)) => self.signal.wait_with(ear.context.as_fd(), wait),
                None => self.signal.wait(wait),
            };
        }
    }

    /// Does what the viewer's mouse and keyboard did.
    fn act(&mut self, content: &[u8]) {
        let held = self.receiver.holds();
        let mut hands = lock(&self.hands);
        let at = &mut self.at;
        let is_new = self.receiver.receive(content, |action| {
            if let Action::Point(x, y) = action {
                *at = (x, y);
            }
            hands.act(action);
        });
        drop(hands);
        let now = Instant::now();
        if is_new {
            self.heard = now;
        }
        let holds = self.receiver.holds();
        if holds != held {
            USED.store(holds, Ordering::Relaxed);
            (self.began, self.shown) = (now, false);
            (self.tell)(Event::Held(holds));
        }
    }

    /// Tells the viewer how the pointer is.
    fn look_at_pointer(&mut self, now: Instant) {
        if !self.receiver.holds() {
            self.told = None;
            lock(&self.hands).hidden = None;
            return;
        }
        // (If the desktop doesn't tell of it, it's in the pictures as the desktop draws it.)
        let (shows, at) = lock(&self.session.pointer).unwrap_or((true, self.at));
        self.shown |= shows;
        // An app hid it, as games that take the mouse do, and go by how it moves.
        let is_hidden = !shows && (self.shown || now >= self.began + ELSEWHERE);
        let look = match is_hidden {
            true => Look::Hidden,
            false => Look::Pictured,
        };
        {
            let hidden = &mut lock(&self.hands).hidden;
            *hidden = is_hidden.then(|| hidden.unwrap_or(now));
        }
        if (self.told).is_some_and(|(when, told)| told == look && now < when + TOLD) {
            return;
        }
        let pointer = Pointer {
            loan: self.terms.loan,
            number: self.number,
            at,
            look,
        };
        self.number = self.number.wrapping_add(1);
        self.told = Some((now, look));
        let datagram = datagram::encode(Kind::Pointer, self.terms.me, &pointer);
        self.network.send(datagram);
    }
}

/// What does it.
#[derive(Default)]
struct Hands {
    /// Once the user allowed it.
    devices: Option<Devices>,
    held: HashSet<Press>,
    /// It's over: nothing is to be done anymore.
    over: bool,
    /// Since when the pointer is hidden, while the viewer holds it.
    hidden: Option<Instant>,
}

impl Hands {
    fn act(&mut self, action: Action) {
        let may_point = self.may_point(Instant::now());
        let Some(devices) = self.devices.as_ref().filter(|_| !self.over) else {
            return;
        };
        match action {
            Action::Point(x, y) if may_point => devices.point((x, y)),
            Action::Point(..) => {}
            Action::Move(right, down) => devices.nudge(right, down),
            Action::Turn(vertical, horizontal) => devices.turn(vertical, horizontal),
            Action::Press(press, down) => {
                // (Those that are held repeat by themselves.)
                let changed = match down {
                    true => self.held.insert(press),
                    false => self.held.remove(&press),
                };
                if changed {
                    tell(devices, press, down);
                }
            }
            Action::LetGo => self.let_go(),
        }
    }

    /// Whether the pointer may be put where the viewer's is (see [`UNHEARD`]).
    fn may_point(&self, now: Instant) -> bool {
        self.hidden.is_none_or(|hidden| now >= hidden + UNHEARD)
    }

    /// Releases all that's held.
    fn let_go(&mut self) {
        for press in self.held.drain() {
            if let Some(devices) = &self.devices {
                tell(devices, press, false);
            }
        }
    }

    fn give_up(&mut self) {
        self.let_go();
        self.over = true;
    }
}

fn tell(devices: &Devices, press: Press, down: bool) {
    match press {
        Press::Key(key) => devices.key(key, down),
        Press::Button(button) => devices.button(button, down),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_that_just_hid_is_not_put_anywhere() {
        let mut hands = Hands::default();
        let start = Instant::now();
        assert!(hands.may_point(start));
        hands.hidden = Some(start);
        assert!(!hands.may_point(start + UNHEARD / 2));
        // A viewer who never stops pointing isn't stuck.
        assert!(hands.may_point(start + UNHEARD));
    }

    #[test]
    fn nothing_is_held_before_the_user_allows_it() {
        let mut hands = Hands::default();
        hands.act(Action::Press(Press::Key(4), true));
        assert!(hands.held.is_empty());
    }
}
