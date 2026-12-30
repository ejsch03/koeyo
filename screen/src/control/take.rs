//! The viewer's side: once they're lent control, their mouse and keyboard are the sharer's
//! whenever they say so, until they take them back. Ctrl+Alt+Shift+Z does either.
//!
//! Meanwhile the mouse stays on the picture, and neither it nor the keyboard does anything here:
//! that goes for Alt+Tab and the Windows key too. Only what Windows keeps to itself still works,
//! such as Ctrl+Alt+Delete. When another window gets in front, nothing stays pressed, and it goes
//! on once the app is back.
//!
//! Keys are heard two ways: by a hook, which comes before everything else and keeps Alt+Tab and
//! the Windows key from doing anything, and as the app's own windows would hear them (raw input),
//! for when Windows doesn't call the hook. On one viewer's PC (Windows 11, build 26300) it never
//! called any keyboard hook while the window in front was the hooking app's own, which is just
//! when it's needed here, though it did otherwise, and it called the mouse's either way. There,
//! Alt+Tab and the Windows key still do what they do. Meanwhile the app's own windows don't hear
//! of keys, nor do other apps' shortcuts. Should they hear of some all the same, the app says so
//! ([`Controller::typed`]), and those go to the sharer too.
//!
//! The mouse is heard both ways, too: what raw input tells of it counts once its hook is silent.
//! Then the picture's window gets what's done with it, and does nothing. And while only the mouse's
//! motion counts, which raw input tells, the hook does if that's silent. (Otherwise a pointer that
//! hid while someone typed would never show again: it takes a movement for that.)
//!
//! A thread of its own does it, so it waits for nothing that the app does.

use super::{MARK, keys::*};
use crate::{
    Network,
    capture::Waker,
    surface::{Area, Canvas},
};
use anyhow::{Context as _, Result};
use bytes::Bytes;
use koeyo_common::{
    datagram,
    input::{Button, InputSender, Look, Pointer, Press, Shape},
    proto::{Loan, SessionId},
    video::is_newer,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    mem::size_of,
    sync::{
        Arc, OnceLock,
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST},
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Input::{
                KeyboardAndMouse::{VIRTUAL_KEY, VK_NUMLOCK, VK_PAUSE},
                *,
            },
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

/// It's looked this often whether the window is still in front, and where it is.
const LOOK: Duration = Duration::from_millis(50);

/// The hooks are made anew this often, and when the mouse and keyboard become the sharer's.
/// Windows quietly drops one that it once found too slow, and another app's that came later
/// may keep what's typed from this one: the newest is first to hear of it.
const REHOOK: Duration = Duration::from_secs(1);

/// What the app's windows hear of a key is no news for this long after it was heard here: they may
/// only get to it a little later.
const KNOWN: Duration = Duration::from_secs(1);

/// While the mouse moves and its hook is silent, the pointer is looked at this often, for that
/// long: raw input may tell of a movement before the pointer goes along.
const FOLLOW: Duration = Duration::from_millis(4);
const FOLLOWED: Duration = Duration::from_millis(100);

/// Raw input tells of a motion that the hook heard of by then, or not at all.
const OWED: Duration = Duration::from_millis(30);

enum Order {
    /// The viewer hands their mouse and keyboard to the sharer, or takes them back.
    Hold(bool),
    /// One of the app's windows heard of this key.
    Typed(Key),
    /// How the sharer's pointer is.
    Pointer(Bytes),
}

/// The viewer may control what they watch, until this is dropped.
pub struct Controller {
    /// Gone once it's over.
    orders: Option<Sender<Order>>,
    waker: Waker,
    thread: Option<JoinHandle<()>>,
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
        let waker = Waker::new()?;
        let wakes = waker.clone();
        let start = move || {
            let hands = Hands {
                app: unsafe { GetAncestor(canvas.window(), GA_ROOT) },
                canvas,
                sender: InputSender::new(me, loan),
                loan,
                network,
                tell: Box::new(tell),
                wants: false,
                at_work: None,
                down: HashSet::new(),
                kept: HashSet::new(),
                heard: HashMap::new(),
                caught: None,
                pointer: None,
                moved: None,
                owed: None,
                is_deaf: false,
                look: Look::Own(Shape::Arrow),
                at: (0, 0),
                newest: None,
                keyboard: None,
                typing: None,
                hooked: None,
            };
            if let Err(e) = run(hands, &inbox, &wakes) {
                tracing::error!("can't control what's shared: {e:#}");
            }
        };
        let thread = thread::Builder::new().name("hands".into()).spawn(start)?;
        Ok(Self {
            orders: Some(orders),
            waker,
            thread: Some(thread),
        })
    }

    fn order(&self, order: Order) {
        if let Some(orders) = &self.orders {
            let _ = orders.send(order);
            self.waker.wake();
        }
    }

    /// Hands the viewer's mouse and keyboard to the sharer, or takes them back.
    pub fn hold(&self, hold: bool) {
        self.order(Order::Hold(hold));
    }

    /// One of the app's windows heard that a key was pressed or released: the one with this scan
    /// code, with 0xe000 added if it's an extended one.
    pub fn typed(&self, scan: u32, up: bool) {
        self.order(Order::Typed(Key::typed(scan, up)));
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
        self.waker.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

thread_local! {
    /// For what Windows calls on that thread.
    static HANDS: RefCell<Option<Hands>> = const { RefCell::new(None) };
}

/// Does something with them, unless something is being done with them already: what Windows
/// calls may come from within.
fn with<T>(act: impl FnOnce(&mut Hands) -> T) -> Option<T> {
    HANDS.with(|hands| hands.try_borrow_mut().ok()?.as_mut().map(act))
}

fn run(hands: Hands, inbox: &Receiver<Order>, waker: &Waker) -> Result<()> {
    unsafe {
        // (In pixels, whatever the app is.)
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    HANDS.set(Some(hands));
    let keyboard = Hook::new(WH_KEYBOARD_LL, on_key).context("catching the keyboard")?;
    let typing = (Listening::start(KEYBOARD))
        .inspect_err(|e| tracing::warn!("can't hear what's typed: {e:#}"))
        .ok();
    with(|hands| {
        hands.keyboard = Some(keyboard);
        hands.typing = typing;
        hands.hooked = Some(Instant::now());
    });
    loop {
        let more = with(|hands| {
            loop {
                match inbox.try_recv() {
                    Ok(order) => hands.follow(order),
                    Err(TryRecvError::Empty) => return true,
                    Err(TryRecvError::Disconnected) => return false,
                }
            }
        });
        if more != Some(true) {
            break;
        }
        let wait = with(|hands| {
            hands.keep_up();
            hands.rehook();
            hands.send();
            hands.wait()
        });
        waker.wait_or_message(wait.unwrap_or(LOOK));
        let mut message = MSG::default();
        // (This is what calls the hooks.)
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&message) };
        }
    }
    with(|hands| {
        hands.set_at_work(false);
        hands.send();
    });
    HANDS.set(None);
    Ok(())
}

