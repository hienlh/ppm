//! Bounded-memory streaming JSON parser for oversized (>2 MiB) Claude subagent JSONL records.
//!
//! Normal lines (<= 2 MiB) take the fast `serde_json` path in `subagent_merge.rs`. When a single
//! JSONL record exceeds that buffer cap (e.g. a 17 MiB `tool_result`, a 3 MiB `Write` `tool_use`,
//! or a 3 MiB assistant `text`/`thinking` record), this module streams the record directly from its
//! `[start, end)` byte range on disk through a 64 KiB `BufReader`:
//! - arbitrary JSON key order is preserved;
//! - non-emitted fields and giant base64 image payloads are skipped/measured in O(1) memory;
//! - `tool_result` outputs are bounded to `MAX_CHILD_OUTPUT_CHARS` (50,000 UTF-16 code units) with
//!   the exact `\n… [truncated]` suffix;
//! - emitted `text`, `thinking`, and `tool_use` (`tool`, `toolUseId`, `input`) payloads are
//!   preserved intact, matching pinned `jsonl-transcript-parser.ts` + `subagent-transcript-merger.ts`.
use super::jsonl_parse::strip_teammate_xml;
use super::subagent_merge::MAX_CHILD_OUTPUT_CHARS;
use serde_json::{json, Map, Value};
use std::io::BufRead;

const MAX_JSON_DEPTH: usize = 128;

/// Accumulator that keeps at most `max_units` UTF-16 code units and records overflow.
struct BoundedUtf16 {
    buf: String,
    units: usize,
    max_units: usize,
    truncated: bool,
}

impl BoundedUtf16 {
    fn new(max_units: usize) -> Self {
        Self {
            buf: String::new(),
            units: 0,
            max_units,
            truncated: false,
        }
    }

    fn push_char(&mut self, ch: char) {
        if self.truncated {
            return;
        }
        let w = ch.len_utf16();
        if self.max_units.saturating_sub(self.units) < w {
            self.truncated = true;
            return;
        }
        self.buf.push(ch);
        self.units += w;
    }

    fn push_str(&mut self, s: &str) {
        if self.truncated || s.is_empty() {
            return;
        }
        if s.is_ascii() {
            let room = self.max_units.saturating_sub(self.units);
            if s.len() <= room {
                self.buf.push_str(s);
                self.units += s.len();
            } else {
                self.buf.push_str(&s[..room]);
                self.units += room;
                self.truncated = true;
            }
            return;
        }
        for ch in s.chars() {
            self.push_char(ch);
            if self.truncated {
                break;
            }
        }
    }

    fn finish_with_marker(mut self) -> String {
        if self.truncated {
            self.buf.push_str("\n… [truncated]");
        }
        self.buf
    }
}

struct JsonStream<R: BufRead> {
    r: R,
    peeked: Option<u8>,
}

impl<R: BufRead> JsonStream<R> {
    fn new(r: R) -> Self {
        Self { r, peeked: None }
    }

    fn peek(&mut self) -> Option<u8> {
        if let Some(b) = self.peeked {
            return Some(b);
        }
        let buf = self.r.fill_buf().ok()?;
        let &b = buf.first()?;
        self.peeked = Some(b);
        self.r.consume(1);
        Some(b)
    }

    fn next_byte(&mut self) -> Option<u8> {
        if let Some(b) = self.peeked.take() {
            return Some(b);
        }
        let buf = self.r.fill_buf().ok()?;
        let &b = buf.first()?;
        self.r.consume(1);
        Some(b)
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.peeked = None;
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, wanted: u8) -> bool {
        self.skip_ws();
        if self.peek() == Some(wanted) {
            self.peeked = None;
            true
        } else {
            false
        }
    }

