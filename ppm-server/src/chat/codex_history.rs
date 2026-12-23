//! A Codex rollout read back as chat history, as the reference reads it (`codex-history.ts`, `codex-history-async.ts`,
//! `codex-rollout-items.ts`, `codex-patch.ts`, `codex-subagent-thread.ts`, `codex-user-input.ts` of 76b70b9d1, unchanged at
//! local/test d9655127): user and assistant turns from the clean `event_msg` records or the newer `item_completed` items, every
//! tool call and its result nested into the assistant turn that follows them, a compaction's `replacement_history` as the base of
//! the view after it, the compact card that leads back to what came before, the spawned agents' transcripts under their cards, and
//! one pre-compact segment per "load more".
//!
//! Read a line at a time: the reference reads the whole file, this keeps only the lines it is parsing, and the messages restart at
//! every compaction, so memory follows the newest segment rather than the file.

use crate::basic::appearance::js_trim;
use crate::basic::turns::strip_shared_context;
use crate::tab_tools::codex_turns::{plain_codex_path, same_dir, Tracker};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    hash::{DefaultHasher, Hasher},
    io::{self, BufRead, BufReader, Read, Seek},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

/// `"(context compacted here)"`: where a compaction happened, in the whole-thread view.
pub(crate) const COMPACTED_MARKER: &str = "(context compacted here)";
const DECLINED_COMMAND_OUTPUT: &str = "Declined by the user. The command did not run.";
const ASYNC_QUESTION_TOOL: &str = "RequestUserInput";
const REDACT_MAX: usize = 8 * 1024;
/// How deep a chain of spawned agents is followed into the parent's transcript.
const SUBAGENT_DEPTH: usize = 2;
/// The pre-compact read refuses a file past this (`getCodexPreCompactMessages`).
pub(crate) const PRE_COMPACT_MAX_BYTES: u64 = 256 * 1024 * 1024;

fn redact(v: &Value) -> String {
    super::codex_redact::redact_truncate(v, REDACT_MAX)
}

fn redact_str(s: &str) -> String {
    super::codex_redact::redact_truncate(&Value::String(s.to_owned()), REDACT_MAX)
}

fn now_iso() -> Value {
    json!(jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

/// JavaScript's `String(v)` of a value parsed from JSON.
fn js_str(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) if n.is_f64() => crate::assistant::family::js_number(n.as_f64().unwrap_or(0.0)).to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(|i| if i.is_null() { String::new() } else { js_str(i) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `String(v ?? fallback)`.
fn js_str_or(v: &Value, fallback: &str) -> String {
    if v.is_null() { fallback.to_owned() } else { js_str(v) }
}

/// JavaScript truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `typeof v === "object" && v` for a value parsed from JSON: objects and arrays.
fn is_js_object(v: &Value) -> bool {
    v.is_object() || v.is_array()
}

/// A field of a JavaScript object, `undefined` (`None`) where it has none; arrays answer their index keys.
fn field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key),
        Value::Array(items) => key.parse::<usize>().ok().filter(|_| !key.starts_with('+') && (key == "0" || !key.starts_with('0'))).and_then(|i| items.get(i)),
        _ => None,
    }
}

/// The text of a message's content: a string as is, else every part's `text` joined.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter(|c| is_js_object(c)).filter_map(|c| field(c, "text").and_then(Value::as_str)).collect(),
        _ => String::new(),
    }
}

fn with_tool_use_id(mut event: Map<String, Value>, id: Option<&str>) -> Value {
    if let Some(id) = id {
        event.insert("toolUseId".into(), json!(id));
    }
    Value::Object(event)
}

fn obj(pairs: Vec<(&str, Value)>) -> Map<String, Value> {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

// ---- patches (`codex-patch.ts`)

struct PatchChange {
    path: String,
    op: &'static str,
    old_string: String,
    new_string: String,
}

fn split_plus_minus<'a>(lines: impl Iterator<Item = &'a str>) -> (String, String) {
    let (mut old, mut new) = (Vec::new(), Vec::new());
    for line in lines {
        if line.starts_with("@@") || line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if let Some(rest) = line.strip_prefix('+') {
            new.push(rest);
        } else if let Some(rest) = line.strip_prefix('-') {
            old.push(rest);
        } else if let Some(rest) = line.strip_prefix(' ') {
            old.push(rest);
            new.push(rest);
        }
    }
    (old.join("\n"), new.join("\n"))
}

/// `parseApplyPatch`: codex `apply_patch` input → its changes.
fn parse_apply_patch(input: &str) -> Vec<PatchChange> {
    let mut out = vec![];
    let (mut path, mut op, mut body): (String, Option<&'static str>, Vec<&str>) = (String::new(), None, vec![]);
    let flush = |out: &mut Vec<PatchChange>, path: &mut String, op: &mut Option<&'static str>, body: &mut Vec<&str>| {
        if let Some(o) = *op {
            if !path.is_empty() {
                let (old_string, new_string) = split_plus_minus(body.iter().copied());
                out.push(PatchChange { path: std::mem::take(path), op: o, old_string, new_string });
            }
        }
        *op = None;
        path.clear();
        body.clear();
    };
    for line in input.split('\n') {
        let header = [("*** Add File: ", "add"), ("*** Update File: ", "update"), ("*** Delete File: ", "delete")]
            .iter()
            .find_map(|(prefix, kind)| line.strip_prefix(prefix).map(|rest| (rest, *kind)));
        if let Some((rest, kind)) = header {
            flush(&mut out, &mut path, &mut op, &mut body);
            op = Some(kind);
            path = js_trim(rest).to_owned();
        } else if line.starts_with("*** Begin Patch") || line.starts_with("*** End Patch") {
            continue;
        } else if op.is_some() {
            body.push(line);
        }
    }
    flush(&mut out, &mut path, &mut op, &mut body);
    out
}

pub(crate) fn diff_to_old_new(diff: &str) -> (String, String) {
    split_plus_minus(diff.split('\n'))
}

/// One change of a rollout's `FileChange.changes`: `{ [path]: { type, content | unified_diff, move_path } }` (`toPatchChange`).
fn rollout_file_changes(raw: &Value) -> Vec<PatchChange> {
    let Some(map) = raw.as_object() else { return vec![] };
    map.iter()
        .filter(|(path, _)| !path.is_empty())
        .map(|(path, v)| {
            let kind = field(v, "type").filter(|t| !t.is_null());
            let text_value = if kind.and_then(Value::as_str) == Some("update") { field(v, "unified_diff") } else { field(v, "content") };
            let text = text_value.map(|t| js_str_or(t, "")).unwrap_or_default();
            match kind.and_then(Value::as_str) {
                Some("add") => {
                    let new_string = if text.starts_with("@@") { diff_to_old_new(&text).1 } else { text };
                    PatchChange { path: path.clone(), op: "add", old_string: String::new(), new_string }
                }
                Some("delete") => {
                    let old_string = if text.starts_with("@@") { diff_to_old_new(&text).0 } else { text };
                    PatchChange { path: path.clone(), op: "delete", old_string, new_string: String::new() }
                }
                _ => {
                    let unified = text.find("\n\nMoved to: ").map(|at| &text[..at]).unwrap_or(&text);
                    let (old_string, new_string) = diff_to_old_new(unified);
                    PatchChange { path: path.clone(), op: "update", old_string, new_string }
                }
            }
        })
        .collect()
}

/// `changeToToolUse`: a patch → the Write/Edit card, every file listed under `files` when there are several.
fn change_to_tool_use(changes: &[PatchChange], id: Option<&str>) -> Value {
    let first = &changes[0];
    let mut input = Map::new();
    input.insert("file_path".into(), json!(first.path));
    if first.op == "add" {
        input.insert("content".into(), json!(first.new_string));
    } else {
        input.insert("old_string".into(), json!(first.old_string));
        input.insert("new_string".into(), json!(if first.op == "delete" { "" } else { first.new_string.as_str() }));
    }
    if changes.len() > 1 {
        let files: Vec<Value> = changes
            .iter()
            .map(|c| json!({"file_path": c.path, "op": c.op, "old_string": c.old_string, "new_string": if c.op == "delete" { "" } else { c.new_string.as_str() }}))
            .collect();
        input.insert("files".into(), Value::Array(files));
    }
    let tool = if first.op == "add" { "Write" } else { "Edit" };
    with_tool_use_id(obj(vec![("type", json!("tool_use")), ("tool", json!(tool)), ("input", Value::Object(input))]), id)
}

// ---- `response_item` records (`codex-history.ts`)

/// `safeParseArgs`; `None` where the reference would go on to read a property of `null` and throw.
fn safe_parse_args(raw: &Value) -> Option<Value> {
    match raw {
        Value::Object(_) | Value::Array(_) => Some(raw.clone()),
        Value::String(s) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Null) => None,
            Ok(v) => Some(v),
            Err(_) => Some(json!({})),
        },
        _ => Some(json!({})),
    }
}

