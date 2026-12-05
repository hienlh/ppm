//! One run of a prompt schedule (`scheduler-prompt-run.ts`, `scheduler-runner.ts`): the schedule's own
//! chat, the prompt run through its configured provider (`claude`, `codex`, `mock`, `cursor`, or
//! `antigravity`) in the project folder, and the row that records it.
//! Remaining gaps: the CLI's own context window (`cliContextWindow`: only the model's window from the
//! result's `modelUsage` is used).
use super::providers::{
    self, check_provider_available, insert_provider_session, lookup_existing_session, ProviderClis,
};
use crate::{accounts::CliLogin, api, claude::Connection, Server};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{ffi::OsStr, path::Path, time::Duration};

/// `BoundedBuffer`: the first and last 16 KiB of what a run said, the middle dropped.
#[derive(Default)]
pub struct Buffer {
    head: String,
    tail: String,
    dropped: usize,
}
const CAP: usize = 16 * 1024;
impl Buffer {
    pub fn append(&mut self, chunk: &str) {
        let mut chunk = chunk.to_owned();
        if self.head.chars().count() < CAP {
            let room = CAP - self.head.chars().count();
            let taken: String = chunk.chars().take(room).collect();
            chunk = chunk.chars().skip(room).collect();
            self.head.push_str(&taken);
        }
        if chunk.is_empty() {
            return;
        }
        self.tail.push_str(&chunk);
        let n = self.tail.chars().count();
        if n > CAP {
            self.dropped += n - CAP;
            self.tail = self.tail.chars().skip(n - CAP).collect();
        }
    }
    pub fn text(&self) -> String {
        if self.tail.is_empty() {
            return self.head.clone();
        }
        let marker = if self.dropped > 0 { format!("\n... [truncated {} bytes] ...\n", self.dropped) } else { String::new() };
        format!("{}{marker}{}", self.head, self.tail)
    }
}

pub(super) struct Outcome {
    pub(super) error: Option<String>,
    pub(super) output: String,
    pub(super) cost: Option<f64>,
    pub(super) context_pct: Option<f64>,
    pub(super) resolved_session_id: Option<String>,
}

pub(super) struct SessionTarget {
    pub(super) session_id: String,
    pub(super) in_chat_sessions: bool,
    pub(super) project_name: Option<String>,
    pub(super) provider_id_on_disk: Option<String>,
    pub(super) resume: bool,
}

/// A run past this share of its context window moves the schedule to a fresh chat for its next run.
const ROTATION_THRESHOLD: f64 = 80.0;

/// `messageContextTokens`: a call's input side, cache reads and writes included; zero is no figure.
fn context_tokens(usage: &Value) -> Option<f64> {
    let n = |k: &str| usage[k].as_f64().filter(|v| v.is_finite()).unwrap_or(0.0);
    let total = n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens");
    (total > 0.0).then_some(total)
}

/// `contextWindowOf`: the window `modelUsage` reports for the model, else the largest one reported.
fn context_window(model_usage: &Value, model: Option<&str>) -> f64 {
    let entries: Vec<(&String, f64)> = model_usage
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(id, u)| u["contextWindow"].as_f64().filter(|w| *w > 0.0).map(|w| (id, w)))
        .collect();
    let mine = model.and_then(|m| entries.iter().find(|(id, _)| id.as_str() == m).or_else(|| entries.iter().find(|(id, _)| id.starts_with(m))));
    mine.map(|(_, w)| *w).unwrap_or_else(|| entries.iter().fold(0.0, |max, (_, w)| f64::max(max, *w)))
}

fn codex_context_pct(params: &Value) -> Option<f64> {
    let usage = &params["tokenUsage"];
    let tokens = usage["last"]["inputTokens"]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)?;
    let window = usage["modelContextWindow"]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)?;
    Some((tokens / window * 100.0).round().min(100.0))
}

pub async fn execute(s: &Server, schedule: &Value, run_id: i64) {
    let clis = ProviderClis::live(s);
    execute_with_provider_clis(s, schedule, run_id, &clis).await;
}

#[cfg(all(test, unix))]
async fn execute_with_clis(
    s: &Server,
    schedule: &Value,
    run_id: i64,
    claude_cli: &OsStr,
    codex_cli: &OsStr,
) {
    let clis = ProviderClis {
        claude: claude_cli.to_os_string(),
        codex: codex_cli.to_os_string(),
        cursor: None,
        agy: None,
        agy_available: false,
    };
    execute_with_provider_clis(s, schedule, run_id, &clis).await;
}

async fn execute_with_provider_clis(
    s: &Server,
    schedule: &Value,
    run_id: i64,
    clis: &ProviderClis,
) {
    let started = std::time::Instant::now();
    let id = schedule["id"].as_i64().unwrap_or(0);
    let outcome = match session_for(s, schedule, run_id, clis).await {
        Ok(target) => drive_with_clis(s, schedule, run_id, &target, clis).await,
        Err(e) => Err(e),
    };
    let (status, output, cost, error, pct, resolved_sid) = match outcome {
        Ok(o) => (
            if o.error.is_some() { "error" } else { "done" },
            o.output,
            o.cost,
            o.error,
            o.context_pct,
            o.resolved_session_id,
        ),
        Err(e) => ("error", String::new(), None, Some(e), None, None),
    };
    eprintln!("Schedule {id} run {run_id} {status} in {}ms{}", started.elapsed().as_millis(), error.as_deref().map(|e| format!(": {}", e.chars().take(300).collect::<String>())).unwrap_or_default());
    let mut notify_schedule = schedule.clone();
    if let Some(sid) = resolved_sid {
        notify_schedule["session_id"] = json!(sid);
    }
    super::notify::run_finished(s, &notify_schedule, status, &output, error.as_deref(), cost);
    let fields = (status.to_owned(), output, cost, error);
    let schedule = schedule.clone();
    let saved = api::db(s.clone(), move |db| {
        // After the run, never during it: one task is not split across chats; the next run resumes the new one.
        let rotated = match pct.filter(|p| *p > ROTATION_THRESHOLD) {
            Some(_) => rotate(db, &schedule),
            None => None,
        };
        db.execute(
            "UPDATE schedule_runs SET status=?, output_truncated=?, context_window_pct=?, cost_usd=?, error=?, rotated_to_session_id=?, ended_at=? WHERE id=?",
            rusqlite::params![fields.0, (!fields.1.is_empty()).then_some(fields.1), pct, fields.2, fields.3, rotated, super::store::iso_now(), run_id],
        )?;
        Ok(())
    })
    .await;
    if let Err(e) = saved {
        eprintln!("Schedule {id} run {run_id} could not be recorded: {}", e.1);
    }
}

/// A fresh chat in the schedule's project, named for it, which the schedule moves to. A failure is
/// logged and leaves the schedule on its current chat, as the reference does.
fn rotate(db: &rusqlite::Connection, schedule: &Value) -> Option<String> {
    let id = schedule["id"].as_i64().unwrap_or(0);
    let provider = schedule["provider_id"].as_str().unwrap_or("claude");
    let key = super::view::folder_key(schedule["project_path"].as_str().unwrap_or(""));
    let made = (|| -> rusqlite::Result<Option<String>> {
        let mut st = db.prepare("SELECT name,path FROM projects")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let Some((project, _)) = rows.into_iter().find(|(_, p)| super::view::folder_key(p) == key) else { return Ok(None) };
        let tx = db.unchecked_transaction()?;
        let (session, _) = insert_provider_session(&tx, &project, &format!("Schedule: {}", schedule["name"].as_str().unwrap_or("")), provider)?;
        tx.execute("UPDATE schedules SET session_id=?, updated_at=datetime('now') WHERE id=?", rusqlite::params![session, id])?;
        tx.commit()?;
        Ok(Some(session))
    })();
    match made {
        Ok(session) => session,
        Err(e) => {
            eprintln!("session rotation failed for {id}: {e}");
            None
        }
    }
}

/// `ensureScheduleSession`: the schedule's own chat, or a new one named for it. Answers the chat's
/// id and whether the CLI already holds a conversation under it.
async fn session_for(
    s: &Server,
    schedule: &Value,
    run_id: i64,
    clis: &ProviderClis,
) -> Result<SessionTarget, String> {
    let provider = schedule["provider_id"].as_str().unwrap_or("claude");
    check_provider_available(provider, clis)?;
    let schedule = schedule.clone();
    api::db(s.clone(), move |db| {
        let id = schedule["id"].as_i64().unwrap_or(0);
        let provider = schedule["provider_id"].as_str().unwrap_or("claude");
        let codex = provider == "codex";
        let path = schedule["project_path"].as_str().unwrap_or("");
        let key = super::view::folder_key(path);
        let project: Option<String> = {
            let mut st = db.prepare("SELECT name,path FROM projects")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().find(|(_, p)| super::view::folder_key(p) == key).map(|(n, _)| n)
        };
        if let Some(existing) = schedule["session_id"].as_str() {
            if let Some(mut target) = lookup_existing_session(db, provider, existing, project.is_some(), path)? {
                target.project_name = project;
                return Ok(target);
            }
            eprintln!("Schedule {id}: chat {existing} is gone; created a new one");
        }
        let (session, in_chat_sessions) = match &project {
            Some(name) => {
                let tx = db.unchecked_transaction()?;
                let (session, _) = insert_provider_session(&tx, name, &format!("Schedule: {}", schedule["name"].as_str().unwrap_or("")), provider)?;
                tx.commit()?;
                (session, true)
            }
            None => (uuid::Uuid::new_v4().to_string(), false),
        };
        // For an unregistered Codex folder, wait until thread/start returns a real thread id
        // before saving schedules.session_id, so a failed startup never leaves a bogus resume id.
        if !codex || in_chat_sessions {
            db.execute("UPDATE schedules SET session_id=?, updated_at=datetime('now') WHERE id=?", rusqlite::params![session, id])?;
            db.execute("UPDATE schedule_runs SET session_id=? WHERE id=?", rusqlite::params![session, run_id])?;
        }
        Ok(SessionTarget {
            session_id: session,
            in_chat_sessions,
            project_name: project,
            provider_id_on_disk: None,
            resume: false,
        })
    })
    .await
    .map_err(|e| e.1)
}

