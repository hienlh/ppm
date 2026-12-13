use super::*;
use axum::extract::Query;
use std::collections::HashMap;
type Reply = Result<(StatusCode, Json<Value>), api::Failure>;
const ENTRY:&str="SELECT json_object('id',id,'taskId',task_id,'projectKey',project_key,'at',at,
  'actor',json_patch(json_object('kind',actor_kind,'label',actor_label),json_object('sessionId',actor_session_id)),
  'via',via,'unattended',json(iif(unattended,'true','false')),'kind',kind,
  'changes',json(CASE WHEN json_valid(changes_json) THEN changes_json ELSE '[]' END),'reason',reason,'undoOf',undo_of,'undoneBy',undone_by)
  FROM task_history";

fn refusal(
    db: &Connection,
    task: &Value,
    h: &Value,
    now: i64,
) -> Result<Option<String>, api::Failure> {
    let reason = if h["taskId"].is_null() {
        "Project settings changes cannot be undone"
    } else if h["kind"] == "undo" {
        "An undo cannot itself be undone"
    } else if h["kind"] == "close_proposed" {
        "A proposal to close changed nothing, so there is nothing to undo"
    } else if !matches!(
        h["actor"]["kind"].as_str(),
        Some("manager" | "chat" | "assistant")
    ) {
        "Only changes made by AI can be undone"
    } else if !h["undoneBy"].is_null() {
        "This change was already undone"
    } else if now - h["at"].as_i64().unwrap_or(0) > 90 * 86_400_000 {
        "Changes older than 90 days cannot be undone"
    } else if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_projects WHERE project_key=? AND enabled=1)",
        [h["projectKey"].as_str()],
        |r| r.get::<_, bool>(0),
    )? {
        "Tasks are switched off for this project"
    } else if task.is_null()
        || (!task["deletedAt"].is_null()
            && !matches!(h["kind"].as_str(), Some("created" | "deleted")))
    {
        "The task no longer exists"
    } else if h["kind"] == "created" {
        if !task["deletedAt"].is_null() {
            "The task is already deleted"
        } else if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_history WHERE task_id=? AND id>?)",
            rusqlite::params![h["taskId"].as_str(), h["id"].as_i64()],
            |r| r.get::<_, bool>(0),
        )? {
            "The task changed after it was created"
        } else {
            return Ok(None);
        }
    } else {
        for change in h["changes"].as_array().into_iter().flatten() {
            let field = change["field"].as_str().unwrap_or("");
            let current = if let Some(k) = field.strip_prefix("fields.") {
                &task["fields"][k]
            } else {
                &task[field]
            };
            // A task's times carry what the server adds (row ids, schedule ids), so they are compared as the write does.
            let moved = match field {
                "dueAt" | "milestones" => {
                    let due = field == "dueAt";
                    super::milestones::comparable(current, due) != super::milestones::comparable(&change["after"], due)
                }
                _ => current != &change["after"],
            };
            if moved {
                return Ok(Some(format!("{field} changed since")));
            }
        }
        return Ok(None);
    };
    Ok(Some(reason.into()))
}

pub(super) async fn read(
    State(s): State<Server>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    let filter = q.get("filter").map(String::as_str).unwrap_or("all");
    let clause = match filter {
        "all" => "",
        "ai" => " AND actor_kind IN ('manager','chat','assistant')",
        "status" => " AND kind IN ('created','status','closed','reopened')",
        _ => {
            return Ok(config::fail(
                StatusCode::BAD_REQUEST,
                "invalid",
                "filter must be all, ai or status",
            ))
        }
    };
    let chats = s.chats.clone();
    api::db(s, move |db| {
        let tx = db.transaction()?;
        let Some(task) = list::one(&tx, &chats, &id)? else {
            return detail::missing(&tx, &id);
        };
        let mut query = tx.prepare(&format!(
            "{ENTRY} WHERE task_id=? {clause} ORDER BY id DESC LIMIT 200"
        ))?;
        let rows = query.query_map([id], |r| r.get::<_, String>(0))?;
        let mut items = Vec::new();
        let now = jiff::Timestamp::now().as_millisecond();
        for row in rows {
            let mut h: Value = serde_json::from_str(&row?)?;
            h["undoable"] = json!(refusal(&tx, &task, &h, now)?.is_none());
            items.push(h);
        }
        Ok((StatusCode::OK, api::ok(json!(items))))
    })
    .await
}

pub(super) fn row_by_id(db: &Connection, history_id: i64) -> Result<Option<Value>, api::Failure> {
    let Some(raw) = db
        .query_row(&format!("{ENTRY} WHERE id=?"), [history_id], |r| r.get::<_, String>(0))
        .optional()?
    else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_str(&raw)?))
}

pub(super) fn recent_for_task(
    db: &Connection,
    task_id: &str,
    limit: usize,
) -> Result<Vec<Value>, api::Failure> {
    let mut stmt = db.prepare(&format!("{ENTRY} WHERE task_id=?1 ORDER BY id DESC LIMIT ?2"))?;
    let rows = stmt.query_map(rusqlite::params![task_id, limit as i64], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(serde_json::from_str(&r?)?);
    }
    Ok(out)
}

pub(crate) fn undo_in_tx(
    tx: &Connection,
    chats: &crate::chat::socket::Chats,
    history: i64,
    via: &str,
    now: i64,
) -> Result<Result<(Value, bool), (StatusCode, &'static str, String)>, api::Failure> {
    let actor = write::WriteActor {
        kind: "user",
        session_id: None,
        label: "You",
        via,
        unattended: false,
        reason: None,
    };
    match undo_in_tx_with(tx, chats, history, now, &actor)? {
        Ok((task, _undo_id, manager)) => Ok(Ok((task, manager))),
        Err(err) => Ok(Err(err)),
    }
}

