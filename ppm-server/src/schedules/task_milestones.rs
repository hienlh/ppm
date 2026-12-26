//! The one-off session schedule behind each future time a task carries (`tasks::milestones`): its due time and its
//! milestones. Each wakes the chat working on the task, else the project's manager chat, at that moment, so a time
//! written on a task always has something to start a turn then. A schedule is bound to its task (`task_id`, so closing
//! the task deletes it with the task's reminders) and to its milestone row (`milestone_id`).
//!
//! `reconcile` is idempotent and runs at boot and after every `tasks:changed` event, whichever path wrote the task
//! (the task page, an AI tool, Telegram, an undo):
//! - a schedule whose milestone row is gone (the time changed or was removed) is deleted;
//! - a closed or deleted task's milestones forget their schedule, so reopening the task schedules them again;
//! - a pending schedule aimed at a chat that is no longer the task's is moved to the right chat;
//! - a future time never scheduled gets its schedule. One the user deleted afterwards is not put back: the task then
//!   warns that nothing wakes a chat before it (`tasks::milestones::warnings`).
use super::{session, task_reminder};
use crate::{api, Server};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map};

/// 364 days: the cron has no year, so anything later would fire early (as for reminders).
const MAX_AHEAD_MS: i64 = 364 * 24 * 60 * 60_000;
const NAME_UNITS: usize = 100;

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Changes {
    /// `(task ref, label, schedule id)` of each schedule made.
    pub created: Vec<(String, String, i64)>,
    pub removed: usize,
    /// `(task ref, label, why)` of each time that could not be scheduled.
    pub failed: Vec<(String, String, String)>,
    /// `(project name, task id)` of each task whose schedules changed, so open task pages read them again.
    pub touched: Vec<(String, String)>,
}

impl Changes {
    fn any(&self) -> bool {
        !self.created.is_empty() || self.removed > 0
    }
}

struct Pending {
    id: String,
    task_id: String,
    kind: String,
    label: String,
    at: String,
    timezone: String,
    schedule_id: Option<i64>,
    scheduled_at: Option<i64>,
}

struct TaskRow {
    number: i64,
    title: String,
    project_key: String,
    working: Option<String>,
}

fn task_row(db: &Connection, id: &str) -> rusqlite::Result<Option<TaskRow>> {
    db.query_row(
        "SELECT t.number,t.title,t.project_key,t.working_session_id FROM tasks t
         JOIN task_statuses s ON s.id=t.status_id JOIN task_projects p ON p.project_key=t.project_key
         WHERE t.id=? AND t.deleted_at IS NULL AND s.base_group<>'closed' AND p.enabled=1",
        [id],
        |r| Ok(TaskRow { number: r.get(0)?, title: r.get(1)?, project_key: r.get(2)?, working: r.get(3)? }),
    )
    .optional()
}

/// The chat a task's times wake: the one working on it, else the project's manager chat (each only if it can take a
/// session schedule); its current id.
///
/// The manager sets both the working chat and the times, so a working chat that runs with more permissions than the
/// manager is never woken: that would start a turn there that a message from the manager could only start after the
/// user's card. The manager is woken instead, and can ask.
fn target_for(db: &Connection, task: &TaskRow, chats: &mut Chats) -> rusqlite::Result<Option<String>> {
    #[cfg(test)]
    probes::TARGET_LOOKUPS.with(|n| n.set(n.get() + 1));
    let manager: Option<String> = db.query_row("SELECT session_id FROM manager_chats WHERE project_key=?", [&task.project_key], |r| r.get(0)).optional()?;
    let working = task.working.as_deref().filter(|w| match &manager {
        Some(m) => w == m || chats.no_more_rights(db, w, m),
        None => true,
    });
    Ok(working.into_iter().chain(manager.as_deref()).find_map(|chat| chats.wakeable(db, chat)))
}

