//! Keys, by where they are on a keyboard: what USB calls them, which goes over the network, and
//! what Windows does.

use windows::Win32::UI::Input::KeyboardAndMouse::*;

pub const LEFT_CONTROL: u8 = 0xe0;
pub const LEFT_SHIFT: u8 = 0xe1;
pub const LEFT_ALT: u8 = 0xe2;
pub const LEFT_WIN: u8 = 0xe3;
pub const RIGHT_CONTROL: u8 = 0xe4;
pub const RIGHT_SHIFT: u8 = 0xe5;
pub const RIGHT_ALT: u8 = 0xe6;
pub const RIGHT_WIN: u8 = 0xe7;
pub const TAB: u8 = 0x2b;
pub const ESCAPE: u8 = 0x29;
pub const Z: u8 = 0x1d;
const CAPS_LOCK: u8 = 0x39;
const PRINT_SCREEN: u8 = 0x46;
const SCROLL_LOCK: u8 = 0x47;
const PAUSE: u8 = 0x48;
const NUM_LOCK: u8 = 0x53;

/// Before the scan codes of keys that came later than the first PCs.
const EXTENDED: u16 = 0xe000;

/// USB HID usages (on the keyboard page), and scan codes. Pause and Num Lock aren't among them:
/// they share one.
#[rustfmt::skip]
const KEYS: &[(u8, u16)] = &[
    // A to Z.
    (0x04, 0x1e), (0x05, 0x30), (0x06, 0x2e), (0x07, 0x20), (0x08, 0x12), (0x09, 0x21),
    (0x0a, 0x22), (0x0b, 0x23), (0x0c, 0x17), (0x0d, 0x24), (0x0e, 0x25), (0x0f, 0x26),
    (0x10, 0x32), (0x11, 0x31), (0x12, 0x18), (0x13, 0x19), (0x14, 0x10), (0x15, 0x13),
    (0x16, 0x1f), (0x17, 0x14), (0x18, 0x16), (0x19, 0x2f), (0x1a, 0x11), (0x1b, 0x2d),
    (0x1c, 0x15), (Z, 0x2c),
    // 1 to 9, and 0.
    (0x1e, 0x02), (0x1f, 0x03), (0x20, 0x04), (0x21, 0x05), (0x22, 0x06), (0x23, 0x07),
    (0x24, 0x08), (0x25, 0x09), (0x26, 0x0a), (0x27, 0x0b),
    // Enter, Escape, Backspace, Tab, Space.
    (0x28, 0x1c), (ESCAPE, 0x01), (0x2a, 0x0e), (TAB, 0x0f), (0x2c, 0x39),
    // What's around the letters.
    (0x2d, 0x0c), (0x2e, 0x0d), (0x2f, 0x1a), (0x30, 0x1b), (0x31, 0x2b), (0x33, 0x27),
    (0x34, 0x28), (0x35, 0x29), (0x36, 0x33), (0x37, 0x34), (0x38, 0x35), (CAPS_LOCK, 0x3a),
    // F1 to F12.
    (0x3a, 0x3b), (0x3b, 0x3c), (0x3c, 0x3d), (0x3d, 0x3e), (0x3e, 0x3f), (0x3f, 0x40),
    (0x40, 0x41), (0x41, 0x42), (0x42, 0x43), (0x43, 0x44), (0x44, 0x57), (0x45, 0x58),
    (PRINT_SCREEN, EXTENDED | 0x37), (SCROLL_LOCK, 0x46),
    // Insert, Home, Page Up, Delete, End, Page Down, and the arrows.
    (0x49, EXTENDED | 0x52), (0x4a, EXTENDED | 0x47), (0x4b, EXTENDED | 0x49),
    (0x4c, EXTENDED | 0x53), (0x4d, EXTENDED | 0x4f), (0x4e, EXTENDED | 0x51),
    (0x4f, EXTENDED | 0x4d), (0x50, EXTENDED | 0x4b), (0x51, EXTENDED | 0x50),
    (0x52, EXTENDED | 0x48),
    // The keypad.
    (0x54, EXTENDED | 0x35), (0x55, 0x37), (0x56, 0x4a), (0x57, 0x4e), (0x58, EXTENDED | 0x1c),
    (0x59, 0x4f), (0x5a, 0x50), (0x5b, 0x51), (0x5c, 0x4b), (0x5d, 0x4c), (0x5e, 0x4d),
    (0x5f, 0x47), (0x60, 0x48), (0x61, 0x49), (0x62, 0x52), (0x63, 0x53),
    // The one beside the left Shift that some keyboards have, and Menu.
    (0x64, 0x56), (0x65, EXTENDED | 0x5d), (0x67, 0x59),
    // F13 to F24.
    (0x68, 0x64), (0x69, 0x65), (0x6a, 0x66), (0x6b, 0x67), (0x6c, 0x68), (0x6d, 0x69),
    (0x6e, 0x6a), (0x6f, 0x6b), (0x70, 0x6c), (0x71, 0x6d), (0x72, 0x6e), (0x73, 0x76),
    // Mute, louder and quieter.
    (0x7f, EXTENDED | 0x20), (0x80, EXTENDED | 0x30), (0x81, EXTENDED | 0x2e),
    // Brazilian and Japanese keyboards'.
    (0x85, 0x7e), (0x87, 0x73), (0x88, 0x70), (0x89, 0x7d), (0x8a, 0x79), (0x8b, 0x7b),
    (LEFT_CONTROL, 0x1d), (LEFT_SHIFT, 0x2a), (LEFT_ALT, 0x38), (LEFT_WIN, EXTENDED | 0x5b),
    (RIGHT_CONTROL, EXTENDED | 0x1d), (RIGHT_SHIFT, 0x36), (RIGHT_ALT, EXTENDED | 0x38),
    (RIGHT_WIN, EXTENDED | 0x5c),
    // Play or pause, stop, the song before, and the next one.
    (0xe8, EXTENDED | 0x22), (0xe9, EXTENDED | 0x24), (0xea, EXTENDED | 0x10),
    (0xeb, EXTENDED | 0x19),
];

