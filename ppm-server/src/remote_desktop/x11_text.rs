//! Typing a string on an X11 host through XTEST (TS `remote-desktop-input-linux.ts` `text()`).
//!
//! X11 has no "type this Unicode string" call (Windows has `KEYEVENTF_UNICODE`, macOS
//! `CGEventKeyboardSetUnicodeString`), so each character takes one of two paths:
//! - **Fast path**: the character is already in the active keymap, which covers all ASCII on
//!   any ordinary layout. Its real keycode is pressed, with Shift when it sits in the shifted
//!   slot. No mapping change.
//! - **Slow path**: anything else (`ệ`, `日`, an emoji). A keycode with no keysyms of its own is
//!   bound to the character's Unicode keysym, pressed, and unbound again once the string is
//!   done. The remap needs a real delay, not only `XSync`: the server applies it at once, but
//!   the focused client learns of it only when it handles the `MappingNotify`, and a key pressed
//!   before that is read with the old mapping.
//!
//! The X calls sit behind [`XTextOps`] so the decisions here are unit-tested without a server;
//! `backend.rs` (`linux_real`) supplies the libX11/libXtst implementation.
//!
//! Injected keys enter the host's input stack above its IME, so a Telex/ibus input method on
//! the host still rewrites what arrives. That is the host's IME, not this code.

use std::collections::HashMap;

use super::backend::X11_KEYCODE_OFFSET;

/// ShiftLeft (evdev 42) as an X keycode, for the shifted half of the keymap.
pub(crate) const SHIFT_KEYCODE: u32 = 42 + X11_KEYCODE_OFFSET;

/// How long a client needs to handle the `MappingNotify` from a scratch-keycode remap before a
/// key pressed on it is read with the new mapping. `xdotool type` uses 12 ms for the same
/// reason; below ~8 ms characters arrive with the previous mapping on a busy host.
pub(crate) const REMAP_SETTLE_MS: u64 = 12;

/// The X calls typing needs. One implementation per open display.
pub(crate) trait XTextOps {
    /// `XDisplayKeycodes` then `XGetKeyboardMapping` over the whole range: the first keycode,
    /// keysyms per keycode, and the flat keysym table (`count * per_code` entries). `None` when
    /// the server answers nothing.
    fn keyboard_mapping(&mut self) -> Option<KeyboardMapping>;
    /// `XChangeKeyboardMapping(dpy, keycode, 1, &keysym, 1)` followed by `XSync`.
    fn set_single_keysym(&mut self, keycode: u32, keysym: u64);
    /// `XTestFakeKeyEvent(dpy, keycode, down, CurrentTime)`.
    fn key(&mut self, keycode: u32, down: bool);
    /// `XFlush`.
    fn flush(&mut self);
    /// Waits for clients to handle a `MappingNotify`.
    fn settle(&mut self, ms: u64);
}

/// A snapshot of the server's keymap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KeyboardMapping {
    pub min_keycode: u32,
    pub per_code: usize,
    pub keysyms: Vec<u64>,
}

impl KeyboardMapping {
    fn count(&self) -> usize {
        if self.per_code == 0 {
            0
        } else {
            self.keysyms.len() / self.per_code
        }
    }

    /// keysym → (keycode that produces it, whether Shift is needed). Only the first two slots
    /// count: they are the plain and Shift levels. Levels 3/4 need AltGr, so a character that
    /// lives only there goes through the scratch keycode instead of a guess. The first keycode
    /// in ascending order wins, as in TS.
    pub(crate) fn keysym_index(&self) -> HashMap<u64, (u32, bool)> {
        let mut index = HashMap::new();
        let slots = self.per_code.min(2);
        for i in 0..self.count() {
            for slot in 0..slots {
                let keysym = self.keysyms[i * self.per_code + slot];
                if keysym != 0 {
                    index.entry(keysym).or_insert((self.min_keycode + i as u32, slot == 1));
                }
            }
        }
        index
    }

