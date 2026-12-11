//! What a handed-off chat wrote since the last check (TS `transcript-progress-reader.ts`): the bytes appended to its
//! transcript after the stored offset (one positioned read, at most 256 KB, keeping the tail when more was written),
//! turned into text lines — assistant text, each tool call's name and the first line of its input, and the first 20
//! lines of each tool result — and judged against the forms seen recently. The file is only read.
//!
//! Only `user`/`assistant` records (Claude) and response items and agent messages (Codex) carry content; bookkeeping
//! records (titles, API request logs, token counts) are skipped, or every turn would look like progress. A content block
//! of a kind this reader does not know counts as progress: a format change must fail towards "running", never towards a
//! false alarm.
use super::normalizer::{normalize_line, split_lines};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};

pub(crate) const MAX_READ_BYTES: u64 = 256 * 1024;
pub(crate) const RECENT_FORMS: usize = 64;
const RESULT_LINES: usize = 20;
const TEXT_LINES: usize = 40;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TranscriptLine {
    pub text: String,
    pub at: Option<i64>,
    /// The child AI's own words or tool call, which may be quoted to the manager. Tool output is not: it carries
    /// whatever the child read (web pages, files), text nobody vetted.
    pub quotable: bool,
}

/// One record's lines before they are stamped with its time.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RecordLines {
    pub lines: Vec<(String, bool)>,
    pub unknown: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AppendedRead {
    pub lines: Vec<TranscriptLine>,
    /// Where the next read starts: after the last complete line read.
    pub offset: u64,
    /// Content of a kind the reader does not recognise was seen (counts as progress).
    pub unknown: bool,
    /// The file's modification time: the chat's last write.
    pub mtime_ms: i64,
}

fn first_lines(text: &str, n: usize) -> Vec<String> {
    split_lines(text).into_iter().take(n).map(str::to_owned).collect()
}

fn own(texts: Vec<String>) -> Vec<(String, bool)> {
    texts.into_iter().map(|t| (t, true)).collect()
}

fn output(texts: Vec<String>) -> Vec<(String, bool)> {
    texts.into_iter().map(|t| (t, false)).collect()
}

fn time_of(rec: &Value) -> Option<i64> {
    let t = rec["timestamp"].as_str()?;
    t.parse::<jiff::Timestamp>().ok().map(|t| t.as_millisecond())
}

/// JavaScript's `String(value)` for a JSON value.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Array(a) => a.iter().map(|v| if v.is_null() { String::new() } else { js_string(v) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
        other => other.to_string(),
    }
}

/// `String(x ?? fallback)`.
fn js_string_or(v: &Value, fallback: &str) -> String {
    if v.is_null() { fallback.to_owned() } else { js_string(v) }
}

