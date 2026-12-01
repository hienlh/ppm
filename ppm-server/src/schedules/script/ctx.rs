//! PPM's side of a script's `ctx` (`ctx-host.ts`): answers the `call`s its process makes. A call made
//! wrongly — no prompt, an option that does not exist — throws, so the script sees it at once; an AI
//! that fails or runs out of time answers `ok: false`.
use super::{process::OnCall, state};
use crate::{api, notifications, schedules::view, Server};
use serde_json::{json, Map, Value};
use std::{sync::Arc, time::Duration};

const ASK_MAX_TIMEOUT_MS: u64 = 600_000;
const ASK_DEFAULT_TIMEOUT_MS: u64 = 120_000;
const CHAT_MAX_TIMEOUT_MS: u64 = 2 * 60 * 60_000;
const TITLE_MAX: usize = 200;
const NOTIFY_TITLE_MAX: usize = 200;
const NOTIFY_BODY_MAX: usize = 4000;

fn session_id(v: &str) -> bool {
    (1..=128).contains(&v.chars().count()) && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn host(s: Server, schedule: Value) -> OnCall {
    Arc::new(move |method, params| {
        let (s, schedule) = (s.clone(), schedule.clone());
        Box::pin(async move {
            let empty = Map::new();
            let p = params.as_object().unwrap_or(&empty);
            let id = schedule["id"].as_i64().unwrap_or(0);
            match method.as_str() {
                "save" => {
                    let json = p.get("state").and_then(Value::as_str).ok_or("ctx.state must be a JSON value")?.to_owned();
                    api::db(s, move |db| Ok(state::save(db, id, &json))).await.map_err(|e| e.1)??;
                    Ok(Value::Null)
                }
                "notify" => {
                    notify(&s, &schedule, p).await?;
                    Ok(Value::Null)
                }
                "ai.ask" => {
                    let prompt = text(p.get("prompt"), "ctx.ai.ask", "prompt", None)?;
                    let opts = ask_options(p.get("opts"))?;
                    Ok(ask(&s, &schedule, &prompt, &opts).await)
                }
                "ai.chat" => {
                    let key = text(p.get("key"), "ctx.ai.chat", "key", Some(TITLE_MAX))?;
                    let prompt = text(p.get("prompt"), "ctx.ai.chat", "prompt", None)?;
                    let opts = chat_options(p.get("opts"))?;
                    super::chat::chat(&s, &schedule, &key, &prompt, &opts).await
                }
                "ai.finished" => super::chat::finished(&s, id).await,
                other => Err(format!("ctx has no {other}")),
            }
        })
    })
}

async fn notify(s: &Server, schedule: &Value, n: &Map<String, Value>) -> Result<(), String> {
    let title = text(n.get("title"), "ctx.notify", "title", Some(NOTIFY_TITLE_MAX))?;
    let Some(body) = n.get("body").and_then(Value::as_str) else { return Err("ctx.notify needs a body".into()) };
    if n.get("sessionId").is_some_and(|v| !v.as_str().is_some_and(session_id)) {
        return Err("ctx.notify: sessionId must be a chat's id".into());
    }
    let path = schedule["project_path"].as_str().unwrap_or("").to_owned();
    let project = api::db(s.clone(), move |db| Ok(view::resolve_project(db, &path))).await.ok().flatten().map(|(n, _)| n).unwrap_or_default();
    let payload = notifications::Payload {
        title,
        body: body.encode_utf16().take(NOTIFY_BODY_MAX).collect::<Vec<u16>>().pipe(|u| String::from_utf16_lossy(&u)),
        project,
        session_id: n.get("sessionId").and_then(Value::as_str).unwrap_or("").to_owned(),
        schedule_id: Some(schedule["id"].as_i64().unwrap_or(0).to_string()),
        ..Default::default()
    };
    // Not awaited: the dispatcher may hold it for the notification delay.
    let server = s.clone();
    tokio::spawn(async move { notifications::broadcast(&server, "schedule", payload, Default::default()).await });
    Ok(())
}

trait Pipe: Sized {
    fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
        f(self)
    }
}
impl<T> Pipe for T {}

#[derive(Default)]
pub struct AskOptions {
    model: Option<String>,
    system: Option<String>,
    effort: Option<String>,
    json_schema: Option<Value>,
    timeout_ms: Option<u64>,
}

#[derive(Default)]
pub struct ChatOptions {
    pub title: Option<String>,
    pub project_path: Option<String>,
    pub session_id: Option<String>,
    pub wait: Option<bool>,
    pub timeout_ms: Option<u64>,
}

/// The options object, refusing a key the call does not have (a typo would otherwise be ignored).
fn options(raw: Option<&Value>, call: &str, allowed: &[&str]) -> Result<Map<String, Value>, String> {
    let raw = match raw {
        None | Some(Value::Null) => return Ok(Map::new()),
        Some(Value::Object(o)) => o,
        Some(_) => return Err(format!("{call}: options must be an object")),
    };
    // A key the script sent as `undefined` never arrives (JSON drops it).
    for key in raw.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{call} has no option \"{key}\" (it takes {})", allowed.join(", ")));
        }
    }
    Ok(raw.clone())
}

fn text(value: Option<&Value>, call: &str, name: &str, max: Option<usize>) -> Result<String, String> {
    let Some(v) = value.and_then(Value::as_str).filter(|v| !v.trim().is_empty()) else { return Err(format!("{call} needs a {name}")) };
    let trimmed = v.trim();
    if max.is_some_and(|m| trimmed.encode_utf16().count() > m) {
        return Err(format!("{call}: {name} is longer than {} characters", max.unwrap()));
    }
    Ok(if name == "prompt" { v.to_owned() } else { trimmed.to_owned() })
}

