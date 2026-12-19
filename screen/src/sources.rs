//! What there is to share: windows and screens, with a small picture of each.

use crate::{
    capture::{Capture, Target, Waker},
    scale::{Scaled, Scaler, readable},
    start_com,
    surface::Area,
};
use anyhow::{Context as _, Result};
use std::{
    mem::size_of,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, RECT},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::{
                EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
            },
        },
        System::Threading::{
            GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::*,
    },
    core::{BOOL, PWSTR},
};

/// Something to share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub target: Target,
    /// A window's title, or which screen it is.
    pub name: String,
    /// The window's app, or the screen's size.
    pub detail: String,
}

/// All there is to share: screens first, then windows, those used last first.
pub fn list() -> Vec<Source> {
    let mut sources = screens();
    sources.extend(windows());
    sources
}

const fn size(area: &RECT) -> (i32, i32) {
    (area.right - area.left, area.bottom - area.top)
}

fn screens() -> Vec<Source> {
    extern "system" fn add(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        // SAFETY: it's the list below, which nobody else uses meanwhile.
        let list = unsafe { &mut *(list.0 as *mut Vec<HMONITOR>) };
        list.push(monitor);
        true.into()
    }
    let mut monitors = Vec::<HMONITOR>::new();
    let list = LPARAM(&raw mut monitors as isize);
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(add), list) };
    let info = |monitor: &HMONITOR| {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        let to = (&raw mut info).cast::<MONITORINFO>();
        let _ = unsafe { GetMonitorInfoW(*monitor, to) };
        info.monitorInfo
    };
    let mut monitors: Vec<_> = monitors.iter().map(|m| (m, info(m))).collect();
    // From left to right.
    monitors.sort_by_key(|(_, info)| (info.rcMonitor.left, info.rcMonitor.top));
    let several = monitors.len() > 1;
    let screens = monitors.iter().enumerate().map(|(i, (monitor, info))| {
        let (width, height) = size(&info.rcMonitor);
        let main = info.dwFlags & MONITORINFOF_PRIMARY != 0;
        Source {
            target: Target::Screen(monitor.0 as isize),
            name: match several {
                true => format!("Screen {}", i + 1),
                false => "Whole screen".into(),
            },
            detail: match several && main {
                true => format!("{width} × {height}, main"),
                false => format!("{width} × {height}"),
            },
        }
    });
    screens.collect()
}

fn windows() -> Vec<Source> {
    extern "system" fn add(window: HWND, list: LPARAM) -> BOOL {
        // SAFETY: as above.
        let list = unsafe { &mut *(list.0 as *mut Vec<HWND>) };
        list.push(window);
        true.into()
    }
    let mut windows = Vec::<HWND>::new();
    let list = LPARAM(&raw mut windows as isize);
    // From the top down, so the ones used last come first.
    let _ = unsafe { EnumWindows(Some(add), list) };
    windows.into_iter().filter_map(describe).collect()
}

/// A window, if it's one that people would share.
fn describe(window: HWND) -> Option<Source> {
    unsafe {
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        let helper = style & WS_EX_TOOLWINDOW.0 != 0 && style & WS_EX_APPWINDOW.0 == 0;
        // (Minimized ones have no picture.)
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() || helper {
            return None;
        }
        // On another desktop, or kept ready by Windows.
        let mut cloaked = 0u32;
        let to = (&raw mut cloaked).cast();
        let size = size_of::<u32>() as u32;
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, to, size);
        let area = frame(window)?;
        if cloaked != 0 || area.width < 64 || area.height < 64 {
            return None;
        }
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        if process == GetCurrentProcessId() {
            return None;
        }
        let mut title = [0; 256];
        let len = GetWindowTextW(window, &mut title) as usize;
        let name = String::from_utf16_lossy(&title[..len]);
        let name = name.trim();
        let mut class = [0; 64];
        let len = GetClassNameW(window, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..len]);
        // The desktop, and what's behind the start menu.
        if name.is_empty() || ["Progman", "WorkerW"].contains(&&*class) {
            return None;
        }
        Some(Source {
            target: Target::Window(window.0 as isize),
            name: name.into(),
            detail: app(process).unwrap_or_default(),
        })
    }
}

