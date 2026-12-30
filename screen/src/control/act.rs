//! The sharer's side: the mouse and keyboard of the viewer who was lent control do here what
//! they'd do there.
//!
//! Whose screen is shared lets them use all of it. Of a window, they get that window only: what
//! lies over it can't be clicked, and keys go nowhere while something else is in front. (That
//! keeps them from what they can't see. It isn't a wall: an app can be told to open others.)
//!
//! Windows doesn't let one app use another that runs as administrator, unless it does too, nor
//! the screen that asks whether to allow that. While such an app is in front, it may not even move
//! the pointer, and doesn't say so: hence it's looked whether that goes where it's put.

use super::{
    MARK, SHAPES,
    keys::{self, *},
};
use crate::{Network, capture::Target, lock, surface::Area};
use anyhow::Result;
use bytes::Bytes;
use koeyo_common::{
    datagram::{self, Kind},
    input::{Action, Button, InputReceiver, Look, Pointer, Press, SILENCE, Shape},
    proto::{Loan, SessionId},
};
use std::{
    collections::HashSet,
    mem::size_of,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint},
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::*,
    },
};

/// The pointer and the sharer's keys are looked at this often.
const LOOK: Duration = Duration::from_millis(15);

/// The viewer is told of the pointer at least this often.
const TOLD: Duration = Duration::from_millis(100);

/// When the pointer moves, though the viewer didn't move it for this long, the sharer did...
const THEIRS: Duration = Duration::from_millis(100);

/// ...and it's in the pictures for so long after, for the viewer to see where it goes.
const SEEN: Duration = Duration::from_secs(1);

/// For so long after the pointer was hidden, the viewer may not have heard yet, and still put it
/// somewhere rather than move the mouse: that isn't done. A game that took the mouse would take
/// the jump for a jerk of it, as browser games did whose pointer was put where the viewer's was.
const UNHEARD: Duration = Duration::from_millis(500);

/// Once the pointer didn't go where it was put, it's put there in another way too, for so long.
const HELPED: Duration = Duration::from_secs(5);

/// It's looked so many times whether that helps, until the sharer is told that it doesn't.
const LOOKS: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Whether the viewer's mouse and keyboard do something here now, rather than there.
    Held(bool),
    /// Whether the pointer is to be in the pictures.
    Pictured(bool),
    /// The sharer pressed Ctrl+Alt+Shift+Z, which takes control back.
    TakenBack,
    /// Windows doesn't let the viewer move the pointer.
    Blocked,
}

/// What's lent, and as whom.
#[derive(Clone, Copy, Debug)]
pub struct Terms {
    pub me: SessionId,
    pub loan: Loan,
    pub target: Target,
}

/// A viewer controls what's shared, until this is dropped.
pub struct Controlled {
    inbox: Sender<Bytes>,
    hands: Arc<Mutex<Hands>>,
}

impl Controlled {
    /// `alone` tells whether nobody else watches.
    pub fn start(
        terms: Terms,
        network: Arc<dyn Network>,
        alone: impl Fn() -> bool + Send + 'static,
        tell: impl Fn(Event) + Send + 'static,
    ) -> Result<Self> {
        let (inbox, messages) = mpsc::channel();
        let hands = Arc::new(Mutex::new(Hands::new(terms.target)));
        let actor = Actor {
            messages,
            hands: hands.clone(),
            receiver: InputReceiver::new(terms.loan),
            terms,
            network,
            alone: Box::new(alone),
            tell: Box::new(tell),
            heard: Instant::now(),
            pointed: None,
            seen: None,
            theirs: None,
            number: 0,
            told: None,
            pictured: true,
            stuck: Stuck::default(),
            repeat: Repeat::new(),
        };
        thread::Builder::new()
            .name("control".into())
            .spawn(move || actor.run())?;
        Ok(Self { inbox, hands })
    }

    /// Takes what's in a datagram of [`Kind::Input`] from the viewer.
    pub fn input(&self, content: Bytes) {
        let _ = self.inbox.send(content);
    }
}

