//! Tells the open PPM pages and phones that a chat shown on a task started, waits on a card or ended
//! (`tasks:link_states` on `/ws/global`). A task row names the state of the chat working on it, of the project's manager
//! chat when nobody else does, and of the chats linked to it; none of that is a change of the task, so nothing else
//! would say it moved.
//!
//! It only listens: it wakes nobody, writes nothing and judges nothing (that is [`super::child_alerts`]). [`Heard`]
//! runs on every lifecycle event, streaming included, so it reads memory of its own only. Which projects show the chat
//! is read by [`tell`], behind a queue: [`COLLECT`] after the first change, so a burst is one read, and a project is
//! told at most once per [`MIN_GAP`], always after the last change.
use crate::{
    api,
    assistant::telegram::ports::{self, BoxFut, Lifecycle},
    basic::sessions::{live_id, ALIASES_OF_P1},
    Server,
};
use rusqlite::Connection;
use serde_json::json;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    time::Duration,
};
use tokio::{
    sync::{broadcast, mpsc},
    time::Instant,
};

/// How long changes are collected before the database is asked which projects show them. It also covers the moment
/// between a turn's `TurnEnded` and its chat's phase going idle.
const COLLECT: Duration = Duration::from_secs(1);
/// A project is told at most this often (`ORG_LIVE_THROTTLE_MS`, the org chart's own limit).
const MIN_GAP: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Changed {
    Chat(String),
    /// The listener missed events: any chat may have changed.
    Unknown,
}

/// The chats a turn runs in, as the lifecycle said so far: tells the first block of a turn from the thousands after it.
#[derive(Default)]
struct Heard {
    running: HashSet<String>,
}

impl Heard {
    /// The chat whose shown state this event may have changed.
    fn hear(&mut self, event: &Lifecycle) -> Option<Changed> {
        let chat = match event {
            // Only a turn nobody's message opened (the CLI answering a background task) is first heard of here. A
            // subagent's block says nothing about the chat's own turn.
            Lifecycle::Stream { session_id, event } => {
                if self.running.contains(session_id) || !event["parentToolUseId"].is_null() {
                    return None;
                }
                self.running.insert(session_id.clone());
                session_id
            }
            Lifecycle::UserMessage { session_id, .. } => {
                self.running.insert(session_id.clone());
                session_id
            }
            // A message waiting in the queue opens the next turn at once: the chat goes on running.
            Lifecycle::TurnEnded { session_id, turn_still_running: true, .. } => {
                self.running.insert(session_id.clone());
                return None;
            }
            Lifecycle::TurnEnded { session_id, .. } => {
                self.running.remove(session_id);
                session_id
            }
            Lifecycle::ApprovalShown { session_id, .. }
            | Lifecycle::PpmOnlyCardShown { session_id, .. }
            | Lifecycle::ApprovalResolved { session_id, .. } => session_id,
            Lifecycle::Migrated { old_session_id, new_session_id } => {
                if self.running.remove(old_session_id) {
                    self.running.insert(new_session_id.clone());
                }
                new_session_id
            }
            Lifecycle::ApprovalQueued { .. } | Lifecycle::McpSignInNeeded { .. } | Lifecycle::Woken { .. } => return None,
        };
        Some(Changed::Chat(chat.clone()))
    }
}

/// The projects (by key) with Tasks on that show the state of chat `id` on an open task: it works on one, is linked to
/// one, or is the manager chat of a project with a task nobody else works on. `None`: the projects that show any chat.
fn projects_showing(db: &Connection, id: Option<&str>) -> rusqlite::Result<Vec<String>> {
    let live = id.map(|id| live_id(db, id));
    let is_chat = |column: &str| match live {
        Some(_) => format!("{column} IN {ALIASES_OF_P1}"),
        None => format!("coalesce({column},'')<>'' AND ?1 IS NULL"),
    };
    let sql = format!(
        "WITH open_tasks AS (
           SELECT t.id, t.project_key, coalesce(t.working_session_id,'') AS worker FROM tasks t
           JOIN task_projects p ON p.project_key=t.project_key AND p.enabled=1
           LEFT JOIN task_statuses st ON st.id=t.status_id
           WHERE t.deleted_at IS NULL AND coalesce(st.base_group,'')<>'closed')
         SELECT project_key FROM open_tasks WHERE {}
         UNION SELECT o.project_key FROM task_links l JOIN open_tasks o ON o.id=l.task_id WHERE l.kind='session' AND {}
         UNION SELECT m.project_key FROM manager_chats m WHERE {}
           AND EXISTS(SELECT 1 FROM open_tasks o WHERE o.project_key=m.project_key AND o.worker='')",
        is_chat("worker"),
        is_chat("l.ref"),
        is_chat("m.session_id"),
    );
    let keys = db.prepare(&sql)?.query_map([live], |r| r.get(0))?.collect();
    keys
}

