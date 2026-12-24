//! Cards about a task, when the task closes or opens again (card withdrawal on only). A manager names the task a card is
//! about with `report_to_assistant`'s `task`; then:
//!
//! - a card that waits on the user (`needs_decision`, `urgent`) is **withdrawn by PPM when the task closes**, whether it
//!   closed as done or as dropped, with "Task ppm/76 was closed as done" on the card; the user can bring it back
//!   (Restore). The user chose this: a decision about a closed task is almost always stale, and a pile of them left
//!   waiting is what the duplicate guard exists to stop. Before it, such a card stayed because a closed task does not
//!   mean the question was answered (a merge waiting on the user's OK, say);
//! - a `done` or `failed` card stays because the user has not read it yet: a manager files its report and closes the
//!   task a second later, so clearing it on close took nearly every report away unseen (and one held for the morning
//!   never went out at all). It only says the task was closed (`taskClosed`);
//! - the task opening again takes that line away; a withdrawn card stays withdrawn.
//!
//! Driven by the task store's `tasks:changed` events, which every door sends (the page, the AI's task tools, Telegram).
use crate::{api, Server};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

/// A task's state: closed (and how), or open; `None` when it is gone (deleted or never there).
fn task_state(db: &Connection, id: &str) -> rusqlite::Result<Option<(bool, Option<String>)>> {
    db.query_row(
        "SELECT s.base_group='closed', s.closed_as FROM tasks t LEFT JOIN task_statuses s ON s.id=t.status_id
          WHERE t.id=? AND t.deleted_at IS NULL",
        [id],
        |r| Ok((r.get::<_, Option<bool>>(0)?.unwrap_or(false), r.get::<_, Option<String>>(1)?)),
    )
    .optional()
}

fn withdraw_on(db: &Connection) -> rusqlite::Result<bool> {
    let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional()?;
    let ai: Value = raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or_else(|| json!({}));
    Ok(super::report_tools::withdraw_on(&ai))
}

/// The cards PPM withdraws when their task closes: the ones that wait on the user's answer.
const WITHDRAWN_ON_CLOSE: [&str; 2] = ["needs_decision", "urgent"];

/// Withdraws one open card because its task closed: answered by PPM, the reason on the card, restorable like any
/// withdrawal. `None` when the card was no longer open (the user answered a moment ago and wins).
fn withdraw_for_closed_task(
    db: &Connection,
    id: &str,
    payload: &serde_json::Map<String, Value>,
    closed_as: Option<&str>,
    now: i64,
) -> rusqlite::Result<Option<(Value, bool)>> {
    let reference = payload.get("aboutTask").and_then(|t| t["ref"].as_str()).filter(|r| !r.is_empty()).unwrap_or("the task");
    let how = closed_as.filter(|c| !c.is_empty()).map(|c| format!(" as {c}")).unwrap_or_default();
    let reason = format!("Task {reference} was closed{how}");
    let answer = json!({
        "by": "ppm", "channel": "ppm", "at": now,
        "note": format!("{reason}: withdrawn."),
        "withdrawn": {"reason": reason, "taskClosed": {"closedAs": closed_as, "at": now}},
    });
    let tx = db.unchecked_transaction()?;
    let moved = super::card_store::cas_in(&tx, id, "open", "dismissed", Some(&answer), now)?;
    tx.commit()?;
    Ok(if moved.ok { moved.card.map(|card| (card, moved.waiting_moved)) } else { None })
}

