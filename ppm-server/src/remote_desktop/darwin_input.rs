//! macOS input injection: CoreGraphics `CGEventPost` at the HID tap, as `remote-desktop-input-darwin.ts` +
//! `remote-desktop-cg-key-map.ts` do. Injection needs the Accessibility grant on the server's executable; without
//! it every post is a silent no-op, which the capabilities' TCC row already reports.
//!
//! What to post is planned by pure code (`Planner`, tested on every OS); only `post` touches CoreGraphics.
//! Coordinates are logical points in CG's global space (a secondary display's origin can be negative), and
//! modifier state rides on every event as `CGEventFlags`, since a modifier keyDown alone is not enough.

use super::host::RemoteDisplay;
use std::time::{SystemTime, UNIX_EPOCH};

// CGEventType
const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const MOUSE_MOVED: u32 = 5;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // read only by `post`
const FLAGS_CHANGED: u32 = 12;
const BUTTON_LEFT: u32 = 0;
const BUTTON_RIGHT: u32 = 1;
const DOUBLE_CLICK_MS: i64 = 500;
/// One wheel notch (the client's 120 units) scrolls this many lines, as on Windows.
const LINES_PER_NOTCH: f64 = 3.0;
/// Space: the keycode a Unicode text event rides on. `0` (kVK_ANSI_A) is re-read as a literal "a" by third-party
/// IMEs (Telex turned "日本" into "â"); function keys and unassigned codes type nothing at all.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const TEXT_CARRIER_KEYCODE: u16 = 0x31;

/// `KeyboardEvent.code` → CGKeyCode (`kVK_*`, ANSI layout). `ContextMenu` has no Mac key and stays unmapped.
pub(crate) fn code_to_cg_key(code: &str) -> Option<u16> {
    Some(match code {
        "KeyA" => 0x00, "KeyS" => 0x01, "KeyD" => 0x02, "KeyF" => 0x03, "KeyH" => 0x04, "KeyG" => 0x05,
        "KeyZ" => 0x06, "KeyX" => 0x07, "KeyC" => 0x08, "KeyV" => 0x09, "KeyB" => 0x0b, "KeyQ" => 0x0c,
        "KeyW" => 0x0d, "KeyE" => 0x0e, "KeyR" => 0x0f, "KeyY" => 0x10, "KeyT" => 0x11, "Digit1" => 0x12,
        "Digit2" => 0x13, "Digit3" => 0x14, "Digit4" => 0x15, "Digit6" => 0x16, "Digit5" => 0x17, "Equal" => 0x18,
        "Digit9" => 0x19, "Digit7" => 0x1a, "Minus" => 0x1b, "Digit8" => 0x1c, "Digit0" => 0x1d,
        "BracketRight" => 0x1e, "KeyO" => 0x1f, "KeyU" => 0x20, "BracketLeft" => 0x21, "KeyI" => 0x22,
        "KeyP" => 0x23, "Enter" => 0x24, "KeyL" => 0x25, "KeyJ" => 0x26, "Quote" => 0x27, "KeyK" => 0x28,
        "Semicolon" => 0x29, "Backslash" => 0x2a, "Comma" => 0x2b, "Slash" => 0x2c, "KeyN" => 0x2d,
        "KeyM" => 0x2e, "Period" => 0x2f, "Tab" => 0x30, "Space" => 0x31, "Backquote" => 0x32,
        "Backspace" => 0x33, "Escape" => 0x35, "MetaRight" => 0x36, "MetaLeft" => 0x37, "ShiftLeft" => 0x38,
        "CapsLock" => 0x39, "AltLeft" => 0x3a, "ControlLeft" => 0x3b, "ShiftRight" => 0x3c, "AltRight" => 0x3d,
        "ControlRight" => 0x3e, "NumpadDecimal" => 0x41, "NumpadMultiply" => 0x43, "NumpadAdd" => 0x45,
        "NumLock" => 0x47, "NumpadDivide" => 0x4b, "NumpadEnter" => 0x4c, "NumpadSubtract" => 0x4e,
        "NumpadEqual" => 0x51, "Numpad0" => 0x52, "Numpad1" => 0x53, "Numpad2" => 0x54, "Numpad3" => 0x55,
        "Numpad4" => 0x56, "Numpad5" => 0x57, "Numpad6" => 0x58, "Numpad7" => 0x59, "Numpad8" => 0x5b,
        "Numpad9" => 0x5c, "F5" => 0x60, "F6" => 0x61, "F7" => 0x62, "F3" => 0x63, "F8" => 0x64, "F9" => 0x65,
        "F11" => 0x67, "F13" => 0x69, "F14" => 0x6b, "F10" => 0x6d, "F12" => 0x6f, "F15" => 0x71,
        "Insert" => 0x72, "Home" => 0x73, "PageUp" => 0x74, "Delete" => 0x75, "F4" => 0x76, "End" => 0x77,
        "F2" => 0x78, "PageDown" => 0x79, "F1" => 0x7a, "ArrowLeft" => 0x7b, "ArrowRight" => 0x7c,
        "ArrowDown" => 0x7d, "ArrowUp" => 0x7e,
        _ => return None,
    })
}

