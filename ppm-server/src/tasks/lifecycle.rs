use super::*;
use axum::body::Bytes;
use rusqlite::params;

type Reply = Result<(StatusCode, Json<Value>), api::Failure>;

pub(super) async fn close(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> Reply {
    transition(s, id, body, true).await
}
pub(super) async fn reopen(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> Reply {
    transition(s, id, body, false).await
}

pub(super) fn revision(v: &Value) -> Option<i64> {
    let n = if let Some(text) = v.as_str() {
        text.trim().parse::<f64>().ok()?
    } else {
        v.as_f64()?
    };
    (n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n)).then_some(n as i64)
}

pub(super) enum CloseOutcome {
    Done { task: Value, history_id: Option<i64> },
    Stale { current: i64 },
    Error(StatusCode, &'static str, String),
}

pub(super) fn transition_in_tx_with(
    tx: &Connection,
    chats: &crate::chat::socket::Chats,
    id: &str,
    expected: i64,
    close: bool,
    status_id: Option<&str>,
    closed_as: &str,
    now: i64,
    actor: &write::WriteActor<'_>,
) -> Result<CloseOutcome, api::Failure> {
    let row = tx
        .query_row(
            "SELECT t.revision,p.enabled,t.project_key FROM tasks t JOIN task_projects p ON p.project_key=t.project_key WHERE t.id=? AND t.deleted_at IS NULL",
            [id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, String>(2)?)),
        )
        .optional()?;
    let Some((current, enabled, key)) = row else {
        return Ok(CloseOutcome::Error(StatusCode::NOT_FOUND, "not_found", "Task not found".into()));
    };
    if !enabled {
        return Ok(CloseOutcome::Error(
            StatusCode::NOT_FOUND,
            "tasks_off",
            "Tasks are switched off for this project".into(),
        ));
    }
    if current != expected {
        return Ok(CloseOutcome::Stale { current });
    }
    let asks = status_id.filter(|s| !s.is_empty());
    let target = tx
        .query_row(
            "SELECT id FROM task_statuses WHERE project_key=?1 AND
            CASE WHEN ?2 IS NOT NULL THEN id=?2 AND (base_group='closed')=?3
            WHEN ?3 THEN base_group='closed' AND closed_as=?4 ELSE base_group='not_started' END
            ORDER BY position,name LIMIT 1",
            params![key, asks, close, closed_as],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let Some(target) = target else {
        return Ok(CloseOutcome::Error(
            StatusCode::BAD_REQUEST,
            "invalid",
            if close {
                "No such closed status in this project"
            } else {
                "No such open status in this project"
            }
            .into(),
        ));
    };
    let Some(mut task) = list::one(tx, chats, id)? else {
        return Ok(CloseOutcome::Error(StatusCode::NOT_FOUND, "not_found", "Task not found".into()));
    };
    let changed = task["statusId"] != target;
    let mut history_id = None;
    if changed {
        let mut changes = vec![json!({"field":"statusId","before":task["statusId"],"after":target})];
        if close && !task["snoozedUntil"].is_null() {
            changes.push(json!({"field":"snoozedUntil","before":task["snoozedUntil"],"after":null}));
        }
        if close && task["snoozeUntilChange"] == true {
            changes.push(json!({"field":"snoozeUntilChange","before":true,"after":false}));
        }
        tx.execute(
            "UPDATE tasks SET status_id=?1,closed_at=CASE WHEN ?2 THEN coalesce(closed_at,?3) END,
                snoozed_at=CASE WHEN ?4 THEN NULL ELSE snoozed_at END,
                snoozed_until=CASE WHEN ?2 THEN NULL ELSE snoozed_until END,
                snooze_until_change=CASE WHEN ?2 THEN 0 ELSE snooze_until_change END,
                updated_at=?3,revision=revision+1 WHERE id=?5",
            params![target, close, now, changes.len() > 1, id],
        )?;
        let kind = match (task["baseGroup"] == "closed", close) {
            (true, false) => "reopened",
            (false, true) => "closed",
            _ => "status",
        };
        history_id = Some(write::record_with(tx, id, &key, kind, &changes, now, actor)?);
        task = list::one(tx, chats, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    }
    Ok(CloseOutcome::Done { task, history_id })
}

async fn transition(s: Server, id: String, bytes: Bytes, close: bool) -> Reply {
    let body = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    let Some(expected) = revision(&body["revision"]) else {
        return Ok(config::fail(
            StatusCode::BAD_REQUEST,
            "invalid",
            "revision is required: the task's revision as last read",
        ));
    };
    if close
        && body.get("closedAs").is_some()
        && !matches!(body["closedAs"].as_str(), Some("done" | "dropped"))
    {
        return Ok(config::fail(
            StatusCode::BAD_REQUEST,
            "invalid",
            "closedAs must be done or dropped",
        ));
    }
    let chats = s.chats.clone();
    let events = s.events.clone();
    api::db(s, move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = jiff::Timestamp::now().as_millisecond();
        let (task, changed) = match transition_in_tx_with(
            &tx,
            &chats,
            &id,
            expected,
            close,
            body["statusId"].as_str(),
            body["closedAs"].as_str().unwrap_or("done"),
            now,
            &write::WriteActor::ppm_user(),
        )? {
            CloseOutcome::Done { task, history_id } => (task, history_id.is_some()),
            CloseOutcome::Stale { current } => {
                return Ok((
                    StatusCode::CONFLICT,
                    Json(json!({
                        "ok": false,
                        "code": "stale",
                        "revision": current,
                        "error": format!("The task changed since it was read: it is now at revision {current}. Read it again and retry.")
                    })),
                ));
            }
            CloseOutcome::Error(status, code, msg) => return Ok(config::fail(status, code, msg)),
        };
        let key = task["projectKey"].as_str().unwrap_or("");
        let manager: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)",
            [key],
            |r| r.get(0),
        )?;
        tx.commit()?;
        if changed {
            let _ = events.send(json!({"type":"tasks:changed","project":task["project"],"taskIds":[id]}).to_string());
        }
        Ok((StatusCode::OK, api::ok(json!({"task":task,"managerPrompt":manager}))))
    })
    .await
}
