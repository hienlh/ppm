//! A Claude session's history as the reference answers it: the Agent SDK's `getSessionMessages`
//! (SDK 0.3.322, the reference's pin), reading only the end of a long transcript the way
//! `src/providers/claude-transcript-tail.ts` does (reference 76b70b9d1).
//!
//! The SDK builds the conversation by walking `parentUuid` back from the newest message. The
//! `compact_boundary` record every compaction writes has `parentUuid: null`, so the walk ends at
//! the newest boundary (after relinking the records that boundary preserves), and a week-long
//! session of 1.8 GB answers with its last segment, read from its last megabyte or so.
//!
//! - `segment_read_start` is `segmentReadStart`: read the file backward to the newest boundary and
//!   on past it until every record it preserves has been seen.
//! - `precompact_skip_start` is the SDK's own skip (`zM`) for a file over 5 MB that the tail read
//!   could not bound: from the newest boundary that preserves nothing.
//! - `session_messages` is `QF` over the records of that range: the chain build (`Hd`, `xke`),
//!   the queued commands left below the leaf (`Mke`), their conversion to prompts (`RO`), the
//!   filter (`Lke`) and the message shape (`OO`).

use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io,
    rc::Rc,
};

/// Below this the SDK reads the whole file (its pre-compact skip threshold, `HM`).
pub(crate) const TAIL_READ_MIN_BYTES: u64 = 5 * 1024 * 1024;
const CHUNK: usize = 1024 * 1024;
const MARKER: &[u8] = b"\"compact_boundary\"";
const MARKER_WINDOW: usize = 256;
const SNAPSHOT_PREFIX: &[u8] = b"{\"type\":\"attribution-snapshot\"";
const SYSTEM_PREFIX: &[u8] = b"{\"type\":\"system\"";

type Entry = Rc<Value>;

/// Positional read that fills `buf` unless the file ends first.
pub(crate) fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, &mut buf[done..], offset + done as u64)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, &mut buf[done..], offset + done as u64)?;
        if n == 0 {
            break;
        }
        done += n;
    }
    Ok(done)
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > hay.len() || needle.len() > hay.len() - from {
        return None;
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

/// `Buffer.lastIndexOf(needle, at)`: the last start at or before `at`.
fn rfind(hay: &[u8], needle: &[u8], at: usize) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    let last = at.min(hay.len() - needle.len());
    (0..=last).rev().find(|&i| &hay[i..i + needle.len()] == needle)
}

/// `JSON.parse` of a line that answers an object (arrays included, as `typeof` says), else nothing.
fn parse_line(bytes: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(bytes);
    let value: Value = serde_json::from_str(&text).ok()?;
    (value.is_object() || value.is_array()).then_some(value)
}

fn truthy(v: Option<&Value>) -> bool {
    v.is_some_and(crate::basic::jsonl_parse::is_truthy)
}

/// `===` between two property reads (`None` is `undefined`); objects are never equal.
fn js_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Null), Some(Value::Null)) => true,
        (Some(Value::String(x)), Some(Value::String(y))) => x == y,
        (Some(Value::Bool(x)), Some(Value::Bool(y))) => x == y,
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        _ => false,
    }
}

// ---- where the read starts