fn call_id(p: &Value) -> Option<&str> {
    p["call_id"].as_str()
}

static SHELL: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?i)powershell|pwsh").unwrap());

fn fn_call_to_tool_use(p: &Value) -> Option<Value> {
    let args = safe_parse_args(&p["arguments"])?;
    let command = field(&args, "command").and_then(Value::as_str).unwrap_or("");
    if p["name"] == "shell_command" || !command.is_empty() {
        let tool = if SHELL.is_match(command) { "PowerShell" } else { "Bash" };
        let mut input = obj(vec![("command", json!(command))]);
        if let Some(cwd) = field(&args, "workdir") {
            input.insert("cwd".into(), cwd.clone());
        }
        return Some(with_tool_use_id(obj(vec![("type", json!("tool_use")), ("tool", json!(tool)), ("input", Value::Object(input))]), call_id(p)));
    }
    Some(with_tool_use_id(obj(vec![("type", json!("tool_use")), ("tool", json!(js_str_or(&p["name"], "tool"))), ("input", args)]), call_id(p)))
}

fn custom_tool_call_to_tool_use(p: &Value) -> Value {
    if p["name"] == "apply_patch" {
        if let Some(input) = p["input"].as_str() {
            let changes = parse_apply_patch(input);
            if !changes.is_empty() {
                return change_to_tool_use(&changes, call_id(p));
            }
        }
    }
    let input = if p["input"].is_null() { json!({}) } else { p["input"].clone() };
    with_tool_use_id(obj(vec![("type", json!("tool_use")), ("tool", json!(js_str_or(&p["name"], "tool"))), ("input", input)]), call_id(p))
}

fn generic_call_to_tool_use(p: &Value) -> Option<Value> {
    let tool = if !p["name"].is_null() { js_str(&p["name"]) } else { js_str_or(&p["type"], "tool") };
    let input = if p["input"].is_null() { safe_parse_args(&p["arguments"])? } else { p["input"].clone() };
    Some(with_tool_use_id(obj(vec![("type", json!("tool_use")), ("tool", json!(tool)), ("input", input)]), call_id(p)))
}

static EXIT_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)exit code:[\s\x{FEFF}]*([0-9]+)").unwrap());

fn fn_output_to_tool_result(p: &Value) -> Value {
    let output = match &p["output"] {
        Value::String(s) => s.clone(),
        Value::Null => "\"\"".into(),
        other => other.to_string(),
    };
    let is_error = EXIT_CODE.captures(&output).is_some_and(|m| &m[1] != "0");
    with_tool_use_id(obj(vec![("type", json!("tool_result")), ("output", json!(redact_str(&output))), ("isError", json!(is_error))]), call_id(p))
}

// ---- `item_completed` items (`codex-rollout-items.ts`)

enum Mapped {
    User(String),
    Assistant(String),
    Events(Vec<Value>),
    Subagent { thread_id: String, path: String, done: bool, interrupted: bool },
    Ignore,
}

fn status_type(status: &Value) -> Option<String> {
    let s = if is_js_object(status) { field(status, "type").unwrap_or(&Value::Null) } else { status };
    s.as_str().map(|s| s.to_lowercase())
}

fn status_is_error(status: &Value) -> bool {
    status_type(status).is_some_and(|s| s == "failed" || s == "declined")
}

fn status_is_declined(status: &Value) -> bool {
    status_type(status).is_some_and(|s| s == "declined")
}

/// `shellToolName`: PowerShell when the raw command names it.
fn shell_tool_name(command: &Value) -> &'static str {
    let raw = match command {
        Value::Array(parts) => parts.iter().map(|p| if p.is_null() { String::new() } else { js_str(p) }).collect::<Vec<_>>().join(" "),
        other => js_str_or(other, ""),
    };
    if SHELL.is_match(&raw) { "PowerShell" } else { "Bash" }
}

fn command_text(item: &Value) -> String {
    let parts: Vec<&str> = item["parsed_cmd"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| if is_js_object(e) { field(e, "cmd").and_then(Value::as_str) } else { None })
        .filter(|c| !js_trim(c).is_empty())
        .collect();
    if !parts.is_empty() {
        return parts.join("\n");
    }
    match &item["command"] {
        Value::Array(parts) => parts.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

fn item_id(item: &Value) -> Option<&str> {
    field(item, "id").and_then(Value::as_str)
}

fn command_events(item: &Value) -> Vec<Value> {
    let id = item_id(item);
    let raw_output = [&item["aggregated_output"], &item["stdout"]].into_iter().find(|v| !v.is_null()).cloned().unwrap_or(json!(""));
    let output = redact(&raw_output);
    let mut input = obj(vec![("command", json!(command_text(item)))]);
    if let Some(cwd) = plain_codex_path(&item["cwd"]) {
        input.insert("cwd".into(), json!(cwd));
    }
    let exit_failed = item["exit_code"].as_f64().is_some_and(|c| c != 0.0);
    let shown = if output.is_empty() && status_is_declined(&item["status"]) { DECLINED_COMMAND_OUTPUT.to_owned() } else { output };
    vec![
        with_tool_use_id(obj(vec![("type", json!("tool_use")), ("tool", json!(shell_tool_name(&item["command"]))), ("input", Value::Object(input))]), id),
        with_tool_use_id(obj(vec![("type", json!("tool_result")), ("output", json!(shown)), ("isError", json!(exit_failed || status_is_error(&item["status"])))]), id),
    ]
}

/// The card a live turn showed for an MCP call (`codex_events::item_event`): the same name, input and output.
fn mcp_events(item: &Value) -> Vec<Value> {
    let id = item_id(item);
    let input = super::codex_redact::redact_fields(&json!({"server": item["server"], "tool": item["tool"], "arguments": item["arguments"]}));
    let (answer, failed) = super::codex_events::mcp_outcome(item);
    vec![
        with_tool_use_id(obj(vec![("type", json!("tool_use")), ("tool", json!(super::codex_events::mcp_tool_name(item))), ("input", input)]), id),
        with_tool_use_id(obj(vec![("type", json!("tool_result")), ("output", json!(redact(&answer))), ("isError", json!(failed || status_is_error(&item["status"])))]), id),
    ]
}

fn image_generation_events(item: &Value) -> Vec<Value> {
    let id = item_id(item);
    let or_null = |v: &Value| if v.is_null() { Value::Null } else { v.clone() };
    let transparent = if item["transparentBackground"].is_null() { json!(false) } else { item["transparentBackground"].clone() };
    let failure = &item["failure"];
    let output = if !failure.is_null() { redact(failure) } else { js_str_or(&item["savedPath"], "generated") };
    vec![
        with_tool_use_id(
            obj(vec![("type", json!("tool_use")), ("tool", json!("ImageGen")), ("input", json!({"file_path": or_null(&item["savedPath"]), "prompt": or_null(&item["revisedPrompt"]), "transparentBackground": transparent}))]),
            id,
        ),
        with_tool_use_id(obj(vec![("type", json!("tool_result")), ("output", json!(output)), ("isError", json!(!failure.is_null()))]), id),
    ]
}

fn file_change_events(item: &Value) -> Vec<Value> {
    let changes = rollout_file_changes(&item["changes"]);
    if changes.is_empty() {
        return generic_events(item);
    }
    let id = item_id(item);
    let output = if truthy(&item["stdout"]) {
        redact(&item["stdout"])
    } else {
        redact_str(&changes.iter().map(|c| format!("{} {}", c.op, c.path)).collect::<Vec<_>>().join("\n"))
    };
    vec![
        change_to_tool_use(&changes, id),
        with_tool_use_id(obj(vec![("type", json!("tool_result")), ("output", json!(output)), ("isError", json!(status_is_error(&item["status"])))]), id),
    ]
}

/// Everything the mapping does not know, shown rather than dropped, without a `result` (a whole base64 payload).
fn generic_events(item: &Value) -> Vec<Value> {
    let mut rest = match item {
        Value::Object(m) => m.clone(),
        Value::Array(items) => items.iter().enumerate().map(|(i, v)| (i.to_string(), v.clone())).collect(),
        _ => Map::new(),
    };
    rest.shift_remove("result");
    vec![with_tool_use_id(obj(vec![("type", json!("tool_use")), ("tool", json!(js_str_or(field(item, "type").unwrap_or(&Value::Null), "tool"))), ("input", Value::Object(rest))]), item_id(item))]
}

/// `normalizeCodexQuestions`.
fn normalize_questions(value: &Value) -> Vec<Value> {
    let Some(list) = value.as_array() else { return vec![] };
    list.iter()
        .enumerate()
        .filter_map(|(index, q)| {
            if !is_js_object(q) {
                return None;
            }
            let question = match field(q, "question") {
                Some(Value::String(s)) => Some(s.as_str()),
                _ => field(q, "title").and_then(Value::as_str),
            }?;
            if js_trim(question).is_empty() {
                return None;
            }
            let options: Vec<Value> = field(q, "options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|o| match o {
                    Value::String(s) => Some(json!({"label": s})),
                    Value::Object(m) => {
                        let label = m.get("label")?.as_str()?;
                        let mut out = obj(vec![("label", json!(label))]);
                        if let Some(Value::String(d)) = m.get("description") {
                            out.insert("description".into(), json!(d));
                        }
                        Some(Value::Object(out))
                    }
                    _ => None,
                })
                .collect();
            let id = field(q, "id").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| index.to_string());
            let mut out = obj(vec![("id", json!(id)), ("question", json!(question))]);
            if let Some(Value::String(h)) = field(q, "header") {
                out.insert("header".into(), json!(h));
            }
            out.insert("options".into(), Value::Array(options));
            Some(Value::Object(out))
        })
        .collect()
}

