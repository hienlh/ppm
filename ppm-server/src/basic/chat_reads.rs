//! Chat reads that rebuild state from a transcript: the Task* list, one compaction segment, the context meter.
use super::chat_misc::transcript_of;
use super::jsonl_parse::{parse, Msg, Options};
use super::settings_config::{js_number, js_string};
use super::turns::{prompt_text_of, scan, session_file};
use super::{query_first, resolve};
use crate::api::{chat_project_path, db, ok, Failure, Reply};
use crate::Server;
use axum::{
    extract::{Path, RawQuery, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    path::{Path as FsPath, PathBuf},
    sync::OnceLock,
};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/chat/sessions/{id}/tasks", get(tasks))
        .route("/api/project/{name}/chat/pre-compact-messages", get(pre_compact))
        .route("/api/project/{name}/chat/sessions/{id}/context-usage", get(context_usage))
}

// ---- `validateJsonlPath`

fn validate_jsonl(input: &str) -> Result<PathBuf, String> {
    if input.is_empty() {
        return Err("jsonlPath is required".into());
    }
    if input.contains('\0') {
        return Err("Invalid path: denied".into());
    }
    if !input.ends_with(".jsonl") {
        return Err("Invalid path: must be a .jsonl file".into());
    }
    let resolved = resolve(input);
    if !resolved.exists() {
        return Err("File not found".into());
    }
    let real = std::fs::canonicalize(&resolved).map_err(|_| "File not found".to_string())?;
    let home = crate::platform::user_home_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let norm = |p: &FsPath| {
        let s = crate::platform::strip_windows_verbatim(&p.to_string_lossy()).replace('\\', "/");
        #[cfg(windows)]
        let s = s.to_ascii_lowercase();
        s
    };
    let claude = norm(&resolve(&format!("{home}/.claude"))) + "/";
    if !(norm(&real) + "/").starts_with(&claude) {
        return Err("Access denied: path traversal detected".into());
    }
    if !std::fs::metadata(&real).map(|m| m.is_file()).unwrap_or(false) {
        return Err("Not a regular file".into());
    }
    Ok(real)
}

