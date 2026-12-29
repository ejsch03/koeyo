//! How much of the page the screen's round corners and the like take, on phones.

use super::page;
use web_sys::HtmlElement;

/// In the browser's pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    pub top: f64,
    pub bottom: f64,
    pub left: f64,
    pub right: f64,
}

/// As it is now. (Only styles know it: `index.html` has a part whose padding is that.)
pub fn now() -> Insets {
    let part: HtmlElement = page::part("insets");
    let style = page::window().get_computed_style(&part).ok().flatten();
    let side = |name: &str| {
        let value = style.as_ref()?.get_property_value(name).ok()?;
        value.trim_end_matches("px").parse::<f64>().ok()
    };
    let side = |name: &str| side(name).unwrap_or(0.0);
    let mut insets = Insets {
        top: side("padding-top"),
        bottom: side("padding-bottom"),
        left: side("padding-left"),
        right: side("padding-right"),
    };
    // (A phone's keyboard is where the lower corners are: above it, there are none.)
    let window = page::window();
    let whole = window
        .inner_height()
        .ok()
        .and_then(|height| height.as_f64());
    if let (Some(seen), Some(whole)) = (window.visual_viewport(), whole)
        && seen.scale() <= 1.01
        && seen.height() < whole - insets.bottom - 1.0
    {
        insets.bottom = 0.0;
    }
    insets
}