/// `runScheduleOnce`: send the prompt, read the answer to its end, enforce the wall-clock timeout.
async fn drive_with_clis(
    s: &Server,
    schedule: &Value,
    run_id: i64,
    target: &SessionTarget,
    clis: &ProviderClis,
) -> Result<Outcome, String> {
    let provider = schedule["provider_id"].as_str().unwrap_or("claude");
    match provider {
        "claude" => drive_claude(s, schedule, &target.session_id, target.resume, &clis.claude).await,
        "codex" => drive_codex(s, schedule, run_id, target, &clis.codex).await,
        "mock" => providers::drive_mock(schedule, target).await,
        "cursor" => {
            let exe = clis
                .cursor
                .as_deref()
                .ok_or_else(|| "Provider \"cursor\" not found".to_owned())?;
            providers::drive_cursor(s, schedule, run_id, target, exe).await
        }
        "antigravity" => {
            providers::drive_antigravity(s, schedule, run_id, target, clis.agy.as_deref()).await
        }
        other => Err(format!("Provider \"{other}\" not found")),
    }
}

/// A Claude schedule run's CLI arguments. TS sends the run through the Claude provider, so it loads `user` and `project`
/// settings only, never the project's `settings.local.json` (`CLAUDE_SETTING_SOURCES`).
fn claude_args(schedule: &Value, session: &str, resume: bool) -> Vec<String> {
    let mut args: Vec<String> = vec![
        if resume { "--resume" } else { "--session-id" }.into(),
        session.into(),
        "--permission-mode".into(),
        schedule["permission_mode"].as_str().unwrap_or("bypassPermissions").into(),
    ];
    args.extend(crate::chat::claude_spawn::settings_scope_args(false, false).iter().map(|a| (*a).to_owned()));
    if let Some(turns) = schedule["max_turns"].as_i64() {
        args.extend(["--max-turns".into(), turns.to_string()]);
    }
    args
}

#[cfg(test)]
mod claude_args_tests {
    /// Victor M1, schedules: a Claude schedule run never loads the project's `settings.local.json`.
    #[test]
    fn a_claude_schedule_run_loads_user_and_project_settings_only() {
        for (schedule, resume) in [(serde_json::json!({}), false), (serde_json::json!({"permission_mode": "plan", "max_turns": 3}), true)] {
            let args = super::claude_args(&schedule, "s1", resume);
            let at = args.iter().position(|a| a == "--setting-sources").expect("--setting-sources is passed");
            assert_eq!(args[at + 1], "user,project");
            assert!(!args.iter().any(|a| a == "--strict-mcp-config"));
        }
    }
}

