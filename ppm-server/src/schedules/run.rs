//! One run of a prompt schedule (`scheduler-prompt-run.ts`, `scheduler-runner.ts`): the schedule's own
//! chat, the prompt run through its configured provider (`claude`, `codex`, `mock`, `cursor`, or
//! `antigravity`) in the project folder, and the row that records it.
//! Remaining gaps: the CLI's own context window (`cliContextWindow`: only the model's window from the
//! result's `modelUsage` is used).
use super::providers::{
    self, check_provider_available, insert_provider_session, lookup_existing_session, ProviderClis,
};
use crate::chat::context_meter::{context_tokens, context_window};
use crate::{api, Server};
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
    /// The turn the run's prompt opened in its chat (`turn_started`), so the Schedules window opens the run there.
    pub(super) turn_id: Option<String>,
}

pub(super) struct SessionTarget {
    pub(super) session_id: String,
    pub(super) in_chat_sessions: bool,
    pub(super) project_name: Option<String>,
    pub(super) provider_id_on_disk: Option<String>,
}

/// A run past this share of its context window moves the schedule to a fresh chat for its next run.
const ROTATION_THRESHOLD: f64 = 80.0;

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
    _claude_cli: &OsStr,
    codex_cli: &OsStr,
) {
    let clis = ProviderClis {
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
    let (status, output, cost, error, pct, resolved_sid, turn_id) = match outcome {
        Ok(o) => (
            if o.error.is_some() { "error" } else { "done" },
            o.output,
            o.cost,
            o.error,
            o.context_pct,
            o.resolved_session_id,
            o.turn_id,
        ),
        Err(e) => ("error", String::new(), None, Some(e), None, None, None),
    };
    plog!(Info, "scheduler", "", "Schedule {id} run {run_id} {status} in {}ms{}", started.elapsed().as_millis(), error.as_deref().map(|e| format!(": {}", e.chars().take(300).collect::<String>())).unwrap_or_default());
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
            "UPDATE schedule_runs SET status=?, output_truncated=?, context_window_pct=?, cost_usd=?, error=?, rotated_to_session_id=?, ended_at=?, turn_id=COALESCE(?, turn_id) WHERE id=?",
            rusqlite::params![fields.0, (!fields.1.is_empty()).then_some(fields.1), pct, fields.2, fields.3, rotated, super::store::iso_now(), turn_id, run_id],
        )?;
        Ok(())
    })
    .await;
    if let Err(e) = saved {
        plog!(Error, "scheduler", "", "Schedule {id} run {run_id} could not be recorded: {}", e.1);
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
            plog!(Warn, "scheduler", "", "session rotation failed for {id}: {e}");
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
        // provider-lint: allow(the schedule's own `provider_id` column, never a chat lookup; only Codex names its session at thread/start, so its id is saved after drive_codex returns — TS scheduler-runner.ts passes schedule.provider_id through to chatService unchanged)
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
            plog!(Info, "scheduler", "", "Schedule {id}: chat {existing} is gone; created a new one");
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
        "claude" => drive_claude(s, schedule, target).await,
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

/// D-b's message: the prompt with its block markers neutralised, the schedule's mode (Bypass unless set) and its turn limit.
fn schedule_request(schedule: &Value) -> crate::chat::internal_turn::Request {
    use crate::chat::internal_turn::{Origin, Request};
    let mut request = Request::new(crate::assistant::report_tools::neutralize_block_markers(schedule["prompt"].as_str().unwrap_or("")), Origin::Scheduler);
    request.mode = Some(schedule["permission_mode"].as_str().unwrap_or("bypassPermissions").to_owned());
    request.max_turns = schedule["max_turns"].as_u64();
    request
}

/// `runScheduleOnce` for Claude: the prompt goes to the schedule's chat as a chat turn with origin `scheduler` (TS
/// `chatService.sendMessage`), in the schedule's mode, with its `maxTurns` and no model (`docs/design/sdk-host-turns-b.md` → D-b).
/// A registered folder's chat opens in its project; an unregistered folder's opens under `__internal__` (`chat::internal`).
async fn drive_claude(s: &Server, schedule: &Value, target: &SessionTarget) -> Result<Outcome, String> {
    use crate::chat::internal_turn;
    let cwd = Path::new(schedule["project_path"].as_str().unwrap_or(""));
    if !cwd.is_dir() {
        return Err(format!("Project folder not found: {}", cwd.display()));
    }
    let session = target.session_id.clone();
    let title = format!("Schedule: {}", schedule["name"].as_str().unwrap_or(""));
    let chat = match &target.project_name {
        Some(project) => crate::chat::socket::open_for_delivery(s.clone(), project.clone(), session.clone()).await,
        None => {
            let folder = crate::chat::socket::OpenPolicy::Folder(cwd.to_path_buf());
            crate::chat::socket::open_in_folder(s.clone(), session.clone(), folder, title).await
        }
    }
    .map_err(|e| e.1)?;
    let request = schedule_request(schedule);
    let timeout_ms = schedule["timeout_ms"].as_u64().unwrap_or(1_800_000);
    let mut buffer = Buffer::default();
    let out = internal_turn::run(&chat, &request, Duration::from_millis(timeout_ms), |t| buffer.append(t), std::future::pending()).await;
    let error = if out.timed_out {
        Some(format!("Timed out after {timeout_ms}ms (aborted)"))
    } else if out.ok {
        None
    } else {
        Some(out.error.clone().unwrap_or_else(|| format!("result: {}", out.subtype.clone().unwrap_or_default())))
    };
    Ok(Outcome {
        error,
        output: buffer.text(),
        cost: out.cost_usd,
        context_pct: out.context_window_pct,
        resolved_session_id: Some(session),
        turn_id: out.turn_id.clone(),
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

    // The chat counts as running, so nothing replaces the transcript this app-server is about to hold open (ppm/304).
    let Some(_running) = s.chats.begin_turn(&target.session_id, target.provider_id_on_disk.as_deref()).await else {
        return Err("The chat was deleted".into());
    };
    // A schedule's chat in a project gets its token for the `ppm` its shells run, as an opened chat does; held until
    // the app-server below is closed.
    let chat_token = target.project_name.as_deref().map(|project| s.chat_cli_tokens.open(&target.session_id, project));
    // The chat token reaches only a few routes, so what a scheduled prompt once did through `ppm` (send to a chat,
    // run an extension, make a worktree...) goes through PPM's session tools, attached below as an opened Codex chat and
    // a scheduled Antigravity run get them. Held, like the token, until the app-server is closed.
    let mut sessions_access: Option<crate::specs::mcp::Access> = None;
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

        let mode = schedule["permission_mode"].as_str().unwrap_or("bypassPermissions");
        let guard = super::codex_guard::policy_now(s, mode);
        let mut params = crate::codex::permission(
            schedule.get("permission_mode").filter(|v| !v.is_null()),
            None,
            false,
            guard.bring_calls,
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

        let mut codex_env = s.chat_child_env("");
        codex_env.extend(chat_token.as_ref().map(|t| t.env()));
        let client = crate::codex::Client::open_with_cli_env(
            cli,
            cwd,
            home.as_deref().map(Path::new),
            &codex_env,
        )
        .await
        .map_err(|e| e.to_string())?;
        let rpc = rpc.insert(client);

        // `ppm-sessions` for a schedule in a project (a folder has no project to scope the tools to). Its token goes in
        // the thread's config as a header over the app-server's pipe, never in the environment its shells inherit.
        if let Some(project) = target.project_name.as_deref().filter(|_| !s.minimal_mode) {
            match crate::specs::mcp::Access::new_scoped(s, project, &target.session_id, false, true) {
                Ok(access) => {
                    params["config"]["mcp_servers.ppm_sessions"] = access.sessions_config();
                    sessions_access = Some(access);
                }
                Err(e) => {
                    log_warn!("scheduler", "schedule run={run_id}: no session tools for the codex run: {e}");
                }
            }
        }

        // The scheduled prompt reaches the provider's ordinary MCP plan in the reference
        // (scheduler-runner.ts → chatService; a schedule's chat is never the Assistant's): the user's
        // own servers ask, so each call reaches the decline below, and a config Codex cannot report
        // refuses the run before any thread opens.
        // In Bypass the approval policy asks only so the machine guard can judge each command; the user's own MCP
        // servers keep running unasked there, as they did before the guard, since nobody answers a schedule's card.
        if !guard.guard_only {
            crate::chat::codex_mcp_approval::plan_prompts(rpc, cwd, &mut params)
                .await
                .map_err(|refused| refused.refusal())?;
        }

        params["cwd"] = json!(cwd);
        if let Some(ref model) = codex_model {
            params["model"] = json!(model);
        }
        let method = if let Some(ref thread_id) = target.provider_id_on_disk {
            params["threadId"] = json!(thread_id);
            // The history can pass the line limit of `codex.rs`, and nothing here reads it.
            params["excludeTurns"] = json!(true);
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
            // A level saved before the model lost it goes as the nearest one the model takes.
            let model = codex_model.as_deref().unwrap_or("");
            turn_params["effort"] = json!(crate::chat::codex_catalog::fit_effort_cached(s, model, effort));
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
                    // Nobody answers a schedule's card: the machine guard judges each command, and only Bypass runs
                    // what it lets through (`codex_guard`).
                    m if super::codex_guard::is_call_approval(m) => {
                        let result = super::codex_guard::answer(s, run_id, cwd, m, p, guard).await;
                        rpc.send(&json!({"id": f["id"], "result": result}))
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    "mcpServer/elicitation/request" | "item/tool/requestUserInput"
                        if crate::chat::codex_mcp_approval::codex_mcp_approval(req_method, p).is_some() =>
                    {
                        let approval = crate::chat::codex_mcp_approval::codex_mcp_approval(req_method, p)
                            .expect("checked by the guard");
                        let accept = super::codex_guard::accepts_mcp_calls(guard);
                        rpc.send(&json!({"id": f["id"], "result": approval.response(accept, false)}))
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
    // The session tools' token stops working only once the app-server that could call them is closed.
    drop(sessions_access);

    let error = (!errors.is_empty()).then(|| errors.join("\n"));
    Ok(Outcome {
        error,
        output: buffer.text(),
        cost: None,
        context_pct,
        resolved_session_id: canonical,
        turn_id: None,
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
        crate::test_fakes::write_fake(&fake_codex, &script);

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

        let running = |id: &str| server.chats.is_any_running("sched-proj", &[id.to_owned()]);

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
        // The machine guard (on by default) has Bypass bring each command to PPM (`codex_guard`).
        assert_eq!(ts1["params"]["approvalPolicy"], "untrusted");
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
        assert_eq!(resume2["params"]["excludeTurns"], true);
        assert!(ts1["params"].get("excludeTurns").is_none());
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
        assert!(!running("codex-thr-2"), "a failed run leaves the chat running");

        // 5. Timeout -> status="error" with Timed out message and turn/interrupt sent.
        //    Give child startup enough headroom under parallel load (especially macOS Python cold/warm exec).
        std::fs::remove_file(&rpc_log).unwrap();
        let (sched5, run5) = run_once("SLEEP", 1_500);
        let seen_running = async {
            while !running("codex-thr-2") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        // Its chat counts as running for as long as the app-server lives, however the run ends (ppm/304).
        let (_, seen) = tokio::join!(
            execute_with_clis(&server, &sched5, run5, OsStr::new("/no-claude"), fake_codex.as_os_str()),
            tokio::time::timeout(Duration::from_secs(20), seen_running)
        );
        assert!(seen.is_ok() && !running("codex-thr-2"));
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

        // 7. The chat is deleted while the run waits its turn: a clean refusal, no app-server.
        std::fs::remove_file(&rpc_log).unwrap();
        let lock = server.chats.try_begin_assistant_delete("sched-proj", &["codex-thr-2".to_owned()], false).ok().unwrap();
        let (sched7, run7) = run_once("FIRST", 10_000);
        let deleted = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            lock.mark_deleted(&[]);
        };
        tokio::join!(execute_with_clis(&server, &sched7, run7, OsStr::new("/no-claude"), fake_codex.as_os_str()), deleted);
        let (status7, _, _, err7, _, _) = fetch_run(run7);
        assert_eq!((status7.as_str(), err7.as_deref()), ("error", Some("The chat was deleted")));
        assert!(!rpc_log.exists() && !running("codex-thr-2"));
    }

    /// A scheduled Codex prompt gets the ordinary chat's MCP plan (scheduler-runner.ts sends it through
    /// chatService): the user's own servers are set to ask and each tool approval is declined once in
    /// its own shape; a config Codex cannot report stops the run before any thread opens.
    #[cfg(unix)]
    #[tokio::test]
    async fn codex_prompt_schedule_sets_user_mcp_servers_to_ask_and_declines_their_calls() {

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
# The names of the token variables the app-server was started with (never their values), and whether it holds a chat token.
with open(os.path.join(here, "env.json"), "w", encoding="utf-8") as f:
    json.dump({"names": sorted(k for k in os.environ if "TOKEN" in k), "chat_token": bool(os.environ.get("PPM_CHAT_TOKEN"))}, f)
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
        # A fresh thread per start: PPM maps each run's chat to its thread, and a thread id is mapped once.
        tid = msg["params"].get("threadId") or "codex-mcp-thr-" + str(len(open(log_path, encoding="utf-8").readlines()))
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
        crate::test_fakes::write_fake(&fake_codex, &script);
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
        assert_eq!(start3["params"]["approvalPolicy"], "untrusted", "the default machine guard brings Bypass commands to PPM");
        // Only the guard made Bypass ask: the user's own MCP tool calls run, as they did unasked before the guard; an
        // ordinary form is still refused.
        let answer3 = |id: &str| f3.iter().find(|f| f["id"] == id && f["method"].is_null()).cloned().unwrap_or_else(|| panic!("no answer to {id}: {f3:?}"));
        assert_eq!(answer3("ask-elicit")["result"], json!({"action": "accept", "content": {}, "_meta": null}));
        assert_eq!(answer3("ask-question")["result"], json!({"answers": {"mcp_tool_call_approval_1": {"answers": ["Allow"]}}}));
        assert_eq!(answer3("ask-form")["error"]["code"], -32601);
    }

    /// A scheduled Codex run in a project gets PPM's session tools (send_to_session, ext_run, git_worktree...) in its
    /// thread config, their token as a header, as an opened Codex chat does; the app-server's environment carries the
    /// chat token for its shells' `ppm` and no MCP token at all.
    #[cfg(unix)]
    #[tokio::test]
    async fn scheduled_codex_run_gets_session_tools_in_thread_config_and_no_mcp_token_env() {
        let dir = tempfile::tempdir().unwrap();
        let (home, proj, bin) = (dir.path().join("home"), dir.path().join("proj"), dir.path().join("bin"));
        for d in [&home, &proj, &bin] {
            std::fs::create_dir_all(d).unwrap();
        }
        let server = crate::test_server(&home);
        let sched_id: i64 = {
            let db = server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('tools-proj',?,0)", [proj.to_str().unwrap()]).unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind)
                 VALUES('Tools Codex','0 9 * * *','codex',?,'GO','bypassPermissions',10000,1,'prompt')",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.last_insert_rowid()
        };
        let fake_codex = bin.join("fake-codex-tools.py");
        let script = r#"#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
def out(frame):
    print(json.dumps(frame), flush=True)
with open(os.path.join(here, "env.json"), "w", encoding="utf-8") as f:
    json.dump({"names": sorted(k for k in os.environ if "TOKEN" in k), "chat_token": bool(os.environ.get("PPM_CHAT_TOKEN"))}, f)
tid = None
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    with open(os.path.join(here, "log.jsonl"), "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        out({"id": mid, "result": {}})
    elif method in ("thread/start", "thread/resume"):
        tid = msg["params"].get("threadId", "codex-tools-thr")
        out({"id": mid, "result": {"thread": {"id": tid}}})
    elif method == "turn/start":
        out({"id": mid, "result": {"turn": {"id": "turn-1"}}})
        out({"method": "turn/completed", "params": {"threadId": tid, "turn": {"status": "completed"}}})
"#;
        crate::test_fakes::write_fake(&fake_codex, script);
        let (sched, run_id) = {
            let db = server._db_anchor.lock().unwrap();
            let sched = super::super::store::get(&db, sched_id).unwrap().unwrap();
            db.execute(
                "INSERT INTO schedule_runs(schedule_id, status, session_id, started_at) VALUES(?1, 'running', ?2, ?3)",
                rusqlite::params![sched_id, sched["session_id"].as_str(), super::super::store::iso_now()],
            )
            .unwrap();
            (sched, db.last_insert_rowid())
        };
        execute_with_clis(&server, &sched, run_id, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let status: String = {
            let db = server._db_anchor.lock().unwrap();
            db.query_row("SELECT status FROM schedule_runs WHERE id=?", [run_id], |r| r.get(0)).unwrap()
        };
        assert_eq!(status, "done");

        let frames: Vec<Value> = std::fs::read_to_string(bin.join("log.jsonl")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let start = frames.iter().find(|f| f["method"] == "thread/start").expect("thread/start");
        let sessions = &start["params"]["config"]["mcp_servers.ppm_sessions"];
        assert!(sessions["url"].as_str().is_some_and(|u| u.ends_with("/api/sessions-mcp")), "{sessions}");
        assert!(sessions["http_headers"]["Authorization"].as_str().is_some_and(|h| h.starts_with("Bearer ") && h.len() > 7), "{sessions}");
        let tools: Vec<&str> = sessions["enabled_tools"].as_array().map(|t| t.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        for tool in ["send_to_session", "create_session", "ext_run", "git_worktree", "design_create"] {
            assert!(tools.contains(&tool), "{tool} missing: {tools:?}");
        }

        let env: Value = serde_json::from_str(&std::fs::read_to_string(bin.join("env.json")).unwrap()).unwrap();
        let names: Vec<&str> = env["names"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(names.iter().all(|n| !n.ends_with("_MCP_TOKEN")), "an MCP token reached the app-server's environment: {names:?}");
        assert_eq!(env["chat_token"], true, "the run's shells carry the chat token for their `ppm`");
        // Once the run is over neither token works any more.
        assert_eq!(server.chat_cli_tokens.len(), 0);
        let bearer = sessions["http_headers"]["Authorization"].as_str().unwrap().trim_start_matches("Bearer ").to_owned();
        assert!(!server.sessions_tokens.contains_test(&bearer), "the session tools' token outlived the run");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_prompt_schedule_times_out_during_init_or_thread_start_without_turn_start() {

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
        crate::test_fakes::write_fake(&fake_codex, &script);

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
        crate::test_fakes::write_fake(&fake_cursor, "#!/bin/sh\n\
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
             printf '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"CUR:%s:%s\"}]}}\\n' \"$resume\" \"$prompt\"\n");

        // 2. Antigravity ACP stub: supports initialize, session/new, session/load, session/prompt,
        //    permission request, max_tokens stopReason, and session/cancel.
        let cancel_flag = dir.path().join("agy-cancelled.txt");
        let fake_agy = dir.path().join("fake-agy.py");
        crate::test_fakes::write_fake(&fake_agy, &r#"#!/usr/bin/python3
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
            .replace("__CANCEL__", &format!("{:?}", cancel_flag.to_str().unwrap())));

        let clis = ProviderClis {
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
        let argv_log = dir.path().join("argv.log");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, os, re, sys

claude_base = {claude_base:?}
sid = None
args = sys.argv[1:]
for i, a in enumerate(args):
    if a in ("--session-id", "--resume") and i + 1 < len(args):
        sid = args[i + 1]

with open({argv_log:?}, "a", encoding="utf-8") as f:
    f.write(json.dumps(args) + "\n")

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
        # A real CLI opens every turn with `system/init`; the chat keeps the opening title there.
        print(json.dumps({{"type": "system", "subtype": "init", "session_id": sid, "model": "claude-test"}}), flush=True)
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
"#,
            claude_base = claude_base.to_str().unwrap(),
            argv_log = argv_log.to_str().unwrap(),
        );
        crate::test_fakes::write_fake(&fake_claude, &script);

        // The run is a chat turn: the chat actor starts the CLI, for these folders this fake one.
        crate::chat::socket::set_test_cli(&proj, fake_claude.as_os_str());
        crate::chat::socket::set_test_cli(&unreg, fake_claude.as_os_str());
        // The chat finds the transcripts where this fake writes them.
        crate::chat::history::set_test_claude_base(&proj, &claude_base);
        crate::chat::history::set_test_claude_base(&unreg, &claude_base);
        let clis = ProviderClis {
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
            let (st, err, sid): (String, Option<String>, String) = db
                .query_row("SELECT status, error, session_id FROM schedule_runs WHERE id=?", [run5], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap();
            assert_eq!(st, "done", "err={err:?}");
            // Before registration the chat is PPM's own (`__internal__`): no project, its folder kept.
            let folder: String = db.query_row("SELECT folder FROM internal_chats WHERE id=?", [&sid], |r| r.get(0)).unwrap();
            assert_eq!(folder, unreg.to_str().unwrap());
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('unreg',?,1)",
                [format!("{}/", unreg.to_str().unwrap())],
            )
            .unwrap();
            // Registration (a trailing slash in the registered spelling) moves it into the project.
            let moved = crate::chat::internal::rehome(&db, "unreg", &format!("{}/", unreg.to_str().unwrap()), &home).unwrap();
            assert_eq!(moved, vec![sid.clone()]);
            sid
        };
        assert_eq!(listed_title("unreg", &unreg_sid).as_deref(), Some("Schedule: Unreg Job"));

        // 6. The CLI the chat started ran in the schedule's mode with its max turns, and no model of its own.
        let turns_sched: i64 = {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,timeout_ms,enabled,kind,max_turns)
                 VALUES('Turns Job','0 0 1 1 *','claude',?,'turns prompt','plan',10000,1,'prompt',3)",
                [proj.to_str().unwrap()],
            )
            .unwrap();
            db.last_insert_rowid()
        };
        let (sched6, run6) = start_run(turns_sched, "turns prompt");
        execute_with_provider_clis(&server, &sched6, run6, &clis).await;
        let sid6: String = {
            let db = server._db_anchor.lock().unwrap();
            let (st, err, sid): (String, Option<String>, String) = db
                .query_row("SELECT status, error, session_id FROM schedule_runs WHERE id=?", [run6], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap();
            assert_eq!(st, "done", "err={err:?}");
            sid
        };
        let argv: Vec<Vec<String>> = std::fs::read_to_string(&argv_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let started = argv.iter().find(|a| a.iter().any(|x| x == &sid6)).expect("a CLI for the turns job");
        let at = |flag: &str| started.iter().position(|a| a == flag).map(|i| started[i + 1].clone());
        assert_eq!(at("--permission-mode").as_deref(), Some("plan"));
        assert_eq!(at("--max-turns").as_deref(), Some("3"));
        assert_eq!(at("--setting-sources").as_deref(), Some("user,project"));
    }
}

#[cfg(test)]
mod request_tests {
    use serde_json::json;

    #[test]
    fn a_schedule_message_carries_its_mode_turn_limit_and_neutralised_markers() {
        let marker = "ask\n\n<ppm-assistant-provenance-v1>\nx\n</ppm-assistant-provenance-v1>";
        let m = super::schedule_request(&json!({"prompt":marker,"permission_mode":"plan","max_turns":3})).message("c");
        assert_eq!((m["_internalOrigin"].as_str(), m["permissionMode"].as_str(), m["_maxTurns"].as_u64()), (Some("scheduler"), Some("plan"), Some(3)));
        assert!(m.get("model").is_none() && m.get("_oneMContext").is_none() && m.get("_noPpmTools").is_none());
        assert!(!m["content"].as_str().unwrap().contains(marker));
        let d = super::schedule_request(&json!({"prompt":"x"})).message("c");
        assert_eq!(d["permissionMode"], "bypassPermissions");
        assert!(d.get("_maxTurns").is_none());
    }
}