/// What one pass learned. Every future task time asks for its chat, and a project's times mostly name the same few
/// chats, so each answer is worked out once per pass and reused:
/// - the chat a schedule can wake (`session::resolve_target`, about seven queries);
/// - whether a working chat has no more rights than its manager (`collab::send::no_more_rights`), which needs the AI
///   config, and building that looks for three programs on the PATH (about 40 ms on Windows, measured on HIEN-PC),
///   so the config is read once for the whole pass, not once per time;
/// - the project's name (`task_reminder::project_name` reads every registered project).
///
/// A pass once took about 1.7 s on 19/12 and still 1.8 s on 26/12 with 0 ms waiting for a lock: the time went on work
/// done again for every time, not on the database being busy.
#[derive(Default)]
struct Chats {
    wakeable: std::collections::HashMap<String, Option<String>>,
    /// Read on first use; the inner `None` is a config that could not be read (every rights question then answers no).
    ai: Option<Option<serde_json::Value>>,
    rights: std::collections::HashMap<(String, String), bool>,
    projects: std::collections::HashMap<String, String>,
}

impl Chats {
    /// The chat's current id when a session schedule can wake it, else `None`.
    fn wakeable(&mut self, db: &Connection, chat: &str) -> Option<String> {
        self.wakeable
            .entry(chat.to_owned())
            .or_insert_with(|| {
                #[cfg(test)]
                probes::RESOLVES.with(|n| n.set(n.get() + 1));
                session::resolve_target(db, chat).ok().map(|t| t.session_id)
            })
            .clone()
    }

    /// Whether `chat` runs with no more permissions than `than`; asked once per pair.
    fn no_more_rights(&mut self, db: &Connection, chat: &str, than: &str) -> bool {
        let key = (chat.to_owned(), than.to_owned());
        if let Some(known) = self.rights.get(&key) {
            return *known;
        }
        let ai = self.ai.get_or_insert_with(|| {
            #[cfg(test)]
            probes::AI_LOADS.with(|n| n.set(n.get() + 1));
            crate::chat::prepare::config(db).ok()
        });
        let answer = ai.as_ref().is_some_and(|ai| crate::collab::send::no_more_rights(db, ai, chat, than));
        self.rights.insert(key, answer);
        answer
    }

    fn project_name(&mut self, db: &Connection, key: &str) -> String {
        self.projects.entry(key.to_owned()).or_insert_with(|| task_reminder::project_name(db, key)).clone()
    }
}

/// How much work a pass did, for the tests: each counter is per thread, and `reconcile` runs on the calling thread.
#[cfg(test)]
mod probes {
    use std::cell::Cell;
    thread_local! {
        pub static AI_LOADS: Cell<usize> = const { Cell::new(0) };
        pub static RESOLVES: Cell<usize> = const { Cell::new(0) };
        pub static TARGET_LOOKUPS: Cell<usize> = const { Cell::new(0) };
    }
}

/// `text` held to `max` UTF-16 units with an ellipsis, never cutting a character in two.
fn utf16_cap(text: &str, max: usize) -> String {
    if text.encode_utf16().count() <= max {
        return text.to_owned();
    }
    let mut used = 0;
    let kept: String = text
        .chars()
        .take_while(|c| {
            used += c.len_utf16();
            used < max
        })
        .collect();
    format!("{kept}…")
}

/// Times already logged as unschedulable, so each is warned about once per reason rather than on every event.
static WARNED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

fn prompt_of(reference: &str, title: &str, label: &str, at: &str, zone: &str, due: bool) -> String {
    let what = if due { "is due".to_owned() } else { format!("reaches its milestone \"{label}\"") };
    [
        format!("Task {reference} \"{title}\" {what} now ({} {zone}). PPM woke you from the time written on the task.", at.replace('T', " ")),
        format!("Look at where {reference} stands (ppm_task_get) and do what this time calls for."),
        "If the next step needs the user's OK or a decision, ask for it now: report_to_assistant from the manager chat, or send_to_session to the manager chat from any other chat. Nothing else will start that step.".to_owned(),
    ]
    .join("\n")
}

