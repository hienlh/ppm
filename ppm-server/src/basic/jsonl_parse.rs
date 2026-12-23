//! A Claude transcript's lines as the chat's messages: the reference's `parseJsonlTranscript`.
//!
//! It is not `chat::history::parse_transcript` (the SDK-history reader): it keeps meta records, shows thinking as its own
//! message, folds each tool result into the message that made the call, nests a subagent's events under its Agent card,
//! merges `<session>/subagents/*.jsonl` transcripts when `Options::session_dir` is given, and stamps a compaction's figures
//! on the summary that follows it.
use super::appearance::js_trim;
use regex::Regex;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::{json, Map, Number, Value};
use std::{collections::HashMap, sync::OnceLock};

/// A JSON value that keeps its keys in file order, so a tool result's text reads as the model wrote it.
#[derive(Clone)]
enum Ordered {
    Null,
    Bool(bool),
    Num(Number),
    Str(String),
    Arr(Vec<Ordered>),
    Obj(Vec<(String, Ordered)>),
}

impl Ordered {
    fn get(&self, key: &str) -> Option<&Ordered> {
        match self {
            Ordered::Obj(pairs) => pairs.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn is_str(&self, text: &str) -> bool {
        matches!(self, Ordered::Str(s) if s == text)
    }
}

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Ordered;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Ordered, E> {
                Ok(Ordered::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Ordered, E> {
                Ok(Ordered::Num(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Ordered, E> {
                Ok(Ordered::Num(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Ordered, E> {
                Ok(Number::from_f64(v).map(Ordered::Num).unwrap_or(Ordered::Null))
            }
            fn visit_str<E>(self, v: &str) -> Result<Ordered, E> {
                Ok(Ordered::Str(v.to_string()))
            }
            fn visit_string<E>(self, v: String) -> Result<Ordered, E> {
                Ok(Ordered::Str(v))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Ordered, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Ordered::Arr(items))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut pairs: Vec<(String, Ordered)> = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, Ordered>()? {
                    // A repeated key keeps its first place and the last value, as JSON.parse does.
                    match pairs.iter_mut().find(|(have, _)| *have == k) {
                        Some(slot) => slot.1 = v,
                        None => pairs.push((k, v)),
                    }
                }
                Ok(Ordered::Obj(pairs))
            }
        }
        d.deserialize_any(V)
    }
}

impl Serialize for Ordered {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Ordered::Null => s.serialize_unit(),
            Ordered::Bool(b) => s.serialize_bool(*b),
            Ordered::Num(n) => n.serialize(s),
            Ordered::Str(t) => s.serialize_str(t),
            Ordered::Arr(items) => {
                let mut seq = s.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Ordered::Obj(pairs) => {
                let mut map = s.serialize_map(Some(pairs.len()))?;
                for (k, v) in pairs {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("pattern"))
}

// ---- tool results as text (`stringifyToolResultContent`)

fn format_bytes(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{}KB", js_round(bytes as f64 / 1024.0))
    } else {
        format!("{bytes}B")
    }
}

/// `Math.round`: halves go up.
fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

fn image_placeholder(block: &Ordered) -> String {
    let data = block.get("source").and_then(|s| s.get("data"));
    match data {
        Some(Ordered::Str(d)) if !d.is_empty() => {
            let padding = if d.ends_with("==") { 2 } else if d.ends_with('=') { 1 } else { 0 };
            let bytes = ((d.encode_utf16().count() * 3) / 4).saturating_sub(padding);
            format!("[image · {}]", format_bytes(bytes))
        }
        _ => "[image]".to_string(),
    }
}

fn stringify_result(content: &Ordered) -> String {
    match content {
        Ordered::Str(t) => t.clone(),
        Ordered::Arr(blocks) => {
            let is_image = |b: &Ordered| matches!(b, Ordered::Obj(_)) && b.get("type").is_some_and(|t| t.is_str("image"));
            if !blocks.iter().any(is_image) {
                return serde_json::to_string(content).unwrap_or_default();
            }
            let rewritten: Vec<Ordered> = blocks
                .iter()
                .map(|b| {
                    if is_image(b) {
                        Ordered::Obj(vec![("type".into(), Ordered::Str("text".into())), ("text".into(), Ordered::Str(image_placeholder(b)))])
                    } else {
                        b.clone()
                    }
                })
                .collect();
            serde_json::to_string(&Ordered::Arr(rewritten)).unwrap_or_default()
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// A live `tool_result` block's output as the chat shows it, as TS yields it:
/// `stringifyToolResultContent(block.content ?? block.output ?? "")`. An MCP tool answers a block
/// array, which the tool card would otherwise get as an array and fail on.
pub(crate) fn tool_result_output(block: &Value) -> String {
    match [&block["content"], &block["output"]].into_iter().find(|v| !v.is_null()) {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => serde_json::from_value::<Ordered>(other.clone())
            .map(|content| stringify_result(&content))
            .unwrap_or_default(),
    }
}

// ---- one record as a message (`parseSessionMessage`)

pub(crate) fn strip_teammate_xml(text: &str) -> String {
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    static BLANKS: OnceLock<Regex> = OnceLock::new();
    if !text.contains("<teammate-message") {
        return text.to_string();
    }
    let without = re(&BLOCK, r"(?s)<teammate-message[^>]*>.*?</teammate-message>").replace_all(text, "");
    let squeezed = re(&BLANKS, r"\n{3,}").replace_all(&without, "\n\n");
    js_trim(&squeezed).to_string()
}

pub(crate) struct Msg {
    pub id: String,
    pub role: String,
    pub content: String,
    pub events: Option<Vec<Value>>,
    pub timestamp: Value,
    pub not_prompt: bool,
    pub compaction: Option<Value>,
    /// The sender and words of another Claude Code session's message (`basic::peer_message`).
    pub peer: Option<Value>,
}

impl Msg {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), json!(self.id));
        m.insert("role".into(), json!(self.role));
        m.insert("content".into(), json!(self.content));
        if let Some(events) = &self.events {
            m.insert("events".into(), Value::Array(events.clone()));
        }
        m.insert("timestamp".into(), self.timestamp.clone());
        m.insert("sdkUuid".into(), json!(self.id));
        if self.not_prompt {
            m.insert("notPrompt".into(), json!(true));
        }
        if let Some(c) = &self.compaction {
            m.insert("compaction".into(), c.clone());
        }
        if let Some(p) = &self.peer {
            m.insert("peer".into(), p.clone());
        }
        Value::Object(m)
    }
}

fn now_iso() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn is_error_message(entry: &Value, message: &Value) -> bool {
    static BAD: OnceLock<Regex> = OnceLock::new();
    if entry["isApiErrorMessage"] == true || entry["error"].is_string() {
        return true;
    }
    message["model"] == "<synthetic>"
        && message["content"].as_array().is_some_and(|blocks| {
            blocks.iter().any(|b| {
                b["type"] == "text"
                    && b["text"].as_str().is_some_and(|t| re(&BAD, r"(?i)Failed to authenticate|API Error: 40[13]|hit your limit|rate.?limit").is_match(t))
            })
        })
}

fn is_no_op_assistant(role: &str, message: &Value) -> bool {
    role == "assistant"
        && message["content"].as_array().is_some_and(|blocks| {
            !blocks.is_empty() && blocks.iter().all(|b| b["type"] == "text" && b["text"].as_str().is_some_and(|t| js_trim(t) == "No response requested."))
        })
}

/// `ordered_message` is the same record parsed with its key order (only read for tool results).
fn parse_message(entry: &Value, ordered_message: Option<&Ordered>) -> Msg {
    let message = &entry["message"];
    let role = entry["type"].as_str().unwrap_or("").to_string();
    let id = entry["uuid"].as_str().unwrap_or("").to_string();
    let timestamp = match &entry["timestamp"] {
        Value::Null => json!(now_iso()),
        other => other.clone(),
    };
    let blank = |timestamp: Value| Msg { id: id.clone(), role: role.clone(), content: String::new(), events: None, timestamp, not_prompt: false, compaction: None, peer: None };
    if is_error_message(entry, message) || is_no_op_assistant(&role, message) {
        return blank(timestamp);
    }
    let parent = entry["parent_tool_use_id"].as_str().filter(|p| !p.is_empty());
    let with_parent = |mut ev: Map<String, Value>| {
        if let Some(p) = parent {
            ev.insert("parentToolUseId".into(), json!(p));
        }
        Value::Object(ev)
    };
    let mut events: Vec<Value> = Vec::new();
    let mut text = String::new();
    if let Some(blocks) = message["content"].as_array() {
        for (at, block) in blocks.iter().enumerate() {
            let kind = block["type"].as_str().unwrap_or("");
            if kind == "text" && block["text"].is_string() {
                let raw = block["text"].as_str().unwrap_or("");
                let cleaned = if role == "assistant" { strip_teammate_xml(raw) } else { raw.to_string() };
                text.push_str(&cleaned);
                if role == "assistant" && !cleaned.is_empty() {
                    let mut ev = Map::new();
                    ev.insert("type".into(), json!("text"));
                    ev.insert("content".into(), json!(cleaned));
                    events.push(with_parent(ev));
                }
            } else if kind == "thinking" && block["thinking"].is_string() {
                let mut ev = Map::new();
                ev.insert("type".into(), json!("thinking"));
                ev.insert("content".into(), block["thinking"].clone());
                // No flags on an empty block: with them it would read as a marker and close the block before it.
                if block["thinking"] != "" {
                    let ms = super::thinking_block::only_ms(&message["content"], &entry["thinkingDurationMs"]);
                    super::thinking_block::mark_ended(&mut ev, block["signature"].as_str(), ms);
                }
                events.push(with_parent(ev));
            } else if kind == "tool_use" {
                let mut ev = Map::new();
                ev.insert("type".into(), json!("tool_use"));
                ev.insert("tool".into(), if block["name"].is_null() { json!("unknown") } else { block["name"].clone() });
                ev.insert("input".into(), if block["input"].is_null() { json!({}) } else { block["input"].clone() });
                if !block["id"].is_null() {
                    ev.insert("toolUseId".into(), block["id"].clone());
                }
                events.push(with_parent(ev));
            } else if kind == "tool_result" {
                let ordered_block = ordered_message.and_then(|m| m.get("content")).and_then(|c| match c {
                    Ordered::Arr(items) => items.get(at),
                    _ => None,
                });
                let wanted = |key: &str| ordered_block.and_then(|b| b.get(key)).filter(|v| !matches!(v, Ordered::Null));
                let output = match wanted("content").or_else(|| wanted("output")) {
                    Some(v) => stringify_result(v),
                    None => String::new(),
                };
                let mut ev = Map::new();
                ev.insert("type".into(), json!("tool_result"));
                ev.insert("output".into(), json!(output));
                ev.insert("isError".into(), json!(is_truthy(&block["is_error"])));
                if !block["tool_use_id"].is_null() {
                    ev.insert("toolUseId".into(), block["tool_use_id"].clone());
                }
                events.push(with_parent(ev));
            }
        }
    } else if let Some(t) = message["content"].as_str() {
        text = t.to_string();
    }
    if role == "user" && (events.iter().any(|e| e["type"] == "tool_result") || text.contains("<teammate-message")) {
        text.clear();
    }
    let content = if role == "user" { super::turns::strip_shared_context(&text) } else { text };
    let peer = if role == "user" { super::peer_message::peer_of(entry, &content) } else { None };
    Msg {
        id: id.clone(),
        role: role.clone(),
        content,
        events: if events.is_empty() { None } else { Some(events) },
        timestamp,
        not_prompt: role == "user" && super::turns::flagged(entry),
        compaction: None,
        peer,
    }
}

pub(crate) fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn ordered_of(v: &Value) -> Ordered {
    match v {
        Value::Null => Ordered::Null,
        Value::Bool(b) => Ordered::Bool(*b),
        Value::Number(n) => Ordered::Num(n.clone()),
        Value::String(t) => Ordered::Str(t.clone()),
        Value::Array(items) => Ordered::Arr(items.iter().map(ordered_of).collect()),
        Value::Object(map) => Ordered::Obj(map.iter().map(|(k, v)| (k.clone(), ordered_of(v))).collect()),
    }
}

/// `parseSessionMessage` over one message as the SDK's `getSessionMessages` shapes it
/// (`chat::claude_messages`): the record's own key order is the `Value`'s.
pub(crate) fn parse_sdk_message(message: &Value) -> Msg {
    let ordered = message["message"]["content"].is_array().then(|| ordered_of(&message["message"]));
    parse_message(message, ordered.as_ref())
}

/// Parse one JSONL record line into a `Msg` (preserving key order for `tool_result` blocks).
pub(crate) fn parse_entry_line(trimmed: &str, entry: &Value) -> Msg {
    let ordered: Option<Ordered> = if trimmed.contains("tool_result") {
        serde_json::from_str::<Ordered>(trimmed).ok()
    } else {
        None
    };
    parse_message(entry, ordered.as_ref().and_then(|o| o.get("message")))
}

// ---- folding results into their calls, and subagent events into their cards

pub(crate) fn merge_tool_results(parsed: Vec<Msg>) -> Vec<Msg> {
    let mut merged: Vec<Msg> = Vec::new();
    let mut callers: HashMap<String, usize> = HashMap::new();
    for msg in parsed {
        let only_results = msg.events.as_ref().is_some_and(|e| !e.is_empty() && e.iter().all(|ev| ev["type"] == "tool_result"));
        if only_results {
            let last = merged.iter().rposition(|m| m.role == "assistant");
            if let Some(last) = last.filter(|&l| merged[l].events.is_some()) {
                for event in msg.events.unwrap_or_default() {
                    let target = event["toolUseId"].as_str().and_then(|id| callers.get(id).copied()).unwrap_or(last);
                    merged[target].events.get_or_insert_with(Vec::new).push(event);
                }
                continue;
            }
        }
        if msg.role == "assistant" {
            for event in msg.events.iter().flatten() {
                if let (Some("tool_use"), Some(id)) = (event["type"].as_str(), event["toolUseId"].as_str()) {
                    callers.insert(id.to_string(), merged.len());
                }
            }
        }
        merged.push(msg);
    }
    merged
}

pub(crate) fn nest_across_messages(messages: &mut [Msg]) {
    // Every event gets a slot, so a card that is itself nested can still collect its own children.
    let mut slots: Vec<Option<Value>> = Vec::new();
    let mut place: Vec<Vec<usize>> = Vec::new();
    let mut parents: HashMap<String, usize> = HashMap::new();
    for msg in messages.iter() {
        let mut here = Vec::new();
        for ev in msg.events.iter().flatten() {
            if ev["type"] == "tool_use" && (ev["tool"] == "Agent" || ev["tool"] == "Task") {
                if let Some(id) = ev["toolUseId"].as_str().filter(|i| !i.is_empty()) {
                    parents.insert(id.to_string(), slots.len());
                }
            }
            here.push(slots.len());
            slots.push(Some(ev.clone()));
        }
        place.push(here);
    }
    if parents.is_empty() {
        return;
    }
    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut moved_slot = vec![false; slots.len()];
    for (m, here) in place.iter().enumerate() {
        let mut moved = 0;
        for (at, &slot) in here.iter().enumerate() {
            let _ = at;
            let ev = slots[slot].as_ref().expect("slot");
            let parent = ev["parentToolUseId"].as_str().and_then(|p| parents.get(p).copied());
            if let Some(parent) = parent.filter(|&p| p != slot) {
                children.entry(parent).or_default().push(slot);
                moved_slot[slot] = true;
                moved += 1;
            }
        }
        if moved == 0 {
            continue;
        }
        let kept = here.iter().filter(|&&s| !moved_slot[s]).count();
        if kept == 0 {
            messages[m].content.clear();
        }
    }
    fn build(slot: usize, slots: &mut Vec<Option<Value>>, children: &HashMap<usize, Vec<usize>>) -> Value {
        let mut ev = slots[slot].take().expect("slot");
        if let Some(kids) = children.get(&slot) {
            let built: Vec<Value> = kids.iter().map(|&k| build(k, slots, children)).collect();
            ev["children"] = Value::Array(built);
        }
        ev
    }
    for (m, here) in place.iter().enumerate() {
        let mut kept = Vec::new();
        let any_moved = here.iter().any(|&s| moved_slot[s]);
        for &slot in here {
            if !moved_slot[slot] {
                kept.push(build(slot, &mut slots, &children));
            }
        }
        if any_moved {
            messages[m].events = if kept.is_empty() { None } else { Some(kept) };
        } else if !here.is_empty() {
            messages[m].events = Some(kept);
        }
    }
}

// ---- compaction figures (`readCompactions`)

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|f| f.is_finite())
}

fn num(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9e15 {
        json!(f as i64)
    } else {
        json!(f)
    }
}

fn boundary(line: &str) -> Option<(String, Value)> {
    let entry: Value = serde_json::from_str(line).ok()?;
    if entry["type"] != "system" || entry["subtype"] != "compact_boundary" {
        return None;
    }
    let meta = entry.get("compactMetadata").filter(|m| !m.is_null())?;
    let uuid = entry["uuid"].as_str()?.to_string();
    let pre = finite(&meta["preTokens"]).unwrap_or(0.0);
    let post = finite(&meta["postTokens"]).unwrap_or(0.0);
    if pre <= 0.0 {
        return None;
    }
    let mut info = Map::new();
    info.insert("trigger".into(), json!(if meta["trigger"] == "manual" { "manual" } else { "auto" }));
    info.insert("preTokens".into(), num(pre));
    info.insert("postTokens".into(), num(post));
    info.insert("savedTokens".into(), num((pre - post).max(0.0)));
    if let Some(d) = meta["durationMs"].as_f64() {
        info.insert("durationMs".into(), num(d));
    }
    Some((uuid, Value::Object(info)))
}

/// `readCompactions` one line at a time: a boundary waits until a record names it as parent.
#[derive(Default)]
pub(crate) struct Compactions {
    pub found: HashMap<String, Value>,
    pending: Option<(String, Value)>,
}

impl Compactions {
    pub fn feed(&mut self, line: &str) {
        if line.contains("\"compact_boundary\"") {
            self.pending = boundary(line);
            return;
        }
        let Some((uuid, info)) = &self.pending else { return };
        if !line.contains(uuid.as_str()) {
            return;
        }
        let Ok(child) = serde_json::from_str::<Value>(line) else { return };
        if let (Some(own), Some(parent)) = (child["uuid"].as_str(), child["parentUuid"].as_str()) {
            if parent == uuid {
                self.found.insert(own.to_string(), info.clone());
                self.pending = None;
            }
        }
    }
}


// ---- the whole parse

pub(crate) struct Options<'a> {
    /// Stop at the line with this uuid (exclusive).
    pub before_uuid: Option<&'a str>,
    /// Keep only the stretch since the last compaction summary passed.
    pub one_segment: bool,
    /// Per-session directory (`<session>.jsonl` without `.jsonl`) whose `subagents/` transcripts
    /// are merged into Agent/Task cards.
    pub session_dir: Option<&'a std::path::Path>,
}

pub(crate) fn parse(lines: &[String], opts: &Options) -> Vec<Msg> {
    parse_lines(lines.iter().map(String::as_str), opts)
}

/// `readLines(file, fromByte, toByte)`: the lines of a byte window, each decoded with replacement.
/// A window starting inside a record drops what is left of it, by position (a record's tail can be a
/// smaller document that parses), and a last line with no newline yet is still yielded.
pub(crate) fn window_lines(file: std::fs::File, from: u64, to: Option<u64>) -> std::io::Result<WindowLines<std::fs::File>> {
    WindowLines::new(file, from, to)
}

/// The lines of a byte window. A read that fails ends the lines and is kept: `finish` hands it back,
/// so a history cut short by an I/O error is an error, not a shorter history (`readLines` throws).
pub(crate) struct WindowLines<R> {
    reader: std::io::BufReader<std::io::Take<R>>,
    partial: bool,
    raw: Vec<u8>,
    error: Option<std::io::Error>,
}

impl<R: std::io::Read + std::io::Seek> WindowLines<R> {
    pub(crate) fn new(mut file: R, from: u64, to: Option<u64>) -> std::io::Result<Self> {
        use std::io::SeekFrom;
        // One byte before the offset, so the first piece is always the partial record (empty when the
        // offset is a line start) and dropping it is unconditional.
        let start = from.saturating_sub(1);
        file.seek(SeekFrom::Start(start))?;
        let limit = to.map_or(u64::MAX, |t| t.saturating_sub(start));
        Ok(WindowLines { reader: std::io::BufReader::with_capacity(1 << 20, file.take(limit)), partial: from > 0, raw: Vec::new(), error: None })
    }

    /// The read error that ended the lines, if one did.
    pub(crate) fn finish(self) -> std::io::Result<()> {
        self.error.map_or(Ok(()), Err)
    }
}

impl<R: std::io::Read> Iterator for WindowLines<R> {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        use std::io::BufRead;
        if self.error.is_some() {
            return None;
        }
        loop {
            self.raw.clear();
            match self.reader.read_until(b'\n', &mut self.raw) {
                Ok(0) => return None,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.error = Some(e);
                    return None;
                }
            }
            let complete = self.raw.last() == Some(&b'\n');
            if complete {
                self.raw.pop();
            }
            if std::mem::take(&mut self.partial) {
                if complete {
                    continue;
                }
                return None;
            }
            return Some(String::from_utf8_lossy(&self.raw).into_owned());
        }
    }
}

/// `parseJsonlTranscript` over lines as they are read: one line held at a time, so what it costs is
/// the messages it keeps, not the transcript. Every line of the window still reaches the compaction
/// scan, the ones after `before_uuid` included, as `readCompactions` reads the whole window.
pub(crate) fn parse_lines<S: AsRef<str>>(lines: impl IntoIterator<Item = S>, opts: &Options) -> Vec<Msg> {
    let mut parsed: Vec<Msg> = Vec::new();
    let mut found = Compactions::default();
    let mut stopped = false;
    for line in lines {
        let line = line.as_ref();
        found.feed(line);
        if stopped {
            continue;
        }
        let trimmed = js_trim(line);
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else { continue };
        if opts.before_uuid.is_some_and(|b| entry["uuid"].as_str() == Some(b)) {
            stopped = true;
            continue;
        }
        if opts.one_segment && entry["isCompactSummary"] == true {
            parsed.clear();
        }
        // A busy chat records another session's message only as a queued command.
        if let Some(queued) = super::peer_message::queued_entry(&entry) {
            if queued["uuid"].as_str().is_some_and(|u| parsed.iter().all(|m| m.id != u)) {
                parsed.push(parse_message(&queued, None));
            }
            continue;
        }
        if entry["type"] != "user" && entry["type"] != "assistant" {
            continue;
        }
        if !entry["uuid"].as_str().is_some_and(|u| !u.is_empty()) || !is_truthy(&entry["message"]) {
            continue;
        }
        parsed.push(parse_entry_line(trimmed, &entry));
    }
    let mut merged = merge_tool_results(parsed);
    nest_across_messages(&mut merged);
    if let Some(dir) = opts.session_dir {
        super::subagent_merge::merge_subagent_children_msgs(dir, &mut merged);
    }
    let found = found.found;
    if !found.is_empty() {
        for msg in merged.iter_mut() {
            if let Some(info) = found.get(&msg.id) {
                msg.compaction = Some(info.clone());
            }
        }
    }
    merged.retain(|m| !js_trim(&m.content).is_empty() || m.events.as_ref().is_some_and(|e| !e.is_empty()));
    merged
}

#[cfg(test)]
mod window_tests {
    use super::*;

    /// Hands out `good` bytes, then fails every read.
    struct FailsAfter {
        data: std::io::Cursor<Vec<u8>>,
        good: u64,
    }

    impl std::io::Read for FailsAfter {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let left = self.good.saturating_sub(self.data.position());
            if left == 0 {
                return Err(std::io::Error::other("disk went away"));
            }
            let n = buf.len().min(left as usize);
            std::io::Read::read(&mut self.data, &mut buf[..n])
        }
    }

    impl std::io::Seek for FailsAfter {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            std::io::Seek::seek(&mut self.data, to)
        }
    }

