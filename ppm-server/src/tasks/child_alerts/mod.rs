//! Tells a manager when a chat it handed work to stops where nothing will start it again: a turn that failed, a memory
//! wait that lasts, or a wake (the memory guard's, or a background task's end) that no turn answered. Memory waits
//! that last are also news for the PPM Assistant's main session (`assistant::memory_wait_news`).
//!
//! The rules are in [`alerts`] and [`wake_debts`], how a project is told in [`teller`], whose a chat is in [`target`],
//! and the clock in [`runner`]; this file wires them to the live server.
pub(crate) mod alerts;
pub(crate) mod findings;
mod ordered;
pub(crate) mod runner;
pub(crate) mod stall_wakes;
pub(crate) mod target;
pub(crate) mod teller;
pub(crate) mod wait_chains;
pub(crate) mod wake_debts;
pub(crate) mod wake_settings;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod own_wakes_tests;
#[cfg(test)]
pub(crate) mod target_tests;

use crate::{
    assistant::{card_store, telegram::ports},
    memory_guard::waits::MemoryWait,
    Server,
};
use alerts::{AlertDeps, ChatTarget, MemoryWaitNews};
use rusqlite::OptionalExtension;
use runner::{Env, Runner};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use teller::{TellerEnv, WakeOutcome};

/// How often what is due is told.
pub(crate) const CHECK_TICK: Duration = Duration::from_secs(60);

struct LiveEnv(Server);

impl LiveEnv {
    fn db(&self) -> Option<crate::storage::Db> {
        match super::store::open_db(&self.0) {
            Ok(db) => Some(db),
            Err(e) => {
                log_warn!("ppm-tasks", "chat alerts could not open the database: {e}");
                None
            }
        }
    }
}

impl AlertDeps for LiveEnv {
    fn target(&self, session_id: &str) -> Option<ChatTarget> {
        target::live_chat_target(&*self.db()?, session_id)
    }
    fn resolve(&self, session_id: &str) -> String {
        self.0.chats.canonical_of(session_id)
    }
    fn busy(&self, session_id: &str) -> bool {
        self.0.chats.session_live(session_id).is_some_and(|l| l.running || l.card)
    }
    fn running(&self, session_id: &str) -> bool {
        self.0.chats.session_live(session_id).is_some_and(|l| l.running)
    }
}

impl TellerEnv for LiveEnv {
    fn project_name(&self, project_key: &str) -> String {
        self.db().map_or_else(|| project_key.to_owned(), |db| super::store::project_name_for_key(&db, project_key))
    }
    fn manager_of(&self, project_key: &str) -> Option<String> {
        self.db()?.query_row("SELECT session_id FROM manager_chats WHERE project_key=?1", [project_key], |r| r.get(0)).optional().ok().flatten()
    }
    fn wake(&self, project_key: &str, lines: Vec<String>) -> ports::BoxFut<WakeOutcome> {
        let (s, key) = (self.0.clone(), project_key.to_owned());
        Box::pin(async move { wake_outcome(super::wake::wake_for_findings(s, key, lines).await) })
    }
    fn post_card(&self, project_key: &str, project_name: &str, manager: Option<String>, title: String, body: String, tasks: Vec<Value>) {
        post_ppm_card(&self.0, project_key, project_name, manager, title, body, tasks, "chat alerts");
    }
}

/// What one of PPM's own unattended wakes of a manager came to.
pub(crate) fn wake_outcome(result: Result<super::wake::DeliveryOutcome, crate::api::Failure>) -> WakeOutcome {
    use super::wake::DeliveryOutcome;
    match result {
        Ok(DeliveryOutcome::Sent { .. }) => WakeOutcome::Sent,
        Ok(DeliveryOutcome::Busy) => WakeOutcome::Busy,
        Ok(DeliveryOutcome::Budget(_)) => WakeOutcome::Budget,
        Ok(DeliveryOutcome::NoSession) => WakeOutcome::NoSession,
        Ok(DeliveryOutcome::Nothing) => WakeOutcome::Failed("nothing to send".into()),
        Ok(DeliveryOutcome::Error(e)) => WakeOutcome::Failed(e),
        Err(e) => WakeOutcome::Failed(e.1),
    }
}

/// Files one of PPM's own needs-decision cards for a project, when its manager could not be woken: `tasks` (each with
/// `taskId`, `ref`, `title` and maybe the `sessionId` working on it) tie the card to those tasks. `who` names the
/// sender in the log.
#[allow(clippy::too_many_arguments)]
pub(crate) fn post_ppm_card(s: &Server, project_key: &str, project_name: &str, manager: Option<String>, title: String, body: String, tasks: Vec<Value>, who: &str) {
    let db = match super::store::open_db(s) {
        Ok(db) => db,
        Err(e) => {
            log_warn!("ppm-tasks", "{who} could not open the database: {e}");
            return;
        }
    };
    let (id, now) = (uuid::Uuid::new_v4().to_string(), jiff::Timestamp::now().as_millisecond());
    let payload = json!({"detected": true, "tasks": tasks, "projectName": project_name});
    let stored = db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,wake,created_at,updated_at)
         VALUES(?1,'needs_decision',?2,?3,?4,?5,?6,'open','none',?7,?7)",
        rusqlite::params![id, project_key, manager, title, body, payload.to_string(), now],
    );
    if let Err(e) = stored {
        log_warn!("ppm-tasks", "could not store the {who} card for {project_key}: {e}");
        return;
    }
    log_info!("assistant-cards", "card {id} needs_decision project={project_name}");
    if let Ok(Some(card)) = card_store::read(&db, &id) {
        let s = s.clone();
        tokio::spawn(async move {
            let moved = card_store::is_waiting(&card);
            card_store::announce(&s, &card, moved, "created").await;
        });
    }
}