/// `codexAsyncQuestionEvent`: an agent message carrying `questions` (`request_user_input_async`) as an inline card. Read
/// from the rollout here and from the live `item/completed` in `codex_events::item_event`.
pub(crate) fn async_question(item: &Value) -> Option<Value> {
    let questions = normalize_questions(field(item, "questions").unwrap_or(&Value::Null));
    let id = item_id(item)?;
    (!questions.is_empty()).then(|| json!({"type": "tool_use", "tool": ASYNC_QUESTION_TOOL, "toolUseId": id, "input": {"questions": questions}}))
}

fn map_item(item: &Value) -> Mapped {
    if !is_js_object(item) {
        return Mapped::Ignore;
    }
    let kind = field(item, "type").and_then(Value::as_str).unwrap_or("");
    if matches!(kind, "Reasoning" | "DeveloperMessage") {
        return Mapped::Ignore;
    }
    let type_string = js_str_or(field(item, "type").unwrap_or(&Value::Null), "");
    if type_string == "SubAgentActivity" || type_string == "subAgentActivity" {
        let named = |a: &str, b: &str| {
            field(item, a).and_then(Value::as_str).filter(|s| !s.is_empty()).or_else(|| field(item, b).and_then(Value::as_str).filter(|s| !s.is_empty())).map(str::to_owned)
        };
        if let Some(thread_id) = named("agent_thread_id", "agentThreadId") {
            let path = named("agent_path", "agentPath").unwrap_or_else(|| "subagent".into());
            let k = js_str_or(field(item, "kind").unwrap_or(&Value::Null), "");
            return Mapped::Subagent { thread_id, path, done: k == "completed" || k == "failed", interrupted: k == "interrupted" };
        }
    }
    match kind {
        "UserMessage" => {
            let content = field(item, "content").unwrap_or(&Value::Null);
            let mut text = strip_shared_context(&content_text(content));
            let mut paths: Vec<String> = vec![];
            for part in content.as_array().into_iter().flatten() {
                if !matches!(field(part, "type").and_then(Value::as_str), Some("local_image" | "localImage")) {
                    continue;
                }
                let Some(path) = plain_codex_path(field(part, "path").unwrap_or(&Value::Null)) else { continue };
                if !text.contains(&format!(": {path}]")) && !text.contains(&format!("\n{path}\n")) && !paths.contains(&path) {
                    paths.push(path);
                }
            }
            if !paths.is_empty() {
                let marks = paths.iter().map(|p| format!("[Attached image (contents included in this message): {p}]")).collect::<Vec<_>>().join("\n\n");
                text = if text.is_empty() { marks } else { format!("{marks}\n\n{text}") };
            }
            if text.is_empty() { Mapped::Ignore } else { Mapped::User(text) }
        }
        "AgentMessage" => {
            if let Some(question) = async_question(item) {
                return Mapped::Events(vec![question]);
            }
            let text = content_text(field(item, "content").unwrap_or(&Value::Null));
            if text.is_empty() { Mapped::Ignore } else { Mapped::Assistant(text) }
        }
        "CommandExecution" => Mapped::Events(command_events(item)),
        "McpToolCall" => Mapped::Events(mcp_events(item)),
        "ImageView" => {
            let path = plain_codex_path(field(item, "path").unwrap_or(&Value::Null));
            let id = item_id(item);
            let mut input = Map::new();
            if let Some(p) = &path {
                input.insert("file_path".into(), json!(p));
            }
            Mapped::Events(vec![
                with_tool_use_id(obj(vec![("type", json!("tool_use")), ("tool", json!("Read")), ("input", Value::Object(input))]), id),
                with_tool_use_id(obj(vec![("type", json!("tool_result")), ("output", json!(path.unwrap_or_default())), ("isError", json!(false))]), id),
            ])
        }
        "FileChange" => Mapped::Events(file_change_events(item)),
        "Extension" if js_str_or(field(item, "kind").unwrap_or(&Value::Null), "").starts_with("image_gen") => Mapped::Events(image_generation_events(item)),
        _ => Mapped::Events(generic_events(item)),
    }
}

// ---- spawned agents (`codex-subagent-thread.ts`)

/// The transcript of a spawned thread, ready to hang under its card.
#[derive(Clone)]
pub(crate) struct SubagentTranscript {
    events: Vec<Value>,
    final_text: String,
}

fn subagent_tool_use(thread_id: &str, path: &str, transcript: Option<&SubagentTranscript>, interrupted: bool) -> Value {
    let mut event = obj(vec![("type", json!("tool_use")), ("tool", json!("Agent")), ("input", json!({"description": path})), ("toolUseId", json!(format!("subagent-{thread_id}")))]);
    // Without it the card cannot tell an agent that was stopped from one that has not reported.
    if interrupted {
        event.insert("interrupted".into(), json!(true));
    }
    if let Some(t) = transcript {
        if !t.events.is_empty() {
            event.insert("children".into(), Value::Array(t.events.clone()));
        }
        event.insert("transcriptAvailable".into(), json!(true));
    }
    Value::Object(event)
}

fn subagent_tool_result(thread_id: &str, path: &str, transcript: Option<&SubagentTranscript>) -> Value {
    let report = transcript.map(|t| t.final_text.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| format!("{path} finished"));
    json!({"type": "tool_result", "output": redact_str(&report), "toolUseId": format!("subagent-{thread_id}")})
}

/// `transcriptToEvents`: a parsed child transcript → the flat events a card nests.
fn transcript_to_events(messages: &[Value]) -> Vec<Value> {
    let mut events = vec![];
    for m in messages {
        match m["events"].as_array() {
            Some(e) if !e.is_empty() => events.extend(e.iter().cloned()),
            _ => {
                if truthy(&m["content"]) {
                    events.push(json!({"type": "text", "content": m["content"]}));
                }
            }
        }
    }
    events
}

/// `finalAssistantText`: the agent's closing message, its report back.
fn final_assistant_text(messages: &[Value]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant" && truthy(&m["content"]))
        .map(|m| js_str(&m["content"]))
        .unwrap_or_default()
}

// ---- the parser (`rolloutMessageSteps`)

/// What the walk is for (`RolloutParseOptions`).
#[derive(Clone, Copy, Default)]
pub(crate) struct Mode {
    /// The whole thread: a compaction leaves one marker where it happened instead of starting the view over.
    pub full: bool,
    /// Which compaction boundary to stop at, counting from 1 at the start of the file: one pre-compact segment.
    pub pre_compact_index: Option<usize>,
}

/// The rollout's lines a walk reads, as the reference's `completeLines` leaves them.
pub(crate) trait Lines {
    /// Each non-blank, newline-terminated line in order; `false` from `f` stops the walk.
    fn each(&mut self, f: &mut dyn FnMut(&str) -> bool) -> std::io::Result<()>;
}

/// A rollout's bytes, read a line at a time; a last line with no newline is not a record yet. Bytes are decoded as UTF-8 with
/// replacement, like the reference's `readFile(…, "utf8")`.
pub(crate) struct FileLines<R: BufRead>(pub R);

impl<R: BufRead> Lines for FileLines<R> {
    fn each(&mut self, f: &mut dyn FnMut(&str) -> bool) -> std::io::Result<()> {
        let reader = &mut self.0;
        let mut raw = Vec::new();
        loop {
            raw.clear();
            if reader.read_until(b'\n', &mut raw)? == 0 || raw.last() != Some(&b'\n') {
                return Ok(());
            }
            raw.pop();
            let line = String::from_utf8_lossy(&raw);
            if js_trim(&line).is_empty() {
                continue;
            }
            if !f(&line) {
                return Ok(());
            }
        }
    }
}

/// Lines already split (a turn read of a byte range): every non-blank one.
pub(crate) struct SliceLines<'a>(pub &'a [String]);

impl Lines for SliceLines<'_> {
    fn each(&mut self, f: &mut dyn FnMut(&str) -> bool) -> std::io::Result<()> {
        for line in self.0.iter().filter(|l| !js_trim(l).is_empty()) {
            if !f(line) {
                break;
            }
        }
        Ok(())
    }
}