    #[test]
    fn a_read_that_fails_after_one_line_ends_the_lines_and_finish_reports_it() {
        let data = b"{\"a\":1}\n{\"b\":2}\n".to_vec();
        let mut lines = WindowLines::new(FailsAfter { data: std::io::Cursor::new(data), good: 8 }, 0, None).unwrap();
        assert_eq!(lines.next().as_deref(), Some("{\"a\":1}"));
        assert_eq!(lines.next(), None);
        assert_eq!(lines.next(), None, "nothing is read after the error");
        assert_eq!(lines.finish().unwrap_err().to_string(), "disk went away");

        // A read that reaches the end is no error.
        let mut whole = WindowLines::new(std::io::Cursor::new(b"x\ny".to_vec()), 0, None).unwrap();
        assert_eq!((&mut whole).collect::<Vec<_>>(), ["x", "y"]);
        assert!(whole.finish().is_ok());
    }
    use std::io::Write;

    fn file(text: &str) -> std::fs::File {
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(text.as_bytes()).unwrap();
        f
    }

    fn lines(text: &str, from: u64, to: Option<u64>) -> Vec<String> {
        window_lines(file(text), from, to).unwrap().collect()
    }

    #[test]
    fn a_window_drops_the_record_it_starts_inside_by_position() {
        let text = "{\"a\":1}\n{\"b\":{\"c\":2}}\n{\"d\":3}\n";
        assert_eq!(lines(text, 0, None), ["{\"a\":1}", "{\"b\":{\"c\":2}}", "{\"d\":3}"]);
        // Inside the second record: its tail `{"c":2}}` parses as a document, and is still dropped.
        assert_eq!(lines(text, 13, None), ["{\"d\":3}"]);
        // Exactly on a line start: nothing is lost.
        assert_eq!(lines(text, 8, None), ["{\"b\":{\"c\":2}}", "{\"d\":3}"]);
        // Ending at a line start leaves that record out.
        assert_eq!(lines(text, 0, Some(8)), ["{\"a\":1}"]);
        assert_eq!(lines(text, 8, Some(22)), ["{\"b\":{\"c\":2}}"]);
        // An end inside a record keeps its head, as the reference's reader does (callers end on line starts).
        assert_eq!(lines(text, 8, Some(24)), ["{\"b\":{\"c\":2}}", "{\""]);
    }

