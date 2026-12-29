//! Controlling what someone else shares: what's done with the mouse over the picture and typed is
//! for them then, and for nothing here. The worker tells them ([`koeyo_screen::control`]).
//!
//! A page can't keep the mouse on the picture, nor has it to: what's beside that is still koeyo's.
//! Only games that take the mouse get it whole, for as long as the browser lets them. Fingers do
//! what they do on a touchpad: they move the pointer to where they are, tap to click, stay for the
//! right button, tap and then drag, and scroll in twos.

use super::{
    page::{self, said, whatever_comes_of},
    workers::Letter,
};
use crate::net::{Command, start as network};
use js_sys::{Function, Object, Promise, Reflect};
use koeyo_common::input::{Button, Look, Shape, key};
use koeyo_screen::{control::Done, surface::Area};
use std::cell::{Cell, RefCell};
use tracing::debug;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Event, HtmlElement, KeyboardEvent, PointerEvent, WheelEvent};

/// The wheel turns by so much of a notch (120ths) for each pixel, and for each line, that browsers
/// tell of.
const FOR_PIXEL: f64 = 1.2;
const FOR_LINE: f64 = 40.0;

/// A finger taps if it's gone after so many milliseconds, and presses long after so many.
const TAP: f64 = 250.0;
const LONG: i32 = 480;

/// It doesn't move meanwhile, by more than so many pixels.
const STILL: f64 = 8.0;

/// One that comes down so soon after it tapped drags.
const AGAIN: f64 = 300.0;

/// What the browser tells of as pressed, and which button it is.
const BUTTONS: [(u16, Button); 5] = [
    (1, Button::Left),
    (2, Button::Right),
    (4, Button::Middle),
    (8, Button::Back),
    (16, Button::Forward),
];

/// Where the picture is, in the screen's pixels.
#[derive(Clone, Copy)]
struct Place {
    seen: Area,
    picture: Area,
    /// What of it something else covers.
    hole: Option<Area>,
}

thread_local! {
    /// Whether the sharer lets the user control it, and whether they do just now.
    static IS_LENT: Cell<bool> = const { Cell::new(false) };
    static HOLDS: Cell<bool> = const { Cell::new(false) };
    static LOOK: Cell<Look> = const { Cell::new(Look::Pictured) };
    static PLACE: Cell<Option<Place>> = const { Cell::new(None) };
    /// The buttons that the sharer has as pressed.
    static PRESSED: Cell<u16> = const { Cell::new(0) };
    static FINGERS: RefCell<Fingers> = RefCell::default();
}

/// What's done with fingers.
#[derive(Default)]
struct Fingers {
    /// The browser's number for each, and where it is.
    down: Vec<(i32, (f64, f64))>,
    /// When and where the first came down, unless it's not going to tap anymore.
    began: Option<(f64, (f64, f64))>,
    /// When one tapped last.
    tapped: f64,
    drags: bool,
    /// What waits for it to have pressed long.
    waits: Option<i32>,
}

fn tell(done: Done) {
    order(Command::Hand(done));
}

fn order(command: Command) {
    network::tell(Letter::new(&network::Order::Command(command)));
}

/// Hears what isn't about the picture itself. To be done once.
pub fn listen() {
    page::hear(&page::window(), "blur", |_: Event| {
        if HOLDS.get() {
            PRESSED.set(0);
            tell(Done::Left);
        }
    });
}

/// The sharer lets the user control it, or not anymore.
pub fn lent(lent: bool) {
    IS_LENT.set(lent);
    if !lent {
        holds(false);
    }
}

/// The user's mouse and keyboard are the sharer's now, or their own again.
pub fn holds(holds: bool) {
    if HOLDS.replace(holds) == holds {
        return;
    }
    PRESSED.set(0);
    FINGERS.take();
    if !holds {
        LOOK.set(Look::Pictured);
    }
    // (All keys can only be had while the page takes the whole screen. Alt+Tab is among them then,
    // for example.)
    let navigator = page::window().navigator();
    if let Ok(keyboard) = Reflect::get(&navigator, &"keyboard".into())
        && !keyboard.is_undefined()
    {
        match holds {
            true => whatever_comes_of(Promise::resolve(&call(&keyboard, "lock"))),
            false => drop(call(&keyboard, "unlock")),
        }
    }
    show();
}

fn call(of: &JsValue, name: &str) -> JsValue {
    let what = Reflect::get(of, &name.into()).ok();
    let what = what.and_then(|what| what.dyn_into::<Function>().ok());
    let called = what.map(|what| what.call0(of));
    called.and_then(Result::ok).unwrap_or(JsValue::UNDEFINED)
}

/// The sharer's pointer looks like this now.
pub fn look(look: Look) {
    LOOK.set(look);
    show();
}

/// Where the picture is now, if it shows.
pub fn shows(seen: Area, picture: Area, hole: Option<Area>) {
    PLACE.set(Some(Place {
        seen,
        picture,
        hole,
    }));
}