type Loader<'a> = dyn FnMut(&str) -> Option<SubagentTranscript> + 'a;

struct Steps<'a> {
    mode: Mode,
    has_item_events: bool,
    messages: Vec<Value>,
    tracker: Tracker,
    pending: Vec<Value>,
    next_id: usize,
    compactions_seen: usize,
    subagents: HashMap<String, Option<SubagentTranscript>>,
    load: &'a mut Loader<'a>,
    /// Where the reference would have thrown (and its caller answered nothing).
    threw: bool,
}

impl Steps<'_> {
    fn take_id(&mut self) -> String {
        self.next_id += 1;
        format!("rollout-{}", self.next_id - 1)
    }

    fn flush_assistant(&mut self, content: &str, ts: &Value) {
        if content.is_empty() && self.pending.is_empty() {
            return;
        }
        let events = (!self.pending.is_empty()).then(|| {
            let mut events = std::mem::take(&mut self.pending);
            if !content.is_empty() {
                events.push(json!({"type": "text", "content": content}));
            }
            events
        });
        let turn = self.tracker.latest_id().filter(|t| !t.is_empty()).map(str::to_owned);
        let mut msg = obj(vec![("id", json!(self.take_id())), ("role", json!("assistant")), ("content", json!(content))]);
        if let Some(events) = events {
            msg.insert("events".into(), Value::Array(events));
        }
        msg.insert("timestamp".into(), ts.clone());
        if let Some(turn) = turn {
            msg.insert("turnId".into(), json!(turn));
        }
        self.messages.push(Value::Object(msg));
        self.pending.clear();
    }

    fn push_user(&mut self, text: &str, ts: &Value, line_no: usize) {
        if !self.pending.is_empty() {
            self.flush_assistant("", ts);
        }
        let id = self.take_id();
        let turn = self.tracker.user_message(line_no);
        self.messages.push(json!({"id": id, "role": "user", "content": strip_shared_context(text), "timestamp": ts, "turnId": turn}));
    }

    /// One record; `false` ends the walk.
    fn record(&mut self, line_no: usize, line: &str) -> bool {
        let Ok(rec) = serde_json::from_str::<Value>(line) else { return true };
        if !truthy(&rec) {
            return true;
        }
        let empty = json!({});
        let p = field(&rec, "payload").filter(|v| !v.is_null()).unwrap_or(&empty);
        let ts = field(&rec, "timestamp").filter(|v| !v.is_null()).cloned().unwrap_or_else(now_iso);
        let kind = field(&rec, "type");
        let p_type = field(p, "type").and_then(Value::as_str);
        match kind.and_then(Value::as_str) {
            Some("event_msg") => match p_type {
                Some("task_started") if field(p, "turn_id").is_some_and(Value::is_string) => {
                    if !self.pending.is_empty() {
                        self.flush_assistant("", &ts);
                    }
                    self.tracker.task_started(field(p, "turn_id").and_then(Value::as_str).unwrap_or(""));
                }
                Some("task_complete" | "turn_aborted") => self.tracker.task_ended(field(p, "turn_id").and_then(Value::as_str)),
                Some("user_message") if field(p, "message").is_some_and(Value::is_string) => {
                    let text = field(p, "message").and_then(Value::as_str).unwrap_or("").to_owned();
                    self.push_user(&text, &ts, line_no);
                }
                Some("agent_message") if field(p, "message").is_some_and(Value::is_string) => {
                    let text = field(p, "message").and_then(Value::as_str).unwrap_or("").to_owned();
                    self.tracker.item(line_no);
                    self.flush_assistant(&text, &ts);
                }
                Some("item_completed") => match map_item(field(p, "item").unwrap_or(&Value::Null)) {
                    Mapped::User(text) => self.push_user(&text, &ts, line_no),
                    Mapped::Assistant(text) => {
                        self.tracker.item(line_no);
                        self.flush_assistant(&text, &ts);
                    }
                    Mapped::Events(events) => self.pending.extend(events),
                    Mapped::Subagent { thread_id, path, done, interrupted } => {
                        if !self.subagents.contains_key(&thread_id) {
                            let loaded = (self.load)(&thread_id);
                            self.subagents.insert(thread_id.clone(), loaded);
                        }
                        let transcript = self.subagents.get(&thread_id).and_then(Option::as_ref);
                        let event = if done { subagent_tool_result(&thread_id, &path, transcript) } else { subagent_tool_use(&thread_id, &path, transcript, interrupted) };
                        self.pending.push(event);
                    }
                    Mapped::Ignore => {}
                },
                Some("thread_rolled_back") => {
                    let n = field(p, "num_turns").and_then(Value::as_f64).unwrap_or(0.0);
                    if n > 0.0 {
                        self.pending.clear();
                        let removed: std::collections::HashSet<String> = self.tracker.rollback_by(n).into_iter().collect();
                        self.messages.retain(|m| m["turnId"].as_str().is_none_or(|t| t.is_empty() || !removed.contains(t)));
                    }
                }
                _ => {}
            },
            Some("response_item") => {
                if self.has_item_events {
                    return true;
                }
                let p_kind = p_type.unwrap_or("");
                let event = match p_kind {
                    "function_call" => fn_call_to_tool_use(p),
                    "function_call_output" | "custom_tool_call_output" => Some(fn_output_to_tool_result(p)),
                    "custom_tool_call" => Some(custom_tool_call_to_tool_use(p)),
                    k if p_type.is_some() && k.ends_with("_call_output") => Some(fn_output_to_tool_result(p)),
                    k if p_type.is_some() && k.ends_with("_call") => generic_call_to_tool_use(p),
                    _ => return true,
                };
                match event {
                    Some(e) => self.pending.push(e),
                    None => {
                        self.threw = true;
                        return false;
                    }
                }
            }
            Some("compacted") => {
                self.tracker.compacted(line_no);
                if self.mode.full {
                    if !self.pending.is_empty() {
                        self.flush_assistant("", &ts);
                    }
                    self.messages.push(json!({"id": format!("codex-compacted-{line_no}"), "role": "system", "content": COMPACTED_MARKER, "timestamp": ts, "synthetic": true}));
                    return true;
                }
                if let Some(index) = self.mode.pre_compact_index.filter(|i| *i > 0) {
                    self.compactions_seen += 1;
                    if self.compactions_seen == index {
                        if !self.pending.is_empty() {
                            self.flush_assistant("", &ts);
                        }
                        return false;
                    }
                    self.pending.clear();
                    self.messages.clear();
                    return true;
                }
                // `replacement_history` replaces everything before it; its copies are written back by codex, in no turn.
                self.pending.clear();
                self.messages.clear();
                for item in field(p, "replacement_history").and_then(Value::as_array).into_iter().flatten() {
                    if !is_js_object(item) || field(item, "type").and_then(Value::as_str) != Some("message") {
                        continue;
                    }
                    let role = match field(item, "role").and_then(Value::as_str) {
                        Some("assistant") => "assistant",
                        Some("user") => "user",
                        _ => continue,
                    };
                    let raw = content_text(field(item, "content").unwrap_or(&Value::Null));
                    let content = if role == "user" { strip_shared_context(&raw) } else { raw };
                    if !content.is_empty() {
                        let id = self.take_id();
                        self.messages.push(json!({"id": id, "role": role, "content": content, "timestamp": ts, "synthetic": true}));
                    }
                }
            }
            _ => {}
        }
        true
    }
}

/// `rolloutMessageSteps` over `lines`: the messages, or `None` where the reference would have thrown. `has_item_events` is whether
/// the rollout's text holds `"item_completed"` anywhere (the item records are then the source of tool calls, not `response_item`).
pub(crate) fn parse(lines: &mut dyn Lines, has_item_events: bool, mode: Mode, load: &mut Loader<'_>) -> std::io::Result<Option<Vec<Value>>> {
    // Re-borrowed for the walk's lifetime.
    let mut load_ref = |id: &str| load(id);
    let mut steps = Steps {
        mode,
        has_item_events,
        messages: vec![],
        tracker: Tracker::default(),
        pending: vec![],
        next_id: 0,
        compactions_seen: 0,
        subagents: HashMap::new(),
        load: &mut load_ref,
        threw: false,
    };
    let mut line_no = 0usize;
    lines.each(&mut |line| {
        let keep = steps.record(line_no, line);
        line_no += 1;
        keep
    })?;
    if steps.threw {
        return Ok(None);
    }
    if !steps.pending.is_empty() {
        let ts = steps.messages.last().map(|m| m["timestamp"].clone()).unwrap_or_else(now_iso);
        steps.flush_assistant("", &ts);
    }
    Ok(Some(steps.messages))
}

/// No subagent transcripts: a spawned agent is a card with nothing under it.
pub(crate) fn no_subagents(_: &str) -> Option<SubagentTranscript> {
    None
}

