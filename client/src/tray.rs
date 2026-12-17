//! Closing the window only hides it. The icon beside the clock brings it back, or quits.

use crate::{AppWindow, Tray, stage};
use anyhow::{Context, Result};
use slint::{
    CloseRequestResponse, ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode,
};
use std::{cell::RefCell, rc::Rc, time::Duration};
use tracing::warn;
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        System::Threading::{
            CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForSingleObject,
        },
        UI::WindowsAndMessaging::{
            ASFW_ANY, AllowSetForegroundWindow, GetSystemMetrics, SM_CXSMICON, SetForegroundWindow,
        },
    },
    core::{PCWSTR, w},
};

/// What there is in Windows while a koeyo is hidden, for another to tell it to show itself.
const SHOW: PCWSTR = w!("Local\\koeyo, show yourself");

/// How often a hidden one looks whether it was told.
const LOOK: Duration = Duration::from_millis(200);

/// Shows the koeyo that's hidden, if there is one: whoever starts it again means that one.
pub fn show_hidden() -> bool {
    unsafe {
        let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, SHOW) else {
            return false;
        };
        // The program that was just started may come to the front, and lets the other.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let told = SetEvent(event).is_ok();
        let _ = CloseHandle(event);
        told
    }
}

/// There while the window is hidden.
struct Hidden {
    event: HANDLE,
    _look: Timer,
}

impl Hidden {
    /// Calls `show` once another koeyo says so.
    fn new(show: impl Fn() + 'static) -> Result<Self> {
        let event = unsafe { CreateEventW(None, false, false, SHOW) }.context("making an event")?;
        let look = Timer::default();
        look.start(TimerMode::Repeated, LOOK, move || {
            if unsafe { WaitForSingleObject(event, 0) } == WAIT_OBJECT_0 {
                show();
            }
        });
        Ok(Self { event, _look: look })
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.event) };
    }
}

/// Puts the icon there, for as long as what's returned is.
pub fn start(window: &AppWindow) -> Result<Tray> {
    let tray = Tray::new()?;
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
    tray.set_logo(logo(size.clamp(16, 64) as u32));
    window.set_logo(logo(64));

    let hidden = Rc::new(RefCell::new(None));
    let (weak, shown) = (window.as_weak(), hidden.clone());
    let show = move || {
        *shown.borrow_mut() = None;
        if let Some(window) = weak.upgrade() {
            bring_up(&window);
        }
    };
    tray.on_open(show.clone());
    tray.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    window.window().on_close_requested(move || {
        // (Not at once, as it ends what calls it.)
        let show = show.clone();
        let show = move || Timer::single_shot(Duration::ZERO, show.clone());
        match Hidden::new(show) {
            Ok(now) => *hidden.borrow_mut() = Some(now),
            Err(e) => warn!("only the icon can show this again: {e:#}"),
        }
        CloseRequestResponse::HideWindow
    });
    let (weak, icon) = (window.as_weak(), tray.as_weak());
    window.on_room_changed(move || {
        if let (Some(window), Some(tray)) = (weak.upgrade(), icon.upgrade()) {
            tray.set_room(window.get_room());
        }
    });
    tray.show()?;
    Ok(tray)
}

fn bring_up(window: &AppWindow) {
    if let Err(e) = window.show() {
        return warn!("can't show the window: {e}");
    }
    window.window().set_minimized(false);
    if let Ok(handle) = stage::handle(window) {
        let _ = unsafe { SetForegroundWindow(handle) };
    }
}

/// koeyo's logo, this many pixels wide: the same as `website/icon.svg`.
fn logo(size: u32) -> Image {
    const BACK: [f32; 3] = [124.0, 140.0, 255.0];
    const LINES: [f32; 3] = [21.0, 22.0, 28.0];
    /// In a square of 32, as the corner is.
    const LETTER: [[(f32, f32); 2]; 3] = [
        [(11.5, 7.0), (11.5, 25.0)],
        [(21.5, 12.0), (11.5, 20.0)],
        [(15.0, 17.5), (21.5, 25.0)],
    ];
    const CORNER: f32 = 9.0;
    const THICK: f32 = 3.6;

    let scale = size as f32 / 32.0;
    // How much of a pixel is inside of something whose edge is this far away.
    let inside = |away: f32| (0.5 - away * scale).clamp(0.0, 1.0);
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(size, size);
    for (i, pixel) in pixels.make_mut_slice().iter_mut().enumerate() {
        let at = |i: u32| (i as f32 + 0.5) / scale;
        let (x, y) = (at(i as u32 % size), at(i as u32 / size));
        let over = |v: f32| (v - 16.0).abs() - 16.0 + CORNER;
        let (dx, dy) = (over(x), over(y));
        let square = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - CORNER;
        let line = |[(ax, ay), (bx, by)]: [(f32, f32); 2]| {
            let (dx, dy) = (bx - ax, by - ay);
            let along = ((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy);
            let along = along.clamp(0.0, 1.0);
            (x - ax - dx * along).hypot(y - ay - dy * along) - THICK / 2.0
        };
        let letter = inside(LETTER.map(line).into_iter().fold(f32::MAX, f32::min));
        let [r, g, b] = [0, 1, 2].map(|i| (BACK[i] + (LINES[i] - BACK[i]) * letter) as u8);
        let a = (inside(square) * 255.0) as u8;
        *pixel = Rgba8Pixel { r, g, b, a };
    }
    Image::from_rgba8(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logo_is_a_letter_on_a_round_square() {
        for size in [16, 24, 64] {
            let logo = logo(size).to_rgba8().unwrap();
            let at = |x: f32, y: f32| {
                let pixel = |v: f32| (v / 32.0 * size as f32) as usize;
                let pixel = logo.as_slice()[pixel(y) * size as usize + pixel(x)];
                (pixel.a, pixel.b > 128)
            };
            assert_eq!(at(0.1, 0.1).0, 0, "outside of the corner");
            assert_eq!(at(16.0, 2.0), (255, true), "above the letter");
            assert_eq!(at(11.5, 16.0), (255, false), "in the letter");
        }
    }

    #[test]
    fn another_one_is_told() {
        let told = Rc::new(RefCell::new(0));
        assert!(!show_hidden(), "a koeyo is hidden on this computer");
        let counts = told.clone();
        let hidden = Hidden::new(move || *counts.borrow_mut() += 1).unwrap();
        assert!(show_hidden());
        let heard = unsafe { WaitForSingleObject(hidden.event, 0) };
        assert_eq!(heard, WAIT_OBJECT_0);
        drop(hidden);
        assert!(!show_hidden());
    }
}