fn timeout(value: Option<&Value>, call: &str, max: u64) -> Result<Option<u64>, String> {
    let Some(v) = value else { return Ok(None) };
    match v.as_f64().filter(|f| f.fract() == 0.0 && *f >= 1000.0 && *f <= max as f64) {
        Some(f) => Ok(Some(f as u64)),
        None => Err(format!("{call}: timeoutMs must be a whole number of milliseconds from 1000 to {max}")),
    }
}

fn ask_options(raw: Option<&Value>) -> Result<AskOptions, String> {
    let o = options(raw, "ctx.ai.ask", &["model", "system", "effort", "jsonSchema", "timeoutMs"])?;
    let model = match o.get("model") {
        Some(m) => Some(text(Some(m), "ctx.ai.ask", "model", None)?),
        None => None,
    };
    if o.get("system").is_some_and(|v| !v.is_string()) {
        return Err("ctx.ai.ask: system must be text".into());
    }
    if o.get("effort").is_some_and(|v| !matches!(v.as_str(), Some("low" | "medium" | "high"))) {
        return Err("ctx.ai.ask: effort must be \"low\", \"medium\" or \"high\"".into());
    }
    if o.get("jsonSchema").is_some_and(|v| !v.is_object()) {
        return Err("ctx.ai.ask: jsonSchema must be an object".into());
    }
    Ok(AskOptions {
        model,
        system: o.get("system").and_then(Value::as_str).map(str::to_owned),
        effort: o.get("effort").and_then(Value::as_str).map(str::to_owned),
        json_schema: o.get("jsonSchema").cloned(),
        timeout_ms: timeout(o.get("timeoutMs"), "ctx.ai.ask", ASK_MAX_TIMEOUT_MS)?,
    })
}

fn chat_options(raw: Option<&Value>) -> Result<ChatOptions, String> {
    let o = options(raw, "ctx.ai.chat", &["title", "projectPath", "sessionId", "wait", "timeoutMs"])?;
    let title = match o.get("title") {
        Some(t) => Some(text(Some(t), "ctx.ai.chat", "title", Some(TITLE_MAX))?),
        None => None,
    };
    let project_path = match o.get("projectPath") {
        Some(p) => Some(text(Some(p), "ctx.ai.chat", "projectPath", None)?.to_owned()),
        None => None,
    };
    if o.get("sessionId").is_some_and(|v| !v.as_str().is_some_and(session_id)) {
        return Err("ctx.ai.chat: sessionId must be a chat's id".into());
    }
    if o.get("wait").is_some_and(|v| !v.is_boolean()) {
        return Err("ctx.ai.chat: wait must be true or false".into());
    }
    Ok(ChatOptions {
        title,
        project_path,
        session_id: o.get("sessionId").and_then(Value::as_str).map(str::to_owned),
        wait: o.get("wait").and_then(Value::as_bool),
        timeout_ms: timeout(o.get("timeoutMs"), "ctx.ai.chat", CHAT_MAX_TIMEOUT_MS)?,
    })
}

/// `ctx.ai.ask(prompt, opts)`: one question, one answer, no chat session and no tools. A failed
/// answer is a result with `ok: false`, never a throw: the script decides what then.
/// Gaps against the reference: `effort` is validated but not passed on, and `costUsd` is 0 (the
/// shared one-shot reports tokens only).
async fn ask(s: &Server, schedule: &Value, prompt: &str, opts: &AskOptions) -> Value {
    let provider = schedule["provider_id"].as_str().unwrap_or("claude");
    if provider != "claude" {
        return json!({"ok":false,"text":"","error":format!("The {provider} provider is not available")});
    }
    let _ = &opts.effort;
    let timeout_ms = opts.timeout_ms.unwrap_or(ASK_DEFAULT_TIMEOUT_MS);
    let cwd = s.home.join("one-shot");
    if let Err(e) = std::fs::create_dir_all(&cwd) {
        return json!({"ok":false,"text":"","error":e.to_string()});
    }
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    let mut request = json!({
        "model": opts.model.as_deref().unwrap_or("haiku"),
        "system": opts.system.as_deref().unwrap_or(""),
        "prompt": prompt,
        "timeoutMs": timeout_ms,
    });
    if let Some(schema) = &opts.json_schema {
        request["jsonSchema"] = schema.clone();
    }
    match crate::claude::extension_completion(std::path::Path::new(&cli), &cwd, &crate::accounts::CliLogin::default(), &request).await {
        Ok(answer) => {
            let text = answer["text"].as_str().unwrap_or("").to_owned();
            // A script that asked for a shape gets that shape or an error, never prose to parse itself.
            if opts.json_schema.is_some() && answer.get("json").is_none() {
                return json!({"ok":false,"text":text,"error":"Claude did not answer in the requested JSON shape","costUsd":0});
            }
            let mut out = json!({"ok":true,"text":text,"costUsd":0});
            if let Some(j) = answer.get("json") {
                out["json"] = j.clone();
            }
            out
        }
        Err(e) => {
            let timed_out = e.kind() == std::io::ErrorKind::TimedOut || e.to_string().contains("deadline has elapsed");
            let mut out = json!({"ok":false,"text":"","error":if timed_out { format!("Timed out after {} s", timeout_ms / 1000) } else { e.to_string() }});
            if timed_out {
                out["timedOut"] = json!(true);
            }
            out
        }
    }
}