impl Drop for Controlled {
    /// Nothing happens anymore once this returns, and nothing stays pressed.
    fn drop(&mut self) {
        lock(&self.hands).give_up();
    }
}

/// The thread that does it.
struct Actor {
    messages: Receiver<Bytes>,
    hands: Arc<Mutex<Hands>>,
    receiver: InputReceiver,
    terms: Terms,
    network: Arc<dyn Network>,
    alone: Box<dyn Fn() -> bool + Send>,
    tell: Box<dyn Fn(Event) + Send>,
    /// When the viewer was last heard.
    heard: Instant,
    /// When they moved the pointer last.
    pointed: Option<Instant>,
    /// Where the pointer was when it was last looked at.
    seen: Option<(i32, i32)>,
    /// When the sharer moved it last.
    theirs: Option<Instant>,
    /// Of the next [`Pointer`].
    number: u32,
    told: Option<(Instant, Look)>,
    pictured: bool,
    stuck: Stuck,
    repeat: Repeat,
}

impl Actor {
    fn run(mut self) {
        // (In pixels, whatever the app is.)
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let mut look = Instant::now();
        loop {
            let next = self.repeat.due().map_or(look, |due| due.min(look));
            let wait = next.saturating_duration_since(Instant::now());
            match self.messages.recv_timeout(wait) {
                Ok(content) => self.act(&content),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let now = Instant::now();
            if let Some(key) = self.repeat.take(now) {
                lock(&self.hands).key(key, true);
            }
            if now < look {
                continue;
            }
            look = now + LOOK;
            if is_taken_back() {
                lock(&self.hands).give_up();
                (self.tell)(Event::TakenBack);
                break;
            }
            if now > self.heard + SILENCE {
                // Nothing that's held would be let go of anymore.
                self.repeat.stop();
                lock(&self.hands).let_go();
            }
            self.look_at_pointer(now);
        }
        self.picture(true);
    }

    /// Does what the viewer's mouse and keyboard did.
    fn act(&mut self, content: &[u8]) {
        let held = self.receiver.holds();
        let mut hands = lock(&self.hands);
        let (pointed, repeat) = (&mut self.pointed, &mut self.repeat);
        let now = Instant::now();
        let is_new = self.receiver.receive(content, |action| {
            match action {
                Action::Point(..) | Action::Move(..) => *pointed = Some(now),
                Action::Press(Press::Key(key), down) => repeat.press(key, down, now),
                Action::LetGo => repeat.stop(),
                _ => {}
            }
            hands.act(action);
        });
        drop(hands);
        if is_new {
            self.heard = now;
        }
        let holds = self.receiver.holds();
        if holds != held {
            (self.tell)(Event::Held(holds));
        }
    }

    /// Tells the viewer how the pointer is, and has it in the pictures if they need that.
    fn look_at_pointer(&mut self, now: Instant) {
        if !self.receiver.holds() {
            (self.told, self.theirs) = (None, None);
            self.stuck = Stuck::default();
            let mut hands = lock(&self.hands);
            (hands.hidden, hands.aim) = (None, None);
            drop(hands);
            return self.picture(true);
        }
        let mut cursor = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        // (It can't be told while Windows asks something on a screen of its own.)
        if unsafe { GetCursorInfo(&mut cursor) }.is_err() {
            return;
        }
        let at = (cursor.ptScreenPos.x, cursor.ptScreenPos.y);
        let moved = self.seen.replace(at).is_some_and(|seen| seen != at);
        let shows = cursor.flags.0 & CURSOR_SHOWING.0 != 0 && !cursor.hCursor.is_invalid();
        let by_viewer = (self.pointed).is_some_and(|pointed| now <= pointed + THEIRS);
        if moved && shows && !by_viewer {
            self.theirs = Some(now);
        }
        self.help_pointer(at, moved, by_viewer && shows, now);
        let by_sharer = self.theirs.is_some_and(|theirs| now < theirs + SEEN);
        let look = match shape(cursor.hCursor) {
            // An app hid it. Games that take the mouse do, and go by how it moves: they put the
            // pointer back, or keep it in their window, which may be all of the screen. (Only
            // telling that from the window's size had browser games put the pointer where the
            // viewer's was.) Others hide it while one types, until the mouse moves it and it
            // shows again: then the viewer points again.
            _ if !shows => Look::Hidden,
            Some(shape) if !by_sharer && (self.alone)() => Look::Own(shape),
            _ => Look::Pictured,
        };
        {
            let hidden = &mut lock(&self.hands).hidden;
            *hidden = (look == Look::Hidden).then(|| hidden.unwrap_or(now));
        }
        self.picture(!matches!(look, Look::Own(_)));
        let is_news = (self.told).is_none_or(|(when, told)| told != look || now >= when + TOLD);
        let Some(area) = self.terms.target.area().filter(|_| is_news) else {
            return;
        };
        let pointer = Pointer {
            loan: self.terms.loan,
            number: self.number,
            at: share_of(area, at),
            look,
        };
        self.number = self.number.wrapping_add(1);
        self.told = Some((now, look));
        let datagram = datagram::encode(Kind::Pointer, self.terms.me, &pointer);
        self.network.send(datagram);
    }

    /// Sees to it that the pointer, which is there and `moved` or not, goes where the viewer
    /// just put it, if they did.
    fn help_pointer(&mut self, at: (i32, i32), moved: bool, pointed: bool, now: Instant) {
        let mut hands = lock(&self.hands);
        let aim = hands.aim.filter(|aim| pointed && is_reachable(*aim));
        match self.stuck.look(at, moved, aim) {
            Step::Fine => {}
            Step::Help(to) => {
                if hands.helped.is_none() {
                    tracing::info!("the pointer doesn't move: it's put there in another way");
                }
                hands.helped = Some(now);
                put_pointer(to);
            }
            Step::GiveUp => {
                drop(hands);
                tracing::warn!("Windows doesn't let the viewer move the pointer");
                (self.tell)(Event::Blocked);
            }
        }
    }

    fn picture(&mut self, pictured: bool) {
        if self.pictured != pictured {
            self.pictured = pictured;
            (self.tell)(Event::Pictured(pictured));
        }
    }
}

/// Finds out whether the pointer goes where it's put.
#[derive(Default)]
struct Stuck {
    /// How many times in a row it didn't.
    times: u32,
    /// The sharer knows.
    told: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Fine,
    /// It's to be put there in another way.
    Help((i32, i32)),
    /// That doesn't help either.
    GiveUp,
}

impl Stuck {
    /// The pointer is `at` there now, and `moved` since the last time or not. `aim` is where the
    /// viewer just put it, if they did.
    fn look(&mut self, at: (i32, i32), moved: bool, aim: Option<(i32, i32)>) -> Step {
        let Some(aim) = aim.filter(|aim| !moved && !is_near(at, *aim)) else {
            self.times = 0;
            return Step::Fine;
        };
        self.times += 1;
        if self.times >= LOOKS && !self.told {
            self.told = true;
            return Step::GiveUp;
        }
        Step::Help(aim)
    }
}

/// (It may be rounded.)
fn is_near(one: (i32, i32), other: (i32, i32)) -> bool {
    one.0.abs_diff(other.0) <= 2 && one.1.abs_diff(other.1) <= 2
}

/// Whether the pointer can be there: on a screen, and where no app keeps it from.
fn is_reachable((x, y): (i32, i32)) -> bool {
    let mut kept = RECT::default();
    let is_free = unsafe { GetClipCursor(&mut kept) }.is_err()
        || (kept.left..kept.right).contains(&x) && (kept.top..kept.bottom).contains(&y);
    is_free && !unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) }.is_invalid()
}

