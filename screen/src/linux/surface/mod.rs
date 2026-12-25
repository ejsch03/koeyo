//! Where a shared picture shows: a surface of its own inside the app's window, which the GPU
//! draws to as soon as a picture is decoded, whatever the app is busy with.

mod paint;
pub(super) mod wayland;
pub(super) mod x11;

use super::{egl, gpu::Gpu};
pub use crate::kinds::surface::Area;
use crate::lock;
use anyhow::Result;
pub use paint::Painter;
use std::{
    cell::Cell,
    ffi::c_void,
    ptr::NonNull,
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::Duration,
};

/// The app's window, as the system knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parent {
    /// The `wl_display`, and its `wl_surface`.
    Wayland(NonNull<c_void>, NonNull<c_void>),
    /// Xlib's `Display`, and its number for the window.
    X11(NonNull<c_void>, u32),
}

/// What the surface's size and place are, for who draws. All of it is in pixels, from its own top
/// left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Place {
    size: (u32, u32),
    /// How large that is in the desktop's own units, if it goes by those, and where it is in the
    /// app's window.
    logical: (i32, i32),
    at: (i32, i32),
    /// What's black where there's no picture. It's as if the rest weren't there.
    seen: Area,
    /// Where the picture goes. It may be larger.
    picture: Area,
    /// What's cut out of it, and how round its corners are.
    hole: Option<(Area, i32)>,
    is_shown: bool,
}

/// Some of the app's window, in the desktop's own units.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Part {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Part {
    /// How far across it a place is, from 0 to 1 while it's in it.
    pub fn share(&self, (x, y): (f64, f64)) -> (f64, f64) {
        ((x - self.x) / self.width, (y - self.y) / self.height)
    }

    /// The place that's so far across it.
    pub fn spot(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (self.x + x * self.width, self.y + y * self.height)
    }
}

/// Where the picture is in the app's window, which may be larger than what shows, and what shows
/// of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shown {
    pub picture: Part,
    pub seen: Part,
}

impl Place {
    /// What of the picture shows, if any of it does.
    fn shown(&self) -> Option<Shown> {
        let (seen, picture) = (self.seen, self.picture);
        let (left, top) = (seen.x.max(picture.x), seen.y.max(picture.y));
        let right = (seen.x + seen.width).min(picture.x + picture.width);
        let bottom = (seen.y + seen.height).min(picture.y + picture.height);
        if !self.is_shown || right <= left || bottom <= top {
            return None;
        }
        let across = f64::from(self.logical.0) / f64::from(self.size.0.max(1));
        let down = f64::from(self.logical.1) / f64::from(self.size.1.max(1));
        let part = |area: Area| Part {
            x: f64::from(self.at.0) + f64::from(area.x) * across,
            y: f64::from(self.at.1) + f64::from(area.y) * down,
            width: f64::from(area.width) * across,
            height: f64::from(area.height) * down,
        };
        let seen = Area {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        };
        Some(Shown {
            picture: part(picture),
            seen: part(seen),
        })
    }
}

/// The surface, for the thread that the app's window belongs to.
pub struct Surface {
    parent: Parent,
    inside: Arc<Inside>,
    /// What's cut out of it, in the app's window.
    hole: Cell<Option<(Area, i32)>>,
    /// Where it was placed last, and how much larger pixels are than they'd be.
    placed: Cell<Option<(Area, Area, f64)>>,
}

/// The same, for the thread that draws.
#[derive(Clone)]
pub struct Canvas(Arc<Inside>);

struct Inside {
    child: Child,
    display: Arc<egl::Display>,
    place: Mutex<Place>,
    /// Someone draws, who has to make way for the next.
    taken: Mutex<bool>,
    left: Condvar,
}

/// What it is to the system.
pub(super) enum Child {
    Wayland(wayland::Child),
    X11(x11::Child),
}