/// Goes by how the sharer's pointer looks.
fn show() {
    if HOLDS.get() && LOOK.get() == Look::Hidden {
        take_mouse();
    } else if has_mouse() {
        page::document().exit_pointer_lock();
    }
    show_pointer(false);
}

/// The user's own pointer looks like the sharer's over the picture. If that one is in the picture,
/// there's no other.
fn show_pointer(is_over: bool) {
    let canvas: HtmlElement = page::part("koeyo");
    if !HOLDS.get() || !is_over {
        let _ = canvas.remove_attribute("data-lent");
        return;
    }
    let look = match LOOK.get() {
        Look::Pictured | Look::Hidden => "none",
        Look::Own(shape) => match shape {
            Shape::Arrow => "default",
            Shape::Text => "text",
            Shape::Hand => "pointer",
            Shape::Wait => "wait",
            Shape::Busy => "progress",
            Shape::Cross => "crosshair",
            Shape::Help => "help",
            Shape::No => "not-allowed",
            Shape::Move => "move",
            Shape::Vertical => "ns-resize",
            Shape::Horizontal => "ew-resize",
            Shape::Falling => "nwse-resize",
            Shape::Rising => "nesw-resize",
            Shape::Up => "n-resize",
        },
    };
    page::style(&canvas, "--lent", look);
    let _ = canvas.set_attribute("data-lent", "");
}

/// Has the browser hand over the mouse whole: only its motion counts then. (It may only do so when
/// the user does something. It's asked again with every click, then.)
fn take_mouse() {
    let canvas: HtmlElement = page::part("koeyo");
    let ask = Reflect::get(&canvas, &"requestPointerLock".into()).ok();
    let Some(ask) = ask.and_then(|ask| ask.dyn_into::<Function>().ok()) else {
        return;
    };
    let how = Object::new();
    // (As far as it moves, and not faster when it's fast: the sharer's system does that.)
    let _ = Reflect::set(&how, &"unadjustedMovement".into(), &true.into());
    let asked = ask.call1(&canvas, &how);
    wasm_bindgen_futures::spawn_local(async move {
        let had = match asked {
            Ok(asked) => JsFuture::from(Promise::resolve(&asked)).await,
            Err(e) => Err(e),
        };
        // (Some systems only tell how far the pointer would have moved.)
        let had = match had {
            Err(_) => match ask.call0(&canvas) {
                Ok(asked) => JsFuture::from(Promise::resolve(&asked)).await,
                Err(e) => Err(e),
            },
            had => had,
        };
        if let Err(e) = had {
            debug!("the mouse can't be had: {}", said(&e));
        }
    });
}

fn has_mouse() -> bool {
    page::document().pointer_lock_element().is_some()
}

/// Where that is on the picture, from 0 to 1 across it, if it's on what shows of it.
fn on_picture(x: f64, y: f64, anywhere: bool) -> Option<(f32, f32)> {
    let place = PLACE.get()?;
    let dots = page::window().device_pixel_ratio();
    let (x, y) = (x * dots, y * dots);
    let is_in = |area: Area| {
        let (left, top) = (f64::from(area.x), f64::from(area.y));
        x >= left
            && y >= top
            && x < left + f64::from(area.width)
            && y < top + f64::from(area.height)
    };
    if !anywhere && (!is_in(place.seen) || place.hole.is_some_and(is_in)) {
        return None;
    }
    let share = |at: f64, start: i32, length: i32| {
        ((at - f64::from(start)) / f64::from((length - 1).max(1))) as f32
    };
    let picture = place.picture;
    Some((
        share(x, picture.x, picture.width),
        share(y, picture.y, picture.height),
    ))
}

/// Whether what's done with the mouse, or a finger, is for the sharer.
pub fn hears_pointer(event: &PointerEvent) -> bool {
    if !HOLDS.get() {
        return false;
    }
    if event.pointer_type() == "touch" {
        return hears_finger(event);
    }
    // What's dragged goes on beside the picture.
    let is_pressed = PRESSED.get() != 0;
    let (x, y) = (event.client_x(), event.client_y());
    let at = on_picture(x, y, is_pressed || has_mouse());
    show_pointer(at.is_some());
    let Some((x, y)) = at else {
        return false;
    };
    // (Games go by how far it moves, whether or not the browser hands it over.)
    if has_mouse() || LOOK.get() == Look::Hidden {
        let (right, down) = (event.movement_x(), event.movement_y());
        if (right, down) != (0, 0) {
            tell(Done::Moved(right, down));
        }
        if !has_mouse() && event.type_() == "pointerdown" {
            take_mouse();
        }
    } else {
        tell(Done::Pointed(x, y));
    }
    let canvas: HtmlElement = page::part("koeyo");
    let is_over = event.type_() == "pointercancel";
    let now = if is_over { 0 } else { event.buttons() };
    let before = PRESSED.replace(now);
    if before == 0 && now != 0 && !has_mouse() {
        let _ = canvas.set_pointer_capture(event.pointer_id());
    }
    for (bit, button) in BUTTONS {
        if (before ^ now) & bit != 0 {
            tell(Done::Button(button, now & bit != 0));
        }
    }
    true
}