/// Puts the pointer there, rather than telling Windows that a mouse did.
fn put_pointer((x, y): (i32, i32)) {
    let _ = unsafe { SetCursorPos(x, y) };
}

/// Whether Ctrl+Alt+Shift+Z is held.
fn is_taken_back() -> bool {
    let held = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(key.0.into()) } < 0;
    held(VK_Z) && held(VK_CONTROL) && held(VK_MENU) && held(VK_SHIFT)
}

/// Which of Windows' pointers it is.
fn shape(cursor: HCURSOR) -> Option<Shape> {
    let is_it = |name| unsafe { LoadCursorW(None, name) }.is_ok_and(|known| known == cursor);
    let found = SHAPES.iter().find(|(_, name)| is_it(*name));
    found.map(|(shape, _)| *shape)
}

/// All screens together.
fn desktop() -> Area {
    let metric = |index| unsafe { GetSystemMetrics(index) };
    Area {
        x: metric(SM_XVIRTUALSCREEN),
        y: metric(SM_YVIRTUALSCREEN),
        width: metric(SM_CXVIRTUALSCREEN).max(1),
        height: metric(SM_CYVIRTUALSCREEN).max(1),
    }
}

/// The pixel that's so far across an area, from 0 to 65535.
fn pixel_of(area: Area, (x, y): (u16, u16)) -> (i32, i32) {
    let at = |share: u16, start: i32, length: i32| {
        let last = i64::from(length.max(1)) - 1;
        let max = i64::from(u16::MAX);
        start + ((i64::from(share) * last + max / 2) / max) as i32
    };
    (at(x, area.x, area.width), at(y, area.y, area.height))
}