/// Something that Windows calls for all that's typed, or done with the mouse, before any app
/// gets it.
struct Hook {
    hook: HHOOK,
    what: WINDOWS_HOOK_ID,
    proc: HookProc,
}

type HookProc = unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT;

impl Hook {
    fn new(what: WINDOWS_HOOK_ID, proc: HookProc) -> Result<Self> {
        let hook = unsafe {
            let module = GetModuleHandleW(None)?;
            SetWindowsHookExW(what, Some(proc), Some(module.into()), 0)?
        };
        Ok(Self { hook, what, proc })
    }

    /// Makes it anew, which makes it the first that Windows calls (see [`REHOOK`]). The new one
    /// is there before the old one goes.
    fn renew(&mut self) {
        match Self::new(self.what, self.proc) {
            Ok(new) => *self = new,
            Err(e) => tracing::warn!("can't hook again: {e:#}"),
        }
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWindowsHookEx(self.hook) };
    }
}

extern "system" fn on_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: that's what it is, for this hook.
        let key = unsafe { *(l.0 as *const KBDLLHOOKSTRUCT) };
        if key.dwExtraInfo != MARK && with(|hands| hands.key(&Key::hooked(&key))) == Some(true) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

extern "system" fn on_mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: that's what it is, for this hook.
        let mouse = unsafe { *(l.0 as *const MSLLHOOKSTRUCT) };
        let what = w.0 as u32;
        if mouse.dwExtraInfo != MARK && with(|hands| hands.mouse(what, &mouse)) == Some(true) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

/// What's heard of a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    name: VIRTUAL_KEY,
    scan: u32,
    extended: bool,
    up: bool,
}

/// Raw input's "too much at once", and what it calls the keys that it makes up as parts of
/// others (Pause's second half, the Shift before Print Screen).
const NO_KEY: u16 = 0xff;

impl Key {
    /// As the hook hears it.
    fn hooked(key: &KBDLLHOOKSTRUCT) -> Self {
        Self {
            name: VIRTUAL_KEY(key.vkCode as u16),
            scan: key.scanCode,
            extended: key.flags.contains(LLKHF_EXTENDED),
            up: key.flags.contains(LLKHF_UP),
        }
    }

    /// As the app's windows did hear it. (Those that share a scan code have others there.)
    fn typed(scan: u32, up: bool) -> Self {
        Self {
            name: match scan {
                0x45 => VK_PAUSE,
                0xe045 => VK_NUMLOCK,
                _ => VIRTUAL_KEY(0),
            },
            scan: scan & 0xff,
            extended: scan & 0xe000 == 0xe000,
            up,
        }
    }

    /// As the app's windows would hear it, if it's a key.
    fn raw(keyboard: &RAWKEYBOARD) -> Option<Self> {
        if keyboard.MakeCode == NO_KEY || keyboard.VKey == NO_KEY {
            return None;
        }
        let flags = u32::from(keyboard.Flags);
        Some(Self {
            name: VIRTUAL_KEY(keyboard.VKey),
            scan: keyboard.MakeCode.into(),
            extended: flags & RI_KEY_E0 != 0,
            up: flags & RI_KEY_BREAK != 0,
        })
    }
}

/// What the thread works with.
struct Hands {
    app: HWND,
    canvas: Canvas,
    sender: InputSender,
    loan: Loan,
    network: Arc<dyn Network>,
    tell: Box<dyn Fn(bool) + Send>,
    /// The viewer wants their mouse and keyboard to be the sharer's.
    wants: bool,
    /// They are, as the app is in front.
    at_work: Option<AtWork>,
    /// Keys that are held here, whoever they're for...
    down: HashSet<u8>,
    /// ...and those of them that nothing here knows of.
    kept: HashSet<u8>,
    /// When each was heard of last, other than by the app's windows.
    heard: HashMap<u8, Instant>,
    /// When the mouse's hook was called last.
    caught: Option<Instant>,
    /// Where the pointer was here when it was last looked at, and when it moved since then without
    /// the hook having told.
    pointer: Option<POINT>,
    moved: Option<Instant>,
    /// While only the mouse's motion counts: what the hook heard of it that raw input didn't tell
    /// yet, since when, and whether that doesn't tell of any.
    owed: Option<(Instant, (i32, i32))>,
    is_deaf: bool,
    /// The sharer's pointer, as they said last.
    look: Look,
    at: (u16, u16),
    /// The number of what they said.
    newest: Option<u32>,
    /// What catches the keyboard, once the thread runs...
    keyboard: Option<Hook>,
    /// ...and what hears it as the app's windows would.
    typing: Option<Listening>,
    /// When the hooks were made anew last, if they're not to be made anew at once.
    hooked: Option<Instant>,
}

// SAFETY: windows may be known to any thread.
unsafe impl Send for Hands {}