/// The uuids a boundary needs for the SDK's relink (`preservedUuids`).
fn preserved_uuids(entry: &Value) -> Vec<String> {
    let meta = &entry["compactMetadata"];
    let messages = &meta["preservedMessages"];
    if crate::basic::jsonl_parse::is_truthy(messages) {
        return messages["uuids"].as_array().map(|u| u.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
    }
    meta["preservedSegment"]["headUuid"].as_str().map(|h| vec![h.to_string()]).unwrap_or_default()
}

/// `segmentReadStart`: the start of the newest `compact_boundary` line, or of the earliest record
/// it (or a boundary met on the way back to it) preserves. 0 when there is no boundary or a
/// preserved record cannot be found.
pub(crate) fn segment_read_start(file: &File, size: u64) -> io::Result<u64> {
    let mut needed: HashMap<String, Vec<u8>> = HashMap::new();
    let mut boundary_seen = false;
    let mut carry: Vec<u8> = Vec::new();
    let mut end = size;
    while end > 0 {
        let start = end.saturating_sub(CHUNK as u64);
        let mut buf = vec![0u8; (end - start) as usize];
        let read = read_at(file, &mut buf, start)?;
        buf.truncate(read);
        if !carry.is_empty() {
            buf.extend_from_slice(&carry);
        }
        end = start;
        let first_newline: isize = if start == 0 { -1 } else { buf.iter().position(|&b| b == b'\n').map_or(-1, |p| p as isize) };
        if start > 0 && first_newline == -1 {
            carry = buf;
            continue;
        }
        let mut pos = buf.len();
        // Each pattern's last hit below `pos`, searched again only once the walk has passed it.
        let mut hits: HashMap<Vec<u8>, isize> = HashMap::new();
        let hit_below = |pattern: &[u8], pos: usize, hits: &mut HashMap<Vec<u8>, isize>| -> isize {
            let stale = hits.get(pattern).is_none_or(|&h| h >= pos as isize);
            if stale {
                let h = if pos > 0 { rfind(&buf, pattern, pos - 1).map_or(-1, |p| p as isize) } else { -1 };
                hits.insert(pattern.to_vec(), h);
            }
            hits[pattern]
        };
        loop {
            let mut at = hit_below(MARKER, pos, &mut hits);
            for pattern in needed.values() {
                at = at.max(hit_below(pattern, pos, &mut hits));
            }
            if at <= first_newline {
                break;
            }
            let at = at as usize;
            let line_start = rfind(&buf, b"\n", at).map_or(0, |p| p + 1);
            let line_end = find(&buf, b"\n", at);
            pos = line_start;
            // The SDK tests the line's first occurrence of the marker, not its last.
            let first = find(&buf, MARKER, line_start);
            let maybe_boundary = first.is_some_and(|f| f - line_start < MARKER_WINDOW && line_end.is_none_or(|e| f < e));
            let Some(entry) = parse_line(&buf[line_start..line_end.unwrap_or(buf.len())]) else { continue };
            if let Some(uuid) = entry["uuid"].as_str() {
                needed.remove(uuid);
            }
            if maybe_boundary && entry["type"] == "system" && entry["subtype"] == "compact_boundary" {
                boundary_seen = true;
                for uuid in preserved_uuids(&entry) {
                    let pattern = format!("\"uuid\":{}", serde_json::to_string(&uuid).unwrap_or_default()).into_bytes();
                    needed.insert(uuid, pattern);
                }
            }
            if boundary_seen && needed.is_empty() {
                return Ok(start + line_start as u64);
            }
        }
        carry = if start == 0 { Vec::new() } else { buf[..first_newline as usize + 1].to_vec() };
    }
    Ok(0)
}

/// Whether a line is a `compact_boundary` that preserves nothing (`$M`).
fn resets_at(line: &[u8]) -> bool {
    let Some(entry) = parse_line(line) else { return false };
    if entry["type"] != "system" || entry["subtype"] != "compact_boundary" {
        return false;
    }
    let meta = &entry["compactMetadata"];
    !(crate::basic::jsonl_parse::is_truthy(&meta["preservedSegment"]) || crate::basic::jsonl_parse::is_truthy(&meta["preservedMessages"]))
}

/// The SDK's own pre-compact skip (`zM`), for a file over 5 MB read from its start: where the
/// newest boundary that preserves nothing begins, as its 1 MiB reads find it. A line cut by a
/// read whose head is 30 bytes or more counts only when it starts `{"type":"system"`, and a last
/// line with no newline is never tested — both as the SDK does.
pub(crate) fn precompact_skip_start(file: &File, size: u64) -> io::Result<u64> {
    let mut boundary = 0u64;
    let mut carry: Vec<u8> = Vec::new();
    // The file offset of the first byte of the buffer being walked.
    let mut buf_off = 0u64;
    let mut read = 0u64;
    let mut chunk = vec![0u8; CHUNK];
    while read < size {
        let want = (size - read).min(CHUNK as u64) as usize;
        let got = read_at(file, &mut chunk[..want], read)?;
        if got == 0 {
            break;
        }
        read += got as u64;
        let t = &chunk[..got];
        let mut skip = 0usize;
        if !carry.is_empty() {
            if let Some(o) = t.iter().position(|&b| b == b'\n') {
                let s = o + 1;
                let consumed = if carry.starts_with(SNAPSHOT_PREFIX) {
                    true
                } else if carry.len() < SNAPSHOT_PREFIX.len() {
                    false
                } else {
                    if carry.starts_with(SYSTEM_PREFIX) {
                        let mut line = carry.clone();
                        line.extend_from_slice(&t[..o]);
                        if resets_at(&line) {
                            boundary = buf_off;
                        }
                    }
                    true
                };
                if consumed {
                    buf_off += (carry.len() + s) as u64;
                    carry.clear();
                    skip = s;
                }
            }
        }
        let mut p = std::mem::take(&mut carry);
        p.extend_from_slice(&t[skip..]);
        let mut s = 0usize;
        // The first marker at or after the line being walked (`AM`'s `r`), so each byte is searched once.
        let mut r = find(&p, MARKER, 0);
        while let Some(l) = p[s..].iter().position(|&b| b == b'\n').map(|x| x + s) {
            let c = l + 1;
            if r.is_some_and(|r| r < s) {
                r = find(&p, MARKER, s);
            }
            if !p[s..c].starts_with(SNAPSHOT_PREFIX) {
                if let Some(at) = r.filter(|&at| at < (s + MARKER_WINDOW).min(c)) {
                    if resets_at(&p[s..l]) {
                        boundary = buf_off + s as u64;
                    }
                    r = find(&p, MARKER, at + MARKER.len());
                }
            }
            s = c;
        }
        carry = p[s..].to_vec();
        buf_off += s as u64;
    }
    Ok(boundary)
}

// ---- the records of the range

/// Mid-turn delivery bookkeeping the SDK keeps while it parses (`VF`/`YF`/`ZF`).
#[derive(Default)]
struct Deliveries {
    counts: HashMap<String, i64>,
    copies: HashMap<String, String>,
    mixed: Vec<String>,
    delivery_copies: Vec<(String, Vec<String>)>,
    delivery_copy_uuids: HashSet<String>,
}

/// A queued command's attachment field (`cF`): only on an `attachment` record whose attachment is a
/// `queued_command`, and only a non-empty string.
fn queued_field<'a>(entry: &'a Value, field: &str) -> Option<&'a str> {
    if entry["type"] != "attachment" {
        return None;
    }
    let attachment = entry.get("attachment").filter(|a| a.is_object())?;
    if attachment["type"] != "queued_command" {
        return None;
    }
    attachment.get(field).and_then(Value::as_str).filter(|s| !s.is_empty())
}

