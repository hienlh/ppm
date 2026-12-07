use super::connection::resolve_paths;
use crate::api;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

/// Upper bound per transcript scanned during session listing (title + workspace match).
const LIST_SCAN_BYTES: u64 = 256 * 1024;

fn open_regular_nofollow(path: &Path) -> std::io::Result<(File, u64)> {
    let file = crate::platform::open_regular_nofollow(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok((file, meta.len()))
}

#[derive(Debug, Clone)]
pub struct TranscriptLocation {
    pub transcript_path: PathBuf,
    pub full_transcript_path: Option<PathBuf>,
    pub brain_dir: PathBuf,
}

pub fn is_safe_session_id(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn all_brain_dirs(db: &Connection, ppm_home: &Path) -> Vec<PathBuf> {
    let mut dirs = resolve_paths(None, Some(ppm_home)).brain_dirs;
    if let Ok(accts) = super::accounts(db) {
        for acct in accts {
            if let Some(home) = acct["home"].as_str().filter(|h| !h.is_empty()) {
                for d in resolve_paths(Some(Path::new(home)), None).brain_dirs {
                    if !dirs.contains(&d) {
                        dirs.push(d);
                    }
                }
            }
        }
    }
    dirs
}

pub fn find_transcript_path(
    session_id: &str,
    brain_dirs: &[PathBuf],
) -> Option<TranscriptLocation> {
    if !is_safe_session_id(session_id) {
        return None;
    }
    for brain_dir in brain_dirs {
        let logs_dir = brain_dir
            .join(session_id)
            .join(".system_generated")
            .join("logs");
        let transcript_path = logs_dir.join("transcript.jsonl");
        if transcript_path.is_file() {
            let full_candidate = logs_dir.join("transcript_full.jsonl");
            return Some(TranscriptLocation {
                transcript_path,
                full_transcript_path: full_candidate.is_file().then_some(full_candidate),
                brain_dir: brain_dir.clone(),
            });
        }
    }
    None
}

pub fn normalize_tool_args(raw: Option<&Value>) -> serde_json::Map<String, Value> {
    let Some(obj) = raw.and_then(Value::as_object) else {
        return serde_json::Map::new();
    };
    static NUM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?\d+(\.\d+)?$").unwrap());
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            let t = s.trim();
            let maybe_json = (t.starts_with('"') && t.ends_with('"'))
                || (t.starts_with('{') && t.ends_with('}'))
                || (t.starts_with('[') && t.ends_with(']'))
                || t == "true"
                || t == "false"
                || NUM_RE.is_match(t);
            if maybe_json {
                if let Ok(parsed) = serde_json::from_str::<Value>(t) {
                    out.insert(k.clone(), parsed);
                    continue;
                }
            }
        }
        out.insert(k.clone(), v.clone());
    }
    out
}

pub struct MappedToolCall {
    pub tool: String,
    pub input: Value,
    pub tool_use_id: String,
    pub is_subagent: bool,
}

pub fn map_tool_call(call: &Value, step_index: usize, call_index: usize) -> MappedToolCall {
    let args = normalize_tool_args(call.get("args"));
    let name = call
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown_tool");
    let tool_use_id = call
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("agy-step-{step_index}-call-{call_index}"));

    let mut input = serde_json::Map::new();
    match name {
        "read_file" => {
            if let Some(fp) = args.get("Path").or_else(|| args.get("file_path")) {
                input.insert("file_path".into(), fp.clone());
            }
            for (k, v) in args {
                input.insert(k, v);
            }
            MappedToolCall {
                tool: "Read".into(),
                input: Value::Object(input),
                tool_use_id,
                is_subagent: false,
            }
        }
        "write_file" => {
            if let Some(fp) = args.get("Path").or_else(|| args.get("file_path")) {
                input.insert("file_path".into(), fp.clone());
            }
            if let Some(c) = args.get("Content").or_else(|| args.get("content")) {
                input.insert("content".into(), c.clone());
            }
            for (k, v) in args {
                input.insert(k, v);
            }
            MappedToolCall {
                tool: "Write".into(),
                input: Value::Object(input),
                tool_use_id,
                is_subagent: false,
            }
        }
        "edit_file" => {
            if let Some(fp) = args.get("Path").or_else(|| args.get("file_path")) {
                input.insert("file_path".into(), fp.clone());
            }
            if let Some(o) = args.get("Target").or_else(|| args.get("old_string")) {
                input.insert("old_string".into(), o.clone());
            }
            if let Some(n) = args.get("Replacement").or_else(|| args.get("new_string")) {
                input.insert("new_string".into(), n.clone());
            }
            for (k, v) in args {
                input.insert(k, v);
            }
            MappedToolCall {
                tool: "Edit".into(),
                input: Value::Object(input),
                tool_use_id,
                is_subagent: false,
            }
        }
        "run_command" => {
            if let Some(cmd) = args.get("CommandLine").or_else(|| args.get("command")) {
                input.insert("command".into(), cmd.clone());
            }
            if let Some(desc) = args.get("toolSummary").or_else(|| args.get("description")) {
                input.insert("description".into(), desc.clone());
            }
            for (k, v) in args {
                input.insert(k, v);
            }
            MappedToolCall {
                tool: "Bash".into(),
                input: Value::Object(input),
                tool_use_id,
                is_subagent: false,
            }
        }
        "invoke_subagent" => {
            let desc = args
                .get("Role")
                .or_else(|| args.get("TypeName"))
                .cloned()
                .unwrap_or_else(|| json!("Subagent"));
            input.insert("description".into(), desc);
            if let Some(p) = args.get("Prompt") {
                input.insert("prompt".into(), p.clone());
            }
            if let Some(t) = args.get("TypeName") {
                input.insert("subagent_type".into(), t.clone());
            }
            for (k, v) in args {
                input.insert(k, v);
            }
            MappedToolCall {
                tool: "Agent".into(),
                input: Value::Object(input),
                tool_use_id,
                is_subagent: true,
            }
        }
        _ => MappedToolCall {
            tool: name.to_owned(),
            input: Value::Object(args),
            tool_use_id,
            is_subagent: false,
        },
    }
}

pub fn strip_shared_context(raw: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)^<ppm-shared-context>[\s\S]*?</ppm-shared-context>\s*").unwrap()
    });
    RE.replace(raw.trim_start(), "").trim().to_owned()
}

pub fn clean_user_input(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    static SYS_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<SYSTEM_MESSAGE>\s*\[Message\][^\n]*?\ssender=system\s[^\n]*?\scontent=([\s\S]*?)\s*</SYSTEM_MESSAGE>").unwrap()
    });
    static REQ_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<USER_REQUEST>\s*([\s\S]*?)\s*</USER_REQUEST>").unwrap());
    static META_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<ADDITIONAL_METADATA>[\s\S]*?</ADDITIONAL_METADATA>").unwrap()
    });
    static SETTINGS_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<USER_SETTINGS_CHANGE>[\s\S]*?</USER_SETTINGS_CHANGE>").unwrap()
    });

    let unwrapped = SYS_RE
        .captures(raw)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .unwrap_or(raw);
    let extracted = if let Some(cap) = REQ_RE.captures(unwrapped).and_then(|c| c.get(1)) {
        cap.as_str().to_owned()
    } else {
        let a = META_RE.replace_all(unwrapped, "");
        SETTINGS_RE.replace_all(&a, "").trim().to_owned()
    };
    strip_shared_context(extracted.trim())
}

pub fn clean_tool_result_output(raw: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^Created At:[^\n]*\nCompleted At:[^\n]*\n\n?").unwrap()
    });
    RE.replace(raw, "").into_owned()
}

static SUBAGENT_EXPLICIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:conversationId|conversation_id|conversation://)["'\s:=]*([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\b"#).unwrap()
});
static SUBAGENT_UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\b").unwrap()
});

pub fn extract_subagent_id(output: &str, parent_session_id: Option<&str>) -> Option<String> {
    if output.is_empty() {
        return None;
    }
    let parent_lower = parent_session_id.map(str::to_ascii_lowercase);
    for re in [&*SUBAGENT_EXPLICIT_RE, &*SUBAGENT_UUID_RE] {
        for cap in re.captures_iter(output) {
            if let Some(m) = cap.get(1) {
                if parent_lower.as_deref() != Some(&m.as_str().to_ascii_lowercase()) {
                    return Some(m.as_str().to_owned());
                }
            }
        }
    }
    None
}

struct PendingCall {
    tool_use_id: String,
    is_subagent: bool,
    deferred: bool,
    tool_event: Option<Value>,
}

