//! Cards about a task, when the task closes or opens again (card withdrawal on only; `card-task-closure.ts`, TS
//! 8648958bf + 660091e6e). A manager names the task a card is about with `report_to_assistant`'s `task`; then:
//!
//! - no card about it is closed when the task closes; each only says the task was closed, and stays until the user
//!   dismisses it (or its author withdraws it);
//! - a `done` or `failed` card stays because the user has not read it yet: a manager files its report and closes the
//!   task a second later, so clearing it on close took nearly every report away unseen;
//! - a card that waits on the user stays because a closed task does not mean the question was answered; the manager's
//!   task-close answer lists it (`waiting_cards_about_closed_task` in `tasks/mcp_tools.rs`);
//! - the task opening again takes that line away.
//!
//! Driven by the task store's `tasks:changed` events (every door: the page, the AI's task tools, Telegram).
use serde_json::{json, Map, Value};

/// A task's state as the cards need it: closed (and how) or open. `None` when it is gone.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskState {
    pub closed: bool,
    pub closed_as: Option<String>,
}

pub struct Deps<'a> {
    pub on: bool,
    pub now: i64,
    pub task: &'a dyn Fn(&str) -> Option<TaskState>,
    /// The open cards about these tasks: `(id, payload)`.
    pub open_cards: &'a dyn Fn(&[String]) -> Vec<(String, Value)>,
    pub patch: &'a dyn Fn(&str, Map<String, Value>),
}

/// Settles the open cards about these tasks after a change to them; answers how many changed.
pub fn settle_task_cards(task_ids: &[String], deps: &Deps) -> usize {
    if !deps.on || task_ids.is_empty() {
        return 0;
    }
    let mut changed = 0;
    for (id, payload) in (deps.open_cards)(task_ids) {
        let Some(task_id) = payload["aboutTask"]["taskId"].as_str() else { continue };
        // A deleted task says nothing about the question; the card is left as it was.
        let Some(task) = (deps.task)(task_id) else { continue };
        let marked = payload["taskClosed"].is_object();
        let mut patch = Map::new();
        if task.closed && !marked {
            patch.insert("taskClosed".into(), json!({"closedAs": task.closed_as, "at": deps.now}));
        } else if !task.closed && marked {
            patch.insert("taskClosed".into(), Value::Null);
        } else {
            continue;
        }
        (deps.patch)(&id, patch);
        changed += 1;
    }
    changed
}