pub fn hears_wheel(event: &WheelEvent) -> bool {
    let (x, y) = (event.client_x(), event.client_y());
    if !HOLDS.get() || !has_mouse() && on_picture(x, y, false).is_none() {
        return false;
    }
    let unit = match event.delta_mode() {
        WheelEvent::DOM_DELTA_PIXEL => FOR_PIXEL,
        _ => FOR_LINE,
    };
    let turned = |delta: f64| (delta * unit).round() as i32;
    tell(Done::Turned(
        -turned(event.delta_y()),
        turned(event.delta_x()),
    ));
    true
}

/// Whether what's typed is for the sharer. Ctrl+Alt+Shift+Z is for koeyo itself: it hands the mouse
/// and keyboard over, or takes them back.
pub fn hears_key(event: &KeyboardEvent, up: bool) -> bool {
    if !IS_LENT.get() {
        return false;
    }
    let (code, holds) = (event.code(), HOLDS.get());
    let has_modifiers = event.ctrl_key() && event.alt_key() && event.shift_key();
    if code == "KeyZ" && has_modifiers && !up {
        if !event.repeat() {
            order(Command::Hold(!holds));
        }
        return true;
    }
    if holds
        && !event.repeat()
        && let Some(key) = key(&code)
    {
        tell(Done::Key(key, !up));
    }
    holds
}

fn click(button: Button) {
    tell(Done::Button(button, true));
    tell(Done::Button(button, false));
}

/// See the top of this file.
fn hears_finger(event: &PointerEvent) -> bool {
    let id = event.pointer_id();
    let here = (event.client_x(), event.client_y());
    let is_known = FINGERS.with_borrow(|fingers| fingers.down.iter().any(|(it, _)| *it == id));
    let Some((x, y)) = on_picture(here.0, here.1, is_known) else {
        return false;
    };
    let now = event.time_stamp();
    let point = move || match LOOK.get() {
        // (Games go by how far it moves.)
        Look::Hidden => {}
        _ => tell(Done::Pointed(x, y)),
    };
    FINGERS.with_borrow_mut(|fingers| match event.type_().as_str() {
        "pointerdown" => {
            let canvas: HtmlElement = page::part("koeyo");
            let _ = canvas.set_pointer_capture(id);
            fingers.give_up();
            fingers.down.push((id, here));
            if fingers.down.len() > 1 {
                return;
            }
            point();
            fingers.drags = now - fingers.tapped < AGAIN;
            if fingers.drags {
                return tell(Done::Button(Button::Left, true));
            }
            fingers.began = Some((now, here));
            fingers.waits = Some(page::after(LONG, || {
                let is_still = FINGERS.with_borrow_mut(|fingers| {
                    fingers.waits = None;
                    fingers.began.take().is_some()
                });
                if is_still && HOLDS.get() {
                    click(Button::Right);
                }
            }));
        }
        "pointermove" => fingers.moved(id, here, point),
        _ => {
            let began = fingers.began;
            fingers.give_up();
            fingers.down.retain(|(it, _)| *it != id);
            if std::mem::take(&mut fingers.drags) {
                tell(Done::Button(Button::Left, false));
            } else if began.is_some_and(|(then, _)| now - then < TAP)
                && event.type_() == "pointerup"
            {
                fingers.tapped = now;
                click(Button::Left);
            }
        }
    });
    true
}

impl Fingers {
    /// It's not a tap anymore, nor a long press.
    fn give_up(&mut self) {
        self.began = None;
        if let Some(waits) = self.waits.take() {
            page::window().clear_timeout_with_handle(waits);
        }
    }

    fn moved(&mut self, id: i32, here: (f64, f64), point: impl Fn()) {
        let count = self.down.len();
        let Some((_, last)) = self.down.iter_mut().find(|(it, _)| *it == id) else {
            return;
        };
        let by = (here.0 - last.0, here.1 - last.1);
        if let Some((_, from)) = self.began
            && (here.0 - from.0).hypot(here.1 - from.1) < STILL
        {
            return;
        }
        *last = here;
        self.give_up();
        let whole = |by: f64| by.round() as i32;
        if count > 1 {
            // (Each of them tells of its own part.)
            let turned = |by: f64| whole(by * FOR_PIXEL * 2.0 / count as f64);
            return tell(Done::Turned(turned(by.1), -turned(by.0)));
        }
        match LOOK.get() {
            Look::Hidden => tell(Done::Moved(whole(by.0), whole(by.1))),
            _ => point(),
        }
    }
}