pub fn parse_transcript_steps(
    steps: Vec<Value>,
    mut full_by_index: HashMap<i64, Value>,
    parent_session_id: Option<&str>,
) -> Vec<Value> {
    static SENDER_SYS_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bsender=system\b").unwrap());
    static LOW_PRIO_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bpriority=MESSAGE_PRIORITY_LOW\b").unwrap());

    let mut messages: Vec<Value> = Vec::new();
    let mut pending: VecDeque<PendingCall> = VecDeque::new();
    let mut total_in: u64 = 0;
    let mut total_cache: u64 = 0;
    let mut total_out: u64 = 0;
    let mut last_ctx: Option<u64> = None;
    let mut has_usage = false;
    let mut has_current_assistant = false;

    let flush_deferred = |pending: &mut VecDeque<PendingCall>, target: &mut Vec<Value>| {
        for item in pending.iter_mut() {
            if item.deferred {
                item.deferred = false;
                if let Some(ev) = item.tool_event.clone() {
                    target.push(ev);
                }
            }
        }
    };

    let finalize_assistant = |messages: &mut Vec<Value>,
                              pending: &mut VecDeque<PendingCall>,
                              has_current: &mut bool,
                              total_in: &mut u64,
                              total_cache: &mut u64,
                              total_out: &mut u64,
                              last_ctx: &mut Option<u64>,
                              has_usage: &mut bool| {
        if !*has_current {
            return;
        }
        if let Some(last) = messages.last_mut() {
            if let Some(events) = last.get_mut("events").and_then(Value::as_array_mut) {
                flush_deferred(pending, events);
            }
            if *has_usage {
                let prefix = *total_in + *total_cache;
                let mut usage = json!({
                    "model": "antigravity",
                    "inputTokens": *total_in,
                    "outputTokens": *total_out,
                    "cacheReadTokens": *total_cache,
                    "cacheWriteTokens": 0,
                    "contextWindow": 0,
                    "costUsd": 0,
                    "cacheHitRate": if prefix > 0 { *total_cache as f64 / prefix as f64 } else { 0.0 },
                    "coldStart": false,
                });
                if let Some(ctx) = *last_ctx {
                    usage["contextTokens"] = json!(ctx);
                }
                last["usage"] = usage;
            }
        }
        pending.clear();
        *total_in = 0;
        *total_cache = 0;
        *total_out = 0;
        *last_ctx = None;
        *has_usage = false;
        *has_current = false;
    };

    for mut step in steps {
        if step
            .get("truncated_fields")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            if let Some(idx) = step.get("step_index").and_then(Value::as_i64) {
                if let Some(full) = full_by_index.remove(&idx) {
                    step = full;
                }
            }
        }

        let timestamp = step
            .get("created_at")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            });
        let step_idx = step
            .get("step_index")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(messages.len());
        let step_type = step.get("type").and_then(Value::as_str).unwrap_or("");
        let is_system_prompt = step_type == "SYSTEM_MESSAGE"
            && step.get("content").and_then(Value::as_str).is_some_and(|c| {
                SENDER_SYS_RE.is_match(c) && !LOW_PRIO_RE.is_match(c)
            });

        if step_type == "USER_INPUT" || is_system_prompt {
            let content = clean_user_input(step.get("content").and_then(Value::as_str).unwrap_or(""));
            if content.is_empty() {
                continue;
            }
            finalize_assistant(
                &mut messages,
                &mut pending,
                &mut has_current_assistant,
                &mut total_in,
                &mut total_cache,
                &mut total_out,
                &mut last_ctx,
                &mut has_usage,
            );
            messages.push(json!({
                "id": format!("agy-user-{step_idx}"),
                "role": "user",
                "content": content,
                "timestamp": timestamp,
            }));
            continue;
        }

        let source = step.get("source").and_then(Value::as_str);
        let is_generic_result = step_type == "GENERIC"
            && matches!(source, Some("MODEL" | "SYSTEM") | None);

        if step_type == "PLANNER_RESPONSE" || is_generic_result {
            if !has_current_assistant {
                messages.push(json!({
                    "id": format!("agy-assistant-{step_idx}"),
                    "role": "assistant",
                    "content": "",
                    "events": [],
                    "timestamp": timestamp,
                }));
                has_current_assistant = true;
            }
            let current = messages.last_mut().unwrap();
            let mut new_events: Vec<Value> = Vec::new();

            if step_type == "PLANNER_RESPONSE" {
                flush_deferred(&mut pending, &mut new_events);
                pending.clear();
                let inp = step.get("input_tokens").and_then(Value::as_u64);
                let cr = step.get("cache_read_tokens").and_then(Value::as_u64);
                let out = step.get("output_tokens").and_then(Value::as_u64);
                if inp.is_some() || cr.is_some() || out.is_some() {
                    let i = inp.unwrap_or(0);
                    let c = cr.unwrap_or(0);
                    let o = out.unwrap_or(0);
                    total_in += i;
                    total_cache += c;
                    total_out += o;
                    if i + c > 0 {
                        last_ctx = Some(i + c);
                    }
                    has_usage = true;
                }
                if let Some(thinking) = step
                    .get("thinking")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                {
                    new_events.push(json!({"type": "thinking", "content": thinking}));
                }
                if let Some(text) = step
                    .get("content")
                    .and_then(Value::as_str)
                    .filter(|t| !t.trim().is_empty())
                {
                    new_events.push(json!({"type": "text", "content": text}));
                }
                for (i, call) in step
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let mapped = map_tool_call(call, step_idx, i);
                    let ev = json!({
                        "type": "tool_use",
                        "tool": mapped.tool,
                        "input": mapped.input,
                        "toolUseId": mapped.tool_use_id,
                    });
                    if mapped.is_subagent {
                        pending.push_back(PendingCall {
                            tool_use_id: mapped.tool_use_id,
                            is_subagent: true,
                            deferred: true,
                            tool_event: Some(ev),
                        });
                    } else {
                        new_events.push(ev.clone());
                        pending.push_back(PendingCall {
                            tool_use_id: mapped.tool_use_id,
                            is_subagent: false,
                            deferred: false,
                            tool_event: Some(ev),
                        });
                    }
                }
            } else if is_generic_result {
                let mut item = pending.pop_front();
                let raw_out = step
                    .get("content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| step.get("error").and_then(Value::as_str))
                    .unwrap_or("");
                let output = clean_tool_result_output(raw_out);
                let mut tool_use_id = item
                    .as_ref()
                    .map(|p| p.tool_use_id.clone())
                    .unwrap_or_else(|| format!("agy-step-{step_idx}-result"));
                if let Some(ref mut p) = item {
                    if p.is_subagent {
                        if let Some(sub_id) = extract_subagent_id(&output, parent_session_id) {
                            tool_use_id = format!("subagent-{sub_id}");
                            if let Some(ref mut ev) = p.tool_event {
                                ev["toolUseId"] = json!(tool_use_id);
                                ev["transcriptAvailable"] = json!(true);
                            }
                        }
                        if p.deferred {
                            p.deferred = false;
                            if let Some(ev) = p.tool_event.clone() {
                                new_events.push(ev);
                            }
                        }
                    }
                }
                new_events.push(json!({
                    "type": "tool_result",
                    "output": output,
                    "isError": step.get("status").and_then(Value::as_str) == Some("ERROR"),
                    "toolUseId": tool_use_id,
                }));
            }

            let events_arr = current["events"].as_array_mut().unwrap();
            let mut text_append = String::new();
            for ev in new_events {
                if ev["type"] == "text" {
                    if let Some(t) = ev["content"].as_str() {
                        if !text_append.is_empty() {
                            text_append.push_str("\n\n");
                        }
                        text_append.push_str(t);
                    }
                }
                events_arr.push(ev);
            }
            if !text_append.is_empty() {
                let prev = current["content"].as_str().unwrap_or("");
                current["content"] = if prev.is_empty() {
                    json!(text_append)
                } else {
                    json!(format!("{prev}\n\n{text_append}"))
                };
            }
        }
    }

    finalize_assistant(
        &mut messages,
        &mut pending,
        &mut has_current_assistant,
        &mut total_in,
        &mut total_cache,
        &mut total_out,
        &mut last_ctx,
        &mut has_usage,
    );
    messages
}

pub fn load_history(
    db: &Connection,
    ppm_home: &Path,
    session_id: &str,
) -> Result<Vec<Value>, api::Failure> {
    let dirs = all_brain_dirs(db, ppm_home);
    let mut seen = HashSet::new();
    load_history_inner(session_id, &dirs, 0, &mut seen)
}

