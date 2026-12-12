//! The checker on this server (TS `child-check-env.ts`, `child-transcript-locator.ts`, the timer in
//! `ppm-tasks-startup.ts`). It only looks at the child — its live state and its files — and only ever wakes the manager
//! through the same door as "Tell manager now" (`tasks::wake`, an unattended `watch` turn charged to the wake budget),
//! posts an Assistant card, or hands the PPM Assistant a line of news about a memory wait. It hears the chat lifecycle
//! (failed turns, messages, wakes, cards, renames) for the chat alerts.
//!
//! Where a child's transcript is, found without blocking the server: a Claude chat's file is named after its project and
//! id; a Codex chat's rollout is looked up among the account folders, fail-closed on the project's folder and never a
//! child thread's. A miss is remembered for a retry interval, a hit until its file is gone.
use super::chat_alerts::{ChatTarget, MemoryWaitNews};
use super::runner::{Env, Fut, Location, Runner, SessionFacts, WakeAnswer, CHECK_TICK_MS};
use crate::chat::codex_history::HeaderIndex;
use crate::assistant::telegram::ports::{self, Live as LiveState};
use crate::memory_guard::waits::MemoryWait;
use crate::tasks::wake::{self, DeliveryOutcome, Wake};
use crate::{api, Server};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Newest mtime of the `*.jsonl` files in `dir`; `None` when there are none.
pub(crate) fn latest_jsonl_write(dir: &Path) -> Option<i64> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".jsonl"))
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .filter_map(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .max()
}

#[derive(Default)]
struct Locator {
    found: HashMap<String, Location>,
    misses: HashMap<String, i64>,
}

fn claude_location(session_id: &str, project_path: &str) -> Option<Location> {
    let path = crate::assistant::project_scope::claude_transcript_path(session_id, project_path)?;
    let subagents = path.with_extension("").join("subagents");
    Some(Location { path, subagents_dir: Some(subagents) })
}

fn codex_location(db: &Connection, session_id: &str, project_path: &str, headers: &Arc<Mutex<HeaderIndex>>) -> Option<Location> {
    for dir in crate::chat::codex_history::sessions_dirs(db, session_id) {
        // Fail closed, as the ownership check does: a rollout of another folder is not this chat's.
        if let Some(path) = crate::chat::codex_history::find_rollout_indexed(&dir, session_id, project_path, headers) {
            if crate::chat::codex_history::parent_thread_id(&path).is_none() {
                return Some(Location { path, subagents_dir: None });
            }
        }
    }
    None
}

#[derive(Clone)]
pub(crate) struct LiveEnv {
    s: Server,
    locator: Arc<Mutex<Locator>>,
    /// The Codex rollout headers read so far: a chat whose rollout is not found yet is looked for again every check.
    headers: Arc<Mutex<HeaderIndex>>,
}

impl LiveEnv {
    pub(crate) fn new(s: Server) -> Self {
        Self { s, locator: Arc::default(), headers: Arc::default() }
    }
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

impl Env for LiveEnv {
    fn now(&self) -> i64 {
        now_ms()
    }

    fn db<T: Send + 'static>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static) -> Fut<Result<T, String>> {
        let s = self.s.clone();
        Box::pin(async move { api::db(s, move |db| Ok(f(db)?)).await.map_err(|e| e.1) })
    }

    fn live(&self, session_id: &str) -> Option<LiveState> {
        self.s.chats.session_live(session_id)
    }

    fn session(&self, session_id: &str) -> Fut<Option<SessionFacts>> {
        let (s, id) = (self.s.clone(), session_id.to_owned());
        Box::pin(async move {
            let info = api::db(s, move |db| Ok(crate::tasks::store::session_info(db, &id))).await.ok().flatten()?;
            Some(SessionFacts {
                provider_id: info.provider_id,
                title: Some(info.title).filter(|t| !t.is_empty()),
                project_path: info.project_path,
            })
        })
    }

    fn locate(&self, session_id: &str, facts: &SessionFacts, retry_ms: i64) -> Fut<Option<Location>> {
        let (s, locator, headers, id, provider, project) =
            (self.s.clone(), self.locator.clone(), self.headers.clone(), session_id.to_owned(), facts.provider_id.clone(), facts.project_path.clone());
        Box::pin(async move {
            if !crate::assistant::project_scope::valid_session_id(&id) || project.is_empty() {
                return None;
            }
            let key = format!("{provider}\u{0}{id}");
            {
                let mut l = locator.lock().unwrap();
                if let Some(known) = l.found.get(&key) {
                    if known.path.exists() {
                        return Some(known.clone());
                    }
                }
                l.found.remove(&key);
                if l.misses.get(&key).is_some_and(|until| *until > now_ms()) {
                    return None;
                }
            }
            let codex = provider == "codex"; // provider-lint: allow(the reference locates a Codex rollout, and a Claude transcript for every other provider)
            let (lid, lproject) = (id.clone(), project.clone());
            let location = api::db(s, move |db| Ok(if codex { codex_location(db, &lid, &lproject, &headers) } else { claude_location(&lid, &lproject) }))
                .await
                .ok()
                .flatten();
            let mut l = locator.lock().unwrap();
            match &location {
                Some(found) => {
                    l.found.insert(key.clone(), found.clone());
                    l.misses.remove(&key);
                }
                None => {
                    l.misses.insert(key, now_ms() + retry_ms);
                }
            }
            location
        })
    }

