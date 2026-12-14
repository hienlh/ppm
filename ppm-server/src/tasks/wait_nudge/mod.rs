//! Reminds a project's manager about tasks marked as waiting on the user that have nothing in front of the user: no
//! open card names them, their working chat shows no card, and they are no open decision. Left alone such a task sits
//! still for good, since the handed-off work check no longer looks at a task with a result.
//!
//! A task is mentioned after 3 days of waiting and once more after 10, never more for one wait; a task due later is a
//! wait with an appointment and is left alone. Each project gets at most one reminder a day, outside quiet hours, naming
//! at most 10 tasks (the oldest). The rules are in [`plan`], the clock in [`runner`]; this file wires them to the live
//! server. What was told is kept in `task_wait_nudges`, apart from the task, so a reminder is no edit of it. The
//! Assistant setting `waiting_task_reminders` (read and set by the Assistant's `settings_get` / `settings_set`, direct tier) turns it
//! off.
pub(crate) mod plan;
pub(crate) mod runner;

#[cfg(test)]
mod tests;

use super::{child_alerts, waiting_on_me};
use crate::{
    assistant::{digest, digest_sections, quiet_hours, telegram::ports::BoxFut},
    Server,
};
use plan::{ProjectNudge, Told};
use rusqlite::{params, Connection, OptionalExtension};
use runner::{Env, Runner, Snapshot};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

/// How often the reminder looks; a busy manager is asked again at the next look.
pub(crate) const TICK: Duration = Duration::from_secs(300);

struct LiveEnv(Server);

impl LiveEnv {
    fn db(&self) -> Option<crate::storage::Db> {
        match super::store::open_db(&self.0) {
            Ok(db) => Some(db),
            Err(e) => {
                log_warn!("ppm-tasks", "the waiting-task reminder could not open the database: {e}");
                None
            }
        }
    }
}

/// The Assistant settings (`timezone`, `quiet_hours`).
fn assistant_settings(db: &Connection) -> Value {
    db.query_row("SELECT value FROM settings WHERE key='assistant'", [], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| json!({}))
}

/// What was told so far, and which projects were reminded on the local day `today`.
pub(crate) fn read_told(db: &Connection, zone: &str, today: &str) -> rusqlite::Result<(HashMap<String, Told>, HashSet<String>)> {
    let mut stmt = db.prepare("SELECT task_id, project_key, nudges, last_at, waiting_key FROM task_wait_nudges")?;
    let mut told = HashMap::new();
    let mut today_set = HashSet::new();
    for row in stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?))
    })? {
        let (task, project_key, nudges, last_at, waiting_key) = row?;
        if digest::local_date(last_at, zone) == today {
            today_set.insert(project_key);
        }
        told.insert(task, Told { nudges, last_at, waiting_key });
    }
    Ok((told, today_set))
}

/// Records that `nudge`'s tasks were told at `now`.
pub(crate) fn record(db: &Connection, nudge: &ProjectNudge, now: i64) -> rusqlite::Result<()> {
    for item in &nudge.items {
        db.execute(
            "INSERT INTO task_wait_nudges(task_id, project_key, nudges, last_at, waiting_key) VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(task_id) DO UPDATE SET project_key=excluded.project_key, nudges=excluded.nudges,
               last_at=excluded.last_at, waiting_key=excluded.waiting_key",
            params![item.task.id, nudge.project_key, item.nudge, now, plan::waiting_key(&item.task)],
        )?;
    }
    Ok(())
}

impl Env for LiveEnv {
    fn now(&self) -> i64 {
        jiff::Timestamp::now().as_millisecond()
    }
    fn read(&self, now: i64) -> Option<Snapshot> {
        let db = self.db()?;
        let settings = assistant_settings(&db);
        let quiet = quiet_hours::in_quiet(now, &quiet_hours::Quiet::from_settings(&settings), settings["timezone"].as_str());
        let enabled = settings["waiting_task_reminders"] != false;
        let zone = digest_sections::saved_zone(&db);
        let today = digest::local_date(now, &zone);
        let live: Vec<String> = self.0.chats.list_live().into_iter().filter(|l| l.card.is_some()).map(|l| l.session_id).collect();
        let read = waiting_on_me::read(&db, &today, &live, &|id| self.0.chats.canonical_of(id)).and_then(|tasks| {
            let (told, reminded_today) = read_told(&db, &zone, &today)?;
            Ok((tasks, told, reminded_today))
        });
        match read {
            Ok((tasks, told, reminded_today)) => Some(Snapshot { tasks, told, reminded_today, today, quiet, enabled }),
            Err(e) => {
                log_warn!("ppm-tasks", "the waiting-task reminder could not read the tasks: {e}");
                None
            }
        }
    }
    fn manager_of(&self, project_key: &str) -> Option<String> {
        self.db()?.query_row("SELECT session_id FROM manager_chats WHERE project_key=?1", [project_key], |r| r.get(0)).optional().ok().flatten()
    }
    fn wake(&self, project_key: &str, lines: Vec<String>) -> BoxFut<child_alerts::teller::WakeOutcome> {
        let (s, key) = (self.0.clone(), project_key.to_owned());
        Box::pin(async move { child_alerts::wake_outcome(super::wake::wake_for_waiting_tasks(s, key, lines).await) })
    }
    fn post_card(&self, nudge: &ProjectNudge, manager: Option<String>, title: String, body: String) {
        let tasks = nudge
            .items
            .iter()
            .map(|i| {
                let mut t = json!({"taskId": i.task.id, "ref": i.task.reference(), "title": i.task.title});
                if let Some(ref s) = i.task.working_session_id {
                    t["sessionId"] = json!(s);
                }
                t
            })
            .collect();
        child_alerts::post_ppm_card(&self.0, &nudge.project_key, &nudge.project, manager, title, body, tasks, "waiting-task reminder");
    }
    fn record(&self, nudge: &ProjectNudge, now: i64) {
        let Some(db) = self.db() else { return };
        if let Err(e) = record(&db, nudge, now) {
            log_warn!("ppm-tasks", "could not record the waiting-task reminder for {}: {e}", nudge.project_key);
        }
    }
}

/// Starts the reminder: a look every [`TICK`].
pub(crate) fn start(s: Server) {
    let runner = Runner::new(Arc::new(LiveEnv(s)));
    tokio::spawn(async move {
        let mut clock = tokio::time::interval(TICK);
        clock.tick().await;
        loop {
            clock.tick().await;
            runner.tick().await;
        }
    });
}