/// How far across an area a pixel is.
fn share_of(area: Area, (x, y): (i32, i32)) -> (u16, u16) {
    let share = |at: i32, start: i32, length: i32| {
        let last = (i64::from(length) - 1).max(1);
        let from = (i64::from(at) - i64::from(start)).clamp(0, last);
        ((from * i64::from(u16::MAX) + last / 2) / last) as u16
    };
    (share(x, area.x, area.width), share(y, area.y, area.height))
}

/// What tells Windows to move the pointer to a pixel.
fn movement(desktop: Area, (x, y): (i32, i32)) -> MOUSEINPUT {
    // All of it is 65536 across there, and this is the middle of the pixel.
    let at = |at: i32, start: i32, length: i32| {
        let from = i64::from(at) - i64::from(start);
        ((from * 65536 + 32768) / i64::from(length)).clamp(0, 65535) as i32
    };
    MOUSEINPUT {
        dx: at(x, desktop.x, desktop.width),
        dy: at(y, desktop.y, desktop.height),
        dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        ..Default::default()
    }
}

/// What tells Windows that a button is pressed or released. Windows takes it for the one that's
/// there on the mouse, which may mean the other one here.
fn click(button: Button, down: bool, swapped: bool) -> MOUSEINPUT {
    let button = match button {
        Button::Left if swapped => Button::Right,
        Button::Right if swapped => Button::Left,
        button => button,
    };
    let (press, release, which) = match button {
        Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        Button::Back => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON1),
        Button::Forward => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON2),
    };
    MOUSEINPUT {
        mouseData: which.into(),
        dwFlags: if down { press } else { release },
        ..Default::default()
    }
}

fn is_swapped() -> bool {
    unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
}

/// What does it.
struct Hands {
    target: Target,
    held: HashSet<Press>,
    /// It's over: nothing is to be done anymore.
    over: bool,
    /// Since when the pointer is hidden, while the viewer holds it.
    hidden: Option<Instant>,
    /// Where they put it last, unless they moved the mouse since.
    aim: Option<(i32, i32)>,
    /// When that had to be done in another way last (see [`HELPED`]).
    helped: Option<Instant>,
}

impl Hands {
    fn new(target: Target) -> Self {
        Self {
            target,
            held: HashSet::new(),
            over: false,
            hidden: None,
            aim: None,
            helped: None,
        }
    }

