//! How many messages name the user, on koeyo's icon in the taskbar: the number, in a red circle.
//! On Windows, it's only there while the window has a button in the taskbar, so not while it's
//! hidden: Windows makes a new one each time it shows again, and says so.

pub use imp::show;
#[cfg(not(windows))]
pub use imp::{follow, put};

#[cfg(windows)]
mod imp {
    use crate::{AppWindow, stage};
    use anyhow::{Context, Result};
    use std::{cell::Cell, sync::OnceLock};
    use tracing::warn;
    use windows::{
        Win32::{
            Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM},
            Graphics::Gdi::{
                ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
                CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS,
                DeleteDC, DeleteObject, FW_BOLD, GdiFlush, OUT_DEFAULT_PRECIS, SelectObject,
                SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
            },
            System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            UI::{
                Shell::{DefSubclassProc, ITaskbarList3, SetWindowSubclass, TaskbarList},
                WindowsAndMessaging::{
                    CreateIcon, DestroyIcon, GetSystemMetrics, HICON, RegisterWindowMessageW,
                    SM_CXSMICON,
                },
            },
        },
        core::{HSTRING, w},
    };

    /// The circle's color, as in the list of channels (`Theme.alert`).
    const RED: [u8; 3] = [0xda, 0x37, 0x3c];

    /// Which of the window's listeners this is.
    const LISTENER: usize = 0x6b6f_6579;

    thread_local! {
        /// The number that's there, or would be if the window had a button.
        static SHOWN: Cell<usize> = const { Cell::new(0) };
    }

    /// Shows that so many messages name the user, or nothing if none does.
    pub fn show(window: &AppWindow, count: usize) {
        if SHOWN.replace(count) == count {
            return;
        }
        // (Without a window there's no button either.)
        let Ok(handle) = stage::handle(window) else {
            return;
        };
        // (It's the same one if it listens already.)
        if !unsafe { SetWindowSubclass(handle, Some(heard), LISTENER, 0) }.as_bool() {
            warn!("can't hear of the taskbar's new buttons");
        }
        put(handle, count);
    }

    /// What Windows sends to a window whose button was just made.
    fn button_made() -> u32 {
        static MESSAGE: OnceLock<u32> = OnceLock::new();
        *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) })
    }

    /// Hears what the window does, before it.
    unsafe extern "system" fn heard(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _: usize,
        _: usize,
    ) -> LRESULT {
        // (New ones have nothing on them.)
        if message == button_made() && SHOWN.get() > 0 {
            put(window, SHOWN.get());
        }
        unsafe { DefSubclassProc(window, message, wparam, lparam) }
    }

    fn put(window: HWND, count: usize) {
        if let Err(e) = try_put(window, count) {
            warn!("can't show {count} on the taskbar: {e:#}");
        }
    }

    fn try_put(window: HWND, count: usize) -> Result<()> {
        let taskbar: ITaskbarList3 =
            unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) }
                .context("there's no taskbar")?;
        unsafe { taskbar.HrInit() }?;
        if count == 0 {
            unsafe { taskbar.SetOverlayIcon(window, HICON::default(), None) }?;
            return Ok(());
        }
        let icon = icon(count)?;
        let said = match count {
            1 => "1 message mentions you".to_owned(),
            _ => format!("{count} messages mention you"),
        };
        let put = unsafe { taskbar.SetOverlayIcon(window, icon, &HSTRING::from(said)) };
        // (The taskbar has its own by now.)
        let _ = unsafe { DestroyIcon(icon) };
        Ok(put?)
    }

    /// What fits in such a small circle.
    fn label(count: usize) -> String {
        match count {
            0..=9 => count.to_string(),
            _ => "9+".into(),
        }
    }

    fn icon(count: usize) -> Result<HICON> {
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64);
        // Windows has them blue first.
        let pixels: Vec<u8> = draw(size as usize, &label(count))?
            .into_iter()
            .flat_map(|[r, g, b, a]| [b, g, r, a])
            .collect();
        // (What's see-through is told by the pixels themselves. Its rows are of whole words.)
        let mask = vec![0u8; ((size + 15) / 16 * 2 * size) as usize];
        let icon = unsafe { CreateIcon(None, size, size, 1, 32, mask.as_ptr(), pixels.as_ptr()) };
        icon.context("making an icon")
    }

    /// The circle with that in it, `size` pixels wide and high: red, green, blue and alpha, row
    /// after row.
    fn draw(size: usize, label: &str) -> Result<Vec<[u8; 4]>> {
        let text = write(size, label)?;
        let middle = size as f32 / 2.0;
        let pixel = |i: usize| {
            let at = |i: usize| i as f32 + 0.5 - middle;
            let away = at(i % size).hypot(at(i / size)) - middle;
            let white = f32::from(text[i]) / 255.0;
            let [r, g, b] = RED.map(|c| (f32::from(c) + (255.0 - f32::from(c)) * white) as u8);
            [r, g, b, ((0.5 - away).clamp(0.0, 1.0) * 255.0) as u8]
        };
        Ok((0..size * size).map(pixel).collect())
    }

    /// Writes something in the middle of a square, and returns how much of each pixel it covers.
    fn write(size: usize, label: &str) -> Result<Vec<u8>> {
        // How high the letters are, without what's above and below them.
        let height = match label.len() {
            1 => size as f32 * 0.98,
            _ => size as f32 * 0.78,
        };
        let header = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            // (The first row is at the top.)
            biWidth: 2 * size as i32,
            biHeight: -2 * size as i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let info = BITMAPINFO {
            bmiHeader: header,
            ..Default::default()
        };
        // With room around it, as it's put in the middle by where its pixels are.
        let wide = 2 * size;
        let letters: Vec<u16> = label.encode_utf16().collect();
        let mut drawn = vec![0u8; wide * wide];
        unsafe {
            let paper = CreateCompatibleDC(None);
            let font = CreateFontW(
                -(height * 0.86).round() as i32,
                0,
                0,
                0,
                FW_BOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Segoe UI"),
            );
            let mut bits = std::ptr::null_mut();
            let picture = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0);
            if let Ok(picture) = picture {
                let before = (
                    SelectObject(paper, picture.into()),
                    SelectObject(paper, font.into()),
                );
                SetBkMode(paper, TRANSPARENT);
                SetTextColor(paper, COLORREF(0xff_ffff));
                let at = size as i32 / 4;
                let _ = TextOutW(paper, at, at, &letters);
                let _ = GdiFlush();
                // SAFETY: Windows made room for that many pixels of 4 bytes, and is done with them.
                let pixels =
                    std::slice::from_raw_parts(bits.cast::<[u8; 4]>().cast_const(), wide * wide);
                for (to, from) in drawn.iter_mut().zip(pixels) {
                    *to = from[1];
                }
                SelectObject(paper, before.0);
                SelectObject(paper, before.1);
                let _ = DeleteObject(picture.into());
            }
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(paper);
            picture.context("making a picture")?;
        }
        Ok(centered(&drawn, wide, size))
    }

    /// What's drawn on a square, in the middle of a smaller one.
    fn centered(drawn: &[u8], wide: usize, size: usize) -> Vec<u8> {
        // Where the first and the last are that have something, going by one of the two ways.
        let bounds = |place: fn(usize, usize) -> usize| {
            let inked = drawn.iter().enumerate().filter(|(_, ink)| **ink > 64);
            let places = inked.map(|(i, _)| place(i, wide));
            places.fold((wide, 0), |(first, last), at| (first.min(at), last.max(at)))
        };
        let (left, right) = bounds(|i, wide| i % wide);
        let (top, bottom) = bounds(|i, wide| i / wide);
        // How far the smaller one's corner is from the other's.
        let corner = |first: usize, last: usize| (first + last + 1).saturating_sub(size) / 2;
        let (x, y) = (corner(left, right), corner(top, bottom));
        let pixel = |i: usize| {
            let (x, y) = (x + i % size, y + i / size);
            match x < wide && y < wide {
                true => drawn[y * wide + x],
                false => 0,
            }
        };
        (0..size * size).map(pixel).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn numbers_are_in_the_middle_of_a_red_circle() {
            for (size, count) in [(16, 1), (16, 4), (20, 9), (24, 10), (32, 7), (64, 120)] {
                let pixels = draw(size, &label(count)).unwrap();
                let at = |x: usize, y: usize| pixels[y * size + x];
                assert_eq!(pixels.len(), size * size);
                // Nothing in the corners, and red at the edges.
                assert_eq!(at(0, 0)[3], 0);
                assert_eq!(at(size - 1, size - 1)[3], 0);
                let edge = at(size / 2, size - 2);
                assert_eq!(edge, [RED[0], RED[1], RED[2], 255], "{count} at {size}");
                // As much room on both sides of the number.
                let is_white = |p: [u8; 4]| p[1] > 0x90;
                let columns = (0..size).filter(|x| (0..size).any(|y| is_white(at(*x, y))));
                let columns: Vec<_> = columns.collect();
                let (first, last) = (columns[0], *columns.last().unwrap());
                let right = size - 1 - last;
                assert!(first.abs_diff(right) <= 2, "{first} and {right} of {size}");
                assert!(first > 0 && right > 0, "{count} at {size}");
            }
        }

        #[test]
        fn icons_are_made_for_all_numbers() {
            assert_eq!([1, 9, 10, 250].map(label), ["1", "9", "9+", "9+"]);
            for count in [1, 9, 10] {
                let icon = icon(count).unwrap();
                unsafe { DestroyIcon(icon) }.unwrap();
            }
        }
    }
}