/// Settles the open cards about these tasks after a change to them (`settleTaskCards`); answers the cards it changed, as
/// they now read, each with whether the waiting counts moved.
pub(crate) fn settle_task_cards(db: &Connection, task_ids: &[String], now: i64) -> rusqlite::Result<Vec<(Value, bool)>> {
    if task_ids.is_empty() || !withdraw_on(db)? {
        return Ok(Vec::new());
    }
    let mut changed = Vec::new();
    let mut stmt = db.prepare(
        "SELECT id, kind, payload_json FROM assistant_cards
          WHERE status='open' AND json_valid(payload_json) AND json_extract(payload_json,'$.aboutTask.taskId')=?
          ORDER BY created_at",
    )?;
    for task_id in task_ids {
        let rows: Vec<(String, String, String)> =
            stmt.query_map([task_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        // A deleted task says nothing about the question; its cards are left as they were.
        let Some((closed, closed_as)) = task_state(db, task_id)? else { continue };
        for (card_id, kind, raw) in rows {
            let Ok(Value::Object(mut payload)) = serde_json::from_str::<Value>(&raw) else { continue };
            if closed && WITHDRAWN_ON_CLOSE.contains(&kind.as_str()) {
                if let Some(moved) = withdraw_for_closed_task(db, &card_id, &payload, closed_as.as_deref(), now)? {
                    changed.push(moved);
                }
                continue;
            }
            let told = payload.get("taskClosed").is_some_and(|v| !v.is_null());
            if closed && !told {
                payload.insert("taskClosed".into(), json!({"closedAs": closed_as, "at": now}));
            } else if !closed && told {
                payload.remove("taskClosed");
            } else {
                continue;
            }
            let wrote = db.execute(
                "UPDATE assistant_cards SET payload_json=?1, updated_at=?2 WHERE id=?3 AND status='open'",
                params![Value::Object(payload).to_string(), now, card_id],
            )?;
            if wrote > 0 {
                if let Some(card) = super::card_store::read(db, &card_id)? {
                    changed.push((card, false));
                }
            }
        }
    }
    Ok(changed)
}

/// Every task an open card is about: what is settled again when task changes were missed.
pub(crate) fn tasks_with_open_cards(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.prepare(
        "SELECT DISTINCT json_extract(payload_json, '$.aboutTask.taskId') FROM assistant_cards
         WHERE status = 'open' AND json_extract(payload_json, '$.aboutTask.taskId') IS NOT NULL",
    )?
    .query_map([], |r| r.get::<_, String>(0))?
    .collect()
}

/// "Task ppm/76 was closed (done)." on an open card whose task closed since it was filed, as every surface says it
/// (`cardTaskClosedText`); `None` when there is nothing to say. A card that has ended says nothing of it.
pub(crate) fn card_task_closed_text(card: &Value) -> Option<String> {
    let (closed, task) = (&card["payload"]["taskClosed"], &card["payload"]["aboutTask"]);
    let open = card["status"].as_str().unwrap_or("open") == "open";
    if !open || !closed.is_object() || !task.is_object() {
        return None;
    }
    let how = closed["closedAs"].as_str().filter(|c| !c.is_empty()).map(|c| format!(" ({c})")).unwrap_or_default();
    Some(format!("Task {} was closed{how}.", task["ref"].as_str().unwrap_or("")))
}

/// Starts following the task store's changes; the handle stops it.
pub(crate) fn start(s: Server) -> tokio::task::JoinHandle<()> {
    let mut events = s.events.subscribe();
    tokio::spawn(async move {
        loop {
            let (ids, lagged) = match events.recv().await {
                Ok(raw) => {
                    // Cheap check first: most events on the bus are not about tasks.
                    if !raw.contains("\"tasks:changed\"") {
                        continue;
                    }
                    let Ok(event) = serde_json::from_str::<Value>(&raw) else { continue };
                    let ids: Vec<String> =
                        event["taskIds"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                    (ids, false)
                }
                // Task changes may be among the events missed: every task an open card is about is settled again.
                Err(RecvError::Lagged(n)) => {
                    log_warn!("assistant-cards", "missed {n} PPM events; settling the cards of every task an open card is about");
                    (Vec::new(), true)
                }
                Err(RecvError::Closed) => return,
            };
            let now = jiff::Timestamp::now().as_millisecond();
            let settled = api::db(s.clone(), move |db| {
                let ids = if lagged { tasks_with_open_cards(db)? } else { ids };
                Ok(settle_task_cards(db, &ids, now)?)
            });
            match settled.await {
                Ok(cards) => {
                    for (card, waiting_moved) in cards {
                        super::card_store::announce(&s, &card, waiting_moved, "changed").await;
                    }
                }
                Err(e) => log_warn!("assistant-cards", "could not settle the cards of changed tasks: {}", e.1),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After missed task changes, every task an open card is about is settled again; closed cards and cards about no
    /// task are not.
    #[test]
    fn missed_changes_are_made_up_from_every_task_an_open_card_is_about() {
        let db = Connection::open_in_memory().unwrap();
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
        let mut ids = tasks_with_open_cards(&db).unwrap();
        ids.sort();
        assert_eq!(ids, vec!["t1", "t2"]);
    }

    fn db() -> (tempfile::TempDir, crate::storage::Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute_batch(
            "INSERT INTO task_statuses(id,project_key,name,base_group,closed_as,position) VALUES
               ('todo','/p','To do','not_started',NULL,0),('done','/p','Done','closed','done',1);
             INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at)
               VALUES('t1','/p',76,'Ship it','todo','later','should',0,0);",
        )
        .unwrap();
        for (id, kind) in [("c-done", "done"), ("c-failed", "failed"), ("c-decide", "needs_decision")] {
            db.execute(
                "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,wake,created_at,updated_at)
                 VALUES(?1,?2,'/p','mgr','t','b',?3,'open','none',1,1)",
                params![id, kind, json!({"aboutTask":{"taskId":"t1","ref":"ppm/76"}}).to_string()],
            )
            .unwrap();
        }
        (dir, db)
    }

    fn payload(db: &Connection, id: &str) -> Value {
        let raw: String = db.query_row("SELECT payload_json FROM assistant_cards WHERE id=?", [id], |r| r.get(0)).unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    fn status(db: &Connection, id: &str) -> String {
        db.query_row("SELECT status FROM assistant_cards WHERE id=?", [id], |r| r.get(0)).unwrap()
    }

    fn insert_card(db: &Connection, id: &str, kind: &str, status: &str) {
        db.execute(
            "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,wake,created_at,updated_at)
             VALUES(?1,?2,'/p','mgr','t','b',?3,?4,'none',1,1)",
            params![id, kind, json!({"aboutTask":{"taskId":"t1","ref":"ppm/76"}}).to_string(), status],
        )
        .unwrap();
    }

    /// A closed task withdraws the decision card about it, with the reason on the card and a way back; its done and
    /// failed reports stay and say so; opening the task again takes that line away and brings nothing back.
    #[test]
    fn a_closed_task_withdraws_its_decision_and_marks_its_reports_until_it_opens_again() {
        let (_dir, db) = db();
        let ids = ["t1".to_owned()];
        db.execute("UPDATE tasks SET status_id='done' WHERE id='t1'", []).unwrap();
        let changed = settle_task_cards(&db, &ids, 5_000).unwrap();
        assert_eq!(changed.len(), 3);
        assert_eq!(status(&db, "c-decide"), "dismissed");
        let withdrawn = super::super::card_store::read(&db, "c-decide").unwrap().unwrap();
        assert_eq!(withdrawn["answer"]["by"], "ppm");
        assert_eq!(withdrawn["answer"]["withdrawn"]["reason"], "Task ppm/76 was closed as done");
        assert_eq!(withdrawn["answer"]["note"], "Task ppm/76 was closed as done: withdrawn.");
        assert!(super::super::card_store::restorable(&withdrawn), "the user can bring it back");
        assert!(changed.iter().any(|(card, waiting_moved)| card["id"] == "c-decide" && *waiting_moved), "it left Waiting on you");
        for id in ["c-done", "c-failed"] {
            assert_eq!(status(&db, id), "open", "{id}");
            assert_eq!(payload(&db, id)["taskClosed"], json!({"closedAs": "done", "at": 5_000}), "{id}");
        }
        // Told once: settling again changes nothing.
        assert!(settle_task_cards(&db, &ids, 6_000).unwrap().is_empty());

        db.execute("UPDATE tasks SET status_id='todo' WHERE id='t1'", []).unwrap();
        assert_eq!(settle_task_cards(&db, &ids, 7_000).unwrap().len(), 2, "only the two reports had a line to lose");
        assert!(payload(&db, "c-done").get("taskClosed").is_none());
        assert_eq!(payload(&db, "c-done")["aboutTask"]["ref"], "ppm/76");
        assert_eq!(status(&db, "c-decide"), "dismissed", "a withdrawn card stays withdrawn");
    }

    /// Dropped as well as done, and urgent as well as needs_decision; a card the user already answered is not touched.
    #[test]
    fn a_task_closed_as_dropped_withdraws_urgent_cards_too_and_says_how_it_closed() {
        let (_dir, db) = db();
        db.execute("INSERT INTO task_statuses(id,project_key,name,base_group,closed_as,position) VALUES('dropped','/p','Dropped','closed','dropped',2)", []).unwrap();
        db.execute("UPDATE tasks SET status_id='dropped' WHERE id='t1'", []).unwrap();
        insert_card(&db, "c-urgent", "urgent", "open");
        insert_card(&db, "c-answered", "needs_decision", "answered");
        settle_task_cards(&db, &["t1".to_owned()], 5_000).unwrap();
        for id in ["c-urgent", "c-decide"] {
            let card = super::super::card_store::read(&db, id).unwrap().unwrap();
            assert_eq!(card["status"], "dismissed", "{id}");
            assert_eq!(card["answer"]["withdrawn"]["reason"], "Task ppm/76 was closed as dropped", "{id}");
        }
        assert_eq!(status(&db, "c-answered"), "answered");
        assert_eq!(status(&db, "c-done"), "open");
    }

    /// A card the user answered between the read and the withdrawal wins: nothing is overwritten.
    #[test]
    fn a_card_answered_meanwhile_is_not_withdrawn() {
        let (_dir, db) = db();
        db.execute("UPDATE tasks SET status_id='done' WHERE id='t1'", []).unwrap();
        db.execute("UPDATE assistant_cards SET status='answered' WHERE id='c-decide'", []).unwrap();
        let payload = payload(&db, "c-decide");
        let moved = withdraw_for_closed_task(&db, "c-decide", payload.as_object().unwrap(), Some("done"), 5_000).unwrap();
        assert!(moved.is_none());
        assert_eq!(status(&db, "c-decide"), "answered");
    }

    #[test]
    fn the_closed_line_is_said_only_on_an_open_card() {
        let about = json!({"taskId":"t1","ref":"ppm/76"});
        let card = |status: &str, closed: Value| json!({"status": status, "payload": {"aboutTask": about, "taskClosed": closed}});
        assert_eq!(card_task_closed_text(&card("open", json!({"closedAs":"done","at":1}))).as_deref(), Some("Task ppm/76 was closed (done)."));
        assert_eq!(card_task_closed_text(&card("open", json!({"closedAs":null,"at":1}))).as_deref(), Some("Task ppm/76 was closed."));
        assert_eq!(card_task_closed_text(&card("dismissed", json!({"closedAs":"done","at":1}))), None);
        assert_eq!(card_task_closed_text(&card("open", Value::Null)), None);
    }

    #[test]
    fn a_deleted_task_or_withdrawal_off_leaves_the_cards_alone() {
        let (_dir, db) = db();
        let ids = ["t1".to_owned()];
        db.execute("UPDATE tasks SET status_id='done', deleted_at=1 WHERE id='t1'", []).unwrap();
        assert!(settle_task_cards(&db, &ids, 5_000).unwrap().is_empty());
        db.execute("UPDATE tasks SET deleted_at=NULL WHERE id='t1'", []).unwrap();
        db.execute("INSERT INTO settings(key,value) VALUES('ai',?1)", [json!({"ppm_tools":{"report_withdraw":false}}).to_string()]).unwrap();
        assert!(settle_task_cards(&db, &ids, 5_000).unwrap().is_empty());
        assert!(payload(&db, "c-done").get("taskClosed").is_none());
        assert_eq!(status(&db, "c-decide"), "open", "withdrawal off: the decision stays too");
    }
}