    fn act(&mut self, action: Action) {
        if self.over {
            return;
        }
        match action {
            Action::Point(x, y) => {
                let area = self.target.area();
                let now = Instant::now();
                if let Some(area) = area.filter(|_| self.may_point(now)) {
                    let to = pixel_of(area, (x, y));
                    self.aim = Some(to);
                    mouse(movement(desktop(), to));
                    if self.helped.is_some_and(|helped| now < helped + HELPED) {
                        put_pointer(to);
                    }
                }
            }
            Action::Move(right, down) => {
                self.aim = None;
                mouse(MOUSEINPUT {
                    dx: right,
                    dy: down,
                    dwFlags: MOUSEEVENTF_MOVE,
                    ..Default::default()
                });
            }
            Action::Turn(vertical, horizontal) if self.is_pointed_at() => {
                for (turned, wheel) in [
                    (vertical, MOUSEEVENTF_WHEEL),
                    (horizontal, MOUSEEVENTF_HWHEEL),
                ] {
                    if turned != 0 {
                        mouse(MOUSEINPUT {
                            mouseData: turned.cast_unsigned(),
                            dwFlags: wheel,
                            ..Default::default()
                        });
                    }
                }
            }
            Action::Turn(..) => {}
            Action::Press(Press::Key(key), down) => self.key(key, down),
            Action::Press(Press::Button(button), down) => self.button(button, down),
            Action::LetGo => self.let_go(),
        }
    }

    /// Whether the pointer may be put where the viewer's is (see [`UNHEARD`]).
    fn may_point(&self, now: Instant) -> bool {
        self.hidden.is_none_or(|hidden| now >= hidden + UNHEARD)
    }

    fn button(&mut self, button: Button, down: bool) {
        let press = Press::Button(button);
        if down && !self.is_pointed_at() {
            self.bring_to_front();
            if !self.is_pointed_at() {
                return;
            }
        }
        let changed = match down {
            true => self.held.insert(press),
            false => self.held.remove(&press),
        };
        if changed {
            mouse(click(button, down, is_swapped()));
        }
    }

    /// Presses a key, again if it's held, or releases it.
    fn key(&mut self, key: u8, down: bool) {
        if self.over {
            return;
        }
        let press = Press::Key(key);
        if !down {
            if self.held.remove(&press) {
                keyboard(key, false);
            }
            return;
        }
        if let Target::Window(window) = self.target
            && (self.leaves_window(key) || !is_in_front(HWND(window as _)))
        {
            return;
        }
        self.held.insert(press);
        keyboard(key, true);
    }

    /// Whether a key would go elsewhere than the window, with those that are held.
    fn leaves_window(&self, key: u8) -> bool {
        let held = |keys: [u8; 2]| keys.iter().any(|key| self.held.contains(&Press::Key(*key)));
        let alt = held([LEFT_ALT, RIGHT_ALT]);
        let control = held([LEFT_CONTROL, RIGHT_CONTROL]);
        match key {
            LEFT_WIN | RIGHT_WIN => true,
            TAB => alt,
            ESCAPE => alt || control,
            _ => false,
        }
    }

    /// Whether what's under the pointer is for the viewer to use.
    fn is_pointed_at(&self) -> bool {
        let Target::Window(window) = self.target else {
            return true;
        };
        let mut at = POINT::default();
        unsafe { GetCursorPos(&mut at) }.is_ok()
            && is_part_of(unsafe { WindowFromPoint(at) }, HWND(window as _))
    }

    /// (Windows doesn't let every app do that at any time.)
    fn bring_to_front(&self) {
        if let Target::Window(window) = self.target {
            let _ = unsafe { SetForegroundWindow(HWND(window as _)) };
        }
    }

    /// Releases all that's held.
    fn let_go(&mut self) {
        for press in self.held.drain() {
            match press {
                Press::Key(key) => keyboard(key, false),
                Press::Button(button) => mouse(click(button, false, is_swapped())),
            }
        }
    }

    fn give_up(&mut self) {
        self.let_go();
        self.over = true;
    }
}

fn is_in_front(window: HWND) -> bool {
    is_part_of(unsafe { GetForegroundWindow() }, window)
}

/// Whether a window is this one, one that it opened, or in either.
fn is_part_of(window: HWND, this: HWND) -> bool {
    if window.is_invalid() {
        return false;
    }
    unsafe {
        let root = GetAncestor(window, GA_ROOT);
        if root == this || GetAncestor(window, GA_ROOTOWNER) == this {
            return true;
        }
        // Menus, and lists that drop down, may belong to nobody.
        let style = WINDOW_STYLE(GetWindowLongPtrW(root, GWL_STYLE) as u32);
        let is_menu = style.contains(WS_POPUP) && !style.contains(WS_CAPTION);
        let thread = |window| GetWindowThreadProcessId(window, None);
        is_menu && thread(root) == thread(this)
    }
}

