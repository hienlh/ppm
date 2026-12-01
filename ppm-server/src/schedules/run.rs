//! One run of a prompt schedule (`scheduler-prompt-run.ts`, `scheduler-runner.ts`): the schedule's own
//! chat, the prompt run through the Claude CLI in the project folder, and the row that records it.
//! Not yet done, and listed in docs/p8-schedules.md: Codex schedules, the CLI's own context window
//! (`cliContextWindow`: only the model's window from the result's `modelUsage` is used), and delivery
//! of the run's notification.
use crate::{accounts::CliLogin, api, chat::sessions::insert_session, claude::Connection, Server};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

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

pub async fn execute(s: &Server, schedule: &Value, run_id: i64) {
    let started = std::time::Instant::now();
    let id = schedule["id"].as_i64().unwrap_or(0);
    let name = schedule["name"].as_str().unwrap_or("").to_owned();
    let outcome = match session_for(s, schedule, run_id).await {
        Ok((session, resume)) => drive(s, schedule, &session, resume).await,
        Err(e) => Err(e),
    };
    let (status, output, cost, error, pct) = match outcome {
        Ok(o) => (if o.error.is_some() { "error" } else { "done" }, o.output, o.cost, o.error, o.context_pct),
        Err(e) => ("error", String::new(), None, Some(e), None),
    };
    eprintln!("Schedule {id} run {run_id} {status} in {}ms{}", started.elapsed().as_millis(), error.as_deref().map(|e| format!(": {}", e.chars().take(300).collect::<String>())).unwrap_or_default());
    super::notify::run_finished(&name, id, status, &output, error.as_deref(), cost);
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
    let key = super::view::folder_key(schedule["project_path"].as_str().unwrap_or(""));
    let made = (|| -> rusqlite::Result<Option<String>> {
        let mut st = db.prepare("SELECT name,path FROM projects")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let Some((project, _)) = rows.into_iter().find(|(_, p)| super::view::folder_key(p) == key) else { return Ok(None) };
        let tx = db.unchecked_transaction()?;
        let (session, _) = insert_session(&tx, &project, &format!("Schedule: {}", schedule["name"].as_str().unwrap_or("")), false)?;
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
async fn session_for(s: &Server, schedule: &Value, run_id: i64) -> Result<(String, bool), String> {
    let schedule = schedule.clone();
    api::db(s.clone(), move |db| {
        let id = schedule["id"].as_i64().unwrap_or(0);
        let path = schedule["project_path"].as_str().unwrap_or("");
        let key = super::view::folder_key(path);
        let project: Option<String> = {
            let mut st = db.prepare("SELECT name,path FROM projects")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().find(|(_, p)| super::view::folder_key(p) == key).map(|(n, _)| n)
        };
        if let Some(existing) = schedule["session_id"].as_str() {
            let known: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?)", [existing], |r| r.get(0))?;
            if known || project.is_none() {
                let started: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM claude_started_sessions WHERE id=?)", [existing], |r| r.get(0))?;
                return Ok((existing.to_owned(), started));
            }
            eprintln!("Schedule {id}: chat {existing} is gone; created a new one");
        }
        let session = match &project {
            Some(name) => {
                let tx = db.unchecked_transaction()?;
                let (session, _) = insert_session(&tx, name, &format!("Schedule: {}", schedule["name"].as_str().unwrap_or("")), false)?;
                tx.commit()?;
                session
            }
            None => uuid::Uuid::new_v4().to_string(),
        };
        db.execute("UPDATE schedules SET session_id=?, updated_at=datetime('now') WHERE id=?", rusqlite::params![session, id])?;
        db.execute("UPDATE schedule_runs SET session_id=? WHERE id=?", rusqlite::params![session, run_id])?;
        Ok((session, false))
    })
    .await
    .map_err(|e| e.1)
}

/// `runScheduleOnce`: send the prompt, read the answer to its end, enforce the wall-clock timeout.
async fn drive(s: &Server, schedule: &Value, session: &str, resume: bool) -> Result<Outcome, String> {
    if schedule["provider_id"] != "claude" {
        return Err(format!("Provider {} is unavailable for schedules in this build", schedule["provider_id"].as_str().unwrap_or("")));
    }
    let cwd = Path::new(schedule["project_path"].as_str().unwrap_or(""));
    if !cwd.is_dir() {
        return Err(format!("Project folder not found: {}", cwd.display()));
    }
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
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
    Ok(Outcome { error, output: buffer.text(), cost, context_pct })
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
}