    fn read_hex4(&mut self) -> Option<u16> {
        let mut val = 0u16;
        for _ in 0..4 {
            let b = self.next_byte()?;
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return None,
            };
            val = (val << 4) | d;
        }
        Some(val)
    }

    fn read_utf8_char(&mut self, first: u8) -> Option<char> {
        let len = if first & 0xE0 == 0xC0 {
            2
        } else if first & 0xF0 == 0xE0 {
            3
        } else if first & 0xF8 == 0xF0 {
            4
        } else {
            return None;
        };
        let mut bytes = [0u8; 4];
        bytes[0] = first;
        for slot in bytes.iter_mut().take(len).skip(1) {
            *slot = self.next_byte()?;
        }
        std::str::from_utf8(&bytes[..len]).ok()?.chars().next()
    }

    /// Parse a JSON string into `BoundedUtf16`, fast-scanning `fill_buf()` chunks once truncated.
    fn read_string_into(&mut self, out: &mut BoundedUtf16) -> bool {
        self.skip_ws();
        if self.next_byte() != Some(b'"') {
            return false;
        }
        loop {
            if self.peeked.is_none() {
                // Fast path: scan buffered ASCII bytes straight from BufReader without byte-by-byte calls.
                let Ok(buf) = self.r.fill_buf() else { return false };
                if buf.is_empty() {
                    return false;
                }
                let mut i = 0usize;
                while i < buf.len() {
                    let b = buf[i];
                    if b == b'"' || b == b'\\' || b < 0x20 || (!out.truncated && b >= 0x80) {
                        break;
                    }
                    i += 1;
                }
                if i > 0 {
                    if !out.truncated {
                        // Safe: every byte in `buf[..i]` is `< 0x80` and `>= 0x20`.
                        let ascii = std::str::from_utf8(&buf[..i]).unwrap_or("");
                        out.push_str(ascii);
                    }
                    self.r.consume(i);
                    continue;
                }
            }
            let Some(b) = self.next_byte() else {
                return false;
            };
            match b {
                b'"' => return true,
                0x00..=0x1F => return false,
                b'\\' => {
                    let Some(esc) = self.next_byte() else { return false };
                    let ch = match esc {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{0008}',
                        b'f' => '\u{000C}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let Some(u1) = self.read_hex4() else { return false };
                            if (0xD800..=0xDBFF).contains(&u1) {
                                // Check for low surrogate pair `\uXXXX`.
                                if self.peek() == Some(b'\\') {
                                    self.peeked = None;
                                    if self.next_byte() == Some(b'u') {
                                        let Some(u2) = self.read_hex4() else { return false };
                                        if (0xDC00..=0xDFFF).contains(&u2) {
                                            let cp = 0x10000
                                                + (((u1 as u32 - 0xD800) << 10)
                                                    | (u2 as u32 - 0xDC00));
                                            char::from_u32(cp).unwrap_or('\u{FFFD}')
                                        } else {
                                            out.push_char('\u{FFFD}');
                                            char::from_u32(u2 as u32).unwrap_or('\u{FFFD}')
                                        }
                                    } else {
                                        return false;
                                    }
                                } else {
                                    '\u{FFFD}'
                                }
                            } else {
                                char::from_u32(u1 as u32).unwrap_or('\u{FFFD}')
                            }
                        }
                        _ => return false,
                    };
                    out.push_char(ch);
                }
                b if b >= 0x80 => {
                    let Some(ch) = self.read_utf8_char(b) else { return false };
                    out.push_char(ch);
                }
                ascii => out.push_char(ascii as char),
            }
        }
    }

    fn read_string(&mut self, max_utf16: usize) -> Option<(String, bool)> {
        let mut out = BoundedUtf16::new(max_utf16);
        if !self.read_string_into(&mut out) {
            return None;
        }
        Some((out.buf, out.truncated))
    }

    fn read_full_string(&mut self) -> Option<String> {
        let mut out = BoundedUtf16::new(usize::MAX);
        if !self.read_string_into(&mut out) {
            return None;
        }
        Some(out.buf)
    }

    /// Skip a JSON string while measuring its decoded length and trailing `=` padding (for
    /// `[image · <size>]` placeholders) and also capturing a bounded JSON-encoded copy into `out`
    /// in case the enclosing object turns out not to be an `image` block.
    fn measure_base64_and_capture(&mut self, out: &mut BoundedUtf16) -> Option<(usize, u8)> {
        self.skip_ws();
        if self.next_byte() != Some(b'"') {
            return None;
        }
        let mut inner = if out.truncated {
            let mut sink = BoundedUtf16::new(0);
            sink.truncated = true;
            sink
        } else {
            BoundedUtf16::new(out.max_units.saturating_sub(out.units) + 4)
        };
        let mut len = 0usize;
        let mut last2 = [0u8; 2];
        loop {
            if self.peeked.is_none() {
                let Ok(buf) = self.r.fill_buf() else { return None };
                if buf.is_empty() {
                    return None;
                }
                let mut i = 0usize;
                while i < buf.len() {
                    let b = buf[i];
                    if b == b'"' || b == b'\\' || b < 0x20 || (!inner.truncated && b >= 0x80) {
                        break;
                    }
                    i += 1;
                }
                if i > 0 {
                    if !inner.truncated {
                        let ascii = std::str::from_utf8(&buf[..i]).unwrap_or("");
                        inner.push_str(ascii);
                    }
                    if i >= 2 {
                        last2 = [buf[i - 2], buf[i - 1]];
                    } else {
                        last2 = [last2[1], buf[0]];
                    }
                    len += i;
                    self.r.consume(i);
                    continue;
                }
            }
            let b = self.next_byte()?;
            match b {
                b'"' => {
                    if !out.truncated {
                        if let Ok(enc) = serde_json::to_string(&inner.buf) {
                            out.push_str(&enc);
                        }
                        if inner.truncated {
                            out.truncated = true;
                        }
                    }
                    let pad = if last2 == [b'=', b'='] {
                        2
                    } else if last2[1] == b'=' {
                        1
                    } else {
                        0
                    };
                    return Some((len, pad));
                }
                0x00..=0x1F => return None,
                b'\\' => {
                    let esc = self.next_byte()?;
                    let ch = match esc {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{0008}',
                        b'f' => '\u{000C}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let u1 = self.read_hex4()?;
                            if (0xD800..=0xDBFF).contains(&u1) {
                                if self.peek() == Some(b'\\') {
                                    self.peeked = None;
                                    if self.next_byte() == Some(b'u') {
                                        let u2 = self.read_hex4()?;
                                        if (0xDC00..=0xDFFF).contains(&u2) {
                                            let cp = 0x10000
                                                + (((u1 as u32 - 0xD800) << 10)
                                                    | (u2 as u32 - 0xDC00));
                                            char::from_u32(cp).unwrap_or('\u{FFFD}')
                                        } else {
                                            inner.push_char('\u{FFFD}');
                                            char::from_u32(u2 as u32).unwrap_or('\u{FFFD}')
                                        }
                                    } else {
                                        return None;
                                    }
                                } else {
                                    '\u{FFFD}'
                                }
                            } else {
                                char::from_u32(u1 as u32).unwrap_or('\u{FFFD}')
                            }
                        }
                        _ => return None,
                    };
                    inner.push_char(ch);
                    let byte_rep = if ch.is_ascii() { ch as u8 } else { 0 };
                    last2 = [last2[1], byte_rep];
                    len += ch.len_utf16();
                }
                b if b >= 0x80 => {
                    let ch = self.read_utf8_char(b)?;
                    inner.push_char(ch);
                    last2 = [last2[1], 0];
                    len += ch.len_utf16();
                }
                other => {
                    inner.push_char(other as char);
                    last2 = [last2[1], other];
                    len += 1;
                }
            }
        }
    }

    fn read_literal_token(&mut self) -> Option<String> {
        self.skip_ws();
        let mut s = String::new();
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.') {
                self.peeked = None;
                s.push(b as char);
                if s.len() > 64 {
                    return None;
                }
            } else {
                break;
            }
        }
        (!s.is_empty()).then_some(s)
    }

    fn skip_value(&mut self, depth: usize) -> bool {
        if depth > MAX_JSON_DEPTH {
            return false;
        }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                let mut sink = BoundedUtf16::new(0);
                sink.truncated = true;
                self.read_string_into(&mut sink)
            }
            Some(b'{') => {
                self.peeked = None;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.peeked = None;
                    return true;
                }
                loop {
                    let mut sink = BoundedUtf16::new(0);
                    sink.truncated = true;
                    if !self.read_string_into(&mut sink) || !self.expect(b':') {
                        return false;
                    }
                    if !self.skip_value(depth + 1) {
                        return false;
                    }
                    self.skip_ws();
                    match self.next_byte() {
                        Some(b',') => continue,
                        Some(b'}') => return true,
                        _ => return false,
                    }
                }
            }
            Some(b'[') => {
                self.peeked = None;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.peeked = None;
                    return true;
                }
                loop {
                    if !self.skip_value(depth + 1) {
                        return false;
                    }
                    self.skip_ws();
                    match self.next_byte() {
                        Some(b',') => continue,
                        Some(b']') => return true,
                        _ => return false,
                    }
                }
            }
            Some(b't') => self.read_literal_token().as_deref() == Some("true"),
            Some(b'f') => self.read_literal_token().as_deref() == Some("false"),
            Some(b'n') => self.read_literal_token().as_deref() == Some("null"),
            Some(b'-' | b'0'..=b'9') => self
                .read_literal_token()
                .and_then(|t| serde_json::from_str::<serde_json::Number>(&t).ok())
                .is_some(),
            _ => false,
        }
    }

    /// Capture a compact JSON representation of any value into `out` (stopping writes once `out`
    /// hits its UTF-16 limit, while still advancing cleanly to the end of the value).
    fn stringify_json_into(&mut self, out: &mut BoundedUtf16, depth: usize) -> bool {
        if depth > MAX_JSON_DEPTH {
            return false;
        }
        if out.truncated {
            return self.skip_value(depth);
        }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                let mut inner = BoundedUtf16::new(out.max_units.saturating_sub(out.units) + 4);
                if !self.read_string_into(&mut inner) {
                    return false;
                }
                if let Ok(encoded) = serde_json::to_string(&inner.buf) {
                    out.push_str(&encoded);
                }
                if inner.truncated {
                    out.truncated = true;
                }
                true
            }
            Some(b'{') => {
                self.peeked = None;
                out.push_char('{');
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.peeked = None;
                    out.push_char('}');
                    return true;
                }
                let mut first = true;
                loop {
                    let key_cap = out.max_units.saturating_sub(out.units) + 4;
                    let Some((key, key_trunc)) = self.read_string(key_cap) else {
                        return false;
                    };
                    if !self.expect(b':') {
                        return false;
                    }
                    if !first {
                        out.push_char(',');
                    }
                    first = false;
                    if !out.truncated {
                        if let Ok(k) = serde_json::to_string(&key) {
                            out.push_str(&k);
                        }
                        if key_trunc {
                            out.truncated = true;
                        } else {
                            out.push_char(':');
                        }
                    }
                    if !self.stringify_json_into(out, depth + 1) {
                        return false;
                    }
                    self.skip_ws();
                    match self.next_byte() {
                        Some(b',') => continue,
                        Some(b'}') => {
                            out.push_char('}');
                            return true;
                        }
                        _ => return false,
                    }
                }
            }
            Some(b'[') => {
                self.peeked = None;
                out.push_char('[');
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.peeked = None;
                    out.push_char(']');
                    return true;
                }
                let mut first = true;
                loop {
                    if !first {
                        out.push_char(',');
                    }
                    first = false;
                    if !self.stringify_json_into(out, depth + 1) {
                        return false;
                    }
                    self.skip_ws();
                    match self.next_byte() {
                        Some(b',') => continue,
                        Some(b']') => {
                            out.push_char(']');
                            return true;
                        }
                        _ => return false,
                    }
                }
            }
            Some(b't') => {
                if self.read_literal_token().as_deref() != Some("true") {
                    return false;
                }
                out.push_str("true");
                true
            }
            Some(b'f') => {
                if self.read_literal_token().as_deref() != Some("false") {
                    return false;
                }
                out.push_str("false");
                true
            }
            Some(b'n') => {
                if self.read_literal_token().as_deref() != Some("null") {
                    return false;
                }
                out.push_str("null");
                true
            }
            Some(b'-' | b'0'..=b'9') => {
                let Some(tok) = self.read_literal_token() else {
                    return false;
                };
                let Ok(num) = serde_json::from_str::<serde_json::Number>(&tok) else {
                    return false;
                };
                if let Ok(enc) = serde_json::to_string(&num) {
                    out.push_str(&enc);
                }
                true
            }
            _ => false,
        }
    }

    /// Parse one element of a `tool_result` content array, replacing `{"type":"image",...}` blocks
    /// with `[image · <size>]` placeholders without buffering base64 data.
    fn stringify_result_array_item(&mut self, out: &mut BoundedUtf16) -> bool {
        if out.truncated {
            return self.skip_value(1);
        }
        self.skip_ws();
        if self.peek() != Some(b'{') {
            return self.stringify_json_into(out, 1);
        }
        self.peeked = None;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.peeked = None;
            out.push_str("{}");
            return true;
        }
        let mut is_image = false;
        let mut image_b64: Option<(usize, u8)> = None;
        let mut raw_obj = BoundedUtf16::new(out.max_units.saturating_sub(out.units) + 4);
        raw_obj.push_char('{');
        let mut first = true;
        loop {
            let key_cap = raw_obj.max_units.saturating_sub(raw_obj.units) + 4;
            let Some((key, key_trunc)) = self.read_string(key_cap) else {
                return false;
            };
            if !self.expect(b':') {
                return false;
            }
            if !first {
                raw_obj.push_char(',');
            }
            first = false;
            if !raw_obj.truncated {
                if let Ok(k) = serde_json::to_string(&key) {
                    raw_obj.push_str(&k);
                }
                if key_trunc {
                    raw_obj.truncated = true;
                } else {
                    raw_obj.push_char(':');
                }
            }
            if !key_trunc && key == "type" {
                self.skip_ws();
                if self.peek() == Some(b'"') {
                    let val_cap = raw_obj.max_units.saturating_sub(raw_obj.units).max(16) + 4;
                    let Some((val, val_trunc)) = self.read_string(val_cap) else {
                        return false;
                    };
                    is_image = !val_trunc && val == "image";
                    if !raw_obj.truncated {
                        if let Ok(enc) = serde_json::to_string(&val) {
                            raw_obj.push_str(&enc);
                        }
                        if val_trunc {
                            raw_obj.truncated = true;
                        }
                    }
                } else {
                    is_image = false;
                    if !self.stringify_json_into(&mut raw_obj, 2) {
                        return false;
                    }
                }
            } else if !key_trunc && key == "source" {
                self.skip_ws();
                if self.peek() == Some(b'{') {
                    let Some(b64) = self.read_source_and_measure(&mut raw_obj) else {
                        return false;
                    };
                    image_b64 = b64;
                } else {
                    image_b64 = None;
                    if !self.stringify_json_into(&mut raw_obj, 2) {
                        return false;
                    }
                }
            } else if !self.stringify_json_into(&mut raw_obj, 2) {
                return false;
            }
            self.skip_ws();
            match self.next_byte() {
                Some(b',') => continue,
                Some(b'}') => {
                    raw_obj.push_char('}');
                    break;
                }
                _ => return false,
            }
        }
        if is_image {
            let placeholder = match image_b64 {
                Some((len, pad)) if len > 0 => {
                    let bytes = (len * 3 / 4).saturating_sub(pad as usize);
                    let size = if bytes >= 1024 * 1024 {
                        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
                    } else if bytes >= 1024 {
                        format!("{}KB", ((bytes as f64 / 1024.0) + 0.5).floor() as usize)
                    } else {
                        format!("{bytes}B")
                    };
                    format!("[image · {size}]")
                }
                _ => "[image]".to_owned(),
            };
            out.push_str(&format!(
                "{{\"type\":\"text\",\"text\":{}}}",
                serde_json::to_string(&placeholder).unwrap_or_else(|_| "\"[image]\"".into())
            ));
        } else {
            out.push_str(&raw_obj.buf);
            if raw_obj.truncated {
                out.truncated = true;
            }
        }
        true
    }

    fn read_source_and_measure(&mut self, raw_obj: &mut BoundedUtf16) -> Option<Option<(usize, u8)>> {
        if self.next_byte() != Some(b'{') {
            return None;
        }
        raw_obj.push_char('{');
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.peeked = None;
            raw_obj.push_char('}');
            return Some(None);
        }
        let mut b64 = None;
        let mut first = true;
        loop {
            let key_cap = raw_obj.max_units.saturating_sub(raw_obj.units).max(16) + 4;
            let (key, key_trunc) = self.read_string(key_cap)?;
            if !self.expect(b':') {
                return None;
            }
            if !first {
                raw_obj.push_char(',');
            }
            first = false;
            if !raw_obj.truncated {
                if let Ok(k) = serde_json::to_string(&key) {
                    raw_obj.push_str(&k);
                }
                if key_trunc {
                    raw_obj.truncated = true;
                } else {
                    raw_obj.push_char(':');
                }
            }
            if !key_trunc && key == "data" {
                self.skip_ws();
                if self.peek() == Some(b'"') {
                    let measured = self.measure_base64_and_capture(raw_obj)?;
                    b64 = Some(measured);
                } else {
                    b64 = None;
                    if !self.stringify_json_into(raw_obj, 3) {
                        return None;
                    }
                }
            } else if !self.stringify_json_into(raw_obj, 3) {
                return None;
            }
            self.skip_ws();
            match self.next_byte() {
                Some(b',') => continue,
                Some(b'}') => {
                    raw_obj.push_char('}');
                    return Some(b64);
                }
                _ => return None,
            }
        }
    }

    /// Stream-read a `tool_result` `content` / `output` field value into a bounded 50k UTF-16 string.
    /// Returns `Some(None)` for JSON `null`, `Some(Some(rendered))` for any non-null JSON value.
    fn read_tool_result_field(&mut self) -> Option<Option<String>> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => {
                (self.read_literal_token().as_deref() == Some("null")).then_some(None)
            }
            Some(b'"') => {
                let mut out = BoundedUtf16::new(MAX_CHILD_OUTPUT_CHARS);
                if !self.read_string_into(&mut out) {
                    return None;
                }
                Some(Some(out.finish_with_marker()))
            }
            Some(b'[') => {
                self.peeked = None;
                let mut out = BoundedUtf16::new(MAX_CHILD_OUTPUT_CHARS);
                out.push_char('[');
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.peeked = None;
                    out.push_char(']');
                    return Some(Some(out.finish_with_marker()));
                }
                let mut first = true;
                loop {
                    if !first {
                        out.push_char(',');
                    }
                    first = false;
                    if !self.stringify_result_array_item(&mut out) {
                        return None;
                    }
                    self.skip_ws();
                    match self.next_byte() {
                        Some(b',') => continue,
                        Some(b']') => {
                            out.push_char(']');
                            return Some(Some(out.finish_with_marker()));
                        }
                        _ => return None,
                    }
                }
            }
            Some(b'{') => {
                let mut out = BoundedUtf16::new(MAX_CHILD_OUTPUT_CHARS);
                if !self.stringify_json_into(&mut out, 1) {
                    return None;
                }
                Some(Some(out.finish_with_marker()))
            }
            Some(b't') => (self.read_literal_token().as_deref() == Some("true")).then_some(Some("true".to_owned())),
            Some(b'f') => (self.read_literal_token().as_deref() == Some("false")).then_some(Some("false".to_owned())),
            Some(b'-' | b'0'..=b'9') => {
                let tok = self.read_literal_token()?;
                let num = serde_json::from_str::<serde_json::Number>(&tok).ok()?;
                Some(Some(serde_json::to_string(&num).ok()?))
            }
            _ => None,
        }
    }

    /// Parse any JSON value in full into a `serde_json::Value` (preserving emitted fields like
    /// `tool_use.input`, `name`, `id`, and `tool_use_id` intact across the 2 MiB line threshold).
    fn read_json_value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_JSON_DEPTH {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'"' => self.read_full_string().map(Value::String),
            b'{' => {
                self.peeked = None;
                let mut map = Map::new();
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.peeked = None;
                    return Some(Value::Object(map));
                }
                loop {
                    let key = self.read_full_string()?;
                    if !self.expect(b':') {
                        return None;
                    }
                    let val = self.read_json_value(depth + 1)?;
                    map.insert(key, val);
                    self.skip_ws();
                    match self.next_byte() {
                        Some(b',') => continue,
                        Some(b'}') => return Some(Value::Object(map)),
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.peeked = None;
                let mut items = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.peeked = None;
                    return Some(Value::Array(items));
                }
                loop {
                    items.push(self.read_json_value(depth + 1)?);
                    self.skip_ws();
                    match self.next_byte() {
                        Some(b',') => continue,
                        Some(b']') => return Some(Value::Array(items)),
                        _ => return None,
                    }
                }
            }
            b't' => (self.read_literal_token().as_deref() == Some("true")).then_some(Value::Bool(true)),
            b'f' => (self.read_literal_token().as_deref() == Some("false")).then_some(Value::Bool(false)),
            b'n' => (self.read_literal_token().as_deref() == Some("null")).then_some(Value::Null),
            b'-' | b'0'..=b'9' => {
                let tok = self.read_literal_token()?;
                serde_json::from_str::<Value>(&tok).ok().filter(Value::is_number)
            }
            _ => None,
        }
    }

    fn read_truthy(&mut self) -> Option<bool> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => (self.read_literal_token().as_deref() == Some("null")).then_some(false),
            Some(b't') => (self.read_literal_token().as_deref() == Some("true")).then_some(true),
            Some(b'f') => (self.read_literal_token().as_deref() == Some("false")).then_some(false),
            Some(b'"') => {
                let (s, trunc) = self.read_string(4)?;
                Some(trunc || !s.is_empty())
            }
            Some(b'-' | b'0'..=b'9') => {
                let tok = self.read_literal_token()?;
                let n = tok.parse::<f64>().ok()?;
                Some(n != 0.0 && !n.is_nan())
            }
            Some(b'{' | b'[') => self.skip_value(1).then_some(true),
            _ => None,
        }
    }
}

