//! `SendInput` from the worker's desktop thread. Running as SYSTEM on the input desktop, the
//! events reach the secure desktop and elevated windows (UIPI does not block a System-integrity
//! sender). Byte layout copied from the September helper's `worker_bin/input_inject.rs`, itself
//! ported from the verified `remote-desktop-input-win32.ts`.
//!
//! Only builds `INPUT` records and sends them. Tests check the records, never send them: running
//! the tests must not move the developer's mouse.

use crate::vk_map::{code_to_vk, MODIFIER_VK_CODES};

#[link(name = "user32")]
#[allow(non_snake_case)]
extern "system" {
    fn SendInput(cInputs: u32, pInputs: *const u8, cbSize: i32) -> u32;
}

const INPUT_MOUSE: u32 = 0;
const INPUT_KEYBOARD: u32 = 1;
const MOUSEEVENTF_MOVE: u32 = 0x0001;
const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
const MOUSEEVENTF_WHEEL: u32 = 0x0800;
const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
const KEYEVENTF_KEYUP: u32 = 0x0002;
const KEYEVENTF_UNICODE: u32 = 0x0004;
/// `INPUT` is 40 bytes on x64: a 4-byte type, 4 bytes padding, a 32-byte union.
pub const INPUT_SIZE: usize = 40;

fn mouse(buf: &mut [u8], x_abs: i32, y_abs: i32, flags: u32, data: i32) {
    buf[0..4].copy_from_slice(&INPUT_MOUSE.to_le_bytes());
    buf[8..12].copy_from_slice(&x_abs.to_le_bytes());
    buf[12..16].copy_from_slice(&y_abs.to_le_bytes());
    buf[16..20].copy_from_slice(&data.to_le_bytes());
    buf[20..24].copy_from_slice(&flags.to_le_bytes());
}

fn key(buf: &mut [u8], vk: u16, scan: u16, flags: u32) {
    buf[0..4].copy_from_slice(&INPUT_KEYBOARD.to_le_bytes());
    buf[8..10].copy_from_slice(&vk.to_le_bytes());
    buf[10..12].copy_from_slice(&scan.to_le_bytes());
    buf[12..16].copy_from_slice(&flags.to_le_bytes());
}

/// Absolute move (and optional button change) to fractions of the virtual desktop.
pub fn pointer_records(vx: f64, vy: f64, button: Option<(bool, bool)>) -> Vec<u8> {
    let x = (vx.clamp(0.0, 1.0) * 65535.0).round() as i32;
    let y = (vy.clamp(0.0, 1.0) * 65535.0).round() as i32;
    let mut flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    if let Some((left, down)) = button {
        flags |= match (left, down) {
            (true, true) => MOUSEEVENTF_LEFTDOWN,
            (true, false) => MOUSEEVENTF_LEFTUP,
            (false, true) => MOUSEEVENTF_RIGHTDOWN,
            (false, false) => MOUSEEVENTF_RIGHTUP,
        };
    }
    let mut buf = vec![0u8; INPUT_SIZE];
    mouse(&mut buf, x, y, flags, 0);
    buf
}

pub fn wheel_records(dy: f64) -> Vec<u8> {
    let delta = dy.round().clamp(-32768.0, 32767.0) as i32;
    if delta == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; INPUT_SIZE];
    mouse(&mut buf, 0, 0, MOUSEEVENTF_WHEEL, delta);
    buf
}

/// `None` for a key code with no mapping: an unknown key is dropped, never guessed.
pub fn key_records(code: &str, down: bool) -> Option<Vec<u8>> {
    let vk = code_to_vk(code)?;
    let mut buf = vec![0u8; INPUT_SIZE];
    key(&mut buf, vk, 0, if down { 0 } else { KEYEVENTF_KEYUP });
    Some(buf)
}

/// Text as Unicode key presses, one down/up pair per UTF-16 unit, in one batch.
pub fn text_records(text: &str) -> Vec<u8> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut buf = vec![0u8; INPUT_SIZE * units.len() * 2];
    for (i, unit) in units.iter().enumerate() {
        key(&mut buf[i * 2 * INPUT_SIZE..], 0, *unit, KEYEVENTF_UNICODE);
        key(&mut buf[(i * 2 + 1) * INPUT_SIZE..], 0, *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
    }
    buf
}

/// Key-up for every modifier, sent whenever the surface changes or the viewer goes away so no
/// Shift/Ctrl/Alt/Win stays held.
pub fn release_all_records() -> Vec<u8> {
    let mut buf = vec![0u8; INPUT_SIZE * MODIFIER_VK_CODES.len()];
    for (i, vk) in MODIFIER_VK_CODES.iter().enumerate() {
        key(&mut buf[i * INPUT_SIZE..], *vk, 0, KEYEVENTF_KEYUP);
    }
    buf
}

/// Send records built above. Returns how many the system accepted.
pub fn send(records: &[u8]) -> u32 {
    let count = (records.len() / INPUT_SIZE) as u32;
    if count == 0 {
        return 0;
    }
    unsafe { SendInput(count, records.as_ptr(), INPUT_SIZE as i32) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn pointer_is_an_absolute_virtual_desktop_move() {
        let r = pointer_records(0.5, 1.0, Some((true, true)));
        assert_eq!(r.len(), INPUT_SIZE);
        assert_eq!(u32_at(&r, 0), INPUT_MOUSE);
        assert_eq!(u32_at(&r, 8), 32768);
        assert_eq!(u32_at(&r, 12), 65535);
        assert_eq!(u32_at(&r, 20), MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_LEFTDOWN);
    }

    #[test]
    fn text_is_unicode_down_up_pairs() {
        let r = text_records("aé");
        assert_eq!(r.len(), 4 * INPUT_SIZE);
        assert_eq!(u16::from_le_bytes([r[10], r[11]]), 'a' as u16);
        assert_eq!(u32_at(&r, 12), KEYEVENTF_UNICODE);
        assert_eq!(u32_at(&r, INPUT_SIZE + 12), KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
        assert_eq!(u16::from_le_bytes([r[2 * INPUT_SIZE + 10], r[2 * INPUT_SIZE + 11]]), 'é' as u16);
    }

    #[test]
    fn unknown_keys_are_dropped_and_modifiers_are_all_released() {
        assert!(key_records("NotAKey", true).is_none());
        let r = key_records("KeyA", false).unwrap();
        assert_eq!(u32_at(&r, 12), KEYEVENTF_KEYUP);
        let all = release_all_records();
        assert_eq!(all.len(), MODIFIER_VK_CODES.len() * INPUT_SIZE);
        assert!(all.chunks(INPUT_SIZE).all(|c| u32_at(c, 12) == KEYEVENTF_KEYUP));
        assert!(wheel_records(0.2).is_empty());
    }
}