impl Deliveries {
    fn note(&mut self, e: &Value) {
        if e["type"] == "queue-operation" && e["operation"] == "remove" && e["reason"] == "absorbed_mid_turn" && (e["deliveryId"].is_string() || e["commandUuid"].is_string()) {
            let key = match (e["deliveryId"].as_str(), e["commandUuid"].as_str()) {
                (Some(d), _) if !d.is_empty() => Some(format!("delivery:{d}")),
                (_, Some(c)) => Some(format!("uuid:{c}")),
                _ => None,
            };
            if let Some(key) = key {
                *self.counts.entry(key).or_insert(0) += 1;
            }
            return;
        }
        let named = e["type"].is_string() && e["uuid"].is_string();
        if let Some(delivery) = named.then(|| queued_field(e, "delivery_id")).flatten() {
            let uuid = e["uuid"].as_str().unwrap_or_default();
            if self.delivery_copy_uuids.insert(uuid.to_string()) {
                let key = format!("delivery:{delivery}");
                match self.delivery_copies.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, list)) => list.push(uuid.to_string()),
                    None => self.delivery_copies.push((key, vec![uuid.to_string()])),
                }
            }
            return;
        }
        let Some(source) = named.then(|| queued_field(e, "source_uuid")).flatten() else { return };
        let text = serde_json::to_string(&e["attachment"]).unwrap_or_default();
        match self.copies.get(source) {
            None => {
                self.copies.insert(source.to_string(), text);
            }
            Some(have) if *have != text => {
                if !self.mixed.iter().any(|m| m == source) {
                    self.mixed.push(source.to_string());
                }
            }
            Some(_) => {}
        }
    }

    fn delivered(mut self) -> HashMap<String, i64> {
        for m in &self.mixed {
            self.counts.remove(&format!("uuid:{m}"));
        }
        for (key, uuids) in &self.delivery_copies {
            let r = self.counts.get(key).copied().unwrap_or(0).max(0) as usize;
            for o in &uuids[uuids.len().saturating_sub(r)..] {
                self.counts.insert(format!("entry:{o}"), 1);
            }
        }
        self.counts
    }
}

/// The records from `from` to `size` the SDK keeps (`vke` / the session-store path of `XF`), and
/// what it learned about mid-turn deliveries on the way. A line still being written does not parse.
fn read_records(file: &File, from: u64, size: u64) -> io::Result<(Vec<Entry>, HashMap<String, i64>)> {
    let mut entries = Vec::new();
    let mut deliveries = Deliveries::default();
    let mut keep = |bytes: &[u8]| {
        let Some(value) = parse_line(bytes) else { return };
        if value.is_object() {
            let kind = value["type"].as_str().unwrap_or("");
            let keep = matches!(kind, "user" | "assistant" | "progress" | "system" | "attachment") && value["uuid"].is_string();
            deliveries.note(&value);
            if keep {
                entries.push(Rc::new(value));
            }
        }
    };
    let mut offset = from;
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; CHUNK];
    while offset < size {
        let want = (size - offset).min(CHUNK as u64) as usize;
        let got = read_at(file, &mut chunk[..want], offset)?;
        if got == 0 {
            break;
        }
        offset += got as u64;
        let mut s = 0;
        while let Some(l) = chunk[s..got].iter().position(|&b| b == b'\n').map(|x| x + s) {
            if pending.is_empty() {
                keep(&chunk[s..l]);
            } else {
                pending.extend_from_slice(&chunk[s..l]);
                keep(&pending);
                pending.clear();
            }
            s = l + 1;
        }
        pending.extend_from_slice(&chunk[s..got]);
    }
    if !pending.is_empty() {
        keep(&pending);
    }
    Ok((entries, deliveries.delivered()))
}

// ---- the chain (`Hd`, `xke`)

fn kind(e: &Value) -> &str {
    e["type"].as_str().unwrap_or("")
}
fn uuid(e: &Value) -> &str {
    e["uuid"].as_str().unwrap_or("")
}
fn is_turn(e: &Value) -> bool {
    matches!(kind(e), "user" | "assistant")
}
/// The parent as a map key: only a truthy string can name a record.
fn parent_key(e: &Value) -> Option<&str> {
    e.get("parentUuid").and_then(Value::as_str).filter(|s| !s.is_empty())
}
/// `{...e, parentUuid: p}`; `None` leaves it `undefined`.
fn with_parent(e: &Value, p: Option<&Value>) -> Entry {
    let mut copy = e.clone();
    if let Some(map) = copy.as_object_mut() {
        match p {
            Some(p) => {
                map.insert("parentUuid".into(), p.clone());
            }
            None => {
                map.shift_remove("parentUuid");
            }
        }
    }
    Rc::new(copy)
}

/// The SDK's uuid → record map: first position kept, last value wins (`Map.set`).
#[derive(Default)]
struct Records {
    keys: Vec<String>,
    vals: Vec<Entry>,
    at: HashMap<String, usize>,
}

impl Records {
    fn set(&mut self, key: &str, value: Entry) {
        match self.at.get(key) {
            Some(&i) => self.vals[i] = value,
            None => {
                self.at.insert(key.to_string(), self.keys.len());
                self.keys.push(key.to_string());
                self.vals.push(value);
            }
        }
    }
    fn get(&self, key: &str) -> Option<&Entry> {
        self.at.get(key).map(|&i| &self.vals[i])
    }
    fn parent_of(&self, e: &Value) -> Option<Entry> {
        parent_key(e).and_then(|p| self.get(p)).cloned()
    }
}

/// A thrown `TypeError` inside the SDK: `getSessionMessages` rejects and the reference answers an
/// empty history.
struct Threw;