/// Linux has the number on koeyo's icon beside the clock, which every desktop shows as koeyo draws
/// it, and on the taskbar where that can show one: KDE's does, and so do Ubuntu's and others that
/// are made like it. (They go by koeyo's entry in the menu, which an AppImage may not have.)
#[cfg(not(windows))]
mod imp {
    use crate::{APP_ID, AppWindow, Tray, tray};
    use anyhow::Result;
    use slint::Weak;
    use std::{
        cell::{Cell, RefCell},
        collections::HashMap,
        sync::mpsc::{self, Receiver, Sender},
        thread,
    };
    use tracing::debug;
    use zbus::{blocking::Connection, zvariant::Value};

    /// The circle's color, as in the list of channels (`Theme.alert`).
    const RED: [f32; 3] = [218.0, 55.0, 60.0];

    /// How large it is on the icon, and how far its middle is from the top left.
    const RADIUS: f32 = 0.33;
    const MIDDLE: f32 = 1.0 - RADIUS;

    thread_local! {
        static SHOWN: Cell<usize> = const { Cell::new(0) };
        static ICON: RefCell<Option<Weak<Tray>>> = const { RefCell::new(None) };
        /// What tells the taskbar, once there was something to tell.
        static TASKBAR: RefCell<Option<Sender<usize>>> = const { RefCell::new(None) };
    }