async fn drive_claude(
    s: &Server,
    schedule: &Value,
    session: &str,
    resume: bool,
    cli: &OsStr,
) -> Result<Outcome, String> {
    let cwd = Path::new(schedule["project_path"].as_str().unwrap_or(""));
    if !cwd.is_dir() {
        return Err(format!("Project folder not found: {}", cwd.display()));
    }
    let args = claude_args(schedule, session, resume);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut claude_env = s.chat_child_env("");
    claude_env.push(("CLAUDE_CODE_ENTRYPOINT", "ppm".to_owned()));
    let mut conn = Connection::spawn_with_env(cli.as_ref(), cwd, &CliLogin::default(), &refs, false, &claude_env).map_err(|e| e.to_string())?;
    conn.initialize().await.map_err(|e| e.to_string())?;
    if !resume {
        let id = session.to_owned();
        let fallback_title = format!("Schedule: {}", schedule["name"].as_str().unwrap_or(""));
        if let Err(e) = api::db(s.clone(), move |db| {
            let tx = db.transaction()?;
            tx.execute("INSERT OR IGNORE INTO claude_started_sessions(id) SELECT id FROM chat_sessions WHERE id=?", [&id])?;
            // Match TS `ClaudeAgentSdkProvider.sendMessage` (`claude-agent-sdk.ts:1317-1318`) and
            // `chat/socket.rs`: persist the opening `"Schedule: <name>"` title into `session_titles`
            // on the first turn so transcript `firstPrompt` never overrides it (a user rename wins
            // via `INSERT OR IGNORE`). Both writes commit atomically so a title-write failure rolls
            // back the started marker and propagates before sending the prompt.
            let title = tx
                .query_row("SELECT title FROM chat_sessions WHERE id=?", [&id], |r| r.get::<_, String>(0))
                .optional()?
                .unwrap_or(fallback_title);
            if !title.trim_matches(crate::chat::sessions::is_ecmascript_whitespace).is_empty()
                && title != "New Chat"
            {
                tx.execute(
                    "INSERT OR IGNORE INTO session_titles(session_id,title) VALUES(?,?)",
                    rusqlite::params![&id, title],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
        {
            let _ = conn.cancel().await;
            return Err(e.1);
        }
    }
    let timeout_ms = schedule["timeout_ms"].as_u64().unwrap_or(1_800_000);
    let prompt = schedule["prompt"].as_str().unwrap_or("");
    let mut buffer = Buffer::default();
    let mut result: Option<Value> = None;
    // The last top-level call's input side and model: what the window figure is taken from.
    let mut last_context: Option<(f64, Option<String>)> = None;
    let drove = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
        conn.send(&json!({"type":"user","session_id":"","parent_tool_use_id":null,"message":{"role":"user","content":prompt}})).await?;
        loop {
            let f = conn.receive().await?;
            match f["type"].as_str() {
                Some("assistant") => {
                    if f["parent_tool_use_id"].is_null() {
                        if let Some(tokens) = context_tokens(&f["message"]["usage"]) {
                            last_context = Some((tokens, f["message"]["model"].as_str().map(str::to_owned)));
                        }
                    }
                    for block in f["message"]["content"].as_array().into_iter().flatten() {
                        if let Some(t) = block["text"].as_str().filter(|_| block["type"] == "text") {
                            buffer.append(t);
                        }
                    }
                }
                Some("control_request") => {
                    conn.send(&json!({"type":"control_response","response":{"subtype":"error","request_id":f["request_id"],"error":"Unsupported schedule control request"}})).await?;
                }
                Some("result") => {
                    result = Some(f);
                    return Ok::<(), std::io::Error>(());
                }
                _ => {}
            }
        }
    })
    .await;
    let mut errors: Vec<String> = Vec::new();
    match drove {
        Ok(Ok(())) => {
            let _ = conn.finish().await;
        }
        Ok(Err(e)) => {
            errors.push(e.to_string());
            let _ = conn.cancel().await;
        }
        Err(_) => {
            errors.push(format!("Timed out after {timeout_ms}ms (aborted)"));
            let _ = conn.cancel().await;
        }
    }
    let (mut cost, mut subtype, mut is_error, mut text, mut context_pct) = (None, None, false, String::new(), None);
    if let Some(r) = &result {
        cost = r["total_cost_usd"].as_f64();
        subtype = r["subtype"].as_str().map(str::to_owned);
        is_error = r["is_error"] == true;
        text = r["result"].as_str().unwrap_or("").to_owned();
        let usage = if r["modelUsage"].is_null() { &r["model_usage"] } else { &r["modelUsage"] };
        if let Some((tokens, model)) = &last_context {
            let window = context_window(usage, model.as_deref());
            if window > 0.0 {
                context_pct = Some((tokens / window * 100.0).round().min(100.0));
            }
        }
    }
    let failed = !errors.is_empty() || subtype.as_deref().is_some_and(|t| t != "success") || is_error;
    let error = failed.then(|| {
        if !errors.is_empty() {
            errors.join("\n")
        } else if is_error && !text.is_empty() {
            text
        } else {
            format!("result: {}", subtype.unwrap_or_default())
        }
    });
    Ok(Outcome {
        error,
        output: buffer.text(),
        cost,
        context_pct,
        resolved_session_id: Some(session.to_owned()),
    })
}

async fn drive_codex(
    s: &Server,
    schedule: &Value,
    run_id: i64,
    target: &SessionTarget,
    cli: &OsStr,
) -> Result<Outcome, String> {
    let cwd = Path::new(schedule["project_path"].as_str().unwrap_or(""));
    if !cwd.is_dir() {
        return Err(format!("Project folder not found: {}", cwd.display()));
    }
    let timeout_ms = schedule["timeout_ms"].as_u64().unwrap_or(1_800_000);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let prompt = schedule["prompt"].as_str().unwrap_or("");

    let mut rpc: Option<crate::codex::Client> = None;
    let mut canonical: Option<String> = None;
    let mut buffer = Buffer::default();
    let mut errors: Vec<String> = Vec::new();
    let mut context_pct: Option<f64> = None;
    let mut turn_id = String::new();
    let mut saw_delta = false;

    let drove = tokio::time::timeout_at(deadline, async {
        let (codex_model, codex_effort) = api::db(s.clone(), |db| {
            let raw: Option<String> = db
                .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
                .optional()?;
            let ai: Value = raw
                .as_deref()
                .and_then(|v| serde_json::from_str::<Value>(v).ok())
                .unwrap_or_else(|| json!({}));
            let model = ai["providers"]["codex"]["model"]
                .as_str()
                .map(str::trim)
                .filter(|m| !m.is_empty() && !m.to_ascii_lowercase().starts_with("claude"))
                .map(str::to_owned);
            let effort = ai["providers"]["codex"]["effort"]
                .as_str()
                .map(str::trim)
                .filter(|e| !e.is_empty())
                .map(str::to_owned);
            Ok((model, effort))
        })
        .await
        .map_err(|e| e.1)?;

        let mut params = crate::codex::permission(
            schedule.get("permission_mode").filter(|v| !v.is_null()),
            None,
            false,
            crate::chat::smart::limits_in_bypass(s),
        )
        .map_err(|e| e.1)?;

        let account = crate::accounts::session_login(s.clone(), target.session_id.clone(), "codex")
            .await
            .map_err(|e| e.1)?;
        let home = account.as_ref().map(|(_, home)| home.clone());
        if let (Some(dir), Some(thread_id)) = (&home, &target.provider_id_on_disk) {
            let (server, dir, cwd_buf, tid) = (
                s.clone(),
                std::path::PathBuf::from(dir),
                cwd.to_path_buf(),
                thread_id.clone(),
            );
            tokio::task::spawn_blocking(move || crate::chat::rollout::localize(&server, &dir, &cwd_buf, &tid))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
        }

        let codex_env = s.chat_child_env("");
        let client = crate::codex::Client::open_with_cli_env(
            cli,
            cwd,
            home.as_deref().map(Path::new),
            None,
            None,
            None,
            None,
            None,
            &codex_env,
        )
        .await
        .map_err(|e| e.to_string())?;
        let rpc = rpc.insert(client);

        // The scheduled prompt reaches the provider's ordinary MCP plan in the reference
        // (scheduler-runner.ts → chatService; a schedule's chat is never the Assistant's): the user's
        // own servers ask, so each call reaches the decline below, and a config Codex cannot report
        // refuses the run before any thread opens.
        crate::chat::codex_mcp_approval::plan_prompts(rpc, cwd, &mut params)
            .await
            .map_err(|refused| refused.refusal())?;

        params["cwd"] = json!(cwd);
        if let Some(ref model) = codex_model {
            params["model"] = json!(model);
        }
        let method = if let Some(ref thread_id) = target.provider_id_on_disk {
            params["threadId"] = json!(thread_id);
            "thread/resume"
        } else {
            "thread/start"
        };
        let response = rpc.request(method, params).await.map_err(|e| e.to_string())?;
        let thread = response["thread"]["id"]
            .as_str()
            .ok_or_else(|| "Codex returned no thread id".to_owned())?
            .to_owned();
        canonical = Some(thread.clone());
        if target.provider_id_on_disk.is_none() {
            let sched_id = schedule["id"].as_i64().unwrap_or(0);
            let chat_id = target.session_id.clone();
            let in_chat_sessions = target.in_chat_sessions;
            let mapped_thread = thread.clone();
            api::db(s.clone(), move |db| {
                let tx = db.transaction()?;
                if in_chat_sessions {
                    tx.execute(
                        "INSERT INTO codex_sessions(id, thread_id) VALUES (?1, ?2)
                         ON CONFLICT(id) DO UPDATE SET thread_id=excluded.thread_id",
                        rusqlite::params![chat_id, mapped_thread],
                    )?;
                }
                tx.execute(
                    "UPDATE schedules SET session_id=?2, updated_at=datetime('now') WHERE id=?1",
                    rusqlite::params![sched_id, mapped_thread],
                )?;
                tx.execute(
                    "UPDATE schedule_runs SET session_id=?2 WHERE id=?1",
                    rusqlite::params![run_id, mapped_thread],
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(|e| e.1)?;
        }

        let mut turn_params = json!({
            "threadId": thread,
            "input": [{"type": "text", "text": prompt, "text_elements": []}],
        });
        if let Some(ref model) = codex_model {
            turn_params["model"] = json!(model);
        }
        if let Some(ref effort) = codex_effort {
            turn_params["effort"] = json!(effort);
        }

        let start = rpc
            .request("turn/start", turn_params)
            .await
            .map_err(|e| e.to_string())?;
        turn_id = start["turn"]["id"].as_str().unwrap_or("").to_owned();
        loop {
            let f = rpc.read().await.map_err(|e| e.to_string())?;
            let p = &f["params"];
            if f.get("id").is_some() {
                let req_method = f["method"].as_str().unwrap_or("");
                match req_method {
                    "execCommandApproval" | "applyPatchApproval" => {
                        rpc.send(&json!({"id": f["id"], "result": {"decision": "denied"}}))
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                        rpc.send(&json!({"id": f["id"], "result": {"decision": "decline"}}))
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    "mcpServer/elicitation/request" | "item/tool/requestUserInput"
                        if crate::chat::codex_mcp_approval::codex_mcp_approval(req_method, p).is_some() =>
                    {
                        let approval = crate::chat::codex_mcp_approval::codex_mcp_approval(req_method, p)
                            .expect("checked by the guard");
                        rpc.send(&json!({"id": f["id"], "result": approval.response(false, false)}))
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    _ => {
                        rpc.send(&json!({
                            "id": f["id"],
                            "error": {"code": -32601, "message": "Unsupported schedule approval request"}
                        }))
                        .await
                        .map_err(|e| e.to_string())?;
                    }
                }
                continue;
            }
            if p["threadId"].as_str().is_some_and(|tid| tid != thread) {
                continue;
            }
            match f["method"].as_str() {
                Some("item/agentMessage/delta") => {
                    if let Some(delta) = p["delta"].as_str() {
                        buffer.append(delta);
                        saw_delta = true;
                    }
                }
                Some("item/completed") if p["item"]["type"] == "agentMessage" => {
                    if !saw_delta {
                        if let Some(text) = p["item"]["text"].as_str() {
                            buffer.append(text);
                        }
                    }
                    saw_delta = false;
                }
                Some("thread/tokenUsage/updated") => {
                    if let Some(pct) = codex_context_pct(p) {
                        context_pct = Some(pct);
                    }
                }
                Some("error") => {
                    if p["willRetry"] != true {
                        let msg = p["error"]["message"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Codex request failed");
                        errors.push(msg.to_owned());
                    }
                }
                Some("turn/completed") => {
                    let status = p["turn"]["status"].as_str().unwrap_or("completed");
                    if let Some(err) = p["turn"]["error"]["message"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                    {
                        errors.push(err.to_owned());
                    } else if status != "completed" {
                        errors.push(format!("result: {status}"));
                    }
                    return Ok::<(), String>(());
                }
                _ => {}
            }
        }
    })
    .await;

    match drove {
        Ok(Ok(())) => {}
        Ok(Err(e)) => errors.push(e),
        Err(_) => {
            errors.push(format!("Timed out after {timeout_ms}ms (aborted)"));
            if let Some(mut client) = rpc.take() {
                if !turn_id.is_empty() {
                    if let Some(ref tid) = canonical {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            client.request("turn/interrupt", json!({"threadId": tid, "turnId": turn_id})),
                        )
                        .await;
                    }
                }
                client.close().await;
            }
        }
    }
    if let Some(client) = rpc.take() {
        client.close().await;
    }

    let error = (!errors.is_empty()).then(|| errors.join("\n"));
    Ok(Outcome {
        error,
        output: buffer.text(),
        cost: None,
        context_pct,
        resolved_session_id: canonical,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_tokens_sums_the_input_side_and_rejects_zero() {
        assert_eq!(context_tokens(&json!({"input_tokens":10,"cache_read_input_tokens":200,"cache_creation_input_tokens":5,"output_tokens":99})), Some(215.0));
        assert_eq!(context_tokens(&json!({"output_tokens":99})), None);
        assert_eq!(context_tokens(&Value::Null), None);
    }

    #[test]
    fn context_window_prefers_the_model_then_the_largest() {
        let usage = json!({"claude-a":{"contextWindow":200000},"claude-b-1":{"contextWindow":1000000},"none":{}});
        assert_eq!(context_window(&usage, Some("claude-a")), 200000.0);
        assert_eq!(context_window(&usage, Some("claude-b")), 1000000.0);
        assert_eq!(context_window(&usage, Some("other")), 1000000.0);
        assert_eq!(context_window(&Value::Null, Some("claude-a")), 0.0);
    }

    #[test]
    fn codex_context_pct_computes_and_clamps() {
        assert_eq!(
            codex_context_pct(&json!({"tokenUsage":{"last":{"inputTokens":250},"modelContextWindow":1000}})),
            Some(25.0)
        );
        assert_eq!(
            codex_context_pct(&json!({"tokenUsage":{"last":{"inputTokens":1500},"modelContextWindow":1000}})),
            Some(100.0)
        );
        assert_eq!(
            codex_context_pct(&json!({"tokenUsage":{"last":{"inputTokens":0},"modelContextWindow":1000}})),
            None
        );
        assert_eq!(
            codex_context_pct(&json!({"tokenUsage":{"last":{"inputTokens":100},"modelContextWindow":0}})),
            None
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_prompt_schedule_starts_resumes_rotates_and_handles_errors_and_timeouts() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        let server = crate::test_server(&home);
        let sched_id: i64 = {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('sched-proj',?,0)",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)",
                [json!({
                    "default_provider": "codex",
                    "providers": { "codex": { "model": "gpt-sched-test", "effort": "medium" } }
                })
                .to_string()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind)
                 VALUES('Nightly Codex','0 9 * * *','codex',?,'FIRST','bypassPermissions',10000,1,'prompt')",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.last_insert_rowid()
        };

        let rpc_log = dir.path().join("codex-sched.jsonl");
        let fake_codex = dir.path().join("fake-codex-sched.py");
        let thread_seq = dir.path().join("thread-seq.txt");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys, time, os
log_path = {rpc_log:?}
seq_path = {thread_seq:?}
def next_thread():
    n = 0
    if os.path.exists(seq_path):
        n = int(open(seq_path).read().strip() or "0")
    n += 1
    with open(seq_path, "w") as f:
        f.write(str(n))
    return f"codex-thr-{{n}}"

cur_thread = None
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        print(json.dumps({{"id": mid, "result": {{}}}}), flush=True)
    elif method == "thread/start":
        cur_thread = next_thread()
        print(json.dumps({{"id": mid, "result": {{"thread": {{"id": cur_thread}}}}}}), flush=True)
    elif method == "thread/resume":
        cur_thread = msg["params"]["threadId"]
        print(json.dumps({{"id": mid, "result": {{"thread": {{"id": cur_thread}}}}}}), flush=True)
    elif method == "turn/start":
        prompt = msg["params"]["input"][0]["text"]
        tid = msg["params"]["threadId"]
        print(json.dumps({{"id": mid, "result": {{"turn": {{"id": "turn-1"}}}}}}), flush=True)
        if prompt == "FIRST":
            print(json.dumps({{"method": "item/agentMessage/delta", "params": {{"threadId": tid, "delta": "Hello "}}}}), flush=True)
            print(json.dumps({{"method": "item/agentMessage/delta", "params": {{"threadId": tid, "delta": "Codex!"}}}}), flush=True)
            print(json.dumps({{"method": "item/completed", "params": {{"threadId": tid, "item": {{"type": "agentMessage", "text": "Hello Codex!"}}}}}}), flush=True)
            print(json.dumps({{"method": "thread/tokenUsage/updated", "params": {{"threadId": tid, "tokenUsage": {{"last": {{"inputTokens": 250}}, "modelContextWindow": 1000}}}}}}), flush=True)
            print(json.dumps({{"method": "turn/completed", "params": {{"threadId": tid, "turn": {{"status": "completed"}}}}}}), flush=True)
        elif prompt == "ROTATE":
            print(json.dumps({{"method": "item/completed", "params": {{"threadId": tid, "item": {{"type": "agentMessage", "text": "Nearly full"}}}}}}), flush=True)
            print(json.dumps({{"method": "thread/tokenUsage/updated", "params": {{"threadId": tid, "tokenUsage": {{"last": {{"inputTokens": 850}}, "modelContextWindow": 1000}}}}}}), flush=True)
            print(json.dumps({{"method": "turn/completed", "params": {{"threadId": tid, "turn": {{"status": "completed"}}}}}}), flush=True)
        elif prompt == "AFTER_ROTATE":
            print(json.dumps({{"method": "item/agentMessage/delta", "params": {{"threadId": tid, "delta": "Fresh thread"}}}}), flush=True)
            print(json.dumps({{"method": "turn/completed", "params": {{"threadId": tid, "turn": {{"status": "completed"}}}}}}), flush=True)
        elif prompt == "FAIL":
            print(json.dumps({{"method": "turn/completed", "params": {{"threadId": tid, "turn": {{"status": "failed", "error": {{"message": "quota blown"}}}}}}}}), flush=True)
        elif prompt == "SLEEP":
            # Wait until turn/interrupt arrives or stdin closes
            continue
    elif method == "turn/interrupt":
        print(json.dumps({{"id": mid, "result": {{}}}}), flush=True)
        break
"#
        );
        std::fs::write(&fake_codex, script).unwrap();
        let mut perms = std::fs::metadata(&fake_codex).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_codex, perms).unwrap();

        let run_once = |prompt: &str, timeout_ms: i64| {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "UPDATE schedules SET prompt=?1, timeout_ms=?2 WHERE id=?3",
                rusqlite::params![prompt, timeout_ms, sched_id],
            )
            .unwrap();
            let sched = super::super::store::get(&db, sched_id).unwrap().unwrap();
            db.execute(
                "INSERT INTO schedule_runs(schedule_id, status, session_id, started_at) VALUES(?1, 'running', ?2, ?3)",
                rusqlite::params![sched_id, sched["session_id"].as_str(), super::super::store::iso_now()],
            )
            .unwrap();
            let run_id = db.last_insert_rowid();
            (sched, run_id)
        };
        let fetch_run = |run_id: i64| -> (String, Option<String>, Option<f64>, Option<String>, Option<String>, Option<String>) {
            let db = server._db_anchor.lock().unwrap();
            db.query_row(
                "SELECT status, output_truncated, context_window_pct, error, session_id, rotated_to_session_id FROM schedule_runs WHERE id=?",
                [run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .unwrap()
        };

        // 1. First run: starts a Codex thread, maps codex_sessions, no duplicate delta+completed text, 25% context -> no rotation.
        let (sched1, run1) = run_once("FIRST", 10_000);
        execute_with_clis(&server, &sched1, run1, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let (status, out, pct, err, sid, rot) = fetch_run(run1);
        assert_eq!(status, "done", "err={err:?}");
        assert_eq!(out.as_deref(), Some("Hello Codex!"));
        assert_eq!(pct, Some(25.0));
        assert_eq!(sid.as_deref(), Some("codex-thr-1"));
        assert!(rot.is_none());
        {
            let db = server._db_anchor.lock().unwrap();
            let mapped: String = db
                .query_row("SELECT thread_id FROM codex_sessions WHERE thread_id='codex-thr-1'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mapped, "codex-thr-1");
            let saved_sid: String = db
                .query_row("SELECT session_id FROM schedules WHERE id=?", [sched_id], |r| r.get(0))
                .unwrap();
            assert_eq!(saved_sid, "codex-thr-1");
        }
        let frames1: Vec<Value> = std::fs::read_to_string(&rpc_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let ts1 = frames1.iter().find(|f| f["method"] == "thread/start").unwrap();
        assert_eq!(ts1["params"]["sandbox"], "danger-full-access");
        assert_eq!(ts1["params"]["approvalPolicy"], "never");
        assert_eq!(ts1["params"]["model"], "gpt-sched-test");
        let turn1 = frames1.iter().find(|f| f["method"] == "turn/start").unwrap();
        assert_eq!(turn1["params"]["effort"], "medium");

        // 2. Second run: resumes codex-thr-1, receives 85% context -> rotates to a new Codex chat session!
        std::fs::remove_file(&rpc_log).unwrap();
        let (sched2, run2) = run_once("ROTATE", 10_000);
        execute_with_clis(&server, &sched2, run2, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let (status2, out2, pct2, err2, _, rot2) = fetch_run(run2);
        assert_eq!(status2, "done", "err={err2:?}");
        assert_eq!(out2.as_deref(), Some("Nearly full"));
        assert_eq!(pct2, Some(85.0));
        let rotated_id = rot2.expect("expected rotation above 80%");
        let frames2: Vec<Value> = std::fs::read_to_string(&rpc_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let resume2 = frames2.iter().find(|f| f["method"] == "thread/resume").expect("expected thread/resume");
        assert_eq!(resume2["params"]["threadId"], "codex-thr-1");
        {
            let db = server._db_anchor.lock().unwrap();
            let has_codex_row: bool = db
                .query_row("SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=? AND thread_id IS NULL)", [&rotated_id], |r| r.get(0))
                .unwrap();
            assert!(has_codex_row, "rotated session must be created as a Codex session");
        }

        // 3. Third run after rotation: calls thread/start (not thread/resume) and migrates rotated session to codex-thr-2.
        std::fs::remove_file(&rpc_log).unwrap();
        let (sched3, run3) = run_once("AFTER_ROTATE", 10_000);
        execute_with_clis(&server, &sched3, run3, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let (status3, out3, _, err3, sid3, _) = fetch_run(run3);
        assert_eq!(status3, "done", "err={err3:?}");
        assert_eq!(out3.as_deref(), Some("Fresh thread"));
        assert_eq!(sid3.as_deref(), Some("codex-thr-2"));
        let frames3: Vec<Value> = std::fs::read_to_string(&rpc_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(frames3.iter().any(|f| f["method"] == "thread/start"));
        assert!(!frames3.iter().any(|f| f["method"] == "thread/resume"));

        // 4. Failed Codex turn -> status="error" with error message.
        let (sched4, run4) = run_once("FAIL", 10_000);
        execute_with_clis(&server, &sched4, run4, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let (status4, _, _, err4, _, _) = fetch_run(run4);
        assert_eq!(status4, "error");
        assert_eq!(err4.as_deref(), Some("quota blown"));

        // 5. Timeout -> status="error" with Timed out message and turn/interrupt sent.
        //    Give child startup enough headroom under parallel load (especially macOS Python cold/warm exec).
        std::fs::remove_file(&rpc_log).unwrap();
        let (sched5, run5) = run_once("SLEEP", 1_500);
        execute_with_clis(&server, &sched5, run5, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let (status5, _, _, err5, _, _) = fetch_run(run5);
        assert_eq!(status5, "error");
        assert!(err5.as_deref().unwrap_or("").contains("Timed out after 1500ms (aborted)"), "err={err5:?}");
        let frames5: Vec<Value> = std::fs::read_to_string(&rpc_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(frames5.iter().any(|f| f["method"] == "turn/interrupt"), "expected turn/interrupt: {frames5:?}");

        // 6. Unknown / unavailable provider -> status="error" with TS exact error wording.
        let mut unsupported = sched5.clone();
        unsupported["provider_id"] = json!("no-such-provider");
        unsupported["session_id"] = Value::Null;
        let (_, run6) = run_once("FIRST", 10_000);
        execute_with_clis(&server, &unsupported, run6, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let (status6, _, _, err6, _, _) = fetch_run(run6);
        assert_eq!(status6, "error");
        assert_eq!(err6.as_deref(), Some("Provider \"no-such-provider\" not found"));
    }

    /// A scheduled Codex prompt gets the ordinary chat's MCP plan (scheduler-runner.ts sends it through
    /// chatService): the user's own servers are set to ask and each tool approval is declined once in
    /// its own shape; a config Codex cannot report stops the run before any thread opens.
    #[cfg(unix)]
    #[tokio::test]
    async fn codex_prompt_schedule_sets_user_mcp_servers_to_ask_and_declines_their_calls() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&bin).unwrap();

        let server = crate::test_server(&home);
        let sched_id: i64 = {
            let db = server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('mcp-proj',?,0)", [proj.to_str().unwrap()])
                .unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind)
                 VALUES('MCP Codex','0 9 * * *','codex',?,'GO','default',10000,1,'prompt')",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.last_insert_rowid()
        };

        // The fake logs every frame PPM sends (answers included) beside itself, answers config/read
        // from config.json there, and asks two tool approvals and one ordinary form before it ends.
        let fake_codex = bin.join("fake-codex-mcp.py");
        let script = r#"#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
log_path = os.path.join(here, "log.jsonl")
config_path = os.path.join(here, "config.json")
def out(frame):
    print(json.dumps(frame), flush=True)
waiting = set()
tid = None
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")
    mid = msg.get("id")
    method = msg.get("method")
    if method is None:
        waiting.discard(mid)
        if not waiting:
            out({"method": "turn/completed", "params": {"threadId": tid, "turn": {"status": "completed"}}})
        continue
    if method == "initialize":
        out({"id": mid, "result": {}})
    elif method == "config/read":
        spec = json.load(open(config_path))
        if "error" in spec:
            out({"id": mid, "error": {"code": -32603, "message": spec["error"]}})
        else:
            out({"id": mid, "result": {"config": spec["config"]}})
    elif method in ("thread/start", "thread/resume"):
        tid = msg["params"].get("threadId", "codex-mcp-thr")
        out({"id": mid, "result": {"thread": {"id": tid}}})
    elif method == "turn/start":
        out({"id": mid, "result": {"turn": {"id": "turn-1"}}})
        waiting = {"ask-elicit", "ask-question", "ask-form"}
        out({"id": "ask-elicit", "method": "mcpServer/elicitation/request", "params": {"threadId": tid, "turnId": "turn-1",
            "serverName": "github", "mode": "form", "message": "Allow the github MCP server to run tool \"create_issue\"?",
            "requestedSchema": {"type": "object", "properties": {}},
            "_meta": {"codex_approval_kind": "mcp_tool_call", "tool_name": "create_issue", "tool_params": {"title": "x"}}}})
        out({"id": "ask-question", "method": "item/tool/requestUserInput", "params": {"threadId": tid, "turnId": "turn-1", "itemId": "q-1",
            "questions": [{"id": "mcp_tool_call_approval_1", "question": "The github MCP server wants to run tool \"close_issue\".",
                "options": [{"label": "Allow"}, {"label": "Allow for this session"}, {"label": "Cancel"}]}]}})
        out({"id": "ask-form", "method": "mcpServer/elicitation/request", "params": {"threadId": tid, "turnId": "turn-1",
            "serverName": "github", "mode": "form", "message": "Your name?",
            "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}}}})
"#;
        std::fs::write(&fake_codex, script).unwrap();
        let mut perms = std::fs::metadata(&fake_codex).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_codex, perms).unwrap();
        let log = bin.join("log.jsonl");
        let config = bin.join("config.json");

        let run_once = || {
            let db = server._db_anchor.lock().unwrap();
            let sched = super::super::store::get(&db, sched_id).unwrap().unwrap();
            db.execute(
                "INSERT INTO schedule_runs(schedule_id, status, session_id, started_at) VALUES(?1, 'running', ?2, ?3)",
                rusqlite::params![sched_id, sched["session_id"].as_str(), super::super::store::iso_now()],
            )
            .unwrap();
            (sched, db.last_insert_rowid())
        };
        let fetch_run = |run_id: i64| -> (String, Option<String>) {
            let db = server._db_anchor.lock().unwrap();
            db.query_row("SELECT status, error FROM schedule_runs WHERE id=?", [run_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
        };
        let frames = || -> Vec<Value> {
            std::fs::read_to_string(&log).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
        };

        // 1. A user server and one of PPM's own: only the user's is set to ask, and each approval is
        //    declined once in its own shape, never "for the session"; the ordinary form is refused.
        std::fs::write(
            &config,
            json!({"config": {"mcp_servers": {"github": {"command": "gh-mcp"}, "ppm_tabs": {"url": "http://127.0.0.1:1/x"}}}})
                .to_string(),
        )
        .unwrap();
        let (sched1, run1) = run_once();
        execute_with_clis(&server, &sched1, run1, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let (status1, err1) = fetch_run(run1);
        assert_eq!(status1, "done", "err={err1:?}");
        let f1 = frames();
        let read = f1.iter().find(|f| f["method"] == "config/read").expect("config/read");
        assert_eq!(read["params"], json!({"cwd": proj, "includeLayers": false}));
        let start = f1.iter().find(|f| f["method"] == "thread/start").expect("thread/start");
        let prompts: serde_json::Map<String, Value> = start["params"]["config"]
            .as_object()
            .map(|c| c.iter().filter(|(k, _)| k.ends_with(".default_tools_approval_mode")).map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        assert_eq!(Value::Object(prompts), json!({"mcp_servers.github.default_tools_approval_mode": "prompt"}));
        let answer = |id: &str| f1.iter().find(|f| f["id"] == id && f["method"].is_null()).cloned().unwrap_or_else(|| panic!("no answer to {id}: {f1:?}"));
        assert_eq!(answer("ask-elicit")["result"], json!({"action": "decline", "content": null, "_meta": null}));
        assert_eq!(answer("ask-question")["result"], json!({"answers": {"mcp_tool_call_approval_1": {"answers": ["Cancel"]}}}));
        assert_eq!(answer("ask-form")["error"]["code"], -32601);

        // 2. A config Codex cannot report: the run fails with the reference's refusal and no thread opens.
        std::fs::remove_file(&log).unwrap();
        std::fs::write(&config, json!({"error": "unknown method config/read"}).to_string()).unwrap();
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute("UPDATE schedules SET session_id=NULL WHERE id=?", [sched_id]).unwrap();
        }
        let (sched2, run2) = run_once();
        execute_with_clis(&server, &sched2, run2, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let (status2, err2) = fetch_run(run2);
        assert_eq!(status2, "error");
        assert_eq!(
            err2.as_deref(),
            Some(
                "Codex could not report its MCP configuration (unknown method config/read), so PPM cannot make your own MCP \
                 servers ask before they act, and will not start this chat. Update Codex (npm i -g @openai/codex) and try again."
            )
        );
        let f2 = frames();
        assert!(f2.iter().any(|f| f["method"] == "config/read"));
        assert!(!f2.iter().any(|f| f["method"] == "thread/start" || f["method"] == "thread/resume" || f["method"] == "turn/start"), "{f2:?}");

        // 3. Bypass with its always-ask limits off asks nothing, so the config is never read (as before).
        std::fs::remove_file(&log).unwrap();
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute("UPDATE schedules SET permission_mode='bypassPermissions', session_id=NULL WHERE id=?", [sched_id]).unwrap();
        }
        let (sched3, run3) = run_once();
        execute_with_clis(&server, &sched3, run3, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let f3 = frames();
        assert!(!f3.iter().any(|f| f["method"] == "config/read"), "{f3:?}");
        let start3 = f3.iter().find(|f| f["method"] == "thread/start").expect("thread/start");
        assert_eq!(start3["params"]["approvalPolicy"], "never");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_prompt_schedule_times_out_during_init_or_thread_start_without_turn_start() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        let server = crate::test_server(&home);
        let sched_id: i64 = {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('slow-proj',?,0)",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind)
                 VALUES('Slow Codex','0 9 * * *','codex',?,'HI','bypassPermissions',1500,1,'prompt')",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.last_insert_rowid()
        };

        let mode_file = dir.path().join("delay-mode.txt");
        let rpc_log = dir.path().join("slow-rpc.jsonl");
        let fake_codex = dir.path().join("fake-codex-slow.sh");
        // Pure POSIX /bin/sh builtins (zero child forks: no Python, cat, sed, or sleep) so the
        // stub logs `initialize` / `thread/start` immediately even under heavy parallel macOS
        // load, and exits on stdin EOF without blocking `client.close()`.
        let script = format!(
            "#!/bin/sh\n\
             IFS= read -r mode < {mode_file:?}\n\
             while IFS= read -r line; do\n\
               [ -z \"$line\" ] && continue\n\
               printf '%s\\n' \"$line\" >> {rpc_log:?}\n\
               mid=${{line#*\\\"id\\\":}}\n\
               mid=${{mid%%[!0-9]*}}\n\
               case \"$line\" in\n\
                 *'\"method\":\"initialize\"'*)\n\
                   if [ \"$mode\" = delay_init ]; then\n\
                     while IFS= read -r _; do :; done\n\
                     exit 0\n\
                   fi\n\
                   printf '{{\"id\":%s,\"result\":{{}}}}\\n' \"$mid\"\n\
                   ;;\n\
                 *'\"method\":\"thread/start\"'*)\n\
                   if [ \"$mode\" = delay_thread_start ]; then\n\
                     while IFS= read -r _; do :; done\n\
                     exit 0\n\
                   fi\n\
                   printf '{{\"id\":%s,\"result\":{{\"thread\":{{\"id\":\"slow-thr-1\"}}}}}}\\n' \"$mid\"\n\
                   ;;\n\
                 *'\"method\":\"turn/start\"'*)\n\
                   printf '{{\"id\":%s,\"result\":{{\"turn\":{{\"id\":\"turn-unexpected\"}}}}}}\\n' \"$mid\"\n\
                   printf '{{\"method\":\"turn/completed\",\"params\":{{\"threadId\":\"slow-thr-1\",\"turn\":{{\"status\":\"completed\"}}}}}}\\n'\n\
                   ;;\n\
               esac\n\
             done\n",
            mode_file = mode_file.to_str().unwrap(),
            rpc_log = rpc_log.to_str().unwrap(),
        );
        std::fs::write(&fake_codex, script).unwrap();
        let mut perms = std::fs::metadata(&fake_codex).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_codex, perms).unwrap();

        let make_run = || {
            let db = server._db_anchor.lock().unwrap();
            let sched = super::super::store::get(&db, sched_id).unwrap().unwrap();
            db.execute(
                "INSERT INTO schedule_runs(schedule_id, status, session_id, started_at) VALUES(?1, 'running', ?2, ?3)",
                rusqlite::params![sched_id, sched["session_id"].as_str(), super::super::store::iso_now()],
            )
            .unwrap();
            (sched, db.last_insert_rowid())
        };
        let fetch = |run_id: i64| -> (String, Option<String>) {
            let db = server._db_anchor.lock().unwrap();
            db.query_row(
                "SELECT status, error FROM schedule_runs WHERE id=?",
                [run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };

        // 1. Delaying `initialize` past timeout_ms aborts with timeout status and zero thread/start or turn/start.
        std::fs::write(&mode_file, "delay_init\n").unwrap();
        let (sched1, run1) = make_run();
        let t0 = std::time::Instant::now();
        execute_with_clis(&server, &sched1, run1, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let elapsed1 = t0.elapsed();
        let (status1, err1) = fetch(run1);
        assert_eq!(status1, "error");
        assert!(err1.as_deref().unwrap_or("").contains("Timed out after 1500ms (aborted)"), "err={err1:?}");
        assert!(elapsed1 < Duration::from_secs(5), "cleanup must stay bounded: {elapsed1:?}");
        let frames1: Vec<Value> = std::fs::read_to_string(&rpc_log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(frames1.iter().any(|f| f["method"] == "initialize"), "expected initialize: {frames1:?}");
        assert!(!frames1.iter().any(|f| f["method"] == "thread/start"), "unexpected thread/start: {frames1:?}");
        assert!(!frames1.iter().any(|f| f["method"] == "turn/start"), "unexpected turn/start: {frames1:?}");

        // 2. Delaying `thread/start` past timeout_ms aborts with timeout status and zero turn/start.
        let _ = std::fs::remove_file(&rpc_log);
        std::fs::write(&mode_file, "delay_thread_start\n").unwrap();
        let (sched2, run2) = make_run();
        let t1 = std::time::Instant::now();
        execute_with_clis(&server, &sched2, run2, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let elapsed2 = t1.elapsed();
        let (status2, err2) = fetch(run2);
        assert_eq!(status2, "error");
        assert!(err2.as_deref().unwrap_or("").contains("Timed out after 1500ms (aborted)"), "err={err2:?}");
        assert!(elapsed2 < Duration::from_secs(5), "cleanup must stay bounded: {elapsed2:?}");
        let frames2: Vec<Value> = std::fs::read_to_string(&rpc_log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(frames2.iter().any(|f| f["method"] == "thread/start"), "expected thread/start: {frames2:?}");
        assert!(!frames2.iter().any(|f| f["method"] == "turn/start"), "unexpected turn/start: {frames2:?}");
    }

    #[tokio::test]
    async fn mock_and_unknown_providers_match_ts_behavior() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        let server = crate::test_server(&home);
        let insert_sched = |provider: &str, prompt: &str, timeout_ms: i64| -> (i64, Value, i64) {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT OR IGNORE INTO projects(name,path,sort_order) VALUES('mp',?,0)",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind)
                 VALUES('Mock job','0 0 1 1 ?',?,?,'placeholder','bypassPermissions',?,1,'prompt')",
                rusqlite::params![provider, proj.to_str().unwrap(), timeout_ms],
            )
            .unwrap();
            let sid = db.last_insert_rowid();
            db.execute("UPDATE schedules SET prompt=?1 WHERE id=?2", rusqlite::params![prompt, sid])
                .unwrap();
            let sched = super::super::store::get(&db, sid).unwrap().unwrap();
            db.execute(
                "INSERT INTO schedule_runs(schedule_id, status, session_id, started_at) VALUES(?1, 'running', ?2, ?3)",
                rusqlite::params![sid, sched["session_id"].as_str(), super::super::store::iso_now()],
            )
            .unwrap();
            (sid, sched, db.last_insert_rowid())
        };
        let fetch = |run_id: i64| -> (String, Option<String>, Option<String>, Option<String>) {
            let db = server._db_anchor.lock().unwrap();
            db.query_row(
                "SELECT status, output_truncated, error, session_id FROM schedule_runs WHERE id=?",
                [run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
        };
        let clis = ProviderClis {
            claude: "/no-claude".into(),
            codex: "/no-codex".into(),
            cursor: None,
            agy: None,
            agy_available: false,
        };

        // 1. Mock provider succeeds with TS response + code block when prompt mentions "code", and reuses session.
        let (sid1, sched1, run1) = insert_sched("mock", "show an example code snippet", 10_000);
        execute_with_provider_clis(&server, &sched1, run1, &clis).await;
        let (st1, out1, err1, sess1) = fetch(run1);
        assert_eq!(st1, "done", "err={err1:?}");
        assert!(err1.is_none());
        let text1 = out1.unwrap_or_default();
        assert!(text1.contains("function hello()"), "missing code block: {text1:?}");
        assert!(sess1.is_some());
        {
            let db = server._db_anchor.lock().unwrap();
            let prov: String = db
                .query_row("SELECT provider FROM other_chat_providers WHERE id=?", [sess1.as_deref().unwrap()], |r| r.get(0))
                .unwrap();
            assert_eq!(prov, "mock");
        }

        // Second run on same mock schedule reuses session_id and times out cleanly when timeout_ms is tiny.
        let (sched1b, run1b) = {
            let db = server._db_anchor.lock().unwrap();
            db.execute("UPDATE schedules SET timeout_ms=80, prompt='quick ping' WHERE id=?", [sid1]).unwrap();
            let sched = super::super::store::get(&db, sid1).unwrap().unwrap();
            db.execute(
                "INSERT INTO schedule_runs(schedule_id, status, session_id, started_at) VALUES(?1, 'running', ?2, ?3)",
                rusqlite::params![sid1, sched["session_id"].as_str(), super::super::store::iso_now()],
            )
            .unwrap();
            (sched, db.last_insert_rowid())
        };
        execute_with_provider_clis(&server, &sched1b, run1b, &clis).await;
        let (st1b, _, err1b, sess1b) = fetch(run1b);
        assert_eq!(st1b, "error");
        assert_eq!(err1b.as_deref(), Some("Timed out after 80ms (aborted)"));
        assert_eq!(sess1b, sess1);

        // 2. Unregistered cursor / antigravity / unknown provider fail BEFORE creating any chat session.
        for missing in ["cursor", "antigravity", "bogus"] {
            let (sid, sched, run_id) = insert_sched(missing, "hi", 10_000);
            execute_with_provider_clis(&server, &sched, run_id, &clis).await;
            let (st, _, err, sess) = fetch(run_id);
            assert_eq!(st, "error");
            assert_eq!(err.as_deref(), Some(format!("Provider \"{missing}\" not found").as_str()));
            assert!(sess.is_none(), "missing provider {missing} must not create a session");
            let db = server._db_anchor.lock().unwrap();
            let saved_sid: Option<String> = db
                .query_row("SELECT session_id FROM schedules WHERE id=?", [sid], |r| r.get(0))
                .unwrap();
            assert!(saved_sid.is_none());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cursor_and_antigravity_prompt_schedules_resume_handle_errors_and_timeout() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        let agy_home = dir.path().join("agy-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&agy_home).unwrap();

        let server = crate::test_server(&home);
        {
            let db = server._db_anchor.lock().unwrap();
            let _ = crate::antigravity::accounts(&db).unwrap();
            db.execute(
                "INSERT INTO antigravity_accounts(id, label, home, status) VALUES('test-agy', 'Test Agy', ?, 'active')",
                [agy_home.to_str().unwrap()],
            )
            .unwrap();
        }
        let mk_sched = |provider: &str| -> i64 {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT OR IGNORE INTO projects(name,path,sort_order) VALUES('prov-p',?,0)",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind)
                 VALUES('Prov job','0 0 1 1 *',?,?,'HELLO','bypassPermissions',10000,1,'prompt')",
                rusqlite::params![provider, proj.to_str().unwrap()],
            )
            .unwrap();
            db.last_insert_rowid()
        };
        let start_run = |sched_id: i64, prompt: &str, perm: &str, timeout_ms: i64| -> (Value, i64) {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "UPDATE schedules SET prompt=?1, permission_mode=?2, timeout_ms=?3 WHERE id=?4",
                rusqlite::params![prompt, perm, timeout_ms, sched_id],
            )
            .unwrap();
            let sched = super::super::store::get(&db, sched_id).unwrap().unwrap();
            db.execute(
                "INSERT INTO schedule_runs(schedule_id, status, session_id, started_at) VALUES(?1, 'running', ?2, ?3)",
                rusqlite::params![sched_id, sched["session_id"].as_str(), super::super::store::iso_now()],
            )
            .unwrap();
            (sched, db.last_insert_rowid())
        };
        let fetch = |run_id: i64| -> (String, Option<String>, Option<String>, Option<String>) {
            let db = server._db_anchor.lock().unwrap();
            db.query_row(
                "SELECT status, output_truncated, error, session_id FROM schedule_runs WHERE id=?",
                [run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
        };

        // 1. Cursor stub: echoes resume flag & prompt, fails on FAIL, sleeps on SLOW.
        let fake_cursor = dir.path().join("fake-cursor.sh");
        std::fs::write(
            &fake_cursor,
            "#!/bin/sh\n\
             resume=none\n\
             prompt=''\n\
             while [ $# -gt 0 ]; do\n\
               case \"$1\" in\n\
                 --resume=*) resume=${1#--resume=} ;;\n\
                 -p) shift; prompt=$1 ;;\n\
               esac\n\
               shift\n\
             done\n\
             printf '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"cur-cli-1\"}\\n'\n\
             if [ \"$prompt\" = SLOW ]; then\n\
               printf '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"slow-partial\"}]}}\\n'\n\
               sleep 10\n\
               exit 0\n\
             fi\n\
             if [ \"$prompt\" = CLOSE_STDOUT_LINGER ]; then\n\
               printf '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"eof-then-linger\"}]}}\\n'\n\
               trap '' TERM\n\
               exec 1>&-\n\
               exec sleep 30\n\
             fi\n\
             if [ \"$prompt\" = FAIL ]; then\n\
               printf '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"before-fail\"}]}}\\n'\n\
               exit 1\n\
             fi\n\
             printf '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"CUR:%s:%s\"}]}}\\n' \"$resume\" \"$prompt\"\n",
        )
        .unwrap();
        let mut p = std::fs::metadata(&fake_cursor).unwrap().permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(&fake_cursor, p).unwrap();

        // 2. Antigravity ACP stub: supports initialize, session/new, session/load, session/prompt,
        //    permission request, max_tokens stopReason, and session/cancel.
        let cancel_flag = dir.path().join("agy-cancelled.txt");
        let fake_agy = dir.path().join("fake-agy.py");
        std::fs::write(
            &fake_agy,
            r#"#!/usr/bin/python3
import json, os, sys, threading
from pathlib import Path
cancel_flag = Path(__CANCEL__)
home = Path(os.environ['HOME'])
sid = 'agy-conv-1'
cancel_ev = threading.Event()
lock = threading.Lock()
def send(o):
    with lock:
        sys.stdout.write(json.dumps(o) + '\n')
        sys.stdout.flush()
def write_tr(s):
    d = home / '.gemini' / 'antigravity-cli' / 'brain' / s / '.system_generated' / 'logs'
    d.mkdir(parents=True, exist_ok=True)
    (d / 'transcript.jsonl').write_text('{"type":"USER_INPUT","content":"hi"}\n')
perm_ev = {}
def handle_prompt(rid, params):
    txt = ''.join(b.get('text','') for b in (params.get('prompt') or []) if b.get('type')=='text')
    if txt == 'MAX_TOK':
        send({'jsonrpc':'2.0','method':'session/update','params':{'sessionId':sid,'update':{'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':'half'}}}})
        send({'jsonrpc':'2.0','id':rid,'result':{'stopReason':'max_tokens'}})
        return
    if txt == 'ASK_PERM':
        ev = threading.Event(); box = {}
        perm_ev[901] = (ev, box)
        send({'jsonrpc':'2.0','id':901,'method':'session/request_permission','params':{'sessionId':sid,'options':[{'optionId':'allow-1','kind':'allow_once'}]}})
        ev.wait(timeout=5)
        out = (box.get('r') or {}).get('outcome') or {}
        send({'jsonrpc':'2.0','method':'session/update','params':{'sessionId':sid,'update':{'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':'PERM:' + str(out.get('optionId') or out.get('outcome'))}}}})
        send({'jsonrpc':'2.0','id':rid,'result':{'stopReason':'end_turn'}})
        return
    if txt == 'SLOW':
        send({'jsonrpc':'2.0','method':'session/update','params':{'sessionId':sid,'update':{'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':'waiting'}}}})
        if cancel_ev.wait(timeout=5):
            cancel_flag.write_text('cancelled')
            send({'jsonrpc':'2.0','id':rid,'result':{'stopReason':'cancelled'}})
        return
    write_tr(sid)
    send({'jsonrpc':'2.0','method':'session/update','params':{'sessionId':sid,'update':{'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':'AGY:' + open_kind + ':' + txt}}}})
    send({'jsonrpc':'2.0','id':rid,'result':{'stopReason':'end_turn'}})
open_kind = 'none'
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    m = json.loads(line)
    if 'id' in m and 'method' not in m:
        if m['id'] in perm_ev:
            ev, box = perm_ev.pop(m['id'])
            box['r'] = m.get('result')
            ev.set()
        continue
    meth = m.get('method')
    if meth == 'initialize':
        send({'jsonrpc':'2.0','id':m['id'],'result':{}})
    elif meth == 'session/new':
        open_kind = 'new'
        send({'jsonrpc':'2.0','id':m['id'],'result':{'sessionId':sid,'models':{'currentModelId':'m1'},'modes':{'currentModeId':'default'}}})
    elif meth == 'session/load':
        open_kind = 'load'
        send({'jsonrpc':'2.0','id':m['id'],'result':{'sessionId':m['params']['sessionId'],'models':{'currentModelId':'m1'},'modes':{'currentModeId':'default'}}})
    elif meth == 'session/prompt':
        threading.Thread(target=handle_prompt, args=(m['id'], m.get('params') or {}), daemon=True).start()
    elif meth == 'session/cancel':
        cancel_ev.set()
"#
            .replace("__CANCEL__", &format!("{:?}", cancel_flag.to_str().unwrap())),
        )
        .unwrap();
        let mut p2 = std::fs::metadata(&fake_agy).unwrap().permissions();
        p2.set_mode(0o755);
        std::fs::set_permissions(&fake_agy, p2).unwrap();

        let clis = ProviderClis {
            claude: "/no-claude".into(),
            codex: "/no-codex".into(),
            cursor: Some(fake_cursor.clone()),
            agy: Some(fake_agy.clone()),
            agy_available: true,
        };

        // Cursor: Run 1 (new) -> Run 2 (resumes cur-cli-1) -> FAIL -> SLOW timeout.
        let cur_id = mk_sched("cursor");
        let (sc1, r1) = start_run(cur_id, "ONE", "bypassPermissions", 10_000);
        execute_with_provider_clis(&server, &sc1, r1, &clis).await;
        let (st, out, err, _) = fetch(r1);
        assert_eq!(st, "done", "err={err:?}");
        assert_eq!(out.as_deref(), Some("CUR:none:ONE"));

        let (sc2, r2) = start_run(cur_id, "TWO", "bypassPermissions", 10_000);
        execute_with_provider_clis(&server, &sc2, r2, &clis).await;
        let (st, out, err, _) = fetch(r2);
        assert_eq!(st, "done", "err={err:?}");
        assert_eq!(out.as_deref(), Some("CUR:cur-cli-1:TWO"));

        let (sc3, r3) = start_run(cur_id, "FAIL", "bypassPermissions", 10_000);
        execute_with_provider_clis(&server, &sc3, r3, &clis).await;
        let (st, out, err, _) = fetch(r3);
        assert_eq!(st, "error");
        assert_eq!(out.as_deref(), Some("before-fail"));
        assert_eq!(err.as_deref(), Some("result: error_during_execution"));

        let (sc4, r4) = start_run(cur_id, "SLOW", "bypassPermissions", 500);
        execute_with_provider_clis(&server, &sc4, r4, &clis).await;
        let (st, _, err, _) = fetch(r4);
        assert_eq!(st, "error");
        assert_eq!(err.as_deref(), Some("Timed out after 500ms (aborted)"));

        // Cursor closing stdout immediately then lingering past timeout_ms (even ignoring SIGTERM)
        // must still hit the same absolute deadline and terminate via bounded cleanup.
        let (sc5, r5) = start_run(cur_id, "CLOSE_STDOUT_LINGER", "bypassPermissions", 400);
        let t0 = std::time::Instant::now();
        execute_with_provider_clis(&server, &sc5, r5, &clis).await;
        let elapsed = t0.elapsed();
        let (st, out, err, _) = fetch(r5);
        assert_eq!(st, "error");
        assert_eq!(out.as_deref(), Some("eof-then-linger"));
        assert_eq!(err.as_deref(), Some("Timed out after 400ms (aborted)"));
        assert!(
            elapsed < std::time::Duration::from_secs(8),
            "expected bounded cleanup after stdout EOF, took {elapsed:?}"
        );

        // Antigravity: Run 1 (session/new) -> Run 2 (session/load) -> ASK_PERM bypass -> ASK_PERM default timeout -> MAX_TOK -> SLOW cancel.
        let ag_id = mk_sched("antigravity");
        let (sa1, ar1) = start_run(ag_id, "FIRST", "bypassPermissions", 10_000);
        execute_with_provider_clis(&server, &sa1, ar1, &clis).await;
        let (st, out, err, _) = fetch(ar1);
        assert_eq!(st, "done", "err={err:?}");
        assert_eq!(out.as_deref(), Some("AGY:new:FIRST"));

        let (sa2, ar2) = start_run(ag_id, "SECOND", "bypassPermissions", 10_000);
        execute_with_provider_clis(&server, &sa2, ar2, &clis).await;
        let (st, out, err, _) = fetch(ar2);
        assert_eq!(st, "done", "err={err:?}");
        assert_eq!(out.as_deref(), Some("AGY:load:SECOND"));

        let (sa3, ar3) = start_run(ag_id, "ASK_PERM", "bypassPermissions", 10_000);
        execute_with_provider_clis(&server, &sa3, ar3, &clis).await;
        let (st, out, err, _) = fetch(ar3);
        assert_eq!(st, "done", "err={err:?}");
        assert_eq!(out.as_deref(), Some("PERM:allow-1"));

        let (sa4, ar4) = start_run(ag_id, "ASK_PERM", "default", 400);
        execute_with_provider_clis(&server, &sa4, ar4, &clis).await;
        let (st, _, err, _) = fetch(ar4);
        assert_eq!(st, "error");
        assert_eq!(err.as_deref(), Some("Timed out after 400ms (aborted)"));

        let (sa5, ar5) = start_run(ag_id, "MAX_TOK", "bypassPermissions", 10_000);
        execute_with_provider_clis(&server, &sa5, ar5, &clis).await;
        let (st, out, err, _) = fetch(ar5);
        assert_eq!(st, "error");
        assert_eq!(out.as_deref(), Some("half"));
        assert_eq!(err.as_deref(), Some("Antigravity stopped: the reply reached its length limit."));

        let (sa6, ar6) = start_run(ag_id, "SLOW", "bypassPermissions", 500);
        execute_with_provider_clis(&server, &sa6, ar6, &clis).await;
        let (st, _, err, _) = fetch(ar6);
        assert_eq!(st, "error");
        assert_eq!(err.as_deref(), Some("Timed out after 500ms (aborted)"));
        assert_eq!(std::fs::read_to_string(&cancel_flag).ok().as_deref(), Some("cancelled"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_prompt_schedule_persists_opening_title_over_transcript_prompt_and_across_rotation() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        let unreg = dir.path().join("unregistered");
        let claude_base = dir.path().join("claude-config");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&unreg).unwrap();
        std::fs::create_dir_all(&claude_base).unwrap();

        let server = crate::test_server(&home);
        let sched_id: i64 = {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('sched',?,0)",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind)
                 VALUES('Renamed','0 0 1 1 *','claude',?,'write the report','bypassPermissions',10000,1,'prompt')",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.last_insert_rowid()
        };

        // Fake Claude CLI that answers `initialize`, writes a real Claude `.jsonl` transcript with
        // the opening user prompt, and returns a normal (or >80% context to trigger rotation) reply.
        let fake_claude = dir.path().join("fake-claude-sched.py");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, os, re, sys

claude_base = {claude_base:?}
sid = None
args = sys.argv[1:]
for i, a in enumerate(args):
    if a in ("--session-id", "--resume") and i + 1 < len(args):
        sid = args[i + 1]

cwd = os.path.realpath(os.getcwd())
slug = re.sub(r"[^A-Za-z0-9]", "-", cwd)
tdir = os.path.join(claude_base, "projects", slug)
os.makedirs(tdir, exist_ok=True)
tpath = os.path.join(tdir, f"{{sid}}.jsonl")

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    frame = json.loads(raw)
    ftype = frame.get("type")
    if ftype == "control_request":
        print(json.dumps({{
            "type": "control_response",
            "response": {{"subtype": "success", "request_id": frame["request_id"], "response": {{}}}}
        }}), flush=True)
    elif ftype == "user":
        prompt = frame["message"]["content"]
        with open(tpath, "a", encoding="utf-8") as f:
            f.write(json.dumps({{
                "type": "user",
                "sessionId": sid,
                "uuid": "u-1",
                "cwd": cwd,
                "timestamp": "2026-12-03T12:00:00.000Z",
                "message": {{"role": "user", "content": prompt}},
            }}) + "\n")
        input_tokens = 900 if prompt == "TRIGGER_ROTATE" else 100
        print(json.dumps({{
            "type": "assistant",
            "parent_tool_use_id": None,
            "message": {{
                "model": "claude-test",
                "usage": {{"input_tokens": input_tokens}},
                "content": [{{"type": "text", "text": f"Reply to: {{prompt}}"}}],
            }},
        }}), flush=True)
        print(json.dumps({{
            "type": "result",
            "subtype": "success",
            "is_error": False,
            "result": f"Reply to: {{prompt}}",
            "total_cost_usd": 0.001,
            "modelUsage": {{"claude-test": {{"contextWindow": 1000}}}},
        }}), flush=True)
        break
"#,
            claude_base = claude_base.to_str().unwrap(),
        );
        std::fs::write(&fake_claude, script).unwrap();
        let mut perms = std::fs::metadata(&fake_claude).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_claude, perms).unwrap();

        let clis = ProviderClis {
            claude: fake_claude.as_os_str().to_os_string(),
            codex: "/no-codex".into(),
            cursor: None,
            agy: None,
            agy_available: false,
        };

        let start_run = |id: i64, prompt: &str| {
            let db = server._db_anchor.lock().unwrap();
            db.execute("UPDATE schedules SET prompt=?1 WHERE id=?2", rusqlite::params![prompt, id])
                .unwrap();
            let sched = super::super::store::get(&db, id).unwrap().unwrap();
            db.execute(
                "INSERT INTO schedule_runs(schedule_id, status, session_id, started_at) VALUES(?1, 'running', ?2, ?3)",
                rusqlite::params![id, sched["session_id"].as_str(), super::super::store::iso_now()],
            )
            .unwrap();
            (sched, db.last_insert_rowid())
        };

        let listed_title = |project: &str, sid: &str| -> Option<String> {
            let db = server._db_anchor.lock().unwrap();
            let listed = crate::chat::sessions::list_sessions_inner(
                &db,
                &home,
                project,
                None,
                "",
                50,
                0,
                Some(&claude_base),
            )
            .unwrap();
            listed["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["id"].as_str() == Some(sid))
                .and_then(|s| s["title"].as_str())
                .map(str::to_owned)
        };

        // 1. First run writes the transcript (`write the report`), persists `Schedule: Renamed` into
        //    `session_titles`, and `list_sessions_inner` returns `Schedule: Renamed` (not `write the report`).
        let (sched1, run1) = start_run(sched_id, "write the report");
        execute_with_provider_clis(&server, &sched1, run1, &clis).await;
        let sid1: String = {
            let db = server._db_anchor.lock().unwrap();
            let (st, err, sid): (String, Option<String>, String) = db
                .query_row(
                    "SELECT status, error, session_id FROM schedule_runs WHERE id=?",
                    [run1],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(st, "done", "err={err:?}");
            let stored: Option<String> = db
                .query_row("SELECT title FROM session_titles WHERE session_id=?", [&sid], |r| r.get(0))
                .optional()
                .unwrap();
            assert_eq!(stored.as_deref(), Some("Schedule: Renamed"));
            sid
        };
        assert_eq!(listed_title("sched", &sid1).as_deref(), Some("Schedule: Renamed"));

        // 2. A user rename survives a resumed run (`resume = true`) AND triggers rotation (>80% ctx).
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "UPDATE session_titles SET title='User Custom Name' WHERE session_id=?",
                [&sid1],
            )
            .unwrap();
        }
        let (sched2, run2) = start_run(sched_id, "TRIGGER_ROTATE");
        execute_with_provider_clis(&server, &sched2, run2, &clis).await;
        assert_eq!(listed_title("sched", &sid1).as_deref(), Some("User Custom Name"));
        let rotated_sid: String = {
            let db = server._db_anchor.lock().unwrap();
            db.query_row(
                "SELECT rotated_to_session_id FROM schedule_runs WHERE id=?",
                [run2],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
            .expect("expected rotation above 80%")
        };
        assert_ne!(rotated_sid, sid1);

        // 3. First run on the rotated session persists `Schedule: Renamed` into `session_titles` too.
        let (sched3, run3) = start_run(sched_id, "after rotation prompt");
        execute_with_provider_clis(&server, &sched3, run3, &clis).await;
        assert_eq!(listed_title("sched", &rotated_sid).as_deref(), Some("Schedule: Renamed"));

        // 4. An explicit rename set BEFORE the first turn is preserved (`INSERT OR IGNORE`).
        let pre_renamed_sid: String = {
            let db = server._db_anchor.lock().unwrap();
            let (sid, _) = insert_provider_session(&db, "sched", "Schedule: Renamed", "claude").unwrap();
            db.execute(
                "INSERT INTO session_titles(session_id,title) VALUES(?1,'Pre-Run Rename')",
                [&sid],
            )
            .unwrap();
            db.execute(
                "UPDATE schedules SET session_id=?1 WHERE id=?2",
                rusqlite::params![&sid, sched_id],
            )
            .unwrap();
            sid
        };
        let (sched4, run4) = start_run(sched_id, "first prompt on pre-renamed");
        execute_with_provider_clis(&server, &sched4, run4, &clis).await;
        assert_eq!(listed_title("sched", &pre_renamed_sid).as_deref(), Some("Pre-Run Rename"));

        // 5. Unregistered project schedule still records `Schedule: <name>` in `session_titles`
        //    (matching TS `setSessionTitle(sessionId, meta.title)`), visible once registered later.
        let unreg_sched_id: i64 = {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind)
                 VALUES('Unreg Job','0 0 1 1 *','claude',?,'unreg prompt','bypassPermissions',10000,1,'prompt')",
                [unreg.to_str().unwrap()],
            )
            .unwrap();
            db.last_insert_rowid()
        };
        let (sched5, run5) = start_run(unreg_sched_id, "unreg prompt");
        execute_with_provider_clis(&server, &sched5, run5, &clis).await;
        let unreg_sid: String = {
            let db = server._db_anchor.lock().unwrap();
            let sid: String = db
                .query_row("SELECT session_id FROM schedule_runs WHERE id=?", [run5], |r| r.get(0))
                .unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('unreg',?,1)",
                [unreg.to_str().unwrap()],
            )
            .unwrap();
            sid
        };
        assert_eq!(listed_title("unreg", &unreg_sid).as_deref(), Some("Schedule: Unreg Job"));

        // 6. A SQLite failure on `session_titles` insert rolls back `claude_started_sessions`,
        //    aborts before sending the prompt, and a subsequent retry saves the title cleanly.
        let retry_sched_id: i64 = {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind)
                 VALUES('Retry Job','0 0 1 1 *','claude',?,'retry prompt','bypassPermissions',10000,1,'prompt')",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            let id = db.last_insert_rowid();
            db.execute(
                "CREATE TRIGGER fail_schedule_title_insert BEFORE INSERT ON session_titles
                 BEGIN
                   SELECT RAISE(ABORT, 'title write blocked');
                 END",
                [],
            )
            .unwrap();
            id
        };
        let (sched6a, run6a) = start_run(retry_sched_id, "retry prompt");
        execute_with_provider_clis(&server, &sched6a, run6a, &clis).await;
        let retry_sid: String = {
            let db = server._db_anchor.lock().unwrap();
            let (st, err, sid): (String, Option<String>, String) = db
                .query_row(
                    "SELECT status, error, session_id FROM schedule_runs WHERE id=?",
                    [run6a],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(st, "error", "expected error when session_titles insert fails");
            assert!(
                err.as_deref().unwrap_or("").contains("title write blocked"),
                "expected propagated SQLite error, got {err:?}"
            );
            let started: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM claude_started_sessions WHERE id=?)",
                    [&sid],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!started, "claude_started_sessions must roll back on title write failure");
            let stored: Option<String> = db
                .query_row("SELECT title FROM session_titles WHERE session_id=?", [&sid], |r| r.get(0))
                .optional()
                .unwrap();
            assert!(stored.is_none());
            // Verify prompt was NOT sent before the DB transaction succeeded (no transcript created).
            let tdir = crate::chat::history::project_transcript_dir_in(&claude_base, proj.to_str().unwrap());
            assert!(
                !tdir.join(format!("{sid}.jsonl")).exists(),
                "prompt must not be sent when session_titles write fails"
            );
            db.execute("DROP TRIGGER fail_schedule_title_insert", []).unwrap();
            sid
        };
        // Retry now succeeds, writes both started marker and title, and lists as `Schedule: Retry Job`.
        let (sched6b, run6b) = start_run(retry_sched_id, "retry prompt");
        execute_with_provider_clis(&server, &sched6b, run6b, &clis).await;
        {
            let db = server._db_anchor.lock().unwrap();
            let (st, err, sid): (String, Option<String>, String) = db
                .query_row(
                    "SELECT status, error, session_id FROM schedule_runs WHERE id=?",
                    [run6b],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(st, "done", "retry failed: err={err:?}");
            assert_eq!(sid, retry_sid);
            let started: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM claude_started_sessions WHERE id=?)",
                    [&sid],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(started);
            let stored: Option<String> = db
                .query_row("SELECT title FROM session_titles WHERE session_id=?", [&sid], |r| r.get(0))
                .optional()
                .unwrap();
            assert_eq!(stored.as_deref(), Some("Schedule: Retry Job"));
        }
        assert_eq!(listed_title("sched", &retry_sid).as_deref(), Some("Schedule: Retry Job"));
    }
}
