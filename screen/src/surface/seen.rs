//! Whether the picture can be seen, as far as Windows tells.

use crate::sources::{frame, is_cloaked};
use windows::Win32::{Foundation::*, Graphics::Gdi::GetWindowRgnBox, UI::WindowsAndMessaging::*};

/// Whether a window can be seen: not if the app's window that it's in is minimized, hidden or on
/// another desktop, nor if all of it is behind the window that's used now.
///
/// Others that cover it don't count. Some are there all the time to draw on top of everything, and
/// are see-through in ways that nobody else can tell.
pub fn is_seen(window: HWND) -> bool {
    let app = unsafe { GetAncestor(window, GA_ROOT) };
    let is_shown = unsafe { IsWindowVisible(window).as_bool() && !IsIconic(app).as_bool() };
    is_shown && !is_cloaked(app) && !is_behind(window, unsafe { GetForegroundWindow() })
}

/// Whether all of a window is behind another app's.
pub fn is_behind(window: HWND, other: HWND) -> bool {
    let mut area = RECT::default();
    unsafe {
        let is_shown = IsWindowVisible(other).as_bool() && !IsIconic(other).as_bool();
        let style = WINDOW_EX_STYLE(GetWindowLongPtrW(other, GWL_EXSTYLE) as u32);
        let is_layered = style.0 & (WS_EX_LAYERED | WS_EX_TRANSPARENT).0 != 0;
        let is_cut_out = GetWindowRgnBox(other, &mut area).0 != 0;
        if !is_shown || is_layered || is_cut_out || is_cloaked(other) {
            return false;
        }
        if GetWindowRect(window, &mut area).is_err() {
            return false;
        }
    }
    let covers = frame(other).is_some_and(|other| {
        other.x <= area.left
            && other.y <= area.top
            && other.x + other.width >= area.right
            && other.y + other.height >= area.bottom
    });
    covers && is_below(unsafe { GetAncestor(window, GA_ROOT) }, other)
}

/// Whether one of the windows that are above `window` is `other`. (The desktop is a window too,
/// and is below all.)
fn is_below(window: HWND, other: HWND) -> bool {
    // There aren't more, unless they change places meanwhile.
    const MOST: usize = 10_000;
    let above = |window: &HWND| unsafe { GetWindow(*window, GW_HWNDPREV) }.ok();
    let mut all = std::iter::successors(above(&window), above).take(MOST);
    all.any(|window| window == other)
}