/// What's only there while the mouse and keyboard are the sharer's.
struct AtWork {
    mouse: Hook,
    /// What hears it as the app's windows would.
    motion: Option<Listening>,
    /// While only its motion counts: where the pointer stays. (That's for games that take the
    /// mouse.)
    kept_at: Option<RECT>,
    /// Where the mouse is kept.
    clip: RECT,
}

impl Hands {
    fn follow(&mut self, order: Order) {
        match order {
            Order::Hold(hold) => self.hold(hold),
            Order::Typed(key) => self.typed(&key),
            Order::Pointer(content) => {
                let pointer = datagram::decode::<Pointer>(&content);
                let Some(pointer) = pointer.filter(|pointer| pointer.loan == self.loan) else {
                    return;
                };
                if (self.newest).is_none_or(|newest| is_newer(pointer.number, newest)) {
                    self.newest = Some(pointer.number);
                    self.at = pointer.at;
                    self.set_look(pointer.look);
                }
            }
        }
    }

    fn hold(&mut self, hold: bool) {
        if self.wants != hold {
            self.wants = hold;
            (self.tell)(hold);
            self.keep_up();
        }
    }

    /// Whether the app is in front, and the picture shows.
    fn is_ready(&self) -> bool {
        unsafe {
            GetForegroundWindow() == self.app && IsWindowVisible(self.canvas.window()).as_bool()
        }
    }

    /// Goes by how things are now.
    fn keep_up(&mut self) {
        let ready = self.is_ready();
        if !ready {
            // What's released elsewhere may never be heard of here.
            self.down.clear();
            self.kept.clear();
        }
        self.set_at_work(self.wants && ready);
        self.keep_mouse_in();
        self.follow_pointer(Instant::now());
        self.pay(Instant::now());
    }

    /// Makes the hooks anew, if it's time (see [`REHOOK`]).
    fn rehook(&mut self) {
        let now = Instant::now();
        if self.hooked.is_some_and(|hooked| now < hooked + REHOOK) {
            return;
        }
        self.hooked = Some(now);
        if let Some(keyboard) = &mut self.keyboard {
            keyboard.renew();
        }
        if let Some(at_work) = &mut self.at_work {
            at_work.mouse.renew();
            // (In case the app's own windows took that back.)
            if let Some(Err(e)) = at_work.motion.as_ref().map(|motion| motion.listen(false)) {
                tracing::warn!("can't follow the mouse's motion: {e}");
            }
        }
        self.keep_keys();
    }

    /// Keys aren't typed into the app's own windows while they're the sharer's.
    fn keep_keys(&self) {
        if let Some(typing) = &self.typing
            && let Err(e) = typing.listen(self.at_work.is_some())
        {
            tracing::warn!("can't hear what's typed: {e}");
        }
    }

    /// The mouse and the keyboard are the sharer's now, or the viewer's again.
    fn set_at_work(&mut self, at_work: bool) {
        if self.at_work.is_some() == at_work {
            return;
        }
        let now = Instant::now();
        if at_work {
            let mouse = match Hook::new(WH_MOUSE_LL, on_mouse) {
                Ok(mouse) => mouse,
                Err(e) => {
                    tracing::error!("can't catch the mouse: {e:#}");
                    self.wants = false;
                    return (self.tell)(false);
                }
            };
            let motion = (Listening::start(MOUSE))
                .inspect_err(|e| tracing::warn!("can't follow the mouse's motion: {e:#}"))
                .ok();
            self.at_work = Some(AtWork {
                mouse,
                motion,
                kept_at: None,
                clip: RECT::default(),
            });
            // The keyboard's is made anew too, to come first as well: right after this, as a hook
            // may be what called it.
            self.hooked = None;
            self.sender.hold(true, now);
            self.keep_mouse_in();
            self.pointer = pointer_at();
            if let Some(at) = self.pointer {
                self.point(at, now);
            }
            self.set_look(Look::Own(Shape::Arrow));
        } else {
            // (The motion's end may move the pointer, which is for the sharer no more.)
            self.at_work = None;
            self.sender.hold(false, now);
            let _ = unsafe { ClipCursor(None) };
            self.canvas.look(None);
        }
        self.keep_keys();
    }

    /// Where the picture is on the screen, and what of it shows.
    fn places(&self) -> Option<(Area, Area)> {
        let (seen, picture) = self.canvas.on_screen()?;
        let right = (seen.x + seen.width).min(picture.x + picture.width);
        let bottom = (seen.y + seen.height).min(picture.y + picture.height);
        let (x, y) = (seen.x.max(picture.x), seen.y.max(picture.y));
        let shown = Area {
            x,
            y,
            width: right - x,
            height: bottom - y,
        };
        (shown.width > 0 && shown.height > 0).then_some((picture, shown))
    }

    /// Keeps the mouse on what shows of the picture, wherever that is by now; or where it is, if
    /// only its motion counts.
    fn keep_mouse_in(&mut self) {
        let Some((_, shown)) = self.places() else {
            return;
        };
        let Some(AtWork { kept_at, clip, .. }) = &mut self.at_work else {
            return;
        };
        let wanted = kept_at.unwrap_or(RECT {
            left: shown.x,
            top: shown.y,
            right: shown.x + shown.width,
            bottom: shown.y + shown.height,
        });
        // (Windows lets it go by itself now and then. What it keeps it to is within the screens.)
        let mut now = RECT::default();
        let _ = unsafe { GetClipCursor(&mut now) };
        if now != *clip || *clip == RECT::default() || *clip != wanted {
            let _ = unsafe { ClipCursor(Some(&wanted)) };
            *clip = wanted;
        }
    }

    /// The pointer is there on the screen.
    fn point(&mut self, at: POINT, now: Instant) {
        if let Some((picture, _)) = self.places() {
            let share =
                |at: i32, start: i32, length: i32| (at - start) as f32 / (length - 1).max(1) as f32;
            let x = share(at.x, picture.x, picture.width);
            let y = share(at.y, picture.y, picture.height);
            self.sender.point(x, y, now);
        }
    }