    /// That's the icon beside the clock.
    pub fn follow(icon: &Tray) {
        ICON.set(Some(icon.as_weak()));
    }

    /// Shows that so many messages name the user, or nothing if none does.
    pub fn show(_window: &AppWindow, count: usize) {
        if SHOWN.replace(count) == count {
            return;
        }
        let icon = ICON.with_borrow(|icon| icon.as_ref().and_then(Weak::upgrade));
        if let Some(icon) = icon {
            icon.set_logo(tray::icon(count));
        }
        TASKBAR.with_borrow_mut(|taskbar| {
            let told = taskbar.get_or_insert_with(|| {
                let (tell, told) = mpsc::channel();
                let run = move || {
                    if let Err(e) = tell_taskbar(&told) {
                        debug!("no taskbar is told how many messages there are: {e}");
                    }
                };
                // (Without it, there's nobody to tell.)
                let _ = thread::Builder::new().name("taskbar".into()).spawn(run);
                tell
            });
            let _ = told.send(count);
        });
    }

    /// Whoever wants to know hears it, by the way that Ubuntu's taskbar once had. It's gone when
    /// koeyo is.
    fn tell_taskbar(counts: &Receiver<usize>) -> Result<()> {
        const PATH: &str = "/com/rustychads/koeyo";
        const LAUNCHER: &str = "com.canonical.Unity.LauncherEntry";
        let bus = Connection::session()?;
        let entry = format!("application://{APP_ID}.desktop");
        for count in counts {
            let about = HashMap::from([
                ("count", Value::from(i64::try_from(count)?)),
                ("count-visible", Value::from(count > 0)),
            ]);
            bus.emit_signal(None::<&str>, PATH, LAUNCHER, "Update", &(&entry, about))?;
        }
        Ok(())
    }

