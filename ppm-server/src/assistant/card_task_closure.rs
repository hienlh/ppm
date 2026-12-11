//! Cards about a task, when the task closes or opens again (card withdrawal on only; `card-task-closure.ts`). A manager
//! names the task a card is about with `report_to_assistant`'s `task`; then:
//!
//! - no card about it is closed when the task closes; each only says the task was closed (`taskClosed`), and stays
//!   until the user dismisses it (or its author withdraws it);
//! - a `done` or `failed` card stays because the user has not read it yet: a manager files its report and closes the
//!   task a second later, so clearing it on close took nearly every report away unseen (and one held for the morning
//!   never went out at all);
//! - a card that waits on the user (`needs_decision`, `urgent`) stays because a closed task does not mean the question
//!   was answered (a merge waiting on the user's OK, say); the manager's task-close answer lists it;
//! - the task opening again takes that line away.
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

/// Settles the open cards about these tasks after a change to them (`settleTaskCards`); answers the cards it changed, as
/// they now read.
pub(crate) fn settle_task_cards(db: &Connection, task_ids: &[String], now: i64) -> rusqlite::Result<Vec<Value>> {
    if task_ids.is_empty() || !withdraw_on(db)? {
        return Ok(Vec::new());
    }
    let mut changed = Vec::new();
    let mut stmt = db.prepare(
        "SELECT id, payload_json FROM assistant_cards
          WHERE status='open' AND json_valid(payload_json) AND json_extract(payload_json,'$.aboutTask.taskId')=?
          ORDER BY created_at",
    )?;
    for task_id in task_ids {
        let rows: Vec<(String, String)> = stmt.query_map([task_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        // A deleted task says nothing about the question; its cards are left as they were.
        let Some((closed, closed_as)) = task_state(db, task_id)? else { continue };
        for (card_id, raw) in rows {
            let Ok(Value::Object(mut payload)) = serde_json::from_str::<Value>(&raw) else { continue };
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
                    changed.push(card);
                }
            }
        }
    }
    Ok(changed)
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
            let raw = match events.recv().await {
                Ok(raw) => raw,
                Err(RecvError::Lagged(n)) => {
                    log_warn!("assistant-cards", "missed {n} PPM events while settling the cards of changed tasks");
                    continue;
                }
                Err(RecvError::Closed) => return,
            };
            // Cheap check first: most events on the bus are not about tasks.
            if !raw.contains("\"tasks:changed\"") {
                continue;
            }
            let Ok(event) = serde_json::from_str::<Value>(&raw) else { continue };
            let ids: Vec<String> =
                event["taskIds"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
            let now = jiff::Timestamp::now().as_millisecond();
            match api::db(s.clone(), move |db| Ok(settle_task_cards(db, &ids, now)?)).await {
                Ok(cards) => {
                    for card in cards {
                        super::card_store::announce(&s, &card, false, "changed").await;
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

    /// `card-withdraw-db.test.ts` (TS 660091e6e): every open card about a closed task stays open and says the task was
    /// closed, done and failed reports included; opening the task again takes the line away.
    #[test]
    fn a_closed_task_keeps_every_card_and_says_so_until_it_opens_again() {
        let (_dir, db) = db();
        let ids = ["t1".to_owned()];
        db.execute("UPDATE tasks SET status_id='done' WHERE id='t1'", []).unwrap();
        let changed = settle_task_cards(&db, &ids, 5_000).unwrap();
        assert_eq!(changed.len(), 3);
        for id in ["c-done", "c-failed", "c-decide"] {
            assert_eq!(status(&db, id), "open", "{id}");
            assert_eq!(payload(&db, id)["taskClosed"], json!({"closedAs": "done", "at": 5_000}), "{id}");
        }
        // Told once: settling again changes nothing.
        assert!(settle_task_cards(&db, &ids, 6_000).unwrap().is_empty());

        db.execute("UPDATE tasks SET status_id='todo' WHERE id='t1'", []).unwrap();
        assert_eq!(settle_task_cards(&db, &ids, 7_000).unwrap().len(), 3);
        assert!(payload(&db, "c-done").get("taskClosed").is_none());
        assert_eq!(payload(&db, "c-done")["aboutTask"]["ref"], "ppm/76");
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
    }
}