/// `Hd`: the conversation from its root to the newest leaf, plus that leaf.
fn build_chain(entries: &[Entry]) -> Result<(Vec<Entry>, Option<Entry>), Threw> {
    let mut n = Records::default();
    for e in entries {
        n.set(uuid(e), e.clone());
    }
    for slot in 0..n.vals.len() {
        let s = n.vals[slot].clone();
        if kind(&s) != "system" || s["subtype"] != "compact_boundary" {
            continue;
        }
        let meta = &s["compactMetadata"];
        let messages = &meta["preservedMessages"];
        let segment = &meta["preservedSegment"];
        if crate::basic::jsonl_parse::is_truthy(messages) {
            let uuids: Vec<&str> = match &messages["uuids"] {
                Value::Array(list) => {
                    if list.is_empty() || list.iter().any(|x| !x.as_str().is_some_and(|u| n.at.contains_key(u))) {
                        continue;
                    }
                    list.iter().filter_map(Value::as_str).collect()
                }
                Value::String(t) if t.is_empty() => continue,
                Value::Object(o) if o.get("length").and_then(Value::as_f64) == Some(0.0) => continue,
                _ => return Err(Threw),
            };
            let anchor = messages.get("anchorUuid");
            let mut c = anchor.cloned();
            for x in &uuids {
                let l = n.get(x).cloned().expect("checked present");
                n.set(x, with_parent(&l, c.as_ref()));
                c = Some(Value::String(x.to_string()));
            }
            let (first, last) = (uuids[0], json!(uuids[uuids.len() - 1]));
            for i in 0..n.vals.len() {
                if js_eq(n.vals[i].get("parentUuid"), anchor) && n.keys[i] != first {
                    n.vals[i] = with_parent(&n.vals[i], Some(&last));
                }
            }
        } else if crate::basic::jsonl_parse::is_truthy(segment) {
            let head = segment.get("headUuid");
            let anchor = segment.get("anchorUuid");
            let tail = segment.get("tailUuid");
            if let Some(h) = head.and_then(Value::as_str) {
                if let Some(c) = n.get(h).cloned() {
                    n.set(h, with_parent(&c, anchor));
                }
            }
            for i in 0..n.vals.len() {
                if js_eq(n.vals[i].get("parentUuid"), anchor) && head.and_then(Value::as_str) != Some(n.keys[i].as_str()) {
                    n.vals[i] = with_parent(&n.vals[i], tail);
                }
            }
        }
    }
    let mut index: HashMap<&str, usize> = HashMap::new();
    for (i, e) in entries.iter().enumerate() {
        index.insert(uuid(e), i);
    }
    let order = |e: &Value| index.get(uuid(e)).map_or(-1, |&i| i as i64);
    let parents: HashSet<&str> = n.vals.iter().filter_map(|v| parent_key(v)).collect();
    let leaves: Vec<Entry> = n.vals.iter().filter(|v| !parents.contains(uuid(v))).cloned().collect();
    let main_line = |s: &Value| {
        !truthy(s.get("isSidechain")) && !truthy(s.get("teamName")) && kind(s) != "progress" && !(kind(s) == "attachment" && s["attachment"]["type"] == "fork_briefing")
    };
    let main_parents: HashSet<&str> = n.vals.iter().filter(|v| main_line(v)).filter_map(|v| parent_key(v)).collect();
    let mut tips: Vec<Entry> = n.vals.iter().filter(|v| main_line(v) && !main_parents.contains(uuid(v))).cloned().collect();
    tips.sort_by_key(|v| std::cmp::Reverse(order(v)));
    let mut visited: HashSet<String> = HashSet::new();
    let mut found: Option<Entry> = None;
    for tip in &tips {
        let mut walked = Vec::new();
        let mut here: HashSet<String> = HashSet::new();
        let mut cur = Some(tip.clone());
        while let Some(c) = cur {
            let u = uuid(&c).to_string();
            if visited.contains(&u) || here.contains(&u) {
                break;
            }
            if is_turn(&c) {
                found = Some(c);
                break;
            }
            here.insert(u.clone());
            walked.push(u);
            cur = n.parent_of(&c);
        }
        if found.is_some() {
            break;
        }
        visited.extend(walked);
    }
    let leaf = match found {
        Some(f) => f,
        None => {
            let mut turns: Vec<Entry> = Vec::new();
            for leaf in &leaves {
                let mut cur = Some(leaf.clone());
                let mut seen: HashSet<String> = HashSet::new();
                while let Some(c) = cur {
                    if !seen.insert(uuid(&c).to_string()) {
                        break;
                    }
                    if is_turn(&c) {
                        turns.push(c);
                        break;
                    }
                    cur = n.parent_of(&c);
                }
            }
            if turns.is_empty() {
                return Ok((Vec::new(), None));
            }
            let newest = |list: &[Entry]| list.iter().skip(1).fold(list[0].clone(), |a, r| if order(r) > order(&a) { r.clone() } else { a });
            let plain: Vec<Entry> = turns.iter().filter(|c| !truthy(c.get("isSidechain")) && !truthy(c.get("teamName")) && !truthy(c.get("isMeta"))).cloned().collect();
            if plain.is_empty() { newest(&turns) } else { newest(&plain) }
        }
    };
    let mut chain = Vec::new();
    let mut on_chain: HashSet<String> = HashSet::new();
    let mut cur = n.get(uuid(&leaf)).cloned();
    while let Some(c) = cur {
        if !on_chain.insert(uuid(&c).to_string()) {
            break;
        }
        cur = n.parent_of(&c);
        chain.push(c);
    }
    chain.reverse();
    let chain = with_siblings(&n, chain, on_chain);
    Ok((chain, Some(leaf)))
}

/// `Tg`: an assistant record's message id.
fn message_id(e: &Value) -> Option<&str> {
    if kind(e) != "assistant" {
        return None;
    }
    e.get("message").filter(|m| m.is_object())?.get("id").and_then(Value::as_str)
}

/// `Fd`: the string `field` of every `kind` block in the record's content.
fn block_ids<'a>(e: &'a Value, block: &str, field: &str) -> Vec<&'a str> {
    let Some(content) = e.get("message").filter(|m| m.is_object()).and_then(|m| m.get("content")).and_then(Value::as_array) else { return Vec::new() };
    content.iter().filter(|b| b.is_object() && b["type"] == block).filter_map(|b| b.get(field).and_then(Value::as_str)).collect()
}

