//! A viewer's mouse and keyboard, for a sharer who lets them control what they share (as
//! remdes does it).
//!
//! Datagrams get lost, so each one tells all that matters: where the pointer is (or how far the
//! mouse moved in all, for games that take the mouse), how far the wheels turned in all, and the
//! numbered presses and releases of the last moments. The sharer does what it hasn't done yet, in
//! order, and the viewer tells it again now and then until nothing changed for a while (and for
//! as long as anything is held, so the sharer can tell that from a viewer that's gone).
//!
//! The server passes them on for whom the sharer lent control to, and nobody else. Each time
//! that's lent, it's another [`Loan`]: what's left of the one before does nothing.

use crate::{
    datagram::{self, Kind},
    proto::{Loan, SessionId},
    time::{Duration, Instant},
    video::is_newer,
};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};

/// Presses and releases that a datagram tells, at most: the newest.
pub const MAX_EVENTS: usize = 32;

/// The largest datagram there is of it.
pub const MAX_INPUT: usize = 256;

/// Presses and releases are told again for this long...
pub const RETELL: Duration = Duration::from_secs(1);

/// ...this often...
pub const RETELL_INTERVAL: Duration = Duration::from_millis(50);

/// ...the first time already this soon after a change: the datagram that told it may have been
/// lost, and the next would only come a retelling later.
pub const RETELL_SOON: Duration = Duration::from_millis(5);

/// Movements go out at least this far apart. (Some mice tell of 8000 a second.)
const SPACING: Duration = Duration::from_millis(1);

/// When nothing comes for this long while something is held, the viewer is gone.
pub const SILENCE: Duration = Duration::from_secs(2);

/// What's pressed or released.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Press {
    /// A key, by its USB HID usage (on the keyboard page): which key it is where it is, not what
    /// it means. The sharer's keyboard layout says that.
    Key(u8),
    Button(Button),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Button {
    Left,
    Middle,
    Right,
    /// The side buttons.
    Back,
    Forward,
}

/// What a datagram of [`Kind::Input`] has in it.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Input {
    loan: Loan,
    /// Later ones have greater ones.
    number: u32,
    /// The viewer's mouse and keyboard are the sharer's now, rather than their own.
    holds: bool,
    /// Where the pointer is on the picture: 0 at its left (top) edge, 65535 at its right (bottom)
    /// one. `None` while only the mouse's motion counts.
    pointer: Option<(u16, u16)>,
    /// How far the wheels turned since it was lent, in 120ths of a notch: the vertical one, then
    /// the horizontal one. Away from the user and right are positive.
    wheel: [i32; 2],
    /// How far the mouse moved since then, in its own counts (without the viewer's
    /// acceleration): right, then down.
    motion: [i32; 2],
    /// The number of the first of `events`; the others follow.
    first: u32,
    /// What's pressed (`true`) or released.
    events: Vec<(Press, bool)>,
}