    /// Puts the number on an icon, `size` pixels wide and high.
    pub fn put(icon: &mut [[u8; 4]], size: u32, count: usize) {
        let scale = size as f32;
        for (i, pixel) in (0..).zip(icon) {
            let at = |i: u32| (i as f32 + 0.5) / scale - MIDDLE;
            let (x, y) = (at(i % size), at(i / size));
            // How much of the pixel is inside of something whose edge is this far away.
            let inside = |away: f32| (0.5 - away * scale).clamp(0.0, 1.0);
            // A little of what's around it is cut out of the icon.
            let around = inside(x.hypot(y) - RADIUS - 0.04);
            if around == 0.0 {
                continue;
            }
            let red = inside(x.hypot(y) - RADIUS);
            let white = inside(label(count, (x, y)));
            let kept = 1.0 - around;
            let [r, g, b, a] = pixel.map(f32::from);
            let color = [r, g, b].map(|c| c * kept * a / 255.0);
            let alpha = a / 255.0 * kept + red;
            let mix = |i: usize| {
                let on = RED[i] + (255.0 - RED[i]) * white;
                (color[i] + on * red) / alpha.max(0.001)
            };
            *pixel = [mix(0), mix(1), mix(2), alpha.min(1.0) * 255.0].map(|c| c.round() as u8);
        }
    }

    type Line = &'static [(f32, f32)];

    /// How each digit is written, from 1 to 9, and a plus: within 1 across and 1.6 down.
    const STROKES: [&[Line]; 10] = [
        &[&[(0.15, 0.4), (0.6, 0.05), (0.6, 1.55)]],
        &[&[
            (0.05, 0.42),
            (0.15, 0.16),
            (0.4, 0.03),
            (0.65, 0.06),
            (0.86, 0.24),
            (0.88, 0.5),
            (0.72, 0.8),
            (0.05, 1.55),
            (0.95, 1.55),
        ]],
        &[&[
            (0.08, 0.2),
            (0.35, 0.03),
            (0.65, 0.05),
            (0.87, 0.25),
            (0.85, 0.52),
            (0.65, 0.7),
            (0.4, 0.74),
            (0.7, 0.78),
            (0.92, 1.0),
            (0.9, 1.3),
            (0.65, 1.53),
            (0.32, 1.55),
            (0.05, 1.36),
        ]],
        &[&[(0.72, 1.55), (0.72, 0.05), (0.02, 1.12), (1.0, 1.12)]],
        &[&[
            (0.88, 0.05),
            (0.2, 0.05),
            (0.12, 0.72),
            (0.42, 0.58),
            (0.72, 0.64),
            (0.92, 0.88),
            (0.92, 1.2),
            (0.72, 1.48),
            (0.4, 1.56),
            (0.05, 1.38),
        ]],
        &[SIX],
        &[&[(0.03, 0.05), (0.95, 0.05), (0.38, 1.55)]],
        &[
            &[
                (0.5, 0.03),
                (0.77, 0.12),
                (0.86, 0.38),
                (0.77, 0.63),
                (0.5, 0.74),
                (0.23, 0.63),
                (0.14, 0.38),
                (0.23, 0.12),
                (0.5, 0.03),
            ],
            &[
                (0.5, 0.74),
                (0.82, 0.86),
                (0.94, 1.15),
                (0.82, 1.44),
                (0.5, 1.56),
                (0.18, 1.44),
                (0.06, 1.15),
                (0.18, 0.86),
                (0.5, 0.74),
            ],
        ],
        &[SIX],
        &[&[(0.05, 0.8), (0.95, 0.8)], &[(0.5, 0.35), (0.5, 1.25)]],
    ];

