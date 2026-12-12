//! The part of an answer that can be read aloud, by rule (TS `voice-reply/spoken-text-strip.ts`): no code blocks,
//! tables, links' targets, file paths, tool lines, `<ppm-…>` blocks or the "Hiểu là: …" line, and Markdown marks
//! removed. JavaScript's `\w` is ASCII, `\s` Unicode; the patterns TS writes with lookbehind or a backreference are
//! done by hand here, since the `regex` crate has neither.
use regex::Regex;
use std::sync::LazyLock;

/// An answer this short, with nothing a voice would misread, is read as it is (no Haiku call).
pub const DIRECT_READ_MAX_CHARS: usize = 350;

fn js_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}
fn js_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}
re!(FENCE_BACKTICK, r"(?s)```.*?(```|$)");
re!(FENCE_TILDE, r"(?s)~~~.*?(~~~|$)");
re!(TABLE_ROW, r"^\|.*\|$");
re!(TABLE_RULE, r"^[|:\-\s]+$");
re!(HRULE, r"^(-{3,}|\*{3,}|_{3,})$");
re!(HEADING, r"^#{1,6}\s+");
re!(QUOTE, r"^>\s?");
re!(BULLET, r"^([-*+]|\d+[.)])\s+");
re!(IMAGE, r"!\[[^\]]*\]\([^)]*\)");
re!(LINK, r"\[([^\]]+)\]\([^)]*\)");
re!(URL, r"<?https?://[^\s>)]+>?");
re!(INLINE_CODE, r"`([^`]*)`");
re!(FILE_PATH, r"(^|\s)(?:[A-Za-z]:\\|~/|\.{0,2}/)\S*");
re!(HTML_TAG, r"(?i)</?[a-z][^>]*>");
re!(SPACES, r"[ \t]+");
re!(AROUND_NL, r" *\n *");
re!(MANY_NL, r"\n{3,}");
re!(PATH_EXT, r"(?i)\.(ts|tsx|js|json|md|sh|ps1|py|yml|yaml)$");
re!(DIGIT, r"\d");
re!(ACRONYM, r"\b[A-Z]{2,}\b");
re!(VIETNAMESE, r"(?i)[ăđơưạảấầẩẫậắằẳẵặẹẻẽếềểễệỉịọỏốồổỗộớờởỡợụủứừửữựỳỵỷỹ]");

/// `<(ppm-[a-z0-9-]+)[^>]*>[\s\S]*?</\1>` (case-insensitive) replaced by a space: the backreference by hand.
fn drop_ppm_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let lower = text.to_ascii_lowercase();
    let mut at = 0;
    while let Some(rel) = lower[at..].find("<ppm-") {
        let start = at + rel;
        let name_end = lower[start + 1..].find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')).map(|i| start + 1 + i);
        let closed = name_end.and_then(|ne| {
            let name = &lower[start + 1..ne];
            let gt = lower[ne..].find('>').map(|i| ne + i)?;
            let close = format!("</{name}>");
            lower[gt + 1..].find(&close).map(|i| gt + 1 + i + close.len())
        });
        match closed {
            Some(end) => {
                out.push_str(&text[at..start]);
                out.push(' ');
                at = end;
            }
            None => {
                out.push_str(&text[at..start + 1]);
                at = start + 1;
            }
        }
    }
    out.push_str(&text[at..]);
    out
}

