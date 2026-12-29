//! The mouse, and fingers. To Slint, one finger is a mouse that's only there while it's down, and
//! what it draws scrolls. What the right mouse button does, a finger does that stays where it is.
//! It goes either up and down or to the sides, never both (see [`Way`]).

use super::{
    page,
    platform::{self, Page, Told, moment},
};
use i_slint_core::{
    input::{TouchHistory, TouchPhase},
    lengths::logical_point_from_api,
    platform::InternalEvent,
};
use slint::{
    LogicalPosition,
    platform::{PointerEventButton, WindowAdapter, WindowEvent},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use wasm_bindgen::JsCast;
use web_sys::{Event, HtmlCanvasElement, MouseEvent, PointerEvent, WheelEvent};

/// A finger that's down for this long without moving pressed long.
const LONG: i32 = 480;

/// A finger that moved by more of Slint's pixels than that goes somewhere: Slint, too, has things
/// scroll from there on.
const STILL: f32 = 8.0;

/// So long after a press, in milliseconds, Slint doesn't have anything scroll by it anymore. (It's
/// 500, less what may be between its clock and this one.)
const STALE: f64 = 400.0;

/// What a finger lets go of doesn't roll on for longer than that, in milliseconds.
const ROLLS: f64 = 4000.0;

/// How many pixels the wheel moves something by for each line that it's turned by, where that's
/// what the browser tells.
const LINE: f64 = 40.0;

/// Everything is made larger or smaller by a step for so much of the wheel, with Ctrl.
const STEP: f64 = 50.0;

/// Slint is told of the touch of only one finger, always by this number.
const NUMBER: i32 = 0;

/// Where a finger goes. It goes on like that until it's lifted, whatever else it does on the way:
/// thumbs move on arcs, and what they scroll isn't to stop for that, nor become a swipe.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Across,
    Along,
}

impl Way {
    /// Which one it is, once that can be told: across only if that's clear.
    fn of(from: LogicalPosition, to: LogicalPosition) -> Option<Self> {
        let (x, y) = ((to.x - from.x).abs(), (to.y - from.y).abs());
        if x > STILL && x > 2.0 * y {
            Some(Way::Across)
        } else {
            (y > STILL).then_some(Way::Along)
        }
    }

    /// Where a finger is that only goes this way.
    fn keep(self, from: LogicalPosition, to: LogicalPosition) -> LogicalPosition {
        match self {
            Way::Across => LogicalPosition::new(to.x, from.y),
            Way::Along => LogicalPosition::new(from.x, to.y),
        }
    }
}

/// A finger that's down.
#[derive(Clone, Copy)]
struct Finger {
    /// What the browser knows it by.
    id: i32,
    /// Where it went down, and where it was last.
    from: LogicalPosition,
    last: LogicalPosition,
    way: Option<Way>,
    /// When Slint was told that it went down, if it was.
    told: Option<f64>,
}

impl Finger {
    /// Where it is, as far as Slint is told.
    fn at(&self, position: LogicalPosition) -> LogicalPosition {
        self.way
            .map_or(position, |way| way.keep(self.from, position))
    }
}

