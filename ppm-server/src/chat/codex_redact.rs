//! TS `codex-redact.ts` (76b70b9d1): what a Codex approval's input is scrubbed and capped to before
//! anything reads it — Smart, its judge, the trace, the card and a remembered rule.
//! Lengths are UTF-16 code units, as JavaScript counts them.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::smart_approval::js_re::WS_CHARS;

const DEFAULT_MAX: usize = 8 * 1024;
/// Past this size a structured value is flattened back into one capped string.
const STRUCTURED_MAX: usize = 64 * 1024;
const MAX_DEPTH: usize = 8;
const MAX_ITEMS: usize = 200;

static PATTERNS: LazyLock<[(Regex, &'static str); 4]> = LazyLock::new(|| {
    let b = r"(?-u:\b)";
    [
        (Regex::new(&format!(r"{b}sk-[A-Za-z0-9_-]{{16,}}{b}")).unwrap(), "sk-***"),
        (Regex::new(&format!(r"{b}gh[pousr]_[A-Za-z0-9]{{20,}}{b}")).unwrap(), "gh_***"),
        (Regex::new(&format!(r"{b}AKIA[0-9A-Z]{{16}}{b}")).unwrap(), "AKIA***"),
        (Regex::new(&format!(r"{b}eyJ[A-Za-z0-9_-]{{10,}}\.[A-Za-z0-9_-]{{10,}}\.[A-Za-z0-9_-]{{10,}}{b}")).unwrap(), "jwt-***"),
    ]
});

/// The text a credential value follows: a key word then one to four quote, space, `:` or `=`.
static KEY_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r#"(?i-u:authorization|api[_-]?key|token|secret|password)["'{WS_CHARS}:=]{{1,4}}\z"#)).unwrap()
});
static SECRET_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i-u:authorization|api[_-]?key|token|secret|password)").unwrap());

