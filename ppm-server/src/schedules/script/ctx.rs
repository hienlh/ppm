//! PPM's side of a script's `ctx` (`ctx-host.ts`): answers the `call`s its process makes. A call made
//! wrongly — no prompt, an option that does not exist — throws, so the script sees it at once; an AI
//! that fails or runs out of time answers `ok: false`.
use super::{process::OnCall, state};
use crate::{api, notifications, schedules::view, Server};
use serde_json::{json, Map, Value};
use std::sync::Arc;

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

/// `ctx.ai.ask(prompt, opts)`: one question, one answer, no chat session and no tools. Matches TS
/// `ctx-ask.ts`: `mock` schedules get the free mock answer; every other provider (including `codex`)
/// runs through Claude's one-shot completion. A failed answer is a result with `ok: false`, never a
/// throw: the script decides what then.
async fn ask(s: &Server, schedule: &Value, prompt: &str, opts: &AskOptions) -> Value {
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    ask_with_cli(s, schedule, prompt, opts, std::path::Path::new(&cli)).await
}

/// TS `scheduleAsk`'s `completeOnce` input: `systemPrompt` only when the script gave one, as the effort and schema.
fn ask_request(prompt: &str, opts: &AskOptions, timeout_ms: u64) -> Value {
    let mut request = json!({
        "model": opts.model.as_deref().unwrap_or("haiku"),
        "prompt": prompt,
        "timeoutMs": timeout_ms,
    });
    if let Some(system) = &opts.system {
        request["system"] = json!(system);
    }
    if let Some(effort) = &opts.effort {
        request["effort"] = json!(effort);
    }
    if let Some(schema) = &opts.json_schema {
        request["jsonSchema"] = schema.clone();
    }
    request
}

async fn ask_with_cli(
    s: &Server,
    schedule: &Value,
    prompt: &str,
    opts: &AskOptions,
    claude_cli: &std::path::Path,
) -> Value {
    if schedule["provider_id"].as_str() == Some("mock") {
        let snippet = String::from_utf16_lossy(&prompt.encode_utf16().take(80).collect::<Vec<u16>>());
        let mut out = json!({"ok":true,"text":format!("Mock answer: {snippet}"),"costUsd":0.0});
        if opts.json_schema.is_some() {
            out["json"] = json!({});
        }
        return out;
    }
    let timeout_ms = opts.timeout_ms.unwrap_or(ASK_DEFAULT_TIMEOUT_MS);
    let cwd = s.home.join("one-shot");
    if let Err(e) = std::fs::create_dir_all(&cwd) {
        return json!({"ok":false,"text":"","error":e.to_string()});
    }
    let account = match crate::accounts::claude_one_shot_login(s.clone()).await {
        Ok(picked) => picked,
        Err(e) => return json!({"ok":false,"text":"","error":e}),
    };
    let login = crate::accounts::CliLogin {
        token: account.as_ref().map(|(_, token)| token.clone()),
        ..Default::default()
    };
    let request = ask_request(prompt, opts, timeout_ms);
    match crate::claude::extension_completion(claude_cli, &cwd, &login, &request).await {
        Ok(answer) => {
            if let Some((account_id, _)) = account {
                crate::accounts::record_claude_success(s.clone(), account_id).await;
            }
            let text = answer["text"].as_str().unwrap_or("").to_owned();
            let cost_usd = answer["costUsd"].as_f64().unwrap_or(0.0);
            // A script that asked for a shape gets that shape or an error, never prose to parse itself.
            if opts.json_schema.is_some() && answer.get("json").is_none() {
                return json!({"ok":false,"text":text,"error":"Claude did not answer in the requested JSON shape","costUsd":cost_usd});
            }
            let mut out = json!({"ok":true,"text":text,"costUsd":cost_usd});
            if let Some(j) = answer.get("json") {
                out["json"] = j.clone();
            }
            out
        }
        Err(e) => {
            let timed_out = e.kind() == std::io::ErrorKind::TimedOut
                || e.to_string().contains("deadline has elapsed");
            let mut out = json!({"ok":false,"text":"","error":e.to_string()});
            if timed_out {
                out["timedOut"] = json!(true);
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mock_schedule_answers_without_spawning_cli() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let schedule = json!({"id": 1, "provider_id": "mock"});
        let long_prompt = "x".repeat(120);
        let ans = ask_with_cli(
            &server,
            &schedule,
            &long_prompt,
            &AskOptions::default(),
            std::path::Path::new("/nonexistent-claude"),
        )
        .await;
        assert_eq!(ans["ok"], true);
        assert_eq!(ans["text"], format!("Mock answer: {}", "x".repeat(80)));
        assert_eq!(ans["costUsd"], 0.0);
        assert!(ans.get("json").is_none());

        let with_schema = ask_with_cli(
            &server,
            &schedule,
            "classify this",
            &AskOptions {
                json_schema: Some(json!({"type": "object"})),
                ..Default::default()
            },
            std::path::Path::new("/nonexistent-claude"),
        )
        .await;
        assert_eq!(with_schema["ok"], true);
        assert_eq!(with_schema["json"], json!({}));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_schedule_falls_back_to_claude_passing_effort_and_cost_usd() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let args_log = dir.path().join("claude-args.json");
        let fake_claude = dir.path().join("fake-claude.py");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys, time
with open({args_log:?}, "w", encoding="utf-8") as f:
    json.dump(sys.argv[1:], f)
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    t = msg.get("type")
    if t == "control_request":
        print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": msg["request_id"], "response": {{}}}}}}), flush=True)
    elif t == "user":
        content = msg["message"]["content"]
        if content == "SLEEP":
            time.sleep(5)
        elif content == "NO_SHAPE":
            print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "result": "plain prose", "total_cost_usd": 0.0125, "usage": {{"input_tokens": 10, "output_tokens": 5}}}}), flush=True)
        else:
            print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "result": "ok answer", "structured_output": {{"kind": "bug"}}, "total_cost_usd": 0.0375, "usage": {{"input_tokens": 20, "output_tokens": 8}}}}), flush=True)
        break
