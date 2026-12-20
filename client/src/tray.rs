//! Closing the window only hides it. The icon beside the clock brings it back, or quits.

use crate::{AppWindow, Tray, stage};
use anyhow::{Context, Result};
use slint::{
    CloseRequestResponse, ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use tracing::warn;
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0},
        Graphics::{
            Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute},
            Gdi::GdiFlush,
        },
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

/// How long nobody sees the window at most while it waits to be drawn.
const DRAWN: Duration = Duration::from_millis(400);

thread_local! {
    /// The window, while it's there but Windows doesn't show it yet.
    static COVERED: Cell<Option<HWND>> = const { Cell::new(None) };
}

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

/// Whether Windows shows the window, even if it's there.
fn cover(handle: HWND, covered: bool) {
    let covered = i32::from(covered);
    // SAFETY: it points at what lives through the call, of the size given.
    let done = unsafe {
        DwmSetWindowAttribute(
            handle,
            DWMWA_CLOAK,
            (&raw const covered).cast(),
            size_of::<i32>() as u32,
        )
    };
    if let Err(e) = done {
        warn!("can't cover the window: {e}");
    }
}

fn uncover() {
    if let Some(handle) = COVERED.take() {
        // What's drawn may still wait for more to be drawn with it.
        let _ = unsafe { GdiFlush() };
        cover(handle, false);
    }
}

/// The window is being drawn: once it is, it may be seen.
pub fn drawing() {
    if COVERED.get().is_some() {
        Timer::single_shot(Duration::ZERO, uncover);
    }
}

fn bring_up(window: &AppWindow) {
    // Windows has nothing but white for what was hidden, until that's drawn again.
    if !window.window().is_visible()
        && let Ok(handle) = stage::handle(window)
    {
        cover(handle, true);
        COVERED.set(Some(handle));
        Timer::single_shot(DRAWN, uncover);
    }
    if let Err(e) = window.show() {
        uncover();
        return warn!("can't show the window: {e}");
    }
    window.window().set_minimized(false);
    if let Ok(handle) = stage::handle(window) {
        let _ = unsafe { SetForegroundWindow(handle) };
    }
}

/// koeyo's logo, this many pixels wide.
fn logo(size: u32) -> Image {
    let bytes: Vec<u8> = crate::logo::draw(size).into_iter().flatten().collect();
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &bytes, size, size,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logo_is_a_face_on_a_round_square() {
        for size in [16, 32, 64, 256] {
            let logo = logo(size).to_rgba8().unwrap();
            // Where in the square of 32 that the SVG is drawn in.
            let at = |x: f32, y: f32| {
                let pixel = |v: f32| (v / 32.0 * size as f32) as usize;
                let p = logo.as_slice()[pixel(y) * size as usize + pixel(x)];
                (p.r, p.g, p.b, p.a)
            };
            assert_eq!(at(0.1, 0.1).3, 0, "outside of the corner");
            let (r, g, b, a) = at(16.0, 2.0);
            assert!(
                a == 255 && b > 240 && r < 160 && g < 170,
                "the square: {:?}",
                (r, g, b, a)
            );
            assert_eq!(at(16.0, 9.5), (255, 255, 255, 255), "the bubble");
            assert_eq!(at(10.6, 23.0).0, 255, "its tail");
            assert!(at(12.4, 14.2).0 < 60, "an eye");
            assert!(at(16.0, 17.9).0 < 140, "the smile");
            let cheek = at(9.9, 17.6);
            assert!(cheek.0 == 255 && cheek.1 < 230, "a cheek, pink: {cheek:?}");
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