/// `JF`: a user record carrying a tool result, with a parent.
fn carries_result(e: &Value) -> bool {
    if kind(e) != "user" || !truthy(e.get("parentUuid")) {
        return false;
    }
    e.get("message")
        .filter(|m| m.is_object())
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .is_some_and(|c| c.iter().any(|b| b.is_object() && b["type"] == "tool_result"))
}

/// `(M.timestamp ?? "").localeCompare(…)`; ISO stamps compare the same by bytes.
fn timestamp_key(e: &Value) -> &str {
    e.get("timestamp").and_then(Value::as_str).unwrap_or("")
}

fn sort_by_time(list: &mut [Entry]) {
    list.sort_by(|a, b| timestamp_key(a).cmp(timestamp_key(b)));
}

/// `xke`: puts back the blocks of a reply that sit beside the chain (each block of a reply is a
/// record of its own, and parallel calls branch) and the tool results that answer them.
fn with_siblings(n: &Records, chain: Vec<Entry>, mut on_chain: HashSet<String>) -> Vec<Entry> {
    let replies: Vec<Entry> = chain.iter().filter(|b| kind(b) == "assistant").cloned().collect();
    if replies.is_empty() {
        return chain;
    }
    let mut last_of_id: HashMap<String, Entry> = HashMap::new();
    for b in &replies {
        if let Some(id) = message_id(b) {
            last_of_id.insert(id.to_string(), b.clone());
        }
    }
    let mut by_id: HashMap<String, Vec<Entry>> = HashMap::new();
    let mut caller: HashMap<String, Option<Entry>> = HashMap::new();
    let mut results: Vec<Entry> = Vec::new();
    for b in &n.vals {
        if let Some(id) = message_id(b) {
            by_id.entry(id.to_string()).or_default().push(b.clone());
            for call in block_ids(b, "tool_use", "id") {
                let keep = match caller.get(call) {
                    None => true,
                    Some(None) => false,
                    Some(Some(x)) => message_id(x) == Some(id),
                };
                caller.insert(call.to_string(), keep.then(|| b.clone()));
            }
        } else if carries_result(b) {
            results.push(b.clone());
        }
    }
    let mut pairs: HashSet<(String, String)> = HashSet::new();
    let mut answers: HashMap<String, Vec<Entry>> = HashMap::new();
    let mut add = |key: &str, c: &Entry| {
        if pairs.insert((key.to_string(), uuid(c).to_string())) {
            answers.entry(key.to_string()).or_default().push(c.clone());
        }
    };
    let side = |e: &Value| match e.get("isSidechain") {
        None | Some(Value::Null) => Value::Bool(false),
        Some(v) => v.clone(),
    };
    let same_line = |b: &Value, c: &Value| js_eq(Some(&side(b)), Some(&side(c))) && js_eq(b.get("agentId"), c.get("agentId"));
    for b in &results {
        if let Some(p) = parent_key(b) {
            add(p, b);
        }
        let source = b.get("sourceToolAssistantUUID").and_then(Value::as_str).filter(|s| Some(&Value::String(s.to_string())) != b.get("parentUuid"));
        if let Some(c) = source.and_then(|s| n.get(s)) {
            if same_line(b, c) {
                add(uuid(c), b);
            }
        }
        for id in block_ids(b, "tool_result", "tool_use_id") {
            if let Some(Some(r)) = caller.get(id) {
                if same_line(b, r) {
                    add(uuid(r), b);
                }
            }
        }
    }
    let answered: HashSet<&str> = chain.iter().flat_map(|b| block_ids(b, "tool_result", "tool_use_id")).collect();
    let position = |e: &Value| n.at.get(uuid(e)).map_or(usize::MAX, |&i| i);
    let mut done: HashSet<String> = HashSet::new();
    let mut extra: HashMap<String, Vec<Entry>> = HashMap::new();
    let mut total = 0;
    for b in &replies {
        let Some(id) = message_id(b) else { continue };
        if !done.insert(id.to_string()) {
            continue;
        }
        let blocks = by_id.get(id).cloned().unwrap_or_else(|| vec![b.clone()]);
        let own: HashSet<&str> = blocks.iter().map(|m| uuid(m)).collect();
        let mut beside: Vec<Entry> = blocks.iter().filter(|m| !on_chain.contains(uuid(m))).cloned().collect();
        let (mut linked, mut stray, mut taken): (Vec<Entry>, Vec<Entry>, HashSet<String>) = (Vec::new(), Vec::new(), HashSet::new());
        for m in &blocks {
            for z in answers.get(uuid(m)).map(Vec::as_slice).unwrap_or(&[]) {
                if on_chain.contains(uuid(z)) || taken.contains(uuid(z)) {
                    continue;
                }
                taken.insert(uuid(z).to_string());
                if parent_key(z).is_some_and(|p| own.contains(p)) {
                    linked.push(z.clone());
                } else {
                    stray.push(z.clone());
                }
            }
        }
        if !stray.is_empty() {
            let mut seen: HashSet<String> = answered.iter().map(|s| s.to_string()).collect();
            for z in &linked {
                seen.extend(block_ids(z, "tool_result", "tool_use_id").into_iter().map(str::to_string));
            }
            stray.sort_by_key(|z| position(z));
            for z in stray {
                let ids = block_ids(&z, "tool_result", "tool_use_id");
                let answers_ours = ids.iter().any(|w| !seen.contains(*w) && caller.get(*w).is_some_and(|c| c.as_ref().is_some_and(|c| own.contains(uuid(c)))));
                if !answers_ours {
                    continue;
                }
                seen.extend(ids.into_iter().map(str::to_string));
                linked.push(z);
            }
        }
        if beside.is_empty() && linked.is_empty() {
            continue;
        }
        sort_by_time(&mut beside);
        sort_by_time(&mut linked);
        let anchor = uuid(&last_of_id[id]).to_string();
        let mut added = beside;
        added.extend(linked);
        for m in &added {
            on_chain.insert(uuid(m).to_string());
        }
        total += added.len();
        extra.insert(anchor, added);
    }
    if total == 0 {
        return chain;
    }
    let mut out = Vec::with_capacity(chain.len() + total);
    for b in chain {
        let more = extra.remove(uuid(&b));
        out.push(b);
        if let Some(more) = more {
            out.extend(more);
        }
    }
    out
}

