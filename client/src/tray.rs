//! Closing the window only hides it, and so does minimizing it, if that's what the user wants. The
//! icon beside the clock brings it back, or quits, and so does starting koeyo again: that shows the
//! one that's hidden. (Where nothing shows the icon, as on GNOME without an extension, closing the
//! window quits.)

use crate::{AppWindow, Prefs, Tray};
use anyhow::Result;
use imp::Hidden;
use slint::{CloseRequestResponse, ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Timer};
use std::{cell::RefCell, rc::Rc, time::Duration};
use tracing::warn;

#[cfg(not(windows))]
pub use imp::folder;
pub use imp::{drawing, has_tray, show_hidden};

/// How often a hidden one looks whether it was told.
const LOOK: Duration = Duration::from_millis(200);

/// Puts the icon there, for as long as what's returned is. `now_hidden` is whether the window is
/// hidden at first.
pub fn start(window: &AppWindow, now_hidden: bool) -> Result<Tray> {
    let tray = Tray::new()?;
    tray.set_logo(icon(0));
    #[cfg(not(windows))]
    crate::badge::follow(&tray);
    window.set_logo(logo(64));

    let hidden = Rc::new(RefCell::new(None));
    let (weak, shown) = (window.as_weak(), hidden.clone());
    let show = move || {
        *shown.borrow_mut() = None;
        if let Some(window) = weak.upgrade() {
            imp::bring_up(&window);
        }
    };
    tray.on_open(show.clone());
    window.global::<Prefs>().on_bring_up(show.clone());
    tray.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    // Has whoever starts koeyo again show this one, from when it's hidden.
    #[cfg(not(windows))]
    let hides = window.as_weak();
    let wait = Rc::new(move || {
        // (Not at once, as it ends what calls it.)
        let show = show.clone();
        let show = move || Timer::single_shot(Duration::ZERO, show.clone());
        match Hidden::new(show) {
            Ok(now) => *hidden.borrow_mut() = Some(now),
            Err(e) => warn!("only the icon can show this again: {e:#}"),
        }
        #[cfg(not(windows))]
        imp::hiding(&hides);
    });
    if now_hidden {
        wait();
    }
    let (weak, closed) = (window.as_weak(), wait.clone());
    window.window().on_close_requested(move || {
        let stays = weak
            .upgrade()
            .is_some_and(|window| window.global::<Prefs>().get_stays());
        // Without the icon, nothing would show that koeyo still runs, nor quit it.
        match stays && imp::has_tray() {
            true => closed(),
            false => drop(slint::quit_event_loop()),
        }
        CloseRequestResponse::HideWindow
    });
    let weak = window.as_weak();
    window.global::<Prefs>().on_hide(move || {
        let Some(window) = weak.upgrade().filter(|_| imp::has_tray()) else {
            return;
        };
        wait();
        if let Err(e) = window.hide() {
            warn!("can't hide the window: {e}");
        }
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

/// The icon beside the clock, only the logo's kitten, while so many messages name the user.
/// (Windows has that number on the taskbar.)
pub fn icon(#[cfg_attr(windows, allow(unused_variables))] calls: usize) -> Image {
    let size = imp::icon_size();
    #[allow(unused_mut)]
    let mut pixels = crate::logo::draw_kitten(size);
    #[cfg(not(windows))]
    if calls > 0 {
        crate::badge::put(&mut pixels, size, calls);
    }
    image(size, pixels)
}

/// koeyo's logo, this many pixels wide.
fn logo(size: u32) -> Image {
    image(size, crate::logo::draw(size))
}

fn image(size: u32, pixels: Vec<[u8; 4]>) -> Image {
    let bytes: Vec<u8> = pixels.into_iter().flatten().collect();
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &bytes, size, size,
    ))
}

/// Windows tells a hidden koeyo with an event that's there while it is.
#[cfg(windows)]
mod imp {
    use super::LOOK;
    use crate::{AppWindow, stage};
    use anyhow::{Context, Result};
    use slint::{ComponentHandle, Timer, TimerMode};
    use std::{cell::Cell, time::Duration};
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
                ASFW_ANY, AllowSetForegroundWindow, GetForegroundWindow, GetSystemMetrics,
                SM_CXSMICON, SetForegroundWindow, SwitchToThisWindow,
            },
        },
        core::{PCWSTR, w},
    };

    /// What there is in Windows while a koeyo is hidden, for another to tell it to show itself.
    /// (Tests leave alone the one that's used on this computer.)
    const SHOW: PCWSTR = match cfg!(test) {
        true => w!("Local\\koeyo in a test, show yourself"),
        false => w!("Local\\koeyo, show yourself"),
    };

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
    pub struct Hidden {
        event: HANDLE,
        _look: Timer,
    }

    impl Hidden {
        /// Calls `show` once another koeyo says so.
        pub fn new(show: impl Fn() + 'static) -> Result<Self> {
            let event =
                unsafe { CreateEventW(None, false, false, SHOW) }.context("making an event")?;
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

    /// Whether anything shows the icon: Windows always has the place beside the clock.
    pub fn has_tray() -> bool {
        true
    }

    /// How large the icon is, as Windows shows small ones.
    pub fn icon_size() -> u32 {
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
        size.clamp(16, 64) as u32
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

    pub fn bring_up(window: &AppWindow) {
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
            // (If Windows doesn't let it, as what was clicked isn't koeyo's own, there's still what
            // switches windows by the keyboard.)
            unsafe {
                let _ = SetForegroundWindow(handle);
                if GetForegroundWindow() != handle {
                    SwitchToThisWindow(handle, true);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{cell::RefCell, rc::Rc};

        #[test]
        fn another_one_is_told() {
            let told = Rc::new(RefCell::new(0));
            assert!(!show_hidden(), "another test is at it");
            let counts = told.clone();
            let hidden = Hidden::new(move || *counts.borrow_mut() += 1).unwrap();
            assert!(show_hidden());
            let heard = unsafe { WaitForSingleObject(hidden.event, 0) };
            assert_eq!(heard, WAIT_OBJECT_0);
            drop(hidden);
            assert!(!show_hidden());
        }
    }
}

/// Linux tells a hidden koeyo by connecting to a socket of its own, there while it's hidden.
/// (Wayland has no hidden windows: the window is made anew each time it shows.)
#[cfg(not(windows))]
mod imp {
    use super::LOOK;
    use crate::{AppWindow, stage, wayland, x11};
    use anyhow::{Context, Result};
    use koeyo_screen::surface::Parent;
    use slint::{ComponentHandle, Timer, TimerMode, Weak, winit_030::WinitWindowAccessor as _};
    use std::{
        fs,
        io::{self, Read as _, Write as _},
        os::unix::net::{UnixListener, UnixStream},
        path::PathBuf,
        time::Duration,
    };
    use tracing::warn;

    /// Where the user's programs have what's only there while they run, which nobody else gets
    /// into. (A Flatpak's is its own, but for its app's folder, which each one that runs shares,
    /// and which the desktop finds in the same place.)
    pub fn folder() -> Option<PathBuf> {
        let mut path = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
        if let Some(app) = std::env::var_os("FLATPAK_ID") {
            path.push("app");
            path.push(app);
        }
        Some(path)
    }

    /// Where the socket is.
    fn address() -> Option<PathBuf> {
        // (Tests leave alone the one that's used on this computer.)
        Some(folder()?.join(match cfg!(test) {
            true => "koeyo-test-show",
            false => "koeyo-show",
        }))
    }

    /// Shows the koeyo that's hidden, if there is one: whoever starts it again means that one.
    /// (Whatever started this one lets it come to the front, which is for that one, then.)
    pub fn show_hidden() -> bool {
        let Some(mut hidden) = address().and_then(|it| UnixStream::connect(it).ok()) else {
            return false;
        };
        let token = wayland::passed_on().unwrap_or_default();
        let _ = hidden.write_all(token.as_bytes());
        true
    }

    /// There while the window is hidden.
    pub struct Hidden {
        address: PathBuf,
        _look: Timer,
    }

    impl Hidden {
        /// Calls `show` once another koeyo says so.
        pub fn new(show: impl Fn() + 'static) -> Result<Self> {
            let address = address().context("there's no XDG_RUNTIME_DIR")?;
            // (What a koeyo that crashed left behind.)
            let _ = fs::remove_file(&address);
            let listener = UnixListener::bind(&address)
                .with_context(|| format!("listening at {}", address.display()))?;
            listener.set_nonblocking(true)?;
            let look = Timer::default();
            look.start(TimerMode::Repeated, LOOK, move || {
                if let Some(token) = told(&listener) {
                    if !token.is_empty() {
                        wayland::allow(token);
                    }
                    show();
                }
            });
            Ok(Self {
                address,
                _look: look,
            })
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.address);
        }
    }

    /// What another koeyo passed on, if one connected since it was last looked at.
    fn told(listener: &UnixListener) -> Option<String> {
        /// It writes as soon as it's connected.
        const PATIENCE: Duration = Duration::from_millis(100);
        let mut told = None;
        loop {
            match listener.accept() {
                Ok((from, _)) => {
                    let mut token = String::new();
                    let _ = from.set_read_timeout(Some(PATIENCE));
                    let _ = from.take(4096).read_to_string(&mut token);
                    told = Some(token);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return told,
                Err(e) => {
                    warn!("can't hear another koeyo: {e}");
                    return told;
                }
            }
        }
    }

    /// Whether anything shows the icon, beside the clock: GNOME has nothing there, unless an
    /// extension adds it. (If it can't be told, there's likely nothing.)
    pub fn has_tray() -> bool {
        let shown = || -> Result<bool> {
            let bus = zbus::blocking::Connection::session()?;
            let watcher = zbus::names::BusName::try_from("org.kde.StatusNotifierWatcher")?;
            Ok(zbus::blocking::fdo::DBusProxy::new(&bus)?.name_has_owner(watcher)?)
        };
        shown().unwrap_or_else(|e| {
            warn!("can't tell whether the icon shows: {e:#}");
            false
        })
    }

    /// How large the icon is: what's beside the clock makes it as small as it needs.
    pub fn icon_size() -> u32 {
        64
    }

    /// The window is being drawn.
    pub fn drawing() {}

    /// The window is about to be hidden.
    pub fn hiding(window: &Weak<AppWindow>) {
        let window = window.clone();
        // (Once it is.)
        Timer::single_shot(Duration::ZERO, move || {
            let hidden = window.upgrade().filter(|it| !it.window().is_visible());
            if let Some(Ok(Parent::X11(_, number))) = hidden.map(|it| stage::parent(&it))
                && let Err(e) = x11::withdraw(number)
            {
                warn!("the window may still be in the taskbar: {e:#}");
            }
        });
    }

    pub fn bring_up(window: &AppWindow) {
        if let Err(e) = window.show() {
            return warn!("can't show the window: {e}");
        }
        window.window().set_minimized(false);
        // Once the window is there again, it's to be as it was, and in front.
        let window = window.as_weak();
        let shown = async move {
            let Some(window) = window.upgrade() else {
                return;
            };
            if let Ok(shown) = window.window().winit_window().await {
                crate::theme::title_bar_again(&window);
                // (The one is for X11, the other for Wayland.)
                shown.focus_window();
                wayland::bring_up(&window);
            }
        };
        if let Err(e) = slint::spawn_local(shown) {
            warn!("the window may be behind others: {e}");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn another_one_is_told() {
            assert!(!show_hidden(), "another test is at it");
            let address = address().unwrap();
            let listener = UnixListener::bind(&address).unwrap();
            listener.set_nonblocking(true).unwrap();
            assert_eq!(told(&listener), None);
            assert!(show_hidden() && show_hidden());
            assert!(told(&listener).is_some(), "twice is once");
            assert_eq!(told(&listener), None);
            drop(listener);
            fs::remove_file(&address).unwrap();
            assert!(!show_hidden());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The color at a place in the square of 32 that the SVG is drawn in.
    fn at(logo: &Image, x: f32, y: f32) -> [u8; 4] {
        let logo = logo.to_rgba8().unwrap();
        let pixel = |v: f32| (v / 32.0 * logo.width() as f32) as u32;
        let p = logo.as_slice()[(pixel(y) * logo.width() + pixel(x)) as usize];
        [p.r, p.g, p.b, p.a]
    }

    /// The color of the kitten's back.
    const SHADE: [u8; 4] = [208, 212, 255, 255];

    #[test]
    fn the_logo_is_a_kitten_that_floats_on_a_round_square() {
        for size in [16, 32, 64, 256] {
            let logo = logo(size);
            let at = |x, y| at(&logo, x, y);
            assert_eq!(at(0.1, 0.1)[3], 0, "outside of the corner");
            // It's #5865f2 halfway, lighter above and darker further down.
            let halfway = at(1.5, 16.0);
            for (is, wanted) in halfway.into_iter().zip([0x58, 0x65, 0xf2, 0xff]) {
                assert!(is.abs_diff(wanted) < 3, "the square: {halfway:?}");
            }
            let (top, bottom) = (at(16.0, 1.6), at(16.0, 30.4));
            for (above, below) in top.into_iter().zip(bottom).take(3) {
                assert!(above > below + 10, "{top:?} above {bottom:?}");
            }
            assert_eq!(at(13.8, 8.7), [255; 4], "its head");
            assert_eq!(at(21.0, 19.3), SHADE, "its back");
            assert!(at(17.0, 11.0)[0] < 100, "an eye: {:?}", at(17.0, 11.0));
            let (shadow, beside) = (at(16.5, 28.3), at(26.0, 28.3));
            assert!(shadow[2] + 10 < beside[2], "{shadow:?} on {beside:?}");
        }
    }

    #[test]
    fn beside_the_clock_there_is_only_the_kitten_and_it_is_mostly_white() {
        for size in [16, 20, 24, 32, 64] {
            let icon = image(size, crate::logo::draw_kitten(size));
            let at = |x, y| at(&icon, x, y);
            // Nothing's around it, not even between its ears.
            for (x, y) in [
                (0.5, 0.5),
                (31.5, 0.5),
                (31.5, 31.5),
                (0.5, 31.5),
                (12.0, 1.0),
            ] {
                assert_eq!(at(x, y)[3], 0, "at {x}, {y}, with {size}");
            }
            assert_eq!(at(13.0, 8.0), [255; 4], "its head");
            assert_eq!(at(23.0, 22.0), SHADE, "its back");
            let tail = at(5.3, 24.4);
            assert!(tail[0].abs_diff(SHADE[0]) < 5 && tail[3] == 255, "{tail:?}");
            for (x, y) in [(9.0, 12.5), (17.4, 10.6)] {
                assert!(at(x, y)[0] < 120, "an eye: {:?}", at(x, y));
            }
            let pixels = icon.to_rgba8().unwrap();
            let seen = pixels.as_slice().iter().filter(|p| p.a > 127);
            let light = seen.clone().filter(|p| p.r.min(p.g) > 200).count();
            assert!(light * 2 > seen.count(), "with {size}");
        }
    }

    #[test]
    fn large_ones_have_its_whole_face_and_small_ones_what_is_seen_of_it() {
        // Beside a pupil, there's the rest of the eye, unless the icon is too small for that.
        let beside = |size| {
            let icon = image(size, crate::logo::draw_kitten(size));
            at(&icon, 19.1, 10.8)
        };
        assert_eq!(beside(256), [163, 171, 255, 255]);
        assert!(beside(64)[2] > 220, "{:?}", beside(64));
        for size in [16, 24, 32] {
            assert!(beside(size)[2] < 200, "with {size}: {:?}", beside(size));
        }
    }

    #[test]
    fn the_website_has_the_same_logo() {
        use crate::logo::{FACE, FOOT, SHADOW, SHAPES, SMALL_FACE, TIP};
        let svg = include_str!("../../website/icon.svg");
        let path = |shape: &[(f32, f32)]| {
            let mut path = format!("M{} {}", shape[0].0, shape[0].1);
            for curve in shape[1..].chunks(3) {
                let points: Vec<_> = curve.iter().map(|(x, y)| format!("{x} {y}")).collect();
                path += &format!("C{}", points.join(" "));
            }
            path
        };
        for shape in SHAPES {
            assert!(svg.contains(&path(shape)), "{}", path(shape));
        }
        for (shape, thick, color, _) in FACE.iter().chain(SMALL_FACE) {
            let [r, g, b] = color.map(|c| c as u8);
            let color = format!("#{r:02x}{g:02x}{b:02x}");
            let how = match thick {
                0.0 => format!(r#"fill="{color}""#),
                thick => format!(r#"stroke="{color}" stroke-width="{thick}""#),
            };
            let mark = format!(r#"<path d="{}" {how}/>"#, path(shape));
            assert!(svg.contains(&mark), "{mark}");
        }
        for ((x, y), (rx, ry), turned) in [TIP, FOOT, SHADOW] {
            let mut oval = format!(r#"<ellipse cx="{x}" cy="{y}" rx="{rx}" ry="{ry}""#);
            if turned != 0.0 {
                oval += &format!(r#" transform="rotate({turned} {x} {y})""#);
            }
            assert!(svg.contains(&oval), "{oval}");
        }
    }
}
