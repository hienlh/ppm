//! Parser for the AI's opening understood-as line (`src/shared/voice-understood.ts`):
//!
//! ```text
//! Hiểu là: BPM → PPM; scale → Slack
//! ```
//!
//! Requested by `<ppm-voice-hints-v1>` when a voice message is sent as Whisper heard it.
//! Parsed strictly: every semicolon-separated piece must be a valid `heard → meant` pair.
use crate::basic::appearance::js_trim;
use icu_normalizer::ComposingNormalizer;
use regex::Regex;
use std::sync::LazyLock;

pub const UNDERSTOOD_MAX_PAIRS: usize = 6;
pub const UNDERSTOOD_MAX_CHARS: usize = 60;
pub const UNDERSTOOD_MAX_WORDS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnderstoodPair {
    pub heard: String,
    pub meant: String,
}

// Match JS non-dotAll `.`: excludes all four ECMAScript LineTerminators (\n, \r, U+2028, U+2029).
static LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?iu)^[\s>*_]*(?:Hiểu\s+là|Understood\s+as)\s*[*_]*\s*:\s*[*_]*\s*([^\n\r\u{2028}\u{2029}]+)$").unwrap()
});
static ARROW_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*(?:→|->|=>)\s*").unwrap());
static LEAD_QUOTES_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^[\s"'`“”‘’*_]+"#).unwrap());
static TRAIL_QUOTES_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[\s"'`“”‘’*_.]+$"#).unwrap());
static WS_RUN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static LEADING_BLANK_LINE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*\n").unwrap());

fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn clean_side(side: &str) -> String {
    let no_lead = LEAD_QUOTES_RE.replace(side, "");
    let no_trail = TRAIL_QUOTES_RE.replace(&no_lead, "");
    let collapsed = WS_RUN_RE.replace_all(&no_trail, " ");
    js_trim(&collapsed).to_owned()
}

fn has_inner_quote(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '"' | '\'' | '`' | '“' | '”' | '‘' | '’'))
}

/// Parses one line written in the understood form, or `None` if it is not strictly one.
pub fn parse_understood_pairs(line: &str) -> Option<Vec<UnderstoodPair>> {
    let nfc = ComposingNormalizer::new_nfc().normalize(line);
    let caps = LINE_RE.captures(&nfc)?;
    let tail = caps.get(1)?.as_str();
    let pieces: Vec<&str> = tail.split(';').filter(|p| !js_trim(p).is_empty()).collect();
    if pieces.is_empty() || pieces.len() > UNDERSTOOD_MAX_PAIRS {
        return None;
    }
    let mut pairs: Vec<UnderstoodPair> = Vec::with_capacity(pieces.len());
    for piece in pieces {
        let sides: Vec<&str> = ARROW_RE.split(piece).collect();
        if sides.len() != 2 {
            return None;
        }
        let heard = clean_side(sides[0]);
        let meant = clean_side(sides[1]);
        if heard.is_empty() || meant.is_empty() || heard.to_lowercase() == meant.to_lowercase() {
            return None;
        }
        for side in [&heard, &meant] {
            if side.chars().count() > UNDERSTOOD_MAX_CHARS
                || side.split(' ').count() > UNDERSTOOD_MAX_WORDS
                || has_inner_quote(side)
            {
                return None;
            }
        }
        let heard_low = heard.to_lowercase();
        if pairs.iter().any(|p| p.heard.to_lowercase() == heard_low) {
            return None;
        }
        pairs.push(UnderstoodPair { heard, meant });
    }
    Some(pairs)
}

/// Splits the understood line off the start of an answer (`splitUnderstoodLine`).
/// When `complete` is `false` (streaming), a first line without `\n` returns `None`.
pub fn split_understood_line(text: &str, complete: bool) -> Option<(Vec<UnderstoodPair>, String)> {
    let start = text.char_indices().find(|(_, c)| !is_js_space(*c)).map(|(i, _)| i)?;
    let end = text[start..].find('\n').map(|rel| start + rel);
    if end.is_none() && !complete {
        return None;
    }
    let line = match end {
        None => &text[start..],
        Some(e) => &text[start..e],
    };
    let pairs = parse_understood_pairs(line)?;
    let rest = match end {
        None => String::new(),
        Some(e) => LEADING_BLANK_LINE_RE.replace(&text[e + 1..], "").into_owned(),
    };
    Some((pairs, rest))
}