// ---- queued commands below the leaf (`Mke`)

fn is_queued_command(e: &Value) -> bool {
    kind(e) == "attachment" && e["attachment"].is_object() && e["attachment"]["type"] == "queued_command"
}

fn trailing_commands(entries: &[Entry], chain: &[Entry], leaf: Option<&Entry>) -> Vec<Entry> {
    let Some(leaf) = leaf else { return Vec::new() };
    let mut below: HashMap<&str, Vec<Entry>> = HashMap::new();
    for d in entries {
        if let Some(p) = parent_key(d).filter(|_| !is_turn(d)) {
            below.entry(p).or_default().push(d.clone());
        }
    }
    let mut seen: HashSet<String> = chain.iter().map(|d| uuid(d).to_string()).collect();
    let by_uuid: HashMap<&str, &Entry> = entries.iter().map(|d| (uuid(d), d)).collect();
    let mut ancestors: HashSet<String> = HashSet::new();
    for d in entries {
        if is_turn(d) && !truthy(d.get("isSidechain")) && !truthy(d.get("teamName")) && !seen.contains(uuid(d)) {
            let mut p = parent_key(d).and_then(|k| by_uuid.get(k));
            while let Some(e) = p {
                if seen.contains(uuid(e)) || ancestors.contains(uuid(e)) {
                    break;
                }
                ancestors.insert(uuid(e).to_string());
                p = parent_key(e).and_then(|k| by_uuid.get(k));
            }
        }
    }
    let time = |e: &Value| match e.get("timestamp") {
        Some(Value::String(t)) => t.clone(),
        _ => String::new(),
    };
    let mut out = Vec::new();
    let mut stack: Vec<Entry> = vec![leaf.clone()];
    let mut first = true;
    while let Some(d) = stack.pop() {
        if !first {
            if seen.contains(uuid(&d)) {
                continue;
            }
            seen.insert(uuid(&d).to_string());
            if is_queued_command(&d) && !ancestors.contains(uuid(&d)) {
                out.push(d.clone());
            }
        }
        first = false;
        let mut kids = below.get(uuid(&d)).cloned().unwrap_or_default();
        if kids.len() > 1 {
            kids.sort_by_key(|k| time(k));
        }
        for k in kids.into_iter().rev() {
            if !seen.contains(uuid(&k)) {
                stack.push(k);
            }
        }
    }
    out
}

// ---- prompts, filters and the message shape (`RO`, `Lke`, `OO`)

const INTERRUPTS: [&str; 10] = [
    "[Request interrupted by user]",
    "[Request interrupted: the session ended before this agent finished. Nobody asked it to stop.]",
    "[Agent call interrupted: the process running this conversation stopped before this agent finished, so it returned no result. Nobody asked it to stop.]",
    "[Request interrupted by user for tool use]",
    "[Tool call did not complete: the turn was ended to deliver the message that follows. Nothing refused it; re-run it if still needed.]",
    "[Tool call interrupted: the session ended before this call's result was recorded, so its outcome is unknown. Check whether it took effect before relying on it or running it again.]",
    "[Tool call result not in this copy: this session was copied from another session before that session recorded this call's result. The call may have finished there, may still be running there, or may never have run. Check whether it took effect before relying on it or running it again.]",
    "The user doesn't want to take this action right now. STOP what you are doing and wait for the user to tell you how to proceed.",
    "[Tool call skipped: the turn was stopped before this call ran, by the check whose denial is on another call in this batch. Nothing refused this call and it had no effects; re-run it if still needed.]",
    "[Tool call skipped: the turn ended to deliver the message that follows before this call ran. Nothing refused it; re-run it if still needed.]",
];

/// `GM`: a user record that is only an interruption note.
fn is_interruption(e: &Value) -> bool {
    if kind(e) != "user" {
        return false;
    }
    let starts = |t: &str| INTERRUPTS.iter().any(|p| t.starts_with(p));
    match &e["message"]["content"] {
        Value::String(t) => starts(t),
        Value::Array(blocks) => {
            !blocks.is_empty()
                && blocks.iter().all(|b| {
                    let text = if b["type"] == "text" { b.get("text") } else if b["type"] == "tool_result" && b["is_error"] == true { b.get("content") } else { None };
                    text.and_then(Value::as_str).is_some_and(starts)
                })
        }
        _ => false,
    }
}

/// `mF`: which part of a local command a record is, read from its last text.
fn local_command_part(e: &Value) -> Option<&'static str> {
    let text = match &e["message"]["content"] {
        Value::Array(blocks) => blocks.iter().rev().find(|b| b["type"] == "text").and_then(|b| b["text"].as_str()),
        Value::String(t) => Some(t.as_str()),
        _ => None,
    }?;
    [("<command-name>", "record"), ("<local-command-stdout>", "output"), ("<local-command-stderr>", "output"), ("<local-command-caveat>", "caveat")]
        .iter()
        .find(|(p, _)| text.starts_with(p))
        .map(|(_, k)| *k)
}