/// What touches. Slint is told of one finger, as it would click what's below the first one of two,
/// and has no use for both. That's the one that came last: whoever scrolls with both thumbs has
/// the next one down before the one before is gone, and the hand that holds a phone may touch its
/// edge all the time.
#[derive(Default)]
struct Touch {
    finger: Cell<Option<Finger>>,
    /// The others that are down.
    others: RefCell<Vec<i32>>,
    /// What waits for it to have pressed long.
    pressing: Cell<Option<i32>>,
    /// When one that scrolled was last lifted.
    scrolled: Cell<Option<f64>>,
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
    let time = event.time_stamp();
    match phase {
        TouchPhase::Started => {
            let _ = on.canvas().set_pointer_capture(id);
            // (There's no other finger when the first of them comes, even if nobody said that it
            // went.)
            let others = touch.others.take();
            if !event.is_primary() {
                touch.others.replace(others);
            }
            if let Some(before) = touch.finger.take() {
                leave(on, touch, before, time);
                if before.id != id && !event.is_primary() {
                    touch.others.borrow_mut().push(before.id);
                }
            }
            put_down(on, touch, id, position, time);
        }
        TouchPhase::Moved => {
            let is_other = || touch.others.borrow().contains(&id);
            match touch.finger.get() {
                Some(finger) if finger.id == id => go(on, touch, finger, event, position),
                // The last one is gone: this one goes on, from where it is.
                None if is_other() => {
                    touch.others.borrow_mut().retain(|other| *other != id);
                    touch.finger.set(Some(Finger {
                        id,
                        from: position,
                        last: position,
                        way: None,
                        told: None,
                    }));
                }
                _ => {}
            }
        }
        TouchPhase::Ended | TouchPhase::Cancelled => {
            touch.others.borrow_mut().retain(|other| *other != id);
            let Some(finger) = touch.finger.get().filter(|finger| finger.id == id) else {
                return;
            };
            touch.give_up();
            touch.finger.set(None);
            if phase == TouchPhase::Cancelled {
                return cancel(on, finger);
            }
            if finger.told.is_none() {
                return;
            }
            if finger.way == Some(Way::Along) {
                touch.scrolled.set(Some(time));
            }
            tell(on, finger.at(position), phase, time, Vec::new());
            on.set_pressed();
            // (What goes somewhere doesn't press what it's lifted from.)
            if finger.way.is_none() {
                on.typing().pressed(position);
            }
        }
    }
}

/// A finger is on something, and may press it long.
fn put_down(on: &Rc<Page>, touch: &Rc<Touch>, id: i32, position: LogicalPosition, time: f64) {
    touch.give_up();
    let finger = Finger {
        id,
        from: position,
        last: position,
        way: None,
        told: Some(time),
    };
    touch.finger.set(Some(finger));
    // It holds what still rolls on, then: that's not what's below it.
    let rolls = touch.scrolled.take().is_some_and(|at| time - at < ROLLS)
        && on.window().has_active_animations();
    on.tell(Told::Across(false));
    tell(on, position, TouchPhase::Started, time, Vec::new());
    if rolls {
        return;
    }
    let (on, later) = (on.clone(), touch.clone());
    let waits = page::after(LONG, move || {
        later.pressing.set(None);
        // From here on, it's no longer Slint's.
        later.finger.set(None);
        press_long(&on, finger);
    });
    touch.pressing.set(Some(waits));
}

/// The finger that Slint is told of moved.
fn go(
    on: &Rc<Page>,
    touch: &Rc<Touch>,
    mut finger: Finger,
    event: &PointerEvent,
    position: LogicalPosition,
) {
    let time = event.time_stamp();
    finger.last = position;
    let before = finger.way;
    finger.way = before.or_else(|| Way::of(finger.from, position));
    if finger.way.is_none() {
        // (It rests, as far as anyone knows.)
        return touch.finger.set(Some(finger));
    }
    if before.is_none() {
        touch.give_up();
        // What's swiped only hears of fingers that go to a side, and has to from the start: it
        // keeps a press from what's in it for a while, and what's flicked faster than that wouldn't
        // hear of anything but a click.
        let across = finger.way == Some(Way::Across);
        on.tell(Told::Across(across));
        // What Slint was told long ago, it wouldn't scroll by anymore.
        if across || finger.told.is_none_or(|told| time - told > STALE) {
            if finger.told.is_some() {
                cancel(on, finger);
            }
            finger.told = Some(time);
            tell(on, finger.from, TouchPhase::Started, time, Vec::new());
        }
    }
    touch.finger.set(Some(finger));
    let on_the_way = passed(on, event, &finger, position);
    tell(on, finger.at(position), TouchPhase::Moved, time, on_the_way);
}