enum StreamBlock {
    Text(String),
    Thinking(String, Option<String>),
    ToolUse {
        name: Value,
        input: Value,
        id: Option<Value>,
    },
    ToolResult {
        tool_use_id: Option<Value>,
        output: String,
        is_error: bool,
    },
}

pub(crate) struct OversizedRecord {
    pub kind: String,
    pub timestamp: Option<String>,
    pub has_message: bool,
    pub has_tool_result: bool,
    pub events: Vec<Value>,
}

fn parse_content_block<R: BufRead>(s: &mut JsonStream<R>) -> Option<Option<StreamBlock>> {
    s.skip_ws();
    if s.peek() != Some(b'{') {
        return s.skip_value(1).then_some(None);
    }
    s.peeked = None;
    s.skip_ws();
    if s.peek() == Some(b'}') {
        s.peeked = None;
        return Some(None);
    }
    let mut btype: Option<String> = None;
    let mut text: Option<String> = None;
    let mut thinking: Option<String> = None;
    let mut signature: Option<String> = None;
    let mut name: Option<Value> = None;
    let mut id: Option<Value> = None;
    let mut input: Option<Value> = None;
    let mut tool_use_id: Option<Value> = None;
    let mut is_error = false;
    let mut result_content: Option<String> = None;
    let mut result_output: Option<String> = None;

    loop {
        let (key, key_trunc) = s.read_string(64)?;
        if !s.expect(b':') {
            return None;
        }
        match (!key_trunc).then_some(key.as_str()) {
            Some("type") => {
                s.skip_ws();
                if s.peek() == Some(b'"') {
                    let (v, trunc) = s.read_string(64)?;
                    btype = (!trunc).then_some(v);
                } else {
                    if !s.skip_value(2) {
                        return None;
                    }
                    btype = None;
                }
            }
            Some("text") => {
                s.skip_ws();
                if s.peek() == Some(b'"') {
                    text = Some(s.read_full_string()?);
                } else {
                    if !s.skip_value(2) {
                        return None;
                    }
                    text = None;
                }
            }
            Some("thinking") => {
                s.skip_ws();
                if s.peek() == Some(b'"') {
                    thinking = Some(s.read_full_string()?);
                } else {
                    if !s.skip_value(2) {
                        return None;
                    }
                    thinking = None;
                }
            }
            Some("signature") => {
                s.skip_ws();
                if s.peek() == Some(b'"') {
                    let (value, truncated) = s.read_string(super::thinking_block::SIGNATURE_MAX)?;
                    signature = (!truncated).then_some(value);
                } else {
                    if !s.skip_value(2) {
                        return None;
                    }
                    signature = None;
                }
            }
            Some("name") => {
                name = Some(s.read_json_value(2)?);
            }
            Some("id") => {
                id = Some(s.read_json_value(2)?);
            }
            Some("input") => {
                input = Some(s.read_json_value(2)?);
            }
            Some("tool_use_id") => {
                tool_use_id = Some(s.read_json_value(2)?);
            }
            Some("is_error") => {
                is_error = s.read_truthy()?;
            }
            Some("content") => {
                result_content = s.read_tool_result_field()?;
            }
            Some("output") => {
                result_output = s.read_tool_result_field()?;
            }
            _ => {
                if !s.skip_value(2) {
                    return None;
                }
            }
        }
        s.skip_ws();
        match s.next_byte() {
            Some(b',') => continue,
            Some(b'}') => break,
            _ => return None,
        }
    }

    let block = match btype.as_deref() {
        Some("text") => text.map(StreamBlock::Text),
        Some("thinking") => thinking.map(|text| StreamBlock::Thinking(text, signature)),
        Some("tool_use") => Some(StreamBlock::ToolUse {
            name: match name {
                Some(v) if !v.is_null() => v,
                _ => json!("unknown"),
            },
            input: match input {
                Some(v) if !v.is_null() => v,
                _ => json!({}),
            },
            id: id.filter(|v| !v.is_null()),
        }),
        Some("tool_result") => Some(StreamBlock::ToolResult {
            tool_use_id: tool_use_id.filter(|v| !v.is_null()),
            output: result_content.or(result_output).unwrap_or_default(),
            is_error,
        }),
        _ => None,
    };
    Some(block)
}