// ---- a rollout on disk

/// What one pass over a rollout's text tells before it is parsed: whether it holds item records, its compactions' summaries in
/// file order, and why the thread stopped when it said so (`terminalError`).
pub(crate) struct Survey {
    pub has_item_events: bool,
    pub summaries: Vec<String>,
    terminal_error: String,
    /// The rollout's `session_meta`, as `read_header` reads it.
    header: Option<Header>,
}

fn unwrap_error_json(message: &str) -> String {
    if !message.starts_with('{') {
        return message.to_owned();
    }
    serde_json::from_str::<Value>(message)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().filter(|m| !m.is_empty()).map(str::to_owned))
        .unwrap_or_else(|| message.to_owned())
}

/// Reads a rollout once: `"item_completed"` anywhere in it, the trailing partial line included, as the reference's `includes` over
/// the whole text sees it; every `compacted` record's message; the last error a `task_complete` or `error` event carried; its header.
fn survey(reader: &mut impl BufRead) -> std::io::Result<Survey> {
    let mut raw = Vec::new();
    let mut out = Survey { has_item_events: false, summaries: vec![], terminal_error: String::new(), header: None };
    loop {
        raw.clear();
        if reader.read_until(b'\n', &mut raw)? == 0 {
            return Ok(out);
        }
        let complete = raw.last() == Some(&b'\n');
        if complete {
            raw.pop();
        }
        let line = String::from_utf8_lossy(&raw);
        if !out.has_item_events && line.contains("\"item_completed\"") {
            out.has_item_events = true;
        }
        if !complete || js_trim(&line).is_empty() {
            continue;
        }
        if out.header.is_none() {
            out.header = header_of(&line);
        }
        let maybe_compacted = line.contains("compacted");
        let maybe_error = line.contains("task_complete") || line.contains("error");
        if !maybe_compacted && !maybe_error {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<Value>(&line) else { continue };
        match field(&rec, "type").and_then(Value::as_str) {
            Some("compacted") => {
                let msg = field(&rec, "payload").and_then(|p| field(p, "message")).and_then(Value::as_str).unwrap_or("");
                out.summaries.push(msg.to_owned());
            }
            Some("event_msg") => {
                let p = field(&rec, "payload").unwrap_or(&Value::Null);
                if !matches!(field(p, "type").and_then(Value::as_str), Some("task_complete" | "error")) {
                    continue;
                }
                let err = field(p, "error").unwrap_or(&Value::Null);
                let message = match err {
                    Value::String(s) => Some(s.as_str()),
                    e if is_js_object(e) => field(e, "message").and_then(Value::as_str),
                    _ => None,
                };
                if let Some(m) = message.filter(|m| !m.is_empty()) {
                    out.terminal_error = unwrap_error_json(m);
                }
            }
            _ => {}
        }
    }
}

/// `path.resolve` for comparing a rollout's `cwd` with a project's folder (case-blind on Windows).
fn same_folder(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    {
        same_dir(&a.to_lowercase(), &b.to_lowercase())
    }
    #[cfg(not(windows))]
    {
        same_dir(a, b)
    }
}

/// The `session_meta` of a rollout: the first record of that type among its complete lines, read only as far as it.
#[derive(Clone, Default, PartialEq, Debug)]
pub(crate) struct Header {
    pub id: Option<String>,
    pub cwd: Option<String>,
}

/// The header one complete line holds, when it is the `session_meta` record.
fn header_of(line: &str) -> Option<Header> {
    let rec = serde_json::from_str::<Value>(line).ok()?;
    if field(&rec, "type").and_then(Value::as_str) != Some("session_meta") {
        return None;
    }
    let p = field(&rec, "payload").cloned().unwrap_or(Value::Null);
    Some(Header { id: field(&p, "id").and_then(Value::as_str).map(str::to_owned), cwd: field(&p, "cwd").and_then(Value::as_str).map(str::to_owned) })
}

pub(crate) fn read_header(path: &Path) -> Option<Header> {
    Snapshot::open(path).ok()?.header()
}

/// The most headers a [`HeaderIndex`] keeps; past it, it starts again empty.
const HEADER_INDEX_MAX: usize = 20_000;

/// Headers already read, kept by a long-lived caller across searches (TS `codex-rollout-index.ts`): a rollout is read again
/// only when its size or modification time moved, so a search that finds nothing named for its thread does not open every
/// rollout of the folder each time. A rollout with no header yet (still being written) is read again next time.
#[derive(Default)]
pub(crate) struct HeaderIndex(HashMap<PathBuf, (u64, Option<SystemTime>, Header)>);

impl HeaderIndex {
    fn header(&mut self, path: &Path) -> Option<Header> {
        let meta = std::fs::metadata(path).ok()?;
        let (len, modified) = (meta.len(), meta.modified().ok());
        if let Some((l, m, h)) = self.0.get(path) {
            if *l == len && *m == modified {
                return Some(h.clone());
            }
        }
        let header = read_header(path);
        match &header {
            Some(h) => {
                if self.0.len() >= HEADER_INDEX_MAX && !self.0.contains_key(path) {
                    self.0.clear();
                }
                self.0.insert(path.to_owned(), (len, modified, h.clone()));
            }
            None => {
                self.0.remove(path);
            }
        }
        header
    }
}

// ---- one consistent read of a rollout

/// The bytes one pass read and their hash: two passes over a snapshot agree unless the file was rewritten in place under them.
#[derive(PartialEq, Eq, Clone, Copy)]
struct Digest {
    len: u64,
    hash: u64,
}

/// The snapshot's bytes, hashed as they are read.
struct Hashing<'a> {
    inner: io::Take<&'a File>,
    hasher: DefaultHasher,
    read: u64,
}

impl Read for Hashing<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.write(&buf[..n]);
        self.read += n as u64;
        Ok(n)
    }
}

/// One pass over a snapshot, from its first byte to the length it was opened with.
struct Pass<'a>(BufReader<Hashing<'a>>);

impl Read for Pass<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl BufRead for Pass<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.0.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.0.consume(n)
    }
}

impl Pass<'_> {
    /// Reads what the walk left and answers what the whole pass saw.
    fn finish(mut self) -> io::Result<Digest> {
        io::copy(&mut self.0, &mut io::sink())?;
        let h = self.0.get_ref();
        Ok(Digest { len: h.read, hash: h.hasher.finish() })
    }
}

/// A rollout opened once. Every check and every pass goes through this handle and reads only the bytes it had when opened: a
/// replaced path is not seen, nor is an append. The reference reads one text with `readFile`; this reads that text twice (a survey,
/// then the parse) without holding it, and a rewrite in place between the two shows as passes that disagree.
pub(crate) struct Snapshot {
    file: File,
    meta: std::fs::Metadata,
}

impl Snapshot {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        Ok(Snapshot { file, meta })
    }

    fn len(&self) -> u64 {
        self.meta.len()
    }

    fn readable(&self, protected: &crate::protected::Protected) -> bool {
        self.meta.is_file() && !protected.refuses(&self.meta).unwrap_or(true)
    }

    fn pass(&self) -> io::Result<Pass<'_>> {
        (&self.file).rewind()?;
        Ok(Pass(BufReader::new(Hashing { inner: (&self.file).take(self.len()), hasher: DefaultHasher::new(), read: 0 })))
    }

    /// The first complete line that is a `session_meta` record, read only as far as it.
    fn header(&self) -> Option<Header> {
        let mut pass = self.pass().ok()?;
        let mut found = None;
        FileLines(&mut pass)
            .each(&mut |line| {
                found = header_of(line);
                found.is_none()
            })
            .ok()?;
        found
    }
}

/// How often a read starts over after its passes disagreed.
const READ_ATTEMPTS: usize = 3;

// Lets a test change the file at a named point of a read.
#[cfg(test)]
thread_local! {
    static CHECKPOINT: std::cell::RefCell<Option<Box<dyn FnMut(&str)>>> = const { std::cell::RefCell::new(None) };
}

fn checkpoint(_stage: &str) {
    #[cfg(test)]
    CHECKPOINT.with(|hook| {
        if let Some(f) = hook.borrow_mut().as_mut() {
            f(_stage)
        }
    });
}

/// Surveys `snap`, then parses it in the mode `mode_of` picks from the survey (none: no parse), both passes over the same bytes.
/// `Ok(None)` when they saw different bytes; the messages are `None` where the reference would have thrown, or when not parsed.
fn read_snapshot(snap: &Snapshot, mode_of: impl FnOnce(&Survey) -> Option<Mode>, load: &mut Loader<'_>) -> io::Result<Option<(Survey, Option<Vec<Value>>)>> {
    let mut first = snap.pass()?;
    let surveyed = survey(&mut first)?;
    let seen = first.finish()?;
    if seen.len != snap.len() {
        return Ok(None);
    }
    let Some(mode) = mode_of(&surveyed) else { return Ok(Some((surveyed, None))) };
    checkpoint("surveyed");
    let mut second = snap.pass()?;
    let parsed = parse(&mut FileLines(&mut second), surveyed.has_item_events, mode, load)?;
    Ok((second.finish()? == seen).then_some((surveyed, parsed)))
}