/// The status the reference gives an error by its wording.
fn status_of(message: &str) -> StatusCode {
    static DENIED: OnceLock<Regex> = OnceLock::new();
    if message.to_lowercase().contains("not found") {
        StatusCode::NOT_FOUND
    } else if DENIED.get_or_init(|| Regex::new(r"denied|traversal|Invalid path|too large|Not a regular").expect("pattern")).is_match(message) {
        StatusCode::FORBIDDEN
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

fn lines_of(path: &FsPath) -> std::io::Result<Vec<String>> {
    let bytes = std::fs::read(path)?;
    Ok(bytes.split(|&b| b == b'\n').map(|l| String::from_utf8_lossy(l).into_owned()).collect())
}

// ---- GET sessions/:id/tasks

struct Task {
    id: String,
    subject: String,
    /// None is JavaScript's `undefined`: the key is left out of the answer.
    status: Option<Value>,
}

/// JavaScriptCore's `Array.prototype.sort`: a bottom-up merge sort that takes from the right run only when the
/// comparator answers below zero, so a NaN answer keeps the left one.
fn js_sort<T>(items: Vec<T>, compare: impl Fn(&T, &T) -> f64) -> Vec<T> {
    let n = items.len();
    let mut source: Vec<Option<T>> = items.into_iter().map(Some).collect();
    let mut width = 1;
    while width < n {
        let mut buffer: Vec<Option<T>> = (0..n).map(|_| None).collect();
        let mut start = 0;
        while start < n {
            let left_end = (start + width).min(n);
            let right_end = (left_end + width).min(n);
            let (mut left, mut right) = (start, left_end);
            for slot in buffer.iter_mut().take(right_end).skip(start) {
                let take_right = right < right_end && (left >= left_end || compare(source[right].as_ref().expect("item"), source[left].as_ref().expect("item")) < 0.0);
                *slot = if take_right {
                    right += 1;
                    source[right - 1].take()
                } else {
                    left += 1;
                    source[left - 1].take()
                };
            }
            start += 2 * width;
        }
        source = buffer;
        width *= 2;
    }
    source.into_iter().map(|t| t.expect("item")).collect()
}

fn text_of(v: &Value) -> String {
    if v.is_null() {
        String::new()
    } else {
        js_string(v)
    }
}

/// `aggregateTasks`: Task* tool calls folded, in order, into the current list.
fn aggregate(messages: &[Msg]) -> Vec<Value> {
    static TASK_ID: OnceLock<Regex> = OnceLock::new();
    let mut tasks: Vec<Task> = Vec::new();
    let mut pending: Vec<(String, String)> = Vec::new();
    let upsert = |tasks: &mut Vec<Task>, id: &str, subject: Option<String>, status: Option<Option<Value>>| match tasks.iter_mut().find(|t| t.id == id) {
        Some(t) => {
            if let Some(s) = subject {
                t.subject = s;
            }
            if let Some(s) = status {
                t.status = s;
            }
        }
        None => tasks.push(Task { id: id.to_string(), subject: subject.unwrap_or_default(), status: status.unwrap_or_else(|| Some(json!("pending"))) }),
    };
    for msg in messages {
        for ev in msg.events.iter().flatten() {
            if ev["type"] == "tool_use" {
                let input = if ev["input"].is_object() { &ev["input"] } else { &Value::Null };
                match ev["tool"].as_str() {
                    Some("TaskCreate") => {
                        if let Some(id) = ev["toolUseId"].as_str().filter(|i| !i.is_empty()) {
                            pending.retain(|(k, _)| k != id);
                            pending.push((id.to_string(), text_of(&input["subject"])));
                        }
                    }
                    Some("TaskUpdate") => {
                        let id = text_of(&input["taskId"]);
                        if !id.is_empty() {
                            if input["status"] == "deleted" {
                                tasks.retain(|t| t.id != id);
                            } else {
                                let status = input.get("status").cloned();
                                upsert(&mut tasks, &id, None, Some(status));
                            }
                        }
                    }
                    Some("TaskStop") => {
                        let id = text_of(&input["taskId"]);
                        if !id.is_empty() {
                            upsert(&mut tasks, &id, None, Some(Some(json!("stopped"))));
                        }
                    }
                    _ => (),
                }
            } else if ev["type"] == "tool_result" {
                let Some(call) = ev["toolUseId"].as_str().filter(|i| !i.is_empty()) else { continue };
                let Some(at) = pending.iter().position(|(k, _)| k == call) else { continue };
                let (_, subject) = pending.remove(at);
                let output = ev["output"].as_str().unwrap_or("");
                let Some(found) = TASK_ID.get_or_init(|| Regex::new(r"Task #(\d+)").expect("pattern")).captures(output) else { continue };
                let id = found[1].to_string();
                if tasks.iter().any(|t| t.id == id) {
                    upsert(&mut tasks, &id, Some(subject), None);
                } else {
                    upsert(&mut tasks, &id, Some(subject), Some(Some(json!("pending"))));
                }
            }
        }
    }
    // An id that is no number compares as NaN, which no order can place: the result depends on the engine's own sort.
    let tasks = js_sort(tasks, |a, b| js_number(&a.id).unwrap_or(f64::NAN) - js_number(&b.id).unwrap_or(f64::NAN));
    tasks
        .into_iter()
        .map(|t| {
            let mut m = serde_json::Map::new();
            m.insert("id".into(), json!(t.id));
            m.insert("subject".into(), json!(t.subject));
            if let Some(s) = t.status {
                m.insert("status".into(), s);
            }
            Value::Object(m)
        })
        .collect()
}

async fn tasks(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Reply {
    let home = s.home.clone();
    let found = db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        Ok(transcript_of(c, &home, &id)?)
    })
    .await?;
    let (transcript, _, _) = found;
    let Some(file) = transcript.file.filter(|_| transcript.exists) else { return Ok(ok(json!([]))) };
    let outcome = tokio::task::spawn_blocking(move || -> Result<Vec<Value>, String> {
        let real = validate_jsonl(&file.to_string_lossy())?;
        let lines = lines_of(&real).map_err(|e| e.to_string())?;
        let session_dir = real.with_extension("");
        Ok(aggregate(&parse(&lines, &Options { before_uuid: None, one_segment: false, session_dir: Some(&session_dir) })))
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match outcome {
        Ok(list) => Ok(ok(json!(list))),
        Err(message) => Err(Failure(status_of(&message), message)),
    }
}

// ---- GET pre-compact-messages

/// `compactSegmentWindow` over lines: from the summary before the last one, up to the record asked for.
fn segment(lines: &[String], before: Option<&str>) -> (usize, usize) {
    let (mut last, mut previous): (Option<usize>, Option<usize>) = (None, None);
    let mut stop = lines.len();
    for (i, line) in lines.iter().enumerate() {
        if let Some(b) = before {
            if line.contains(&format!("\"uuid\":{}", serde_json::to_string(b).unwrap_or_default())) && serde_json::from_str::<Value>(line).ok().is_some_and(|r| r["uuid"].as_str() == Some(b)) {
                stop = i;
                break;
            }
        }
        if line.contains("\"isCompactSummary\":true") && serde_json::from_str::<Value>(line).ok().is_some_and(|r| r["isCompactSummary"] == true) {
            previous = last;
            last = Some(i);
        }
    }
    (previous.unwrap_or(0), stop)
}

fn is_session_id(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_real_prompt_message(m: &Value) -> bool {
    m["role"] == "user" && m.get("compaction").is_none() && m["synthetic"] != true && m["notPrompt"] != true && prompt_text_of(m["content"].as_str().unwrap_or("")).is_some()
}

async fn pre_compact(State(s): State<Server>, Path(name): Path<String>, RawQuery(raw): RawQuery) -> Reply {
    let q = query_first(raw.as_deref());
    let home = s.home.clone();
    let project = db(s, move |c| chat_project_path(c, &home, &name)).await?;
    let jsonl = q.get("jsonlPath").cloned().unwrap_or_default();
    if jsonl.is_empty() {
        return Err(Failure(StatusCode::BAD_REQUEST, "jsonlPath query param required".into()));
    }
    let before = q.get("before").cloned().filter(|b| !b.is_empty());
    let outcome = tokio::task::spawn_blocking(move || -> Result<Vec<Value>, String> {
        // A transcript named by a path that is not there is looked for in this project's own folder.
        let mut named = jsonl.clone();
        if !resolve(&named).exists() {
            let stem = FsPath::new(&named).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            let stem = stem.strip_suffix(".jsonl").unwrap_or(&stem).to_string();
            if is_session_id(&stem) {
                if let Ok(own) = session_file(&project, &stem) {
                    if own.is_file() {
                        named = own.to_string_lossy().into_owned();
                    }
                }
            }
        }
        let real = validate_jsonl(&named)?;
        let lines = lines_of(&real).map_err(|e| e.to_string())?;
        let (from, to) = segment(&lines, before.as_deref());
        let window = &lines[from..to.max(from)];
        let session_dir = real.with_extension("");
        let parsed = parse(window, &Options { before_uuid: before.as_deref(), one_segment: true, session_dir: Some(&session_dir) });
        let mut messages: Vec<Value> = parsed.iter().map(Msg::to_value).collect();
        // Stamp each message with its turn, by record uuid, the way the history paths do.
        let id = real.file_stem().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        if let Ok(path) = session_file(&project, &id) {
            if let Ok(scanned) = scan(&path) {
                let mut last: Option<usize> = None;
                for m in messages.iter_mut() {
                    let own = m["sdkUuid"].as_str().and_then(|u| scanned.of_uuid.get(u)).copied();
                    if own.is_some() {
                        last = own;
                    } else if is_real_prompt_message(m) {
                        last = None;
                    }
                    if let Some(at) = last {
                        m["turnId"] = json!(scanned.turns[at].id);
                        m["turnN"] = json!(at + 1);
                    }
                }
            }
        }
        Ok(messages)
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match outcome {
        Ok(messages) => Ok(ok(json!(messages))),
        Err(message) => Err(Failure(status_of(&message), message)),
    }
}

// ---- GET sessions/:id/context-usage

/// What fills the chat's context window, asked of its live Claude process; null with none, or when it does not answer.
async fn context_usage(
    State(s): State<Server>,
    Path((name, id)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, Failure> {
    let q = query_first(raw.as_deref());
    let home = s.home.clone();
    let chats = s.chats.clone();
    let project = name.clone();
    db(s, move |c| chat_project_path(c, &home, &name)).await?;
    let detail = if q.get("detail").map(String::as_str) == Some("summary") { "summary" } else { "full" };
    let usage = match chats.claude_controller(&project, &id) {
        Some(control) => crate::chat::claude_live::read_context_usage(&control, detail).await,
        None => Value::Null,
    };
    Ok(ok(json!({"usage": usage})))
}