    /// (Upside down, it's a 9.)
    const SIX: Line = &[
        (0.8, 0.05),
        (0.42, 0.35),
        (0.14, 0.75),
        (0.06, 1.1),
        (0.18, 1.42),
        (0.5, 1.56),
        (0.82, 1.42),
        (0.94, 1.1),
        (0.82, 0.8),
        (0.5, 0.67),
        (0.18, 0.8),
        (0.06, 1.1),
    ];

    /// How far a place is from the number, as seen from the middle of its circle: less than 0 on
    /// it.
    fn label(count: usize, (x, y): (f32, f32)) -> f32 {
        /// How much of the circle a digit is high, and how thick lines are.
        const HIGH: f32 = RADIUS * 1.15 / 1.6;
        const THICK: f32 = 0.15;
        let digit = |what: usize, scale: f32, across: f32| {
            let (mut x, mut y) = ((x - across) / scale + 0.5, y / scale + 0.8);
            if what == 9 {
                (x, y) = (1.0 - x, 1.6 - y);
            }
            let lines = STROKES[what - 1].iter().flat_map(|line| line.windows(2));
            let away = lines.map(|ends| away((x, y), ends[0], ends[1]));
            (away.fold(f32::MAX, f32::min) - THICK) * scale
        };
        match count {
            0 => f32::MAX,
            1..=9 => digit(count, HIGH, 0.0),
            // What fits in such a small circle.
            _ => digit(9, HIGH * 0.85, -HIGH * 0.52).min(digit(10, HIGH * 0.6, HIGH * 0.62)),
        }
    }

    /// How far it is to the line from `a` to `b`.
    fn away((x, y): (f32, f32), (ax, ay): (f32, f32), (bx, by): (f32, f32)) -> f32 {
        let (dx, dy) = (bx - ax, by - ay);
        let along = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        (x - ax - dx * along).hypot(y - ay - dy * along)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_number_is_white_on_red_in_the_corner() {
            const SIZE: u32 = 64;
            let plain = crate::logo::draw_kitten(SIZE);
            let drawn = |count| {
                let mut icon = plain.clone();
                put(&mut icon, SIZE, count);
                icon
            };
            let icons: Vec<_> = (1..=12).map(drawn).collect();
            if let Ok(folder) = std::env::var("DUMP") {
                let all: Vec<u8> = icons.iter().flatten().flatten().copied().collect();
                std::fs::write(format!("{folder}/badges-64x{}.rgba", 64 * 12), all).unwrap();
            }
            let count = |icon: &[[u8; 4]], what: fn(&[u8; 4]) -> bool| {
                icon.iter().filter(|pixel| what(pixel)).count()
            };
            let red = |p: &[u8; 4]| p[0] > 200 && p[1] < 80 && p[2] < 80 && p[3] == 255;
            for (i, icon) in icons.iter().enumerate() {
                assert!(count(icon, red) > 500, "{}", i + 1);
                // The rest is as it was.
                assert_eq!(icon[..SIZE as usize * 10], plain[..SIZE as usize * 10]);
                assert_eq!(icon == &icons[8], i == 8, "{} isn't like 9", i + 1);
            }
            assert!(
                count(&plain, red) == 0 && icons[9] == icons[11],
                "9+ is all beyond 9"
            );
        }
    }
}
