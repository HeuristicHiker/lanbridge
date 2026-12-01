//! Physical key codes.
//!
//! Keys travel between machines as USB HID usage codes (keyboard page): a
//! name for the key's position, not for what it types. Each operating system
//! has its own numbering for the same keys: Windows uses PC "set 1" scan
//! codes, with an "extended" flag for the keys added after the original PC
//! keyboard; macOS uses virtual key codes that, despite the name, also name
//! positions. This table lines the three up.
//!
//! Because positions are sent, the receiving machine's own keyboard layout
//! decides what is typed. Modifiers map by meaning: Windows' Win key and
//! macOS' Command are the same usage, as are Alt and Option.

/// Marks a Windows scan code as extended (prefixed with 0xE0 on the wire of
/// the original keyboard).
const EXT: u16 = 0xE000;

/// (HID usage, Windows scan code, macOS virtual key code)
const TABLE: &[(u16, u16, u16)] = &[
    (0x04, 0x1E, 0x00), // A
    (0x05, 0x30, 0x0B), // B
    (0x06, 0x2E, 0x08), // C
    (0x07, 0x20, 0x02), // D
    (0x08, 0x12, 0x0E), // E
    (0x09, 0x21, 0x03), // F
    (0x0A, 0x22, 0x05), // G
    (0x0B, 0x23, 0x04), // H
    (0x0C, 0x17, 0x22), // I
    (0x0D, 0x24, 0x26), // J
    (0x0E, 0x25, 0x28), // K
    (0x0F, 0x26, 0x25), // L
    (0x10, 0x32, 0x2E), // M
    (0x11, 0x31, 0x2D), // N
    (0x12, 0x18, 0x1F), // O
    (0x13, 0x19, 0x23), // P
    (0x14, 0x10, 0x0C), // Q
    (0x15, 0x13, 0x0F), // R
    (0x16, 0x1F, 0x01), // S
    (0x17, 0x14, 0x11), // T
    (0x18, 0x16, 0x20), // U
    (0x19, 0x2F, 0x09), // V
    (0x1A, 0x11, 0x0D), // W
    (0x1B, 0x2D, 0x07), // X
    (0x1C, 0x15, 0x10), // Y
    (0x1D, 0x2C, 0x06), // Z
    (0x1E, 0x02, 0x12), // 1
    (0x1F, 0x03, 0x13), // 2
    (0x20, 0x04, 0x14), // 3
    (0x21, 0x05, 0x15), // 4
    (0x22, 0x06, 0x17), // 5
    (0x23, 0x07, 0x16), // 6
    (0x24, 0x08, 0x1A), // 7
    (0x25, 0x09, 0x1C), // 8
    (0x26, 0x0A, 0x19), // 9
    (0x27, 0x0B, 0x1D), // 0
    (0x28, 0x1C, 0x24), // Enter
    (0x29, 0x01, 0x35), // Escape
    (0x2A, 0x0E, 0x33), // Backspace
    (0x2B, 0x0F, 0x30), // Tab
    (0x2C, 0x39, 0x31), // Space
    (0x2D, 0x0C, 0x1B), // -
    (0x2E, 0x0D, 0x18), // =
    (0x2F, 0x1A, 0x21), // [
    (0x30, 0x1B, 0x1E), // ]
    (0x31, 0x2B, 0x2A), // backslash
    (0x33, 0x27, 0x29), // ;
    (0x34, 0x28, 0x27), // '
    (0x35, 0x29, 0x32), // `
    (0x36, 0x33, 0x2B), // ,
    (0x37, 0x34, 0x2F), // .
    (0x38, 0x35, 0x2C), // /
    (0x39, 0x3A, 0x39), // Caps Lock
    (0x3A, 0x3B, 0x7A), // F1
    (0x3B, 0x3C, 0x78), // F2
    (0x3C, 0x3D, 0x63), // F3
    (0x3D, 0x3E, 0x76), // F4
    (0x3E, 0x3F, 0x60), // F5
    (0x3F, 0x40, 0x61), // F6
    (0x40, 0x41, 0x62), // F7
    (0x41, 0x42, 0x64), // F8
    (0x42, 0x43, 0x65), // F9
    (0x43, 0x44, 0x6D), // F10
    (0x44, 0x57, 0x67), // F11
    (0x45, 0x58, 0x6F), // F12
    (0x46, EXT | 0x37, 0x69), // Print Screen (F13 on a Mac)
    (0x47, 0x46, 0x6B), // Scroll Lock (F14)
    (0x48, 0x45, 0x71), // Pause (F15)
    (0x49, EXT | 0x52, 0x72), // Insert (Help)
    (0x4A, EXT | 0x47, 0x73), // Home
    (0x4B, EXT | 0x49, 0x74), // Page Up
    (0x4C, EXT | 0x53, 0x75), // Delete
    (0x4D, EXT | 0x4F, 0x77), // End
    (0x4E, EXT | 0x51, 0x79), // Page Down
    (0x4F, EXT | 0x4D, 0x7C), // Right
    (0x50, EXT | 0x4B, 0x7B), // Left
    (0x51, EXT | 0x50, 0x7D), // Down
    (0x52, EXT | 0x48, 0x7E), // Up
    (0x53, EXT | 0x45, 0x47), // Num Lock (Clear)
    (0x54, EXT | 0x35, 0x4B), // Keypad /
    (0x55, 0x37, 0x43), // Keypad *
    (0x56, 0x4A, 0x4E), // Keypad -
    (0x57, 0x4E, 0x45), // Keypad +
    (0x58, EXT | 0x1C, 0x4C), // Keypad Enter
    (0x59, 0x4F, 0x53), // Keypad 1
    (0x5A, 0x50, 0x54), // Keypad 2
    (0x5B, 0x51, 0x55), // Keypad 3
    (0x5C, 0x4B, 0x56), // Keypad 4
    (0x5D, 0x4C, 0x57), // Keypad 5
    (0x5E, 0x4D, 0x58), // Keypad 6
    (0x5F, 0x47, 0x59), // Keypad 7
    (0x60, 0x48, 0x5B), // Keypad 8
    (0x61, 0x49, 0x5C), // Keypad 9
    (0x62, 0x52, 0x52), // Keypad 0
    (0x63, 0x53, 0x41), // Keypad .
    (0x64, 0x56, 0x0A), // The extra key beside left Shift on ISO keyboards
    (0x65, EXT | 0x5D, 0x6E), // Menu
    (0x67, 0x59, 0x51), // Keypad =
    (0xE0, 0x1D, 0x3B), // Left Control
    (0xE1, 0x2A, 0x38), // Left Shift
    (0xE2, 0x38, 0x3A), // Left Alt / Option
    (0xE3, EXT | 0x5B, 0x37), // Left Win / Command
    (0xE4, EXT | 0x1D, 0x3E), // Right Control
    (0xE5, 0x36, 0x3C), // Right Shift
    (0xE6, EXT | 0x38, 0x3D), // Right Alt / Option
    (0xE7, EXT | 0x5C, 0x36), // Right Win / Command
];

