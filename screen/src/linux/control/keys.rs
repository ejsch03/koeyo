//! Keys, by where they are on a keyboard: what USB calls them, which goes over the network, and
//! what Linux does.

pub const LEFT_CONTROL: u8 = 0xe0;
pub const LEFT_SHIFT: u8 = 0xe1;
pub const LEFT_ALT: u8 = 0xe2;
pub const RIGHT_CONTROL: u8 = 0xe4;
pub const RIGHT_SHIFT: u8 = 0xe5;
pub const RIGHT_ALT: u8 = 0xe6;
pub const Z: u8 = 0x1d;

/// USB HID usages (on the keyboard page), and the codes of `linux/input-event-codes.h`: those that
/// Windows' side has, too.
#[rustfmt::skip]
const KEYS: &[(u8, u16)] = &[
    // A to Z.
    (0x04, 30), (0x05, 48), (0x06, 46), (0x07, 32), (0x08, 18), (0x09, 33), (0x0a, 34),
    (0x0b, 35), (0x0c, 23), (0x0d, 36), (0x0e, 37), (0x0f, 38), (0x10, 50), (0x11, 49),
    (0x12, 24), (0x13, 25), (0x14, 16), (0x15, 19), (0x16, 31), (0x17, 20), (0x18, 22),
    (0x19, 47), (0x1a, 17), (0x1b, 45), (0x1c, 21), (Z, 44),
    // 1 to 9, and 0.
    (0x1e, 2), (0x1f, 3), (0x20, 4), (0x21, 5), (0x22, 6), (0x23, 7), (0x24, 8), (0x25, 9),
    (0x26, 10), (0x27, 11),
    // Enter, Escape, Backspace, Tab, Space.
    (0x28, 28), (0x29, 1), (0x2a, 14), (0x2b, 15), (0x2c, 57),
    // What's around the letters, and Caps Lock.
    (0x2d, 12), (0x2e, 13), (0x2f, 26), (0x30, 27), (0x31, 43), (0x33, 39), (0x34, 40),
    (0x35, 41), (0x36, 51), (0x37, 52), (0x38, 53), (0x39, 58),
    // F1 to F12.
    (0x3a, 59), (0x3b, 60), (0x3c, 61), (0x3d, 62), (0x3e, 63), (0x3f, 64), (0x40, 65),
    (0x41, 66), (0x42, 67), (0x43, 68), (0x44, 87), (0x45, 88),
    // Print Screen, Scroll Lock, Pause.
    (0x46, 99), (0x47, 70), (0x48, 119),
    // Insert, Home, Page Up, Delete, End, Page Down, and the arrows.
    (0x49, 110), (0x4a, 102), (0x4b, 104), (0x4c, 111), (0x4d, 107), (0x4e, 109), (0x4f, 106),
    (0x50, 105), (0x51, 108), (0x52, 103),
    // The keypad, with Num Lock.
    (0x53, 69), (0x54, 98), (0x55, 55), (0x56, 74), (0x57, 78), (0x58, 96), (0x59, 79),
    (0x5a, 80), (0x5b, 81), (0x5c, 75), (0x5d, 76), (0x5e, 77), (0x5f, 71), (0x60, 72),
    (0x61, 73), (0x62, 82), (0x63, 83),
    // The one beside the left Shift that some keyboards have, and Menu.
    (0x64, 86), (0x65, 127), (0x67, 117),
    // F13 to F24.
    (0x68, 183), (0x69, 184), (0x6a, 185), (0x6b, 186), (0x6c, 187), (0x6d, 188), (0x6e, 189),
    (0x6f, 190), (0x70, 191), (0x71, 192), (0x72, 193), (0x73, 194),
    // Mute, louder and quieter.
    (0x7f, 113), (0x80, 115), (0x81, 114),
    // Brazilian and Japanese keyboards'.
    (0x85, 121), (0x87, 89), (0x88, 93), (0x89, 124), (0x8a, 92), (0x8b, 94),
    (LEFT_CONTROL, 29), (LEFT_SHIFT, 42), (LEFT_ALT, 56), (0xe3, 125),
    (RIGHT_CONTROL, 97), (RIGHT_SHIFT, 54), (RIGHT_ALT, 100), (0xe7, 126),
    // Play or pause, stop, the song before, and the next one.
    (0xe8, 164), (0xe9, 166), (0xea, 165), (0xeb, 163),
];

/// Which key Linux tells of.
pub fn usage(code: u32) -> Option<u8> {
    let found = KEYS.iter().find(|(_, known)| u32::from(*known) == code);
    found.map(|(usage, _)| *usage)
}

/// What Linux calls a key.
pub fn code(usage: u8) -> Option<u32> {
    let found = KEYS.iter().find(|(known, _)| *known == usage);
    found.map(|(_, code)| (*code).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn keys_are_the_same_at_both_ends() {
        let (mut usages, mut codes) = (HashSet::new(), HashSet::new());
        for (key, linux) in KEYS {
            assert!(usages.insert(key) && codes.insert(linux), "{key:#x}");
            assert_eq!(code(*key).and_then(usage), Some(*key));
        }
        assert_eq!((code(0xff), usage(240)), (None, None));
    }
}