/// The number that [`Press::Key`] has for a key, by what browsers call it. (That goes by where it is
/// on the keyboard, too, and is named after what it is on an American one.)
pub fn key(code: &str) -> Option<u8> {
    const NAMED: &[(&str, u8)] = &[
        ("Enter", 0x28),
        ("Escape", 0x29),
        ("Backspace", 0x2a),
        ("Tab", 0x2b),
        ("Space", 0x2c),
        ("Minus", 0x2d),
        ("Equal", 0x2e),
        ("BracketLeft", 0x2f),
        ("BracketRight", 0x30),
        ("Backslash", 0x31),
        ("Semicolon", 0x33),
        ("Quote", 0x34),
        ("Backquote", 0x35),
        ("Comma", 0x36),
        ("Period", 0x37),
        ("Slash", 0x38),
        ("CapsLock", 0x39),
        ("PrintScreen", 0x46),
        ("ScrollLock", 0x47),
        ("Pause", 0x48),
        ("Insert", 0x49),
        ("Home", 0x4a),
        ("PageUp", 0x4b),
        ("Delete", 0x4c),
        ("End", 0x4d),
        ("PageDown", 0x4e),
        ("ArrowRight", 0x4f),
        ("ArrowLeft", 0x50),
        ("ArrowDown", 0x51),
        ("ArrowUp", 0x52),
        ("NumLock", 0x53),
        ("NumpadDivide", 0x54),
        ("NumpadMultiply", 0x55),
        ("NumpadSubtract", 0x56),
        ("NumpadAdd", 0x57),
        ("NumpadEnter", 0x58),
        ("NumpadDecimal", 0x63),
        ("IntlBackslash", 0x64),
        ("ContextMenu", 0x65),
        ("NumpadEqual", 0x67),
        ("AudioVolumeMute", 0x7f),
        ("AudioVolumeUp", 0x80),
        ("AudioVolumeDown", 0x81),
        ("NumpadComma", 0x85),
        ("IntlRo", 0x87),
        ("KanaMode", 0x88),
        ("IntlYen", 0x89),
        ("Convert", 0x8a),
        ("NonConvert", 0x8b),
        ("ControlLeft", 0xe0),
        ("ShiftLeft", 0xe1),
        ("AltLeft", 0xe2),
        ("MetaLeft", 0xe3),
        ("ControlRight", 0xe4),
        ("ShiftRight", 0xe5),
        ("AltRight", 0xe6),
        ("MetaRight", 0xe7),
        ("MediaPlayPause", 0xe8),
        ("MediaStop", 0xe9),
        ("MediaTrackPrevious", 0xea),
        ("MediaTrackNext", 0xeb),
    ];
    // The digits from 1 on, and then 0.
    let digit = |rest: &str, one: u8| match rest.as_bytes() {
        [b'0'] => Some(one + 9),
        [digit @ b'1'..=b'9'] => Some(one + digit - b'1'),
        _ => None,
    };
    if let Some(letter) = code.strip_prefix("Key") {
        return match letter.as_bytes() {
            [letter @ b'A'..=b'Z'] => Some(0x04 + letter - b'A'),
            _ => None,
        };
    }
    if let Some(rest) = code.strip_prefix("Digit") {
        return digit(rest, 0x1e);
    }
    let named = NAMED.iter().find(|(name, _)| *name == code);
    if let Some((_, key)) = named {
        return Some(*key);
    }
    if let Some(rest) = code.strip_prefix("Numpad") {
        return digit(rest, 0x59);
    }
    match code.strip_prefix('F')?.parse().ok()? {
        number @ 1..=12 => Some(0x3a + number - 1),
        number @ 13..=24 => Some(0x68 + number - 13),
        _ => None,
    }
}

/// The viewer's side: keeps what's to be told, and makes the datagrams that tell it.
pub struct InputSender {
    me: SessionId,
    loan: Loan,
    /// Of the next datagram.
    number: u32,
    holds: bool,
    pointer: Option<(u16, u16)>,
    wheel: [i32; 2],
    motion: [i32; 2],
    held: HashSet<Press>,
    /// When anything but a press or a release last changed.
    changed: Option<Instant>,
    /// When something that wasn't told yet is to be.
    untold: Option<Instant>,
    /// The number of the next press or release.
    next: u32,
    /// The latest ones, and when they happened.
    recent: VecDeque<(Instant, (Press, bool))>,
    /// When something was last sent.
    sent: Option<Instant>,
}

impl InputSender {
    pub fn new(me: SessionId, loan: Loan) -> Self {
        Self {
            me,
            loan,
            number: 0,
            holds: false,
            pointer: None,
            wheel: [0; 2],
            motion: [0; 2],
            held: HashSet::new(),
            changed: None,
            untold: None,
            next: 0,
            recent: VecDeque::new(),
            sent: None,
        }
    }

    fn moved(&mut self, now: Instant) {
        self.changed = Some(now);
        let soonest = self.sent.map_or(now, |sent| now.max(sent + SPACING));
        self.untold.get_or_insert(soonest);
    }