struct ParsedMessage {
    model: Option<String>,
    blocks: Vec<StreamBlock>,
}

fn parse_message_obj<R: BufRead>(s: &mut JsonStream<R>) -> Option<Option<ParsedMessage>> {
    s.skip_ws();
    if s.peek() != Some(b'{') {
        let truthy = s.read_truthy()?;
        return Some(truthy.then_some(ParsedMessage {
            model: None,
            blocks: Vec::new(),
        }));
    }
    s.peeked = None;
    s.skip_ws();
    if s.peek() == Some(b'}') {
        s.peeked = None;
        return Some(Some(ParsedMessage {
            model: None,
            blocks: Vec::new(),
        }));
    }
    let mut model = None;
    let mut blocks = Vec::new();
    loop {
        let (key, key_trunc) = s.read_string(64)?;
        if !s.expect(b':') {
            return None;
        }
        match (!key_trunc).then_some(key.as_str()) {
            Some("model") => {
                s.skip_ws();
                if s.peek() == Some(b'"') {
                    let (v, trunc) = s.read_string(128)?;
                    model = (!trunc).then_some(v);
                } else {
                    if !s.skip_value(2) {
                        return None;
                    }
                    model = None;
                }
            }
            Some("content") => {
                blocks.clear();
                s.skip_ws();
                if s.peek() == Some(b'[') {
                    s.peeked = None;
                    s.skip_ws();
                    if s.peek() == Some(b']') {
                        s.peeked = None;
                    } else {
                        loop {
                            if let Some(block) = parse_content_block(s)? {
                                blocks.push(block);
                            }
                            s.skip_ws();
                            match s.next_byte() {
                                Some(b',') => continue,
                                Some(b']') => break,
                                _ => return None,
                            }
                        }
                    }
                } else if !s.skip_value(2) {
                    return None;
                }
            }
            _ => {
                if !s.skip_value(2) {
                    return None;
                }
            }
        }
        s.skip_ws();
        match s.next_byte() {
            Some(b',') => continue,
            Some(b'}') => break,
            _ => return None,
        }
    }
    Some(Some(ParsedMessage { model, blocks }))
}

