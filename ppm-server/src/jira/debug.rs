//! Automated Jira debug session queue, concurrency cap, cancellation, and resume.
use super::db;
use crate::{api, Server};
use rusqlite::OptionalExtension;
use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast::error::RecvError, watch};

const MAX_CONCURRENT: usize = 2;
const MAX_PER_PROJECT: usize = 1;
const CANCEL_SETTLE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
struct QueueItem {
    result_id: i64,
    prompt: Option<String>,
    resume: bool,
}

#[derive(Default)]
struct DebugInner {
    queue: VecDeque<QueueItem>,
    active: HashMap<i64, watch::Sender<bool>>,
    active_by_project: HashMap<String, usize>,
    enqueued_ids: HashSet<i64>,
}

#[derive(Clone, Default)]
pub struct JiraDebugManager {
    inner: Arc<Mutex<DebugInner>>,
}

impl JiraDebugManager {
    pub async fn enqueue(
        &self,
        s: &Server,
        result_id: i64,
        prompt_override: Option<String>,
    ) -> Result<(), String> {
        {
            let inner = self.inner.lock().unwrap();
            if inner.enqueued_ids.contains(&result_id) {
                return Ok(());
            }
        }
        let result = api::db(s.clone(), move |c| db::get_result_by_id(c, result_id))
            .await
            .map_err(|e| e.1)?
            .ok_or_else(|| "Result not found".to_string())?;
        if result.status != "pending" && result.status != "failed" {
            return Err(format!(
                "Result status is \"{}\", expected \"pending\" or \"failed\"",
                result.status
            ));
        }

        {
            let mut inner = self.inner.lock().unwrap();
            if !inner.enqueued_ids.insert(result_id) {
                return Ok(());
            }
            inner.queue.push_back(QueueItem {
                result_id,
                prompt: prompt_override,
                resume: false,
            });
        }

        let _ = api::db(s.clone(), move |c| {
            db::update_result_status(c, result_id, "queued", None, None)
        })
        .await;
        broadcast_status_change(s, result_id, &result.issue_key, "queued", None);
        self.process_queue(s.clone()).await;
        Ok(())
    }

    pub async fn resume_debug(
        &self,
        s: &Server,
        result_id: i64,
        prompt: Option<String>,
    ) -> Result<(), String> {
        {
            let inner = self.inner.lock().unwrap();
            if inner.enqueued_ids.contains(&result_id) {
                return Ok(());
            }
        }
        let result = api::db(s.clone(), move |c| db::get_result_by_id(c, result_id))
            .await
            .map_err(|e| e.1)?
            .ok_or_else(|| "Result not found".to_string())?;
        if result.status != "failed" {
            return Err("Only failed results can be resumed".into());
        }
        if result.session_id.is_none() {
            return Err("No session to resume — use debug instead".into());
        }

        {
            let mut inner = self.inner.lock().unwrap();
            if !inner.enqueued_ids.insert(result_id) {
                return Ok(());
            }
            inner.queue.push_back(QueueItem {
                result_id,
                prompt: Some(prompt.unwrap_or_else(|| {
                    "Continue debugging. The previous session was interrupted before completing."
                        .into()
                })),
                resume: true,
            });
        }

        let _ = api::db(s.clone(), move |c| {
            db::update_result_status(c, result_id, "queued", None, None)
        })
        .await;
        broadcast_status_change(s, result_id, &result.issue_key, "queued", None);
        self.process_queue(s.clone()).await;
        Ok(())
    }

    pub async fn cancel_debug(&self, s: &Server, result_id: i64) -> bool {
        enum CancelKind {
            Queued,
            Running(watch::Sender<bool>),
            None,
        }
        let kind = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(pos) = inner.queue.iter().position(|q| q.result_id == result_id) {
                inner.queue.remove(pos);
                inner.enqueued_ids.remove(&result_id);
                CancelKind::Queued
            } else if let Some(tx) = inner.active.get(&result_id).cloned() {
                CancelKind::Running(tx)
            } else {
                CancelKind::None
            }
        };