fn input_line(input: &Value) -> String {
    if let Some(cmd) = input.get("command").and_then(Value::as_str) {
        return cmd.to_owned();
    }
    match input {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks.iter().map(|b| b["text"].as_str().unwrap_or("")).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

fn call_line(name: &Value, input: String) -> String {
    format!("{} {}", js_string_or(name, "tool"), split_lines(&input).first().copied().unwrap_or(""))
}

const KNOWN_QUIET_BLOCKS: [&str; 6] = ["thinking", "redacted_thinking", "image", "document", "server_tool_use", "web_search_tool_result"];

/// Text lines of one Claude record; `unknown` when a content block is of an unknown kind.
pub(crate) fn claude_record_lines(rec: &Value) -> RecordLines {
    let kind = rec["type"].as_str().unwrap_or("");
    if kind != "user" && kind != "assistant" {
        return RecordLines::default();
    }
    let content = &rec["message"]["content"];
    if let Some(text) = content.as_str() {
        return RecordLines { lines: if kind == "assistant" { own(first_lines(text, TEXT_LINES)) } else { vec![] }, unknown: false };
    }
    let Some(blocks) = content.as_array() else { return RecordLines::default() };
    let mut out = RecordLines::default();
    for b in blocks {
        let ty = &b["type"];
        match ty.as_str() {
            Some("text") => {
                // The user's own words (and PPM's messages to the chat) are not the child's progress.
                if let (true, Some(text)) = (kind == "assistant", b["text"].as_str()) {
                    out.lines.extend(own(first_lines(text, TEXT_LINES)));
                }
            }
            Some("tool_use") => out.lines.push((call_line(&b["name"], input_line(&b["input"])), true)),
            Some("tool_result") => out.lines.extend(output(first_lines(&result_text(&b["content"]), RESULT_LINES))),
            _ if KNOWN_QUIET_BLOCKS.contains(&js_string_or(ty, "undefined").as_str()) => {}
            _ => out.unknown = true,
        }
    }
    out
}

/// Text lines of one Codex rollout record.
pub(crate) fn codex_record_lines(rec: &Value) -> RecordLines {
    let p = &rec["payload"];
    match rec["type"].as_str() {
        Some("event_msg") => match (p["type"].as_str(), p["message"].as_str()) {
            (Some("agent_message"), Some(m)) => RecordLines { lines: own(first_lines(m, TEXT_LINES)), unknown: false },
            _ => RecordLines::default(),
        },
        Some("response_item") => match p["type"].as_str() {
            Some("message") if p["role"] == "assistant" => {
                RecordLines { lines: own(first_lines(&result_text(&p["content"]), TEXT_LINES)), unknown: false }
            }
            Some("message") | Some("reasoning") => RecordLines::default(),
            Some("function_call") | Some("custom_tool_call") => {
                let args = if !p["arguments"].is_null() { &p["arguments"] } else { &p["input"] };
                RecordLines { lines: vec![(call_line(&p["name"], js_string_or(args, "")), true)], unknown: false }
            }
            Some("function_call_output") | Some("custom_tool_call_output") => {
                let out = &p["output"];
                let text = match (out.as_str(), out["content"].as_str()) {
                    (Some(s), _) => s.to_owned(),
                    (None, Some(c)) => c.to_owned(),
                    _ => if out.is_null() { "\"\"".to_owned() } else { out.to_string() },
                };
                RecordLines { lines: output(first_lines(&text, RESULT_LINES)), unknown: false }
            }
            _ => RecordLines { lines: vec![], unknown: true },
        },
        _ => RecordLines::default(),
    }
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Reads what was appended to `path` after `offset`, records stamped before `since` left out (the first read of a
/// hand-off may start inside older history). A file shorter than `offset` was replaced and is read from its start.
/// `None` when the file cannot be opened.
pub(crate) fn read_appended(path: &std::path::Path, offset: u64, provider_id: &str, since: i64) -> Option<AppendedRead> {
    let mut file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    let (size, mtime_ms) = (meta.len(), mtime_ms(&meta));
    let mut from = if offset > size { 0 } else { offset };
    let mut skip_first = false;
    if size - from > MAX_READ_BYTES {
        from = size - MAX_READ_BYTES;
        skip_first = true; // the window starts mid-record
    }
    let empty = |offset| Some(AppendedRead { lines: vec![], offset, unknown: false, mtime_ms });
    if size <= from {
        return empty(from);
    }
    let mut buf = Vec::with_capacity((size - from) as usize);
    file.seek(SeekFrom::Start(from)).ok()?;
    file.take(size - from).read_to_end(&mut buf).ok()?;
    let Some(last_newline) = buf.iter().rposition(|b| *b == b'\n') else { return empty(from) };
    let decoded = String::from_utf8_lossy(&buf[..last_newline]);
    let mut text: &str = &decoded;
    if skip_first {
        text = text.find('\n').map(|i| &text[i + 1..]).unwrap_or(text);
    }
    let extract = if provider_id == "codex" { codex_record_lines } else { claude_record_lines }; // provider-lint: allow(the reference reads Codex rollouts and Claude transcripts only)
    let (mut lines, mut unknown) = (vec![], false);
    for raw in text.split('\n') {
        if raw.trim().is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<Value>(raw) else { continue };
        let at = time_of(&rec);
        if at.is_some_and(|at| at < since) {
            continue;
        }
        let got = extract(&rec);
        unknown |= got.unknown;
        lines.extend(got.lines.into_iter().map(|(text, quotable)| TranscriptLine { text, at, quotable }));
    }
    Some(AppendedRead { lines, offset: from + last_newline as u64 + 1, unknown, mtime_ms })
}

/// Forms seen recently, with when each was last seen; stored as JSON pairs.
pub(crate) type RecentForms = Vec<(String, i64)>;

/// The stored forms; a row the reference wrote may carry fractional times, which read as whole milliseconds.
pub(crate) fn parse_recent_forms(json: Option<&str>) -> RecentForms {
    let Some(v) = json.and_then(|j| serde_json::from_str::<Value>(j).ok()) else { return vec![] };
    let Some(items) = v.as_array() else { return vec![] };
    items
        .iter()
        .filter_map(|e| {
            let pair = e.as_array()?;
            Some((pair.first()?.as_str()?.to_owned(), pair.get(1)?.as_f64()?.floor() as i64))
        })
        .collect()
}

pub(crate) fn recent_forms_json(recent: &RecentForms) -> String {
    serde_json::to_string(&recent.iter().map(|(f, at)| serde_json::json!([f, at])).collect::<Vec<_>>()).unwrap_or_else(|_| "[]".into())
}

/// Judges new lines against the recent forms: progress is a line whose form was not seen within `expire_ms` before the
/// line itself (its own time, else `now`), so when a check happens to run does not change the answer. Returns when the
/// latest progress happened and the forms to keep (the 64 seen most recently, none older than `expire_ms`).
pub(crate) fn judge_progress(lines: &[TranscriptLine], recent: &RecentForms, now: i64, expire_ms: i64) -> (Option<i64>, RecentForms) {
    // A JavaScript `Map`: insertion order kept, an update leaves the entry where it was.
    let mut order: Vec<(String, i64)> = vec![];
    let mut index: HashMap<String, usize> = HashMap::new();
    for (form, at) in recent {
        match index.get(form) {
            Some(&i) => order[i].1 = *at,
            None => {
                index.insert(form.clone(), order.len());
                order.push((form.clone(), *at));
            }
        }
    }
    let mut progress_at: Option<i64> = None;
    for line in lines {
        let Some(form) = normalize_line(&line.text) else { continue };
        let at = line.at.unwrap_or(now);
        let before = index.get(&form).map(|&i| order[i].1);
        if before.is_none_or(|b| at - b >= expire_ms) {
            progress_at = Some(progress_at.unwrap_or(0).max(at));
        }
        let seen = at.max(before.unwrap_or(0));
        match index.get(&form) {
            Some(&i) => order[i].1 = seen,
            None => {
                index.insert(form.clone(), order.len());
                order.push((form, seen));
            }
        }
    }
    let mut kept: Vec<(String, i64)> = order.into_iter().filter(|(_, at)| now - at < expire_ms).collect();
    kept.sort_by_key(|(_, at)| *at);
    let drop = kept.len().saturating_sub(RECENT_FORMS);
    (progress_at, kept.split_off(drop))
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
