//! The open tasks waiting on the user, counted the way the Tasks page's "Waiting on you" chip counts them (open, not
//! deleted, not snoozed, `waiting_on = me`, in a project with Tasks on), and which of them already have something in
//! front of the user. Shared by `chats_attention` (its `waitingTasks` group) and the daily nudge of the manager
//! ([`super::wait_nudge`]).
//!
//! "Covered" is worked out from what is open now, never stored on the task: a task is covered when an open Assistant
//! card names it (`aboutTask.taskId`, or one of the card's `tasks`), when its working chat shows a card or lost one
//! (an unread approval or question), or when the task is itself an undecided decision, which the user answers on the
//! task.
use rusqlite::{named_params, Connection};
use serde_json::Value;
use std::collections::HashSet;

/// One open task waiting on the user.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WaitingTask {
    pub id: String,
    pub project_key: String,
    pub project: String,
    pub number: i64,
    pub title: String,
    pub status_id: String,
    pub working_session_id: Option<String>,
    pub due_date: Option<String>,
    /// The task's due time, when it has one (`task_milestones` kind `due`).
    pub due_at_ms: Option<i64>,
    /// When the wait began: entering a Waiting status, else `waiting_since`.
    pub waited_since: Option<i64>,
    /// A decision with options and nothing chosen yet.
    pub open_decision: bool,
    pub covered: bool,
}

impl WaitingTask {
    /// `ppm/12`.
    pub(crate) fn reference(&self) -> String {
        format!("{}/{}", self.project, self.number)
    }
}

