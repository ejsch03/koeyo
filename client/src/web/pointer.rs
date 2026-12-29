//! The mouse, and fingers. To Slint, one finger is a mouse that's only there while it's down, and
//! what it draws scrolls. What the right mouse button does, a finger does that stays where it is.

use super::{
    page,
    platform::{Page, Told},
};
use i_slint_core::{
    input::{TouchHistory, TouchPhase},
    lengths::logical_point_from_api,
    platform::InternalEvent,
};
use slint::{
    LogicalPosition,
    platform::{PointerEventButton, WindowEvent},
};
use std::{cell::Cell, rc::Rc};
use web_sys::{Event, HtmlCanvasElement, MouseEvent, PointerEvent, WheelEvent};

/// A finger that's down for this long without moving pressed long.
const LONG: i32 = 480;

/// It may move by so many pixels while it does.
const STILL: f64 = 10.0;

/// How many pixels the wheel moves something by for each line that it's turned by, where that's
/// what the browser tells.
const LINE: f64 = 40.0;

/// Everything is made larger or smaller by a step for so much of the wheel, with Ctrl.
const STEP: f64 = 50.0;

/// Slint is told of the touch of only one finger, always by this number.
const NUMBER: i32 = 0;

/// A finger that's down.
#[derive(Clone, Copy)]
struct Finger {
    /// What the browser knows it by.
    id: i32,
    /// Where it went down, on the screen and to Slint.
    from: (f64, f64),
    position: LogicalPosition,
}

/// What touches. (Others that come while the first is down don't do anything: Slint would click
/// what's below the first, and has no use for two.)
#[derive(Default)]
struct Touch {
    finger: Cell<Option<Finger>>,
    /// What waits for it to have pressed long.
    pressing: Cell<Option<i32>>,
}

impl Touch {
    /// It's not going to be a long press anymore.
    fn give_up(&self) {
        if let Some(waiting) = self.pressing.take() {
            page::window().clear_timeout_with_handle(waiting);
        }
    }
}

pub fn listen(on: &Rc<Page>, canvas: &HtmlCanvasElement) {
    let touches = Rc::new(Touch::default());
    for (name, phase) in [
        ("pointerdown", TouchPhase::Started),
        ("pointermove", TouchPhase::Moved),
        ("pointerup", TouchPhase::Ended),
        ("pointercancel", TouchPhase::Cancelled),
    ] {
        let (on, touches) = (on.clone(), touches.clone());
        page::hear(canvas, name, move |event: PointerEvent| {
            if super::hold::hears_pointer(&event) {
                return event.prevent_default();
            }
            let is_finger = event.pointer_type() == "touch";
            on.used_with(is_finger);
            match is_finger {
                true => touch(&on, &touches, &event, phase),
                false => mouse(&on, &event, phase),
            }
        });
    }
    let left = on.clone();
    page::hear(canvas, "pointerleave", move |event: PointerEvent| {
        if event.pointer_type() != "touch" {
            left.mouse_rests(None);
            left.dispatch(WindowEvent::PointerExited);
        }
    });
    let scrolled = on.clone();
    let turned = Cell::new(0.0);
    page::hear(canvas, "wheel", move |event: WheelEvent| {
        event.prevent_default();
        if super::hold::hears_wheel(&event) {
            return;
        }
        let unit = match event.delta_mode() {
            WheelEvent::DOM_DELTA_PIXEL => 1.0,
            _ => LINE,
        };
        if event.ctrl_key() {
            // (What two fingers do on a touchpad comes as this, too, in small steps.)
            let all = turned.get() - event.delta_y() * unit;
            let steps = (all / STEP).trunc();
            turned.set(all - steps * STEP);
            if steps != 0.0 {
                scrolled.tell(Told::Zoom(steps.signum() as i32));
            }
            return;
        }
        let zoom = f64::from(scrolled.zoom());
        let by = |delta: f64| (-delta * unit / zoom) as f32;
        scrolled.dispatch(WindowEvent::PointerScrolled {
            position: at(&scrolled, &event),
            delta_x: by(event.delta_x()),
            delta_y: by(event.delta_y()),
        });
    });
    // Whatever is pressed, the browser's text field keeps the keyboard: Slint says who has it.
    page::hear(canvas, "mousedown", |event: Event| event.prevent_default());
    // (There are menus of koeyo's own.)
    page::hear(canvas, "contextmenu", |event: Event| {
        event.prevent_default();
    });
}

/// Where that is, in Slint's logical pixels.
fn at(page: &Page, event: &MouseEvent) -> LogicalPosition {
    let zoom = page.zoom();
    LogicalPosition::new(
        event.offset_x() as f32 / zoom,
        event.offset_y() as f32 / zoom,
    )
}

