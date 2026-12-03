use super::connection::resolve_paths;
use crate::api;
use axum::http::StatusCode;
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

/// Upper bound on total bytes read when loading an Antigravity transcript (including full-line
/// expansions and subagent children), matching Claude transcripts (`chat/history.rs`).
pub const MAX_TRANSCRIPT_BYTES: u64 = 50 * 1024 * 1024;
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

pub fn extract_subagent_id(output: &str, parent_session_id: Option<&str>) -> Option<String> {
    if output.is_empty() {
        return None;
    }
    static EXPLICIT_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:conversationId|conversation_id|conversation://)["'\s:=]*([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\b"#).unwrap()
    });
    static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\b")
            .unwrap()
    });
    let parent_lower = parent_session_id.map(str::to_ascii_lowercase);
    for re in [&*EXPLICIT_RE, &*UUID_RE] {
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
    let mut budget = MAX_TRANSCRIPT_BYTES;
    load_history_inner(session_id, &dirs, 0, &mut seen, &mut budget)
}

fn load_history_inner(
    session_id: &str,
    brain_dirs: &[PathBuf],
    depth: usize,
    seen: &mut HashSet<String>,
    budget: &mut u64,
) -> Result<Vec<Value>, api::Failure> {
    if depth > 2 || !seen.insert(session_id.to_owned()) {
        return Ok(vec![]);
    }
    let Some(loc) = find_transcript_path(session_id, brain_dirs) else {
        return Ok(vec![]);
    };
    let Ok((file, file_len)) = open_regular_nofollow(&loc.transcript_path) else {
        return Ok(vec![]);
    };
    if file_len > MAX_TRANSCRIPT_BYTES || file_len > *budget {
        if depth == 0 {
            return Err(api::Failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Transcript exceeds 50 MiB".into(),
            ));
        }
        return Ok(vec![]);
    }

    let mut steps: Vec<Value> = Vec::new();
    let mut wanted_full: HashSet<i64> = HashSet::new();
    let mut reader = BufReader::new(file.take(*budget));
    let mut line = String::new();
    loop {
        line.clear();
        let Ok(n) = reader.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        *budget = budget.saturating_sub(n as u64);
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
    if !wanted_full.is_empty() && *budget > 0 {
        if let Some(full_path) = loc.full_transcript_path.as_ref() {
            if let Ok((full_file, full_len)) = open_regular_nofollow(full_path) {
                if full_len <= MAX_TRANSCRIPT_BYTES && full_len <= *budget {
                    let mut full_reader = BufReader::new(full_file.take(*budget));
                    line.clear();
                    loop {
                        line.clear();
                        let Ok(n) = full_reader.read_line(&mut line) else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        *budget = budget.saturating_sub(n as u64);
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
                } else if depth == 0 && full_len > MAX_TRANSCRIPT_BYTES {
                    return Err(api::Failure(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "Transcript exceeds 50 MiB".into(),
                    ));
                }
            }
        }
    }

    let mut messages = parse_transcript_steps(steps, full_by_index, Some(session_id));

    if depth < 2 && *budget > 0 {
        for msg in &mut messages {
            if let Some(events) = msg.get_mut("events").and_then(Value::as_array_mut) {
                for ev in events {
                    if *budget == 0 {
                        break;
                    }
                    if ev["type"] == "tool_use" && ev["tool"] == "Agent" {
                        if let Some(sub_id) = ev["toolUseId"]
                            .as_str()
                            .and_then(|s| s.strip_prefix("subagent-"))
                            .map(str::to_owned)
                        {
                            if let Ok(sub_msgs) =
                                load_history_inner(&sub_id, brain_dirs, depth + 1, seen, budget)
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

/// Maximum bytes buffered for a single JSONL line during subagent scanning.
/// Lines larger than this are streamed past without allocating, keeping RSS strictly bounded
/// even for >50 MiB / 200 MiB parent transcripts while still scanning the whole file.
const MAX_SUBAGENT_SCAN_LINE_BYTES: usize = 2 * 1024 * 1024;

#[inline]
fn bytes_contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Reads one `\n`-terminated line from `reader` into `buf` with a hard `max_bytes` cap.
/// Returns `Ok(None)` at EOF, `Ok(Some(true))` for a complete line `<= max_bytes`, or
/// `Ok(Some(false))` if the line exceeded `max_bytes` (in which case the remainder up to
/// `\n`/EOF has been drained with zero extra allocation and `buf` retains the first `<= max_bytes`
/// bytes read before overflow).
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<Option<bool>> {
    buf.clear();
    let mut read_any = false;
    let mut oversized = false;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(read_any.then_some(!oversized));
        }
        read_any = true;
        let nl = chunk.iter().position(|&b| b == b'\n');
        let take = nl.map_or(chunk.len(), |i| i + 1);
        if !oversized {
            if buf.len() + take <= max_bytes {
                buf.extend_from_slice(&chunk[..take]);
            } else {
                let keep = max_bytes.saturating_sub(buf.len()).min(take);
                buf.extend_from_slice(&chunk[..keep]);
                oversized = true;
            }
        }
        reader.consume(take);
        if nl.is_some() {
            return Ok(Some(!oversized));
        }
    }
}

/// Extracts subagent conversation IDs spawned via `invoke_subagent` from an Antigravity
/// transcript by streaming line-by-line with a per-line memory cap (`MAX_SUBAGENT_SCAN_LINE_BYTES`),
/// mirroring TS `antigravity-history.ts:extractSubagentIdsFromTranscript` even when the parent
/// transcript exceeds `MAX_TRANSCRIPT_BYTES`. Results are cached by `(path, size, mtime)`.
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
        let Ok(Some(complete)) =
            read_bounded_line(&mut reader, &mut line_buf, MAX_SUBAGENT_SCAN_LINE_BYTES)
        else {
            break;
        };
        if !complete {
            // Line exceeded per-line cap: if a preceding non-subagent tool call returned a huge
            // GENERIC payload, keep the pending queue aligned without parsing the full line.
            if !pending_is_subagent.is_empty() {
                let prefix = &line_buf[..line_buf.len().min(4096)];
                let is_generic = bytes_contains(prefix, b"\"type\":\"GENERIC\"")
                    || bytes_contains(prefix, b"\"type\": \"GENERIC\"");
                let is_user_src = bytes_contains(prefix, b"\"source\":\"USER\"")
                    || bytes_contains(prefix, b"\"source\": \"USER\"");
                if is_generic && !is_user_src {
                    pending_is_subagent.pop_front();
                }
            }
            if line_buf.capacity() > 64 * 1024 {
                line_buf = Vec::new();
            }
            continue;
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
                    } else if line.contains(&norm_project) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn rss_kib() -> Option<u64> {
        let s = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in s.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                return rest.split_whitespace().next()?.parse().ok();
            }
        }
        None
    }

    #[test]
    fn large_transcript_listing_is_bounded_and_history_returns_413() {
        let dir = tempfile::tempdir().unwrap();
        let brain = dir.path().join("brain");
        let sid = "aaaaaaaa-1111-2222-3333-444444444444";
        let logs = brain.join(sid).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript.jsonl");

        // Write valid header lines followed by 200 MiB sparse tail.
        let mut f = File::create(&path).unwrap();
        writeln!(
            f,
            "{}",
            json!({"step_index":0,"type":"USER_INPUT","created_at":"2026-12-01T00:00:00.000Z","content":"Command Working Directory: /scratch/huge-proj\n<USER_REQUEST>\nHuge transcript title\n</USER_REQUEST>"})
        )
        .unwrap();
        f.set_len(200 * 1024 * 1024).unwrap();
        drop(f);

        let before = rss_kib().unwrap_or(0);
        let mut seen = HashSet::new();
        let mut budget = MAX_TRANSCRIPT_BYTES;
        let err = load_history_inner(sid, std::slice::from_ref(&brain), 0, &mut seen, &mut budget)
            .expect_err("200 MiB transcript must be rejected with 413");
        assert_eq!(err.0, StatusCode::PAYLOAD_TOO_LARGE);
        let after = rss_kib().unwrap_or(0);
        assert!(
            after.saturating_sub(before) < 32 * 1024,
            "RSS grew too much on 200 MiB transcript: before={before}KiB after={after}KiB"
        );
    }

    #[test]
    fn oversized_parent_transcript_still_recognizes_early_subagent_with_bounded_memory() {
        let dir = tempfile::tempdir().unwrap();
        let brain = dir.path().join("brain");
        let parent_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1";
        let child_early_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb2";
        let child_after_big_line_id = "cccccccc-cccc-4ccc-8ccc-ccccccccccc3";
        let logs = brain.join(parent_id).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript.jsonl");

        // Early invoke_subagent in first KB, then a >2 MiB GENERIC line for a preceding tool call
        // followed by a second invoke_subagent result, then padded past 50 MiB (55 MiB total).
        let mut f = File::create(&path).unwrap();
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
        writeln!(
            f,
            "{}",
            json!({"step_index":3,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"read_file"},{"name":"invoke_subagent"}]})
        )
        .unwrap();
        // Oversized (>2 MiB) GENERIC tool output for `read_file`
        let big_blob = "x".repeat(MAX_SUBAGENT_SCAN_LINE_BYTES + 4096);
        writeln!(
            f,
            "{{\"step_index\":4,\"type\":\"GENERIC\",\"source\":\"SYSTEM\",\"content\":\"{big_blob}\"}}"
        )
        .unwrap();
        writeln!(
            f,
            "{}",
            json!({"step_index":5,"type":"GENERIC","source":"SYSTEM","content":format!("Subagent started with conversationId: {child_after_big_line_id}")})
        )
        .unwrap();
        f.set_len(MAX_TRANSCRIPT_BYTES + 5 * 1024 * 1024).unwrap();
        drop(f);

        let found = extract_subagent_ids_from_transcript(&path, parent_id);
        assert_eq!(
            found,
            vec![child_early_id.to_string(), child_after_big_line_id.to_string()],
            "oversized >50 MiB parent transcript must still recognize early and post-oversized-line subagents"
        );

        // Verify `read_bounded_line` enforces a strict per-line allocation bound deterministically
        // (independent of concurrent test threads' process-wide VmRSS).
        let cap = 4096usize;
        let big_single_line = format!("{}\nafter\n", "z".repeat(cap * 16));
        let mut cursor = BufReader::with_capacity(1024, std::io::Cursor::new(big_single_line.as_bytes()));
        let mut buf = Vec::new();
        assert_eq!(read_bounded_line(&mut cursor, &mut buf, cap).unwrap(), Some(false));
        assert_eq!(buf.len(), cap);
        assert!(buf.capacity() <= cap * 2, "bounded line buffer over-allocated: cap={}", buf.capacity());
        assert_eq!(read_bounded_line(&mut cursor, &mut buf, cap).unwrap(), Some(true));
        assert_eq!(buf, b"after\n");

        // Also create on-disk child transcripts WITHOUT conversation_summaries.db and verify
        // top-level listing hides both children while keeping the oversized parent visible.
        for (cid, label) in [
            (child_early_id, "Early Child"),
            (child_after_big_line_id, "Late Child"),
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
        assert!(excluded.contains(child_early_id));
        assert!(excluded.contains(child_after_big_line_id));
    }
}