    /// A keycode with no keysyms of its own, safe to borrow for one character, searched from
    /// the top (high keycodes are where a layout is least likely to grow into). `None` when the
    /// keymap is full: non-keymap characters are then dropped rather than clobbering a real key.
    pub(crate) fn scratch_keycode(&self) -> Option<u32> {
        (0..self.count())
            .rev()
            .find(|&i| self.keysyms[i * self.per_code..(i + 1) * self.per_code].iter().all(|&k| k == 0))
            .map(|i| self.min_keycode + i as u32)
    }
}

/// The X11 keysym for a Unicode code point. Printable ASCII and the upper Latin-1 half are their
/// own keysyms; everything else uses the `0x01000000 | codepoint` convention every X server reads.
pub(crate) fn unicode_keysym(cp: u32) -> u64 {
    if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
        cp as u64
    } else {
        0x0100_0000 | cp as u64
    }
}

/// `XK_Return` and `XK_Tab`.
pub(crate) const XK_RETURN: u64 = 0xff0d;
pub(crate) const XK_TAB: u64 = 0xff09;

/// The keysym typed for a character. A line break and a tab are sent as the Return and Tab keys:
/// their Unicode keysyms (`0x0100000a`, `0x01000009`) mean nothing to X clients, so a multi-line
/// paste typed through the no-clipboard fallback would otherwise lose every line break. This is
/// a Rust deviation: TS sends the Unicode keysyms (`docs/deviations.md`).
pub(crate) fn char_keysym(ch: char) -> u64 {
    match ch {
        '\n' | '\r' => XK_RETURN,
        '\t' => XK_TAB,
        _ => unicode_keysym(ch as u32),
    }
}

fn tap(x: &mut impl XTextOps, keycode: u32, shift: bool) {
    if shift {
        x.key(SHIFT_KEYCODE, true);
    }
    x.key(keycode, true);
    x.key(keycode, false);
    if shift {
        x.key(SHIFT_KEYCODE, false);
    }
    x.flush();
}

/// Types `text`. The keymap is read once per call rather than cached, so a layout switch never
/// leaves a stale index pressing keycodes that now produce other characters. A borrowed keycode
/// is always handed back before returning: a Unicode keysym left bound to it would make that key
/// type a stray character for as long as the X server runs.
pub(crate) fn type_text(x: &mut impl XTextOps, text: &str) {
    let Some(mapping) = x.keyboard_mapping() else {
        return;
    };
    let index = mapping.keysym_index();
    // `None` = not looked up yet; `Some(None)` = the keymap has no free keycode.
    let mut scratch: Option<Option<u32>> = None;

    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        // A Windows line break (`\r\n`) is one Return, not two.
        if ch == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        let keysym = char_keysym(ch);
        if let Some(&(keycode, shift)) = index.get(&keysym) {
            tap(x, keycode, shift);
            continue;
        }
        let Some(code) = *scratch.get_or_insert_with(|| mapping.scratch_keycode()) else {
            continue;
        };
        x.set_single_keysym(code, keysym);
        x.settle(REMAP_SETTLE_MS);
        tap(x, code, false);
        x.settle(REMAP_SETTLE_MS);
    }

    if let Some(Some(code)) = scratch {
        x.set_single_keysym(code, 0);
    }
}

/// [`XTextOps`] over libX11/libXtst function pointers on one open display. `backend.rs` fills it
/// from its dlopen'd `X11Api`; it holds bare pointers so the same adapter can run in a harness
/// against Xvfb without the rest of the server.
#[cfg(target_os = "linux")]
pub(crate) mod xlib {
    use std::os::raw::{c_int, c_uint, c_ulong, c_void};

    use super::{KeyboardMapping, XTextOps};

