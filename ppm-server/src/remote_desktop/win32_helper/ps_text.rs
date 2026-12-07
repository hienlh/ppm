//! Text PPM hands to an elevated or SYSTEM PowerShell (`powershell-text.ts`), and the JSON it reads
//! back (`helper-json.ts`). Every value that reaches such a script goes through one of these.

use base64::Engine;
use serde_json::Value;

/// A PowerShell single-quoted literal. PowerShell also treats U+2018–U+201B as single quotes, so they
/// are doubled too.
pub(crate) fn ps_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        out.push(c);
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// `-EncodedCommand` takes base64 of the UTF-16LE script.
pub(crate) fn encode_powershell(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A local or domain account SID (`S-1-5-21-a-b-c-rid`). Built-in and service accounts are refused.
pub(crate) fn is_user_sid(sid: &str) -> bool {
    let Some(rest) = sid.strip_prefix("S-1-5-21") else { return false };
    let Some(rest) = rest.strip_prefix('-') else { return false };
    let parts: Vec<&str> = rest.split('-').collect();
    parts.len() == 4 && parts.iter().all(|p| (1..=10).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

/// `whoami /user /fo csv /nh` → the SID, or None. Output is `"host\user","S-1-5-…"`.
pub(crate) fn parse_whoami_user_csv(output: &str) -> Option<String> {
    let line = output.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l).trim()).find(|l| !l.is_empty())?;
    let re = regex::Regex::new(r#""((?:[^"]|"")*)""#).expect("static regex");
    let sid = re.captures_iter(line).last().map(|c| c[1].replace("\"\"", "\"")).unwrap_or_default();
    is_user_sid(&sid).then_some(sid)
}

/// Scripts written to disk for Windows PowerShell 5.1 must be ASCII.
pub(crate) fn is_ascii(text: &str) -> bool {
    text.is_ascii()
}

/// JSON written by PowerShell: tolerant of a UTF-8 BOM and of a missing or half-written file.
pub(crate) fn parse_json(text: Option<&str>) -> Option<Value> {
    let text = text.filter(|t| !t.is_empty())?;
    serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()
}