    /// The sharer's pointer looks like this now.
    fn set_look(&mut self, look: Look) {
        self.look = look;
        let Some(at_work) = &mut self.at_work else {
            return;
        };
        let only_motion = look == Look::Hidden && at_work.motion.is_some();
        if at_work.kept_at.is_some() != only_motion {
            self.owed = None;
            let ended = at_work.kept_at.take().is_some();
            if only_motion {
                let at = pointer_at().unwrap_or_default();
                at_work.kept_at = Some(RECT {
                    left: at.x,
                    top: at.y,
                    right: at.x + 1,
                    bottom: at.y + 1,
                });
            }
            self.keep_mouse_in();
            if ended && let Some((picture, _)) = self.places() {
                // It comes back where the sharer's is, so that doesn't jump.
                let at = |share: u16, start: i32, length: i32| {
                    start + (i64::from(share) * i64::from(length - 1) / 65535) as i32
                };
                let x = at(self.at.0, picture.x, picture.width);
                let y = at(self.at.1, picture.y, picture.height);
                let _ = unsafe { SetCursorPos(x, y) };
                self.pointer = pointer_at();
            }
        }
        self.canvas.look(Some(look));
    }

    /// Takes what's heard of a key. Returns whether nothing here is to get it. (It may be heard
    /// both ways: the second time, it's nothing new.)
    fn key(&mut self, key: &Key) -> bool {
        if !self.is_ready() {
            return false;
        }
        let is_at_work = self.at_work.is_some();
        // With AltGr, Windows makes up a Ctrl, which the sharer's does by itself.
        if key.scan & 0x200 != 0 {
            return is_at_work;
        }
        let Some(usage) = usage(key.name, key.scan, key.extended) else {
            return is_at_work;
        };
        let now = Instant::now();
        self.heard.insert(usage, now);
        self.press(usage, key.up, now)
    }

    /// Takes what the app's windows heard of a key, if that's news.
    fn typed(&mut self, key: &Key) {
        let usage = usage(key.name, key.scan, key.extended);
        let now = Instant::now();
        if let Some(usage) = usage.filter(|usage| self.is_news(*usage, now) && self.is_ready()) {
            self.press(usage, key.up, now);
        }
    }

    /// Whether what the app's windows hear of a key now wasn't heard here.
    fn is_news(&self, usage: u8, now: Instant) -> bool {
        let heard = self.heard.get(&usage);
        heard.is_none_or(|heard| now >= *heard + KNOWN)
    }

    /// A key was pressed, or is still, or was released. Returns whether nothing here is to get it.
    fn press(&mut self, usage: u8, up: bool, now: Instant) -> bool {
        if up {
            self.down.remove(&usage);
            self.sender.press(Press::Key(usage), false, now);
            self.send();
            return self.kept.remove(&usage);
        }
        // (It tells of them again and again while they're held.)
        let is_new = self.down.insert(usage);
        if is_new && usage == Z && self.has_modifiers() {
            self.hold(!self.wants);
            self.kept.insert(usage);
            self.send();
            return true;
        }
        if is_new && self.at_work.is_some() {
            self.kept.insert(usage);
            self.sender.press(Press::Key(usage), true, now);
            self.send();
        }
        self.kept.contains(&usage)
    }

    /// Whether Ctrl, Alt and Shift are held.
    fn has_modifiers(&self) -> bool {
        let held = |one, other| self.down.contains(&one) || self.down.contains(&other);
        held(LEFT_CONTROL, RIGHT_CONTROL)
            && held(LEFT_ALT, RIGHT_ALT)
            && held(LEFT_SHIFT, RIGHT_SHIFT)
    }

    /// Whether the mouse's hook is silent. (What raw input tells comes after it was called.)
    fn is_unheard(&self, now: Instant) -> bool {
        self.caught.is_none_or(|caught| now >= caught + KNOWN)
    }

    /// Puts the sharer's pointer where it is here, if the mouse's hook doesn't tell.
    fn follow_pointer(&mut self, now: Instant) {
        let counts = |at_work: &AtWork| at_work.kept_at.is_none();
        if !self.at_work.as_ref().is_some_and(counts) || !self.is_unheard(now) {
            return;
        }
        let at = pointer_at();
        if at != self.pointer {
            self.pointer = at;
            self.moved = Some(now);
            if let Some(at) = at {
                self.point(at, now);
            }
        }
    }

    /// Raw input told how far the mouse moved.
    fn motion(&mut self, by: (i32, i32), now: Instant) {
        (self.owed, self.is_deaf) = (None, false);
        self.sender.nudge(by.0, by.1, now);
    }

    /// The hook heard that the mouse moved so far, which raw input tells better: without what
    /// this Windows makes of it. If it does.
    fn owe(&mut self, by: (i32, i32), now: Instant) {
        if by == (0, 0) {
            return;
        }
        if self.is_deaf {
            return self.sender.nudge(by.0, by.1, now);
        }
        let (_, owed) = self.owed.get_or_insert((now, (0, 0)));
        *owed = (owed.0 + by.0, owed.1 + by.1);
    }

    /// Goes by what the hook heard, if raw input didn't tell of it. (That's for when all that came
    /// was taken: if this thread was held up, raw input may still be waiting for it.)
    fn pay(&mut self, now: Instant) {
        if let Some((_, by)) = self.owed.take_if(|(since, _)| now >= *since + OWED) {
            if !self.is_deaf {
                tracing::warn!("raw input doesn't tell of the mouse's motion: the hook does");
            }
            self.is_deaf = true;
            self.sender.nudge(by.0, by.1, now);
        }
    }

