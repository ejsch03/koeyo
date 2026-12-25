//! How large everything in the window is: as large as the screen has it, which Windows says, times
//! what the user wants.
//!
//! The window's scale is both together, so all that goes by it fits: texts, pictures, where the
//! mouse is, and where a stream shows.

use crate::AppWindow;
use i_slint_core::{
    lengths::{LogicalRect, logical_size_from_api},
    window::WindowInner,
};
use slint::{
    ComponentHandle, LogicalSize, PhysicalSize, Timer, Weak,
    platform::WindowEvent as Told,
    winit_030::{
        WinitWindowAccessor,
        winit::{
            dpi,
            event::WindowEvent,
            keyboard::{Key, ModifiersState},
            window::Window,
        },
    },
};
use std::{cell::Cell, time::Duration};
use tracing::warn;

/// How small and how large everything can be, in percent, and what's between two steps.
pub const SMALLEST: u32 = 50;
pub const LARGEST: u32 = 200;
const STEP: u32 = 10;

/// How much of a screen the window can have: there's the bar at the bottom too, and the window's
/// own at the top.
const FREE: (f32, f32) = (0.95, 0.88);

pub struct Zoom {
    window: Weak<AppWindow>,
    /// What the user wants, in percent.
    percent: Cell<u32>,
    /// What the window's scale is to be, once there's a window.
    scale: Cell<Option<f32>>,
    /// Which keys are held for others to mean something else.
    held: Cell<ModifiersState>,
}

impl Zoom {
    pub fn new(window: &AppWindow, percent: u32) -> Self {
        Self {
            window: window.as_weak(),
            percent: Cell::new(percent),
            scale: Cell::new(None),
            held: Cell::default(),
        }
    }

    /// Has everything be this large, in percent, or as large as the screen has room for.
    /// Returns what it became.
    pub fn set(&self, percent: u32) -> u32 {
        let most = self
            .window
            .upgrade()
            .map_or(LARGEST, |window| most(&window));
        self.percent.set(percent.clamp(SMALLEST, most));
        self.apply();
        self.percent.get()
    }

    /// Has the window go by the screen that it's on, and what the user wants.
    pub fn apply(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let zoom = self.percent.get().min(most(&window)) as f32 / 100.0;
        let scale = screen_scale(&window) * zoom;
        self.scale.set(Some(scale));
        window.set_zoom(zoom);
        let size = window.window().size();
        let whole = whole(scale, size);
        if whole != window.window().scale_factor() {
            tell(
                &window,
                Told::ScaleFactorChanged {
                    scale_factor: whole,
                },
            );
            let size = size.to_logical(whole);
            tell(&window, Told::Resized { size });
        }
        self.make_room_soon();
    }

    /// Before the window is first shown: gives it the size that it comes with. (Wayland's only
    /// comes once it's shown, in the size that it prefers.)
    #[cfg(windows)]
    pub fn open(&self) {
        self.apply();
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let size = LogicalSize::new(window.get_usual_width(), window.get_usual_height());
        let size = size.to_physical(screen_scale(&window));
        window.window().set_size(size);
        make_room(&window);
    }

    /// (Not while Windows may be about to make the window another size.)
    fn make_room_soon(&self) {
        let weak = self.window.clone();
        Timer::single_shot(Duration::ZERO, move || {
            if let Some(window) = weak.upgrade() {
                make_room(&window);
            }
        });
    }

