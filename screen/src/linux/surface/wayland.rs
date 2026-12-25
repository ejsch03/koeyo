//! On Wayland, it's a "subsurface" of the app's window.

use super::{Area, Place};
use crate::lock;
use anyhow::{Context as _, Result, anyhow, ensure};
use libloading::Library;
use std::{
    ffi::{c_int, c_void},
    ptr::NonNull,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_region::WlRegion,
        wl_registry::{self, WlRegistry},
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

/// A surface in the app's window.
pub struct Child {
    connection: Connection,
    /// What the desktop has to tell of it. (The app's own thread reads that, among all else.)
    queue: Mutex<(EventQueue<Frames>, Frames)>,
    handle: QueueHandle<Frames>,
    parent: WlSurface,
    pub surface: WlSurface,
    subsurface: WlSubsurface,
    /// Says how large it is, whatever the pictures' size.
    viewport: WpViewport,
}

/// Since when a picture has waited to be on the screen.
#[derive(Default)]
struct Frames(Option<Instant>);

impl Child {
    /// # Safety
    /// They must be a `wl_display` that lasts as long as the program, and a `wl_surface`.
    pub unsafe fn new(display: NonNull<c_void>, window: NonNull<c_void>) -> Result<Self> {
        // SAFETY: that's up to the caller.
        let (connection, window) = unsafe {
            let backend = Backend::from_foreign_display(display.as_ptr().cast());
            let surface = ObjectId::from_ptr(WlSurface::interface(), window.as_ptr().cast());
            (Connection::from_backend(backend), surface)
        };
        let parent = WlSurface::from_id(&connection, window.context("that's no window")?)?;
        let (globals, queue) = registry_queue_init::<Frames>(&connection)?;
        let handle = queue.handle();
        let compositor: WlCompositor = globals.bind(&handle, 1..=4, ())?;
        let subcompositor: WlSubcompositor = globals.bind(&handle, 1..=1, ())?;
        let viewporter: WpViewporter =
            (globals.bind(&handle, 1..=1, ())).context("this desktop doesn't scale pictures")?;
        let surface = compositor.create_surface(&handle, ());
        let subsurface = subcompositor.get_subsurface(&surface, &parent, &handle, ());
        // It shows new pictures whether the window has anything new or not.
        subsurface.set_desync();
        // The mouse goes to the app's window.
        let nowhere = compositor.create_region(&handle, ());
        surface.set_input_region(Some(&nowhere));
        nowhere.destroy();
        let viewport = viewporter.get_viewport(&surface, &handle, ());
        viewporter.destroy();
        subcompositor.destroy();
        Ok(Self {
            connection,
            queue: Mutex::new((queue, Frames::default())),
            handle,
            parent,
            surface,
            subsurface,
            viewport,
        })
    }

    pub fn place(&self, seen: Area, picture: Area, hole: Option<(Area, i32)>, scale: f64) -> Place {
        let ((x, y), place) = lay_out(seen, picture, hole, scale);
        // (Once its window is gone, desktops end the connection of who still moves it.)
        if self.has_window() {
            self.subsurface.set_position(x, y);
            // That counts as soon as the window has something new.
            self.parent.commit();
            let _ = self.connection.flush();
        }
        place
    }

    /// Whether the window it's in is still there.
    pub fn has_window(&self) -> bool {
        self.parent.is_alive()
    }

    pub fn hide(&self) {
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        let _ = self.connection.flush();
        lock(&self.queue).1 = Frames::default();
    }

    /// Whoever draws is about to show a picture of that size.
    pub fn shows(&self, place: &Place) {
        let (width, height) = place.logical;
        self.viewport.set_destination(width.max(1), height.max(1));
        let (queue, frames) = &mut *lock(&self.queue);
        let _ = queue.dispatch_pending(frames);
        if frames.0.is_none() {
            frames.0 = Some(Instant::now());
            self.surface.frame(&self.handle, ());
        }
    }

    /// Desktops tell when it's time for the next picture. They don't while nobody can see it.
    pub fn is_seen(&self) -> bool {
        /// Whatever the screen, it had time for a picture.
        const LATE: Duration = Duration::from_millis(1500);
        let (queue, frames) = &mut *lock(&self.queue);
        let _ = queue.dispatch_pending(frames);
        frames.0.is_none_or(|since| since.elapsed() < LATE)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.viewport.destroy();
        self.subsurface.destroy();
        self.surface.destroy();
        let _ = self.connection.flush();
    }
}

/// Where the surface goes in the window, and what's where in it.
///
/// Its place and its size are in the desktop's own units. Unless those are pixels, it starts and
/// ends at the next one that's between two pixels, too: the desktop would blur it otherwise.
fn lay_out(
    seen: Area,
    picture: Area,
    hole: Option<(Area, i32)>,
    scale: f64,
) -> ((i32, i32), Place) {
    /// How finely desktops scale.
    const STEPS: i32 = 120;
    let steps = ((scale * f64::from(STEPS)).round() as i32).max(1);
    let common = gcd(steps, STEPS);
    // So many units are so many pixels.
    let (units, pixels) = (STEPS / common, steps / common);
    let along = |from: i32, len: i32| {
        let first = from.div_euclid(pixels);
        let last = (from + len.max(1) + pixels - 1).div_euclid(pixels);
        (first, last - first)
    };
    let (left, across) = along(seen.x, seen.width);
    let (top, down) = along(seen.y, seen.height);
    let inside = |area: Area| Area {
        x: area.x - left * pixels,
        y: area.y - top * pixels,
        ..area
    };
    let place = Place {
        size: ((across * pixels) as u32, (down * pixels) as u32),
        logical: (across * units, down * units),
        seen: inside(seen),
        picture: inside(picture),
        hole: hole.map(|(hole, corner)| (inside(hole), corner)),
        is_shown: true,
    };
    ((left * units, top * units), place)
}

const fn gcd(a: i32, b: i32) -> i32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

impl Dispatch<WlRegistry, GlobalListContents> for Frames {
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

impl Dispatch<WlCallback, ()> for Frames {
    fn event(
        this: &mut Self,
        _: &WlCallback,
        _: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        this.0 = None;
    }
}

delegate_noop!(Frames: WlCompositor);
delegate_noop!(Frames: WlSubcompositor);
delegate_noop!(Frames: WlSubsurface);
delegate_noop!(Frames: WlRegion);
delegate_noop!(Frames: WpViewporter);
delegate_noop!(Frames: WpViewport);
delegate_noop!(Frames: ignore WlSurface);

/// What EGL draws to: `wl_egl_window`.
pub struct Native {
    raw: NonNull<c_void>,
    library: &'static Functions,
}

// SAFETY: any thread may use it.
unsafe impl Send for Native {}

struct Functions {
    create: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    resize: unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int),
    /// It stays, as the functions are in it.
    _library: Library,
}

fn functions() -> Result<&'static Functions> {
    static LOADED: OnceLock<Result<Functions, String>> = OnceLock::new();
    // SAFETY: that's how `wayland-egl-core.h` declares them.
    let load = || unsafe {
        let library = Library::new("libwayland-egl.so.1")?;
        Ok(Functions {
            create: *library.get(b"wl_egl_window_create\0")?,
            destroy: *library.get(b"wl_egl_window_destroy\0")?,
            resize: *library.get(b"wl_egl_window_resize\0")?,
            _library: library,
        })
    };
    let loaded = LOADED.get_or_init(|| load().map_err(|e: libloading::Error| e.to_string()));
    loaded
        .as_ref()
        .map_err(|e| anyhow!("Wayland's library for EGL isn't there: {e}"))
}