/// The task ids a `/ws/global` event names when it is a task change.
pub fn changed_task_ids(event: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(event) else { return Vec::new() };
    if v["type"] != "tasks:changed" {
        return Vec::new();
    }
    v["taskIds"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

pub fn task_state(db: &rusqlite::Connection, id: &str) -> Option<TaskState> {
    use rusqlite::OptionalExtension;
    db.query_row(
        "SELECT s.base_group, s.closed_as FROM tasks t JOIN task_statuses s ON s.id = t.status_id
         WHERE t.id = ?1 AND t.deleted_at IS NULL",
        [id],
        |r| Ok(TaskState { closed: r.get::<_, String>(0)? == "closed", closed_as: r.get(1)? }),
    )
    .optional()
    .ok()
    .flatten()
}

/// Every task an open card is about: what is settled again when task changes were missed.
pub fn tasks_with_open_cards(db: &rusqlite::Connection) -> Vec<String> {
    let Ok(mut stmt) = db.prepare(
        "SELECT DISTINCT json_extract(payload_json, '$.aboutTask.taskId') FROM assistant_cards
         WHERE status = 'open' AND json_extract(payload_json, '$.aboutTask.taskId') IS NOT NULL",
    ) else {
        return Vec::new();
    };
    stmt.query_map([], |r| r.get::<_, String>(0)).map(|rows| rows.flatten().collect()).unwrap_or_default()
}

pub fn open_cards_about(db: &rusqlite::Connection, task_ids: &[String]) -> Vec<(String, Value)> {
    let Ok(mut stmt) = db.prepare(
        "SELECT id, payload_json FROM assistant_cards
         WHERE status = 'open' AND json_extract(payload_json, '$.aboutTask.taskId') = ?1 ORDER BY created_at",
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for t in task_ids {
        let Ok(rows) = stmt.query_map([t], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))) else { continue };
        for (id, raw) in rows.flatten() {
            let payload = raw.and_then(|p| serde_json::from_str(&p).ok()).unwrap_or(Value::Null);
            out.push((id, payload));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn a_closed_task_marks_every_open_card_about_it_and_reopening_takes_the_line_away() {
        let cards = vec![
            ("done1".to_owned(), json!({"aboutTask":{"taskId":"t1","ref":"ppm/1"}})),
            ("ask1".to_owned(), json!({"aboutTask":{"taskId":"t1","ref":"ppm/1"}})),
            ("marked".to_owned(), json!({"aboutTask":{"taskId":"t2","ref":"ppm/2"},"taskClosed":{"closedAs":"done","at":1}})),
            ("gone".to_owned(), json!({"aboutTask":{"taskId":"t3","ref":"ppm/3"}})),
        ];
        let patched = RefCell::new(Vec::<(String, Value)>::new());
        let task = |id: &str| match id {
            "t1" => Some(TaskState { closed: true, closed_as: Some("done".into()) }),
            "t2" => Some(TaskState { closed: false, closed_as: None }),
            _ => None,
        };
        let open = |_: &[String]| cards.clone();
        let patch = |id: &str, p: Map<String, Value>| patched.borrow_mut().push((id.to_owned(), Value::Object(p)));
        let deps = Deps { on: true, now: 42, task: &task, open_cards: &open, patch: &patch };
        assert_eq!(settle_task_cards(&["t1".into(), "t2".into(), "t3".into()], &deps), 3);
        assert_eq!(
            *patched.borrow(),
            vec![
                ("done1".to_owned(), json!({"taskClosed":{"closedAs":"done","at":42}})),
                ("ask1".to_owned(), json!({"taskClosed":{"closedAs":"done","at":42}})),
                ("marked".to_owned(), json!({"taskClosed":null})),
            ]
        );
        let off = Deps { on: false, ..deps };
        assert_eq!(settle_task_cards(&["t1".into()], &off), 0, "card withdrawal off: nothing");
    }

    #[test]
    fn missed_changes_are_made_up_from_every_task_an_open_card_is_about() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE assistant_cards(id TEXT, status TEXT, payload_json TEXT, created_at INTEGER)").unwrap();
        for (id, status, payload) in [
            ("a", "open", r#"{"aboutTask":{"taskId":"t1"}}"#),
            ("b", "open", r#"{"aboutTask":{"taskId":"t1"}}"#),
            ("c", "open", r#"{"aboutTask":{"taskId":"t2"}}"#),
            ("d", "dismissed", r#"{"aboutTask":{"taskId":"t3"}}"#),
            ("e", "open", r#"{"title":"no task"}"#),
        ] {
            db.execute("INSERT INTO assistant_cards VALUES (?1,?2,?3,0)", [id, status, payload]).unwrap();
        }
        let mut ids = tasks_with_open_cards(&db);
        ids.sort();
        assert_eq!(ids, vec!["t1", "t2"]);
    }

    #[test]
    fn only_task_changes_name_tasks() {
        assert_eq!(changed_task_ids(r#"{"type":"tasks:changed","taskIds":["a","b"]}"#), vec!["a", "b"]);
        assert!(changed_task_ids(r#"{"type":"journal:changed","taskIds":["a"]}"#).is_empty());
        assert!(changed_task_ids("not json").is_empty());
    }

    #[test]
    fn the_closed_line_reads_like_every_surface_and_only_on_an_open_card() {
        use crate::assistant::telegram::card_format::card_task_closed_text;
        let card = json!({"status":"open","payload":{"aboutTask":{"ref":"ppm/76"},"taskClosed":{"closedAs":"done","at":1}}});
        assert_eq!(card_task_closed_text(&card).as_deref(), Some("Task ppm/76 was closed (done)."));
        let plain = json!({"status":"open","payload":{"aboutTask":{"ref":"ppm/76"},"taskClosed":{"closedAs":null,"at":1}}});
        assert_eq!(card_task_closed_text(&plain).as_deref(), Some("Task ppm/76 was closed."));
        let ended = json!({"status":"dismissed","payload":card["payload"].clone()});
        assert_eq!(card_task_closed_text(&ended), None);
    }
}