pub(crate) fn undo_in_tx_with(
    tx: &Connection,
    chats: &crate::chat::socket::Chats,
    history: i64,
    now: i64,
    actor: &write::WriteActor<'_>,
) -> Result<Result<(Value, i64, bool), (StatusCode, &'static str, String)>, api::Failure> {
    let Some(h) = row_by_id(tx, history)? else {
        return Ok(Err((StatusCode::NOT_FOUND, "not_found", "History entry not found".into())));
    };
    let id = h["taskId"].as_str().unwrap_or("");
    let key = h["projectKey"].as_str().unwrap();
    let task = list::related(tx, chats, Some(id), None, true)?.pop().unwrap_or(Value::Null);
    if let Some(reason) = refusal(tx, &task, &h, now)? {
        return Ok(Err((StatusCode::FORBIDDEN, "forbidden", reason)));
    }
    let mut patch = json!({});
    let mut values = Vec::new();
    if h["kind"] == "created" {
        values.push(("deletedAt".into(), json!(now)));
    } else {
        for c in h["changes"].as_array().into_iter().flatten() {
            let field = c["field"].as_str().unwrap_or("");
            let value = c["before"].clone();
            if matches!(field, "statusId" | "parentId" | "assigneeMemberId" | "waitingOnMemberId" | "workingSessionId")
                && !value.is_null()
            {
                patch[field] = value.clone();
            }
            values.push((field.to_string(), value));
        }
    }
    if let Err(e) = input::normalize(tx, key, &patch, &task, now) {
        return if e.0 == StatusCode::BAD_REQUEST {
            Ok(Err((StatusCode::FORBIDDEN, "forbidden", format!("Cannot undo: {}", e.1))))
        } else {
            Err(e)
        };
    }
    let changes = write::apply(tx, key, id, &values, &task, now)?;
    tx.execute("UPDATE tasks SET revision=revision+1,updated_at=? WHERE id=?", rusqlite::params![now, id])?;
    tx.execute(
        "INSERT INTO task_history(task_id,project_key,at,actor_kind,actor_session_id,actor_label,via,unattended,kind,changes_json,reason,undo_of)
            VALUES(?,?,?,?,?,?,?,?,'undo',?,?,?)",
        rusqlite::params![
            id,
            key,
            now,
            actor.kind,
            actor.session_id,
            actor.label,
            actor.via,
            actor.unattended as i64,
            json!(changes).to_string(),
            actor.reason,
            history
        ],
    )?;
    let undo_id = tx.last_insert_rowid();
    tx.execute("UPDATE task_history SET undone_by=? WHERE id=?", rusqlite::params![undo_id, history])?;
    let task = list::related(tx, chats, Some(id), None, true)?.pop().ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let manager: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)", [key], |r| r.get(0))?;
    Ok(Ok((task, undo_id, manager)))
}

pub(super) async fn undo(State(s): State<Server>, Path(history): Path<i64>) -> Reply {
    let events = s.events.clone();
    let chats = s.chats.clone();
    api::db(s, move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = jiff::Timestamp::now().as_millisecond();
        let (task, manager) = match undo_in_tx(&tx, &chats, history, "ppm", now)? {
            Ok(v) => v,
            Err((status, code, msg)) => return Ok(config::fail(status, code, msg)),
        };
        let id = task["id"].as_str().unwrap_or_default().to_owned();
        tx.commit()?;
        let _ = events.send(json!({"type":"tasks:changed","project":task["project"],"taskIds":[id]}).to_string());
        Ok((StatusCode::OK, api::ok(json!({"task":task,"managerPrompt":manager}))))
    })
    .await
}

#[cfg(test)]
mod times_undo_tests {
    use super::*;

    /// An AI's change to a task's times stays undoable after the server added its row and schedule ids.
    #[test]
    fn a_change_to_a_tasks_times_is_not_seen_as_changed_since_by_the_ids_the_server_adds() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute("INSERT INTO task_projects(project_key,project_path,enabled) VALUES('/p','/p',1)", []).unwrap();
        let due_after = super::super::milestones::normalize_due(&json!({"at":"2026-12-12T19:00","timezone":"UTC"})).unwrap();
        let ms_after = super::super::milestones::normalize_milestones(&json!([{"label":"F0b","at":"2026-12-12T19:00","timezone":"UTC"}])).unwrap();
        let h = json!({"taskId":"t1","projectKey":"/p","kind":"updated","actor":{"kind":"manager"},"at":0,"undoneBy":null,
            "changes":[{"field":"dueAt","before":null,"after":due_after},{"field":"milestones","before":[],"after":ms_after}]});
        let mut task = json!({"id":"t1","deletedAt":null,
            "dueAt":{"at":"2026-12-12T19:00","timezone":"UTC","atMs":1,"scheduleId":4},
            "milestones":[{"id":"m1","label":"F0b","at":"2026-12-12T19:00","timezone":"UTC","atMs":1,"scheduleId":null}]});
        assert_eq!(refusal(&db, &task, &h, 1).unwrap(), None);
        task["milestones"][0]["at"] = json!("2026-12-12T20:00");
        assert_eq!(refusal(&db, &task, &h, 1).unwrap().as_deref(), Some("milestones changed since"));
    }
}