fn mouse(input: MOUSEINPUT) {
    let mi = MOUSEINPUT {
        dwExtraInfo: MARK,
        ..input
    };
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi },
    });
}

fn keyboard(key: u8, down: bool) {
    if let Some(input) = keys::input(key, down) {
        let ki = KEYBDINPUT {
            dwExtraInfo: MARK,
            ..input
        };
        send(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        });
    }
}

/// Windows doesn't do it while it asks something on a screen of its own, say: then it's lost.
fn send(input: INPUT) {
    if unsafe { SendInput(&[input], size_of::<INPUT>() as i32) } == 0 {
        tracing::debug!("Windows didn't take some input");
    }
}

/// Keys that are held repeat, as the sharer has it. (Windows leaves that to keyboards.)
struct Repeat {
    delay: Duration,
    interval: Duration,
    next: Option<(u8, Instant)>,
}

impl Repeat {
    fn new() -> Self {
        let ask = |what, usual: u32| {
            let mut value = usual;
            let to = Some((&raw mut value).cast());
            let flags = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
            let _ = unsafe { SystemParametersInfoW(what, 0, to, flags) };
            value
        };
        Self::of(ask(SPI_GETKEYBOARDDELAY, 1), ask(SPI_GETKEYBOARDSPEED, 31))
    }

    /// Windows has four delays, of a quarter of a second each, and 32 speeds: from 2.5 to 30 a
    /// second.
    fn of(delay: u32, speed: u32) -> Self {
        let per_second = 2.5 + f64::from(speed.min(31)) * 27.5 / 31.0;
        Self {
            delay: Duration::from_millis(250) * (delay.min(3) + 1),
            interval: Duration::from_secs_f64(1.0 / per_second),
            next: None,
        }
    }

    /// The one that was pressed last repeats until it's released.
    fn press(&mut self, key: u8, down: bool, now: Instant) {
        if down {
            self.next = repeats(key).then(|| (key, now + self.delay));
        } else if self.next.is_some_and(|(repeats, _)| repeats == key) {
            self.next = None;
        }
    }

    const fn stop(&mut self) {
        self.next = None;
    }

    fn due(&self) -> Option<Instant> {
        self.next.map(|(_, due)| due)
    }