    /// Hands the viewer's mouse and keyboard to the sharer, or takes them back. What's held is
    /// let go of then.
    pub fn hold(&mut self, holds: bool, now: Instant) {
        if self.holds == holds {
            return;
        }
        self.let_go(now);
        self.holds = holds;
        self.changed = Some(now);
        self.untold = Some(now);
    }

    /// The pointer is at `(x, y)` on the picture, from 0 to 1 across it.
    pub fn point(&mut self, x: f32, y: f32, now: Instant) {
        let scale = |v: f32| (v.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16;
        let pointer = Some((scale(x), scale(y)));
        if self.pointer != pointer {
            self.pointer = pointer;
            self.moved(now);
        }
    }

    /// The mouse moved this far, in its own counts: what games that take the mouse go by. It's
    /// only the motion that counts, until [`InputSender::point`] puts the pointer somewhere.
    pub fn nudge(&mut self, right: i32, down: i32, now: Instant) {
        self.pointer = None;
        self.motion[0] = self.motion[0].wrapping_add(right);
        self.motion[1] = self.motion[1].wrapping_add(down);
        self.moved(now);
    }

    /// The wheels turned, in 120ths of a notch.
    pub fn turn(&mut self, vertical: i32, horizontal: i32, now: Instant) {
        self.wheel[0] = self.wheel[0].wrapping_add(vertical);
        self.wheel[1] = self.wheel[1].wrapping_add(horizontal);
        self.moved(now);
    }

    /// Something is pressed or released. Nothing is twice in a row.
    pub fn press(&mut self, press: Press, down: bool, now: Instant) {
        let changed = match down {
            true => self.held.insert(press),
            false => self.held.remove(&press),
        };
        if !changed {
            return;
        }
        if self.recent.len() == MAX_EVENTS {
            self.recent.pop_front();
        }
        self.recent.push_back((now, (press, down)));
        self.next = self.next.wrapping_add(1);
        self.untold = Some(now);
    }

    /// Releases all that's held.
    pub fn let_go(&mut self, now: Instant) {
        for press in self.held.clone() {
            self.press(press, false, now);
        }
    }

    /// When to tell it all, as of `now`, if it's to be told (again): at once when something
    /// changed, [`RETELL_SOON`] after, then every [`RETELL_INTERVAL`] until [`RETELL`] after (and
    /// for as long as anything is held), in case the datagrams that told it got lost.
    pub fn due(&self, now: Instant) -> Option<Instant> {
        if self.untold.is_some() {
            return self.untold;
        }
        let sent = self.sent?;
        let changed = self.recent.back().map(|(at, _)| *at).max(self.changed);
        let next = match changed {
            Some(changed) if sent < changed + RETELL_SOON => changed + RETELL_SOON,
            _ => sent + RETELL_INTERVAL,
        };
        let until = changed.map(|at| at + RETELL);
        let is_new = until.is_some_and(|until| now < until && next < until);
        (is_new || !self.held.is_empty()).then_some(next)
    }

    /// The datagram that tells it all, if it's time for that (see [`InputSender::due`]).
    pub fn take(&mut self, now: Instant) -> Option<Bytes> {
        if self.due(now).is_none_or(|due| due > now) {
            return None;
        }
        self.recent.retain(|(at, _)| now - *at < RETELL);
        let input = Input {
            loan: self.loan,
            number: self.number,
            holds: self.holds,
            pointer: self.pointer,
            wheel: self.wheel,
            motion: self.motion,
            first: self.next.wrapping_sub(self.recent.len() as u32),
            events: self.recent.iter().map(|(_, event)| *event).collect(),
        };
        self.number = self.number.wrapping_add(1);
        self.sent = Some(now);
        self.untold = None;
        Some(datagram::encode(Kind::Input, self.me, &input))
    }
}

/// Something for the sharer to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Move the pointer to here on the picture, from 0 to 65535 across it.
    Point(u16, u16),
    /// Turn the wheels this far, in 120ths of a notch (as [`InputSender::turn`] says).
    Turn(i32, i32),
    /// Move the mouse this far, right and down, in its own counts.
    Move(i32, i32),
    Press(Press, bool),
    /// Release all that's held: the viewer has their mouse and keyboard back, or some of what
    /// they released got lost.
    LetGo,
}