/// `\*\*|__|(?<!\w)[*_](?!\s)|(?<!\s)[*_](?!\w)|~~` removed, the lookarounds judged on the original text.
fn drop_emphasis(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if (c == '*' && next == Some('*')) || (c == '_' && next == Some('_')) {
            i += 2;
            continue;
        }
        if c == '*' || c == '_' {
            let prev = i.checked_sub(1).map(|p| chars[p]);
            let open = !prev.is_some_and(js_word) && !next.is_some_and(js_space);
            let close = !prev.is_some_and(js_space) && !next.is_some_and(js_word);
            if open || close {
                i += 1;
                continue;
            }
        }
        if c == '~' && next == Some('~') {
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn looks_like_path(code: &str) -> bool {
    (code.contains(['/', '\\']) && !code.chars().any(js_space)) || PATH_EXT.is_match(code)
}

pub fn strip_for_speech(markdown: &str) -> String {
    let mut text = markdown.replace("\r\n", "\n").replace('\r', "\n");
    // The line the AI opens a voice answer with ("Hiểu là: BPM → PPM") is for the chat, not the ear.
    if let Some((_, rest)) = crate::speech::voice_understood::split_understood_line(&text, true) {
        text = rest;
    }
    let text = drop_ppm_blocks(&text);
    let text = FENCE_BACKTICK.replace_all(&text, " ");
    let text = FENCE_TILDE.replace_all(&text, " ");
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.trim_matches(js_space);
        if line.is_empty() {
            lines.push(String::new());
            continue;
        }
        if TABLE_ROW.is_match(line) || (TABLE_RULE.is_match(line) && line.contains('-')) || line.starts_with('🔧') || HRULE.is_match(line) {
            continue;
        }
        let l = HEADING.replace(line, "");
        let l = QUOTE.replace(&l, "");
        lines.push(BULLET.replace(&l, "").into_owned());
    }
    let s = lines.join("\n");
    let s = IMAGE.replace_all(&s, " ");
    let s = LINK.replace_all(&s, "$1");
    let s = URL.replace_all(&s, " ");
    let s = INLINE_CODE.replace_all(&s, |c: &regex::Captures| if looks_like_path(&c[1]) { " ".to_owned() } else { c[1].to_owned() });
    let s = FILE_PATH.replace_all(&s, " ");
    let s = drop_emphasis(&s);
    let s = HTML_TAG.replace_all(&s, " ");
    let s = SPACES.replace_all(&s, " ");
    let s = AROUND_NL.replace_all(&s, "\n");
    let s = MANY_NL.replace_all(&s, "\n\n");
    s.trim_matches(js_space).to_owned()
}

/// Short, and nothing a voice model reads wrong: no digits ("0.26.39" came out as noise), no acronyms ("PPM").
pub fn readable_as_is(stripped: &str) -> bool {
    !stripped.is_empty() && stripped.encode_utf16().count() <= DIRECT_READ_MAX_CHARS && !DIGIT.is_match(stripped) && !ACRONYM.is_match(stripped)
}

/// Lines flattened to one: `\s*\n+\s*` → a space.
pub fn flatten(text: &str) -> String {
    static NL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*\n+\s*").unwrap());
    NL.replace_all(text, " ").into_owned()
}

/// The opening sentences, up to about `max_chars` (UTF-16 units, as TS counts): read when Haiku cannot summarize.
pub fn leading_sentences(text: &str, max_chars: usize) -> String {
    let flat = flatten(text).trim_matches(js_space).to_owned();
    let units: Vec<u16> = flat.encode_utf16().collect();
    if units.len() <= max_chars {
        return flat;
    }
    let cut = String::from_utf16_lossy(&units[..max_chars]);
    let cu: Vec<u16> = cut.encode_utf16().collect();
    let find_last = |pat: &str| -> Option<usize> {
        let p: Vec<u16> = pat.encode_utf16().collect();
        (0..=cu.len().saturating_sub(p.len())).rev().find(|&i| cu[i..].starts_with(&p))
    };
    let end = [". ", "? ", "! ", "。"].iter().filter_map(|p| find_last(p)).max();
    if let Some(e) = end.filter(|e| *e as f64 > max_chars as f64 * 0.4) {
        return String::from_utf16_lossy(&cu[..e + 1]).trim_matches(js_space).to_owned();
    }
    let space = find_last(" ").filter(|s| *s > 0).unwrap_or(max_chars);
    String::from_utf16_lossy(&cu[..space.min(cu.len())]).trim_matches(js_space).to_owned()
}

/// Vietnamese letters with marks no other Latin-script language uses: a hint when nothing else is known.
pub fn looks_vietnamese(text: &str) -> bool {
    VIETNAMESE.is_match(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Inputs and outputs of TS's own `stripForSpeech` (Bun, 12/12/2026).
    #[test]
    fn strips_as_ts_does() {
        let b = '\\';
        let cases: [(String, &str); 6] = [
            ("Hiểu là: BPM → PPM\nDạ em **đã xong** rồi nhé.".into(), "Dạ em đã xong rồi nhé."),
            (format!("# Title\n\nSome *emphasis* and _under_ and snake_case_name and 2*3 = 6.\n\n```ts\nconst x = 1;\n```\nSee [the docs](https://x.y/z) and https://a.b/c.\n| a | b |\n|---|---|\n| 1 | 2 |\n---\n> quoted line\n- item one\n1. item two\n🔧 Bash ls\nFile `src/a.ts` and `npm test` at C:{b}Users{b}x ok ~/foo ./bar.\n<ppm-card-context-v1 id=\"1\">secret</ppm-card-context-v1>tail <b>bold</b> ~~gone~~"),
             "Title\n\nSome emphasis and under and snake_case_name and 2*3 = 6.\n\nSee the docs and\nquoted line\nitem one\nitem two\nFile and npm test at ok\ntail bold gone"),
            ("a  b\t\tc\n\n\n\nd".into(), "a b c\n\nd"),
            ("Open ~~~\nfenced\n~~~ after".into(), "Open after"),
            ("![img](x.png) end".into(), "end"),
            ("*lead* x* *y z_ _w".into(), "lead x y z w"),
        ];
        for (input, want) in &cases {
            assert_eq!(strip_for_speech(input), *want, "{input:?}");
        }
    }

    #[test]
    fn short_plain_text_is_read_as_it_is_and_long_text_is_cut_at_a_sentence() {
        assert!(readable_as_is("Dạ em xong rồi."));
        assert!(!readable_as_is("PPM 2"));
        let long = format!("One. Two two two. {}", "x ".repeat(300));
        assert_eq!(leading_sentences(&long, 400), format!("One. Two two two. {}", "x ".repeat(190).trim_end()));
        assert!(looks_vietnamese("đã") && !looks_vietnamese("hello"));
    }
}
