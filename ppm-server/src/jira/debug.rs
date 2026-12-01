//! Automated Jira debug session queue, concurrency cap, cancellation, and resume.
use super::db;
use crate::{api, Server};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

const MAX_CONCURRENT: usize = 2;
const MAX_PER_PROJECT: usize = 1;
const MAX_STDERR_BYTES: usize = 4096;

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

        let session_id = if item.resume && result.session_id.is_some() {
            result.session_id.clone().unwrap()
        } else {
            let sid = uuid::Uuid::new_v4().to_string();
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
            let sid_c = sid.clone();
            let pn_c = proj_name.clone();
            let _ = api::db(s.clone(), move |c| {
                c.execute(
                    "INSERT INTO chat_sessions (id, project, title, created) VALUES (?1, ?2, ?3, datetime('now'))",
                    rusqlite::params![sid_c, pn_c, title],
                )?;
                Ok(())
            })
            .await;
            sid
        };

        let sid_c = session_id.clone();
        let _ = api::db(s.clone(), move |c| {
            db::update_result_status(c, rid, "running", Some(&sid_c), None)
        })
        .await;
        broadcast_status_change(&s, rid, &result.issue_key, "running", Some(&session_id));

        let run_res = run_claude_debug_turn(
            Path::new(&proj_path),
            &session_id,
            item.resume,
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
            Ok(text) => {
                let summary = if text.trim().is_empty() {
                    "Debug session completed (no text output)".to_string()
                } else {
                    text.chars().take(500).collect()
                };
                let sid_c = session_id.clone();
                let sum_c = summary.clone();
                let _ = api::db(s.clone(), move |c| {
                    db::update_result_status(c, rid, "done", Some(&sid_c), Some(&sum_c))
                })
                .await;
                broadcast_status_change(&s, rid, &result.issue_key, "done", Some(&session_id));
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

async fn run_claude_debug_turn(
    cwd: &Path,
    session_id: &str,
    resume: bool,
    prompt: &str,
    abort_rx: &mut watch::Receiver<bool>,
) -> Result<String, String> {
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    let mut cmd = Command::new(cli);
    cmd.current_dir(cwd)
        .args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--input-format",
            "stream-json",
            "--permission-mode",
            "bypassPermissions",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if resume {
        cmd.args(["--resume", session_id]);
    } else {
        cmd.args(["--session-id", session_id]);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start claude: {e}"))?;
    if let Some(mut stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut kept = Vec::with_capacity(MAX_STDERR_BYTES);
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if kept.len() < MAX_STDERR_BYTES {
                    let room = MAX_STDERR_BYTES - kept.len();
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
            }
        });
    }
    let mut stdin = child.stdin.take().unwrap();
    let msg = json!({
        "type": "user",
        "session_id": session_id,
        "message": { "role": "user", "content": prompt },
    });
    let _ = stdin.write_all(format!("{msg}\n").as_bytes()).await;
    drop(stdin);

    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut last_text = String::new();
    loop {
        let mut line = String::new();
        tokio::select! {
            biased;
            _ = abort_rx.changed() => {
                if *abort_rx.borrow() {
                    let _ = child.kill().await;
                    return Err("Cancelled by user".into());
                }
            }
            res = reader.read_line(&mut line) => {
                match res {
                    Ok(0) => break,
                    Ok(_) => {
                        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                            continue;
                        };
                        match v["type"].as_str() {
                            Some("stream_event") => {
                                let ev = &v["event"];
                                if ev["type"] == "content_block_delta" && ev["delta"]["type"] == "text_delta" {
                                    if let Some(t) = ev["delta"]["text"].as_str() {
                                        last_text = t.to_string();
                                    }
                                }
                            }
                            Some("assistant") => {
                                let mut text = String::new();
                                for b in v["message"]["content"].as_array().into_iter().flatten() {
                                    if b["type"] == "text" {
                                        if let Some(t) = b["text"].as_str() {
                                            text.push_str(t);
                                        }
                                    }
                                }
                                if !text.is_empty() {
                                    last_text = text;
                                }
                            }
                            Some("result") => {
                                if v["is_error"].as_bool() == Some(true) {
                                    let err = v["errors"]
                                        .as_array()
                                        .and_then(|a| a.first())
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("Debug session failed");
                                    let _ = child.wait().await;
                                    return Err(err.to_string());
                                }
                                if last_text.is_empty() {
                                    if let Some(r) = v["result"].as_str() {
                                        last_text = r.to_string();
                                    }
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                    Err(e) => {
                        let _ = child.kill().await;
                        return Err(e.to_string());
                    }
                }
            }
        }
    }
    let _ = child.wait().await;
    Ok(last_text)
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