impl Env for LiveEnv {
    fn now(&self) -> i64 {
        jiff::Timestamp::now().as_millisecond()
    }
    fn memory_waits(&self) -> Vec<MemoryWait> {
        self.0.memory_waits.list()
    }
    fn free_mb(&self) -> Option<i64> {
        crate::metrics::read_system_commit().map(|c| c.free_mb)
    }
    fn tell_assistant(&self, news: Vec<MemoryWaitNews>) {
        crate::assistant::memory_wait_news::source().add(news);
    }
    fn wake_settings(&self) -> wake_settings::WakeSettings {
        self.db().map_or_else(wake_settings::WakeSettings::default, |db| wake_settings::read(&db))
    }
    fn chat_facts(&self, session_id: &str) -> Option<stall_wakes::ChatFacts> {
        let mut facts = target::wake_facts(&*self.db()?, session_id)?;
        // What only the live server knows comes first: it says the chat is busy now, not later.
        let live = self.0.chats.session_live(session_id);
        let waker = if live.as_ref().is_some_and(|l| l.card) {
            Some("card")
        } else if let Some(blocker) = self.0.chats.wake_blocker(session_id) {
            Some(blocker)
        } else if self.0.memory_waits.is_waiting(session_id)
            // A wait asked under another id the chat went by (a Codex thread id) is the same chat's.
            || self.0.memory_waits.list().iter().any(|w| self.0.chats.canonical_of(&w.session_id) == session_id)
        {
            Some("memory_wait")
        } else {
            facts.waker
        };
        facts.waker = waker;
        Some(facts)
    }
    fn wake_chat(&self, session_id: &str, project_name: &str, text: String) -> ports::BoxFut<Result<bool, String>> {
        let (s, session, project) = (self.0.clone(), session_id.to_owned(), project_name.to_owned());
        Box::pin(async move { crate::chat::socket::deliver_system_note(s, project, session, "claude".into(), text).await.map_err(|e| e.1) })
    }
}

/// The running chat alerts, for the doors that feed them outside the lifecycle (`send_to_session`) and for the
/// Assistant's `background_work`.
static RUNNER: std::sync::OnceLock<Arc<Runner>> = std::sync::OnceLock::new();

/// A chat wrote to another through `send_to_session` (ppm/371 wait chains). `wait`: the sender blocks for the answer.
pub(crate) fn chat_message_sent(from: &str, to: &str, text: &str, wait: bool) {
    if let Some(runner) = RUNNER.get() {
        runner.on_send(from, to, text, wait);
    }
}

/// A chat stopped at an account's usage cap that no other account could take (ppm/481): its manager is told and the chat
/// stays on the stall watch, so a dismissed card does not leave it standing still unseen.
pub(crate) fn chat_held_by_account(session_id: &str, reason: &str) {
    if let Some(runner) = RUNNER.get() {
        runner.on_account_held(session_id, reason);
    }
}

/// The chats PPM will wake if they stay quiet (stall wakes, wait chains), for the Assistant's `background_work`.
pub(crate) fn watch_snapshot() -> Vec<Value> {
    RUNNER.get().map(|r| r.watch_snapshot()).unwrap_or_default()
}

/// "its background task `npm test` ended (killed)": the command folded and cut to 80 characters, else the task's id.
pub(crate) fn background_wake_detail(task_id: &str, command: Option<&str>, status: &str) -> String {
    let command = command.map(|c| findings::cut16(&c.split_whitespace().collect::<Vec<_>>().join(" "), 80)).filter(|c| !c.is_empty());
    let what = command.map_or_else(|| task_id.to_owned(), |c| format!("`{c}`"));
    format!("its background task {what} ended ({status})")
}

/// A background task the chat started ended: its notification goes to the CLI, which should open a turn to answer it.
/// Said on the chat lifecycle (`Woken`), so a turn that never comes is told to the chat's manager.
pub(crate) fn background_task_ended(session_id: String, task_id: &str, command: Option<&str>, status: &str) {
    let Some(ports) = ports::get() else { return };
    let _ = ports.lifecycle.send(ports::Lifecycle::Woken {
        session_id,
        by: ports::WokenBy::Background,
        detail: background_wake_detail(task_id, command, status),
        queued: false,
        sent_at: None,
    });
}

/// Starts the chat alerts: a listener on the chat lifecycle and a tick every [`CHECK_TICK`]. Does nothing until the
/// chat engine has installed its ports.
pub(crate) fn start(s: Server) {
    let Some(ports) = ports::get() else { return };
    let runner = Runner::new(Arc::new(LiveEnv(s)));
    let _ = RUNNER.set(runner.clone());
    let mut events = ports.lifecycle.subscribe();
    let listener = runner.clone();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => listener.on_event(&event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    let dropped = listener.on_lagged();
                    log_warn!("ppm-tasks", "chat alerts missed {n} chat events; {dropped} unanswered wakes dropped");
                }
                Err(_) => break,
            }
        }
    });
    tokio::spawn(async move {
        let mut clock = tokio::time::interval(CHECK_TICK);
        clock.tick().await;
        loop {
            clock.tick().await;
            runner.tick().await;
        }
    });
}
