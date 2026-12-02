//! One run of a prompt schedule (`scheduler-prompt-run.ts`, `scheduler-runner.ts`): the schedule's own
//! chat, the prompt run through the Claude or Codex CLI in the project folder, and the row that records it.
//! Remaining gaps: the CLI's own context window (`cliContextWindow`: only the model's window from the
//! result's `modelUsage` is used).
use crate::{accounts::CliLogin, api, chat::sessions::insert_session, claude::Connection, Server};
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

struct Outcome {
    error: Option<String>,
    output: String,
    cost: Option<f64>,
    context_pct: Option<f64>,
    resolved_session_id: Option<String>,
}

struct SessionTarget {
    session_id: String,
    in_chat_sessions: bool,
    codex_thread: Option<String>,
    resume: bool,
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
    let claude_cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    let codex_cli = std::env::var_os("PPM_RS_CODEX_CLI").unwrap_or_else(|| "codex".into());
    execute_with_clis(s, schedule, run_id, &claude_cli, &codex_cli).await;
}

async fn execute_with_clis(
    s: &Server,
    schedule: &Value,
    run_id: i64,
    claude_cli: &OsStr,
    codex_cli: &OsStr,
) {
    let started = std::time::Instant::now();
    let id = schedule["id"].as_i64().unwrap_or(0);
    let outcome = match session_for(s, schedule, run_id).await {
        Ok(target) => drive_with_clis(s, schedule, run_id, &target, claude_cli, codex_cli).await,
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
    let codex = schedule["provider_id"] == "codex";
    let key = super::view::folder_key(schedule["project_path"].as_str().unwrap_or(""));
    let made = (|| -> rusqlite::Result<Option<String>> {
        let mut st = db.prepare("SELECT name,path FROM projects")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let Some((project, _)) = rows.into_iter().find(|(_, p)| super::view::folder_key(p) == key) else { return Ok(None) };
        let tx = db.unchecked_transaction()?;
        let (session, _) = insert_session(&tx, &project, &format!("Schedule: {}", schedule["name"].as_str().unwrap_or("")), codex)?;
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
async fn session_for(s: &Server, schedule: &Value, run_id: i64) -> Result<SessionTarget, String> {
    let schedule = schedule.clone();
    api::db(s.clone(), move |db| {
        let id = schedule["id"].as_i64().unwrap_or(0);
        let codex = schedule["provider_id"] == "codex";
        let path = schedule["project_path"].as_str().unwrap_or("");
        let key = super::view::folder_key(path);
        let project: Option<String> = {
            let mut st = db.prepare("SELECT name,path FROM projects")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().find(|(_, p)| super::view::folder_key(p) == key).map(|(n, _)| n)
        };
        if let Some(existing) = schedule["session_id"].as_str() {
            if codex {
                let row: Option<(String, Option<String>)> = db
                    .query_row(
                        "SELECT s.id, c.thread_id FROM chat_sessions s
                         LEFT JOIN codex_sessions c ON c.id = s.id
                         WHERE s.id = ?1 OR c.thread_id = ?1",
                        [existing],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((chat_id, thread_id)) = row {
                    return Ok(SessionTarget {
                        session_id: chat_id,
                        in_chat_sessions: true,
                        resume: thread_id.is_some(),
                        codex_thread: thread_id,
                    });
                }
                if project.is_none() {
                    return Ok(SessionTarget {
                        session_id: existing.to_owned(),
                        in_chat_sessions: false,
                        codex_thread: Some(existing.to_owned()),
                        resume: true,
                    });
                }
                eprintln!("Schedule {id}: chat {existing} is gone; created a new one");
            } else {
                let known: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?)", [existing], |r| r.get(0))?;
                if known || project.is_none() {
                    let started: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM claude_started_sessions WHERE id=?)", [existing], |r| r.get(0))?;
                    return Ok(SessionTarget {
                        session_id: existing.to_owned(),
                        in_chat_sessions: known,
                        codex_thread: None,
                        resume: started,
                    });
                }
                eprintln!("Schedule {id}: chat {existing} is gone; created a new one");
            }
        }
        let (session, in_chat_sessions) = match &project {
            Some(name) => {
                let tx = db.unchecked_transaction()?;
                let (session, _) = insert_session(&tx, name, &format!("Schedule: {}", schedule["name"].as_str().unwrap_or("")), codex)?;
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
            codex_thread: None,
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
    claude_cli: &OsStr,
    codex_cli: &OsStr,
) -> Result<Outcome, String> {
    let provider = schedule["provider_id"].as_str().unwrap_or("claude");
    match provider {
        "claude" => drive_claude(s, schedule, &target.session_id, target.resume, claude_cli).await,
        "codex" => drive_codex(s, schedule, run_id, target, codex_cli).await,
        other => Err(format!("Provider {other} is unavailable for schedules in this build")),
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
    let mut args: Vec<String> = vec![
        if resume { "--resume" } else { "--session-id" }.into(),
        session.into(),
        "--permission-mode".into(),
        schedule["permission_mode"].as_str().unwrap_or("bypassPermissions").into(),
    ];
    if let Some(turns) = schedule["max_turns"].as_i64() {
        args.extend(["--max-turns".into(), turns.to_string()]);
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut conn = Connection::spawn(cli.as_ref(), cwd, &CliLogin::default(), &refs).map_err(|e| e.to_string())?;
    conn.initialize().await.map_err(|e| e.to_string())?;
    if !resume {
        let id = session.to_owned();
        let _ = api::db(s.clone(), move |db| {
            db.execute("INSERT OR IGNORE INTO claude_started_sessions(id) SELECT id FROM chat_sessions WHERE id=?", [id])?;
            Ok(())
        })
        .await;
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
            false,
        )
        .map_err(|e| e.1)?;

        let account = crate::accounts::session_login(s.clone(), target.session_id.clone(), "codex")
            .await
            .map_err(|e| e.1)?;
        let home = account.as_ref().map(|(_, home)| home.clone());
        if let (Some(dir), Some(thread_id)) = (&home, &target.codex_thread) {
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

        let client = crate::codex::Client::open_with_cli(
            cli,
            cwd,
            home.as_deref().map(Path::new),
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let rpc = rpc.insert(client);

        params["cwd"] = json!(cwd);
        if let Some(ref model) = codex_model {
            params["model"] = json!(model);
        }
        let method = if let Some(ref thread_id) = target.codex_thread {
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
        if target.codex_thread.is_none() {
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

        // 6. Unsupported provider -> status="error".
        let mut unsupported = sched5.clone();
        unsupported["provider_id"] = json!("antigravity");
        let (_, run6) = run_once("FIRST", 10_000);
        execute_with_clis(&server, &unsupported, run6, OsStr::new("/no-claude"), fake_codex.as_os_str()).await;
        let (status6, _, _, err6, _, _) = fetch_run(run6);
        assert_eq!(status6, "error");
        assert!(err6.as_deref().unwrap_or("").contains("unavailable for schedules"));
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
}