fn separator_char(c: char) -> bool {
    matches!(c, '"' | '\'' | ':' | '=' | '\t' | '\n' | '\x0B' | '\x0C' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
}

fn value_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

/// TS `(?<=(?:authorization|…)["'\s:=]{1,4})[A-Za-z0-9._\-]{12,}` with `/gi`: a lookbehind, so the
/// key word may sit inside the value replaced just before it.
fn redact_after_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while i < text.len() {
        // Only a separator can stand right before the value; checking that first keeps a long run linear.
        if !text[..i].chars().next_back().is_some_and(separator_char) {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let run = text[i..].find(|c: char| !value_char(c)).unwrap_or(text.len() - i);
        // A key word ends at most 13 characters and four separators back.
        let start = text[..i].char_indices().rev().nth(16).map_or(0, |(p, _)| p);
        if run >= 12 && KEY_BEFORE.is_match(&text[start..i]) {
            out.push_str(&text[copied..i]);
            out.push_str("***");
            i += run;
            copied = i;
            continue;
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }
    out.push_str(&text[copied..]);
    out
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// The longest prefix of at most `units` UTF-16 units. A pair the cut would split is left out
/// (JavaScript keeps its lone half, which a Rust string cannot hold).
fn utf16_prefix(s: &str, units: usize) -> &str {
    let mut used = 0;
    for (at, c) in s.char_indices() {
        if used + c.len_utf16() > units {
            return &s[..at];
        }
        used += c.len_utf16();
    }
    s
}

/// What follows the first `units` UTF-16 units.
fn utf16_rest(s: &str, units: usize) -> &str {
    let mut used = 0;
    for (at, c) in s.char_indices() {
        if used >= units {
            return &s[at..];
        }
        used += c.len_utf16();
    }
    ""
}

fn redact_truncate_text(text: &str, max: usize) -> String {
    let mut text = text.to_owned();
    for (re, with) in PATTERNS.iter() {
        if re.is_match(&text) {
            text = re.replace_all(&text, *with).into_owned();
        }
    }
    let text = redact_after_keys(&text);
    let len = utf16_len(&text);
    if len > max {
        return format!("{}… [truncated {} chars]", utf16_prefix(&text, max), len - max);
    }
    text
}

/// TS `redactTruncate`: a string as is, anything else as its JSON.
pub(crate) fn redact_truncate(input: &Value, max: usize) -> String {
    match input {
        Value::String(s) => redact_truncate_text(s, max),
        other => redact_truncate_text(&other.to_string(), max),
    }
}

fn walk(value: &Value, depth: usize, max: usize) -> Value {
    match value {
        Value::String(s) => Value::String(redact_truncate_text(s, max)),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        _ if depth >= MAX_DEPTH => Value::String(redact_truncate(value, max)),
        Value::Array(items) => {
            let mut out: Vec<Value> = items.iter().take(MAX_ITEMS).map(|v| walk(v, depth + 1, max)).collect();
            if items.len() > MAX_ITEMS {
                out.push(Value::String(format!("… [{} more]", items.len() - MAX_ITEMS)));
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                let field = match v {
                    // The credential pattern keys on the name before the value, which a field-by-field
                    // walk no longer has in the same string, so it is put back for the check.
                    Value::String(s) if SECRET_KEY.is_match(k) => {
                        let key_units = utf16_len(k);
                        let checked = redact_truncate_text(&format!("{k}={s}"), max + key_units + 1);
                        Value::String(utf16_rest(&checked, key_units + 1).to_owned())
                    }
                    _ => walk(v, depth + 1, max),
                };
                out.insert(k.clone(), field);
            }
            Value::Object(out)
        }
    }
}

/// TS `redactFields`: every string inside a value redacted and capped on its own, its shape kept,
/// unless the result is over 64 K, which flattens the whole input into one capped string.
pub(crate) fn redact_fields(input: &Value) -> Value {
    let result = walk(input, 0, DEFAULT_MAX);
    if utf16_len(&result.to_string()) > STRUCTURED_MAX {
        return Value::String(redact_truncate(input, DEFAULT_MAX));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn credentials_are_masked_as_typescript_masks_them() {
        let sk = format!("sk-{}", "a".repeat(20));
        assert_eq!(redact_truncate_text(&format!("use {sk} now"), DEFAULT_MAX), "use sk-*** now");
        // `\b` is ASCII in JavaScript: a non-ASCII letter before the key is not a word character.
        assert_eq!(redact_truncate_text(&format!("é{sk}"), DEFAULT_MAX), "ésk-***");
        assert_eq!(redact_truncate_text(&format!("x{sk}"), DEFAULT_MAX), format!("x{sk}"));
        assert_eq!(redact_truncate_text(&format!("ghp_{}", "b".repeat(20)), DEFAULT_MAX), "gh_***");
        assert_eq!(redact_truncate_text("AKIAABCDEFGHIJKLMNOP", DEFAULT_MAX), "AKIA***");
        let jwt = format!("eyJ{}.{}.{}", "c".repeat(10), "d".repeat(10), "e".repeat(10));
        assert_eq!(redact_truncate_text(&jwt, DEFAULT_MAX), "jwt-***");
        assert_eq!(redact_truncate_text("TOKEN: abcdefghijkl1", DEFAULT_MAX), "TOKEN: ***");
        assert_eq!(redact_truncate_text("password=short", DEFAULT_MAX), "password=short");
        // A lookbehind: the key word may be the tail of the value just replaced.
        assert_eq!(redact_truncate_text("token=abcdefghijkltoken=zzzzzzzzzzzzzz", DEFAULT_MAX), "token=***=***");
        // Five separators are one too many; `\s` is JavaScript's (U+FEFF yes, U+0085 no).
        assert_eq!(redact_truncate_text("secret:    abcdefghijklmn", DEFAULT_MAX), "secret:    abcdefghijklmn");
        assert_eq!(redact_truncate_text("secret:\u{FEFF}abcdefghijklmn", DEFAULT_MAX), "secret:\u{FEFF}***");
        assert_eq!(redact_truncate_text("secret:\u{85}abcdefghijklmn", DEFAULT_MAX), "secret:\u{85}abcdefghijklmn");
        // Case folding is ASCII only: the Kelvin sign is not a `k`.
        assert_eq!(redact_truncate_text("to\u{212A}en=abcdefghijklmn", DEFAULT_MAX), "to\u{212A}en=abcdefghijklmn");
    }

    #[test]
    fn long_text_is_cut_in_utf16_units() {
        let text = "a".repeat(8193);
        assert_eq!(redact_truncate_text(&text, DEFAULT_MAX), format!("{}… [truncated 1 chars]", "a".repeat(8192)));
        let wide = format!("{}😀😀", "a".repeat(8191));
        // 8191 + 4 units: the cut splits the first pair, which is left out; the count is JavaScript's.
        assert_eq!(redact_truncate_text(&wide, DEFAULT_MAX), format!("{}… [truncated 3 chars]", "a".repeat(8191)));
    }

    #[test]
    fn fields_keep_their_shape_and_secret_named_keys_are_checked_with_their_name() {
        let input = json!({"command": "curl -H 'Authorization: Bearer abcdefghijklmnop'", "cwd": "/p", "token": "abcdefghijklmnop", "n": 3, "list": [1, "x"]});
        assert_eq!(
            redact_fields(&input),
            json!({"command": "curl -H 'Authorization: Bearer abcdefghijklmnop'", "cwd": "/p", "token": "***", "n": 3, "list": [1, "x"]})
        );
        let many: Vec<Value> = (0..203).map(|i| json!(i)).collect();
        let out = redact_fields(&json!({"files": many}));
        assert_eq!(out["files"].as_array().unwrap().len(), 201);
        assert_eq!(out["files"][200], json!("… [3 more]"));
        let deep = json!({"a":{"b":{"c":{"d":{"e":{"f":{"g":{"h":{"i":1}}}}}}}}});
        assert_eq!(redact_fields(&deep)["a"]["b"]["c"]["d"]["e"]["f"]["g"]["h"], json!("{\"i\":1}"));
    }

    #[test]
    fn a_result_past_64k_is_flattened_into_one_capped_string() {
        let files: Vec<Value> = (0..20).map(|i| json!(format!("{i}{}", "f".repeat(4000)))).collect();
        let out = redact_fields(&json!({"files": files}));
        let text = out.as_str().expect("flattened");
        assert!(text.starts_with("{\"files\":[\"0fff"));
        assert!(text.ends_with(" chars]"));
    }
}