/// The sharer's side: makes sense of the datagrams.
pub struct InputReceiver {
    loan: Loan,
    newest: Option<u32>,
    holds: bool,
    pointer: Option<(u16, u16)>,
    wheel: [i32; 2],
    motion: [i32; 2],
    /// The number of the next press or release to do.
    next: u32,
}

impl InputReceiver {
    pub const fn new(loan: Loan) -> Self {
        Self {
            loan,
            newest: None,
            holds: false,
            pointer: None,
            wheel: [0; 2],
            motion: [0; 2],
            next: 0,
        }
    }

    /// Whether the viewer's mouse and keyboard are the sharer's now.
    pub const fn holds(&self) -> bool {
        self.holds
    }

    /// Takes what's in a datagram of [`Kind::Input`], and gives what to do about it, in order:
    /// nothing if it isn't newer than those before. Returns whether it was (which says that the
    /// viewer is there, even if nothing changed).
    pub fn receive(&mut self, content: &[u8], mut act: impl FnMut(Action)) -> bool {
        let Some(input) = datagram::decode::<Input>(content) else {
            return false;
        };
        let is_new = (self.newest).is_none_or(|newest| is_newer(input.number, newest));
        if input.loan != self.loan || !is_new {
            return false;
        }
        self.newest = Some(input.number);
        if let Some((x, y)) = input.pointer.filter(|_| self.pointer != input.pointer) {
            act(Action::Point(x, y));
        }
        self.pointer = input.pointer;
        let ahead =
            |now: [i32; 2], before: [i32; 2]| [0, 1].map(|i| now[i].wrapping_sub(before[i]));
        let moved = ahead(input.motion, self.motion);
        if moved != [0, 0] {
            self.motion = input.motion;
            act(Action::Move(moved[0], moved[1]));
        }
        let turned = ahead(input.wheel, self.wheel);
        if turned != [0, 0] {
            self.wheel = input.wheel;
            act(Action::Turn(turned[0], turned[1]));
        }
        if is_newer(input.first, self.next) {
            // Some got lost for good, and may have been releases.
            act(Action::LetGo);
            self.next = input.first;
        }
        let events = input.events.iter().take(MAX_EVENTS).zip(0u32..);
        for (&(press, down), i) in events {
            let number = input.first.wrapping_add(i);
            if number == self.next {
                self.next = number.wrapping_add(1);
                act(Action::Press(press, down));
            }
        }
        if self.holds && !input.holds {
            act(Action::LetGo);
        }
        self.holds = input.holds;
        true
    }
}

/// Where the sharer's pointer is and what it's like, for the viewer who controls it: what's in a
/// datagram of [`Kind::Pointer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pointer {
    pub loan: Loan,
    /// Later ones have greater ones.
    pub number: u32,
    /// Where it is on the picture, as [`Action::Point`] has it.
    pub at: (u16, u16),
    pub look: Look,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Look {
    /// It's in the pictures.
    #[default]
    Pictured,
    /// An app hid it, as games that take the mouse do.
    Hidden,
    /// It isn't in the pictures: the viewer's own is to look like it, which moves at once.
    Own(Shape),
}

