//! What there is to share: whatever the browser lets the user choose from.

use super::capture::Target;
pub use crate::kinds::sources::{Source, Thumbnail};

/// What to have the browser ask for (see [`super::capture::ask`]), which isn't anything that can be
/// shared itself.
pub fn list() -> Vec<Source> {
    vec![Source {
        target: Target::Screen(0),
        name: "A tab, a window or a screen".into(),
        detail: "Your browser asks you which one next".into(),
    }]
}

/// There are none: only the browser knows how they look.
pub fn thumbnails(
    _targets: &[Target],
    _most: (u32, u32),
    _each: impl FnMut(Target, Option<Thumbnail>) -> bool,
) {
}