/// The thread id a rollout's file name carries.
pub(crate) fn thread_id_of_name(path: &Path) -> Option<String> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\.jsonl$").unwrap());
    RE.captures(&path.to_string_lossy()).map(|c| c[1].to_owned())
}

fn list_rollout_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = ignore::WalkBuilder::new(dir)
        .standard_filters(false)
        .follow_links(false)
        .build()
        .flatten()
        .filter(|e| e.depth() > 0 && e.file_type().is_some_and(|t| t.is_file()) && e.file_name().to_str().is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl")))
        .map(|e| e.into_path())
        .collect();
    files.sort();
    files
}

/// One sessions folder, for one history read: its rollout files and every header read so far (`getRolloutMessagesAsync`'s `find`).
pub(crate) struct Folder {
    files: Vec<PathBuf>,
    headers: HashMap<PathBuf, Option<Header>>,
    /// The project folder a rollout must have run in; `None` takes any.
    cwd: Option<String>,
    /// Where [`Folder::find`] reads a header it has not read in this search, when the caller keeps one.
    index: Option<Arc<Mutex<HeaderIndex>>>,
}

impl Folder {
    pub(crate) fn new(dir: &Path, cwd: Option<&str>) -> Self {
        Folder { files: list_rollout_files(dir), headers: HashMap::new(), cwd: cwd.map(str::to_owned), index: None }
    }

    fn read(&self, file: &Path) -> Option<Header> {
        match &self.index {
            Some(index) => index.lock().unwrap().header(file),
            None => read_header(file),
        }
    }

    /// The rollout of `id`: files named for it first, then any whose header names it; never one whose `cwd` is not the project's.
    pub(crate) fn find(&mut self, id: &str) -> Option<PathBuf> {
        let named = |f: &PathBuf| thread_id_of_name(f).as_deref() == Some(id);
        let order: Vec<PathBuf> = self.files.iter().filter(|f| named(f)).chain(self.files.iter().filter(|f| !named(f))).cloned().collect();
        for file in order {
            let by_name = named(&file);
            if !self.headers.contains_key(&file) && !(by_name && self.cwd.is_none()) {
                let header = self.read(&file);
                self.headers.insert(file.clone(), header);
            }
            let header = self.headers.get(&file).cloned().flatten();
            if !by_name && header.as_ref().and_then(|h| h.id.as_deref()) != Some(id) {
                continue;
            }
            if let Some(target) = &self.cwd {
                if !header.as_ref().and_then(|h| h.cwd.as_deref()).is_some_and(|c| same_folder(c, target)) {
                    continue;
                }
            }
            return Some(file);
        }
        None
    }

    fn matches(&self, header: Option<&Header>, id: &str, by_name: bool) -> bool {
        (by_name || header.and_then(|h| h.id.as_deref()) == Some(id)) && self.cwd.as_ref().is_none_or(|target| header.and_then(|h| h.cwd.as_deref()).is_some_and(|c| same_folder(c, target)))
    }

    /// `find`, opening each candidate it judges: the header that chose a rollout is read from the handle it answers, so what is read
    /// is the file that matched, whatever its path names by then.
    fn find_open(&mut self, id: &str) -> Option<Found> {
        let named = |f: &PathBuf| thread_id_of_name(f).as_deref() == Some(id);
        let order: Vec<PathBuf> = self.files.iter().filter(|f| named(f)).chain(self.files.iter().filter(|f| !named(f))).cloned().collect();
        for path in order {
            let by_name = named(&path);
            if by_name && self.cwd.is_none() {
                return Some(Found { snap: Snapshot::open(&path).ok(), path, header: None });
            }
            if self.headers.get(&path).is_some_and(|cached| !self.matches(cached.as_ref(), id, by_name)) {
                continue;
            }
            let snap = Snapshot::open(&path).ok();
            let header = snap.as_ref().and_then(Snapshot::header);
            self.headers.insert(path.clone(), header.clone());
            if self.matches(header.as_ref(), id, by_name) {
                return Some(Found { path, snap, header });
            }
        }
        None
    }
}

/// A rollout `find_open` chose: its handle, `None` when it cannot be opened, and the header it was chosen by, when one was read.
struct Found {
    path: PathBuf,
    snap: Option<Snapshot>,
    header: Option<Header>,
}

impl Found {
    /// The handle, when it is a regular file PPM may read.
    fn readable(&self, protected: &crate::protected::Protected) -> Option<&Snapshot> {
        self.snap.as_ref().filter(|s| s.readable(protected))
    }

    /// Whether the survey read the header the rollout was chosen by (a rewrite in place between the two can change it).
    fn still_chosen(&self, surveyed: &Survey) -> bool {
        self.header.is_none() || surveyed.header == self.header
    }
}

/// A spawned thread's transcript for its card: parsed with its own children `depth` levels down, its closing message or the error it
/// died on as the report.
fn load_subagent(folder: &mut Folder, seen: &mut HashSet<String>, protected: &crate::protected::Protected, id: &str, depth: usize) -> Option<SubagentTranscript> {
    if depth == 0 || seen.contains(id) {
        return None;
    }
    seen.insert(id.to_owned());
    for _ in 0..READ_ATTEMPTS {
        let found = folder.find_open(id)?;
        let snap = found.readable(protected)?;
        checkpoint("opened");
        let before = seen.clone();
        let mut nested = |child: &str| load_subagent(folder, seen, protected, child, depth - 1);
        match read_snapshot(snap, |_| Some(Mode::default()), &mut nested).ok()? {
            Some((surveyed, parsed)) if found.still_chosen(&surveyed) => {
                let messages = parsed?;
                let mut final_text = final_assistant_text(&messages);
                if final_text.is_empty() {
                    final_text = surveyed.terminal_error;
                }
                let mut events = transcript_to_events(&messages);
                if events.is_empty() && !final_text.is_empty() {
                    events.push(json!({"type": "text", "content": final_text}));
                }
                return Some(SubagentTranscript { events, final_text });
            }
            _ => {
                *seen = before;
                folder.headers.remove(&found.path);
            }
        }
    }
    None
}

/// The "earlier conversation was compacted" card that heads a compacted view; `#<index>` names the boundary to walk back from.
pub(crate) fn compact_card(summary: &str, thread_id: &str, index: usize, file: &Path) -> Value {
    let summary = if summary.is_empty() { "_Earlier conversation was compacted to save context._" } else { summary };
    json!({
        "id": format!("codex-compact-{thread_id}#{index}"),
        "role": "assistant",
        "content": format!("{summary}\n\nread the full transcript at: {}", file.to_string_lossy()),
        "timestamp": now_iso(),
    })
}

/// A thread's history from one sessions folder (`getRolloutMessagesAsync`): the post-compact view, headed by the compact card when it
/// was compacted; `full` is the whole thread with a marker at each compaction and no card. Empty when the folder has no rollout of
/// the thread that ran in `cwd`, or it cannot be read.
pub(crate) fn folder_messages(dir: &Path, thread_id: &str, cwd: Option<&str>, full: bool, protected: &crate::protected::Protected) -> (Vec<Value>, Option<PathBuf>) {
    let mut folder = Folder::new(dir, cwd);
    for _ in 0..READ_ATTEMPTS {
        let Some(found) = folder.find_open(thread_id) else { return (vec![], None) };
        let Some(snap) = found.readable(protected) else { return (vec![], None) };
        checkpoint("opened");
        let mut seen = HashSet::from([thread_id.to_owned()]);
        let mut load = |id: &str| load_subagent(&mut folder, &mut seen, protected, id, SUBAGENT_DEPTH);
        let Ok(read) = read_snapshot(snap, |_| Some(Mode { full, pre_compact_index: None }), &mut load) else { return (vec![], None) };
        match read {
            Some((surveyed, parsed)) if found.still_chosen(&surveyed) => {
                let Some(mut messages) = parsed else { return (vec![], None) };
                if !full {
                    if let Some(last) = surveyed.summaries.last() {
                        messages.insert(0, compact_card(last, thread_id, surveyed.summaries.len(), &found.path));
                    }
                }
                return (messages, Some(found.path));
            }
            _ => {
                folder.headers.remove(&found.path);
            }
        }
    }
    (vec![], None)
}