/// The names of the projects to tell, for what changed.
fn projects_to_tell(db: &Connection, changed: &[Changed]) -> rusqlite::Result<BTreeSet<String>> {
    let mut keys = BTreeSet::new();
    if changed.contains(&Changed::Unknown) {
        keys.extend(projects_showing(db, None)?);
    } else {
        for c in changed {
            if let Changed::Chat(id) = c {
                keys.extend(projects_showing(db, Some(id))?);
            }
        }
    }
    Ok(keys.iter().map(|key| super::store::project_name_for_key(db, key)).collect())
}

/// Collects what changed, asks `projects` whom it concerns, and calls `send` for each, until the queue closes.
async fn tell(
    mut changes: mpsc::UnboundedReceiver<Changed>,
    projects: impl Fn(Vec<Changed>) -> BoxFut<BTreeSet<String>>,
    send: impl Fn(&str),
    (collect, min_gap): (Duration, Duration),
) {
    let mut collected: Vec<Changed> = Vec::new();
    let mut ask_at: Option<Instant> = None;
    let mut due: HashMap<String, Instant> = HashMap::new();
    let mut told: HashMap<String, Instant> = HashMap::new();
    loop {
        let next = due.values().copied().chain(ask_at).min();
        tokio::select! {
            change = changes.recv() => {
                let Some(change) = change else { return };
                if !collected.contains(&change) {
                    collected.push(change);
                }
                ask_at.get_or_insert_with(|| Instant::now() + collect);
            }
            () = async { tokio::time::sleep_until(next.unwrap_or_else(Instant::now)).await }, if next.is_some() => {
                if ask_at.is_some_and(|at| at <= Instant::now()) {
                    ask_at = None;
                    for name in projects(std::mem::take(&mut collected)).await {
                        let now = Instant::now();
                        let at = told.get(&name).map_or(now, |last| now.max(*last + min_gap));
                        due.entry(name).or_insert(at);
                    }
                }
                let now = Instant::now();
                due.retain(|name, at| {
                    if *at > now {
                        return true;
                    }
                    send(name);
                    told.insert(name.clone(), now);
                    false
                });
                told.retain(|_, last| now.duration_since(*last) < min_gap);
            }
        }
    }
}

/// Starts the listener. Does nothing until the chat engine has installed its ports.
pub(crate) fn start(s: Server) {
    let Some(ports) = ports::get() else { return };
    run(s, ports.lifecycle.subscribe(), COLLECT, MIN_GAP);
}

fn run(s: Server, mut events: broadcast::Receiver<Lifecycle>, collect: Duration, min_gap: Duration) {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut heard = Heard::default();
        loop {
            let changed = match events.recv().await {
                Ok(event) => heard.hear(&event),
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Which turns ended is not known any more; a chat still running is heard again at its next block.
                    heard.running.clear();
                    Some(Changed::Unknown)
                }
                Err(_) => return,
            };
            if changed.is_some_and(|c| tx.send(c).is_err()) {
                return;
            }
        }
    });
    let db = s.clone();
    let projects = move |changed: Vec<Changed>| -> BoxFut<BTreeSet<String>> {
        let s = db.clone();
        Box::pin(async move {
            api::db(s, move |db| Ok(projects_to_tell(db, &changed)?)).await.unwrap_or_else(|e| {
                log_warn!("ppm-tasks", "could not read which tasks show a chat that changed: {}", e.1);
                BTreeSet::new()
            })
        })
    };
    let send = move |project: &str| {
        let _ = s.events.send(json!({"type": "tasks:link_states", "project": project}).to_string());
    };
    tokio::spawn(tell(rx, projects, send, (collect, min_gap)));
}

#[cfg(test)]
#[path = "live_state_events_tests.rs"]
mod tests;
