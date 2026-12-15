//! XML property lists as `ioreg -a` and `diskutil -plist` print them (`plist-xml.ts`): one parser for every darwin
//! source. Every string is entity-decoded exactly once (a USB device names itself); `integer` becomes an `f64`, as
//! the reference's JS number does; anything that is not a well-formed plist answers `None`.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Plist {
    Str(String),
    Num(f64),
    Bool(bool),
    Data(Vec<u8>),
    Array(Vec<Plist>),
    Dict(HashMap<String, Plist>),
}

impl Plist {
    pub(crate) fn dict(&self) -> Option<&HashMap<String, Plist>> {
        match self {
            Plist::Dict(d) => Some(d),
            _ => None,
        }
    }
    pub(crate) fn array(&self) -> Option<&[Plist]> {
        match self {
            Plist::Array(a) => Some(a),
            _ => None,
        }
    }
    pub(crate) fn str(&self) -> Option<&str> {
        match self {
            Plist::Str(s) => Some(s),
            _ => None,
        }
    }
    pub(crate) fn num(&self) -> Option<f64> {
        match self {
            Plist::Num(n) if n.is_finite() => Some(*n),
            _ => None,
        }
    }
    pub(crate) fn bool(&self) -> Option<bool> {
        match self {
            Plist::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub(crate) fn data(&self) -> Option<&[u8]> {
        match self {
            Plist::Data(d) => Some(d),
            _ => None,
        }
    }
    /// `ioreg` writes a device's own strings (`compatible`, `name`) as NUL-terminated data (`plistCString`).
    pub(crate) fn cstring(&self) -> Option<String> {
        match self {
            Plist::Str(s) => Some(s.clone()),
            Plist::Data(d) => {
                let end = d.iter().position(|b| *b == 0).unwrap_or(d.len());
                let text = String::from_utf8_lossy(&d[..end]).into_owned();
                (!text.is_empty()).then_some(text)
            }
            _ => None,
        }
    }
    /// `self[key]` on a dict.
    pub(crate) fn get(&self, key: &str) -> Option<&Plist> {
        self.dict()?.get(key)
    }
}

/// Containers nested deeper than this are refused, in both formats: a `Plist` is dropped, cloned and compared
/// recursively, and a 1 MiB file can nest 100k arrays, which would overflow the stack (an abort, not a panic). The
/// plists PPM reads (Info.plist, `diskutil`, `ioreg -d ≤ 3`) nest a few levels.
pub(crate) const MAX_PLIST_DEPTH: usize = 64;

enum Frame {
    Dict(HashMap<String, Plist>, Option<String>),
    Array(Vec<Plist>),
}

fn place(stack: &mut [Frame], root: &mut Option<Plist>, value: Plist) -> bool {
    match stack.last_mut() {
        None => {
            if root.is_some() {
                return false;
            }
            *root = Some(value);
            true
        }
        Some(Frame::Array(a)) => {
            a.push(value);
            true
        }
        Some(Frame::Dict(d, key)) => match key.take() {
            Some(k) => {
                d.insert(k, value);
                true
            }
            None => false,
        },
    }
}

fn set_key(stack: &mut [Frame], key: String) -> bool {
    match stack.last_mut() {
        Some(Frame::Dict(_, slot @ None)) => {
            *slot = Some(key);
            true
        }
        _ => false,
    }
}

/// The document's root value, or `None` for anything that is not a plist.
pub(crate) fn parse_plist_xml(xml: &str) -> Option<Plist> {
    let mut stack: Vec<Frame> = Vec::new();
    let mut root: Option<Plist> = None;
    let mut leaf: Option<(String, usize)> = None; // element name, where its text starts
    let mut i = 0;
    while let Some(off) = xml[i..].find('<') {
        let lt = i + off;
        // Comments, declarations and the doctype carry nothing.
        let rest = &xml[lt..];
        let end = if rest.starts_with("<!--") {
            lt + rest.find("-->")? + 3
        } else {
            lt + rest.find('>')? + 1
        };
        let tag = &xml[lt + 1..end - 1];
        i = end;
        if tag.starts_with('!') || tag.starts_with('?') {
            if leaf.is_some() {
                return None;
            }
            continue;
        }
        let closing = tag.starts_with('/');
        let self_closing = !closing && tag.ends_with('/');
        let body = tag.trim_start_matches('/').trim_end_matches('/');
        let name: String = body.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        if name.is_empty() {
            return None;
        }
        if name == "plist" {
            continue;
        }
        if !closing {
            if leaf.is_some() {
                return None;
            }
            match name.as_str() {
                "dict" => {
                    if self_closing {
                        if !place(&mut stack, &mut root, Plist::Dict(HashMap::new())) {
                            return None;
                        }
                    } else {
                        if stack.len() >= MAX_PLIST_DEPTH {
                            return None;
                        }
                        stack.push(Frame::Dict(HashMap::new(), None));
                    }
                }
                "array" => {
                    if self_closing {
                        if !place(&mut stack, &mut root, Plist::Array(Vec::new())) {
                            return None;
                        }
                    } else {
                        if stack.len() >= MAX_PLIST_DEPTH {
                            return None;
                        }
                        stack.push(Frame::Array(Vec::new()));
                    }
                }
                "true" | "false" => {
                    if !place(&mut stack, &mut root, Plist::Bool(name == "true")) {
                        return None;
                    }
                }
                "key" | "string" | "integer" | "real" | "data" | "date" => {
                    if self_closing {
                        if name == "key" {
                            if !set_key(&mut stack, String::new()) {
                                return None;
                            }
                        } else {
                            let v = leaf_value(&name, "")?;
                            if !place(&mut stack, &mut root, v) {
                                return None;
                            }
                        }
                    } else {
                        leaf = Some((name, end));
                    }
                }
                _ => return None,
            }
            continue;
        }
        if let Some((open, start)) = leaf.take() {
            if open != name {
                return None;
            }
            let raw = &xml[start..lt];
            if name == "key" {
                if !set_key(&mut stack, decode_entities(raw)) {
                    return None;
                }
                continue;
            }
            let v = leaf_value(&name, raw)?;
            if !place(&mut stack, &mut root, v) {
                return None;
            }
            continue;
        }
        if name == "true" || name == "false" {
            continue;
        }
        let value = match (stack.pop()?, name.as_str()) {
            (Frame::Dict(d, None), "dict") => Plist::Dict(d),
            (Frame::Array(a), "array") => Plist::Array(a),
            _ => return None,
        };
        if !place(&mut stack, &mut root, value) {
            return None;
        }
    }
    if !stack.is_empty() || leaf.is_some() {
        return None;
    }
    root
}

fn leaf_value(name: &str, raw: &str) -> Option<Plist> {
    match name {
        "key" | "string" | "date" => Some(Plist::Str(decode_entities(raw))),
        "integer" => {
            let t = raw.trim();
            let (neg, digits) = match t.strip_prefix('-') {
                Some(r) => (true, r),
                None => (false, t.strip_prefix('+').unwrap_or(t)),
            };
            let n = if let Some(hex) = digits.strip_prefix("0x") {
                if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                u128::from_str_radix(hex, 16).ok()? as f64
            } else {
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                digits.parse::<f64>().ok()?
            };
            Some(Plist::Num(if neg { -n } else { n }))
        }
        "real" => {
            let n: f64 = raw.trim().parse().ok()?;
            n.is_finite().then_some(Plist::Num(n))
        }
        "data" => {
            use base64::Engine as _;
            let b64: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
            base64::engine::general_purpose::STANDARD.decode(b64).ok().map(Plist::Data)
        }
        _ => None,
    }
}

/// One pass, so `&amp;lt;` stays the text `&lt;`.
pub(crate) fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let decoded = after.find(';').and_then(|semi| {
            let body = &after[..semi];
            let ch = if let Some(hex) = body.strip_prefix("#x") {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = body.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                match body {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ => None,
                }
            };
            ch.map(|c| (c, semi))
        });
        match decoded {
            Some((c, semi)) => {
                out.push(c);
                rest = &after[semi + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<array>
	<dict>
		<key>IOClass</key>
		<string>AGXAcceleratorG13X</string>
		<key>gpu-core-count</key>
		<integer>32</integer>
		<key>vendor-id</key>
		<data>
		awYAAA==
		</data>
		<key>empty</key>
		<dict/>
		<key>list</key>
		<array/>
		<key>ok</key>
		<true/>
		<key>ratio</key>
		<real>0.5</real>
		<key>id</key>
		<integer>0x100000a1b</integer>
		<key>name</key>
		<string>A &amp;lt; B &#x41;</string>
	</dict>
</array>
</plist>"#;

    #[test]
    fn parses_what_ioreg_prints() {
        let root = parse_plist_xml(SAMPLE).expect("parses");
        let node = &root.array().unwrap()[0];
        assert_eq!(node.get("IOClass").and_then(Plist::str), Some("AGXAcceleratorG13X"));
        assert_eq!(node.get("gpu-core-count").and_then(Plist::num), Some(32.0));
        assert_eq!(node.get("vendor-id").and_then(Plist::data), Some(&[0x6b, 0x06, 0, 0][..]));
        assert_eq!(node.get("empty").and_then(Plist::dict).map(|d| d.len()), Some(0));
        assert_eq!(node.get("list").and_then(Plist::array).map(|a| a.len()), Some(0));
        assert_eq!(node.get("ok").and_then(Plist::bool), Some(true));
        assert_eq!(node.get("ratio").and_then(Plist::num), Some(0.5));
        assert_eq!(node.get("id").and_then(Plist::num), Some(0x1_0000_0a1b_u64 as f64));
        assert_eq!(node.get("name").and_then(Plist::str), Some("A &lt; B A"), "entities decode once");
    }

    #[test]
    fn rejects_what_is_not_a_plist() {
        for bad in [
            "<plist><dict><key>a</key></dict></plist>",
            "<plist><dict><string>x</string></dict></plist>",
            "<plist><array><foo/></array></plist>",
            "<plist><array><integer>1.5</integer></array></plist>",
            "<plist><array></plist>",
            "<plist><string>a</string><string>b</string></plist>",
        ] {
            assert_eq!(parse_plist_xml(bad), None, "{bad}");
        }
    }

    #[test]
    fn cstring_reads_nul_terminated_data() {
        assert_eq!(Plist::Data(b"t8103\0\0".to_vec()).cstring().as_deref(), Some("t8103"));
        assert_eq!(Plist::Data(vec![0]).cstring(), None);
        assert_eq!(Plist::Str("x".into()).cstring().as_deref(), Some("x"));
    }

    #[test]
    fn nesting_past_the_depth_limit_is_refused() {
        let nest = |n: usize| format!("<plist>{}<true/>{}</plist>", "<array>".repeat(n), "</array>".repeat(n));
        assert!(parse_plist_xml(&nest(MAX_PLIST_DEPTH)).is_some());
        assert_eq!(parse_plist_xml(&nest(MAX_PLIST_DEPTH + 1)), None);
        // 100k levels fit in an Info.plist's 1 MiB; built, they would overflow the stack when dropped.
        assert_eq!(parse_plist_xml(&nest(100_000)), None);
        let dicts = |n: usize| format!("<plist>{}<true/>{}</plist>", "<dict><key>k</key>".repeat(n), "</dict>".repeat(n));
        assert!(parse_plist_xml(&dicts(MAX_PLIST_DEPTH)).is_some());
        assert_eq!(parse_plist_xml(&dicts(MAX_PLIST_DEPTH + 1)), None);
    }

    #[test]
    fn unknown_entities_stay_as_written() {
        assert_eq!(decode_entities("a &nbsp; &#xZZ; & b"), "a &nbsp; &#xZZ; & b");
    }
}