    /// The key to press again, if it's time.
    fn take(&mut self, now: Instant) -> Option<u8> {
        let (key, due) = self.next.filter(|(_, due)| *due <= now)?;
        // (Not all at once, if it was held up.)
        self.next = Some((key, now.max(due + self.interval)));
        Some(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Area = Area {
        x: -1920,
        y: 40,
        width: 1920,
        height: 1080,
    };

    #[test]
    fn pixels_are_where_they_were() {
        assert_eq!(pixel_of(AREA, (0, 0)), (-1920, 40));
        assert_eq!(pixel_of(AREA, (65535, 65535)), (-1, 1119));
        for at in [(-1920, 40), (-1919, 41), (-960, 500), (-1, 1119)] {
            assert_eq!(pixel_of(AREA, share_of(AREA, at)), at);
        }
        assert_eq!(share_of(AREA, (100, 0)), (65535, 0), "elsewhere");
        let dot = Area {
            width: 1,
            height: 1,
            ..AREA
        };
        assert_eq!(pixel_of(dot, (40000, 9)), (-1920, 40));
    }

    #[test]
    fn windows_is_told_the_middle_of_the_pixel() {
        let desktop = Area {
            x: -1920,
            y: -300,
            width: 1920 + 3440,
            height: 1740,
        };
        for at in [(-1920, -300), (0, 0), (1234, 567), (3439, 1439)] {
            let MOUSEINPUT { dx, dy, .. } = movement(desktop, at);
            let pixel = |told: i32, start: i32, length: i32| {
                start + (i64::from(told) * i64::from(length) / 65536) as i32
            };
            let reached = (
                pixel(dx, desktop.x, desktop.width),
                pixel(dy, desktop.y, desktop.height),
            );
            assert_eq!(reached, at);
        }
    }

    #[test]
    fn buttons_mean_the_same_if_they_are_swapped() {
        let flags = |button, swapped| click(button, true, swapped).dwFlags;
        assert_eq!(flags(Button::Left, false), MOUSEEVENTF_LEFTDOWN);
        assert_eq!(flags(Button::Left, true), MOUSEEVENTF_RIGHTDOWN);
        assert_eq!(flags(Button::Right, true), MOUSEEVENTF_LEFTDOWN);
        assert_eq!(flags(Button::Middle, true), MOUSEEVENTF_MIDDLEDOWN);
        let forward = click(Button::Forward, false, false);
        assert_eq!(forward.dwFlags, MOUSEEVENTF_XUP);
        assert_eq!(forward.mouseData, u32::from(XBUTTON2));
    }

    #[test]
    fn keys_repeat_while_they_are_held() {
        let start = Instant::now();
        let mut repeat = Repeat::of(0, 31);
        let (delay, interval) = (repeat.delay, repeat.interval);
        assert_eq!(delay, Duration::from_millis(250));
        repeat.press(4, true, start);
        assert_eq!(repeat.take(start + delay / 2), None);
        assert_eq!(repeat.take(start + delay), Some(4));
        assert_eq!(repeat.due(), Some(start + delay + interval));
        assert_eq!(repeat.take(start + delay), None);
        // The last one does, and modifiers don't.
        repeat.press(5, true, start);
        repeat.press(4, false, start);
        assert_eq!(repeat.take(start + delay), Some(5));
        repeat.press(LEFT_SHIFT, true, start);
        assert_eq!(repeat.due(), None);
        repeat.press(5, true, start);
        repeat.press(5, false, start);
        assert_eq!(repeat.due(), None);
    }

    /// (Nothing is really pressed here.)
    #[test]
    fn windows_are_not_left() {
        let mut hands = Hands::new(Target::Window(0));
        assert!(hands.leaves_window(LEFT_WIN) && !hands.leaves_window(TAB));
        hands.held.insert(Press::Key(RIGHT_ALT));
        assert!(hands.leaves_window(TAB) && hands.leaves_window(ESCAPE));
        assert!(!hands.leaves_window(4));
        hands.held.clear();
        // There's no such window, so nothing of it is in front.
        hands.act(Action::Press(Press::Key(4), true));
        assert!(hands.held.is_empty());
        hands.give_up();
        hands.target = Target::Screen(0);
        hands.act(Action::Press(Press::Key(4), true));
        assert!(hands.held.is_empty());
    }

    #[test]
    fn a_pointer_that_does_not_move_is_helped() {
        let mut stuck = Stuck::default();
        let (here, there) = ((100, 100), (300, 200));
        // Nobody put it anywhere, it's there, it's on its way, or the sharer has it.
        assert_eq!(stuck.look(here, false, None), Step::Fine);
        assert_eq!(stuck.look((301, 199), false, Some(there)), Step::Fine);
        assert_eq!(stuck.look(here, true, Some(there)), Step::Fine);
        // It doesn't move, until it's helped.
        assert_eq!(stuck.look(here, false, Some(there)), Step::Help(there));
        assert_eq!(stuck.look(there, true, Some(there)), Step::Fine);
        // Nothing helps, which is told once.
        for _ in 1..LOOKS {
            assert_eq!(stuck.look(here, false, Some(there)), Step::Help(there));
        }
        assert_eq!(stuck.look(here, false, Some(there)), Step::GiveUp);
        assert_eq!(stuck.look(here, false, Some(there)), Step::Help(there));
    }

    #[test]
    fn a_pointer_that_just_hid_is_not_put_anywhere() {
        let mut hands = Hands::new(Target::Screen(0));
        let start = Instant::now();
        assert!(hands.may_point(start));
        hands.hidden = Some(start);
        assert!(!hands.may_point(start + UNHEARD / 2));
        // A viewer who never stops pointing isn't stuck.
        assert!(hands.may_point(start + UNHEARD));
    }
}
