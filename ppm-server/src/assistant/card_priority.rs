//! What "Waiting on you" ranks a card by: the urgency and importance of the task it is about (`payload.aboutTask`).
//! Read every time the list is served, so a task re-prioritised since the card was filed moves its card. A card with
//! no task (or a deleted one) gets no `priority`; the screen ranks it itself.
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;

/// The urgency is the one the task list shows: raised by a due date that is near. The two `CASE`s are those of
/// `tasks/list.sql` (a test holds them together); that query is not run here because it builds every task whole.
const SQL: &str = "SELECT id,
    CASE min(
        CASE WHEN due_date <= ?2 THEN 0 WHEN due_date <= date(?2,'+1 day') THEN 1
             WHEN due_date <= date(?2,'+6 days') THEN 2 ELSE 3 END,
        CASE urgency WHEN 'now' THEN 0 WHEN 'today' THEN 1 WHEN 'week' THEN 2 ELSE 3 END)
    WHEN 0 THEN 'now' WHEN 1 THEN 'today' WHEN 2 THEN 'week' ELSE 'later' END,
    importance
    FROM tasks WHERE deleted_at IS NULL AND id IN (SELECT value FROM json_each(?1))";

/// Adds `priority: {urgency, importance}` to each card whose task exists, with one query for the whole list.
/// `today` is the local date as `YYYY-MM-DD`.
pub(crate) fn attach(db: &Connection, cards: &mut [Value], today: &str) -> rusqlite::Result<()> {
    let ids: Vec<&str> = cards.iter().filter_map(|c| c["payload"]["aboutTask"]["taskId"].as_str()).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let wanted = json!(ids).to_string();
    let mut stmt = db.prepare(SQL)?;
    let found = stmt
        .query_map(params![wanted, today], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, String>(1)?, r.get::<_, String>(2)?))))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    for card in cards.iter_mut() {
        let Some((urgency, importance)) = card["payload"]["aboutTask"]["taskId"].as_str().and_then(|id| found.get(id)) else { continue };
        let priority = json!({"urgency": urgency, "importance": importance});
        card["priority"] = priority;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::named_params;

    const TODAY: &str = "2030-03-10";

    fn db() -> Connection {
        let db = super::super::card_store::memory_db();
        db.execute_batch(include_str!("../tasks/schema.sql")).unwrap();
        db.execute_batch(
            "INSERT INTO projects(name,path) VALUES('demo','/work/demo');
             INSERT INTO task_projects(project_key,project_path,enabled) VALUES('/work/demo','/work/demo',1);
             INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,due_date,deleted_at,created_at,updated_at) VALUES
               ('plain','/work/demo',1,'a','s','week','must',NULL,NULL,0,0),
               ('overdue','/work/demo',2,'b','s','later','nice','2030-03-01',NULL,0,0),
               ('tomorrow','/work/demo',3,'c','s','later','should','2030-03-11',NULL,0,0),
               ('this-week','/work/demo',4,'d','s','later','should','2030-03-16',NULL,0,0),
               ('far','/work/demo',5,'e','s','today','should','2030-05-01',NULL,0,0),
               ('gone','/work/demo',6,'f','s','now','must',NULL,1,0,0);",
        )
        .unwrap();
        db
    }

    fn card(task: &str) -> Value {
        json!({"payload": {"aboutTask": {"taskId": task}}})
    }

    #[test]
    fn a_card_takes_its_tasks_importance_and_due_raised_urgency() {
        let db = db();
        let mut cards: Vec<Value> = ["plain", "overdue", "tomorrow", "this-week", "far", "plain"].into_iter().map(card).collect();
        attach(&db, &mut cards, TODAY).unwrap();
        let got: Vec<(&str, &str)> = cards
            .iter()
            .map(|c| (c["priority"]["urgency"].as_str().unwrap(), c["priority"]["importance"].as_str().unwrap()))
            .collect();
        assert_eq!(got, [("week", "must"), ("now", "nice"), ("today", "should"), ("week", "should"), ("today", "should"), ("week", "must")]);
    }

    #[test]
    fn a_card_without_a_live_task_gets_no_priority() {
        let db = db();
        let mut cards = vec![json!({"payload": {}}), card("gone"), card("never-was")];
        attach(&db, &mut cards, TODAY).unwrap();
        assert!(cards.iter().all(|c| c.get("priority").is_none()));
    }

    #[test]
    fn the_urgency_is_the_one_the_task_list_shows() {
        let db = db();
        let mut stmt = db.prepare(include_str!("../tasks/list.sql")).unwrap();
        let listed: Vec<Value> = stmt
            .query_map(
                named_params! {
                    ":today": TODAY, ":project": "all", ":id": Option::<String>::None, ":deleted": false,
                    ":parent": Option::<String>::None, ":closed": true, ":groups": "[]", ":types": "[]", ":person": "",
                    ":tag": "", ":session": "", ":session_alt": "", ":text": "", ":snoozed": true
                },
                |r| r.get::<_, String>(0),
            )
            .unwrap()
            .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
            .collect();
        assert_eq!(listed.len(), 5);
        for task in listed {
            let mut cards = [card(task["id"].as_str().unwrap())];
            attach(&db, &mut cards, TODAY).unwrap();
            assert_eq!(cards[0]["priority"]["urgency"], task["effectiveUrgency"], "task {}", task["id"]);
        }
    }
}
