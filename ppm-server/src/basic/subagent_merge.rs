//! Subagent transcript indexing, history merging, background-agent status stamping, and live nested
//! subagent tailing for Claude sessions.
//!
//! Exact port of pinned TS (`b22b8718`):
//! - `src/services/team-member-activity/subagent-transcript-index.ts` (`listSubagentTranscripts`, `groupSubagentsByCard`)
//! - `src/services/subagent-transcript-merger.ts` (`createAgentTranscriptLineParser`, `parseAgentTranscriptTimed`, `mergeSubagentChildren`)
//! - `src/shared/background-agent-status.ts` (`isAsyncAgentLaunchAck`, `parseTaskNotifications`, `applyBackgroundAgentStatus`)
//! - `src/services/nested-subagent-spy.ts` (`NestedSubagentSpy`)
use super::appearance::js_trim;
use super::jsonl_parse::{is_truthy, parse_entry_line, Msg};
use super::subagent_stream::parse_oversized_record;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io::{BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::UNIX_EPOCH,
};

/// Payload guards matching TS `subagent-transcript-merger.ts`.
pub(crate) const MAX_CHILDREN_PER_AGENT: usize = 2000;
pub(crate) const MAX_CHILD_OUTPUT_CHARS: usize = 50_000;
/// Bounded read chunk size so transcripts >50 MiB stream in fixed-size chunks without OOM.
const READ_CHUNK_BYTES: usize = 1024 * 1024;
/// Lines larger than this stream straight from `[line_start, line_end)` via `subagent_stream`
/// (64 KiB `BufReader`) instead of buffering the whole line in memory.
const MAX_BUFFERED_LINE_BYTES: usize = 2 * 1024 * 1024;
const STREAM_BUF_BYTES: usize = 64 * 1024;
const MAX_META_BYTES: u64 = 1024 * 1024;
const LAUNCH_ACK: &str = "Async agent launched successfully";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubagentTranscriptEntry {
    pub name: Option<String>,
    pub agent_type: Option<String>,
    pub description: Option<String>,
    pub model: Option<String>,
    pub tool_use_id: Option<String>,
    pub agent_id: String,
    pub parent_agent_id: Option<String>,
    pub transcript_path: PathBuf,
    pub size_bytes: u64,
    pub modified_at_ms: i64,
}

fn non_empty_str(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Read every `*.meta.json` in `subagents_dir` paired with a sibling regular `*.jsonl` file.
/// Uses `open_regular_nofollow` on both files so symlinks escaping the folder are skipped.
pub(crate) fn list_subagent_transcripts(subagents_dir: &Path) -> Vec<SubagentTranscriptEntry> {
    let Ok(rd) = std::fs::read_dir(subagents_dir) else {
        return Vec::new();
    };
    let mut files: Vec<String> = rd
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.ends_with(".meta.json"))
        .collect();
    files.sort();

    let mut out = Vec::new();
    for file in files {
        let Some(stem) = file.strip_suffix(".meta.json") else {
            continue;
        };
        let transcript_path = subagents_dir.join(format!("{stem}.jsonl"));
        let Ok(transcript_file) = crate::platform::open_regular_nofollow(&transcript_path) else {
            continue;
        };
        let (size_bytes, modified_at_ms) = match transcript_file.metadata() {
            Ok(st) if st.is_file() => {
                let mtime = st
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                (st.len(), mtime)
            }
            _ => continue,
        };

        let meta: Value = crate::platform::open_regular_nofollow(&subagents_dir.join(&file))
            .ok()
            .and_then(|f| {
                let mut raw = Vec::new();
                f.take(MAX_META_BYTES).read_to_end(&mut raw).ok()?;
                serde_json::from_slice::<Value>(&raw).ok()
            })
            .unwrap_or_else(|| json!({}));

        let agent_id = stem.strip_prefix("agent-").unwrap_or(stem).to_owned();
        out.push(SubagentTranscriptEntry {
            name: non_empty_str(&meta["name"]),
            agent_type: non_empty_str(&meta["agentType"]),
            description: non_empty_str(&meta["description"]),
            model: non_empty_str(&meta["model"]),
            tool_use_id: non_empty_str(&meta["toolUseId"]),
            agent_id,
            parent_agent_id: non_empty_str(&meta["parentAgentId"]),
            transcript_path,
            size_bytes,
            modified_at_ms,
        });
    }
    out
}

/// Group every subagent transcript under its root session-level Agent/Task card's `toolUseId`.
/// Entries in each group are ordered root first, then descendants by depth (stable on ties).
/// Orphans (missing parent meta), roots without `toolUseId`, and cycles are dropped.
pub(crate) fn group_subagents_by_card(
    subagents_dir: &Path,
) -> HashMap<String, Vec<SubagentTranscriptEntry>> {
    group_subagents_by_card_ordered(subagents_dir).into_iter().collect()
}

/// `group_subagents_by_card` in the order each card's first transcript is listed, as the reference's `Map`.
pub(crate) fn group_subagents_by_card_ordered(
    subagents_dir: &Path,
) -> Vec<(String, Vec<SubagentTranscriptEntry>)> {
    let entries = list_subagent_transcripts(subagents_dir);
    let by_id: HashMap<&str, &SubagentTranscriptEntry> =
        entries.iter().map(|e| (e.agent_id.as_str(), e)).collect();

    let root_of = |entry: &SubagentTranscriptEntry| -> Option<(String, usize)> {
        let mut cur = entry;
        let mut depth = 0usize;
        let mut seen = HashSet::new();
        while let Some(pid) = cur.parent_agent_id.as_deref().filter(|s| !s.is_empty()) {
            if !seen.insert(cur.agent_id.as_str()) {
                return None; // cyclic metas
            }
            let Some(&parent) = by_id.get(pid) else {
                return None; // parent meta missing
            };
            cur = parent;
            depth += 1;
        }
        cur.tool_use_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|id| (id.to_owned(), depth))
    };

    let mut groups: Vec<(String, Vec<(SubagentTranscriptEntry, usize)>)> = Vec::new();
    for entry in &entries {
        let Some((root_key, depth)) = root_of(entry) else {
            continue;
        };
        match groups.iter_mut().find(|(k, _)| *k == root_key) {
            Some((_, list)) => list.push((entry.clone(), depth)),
            None => groups.push((root_key, vec![(entry.clone(), depth)])),
        }
    }

    groups
        .into_iter()
        .map(|(key, mut list)| {
            list.sort_by_key(|(_, depth)| *depth);
            (key, list.into_iter().map(|(e, _)| e).collect())
        })
        .collect()
}

/// One child event plus the transcript record time it came from (epoch ms).
#[derive(Clone, Debug)]
pub(crate) struct TimedChatEvent {
    pub ts: i64,
    pub ev: Value,
}

fn parse_iso_ms(text: &str) -> Option<i64> {
    text.parse::<jiff::Timestamp>()
        .ok()
        .map(|t| t.as_millisecond())
}

