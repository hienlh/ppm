//! A path a cmdlet is given, turned into the text the file system provider receives and judged by
//! the same rule as every other read (`judge_read_path`). Port of `powershell-path-arguments.ts`.
//!
//! Only text PPM can spell out exactly is accepted: a literal, or a double-quoted string whose only
//! variables are folder-valued `$env:` names, filled in from the environment the command runs with.

use super::{
    ast::{is_false, is_node, list, node_type, str_prop, variable_path},
    scope::{is_readable_env, PsScope, Refusal},
};
use crate::assistant::readonly_shell::{judge_read_path, ShellVerdict};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static ENV_REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\$\{env:([^}]*)\}|\$env:([A-Za-z0-9_]+)").expect("valid env reference regex"));

/// The literal text of a double-quoted path with its `$env:` folders filled in, or why not.
fn expand_env_path(n: &Value, s: &PsScope<'_>) -> Result<String, String> {
    let (Some(value), Some(nested)) = (str_prop(n, "Value"), list(n, "NestedExpressions")) else {
        return Err("a path PPM cannot read".into());
    };
    let mut names: Vec<&str> = Vec::new();
    for expr in nested {
        let path = if is_node(expr) && node_type(expr) == "VariableExpressionAst" && is_false(expr, "Splatted") {
            variable_path(expr)
        } else {
            None
        };
        let (drive, name) = match path.filter(|p| p.is_drive_qualified) {
            Some(p) => {
                let mut parts = p.user_path.split(':');
                (parts.next().unwrap_or(""), parts.next().unwrap_or(""))
            }
            None => ("", ""),
        };
        if drive.to_lowercase() != "env" || !is_readable_env(name) {
            return Err("a path built from something other than a folder's environment variable".into());
        }
        names.push(name);
    }
    if !s.env_given {
        return Err("a path built from the environment, which PPM was not given".into());
    }
    let env = &s.ctx.places.env;
    // `Value` is the string after escapes are processed, so `` `$env:X `` reads as a reference here
    // too; requiring one reference per nested variable, in order, refuses exactly that case.
    let mut found: Vec<String> = Vec::new();
    let mut missing: Option<String> = None;
    let text = ENV_REFERENCE.replace_all(value, |caps: &regex::Captures<'_>| {
        let name = caps.get(1).or_else(|| caps.get(2)).map(|m| m.as_str()).unwrap_or("");
        found.push(name.to_owned());
        let entry = env.iter().find(|(key, _)| key.to_lowercase() == name.to_lowercase()).map(|(_, v)| v.as_str());
        if entry.is_none_or(str::is_empty) {
            missing = Some(name.to_owned());
        }
        entry.unwrap_or("").to_owned()
    });
    if found.len() != names.len() || found.iter().zip(&names).any(|(f, n)| f.to_lowercase() != n.to_lowercase()) {
        return Err("a path whose text does not match the variables PowerShell expands in it".into());
    }
    if let Some(missing) = missing {
        return Err(format!("$env:{missing} is not set in the command's environment"));
    }
    if text.contains('$') {
        return Err("a path with a variable PPM does not expand".into());
    }
    Ok(text.into_owned())
}

/// Every path text a parameter value stands for: one literal, one expanded string or a list of them.
pub(crate) fn path_texts(n: &Value, s: &PsScope<'_>) -> Result<Vec<String>, String> {
    let items: &[Value] = if node_type(n) == "ArrayLiteralAst" {
        list(n, "Elements").ok_or("a path list PPM cannot read")?
    } else {
        std::slice::from_ref(n)
    };
    let mut texts = Vec::new();
    for item in items {
        if !is_node(item) {
            return Err("a path PPM cannot read".into());
        }
        match node_type(item) {
            "StringConstantExpressionAst" => texts.push(str_prop(item, "Value").ok_or("a path PPM cannot read")?.to_owned()),
            "ExpandableStringExpressionAst" => texts.push(expand_env_path(item, s)?),
            _ => return Err("a path computed by an expression PPM cannot spell out".into()),
        }
    }
    Ok(texts)
}

/// Whether `text` holds `ch` at a JavaScript (UTF-16) index of `from` or later, as `indexOf` counts.
fn has_char_from(text: &str, ch: char, from: usize) -> bool {
    let mut offset = 0usize;
    for c in text.chars() {
        if c == ch && offset >= from {
            return true;
        }
        offset += c.len_utf16();
    }
    false
}

/// `/^[^\\/:]{2,}:/`: two or more characters that are no separator or colon, then a colon.
fn names_another_drive(text: &str) -> bool {
    let end = text.find(['\\', '/', ':']).unwrap_or(text.len());
    text[end..].starts_with(':') && text[..end].encode_utf16().count() >= 2
}

/// Text the file system provider would read as something other than a plain path: another
/// provider's drive (`Env:`, `HKLM:`, `Cert:`), a provider-qualified path, a network path, an NTFS
/// stream, an 8.3 short name, an escape, or — for `-Path` — a wildcard that could match a name PPM
/// never saw.
fn provider_text_refusal(text: &str, wildcards: bool) -> Refusal {
    let b = text.as_bytes();
    if text.is_empty() {
        return Some("an empty path".into());
    }
    if text.contains('`') {
        return Some(format!("{text}: an escaped path"));
    }
    if wildcards && text.contains(['*', '?', '[', ']']) {
        return Some(format!("{text}: a wildcard path (use -LiteralPath or -Filter)"));
    }
    if text.contains("::") {
        return Some(format!("{text}: a provider-qualified path"));
    }
    if b.len() >= 2 && matches!(b[0], b'\\' | b'/') && matches!(b[1], b'\\' | b'/') {
        return Some(format!("{text}: a network or device path"));
    }
    if names_another_drive(text) {
        return Some(format!("{text}: a drive of another PowerShell provider"));
    }
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && !matches!(b.get(2), Some(b'\\' | b'/')) {
        return Some(format!("{text}: a path relative to a drive's current folder"));
    }
    if has_char_from(text, ':', 2) {
        return Some(format!("{text}: an NTFS alternate data stream"));
    }
    if has_char_from(text, '~', 1) {
        return Some(format!("{text}: a `~` inside a path may be a short 8.3 name for another folder"));
    }
    None
}

/// Judges every path a parameter value names. `literal` is `-LiteralPath`, which never expands wildcards.
pub(crate) fn judge_path_argument(n: &Value, s: &PsScope<'_>, literal: bool, recursive: bool) -> Refusal {
    let texts = match path_texts(n, s) {
        Ok(texts) => texts,
        Err(refusal) => return Some(refusal),
    };
    let mut ctx = s.ctx.clone();
    ctx.platform = Some(s.platform.clone());
    for text in texts {
        if let Some(refusal) = provider_text_refusal(&text, !literal) {
            return Some(refusal);
        }
        // The file system provider takes either slash on every platform; the path rule expects the host's.
        let native = if s.platform == "win32" { text } else { text.replace('\\', "/") };
        if let ShellVerdict::Ask(reason) = judge_read_path(&native, &ctx, recursive) {
            return Some(reason);
        }
    }
    None
}