/// `Pke`: the records of a local command run that follow its caveat.
fn completed_local_commands(e: &[Entry]) -> HashSet<usize> {
    let part = |r: &Value| if r.get("promptSource").is_none() { local_command_part(r) } else { None };
    let mut out = HashSet::new();
    for (o, r) in e.iter().enumerate() {
        if kind(r) != "user" || !truthy(r.get("isMeta")) || part(r) != Some("caveat") {
            continue;
        }
        let mut recorded = false;
        for (i, a) in e.iter().enumerate().skip(o + 1) {
            if kind(a) == "assistant" {
                break;
            }
            if kind(a) != "user" || truthy(a.get("isMeta")) {
                continue;
            }
            let l = part(a);
            if l == Some("record") && !recorded {
                recorded = true;
            } else if l != Some("output") || !recorded {
                break;
            }
            out.insert(i);
        }
    }
    out
}

/// `kke`: whether a reply follows each record before the next prompt.
fn followed_by_reply(e: &[Entry], local: &HashSet<usize>) -> Vec<bool> {
    let mut out = vec![false; e.len()];
    let mut state: Option<&str> = None;
    for o in (0..e.len()).rev() {
        out[o] = state == Some("reply");
        let s = &e[o];
        if kind(s) == "assistant" || carries_result(s) || is_interruption(s) {
            state = Some("reply");
        } else if kind(s) == "user" && !truthy(s.get("isMeta")) && !truthy(s.get("isCompactSummary")) && !local.contains(&o) {
            state = Some("prompt");
        }
    }
    out
}

/// `Ike`: queued commands the session says were delivered mid-turn.
fn delivered_mid_turn(e: &[Entry], delivered: &HashMap<String, i64>) -> HashMap<usize, bool> {
    let mut out = HashMap::new();
    if delivered.is_empty() {
        return out;
    }
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (s, o) in e.iter().enumerate() {
        let key = match (queued_field(o, "delivery_id"), queued_field(o, "source_uuid")) {
            (Some(d), _) => format!("delivery:{d}"),
            (None, Some(u)) => format!("uuid:{u}"),
            _ => continue,
        };
        if !delivered.contains_key(&key) {
            continue;
        }
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, list)) => list.push(s),
            None => groups.push((key, vec![s])),
        }
    }
    for (key, list) in groups {
        if key.starts_with("delivery:") {
            for a in list {
                out.insert(a, delivered.contains_key(&format!("entry:{}", uuid(&e[a]))));
            }
            continue;
        }
        let count = delivered[&key];
        let len = list.len() as i64;
        for (l, a) in list.into_iter().enumerate() {
            out.insert(a, l as i64 >= len - count);
        }
    }
    out
}

/// `_O`: an origin whose meta records are still shown.
fn shown_origin(origin: Option<&Value>) -> bool {
    matches!(origin.and_then(|o| o.get("kind")).and_then(Value::as_str), Some("channel" | "observer" | "observer-activity" | "slack-ping" | "voice-call" | "peer"))
}

/// `Xu`: a run id the SDK keeps.
fn run_id(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-')))
}

