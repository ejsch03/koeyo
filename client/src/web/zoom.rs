//! How large everything on the page is: as large as the browser has it, times what the user wants.

use super::web::platform;
use crate::AppWindow;
use slint::{ComponentHandle, Weak};
use std::cell::Cell;

/// How small and how large everything can be, in percent, and what's between two steps.
pub const SMALLEST: u32 = 50;
pub const LARGEST: u32 = 200;
const STEP: u32 = 10;

pub struct Zoom {
    window: Weak<AppWindow>,
    /// What the user wants, in percent.
    percent: Cell<u32>,
}

impl Zoom {
    pub fn new(window: &AppWindow, percent: u32) -> Self {
        Self {
            window: window.as_weak(),
            percent: Cell::new(percent),
        }
    }

    /// Has everything be this large, in percent. Returns what it became.
    pub fn set(&self, percent: u32) -> u32 {
        self.percent.set(percent.clamp(SMALLEST, LARGEST));
        self.apply();
        self.percent.get()
    }

    pub fn apply(&self) {
        let zoom = self.percent.get() as f32 / 100.0;
        if let Some(window) = self.window.upgrade() {
            window.set_zoom(zoom);
        }
        platform::page().set_zoom(zoom);
    }

    /// What it would be with that many steps more, in percent.
    pub fn stepped(&self, steps: i32) -> u32 {
        let percent = self.percent.get();
        match steps {
            0 => percent,
            // (From between two steps, the next one is nearer.)
            1.. => (percent / STEP + steps.unsigned_abs()) * STEP,
            _ => percent.div_ceil(STEP).saturating_sub(steps.unsigned_abs()) * STEP,
        }
    }
}

/// How large the screen has everything.
pub fn screen_scale(_window: &AppWindow) -> f32 {
    super::web::page::window().device_pixel_ratio() as f32
}
