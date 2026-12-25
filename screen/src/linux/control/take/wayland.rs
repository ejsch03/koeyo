//! On Wayland, the desktop lets the window that's in front keep the pointer in some of it, or
//! where it is, and tells it how the mouse itself moves. It's asked to leave Alt+Tab and such to
//! that window, too.

use super::{Catch, Hands, usage};
use crate::linux::{
    control::devices::button,
    signal::Signal,
    surface::{Part, Shown, wayland::Child},
    wayland::Listening,
};
use anyhow::{Context as _, Result};
use koeyo_common::input::{Look, Shape};
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_compositor::WlCompositor,
        wl_keyboard::{self, KeyState, WlKeyboard},
        wl_pointer::{self, Axis, ButtonState, WlPointer},
        wl_region::WlRegion,
        wl_registry::{self, WlRegistry},
        wl_seat::{self, Capability, WlSeat},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::{
    cursor_shape::v1::client::{
        wp_cursor_shape_device_v1::{Shape as Known, WpCursorShapeDeviceV1},
        wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
    },
    keyboard_shortcuts_inhibit::zv1::client::{
        zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
        zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
    },
    pointer_constraints::zv1::client::{
        zwp_confined_pointer_v1::ZwpConfinedPointerV1,
        zwp_locked_pointer_v1::ZwpLockedPointerV1,
        zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
    },
    relative_pointer::zv1::client::{
        zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
        zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
    },
};

/// The app's window says how the pointer looks when that comes into it, which may come after what
/// we say. So it's said again for so long.
const AGAIN: Duration = Duration::from_millis(500);

pub fn start(child: &Child, hands: Hands, signal: Signal) -> Result<Listening> {
    let connection = child.connection.clone();
    let (globals, queue) = registry_queue_init::<Hearing>(&connection)?;
    let handle = queue.handle();
    let desk = Desk {
        window: child.parent.clone(),
        compositor: globals.bind(&handle, 1..=4, ())?,
        // (From 5 on, it's told what belongs together.)
        seat: globals
            .bind(&handle, 5..=9, ())
            .context("there's no mouse")?,
        constraints: (globals.bind(&handle, 1..=1, ()))
            .context("this desktop doesn't keep the pointer in a window")?,
        motions: globals.bind(&handle, 1..=1, ()).ok(),
        inhibits: globals.bind(&handle, 1..=1, ()).ok(),
        shapes: globals.bind(&handle, 1..=1, ()).ok(),
        pointer: None,
        keyboard: None,
        motion: None,
        shaper: None,
        inhibitor: None,
        kept: None,
        is_in_front: false,
        entered: None,
        said: None,
        handle,
    };
    let hearing = Hearing {
        hands,
        desk,
        turned: [0.0; 2],
        slid: [0.0; 2],
    };
    let then = |it: &mut Hearing| it.hands.keep_up(&mut it.desk);
    Listening::start("hands", signal, connection, queue, hearing, then)
}

/// What's heard, and what it's for.
struct Hearing {
    hands: Hands,
    desk: Desk,
    /// How far the wheels turned in what's told at once, down and right: in 120ths of a notch, and
    /// as something that slides, such as a touchpad.
    turned: [f64; 2],
    slid: [f64; 2],
}

impl Drop for Hearing {
    fn drop(&mut self) {
        self.hands.end(&mut self.desk);
    }
}

/// What there is to say to the desktop.
struct Desk {
    handle: QueueHandle<Hearing>,
    window: WlSurface,
    compositor: WlCompositor,
    seat: WlSeat,
    constraints: ZwpPointerConstraintsV1,
    motions: Option<ZwpRelativePointerManagerV1>,
    inhibits: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    shapes: Option<WpCursorShapeManagerV1>,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,
    motion: Option<ZwpRelativePointerV1>,
    shaper: Option<WpCursorShapeDeviceV1>,
    inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
    /// What keeps the pointer where it's to be.
    kept: Option<Kept>,
    /// What's typed is for the app's window.
    is_in_front: bool,
    /// The pointer is in it: the desktop's number for that, and since when.
    entered: Option<(u32, Instant)>,
    /// How the pointer looks, as we said last, and when.
    said: Option<(Look, Instant)>,
}

/// What keeps the pointer...
enum Kept {
    /// ...in this part of the window, or...
    In(ZwpConfinedPointerV1, [i32; 4]),
    /// ...where it is.
    There(ZwpLockedPointerV1),
}