/// Truncate a string at `max_units` UTF-16 code units (matching JS `str.length` / `str.slice`),
/// returning `Some(truncated + "\n… [truncated]")` only when over the limit.
fn truncate_child_output(s: &str, max_units: usize) -> Option<String> {
    if s.len() <= max_units {
        return None;
    }
    let mut units = 0usize;
    let mut cut_byte = None;
    for (byte_idx, ch) in s.char_indices() {
        let w = ch.len_utf16();
        if units + w > max_units {
            cut_byte = Some(byte_idx);
            break;
        }
        units += w;
    }
    let cut = cut_byte?;
    let mut out = String::with_capacity(cut + 16);
    out.push_str(&s[..cut]);
    out.push_str("\n… [truncated]");
    Some(out)
}

/// Incremental parser for one agent transcript (`createAgentTranscriptLineParser`).
pub(crate) struct AgentTranscriptLineParser {
    is_first_user: bool,
    max_events: usize,
    emitted: usize,
    last_ts: i64,
}

impl AgentTranscriptLineParser {
    pub(crate) fn new(mid_file: bool, max_events: usize) -> Self {
        Self {
            is_first_user: !mid_file,
            max_events,
            emitted: 0,
            last_ts: 0,
        }
    }

    pub(crate) fn is_full(&self) -> bool {
        self.emitted >= self.max_events
    }

    pub(crate) fn feed(&mut self, line: &str) -> Vec<TimedChatEvent> {
        let mut out = Vec::new();
        let trimmed = js_trim(line);
        if trimmed.is_empty() || self.emitted >= self.max_events {
            return out;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            return out;
        };
        let kind = entry["type"].as_str().unwrap_or("");
        if kind != "user" && kind != "assistant" {
            return out;
        }
        if !is_truthy(&entry["message"]) {
            return out;
        }
        // First user record is the spawn prompt — skipped unless it carries a tool_result,
        // BEFORE updating `last_ts` so untimed following records inherit 0 (matches TS).
        if kind == "user" && self.is_first_user {
            self.is_first_user = false;
            let has_tool_result = entry["message"]["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_result"));
            if !has_tool_result {
                return out;
            }
        }
        if let Some(ts) = entry["timestamp"].as_str().and_then(parse_iso_ms) {
            self.last_ts = ts;
        }
        let parsed = parse_entry_line(trimmed, &entry);
        for mut ev in parsed.events.unwrap_or_default() {
            if self.emitted >= self.max_events {
                break;
            }
            if ev["type"] == "tool_result" {
                if let Some(truncated) = ev["output"]
                    .as_str()
                    .and_then(|s| truncate_child_output(s, MAX_CHILD_OUTPUT_CHARS))
                {
                    ev["output"] = Value::String(truncated);
                }
            }
            out.push(TimedChatEvent { ts: self.last_ts, ev });
            self.emitted += 1;
        }
        out
    }

    /// Stream-parse an oversized line sitting at `[start, end)` in `path` with O(1) memory,
    /// applying the exact same spawn-prompt skip, timestamp inheritance, and event cap as `feed`.
    pub(crate) fn feed_oversized_range(&mut self, path: &Path, start: u64, end: u64) -> Vec<TimedChatEvent> {
        let mut out = Vec::new();
        if self.is_full() || end <= start {
            return out;
        }
        let Ok(mut file) = crate::platform::open_regular_nofollow(path) else {
            return out;
        };
        if file.seek(SeekFrom::Start(start)).is_err() {
            return out;
        }
        let reader = BufReader::with_capacity(STREAM_BUF_BYTES, file.take(end - start));
        let Some(rec) = parse_oversized_record(reader) else {
            return out;
        };
        if (rec.kind != "user" && rec.kind != "assistant") || !rec.has_message {
            return out;
        }
        if rec.kind == "user" && self.is_first_user {
            self.is_first_user = false;
            if !rec.has_tool_result {
                return out;
            }
        }
        if let Some(ts) = rec.timestamp.as_deref().and_then(parse_iso_ms) {
            self.last_ts = ts;
        }
        for ev in rec.events {
            if self.emitted >= self.max_events {
                break;
            }
            out.push(TimedChatEvent { ts: self.last_ts, ev });
            self.emitted += 1;
        }
        out
    }
}

enum ChunkLine<'a> {
    Normal(&'a str),
    Oversized(u64, u64),
}

struct ChunkLineState {
    line_start_offset: u64,
    pending: Vec<u8>,
    oversized_line: bool,
}

impl ChunkLineState {
    fn new() -> Self {
        Self {
            line_start_offset: 0,
            pending: Vec::new(),
            oversized_line: false,
        }
    }