pub const PAUSE: u16 = 0x48;
pub const NUM_LOCK: u16 = 0x53;
pub const CAPS_LOCK: u16 = 0x39;

/// The key a Windows keyboard hook reported.
pub fn from_windows(scan: u32, extended: bool) -> Option<u16> {
    let scan = (scan & 0xFF) as u16;
    // Right Shift is sometimes reported as extended; it has no extended twin.
    let extended = extended && scan != 0x36;
    let code = if extended { EXT | scan } else { scan };
    TABLE.iter().find(|row| row.1 == code).map(|row| row.0)
}

/// The scan code to inject on Windows, and whether it is extended.
pub fn to_windows(usage: u16) -> Option<(u16, bool)> {
    TABLE.iter().find(|row| row.0 == usage).map(|row| (row.1 & 0xFF, row.1 & EXT != 0))
}

/// The key a macOS event reported.
pub fn from_mac(keycode: u16) -> Option<u16> {
    TABLE.iter().find(|row| row.2 == keycode).map(|row| row.0)
}

/// The virtual key code to inject on macOS.
pub fn to_mac(usage: u16) -> Option<u16> {
    TABLE.iter().find(|row| row.0 == usage).map(|row| row.2)
}

/// True for the eight modifier keys.
pub fn is_modifier(usage: u16) -> bool {
    (0xE0..=0xE7).contains(&usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn no_code_appears_twice_in_any_column() {
        let mut usages = HashSet::new();
        let mut windows = HashSet::new();
        let mut mac = HashSet::new();
        for (usage, win, mac_code) in TABLE {
            assert!(usages.insert(usage), "usage {usage:#x} twice");
            assert!(windows.insert(win), "windows code {win:#x} twice");
            assert!(mac.insert(mac_code), "mac code {mac_code:#x} twice");
        }
    }

    #[test]
    fn every_key_survives_a_round_trip_through_each_system() {
        for (usage, _, _) in TABLE {
            let (scan, ext) = to_windows(*usage).unwrap();
            assert_eq!(from_windows(scan as u32, ext), Some(*usage), "windows {usage:#x}");
            assert_eq!(from_mac(to_mac(*usage).unwrap()), Some(*usage), "mac {usage:#x}");
        }
    }

    #[test]
    fn spot_checks_against_known_codes() {
        // A, Space, Enter, Escape, left arrow, left Command/Win.
        assert_eq!(to_windows(0x04), Some((0x1E, false)));
        assert_eq!(to_mac(0x04), Some(0x00));
        assert_eq!(to_windows(0x2C), Some((0x39, false)));
        assert_eq!(to_mac(0x2C), Some(0x31));
        assert_eq!(to_windows(0x28), Some((0x1C, false)));
        assert_eq!(to_mac(0x28), Some(0x24));
        assert_eq!(to_mac(0x29), Some(0x35));
        assert_eq!(to_windows(0x50), Some((0x4B, true)));
        assert_eq!(to_mac(0x50), Some(0x7B));
        assert_eq!(to_windows(0xE3), Some((0x5B, true)));
        assert_eq!(to_mac(0xE3), Some(0x37));
    }

    #[test]
    fn the_keypad_and_navigation_keys_that_share_scan_codes_are_told_apart() {
        // Same scan code, different key: the extended flag decides.
        assert_eq!(from_windows(0x47, false), Some(0x5F)); // keypad 7
        assert_eq!(from_windows(0x47, true), Some(0x4A)); // Home
        assert_eq!(from_windows(0x1C, false), Some(0x28)); // Enter
        assert_eq!(from_windows(0x1C, true), Some(0x58)); // keypad Enter
        assert_eq!(from_windows(0x45, false), Some(PAUSE));
        assert_eq!(from_windows(0x45, true), Some(NUM_LOCK));
    }

    #[test]
    fn right_shift_is_recognised_with_or_without_the_extended_flag() {
        assert_eq!(from_windows(0x36, false), Some(0xE5));
        assert_eq!(from_windows(0x36, true), Some(0xE5));
    }

    #[test]
    fn unknown_codes_are_not_guessed() {
        assert_eq!(from_windows(0x7F, false), None);
        assert_eq!(from_mac(0xFF), None);
        assert_eq!(to_windows(0x03), None);
        assert_eq!(to_mac(0xFFFF), None);
    }
}