/// Where a thread's rollouts may be, in the order they are searched (`codexSessionsDirs`): every Codex account's `sessions`, the
/// one the session is bound to first, then `~/.codex/sessions` — the home folder's, whatever `CODEX_HOME` says.
pub(crate) fn sessions_dirs(db: &rusqlite::Connection, session: &str) -> Vec<PathBuf> {
    use rusqlite::OptionalExtension;
    let bound: Option<String> = db
        .query_row(
            "SELECT account FROM managed_session_accounts WHERE provider='codex' AND session=COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?1),?1)",
            [session],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let accounts = crate::accounts::store::all(db, "codex").unwrap_or_default();
    let is_bound = |a: &Value| bound.is_some() && a["id"].as_str() == bound.as_deref();
    let mut dirs: Vec<PathBuf> = accounts
        .iter()
        .filter(|a| is_bound(a))
        .chain(accounts.iter().filter(|a| !is_bound(a)))
        .filter_map(|a| a["home"].as_str().filter(|h| !h.is_empty()).map(|h| Path::new(h).join("sessions")))
        .collect();
    if let Some(home) = crate::platform::user_home_dir() {
        dirs.push(PathBuf::from(home).join(".codex").join("sessions"));
    }
    dirs
}

/// The folders the chat history reads (`getMessages`): `sessions_dirs`, then `$CODEX_HOME/sessions`, where the Codex PPM runs writes
/// a live thread. The reference answers a live thread from memory, which ppm-rs does not keep, so it reads the rollout that thread
/// is writing (docs/deviations.md). Only the history: every other reader searches what the reference searches on disk.
pub(crate) fn history_dirs(db: &rusqlite::Connection, session: &str) -> Vec<PathBuf> {
    let mut dirs = sessions_dirs(db, session);
    if let Some(live) = super::rollout::sessions_root() {
        if !dirs.iter().any(|d| d.canonicalize().ok().as_ref() == Some(&live)) {
            dirs.push(live);
        }
    }
    dirs
}

/// `getMessages` for a Codex thread: the first folder that has a rollout of it run in `cwd` answers, with the rollout it read.
pub(crate) fn thread_messages(dirs: &[PathBuf], thread_id: &str, cwd: &str, full: bool, protected: &crate::protected::Protected) -> (Vec<Value>, Option<PathBuf>) {
    if cwd.is_empty() {
        return (vec![], None);
    }
    for dir in dirs {
        let (messages, path) = folder_messages(dir, thread_id, Some(cwd), full, protected);
        if !messages.is_empty() {
            return (messages, path);
        }
    }
    (vec![], None)
}

/// One pre-compact segment (`getCodexPreCompactMessages` after its checks): the stretch that ends at the boundary `before` names (the
/// newest when it names none), headed by the previous boundary's card when there is one; nothing when the rollout did not run in
/// `requested_cwd`. `resolved` is the rollout's real path. `Ok(None)` when the file changed between the passes.
fn pre_compact_segment(resolved: &Path, snap: &Snapshot, requested_cwd: Option<&str>, before: Option<&str>) -> io::Result<Option<Vec<Value>>> {
    static INDEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"#([0-9]+)$").unwrap());
    let asked = before.and_then(|b| INDEX.captures(b)).and_then(|c| c[1].parse::<f64>().ok()).unwrap_or(f64::NAN);
    let index_of = |s: &Survey| if asked >= 1.0 && asked <= s.summaries.len() as f64 { asked as usize } else { s.summaries.len() };
    let wanted = |s: &Survey| {
        !s.summaries.is_empty() && requested_cwd.is_none_or(|target| s.header.as_ref().and_then(|h| h.cwd.as_deref()).is_some_and(|c| norm_path(c) == norm_path(target)))
    };
    let mode_of = |s: &Survey| wanted(s).then(|| Mode { full: false, pre_compact_index: Some(index_of(s)) });
    let Some((surveyed, segment)) = read_snapshot(snap, mode_of, &mut no_subagents)? else { return Ok(None) };
    if !wanted(&surveyed) {
        return Ok(Some(vec![]));
    }
    let segment = segment.unwrap_or_default();
    let index = index_of(&surveyed);
    if index < 2 {
        return Ok(Some(segment));
    }
    let thread_id = surveyed.header.as_ref().and_then(|h| h.id.clone()).or_else(|| thread_id_of_name(resolved)).unwrap_or_default();
    let mut out = vec![compact_card(&surveyed.summaries[index - 2], &thread_id, index - 1, resolved)];
    out.extend(segment);
    Ok(Some(out))
}

/// `normPath` as `withinCodexSessions` normalizes it: `path.resolve`, and on Windows lower case with forward slashes.
fn norm_path(p: &str) -> String {
    let resolved = crate::basic::resolve(p).to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        crate::platform::strip_windows_verbatim(&resolved).replace('\\', "/").to_lowercase()
    }
    #[cfg(not(windows))]
    {
        resolved
    }
}