/// The `CGEventFlags` bit a modifier keycode holds down.
pub(crate) fn modifier_flag(keycode: u16) -> Option<u64> {
    match keycode {
        0x38 | 0x3c => Some(0x0002_0000), // Shift
        0x3b | 0x3e => Some(0x0004_0000), // Control
        0x3a | 0x3d => Some(0x0008_0000), // Option
        0x37 | 0x36 => Some(0x0010_0000), // Command
        _ => None,
    }
}

/// Every modifier keycode, force-released on teardown.
pub(crate) const MODIFIER_CG_KEYS: [u16; 8] = [0x38, 0x3c, 0x3b, 0x3e, 0x3a, 0x3d, 0x37, 0x36];

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// One event to post. `flags` is the modifier state at the moment it was planned.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Ev {
    Mouse { ty: u32, x: f64, y: f64, button: u32, click_state: Option<i64>, flags: u64 },
    Key { keycode: u16, down: bool, flags_changed: bool, flags: u64 },
    Scroll { lines: i32, flags: u64 },
    Unicode { utf16: Vec<u16>, down: bool, flags: u64 },
}

/// The injector's state between events: one session drives the real desktop at a time, so it is process-wide.
#[derive(Debug, Default)]
pub(crate) struct Planner {
    held_button: Option<bool>, // Some(true) = left, Some(false) = right
    held_modifiers: Vec<u16>,
    last_down_at: i64,
    last_down: (f64, f64),
    click_state: i64,
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Fraction → global logical point on `rect`, clamped so a wild client value stays on that screen.
pub(crate) fn to_point(x_frac: f64, y_frac: f64, rect: Rect) -> (f64, f64) {
    (rect.x + x_frac.clamp(0.0, 1.0) * rect.width, rect.y + y_frac.clamp(0.0, 1.0) * rect.height)
}

impl Planner {
    pub(crate) fn new() -> Self {
        Self { last_down: (-1.0, -1.0), click_state: 1, ..Self::default() }
    }

    fn flags(&self) -> u64 {
        self.held_modifiers.iter().filter_map(|k| modifier_flag(*k)).fold(0, |a, b| a | b)
    }