    /// Takes what raw input tells of the mouse: its motion, if that's what counts, and everything
    /// if its hook is silent.
    fn raw_mouse(&mut self, mouse: &RAWMOUSE) {
        let Some(at_work) = &self.at_work else {
            return;
        };
        let only_motion = at_work.kept_at.is_some();
        if !self.is_ready() {
            return;
        }
        let now = Instant::now();
        // (Those that tell where they are, such as tablets, have no motion to speak of.)
        let moves = mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 == 0;
        if only_motion && moves && (mouse.lLastX, mouse.lLastY) != (0, 0) {
            self.motion((mouse.lLastX, mouse.lLastY), now);
        }
        if self.is_unheard(now) {
            self.moved = Some(now);
            self.follow_pointer(now);
            let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 };
            let (buttons, turned) = done(mouse, swapped);
            for (button, down) in buttons {
                self.sender.press(Press::Button(button), down, now);
            }
            if turned != (0, 0) {
                self.sender.turn(turned.0, turned.1, now);
            }
        }
        self.send();
    }

    /// Takes what a hook tells of the mouse. Returns whether nothing here is to get it.
    fn mouse(&mut self, what: u32, mouse: &MSLLHOOKSTRUCT) -> bool {
        let Some(at_work) = &self.at_work else {
            return false;
        };
        let kept_at = at_work.kept_at;
        let now = Instant::now();
        self.caught = Some(now);
        if !self.is_ready() {
            return false;
        }
        if let Some(kept) = kept_at {
            // (It's told where the pointer would go, which it doesn't.)
            self.owe((mouse.pt.x - kept.left, mouse.pt.y - kept.top), now);
        } else {
            self.pointer = Some(mouse.pt);
            self.point(mouse.pt, now);
        }
        let data = (mouse.mouseData >> 16) as u16;
        let side = match data {
            XBUTTON1 => Button::Back,
            _ => Button::Forward,
        };
        let button = match what {
            WM_LBUTTONDOWN | WM_LBUTTONUP => Some(Button::Left),
            WM_RBUTTONDOWN | WM_RBUTTONUP => Some(Button::Right),
            WM_MBUTTONDOWN | WM_MBUTTONUP => Some(Button::Middle),
            WM_XBUTTONDOWN | WM_XBUTTONUP => Some(side),
            _ => None,
        };
        let turned = i32::from(data.cast_signed());
        match what {
            WM_MOUSEWHEEL => self.sender.turn(turned, 0, now),
            WM_MOUSEHWHEEL => self.sender.turn(0, turned, now),
            _ => {}
        }
        if let Some(button) = button {
            let down = matches!(
                what,
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
            );
            self.sender.press(Press::Button(button), down, now);
        }
        self.send();
        // The pointer itself moves.
        what != WM_MOUSEMOVE
    }

    /// Tells the sharer what there is to tell by now.
    fn send(&mut self) {
        if let Some(datagram) = self.sender.take(Instant::now()) {
            self.network.send(datagram);
        }
    }

    /// How long there's nothing to do, if nothing happens.
    fn wait(&self) -> Duration {
        let now = Instant::now();
        let due = self.sender.due(now);
        let follows = self.moved.is_some_and(|moved| now < moved + FOLLOWED);
        let look = match self.owed {
            Some((since, _)) => (since + OWED).saturating_duration_since(now),
            None if follows => FOLLOW,
            None => LOOK,
        };
        due.map_or(look, |due| due.saturating_duration_since(now).min(look))
    }
}

/// What raw input tells of buttons, and how far the wheels turned: away from the user, and to the
/// right. (It goes by where the buttons are, so those that are `swapped` mean the other one.)
fn done(mouse: &RAWMOUSE, swapped: bool) -> (Vec<(Button, bool)>, (i32, i32)) {
    // SAFETY: both are numbers.
    let (flags, turned) = unsafe {
        let buttons = mouse.Anonymous.Anonymous;
        (u32::from(buttons.usButtonFlags), buttons.usButtonData)
    };
    let (left, right) = match swapped {
        true => (Button::Right, Button::Left),
        false => (Button::Left, Button::Right),
    };
    let buttons = [
        (RI_MOUSE_LEFT_BUTTON_DOWN, left, true),
        (RI_MOUSE_LEFT_BUTTON_UP, left, false),
        (RI_MOUSE_RIGHT_BUTTON_DOWN, right, true),
        (RI_MOUSE_RIGHT_BUTTON_UP, right, false),
        (RI_MOUSE_MIDDLE_BUTTON_DOWN, Button::Middle, true),
        (RI_MOUSE_MIDDLE_BUTTON_UP, Button::Middle, false),
        (RI_MOUSE_BUTTON_4_DOWN, Button::Back, true),
        (RI_MOUSE_BUTTON_4_UP, Button::Back, false),
        (RI_MOUSE_BUTTON_5_DOWN, Button::Forward, true),
        (RI_MOUSE_BUTTON_5_UP, Button::Forward, false),
    ];
    let pressed = buttons.into_iter().filter(|(flag, ..)| flags & flag != 0);
    let turned = i32::from(turned.cast_signed());
    let by = |wheel| if flags & wheel != 0 { turned } else { 0 };
    (
        pressed.map(|(_, button, down)| (button, down)).collect(),
        (by(RI_MOUSE_WHEEL), by(RI_MOUSE_HWHEEL)),
    )
}

fn pointer_at() -> Option<POINT> {
    let mut at = POINT::default();
    unsafe { GetCursorPos(&mut at) }.ok()?;
    Some(at)
}

/// Mice and keyboards, as Windows has them.
const MOUSE: RAWINPUTDEVICE = RAWINPUTDEVICE {
    usUsagePage: 1,
    usUsage: 2,
    dwFlags: RIDEV_INPUTSINK,
    hwndTarget: HWND(std::ptr::null_mut()),
};
const KEYBOARD: RAWINPUTDEVICE = RAWINPUTDEVICE {
    usUsage: 6,
    ..MOUSE
};

/// Hears what all mice or all keyboards do, until it's dropped: then whoever in this app heard of
/// them before does again. (An app has one that does, of each kind.)
struct Listening {
    /// One of this thread's, which only hears of that.
    window: HWND,
    kind: RAWINPUTDEVICE,
    before: Option<RAWINPUTDEVICE>,
}