    /// Feed raw bytes from a chunk starting at file offset `chunk_start_offset`.
    /// Normal lines (<= `MAX_BUFFERED_LINE_BYTES`) emit `ChunkLine::Normal`; oversized lines emit
    /// `ChunkLine::Oversized(start, end)` with their exact byte range on disk once `\n` lands.
    fn push(
        &mut self,
        chunk_start_offset: u64,
        chunk: &[u8],
        mut on_item: impl FnMut(ChunkLine<'_>),
    ) {
        let mut start = 0usize;
        for (idx, &b) in chunk.iter().enumerate() {
            if b != b'\n' {
                continue;
            }
            let seg = &chunk[start..idx];
            let nl_offset = chunk_start_offset + idx as u64;
            start = idx + 1;
            let line_start = self.line_start_offset;
            self.line_start_offset = nl_offset + 1;
            if self.oversized_line {
                self.oversized_line = false;
                self.pending.clear();
                on_item(ChunkLine::Oversized(line_start, nl_offset));
                continue;
            }
            if self.pending.is_empty() {
                if seg.len() <= MAX_BUFFERED_LINE_BYTES {
                    on_item(ChunkLine::Normal(&String::from_utf8_lossy(seg)));
                } else {
                    on_item(ChunkLine::Oversized(line_start, nl_offset));
                }
            } else if self.pending.len().saturating_add(seg.len()) <= MAX_BUFFERED_LINE_BYTES {
                self.pending.extend_from_slice(seg);
                let line = String::from_utf8_lossy(&self.pending).into_owned();
                self.pending.clear();
                on_item(ChunkLine::Normal(&line));
            } else {
                self.pending.clear();
                on_item(ChunkLine::Oversized(line_start, nl_offset));
            }
        }
        let rem = &chunk[start..];
        if rem.is_empty() || self.oversized_line {
            return;
        }
        if self.pending.len().saturating_add(rem.len()) > MAX_BUFFERED_LINE_BYTES {
            self.pending.clear();
            self.oversized_line = true;
        } else {
            self.pending.extend_from_slice(rem);
        }
    }
}

/// Parse one whole agent transcript into timed child events (file order), streaming in bounded
/// 1 MiB chunks and stream-parsing any oversized single record directly from disk with O(1) RAM.
pub(crate) fn parse_agent_transcript_timed(path: &Path) -> Vec<TimedChatEvent> {
    let Ok(mut file) = crate::platform::open_regular_nofollow(path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    if !meta.is_file() {
        return Vec::new();
    }
    let mut parser = AgentTranscriptLineParser::new(false, MAX_CHILDREN_PER_AGENT);
    let mut out = Vec::new();
    let mut state = ChunkLineState::new();
    let mut pos = 0u64;
    let mut buf = vec![0u8; READ_CHUNK_BYTES];
    loop {
        if parser.is_full() {
            break;
        }
        let Ok(n) = file.read(&mut buf) else { break };
        if n == 0 {
            break;
        }
        let chunk_start = pos;
        pos += n as u64;
        state.push(chunk_start, &buf[..n], |item| {
            if parser.is_full() {
                return;
            }
            match item {
                ChunkLine::Normal(line) => out.extend(parser.feed(line)),
                ChunkLine::Oversized(lstart, lend) => {
                    out.extend(parser.feed_oversized_range(path, lstart, lend))
                }
            }
        });
    }
    if !parser.is_full() {
        if state.oversized_line && pos > state.line_start_offset {
            out.extend(parser.feed_oversized_range(path, state.line_start_offset, pos));
        } else if !state.pending.is_empty() {
            let line = String::from_utf8_lossy(&state.pending).into_owned();
            out.extend(parser.feed(&line));
        }
    }
    out
}

fn merge_events_with_groups(
    events: &mut [Value],
    groups: &HashMap<String, Vec<SubagentTranscriptEntry>>,
) {
    for ev in events.iter_mut() {
        if ev["type"] != "tool_use"
            || !matches!(ev["tool"].as_str(), Some("Agent" | "Task"))
        {
            continue;
        }
        let Some(tool_use_id) = ev["toolUseId"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(group) = groups.get(tool_use_id) else {
            continue;
        };
        ev["transcriptAvailable"] = json!(true);
        let mut timed = Vec::new();
        for agent in group {
            timed.extend(parse_agent_transcript_timed(&agent.transcript_path));
        }
        // Rust's slice sort is stable: same-timestamp events keep transcript order.
        timed.sort_by_key(|t| t.ts);
        if !timed.is_empty() {
            ev["children"] = Value::Array(timed.into_iter().map(|t| t.ev).collect());
        }
    }
}

/// Attach `<session_dir>/subagents/*.jsonl` children to matching Agent/Task `tool_use` events on `Msg`s.
pub(crate) fn merge_subagent_children_msgs(session_dir: &Path, messages: &mut [Msg]) {
    let groups = group_subagents_by_card(&session_dir.join("subagents"));
    if groups.is_empty() {
        return;
    }
    for msg in messages.iter_mut() {
        if let Some(events) = msg.events.as_mut() {
            merge_events_with_groups(events, &groups);
        }
    }
}

/// Attach `<session_dir>/subagents/*.jsonl` children to matching Agent/Task `tool_use` events on JSON messages.
/// Only the tests use this form now; every history path merges parsed messages through
/// `merge_subagent_children_msgs`, which shares `merge_events_with_groups` with it.
#[cfg(test)]
pub(crate) fn merge_subagent_children_values(session_dir: &Path, messages: &mut [Value]) {
    let groups = group_subagents_by_card(&session_dir.join("subagents"));
    if groups.is_empty() {
        return;
    }
    for msg in messages.iter_mut() {
        if let Some(events) = msg.get_mut("events").and_then(Value::as_array_mut) {
            merge_events_with_groups(events, &groups);
        }
    }
}

// ---- Background agent status (`src/shared/background-agent-status.ts`) ----

pub(crate) fn is_async_agent_launch_ack(output: Option<&str>) -> bool {
    output.is_some_and(|s| s.contains(LAUNCH_ACK))
}

fn is_terminal_agent_status(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "stopped")
}

pub(crate) fn parse_task_notifications(content: &str) -> HashMap<String, &'static str> {
    static NOTIF_RE: OnceLock<Regex> = OnceLock::new();
    static TOOL_ID_RE: OnceLock<Regex> = OnceLock::new();
    static STATUS_RE: OnceLock<Regex> = OnceLock::new();
    let mut out = HashMap::new();
    if !content.contains("<task-notification>") {
        return out;
    }
    let notif_re = NOTIF_RE
        .get_or_init(|| Regex::new(r"(?s)<task-notification>(.*?)</task-notification>").unwrap());
    let id_re =
        TOOL_ID_RE.get_or_init(|| Regex::new(r"(?s)<tool-use-id>(.*?)</tool-use-id>").unwrap());
    let status_re = STATUS_RE.get_or_init(|| Regex::new(r"(?s)<status>(.*?)</status>").unwrap());
    for caps in notif_re.captures_iter(content) {
        let body = &caps[1];
        let Some(tool_use_id) = id_re
            .captures(body)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(status) = status_re
            .captures(body)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim())
        else {
            continue;
        };
        if !is_terminal_agent_status(status) {
            continue;
        }
        let canonical = match status {
            "completed" => "completed",
            "failed" => "failed",
            "stopped" => "stopped",
            _ => continue,
        };
        out.insert(tool_use_id.to_owned(), canonical);
    }
    out
}

