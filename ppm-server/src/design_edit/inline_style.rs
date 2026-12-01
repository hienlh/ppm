//! The `style` attribute of one start tag, rewritten in place (TS `inline-style-declarations.ts`,
//! `inline-style-patch.ts`). Offsets are bytes of the BOM-less text; every byte outside the
//! attribute and the declarations being set is left exactly as it was.
use crate::design_comments::html_source::HtmlSource;

/// JavaScript's `\s`: not Rust's `White_Space` (that has U+0085 and lacks U+FEFF).
pub(super) fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
            | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

#[derive(Debug, Clone)]
pub(super) struct Declaration {
    /// Lowercased property name.
    pub name: String,
    pub start: usize,
    pub end: usize,
    pub important: bool,
}

fn named_entity(name: &str) -> Option<char> {
    Some(match name {
        "quot" => '"',
        "apos" => '\'',
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "semi" => ';',
        "lpar" => '(',
        "rpar" => ')',
        "colon" => ':',
        "sol" => '/',
        "ast" => '*',
        _ => return None,
    })
}

/// The character a raw unit stands for, and how many bytes it spans.
fn unit_at(raw: &str, i: usize) -> (char, usize) {
    let c = raw[i..].chars().next().unwrap();
    if c != '&' {
        return (c, c.len_utf8());
    }
    let rest = &raw[i + 1..];
    let bytes = rest.as_bytes();
    let (body, hex) = if bytes.first() == Some(&b'#') {
        if matches!(bytes.get(1), Some(b'x' | b'X')) {
            let n = bytes[2..].iter().take_while(|b| b.is_ascii_hexdigit()).count();
            ((n >= 1 && n <= 6).then(|| (2, n)), true)
        } else {
            let n = bytes[1..].iter().take_while(|b| b.is_ascii_digit()).count();
            ((n >= 1 && n <= 7).then(|| (1, n)), false)
        }
    } else {
        let n = bytes.iter().take_while(|b| b.is_ascii_alphanumeric()).count();
        ((bytes.first().is_some_and(u8::is_ascii_alphabetic) && n <= 32).then(|| (0, n)), false)
    };
    let Some((skip, n)) = body else { return ('&', 1) };
    if bytes.get(skip + n) != Some(&b';') {
        return ('&', 1);
    }
    let len = 1 + skip + n + 1;
    let text = &rest[skip..skip + n];
    let ch = if bytes[0] == b'#' {
        let code = u32::from_str_radix(text, if hex { 16 } else { 10 }).unwrap_or(0);
        if code > 0 && code <= 0x10ffff {
            char::from_u32(code).unwrap_or('\u{fffd}')
        } else {
            '\u{fffd}'
        }
    } else {
        // An entity outside the table decodes to text that has no meaning to the scanner.
        named_entity(text).unwrap_or('x')
    };
    (ch, len)
}

fn trim_end(raw: &str, end: usize, floor: usize) -> usize {
    let mut e = end;
    while e > floor {
        let c = raw[..e].chars().next_back().unwrap();
        if !js_space(c) {
            break;
        }
        e -= c.len_utf8();
    }
    e
}