fn mouse(on: &Rc<Page>, event: &PointerEvent, phase: TouchPhase) {
    let position = at(on, event);
    on.mouse_rests((event.buttons() == 0).then_some(position));
    // (While one button is held, others come as movements.)
    let button = match event.button() {
        0 => PointerEventButton::Left,
        1 => PointerEventButton::Middle,
        2 => PointerEventButton::Right,
        3 => PointerEventButton::Back,
        4 => PointerEventButton::Forward,
        _ => PointerEventButton::Other,
    };
    match phase {
        TouchPhase::Started => {
            // (What's dragged goes on outside of the page.)
            let _ = on.canvas().set_pointer_capture(event.pointer_id());
            // Otherwise the browser takes the keyboard from the text field, or scrolls.
            event.prevent_default();
            on.dispatch(WindowEvent::PointerMoved { position });
            on.dispatch(WindowEvent::PointerPressed { position, button });
        }
        TouchPhase::Moved if event.button() >= 0 => {
            // Another button, while one is held.
            let bit = 1 << [0, 2, 1, 3, 4].get(event.button() as usize).unwrap_or(&5);
            match event.buttons() & bit != 0 {
                true => on.dispatch(WindowEvent::PointerPressed { position, button }),
                false => on.dispatch(WindowEvent::PointerReleased { position, button }),
            };
        }
        TouchPhase::Moved => {
            on.dispatch(WindowEvent::PointerMoved { position });
        }
        TouchPhase::Ended => {
            on.dispatch(WindowEvent::PointerReleased { position, button });
            if button == PointerEventButton::Right {
                on.tell(Told::RightClicked);
                on.turn();
            }
            on.typing().pressed(position);
        }
        TouchPhase::Cancelled => {
            on.dispatch(WindowEvent::PointerExited);
        }
    }
}

fn touch(on: &Rc<Page>, touch: &Rc<Touch>, event: &PointerEvent, phase: TouchPhase) {
    let id = event.pointer_id();
    let position = at(on, event);
    let here = (event.client_x(), event.client_y());
    let down = touch.finger.get();
    if phase == TouchPhase::Started {
        if down.is_some_and(|finger| finger.id != id) {
            return;
        }
        let _ = on.canvas().set_pointer_capture(id);
        touch.give_up();
        let from = here;
        let finger = Finger { id, from, position };
        touch.finger.set(Some(finger));
        let (on_later, touch_later) = (on.clone(), touch.clone());
        let waits = page::after(LONG, move || {
            touch_later.pressing.set(None);
            // From here on, it's no longer Slint's.
            touch_later.finger.set(None);
            press_long(&on_later, finger);
        });
        touch.pressing.set(Some(waits));
        return tell(on, position, phase);
    }
    let Some(finger) = down.filter(|finger| finger.id == id) else {
        return;
    };
    if phase == TouchPhase::Moved {
        if (here.0 - finger.from.0).hypot(here.1 - finger.from.1) > STILL {
            touch.give_up();
        }
        return tell(on, position, phase);
    }
    touch.give_up();
    touch.finger.set(None);
    if phase == TouchPhase::Cancelled {
        return cancel(on, finger);
    }
    tell(on, position, phase);
    on.set_pressed();
    on.typing().pressed(position);
}

fn tell(on: &Page, position: LogicalPosition, phase: TouchPhase) {
    on.dispatch(WindowEvent::internal(InternalEvent::Touch {
        id: NUMBER,
        position: logical_point_from_api(position),
        phase,
        event_time: None,
        history: TouchHistory::default(),
    }));
}

/// What a finger began isn't to happen.
fn cancel(on: &Page, finger: Finger) {
    // (To Slint, that's as if it was lifted, which clicks what it's on: so it's on nothing. Nor
    // has it gone to a side, which would be a swipe.)
    const NOWHERE: f32 = -100_000.0;
    let position = LogicalPosition::new(finger.position.x, NOWHERE);
    tell(on, position, TouchPhase::Cancelled);
}

/// A finger stayed where it is: that's what the right mouse button does.
fn press_long(on: &Rc<Page>, finger: Finger) {
    cancel(on, finger);
    let position = finger.position;
    // (It's felt, on phones that can do that. Browsers want the page to be touched once before.)
    if page::has(&page::window().navigator(), "vibrate") && on.was_pressed() {
        page::window().navigator().vibrate_with_duration(10);
    }
    let button = PointerEventButton::Right;
    on.dispatch(WindowEvent::PointerMoved { position });
    on.dispatch(WindowEvent::PointerPressed { position, button });
    on.dispatch(WindowEvent::PointerReleased { position, button });
    on.tell(Told::RightClicked);
    on.turn();
    // No finger is anywhere anymore, once all that asks where it was has heard of it.
    const HEARD: i32 = 100;
    let on = on.clone();
    page::after(HEARD, move || {
        on.dispatch(WindowEvent::PointerExited);
    });
}