/// Stream-parse one oversized JSONL record into an `OversizedRecord` (independent of JSON key order).
pub(crate) fn parse_oversized_record<R: BufRead>(reader: R) -> Option<OversizedRecord> {
    let mut s = JsonStream::new(reader);
    s.skip_ws();
    if s.next_byte() != Some(b'{') {
        return None;
    }
    s.skip_ws();
    let mut kind = String::new();
    let mut timestamp = None;
    let mut parent_tool_use_id = None;
    let mut is_api_error = false;
    let mut has_error_str = false;
    let mut parsed_msg: Option<ParsedMessage> = None;
    let mut thinking_ms: Option<u64> = None;

    if s.peek() == Some(b'}') {
        s.peeked = None;
    } else {
        loop {
            let (key, key_trunc) = s.read_string(64)?;
            if !s.expect(b':') {
                return None;
            }
            match (!key_trunc).then_some(key.as_str()) {
                Some("type") => {
                    s.skip_ws();
                    if s.peek() == Some(b'"') {
                        let (v, trunc) = s.read_string(64)?;
                        kind = if trunc { String::new() } else { v };
                    } else {
                        if !s.skip_value(1) {
                            return None;
                        }
                        kind.clear();
                    }
                }
                Some("timestamp") => {
                    s.skip_ws();
                    if s.peek() == Some(b'"') {
                        let (v, trunc) = s.read_string(128)?;
                        timestamp = (!trunc).then_some(v);
                    } else {
                        if !s.skip_value(1) {
                            return None;
                        }
                        timestamp = None;
                    }
                }
                Some("parent_tool_use_id") => {
                    s.skip_ws();
                    if s.peek() == Some(b'"') {
                        let v = s.read_full_string()?;
                        parent_tool_use_id = (!v.is_empty()).then_some(v);
                    } else {
                        if !s.skip_value(1) {
                            return None;
                        }
                        parent_tool_use_id = None;
                    }
                }
                Some("isApiErrorMessage") => {
                    s.skip_ws();
                    if s.peek() == Some(b't') {
                        is_api_error = s.read_literal_token().as_deref() == Some("true");
                    } else {
                        if !s.skip_value(1) {
                            return None;
                        }
                        is_api_error = false;
                    }
                }
                Some("error") => {
                    s.skip_ws();
                    if s.peek() == Some(b'"') {
                        let _ = s.read_string(64)?;
                        has_error_str = true;
                    } else {
                        if !s.skip_value(1) {
                            return None;
                        }
                        has_error_str = false;
                    }
                }
                Some("message") => {
                    parsed_msg = parse_message_obj(&mut s)?;
                }
                Some("thinkingDurationMs") => {
                    thinking_ms = s.read_json_value(1)?.as_u64();
                }
                _ => {
                    if !s.skip_value(1) {
                        return None;
                    }
                }
            }
            s.skip_ws();
            match s.next_byte() {
                Some(b',') => continue,
                Some(b'}') => break,
                _ => return None,
            }
        }
    }
    s.skip_ws();
    if s.peek().is_some() {
        return None;
    }

    let Some(msg) = parsed_msg else {
        return Some(OversizedRecord {
            kind,
            timestamp,
            has_message: false,
            has_tool_result: false,
            events: Vec::new(),
        });
    };

    let has_tool_result = msg
        .blocks
        .iter()
        .any(|b| matches!(b, StreamBlock::ToolResult { .. }));

    static BAD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let synthetic_err = msg.model.as_deref() == Some("<synthetic>")
        && msg.blocks.iter().any(|b| {
            matches!(b, StreamBlock::Text(t) if BAD
                .get_or_init(|| regex::Regex::new(r"(?i)Failed to authenticate|API Error: 40[13]|hit your limit|rate.?limit").unwrap())
                .is_match(t))
        });
    let is_error = is_api_error || has_error_str || synthetic_err;
    let is_no_op_assistant = kind == "assistant"
        && !msg.blocks.is_empty()
        && msg
            .blocks
            .iter()
            .all(|b| matches!(b, StreamBlock::Text(t) if super::appearance::js_trim(t) == "No response requested."));

    let mut events = Vec::new();
    if !is_error && !is_no_op_assistant {
        let with_parent = |mut ev: Map<String, Value>| {
            if let Some(p) = &parent_tool_use_id {
                ev.insert("parentToolUseId".into(), json!(p));
            }
            Value::Object(ev)
        };
        let one_thinking = msg.blocks.iter().filter(|b| matches!(b, StreamBlock::Thinking(..))).count() == 1;
        for block in msg.blocks {
            match block {
                StreamBlock::Text(raw) => {
                    if kind == "assistant" {
                        let cleaned = strip_teammate_xml(&raw);
                        if !cleaned.is_empty() {
                            let mut ev = Map::new();
                            ev.insert("type".into(), json!("text"));
                            ev.insert("content".into(), json!(cleaned));
                            events.push(with_parent(ev));
                        }
                    }
                }
                StreamBlock::Thinking(t, signature) => {
                    let mut ev = Map::new();
                    ev.insert("type".into(), json!("thinking"));
                    ev.insert("content".into(), json!(t));
                    if !t.is_empty() {
                        let ms = thinking_ms.filter(|_| one_thinking);
                        super::thinking_block::mark_ended(&mut ev, signature.as_deref(), ms);
                    }
                    events.push(with_parent(ev));
                }
                StreamBlock::ToolUse { name, input, id } => {
                    let mut ev = Map::new();
                    ev.insert("type".into(), json!("tool_use"));
                    ev.insert("tool".into(), name);
                    ev.insert("input".into(), input);
                    if let Some(uid) = id {
                        ev.insert("toolUseId".into(), uid);
                    }
                    events.push(with_parent(ev));
                }
                StreamBlock::ToolResult {
                    tool_use_id,
                    output,
                    is_error,
                } => {
                    let mut ev = Map::new();
                    ev.insert("type".into(), json!("tool_result"));
                    ev.insert("output".into(), json!(output));
                    ev.insert("isError".into(), json!(is_error));
                    if let Some(uid) = tool_use_id {
                        ev.insert("toolUseId".into(), uid);
                    }
                    events.push(with_parent(ev));
                }
            }
        }
    }

    Some(OversizedRecord {
        kind,
        timestamp,
        has_message: true,
        has_tool_result,
        events,
    })
}
