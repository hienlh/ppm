//! The normal form of an output line (TS `transcript-line-normalizer.ts`), so a child that prints the same thing again
//! and again — a wait loop logging "memory 86% committed; waiting" every five minutes — is seen as making no progress,
//! while any genuinely new line is. Lower-cased; ANSI codes stripped; timestamps become `<t>`, long hex runs `<h>`,
//! numbers and percentages `#`; whitespace collapsed. Empty lines and lines of only punctuation or symbols (spinners,
//! rules) have no normal form at all.
//!
//! The patterns are the reference's, spelled for the `regex` crate: JavaScript's `\b` and `\d` are ASCII
//! (`(?-u:\b)`, `[0-9]`), and the long-hex lookahead ("holding at least one digit") is checked on the match.
use regex::Regex;
use std::sync::LazyLock;

static ANSI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]").unwrap());
// 2026-11-16T02:37:11.123Z, 2026-11-16 02:37:11, 2026-11-16, 02:37:11, 02:37 (with optional zone). Matched on the
// lower-cased line, as the reference does.
static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?-u:\b)[0-9]{4}-[0-9]{2}-[0-9]{2}(?:[t ][0-9]{1,2}:[0-9]{2}(?::[0-9]{2}(?:[.,][0-9]+)?)?(?:z|[+-][0-9]{2}:?[0-9]{2})?)?",
        r"|(?-u:\b)[0-9]{1,2}:[0-9]{2}(?::[0-9]{2}(?:[.,][0-9]+)?)?(?:\s?[ap]m)?(?-u:\b)"
    ))
    .unwrap()
});
// A run of 8+ hex digits; it becomes `<h>` only when it holds at least one digit (hashes, ids, addresses).
static LONG_HEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b)[0-9a-f]{8,}(?-u:\b)").unwrap());
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[+-]?[0-9]+(?:[.,][0-9]+)*%?").unwrap());
static PUNCT_ONLY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{P}\p{S}\s]*$").unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

/// Longest normal form kept (UTF-16 units, as the reference counts); anything after is cut.
pub(crate) const MAX_FORM_CHARS: usize = 200;

pub(crate) fn strip_ansi(line: &str) -> String {
    ANSI.replace_all(line, "").into_owned()
}

/// The first `max` UTF-16 units of `text` (`String.prototype.slice(0, max)`), never splitting a character.
pub(crate) fn utf16_prefix(text: &str, max: usize) -> &str {
    let mut used = 0;
    for (i, c) in text.char_indices() {
        used += c.len_utf16();
        if used > max {
            return &text[..i];
        }
    }
    text
}

/// The line's normal form, or `None` when it carries nothing (empty, punctuation or symbols only).
pub(crate) fn normalize_line(raw: &str) -> Option<String> {
    let stripped = strip_ansi(raw);
    let line = stripped.trim();
    if line.is_empty() || PUNCT_ONLY.is_match(line) {
        return None;
    }
    let lower = line.to_lowercase();
    let form = TIMESTAMP.replace_all(&lower, "<t>");
    let form = LONG_HEX.replace_all(&form, |c: &regex::Captures| {
        let run = &c[0];
        if run.bytes().any(|b| b.is_ascii_digit()) { "<h>".to_owned() } else { run.to_owned() }
    });
    let form = NUMBER.replace_all(&form, "#");
    let form = SPACES.replace_all(&form, " ");
    let form = form.trim();
    (!form.is_empty()).then(|| utf16_prefix(form, MAX_FORM_CHARS).to_owned())
}

/// Splits text into lines on `\n` and `\r` (a progress bar redrawn with `\r` is many lines).
pub(crate) fn split_lines(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                out.push(&text[start..i]);
                i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
                start = i;
            }
            b'\n' => {
                out.push(&text[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    out.push(&text[start..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `transcript-line-normalizer.test.ts`.
    #[test]
    fn a_line_said_again_with_new_numbers_has_the_same_form() {
        let a = normalize_line("2026-11-16T02:37:11.123Z memory 86% committed; waiting").unwrap();
        let b = normalize_line("2026-11-16T02:42:11.456Z memory 91% committed; waiting").unwrap();
        assert_eq!(a, b);
        assert_eq!(a, "<t> memory # committed; waiting");
        assert_eq!(normalize_line("\x1b[32mBuild 12 OK\x1b[0m at 02:37:11").unwrap(), "build # ok at <t>");
        assert_eq!(normalize_line("commit 3f2a9c1d0b8e and deadbeefcafe").unwrap(), "commit <h> and deadbeefcafe");
        assert_eq!(normalize_line("took 1,234.5 ms (+12%)").unwrap(), "took # ms (#)");
        assert_eq!(normalize_line("at 10:30 pm, then"), Some("at <t>, then".into()));
    }

    #[test]
    fn only_a_real_word_boundary_starts_a_time_or_a_hash() {
        // JavaScript's \b is ASCII: "x12:30" has no boundary before the 1, so only the digits turn into `#`.
        assert_eq!(normalize_line("x12:30").unwrap(), "x#:#");
        // A letter outside ASCII is not a word character there: a boundary does stand before the 1.
        assert_eq!(normalize_line("đ12:30").unwrap(), "đ<t>");
        assert_eq!(normalize_line("id_0123456789abcdef").unwrap(), "id_#abcdef");
    }

    #[test]
    fn empty_and_symbol_only_lines_carry_nothing() {
        for line in ["", "   ", "⠋", "-----", "|/-\\", "\x1b[2K\r"] {
            assert_eq!(normalize_line(line), None, "{line:?}");
        }
        let long = "word ".repeat(100);
        assert_eq!(normalize_line(&long).unwrap().encode_utf16().count(), MAX_FORM_CHARS);
    }

    #[test]
    fn carriage_returns_split_like_new_lines() {
        assert_eq!(split_lines("a\r\nb\rc\nd"), ["a", "b", "c", "d"]);
        assert_eq!(split_lines("a\n"), ["a", ""]);
        assert_eq!(split_lines(""), [""]);
    }
}