/// The pointers that every Windows has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shape {
    Arrow,
    Text,
    Hand,
    Wait,
    /// The arrow, with something going on.
    Busy,
    Cross,
    Help,
    No,
    /// Moves something any way.
    Move,
    /// These size something up and down, left and right, and along either diagonal: the one that
    /// falls to the right, and the one that rises.
    Vertical,
    Horizontal,
    Falling,
    Rising,
    Up,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_known_by_what_browsers_call_them() {
        for (code, number) in [
            ("KeyA", 0x04),
            ("KeyZ", 0x1d),
            ("Digit1", 0x1e),
            ("Digit0", 0x27),
            ("F1", 0x3a),
            ("F12", 0x45),
            ("F13", 0x68),
            ("F24", 0x73),
            ("Numpad1", 0x59),
            ("Numpad0", 0x62),
            ("NumpadEnter", 0x58),
            ("ShiftRight", 0xe5),
        ] {
            assert_eq!(key(code), Some(number), "{code}");
        }
        for unknown in [
            "", "Key", "KeyÄ", "Key1", "Digit", "F0", "F25", "Fn", "Numpad10",
        ] {
            assert_eq!(key(unknown), None, "{unknown}");
        }
    }

    const LOAN: Loan = Loan(7);
    const ME: SessionId = SessionId(3);

    fn pair() -> (InputSender, InputReceiver) {
        (InputSender::new(ME, LOAN), InputReceiver::new(LOAN))
    }

    fn deliver(datagram: &Bytes, receiver: &mut InputReceiver) -> Vec<Action> {
        let (kind, from, content) = datagram::open(datagram).unwrap();
        assert_eq!((kind, from), (Kind::Input, ME));
        let mut actions = Vec::new();
        receiver.receive(&content, |action| actions.push(action));
        actions
    }

    #[test]
    fn lost_datagrams_are_made_up_for() {
        let (mut sender, mut receiver) = pair();
        let now = Instant::now();
        let left = Press::Button(Button::Left);
        sender.point(0.5, 1.0, now);
        sender.press(left, true, now);
        let _lost = sender.take(now).unwrap();
        assert_eq!(sender.take(now), None, "it's all told");
        sender.turn(120, 0, now);
        sender.press(left, false, now);
        sender.press(Press::Key(4), true, now);
        sender.press(Press::Key(4), true, now);
        let second = sender.take(now).unwrap();
        let late = now + RETELL_SOON;
        let third = sender.take(late).unwrap();
        assert_eq!(
            deliver(&second, &mut receiver),
            [
                Action::Point(32768, 65535),
                Action::Turn(120, 0),
                Action::Press(left, true),
                Action::Press(left, false),
                Action::Press(Press::Key(4), true),
            ]
        );
        // What's done isn't done again.
        sender.press(Press::Key(4), false, late);
        let fourth = sender.take(late).unwrap();
        assert_eq!(
            deliver(&fourth, &mut receiver),
            [Action::Press(Press::Key(4), false)]
        );
        // Older datagrams come too late, and those of another loan have nothing to say.
        assert_eq!(deliver(&third, &mut receiver), []);
        let mut other = InputReceiver::new(Loan(8));
        assert_eq!(deliver(&fourth, &mut other), []);
    }

    #[test]
    fn mouse_motion_adds_up_across_losses() {
        let (mut sender, mut receiver) = pair();
        let mut now = Instant::now();
        let mut next = |sender: &mut InputSender| {
            now += SPACING;
            sender.take(now)
        };
        let start = Instant::now();
        sender.point(0.25, 0.25, start);
        sender.nudge(5, -3, start);
        let _lost = next(&mut sender).unwrap();
        sender.nudge(2, 1, start);
        // No position, once it's only the mouse that moves the pointer.
        let second = next(&mut sender).unwrap();
        assert_eq!(deliver(&second, &mut receiver), [Action::Move(7, -2)]);
        sender.point(0.5, 0.5, start);
        let third = next(&mut sender).unwrap();
        assert_eq!(
            deliver(&third, &mut receiver),
            [Action::Point(32768, 32768)]
        );
        // It may go back to where it was before.
        sender.nudge(1, 0, start);
        let fourth = next(&mut sender).unwrap();
        assert_eq!(deliver(&fourth, &mut receiver), [Action::Move(1, 0)]);
        sender.point(0.5, 0.5, start);
        let fifth = next(&mut sender).unwrap();
        assert_eq!(
            deliver(&fifth, &mut receiver),
            [Action::Point(32768, 32768)]
        );
    }

    #[test]
    fn movements_are_spaced_and_presses_are_not() {
        let (mut sender, _) = pair();
        let start = Instant::now();
        sender.point(0.1, 0.1, start);
        assert!(sender.take(start).is_some());
        let soon = start + SPACING / 4;
        sender.point(0.2, 0.2, soon);
        assert_eq!(sender.take(soon), None);
        assert_eq!(sender.due(soon), Some(start + SPACING));
        sender.press(Press::Key(4), true, soon);
        assert!(sender.take(soon).is_some());
        assert_eq!(sender.due(soon), Some(soon + RETELL_SOON));
    }

    #[test]
    fn retold_until_it_is_old() {
        let (mut sender, _) = pair();
        let start = Instant::now();
        assert_eq!(sender.due(start), None);
        sender.press(Press::Key(4), true, start);
        sender.press(Press::Key(4), false, start);
        assert!(sender.take(start).is_some());
        // Soon again, in case that one got lost...
        let soon = start + RETELL_SOON;
        assert_eq!(sender.due(start), Some(soon));
        assert!(sender.take(soon).is_some());
        // ...then now and then...
        assert_eq!(sender.due(soon), Some(soon + RETELL_INTERVAL));
        // ...until it's old, when there's nothing to wait for.
        assert_eq!(sender.due(start + RETELL), None);
    }

    #[test]
    fn what_is_held_is_retold_for_as_long_as_it_is() {
        let (mut sender, _) = pair();
        let start = Instant::now();
        sender.press(Press::Key(26), true, start);
        assert!(sender.take(start).is_some());
        let much_later = start + RETELL * 10;
        assert!(sender.take(much_later).is_some());
        assert_eq!(
            sender.due(much_later),
            Some(much_later + RETELL_INTERVAL),
            "it isn't new, but still there"
        );
        sender.press(Press::Key(26), false, much_later);
        assert!(sender.take(much_later).is_some());
        assert_eq!(sender.due(much_later + RETELL), None);
    }

    #[test]
    fn giving_the_mouse_back_lets_go() {
        let (mut sender, mut receiver) = pair();
        let now = Instant::now();
        sender.hold(true, now);
        sender.press(Press::Key(225), true, now);
        let first = sender.take(now).unwrap();
        let shift = Press::Key(225);
        assert_eq!(deliver(&first, &mut receiver), [Action::Press(shift, true)]);
        assert!(receiver.holds());
        sender.hold(false, now);
        let second = sender.take(now).unwrap();
        assert_eq!(
            deliver(&second, &mut receiver),
            [Action::Press(shift, false), Action::LetGo]
        );
        assert!(!receiver.holds());
    }

    #[test]
    fn what_is_lost_for_good_does_not_stay_held() {
        let (mut sender, mut receiver) = pair();
        let start = Instant::now();
        sender.press(Press::Key(26), true, start);
        deliver(&sender.take(start).unwrap(), &mut receiver);
        sender.press(Press::Key(26), false, start);
        let _lost = sender.take(start).unwrap();
        let later = start + RETELL * 2;
        sender.press(Press::Key(4), true, later);
        let next = sender.take(later).unwrap();
        assert_eq!(
            deliver(&next, &mut receiver),
            [Action::LetGo, Action::Press(Press::Key(4), true)]
        );
    }

    #[test]
    fn datagrams_are_small() {
        let (mut sender, _) = pair();
        let now = Instant::now();
        sender.number = u32::MAX;
        sender.next = u32::MAX - 60;
        sender.loan = Loan(u32::MAX);
        sender.hold(true, now);
        sender.nudge(i32::MIN, i32::MIN, now);
        sender.turn(i32::MIN, i32::MIN, now);
        sender.point(1.0, 1.0, now);
        for i in 0..MAX_EVENTS as u8 {
            sender.press(Press::Key(200 + i), true, now);
        }
        let datagram = sender.take(now).unwrap();
        assert!(datagram.len() <= MAX_INPUT, "{}", datagram.len());
    }
}