    pub(crate) fn pointer(&mut self, point: (f64, f64), button: Option<&str>, down: Option<bool>, now_ms: i64) -> Ev {
        let (x, y) = point;
        let (Some(button), Some(down)) = (button.filter(|b| *b == "left" || *b == "right"), down) else {
            // A move: a drag while a button is held, else a plain move.
            let ty = match self.held_button {
                Some(true) => LEFT_DRAGGED,
                Some(false) => RIGHT_DRAGGED,
                None => MOUSE_MOVED,
            };
            let button = if self.held_button == Some(false) { BUTTON_RIGHT } else { BUTTON_LEFT };
            return Ev::Mouse { ty, x, y, button, click_state: None, flags: self.flags() };
        };
        let left = button == "left";
        let ty = match (left, down) {
            (true, true) => LEFT_DOWN,
            (true, false) => LEFT_UP,
            (false, true) => RIGHT_DOWN,
            (false, false) => RIGHT_UP,
        };
        if down {
            let same_place = (x - self.last_down.0).abs() < 4.0 && (y - self.last_down.1).abs() < 4.0;
            self.click_state =
                if now_ms - self.last_down_at < DOUBLE_CLICK_MS && same_place { self.click_state + 1 } else { 1 };
            self.last_down_at = now_ms;
            self.last_down = (x, y);
            self.held_button = Some(left);
        } else {
            self.held_button = None;
        }
        let button = if left { BUTTON_LEFT } else { BUTTON_RIGHT };
        Ev::Mouse { ty, x, y, button, click_state: Some(self.click_state), flags: self.flags() }
    }

    /// `None` when the delta rounds to no line at all.
    pub(crate) fn wheel(&self, delta_y: f64) -> Option<Ev> {
        if js_round(delta_y) == 0.0 {
            return None;
        }
        let lines = js_round(delta_y / 120.0 * LINES_PER_NOTCH).clamp(-32768.0, 32767.0) as i32;
        (lines != 0).then(|| Ev::Scroll { lines, flags: self.flags() })
    }

    /// `None` for a code with no Mac key (the caller drops it). A modifier travels as FlagsChanged with the new
    /// state already applied: apps ignore a KeyDown for Shift but honour the flags on it.
    pub(crate) fn key(&mut self, code: &str, down: bool) -> Option<Ev> {
        let keycode = code_to_cg_key(code)?;
        let is_modifier = modifier_flag(keycode).is_some();
        if is_modifier {
            self.held_modifiers.retain(|k| *k != keycode);
            if down {
                self.held_modifiers.push(keycode);
            }
        }
        Some(Ev::Key { keycode, down, flags_changed: is_modifier, flags: self.flags() })
    }

    /// One keyDown/keyUp pair per code point, each carrying the code point as UTF-16.
    pub(crate) fn text(&self, text: &str) -> Vec<Ev> {
        let flags = self.flags();
        let mut out = Vec::new();
        for ch in text.chars() {
            let mut buf = [0u16; 2];
            let utf16 = ch.encode_utf16(&mut buf).to_vec();
            for down in [true, false] {
                out.push(Ev::Unicode { utf16: utf16.clone(), down, flags });
            }
        }
        out
    }