        match kind {
            CancelKind::None => false,
            CancelKind::Queued => {
                let key = api::db(s.clone(), move |c| {
                    let row = db::get_result_by_id(c, result_id)?;
                    db::update_result_status(c, result_id, "failed", None, Some("Cancelled by user"))?;
                    Ok(row.map(|r| r.issue_key))
                })
                .await
                .ok()
                .flatten();
                if let Some(k) = key {
                    broadcast_status_change(s, result_id, &k, "failed", None);
                }
                true
            }
            CancelKind::Running(tx) => {
                let _ = tx.send(true);
                let key = api::db(s.clone(), move |c| {
                    let row = db::get_result_by_id(c, result_id)?;
                    db::update_result_status(c, result_id, "failed", None, Some("Cancelled by user"))?;
                    Ok(row.map(|r| r.issue_key))
                })
                .await
                .ok()
                .flatten();
                if let Some(k) = key {
                    broadcast_status_change(s, result_id, &k, "failed", None);
                }
                true
            }
        }
    }

    fn spawn_process_queue(&self, s: Server) {
        let mgr = self.clone();
        let fut: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> =
            Box::pin(async move { mgr.process_queue(s).await });
        tokio::spawn(fut);
    }

    async fn process_queue(&self, s: Server) {
        loop {
            let snapshot: Vec<QueueItem> = {
                let inner = self.inner.lock().unwrap();
                if inner.active.len() >= MAX_CONCURRENT || inner.queue.is_empty() {
                    return;
                }
                inner.queue.iter().cloned().collect()
            };

            let mut launched = false;
            for item in snapshot {
                let rid = item.result_id;
                let project = api::db(s.clone(), move |c| Ok(db::resolve_project_for_result(c, rid)))
                    .await
                    .ok()
                    .flatten();

                let Some((proj_path, proj_name)) = project else {
                    let mut inner = self.inner.lock().unwrap();
                    if let Some(pos) = inner.queue.iter().position(|q| q.result_id == rid) {
                        inner.queue.remove(pos);
                    }
                    inner.enqueued_ids.remove(&rid);
                    launched = true;
                    break;
                };

                let abort_rx = {
                    let mut inner = self.inner.lock().unwrap();
                    if inner.active.len() >= MAX_CONCURRENT {
                        return;
                    }
                    if inner.active_by_project.get(&proj_path).copied().unwrap_or(0)
                        >= MAX_PER_PROJECT
                    {
                        continue;
                    }
                    let Some(pos) = inner.queue.iter().position(|q| q.result_id == rid) else {
                        continue;
                    };
                    inner.queue.remove(pos);
                    let (tx, rx) = watch::channel(false);
                    inner.active.insert(rid, tx);
                    *inner.active_by_project.entry(proj_path.clone()).or_insert(0) += 1;
                    rx
                };

                let mgr = self.clone();
                let srv = s.clone();
                tokio::spawn(async move {
                    mgr.run_debug_session(srv, item, proj_path, proj_name, abort_rx)
                        .await;
                });
                launched = true;
                break;
            }
            if !launched {
                return;
            }
        }
    }

    async fn run_debug_session(
        &self,
        s: Server,
        item: QueueItem,
        proj_path: String,
        proj_name: String,
        mut abort_rx: watch::Receiver<bool>,
    ) {
        let rid = item.result_id;
        let loaded = api::db(s.clone(), move |c| {
            let r = db::get_result_by_id(c, rid)?;
            let w = db::resolve_watcher_for_result(c, rid);
            Ok((r, w))
        })
        .await
        .ok();

        let Some((Some(result), watcher)) = loaded else {
            self.cleanup(rid, &proj_path);
            self.spawn_process_queue(s);
            return;
        };

        let prompt = if let Some(p) = item.prompt {
            p
        } else if let Some(tpl) = watcher.and_then(|w| w.prompt_template) {
            tpl.replace("{issue_key}", &result.issue_key)
                .replace("{summary}", result.issue_summary.as_deref().unwrap_or(""))
                .replace("{description}", "(fetched from Jira)")
                .replace("{status}", "")
                .replace("{priority}", "")
        } else {
            format!(
                "Debug Jira issue {}: {}",
                result.issue_key,
                result.issue_summary.as_deref().unwrap_or("No summary")
            )
        };

        let _ = api::db(s.clone(), move |c| {
            db::update_result_status(c, rid, "running", None, None)
        })
        .await;
        broadcast_status_change(&s, rid, &result.issue_key, "running", None);

        let session_res: Result<(String, String), String> = if item.resume
            && result.session_id.is_some()
        {
            let sid = result.session_id.clone().unwrap();
            let sid_c = sid.clone();
            let pn_c = proj_name.clone();
            // Keep an existing session row untouched so its original provider (Claude, Codex,
            // Cursor, or Antigravity) is preserved on resume. Only if no row exists at all,
            // register a default Claude session matching TS `chatService.getSession(id) ?? { providerId: "claude" }`.
            api::db(s.clone(), move |c| {
                let known = lookup_existing_session(c, &sid_c)?;
                let open_id = if let Some(canonical) = known {
                    canonical
                } else {
                    c.execute(
                        "INSERT INTO chat_sessions (id, project, title, created)
                         VALUES (?1, ?2, 'Resumed Chat', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                        rusqlite::params![sid_c, pn_c],
                    )?;
                    sid_c.clone()
                };
                Ok((open_id, sid_c))
            })
            .await
            .map_err(|e| e.1)
        } else {
            let title = format!(
                "[Jira Debug] {}: {}",
                result.issue_key,
                result
                    .issue_summary
                    .as_deref()
                    .unwrap_or("")
                    .chars()
                    .take(50)
                    .collect::<String>()
            );
            let pn_c = proj_name.clone();
            let home_c = (*s.home).clone();
            api::db(s.clone(), move |c| {
                let provider = resolve_default_provider(c, &home_c);
                let sid = insert_provider_session(c, &pn_c, &title, provider)?;
                Ok((sid.clone(), sid))
            })
            .await
            .map_err(|e| e.1)
        };

        let (open_session_id, display_session_id) = match session_res {
            Ok(pair) => pair,
            Err(err_msg) => {
                if !*abort_rx.borrow() {
                    let summary: String = err_msg.chars().take(300).collect();
                    let _ = api::db(s.clone(), move |c| {
                        db::update_result_status(c, rid, "failed", None, Some(&summary))
                    })
                    .await;
                    broadcast_status_change(&s, rid, &result.issue_key, "failed", None);
                }
                self.cleanup(rid, &proj_path);
                self.spawn_process_queue(s);
                return;
            }
        };

        let sid_c = display_session_id.clone();
        let _ = api::db(s.clone(), move |c| {
            db::update_result_status(c, rid, "running", Some(&sid_c), None)
        })
        .await;
        broadcast_status_change(
            &s,
            rid,
            &result.issue_key,
            "running",
            Some(&display_session_id),
        );

        let run_res = run_chat_debug_turn(
            &s,
            &proj_name,
            &open_session_id,
            &display_session_id,
            &prompt,
            &mut abort_rx,
        )
        .await;

        if *abort_rx.borrow() {
            self.cleanup(rid, &proj_path);
            self.spawn_process_queue(s);
            return;
        }

        match run_res {
            Ok((final_session_id, text)) => {
                let summary = if text.trim().is_empty() {
                    "Debug session completed (no text output)".to_string()
                } else {
                    text.chars().take(500).collect()
                };
                let sid_c = final_session_id.clone();
                let sum_c = summary.clone();
                let _ = api::db(s.clone(), move |c| {
                    db::update_result_status(c, rid, "done", Some(&sid_c), Some(&sum_c))
                })
                .await;
                broadcast_status_change(
                    &s,
                    rid,
                    &result.issue_key,
                    "done",
                    Some(&final_session_id),
                );
                let srv = s.clone();
                let payload = crate::notifications::Payload {
                    title: format!("Jira: {}", result.issue_key),
                    body: summary.chars().take(200).collect(),
                    project: proj_name.clone(),
                    session_id: final_session_id,
                    ..Default::default()
                };
                tokio::spawn(async move {
                    let _ = crate::notifications::broadcast(
                        &srv,
                        "jira",
                        payload,
                        crate::notifications::Options::default(),
                    )
                    .await;
                });
            }
            Err(err_msg) => {
                let summary: String = err_msg.chars().take(300).collect();
                let _ = api::db(s.clone(), move |c| {
                    db::update_result_status(c, rid, "failed", None, Some(&summary))
                })
                .await;
                broadcast_status_change(&s, rid, &result.issue_key, "failed", None);
            }
        }

        self.cleanup(rid, &proj_path);
        self.spawn_process_queue(s);
    }

    fn cleanup(&self, result_id: i64, project_path: &str) {
        let mut inner = self.inner.lock().unwrap();
        if inner.active.remove(&result_id).is_none() {
            return;
        }
        inner.enqueued_ids.remove(&result_id);
        let next = inner
            .active_by_project
            .get(project_path)
            .copied()
            .unwrap_or(1)
            .saturating_sub(1);
        if next == 0 {
            inner.active_by_project.remove(project_path);
        } else {
            inner
                .active_by_project
                .insert(project_path.to_string(), next);
        }
    }
}