/// When a task entered its current Waiting status, from its history.
pub(crate) fn waiting_started_at(db: &Connection, task_id: &str) -> Option<i64> {
    use rusqlite::OptionalExtension;
    db.query_row(
        "SELECT h.at FROM task_history h, json_each(h.changes_json) c
           JOIN task_statuses st ON st.id = json_extract(c.value, '$.after')
           LEFT JOIN task_statuses old ON old.id = json_extract(c.value, '$.before')
          WHERE h.task_id = ?1
            AND json_extract(c.value, '$.field') = 'statusId'
            AND st.base_group = 'waiting'
            AND coalesce(old.base_group, '') <> 'waiting'
          ORDER BY h.at DESC, h.id DESC LIMIT 1",
        [task_id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
}

/// The wait's start the way the Tasks page and the digest read it (`ppm-tasks-waiting.ts::waitedSince`).
pub(crate) fn waited_since(db: &Connection, task_id: &str, base_group: &str, waiting_since: Option<i64>) -> Option<i64> {
    if base_group == "waiting" {
        if let Some(started) = waiting_started_at(db, task_id) {
            return Some(started);
        }
    }
    waiting_since
}

const LIST: &str = "
SELECT t.id, t.project_key, p.name, t.number, t.title, t.status_id, t.working_session_id, t.due_date, t.waiting_since,
       coalesce(st.base_group,'not_started'), t.decision_json,
       (SELECT at_ms FROM task_milestones WHERE task_id=t.id AND kind='due' LIMIT 1)
  FROM tasks t JOIN projects p ON t.project_key=p.path
  JOIN task_projects tp ON tp.project_key=t.project_key AND tp.enabled=1
  LEFT JOIN task_statuses st ON t.status_id=st.id
 WHERE t.deleted_at IS NULL AND t.waiting_on_member_id='me' AND coalesce(st.base_group,'')<>'closed'
   AND NOT ((t.snoozed_until IS NOT NULL OR t.snooze_until_change)
        AND NOT coalesce(t.snoozed_until <= :today OR (t.snooze_until_change AND EXISTS (
            SELECT 1 FROM task_links l JOIN task_link_state s ON s.kind=l.kind AND s.ref=l.ref
             WHERE l.task_id=t.id AND l.kind IN ('pr','jira') AND s.project_key=t.project_key
               AND s.snooze_changed_at > coalesce(t.snoozed_at,0))), 0))
 ORDER BY p.sort_order, p.rowid, t.number";

/// Every open task waiting on the user, oldest wait first (a task with no known start last). `today` is the local date
/// a snooze is compared with (`YYYY-MM-DD`). `covered` is false until [`mark_covered`].
pub(crate) fn list(db: &Connection, today: &str) -> rusqlite::Result<Vec<WaitingTask>> {
    let mut stmt = db.prepare(LIST)?;
    let rows = stmt
        .query_map(named_params! {":today": today}, |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<i64>>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<i64>>(11)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out: Vec<WaitingTask> = rows
        .into_iter()
        .map(|(id, project_key, project, number, title, status_id, working, due_date, waiting_since, base_group, decision, due_at_ms)| {
            let waited = waited_since(db, &id, &base_group, waiting_since);
            WaitingTask {
                open_decision: open_decision(decision.as_deref()),
                waited_since: waited,
                id,
                project_key,
                project,
                number,
                title,
                status_id,
                working_session_id: working.filter(|s| !s.is_empty()),
                due_date: due_date.filter(|s| !s.is_empty()),
                due_at_ms,
                covered: false,
            }
        })
        .collect();
    out.sort_by_key(|t| t.waited_since.unwrap_or(i64::MAX));
    Ok(out)
}

/// A decision the user still has to make on the task itself.
fn open_decision(raw: Option<&str>) -> bool {
    let Some(d) = raw.and_then(|r| serde_json::from_str::<Value>(r).ok()) else { return false };
    d["options"].as_array().is_some_and(|o| !o.is_empty()) && d["chosen"].is_null()
}

/// Tasks an open Assistant card names: its `aboutTask`, or any of the `tasks` a PPM alert card lists.
pub(crate) fn card_task_ids(db: &Connection) -> rusqlite::Result<HashSet<String>> {
    let mut stmt = db.prepare("SELECT payload_json FROM assistant_cards WHERE status='open' AND json_valid(payload_json)")?;
    let mut out = HashSet::new();
    for raw in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let Ok(payload) = serde_json::from_str::<Value>(&raw?) else { continue };
        if let Some(id) = payload["aboutTask"]["taskId"].as_str() {
            out.insert(id.to_owned());
        }
        for t in payload["tasks"].as_array().into_iter().flatten() {
            if let Some(id) = t["taskId"].as_str() {
                out.insert(id.to_owned());
            }
        }
    }
    Ok(out)
}

/// Chats whose approval or question card was shown and is still unread (a card lost to a restart), by raw id.
pub(crate) fn lost_card_sessions(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.prepare("SELECT session_id FROM session_unread WHERE count>0 AND type IN ('approval_request','question')")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect()
}

/// Sets `covered` on each task. `card_sessions` holds the canonical ids of chats showing a card now or with a lost one;
/// `canonical` turns a stored working-chat id into that same form.
pub(crate) fn mark_covered(
    tasks: &mut [WaitingTask],
    card_task_ids: &HashSet<String>,
    card_sessions: &HashSet<String>,
    canonical: &dyn Fn(&str) -> String,
) {
    for t in tasks {
        let chat_card = t.working_session_id.as_deref().is_some_and(|s| card_sessions.contains(s) || card_sessions.contains(&canonical(s)));
        t.covered = t.open_decision || card_task_ids.contains(&t.id) || chat_card;
    }
}

/// [`list`] with `covered` set. `live_card_sessions`: the chats showing a card now (any id form); chats that lost one
/// are read here. `canonical` turns any session id into the form both are compared in.
pub(crate) fn read(
    db: &Connection,
    today: &str,
    live_card_sessions: &[String],
    canonical: &dyn Fn(&str) -> String,
) -> rusqlite::Result<Vec<WaitingTask>> {
    let mut sessions: HashSet<String> = live_card_sessions.iter().map(|s| canonical(s)).collect();
    sessions.extend(lost_card_sessions(db)?.iter().map(|s| canonical(s)));
    let mut tasks = list(db, today)?;
    mark_covered(&mut tasks, &card_task_ids(db)?, &sessions, canonical);
    Ok(tasks)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rusqlite::params;

    pub(crate) fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE projects(name TEXT PRIMARY KEY, path TEXT NOT NULL, sort_order INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
        db.execute_batch(
            "INSERT INTO projects(name,path) VALUES('ppm','/p/ppm'),('off','/p/off');
             INSERT INTO task_projects(project_key,project_path,enabled) VALUES('/p/ppm','/p/ppm',1),('/p/off','/p/off',0);
             INSERT INTO task_statuses(id,project_key,name,base_group,position) VALUES
               ('w','/p/ppm','Waiting','waiting',1),('d','/p/ppm','Done','closed',2),('t','/p/ppm','To do','not_started',0),
               ('w2','/p/off','Waiting','waiting',1);",
        )
        .unwrap();
        db
    }

    pub(crate) fn task(db: &Connection, id: &str, key: &str, n: i64, status: &str, waiting: Option<&str>, since: i64) {
        db.execute(
            "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,waiting_on_member_id,waiting_since,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,'week','should',?6,?7,0,0)",
            params![id, key, n, format!("Task {n}"), status, waiting, since],
        )
        .unwrap();
    }

    #[test]
    fn lists_only_open_unsnoozed_waiting_on_me_tasks_of_projects_with_tasks_on() {
        let db = db();
        task(&db, "a", "/p/ppm", 1, "w", Some("me"), 3000);
        task(&db, "b", "/p/ppm", 2, "t", Some("me"), 1000); // To do with waiting_on=me counts, as on the page
        task(&db, "c", "/p/ppm", 3, "w", Some("m-1"), 1000); // someone else
        task(&db, "d", "/p/ppm", 4, "d", Some("me"), 1000); // closed
        task(&db, "e", "/p/ppm", 5, "w", Some("me"), 1000);
        db.execute("UPDATE tasks SET deleted_at=1 WHERE id='e'", []).unwrap();
        task(&db, "f", "/p/ppm", 6, "w", Some("me"), 1000);
        db.execute("UPDATE tasks SET snoozed_until='2099-01-01' WHERE id='f'", []).unwrap();
        task(&db, "g", "/p/ppm", 7, "w", Some("me"), 1000);
        db.execute("UPDATE tasks SET snoozed_until='2026-01-01' WHERE id='g'", []).unwrap(); // snooze over
        task(&db, "h", "/p/off", 1, "w2", Some("me"), 1000); // Tasks off
        let got: Vec<String> = list(&db, "2026-12-14").unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(got, vec!["b", "g", "a"]);
    }

    #[test]
    fn waited_since_prefers_entering_the_waiting_status() {
        let db = db();
        task(&db, "a", "/p/ppm", 1, "w", Some("me"), 9000);
        db.execute(
            "INSERT INTO task_history(task_id,project_key,at,actor_kind,actor_label,via,kind,changes_json)
             VALUES('a','/p/ppm',500,'user','You','ui','updated','[{\"field\":\"statusId\",\"before\":\"t\",\"after\":\"w\"}]')",
            [],
        )
        .unwrap();
        assert_eq!(list(&db, "2026-12-14").unwrap()[0].waited_since, Some(500));
    }

    #[test]
    fn covered_by_an_open_card_a_card_in_its_chat_or_an_open_decision() {
        let db = db();
        for (i, id) in ["card", "alert", "chat", "migrated", "decision", "decided", "bare", "closed-card"].iter().enumerate() {
            task(&db, id, "/p/ppm", i as i64 + 1, "w", Some("me"), 1000);
        }
        let card = |id: &str, status: &str, payload: Value| {
            db.execute(
                "INSERT INTO assistant_cards(id,kind,project_key,title,payload_json,status,created_at,updated_at) VALUES(?1,'done','/p/ppm','t',?2,?3,1,1)",
                params![id, payload.to_string(), status],
            )
            .unwrap();
        };
        card("c1", "open", serde_json::json!({"aboutTask":{"taskId":"card","ref":"ppm/1"}}));
        card("c2", "open", serde_json::json!({"tasks":[{"taskId":"alert"}]}));
        card("c3", "dismissed", serde_json::json!({"aboutTask":{"taskId":"closed-card"}}));
        db.execute_batch(
            "UPDATE tasks SET working_session_id='s-chat' WHERE id='chat';
             UPDATE tasks SET working_session_id='s-old' WHERE id='migrated';
             UPDATE tasks SET decision_json='{\"options\":[{\"id\":\"a\",\"label\":\"A\"}]}' WHERE id='decision';
             UPDATE tasks SET decision_json='{\"options\":[{\"id\":\"a\",\"label\":\"A\"}],\"chosen\":{\"optionId\":\"a\"}}' WHERE id='decided';",
        )
        .unwrap();
        let mut tasks = list(&db, "2026-12-14").unwrap();
        let sessions: HashSet<String> = ["s-chat".to_owned(), "s-new".to_owned()].into();
        let canonical = |s: &str| if s == "s-old" { "s-new".to_owned() } else { s.to_owned() };
        mark_covered(&mut tasks, &card_task_ids(&db).unwrap(), &sessions, &canonical);
        let mut covered: Vec<&str> = tasks.iter().filter(|t| t.covered).map(|t| t.id.as_str()).collect();
        covered.sort();
        assert_eq!(covered, vec!["alert", "card", "chat", "decision", "migrated"]);
    }
}
