//! A record's fingerprint (`log-fingerprint.ts`): its area, tag and level bucket plus its message with everything that varies
//! between two copies of the same event taken out, so 48 copies of one warning share one.
use super::{
    index::{Entry, LEVELS, SOURCES},
    jsutil::js_slice,
    redact::WS,
};
use regex::Regex;
use std::sync::LazyLock;

const B: &str = r"(?-u:\b)";

static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let rules: Vec<(String, &'static str)> = vec![
        (format!(r"(?i){B}[0-9a-f]{{8}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{12}}{B}"), "<id>"),
        (format!(r"{B}(?:toolu|msg|req|call|srvtoolu)_[A-Za-z0-9]+"), "<id>"),
        (format!(r#"https?://[^{WS}"'<>)]+"#), "<url>"),
        (r"(?:~|/)[A-Za-z0-9_.@-]+(?:/[A-Za-z0-9_.@-]+)+".to_string(), "<path>"),
        (r#""(?:[^"\\]|\\.)*""#.to_string(), "\"…\""),
        (r"'(?:[^'\\]|\\.)*'".to_string(), "'…'"),
        (format!(r"(?i){B}[0-9a-f]{{12,}}{B}"), "<hex>"),
        (format!(r"(?i){B}[0-9]+(?:[.,:][0-9]+)*(?:ms|s|m|h|kb|mb|gb|k|%|x)?{B}"), "<n>"),
        // What is left with a digit in it is an id or a counter: account `a1`, worker `w3`, port `:8081`.
        (format!(r"{B}[A-Za-z_]*[0-9][A-Za-z0-9_]*{B}"), "<n>"),
        (format!(r"[{WS}]+"), " "),
    ];
    rules.into_iter().map(|(p, to)| (Regex::new(&p).unwrap_or_else(|e| panic!("{p}: {e}")), to)).collect()
});

pub fn normalize_log_message(msg: &str) -> String {
    let mut out = msg.to_string();
    for (re, to) in RULES.iter() {
        out = re.replace_all(&out, *to).into_owned();
    }
    js_slice(crate::basic::appearance::js_trim(&out), 240)
}

/// `fatal` is counted as an error.
pub fn level_bucket(lv: u8) -> &'static str {
    match LEVELS[lv as usize] {
        "fatal" => "error",
        other => other,
    }
}

pub fn log_fingerprint(e: &Entry) -> String {
    format!("{}|{}|{}|{}", SOURCES[e.src as usize], e.tag, level_bucket(e.lv), normalize_log_message(&e.msg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_varies_between_copies_is_taken_out() {
        assert_eq!(normalize_log_message("account a1 retry 3 of 5 after 1.5s"), "account <n> retry <n> of <n> after <n>");
        assert_eq!(normalize_log_message("open /home/x/p/file.ts failed for \"abc\" at https://h/x?y=1"), "open <path> failed for \"…\" at <url>");
        assert_eq!(normalize_log_message("req_01ABC and 53952680-0b07-4a1c-8d3e-111111111111 and deadbeefdeadbeef"), "<id> and <id> and <hex>");
        assert_eq!(normalize_log_message("   spaced    out  "), "spaced out");
    }
}
