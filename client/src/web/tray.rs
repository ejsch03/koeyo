//! A page has no icon beside the clock, and nothing to hide: it's a tab like any other.

use super::web::page;
use crate::{AppWindow, Prefs};
use anyhow::Result;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

pub const fn has_tray() -> bool {
    false
}

pub fn start(window: &AppWindow, _now_hidden: bool) -> Result<()> {
    window.set_logo(logo(64));
    window.global::<Prefs>().on_bring_up(|| {
        // (Browsers only do that when the user clicked something, such as a notification.)
        let _ = page::window().focus();
    });
    Ok(())
}

/// koeyo's logo, this many pixels wide.
fn logo(size: u32) -> Image {
    let bytes: Vec<u8> = crate::logo::draw(size).into_iter().flatten().collect();
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &bytes, size, size,
    ))
}