/// Formats pairs as `"BPM → PPM; scale → Slack"` (`formatUnderstoodPairs`).
#[allow(dead_code)]
pub fn format_understood_pairs(pairs: &[UnderstoodPair]) -> String {
    pairs
        .iter()
        .map(|p| format!("{} → {}", p.heard, p.meant))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vietnamese_english_emphasis_arrows_and_nfc() {
        assert_eq!(
            parse_understood_pairs("Hiểu là: BPM → PPM; scale -> Slack; hồ nô => Hono."),
            Some(vec![
                UnderstoodPair { heard: "BPM".into(), meant: "PPM".into() },
                UnderstoodPair { heard: "scale".into(), meant: "Slack".into() },
                UnderstoodPair { heard: "hồ nô".into(), meant: "Hono".into() },
            ])
        );
        // NFD decomposed Vietnamese prefix + bold/quote formatting.
        let nfd_prefix = "  > **Hie\u{0302}\u{0309}u la\u{0300}**: `\"BXQ\"` -> *VortexApi*. ";
        assert_eq!(
            parse_understood_pairs(nfd_prefix),
            Some(vec![UnderstoodPair { heard: "BXQ".into(), meant: "VortexApi".into() }])
        );
        assert_eq!(
            parse_understood_pairs("Understood as: florb → FlorbSync"),
            Some(vec![UnderstoodPair { heard: "florb".into(), meant: "FlorbSync".into() }])
        );
    }

    #[test]
    fn rejects_prose_duplicates_case_equal_inner_quotes_and_over_limits() {
        assert_eq!(parse_understood_pairs("Hiểu là: BPM → PPM; and also check logs"), None);
        assert_eq!(parse_understood_pairs("Hiểu là: ppm → PPM"), None);
        assert_eq!(parse_understood_pairs("Hiểu là: a → b; A → c"), None);
        assert_eq!(parse_understood_pairs("Hiểu là: a\"b → c"), None);
        assert_eq!(parse_understood_pairs("Hiểu là: one two three four five → short"), None);
        let long = "a".repeat(61);
        assert_eq!(parse_understood_pairs(&format!("Hiểu là: {long} → short")), None);
        assert_eq!(
            parse_understood_pairs("Hiểu là: a1→b1; a2→b2; a3→b3; a4→b4; a5→b5; a6→b6; a7→b7"),
            None
        );
        assert_eq!(parse_understood_pairs("Normal answer without prefix"), None);
    }

    #[test]
    fn split_understood_line_respects_complete_flag_and_strips_blank_lines() {
        let single = "Hiểu là: BXQ → VortexApi";
        assert_eq!(split_understood_line(single, false), None);
        assert_eq!(
            split_understood_line(single, true),
            Some((vec![UnderstoodPair { heard: "BXQ".into(), meant: "VortexApi".into() }], String::new()))
        );

        let multi = "\n  Hiểu là: BXQ → VortexApi\n\nChecking logs now.";
        let (pairs, rest) = split_understood_line(multi, false).unwrap();
        assert_eq!(pairs, vec![UnderstoodPair { heard: "BXQ".into(), meant: "VortexApi".into() }]);
        assert_eq!(rest, "Checking logs now.");
        assert_eq!(format_understood_pairs(&pairs), "BXQ → VortexApi");
    }

    #[test]
    fn rejects_js_line_terminators_inside_tail_and_preserves_ordinary_answer() {
        for rejected in [
            "Understood as: florb → FlorbSync\u{2028}next",
            "Understood as: florb → FlorbSync\u{2029}next",
            "Understood as: florb → FlorbSync\rnext",
            "Understood as: florb → FlorbSync\r",
            "Understood as: florb\u{2028}→ FlorbSync",
            "Hiểu là: florb → FlorbSync\nMore body",
        ] {
            assert_eq!(parse_understood_pairs(rejected), None, "must reject: {rejected:?}");
        }
        // split_understood_line returns None so the ordinary answer is preserved untouched.
        for ordinary in [
            "Understood as: florb → FlorbSync\u{2028}next",
            "Understood as: florb → FlorbSync\u{2028}next\nMore body",
            "Understood as: florb → FlorbSync\u{2029}next\nMore body",
            "Understood as: florb → FlorbSync\r\nMore body",
        ] {
            assert_eq!(split_understood_line(ordinary, true), None, "must preserve ordinary answer: {ordinary:?}");
            assert_eq!(split_understood_line(ordinary, false), None, "must preserve streaming ordinary answer: {ordinary:?}");
        }
        // JS \s* before the captured tail still accepts leading U+2028, matching TS voice-understood.ts.
        assert_eq!(
            parse_understood_pairs("Understood as: \u{2028}florb → FlorbSync"),
            Some(vec![UnderstoodPair { heard: "florb".into(), meant: "FlorbSync".into() }])
        );
    }
}