impl Native {
    pub fn new(surface: &WlSurface) -> Result<Self> {
        let library = functions()?;
        // SAFETY: it's a surface.
        let raw = unsafe { (library.create)(surface.id().as_ptr().cast(), 1, 1) };
        ensure!(!raw.is_null(), "Wayland makes nothing to draw to");
        let raw = NonNull::new(raw).context("Wayland makes nothing to draw to")?;
        Ok(Self { raw, library })
    }

    pub const fn as_ptr(&self) -> *mut c_void {
        self.raw.as_ptr()
    }

    /// The next picture has this size.
    pub fn resize(&self, (width, height): (u32, u32)) {
        // SAFETY: it's there.
        unsafe { (self.library.resize)(self.as_ptr(), width as i32, height as i32, 0, 0) };
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        // SAFETY: nobody uses it anymore.
        unsafe { (self.library.destroy)(self.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn area(x: i32, y: i32, width: i32, height: i32) -> Area {
        Area {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn pictures_stay_sharp_however_the_desktop_scales() {
        let (seen, picture) = (area(101, 53, 1501, 844), area(90, 53, 1520, 844));
        for scale in [1.0, 1.1, 1.15, 1.2, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0] {
            let ((x, y), place) = lay_out(seen, picture, Some((seen, 8)), scale);
            // As many pixels as the desktop makes of it.
            let along = |units: i32, pixels: i32| {
                let off = f64::from(units) * scale - f64::from(pixels);
                assert!(off.abs() < 1e-6, "{scale}: {place:?}");
            };
            along(place.logical.0, place.size.0 as i32);
            along(place.logical.1, place.size.1 as i32);
            along(x, seen.x - place.seen.x);
            along(y, seen.y - place.seen.y);
            // All of it's there, with little around it.
            assert!((0..32).contains(&place.seen.x) && (0..32).contains(&place.seen.y));
            let right = place.size.0 as i32 - place.seen.x - seen.width;
            let bottom = place.size.1 as i32 - place.seen.y - seen.height;
            assert!(
                (0..32).contains(&right) && (0..32).contains(&bottom),
                "{scale}: {place:?}"
            );
            assert_eq!(place.picture.x, place.seen.x - 11);
            assert_eq!(place.hole, Some((place.seen, 8)));
        }
        let ((x, y), place) = lay_out(seen, picture, None, 1.0);
        assert_eq!(((x, y), place.logical), ((101, 53), (1501, 844)));
        assert_eq!(place.seen, area(0, 0, 1501, 844));
    }
}
