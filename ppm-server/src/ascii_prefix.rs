//! Case-insensitive ASCII prefix test that cannot panic on text.
//!
//! `text[..n].eq_ignore_ascii_case("file:")` panics when byte `n` falls inside a multi-byte character (a Vietnamese
//! letter, an emoji, a CJK name), which user-typed commands, paths, server names and SQL defaults can contain. Comparing
//! the *bytes* has no such boundary: an ASCII prefix can only match ASCII bytes, so a match always ends on a boundary
//! and the rest of the text (`text[prefix.len()..]`) is then safe to slice.

/// Whether `text` starts with `prefix`, ignoring ASCII case. `prefix` must be ASCII.
pub(crate) fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    debug_assert!(prefix.is_ascii());
    text.as_bytes().get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_an_ascii_prefix_in_any_case() {
        assert!(starts_with_ignore_ascii_case("FILE:///c/x", "file:"));
        assert!(starts_with_ignore_ascii_case("$ENV:X=1", "$env:"));
        assert!(starts_with_ignore_ascii_case("ppm-tabs", "PPM"));
        assert!(starts_with_ignore_ascii_case("same", "same"));
        assert!(starts_with_ignore_ascii_case("anything", ""));
    }

    #[test]
    fn a_different_or_longer_prefix_does_not_match() {
        assert!(!starts_with_ignore_ascii_case("file", "file:"));
        assert!(!starts_with_ignore_ascii_case("fil", "file:"));
        assert!(!starts_with_ignore_ascii_case("", "x"));
        assert!(!starts_with_ignore_ascii_case("http://x", "file:"));
    }

    #[test]
    fn a_multibyte_character_across_the_cut_never_panics() {
        // 'ế' is 3 bytes, 'đ' 2 bytes, '😀' 4 bytes, '中' 3 bytes: each one straddles byte 5, 3, 8 or 11.
        for text in ["abcế=1", "abcđ", "tiếng Việt: lệnh", "ab😀cd", "ab中文", "aaaa😀", "<user_info>", "nextval(", "nextvalế", "$env", "\u{1F600}\u{1F600}\u{1F600}"] {
            for prefix in ["file:", "$env:", "ppm", "nextval(", "<user_info>", "file://"] {
                let expected = text.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase());
                assert_eq!(starts_with_ignore_ascii_case(text, prefix), expected, "{text:?} vs {prefix:?}");
            }
        }
    }

    #[test]
    fn the_text_after_a_match_is_safe_to_slice() {
        let text = "file:ếđ😀";
        assert!(starts_with_ignore_ascii_case(text, "file:"));
        assert_eq!(&text["file:".len()..], "ếđ😀");
    }
}