/// Which key a keyboard hook tells of.
pub fn usage(key: VIRTUAL_KEY, scan: u32, extended: bool) -> Option<u8> {
    match key {
        // (With Ctrl, Pause is Break.)
        VK_PAUSE | VK_CANCEL => return Some(PAUSE),
        VK_NUMLOCK => return Some(NUM_LOCK),
        // (It has another scan code with Alt.)
        VK_SNAPSHOT => return Some(PRINT_SCREEN),
        _ => {}
    }
    let scan = u16::try_from(scan).ok()?;
    let find = |scan| {
        let found = KEYS.iter().find(|(_, known)| *known == scan);
        found.map(|(usage, _)| *usage)
    };
    match extended {
        // (Hooks call the right Shift extended, which keyboards don't.)
        true => find(EXTENDED | scan).or_else(|| find(scan).filter(|key| *key == RIGHT_SHIFT)),
        false => find(scan),
    }
}

/// What tells Windows that a key is pressed or released.
pub fn input(usage: u8, down: bool) -> Option<KEYBDINPUT> {
    let released = match down {
        true => KEYBD_EVENT_FLAGS(0),
        false => KEYEVENTF_KEYUP,
    };
    let by_name = |key, flags| KEYBDINPUT {
        wVk: key,
        wScan: 0x45,
        dwFlags: flags | released,
        ..Default::default()
    };
    match usage {
        PAUSE => return Some(by_name(VK_PAUSE, KEYBD_EVENT_FLAGS(0))),
        NUM_LOCK => return Some(by_name(VK_NUMLOCK, KEYEVENTF_EXTENDEDKEY)),
        _ => {}
    }
    let (_, scan) = KEYS.iter().find(|(known, _)| *known == usage)?;
    let extended = match scan & EXTENDED {
        EXTENDED => KEYEVENTF_EXTENDEDKEY,
        _ => KEYBD_EVENT_FLAGS(0),
    };
    Some(KEYBDINPUT {
        wScan: scan & 0xff,
        dwFlags: KEYEVENTF_SCANCODE | extended | released,
        ..Default::default()
    })
}

/// Whether a key that's held repeats.
pub fn repeats(usage: u8) -> bool {
    let is_switch = matches!(
        usage,
        CAPS_LOCK | SCROLL_LOCK | PAUSE | NUM_LOCK | PRINT_SCREEN
    );
    !is_switch && usage < LEFT_CONTROL
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn keys_are_the_same_at_both_ends() {
        let (mut usages, mut scans) = (HashSet::new(), HashSet::new());
        for (usage, scan) in KEYS {
            assert!(usages.insert(usage) && scans.insert(scan), "{usage:#x}");
        }
        let all = KEYS.iter().map(|(usage, _)| *usage);
        for key in all.chain([PAUSE, NUM_LOCK]) {
            let made = input(key, true).unwrap();
            let extended = made.dwFlags.contains(KEYEVENTF_EXTENDEDKEY);
            assert_eq!(usage(made.wVk, made.wScan.into(), extended), Some(key));
            let released = input(key, false).unwrap().dwFlags;
            assert_eq!(released, made.dwFlags | KEYEVENTF_KEYUP);
        }
        assert!(input(0xff, true).is_none());
    }

    #[test]
    fn windows_means_the_same_keys() {
        let key = |usage| {
            let KEYBDINPUT { wScan, dwFlags, .. } = input(usage, true).unwrap();
            let extended = dwFlags.contains(KEYEVENTF_EXTENDEDKEY);
            let scan = u32::from(wScan) | if extended { 0xe000 } else { 0 };
            VIRTUAL_KEY(unsafe { MapVirtualKeyW(scan, MAPVK_VSC_TO_VK_EX) } as u16)
        };
        // (Those that are the same on every layout.)
        for (usage, expected) in [
            (0x28, VK_RETURN),
            (ESCAPE, VK_ESCAPE),
            (TAB, VK_TAB),
            (0x2c, VK_SPACE),
            (0x3a, VK_F1),
            (0x45, VK_F12),
            (0x4c, VK_DELETE),
            (0x52, VK_UP),
            (0x54, VK_DIVIDE),
            (0x65, VK_APPS),
            (LEFT_CONTROL, VK_LCONTROL),
            (LEFT_SHIFT, VK_LSHIFT),
            (LEFT_ALT, VK_LMENU),
            (LEFT_WIN, VK_LWIN),
            (RIGHT_CONTROL, VK_RCONTROL),
            (RIGHT_SHIFT, VK_RSHIFT),
            (RIGHT_ALT, VK_RMENU),
            (RIGHT_WIN, VK_RWIN),
            (0x7f, VK_VOLUME_MUTE),
            (0xe8, VK_MEDIA_PLAY_PAUSE),
        ] {
            assert_eq!(key(usage), expected, "{usage:#x}");
        }
        // As hooks tell of it.
        assert_eq!(usage(VK_RSHIFT, 0x36, true), Some(RIGHT_SHIFT));
        assert_eq!(usage(VK_SNAPSHOT, 0x54, false), Some(PRINT_SCREEN));
    }
}
