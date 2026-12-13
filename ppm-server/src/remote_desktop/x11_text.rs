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

    for ch in text.chars() {
        let keysym = unicode_keysym(ch as u32);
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

    #[test]
    fn no_keymap_types_nothing() {
        let mut x = fake(None);
        type_text(&mut x, "abc日");
        assert!(x.calls.is_empty());
    }
}