/// Brings the milestone schedules in line with the task store (see the module doc).
/// Runs `sql` only when `rows` (a SELECT) finds a row. A DELETE or UPDATE takes the database's write lock even when it
/// changes nothing, and holds it to the end of the transaction; this pass runs after every task and schedule event
/// and reads every future task time, so an unconditional write made it hold the lock for over a second each time
/// (ppm.log on 19/12: `task_milestones.rs` every few seconds, every other writer waiting behind it).
fn write_if(db: &Connection, rows: &str, sql: &str) -> rusqlite::Result<usize> {
    if crate::storage::write_guard::any_row(db, rows)? {
        db.execute(sql, [])
    } else {
        Ok(0)
    }
}

pub(crate) fn reconcile(db: &Connection, now: i64) -> rusqlite::Result<Changes> {
    let mut changes = Changes::default();
    let mut chats = Chats::default();
    let orphans = "FROM schedules WHERE milestone_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM task_milestones m WHERE m.id=schedules.milestone_id)";
    changes.removed += write_if(db, &format!("SELECT 1 {orphans}"), &format!("DELETE {orphans}"))?;
    let finished = "SELECT m.id FROM task_milestones m LEFT JOIN tasks t ON t.id=m.task_id LEFT JOIN task_statuses s ON s.id=t.status_id
                    WHERE t.id IS NULL OR t.deleted_at IS NOT NULL OR s.base_group='closed'";
    let finished_schedules = format!("FROM schedules WHERE milestone_id IN ({finished})");
    changes.removed += write_if(db, &format!("SELECT 1 {finished_schedules}"), &format!("DELETE {finished_schedules}"))?;
    let finished_times = format!("WHERE scheduled_at IS NOT NULL AND id IN ({finished})");
    write_if(
        db,
        &format!("SELECT 1 FROM task_milestones {finished_times}"),
        &format!("UPDATE task_milestones SET schedule_id=NULL,scheduled_at=NULL {finished_times}"),
    )?;
    // A schedule that is gone. Deleted with its chat (the chat no longer exists): the time is scheduled again, for the
    // chat that now wakes. Deleted by the user in the Schedules window: its time no longer names it and is not scheduled
    // again, so the task warns.
    let lost: Vec<(String, String, Option<String>)> = db
        .prepare(
            "SELECT id,task_id,schedule_target FROM task_milestones
             WHERE schedule_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM schedules s WHERE s.id=task_milestones.schedule_id)",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, task_id, aimed) in lost {
        let chat_gone = aimed.as_deref().is_none_or(|chat| chats.wakeable(db, chat).is_none());
        if chat_gone {
            db.execute("UPDATE task_milestones SET schedule_id=NULL,schedule_target=NULL,scheduled_at=NULL WHERE id=?", [&id])?;
        } else {
            db.execute("UPDATE task_milestones SET schedule_id=NULL WHERE id=?", [&id])?;
        }
        let key: Option<String> = db.query_row("SELECT project_key FROM tasks WHERE id=?", [&task_id], |r| r.get(0)).optional()?;
        if let Some(key) = key {
            changes.touched.push((task_reminder::project_name(db, &key), task_id));
        }
    }
    let pending: Vec<Pending> = db
        .prepare(
            "SELECT id,task_id,kind,label,at_local,timezone,schedule_id,scheduled_at FROM task_milestones
             WHERE at_ms>?1 AND at_ms<=?2 ORDER BY at_ms",
        )?
        .query_map(params![now, now + MAX_AHEAD_MS], |r| {
            Ok(Pending {
                id: r.get(0)?,
                task_id: r.get(1)?,
                kind: r.get(2)?,
                label: r.get(3)?,
                at: r.get(4)?,
                timezone: r.get(5)?,
                schedule_id: r.get(6)?,
                scheduled_at: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    for m in pending {
        // Most future times already have their schedule, so the cheap questions come first and the chat the time wakes
        // is worked out only for a time that may still need a schedule made or moved. A schedule that was made, then
        // deleted by the user, is never made again.
        let existing = if let Some(schedule) = m.schedule_id {
            let current: Option<(Option<String>, Option<String>)> =
                db.query_row("SELECT target_session_id,last_run_at FROM schedules WHERE id=?", [schedule], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            // One that fired, or is gone, is left alone: only a schedule not fired yet can be aimed at the wrong chat.
            let Some((aimed, None)) = current else { continue };
            Some((schedule, aimed))
        } else if m.scheduled_at.is_some() {
            continue;
        } else {
            None
        };
        let Some(task) = task_row(db, &m.task_id)? else { continue };
        let target = target_for(db, &task, &mut chats)?;
        // Not fired yet and aimed at a chat that no longer wakes for the task: moved by making it again, and the old one
        // is deleted only once the new one exists (a chat at its limit keeps the old wake-up rather than none).
        let mut replaces = None;
        if let Some((schedule, aimed)) = existing {
            if target.is_none() || aimed == target {
                continue;
            }
            replaces = Some(schedule);
        }
        let project = chats.project_name(db, &task.project_key);
        let reference = format!("{project}/{}", task.number);
        let Some(target) = target else {
            changes.failed.push((reference, m.label, "the project has no manager chat and nobody works on the task".into()));
            continue;
        };
        let zone = match jiff::tz::TimeZone::get(&m.timezone) {
            Ok(z) => z,
            Err(e) => {
                changes.failed.push((reference, m.label, e.to_string()));
                continue;
            }
        };
        let Some((_, month, day, hour, minute)) = task_reminder::parse_moment(&json!(m.at)) else { continue };
        let due = m.kind == "due";
        let mut body = Map::new();
        body.insert("target_session_id".into(), json!(target));
        body.insert("cron_expr".into(), json!(format!("{minute} {hour} {day} {month} *")));
        body.insert("timezone".into(), json!(zone.iana_name().unwrap_or(&m.timezone)));
        body.insert("recurring".into(), json!(false));
        let label = if due { "Due" } else { m.label.as_str() };
        body.insert("name".into(), json!(utf16_cap(&format!("{label}: {reference} {}", task.title), NAME_UNITS)));
        body.insert("prompt".into(), json!(prompt_of(&reference, &task.title, &m.label, &m.at, &m.timezone, due)));
        body.insert("task_id".into(), json!(m.task_id));
        match session::create(db, &body) {
            Ok(id) => {
                db.execute("UPDATE schedules SET milestone_id=? WHERE id=?", params![m.id, id])?;
                db.execute("UPDATE task_milestones SET schedule_id=?,schedule_target=?,scheduled_at=? WHERE id=?", params![id, target, now, m.id])?;
                if let Some(old) = replaces {
                    changes.removed += db.execute("DELETE FROM schedules WHERE id=?", [old])?;
                }
                changes.created.push((reference, m.label, id));
                changes.touched.push((project.clone(), m.task_id.clone()));
            }
            Err(e) => changes.failed.push((reference, m.label, failure_text(e))),
        }
    }
    Ok(changes)
}

fn failure_text(e: session::Error) -> String {
    match e {
        session::Error::Edit(problems) => problems.join("; "),
        session::Error::Refused { message, .. } => message,
    }
}

/// Runs `reconcile` and tells open Schedules windows and the scheduler when anything changed.
pub(crate) async fn run(s: &Server) {
    // One transaction, so a schedule is never left made but unlinked from its time (a second pass would duplicate it);
    // `now` is read once the database is ours, so a time that just passed is never given a cron for next year.
    let pass = move |db: &mut rusqlite::Connection| {
        let tx = db.transaction()?;
        let out = reconcile(&tx, jiff::Timestamp::now().as_millisecond())?;
        tx.commit()?;
        Ok(out)
    };
    // A pass that only reads takes no write lock; one that then writes can be told "busy" at once (its read is older
    // than another connection's write): it is run again from the start.
    match api::db_retry(s.clone(), std::time::Duration::from_secs(30), pass).await {
        Ok(changes) => {
            for (reference, label, id) in &changes.created {
                plog!(Info, "scheduler", "", "task {reference} time \"{label}\": schedule #{id} will wake its chat");
            }
            for (reference, label, why) in &changes.failed {
                if WARNED.lock().unwrap().insert(format!("{reference}\u{1}{label}\u{1}{why}")) {
                    plog!(Warn, "scheduler", "", "task {reference} time \"{label}\" has no wake-up schedule: {why}");
                }
            }
            if changes.any() {
                super::announce(s);
                s.schedules.rearm();
            }
            // The page showing the task reads its milestones' schedules again (a second pass then finds nothing to do).
            let mut touched = changes.touched;
            touched.sort();
            touched.dedup();
            for (project, task_id) in touched {
                let _ = s.events.send(json!({"type":"tasks:changed","project":project,"taskIds":[task_id]}).to_string());
            }
        }
        Err(e) => plog!(Warn, "scheduler", "", "could not schedule task times: {}", e.1),
    }
}

/// Whether a bus event can change what `reconcile` and `sweep` look at: a task write, or a schedule made, edited, moved
/// or deleted. A schedule running its course (`schedules::announce_run`: due, delivered, finished, failed, paused)
/// changes none of it, yet fires every time a recurring schedule ticks, so it must not start a pass.
fn changes_task_times(event: &str) -> bool {
    if event.contains("\"tasks:changed\"") {
        return true;
    }
    if !event.contains("\"schedules:changed\"") {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(event).map_or(true, |v| v["run"] != json!(true))
}

/// After any task write or schedule change: reminders of finished tasks go, and the task times get their schedules.
/// Bursts of events are folded into one pass; a pass that changes nothing announces nothing, so the two events cannot
/// keep each other going.
pub(crate) async fn follow_task_writes(s: Server) {
    let mut rx = s.events.subscribe();
    loop {
        let event = match rx.recv().await {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => String::from("\"tasks:changed\""),
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        };
        if !changes_task_times(&event) {
            continue;
        }
        while rx.try_recv().is_ok() {}
        task_reminder::sweep(&s).await;
        run(&s).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = "00000000-0000-4000-8000-0000000000c1";
    const MGR: &str = "00000000-0000-4000-8000-0000000000c2";

    fn scratch() -> (tempfile::TempDir, crate::storage::Db, String) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        let proj = dir.path().to_string_lossy().into_owned();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('nx',?,0)", [&proj]).unwrap();
        for (id, title) in [(CHAT, "DR"), (MGR, "QL")] {
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'nx',?,'2026-12-01')", params![id, title]).unwrap();
        }
        db.execute("INSERT INTO task_projects(project_key,project_path,enabled) VALUES(?1,?1,1)", [&proj]).unwrap();
        db.execute("INSERT INTO task_statuses(id,project_key,name,base_group) VALUES('open',?1,'To do','not_started'),('done',?1,'Done','closed')", [&proj]).unwrap();
        db.execute(
            "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,working_session_id,created_at,updated_at) VALUES('t1',?,464,'DR window','open','now','must',?,0,0)",
            params![proj, CHAT],
        )
        .unwrap();
        (dir, db, proj)
    }

    fn add(db: &Connection, id: &str, kind: &str, label: &str, at_ms: i64) {
        let at = chrono::DateTime::from_timestamp_millis(at_ms).unwrap().format("%Y-%m-%dT%H:%M").to_string();
        db.execute(
            "INSERT INTO task_milestones(id,task_id,kind,label,at_local,timezone,at_ms,created_at) VALUES(?,'t1',?,?,?,'UTC',?,0)",
            params![id, kind, label, at, at_ms],
        )
        .unwrap();
    }

    fn schedules(db: &Connection) -> Vec<(i64, String, String, Option<String>, String)> {
        db.prepare("SELECT id,target_session_id,cron_expr,milestone_id,name FROM schedules ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn each_future_time_gets_one_schedule_for_the_working_chat() {
        let (_dir, db, _) = scratch();
        let now = jiff::Timestamp::now().as_millisecond();
        let hour = 3_600_000;
        add(&db, "m1", "milestone", "F0b", (now / 60_000 + 120) * 60_000);
        add(&db, "m2", "due", "Due", (now / 60_000 + 240) * 60_000);
        add(&db, "m3", "milestone", "Past", now - hour);
        let first = reconcile(&db, now).unwrap();
        assert_eq!(first.created.len(), 2, "{first:?}");
        assert!(first.failed.is_empty());
        let rows = schedules(&db);
        assert!(rows.iter().all(|r| r.1 == CHAT), "aimed at the working chat");
        assert_eq!(rows[0].3.as_deref(), Some("m1"));
        assert!(rows[0].4.starts_with("F0b: nx/464"), "{}", rows[0].4);
        assert!(rows[1].4.starts_with("Due: nx/464"), "{}", rows[1].4);
        let bound: String = db.query_row("SELECT task_id FROM schedules WHERE id=?", [rows[0].0], |r| r.get(0)).unwrap();
        assert_eq!(bound, "t1");
        assert_eq!(first.touched.len(), 2);
        assert_eq!(reconcile(&db, now).unwrap(), Changes::default(), "a second pass changes nothing");
        // A pass with nothing to do never asks for the write lock: it goes through while another connection holds it,
        // without waiting (it runs after every task and schedule event).
        let holder = Connection::open(_dir.path().join("ppm-rs.db")).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let started = std::time::Instant::now();
        let (quiet, waited) = crate::storage::busy_wait::with_limit(std::time::Duration::from_millis(200), || {
            let tx = db.unchecked_transaction().unwrap();
            let out = reconcile(&tx, now);
            tx.commit().unwrap();
            out
        });
        holder.execute_batch("COMMIT").unwrap();
        assert_eq!(quiet.unwrap(), Changes::default());
        assert_eq!(waited, std::time::Duration::ZERO, "it did not wait for the lock");
        assert!(started.elapsed() < std::time::Duration::from_millis(1000), "{:?}", started.elapsed());

        // The user deletes one: not put back, and the task's page is told.
        db.execute("DELETE FROM schedules WHERE milestone_id='m1'", []).unwrap();
        let after_delete = reconcile(&db, now).unwrap();
        assert!(after_delete.created.is_empty());
        assert_eq!(after_delete.touched, vec![("nx".to_owned(), "t1".to_owned())]);
        let sid: Option<i64> = db.query_row("SELECT schedule_id FROM task_milestones WHERE id='m1'", [], |r| r.get(0)).unwrap();
        assert_eq!(sid, None, "its milestone no longer names it");

        // The time changes: the row is replaced, the old schedule removed, a new one made.
        db.execute("DELETE FROM task_milestones WHERE id='m2'", []).unwrap();
        add(&db, "m4", "due", "Due", (now / 60_000 + 300) * 60_000);
        let moved = reconcile(&db, now).unwrap();
        assert_eq!((moved.removed, moved.created.len()), (1, 1), "{moved:?}");

        // Nobody works on it any more: the pending schedule moves to the manager chat.
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) SELECT project_key,project_key,?,'claude','user',0 FROM tasks WHERE id='t1'",
            [MGR],
        )
        .unwrap();
        db.execute("UPDATE tasks SET working_session_id=NULL WHERE id='t1'", []).unwrap();
        reconcile(&db, now).unwrap();
        assert!(schedules(&db).iter().all(|r| r.1 == MGR), "{:?}", schedules(&db));

        // A chat that runs with more permissions than the manager is never woken for it: the manager is.
        db.execute("UPDATE tasks SET working_session_id=?", [CHAT]).unwrap();
        db.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?,'bypassPermissions'),(?,'acceptEdits')", params![CHAT, MGR]).unwrap();
        reconcile(&db, now).unwrap();
        assert!(schedules(&db).iter().all(|r| r.1 == MGR), "{:?}", schedules(&db));
        db.execute("UPDATE chat_permission_modes SET mode='plan' WHERE id=?", [CHAT]).unwrap();
        reconcile(&db, now).unwrap();
        assert!(schedules(&db).iter().all(|r| r.1 == CHAT), "a chat with fewer rights is woken itself: {:?}", schedules(&db));

        // The chat a schedule was aimed at is deleted: its time is scheduled again for the manager.
        db.execute("DELETE FROM chat_sessions WHERE id=?", [CHAT]).unwrap();
        reconcile(&db, now).unwrap();
        reconcile(&db, now).unwrap();
        assert_eq!(schedules(&db).len(), 1, "only the due time is scheduled (F0b was deleted by the user): {:?}", schedules(&db));
        assert!(schedules(&db).iter().all(|r| r.1 == MGR), "{:?}", schedules(&db));

        // Closing the task deletes its schedules; reopening it schedules the times again.
        db.execute("UPDATE tasks SET status_id='done' WHERE id='t1'", []).unwrap();
        reconcile(&db, now).unwrap();
        assert!(schedules(&db).is_empty());
        db.execute("UPDATE tasks SET status_id='open' WHERE id='t1'", []).unwrap();
        assert_eq!(reconcile(&db, now).unwrap().created.len(), 2, "m1 and m4 again");
    }

    /// `n` more open tasks, each worked on by `CHAT`, each with one time `n` hours out; the project's manager is `MGR`.
    fn many_times(db: &Connection, n: i64, now: i64) {
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) SELECT project_key,project_key,?,'claude','user',0 FROM tasks WHERE id='t1'",
            [MGR],
        )
        .unwrap();
        for i in 0..n {
            let at = (now / 60_000 + 120 + i) * 60_000;
            let local = chrono::DateTime::from_timestamp_millis(at).unwrap().format("%Y-%m-%dT%H:%M").to_string();
            db.execute(
                "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,working_session_id,created_at,updated_at)
                 SELECT ?,project_key,?,'Task','open','now','must',?,0,0 FROM tasks WHERE id='t1'",
                params![format!("x{i}"), 1000 + i, CHAT],
            )
            .unwrap();
            db.execute(
                "INSERT INTO task_milestones(id,task_id,kind,label,at_local,timezone,at_ms,created_at) VALUES(?,?,'milestone','go',?,'UTC',?,0)",
                params![format!("m{i}"), format!("x{i}"), local, at],
            )
            .unwrap();
        }
    }

    fn reset_probes() {
        probes::AI_LOADS.with(|n| n.set(0));
        probes::RESOLVES.with(|n| n.set(0));
        probes::TARGET_LOOKUPS.with(|n| n.set(0));
    }

    fn probe(counter: &'static std::thread::LocalKey<std::cell::Cell<usize>>) -> usize {
        counter.with(|n| n.get())
    }

    #[test]
    fn a_pass_over_many_times_works_out_each_chat_once() {
        let (_dir, db, _) = scratch();
        let now = jiff::Timestamp::now().as_millisecond();
        many_times(&db, 20, now);

        reset_probes();
        let started = std::time::Instant::now();
        let first = reconcile(&db, now).unwrap();
        let took = started.elapsed();
        assert_eq!(first.created.len(), 20, "{first:?}");
        // Twenty times (the most one chat may hold), one working chat, one manager: the AI config is read once and each chat is resolved once.
        assert_eq!(probe(&probes::AI_LOADS), 1, "the AI config is read once per pass, not once per time");
        assert_eq!(probe(&probes::RESOLVES), 1, "the working chat resolves once (the manager is never asked)");
        eprintln!("pass over 20 new times: {took:?}, ai loads {}, resolves {}", probe(&probes::AI_LOADS), probe(&probes::RESOLVES));

        // A pass that finds everything scheduled still looks at each unfired schedule's chat, with the same single read.
        reset_probes();
        let started = std::time::Instant::now();
        assert_eq!(reconcile(&db, now).unwrap(), Changes::default());
        eprintln!("steady pass over 20 scheduled times: {:?}, ai loads {}, resolves {}", started.elapsed(), probe(&probes::AI_LOADS), probe(&probes::RESOLVES));
        assert_eq!(probe(&probes::AI_LOADS), 1);
        assert_eq!(probe(&probes::RESOLVES), 1);
    }

    #[test]
    fn a_time_whose_schedule_fired_or_was_deleted_costs_no_chat_lookup() {
        let (_dir, db, _) = scratch();
        let now = jiff::Timestamp::now().as_millisecond();
        many_times(&db, 20, now);
        reconcile(&db, now).unwrap();

        // Half of the schedules have fired.
        db.execute("UPDATE schedules SET last_run_at='2026-12-26T00:00:00.000Z' WHERE milestone_id IN (SELECT id FROM task_milestones WHERE CAST(substr(id,2) AS INTEGER)<10)", []).unwrap();
        reset_probes();
        assert_eq!(reconcile(&db, now).unwrap(), Changes::default());
        assert_eq!(probe(&probes::TARGET_LOOKUPS), 10, "only the ten that have not fired are looked at");

        // All fired: nothing is looked up, the AI config is not even read.
        db.execute("UPDATE schedules SET last_run_at='2026-12-26T00:00:00.000Z'", []).unwrap();
        reset_probes();
        assert_eq!(reconcile(&db, now).unwrap(), Changes::default());
        assert_eq!((probe(&probes::TARGET_LOOKUPS), probe(&probes::AI_LOADS), probe(&probes::RESOLVES)), (0, 0, 0));

        // The user deletes them all: each time remembers it was scheduled once, so none is looked up or made again.
        db.execute("DELETE FROM schedules", []).unwrap();
        reconcile(&db, now).unwrap();
        reset_probes();
        let again = reconcile(&db, now).unwrap();
        assert!(again.created.is_empty(), "{again:?}");
        assert_eq!(probe(&probes::TARGET_LOOKUPS), 0);
    }

    #[test]
    fn only_a_task_write_or_a_schedule_edit_starts_a_pass() {
        assert!(changes_task_times(r#"{"type":"tasks:changed","project":"nx","taskIds":["t1"]}"#));
        assert!(changes_task_times(r#"{"type":"schedules:changed"}"#), "a schedule made, edited or deleted");
        assert!(changes_task_times("not json but \"schedules:changed\""), "an event that cannot be read is treated as a change");
        assert!(!changes_task_times(r#"{"type":"schedules:changed","run":true}"#), "a schedule running its course changes no task time");
        assert!(!changes_task_times(r#"{"type":"session:phase_changed","sessionId":"x"}"#));
        assert!(changes_task_times(r#"{"type":"schedules:changed","run":false}"#));
    }

    #[test]
    fn a_long_name_is_cut_between_characters() {
        let name = format!("{}😀", "a".repeat(98));
        let cut = utf16_cap(&name, 99);
        assert!(cut.ends_with('…') && !cut.contains('\u{fffd}'), "{cut}");
        assert!(cut.encode_utf16().count() <= 99);
        assert_eq!(utf16_cap("short", 99), "short");
    }

    #[test]
    fn a_task_with_no_chat_to_wake_reports_why() {
        let (_dir, db, _) = scratch();
        db.execute("UPDATE tasks SET working_session_id=NULL", []).unwrap();
        let now = jiff::Timestamp::now().as_millisecond();
        add(&db, "m1", "milestone", "go/no-go", now + 7_200_000);
        let out = reconcile(&db, now).unwrap();
        assert!(out.created.is_empty());
        assert_eq!(out.failed.len(), 1);
        assert!(out.failed[0].2.contains("no manager chat"), "{:?}", out.failed);
    }
}