impl Desk {
    /// The pointer goes where it likes, or back to where the sharer's is if it was kept in place.
    fn free(&mut self, back: Option<(f64, f64)>) {
        match self.kept.take() {
            Some(Kept::In(confined, _)) => confined.destroy(),
            Some(Kept::There(locked)) => {
                if let Some((x, y)) = back {
                    locked.set_cursor_position_hint(x, y);
                    self.window.commit();
                }
                locked.destroy();
            }
            None => {}
        }
    }

    /// Has the pointer look like that, if it's in the window.
    fn show(&mut self, look: Look) {
        let (Some(pointer), Some((entered, since))) = (&self.pointer, self.entered) else {
            return;
        };
        let is_known = (self.said).is_some_and(|(said, at)| said == look && at >= since + AGAIN);
        if is_known {
            return;
        }
        self.said = Some((look, Instant::now()));
        match (look, &self.shaper) {
            (Look::Own(shape), Some(shaper)) => shaper.set_shape(entered, known(shape)),
            // (It looks as the app has it.)
            (Look::Own(_), None) => {}
            _ => pointer.set_cursor(entered, None, 0, 0),
        }
    }
}

impl Catch for Desk {
    fn is_in_front(&mut self) -> bool {
        self.is_in_front
    }

    fn catch(&mut self, shown: &Shown, look: Look, back: (f64, f64)) -> Result<()> {
        let pointer = self.pointer.clone().context("there's no mouse")?;
        if self.inhibitor.is_none()
            && let Some(inhibits) = &self.inhibits
        {
            let (window, seat) = (&self.window, &self.seat);
            self.inhibitor = Some(inhibits.inhibit_shortcuts(window, seat, &self.handle, ()));
        }
        let within = within(&shown.seen);
        let is_right = match &self.kept {
            Some(Kept::In(_, kept)) => look != Look::Hidden && *kept == within,
            Some(Kept::There(_)) => look == Look::Hidden,
            None => false,
        };
        if !is_right {
            self.free(Some(back));
            let (window, always) = (&self.window, Lifetime::Persistent);
            let (constraints, handle) = (&self.constraints, &self.handle);
            self.kept = Some(match look {
                Look::Hidden => Kept::There(constraints.lock_pointer(
                    window,
                    &pointer,
                    None,
                    always,
                    handle,
                    (),
                )),
                _ => {
                    let part = self.compositor.create_region(handle, ());
                    let [x, y, width, height] = within;
                    part.add(x, y, width, height);
                    let some = Some(&part);
                    let confined =
                        constraints.confine_pointer(window, &pointer, some, always, handle, ());
                    part.destroy();
                    Kept::In(confined, within)
                }
            });
        }
        self.show(look);
        Ok(())
    }

    fn let_go(&mut self, over: bool) {
        self.free(None);
        if self.said.take().is_some()
            && let (Some(shaper), Some((entered, _))) = (&self.shaper, self.entered)
        {
            // (The app has it look otherwise again once there's a reason for it.)
            shaper.set_shape(entered, Known::Default);
        }
        // While the user wants it, it stays, though another window is in front: some desktops ask
        // them about it, once.
        if over && let Some(inhibitor) = self.inhibitor.take() {
            inhibitor.destroy();
        }
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.let_go(true);
        if let Some(motion) = self.motion.take() {
            motion.destroy();
        }
        if let Some(shaper) = self.shaper.take() {
            shaper.destroy();
        }
        if let Some(pointer) = self.pointer.take() {
            pointer.release();
        }
        if let Some(keyboard) = self.keyboard.take() {
            keyboard.release();
        }
        self.constraints.destroy();
        if let Some(motions) = &self.motions {
            motions.destroy();
        }
        if let Some(inhibits) = &self.inhibits {
            inhibits.destroy();
        }
        if let Some(shapes) = &self.shapes {
            shapes.destroy();
        }
        self.seat.release();
    }
}

/// The whole units that are within it: where they begin, and how many there are.
fn within(part: &Part) -> [i32; 4] {
    let along = |from: f64, length: f64| {
        let (first, last) = (from.ceil() as i32, (from + length).floor() as i32);
        (first, (last - first).max(1))
    };
    let (x, width) = along(part.x, part.width);
    let (y, height) = along(part.y, part.height);
    [x, y, width, height]
}

const fn known(shape: Shape) -> Known {
    match shape {
        Shape::Arrow => Known::Default,
        Shape::Text => Known::Text,
        Shape::Hand => Known::Pointer,
        Shape::Wait => Known::Wait,
        Shape::Busy => Known::Progress,
        Shape::Cross => Known::Crosshair,
        Shape::Help => Known::Help,
        Shape::No => Known::NotAllowed,
        Shape::Move => Known::AllScroll,
        Shape::Vertical => Known::NsResize,
        Shape::Horizontal => Known::EwResize,
        Shape::Falling => Known::NwseResize,
        Shape::Rising => Known::NeswResize,
        Shape::Up => Known::NResize,
    }
}