/// Another finger counts from now on, rather than this one.
fn leave(on: &Page, touch: &Touch, finger: Finger, time: f64) {
    touch.give_up();
    match finger.way {
        // (It went where it went.)
        Some(_) => tell(
            on,
            finger.at(finger.last),
            TouchPhase::Ended,
            time,
            Vec::new(),
        ),
        None => cancel(on, finger),
    }
}

/// Where a finger was since the last time that the browser told: it only does that once for each
/// of the screen's pictures, or less often if the page is busy.
fn passed(
    on: &Page,
    event: &PointerEvent,
    finger: &Finger,
    now_at: LogicalPosition,
) -> Vec<(LogicalPosition, f64)> {
    if !page::has(event, "getCoalescedEvents") {
        return Vec::new();
    }
    let zoom = on.zoom();
    let last = event.time_stamp();
    let all = event.get_coalesced_events();
    all.iter()
        .map(JsCast::unchecked_into::<PointerEvent>)
        .filter(|passed| passed.time_stamp() < last)
        .map(|passed| {
            let x = (passed.client_x() - event.client_x()) as f32 / zoom;
            let y = (passed.client_y() - event.client_y()) as f32 / zoom;
            let was_at = LogicalPosition::new(now_at.x + x, now_at.y + y);
            (finger.at(was_at), passed.time_stamp())
        })
        .collect()
}

/// Tells Slint of its finger. How fast things roll on follows from when it was where: that's when
/// it was there, not when the page got to it.
fn tell(
    on: &Page,
    position: LogicalPosition,
    phase: TouchPhase,
    time: f64,
    passed: Vec<(LogicalPosition, f64)>,
) {
    let history = passed
        .into_iter()
        .map(|(position, time)| (logical_point_from_api(position), moment(time)))
        .collect();
    on.dispatch(WindowEvent::internal(InternalEvent::Touch {
        id: NUMBER,
        position: logical_point_from_api(position),
        phase,
        event_time: Some(moment(time)),
        history: TouchHistory { history },
    }));
}

/// What a finger began isn't to happen.
fn cancel(on: &Page, finger: Finger) {
    // (To Slint, that's as if it was lifted, which clicks what it's on: so it's on nothing. Nor
    // has it gone to a side, which would be a swipe.)
    const NOWHERE: f32 = -100_000.0;
    if finger.told.is_some() {
        let position = LogicalPosition::new(finger.from.x, NOWHERE);
        tell(
            on,
            position,
            TouchPhase::Cancelled,
            platform::now(),
            Vec::new(),
        );
    }
}

/// A finger stayed where it is: that's what the right mouse button does.
fn press_long(on: &Rc<Page>, finger: Finger) {
    cancel(on, finger);
    let position = finger.from;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingers_go_one_way() {
        let from = LogicalPosition::new(200.0, 400.0);
        let to = |x: f32, y: f32| LogicalPosition::new(from.x + x, from.y + y);
        let way = |x, y| Way::of(from, to(x, y));
        // It may still rest.
        assert_eq!(way(0.0, 0.0), None);
        assert_eq!(way(7.0, -7.0), None);
        assert_eq!(way(0.0, 9.0), Some(Way::Along));
        assert_eq!(way(-9.0, 2.0), Some(Way::Across));
        // Thumbs don't go straight up.
        assert_eq!(way(12.0, -9.0), Some(Way::Along));
        assert_eq!(way(60.0, 40.0), Some(Way::Along));
        assert_eq!(way(60.0, 20.0), Some(Way::Across));
        // Nor do they stay on their way.
        assert_eq!(Way::Along.keep(from, to(90.0, 50.0)), to(0.0, 50.0));
        assert_eq!(Way::Across.keep(from, to(90.0, 50.0)), to(90.0, 0.0));
    }
}