impl Listening {
    fn start(kind: RAWINPUTDEVICE) -> Result<Self> {
        static CLASS: OnceLock<u16> = OnceLock::new();
        let window = unsafe {
            let module = GetModuleHandleW(None)?;
            CLASS.get_or_init(|| {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(on_input),
                    hInstance: module.into(),
                    lpszClassName: w!("koeyo input"),
                    ..Default::default()
                })
            });
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("koeyo input"),
                None,
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(module.into()),
                None,
            )?
        };
        let listening = Self {
            window,
            kind,
            before: registered(kind),
        };
        listening.listen(false)?;
        Ok(listening)
    }

    /// Hears of it from now on, and whether the app's windows also do: they don't, if `alone`,
    /// and then neither do other apps' shortcuts, if it's keyboards.
    fn listen(&self, alone: bool) -> windows::core::Result<()> {
        let keyboards = self.kind.usUsage == KEYBOARD.usUsage;
        let alone = match (alone, keyboards) {
            (false, _) => RAWINPUTDEVICE_FLAGS(0),
            (true, false) => RIDEV_NOLEGACY,
            (true, true) => RIDEV_NOLEGACY | RIDEV_NOHOTKEYS,
        };
        register(RAWINPUTDEVICE {
            dwFlags: self.kind.dwFlags | alone,
            hwndTarget: self.window,
            ..self.kind
        })
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        let nobody = RAWINPUTDEVICE {
            dwFlags: RIDEV_REMOVE,
            ..self.kind
        };
        let _ = register(nobody);
        if let Some(before) = self.before {
            let _ = register(before);
        }
        let _ = unsafe { DestroyWindow(self.window) };
    }
}

fn register(how: RAWINPUTDEVICE) -> windows::core::Result<()> {
    unsafe { RegisterRawInputDevices(&[how], size_of::<RAWINPUTDEVICE>() as u32) }
}

/// Who in this app hears of what devices of this kind do now.
fn registered(kind: RAWINPUTDEVICE) -> Option<RAWINPUTDEVICE> {
    let mut all = [RAWINPUTDEVICE::default(); 16];
    let mut room = all.len() as u32;
    let size = size_of::<RAWINPUTDEVICE>() as u32;
    let count = unsafe { GetRegisteredRawInputDevices(Some(all.as_mut_ptr()), &mut room, size) };
    let there = all.get(..count as usize)?;
    let is_it = |device: &&RAWINPUTDEVICE| {
        (device.usUsagePage, device.usUsage) == (kind.usUsagePage, kind.usUsage)
    };
    there.iter().find(is_it).copied()
}