async fn run_chat_debug_turn(
    s: &Server,
    proj_name: &str,
    open_session_id: &str,
    initial_display_id: &str,
    prompt: &str,
    abort_rx: &mut watch::Receiver<bool>,
) -> Result<(String, String), String> {
    let chat = crate::chat::socket::open_for_delivery(
        s.clone(),
        proj_name.to_string(),
        open_session_id.to_string(),
    )
    .await
    .map_err(|e| e.1)?;

    let mut events = chat.events();
    let client_id = uuid::Uuid::new_v4().to_string();
    chat.submit(json!({
        "type": "message",
        "content": prompt,
        "permissionMode": "bypassPermissions",
        "clientMessageId": client_id,
    }))
    .map_err(|e| e.to_string())?;

    let mut active_session_id = initial_display_id.to_string();
    let mut last_assistant_text = String::new();
    let mut saw_phase_leave = false;

    loop {
        if *abort_rx.borrow() {
            cancel_and_settle(&chat, &mut events).await;
            return Ok((active_session_id, last_assistant_text));
        }
        tokio::select! {
            biased;
            _ = abort_rx.changed() => {
                if *abort_rx.borrow() {
                    cancel_and_settle(&chat, &mut events).await;
                    return Ok((active_session_id, last_assistant_text));
                }
            }
            ev = events.recv() => {
                match ev {
                    Ok(event) => {
                        if !event["parentToolUseId"].is_null() {
                            continue;
                        }
                        match event["type"].as_str() {
                            Some("session_migrated") => {
                                if let Some(new_id) = event["newSessionId"].as_str().filter(|v| !v.is_empty()) {
                                    active_session_id = new_id.to_string();
                                }
                            }
                            Some("text") => {
                                if let Some(content) = event["content"].as_str() {
                                    last_assistant_text = content.to_string();
                                }
                            }
                            Some("done") => {
                                if let Some(done_sid) = event["sessionId"].as_str().filter(|v| !v.is_empty()) {
                                    if done_sid != open_session_id {
                                        active_session_id = done_sid.to_string();
                                    }
                                }
                                return Ok((active_session_id, last_assistant_text));
                            }
                            Some("phase_changed") => {
                                if event["phase"] != "idle" {
                                    saw_phase_leave = true;
                                } else if saw_phase_leave {
                                    return Ok((active_session_id, last_assistant_text));
                                }
                            }
                            _ => {}
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => {
                        return Err("Chat session closed unexpectedly".into());
                    }
                }
            }
        }
    }
}

/// Request cancellation on the underlying chat actor and wait briefly for it to return to `idle`
/// so an immediate `/resume` does not race with a winding-down turn.
async fn cancel_and_settle(
    chat: &crate::chat::socket::DeliveryChat,
    events: &mut tokio::sync::broadcast::Receiver<serde_json::Value>,
) {
    let _ = chat.submit(json!({ "type": "cancel" }));
    let _ = tokio::time::timeout(CANCEL_SETTLE_TIMEOUT, async {
        loop {
            match events.recv().await {
                Ok(ev) => {
                    let ty = ev["type"].as_str().unwrap_or("");
                    if ty == "done" || (ty == "phase_changed" && ev["phase"] == "idle") {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    })
    .await;
}

fn default_ai_provider(db: &rusqlite::Connection) -> String {
    db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| {
        r.get::<_, String>(0)
    })
    .optional()
    .ok()
    .flatten()
    .and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok())
    .and_then(|v| v["default_provider"].as_str().map(str::to_owned))
    .unwrap_or_else(|| "claude".into())
}

/// Resolve the active default provider identically to TS `providerRegistry.getDefault()` +
/// `chat/sessions.rs`: pick the configured `default_provider` when it is registered/available on
/// this host, falling back to `"claude"` otherwise.
fn resolve_default_provider(db: &rusqlite::Connection, home: &std::path::Path) -> &'static str {
    match default_ai_provider(db).as_str() {
        "codex" => "codex",
        "cursor" if crate::cursor::is_available() => "cursor",
        "antigravity" if crate::antigravity::connection::is_available(Some(home)) => "antigravity",
        _ => "claude",
    }
}

fn insert_provider_session(
    db: &mut rusqlite::Connection,
    project: &str,
    title: &str,
    provider: &str,
) -> rusqlite::Result<String> {
    let tx = db.transaction()?;
    let codex = provider == "codex";
    let (sid, _) = crate::chat::sessions::insert_session(&tx, project, title, codex)?;
    if matches!(provider, "cursor" | "antigravity") {
        tx.execute(
            "INSERT INTO other_chat_providers(id, provider) VALUES (?1, ?2)",
            rusqlite::params![sid, provider],
        )?;
    }
    if provider == "cursor" {
        tx.execute("INSERT INTO cursor_sessions(id) VALUES (?1)", [&sid])?;
    } else if provider == "antigravity" {
        tx.execute("INSERT INTO antigravity_sessions(id) VALUES (?1)", [&sid])?;
    }
    tx.commit()?;
    Ok(sid)
}

fn lookup_existing_session(
    db: &rusqlite::Connection,
    sid: &str,
) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT s.id FROM chat_sessions s
         LEFT JOIN codex_sessions cx ON cx.id = s.id
         LEFT JOIN antigravity_sessions ag ON ag.id = s.id
         LEFT JOIN cursor_sessions cur ON cur.id = s.id
         WHERE s.id = ?1 OR cx.thread_id = ?1 OR ag.acp_id = ?1 OR cur.cli_id = ?1",
        [sid],
        |r| r.get(0),
    )
    .optional()
}

fn broadcast_status_change(
    s: &Server,
    result_id: i64,
    issue_key: &str,
    status: &str,
    session_id: Option<&str>,
) {
    let mut payload = json!({
        "type": "jira:status_change",
        "resultId": result_id,
        "issueKey": issue_key,
        "status": status,
    });
    if let Some(sid) = session_id {
        payload["sessionId"] = json!(sid);
    }
    let _ = s.events.send(payload.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> rusqlite::Connection {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE chat_sessions (id TEXT PRIMARY KEY, project TEXT, title TEXT, created TEXT);
             CREATE TABLE codex_sessions (id TEXT PRIMARY KEY, thread_id TEXT);
             CREATE TABLE other_chat_providers (id TEXT PRIMARY KEY, provider TEXT NOT NULL);
             CREATE TABLE cursor_sessions (id TEXT PRIMARY KEY, cli_id TEXT);
             CREATE TABLE antigravity_sessions (id TEXT PRIMARY KEY, acp_id TEXT);",
        )
        .unwrap();
        db
    }

    #[test]
    fn provider_sessions_persist_and_resolve_on_resume() {
        let mut db = test_db();
        let claude_id = insert_provider_session(&mut db, "demo", "Claude", "claude").unwrap();
        let codex_id = insert_provider_session(&mut db, "demo", "Codex", "codex").unwrap();
        let cursor_id = insert_provider_session(&mut db, "demo", "Cursor", "cursor").unwrap();
        let ag_id = insert_provider_session(&mut db, "demo", "Antigravity", "antigravity").unwrap();

        db.execute("UPDATE codex_sessions SET thread_id = 'cx-thread-1' WHERE id = ?1", [&codex_id]).unwrap();
        db.execute("UPDATE cursor_sessions SET cli_id = 'cur-cli-1' WHERE id = ?1", [&cursor_id]).unwrap();
        db.execute("UPDATE antigravity_sessions SET acp_id = 'ag-acp-1' WHERE id = ?1", [&ag_id]).unwrap();

        assert_eq!(lookup_existing_session(&db, &claude_id).unwrap(), Some(claude_id.clone()));
        assert_eq!(lookup_existing_session(&db, "cx-thread-1").unwrap(), Some(codex_id.clone()));
        assert_eq!(lookup_existing_session(&db, "cur-cli-1").unwrap(), Some(cursor_id.clone()));
        assert_eq!(lookup_existing_session(&db, "ag-acp-1").unwrap(), Some(ag_id.clone()));

        let cur_provider: String = db
            .query_row("SELECT provider FROM other_chat_providers WHERE id = ?1", [&cursor_id], |r| r.get(0))
            .unwrap();
        let ag_provider: String = db
            .query_row("SELECT provider FROM other_chat_providers WHERE id = ?1", [&ag_id], |r| r.get(0))
            .unwrap();
        assert_eq!(cur_provider, "cursor");
        assert_eq!(ag_provider, "antigravity");
    }

    #[test]
    fn insert_provider_session_rolls_back_atomically_on_failure_and_retry_creates_one() {
        let mut db = test_db();
        db.execute_batch(
            "CREATE TRIGGER fail_cursor_insert
             BEFORE INSERT ON cursor_sessions
             BEGIN
                 SELECT RAISE(ABORT, 'simulated cursor_sessions failure');
             END;",
        )
        .unwrap();

        let err = insert_provider_session(&mut db, "demo", "Cursor Debug", "cursor")
            .expect_err("final insert trigger must abort transaction");
        assert!(err.to_string().contains("simulated cursor_sessions failure"));

        let count = |db: &rusqlite::Connection, table: &str| -> i64 {
            db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(count(&db, "chat_sessions"), 0, "no orphan chat_sessions row");
        assert_eq!(count(&db, "other_chat_providers"), 0, "no orphan other_chat_providers row");
        assert_eq!(count(&db, "cursor_sessions"), 0, "no cursor_sessions row");

        db.execute_batch("DROP TRIGGER fail_cursor_insert;").unwrap();
        let sid = insert_provider_session(&mut db, "demo", "Cursor Debug", "cursor").unwrap();
        assert_eq!(count(&db, "chat_sessions"), 1);
        assert_eq!(count(&db, "other_chat_providers"), 1);
        assert_eq!(count(&db, "cursor_sessions"), 1);
        assert_eq!(lookup_existing_session(&db, &sid).unwrap(), Some(sid));
    }
}