    #[test]
    fn a_last_line_with_no_newline_is_read_unless_the_window_started_inside_it() {
        assert_eq!(lines("{\"a\":1}\n{\"b\":2}", 0, None), ["{\"a\":1}", "{\"b\":2}"]);
        assert!(lines("{\"a\":1}{\"b\":2}", 3, None).is_empty());
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(b"a\n\xff\n").unwrap();
        assert_eq!(window_lines(f, 0, None).unwrap().collect::<Vec<_>>(), ["a", "\u{fffd}"]);
    }

    #[test]
    fn the_whole_parse_over_a_window_matches_the_parse_over_its_lines() {
        let mut text = String::new();
        for n in 0..50 {
            text += &serde_json::json!({"type": "user", "uuid": format!("u{n}"), "timestamp": "2026-11-01T08:00:00.000Z", "message": {"role": "user", "content": format!("question {n}")}}).to_string();
            text.push('\n');
            if n == 20 {
                text += &serde_json::json!({"type": "system", "subtype": "compact_boundary", "uuid": "b", "compactMetadata": {"trigger": "auto", "preTokens": 5}}).to_string();
                text.push('\n');
                text += &serde_json::json!({"type": "user", "uuid": "s", "parentUuid": "b", "timestamp": "2026-11-01T08:00:01.000Z", "isCompactSummary": true, "message": {"role": "user", "content": "Summary."}}).to_string();
                text.push('\n');
            }
        }
        let all: Vec<String> = text.lines().map(str::to_owned).collect();
        let options = Options { before_uuid: Some("u40"), one_segment: true, session_dir: None };
        let streamed: Vec<Value> = parse_lines(window_lines(file(&text), 0, None).unwrap(), &options).iter().map(Msg::to_value).collect();
        let held: Vec<Value> = parse(&all, &options).iter().map(Msg::to_value).collect();
        assert_eq!(streamed, held);
        assert_eq!(streamed.first().unwrap()["id"], "s");
        assert!(streamed.first().unwrap()["compaction"].is_object(), "the boundary's figures reach its summary");
        assert_eq!(streamed.last().unwrap()["id"], "u39");
    }
}

