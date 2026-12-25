//! What there is to share: whatever the desktop's own dialog has to choose from (see
//! [`super::portal`]).

use super::portal::{self, Kind, Session};
use crate::capture::Target;
pub use crate::kinds::sources::{Source, Thumbnail};
use anyhow::Result;

/// What to have the desktop ask for. Neither is anything that can be shared itself.
pub fn list() -> Vec<Source> {
    let source = |target, name: &str, detail: &str| Source {
        target,
        name: name.into(),
        detail: detail.into(),
    };
    vec![
        source(
            Target::Screen(0),
            "A whole screen",
            "You choose which one next",
        ),
        source(Target::Window(0), "A window", "You choose which one next"),
    ]
}

/// There are none: only the desktop knows how they look.
pub fn thumbnails(
    _targets: &[Target],
    _most: (u32, u32),
    _each: impl FnMut(Target, Option<Thumbnail>) -> bool,
) {
}

/// Has the desktop ask the user for one of those, and waits until they chose. `None` if they'd
/// rather not. It's shared until it's [ended](Target::end).
pub fn ask(what: Target) -> Result<Option<Target>> {
    let (kind, target): (_, fn(isize) -> Target) = match what {
        Target::Screen(_) => (Kind::Screen, Target::Screen),
        Target::Window(_) => (Kind::Window, Target::Window),
    };
    let session = Session::ask(kind)?;
    Ok(session.map(|session| target(portal::keep(session))))
}
