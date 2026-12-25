//! Windows hardware scan code (set 1, from `WM_KEYDOWN` lParam bits 16-23 + extended bit 24)
//! → W3C `KeyboardEvent.code`. Layout-independent, like the DOM: `KeyQ` is the key left of `KeyW`
//! on any keyboard layout. Table follows Chromium's `dom_code_data.inc` Windows column.

/// Extracts `(scan_code, extended)` from a `WM_KEYDOWN`/`WM_KEYUP`/`WM_SYSKEY*` lParam.
pub fn scan_from_lparam(lparam: isize) -> (u16, bool) {
    let l = lparam as u32;
    (((l >> 16) & 0xFF) as u16, (l >> 24) & 1 == 1)
}

/// Bit 30 of the lParam: the key was already down (auto-repeat).
pub fn is_repeat_lparam(lparam: isize) -> bool {
    (lparam as u32 >> 30) & 1 == 1
}

pub fn scan_to_code(scan: u16, extended: bool) -> Option<&'static str> {
    let code = if extended {
        match scan {
            0x1C => "NumpadEnter",
            0x1D => "ControlRight",
            0x35 => "NumpadDivide",
            0x37 => "PrintScreen",
            0x38 => "AltRight",
            0x45 => "NumLock",
            0x46 => "Pause", // Ctrl+Pause (Break) reports E0 46
            0x47 => "Home",
            0x48 => "ArrowUp",
            0x49 => "PageUp",
            0x4B => "ArrowLeft",
            0x4D => "ArrowRight",
            0x4F => "End",
            0x50 => "ArrowDown",
            0x51 => "PageDown",
            0x52 => "Insert",
            0x53 => "Delete",
            0x5B => "MetaLeft",
            0x5C => "MetaRight",
            0x5D => "ContextMenu",
            0x5E => "Power",
            0x10 => "MediaTrackPrevious",
            0x19 => "MediaTrackNext",
            0x20 => "AudioVolumeMute",
            0x22 => "MediaPlayPause",
            0x24 => "MediaStop",
            0x2E => "AudioVolumeDown",
            0x30 => "AudioVolumeUp",
            _ => return None,
        }
    } else {
        match scan {
            0x01 => "Escape",
            0x02 => "Digit1",
            0x03 => "Digit2",
            0x04 => "Digit3",
            0x05 => "Digit4",
            0x06 => "Digit5",
            0x07 => "Digit6",
            0x08 => "Digit7",
            0x09 => "Digit8",
            0x0A => "Digit9",
            0x0B => "Digit0",
            0x0C => "Minus",
            0x0D => "Equal",
            0x0E => "Backspace",
            0x0F => "Tab",
            0x10 => "KeyQ",
            0x11 => "KeyW",
            0x12 => "KeyE",
            0x13 => "KeyR",
            0x14 => "KeyT",
            0x15 => "KeyY",
            0x16 => "KeyU",
            0x17 => "KeyI",
            0x18 => "KeyO",
            0x19 => "KeyP",
            0x1A => "BracketLeft",
            0x1B => "BracketRight",
            0x1C => "Enter",
            0x1D => "ControlLeft",
            0x1E => "KeyA",
            0x1F => "KeyS",
            0x20 => "KeyD",
            0x21 => "KeyF",
            0x22 => "KeyG",
            0x23 => "KeyH",
            0x24 => "KeyJ",
            0x25 => "KeyK",
            0x26 => "KeyL",
            0x27 => "Semicolon",
            0x28 => "Quote",
            0x29 => "Backquote",
            0x2A => "ShiftLeft",
            0x2B => "Backslash",
            0x2C => "KeyZ",
            0x2D => "KeyX",
            0x2E => "KeyC",
            0x2F => "KeyV",
            0x30 => "KeyB",
            0x31 => "KeyN",
            0x32 => "KeyM",
            0x33 => "Comma",
            0x34 => "Period",
            0x35 => "Slash",
            0x36 => "ShiftRight",
            0x37 => "NumpadMultiply",
            0x38 => "AltLeft",
            0x39 => "Space",
            0x3A => "CapsLock",
            0x3B => "F1",
            0x3C => "F2",
            0x3D => "F3",
            0x3E => "F4",
            0x3F => "F5",
            0x40 => "F6",
            0x41 => "F7",
            0x42 => "F8",
            0x43 => "F9",
            0x44 => "F10",
            0x45 => "Pause",
            0x46 => "ScrollLock",
            0x47 => "Numpad7",
            0x48 => "Numpad8",
            0x49 => "Numpad9",
            0x4A => "NumpadSubtract",
            0x4B => "Numpad4",
            0x4C => "Numpad5",
            0x4D => "Numpad6",
            0x4E => "NumpadAdd",
            0x4F => "Numpad1",
            0x50 => "Numpad2",
            0x51 => "Numpad3",
            0x52 => "Numpad0",
            0x53 => "NumpadDecimal",
            0x54 => "PrintScreen", // Alt+PrintScreen (SysRq)
            0x56 => "IntlBackslash",
            0x57 => "F11",
            0x58 => "F12",
            0x59 => "NumpadEqual",
            0x64 => "F13",
            0x65 => "F14",
            0x66 => "F15",
            0x67 => "F16",
            0x68 => "F17",
            0x69 => "F18",
            0x6A => "F19",
            0x6B => "F20",
            0x6C => "F21",
            0x6D => "F22",
            0x6E => "F23",
            0x70 => "KanaMode",
            0x73 => "IntlRo",
            0x76 => "F24",
            0x79 => "Convert",
            0x7B => "NonConvert",
            0x7D => "IntlYen",
            0x7E => "NumpadComma",
            _ => return None,
        }
    };
    Some(code)
}