/// The reference reads the transcript and the full transcript whole (`readFileSync`), with no
/// bound: here both are read a line at a time, so what a read holds is the steps it keeps.
fn load_history_inner(
    session_id: &str,
    brain_dirs: &[PathBuf],
    depth: usize,
    seen: &mut HashSet<String>,
) -> Result<Vec<Value>, api::Failure> {
    if depth > 2 || !seen.insert(session_id.to_owned()) {
        return Ok(vec![]);
    }
    let Some(loc) = find_transcript_path(session_id, brain_dirs) else {
        return Ok(vec![]);
    };
    let Ok((file, _)) = open_regular_nofollow(&loc.transcript_path) else {
        return Ok(vec![]);
    };

    let mut steps: Vec<Value> = Vec::new();
    let mut wanted_full: HashSet<i64> = HashSet::new();
    let mut reader = BufReader::new(file);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        // `readFileSync(path, "utf-8")` inside the reference's `try`: bytes that are not UTF-8 are
        // replaced, and a read that fails part way answers no history at all, never a shorter one.
        match reader.read_until(b'\n', &mut raw) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => return Ok(vec![]),
        }
        let line = String::from_utf8_lossy(&raw);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
            if parsed
                .get("truncated_fields")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
            {
                if let Some(idx) = parsed.get("step_index").and_then(Value::as_i64) {
                    wanted_full.insert(idx);
                }
            }
            steps.push(parsed);
        }
    }

    let mut full_by_index: HashMap<i64, Value> = HashMap::new();
    if !wanted_full.is_empty() {
        if let Some(full_path) = loc.full_transcript_path.as_ref() {
            if let Ok((full_file, _)) = open_regular_nofollow(full_path) {
                {
                    let mut full_reader = BufReader::new(full_file);
                    loop {
                        raw.clear();
                        // A full transcript that fails part way is not used at all: the reference
                        // falls back to the compact lines.
                        match full_reader.read_until(b'\n', &mut raw) {
                            Ok(0) => break,
                            Ok(_) => {}
                            Err(_) => {
                                full_by_index.clear();
                                break;
                            }
                        }
                        let line = String::from_utf8_lossy(&raw);
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                            if let Some(idx) = parsed.get("step_index").and_then(Value::as_i64) {
                                if wanted_full.contains(&idx) {
                                    full_by_index.insert(idx, parsed);
                                    if full_by_index.len() == wanted_full.len() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut messages = parse_transcript_steps(steps, full_by_index, Some(session_id));

    if depth < 2 {
        for msg in &mut messages {
            if let Some(events) = msg.get_mut("events").and_then(Value::as_array_mut) {
                for ev in events {
                    if ev["type"] == "tool_use" && ev["tool"] == "Agent" {
                        if let Some(sub_id) = ev["toolUseId"]
                            .as_str()
                            .and_then(|s| s.strip_prefix("subagent-"))
                            .map(str::to_owned)
                        {
                            if let Ok(sub_msgs) =
                                load_history_inner(&sub_id, brain_dirs, depth + 1, seen)
                            {
                                let child_events: Vec<Value> = sub_msgs
                                    .into_iter()
                                    .flat_map(|m| {
                                        m.get("events")
                                            .and_then(Value::as_array)
                                            .cloned()
                                            .unwrap_or_default()
                                    })
                                    .collect();
                                if !child_events.is_empty() {
                                    ev["children"] = Value::Array(child_events);
                                    ev["transcriptAvailable"] = json!(true);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(messages)
}

fn normalize_path_for_match(p: &str) -> String {
    let pb = PathBuf::from(p);
    let abs = if pb.is_absolute() {
        pb
    } else {
        std::env::current_dir().map(|c| c.join(&pb)).unwrap_or(pb)
    };
    abs.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned()
}

struct SummaryEntry {
    workspace_paths: Vec<String>,
    is_subagent: bool,
}

fn load_summary_entries(brain_dir: &Path) -> Option<HashMap<String, SummaryEntry>> {
    let db_path = brain_dir.parent()?.join("conversation_summaries.db");
    if !db_path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let mut stmt = conn
        .prepare("SELECT conversation_id, workspace_uris, parent_conversation_id, nesting_depth FROM conversation_summaries")
        .ok()?;
    let mut map = HashMap::new();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })
        .ok()?;
    for row in rows.flatten() {
        let uris: Vec<String> = row
            .1
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
            .unwrap_or_default();
        let workspace_paths = uris
            .into_iter()
            .filter_map(|u| {
                let path = if let Ok(parsed) = url::Url::parse(&u) {
                    parsed
                        .to_file_path()
                        .ok()
                        .map(|p| p.to_string_lossy().into_owned())
                } else {
                    None
                };
                let s = path.unwrap_or_else(|| {
                    u.strip_prefix("file://")
                        .unwrap_or(&u)
                        .to_owned()
                });
                (!s.is_empty()).then(|| normalize_path_for_match(&s))
            })
            .collect();
        let is_subagent =
            row.2.as_deref().is_some_and(|p| !p.is_empty()) || row.3.unwrap_or(0) > 0;
        map.insert(
            row.0,
            SummaryEntry {
                workspace_paths,
                is_subagent,
            },
        );
    }
    Some(map)
}

static SUBAGENT_SCAN_CACHE: LazyLock<Mutex<HashMap<(PathBuf, u64, u128), Vec<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Maximum bytes buffered on the fast `serde_json::from_slice` path per JSONL line.
/// Lines exceeding this threshold switch seamlessly to the O(1)-memory streaming JSON parser
/// (`parse_oversized_step_streaming`), keeping peak memory strictly bounded regardless of line
/// length or JSON property ordering.
const FAST_SUBAGENT_LINE_BYTES: usize = 256 * 1024;
const STREAM_SCANNER_WINDOW_BYTES: usize = 16 * 1024;
const STREAM_SCANNER_OVERLAP_BYTES: usize = 512;

#[inline]
fn bytes_contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[derive(Debug, PartialEq, Eq)]
enum LinePrefix {
    Eof,
    Complete,
    Oversized,
}

/// Reads one `\n`-terminated line up to `max_bytes` into `buf`.
/// When a line exceeds `max_bytes` before `\n`, stops immediately leaving `reader` positioned
/// at byte `max_bytes` of that line so the streaming parser can consume the remainder.
fn read_line_prefix<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<LinePrefix> {
    buf.clear();
    let mut read_any = false;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(if read_any {
                LinePrefix::Complete
            } else {
                LinePrefix::Eof
            });
        }
        read_any = true;
        let nl = chunk.iter().position(|&b| b == b'\n');
        let avail = nl.map_or(chunk.len(), |i| i + 1);
        if buf.len() + avail <= max_bytes {
            buf.extend_from_slice(&chunk[..avail]);
            reader.consume(avail);
            if nl.is_some() {
                return Ok(LinePrefix::Complete);
            }
        } else {
            let take = max_bytes.saturating_sub(buf.len()).min(avail);
            buf.extend_from_slice(&chunk[..take]);
            reader.consume(take);
            return Ok(LinePrefix::Oversized);
        }
    }
}

/// Streams the remainder of an oversized line from `reader` up to (and consuming) its terminating `\n`.
struct LineRestReader<'a, R: BufRead> {
    reader: &'a mut R,
    hit_nl: bool,
}

impl<'a, R: BufRead> LineRestReader<'a, R> {
    fn new(reader: &'a mut R) -> Self {
        Self {
            reader,
            hit_nl: false,
        }
    }

    fn fill_line_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.hit_nl {
            return Ok(&[]);
        }
        let pos = {
            let chunk = self.reader.fill_buf()?;
            if chunk.is_empty() {
                self.hit_nl = true;
                return Ok(&[]);
            }
            chunk.iter().position(|&b| b == b'\n')
        };
        if pos == Some(0) {
            self.reader.consume(1);
            self.hit_nl = true;
            return Ok(&[]);
        }
        let chunk = self.reader.fill_buf()?;
        Ok(match pos {
            Some(i) => &chunk[..i],
            None => chunk,
        })
    }

    fn consume_line(&mut self, amt: usize) {
        self.reader.consume(amt);
    }

    /// Consumes through the terminating `\n` (or EOF) so the underlying reader sits on the next line.
    fn drain_to_newline(&mut self) {
        if self.hit_nl {
            return;
        }
        loop {
            let Ok(chunk) = self.reader.fill_buf() else {
                self.hit_nl = true;
                return;
            };
            if chunk.is_empty() {
                self.hit_nl = true;
                return;
            }
            if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                self.reader.consume(pos + 1);
                self.hit_nl = true;
                return;
            }
            let n = chunk.len();
            self.reader.consume(n);
        }
    }
}

/// Bounded-memory byte stream chaining the already-read prefix and the rest of one JSONL line.
struct JsonLineStream<'a, R: BufRead> {
    prefix: &'a [u8],
    prefix_pos: usize,
    rest: LineRestReader<'a, R>,
}

impl<'a, R: BufRead> JsonLineStream<'a, R> {
    fn new(prefix: &'a [u8], reader: &'a mut R) -> Self {
        Self {
            prefix,
            prefix_pos: 0,
            rest: LineRestReader::new(reader),
        }
    }

    fn drain_to_newline(&mut self) {
        self.rest.drain_to_newline();
    }

    fn fill(&mut self) -> Result<&[u8], ()> {
        if self.prefix_pos < self.prefix.len() {
            return Ok(&self.prefix[self.prefix_pos..]);
        }
        self.rest.fill_line_buf().map_err(|_| ())
    }

    fn consume(&mut self, n: usize) {
        if self.prefix_pos < self.prefix.len() {
            self.prefix_pos += n;
        } else {
            self.rest.consume_line(n);
        }
    }

    fn peek(&mut self) -> Result<Option<u8>, ()> {
        Ok(self.fill()?.first().copied())
    }

    fn next(&mut self) -> Result<Option<u8>, ()> {
        let Some(b) = self.peek()? else {
            return Ok(None);
        };
        self.consume(1);
        Ok(Some(b))
    }

    fn expect(&mut self, expected: u8) -> Result<(), ()> {
        match self.next()? {
            Some(b) if b == expected => Ok(()),
            _ => Err(()),
        }
    }

    fn skip_ws(&mut self) -> Result<(), ()> {
        loop {
            let buf = self.fill()?;
            if buf.is_empty() {
                return Ok(());
            }
            let non_ws = buf
                .iter()
                .position(|&b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
            match non_ws {
                Some(0) => return Ok(()),
                Some(n) => {
                    self.consume(n);
                    return Ok(());
                }
                None => {
                    let n = buf.len();
                    self.consume(n);
                }
            }
        }
    }

    fn read_hex4(&mut self) -> Result<u16, ()> {
        let mut val: u16 = 0;
        for _ in 0..4 {
            let b = self.next()?.ok_or(())?;
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return Err(()),
            };
            val = (val << 4) | d;
        }
        Ok(val)
    }

    fn decode_escape_into(&mut self, mut emit: impl FnMut(&[u8])) -> Result<(), ()> {
        let esc = self.next()?.ok_or(())?;
        match esc {
            b'"' => emit(b"\""),
            b'\\' => emit(b"\\"),
            b'/' => emit(b"/"),
            b'b' => emit(b"\x08"),
            b'f' => emit(b"\x0c"),
            b'n' => emit(b"\n"),
            b'r' => emit(b"\r"),
            b't' => emit(b"\t"),
            b'u' => {
                let code = self.read_hex4()?;
                let ch = if (0xD800..=0xDBFF).contains(&code) {
                    // UTF-16 surrogate pair
                    if self.peek()? == Some(b'\\') {
                        self.consume(1);
                        if self.next()? == Some(b'u') {
                            let low = self.read_hex4()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                char::from_u32(cp).unwrap_or('\u{FFFD}')
                            } else {
                                '\u{FFFD}'
                            }
                        } else {
                            return Err(());
                        }
                    } else {
                        '\u{FFFD}'
                    }
                } else {
                    char::from_u32(code as u32).unwrap_or('\u{FFFD}')
                };
                let mut tmp = [0u8; 4];
                emit(ch.encode_utf8(&mut tmp).as_bytes());
            }
            _ => return Err(()),
        }
        Ok(())
    }

    /// Streams a JSON string (starting at `"`) into `on_slice` in chunks; while `on_slice` returns
    /// `true`, decoded bytes continue being fed; once it returns `false`, the remainder is fast-skipped
    /// while still validating JSON string syntax.
    fn stream_string(&mut self, mut on_slice: impl FnMut(&[u8]) -> bool) -> Result<(), ()> {
        self.expect(b'"')?;
        let mut active = true;
        loop {
            let buf = self.fill()?;
            if buf.is_empty() {
                return Err(());
            }
            let special = buf
                .iter()
                .position(|&b| b == b'"' || b == b'\\' || b < 0x20);
            match special {
                None => {
                    if active {
                        active = on_slice(buf);
                    }
                    let n = buf.len();
                    self.consume(n);
                }
                Some(pos) => {
                    let b = buf[pos];
                    if b < 0x20 {
                        return Err(());
                    }
                    if pos > 0 && active {
                        active = on_slice(&buf[..pos]);
                    }
                    self.consume(pos + 1);
                    if b == b'"' {
                        return Ok(());
                    }
                    // Escaped character (`b == b'\\'`)
                    if active {
                        self.decode_escape_into(|s| {
                            if active {
                                active = on_slice(s);
                            }
                        })?;
                    } else {
                        self.decode_escape_into(|_| {})?;
                    }
                }
            }
        }
    }

    fn skip_string(&mut self) -> Result<(), ()> {
        self.stream_string(|_| false)
    }

    /// Reads a JSON string up to `cap` UTF-8 bytes; returns `Ok(Some(s))` if within `cap`,
    /// or `Ok(None)` if longer (remainder still streamed and syntax-validated).
    fn read_short_string(&mut self, cap: usize) -> Result<Option<String>, ()> {
        let mut out = Vec::new();
        let mut overflow = false;
        self.stream_string(|slice| {
            if out.len() + slice.len() <= cap {
                out.extend_from_slice(slice);
                true
            } else {
                overflow = true;
                out.clear();
                false
            }
        })?;
        if overflow {
            Ok(None)
        } else {
            Ok(Some(String::from_utf8_lossy(&out).into_owned()))
        }
    }

    fn skip_number(&mut self) -> Result<(), ()> {
        if self.peek()? == Some(b'-') {
            self.consume(1);
        }
        match self.next()? {
            Some(b'0') => {}
            Some(b'1'..=b'9') => {
                while matches!(self.peek()?, Some(b'0'..=b'9')) {
                    self.consume(1);
                }
            }
            _ => return Err(()),
        }
        if self.peek()? == Some(b'.') {
            self.consume(1);
            if !matches!(self.next()?, Some(b'0'..=b'9')) {
                return Err(());
            }
            while matches!(self.peek()?, Some(b'0'..=b'9')) {
                self.consume(1);
            }
        }
        if matches!(self.peek()?, Some(b'e' | b'E')) {
            self.consume(1);
            if matches!(self.peek()?, Some(b'+' | b'-')) {
                self.consume(1);
            }
            if !matches!(self.next()?, Some(b'0'..=b'9')) {
                return Err(());
            }
            while matches!(self.peek()?, Some(b'0'..=b'9')) {
                self.consume(1);
            }
        }
        Ok(())
    }

    fn skip_literal(&mut self, lit: &[u8]) -> Result<(), ()> {
        for &b in lit {
            self.expect(b)?;
        }
        Ok(())
    }

    /// Iteratively skips any valid JSON value without recursion or heap buffering of value payloads.
    fn skip_value(&mut self) -> Result<(), ()> {
        #[derive(Clone, Copy)]
        enum Frame {
            Obj,
            Arr,
        }
        const MAX_DEPTH: usize = 512;
        let mut stack: Vec<Frame> = Vec::new();
        loop {
            self.skip_ws()?;
            match self.peek()? {
                Some(b'"') => self.skip_string()?,
                Some(b't') => self.skip_literal(b"true")?,
                Some(b'f') => self.skip_literal(b"false")?,
                Some(b'n') => self.skip_literal(b"null")?,
                Some(b'-' | b'0'..=b'9') => self.skip_number()?,
                Some(b'{') => {
                    if stack.len() >= MAX_DEPTH {
                        return Err(());
                    }
                    self.consume(1);
                    self.skip_ws()?;
                    if self.peek()? == Some(b'}') {
                        self.consume(1);
                    } else {
                        stack.push(Frame::Obj);
                        self.skip_string()?;
                        self.skip_ws()?;
                        self.expect(b':')?;
                        continue;
                    }
                }
                Some(b'[') => {
                    if stack.len() >= MAX_DEPTH {
                        return Err(());
                    }
                    self.consume(1);
                    self.skip_ws()?;
                    if self.peek()? == Some(b']') {
                        self.consume(1);
                    } else {
                        stack.push(Frame::Arr);
                        continue;
                    }
                }
                _ => return Err(()),
            }
            // Value finished: unwind open containers.
            loop {
                let Some(&top) = stack.last() else {
                    return Ok(());
                };
                self.skip_ws()?;
                match top {
                    Frame::Obj => match self.next()? {
                        Some(b'}') => {
                            stack.pop();
                        }
                        Some(b',') => {
                            self.skip_ws()?;
                            self.skip_string()?;
                            self.skip_ws()?;
                            self.expect(b':')?;
                            break;
                        }
                        _ => return Err(()),
                    },
                    Frame::Arr => match self.next()? {
                        Some(b']') => {
                            stack.pop();
                        }
                        Some(b',') => break,
                        _ => return Err(()),
                    },
                }
            }
        }
    }
}

/// Rolling-window streaming equivalent of `extract_subagent_id` with O(1) memory (~16 KiB).
struct SubagentIdScanner {
    owner_lower: String,
    buf: Vec<u8>,
    explicit_hit: Option<String>,
    uuid_hit: Option<String>,
}

impl SubagentIdScanner {
    fn new(owner_lower: &str) -> Self {
        Self {
            owner_lower: owner_lower.to_owned(),
            buf: Vec::with_capacity(STREAM_SCANNER_WINDOW_BYTES),
            explicit_hit: None,
            uuid_hit: None,
        }
    }

    fn has_explicit(&self) -> bool {
        self.explicit_hit.is_some()
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if self.explicit_hit.is_some() || bytes.is_empty() {
            return;
        }
        let mut off = 0;
        while off < bytes.len() && self.explicit_hit.is_none() {
            let room = STREAM_SCANNER_WINDOW_BYTES.saturating_sub(self.buf.len());
            if room == 0 {
                self.flush_chunk(false);
                continue;
            }
            let take = room.min(bytes.len() - off);
            self.buf.extend_from_slice(&bytes[off..off + take]);
            off += take;
            if self.buf.len() >= STREAM_SCANNER_WINDOW_BYTES {
                self.flush_chunk(false);
            }
        }
    }

    fn utf8_safe_prefix_len(data: &[u8]) -> usize {
        // Back up at most 3 bytes if `data` ends in an incomplete multi-byte UTF-8 sequence.
        let len = data.len();
        for back in 0..4.min(len) {
            let idx = len - back;
            if back == 0 {
                if std::str::from_utf8(&data[len.saturating_sub(4)..]).is_ok() {
                    return len;
                }
            } else {
                let start = data[idx];
                if (start & 0xC0) != 0x80 {
                    let expected = if start < 0x80 {
                        1
                    } else if (start & 0xE0) == 0xC0 {
                        2
                    } else if (start & 0xF0) == 0xE0 {
                        3
                    } else if (start & 0xF8) == 0xF0 {
                        4
                    } else {
                        1
                    };
                    if idx + expected <= len {
                        return len;
                    }
                    return idx;
                }
            }
        }
        len
    }

    fn scan_text(&mut self, text: &str, is_final: bool) {
        if self.explicit_hit.is_none() {
            for cap in SUBAGENT_EXPLICIT_RE.captures_iter(text) {
                if let Some(m) = cap.get(1) {
                    if !is_final && m.end() == text.len() {
                        continue;
                    }
                    if m.as_str().to_ascii_lowercase() != self.owner_lower {
                        self.explicit_hit = Some(m.as_str().to_owned());
                        return;
                    }
                }
            }
        }
        if self.uuid_hit.is_none() {
            for cap in SUBAGENT_UUID_RE.captures_iter(text) {
                if let Some(m) = cap.get(1) {
                    if !is_final && m.end() == text.len() {
                        continue;
                    }
                    if m.as_str().to_ascii_lowercase() != self.owner_lower {
                        self.uuid_hit = Some(m.as_str().to_owned());
                        break;
                    }
                }
            }
        }
    }

    fn flush_chunk(&mut self, is_final: bool) {
        if self.buf.is_empty() {
            return;
        }
        let valid_end = if is_final {
            self.buf.len()
        } else {
            Self::utf8_safe_prefix_len(&self.buf)
        };
        let text = String::from_utf8_lossy(&self.buf[..valid_end]).into_owned();
        self.scan_text(&text, is_final);
        if is_final || self.explicit_hit.is_some() {
            self.buf.clear();
            return;
        }
        let mut keep_start = valid_end.saturating_sub(STREAM_SCANNER_OVERLAP_BYTES);
        while keep_start < valid_end && (self.buf[keep_start] & 0xC0) == 0x80 {
            keep_start += 1;
        }
        self.buf.drain(..keep_start);
    }

    fn finish(mut self) -> Option<String> {
        self.flush_chunk(true);
        self.explicit_hit.or(self.uuid_hit)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamingStepKind {
    Unknown,
    PlannerResponse,
    Generic,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamingSource {
    Eligible,
    Other,
}

struct StreamingStep {
    kind: StreamingStepKind,
    source: StreamingSource,
    tool_calls: Option<Vec<bool>>,
    subagent_id: Option<String>,
}

/// Streams a JSON `tool_calls` array, extracting only each object element's `"name"` field
/// (`== "invoke_subagent"`) and skipping arbitrarily huge `"args"` blobs in O(1) memory.
fn parse_streaming_tool_calls<R: BufRead>(
    stream: &mut JsonLineStream<'_, R>,
) -> Result<Option<Vec<bool>>, ()> {
    stream.skip_ws()?;
    if stream.peek()? != Some(b'[') {
        stream.skip_value()?;
        return Ok(None);
    }
    stream.consume(1);
    stream.skip_ws()?;
    let mut calls = Vec::new();
    if stream.peek()? == Some(b']') {
        stream.consume(1);
        return Ok(Some(calls));
    }
    loop {
        stream.skip_ws()?;
        let is_sub = if stream.peek()? == Some(b'{') {
            stream.consume(1);
            stream.skip_ws()?;
            let mut found_sub = false;
            if stream.peek()? == Some(b'}') {
                stream.consume(1);
            } else {
                loop {
                    stream.skip_ws()?;
                    let key = stream.read_short_string(32)?;
                    stream.skip_ws()?;
                    stream.expect(b':')?;
                    stream.skip_ws()?;
                    if key.as_deref() == Some("name") && stream.peek()? == Some(b'"') {
                        let name = stream.read_short_string(64)?;
                        found_sub = name.as_deref() == Some("invoke_subagent");
                    } else {
                        stream.skip_value()?;
                    }
                    stream.skip_ws()?;
                    match stream.next()? {
                        Some(b',') => continue,
                        Some(b'}') => break,
                        _ => return Err(()),
                    }
                }
            }
            found_sub
        } else {
            stream.skip_value()?;
            false
        };
        if calls.len() < 4096 {
            calls.push(is_sub);
        }
        stream.skip_ws()?;
        match stream.next()? {
            Some(b',') => continue,
            Some(b']') => return Ok(Some(calls)),
            _ => return Err(()),
        }
    }
}

/// Parses one arbitrarily large JSONL step object in O(1) memory regardless of property order,
/// validating the full top-level JSON object syntax before returning `Some(StreamingStep)`.
fn parse_oversized_step_streaming<R: BufRead>(
    stream: &mut JsonLineStream<'_, R>,
    owner_lower: &str,
    want_content: bool,
) -> Option<StreamingStep> {
    stream.skip_ws().ok()?;
    if stream.peek().ok()? != Some(b'{') {
        return None;
    }
    stream.consume(1);
    stream.skip_ws().ok()?;

    let mut kind = StreamingStepKind::Unknown;
    let mut source = StreamingSource::Eligible;
    let mut tool_calls: Option<Vec<bool>> = None;
    let mut subagent_id: Option<String> = None;

    if stream.peek().ok()? == Some(b'}') {
        stream.consume(1);
    } else {
        loop {
            stream.skip_ws().ok()?;
            let key = stream.read_short_string(32).ok()?;
            stream.skip_ws().ok()?;
            stream.expect(b':').ok()?;
            stream.skip_ws().ok()?;
            match key.as_deref() {
                Some("type") => {
                    if stream.peek().ok()? == Some(b'"') {
                        let val = stream.read_short_string(64).ok()?;
                        kind = match val.as_deref() {
                            Some("PLANNER_RESPONSE") => StreamingStepKind::PlannerResponse,
                            Some("GENERIC") => StreamingStepKind::Generic,
                            _ => StreamingStepKind::Other,
                        };
                    } else {
                        stream.skip_value().ok()?;
                        kind = StreamingStepKind::Other;
                    }
                }
                Some("source") => {
                    match stream.peek().ok()? {
                        Some(b'"') => {
                            let val = stream.read_short_string(64).ok()?;
                            source = match val.as_deref() {
                                Some("" | "MODEL" | "SYSTEM") => StreamingSource::Eligible,
                                _ => StreamingSource::Other,
                            };
                        }
                        Some(b'n') => {
                            stream.skip_literal(b"null").ok()?;
                            source = StreamingSource::Eligible;
                        }
                        _ => {
                            stream.skip_value().ok()?;
                            source = StreamingSource::Other;
                        }
                    }
                }
                Some("tool_calls") => {
                    tool_calls = parse_streaming_tool_calls(stream).ok()?;
                }
                Some("content") => {
                    if want_content && stream.peek().ok()? == Some(b'"') {
                        let mut scanner = SubagentIdScanner::new(owner_lower);
                        stream
                            .stream_string(|slice| {
                                scanner.push_bytes(slice);
                                !scanner.has_explicit()
                            })
                            .ok()?;
                        subagent_id = scanner.finish();
                    } else {
                        stream.skip_value().ok()?;
                        subagent_id = None;
                    }
                }
                _ => {
                    stream.skip_value().ok()?;
                }
            }
            stream.skip_ws().ok()?;
            match stream.next().ok()? {
                Some(b',') => continue,
                Some(b'}') => break,
                _ => return None,
            }
        }
    }
    // Reject trailing non-whitespace garbage after the top-level JSON object (matches JSON.parse).
    stream.skip_ws().ok()?;
    if stream.peek().ok()?.is_some() {
        return None;
    }
    Some(StreamingStep {
        kind,
        source,
        tool_calls,
        subagent_id,
    })
}

/// Extracts subagent conversation IDs spawned via `invoke_subagent` from an Antigravity
/// transcript by streaming line-by-line in strictly bounded memory (fast `serde_json` path for
/// lines `<= 256 KiB` and a property-order-independent O(1)-memory streaming JSON parser for
/// oversized lines), mirroring TS `antigravity-history.ts:extractSubagentIdsFromTranscript` even
/// when the parent transcript runs to hundreds of MiB or individual lines are oversized.
/// Results are cached by `(path, size, mtime)`.
fn extract_subagent_ids_from_transcript(path: &Path, owner_id: &str) -> Vec<String> {
    let Ok((file, size)) = open_regular_nofollow(path) else {
        return Vec::new();
    };
    if size == 0 {
        return Vec::new();
    }
    let mtime_nanos = file
        .metadata()
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let cache_key = (path.to_path_buf(), size, mtime_nanos);
    if let Ok(cache) = SUBAGENT_SCAN_CACHE.lock() {
        if let Some(hit) = cache.get(&cache_key) {
            return hit.clone();
        }
    }

    let owner_lower = owner_id.to_ascii_lowercase();
    let mut pending_is_subagent: VecDeque<bool> = VecDeque::new();
    let mut found: Vec<String> = Vec::new();
    let mut found_lower: HashSet<String> = HashSet::new();
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line_buf: Vec<u8> = Vec::new();
    loop {
        let Ok(prefix) = read_line_prefix(&mut reader, &mut line_buf, FAST_SUBAGENT_LINE_BYTES)
        else {
            break;
        };
        match prefix {
            LinePrefix::Eof => break,
            LinePrefix::Oversized => {
                let want_content = pending_is_subagent.front().copied().unwrap_or(false);
                let parsed = {
                    let mut stream = JsonLineStream::new(&line_buf, &mut reader);
                    let step = parse_oversized_step_streaming(&mut stream, &owner_lower, want_content);
                    stream.drain_to_newline();
                    step
                };
                if line_buf.capacity() > 64 * 1024 {
                    line_buf = Vec::new();
                }
                let Some(step) = parsed else {
                    continue;
                };
                match step.kind {
                    StreamingStepKind::PlannerResponse => {
                        if let Some(calls) = step.tool_calls {
                            pending_is_subagent.clear();
                            pending_is_subagent.extend(calls);
                        }
                    }
                    StreamingStepKind::Generic => {
                        if step.source == StreamingSource::Eligible {
                            let is_sub = pending_is_subagent.pop_front().unwrap_or(false);
                            if is_sub {
                                if let Some(sub_id) = step.subagent_id {
                                    let lower = sub_id.to_ascii_lowercase();
                                    if lower != owner_lower && found_lower.insert(lower) {
                                        found.push(sub_id);
                                    }
                                }
                            }
                        }
                    }
                    StreamingStepKind::Unknown | StreamingStepKind::Other => {}
                }
                continue;
            }
            LinePrefix::Complete => {}
        }
        if pending_is_subagent.is_empty() {
            if !bytes_contains(&line_buf, b"invoke_subagent") {
                continue;
            }
        } else if !bytes_contains(&line_buf, b"GENERIC")
            && !bytes_contains(&line_buf, b"PLANNER_RESPONSE")
        {
            continue;
        }
        let Ok(step) = serde_json::from_slice::<Value>(&line_buf) else {
            continue;
        };
        match step["type"].as_str() {
            Some("PLANNER_RESPONSE") => {
                if let Some(calls) = step["tool_calls"].as_array() {
                    pending_is_subagent.clear();
                    for c in calls {
                        pending_is_subagent.push_back(c["name"].as_str() == Some("invoke_subagent"));
                    }
                }
            }
            Some("GENERIC") => {
                let src = step["source"].as_str();
                if matches!(src, None | Some("" | "MODEL" | "SYSTEM")) {
                    let is_sub = pending_is_subagent.pop_front().unwrap_or(false);
                    if is_sub {
                        if let Some(content) = step["content"].as_str() {
                            if let Some(sub_id) = extract_subagent_id(content, Some(owner_id)) {
                                let lower = sub_id.to_ascii_lowercase();
                                if lower != owner_lower && found_lower.insert(lower) {
                                    found.push(sub_id);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if let Ok(mut cache) = SUBAGENT_SCAN_CACHE.lock() {
        if cache.len() >= 2048 {
            cache.clear();
        }
        cache.insert(cache_key, found.clone());
    }
    found
}

pub fn list_disk_sessions(
    db: &Connection,
    ppm_home: &Path,
    project_path: &str,
) -> Vec<(String, String, String, String)> {
    list_disk_sessions_for_project(db, ppm_home, project_path).0
}

/// Lists Antigravity disk sessions matching `project_path` AND returns lowercase session IDs
/// that TS excludes for this project (subagents from `conversation_summaries.db` or parent
/// `invoke_subagent` transcripts, plus sessions whose `conversation_summaries.db` workspace
/// attribution belongs to a different project).
pub fn list_disk_sessions_for_project(
    db: &Connection,
    ppm_home: &Path,
    project_path: &str,
) -> (Vec<(String, String, String, String)>, HashSet<String>) {
    let dirs = all_brain_dirs(db, ppm_home);
    list_disk_sessions_in_dirs(&dirs, project_path)
}

/// `isAntigravitySessionInProject`'s last resort for a transcript that names no working directory
/// (`antigravity-history.ts`): the project path counts only when `/`, `\`, `"`, a line break or the end of the text
/// follows it, so a sibling folder that merely starts with it (`<project>-bakeoff`) is not the project. On Windows
/// TS reads the text with backslash runs as `/` and lowercased, and so does this.
fn mentions_project(line: &str, norm_project: &str) -> bool {
    if norm_project.is_empty() {
        return false;
    }
    let (hay, needle): (std::borrow::Cow<'_, str>, std::borrow::Cow<'_, str>) = if cfg!(windows) {
        let mut folded = String::with_capacity(line.len());
        let mut prev_backslash = false;
        for c in line.chars() {
            if c == '\\' {
                if !prev_backslash {
                    folded.push('/');
                }
                prev_backslash = true;
            } else {
                prev_backslash = false;
                folded.push(c);
            }
        }
        (folded.to_lowercase().into(), norm_project.to_lowercase().into())
    } else {
        (line.into(), norm_project.into())
    };
    // Every start position counts, overlapping ones too (`/abc/a` is in `/abc/abc/a` at its second `/abc/a`), as a
    // regex scan would: after a candidate fails its boundary the search resumes one character further on.
    let step = needle.chars().next().map_or(1, char::len_utf8);
    let mut from = 0;
    while let Some(found) = hay[from..].find(needle.as_ref()) {
        let end = from + found + needle.len();
        if matches!(
            hay.as_bytes().get(end),
            None | Some(b'/' | b'\\' | b'"' | b'\r' | b'\n')
        ) {
            return true;
        }
        from += found + step;
    }
    false
}

fn list_disk_sessions_in_dirs(
    dirs: &[PathBuf],
    project_path: &str,
) -> (Vec<(String, String, String, String)>, HashSet<String>) {
    let norm_project = normalize_path_for_match(project_path);
    let mut seen = HashSet::new();
    let mut spawned_subagents: HashSet<String> = HashSet::new();
    let mut excluded_ids: HashSet<String> = HashSet::new();
    let mut candidates: Vec<(String, TranscriptLocation, Option<bool>)> = Vec::new();
    static CWD_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)Command Working Directory:\s*((?:[^\r\n"\\]|\\\\)+)"#).unwrap());

    for brain_dir in dirs {
        let Ok(entries) = std::fs::read_dir(brain_dir) else {
            continue;
        };
        let summaries = load_summary_entries(brain_dir);
        if let Some(ref map) = summaries {
            for (cid, sum) in map {
                if sum.is_subagent
                    || (!sum.workspace_paths.is_empty()
                        && !sum.workspace_paths.iter().any(|p| p == &norm_project))
                {
                    excluded_ids.insert(cid.to_ascii_lowercase());
                }
            }
        }
        for entry in entries.flatten() {
            let sid = entry.file_name().to_string_lossy().into_owned();
            if !is_safe_session_id(&sid) || seen.contains(&sid) {
                continue;
            }
            if summaries
                .as_ref()
                .and_then(|m| m.get(&sid))
                .is_some_and(|s| s.is_subagent)
            {
                continue;
            }
            let Some(loc) = find_transcript_path(&sid, std::slice::from_ref(brain_dir)) else {
                continue;
            };
            for sub_id in extract_subagent_ids_from_transcript(&loc.transcript_path, &sid) {
                let lower = sub_id.to_ascii_lowercase();
                spawned_subagents.insert(lower.clone());
                excluded_ids.insert(lower);
            }
            let summary_match: Option<bool> = summaries.as_ref().and_then(|m| m.get(&sid)).map(|sum| {
                !sum.workspace_paths.is_empty()
                    && sum.workspace_paths.iter().any(|p| p == &norm_project)
            });
            if summary_match == Some(false) {
                continue;
            }
            seen.insert(sid.clone());
            candidates.push((sid, loc, summary_match));
        }
    }

    let mut out = Vec::new();
    for (sid, loc, summary_match) in candidates {
        if spawned_subagents.contains(&sid.to_ascii_lowercase()) {
            continue;
        }
        // Single bounded streaming pass (at most LIST_SCAN_BYTES) for workspace match,
        // created_at (step_index 0), and first USER_INPUT title.
        let mut matches = summary_match.unwrap_or(false);
        let mut cwd_decided = summary_match.is_some();
        let mut title: Option<String> = None;
        let mut created_at: Option<String> = None;
        let mut seen_step0 = false;
        if let Ok((file, _)) = open_regular_nofollow(&loc.transcript_path) {
            let mut reader = BufReader::new(file.take(LIST_SCAN_BYTES));
            let mut line = String::new();
            loop {
                line.clear();
                let Ok(n) = reader.read_line(&mut line) else {
                    break;
                };
                if n == 0 {
                    break;
                }
                if !cwd_decided {
                    if let Some(cap) = CWD_RE.captures(&line).and_then(|c| c.get(1)) {
                        let norm_cwd = normalize_path_for_match(
                            cap.as_str().replace("\\\\", "\\").trim(),
                        );
                        matches = norm_cwd == norm_project
                            || norm_cwd.starts_with(&format!("{norm_project}/"));
                        cwd_decided = true;
                        if !matches {
                            break;
                        }
                    } else if mentions_project(&line, &norm_project) {
                        matches = true;
                    }
                }
                if title.is_none() || !seen_step0 {
                    let t = line.trim();
                    if !t.is_empty() {
                        if let Ok(step) = serde_json::from_str::<Value>(t) {
                            if !seen_step0 && step["step_index"].as_i64() == Some(0) {
                                seen_step0 = true;
                                if let Some(ca) = step["created_at"].as_str() {
                                    created_at = Some(ca.to_owned());
                                }
                            }
                            if title.is_none() && step["type"] == "USER_INPUT" {
                                if let Some(c) = step["content"].as_str() {
                                    let cleaned = clean_user_input(c);
                                    if let Some(first) = cleaned
                                        .lines()
                                        .map(str::trim)
                                        .find(|l| !l.is_empty())
                                    {
                                        title = Some(first.chars().take(80).collect());
                                    }
                                }
                            }
                        }
                    }
                }
                if matches && title.is_some() && seen_step0 {
                    break;
                }
            }
        }
        if !matches {
            continue;
        }
        let title = title.unwrap_or_else(|| crate::chat::sessions::antigravity_default_title(&sid));
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut updated_at = now.clone();
        if let Ok(meta) = std::fs::metadata(&loc.transcript_path) {
            if let Ok(mt) = meta.modified() {
                let dt: chrono::DateTime<chrono::Utc> = mt.into();
                updated_at = dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            }
        }
        let created_at = created_at.unwrap_or_else(|| updated_at.clone());
        out.push((sid, title, created_at, updated_at));
    }
    (out, excluded_ids)
}

/// Extracts the first `USER_INPUT` title from an Antigravity transcript on disk using the same
/// bounded `LIST_SCAN_BYTES` streaming pass as `list_disk_sessions`.
pub fn extract_session_title_from_dirs(brain_dirs: &[PathBuf], session_id: &str) -> Option<String> {
    let loc = find_transcript_path(session_id, brain_dirs)?;
    let (file, _) = open_regular_nofollow(&loc.transcript_path).ok()?;
    let mut reader = BufReader::new(file.take(LIST_SCAN_BYTES));
    let mut line = String::new();
    loop {
        line.clear();
        let Ok(n) = reader.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let Ok(step) = serde_json::from_str::<Value>(t) else {
            continue;
        };
        if step["type"] == "USER_INPUT" {
            if let Some(c) = step["content"].as_str() {
                let cleaned = clean_user_input(c);
                if let Some(first) = cleaned.lines().map(str::trim).find(|l| !l.is_empty()) {
                    return Some(first.chars().take(80).collect());
                }
            }
        }
    }
    None
}

/// TS `isAntigravitySessionInProject`: Antigravity's own `conversation_summaries.db` decides first (a subagent belongs to no
/// project), then the project PPM recorded for the session, then the transcript itself: its `Command Working Directory`, else any
/// mention of the project's folder at a path boundary.
pub fn is_session_in_project(session_id: &str, transcript_path: &Path, project_path: &str, recorded: Option<&str>) -> bool {
    static CWD_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)Command Working Directory:\s*((?:[^\r\n"\\]|\\\\)+)"#).unwrap());
    let norm_project = normalize_path_for_match(project_path);
    let brain_dir = transcript_path.ancestors().nth(4).unwrap_or(Path::new(""));
    if let Some(summary) = load_summary_entries(brain_dir).as_ref().and_then(|m| m.get(session_id)) {
        if summary.is_subagent {
            return false;
        }
        if !summary.workspace_paths.is_empty() {
            return summary.workspace_paths.contains(&norm_project);
        }
    }
    if let Some(recorded) = recorded {
        return normalize_path_for_match(recorded) == norm_project;
    }
    let Ok(bytes) = std::fs::read(transcript_path) else { return false };
    let raw = String::from_utf8_lossy(&bytes);
    if let Some(cwd) = CWD_RE.captures(&raw).and_then(|c| c.get(1)) {
        let norm_cwd = normalize_path_for_match(cwd.as_str().replace("\\\\", "\\").trim());
        return norm_cwd == norm_project || norm_cwd.starts_with(&format!("{norm_project}/"));
    }
    mentions_project(&raw, &norm_project)
}

/// The conversations a transcript says it spawned (`extractSubagentIdsFromTranscript`).
pub fn subagent_ids(path: &Path, owner_id: &str) -> Vec<String> {
    extract_subagent_ids_from_transcript(path, owner_id)
}

struct TailPending {
    tool_use_id: String,
    is_subagent: bool,
    deferred: bool,
    ts: i64,
    tool_event: Value,
}

/// TS `createAntigravityTailParser`, for the Agent-session window: one `transcript.jsonl` line at a time. A subagent's tool_use is
/// held until the result step that names its conversation, so both carry the same `subagent-<id>`.
pub struct TailParser {
    parent_session_id: String,
    pending: VecDeque<TailPending>,
}

pub struct TailStep {
    pub events: Vec<(Value, i64)>,
    pub links: Vec<String>,
}

impl TailParser {
    pub fn new(parent_session_id: &str) -> Self {
        Self { parent_session_id: parent_session_id.to_owned(), pending: VecDeque::new() }
    }

    fn flush_deferred(&mut self, out: &mut Vec<(Value, i64)>) {
        for p in self.pending.iter_mut() {
            if p.deferred {
                p.deferred = false;
                out.push((p.tool_event.clone(), p.ts));
            }
        }
    }

    pub fn feed(&mut self, line: &str) -> TailStep {
        let mut events = Vec::new();
        let mut links = Vec::new();
        let trimmed = crate::basic::appearance::js_trim(line);
        if trimmed.is_empty() {
            return TailStep { events, links };
        }
        let Ok(step) = serde_json::from_str::<Value>(trimmed) else {
            return TailStep { events, links };
        };
        let now = || jiff::Timestamp::now().as_millisecond();
        let ts = match step["created_at"].as_str().filter(|s| !s.is_empty()) {
            Some(t) => t.parse::<jiff::Timestamp>().map(|t| t.as_millisecond()).ok().filter(|ms| *ms != 0).unwrap_or_else(now),
            None => now(),
        };
        let step_idx = step["step_index"].as_u64().unwrap_or(0) as usize;
        let text = |v: &Value| v.as_str().map(str::to_owned);
        match step["type"].as_str() {
            Some("PLANNER_RESPONSE") => {
                self.flush_deferred(&mut events);
                self.pending.clear();
                if let Some(t) = text(&step["thinking"]) {
                    let t = crate::basic::appearance::js_trim(&t).to_owned();
                    if !t.is_empty() {
                        events.push((json!({"type": "thinking", "content": t}), ts));
                    }
                }
                if let Some(c) = text(&step["content"]) {
                    if !crate::basic::appearance::js_trim(&c).is_empty() {
                        events.push((json!({"type": "text", "content": c}), ts));
                    }
                }
                for (i, call) in step["tool_calls"].as_array().map(Vec::as_slice).unwrap_or_default().iter().enumerate() {
                    let mapped = map_tool_call(call, step_idx, i);
                    let ev = json!({"type": "tool_use", "tool": mapped.tool, "input": mapped.input, "toolUseId": mapped.tool_use_id});
                    if !mapped.is_subagent {
                        events.push((ev.clone(), ts));
                    }
                    self.pending.push_back(TailPending {
                        tool_use_id: mapped.tool_use_id,
                        is_subagent: mapped.is_subagent,
                        deferred: mapped.is_subagent,
                        ts,
                        tool_event: ev,
                    });
                }
            }
            Some("GENERIC") if matches!(step["source"].as_str(), Some("MODEL" | "SYSTEM")) || step["source"].is_null() => {
                let pending = self.pending.pop_front();
                let raw = [&step["content"], &step["error"]].into_iter().find_map(|v| v.as_str().filter(|s| !s.is_empty())).unwrap_or("");
                let output = clean_tool_result_output(raw);
                let mut tool_use_id = pending.as_ref().map(|p| p.tool_use_id.clone()).unwrap_or_else(|| format!("agy-step-{step_idx}-result"));
                if let Some(mut p) = pending.filter(|p| p.is_subagent) {
                    if let Some(sub_id) = extract_subagent_id(&output, Some(self.parent_session_id.as_str())) {
                        links.push(sub_id.clone());
                        tool_use_id = format!("subagent-{sub_id}");
                        p.tool_event["toolUseId"] = json!(tool_use_id);
                        p.tool_event["transcriptAvailable"] = json!(true);
                    }
                    if p.deferred {
                        events.push((p.tool_event, p.ts));
                    }
                }
                events.push((json!({"type": "tool_result", "output": output, "isError": step["status"] == "ERROR", "toolUseId": tool_use_id}), ts));
            }
            _ => {}
        }
        TailStep { events, links }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A transcript that names no working directory belongs to the project only when its path is followed by a
    /// boundary: the cutover rehearsal listed two chats of `ppm-bakeoff-agy` / `ppm-android-agy` under `ppm`.
    #[test]
    fn project_mention_needs_a_boundary_so_a_sibling_with_the_same_prefix_is_not_the_project() {
        let project = "/home/u/Projects/ppm";
        for text in [
            "open /home/u/Projects/ppm/src/main.rs",
            "cd \"/home/u/Projects/ppm\"",
            "cwd is /home/u/Projects/ppm\n",
            "cwd is /home/u/Projects/ppm",
            "x /home/u/Projects/ppm-bakeoff-agy and /home/u/Projects/ppm/src",
        ] {
            assert!(mentions_project(text, project), "{text:?} names the project");
        }
        // An overlapping later occurrence still counts: the first one is followed by `b`, the second ends the text.
        assert!(mentions_project("/abc/abc/a", "/abc/a"));
        assert!(mentions_project("/abc/ab/abc/a\n", "/abc/a"));
        assert!(!mentions_project("/abc/abc/ab", "/abc/a"));
        for text in [
            "open /home/u/Projects/ppm-bakeoff-agy/src",
            "{\"p\":\"/home/u/Projects/ppm-android-agy\"}",
            "/home/u/Projects/ppmx",
            "/home/u/Projects/pp",
            "",
        ] {
            assert!(!mentions_project(text, project), "{text:?} does not name the project");
        }
    }

    #[test]
    fn disk_listing_leaves_out_a_chat_that_only_names_a_sibling_project() {
        let dir = tempfile::tempdir().unwrap();
        let brain = dir.path().join("brain");
        let mk = |sid: &str, body: &str| {
            let logs = brain.join(sid).join(".system_generated").join("logs");
            std::fs::create_dir_all(&logs).unwrap();
            let line = json!({"step_index":0,"type":"USER_INPUT","created_at":"2026-12-01T00:00:00.000Z","content": body});
            std::fs::write(logs.join("transcript.jsonl"), format!("{line}\n")).unwrap();
        };
        let own = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaa1";
        let sibling = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbb2";
        mk(own, "<USER_REQUEST>\nwork in /scratch/ppm/src\n</USER_REQUEST>");
        mk(sibling, "<USER_REQUEST>\nwork in /scratch/ppm-bakeoff-agy/src\n</USER_REQUEST>");
        let (listed, _) = list_disk_sessions_in_dirs(std::slice::from_ref(&brain), "/scratch/ppm");
        let ids: Vec<&str> = listed.iter().map(|(id, _, _, _)| id.as_str()).collect();
        assert_eq!(ids, vec![own]);
    }

    #[test]
    fn a_step_with_bytes_that_are_not_utf8_does_not_cut_the_history_short() {
        // `readFileSync(path, "utf-8")` replaces such bytes and reads on.
        let dir = tempfile::tempdir().unwrap();
        let brain = dir.path().join("brain");
        let sid = "aaaaaaaa-1111-2222-3333-555555555555";
        let logs = brain.join(sid).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(json!({"step_index":0,"type":"USER_INPUT","created_at":"2026-12-01T00:00:00.000Z","content":"<USER_REQUEST>\nfirst question\n</USER_REQUEST>"}).to_string().as_bytes());
        bytes.extend_from_slice(b"\n{\"step_index\":1,\"type\":\"GENERIC\",\"source\":\"SYSTEM\",\"content\":\"bad \xff\xfe bytes\"}\n");
        bytes.extend_from_slice(json!({"step_index":2,"type":"USER_INPUT","created_at":"2026-12-01T00:01:00.000Z","content":"<USER_REQUEST>\nsecond question\n</USER_REQUEST>"}).to_string().as_bytes());
        bytes.push(b'\n');
        std::fs::write(logs.join("transcript.jsonl"), bytes).unwrap();

        let mut seen = HashSet::new();
        let messages = load_history_inner(sid, std::slice::from_ref(&brain), 0, &mut seen).expect("the history opens");
        let users: Vec<&str> = messages.iter().filter(|m| m["role"] == "user").filter_map(|m| m["content"].as_str()).collect();
        assert!(users.last().is_some_and(|c| c.contains("second question")), "{users:?}");
    }

    #[test]
    fn a_transcript_past_50_mib_and_its_full_transcript_are_read_whole() {
        // The reference reads both files whole: a chat whose transcript (or full transcript) is past
        // the bound ppm-rs once had must open, the truncated step taking its full copy.
        let dir = tempfile::tempdir().unwrap();
        let brain = dir.path().join("brain");
        let sid = "aaaaaaaa-1111-2222-3333-444444444444";
        let logs = brain.join(sid).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let mut f = File::create(logs.join("transcript.jsonl")).unwrap();
        let mut full = File::create(logs.join("transcript_full.jsonl")).unwrap();
        let first = json!({"step_index":0,"type":"USER_INPUT","created_at":"2026-12-01T00:00:00.000Z","content":"Command Working Directory: /scratch/huge-proj\n<USER_REQUEST>\nHuge transcript title\n</USER_REQUEST>"});
        writeln!(f, "{first}").unwrap();
        writeln!(full, "{first}").unwrap();
        let pad = "p".repeat(1024 * 1024);
        for i in 1..=52 {
            let step = json!({"step_index":i,"type":"GENERIC","source":"SYSTEM","content":format!("filler {i} {pad}")});
            writeln!(f, "{step}").unwrap();
            writeln!(full, "{step}").unwrap();
        }
        writeln!(f, "{}", json!({"step_index":53,"type":"USER_INPUT","created_at":"2026-12-01T00:01:00.000Z","content":"<USER_REQUEST>\nlast question\n</USER_REQUEST>","truncated_fields":["content"]})).unwrap();
        writeln!(full, "{}", json!({"step_index":53,"type":"USER_INPUT","created_at":"2026-12-01T00:01:00.000Z","content":"<USER_REQUEST>\nlast question, in full\n</USER_REQUEST>"})).unwrap();
        drop((f, full));
        assert!(std::fs::metadata(logs.join("transcript.jsonl")).unwrap().len() > 52 * 1024 * 1024);

        let mut seen = HashSet::new();
        let messages = load_history_inner(sid, std::slice::from_ref(&brain), 0, &mut seen).expect("the history opens");
        let users: Vec<&str> = messages.iter().filter(|m| m["role"] == "user").filter_map(|m| m["content"].as_str()).collect();
        assert!(users.first().is_some_and(|c| c.contains("Huge transcript title")), "{users:?}");
        assert!(users.last().is_some_and(|c| c.contains("last question, in full")), "{users:?}");
    }

    #[test]
    fn oversized_parent_transcript_still_recognizes_early_subagent_with_bounded_memory() {
        let dir = tempfile::tempdir().unwrap();
        let brain = dir.path().join("brain");
        let parent_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1";
        let child_early_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb2";
        let child_after_reversed_read_file = "cccccccc-cccc-4ccc-8ccc-ccccccccccc3";
        let child_oversized_result_start = "dddddddd-dddd-4ddd-8ddd-ddddddddddd4";
        let child_oversized_result_end = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeee5";
        let child_after_oversized_planner = "ffffffff-ffff-4fff-8fff-fffffffffff6";
        let decoy_bare_uuid = "12345678-1234-4123-8123-1234567890ab";
        let logs = brain.join(parent_id).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript.jsonl");

        let big_blob = "x".repeat(FAST_SUBAGENT_LINE_BYTES + 64 * 1024);
        let mut f = File::create(&path).unwrap();
        // 1. Early invoke_subagent in first KB of >50 MiB parent.
        writeln!(
            f,
            "{}",
            json!({"step_index":0,"type":"USER_INPUT","created_at":"2026-12-01T00:00:00.000Z","content":"Command Working Directory: /scratch/huge-proj\n<USER_REQUEST>\nOversized Parent\n</USER_REQUEST>"})
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"invoke_subagent"}]})
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({"step_index":2,"type":"GENERIC","source":"SYSTEM","content":format!("Subagent started with conversationId: {child_early_id}")})
        )
        .unwrap();

        // 2. Oversized read_file GENERIC with `content` BEFORE `type` (reversed property order),
        // followed by short invoke_subagent GENERIC result.
        writeln!(
            f,
            "{}",
            json!({"step_index":3,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"read_file"},{"name":"invoke_subagent"}]})
        )
        .unwrap();
        writeln!(
            f,
            "{{\"content\":\"{big_blob}\",\"step_index\":4,\"source\":\"SYSTEM\",\"type\":\"GENERIC\"}}"
        )
        .unwrap();
        // Intervening oversized USER GENERIC (content before type) must NOT consume the subagent slot.
        writeln!(
            f,
            "{{\"content\":\"{big_blob}\",\"step_index\":5,\"source\":\"USER\",\"type\":\"GENERIC\"}}"
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({"step_index":6,"type":"GENERIC","source":"SYSTEM","content":format!("Subagent started with conversationId: {child_after_reversed_read_file}")})
        )
        .unwrap();

        // 3. Oversized invoke_subagent GENERIC result itself with ID at start of `content`
        // AND `content` BEFORE `type`.
        writeln!(
            f,
            "{}",
            json!({"step_index":7,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"invoke_subagent"}]})
        )
        .unwrap();
        writeln!(
            f,
            "{{\"content\":\"Subagent started with conversationId: {child_oversized_result_start}\\n{big_blob}\",\"step_index\":8,\"source\":\"SYSTEM\",\"type\":\"GENERIC\"}}"
        )
        .unwrap();

        // 4. Oversized invoke_subagent GENERIC result with explicit ID at the END of `content`
        // (after a decoy bare UUID near the start -> explicit conversationId still wins).
        writeln!(
            f,
            "{}",
            json!({"step_index":9,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"invoke_subagent"}]})
        )
        .unwrap();
        writeln!(
            f,
            "{{\"type\":\"GENERIC\",\"source\":\"SYSTEM\",\"content\":\"decoy {decoy_bare_uuid} {big_blob} conversationId: {child_oversized_result_end}\"}}"
        )
        .unwrap();

        // 5. Oversized PLANNER_RESPONSE (`tool_calls` with giant arg BEFORE `type`).
        writeln!(
            f,
            "{{\"tool_calls\":[{{\"name\":\"write_file\",\"args\":{{\"data\":\"{big_blob}\"}}}},{{\"name\":\"invoke_subagent\"}}],\"step_index\":10,\"type\":\"PLANNER_RESPONSE\"}}"
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({"step_index":11,"type":"GENERIC","source":"SYSTEM","content":"wrote file"})
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({"step_index":12,"type":"GENERIC","source":"SYSTEM","content":format!("conversation_id={child_after_oversized_planner}")})
        )
        .unwrap();

        // Pad parent transcript past 50 MiB (55 MiB total).
        f.set_len(55 * 1024 * 1024).unwrap();
        drop(f);

        let found = extract_subagent_ids_from_transcript(&path, parent_id);
        assert_eq!(
            found,
            vec![
                child_early_id.to_string(),
                child_after_reversed_read_file.to_string(),
                child_oversized_result_start.to_string(),
                child_oversized_result_end.to_string(),
                child_after_oversized_planner.to_string(),
            ],
            "oversized >50 MiB parent must recognize early, reversed-key read_file, oversized result (start/end), and oversized PLANNER_RESPONSE subagents"
        );

        // Verify `read_line_prefix` enforces a strict per-line fast-buffer bound deterministically.
        let cap = 4096usize;
        let big_single_line = format!("{}\nafter\n", "z".repeat(cap * 16));
        let mut cursor = BufReader::with_capacity(1024, std::io::Cursor::new(big_single_line.as_bytes()));
        let mut buf = Vec::new();
        assert_eq!(read_line_prefix(&mut cursor, &mut buf, cap).unwrap(), LinePrefix::Oversized);
        assert_eq!(buf.len(), cap);
        assert!(buf.capacity() <= cap * 2, "bounded prefix buffer over-allocated: cap={}", buf.capacity());
        {
            let mut rest = LineRestReader::new(&mut cursor);
            rest.drain_to_newline();
        }
        assert_eq!(read_line_prefix(&mut cursor, &mut buf, cap).unwrap(), LinePrefix::Complete);
        assert_eq!(buf, b"after\n");

        // Create on-disk child transcripts WITHOUT conversation_summaries.db and verify
        // top-level listing hides EVERY child while keeping the oversized parent visible.
        for (cid, label) in [
            (child_early_id, "Early Child"),
            (child_after_reversed_read_file, "After Reversed ReadFile"),
            (child_oversized_result_start, "Oversized Result Start"),
            (child_oversized_result_end, "Oversized Result End"),
            (child_after_oversized_planner, "After Oversized Planner"),
        ] {
            let cdir = brain.join(cid).join(".system_generated").join("logs");
            std::fs::create_dir_all(&cdir).unwrap();
            std::fs::write(
                cdir.join("transcript.jsonl"),
                format!(
                    "{}\n",
                    json!({"step_index":0,"type":"USER_INPUT","created_at":"2026-12-01T00:01:00.000Z","content":format!("Command Working Directory: /scratch/huge-proj\n<USER_REQUEST>\n{label}\n</USER_REQUEST>")})
                ),
            )
            .unwrap();
        }
        let (listed, excluded) =
            list_disk_sessions_in_dirs(std::slice::from_ref(&brain), "/scratch/huge-proj");
        let listed_ids: Vec<&str> = listed.iter().map(|(id, _, _, _)| id.as_str()).collect();
        assert_eq!(listed_ids, vec![parent_id], "children must not leak into top-level list");
        for cid in [
            child_early_id,
            child_after_reversed_read_file,
            child_oversized_result_start,
            child_oversized_result_end,
            child_after_oversized_planner,
        ] {
            assert!(excluded.contains(cid), "missing {cid} from excluded_ids");
        }
    }

    #[test]
    fn tail_parser_holds_a_subagent_call_until_its_result_names_the_conversation() {
        let mut p = TailParser::new("a5500000-0000-4000-8000-000000000001");
        let plan = r#"{"step_index":1,"created_at":"2026-12-07T01:00:01.000Z","type":"PLANNER_RESPONSE","thinking":" t ","content":"go","tool_calls":[{"name":"run_command","id":"rc1","args":{"CommandLine":"ls"}},{"name":"invoke_subagent","id":"s1","args":{"Role":"w"}}]}"#;
        let step = p.feed(plan);
        let kinds: Vec<_> = step.events.iter().map(|(e, _)| e["type"].as_str().unwrap().to_owned()).collect();
        assert_eq!(kinds, ["thinking", "text", "tool_use"], "the subagent call is held");
        assert_eq!(step.events[0].0["content"], "t");
        assert_eq!(step.events[0].1, 1_796_605_201_000);
        let r1 = p.feed(r#"{"step_index":2,"created_at":"2026-12-07T01:00:02.000Z","type":"GENERIC","source":"MODEL","content":"a"}"#);
        assert_eq!(r1.events[0].0["toolUseId"], "rc1");
        let r2 = p.feed(r#"{"step_index":3,"created_at":"2026-12-07T01:00:03.000Z","type":"GENERIC","source":"MODEL","status":"ERROR","content":"Launched subagent conversationId: a5500000-0000-4000-8000-000000000002"}"#);
        assert_eq!(r2.links, ["a5500000-0000-4000-8000-000000000002"]);
        let id = "subagent-a5500000-0000-4000-8000-000000000002";
        assert_eq!(r2.events.len(), 2);
        assert_eq!(r2.events[0].0["type"], "tool_use");
        assert_eq!(r2.events[0].0["toolUseId"], id);
        assert_eq!(r2.events[0].0["transcriptAvailable"], true);
        assert_eq!(r2.events[1].0["toolUseId"], id);
        assert_eq!(r2.events[1].0["isError"], true);
        // With nothing pending, a result is keyed by its own step; a broken or a user line yields nothing.
        assert_eq!(p.feed(r#"{"step_index":4,"type":"GENERIC"}"#).events[0].0["toolUseId"], "agy-step-4-result");
        assert!(p.feed("{\"type\":\"GEN").events.is_empty());
        assert!(p.feed(r#"{"type":"GENERIC","source":"USER"}"#).events.is_empty());
    }
}