    /// Every modifier up, then a held button released where it went down.
    pub(crate) fn release_all(&mut self) -> Vec<Ev> {
        self.held_modifiers.clear();
        let mut out: Vec<Ev> = MODIFIER_CG_KEYS
            .iter()
            .map(|k| Ev::Key { keycode: *k, down: false, flags_changed: true, flags: 0 })
            .collect();
        if let Some(left) = self.held_button.take() {
            out.push(Ev::Mouse {
                ty: if left { LEFT_UP } else { RIGHT_UP },
                x: self.last_down.0,
                y: self.last_down.1,
                button: if left { BUTTON_LEFT } else { BUTTON_RIGHT },
                click_state: None,
                flags: 0,
            });
        }
        out
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

fn display_rect(display: Option<&RemoteDisplay>) -> Option<Rect> {
    display.filter(|d| d.width > 0 && d.height > 0).map(|d| Rect {
        x: d.x as f64,
        y: d.y as f64,
        width: d.width as f64,
        height: d.height as f64,
    })
}

#[cfg(target_os = "macos")]
mod cg {
    use super::{Ev, Rect, TEXT_CARRIER_KEYCODE};
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    type CGEventRef = *mut c_void;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventCreateMouseEvent(src: *const c_void, ty: u32, point: CGPoint, button: u32) -> CGEventRef;
        fn CGEventCreateKeyboardEvent(src: *const c_void, keycode: u16, down: bool) -> CGEventRef;
        fn CGEventCreateScrollWheelEvent2(src: *const c_void, units: u32, count: u32, w1: i32, w2: i32, w3: i32) -> CGEventRef;
        fn CGEventSetFlags(ev: CGEventRef, flags: u64);
        fn CGEventSetType(ev: CGEventRef, ty: u32);
        fn CGEventSetIntegerValueField(ev: CGEventRef, field: u32, value: i64);
        fn CGEventKeyboardSetUnicodeString(ev: CGEventRef, len: usize, utf16: *const u16);
        fn CGEventPost(tap: u32, ev: CGEventRef);
        fn CGMainDisplayID() -> u32;
        fn CGDisplayPixelsWide(display: u32) -> usize;
        fn CGDisplayPixelsHigh(display: u32) -> usize;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(obj: *const c_void);
    }

    const HID_EVENT_TAP: u32 = 0;
    const SCROLL_UNIT_LINE: u32 = 1;
    /// kCGMouseEventClickState: without it apps never see a double-click.
    const FIELD_CLICK_STATE: u32 = 1;

    /// The main display in logical points (`CGDisplayPixelsWide/High` answer points despite the name).
    pub(super) fn main_rect() -> Rect {
        // SAFETY: plain CoreGraphics getters with no pointers.
        unsafe {
            let d = CGMainDisplayID();
            Rect { x: 0.0, y: 0.0, width: CGDisplayPixelsWide(d) as f64, height: CGDisplayPixelsHigh(d) as f64 }
        }
    }

    pub(super) fn post(ev: &Ev) -> Result<(), String> {
        // SAFETY: each created event is checked for null, used once and released once; the UTF-16 buffer outlives
        // the call that copies it.
        unsafe {
            let (raw, flags, ty) = match ev {
                Ev::Mouse { ty, x, y, button, click_state, flags } => {
                    let raw = CGEventCreateMouseEvent(std::ptr::null(), *ty, CGPoint { x: *x, y: *y }, *button);
                    if !raw.is_null() {
                        if let Some(state) = click_state {
                            CGEventSetIntegerValueField(raw, FIELD_CLICK_STATE, *state);
                        }
                    }
                    (raw, *flags, None)
                }
                Ev::Key { keycode, down, flags_changed, flags } => {
                    (CGEventCreateKeyboardEvent(std::ptr::null(), *keycode, *down), *flags, flags_changed.then_some(super::FLAGS_CHANGED))
                }
                Ev::Scroll { lines, flags } => {
                    (CGEventCreateScrollWheelEvent2(std::ptr::null(), SCROLL_UNIT_LINE, 1, *lines, 0, 0), *flags, None)
                }
                Ev::Unicode { utf16, down, flags } => {
                    let raw = CGEventCreateKeyboardEvent(std::ptr::null(), TEXT_CARRIER_KEYCODE, *down);
                    if !raw.is_null() {
                        CGEventKeyboardSetUnicodeString(raw, utf16.len(), utf16.as_ptr());
                    }
                    (raw, *flags, None)
                }
            };
            if raw.is_null() {
                return Err("CoreGraphics could not create the input event".into());
            }
            if let Some(ty) = ty {
                CGEventSetType(raw, ty);
            }
            CGEventSetFlags(raw, flags);
            CGEventPost(HID_EVENT_TAP, raw);
            CFRelease(raw);
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
static PLANNER: std::sync::Mutex<Option<Planner>> = std::sync::Mutex::new(None);

#[cfg(target_os = "macos")]
fn with_planner<T>(f: impl FnOnce(&mut Planner) -> T) -> T {
    let mut guard = PLANNER.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(Planner::new))
}

#[cfg(target_os = "macos")]
pub(crate) fn inject_pointer(
    x_frac: f64,
    y_frac: f64,
    button: Option<&str>,
    down: Option<bool>,
    display: Option<&RemoteDisplay>,
) -> Result<(), String> {
    let rect = display_rect(display).unwrap_or_else(cg::main_rect);
    let ev = with_planner(|p| p.pointer(to_point(x_frac, y_frac, rect), button, down, now_ms()));
    cg::post(&ev)
}

#[cfg(target_os = "macos")]
pub(crate) fn inject_wheel(dy: f64) -> Result<(), String> {
    match with_planner(|p| p.wheel(dy)) {
        Some(ev) => cg::post(&ev),
        None => Ok(()),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn inject_key(code: &str, down: bool) -> Result<bool, String> {
    let Some(ev) = with_planner(|p| p.key(code, down)) else { return Ok(false) };
    cg::post(&ev)?;
    Ok(true)
}

#[cfg(target_os = "macos")]
pub(crate) fn inject_text(text: &str) -> Result<bool, String> {
    for ev in with_planner(|p| p.text(text)) {
        cg::post(&ev)?;
    }
    Ok(true)
}

#[cfg(target_os = "macos")]
pub(crate) fn release_all_modifiers() -> Result<(), String> {
    for ev in with_planner(Planner::release_all) {
        let _ = cg::post(&ev);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_map_matches_ts_samples() {
        assert_eq!(code_to_cg_key("KeyA"), Some(0x00));
        assert_eq!(code_to_cg_key("Space"), Some(0x31));
        assert_eq!(code_to_cg_key("MetaLeft"), Some(0x37));
        assert_eq!(code_to_cg_key("Delete"), Some(0x75));
        assert_eq!(code_to_cg_key("ArrowUp"), Some(0x7e));
        assert_eq!(code_to_cg_key("Numpad8"), Some(0x5b));
        assert_eq!(code_to_cg_key("ContextMenu"), None);
        assert_eq!(code_to_cg_key("a"), None, "only `code`, never `key`");
    }

    #[test]
    fn point_is_clamped_onto_the_target_display_including_negative_origins() {
        let r = Rect { x: -929.0, y: -1440.0, width: 2560.0, height: 1440.0 };
        assert_eq!(to_point(0.5, 0.5, r), (-929.0 + 1280.0, -720.0));
        assert_eq!(to_point(-3.0, 9.0, r), (-929.0, 0.0));
    }

    #[test]
    fn display_rect_ignores_an_empty_display() {
        let mut d = RemoteDisplay { id: "1".into(), label: "x".into(), primary: true, x: 10, y: 20, width: 0, height: 0, capture_index: 0 };
        assert_eq!(display_rect(Some(&d)), None);
        d.width = 100;
        d.height = 50;
        assert_eq!(display_rect(Some(&d)), Some(Rect { x: 10.0, y: 20.0, width: 100.0, height: 50.0 }));
    }

    #[test]
    fn a_second_quick_press_in_place_is_a_double_click_and_moves_drag_while_held() {
        let mut p = Planner::new();
        let Ev::Mouse { ty, click_state, .. } = p.pointer((10.0, 10.0), Some("left"), Some(true), 1000) else { panic!() };
        assert_eq!((ty, click_state), (LEFT_DOWN, Some(1)));
        let Ev::Mouse { ty, .. } = p.pointer((12.0, 10.0), None, None, 1050) else { panic!() };
        assert_eq!(ty, LEFT_DRAGGED);
        let Ev::Mouse { ty, click_state, .. } = p.pointer((12.0, 10.0), Some("left"), Some(false), 1100) else { panic!() };
        assert_eq!((ty, click_state), (LEFT_UP, Some(1)));
        let Ev::Mouse { click_state, .. } = p.pointer((11.0, 11.0), Some("left"), Some(true), 1200) else { panic!() };
        assert_eq!(click_state, Some(2), "within 500 ms and 4 points");
        p.pointer((11.0, 11.0), Some("left"), Some(false), 1250);
        let Ev::Mouse { click_state, .. } = p.pointer((30.0, 11.0), Some("left"), Some(true), 1300) else { panic!() };
        assert_eq!(click_state, Some(1), "moved too far");
        p.pointer((30.0, 11.0), Some("left"), Some(false), 1310);
        let Ev::Mouse { ty, button, .. } = p.pointer((1.0, 1.0), None, None, 1400) else { panic!() };
        assert_eq!((ty, button), (MOUSE_MOVED, BUTTON_LEFT));
        p.pointer((1.0, 1.0), Some("right"), Some(true), 5000);
        let Ev::Mouse { ty, button, .. } = p.pointer((2.0, 2.0), None, None, 5010) else { panic!() };
        assert_eq!((ty, button), (RIGHT_DRAGGED, BUTTON_RIGHT));
    }

    #[test]
    fn modifiers_are_flags_changed_and_ride_on_later_events() {
        let mut p = Planner::new();
        assert_eq!(p.key("ShiftLeft", true), Some(Ev::Key { keycode: 0x38, down: true, flags_changed: true, flags: 0x2_0000 }));
        p.key("MetaRight", true);
        assert_eq!(p.key("KeyC", true), Some(Ev::Key { keycode: 0x08, down: true, flags_changed: false, flags: 0x12_0000 }));
        assert_eq!(p.key("ShiftLeft", false), Some(Ev::Key { keycode: 0x38, down: false, flags_changed: true, flags: 0x10_0000 }));
        assert_eq!(p.key("ContextMenu", true), None);
        let released = p.release_all();
        assert_eq!(released.len(), 8);
        assert!(released.iter().all(|e| matches!(e, Ev::Key { down: false, flags_changed: true, flags: 0, .. })));
        assert_eq!(p.flags(), 0);
    }

    #[test]
    fn release_all_lets_go_of_a_held_button_where_it_went_down() {
        let mut p = Planner::new();
        p.pointer((40.0, 50.0), Some("right"), Some(true), 1);
        let evs = p.release_all();
        assert_eq!(evs.last(), Some(&Ev::Mouse { ty: RIGHT_UP, x: 40.0, y: 50.0, button: BUTTON_RIGHT, click_state: None, flags: 0 }));
        assert!(p.release_all().iter().all(|e| matches!(e, Ev::Key { .. })), "nothing held the second time");
    }

    #[test]
    fn wheel_is_three_lines_a_notch_and_a_zero_delta_posts_nothing() {
        let p = Planner::new();
        assert_eq!(p.wheel(120.0), Some(Ev::Scroll { lines: 3, flags: 0 }));
        assert_eq!(p.wheel(-240.0), Some(Ev::Scroll { lines: -6, flags: 0 }));
        assert_eq!(p.wheel(0.4), None);
        assert_eq!(p.wheel(10.0), None, "rounds to 0 lines");
        assert_eq!(p.wheel(1e9), Some(Ev::Scroll { lines: 32767, flags: 0 }));
    }

    #[test]
    fn text_is_one_pair_per_code_point_with_surrogates_kept_together() {
        let evs = Planner::new().text("a😀");
        assert_eq!(evs.len(), 4);
        assert_eq!(evs[0], Ev::Unicode { utf16: vec![0x61], down: true, flags: 0 });
        assert_eq!(evs[1], Ev::Unicode { utf16: vec![0x61], down: false, flags: 0 });
        assert_eq!(evs[2], Ev::Unicode { utf16: vec![0xd83d, 0xde00], down: true, flags: 0 });
    }

    /// The display the injected events are placed on; nothing is posted, so the person's pointer stays where it is.
    #[cfg(target_os = "macos")]
    #[test]
    fn main_display_has_a_size() {
        let r = cg::main_rect();
        assert!(r.width > 0.0 && r.height > 0.0, "{r:?}");
    }
}