    pub(crate) type XFlushFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    pub(crate) type XSyncFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    pub(crate) type XTestFakeKeyEventFn = unsafe extern "C" fn(*mut c_void, c_uint, c_int, c_ulong) -> c_int;
    pub(crate) type XDisplayKeycodesFn = unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int;
    /// `first_keycode` is a `KeyCode` (unsigned char), or `unsigned int` under
    /// `NeedWidePrototypes`; a keycode is always < 256, so passing it widened reads the same
    /// under either declaration.
    pub(crate) type XGetKeyboardMappingFn = unsafe extern "C" fn(*mut c_void, c_uint, c_int, *mut c_int) -> *mut c_ulong;
    pub(crate) type XChangeKeyboardMappingFn =
        unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut c_ulong, c_int) -> c_int;
    pub(crate) type XFreeFn = unsafe extern "C" fn(*mut c_void) -> c_int;

    /// Every call is skipped once `is_lost` says the display took an I/O error: there is no
    /// safe call left on it (see `LOST_DISPLAYS` in `backend.rs`).
    pub(crate) struct XlibText {
        pub dpy: *mut c_void,
        pub is_lost: fn(*mut c_void) -> bool,
        pub flush: XFlushFn,
        pub sync: XSyncFn,
        pub key: XTestFakeKeyEventFn,
        pub display_keycodes: XDisplayKeycodesFn,
        pub get_mapping: XGetKeyboardMappingFn,
        pub change_mapping: XChangeKeyboardMappingFn,
        pub free: XFreeFn,
    }

    impl XTextOps for XlibText {
        fn keyboard_mapping(&mut self) -> Option<KeyboardMapping> {
            if (self.is_lost)(self.dpy) {
                return None;
            }
            unsafe {
                let (mut min, mut max): (c_int, c_int) = (0, 0);
                (self.display_keycodes)(self.dpy, &mut min, &mut max);
                let count = max - min + 1;
                if min <= 0 || count <= 0 {
                    return None;
                }
                let mut per: c_int = 0;
                let syms = (self.get_mapping)(self.dpy, min as c_uint, count, &mut per);
                if syms.is_null() {
                    return None;
                }
                let keysyms = if per > 0 {
                    std::slice::from_raw_parts(syms, count as usize * per as usize)
                        .iter()
                        .map(|&k| k as u64)
                        .collect()
                } else {
                    Vec::new()
                };
                (self.free)(syms.cast());
                Some(KeyboardMapping { min_keycode: min as u32, per_code: per.max(0) as usize, keysyms })
            }
        }

        fn set_single_keysym(&mut self, keycode: u32, keysym: u64) {
            if (self.is_lost)(self.dpy) {
                return;
            }
            let mut ks = keysym as c_ulong;
            unsafe {
                (self.change_mapping)(self.dpy, keycode as c_int, 1, &mut ks, 1);
                (self.sync)(self.dpy, 0);
            }
        }

        fn key(&mut self, keycode: u32, down: bool) {
            if !(self.is_lost)(self.dpy) {
                unsafe {
                    (self.key)(self.dpy, keycode, c_int::from(down), 0);
                }
            }
        }

        fn flush(&mut self) {
            if !(self.is_lost)(self.dpy) {
                unsafe {
                    (self.flush)(self.dpy);
                }
            }
        }

        fn settle(&mut self, ms: u64) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    enum Call {
        Map(u32, u64),
        Key(u32, bool),
        Flush,
        Settle(u64),
    }

    struct FakeX {
        mapping: Option<KeyboardMapping>,
        calls: Vec<Call>,
    }

    impl XTextOps for FakeX {
        fn keyboard_mapping(&mut self) -> Option<KeyboardMapping> {
            self.mapping.clone()
        }
        fn set_single_keysym(&mut self, keycode: u32, keysym: u64) {
            self.calls.push(Call::Map(keycode, keysym));
        }
        fn key(&mut self, keycode: u32, down: bool) {
            self.calls.push(Call::Key(keycode, down));
        }
        fn flush(&mut self) {
            self.calls.push(Call::Flush);
        }
        fn settle(&mut self, ms: u64) {
            self.calls.push(Call::Settle(ms));
        }
    }

    /// A small US-like keymap, keycodes 8..=15, two keysyms each:
    /// 8 a/A, 9 1/!, 10 space, 11 empty, 12 a duplicate `a` (must lose to 8), 13 é only at
    /// level 3 (AltGr), 14 empty, 15 a/A again.
    fn us_mapping() -> KeyboardMapping {
        let per_code = 3;
        let rows: [[u64; 3]; 8] = [
            [0x61, 0x41, 0],
            [0x31, 0x21, 0],
            [0x20, 0, 0],
            [0, 0, 0],
            [0x61, 0, 0],
            [0x65, 0x45, 0xe9],
            [0, 0, 0],
            [0x61, 0x41, 0],
        ];
        KeyboardMapping { min_keycode: 8, per_code, keysyms: rows.iter().flatten().copied().collect() }
    }

    fn fake(mapping: Option<KeyboardMapping>) -> FakeX {
        FakeX { mapping, calls: Vec::new() }
    }

    #[test]
    fn unicode_keysym_matches_the_x_convention() {
        assert_eq!(unicode_keysym('a' as u32), 0x61);
        assert_eq!(unicode_keysym('~' as u32), 0x7e);
        assert_eq!(unicode_keysym(0xa0), 0xa0);
        assert_eq!(unicode_keysym('é' as u32), 0xe9);
        assert_eq!(unicode_keysym('ÿ' as u32), 0xff);
        // DEL and the C1 controls are not Latin-1 keysyms.
        assert_eq!(unicode_keysym(0x7f), 0x0100_007f);
        assert_eq!(unicode_keysym(0x85), 0x0100_0085);
        assert_eq!(unicode_keysym('ệ' as u32), 0x0100_1ec7);
        assert_eq!(unicode_keysym('日' as u32), 0x0100_65e5);
        assert_eq!(unicode_keysym('😀' as u32), 0x0101_f600);
    }

    #[test]
    fn keysym_index_takes_the_first_two_levels_and_the_lowest_keycode() {
        let idx = us_mapping().keysym_index();
        assert_eq!(idx.get(&0x61), Some(&(8, false)));
        assert_eq!(idx.get(&0x41), Some(&(8, true)));
        assert_eq!(idx.get(&0x21), Some(&(9, true)));
        assert_eq!(idx.get(&0x20), Some(&(10, false)));
        // Level 3 (AltGr) is not used.
        assert_eq!(idx.get(&0xe9), None);
    }

    #[test]
    fn scratch_keycode_is_the_highest_empty_one() {
        assert_eq!(us_mapping().scratch_keycode(), Some(14));
        let mut full = us_mapping();
        for k in full.keysyms.iter_mut() {
            if *k == 0 {
                *k = 0x30;
            }
        }
        assert_eq!(full.scratch_keycode(), None);
        let empty = KeyboardMapping { min_keycode: 8, per_code: 0, keysyms: Vec::new() };
        assert_eq!(empty.scratch_keycode(), None);
        assert!(empty.keysym_index().is_empty());
    }

    #[test]
    fn keymap_characters_are_pressed_directly_with_shift_when_needed() {
        let mut x = fake(Some(us_mapping()));
        type_text(&mut x, "aA!");
        assert_eq!(
            x.calls,
            vec![
                Call::Key(8, true),
                Call::Key(8, false),
                Call::Flush,
                Call::Key(SHIFT_KEYCODE, true),
                Call::Key(8, true),
                Call::Key(8, false),
                Call::Key(SHIFT_KEYCODE, false),
                Call::Flush,
                Call::Key(SHIFT_KEYCODE, true),
                Call::Key(9, true),
                Call::Key(9, false),
                Call::Key(SHIFT_KEYCODE, false),
                Call::Flush,
            ]
        );
    }

    #[test]
    fn other_characters_borrow_a_keycode_and_hand_it_back() {
        let mut x = fake(Some(us_mapping()));
        type_text(&mut x, "ệa日");
        assert_eq!(
            x.calls,
            vec![
                Call::Map(14, 0x0100_1ec7),
                Call::Settle(REMAP_SETTLE_MS),
                Call::Key(14, true),
                Call::Key(14, false),
                Call::Flush,
                Call::Settle(REMAP_SETTLE_MS),
                Call::Key(8, true),
                Call::Key(8, false),
                Call::Flush,
                Call::Map(14, 0x0100_65e5),
                Call::Settle(REMAP_SETTLE_MS),
                Call::Key(14, true),
                Call::Key(14, false),
                Call::Flush,
                Call::Settle(REMAP_SETTLE_MS),
                // Restored exactly once, at the end.
                Call::Map(14, 0),
            ]
        );
    }

    #[test]
    fn an_altgr_only_character_goes_through_the_scratch_keycode() {
        let mut x = fake(Some(us_mapping()));
        type_text(&mut x, "é");
        assert_eq!(x.calls.first(), Some(&Call::Map(14, 0xe9)));
        assert_eq!(x.calls.last(), Some(&Call::Map(14, 0)));
    }

    #[test]
    fn ascii_only_text_never_touches_the_keymap() {
        let mut x = fake(Some(us_mapping()));
        type_text(&mut x, "a a1");
        assert!(x.calls.iter().all(|c| !matches!(c, Call::Map(..) | Call::Settle(_))));
    }

    #[test]
    fn a_full_keymap_drops_non_keymap_characters_and_keeps_the_rest() {
        let mut full = us_mapping();
        for k in full.keysyms.iter_mut() {
            if *k == 0 {
                *k = 0x30;
            }
        }
        let mut x = fake(Some(full));
        type_text(&mut x, "日a");
        assert_eq!(x.calls, vec![Call::Key(8, true), Call::Key(8, false), Call::Flush]);
    }

    /// Keycodes 8..=11: a/A, Return, Tab, empty.
    fn mapping_with_return_and_tab() -> KeyboardMapping {
        KeyboardMapping {
            min_keycode: 8,
            per_code: 2,
            keysyms: vec![0x61, 0x41, XK_RETURN, 0, XK_TAB, 0, 0, 0],
        }
    }

    #[test]
    fn line_breaks_and_tabs_are_the_return_and_tab_keys() {
        assert_eq!(char_keysym('\n'), XK_RETURN);
        assert_eq!(char_keysym('\r'), XK_RETURN);
        assert_eq!(char_keysym('\t'), XK_TAB);
        assert_eq!(char_keysym('a'), 0x61);
        assert_eq!(char_keysym('ệ'), 0x0100_1ec7);

        let mut x = fake(Some(mapping_with_return_and_tab()));
        type_text(&mut x, "a\n\ta");
        assert_eq!(
            x.calls,
            vec![
                Call::Key(8, true),
                Call::Key(8, false),
                Call::Flush,
                Call::Key(9, true),
                Call::Key(9, false),
                Call::Flush,
                Call::Key(10, true),
                Call::Key(10, false),
                Call::Flush,
                Call::Key(8, true),
                Call::Key(8, false),
                Call::Flush,
            ]
        );
    }

    #[test]
    fn a_windows_line_break_is_one_return_and_a_lone_cr_is_one_too() {
        let returns = |text: &str| {
            let mut x = fake(Some(mapping_with_return_and_tab()));
            type_text(&mut x, text);
            x.calls.iter().filter(|c| **c == Call::Key(9, true)).count()
        };
        assert_eq!(returns("a\r\nb\r\n"), 2);
        assert_eq!(returns("a\rb"), 1);
        assert_eq!(returns("\r\r\n"), 2);
    }

    #[test]
    fn a_keymap_without_return_borrows_a_keycode_for_it() {
        let mut x = fake(Some(us_mapping()));
        type_text(&mut x, "\n");
        assert_eq!(x.calls.first(), Some(&Call::Map(14, XK_RETURN)));
        assert_eq!(x.calls.last(), Some(&Call::Map(14, 0)));
    }

    #[test]
    fn no_keymap_types_nothing() {
        let mut x = fake(None);
        type_text(&mut x, "abc日");
        assert!(x.calls.is_empty());
    }
}