impl Surface {
    /// Within the app's window. It's hidden until it's [placed](Surface::place).
    ///
    /// # Safety
    /// The window must be there and belong to the calling thread, and be there whenever this is
    /// used. The connection it has to the desktop must last as long as the program.
    pub unsafe fn new(parent: Parent) -> Result<Self> {
        // SAFETY: that's up to the caller.
        let (child, display) = unsafe {
            match parent {
                Parent::Wayland(connection, window) => {
                    let child = wayland::Child::new(connection, window)?;
                    let display = egl::Display::of_wayland(connection.as_ptr())?;
                    (Child::Wayland(child), display)
                }
                Parent::X11(connection, window) => {
                    let display = egl::Display::of_x11(connection.as_ptr())?;
                    (
                        Child::X11(x11::Child::new(window, &display.visuals()?)?),
                        display,
                    )
                }
            }
        };
        Ok(Self {
            parent,
            inside: Arc::new(Inside {
                child,
                display: Arc::new(display),
                place: Mutex::default(),
                taken: Mutex::default(),
                left: Condvar::new(),
            }),
            hole: Cell::default(),
            placed: Cell::default(),
        })
    }

    /// Whether it's in this window. (On Wayland, a window that was hidden is another one when it's
    /// there again, which may have the old one's address.)
    pub fn is_in(&self, window: Parent) -> bool {
        self.parent == window
            && match &self.inside.child {
                Child::Wayland(child) => child.has_window(),
                Child::X11(_) => true,
            }
    }

    /// Shows it at `seen`, with the picture at `picture`, of which only what's in `seen`
    /// shows. The desktop shows everything `scale` times as large as it would otherwise. Who
    /// draws has to draw again if this returns `true`.
    pub fn place(&self, seen: Area, picture: Area, scale: f32) -> bool {
        self.placed.set(Some((seen, picture, scale.into())));
        self.update()
    }

    /// Cuts `hole` out of it, with round corners, for what the window has there to show. Both
    /// that and `seen`, which is what [`Surface::place`] got, are in the window. Who draws has to
    /// draw again if this returns `true`.
    pub fn cut_out(&self, _seen: Area, hole: Option<Area>, corner: i32) -> bool {
        let hole = hole.map(|hole| (hole, corner));
        self.hole.replace(hole) != hole && self.update()
    }

    fn update(&self) -> bool {
        let Some((seen, picture, scale)) = self.placed.get() else {
            return false;
        };
        let hole = self.hole.get();
        // (While someone shows a picture, it stays where it is.)
        let mut place = lock(&self.inside.place);
        let new = match &self.inside.child {
            Child::Wayland(child) => child.place(seen, picture, hole, scale),
            Child::X11(child) => child.place(seen, picture, hole),
        };
        std::mem::replace(&mut *place, new) != new
    }

    pub fn hide(&self) {
        self.placed.set(None);
        let mut place = lock(&self.inside.place);
        place.is_shown = false;
        match &self.inside.child {
            Child::Wayland(child) => child.hide(),
            Child::X11(child) => child.hide(),
        }
    }

    /// Whether it can be seen, as far as the desktop tells: not while the app's window is
    /// minimized, say.
    pub fn is_seen(&self) -> bool {
        lock(&self.inside.place).is_shown
            && match &self.inside.child {
                Child::Wayland(child) => child.is_seen(),
                Child::X11(child) => child.is_seen(),
            }
    }

    pub fn canvas(&self) -> Canvas {
        Canvas(self.inside.clone())
    }
}

impl Canvas {
    /// The GPUs that can decode for it, or why not: first the one that shows it. They're only
    /// opened when they're asked for.
    pub fn gpus(&self) -> Result<impl Iterator<Item = Result<Gpu>>> {
        Gpu::for_display(&self.0.display)
    }

    /// What of the picture shows in the app's window.
    pub(super) fn shown(&self) -> Option<Shown> {
        lock(&self.0.place).shown()
    }

    pub(super) fn child(&self) -> &Child {
        &self.0.child
    }

    /// Has this thread draw to it, once whoever did it before is done.
    fn take(&self) {
        /// How long that may take.
        const HANDOVER: Duration = Duration::from_millis(500);
        let taken = lock(&self.0.taken);
        let waited = (self.0.left).wait_timeout_while(taken, HANDOVER, |taken| *taken);
        *waited.unwrap_or_else(PoisonError::into_inner).0 = true;
    }

    fn leave(&self) {
        *lock(&self.0.taken) = false;
        self.0.left.notify_one();
    }
}

#[cfg(test)]
mod tests;