/// A `/* … */` comment removed, as `replace(/\/\*[\s\S]*?\*\//g, "")`.
fn without_comments(head: &str) -> String {
    let mut out = String::new();
    let mut rest = head;
    while let Some(open) = rest.find("/*") {
        match rest[open + 2..].find("*/") {
            Some(close) => {
                out.push_str(&rest[..open]);
                rest = &rest[open + 2 + close + 2..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

fn important_re() -> &'static regex::Regex {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| regex::Regex::new(r"(?i)!\s*important$").unwrap())
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

pub(super) fn parse_style_declarations(raw: &str) -> Vec<Declaration> {
    let mut out = Vec::new();
    let mut decl_start = 0usize;
    let mut colon: Option<usize> = None;
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut comment = false;
    let finish = |out: &mut Vec<Declaration>, colon: &mut Option<usize>, decl_start: usize, end: usize| {
        if let Some(c) = colon.take() {
            let head = &raw[decl_start..c];
            let name = js_trim(&without_comments(head)).to_lowercase();
            let lead = head.len() - head.trim_start_matches(js_space).len();
            let start = decl_start + lead;
            let important = important_re().is_match(js_trim(&raw[c + 1..end]));
            if !name.is_empty() {
                out.push(Declaration { name, start, end: trim_end(raw, end, start), important });
            }
        }
    };
    let mut i = 0;
    while i < raw.len() {
        let (ch, len) = unit_at(raw, i);
        if comment {
            if ch == '*' && i + len < raw.len() && unit_at(raw, i + len).0 == '/' {
                comment = false;
                i += len + unit_at(raw, i + len).1;
                continue;
            }
        } else if let Some(q) = quote {
            if ch == '\\' {
                i += len;
            } else if ch == q {
                quote = None;
            }
        } else if ch == '/' && i + len < raw.len() && unit_at(raw, i + len).0 == '*' {
            comment = true;
            i += len + unit_at(raw, i + len).1;
            continue;
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth = depth.saturating_sub(1);
        } else if ch == ':' && colon.is_none() && depth == 0 {
            colon = Some(i);
        } else if ch == ';' && depth == 0 {
            finish(&mut out, &mut colon, decl_start, i);
            decl_start = i + len;
        }
        i += len;
    }
    finish(&mut out, &mut colon, decl_start, raw.len());
    out
}

/// `raw` with each prop set. The last declaration of a property is rewritten in place (its
/// `!important` kept); earlier ones of the same property are removed; a missing one is appended.
pub(super) fn merge_style(raw: &str, props: &[(String, String)]) -> String {
    let decls = parse_style_declarations(raw);
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut appended: Vec<String> = Vec::new();
    for (name, value) in props {
        let same: Vec<&Declaration> = decls.iter().filter(|d| &d.name == name).collect();
        let Some(last) = same.last() else {
            appended.push(format!("{name}: {value}"));
            continue;
        };
        edits.push((last.start, last.end, format!("{name}: {value}{}", if last.important { " !important" } else { "" })));
        for d in &same[..same.len() - 1] {
            let mut end = d.end;
            while let Some(c) = raw[end..].chars().next().filter(|c| js_space(*c)) {
                end += c.len_utf8();
            }
            if raw[end..].starts_with(';') {
                end += 1;
            }
            while matches!(raw[end..].chars().next(), Some(' ' | '\t')) {
                end += 1;
            }
            edits.push((d.start, end, String::new()));
        }
    }
    let mut text = raw.to_owned();
    edits.sort_by(|a, b| b.0.cmp(&a.0));
    for (start, end, replacement) in edits {
        text.replace_range(start..end, &replacement);
    }
    if appended.is_empty() {
        return text;
    }
    let body = text.trim_end_matches(js_space);
    let tail = &text[body.len()..];
    let sep = if body.is_empty() {
        ""
    } else if body.ends_with(';') {
        " "
    } else {
        "; "
    };
    format!("{body}{sep}{}{tail}", appended.join("; "))
}

/// Text safe inside a double- or single-quoted attribute value.
pub(super) fn escape_attr(value: &str) -> String {
    value.replace('&', "&amp;").replace('"', "&quot;").replace('\'', "&#39;").replace('<', "&lt;").replace('>', "&gt;")
}

fn style_attribute(attr: &str, props: &[(String, String)]) -> String {
    // `^([^\s=]+)(\s*=\s*)([\s\S]*)$`
    let name_end = attr.find(|c: char| js_space(c) || c == '=').unwrap_or(attr.len());
    let after = &attr[name_end..];
    let spaced = after.trim_start_matches(js_space);
    if name_end == 0 || !spaced.starts_with('=') {
        // A bare `style` with no value (the name pattern needs one or more characters).
        return format!("{attr}=\"{}\"", merge_style("", props));
    }
    let value_at = name_end + (after.len() - spaced.len()) + 1;
    let value_at = value_at + (attr[value_at..].len() - attr[value_at..].trim_start_matches(js_space).len());
    let (name, eq, value) = (&attr[..name_end], &attr[name_end..value_at], &attr[value_at..]);
    let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'');
    let Some(q) = quote else {
        return format!("{name}{eq}\"{}\"", merge_style(value, props));
    };
    let closed = value.len() > 1 && value.ends_with(q);
    let inner = if closed { &value[1..value.len() - 1] } else { &value[1..] };
    format!("{name}{eq}{q}{}{}", merge_style(inner, props), if closed { q.to_string() } else { String::new() })
}

#[derive(Debug)]
pub(super) struct Patched {
    pub text: String,
}

pub(super) fn tag_name_end(text: &str, offset: usize) -> usize {
    let b = text.as_bytes();
    let mut i = offset + 1;
    while i < b.len() && !matches!(b[i], b'\t' | b'\n' | 0x0c | b'\r' | b' ' | b'/' | b'>') {
        i += 1;
    }
    i
}

fn style_span(text: &str, from: usize, end: usize) -> Option<(usize, usize)> {
    attr_span(text, from, end, "style")
}

/// Where the first attribute called `wanted` of the start tag `[from, end)` sits, as the HTML
/// tokenizer reads attributes: `name=value` from the name's first byte to just after the value.
pub(super) fn attr_span(text: &str, from: usize, end: usize, wanted: &str) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    let ws = |c: u8| matches!(c, b'\t' | b'\n' | 0x0c | b'\r' | b' ');
    let mut i = from;
    while i < end {
        while i < end && (ws(b[i]) || b[i] == b'/') {
            i += 1;
        }
        if i >= end || b[i] == b'>' {
            return None;
        }
        let start = i;
        i += 1; // a leading `=` belongs to the name
        while i < end && !ws(b[i]) && !matches!(b[i], b'/' | b'>' | b'=') {
            i += 1;
        }
        let name_end = i;
        let is_style = text[start..name_end].eq_ignore_ascii_case(wanted);
        let mut after = i;
        while after < end && ws(b[after]) {
            after += 1;
        }
        let mut stop = name_end;
        if after < end && b[after] == b'=' {
            i = after + 1;
            while i < end && ws(b[i]) {
                i += 1;
            }
            match b.get(i) {
                Some(q @ (b'"' | b'\'')) => {
                    let close = text[i + 1..end].find(*q as char).map(|n| i + 1 + n);
                    i = close.map_or(end, |c| c + 1);
                }
                Some(b'>') | None => {}
                Some(_) => {
                    while i < end && !ws(b[i]) && b[i] != b'>' {
                        i += 1;
                    }
                }
            }
            stop = i;
        }
        if is_style {
            return Some((start, stop));
        }
    }
    None
}

/// Writes a move or resize into the `style` attribute of the start tag at `ppm_id`; `Err` is the
/// 409 message of an `element-moved`.
pub(super) fn patch_start_tag_style(
    text: &str,
    html: &HtmlSource,
    ppm_id: u64,
    tag: &str,
    props: &[(String, String)],
) -> Result<Patched, String> {
    let moved = || "There is no element at that position any more".to_owned();
    let Some((el, loc)) = usize::try_from(ppm_id).ok().and_then(|u| html.element_at(u)) else { return Err(moved()) };
    if text.as_bytes().get(loc.start_byte) != Some(&b'<') {
        return Err(moved());
    }
    let name = crate::design_comments::quote::tag_of(el).ok_or_else(moved)?;
    if name != tag {
        return Err(format!("The element at that position is a <{name}>, not a <{tag}>"));
    }
    let safe: Vec<(String, String)> = props.iter().map(|(k, v)| (k.clone(), escape_attr(v))).collect();
    let (start, old_end, new) = match style_span(text, tag_name_end(text, loc.start_byte), loc.tag_end) {
        Some((s, e)) => (s, e, style_attribute(&text[s..e], &safe)),
        None => {
            let at = tag_name_end(text, loc.start_byte);
            (at, at, format!(" style=\"{}\"", merge_style("", &safe)))
        }
    };
    let mut out = String::with_capacity(text.len() + new.len());
    out.push_str(&text[..start]);
    out.push_str(&new);
    out.push_str(&text[old_end..]);
    Ok(Patched { text: out })
}