#[cfg(test)]
#[path = "jsonl_narration_tests.rs"]
mod narration_tests;

#[cfg(test)]
mod live_tool_result_tests {
    use super::*;

    /// ppm/56: a live `tool_result` reached the tool card as an MCP tool's block array, and the card's
    /// `output.split` threw; the reference sends `stringifyToolResultContent(content ?? output ?? "")`.
    #[test]
    fn a_live_tool_result_is_always_text() {
        let blocks = json!([{"type": "text", "text": "MsgID,UserID\n1,U1"}, {"type": "text", "text": "two"}]);
        assert_eq!(
            tool_result_output(&json!({"type": "tool_result", "content": blocks})),
            r#"[{"type":"text","text":"MsgID,UserID\n1,U1"},{"type":"text","text":"two"}]"#,
        );
        // Keys stay in the order the CLI wrote them, as `JSON.stringify` keeps them.
        assert_eq!(tool_result_output(&json!({"content": [{"text": "b", "type": "text"}]})), r#"[{"text":"b","type":"text"}]"#);
        assert_eq!(tool_result_output(&json!({"content": "plain"})), "plain");
        // `content ?? output ?? ""`.
        assert_eq!(tool_result_output(&json!({"content": null, "output": "from output"})), "from output");
        assert_eq!(tool_result_output(&json!({"type": "tool_result"})), "");
        assert_eq!(tool_result_output(&json!({"content": {"ok": true}})), r#"{"ok":true}"#);
    }

    #[test]
    fn an_image_in_a_live_tool_result_becomes_its_placeholder() {
        let content = json!([
            {"type": "text", "text": "shot"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAA="}},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png"}},
        ]);
        assert_eq!(
            tool_result_output(&json!({"content": content})),
            r#"[{"type":"text","text":"shot"},{"type":"text","text":"[image · 2B]"},{"type":"text","text":"[image]"}]"#,
        );
    }
}
