//! `KeyboardEvent.code` (physical key, layout-independent) -> Win32 virtual-key code.
//! Ported 1:1 from `src/services/remote-desktop/remote-desktop-vk-map.ts` - keep the two in
//! sync by hand; there is no shared source of truth between the TS and Rust sides yet.
//! Only `code` is accepted from the client, never `key`, since `key` depends on the browser's
//! active layout and would map wrong the moment host and client disagree on layout.

/// All modifier VK codes - used to force-release stuck modifiers on teardown (a lost keyup
/// otherwise leaves e.g. Shift logically held on the host after the pipe drops).
pub const MODIFIER_VK_CODES: [u16; 8] = [0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0x5b, 0x5c];

/// Resolve a `KeyboardEvent.code` to its VK; `None` for anything unmapped (IME composition,
/// unusual layouts) rather than guessing and injecting the wrong key.
pub fn code_to_vk(code: &str) -> Option<u16> {
    let vk = match code {
        "Backspace" => 0x08,
        "Tab" => 0x09,
        "Enter" => 0x0d,
        "ShiftLeft" => 0xa0,
        "ShiftRight" => 0xa1,
        "ControlLeft" => 0xa2,
        "ControlRight" => 0xa3,
        "AltLeft" => 0xa4,
        "AltRight" => 0xa5,
        "Pause" => 0x13,
        "CapsLock" => 0x14,
        "Escape" => 0x1b,
        "Space" => 0x20,
        "PageUp" => 0x21,
        "PageDown" => 0x22,
        "End" => 0x23,
        "Home" => 0x24,
        "ArrowLeft" => 0x25,
        "ArrowUp" => 0x26,
        "ArrowRight" => 0x27,
        "ArrowDown" => 0x28,
        "Insert" => 0x2d,
        "Delete" => 0x2e,
        "Digit0" => 0x30,
        "Digit1" => 0x31,
        "Digit2" => 0x32,
        "Digit3" => 0x33,
        "Digit4" => 0x34,
        "Digit5" => 0x35,
        "Digit6" => 0x36,
        "Digit7" => 0x37,
        "Digit8" => 0x38,
        "Digit9" => 0x39,
        "KeyA" => 0x41,
        "KeyB" => 0x42,
        "KeyC" => 0x43,
        "KeyD" => 0x44,
        "KeyE" => 0x45,
        "KeyF" => 0x46,
        "KeyG" => 0x47,
        "KeyH" => 0x48,
        "KeyI" => 0x49,
        "KeyJ" => 0x4a,
        "KeyK" => 0x4b,
        "KeyL" => 0x4c,
        "KeyM" => 0x4d,
        "KeyN" => 0x4e,
        "KeyO" => 0x4f,
        "KeyP" => 0x50,
        "KeyQ" => 0x51,
        "KeyR" => 0x52,
        "KeyS" => 0x53,
        "KeyT" => 0x54,
        "KeyU" => 0x55,
        "KeyV" => 0x56,
        "KeyW" => 0x57,
        "KeyX" => 0x58,
        "KeyY" => 0x59,
        "KeyZ" => 0x5a,
        "MetaLeft" => 0x5b,
        "MetaRight" => 0x5c,
        "ContextMenu" => 0x5d,
        "Numpad0" => 0x60,
        "Numpad1" => 0x61,
        "Numpad2" => 0x62,
        "Numpad3" => 0x63,
        "Numpad4" => 0x64,
        "Numpad5" => 0x65,
        "Numpad6" => 0x66,
        "Numpad7" => 0x67,
        "Numpad8" => 0x68,
        "Numpad9" => 0x69,
        "NumpadMultiply" => 0x6a,
        "NumpadAdd" => 0x6b,
        "NumpadSubtract" => 0x6d,
        "NumpadDecimal" => 0x6e,
        "NumpadDivide" => 0x6f,
        "F1" => 0x70,
        "F2" => 0x71,
        "F3" => 0x72,
        "F4" => 0x73,
        "F5" => 0x74,
        "F6" => 0x75,
        "F7" => 0x76,
        "F8" => 0x77,
        "F9" => 0x78,
        "F10" => 0x79,
        "F11" => 0x7a,
        "F12" => 0x7b,
        "NumLock" => 0x90,
        "ScrollLock" => 0x91,
        "Semicolon" => 0xba,
        "Equal" => 0xbb,
        "Comma" => 0xbc,
        "Minus" => 0xbd,
        "Period" => 0xbe,
        "Slash" => 0xbf,
        "Backquote" => 0xc0,
        "BracketLeft" => 0xdb,
        "Backslash" => 0xdc,
        "BracketRight" => 0xdd,
        "Quote" => 0xde,
        _ => return None,
    };
    Some(vk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_known_codes() {
        assert_eq!(code_to_vk("KeyA"), Some(0x41));
        assert_eq!(code_to_vk("Enter"), Some(0x0d));
        assert_eq!(code_to_vk("F12"), Some(0x7b));
        assert_eq!(code_to_vk("ArrowDown"), Some(0x28));
    }

    #[test]
    fn returns_none_for_unmapped_code() {
        assert_eq!(code_to_vk("Unidentified"), None);
        assert_eq!(code_to_vk(""), None);
    }

    #[test]
    fn modifier_table_matches_shift_ctrl_alt_meta_vks() {
        for code in ["ShiftLeft", "ShiftRight", "ControlLeft", "ControlRight", "AltLeft", "AltRight", "MetaLeft", "MetaRight"] {
            let vk = code_to_vk(code).unwrap();
            assert!(MODIFIER_VK_CODES.contains(&vk), "{code} -> {vk:#x} missing from MODIFIER_VK_CODES");
        }
    }
}