    /// Hears what happens to the window before the window does, and calls `wanted` if the user
    /// wants another percentage. Returns whether it's for nobody else.
    pub fn hear(&self, event: &WindowEvent, wanted: impl FnOnce(u32)) -> bool {
        match event {
            WindowEvent::ScaleFactorChanged { .. } => {
                self.apply();
                return true;
            }
            WindowEvent::Resized(size) => self.fit(*size),
            WindowEvent::ModifiersChanged(held) => self.held.set(held.state()),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => {
                let percent = wish(self.held.get(), &event.logical_key, self.percent.get());
                if let Some(percent) = percent {
                    if event.state.is_pressed() {
                        wanted(percent);
                    }
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    /// The window is about to be this large.
    fn fit(&self, size: dpi::PhysicalSize<u32>) {
        draw_all_soon(&self.window);
        let (Some(scale), Some(window)) = (self.scale.get(), self.window.upgrade()) else {
            return;
        };
        // As after it was maximized, if it was made larger meanwhile what's in it.
        let least = least(&window);
        if size.width < least.width || size.height < least.height {
            self.make_room_soon();
        }
        let size = PhysicalSize::new(size.width, size.height);
        if !is_whole(window.window().scale_factor(), size) {
            let scale_factor = whole(scale, size);
            tell(&window, Told::ScaleFactorChanged { scale_factor });
        }
    }
}

/// Has all of the window drawn anew, once it has its new size. Slint only does so if that's another
/// in its own units, too. If it's not, as on a screen with another scale, what's left from before
/// would show, for a window that's shared memory (Wayland's) keeps that.
fn draw_all_soon(window: &Weak<AppWindow>) {
    let window = window.clone();
    Timer::single_shot(Duration::ZERO, move || {
        let Some(window) = window.upgrade() else {
            return;
        };
        let window = window.window();
        let size = window.size().to_logical(window.scale_factor());
        let all = LogicalRect::from_size(logical_size_from_api(size));
        let slint = WindowInner::from_pub(window).window_adapter();
        slint.renderer().mark_dirty_region(all.into());
        window.request_redraw();
    });
}

/// What the user wants with a key, in percent, if it's this that they want.
fn wish(held: ModifiersState, key: &Key, percent: u32) -> Option<u32> {
    // (AltGr is both Ctrl and Alt.)
    if !held.control_key() || held.alt_key() || held.super_key() {
        return None;
    }
    let Key::Character(key) = key else {
        return None;
    };
    match key.as_str() {
        // Plus is often on the key of the equals sign, with Shift.
        "+" | "=" => Some((percent / STEP + 1) * STEP),
        "-" | "_" => Some((percent.div_ceil(STEP) - 1) * STEP),
        "0" => Some(100),
        _ => None,
    }
}

/// How large the screen that the window is on has everything.
pub fn screen_scale(window: &AppWindow) -> f32 {
    let scale = window.window().with_winit_window(Window::scale_factor);
    scale.map_or(1.0, |scale| scale as f32)
}

/// The most that everything can be, in percent, for what has to fit into the window to still do
/// so on its screen.
fn most(window: &AppWindow) -> u32 {
    let screen = window.window().with_winit_window(Window::current_monitor);
    let Some(screen) = screen.flatten().map(|screen| screen.size()) else {
        return LARGEST;
    };
    let least = LogicalSize::new(window.get_tightest_width(), window.get_tightest_height());
    most_on((screen.width, screen.height), screen_scale(window), least)
}

fn most_on(screen: (u32, u32), scale: f32, least: LogicalSize) -> u32 {
    let wide = screen.0 as f32 * FREE.0 / least.width;
    let high = screen.1 as f32 * FREE.1 / least.height;
    let percent = (wide.min(high) / scale * 100.0) as u32;
    (percent / STEP * STEP).clamp(100, LARGEST)
}

/// Has the window be as large as what's in it needs at least, and on its screen if it grows for
/// that.
fn make_room(window: &AppWindow) {
    let least = least(window);
    window.window().with_winit_window(|window| {
        if window.is_minimized() == Some(true) {
            return;
        }
        window.set_min_inner_size(Some(least));
        let (now, outer) = (window.inner_size(), window.outer_size());
        let size = dpi::PhysicalSize::new(now.width.max(least.width), now.height.max(least.height));
        if size == now || window.is_maximized() || window.fullscreen().is_some() {
            return;
        }
        // (Windows does so at once, and slint hears of it.)
        let _ = window.request_inner_size(size);
        let (Some(screen), Ok(at)) = (window.current_monitor(), window.outer_position()) else {
            return;
        };
        let (wide, high) = (
            size.width + outer.width - now.width,
            size.height + outer.height - now.height,
        );
        let (corner, room) = (screen.position(), screen.size());
        let x = within(at.x, wide, corner.x, room.width, FREE.0);
        let y = within(at.y, high, corner.y, room.height, FREE.1);
        if (x, y) != (at.x, at.y) {
            window.set_outer_position(dpi::PhysicalPosition::new(x, y));
        }
    });
}

/// The fewest pixels that there can be in the window.
fn least(window: &AppWindow) -> dpi::PhysicalSize<u32> {
    let scale = window.window().scale_factor();
    let pixels = |length: f32| (length * scale).round() as u32;
    let (width, height) = (window.get_least_width(), window.get_least_height());
    dpi::PhysicalSize::new(pixels(width), pixels(height))
}

/// Where something this long starts for it to end on a screen, if it starts on that: the screen
/// is from `corner` on, and so much of its `room` is free.
fn within(at: i32, long: u32, corner: i32, room: u32, free: f32) -> i32 {
    let end = corner + (room as f32 * (1.0 + free) / 2.0) as i32;
    at.min((end - long as i32).max(corner))
}

/// `scale`, or one that's next to it, with which the window is drawn up to its edges. Slint
/// turns the window's pixels into its own lengths, and those back into pixels: what's lost on
/// the way, even if it's next to nothing, costs the last row or column.
fn whole(scale: f32, size: PhysicalSize) -> f32 {
    let near = (0..1024).flat_map(|i| [scale.to_bits() + i, scale.to_bits() - i]);
    near.map(f32::from_bits)
        .find(|near| is_whole(*near, size))
        .unwrap_or(scale)
}

fn is_whole(scale: f32, size: PhysicalSize) -> bool {
    [size.width, size.height]
        .iter()
        .all(|side| (*side as f32 / scale * scale) as u32 == *side)
}

fn tell(window: &AppWindow, event: Told) {
    if let Err(e) = window.window().dispatch_event_with_result(event) {
        warn!("can't have the window be another size: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAST: LogicalSize = LogicalSize {
        width: 620.0,
        height: 460.0,
    };

    #[test]
    fn keys_go_from_step_to_step() {
        let ctrl = ModifiersState::CONTROL;
        let press = |held, key: &str, percent| wish(held, &Key::Character(key.into()), percent);
        assert_eq!(press(ctrl, "+", 100), Some(110));
        assert_eq!(press(ctrl, "=", 110), Some(120));
        assert_eq!(press(ctrl | ModifiersState::SHIFT, "+", 100), Some(110));
        assert_eq!(press(ctrl, "-", 100), Some(90));
        assert_eq!(press(ctrl, "0", 170), Some(100));
        // Someone wrote that into the settings.
        assert_eq!(press(ctrl, "+", 123), Some(130));
        assert_eq!(press(ctrl, "-", 123), Some(120));
        // What's typed isn't for this, nor what AltGr makes.
        assert_eq!(press(ModifiersState::empty(), "+", 100), None);
        assert_eq!(press(ModifiersState::SHIFT, "+", 100), None);
        assert_eq!(press(ctrl | ModifiersState::ALT, "0", 100), None);
        assert_eq!(press(ctrl, "v", 100), None);
    }

    #[test]
    fn what_has_to_fit_still_fits_on_the_screen() {
        assert_eq!(most_on((3840, 2160), 1.5, LEAST), LARGEST);
        assert_eq!(most_on((2560, 1440), 1.0, LEAST), LARGEST);
        assert_eq!(most_on((1920, 1080), 1.0, LEAST), LARGEST);
        assert_eq!(most_on((1920, 1080), 1.5, LEAST), 130);
        // It can always be as large as it comes.
        assert_eq!(most_on((800, 600), 1.5, LEAST), 100);
    }

    #[test]
    fn the_window_stays_on_its_screen() {
        assert_eq!(within(100, 900, 0, 1080, 0.88), 100);
        assert_eq!(within(300, 900, 0, 1080, 0.88), 115);
        assert_eq!(within(300, 2000, 0, 1080, 0.88), 0);
        assert_eq!(within(-1500, 1200, -1920, 1920, 0.95), -1500);
        assert_eq!(within(-500, 1200, -1920, 1920, 0.95), -1248);
    }

    #[test]
    fn windows_are_drawn_up_to_their_edges() {
        let mut lost = 0;
        for screen in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
            for percent in (SMALLEST..=LARGEST).step_by(STEP as usize) {
                let scale = screen * (percent as f32 / 100.0);
                for side in (300..4000).step_by(7) {
                    let size = PhysicalSize::new(side, side * 10 / 16);
                    lost += u32::from(!is_whole(scale, size));
                    let whole = whole(scale, size);
                    assert!(is_whole(whole, size), "{size:?} at {scale}");
                    assert!((whole / scale - 1.0).abs() < 0.0002);
                }
            }
        }
        assert!(lost > 0, "then this isn't needed anymore");
    }
}