/// `mC`: a task-notification origin keeps only its known fields.
fn known_origin(origin: &Value) -> Value {
    if origin.get("kind").and_then(Value::as_str) != Some("task-notification") {
        return origin.clone();
    }
    let mut out = Map::new();
    out.insert("kind".into(), json!("task-notification"));
    for key in ["subkind", "fireReason", "producer"] {
        if let Some(v) = origin.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    if let Some(r) = run_id(origin.get("runId")) {
        out.insert("runId".into(), json!(r));
    }
    if origin["taskKind"] == "mcp-task" {
        out.insert("taskKind".into(), json!("mcp-task"));
    }
    Value::Object(out)
}

/// `Dke`: a queued command that was delivered, as the prompt it became.
fn as_prompt(e: &Entry, convert: bool, uuids: &mut HashSet<String>) -> Entry {
    if !convert || kind(e) != "attachment" || !e["attachment"].is_object() {
        return e.clone();
    }
    let o = &e["attachment"];
    let prompt = &o["prompt"];
    let origin = o.get("origin").filter(|v| v.is_object() && v["kind"].is_string());
    if o["type"] != "queued_command" || (truthy(o.get("isMeta")) && !shown_origin(origin)) || !(prompt.is_string() || prompt.is_array()) {
        return e.clone();
    }
    // `aF`: a forwarded intent is never turned into a prompt.
    let intent = &o["forwardedIntent"];
    if intent.is_object() && intent["lineage"].as_str().is_some_and(|l| !l.is_empty()) {
        return e.clone();
    }
    let own = o["source_uuid"].as_str().filter(|s| !s.is_empty()).unwrap_or(uuid(e)).to_string();
    // `mM`
    let mut made = origin.map(known_origin).or_else(|| (o["commandMode"] == "task-notification").then(|| json!({"kind": "task-notification"})));
    if let (Some(r), Some(m)) = (run_id(o.get("runId")), made.as_mut()) {
        if m["kind"] == "task-notification" && m.get("runId").is_none() {
            m["runId"] = json!(r);
        }
    }
    if own != uuid(e) && uuids.contains(&own) {
        return e.clone();
    }
    uuids.insert(own.clone());
    let mut out = Map::new();
    out.insert("type".into(), json!("user"));
    out.insert("uuid".into(), json!(own));
    for key in ["parentUuid", "sessionId", "timestamp"] {
        if let Some(v) = e.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    out.insert("message".into(), json!({"role": "user", "content": prompt}));
    out.insert("isMeta".into(), json!(truthy(o.get("isMeta"))));
    if let Some(m) = made {
        out.insert("origin".into(), m);
    }
    out.insert("isQueuedCommand".into(), json!(true));
    for key in ["isSidechain", "teamName"] {
        if let Some(v) = e.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    Rc::new(Value::Object(out))
}

/// `Lke` without system messages.
fn listed(e: &Value) -> bool {
    is_turn(e) && !(truthy(e.get("isMeta")) && !shown_origin(e.get("origin").filter(|o| !o.is_null()))) && !truthy(e.get("isSidechain")) && !truthy(e.get("teamName"))
}

/// The CLI's row for an image the API refused and it took out before going on. The SDK answers it as the assistant's words
/// ("API Error: ..."), above the real ones; the live chat shows no error for it either (ppm/206).
fn removed_image(e: &Value) -> bool {
    e["apiError"] == "media_removed" && e["message"]["stop_reason"] == "tool_use"
}

/// `OO`, keeping what the reference's `parseSessionMessage` reads.
fn sdk_shape(e: &Value) -> Value {
    let mut out = Map::new();
    out.insert("type".into(), e["type"].clone());
    out.insert("uuid".into(), e["uuid"].clone());
    out.insert("message".into(), e.get("message").cloned().unwrap_or(Value::Null));
    if let Some(t) = e.get("timestamp") {
        out.insert("timestamp".into(), t.clone());
    }
    if e["isCompactSummary"] == true {
        out.insert("isCompactSummary".into(), json!(true));
    }
    if let Some(o) = e.get("origin").filter(|o| !o.is_null()) {
        out.insert("origin".into(), known_origin(o));
    }
    Value::Object(out)
}

/// `QF`: the session's messages from its records, as `getSessionMessages` answers them.
fn session_messages(entries: &[Entry], delivered: &HashMap<String, i64>) -> Vec<Value> {
    let Ok((chain, leaf)) = build_chain(entries) else { return Vec::new() };
    let trailing = trailing_commands(entries, &chain, leaf.as_ref());
    let trailing_ids: HashSet<String> = trailing.iter().map(|t| uuid(t).to_string()).collect();
    let mut all = chain;
    all.extend(trailing);
    let local = completed_local_commands(&all);
    let reply_after = followed_by_reply(&all, &local);
    let mid_turn = delivered_mid_turn(&all, delivered);
    let mut uuids: HashSet<String> = all.iter().map(|e| uuid(e).to_string()).collect();
    let mut out = Vec::new();
    for (c, l) in all.iter().enumerate() {
        let shaped = if local.contains(&c) {
            l.clone()
        } else {
            let convert = mid_turn.get(&c).copied().unwrap_or_else(|| reply_after[c] || trailing_ids.contains(uuid(l)));
            as_prompt(l, convert, &mut uuids)
        };
        if listed(&shaped) && !removed_image(l) {
            out.push(sdk_shape(&shaped));
        }
    }
    out
}

/// `readSessionMessages`: the SDK's answer for `session_id`, read from as little of the transcript
/// as the answer needs, and where that read started (for readers that window the same file).
pub(crate) fn read_session_messages(file: &File, size: u64, session_id: &str) -> io::Result<(Vec<Value>, u64)> {
    if uuid::Uuid::parse_str(session_id).is_err() {
        return Ok((Vec::new(), 0));
    }
    let tail = if size > TAIL_READ_MIN_BYTES { segment_read_start(file, size)? } else { 0 };
    // With no bound from the tail read, the SDK reads the file itself, skipping what precedes the
    // newest boundary that preserves nothing once the file is over 5 MB.
    let from = if tail == 0 && size > TAIL_READ_MIN_BYTES { precompact_skip_start(file, size)? } else { tail };
    let (entries, delivered) = read_records(file, from, size)?;
    Ok((session_messages(&entries, &delivered), tail))
}

/// What the transcript says about its records that the SDK's messages do not.
#[derive(Default)]
pub(crate) struct TailFacts {
    /// `readCompactions`: each compaction's figures, by the record that follows its boundary.
    pub compactions: HashMap<String, Value>,
    /// How long each thinking block took (`thinkingDurationMs`), by its record.
    pub thinking_ms: HashMap<String, Value>,
}

#[cfg(test)]
pub(crate) fn compactions_from(file: &File, from: u64) -> HashMap<String, Value> {
    tail_facts(file, from).compactions
}

fn thinking_ms(line: &str, into: &mut HashMap<String, Value>) {
    #[derive(serde::Deserialize)]
    struct Timed {
        uuid: String,
        #[serde(rename = "thinkingDurationMs")]
        ms: u64,
    }
    if line.contains("\"thinkingDurationMs\"") {
        if let Ok(timed) = serde_json::from_str::<Timed>(line) {
            into.insert(timed.uuid, timed.ms.into());
        }
    }
}

/// `readCompactions(path, { fromByte })` and the thinking durations: every record from `from` to the end.
/// A read that fails keeps what is already complete, as the reference does.
pub(crate) fn tail_facts(file: &File, from: u64) -> TailFacts {
    let mut found = crate::basic::jsonl_parse::Compactions::default();
    let mut timed = HashMap::new();
    let mut feed = |bytes: &[u8]| {
        let line = String::from_utf8_lossy(bytes);
        found.feed(&line);
        thinking_ms(&line, &mut timed);
    };
    let mut offset = from;
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; CHUNK];
    loop {
        let Ok(got) = read_at(file, &mut chunk, offset) else { break };
        if got == 0 {
            break;
        }
        offset += got as u64;
        let mut s = 0;
        while let Some(l) = chunk[s..got].iter().position(|&b| b == b'\n').map(|x| x + s) {
            pending.extend_from_slice(&chunk[s..l]);
            feed(&pending);
            pending.clear();
            s = l + 1;
        }
        pending.extend_from_slice(&chunk[s..got]);
    }
    if !pending.is_empty() {
        feed(&pending);
    }
    TailFacts { compactions: found.found, thinking_ms: timed }
}

#[cfg(test)]
mod tests;