/// `withinCodexSessions`: under `~/.codex/sessions` (the home folder's, `$HOME`'s or `$CODEX_HOME`'s) or under a managed account's
/// `<ppm dir>/codex-accounts/<id>/sessions/`. `canonical` compares against the roots' real paths.
pub(crate) fn within_codex_sessions(p: &str, canonical: bool, ppm_dir: &Path) -> bool {
    let n = norm_path(p);
    if !n.ends_with(".jsonl") {
        return false;
    }
    let root_path = |value: &Path| -> Option<String> {
        let s = value.to_string_lossy();
        if canonical {
            let real = std::fs::canonicalize(value).ok()?;
            Some(norm_path(&crate::platform::strip_windows_verbatim(&real.to_string_lossy())))
        } else {
            Some(norm_path(&s))
        }
    };
    let mut ambient: Vec<PathBuf> = vec![];
    if let Some(home) = crate::platform::user_home_dir() {
        ambient.push(home.join(".codex").join("sessions"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        ambient.push(PathBuf::from(home).join(".codex").join("sessions"));
    }
    if let Some(codex) = std::env::var_os("CODEX_HOME").filter(|h| !h.is_empty()) {
        ambient.push(PathBuf::from(codex).join("sessions"));
    }
    if ambient.iter().any(|r| root_path(r).is_some_and(|root| n.starts_with(&format!("{root}/")))) {
        return true;
    }
    static MANAGED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^/]+/sessions/.+").unwrap());
    root_path(&ppm_dir.join("codex-accounts")).is_some_and(|managed| n.strip_prefix(&format!("{managed}/")).is_some_and(|rest| MANAGED.is_match(rest)))
}

/// `getCodexPreCompactMessages`: one pre-compact segment of the rollout at `file`, jailed to the Codex sessions folders by real path
/// and to the project's `cwd`. Errors carry the reference's wording, which the route maps to a status.
pub(crate) fn pre_compact(file: &str, requested_cwd: Option<&str>, before: Option<&str>, ppm_dir: &Path, protected: &crate::protected::Protected) -> Result<Vec<Value>, String> {
    if !within_codex_sessions(file, false, ppm_dir) {
        return Err("Access denied: not a codex rollout".into());
    }
    let real = std::fs::canonicalize(crate::basic::resolve(file)).map_err(|_| "File not found".to_string())?;
    let resolved = PathBuf::from(crate::platform::strip_windows_verbatim(&real.to_string_lossy()));
    if !within_codex_sessions(&resolved.to_string_lossy(), true, ppm_dir) {
        return Err("Access denied: transcript outside Codex sessions".into());
    }
    let info = std::fs::metadata(&resolved).map_err(|e| e.to_string())?;
    if !info.is_file() {
        return Err("Not a regular file".into());
    }
    if info.len() > PRE_COMPACT_MAX_BYTES {
        return Err("Transcript too large".into());
    }
    // Every check from here on, and the read, is of the file opened: its size then is all that is read. A read whose passes
    // disagree opens the file again, which takes whatever length a rewrite left.
    for _ in 0..READ_ATTEMPTS {
        let snap = Snapshot::open(&resolved).map_err(|_| "File not found".to_string())?;
        if !snap.meta.is_file() {
            return Err("Not a regular file".into());
        }
        if snap.len() > PRE_COMPACT_MAX_BYTES {
            return Err("Transcript too large".into());
        }
        if protected.refuses(&snap.meta).unwrap_or(true) {
            return Err("Access denied: protected file".into());
        }
        checkpoint("opened");
        if let Some(out) = pre_compact_segment(&resolved, &snap, requested_cwd, before).map_err(|_| "File not found".to_string())? {
            return Ok(out);
        }
    }
    Err("Transcript changed while it was read".into())
}

// ---- the live Agent-session window's line-fed reader (`codex-rollout-tail-parser.ts`)

/// One step of a rollout's tail; `replace` when it reuses a `toolUseId` already emitted.
pub(crate) struct TailEvent {
    pub ev: Value,
    pub ts: i64,
    pub replace: bool,
}

pub(crate) struct TailFeed {
    pub events: Vec<TailEvent>,
    /// The file rewrote its history (compaction, rollback): re-read it from byte 0.
    pub reset: bool,
    /// Threads spawned on this line, so their rollouts can be tailed beside this one.
    pub links: Vec<String>,
}

/// First cli_version writing `item_completed` instead of the legacy `response_item` pairs.
const FIRST_ITEM_EVENTS_CLI_VERSION: &str = "0.154.0";

/// `isOlderThan`: dotted parts compared as `Number.parseInt(n) || 0`.
fn older_than(version: &str, floor: &str) -> bool {
    let parts = |v: &str| {
        v.split('.')
            .map(|n| {
                let t = n.trim_start();
                let (sign, digits) = match t.strip_prefix('-') {
                    Some(rest) => (-1, rest),
                    None => (1, t.strip_prefix('+').unwrap_or(t)),
                };
                sign * digits.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<i64>().unwrap_or(0)
            })
            .collect::<Vec<_>>()
    };
    let (a, b) = (parts(version), parts(floor));
    for i in 0..a.len().max(b.len()) {
        let d = a.get(i).copied().unwrap_or(0) - b.get(i).copied().unwrap_or(0);
        if d != 0 {
            return d < 0;
        }
    }
    false
}

/// Flat steps from ONE rollout, line by line, in the order they were written: no turn grouping, so history rendering is untouched.
/// Only a file's first `session_meta` describes it (a child writes its parent's second).
#[derive(Default)]
pub(crate) struct RolloutTailParser {
    header_seen: bool,
    legacy: bool,
    seen_ids: HashSet<String>,
    last_ts: i64,
}

impl RolloutTailParser {
    fn push(&mut self, out: &mut Vec<TailEvent>, ev: Value, ts: i64) {
        if let Some(id) = ev["toolUseId"].as_str().filter(|s| !s.is_empty()) {
            if !self.seen_ids.insert(id.to_owned()) {
                out.push(TailEvent { ev, ts, replace: true });
                return;
            }
        }
        out.push(TailEvent { ev, ts, replace: false });
    }

    /// One complete line (already trimmed and non-empty).
    pub(crate) fn feed_line(&mut self, line: &str) -> TailFeed {
        let mut out = Vec::new();
        let mut links: Vec<String> = Vec::new();
        let mut reset = false;
        let Ok(rec) = serde_json::from_str::<Value>(line) else {
            return TailFeed { events: out, reset, links };
        };
        let p = match field(&rec, "payload") {
            Some(v) if !v.is_null() => v.clone(),
            _ => json!({}),
        };
        let ts = match rec["timestamp"].as_str().and_then(|t| t.parse::<jiff::Timestamp>().ok()) {
            Some(t) => {
                self.last_ts = t.as_millisecond();
                self.last_ts
            }
            None => self.last_ts,
        };
        let kind = rec["type"].as_str().unwrap_or("");
        let ptype = field(&p, "type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "session_meta" => {
                if !self.header_seen {
                    self.header_seen = true;
                    self.legacy = field(&p, "cli_version").and_then(Value::as_str).is_some_and(|v| !v.is_empty() && older_than(v, FIRST_ITEM_EVENTS_CLI_VERSION));
                }
            }
            "compacted" => {
                self.seen_ids.clear();
                reset = true;
            }
            "event_msg" if ptype == "thread_rolled_back" => {
                self.seen_ids.clear();
                reset = true;
            }
            "event_msg" if ptype == "user_message" => {
                if let Some(m) = field(&p, "message").and_then(Value::as_str) {
                    self.push(&mut out, json!({"type": "text", "content": strip_shared_context(m)}), ts);
                }
            }
            "event_msg" if ptype == "agent_message" => {
                if let Some(m) = field(&p, "message").and_then(Value::as_str) {
                    self.push(&mut out, json!({"type": "text", "content": m}), ts);
                }
            }
            "event_msg" if ptype == "item_completed" && !self.legacy => {
                let item = field(&p, "item").cloned().unwrap_or(Value::Null);
                let raw_type = field(&item, "type").and_then(Value::as_str).unwrap_or("").to_owned();
                match map_item(&item) {
                    Mapped::User(text) => self.push(&mut out, json!({"type": "text", "content": strip_shared_context(&text)}), ts),
                    Mapped::Assistant(text) => self.push(&mut out, json!({"type": "text", "content": text}), ts),
                    Mapped::Events(events) => {
                        for mut ev in events {
                            // An unmapped item type carries whatever fields it had: redacted, never verbatim.
                            if ev["type"] == "tool_use" && ev["tool"].as_str() == Some(raw_type.as_str()) {
                                ev["input"] = json!(redact(&ev["input"]));
                            }
                            self.push(&mut out, ev, ts);
                        }
                    }
                    Mapped::Subagent { thread_id, path, done, interrupted } => {
                        if !links.contains(&thread_id) {
                            links.push(thread_id.clone());
                        }
                        let ev = if done { subagent_tool_result(&thread_id, &path, None) } else { subagent_tool_use(&thread_id, &path, None, interrupted) };
                        self.push(&mut out, ev, ts);
                    }
                    Mapped::Ignore => {}
                }
            }
            "response_item" if self.legacy => {
                let ev = match ptype {
                    "function_call" => fn_call_to_tool_use(&p),
                    "function_call_output" | "custom_tool_call_output" => Some(fn_output_to_tool_result(&p)),
                    "custom_tool_call" => Some(custom_tool_call_to_tool_use(&p)),
                    t if t.ends_with("_call_output") => Some(fn_output_to_tool_result(&p)),
                    t if t.ends_with("_call") => generic_call_to_tool_use(&p).map(|mut ev| {
                        ev["input"] = json!(redact(&ev["input"]));
                        ev
                    }),
                    _ => None,
                };
                if let Some(ev) = ev {
                    self.push(&mut out, ev, ts);
                }
            }
            _ => {}
        }
        TailFeed { events: out, reset, links }
    }
}

/// `completeLines` + `parseLine` over a rollout tail: complete, non-blank lines that parse.
fn tail_records(text: &str) -> Vec<Value> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if !text.ends_with('\n') {
        lines.pop();
    }
    lines.into_iter().filter(|l| !js_trim(l).is_empty()).filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect()
}

fn completed_item(rec: &Value) -> Option<Value> {
    if rec["type"] != "event_msg" {
        return None;
    }
    let p = field(rec, "payload").filter(|v| !v.is_null()).cloned().unwrap_or(json!({}));
    if field(&p, "type").and_then(Value::as_str) != Some("item_completed") {
        return None;
    }
    Some(field(&p, "item").cloned().unwrap_or(Value::Null))
}

/// `subagentActivityFromLines`: each spawned thread named in a rollout's tail and whether its last word was done, first-seen order.
pub(crate) fn tail_subagents(text: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for rec in tail_records(text) {
        let Some(item) = completed_item(&rec) else { continue };
        if let Mapped::Subagent { thread_id, done, .. } = map_item(&item) {
            match out.iter_mut().find(|(t, _)| *t == thread_id) {
                Some((_, d)) => *d = done,
                None => out.push((thread_id, done)),
            }
        }
    }
    out
}

/// `lastStepFromLines`: the latest tool's name or the first line of the latest text in a rollout's tail.
pub(crate) fn tail_last_step(text: &str) -> Option<String> {
    let mut label = None;
    for rec in tail_records(text) {
        let Some(item) = completed_item(&rec) else { continue };
        let Mapped::Events(events) = map_item(&item) else { continue };
        for ev in events {
            if ev["type"] == "tool_use" {
                label = Some(js_str(&ev["tool"]));
            } else if ev["type"] == "text" {
                let t = js_trim(ev["content"].as_str().unwrap_or(""));
                if !t.is_empty() {
                    let line = t.split('\n').next().unwrap_or("");
                    let mut units = 0;
                    label = Some(line.chars().take_while(|c| { units += c.len_utf16(); units <= 160 }).collect());
                }
            }
        }
    }
    label
}

/// `readSessionMeta(...).parentThreadId`: the thread that spawned this rollout's, from its first `session_meta`.
pub(crate) fn parent_thread_id(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file.take(8 * 1024 * 1024));
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 || !line.ends_with('\n') {
            return None;
        }
        let Ok(rec) = serde_json::from_str::<Value>(line.trim()) else { continue };
        if rec["type"] == "session_meta" {
            return field(&rec, "payload").and_then(|p| field(p, "parent_thread_id")).and_then(Value::as_str).map(str::to_owned);
        }
    }
}

/// `findRolloutByThreadId` in one sessions folder, fail-closed on the project's folder.
pub(crate) fn find_rollout(dir: &Path, thread_id: &str, cwd: &str) -> Option<PathBuf> {
    Folder::new(dir, Some(cwd)).find(thread_id)
}

/// [`find_rollout`], reading headers through `index`, for a caller that searches the same folders again and again.
pub(crate) fn find_rollout_indexed(dir: &Path, thread_id: &str, cwd: &str, index: &Arc<Mutex<HeaderIndex>>) -> Option<PathBuf> {
    Folder { index: Some(index.clone()), ..Folder::new(dir, Some(cwd)) }.find(thread_id)
}

#[cfg(test)]
#[path = "codex_history/tests.rs"]
mod tests;