extern "system" fn on_input(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_INPUT {
        let mut input = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let header = size_of::<RAWINPUTHEADER>() as u32;
        let to = Some((&raw mut input).cast());
        let from = HRAWINPUT(l.0 as _);
        let got = unsafe { GetRawInputData(from, RID_INPUT, to, &mut size, header) };
        if got != u32::MAX && input.header.dwType == RIM_TYPEMOUSE.0 {
            // SAFETY: that's what it is, for mice.
            let mouse = unsafe { input.data.mouse };
            if mouse.ulExtraInformation as usize != MARK {
                with(|hands| hands.raw_mouse(&mouse));
            }
        } else if got != u32::MAX && input.header.dwType == RIM_TYPEKEYBOARD.0 {
            // SAFETY: that's what it is, for keyboards.
            let keyboard = unsafe { input.data.keyboard };
            if keyboard.ExtraInformation as usize != MARK
                && let Some(key) = Key::raw(&keyboard)
            {
                with(|hands| hands.key(&key));
            }
        }
    }
    unsafe { DefWindowProcW(window, message, w, l) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lock, surface::Surface};
    use koeyo_common::{
        datagram::Kind,
        input::{Action, InputReceiver},
    };
    use std::sync::Mutex;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_CONTROL, VK_RCONTROL, VK_RSHIFT, VK_SHIFT,
    };

    #[derive(Default)]
    struct Kept(Mutex<Vec<Bytes>>);

    impl Network for Kept {
        fn send(&self, datagram: Bytes) {
            lock(&self.0).push(datagram);
        }

        fn rtt(&self) -> Duration {
            Duration::ZERO
        }

        fn room(&self) -> usize {
            1400
        }
    }

    const ME: SessionId = SessionId(2);
    const LOAN: Loan = Loan(5);

    /// Hands that nobody's mouse and keyboard come to, with a window that isn't shown.
    fn hands(network: Arc<Kept>, told: Arc<Mutex<Vec<bool>>>) -> (Hands, Surface) {
        let module = unsafe { GetModuleHandleW(None) }.unwrap();
        let app = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                None,
                WS_POPUP,
                100,
                100,
                640,
                360,
                None,
                None,
                Some(module.into()),
                None,
            )
        };
        let app = app.unwrap();
        let surface = Surface::new(app).unwrap();
        let hands = Hands {
            app,
            canvas: surface.canvas(),
            sender: InputSender::new(ME, LOAN),
            loan: LOAN,
            network,
            tell: Box::new(move |holds| lock(&told).push(holds)),
            wants: false,
            at_work: None,
            down: HashSet::new(),
            kept: HashSet::new(),
            heard: HashMap::new(),
            caught: None,
            pointer: None,
            moved: None,
            owed: None,
            is_deaf: false,
            look: Look::Pictured,
            at: (0, 0),
            newest: None,
            // (Nothing here is hooked or heard: these tests don't pump what Windows would call.)
            keyboard: None,
            typing: None,
            hooked: None,
        };
        (hands, surface)
    }

    fn key(scan: u32, up: bool) -> Key {
        Key::hooked(&KBDLLHOOKSTRUCT {
            scanCode: scan,
            flags: KBDLLHOOKSTRUCT_FLAGS(if up { LLKHF_UP.0 } else { 0 }),
            ..Default::default()
        })
    }

    #[test]
    fn keys_can_be_kept_from_the_app() {
        let typing = Listening::start(KEYBOARD).unwrap();
        let flags = || registered(KEYBOARD).map(|it| (it.dwFlags, it.hwndTarget));
        assert_eq!(flags(), Some((RIDEV_INPUTSINK, typing.window)));
        typing.listen(true).unwrap();
        let alone = RIDEV_INPUTSINK | RIDEV_NOLEGACY | RIDEV_NOHOTKEYS;
        assert_eq!(flags(), Some((alone, typing.window)));
        typing.listen(false).unwrap();
        assert_eq!(flags(), Some((RIDEV_INPUTSINK, typing.window)));
        drop(typing);
        assert_eq!(flags(), None);
    }

    #[test]
    fn keys_are_the_same_either_way() {
        let hooked = |name: VIRTUAL_KEY, scan, flags| {
            Key::hooked(&KBDLLHOOKSTRUCT {
                vkCode: name.0.into(),
                scanCode: scan,
                flags: KBDLLHOOKSTRUCT_FLAGS(flags),
                ..Default::default()
            })
        };
        let raw = |name: VIRTUAL_KEY, scan, flags: u32| {
            Key::raw(&RAWKEYBOARD {
                MakeCode: scan,
                Flags: flags as u16,
                VKey: name.0,
                ..Default::default()
            })
        };
        // What it means, and whether it's released.
        let meant = |key: Key| (usage(key.name, key.scan, key.extended), key.up);
        let a = VIRTUAL_KEY(u16::from(b'A'));
        assert_eq!(raw(a, 0x1e, 0), Some(hooked(a, 0x1e, 0)));
        // The right Ctrl and Shift, released: raw input doesn't say which they are by name, nor
        // that the Shift is extended.
        let up = LLKHF_UP.0 | LLKHF_EXTENDED.0;
        let right = meant(hooked(VK_RCONTROL, 0x1d, up));
        assert_eq!(right, (Some(RIGHT_CONTROL), true));
        let raw_right = raw(VK_CONTROL, 0x1d, RI_KEY_BREAK | RI_KEY_E0);
        assert_eq!(raw_right.map(meant), Some(right));
        let right = meant(hooked(VK_RSHIFT, 0x36, up));
        assert_eq!(right, (Some(RIGHT_SHIFT), true));
        assert_eq!(raw(VK_SHIFT, 0x36, RI_KEY_BREAK).map(meant), Some(right));
        // What the app's windows heard, as winit tells of it.
        let typed = |scan, up| meant(Key::typed(scan, up));
        assert_eq!(typed(0x1e, false), meant(hooked(a, 0x1e, 0)));
        assert_eq!(typed(0xe01d, true), (Some(RIGHT_CONTROL), true));
        assert_eq!(typed(0x36, true), (Some(RIGHT_SHIFT), true));
        let numbers = hooked(VK_NUMLOCK, 0x45, LLKHF_EXTENDED.0);
        assert_eq!(typed(0xe045, false), meant(numbers));
        assert_eq!(typed(0x45, false), meant(hooked(VK_PAUSE, 0x45, 0)));
        // Too much at once.
        assert_eq!(raw(a, NO_KEY, 0), None);
        // Pause is two, of which the first counts, as the one the hook hears.
        let pause = raw(VK_PAUSE, 0x1d, RI_KEY_E1).unwrap();
        let hooked_pause = meant(hooked(VK_PAUSE, 0x45, 0));
        assert!(hooked_pause.0.is_some());
        assert_eq!(meant(pause), hooked_pause);
        assert_eq!(raw(VIRTUAL_KEY(NO_KEY), 0x45, 0), None);
        // Print Screen comes after a made-up Shift.
        assert_eq!(raw(VIRTUAL_KEY(NO_KEY), 0x2a, RI_KEY_E0), None);
    }

    fn raw_mouse(flags: u32, data: u16) -> RAWMOUSE {
        let mut mouse = RAWMOUSE::default();
        mouse.Anonymous.Anonymous.usButtonFlags = flags as u16;
        mouse.Anonymous.Anonymous.usButtonData = data;
        mouse
    }

    #[test]
    fn buttons_and_wheels_are_the_same_either_way() {
        let told = |flags, data| done(&raw_mouse(flags, data), false);
        assert_eq!(told(0, 0), (vec![], (0, 0)));
        let (down, up) = (RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP);
        assert_eq!(told(down, 0), (vec![(Button::Left, true)], (0, 0)));
        assert_eq!(told(up, 0), (vec![(Button::Left, false)], (0, 0)));
        let both = told(RI_MOUSE_RIGHT_BUTTON_DOWN | RI_MOUSE_BUTTON_4_UP, 0);
        assert_eq!(both.0, [(Button::Right, true), (Button::Back, false)]);
        // Towards the user, and to the right.
        assert_eq!(
            told(RI_MOUSE_WHEEL, (-120_i16).cast_unsigned()).1,
            (-120, 0)
        );
        assert_eq!(told(RI_MOUSE_HWHEEL, 120).1, (0, 120));
        // The hook goes by what they mean, and this by where they are.
        let swapped = |flags| done(&raw_mouse(flags, 0), true).0;
        assert_eq!(swapped(down), [(Button::Right, true)]);
        assert_eq!(swapped(RI_MOUSE_RIGHT_BUTTON_UP), [(Button::Left, false)]);
        assert_eq!(
            swapped(RI_MOUSE_MIDDLE_BUTTON_DOWN),
            [(Button::Middle, true)]
        );
    }

    #[test]
    fn raw_input_counts_once_the_hook_is_silent() {
        let (mut hands, _surface) = hands(Arc::default(), Arc::default());
        let now = Instant::now();
        assert!(hands.is_unheard(now));
        hands.caught = Some(now);
        assert!(!hands.is_unheard(now) && !hands.is_unheard(now + KNOWN / 2));
        assert!(hands.is_unheard(now + KNOWN));
        // The pointer is looked at more often for as long as it moves.
        assert_eq!(hands.wait(), LOOK);
        hands.moved = Some(Instant::now());
        assert_eq!(hands.wait(), FOLLOW);
        // (Nothing is at work.)
        hands.caught = None;
        hands.raw_mouse(&raw_mouse(RI_MOUSE_LEFT_BUTTON_DOWN, 0));
        assert!(hands.sender.due(Instant::now()).is_none());
    }

    #[test]
    fn the_hook_tells_of_motion_that_raw_input_does_not() {
        let (network, told) = (Arc::<Kept>::default(), Arc::default());
        let (mut hands, _surface) = hands(network.clone(), told);
        let mut receiver = InputReceiver::new(LOAN);
        // How far the sharer is to move it, by what was told since the last time.
        let mut moved = |hands: &mut Hands| {
            thread::sleep(Duration::from_millis(2));
            hands.send();
            let mut by = (0, 0);
            for datagram in lock(&network.0).drain(..) {
                let (_, _, content) = datagram::open(&datagram).unwrap();
                receiver.receive(&content, |action| {
                    if let Action::Move(right, down) = action {
                        by = (by.0 + right, by.1 + down);
                    }
                });
            }
            by
        };
        let start = Instant::now();
        // (What's told is what happened by now, so all of this did.)
        thread::sleep(OWED * 3);
        // Raw input is right behind it: then that's what counts, and nothing twice.
        hands.owe((5, 1), start);
        assert!(hands.wait() <= OWED);
        hands.pay(start + OWED / 2);
        assert_eq!(moved(&mut hands), (0, 0));
        hands.motion((9, 2), start + OWED / 2);
        hands.pay(start + OWED * 2);
        assert_eq!(moved(&mut hands), (9, 2));
        // It doesn't come: that's found out once, and then it's told at once.
        hands.owe((5, 1), start);
        hands.owe((-2, 1), start + OWED / 2);
        hands.pay(start + OWED);
        assert_eq!(moved(&mut hands), (3, 2));
        hands.owe((4, 0), start + OWED);
        assert_eq!(moved(&mut hands), (4, 0));
        // Until it does.
        hands.motion((1, 0), start + OWED);
        hands.owe((7, 7), start + OWED);
        assert_eq!(moved(&mut hands), (1, 0));
    }

    #[test]
    fn nothing_is_caught_while_the_app_is_not_in_front() {
        let (network, told) = (Arc::<Kept>::default(), Arc::default());
        let (mut hands, _surface) = hands(network.clone(), told);
        hands.hold(true);
        assert!(hands.wants && hands.at_work.is_none());
        assert!(!hands.key(&key(0x1e, false)));
        assert!(!hands.mouse(WM_LBUTTONDOWN, &MSLLHOOKSTRUCT::default()));
        hands.send();
        assert!(lock(&network.0).is_empty());
    }

    #[test]
    fn keys_that_the_window_hears_count_once() {
        let told = Arc::<Mutex<Vec<bool>>>::default();
        let (mut hands, _surface) = hands(Arc::default(), told.clone());
        let now = Instant::now();
        let a = 0x04;
        assert!(hands.is_news(a, now));
        // What was heard here comes from the window a little later, if it does.
        hands.heard.insert(a, now);
        assert!(!hands.is_news(a, now) && !hands.is_news(a, now + KNOWN / 2));
        assert!(hands.is_news(a, now + KNOWN) && hands.is_news(Z, now));
        // Of what only the window hears, nothing is for the sharer yet, but what hands it over.
        assert!(!hands.press(a, false, now) && !hands.press(a, true, now));
        for key in [LEFT_CONTROL, LEFT_ALT, RIGHT_SHIFT] {
            assert!(!hands.press(key, false, now));
        }
        assert!(hands.press(Z, false, now) && hands.wants);
        // (It's held: that's once.)
        assert!(hands.press(Z, false, now) && hands.wants);
        assert!(hands.press(Z, true, now));
        // (No window is in front here, so that forgot the others.)
        for key in [LEFT_CONTROL, LEFT_ALT, RIGHT_SHIFT] {
            hands.press(key, false, now);
        }
        assert!(hands.press(Z, false, now) && !hands.wants);
        assert_eq!(*lock(&told), [true, false]);
    }

    #[test]
    fn the_pointer_is_where_the_picture_is() {
        let network = Arc::<Kept>::default();
        let (mut hands, surface) = hands(network.clone(), Arc::default());
        // The top of the picture is covered.
        let picture = Area {
            x: 20,
            y: 10,
            width: 601,
            height: 301,
        };
        let seen = Area {
            y: 60,
            height: 251,
            ..picture
        };
        surface.place(seen, picture, 1.0);
        let (whole, shown) = hands.places().unwrap();
        assert_eq!((whole.y, whole.height), (110, 301));
        assert_eq!((shown.x, shown.y), (120, 160));
        assert_eq!((shown.width, shown.height), (601, 251));
        let now = Instant::now();
        hands.point(POINT { x: 420, y: 260 }, now);
        hands.send();
        let datagram = lock(&network.0).pop().unwrap();
        let (kind, from, content) = datagram::open(&datagram).unwrap();
        assert_eq!((kind, from), (Kind::Input, ME));
        let mut actions = Vec::new();
        InputReceiver::new(LOAN).receive(&content, |action| actions.push(action));
        assert_eq!(actions, [Action::Point(32768, 32768)]);
    }

    #[test]
    fn only_news_of_this_loan_count() {
        let (mut hands, _surface) = hands(Arc::default(), Arc::default());
        let mut say = |loan, number, look| {
            let pointer = Pointer {
                loan,
                number,
                at: (1, 2),
                look,
            };
            let datagram = datagram::encode(Kind::Pointer, SessionId(1), &pointer);
            let (_, _, content) = datagram::open(&datagram).unwrap();
            hands.follow(Order::Pointer(content));
            hands.look
        };
        let text = Look::Own(Shape::Text);
        assert_eq!(say(LOAN, 4, text), text);
        assert_eq!(say(LOAN, 3, Look::Hidden), text);
        assert_eq!(say(Loan(6), 9, Look::Hidden), text);
        assert_eq!(say(LOAN, 5, Look::Hidden), Look::Hidden);
    }
}