    fn subagent_activity(&self, dir: PathBuf) -> Fut<Option<i64>> {
        Box::pin(async move { tokio::task::spawn_blocking(move || latest_jsonl_write(&dir)).await.ok().flatten() })
    }

    fn wake(&self, project_key: &str, lines: Vec<String>) -> Fut<WakeAnswer> {
        let (s, key) = (self.s.clone(), project_key.to_owned());
        Box::pin(async move {
            let asked = Wake {
                actor_label: "PPM".into(),
                ppm: true,
                by_user: false,
                unattended: true,
                over_budget_once: false,
                extra_lines: lines,
                client_message_id: None,
            };
            match wake::wake(s, key, asked).await {
                Ok(DeliveryOutcome::Sent { .. }) => WakeAnswer::Sent,
                Ok(DeliveryOutcome::Budget(_)) => WakeAnswer::Budget,
                Ok(DeliveryOutcome::NoSession) => WakeAnswer::NoSession,
                Ok(_) | Err(_) => WakeAnswer::Again,
            }
        })
    }

    fn post_card(
        &self,
        project_key: &str,
        project_name: &str,
        manager: Option<String>,
        title: String,
        body: String,
        tasks: Vec<Value>,
    ) -> Fut<()> {
        let (s, key, name) = (self.s.clone(), project_key.to_owned(), project_name.to_owned());
        Box::pin(async move {
            let payload = json!({"detected":true,"tasks":tasks,"projectName":name});
            let stored = api::db(s.clone(), move |db| {
                use crate::assistant::card_store::{insert, read, NewCardRow};
                let id = insert(
                    db,
                    &NewCardRow {
                        kind: "needs_decision",
                        project_key: Some(&key),
                        session_id: manager.as_deref(),
                        title: &title,
                        body: &body,
                        payload: &payload,
                        wake: "none",
                        at: now_ms(),
                    },
                )?;
                Ok(read(db, &id)?)
            })
            .await;
            match stored {
                Ok(Some(card)) => {
                    log_info!("assistant-cards", "card {} needs_decision project={name}", card["id"].as_str().unwrap_or(""));
                    let waiting = crate::assistant::card_store::is_waiting(&card);
                    crate::assistant::card_store::announce(&s, &card, waiting, "created").await;
                }
                Ok(None) => {}
                Err(e) => log_warn!("ppm-tasks", "could not post the handed-off work card: {}", e.1),
            }
        })
    }

    fn emit(&self, project_keys: Vec<String>) {
        let s = self.s.clone();
        tokio::spawn(async move {
            // A project PPM no longer knows has nobody to refresh (the reference's `nameOf` answers null).
            let names = api::db(s.clone(), move |db| {
                let mut names = vec![];
                for key in &project_keys {
                    let known: Option<String> = db
                        .query_row(
                            "SELECT p.name FROM projects p WHERE p.path = coalesce((SELECT project_path FROM task_projects WHERE project_key = ?1), ?1)",
                            [key],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if known.is_some() {
                        names.push(wake::project_name_of(db, key)?);
                    }
                }
                Ok(names)
            })
            .await
            .unwrap_or_default();
            for project in names {
                let _ = s.events.send(json!({"type":"tasks:link_states","project":project}).to_string());
            }
        });
    }

    fn resolve(&self, session_id: &str) -> String {
        self.s.chats.canonical_of(session_id)
    }

    fn chat_target(&self, session_id: &str) -> Fut<Option<ChatTarget>> {
        let (s, id) = (self.s.clone(), session_id.to_owned());
        Box::pin(async move { api::db(s, move |db| Ok(super::chat_target::live_chat_target(db, &id))).await.ok().flatten() })
    }

    fn memory_waits(&self) -> Vec<MemoryWait> {
        self.s.memory_waits.list()
    }

    fn recently_woken(&self, session_id: &str) -> bool {
        self.s.memory_waits.recently_woken(session_id, now_ms())
    }

    fn free_mb(&self) -> Option<i64> {
        crate::metrics::read_system_commit().map(|c| c.free_mb)
    }

    fn tell_assistant(&self, news: Vec<MemoryWaitNews>) {
        crate::assistant::memory_wait_news::add(news);
    }
}

/// Starts the one timer that ticks every minute for every project, and the lifecycle listener of the chat alerts.
pub(crate) fn start(s: Server) {
    let runner = Arc::new(Runner::new(LiveEnv::new(s)));
    if let Some(ports) = ports::get() {
        let (heard, mut rx) = (runner.clone(), ports.lifecycle.subscribe());
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => heard.on_lifecycle(&event),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        let dropped = heard.on_lagged();
                        log_warn!("ppm-tasks", "the task checks missed {n} chat events; {dropped} unanswered wakes dropped");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }
    tokio::spawn(async move {
        let mut every = tokio::time::interval(std::time::Duration::from_millis(CHECK_TICK_MS));
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        every.tick().await; // the first tick is immediate: wait a whole minute, as `setInterval` does
        loop {
            every.tick().await;
            runner.tick().await;
        }
    });
}