impl Dispatch<WlSeat, ()> for Hearing {
    fn event(
        this: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(there),
        } = event
        else {
            return;
        };
        let desk = &mut this.desk;
        if there.contains(Capability::Keyboard) && desk.keyboard.is_none() {
            desk.keyboard = Some(seat.get_keyboard(handle, ()));
        }
        if there.contains(Capability::Pointer) && desk.pointer.is_none() {
            let pointer = seat.get_pointer(handle, ());
            let motions = desk.motions.as_ref();
            desk.motion = motions.map(|it| it.get_relative_pointer(&pointer, handle, ()));
            let shapes = desk.shapes.as_ref();
            desk.shaper = shapes.map(|it| it.get_pointer(&pointer, handle, ()));
            desk.pointer = Some(pointer);
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Hearing {
    fn event(
        this: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, .. } => {
                this.desk.is_in_front = surface.id() == this.desk.window.id();
            }
            wl_keyboard::Event::Leave { .. } => this.desk.is_in_front = false,
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(state),
                ..
            } if this.desk.is_in_front => {
                if let Some(key) = usage(key) {
                    this.hands.press(key, state != KeyState::Released);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for Hearing {
    fn event(
        this: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let along = |axis| match axis {
            WEnum::Value(Axis::VerticalScroll) => Some(0),
            WEnum::Value(Axis::HorizontalScroll) => Some(1),
            _ => None,
        };
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } if surface.id() == this.desk.window.id() => {
                this.desk.entered = Some((serial, Instant::now()));
                this.hands.point((surface_x, surface_y));
            }
            wl_pointer::Event::Leave { .. } => this.desk.entered = None,
            _ if this.desk.entered.is_none() => {}
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => this.hands.point((surface_x, surface_y)),
            wl_pointer::Event::Button {
                button: name,
                state: WEnum::Value(state),
                ..
            } => {
                if let Some(button) = button(name) {
                    this.hands.click(button, state == ButtonState::Pressed);
                }
            }
            wl_pointer::Event::Axis { axis, value, .. } => {
                if let Some(along) = along(axis) {
                    this.slid[along] += value;
                }
            }
            wl_pointer::Event::AxisValue120 { axis, value120 } => {
                if let Some(along) = along(axis) {
                    this.turned[along] += f64::from(value120);
                }
            }
            wl_pointer::Event::AxisDiscrete { axis, discrete } => {
                if let Some(along) = along(axis) {
                    this.turned[along] += f64::from(discrete) * 120.0;
                }
            }
            wl_pointer::Event::Frame => {
                /// So far do things slide for a notch of a wheel, as desktops have it.
                const NOTCH: f64 = 15.0;
                let turned = std::mem::take(&mut this.turned);
                let slid = std::mem::take(&mut this.slid);
                let [down, right] = [0, 1].map(|along| match turned[along] {
                    0.0 => slid[along] * 120.0 / NOTCH,
                    turned => turned,
                });
                this.hands.turn(-down, right);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for Hearing {
    fn event(
        this: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion {
            dx_unaccel,
            dy_unaccel,
            ..
        } = event
        {
            this.hands.nudge(dx_unaccel, dy_unaccel);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Hearing {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Hearing: WlCompositor);
delegate_noop!(Hearing: WlRegion);
delegate_noop!(Hearing: ZwpPointerConstraintsV1);
delegate_noop!(Hearing: ignore ZwpConfinedPointerV1);
delegate_noop!(Hearing: ignore ZwpLockedPointerV1);
delegate_noop!(Hearing: ZwpRelativePointerManagerV1);
delegate_noop!(Hearing: ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(Hearing: ignore ZwpKeyboardShortcutsInhibitorV1);
delegate_noop!(Hearing: WpCursorShapeManagerV1);
delegate_noop!(Hearing: WpCursorShapeDeviceV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_stays_within_what_shows() {
        let part = |x, y, width, height| Part {
            x,
            y,
            width,
            height,
        };
        assert_eq!(within(&part(3.0, 4.0, 10.0, 20.0)), [3, 4, 10, 20]);
        assert_eq!(within(&part(3.2, 4.8, 10.0, 20.4)), [4, 5, 9, 20]);
        assert_eq!(within(&part(3.2, 4.8, 0.1, 0.1)), [4, 5, 1, 1]);
    }
}