"#
        );
        std::fs::write(&fake_claude, script).unwrap();
        let mut perms = std::fs::metadata(&fake_claude).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_claude, perms).unwrap();

        // 1. A Codex schedule routes ctx.ai.ask through Claude with effort, schema, and costUsd.
        let codex_schedule = json!({"id": 7, "provider_id": "codex"});
        let opts = AskOptions {
            model: Some("sonnet".into()),
            system: Some("be brief".into()),
            effort: Some("high".into()),
            json_schema: Some(json!({"type": "object", "properties": {"kind": {"type": "string"}}})),
            timeout_ms: Some(10_000),
        };
        let res = ask_with_cli(&server, &codex_schedule, "triage this", &opts, &fake_claude).await;
        assert_eq!(res["ok"], true, "{res}");
        assert_eq!(res["text"], "ok answer");
        assert_eq!(res["json"], json!({"kind": "bug"}));
        assert_eq!(res["costUsd"], 0.0375);

        let argv: Vec<String> = serde_json::from_str(&std::fs::read_to_string(&args_log).unwrap()).unwrap();
        let flag = |name: &str| {
            argv.windows(2)
                .find(|w| w[0] == name)
                .map(|w| w[1].clone())
        };
        assert_eq!(flag("--model").as_deref(), Some("sonnet"));
        assert_eq!(flag("--effort").as_deref(), Some("high"));
        assert_eq!(flag("--system-prompt").as_deref(), Some("be brief"));
        assert!(flag("--json-schema").is_some(), "expected --json-schema in {argv:?}");

        // 2. Missing structured output when jsonSchema was requested -> ok: false with costUsd preserved.
        let bad_shape = ask_with_cli(&server, &codex_schedule, "NO_SHAPE", &opts, &fake_claude).await;
        assert_eq!(bad_shape["ok"], false);
        assert_eq!(bad_shape["text"], "plain prose");
        assert_eq!(bad_shape["error"], "Claude did not answer in the requested JSON shape");
        assert_eq!(bad_shape["costUsd"], 0.0125);

        // 3. Timeout marks timedOut: true.
        let timed = ask_with_cli(
            &server,
            &codex_schedule,
            "SLEEP",
            &AskOptions {
                timeout_ms: Some(150),
                ..Default::default()
            },
            &fake_claude,
        )
        .await;
        assert_eq!(timed["ok"], false);
        assert_eq!(timed["timedOut"], true, "{timed}");
    }

    /// TS `scheduleAsk` sends `systemPrompt` only when the script gives one; the SDK host then passes none (and the
    /// SDK sends the CLI an empty one, as the spawned CLI's `--system-prompt ""`).
    #[test]
    fn ask_sends_a_system_prompt_only_when_the_script_gives_one() {
        let none = ask_request("q", &AskOptions::default(), 1000);
        assert!(none.get("system").is_none(), "{none}");
        let given = ask_request("q", &AskOptions { system: Some("be brief".into()), ..Default::default() }, 1000);
        assert_eq!(given["system"], "be brief");
        assert_eq!(given["model"], "haiku");
        assert_eq!(given["timeoutMs"], 1000);
    }
}