/// Inverse of [`scan_to_code`] for Open PC input: the `(scan code, extended)` to press for a W3C `code`.
/// Two codes have two scan codes; the canonical one wins (PrintScreen = E0 37, Pause = 45).
pub fn code_to_scan(code: &str) -> Option<(u16, bool)> {
    if code == "PrintScreen" {
        return Some((0x37, true));
    }
    [false, true].into_iter().flat_map(|ext| (0u16..=0x7F).map(move |scan| (scan, ext))).find(|&(scan, ext)| scan_to_code(scan, ext) == Some(code))
}

/// Swap Ctrl ↔ Cmd: the PC's Ctrl keys become Mac Cmd (Meta) and the Win keys become Ctrl.
pub fn swap_ctrl_cmd(code: &str) -> &str {
    match code {
        "ControlLeft" => "MetaLeft",
        "ControlRight" => "MetaRight",
        "MetaLeft" => "ControlLeft",
        "MetaRight" => "ControlRight",
        other => other,
    }
}

/// The code to send to the Mac for a local key, with the optional Ctrl ↔ Cmd swap applied.
pub fn map_key(scan: u16, extended: bool, swap: bool) -> Option<&'static str> {
    let code = scan_to_code(scan, extended)?;
    Some(if swap { swap_ctrl_cmd(code) } else { code })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_keys() {
        assert_eq!(scan_to_code(0x1E, false), Some("KeyA"));
        assert_eq!(scan_to_code(0x2C, false), Some("KeyZ"));
        assert_eq!(scan_to_code(0x02, false), Some("Digit1"));
        assert_eq!(scan_to_code(0x0B, false), Some("Digit0"));
        assert_eq!(scan_to_code(0x1C, false), Some("Enter"));
        assert_eq!(scan_to_code(0x1C, true), Some("NumpadEnter"));
        assert_eq!(scan_to_code(0x0E, false), Some("Backspace"));
        assert_eq!(scan_to_code(0x39, false), Some("Space"));
        assert_eq!(scan_to_code(0x01, false), Some("Escape"));
        assert_eq!(scan_to_code(0x0F, false), Some("Tab"));
    }

    #[test]
    fn extended_keys_differ_from_numpad() {
        assert_eq!(scan_to_code(0x48, true), Some("ArrowUp"));
        assert_eq!(scan_to_code(0x48, false), Some("Numpad8"));
        assert_eq!(scan_to_code(0x4B, true), Some("ArrowLeft"));
        assert_eq!(scan_to_code(0x4D, true), Some("ArrowRight"));
        assert_eq!(scan_to_code(0x50, true), Some("ArrowDown"));
        assert_eq!(scan_to_code(0x53, true), Some("Delete"));
        assert_eq!(scan_to_code(0x53, false), Some("NumpadDecimal"));
        assert_eq!(scan_to_code(0x47, true), Some("Home"));
        assert_eq!(scan_to_code(0x4F, true), Some("End"));
    }

    #[test]
    fn modifiers() {
        assert_eq!(scan_to_code(0x1D, false), Some("ControlLeft"));
        assert_eq!(scan_to_code(0x1D, true), Some("ControlRight"));
        assert_eq!(scan_to_code(0x2A, false), Some("ShiftLeft"));
        assert_eq!(scan_to_code(0x36, false), Some("ShiftRight"));
        assert_eq!(scan_to_code(0x38, false), Some("AltLeft"));
        assert_eq!(scan_to_code(0x38, true), Some("AltRight"));
        assert_eq!(scan_to_code(0x5B, true), Some("MetaLeft"));
        assert_eq!(scan_to_code(0x5C, true), Some("MetaRight"));
    }

    #[test]
    fn function_keys() {
        let f: Vec<_> = (0x3B..=0x44).map(|s| scan_to_code(s, false).unwrap()).collect();
        assert_eq!(f, ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10"]);
        assert_eq!(scan_to_code(0x57, false), Some("F11"));
        assert_eq!(scan_to_code(0x58, false), Some("F12"));
        assert_eq!(scan_to_code(0x00, false), None);
        assert_eq!(scan_to_code(0x7F, true), None);
    }

    #[test]
    fn swap() {
        assert_eq!(map_key(0x1D, false, true), Some("MetaLeft"));
        assert_eq!(map_key(0x1D, true, true), Some("MetaRight"));
        assert_eq!(map_key(0x5B, true, true), Some("ControlLeft"));
        assert_eq!(map_key(0x5C, true, true), Some("ControlRight"));
        assert_eq!(map_key(0x1D, false, false), Some("ControlLeft"));
        assert_eq!(map_key(0x2E, false, true), Some("KeyC"));
    }

    #[test]
    fn code_to_scan_inverts_the_table() {
        let mut n = 0;
        for ext in [false, true] {
            for scan in 0u16..=0xFF {
                let Some(code) = scan_to_code(scan, ext) else { continue };
                n += 1;
                let back = code_to_scan(code).unwrap();
                assert_eq!(scan_to_code(back.0, back.1), Some(code), "{code}");
                let duplicate = matches!((code, scan, ext), ("PrintScreen", 0x54, false) | ("Pause", 0x46, true));
                assert!(back == (scan, ext) || duplicate, "{code}: {back:?} != {:?}", (scan, ext));
            }
        }
        assert!(n > 120);
        assert_eq!(code_to_scan("KeyA"), Some((0x1E, false)));
        assert_eq!(code_to_scan("ArrowUp"), Some((0x48, true)));
        assert_eq!(code_to_scan("Numpad8"), Some((0x48, false)));
        assert_eq!(code_to_scan("MetaLeft"), Some((0x5B, true)));
        assert_eq!(code_to_scan("ControlRight"), Some((0x1D, true)));
        assert_eq!(code_to_scan("PrintScreen"), Some((0x37, true)));
        assert_eq!(code_to_scan("Pause"), Some((0x45, false)));
        assert_eq!(code_to_scan("NoSuchKey"), None);
        assert_eq!(code_to_scan(""), None);
    }

    #[test]
    fn lparam_bits() {
        // 'A' key down: repeat count 1, scan 0x1E, not extended, first press.
        let l: isize = 0x001E_0001;
        assert_eq!(scan_from_lparam(l), (0x1E, false));
        assert!(!is_repeat_lparam(l));
        // Right Ctrl, extended, auto-repeat.
        let l = (0x4000_0000u32 | 0x0100_0000 | (0x1D << 16) | 1) as i32 as isize;
        assert_eq!(scan_from_lparam(l), (0x1D, true));
        assert!(is_repeat_lparam(l));
        // WM_KEYUP lParam has bits 30-31 set: sign-extended negative isize on 64-bit.
        let up = 0xC01E_0001u32 as i32 as isize;
        assert_eq!(scan_from_lparam(up), (0x1E, false));
    }
}