impl Target {
    /// Where it is on the screens, in pixels, if it shows.
    pub(crate) fn area(self) -> Option<Area> {
        match self {
            Self::Window(window) => {
                let window = HWND(window as _);
                let is_small = unsafe { IsIconic(window) }.as_bool();
                frame(window).filter(|_| !is_small)
            }
            Self::Screen(screen) => {
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let found = unsafe { GetMonitorInfoW(HMONITOR(screen as _), &mut info) };
                let (width, height) = size(&info.rcMonitor);
                found.as_bool().then_some(Area {
                    x: info.rcMonitor.left,
                    y: info.rcMonitor.top,
                    width,
                    height,
                })
            }
        }
    }
}

/// Where a window is, without its shadow.
fn frame(window: HWND) -> Option<Area> {
    let mut area = RECT::default();
    let to = (&raw mut area).cast();
    let len = size_of::<RECT>() as u32;
    unsafe { DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, to, len) }.ok()?;
    let (width, height) = size(&area);
    Some(Area {
        x: area.left,
        y: area.top,
        width,
        height,
    })
}

/// What a process' program is called.
fn app(process: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let mut path = [0; 1024];
        let mut len = path.len() as u32;
        let to = PWSTR(path.as_mut_ptr());
        let found = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, to, &mut len);
        let _ = CloseHandle(handle);
        found.ok()?;
        let path = String::from_utf16_lossy(&path[..len as usize]);
        let file = path.rsplit('\\').next()?;
        let name = file.strip_suffix(".exe").unwrap_or(file);
        let mut letters = name.chars();
        let first = letters.next()?.to_uppercase();
        Some(first.chain(letters).collect())
    }
}

/// A small picture: red, green, blue and alpha for each pixel.
#[derive(Clone, Debug)]
pub struct Thumbnail {
    pub pixels: Vec<u8>,
    pub size: (u32, u32),
}

/// How long something gets to have a picture taken of it. Windows that don't change have one
/// at once, too.
const PATIENCE: Duration = Duration::from_millis(500);

/// Takes pictures of what there is to share, of `most` pixels at most. `None` where there's
/// none.
pub fn thumbnails(
    targets: &[Target],
    most: (u32, u32),
    mut each: impl FnMut(Target, Option<Thumbnail>) -> bool,
) {
    for &target in targets {
        let thumbnail = thumbnail(target, most);
        if let Err(e) = &thumbnail {
            tracing::debug!(?target, "no small picture: {e:#}");
        }
        if !each(target, thumbnail.ok()) {
            return;
        }
    }
}

fn thumbnail(target: Target, most: (u32, u32)) -> Result<Thumbnail> {
    start_com()?;
    let gpu = target.gpu()?;
    let waker = Waker::new()?;
    let mut capture = Capture::new(target, &gpu, Duration::from_millis(16), &waker)?;
    let deadline = Instant::now() + PATIENCE;
    let frame = loop {
        if let Some(frame) = capture.take()? {
            break frame;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        (!left.is_zero())
            .then_some(())
            .context("it has no picture")?;
        waker.wait(left);
    };
    let room = Area {
        width: most.0 as i32,
        height: most.1 as i32,
        ..Area::default()
    };
    let fit = room.fit(frame.size);
    let side = |fit: i32, own: u32| (fit.max(1) as u32).min(own);
    let size = (
        side(fit.width, frame.size.0),
        side(fit.height, frame.size.1),
    );
    let copy = Scaled::new(&gpu, frame.size, size)?;
    Scaler::new(&gpu)?.scale(&readable(&gpu, &frame.texture)?, &copy);
    let (bytes, row) = gpu.read(copy.texture())?;
    let rows = bytes.chunks(row).take(size.1 as usize);
    let pixels = rows.flat_map(|row| row[..size.0 as usize * 4].as_chunks::<4>().0);
    Ok(Thumbnail {
        pixels: pixels.flat_map(|&[b, g, r, _]| [r, g, b, 255]).collect(),
        size,
    })
}