/// Stamp `bgStatus` onto backgrounded Agent/Task `tool_use` events from `<task-notification>` user messages.
pub(crate) fn apply_background_agent_status(messages: &mut [Value]) {
    let mut statuses: HashMap<String, &'static str> = HashMap::new();
    for msg in messages.iter() {
        // Another session's words quote no notification of this chat's own agents.
        if msg["role"] != "user" || !msg["peer"].is_null() {
            continue;
        }
        let Some(content) = msg["content"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        for (id, status) in parse_task_notifications(content) {
            statuses.insert(id, status);
        }
    }
    if statuses.is_empty() {
        return;
    }
    for msg in messages.iter_mut() {
        let Some(events) = msg.get_mut("events").and_then(Value::as_array_mut) else {
            continue;
        };
        for ev in events.iter_mut() {
            if ev["type"] != "tool_use"
                || !matches!(ev["tool"].as_str(), Some("Agent" | "Task"))
            {
                continue;
            }
            if let Some(status) = ev["toolUseId"].as_str().and_then(|id| statuses.get(id)) {
                ev["bgStatus"] = json!(status);
            }
        }
    }
}

// ---- Live nested subagent spy (`src/services/nested-subagent-spy.ts`) ----

struct TranscriptTail {
    bytes_read: u64,
    lines: ChunkLineState,
    parser: AgentTranscriptLineParser,
}

struct CardSpy {
    tails: HashMap<String, TranscriptTail>,
}

/// Tails nested subagent transcripts (`parentAgentId` set) under `<session_dir>/subagents/` for
/// open top-level Agent/Task cards and emits child events stamped with `parentToolUseId = card_id`.
pub(crate) struct NestedSubagentSpy {
    subagents_dir: PathBuf,
    cards: HashMap<String, CardSpy>,
    card_order: Vec<String>,
}

/// Stream any bytes appended to `path` since `tail.bytes_read` in bounded `READ_CHUNK_BYTES` chunks
/// (no total-file cap), stream-parsing any oversized single record directly from disk.
fn drain_appended(path: &Path, tail: &mut TranscriptTail, card_id: &str, emitted: &mut Vec<Value>) {
    let Ok(mut file) = crate::platform::open_regular_nofollow(path) else {
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    let size = meta.len();
    if size <= tail.bytes_read {
        return;
    }
    if tail.parser.is_full() {
        tail.bytes_read = size;
        tail.lines.pending.clear();
        tail.lines.oversized_line = false;
        tail.lines.line_start_offset = size;
        return;
    }
    if file.seek(SeekFrom::Start(tail.bytes_read)).is_err() {
        return;
    }
    let mut buf = vec![0u8; READ_CHUNK_BYTES];
    while tail.bytes_read < size && !tail.parser.is_full() {
        let to_read = ((size - tail.bytes_read) as usize).min(READ_CHUNK_BYTES);
        let Ok(n) = file.read(&mut buf[..to_read]) else {
            break;
        };
        if n == 0 {
            break;
        }
        let chunk_start = tail.bytes_read;
        tail.bytes_read += n as u64;
        tail.lines.push(chunk_start, &buf[..n], |item| {
            let timed_list = match item {
                ChunkLine::Normal(line) => tail.parser.feed(line),
                ChunkLine::Oversized(lstart, lend) => {
                    tail.parser.feed_oversized_range(path, lstart, lend)
                }
            };
            for timed in timed_list {
                emitted.push(stamp_parent_tool_use_id(timed.ev, card_id));
            }
        });
    }
    if tail.parser.is_full() {
        tail.bytes_read = size;
        tail.lines.pending.clear();
        tail.lines.oversized_line = false;
        tail.lines.line_start_offset = size;
    }
}

fn stamp_parent_tool_use_id(mut ev: Value, card_tool_use_id: &str) -> Value {
    if matches!(
        ev["type"].as_str(),
        Some("text" | "thinking" | "tool_use" | "tool_result")
    ) {
        ev["parentToolUseId"] = json!(card_tool_use_id);
    }
    ev
}

impl NestedSubagentSpy {
    pub(crate) fn new(session_dir: PathBuf) -> Self {
        Self {
            subagents_dir: session_dir.join("subagents"),
            cards: HashMap::new(),
            card_order: Vec::new(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    pub(crate) fn start_card(&mut self, card_tool_use_id: &str) {
        if self.cards.contains_key(card_tool_use_id) {
            return;
        }
        self.cards.insert(
            card_tool_use_id.to_owned(),
            CardSpy { tails: HashMap::new() },
        );
        self.card_order.push(card_tool_use_id.to_owned());
    }

    /// One poll across all open cards: scan `subagents/` once, drain appended lines from nested agents.
    pub(crate) fn tick(&mut self) -> Vec<Value> {
        if self.cards.is_empty() {
            return Vec::new();
        }
        let groups = group_subagents_by_card(&self.subagents_dir);
        if groups.is_empty() {
            return Vec::new();
        }
        let mut emitted = Vec::new();
        for card_id in &self.card_order {
            let Some(card) = self.cards.get_mut(card_id) else {
                continue;
            };
            let Some(group) = groups.get(card_id) else {
                continue;
            };
            for agent in group {
                // Depth-1 (the card's own agent) is already streamed live by the CLI.
                if agent.parent_agent_id.is_none() {
                    continue;
                }
                let tail = card.tails.entry(agent.agent_id.clone()).or_insert_with(|| {
                    TranscriptTail {
                        bytes_read: 0,
                        lines: ChunkLineState::new(),
                        parser: AgentTranscriptLineParser::new(false, MAX_CHILDREN_PER_AGENT),
                    }
                });
                drain_appended(&agent.transcript_path, tail, card_id, &mut emitted);
            }
        }
        emitted
    }

    /// Final drain and stop for one open card.
    pub(crate) fn stop_card(&mut self, card_tool_use_id: &str) -> Vec<Value> {
        if !self.cards.contains_key(card_tool_use_id) {
            return Vec::new();
        }
        let drained = self.tick();
        self.cards.remove(card_tool_use_id);
        self.card_order.retain(|id| id != card_tool_use_id);
        drained
    }

    /// Final drain and stop for every open card in the session.
    pub(crate) fn stop_all(&mut self) -> Vec<Value> {
        if self.cards.is_empty() {
            return Vec::new();
        }
        let drained = self.tick();
        self.cards.clear();
        self.card_order.clear();
        drained
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::io::Write;

    fn write_agent(dir: &Path, id: &str, meta: Value, lines: &[Value]) {
        fs::write(
            dir.join(format!("agent-{id}.meta.json")),
            serde_json::to_string(&meta).unwrap(),
        )
        .unwrap();
        let mut body = String::new();
        for l in lines {
            body.push_str(&serde_json::to_string(l).unwrap());
            body.push('\n');
        }
        fs::write(dir.join(format!("agent-{id}.jsonl")), body).unwrap();
    }

    #[test]
    fn group_subagents_by_card_matches_ts_all_cases() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        // 1. Chain r -> c -> g keyed by root's toolUseId, root first then by depth
        write_agent(dir, "r", json!({"toolUseId": "toolu_card", "spawnDepth": 1}), &[]);
        write_agent(dir, "c", json!({"parentAgentId": "r", "spawnDepth": 2}), &[]);
        write_agent(dir, "g", json!({"parentAgentId": "c", "spawnDepth": 3}), &[]);
        let groups = group_subagents_by_card(dir);
        let ids: Vec<&str> = groups["toolu_card"].iter().map(|e| e.agent_id.as_str()).collect();
        assert_eq!(ids, vec!["r", "c", "g"]);
        assert!(groups["toolu_card"][0].parent_agent_id.is_none());
        assert_eq!(groups["toolu_card"][1].parent_agent_id.as_deref(), Some("r"));

        // 2. Separate cards + nested agent with local toolUseId still attaches to root card
        let tmp2 = tempfile::tempdir().unwrap();
        write_agent(tmp2.path(), "a", json!({"toolUseId": "toolu_a"}), &[]);
        write_agent(tmp2.path(), "b", json!({"toolUseId": "toolu_b"}), &[]);
        write_agent(tmp2.path(), "a2", json!({"toolUseId": "toolu_local", "parentAgentId": "a"}), &[]);
        let g2 = group_subagents_by_card(tmp2.path());
        assert_eq!(
            g2["toolu_a"].iter().map(|e| e.agent_id.as_str()).collect::<Vec<_>>(),
            vec!["a", "a2"]
        );
        assert_eq!(
            g2["toolu_b"].iter().map(|e| e.agent_id.as_str()).collect::<Vec<_>>(),
            vec!["b"]
        );
        assert!(!g2.contains_key("toolu_local"));

        // 3. Drops orphans, roots without toolUseId, and cycles
        let tmp3 = tempfile::tempdir().unwrap();
        write_agent(tmp3.path(), "orphan", json!({"parentAgentId": "missing"}), &[]);
        write_agent(tmp3.path(), "noid", json!({}), &[]);
        write_agent(tmp3.path(), "x", json!({"parentAgentId": "y"}), &[]);
        write_agent(tmp3.path(), "y", json!({"parentAgentId": "x"}), &[]);
        assert!(group_subagents_by_card(tmp3.path()).is_empty());

        // 4. Missing dir returns empty
        assert!(group_subagents_by_card(&tmp3.path().join("nope")).is_empty());
    }

    #[test]
    fn merge_subagent_children_interleaves_nested_by_timestamp_and_stamps_available() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("subagents");
        fs::create_dir_all(&sub).unwrap();

        // Depth-1 agent with spawn prompt skipped
        write_agent(
            &sub,
            "a1",
            json!({"agentType": "general-purpose", "toolUseId": "toolu_parent1"}),
            &[
                json!({"type": "user", "uuid": "u0", "message": {"role": "user", "content": "You are an agent, do things"}}),
                json!({"type": "assistant", "uuid": "a1", "message": {"content": [{"type": "tool_use", "id": "toolu_c1", "name": "Bash", "input": {"command": "echo hi"}}]}}),
                json!({"type": "user", "uuid": "u1", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_c1", "content": "hi"}]}}),
                json!({"type": "assistant", "uuid": "a2", "message": {"content": [{"type": "text", "text": "done"}]}}),
            ],
        );
        // Meta without matching transcript — must be ignored
        fs::write(
            sub.join("agent-a2.meta.json"),
            json!({"toolUseId": "toolu_ghost"}).to_string(),
        )
        .unwrap();
        // Empty transcript on disk — transcriptAvailable stamped without touching children
        write_agent(&sub, "empty", json!({"toolUseId": "toolu_empty"}), &[]);

        // Nested chain n1 (depth 1) -> n2 (depth 2) interleaved by timestamp
        write_agent(
            &sub,
            "n1",
            json!({"agentType": "reviewer", "toolUseId": "toolu_parent2", "spawnDepth": 1}),
            &[
                json!({"type": "user", "uuid": "u0", "timestamp": "2026-09-07T07:07:40.000Z", "message": {"role": "user", "content": "spawn prompt n1"}}),
                json!({"type": "assistant", "uuid": "a1", "timestamp": "2026-09-07T07:07:41.000Z", "message": {"content": [{"type": "tool_use", "id": "toolu_skill", "name": "Skill", "input": {"skill": "code-review"}}]}}),
                json!({"type": "user", "uuid": "u1", "timestamp": "2026-09-07T07:20:00.000Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_skill", "content": "review done"}]}}),
                json!({"type": "assistant", "uuid": "a2", "timestamp": "2026-09-07T07:20:01.000Z", "message": {"content": [{"type": "text", "text": "all good"}]}}),
            ],
        );
        write_agent(
            &sub,
            "n2",
            json!({"agentType": "general-purpose", "parentAgentId": "n1", "spawnDepth": 2}),
            &[
                json!({"type": "user", "uuid": "u0", "timestamp": "2026-09-07T07:10:00.000Z", "message": {"role": "user", "content": "spawn prompt n2"}}),
                json!({"type": "assistant", "uuid": "a1", "timestamp": "2026-09-07T07:10:01.000Z", "message": {"content": [{"type": "tool_use", "id": "toolu_grep", "name": "Grep", "input": {"pattern": "foo"}}]}}),
                json!({"type": "user", "uuid": "u1", "timestamp": "2026-09-07T07:10:02.000Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_grep", "content": "match"}]}}),
            ],
        );

        let mut messages = vec![json!({
            "role": "assistant",
            "content": "",
            "events": [
                {"type": "tool_use", "tool": "Agent", "toolUseId": "toolu_parent1", "input": {}, "children": [{"type": "text", "content": "stale"}]},
                {"type": "tool_use", "tool": "Agent", "toolUseId": "toolu_ghost", "input": {}},
                {"type": "tool_use", "tool": "Task", "toolUseId": "toolu_empty", "input": {}},
                {"type": "tool_use", "tool": "Agent", "toolUseId": "toolu_parent2", "input": {}}
            ]
        })];
        merge_subagent_children_values(tmp.path(), &mut messages);

        let evs = messages[0]["events"].as_array().unwrap();
        // parent1: replaced stale children, skipped spawn prompt
        assert_eq!(evs[0]["transcriptAvailable"], true);
        let c1 = evs[0]["children"].as_array().unwrap();
        assert_eq!(c1.len(), 3);
        assert_eq!(c1[0]["tool"], "Bash");
        assert_eq!(c1[1]["output"], "hi");
        assert_eq!(c1[2]["content"], "done");

        // ghost: ignored
        assert!(evs[1].get("transcriptAvailable").is_none());
        assert!(evs[1].get("children").is_none());

        // empty: transcriptAvailable stamped, children untouched
        assert_eq!(evs[2]["transcriptAvailable"], true);
        assert!(evs[2].get("children").is_none());

        // parent2: depth-1 and depth-2 interleaved in timestamp order, both spawn prompts skipped
        assert_eq!(evs[3]["transcriptAvailable"], true);
        let c2 = evs[3]["children"].as_array().unwrap();
        let summary: Vec<String> = c2
            .iter()
            .map(|c| match c["type"].as_str().unwrap() {
                "tool_use" => format!("use:{}", c["tool"].as_str().unwrap()),
                "tool_result" => format!("res:{}", c["toolUseId"].as_str().unwrap()),
                other => other.to_owned(),
            })
            .collect();
        assert_eq!(
            summary,
            vec!["use:Skill", "use:Grep", "res:toolu_grep", "res:toolu_skill", "text"]
        );
        assert!(!c2.iter().any(|c| c["content"].as_str().is_some_and(|s| s.contains("spawn prompt"))));
    }

    #[test]
    fn agent_line_parser_mid_file_and_truncation() {
        let t1 = "2026-10-01T10:00:00.000Z";
        let l1 = json!({"type": "user", "timestamp": t1, "message": {"role": "user", "content": "You are an agent"}}).to_string();
        let l2 = json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "toolu_x", "name": "Bash", "input": {"command": "ls"}}]}}).to_string();

        let mut whole = AgentTranscriptLineParser::new(false, MAX_CHILDREN_PER_AGENT);
        let evs: Vec<_> = [l1.as_str(), l2.as_str()].into_iter().flat_map(|l| whole.feed(l)).collect();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].ts, 0);

        let mut mid = AgentTranscriptLineParser::new(true, MAX_CHILDREN_PER_AGENT);
        let evs2: Vec<_> = [l1.as_str(), l2.as_str()].into_iter().flat_map(|l| mid.feed(l)).collect();
        assert_eq!(evs2.len(), 1);
        assert_eq!(evs2[0].ts, parse_iso_ms(t1).unwrap());

        // Truncates >50k tool_result output
        let big = "a".repeat(50_010);
        let l3 = json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_x", "content": big}]}}).to_string();
        let res = mid.feed(&l3);
        let out = res[0].ev["output"].as_str().unwrap();
        assert!(out.ends_with("\n… [truncated]"));
        assert_eq!(out.len(), 50_000 + "\n… [truncated]".len());
    }

    #[test]
    fn background_agent_status_matches_ts() {
        assert!(is_async_agent_launch_ack(Some("Async agent launched successfully. agentId: abc")));
        assert!(!is_async_agent_launch_ack(Some("Done researching")));
        assert!(!is_async_agent_launch_ack(None));

        let mut msgs = vec![
            json!({
                "role": "assistant",
                "content": "",
                "events": [
                    {"type": "tool_use", "tool": "Agent", "toolUseId": "toolu_bg1", "input": {}},
                    {"type": "tool_use", "tool": "Task", "toolUseId": "toolu_bg2", "input": {}},
                    {"type": "tool_use", "tool": "Agent", "toolUseId": "toolu_still", "input": {}}
                ]
            }),
            json!({
                "role": "user",
                "content": "<task-notification><tool-use-id>toolu_bg1</tool-use-id><status>completed</status></task-notification>\n<task-notification><tool-use-id>toolu_bg2</tool-use-id><status>failed</status></task-notification><task-notification><tool-use-id>toolu_still</tool-use-id><status>running</status></task-notification>"
            }),
        ];
        apply_background_agent_status(&mut msgs);
        let evs = msgs[0]["events"].as_array().unwrap();
        assert_eq!(evs[0]["bgStatus"], "completed");
        assert_eq!(evs[1]["bgStatus"], "failed");
        assert!(evs[2].get("bgStatus").is_none());
    }

    #[test]
    fn nested_subagent_spy_streams_deltas_handles_split_utf8_and_late_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let mut spy = NestedSubagentSpy::new(tmp.path().to_path_buf());
        spy.start_card("toolu_CARD");
        // Missing subagents dir is a silent no-op
        assert!(spy.tick().is_empty());

        let sub = tmp.path().join("subagents");
        fs::create_dir_all(&sub).unwrap();
        // Depth-1 agent (its own events must never leak through nested spy)
        write_agent(
            &sub,
            "d1",
            json!({"toolUseId": "toolu_CARD"}),
            &[
                json!({"type": "user", "message": {"role": "user", "content": "spawn d1"}}),
                json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "depth1 text"}]}}),
            ],
        );
        // Depth-2 agent starts with spawn prompt
        let d2_path = sub.join("agent-d2.jsonl");
        write_agent(
            &sub,
            "d2",
            json!({"parentAgentId": "d1"}),
            &[json!({"type": "user", "message": {"role": "user", "content": "spawn d2"}})],
        );
        assert!(spy.tick().is_empty());

        // Split multi-byte UTF-8 char "ế" in "tiếng Việt" across two appends
        let full = format!(
            "{}\n",
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "tiếng Việt"}]}})
        );
        let raw = full.as_bytes();
        let e_pos = full.find('ế').unwrap() + 1; // cut inside 3-byte char
        OpenOptions::new().append(true).open(&d2_path).unwrap().write_all(&raw[..e_pos]).unwrap();
        assert!(spy.tick().is_empty());

        OpenOptions::new().append(true).open(&d2_path).unwrap().write_all(&raw[e_pos..]).unwrap();
        let got = spy.tick();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["type"], "text");
        assert_eq!(got[0]["content"], "tiếng Việt");
        assert_eq!(got[0]["parentToolUseId"], "toolu_CARD");

        // Final write drained by stop_card, then subsequent writes ignored
        let last = format!(
            "{}\n",
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "toolu_g", "name": "Grep", "input": {"pattern": "x"}}]}}),
        );
        OpenOptions::new().append(true).open(&d2_path).unwrap().write_all(last.as_bytes()).unwrap();
        let drained = spy.stop_card("toolu_CARD");
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0]["tool"], "Grep");
        assert_eq!(drained[0]["parentToolUseId"], "toolu_CARD");
        assert!(spy.is_empty());

        let after = format!(
            "{}\n",
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "after stop"}]}}),
        );
        OpenOptions::new().append(true).open(&d2_path).unwrap().write_all(after.as_bytes()).unwrap();
        assert!(spy.tick().is_empty());
    }

    #[test]
    fn over_50_mib_transcript_streams_early_and_late_events_in_history_and_live_final_drain() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("subagents");
        fs::create_dir_all(&sub).unwrap();

        // Depth-1 root card + depth-2 nested agent whose transcript exceeds 50 MiB while staying
        // well under MAX_CHILDREN_PER_AGENT (2000).
        write_agent(&sub, "r1", json!({"toolUseId": "toolu_BIG"}), &[]);
        fs::write(
            sub.join("agent-n2.meta.json"),
            json!({"parentAgentId": "r1"}).to_string(),
        )
        .unwrap();
        let n2_path = sub.join("agent-n2.jsonl");
        {
            let mut f = fs::File::create(&n2_path).unwrap();
            writeln!(
                f,
                "{}",
                json!({"type": "user", "timestamp": "2026-11-02T10:00:00.000Z", "message": {"role": "user", "content": "spawn prompt"}})
            )
            .unwrap();
            writeln!(
                f,
                "{}",
                json!({"type": "assistant", "timestamp": "2026-11-02T10:00:01.000Z", "message": {"content": [{"type": "tool_use", "id": "toolu_early", "name": "Read", "input": {"file_path": "a.rs"}}]}})
            )
            .unwrap();
            // 54 x 1 MiB tool_result lines (~54 MiB total > 50 MiB, 54 events << 2000 cap).
            let payload = "x".repeat(1024 * 1024);
            let big_line = format!(
                "{}\n",
                json!({"type": "user", "timestamp": "2026-11-02T10:00:02.000Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_early", "content": payload}]}})
            );
            for _ in 0..54 {
                f.write_all(big_line.as_bytes()).unwrap();
            }
            writeln!(
                f,
                "{}",
                json!({"type": "assistant", "timestamp": "2026-11-02T10:00:03.000Z", "message": {"content": [{"type": "tool_use", "id": "toolu_late_hist", "name": "Grep", "input": {"pattern": "late"}}]}})
            )
            .unwrap();
        }
        assert!(
            fs::metadata(&n2_path).unwrap().len() > 50 * 1024 * 1024,
            "fixture must exceed 50 MiB"
        );

        // 1. History merge keeps early event, truncated middle outputs, and late event past 50 MiB.
        let mut msgs = vec![json!({
            "role": "assistant",
            "content": "",
            "events": [{"type": "tool_use", "tool": "Agent", "toolUseId": "toolu_BIG", "input": {}}]
        })];
        merge_subagent_children_values(tmp.path(), &mut msgs);
        let card = &msgs[0]["events"][0];
        assert_eq!(card["transcriptAvailable"], true);
        let children = card["children"].as_array().unwrap();
        assert_eq!(children.len(), 56);
        assert_eq!(children[0]["tool"], "Read");
        assert_eq!(children[0]["toolUseId"], "toolu_early");
        let mid_out = children[1]["output"].as_str().unwrap();
        assert!(mid_out.ends_with("\n… [truncated]"));
        assert_eq!(mid_out.len(), MAX_CHILD_OUTPUT_CHARS + "\n… [truncated]".len());
        assert_eq!(children[55]["tool"], "Grep");
        assert_eq!(children[55]["toolUseId"], "toolu_late_hist");

        // 2. Live NestedSubagentSpy streams past 50 MiB and delivers a final-drain event appended past 54 MiB.
        let mut spy = NestedSubagentSpy::new(tmp.path().to_path_buf());
        spy.start_card("toolu_BIG");
        let streamed = spy.tick();
        assert_eq!(streamed.len(), 56);
        assert_eq!(streamed[0]["tool"], "Read");
        assert_eq!(streamed[0]["parentToolUseId"], "toolu_BIG");
        assert_eq!(streamed[55]["tool"], "Grep");
        assert_eq!(streamed[55]["parentToolUseId"], "toolu_BIG");

        // Append one more event beyond 54 MiB and collect it via stop_card's final drain.
        let final_line = format!(
            "{}\n",
            json!({"type": "assistant", "timestamp": "2026-11-02T10:00:04.000Z", "message": {"content": [{"type": "text", "text": "live final past 50MiB"}]}})
        );
        OpenOptions::new()
            .append(true)
            .open(&n2_path)
            .unwrap()
            .write_all(final_line.as_bytes())
            .unwrap();
        let drained = spy.stop_card("toolu_BIG");
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0]["type"], "text");
        assert_eq!(drained[0]["content"], "live final past 50MiB");
        assert_eq!(drained[0]["parentToolUseId"], "toolu_BIG");
    }

    #[test]
    fn single_17_mib_tool_result_preserves_event_and_following_small_event_in_history_and_live_drain() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("subagents");
        fs::create_dir_all(&sub).unwrap();

        write_agent(&sub, "r1", json!({"toolUseId": "toolu_HUGE"}), &[]);
        fs::write(
            sub.join("agent-n2.meta.json"),
            json!({"parentAgentId": "r1"}).to_string(),
        )
        .unwrap();
        let n2_path = sub.join("agent-n2.jsonl");

        // Build exact 50,000 UTF-16 unit prefix ending with multi-byte Vietnamese text ("tiếng Việt" = 10 UTF-16 units)
        // followed by 17 MiB of 'z' so the single JSONL line is > 17 MiB.
        // Place `"message"` BEFORE `"type"` and `"content"` BEFORE `"tool_use_id"` to verify key-order independence.
        let mut expected_prefix = "A".repeat(49_990);
        expected_prefix.push_str("tiếng Việt");
        assert_eq!(expected_prefix.encode_utf16().count(), MAX_CHILD_OUTPUT_CHARS);
        let expected_output = format!("{expected_prefix}\n… [truncated]");

        let spawn_line = format!(
            "{}\n",
            json!({"type": "user", "timestamp": "2026-11-02T11:00:00.000Z", "message": {"role": "user", "content": "spawn prompt"}})
        );
        let huge_head = format!(
            "{{\"message\":{{\"role\":\"user\",\"content\":[{{\"content\":\"{}",
            expected_prefix
        );
        let huge_tail = "\",\"is_error\":false,\"tool_use_id\":\"toolu_huge17\",\"type\":\"tool_result\"}]},\"timestamp\":\"2026-11-02T11:00:01.000Z\",\"type\":\"user\"}\n";
        let small_follow = format!(
            "{}\n",
            json!({"type": "assistant", "timestamp": "2026-11-02T11:00:02.000Z", "message": {"content": [{"type": "text", "text": "small after 17MiB"}]}})
        );

        // First exercise live NestedSubagentSpy with the 17 MiB line split across two writes,
        // completing and followed by the small event right before stop_card's final drain.
        let mut spy = NestedSubagentSpy::new(tmp.path().to_path_buf());
        spy.start_card("toolu_HUGE");
        {
            let mut f = fs::File::create(&n2_path).unwrap();
            f.write_all(spawn_line.as_bytes()).unwrap();
            f.write_all(huge_head.as_bytes()).unwrap();
            // Write first 9 MiB of 'z' (still unterminated)
            let chunk = vec![b'z'; 1024 * 1024];
            for _ in 0..9 {
                f.write_all(&chunk).unwrap();
            }
        }
        assert!(spy.tick().is_empty(), "unterminated 17 MiB line must not emit yet");

        // Append remaining 9 MiB of 'z' + closing JSON + '\n' + small follow-up event
        {
            let mut f = OpenOptions::new().append(true).open(&n2_path).unwrap();
            let chunk = vec![b'z'; 1024 * 1024];
            for _ in 0..9 {
                f.write_all(&chunk).unwrap();
            }
            f.write_all(huge_tail.as_bytes()).unwrap();
            f.write_all(small_follow.as_bytes()).unwrap();
        }
        assert!(
            fs::metadata(&n2_path).unwrap().len() > 17 * 1024 * 1024,
            "single record fixture must exceed 17 MiB"
        );

        let drained = spy.stop_card("toolu_HUGE");
        assert_eq!(drained.len(), 2, "live final drain must emit 17 MiB tool_result + small follow-up");
        assert_eq!(drained[0]["type"], "tool_result");
        assert_eq!(drained[0]["toolUseId"], "toolu_huge17");
        assert_eq!(drained[0]["isError"], false);
        assert_eq!(drained[0]["parentToolUseId"], "toolu_HUGE");
        assert_eq!(drained[0]["output"].as_str().unwrap(), expected_output);
        assert_eq!(drained[1]["type"], "text");
        assert_eq!(drained[1]["content"], "small after 17MiB");
        assert_eq!(drained[1]["parentToolUseId"], "toolu_HUGE");

        // Now verify history reload on the exact same >17 MiB single-record transcript.
        let mut msgs = vec![json!({
            "role": "assistant",
            "content": "",
            "events": [{"type": "tool_use", "tool": "Agent", "toolUseId": "toolu_HUGE", "input": {}}]
        })];
        merge_subagent_children_values(tmp.path(), &mut msgs);
        let card = &msgs[0]["events"][0];
        assert_eq!(card["transcriptAvailable"], true);
        let children = card["children"].as_array().unwrap();
        assert_eq!(children.len(), 2);
        assert_eq!(children[0]["type"], "tool_result");
        assert_eq!(children[0]["toolUseId"], "toolu_huge17");
        assert_eq!(children[0]["isError"], false);
        assert_eq!(children[0]["output"].as_str().unwrap(), expected_output);
        assert_eq!(children[1]["type"], "text");
        assert_eq!(children[1]["content"], "small after 17MiB");
    }

    #[test]
    fn all_payload_kinds_match_normal_parser_under_and_over_2_mib_in_history_and_live_drain() {
        let big_3m_write = format!("// đầu file tiếng Việt\n{}\n// cuối file", "w".repeat(3 * 1024 * 1024));
        let big_3m_text = format!(
            "<teammate-message teammate_id=\"a\">hidden</teammate-message>\nĐầu bài\n{}\nCuối bài",
            "t".repeat(3 * 1024 * 1024)
        );
        let big_3m_thinking = format!("Suy nghĩ ban đầu\n{}\nKết luận", "k".repeat(3 * 1024 * 1024));
        let big_3m_result = format!("{}tiếng Việt{}", "r".repeat(49_990), "z".repeat(3 * 1024 * 1024));
        let big_b64_image = format!("{}==", "A".repeat(3 * 1024 * 1024 - 2));

        // Build each case as raw JSONL line(s) paired with whether it must cross MAX_BUFFERED_LINE_BYTES.
        // Oversized cases also put large payloads BEFORE `type` / `name` / `id` to test key-order independence.
        let cases: Vec<(&str, bool, String)> = vec![
            (
                "write_tool_use_under_2_mib",
                false,
                json!({
                    "type": "assistant",
                    "timestamp": "2026-11-02T12:00:01.000Z",
                    "message": {"content": [{
                        "type": "tool_use",
                        "id": "tu_w_small",
                        "name": "Write",
                        "input": {"file_path": "/workspace/small.rs", "content": "fn main() {}", "meta": {"lines": 1, "ok": true}}
                    }]}
                })
                .to_string(),
            ),
            (
                "write_tool_use_over_2_mib",
                true,
                format!(
                    "{{\"message\":{{\"content\":[{{\"input\":{{\"content\":{},\"file_path\":\"/workspace/big.rs\",\"meta\":{{\"lines\":42,\"ok\":true,\"tags\":[\"a\",1.5,null]}}}},\"id\":\"tu_w_big\",\"name\":\"Write\",\"type\":\"tool_use\"}}]}},\"timestamp\":\"2026-11-02T12:00:01.000Z\",\"type\":\"assistant\"}}",
                    serde_json::to_string(&big_3m_write).unwrap()
                ),
            ),
            (
                "assistant_text_under_2_mib",
                false,
                json!({
                    "type": "assistant",
                    "timestamp": "2026-11-02T12:00:01.000Z",
                    "message": {"content": [{"type": "text", "text": "<teammate-message teammate_id=\"a\">x</teammate-message>\nXin chào"}]}
                })
                .to_string(),
            ),
            (
                "assistant_text_over_2_mib",
                true,
                format!(
                    "{{\"message\":{{\"content\":[{{\"text\":{},\"type\":\"text\"}}]}},\"timestamp\":\"2026-11-02T12:00:01.000Z\",\"type\":\"assistant\"}}",
                    serde_json::to_string(&big_3m_text).unwrap()
                ),
            ),
            (
                "assistant_thinking_under_2_mib",
                false,
                json!({
                    "type": "assistant",
                    "timestamp": "2026-11-02T12:00:01.000Z",
                    "message": {"content": [{"type": "thinking", "thinking": "short thought"}]}
                })
                .to_string(),
            ),
            (
                "assistant_thinking_over_2_mib",
                true,
                format!(
                    "{{\"message\":{{\"content\":[{{\"thinking\":{},\"type\":\"thinking\"}}]}},\"timestamp\":\"2026-11-02T12:00:01.000Z\",\"type\":\"assistant\"}}",
                    serde_json::to_string(&big_3m_thinking).unwrap()
                ),
            ),
            (
                "tool_result_string_under_2_mib",
                false,
                json!({
                    "type": "user",
                    "timestamp": "2026-11-02T12:00:01.000Z",
                    "message": {"role": "user", "content": [{
                        "type": "tool_result",
                        "tool_use_id": "tu_r_small",
                        "is_error": true,
                        "content": format!("{}{}", "x".repeat(50_000), "overflow")
                    }]}
                })
                .to_string(),
            ),
            (
                "tool_result_string_over_2_mib",
                true,
                format!(
                    "{{\"message\":{{\"role\":\"user\",\"content\":[{{\"content\":{},\"is_error\":true,\"tool_use_id\":\"tu_r_big\",\"type\":\"tool_result\"}}]}},\"timestamp\":\"2026-11-02T12:00:01.000Z\",\"type\":\"user\"}}",
                    serde_json::to_string(&big_3m_result).unwrap()
                ),
            ),
            (
                "tool_result_array_image_over_2_mib",
                true,
                format!(
                    "{{\"message\":{{\"role\":\"user\",\"content\":[{{\"content\":[{{\"source\":{{\"data\":\"{}\",\"media_type\":\"image/png\",\"type\":\"base64\"}},\"type\":\"image\"}},{{\"type\":\"text\",\"text\":\"caption\"}}],\"is_error\":false,\"tool_use_id\":\"tu_img_big\",\"type\":\"tool_result\"}}]}},\"timestamp\":\"2026-11-02T12:00:01.000Z\",\"type\":\"user\"}}",
                    big_b64_image
                ),
            ),
            (
                "tool_result_output_fallback_over_2_mib",
                true,
                format!(
                    "{{\"message\":{{\"role\":\"user\",\"content\":[{{\"content\":null,\"output\":{},\"is_error\":false,\"tool_use_id\":\"tu_out_big\",\"type\":\"tool_result\"}}]}},\"timestamp\":\"2026-11-02T12:00:01.000Z\",\"type\":\"user\"}}",
                    serde_json::to_string(&big_3m_result).unwrap()
                ),
            ),
        ];

        let spawn_line = json!({
            "type": "user",
            "timestamp": "2026-11-02T12:00:00.000Z",
            "message": {"role": "user", "content": "spawn prompt"}
        })
        .to_string();
        let after_line = json!({
            "type": "assistant",
            "timestamp": "2026-11-02T12:00:02.000Z",
            "message": {"content": [{"type": "text", "text": "trailing small event"}]}
        })
        .to_string();

        for (label, expect_over, line) in cases {
            assert_eq!(
                line.len() > MAX_BUFFERED_LINE_BYTES,
                expect_over,
                "case {label}: expected over_2_mib={expect_over}, got {} bytes",
                line.len()
            );

            // Oracle: normal `AgentTranscriptLineParser::feed` (serde_json + TS tool_result truncation only).
            let mut oracle_parser = AgentTranscriptLineParser::new(false, MAX_CHILDREN_PER_AGENT);
            let mut oracle_events: Vec<Value> = Vec::new();
            for raw in [&spawn_line, &line, &after_line] {
                oracle_events.extend(oracle_parser.feed(raw).into_iter().map(|t| t.ev));
            }
            assert_eq!(oracle_events.len(), 2, "case {label}: oracle should emit payload + trailing event");

            let tmp = tempfile::tempdir().unwrap();
            let sub = tmp.path().join("subagents");
            fs::create_dir_all(&sub).unwrap();
            write_agent(&sub, "r1", json!({"toolUseId": "toolu_PARITY"}), &[]);
            fs::write(sub.join("agent-n2.meta.json"), json!({"parentAgentId": "r1"}).to_string()).unwrap();
            let n2_path = sub.join("agent-n2.jsonl");

            // 1. Live path: split the target line across two writes, tick, finish + trailing line, stop_card.
            let mut spy = NestedSubagentSpy::new(tmp.path().to_path_buf());
            spy.start_card("toolu_PARITY");
            let split_at = line.len() / 2;
            {
                let mut f = fs::File::create(&n2_path).unwrap();
                writeln!(f, "{spawn_line}").unwrap();
                f.write_all(&line.as_bytes()[..split_at]).unwrap();
            }
            assert!(spy.tick().is_empty(), "case {label}: partial line must not emit");
            {
                let mut f = OpenOptions::new().append(true).open(&n2_path).unwrap();
                f.write_all(&line.as_bytes()[split_at..]).unwrap();
                writeln!(f).unwrap();
                writeln!(f, "{after_line}").unwrap();
            }
            let live_events = spy.stop_card("toolu_PARITY");
            let expected_live: Vec<Value> = oracle_events
                .iter()
                .cloned()
                .map(|ev| stamp_parent_tool_use_id(ev, "toolu_PARITY"))
                .collect();
            assert_eq!(live_events, expected_live, "case {label}: live drain must match normal parser identically");

            // 2. History reload path (`merge_events_with_groups`, through the JSON form) on the exact same transcript.
            let mut msgs = vec![json!({
                "role": "assistant",
                "content": "",
                "events": [{"type": "tool_use", "tool": "Agent", "toolUseId": "toolu_PARITY", "input": {}}]
            })];
            merge_subagent_children_values(tmp.path(), &mut msgs);
            let hist_events = msgs[0]["events"][0]["children"].as_array().unwrap();
            assert_eq!(hist_events, &oracle_events, "case {label}: history reload must match normal parser identically");
        }
    }
}
