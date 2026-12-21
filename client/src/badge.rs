//! How many messages name the user, on koeyo's icon in the taskbar: the number, in a red circle.
//! It's only there while the window has a button in the taskbar, so not while it's hidden: Windows
//! makes a new one each time it shows again, and says so.

pub use imp::show;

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

/// (Not every taskbar that Linux has can show numbers, and none is told of them.)
#[cfg(not(windows))]
mod imp {
    pub fn show(_window: &crate::AppWindow, _count: usize) {}
}
