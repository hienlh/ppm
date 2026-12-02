use super::*;
pub(crate) const PROJECT: &str = "__assistant__";

/// Resolves an Assistant session id (either its original id or its migrated Codex thread id)
/// to `(original_id, current_id, provider)`.
pub(crate) fn resolve_assistant(db: &Connection, id: &str) -> Result<Option<(String, String, String)>, Failure> {
    Ok(db
        .query_row(
            "SELECT a.id, coalesce(c.thread_id, a.id), a.provider
             FROM assistant_sessions a LEFT JOIN codex_sessions c ON c.id=a.id
             WHERE a.id=?1 OR c.thread_id=?1 LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?)
}

pub(crate) fn main_id(db: &Connection) -> Result<Option<String>, Failure> {
    let stored: Option<String> = db
        .query_row(
            "SELECT session_id FROM assistant_main WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(stored.map(|id| super::telegram::binding::current(db, &id)))
}

fn write_main_setting(db: &Connection, id: Option<&str>) -> rusqlite::Result<()> {
    match id {
        Some(sid) => {
            let entry = json!({"provider_id":"claude","session_id":sid}).to_string();
            db.execute(
                "INSERT INTO settings(key,value) VALUES('assistant',json_object('main_session',json(?1)))
                 ON CONFLICT(key) DO UPDATE SET value=json_set(value,'$.main_session',json(?1))",
                [entry],
            )?;
        }
        None => {
            db.execute(
                "INSERT INTO settings(key,value) VALUES('assistant',json_object('main_session',NULL))
                 ON CONFLICT(key) DO UPDATE SET value=json_set(value,'$.main_session',NULL)",
                [],
            )?;
        }
    }
    Ok(())
}

fn main_ref(id: Option<String>) -> Value {
    id.map_or(
        Value::Null,
        |id| json!({"providerId":"claude","sessionId":id}),
    )
}
fn announce(s: &Server, id: Option<&str>) {
    let _ = s.events.send(
        json!({"type":"assistant:main_session_changed","providerId":id.map(|_|"claude"),"sessionId":id})
            .to_string(),
    );
}
pub(super) fn routes() -> Router<Server> {
    Router::new().route(
        "/api/assistant/main-session",
        get(main_session).put(set_main),
    )
}
async fn main_session(State(s): State<Server>) -> Reply {
    api::db(s, |db| Ok(api::ok(json!({"main":main_ref(main_id(db)?)})))).await
}
async fn set_main(State(s): State<Server>, raw: Bytes) -> Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let asked = super::managers::valid_id(body["sessionId"].as_str())?.to_owned();
    let events = s.clone();
    let (id, changed, moved) = api::db(s, move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let found = resolve_assistant(&tx, &asked)?;
        let (orig, current, provider) = match found {
            None => return Err(api::bad("Not a PPM Assistant session")),
            Some(row) => row,
        };
        if provider != "claude" {
            return Err(api::bad("The main session runs on Claude for now"));
        }
        let prev = main_id(&tx)?;
        tx.execute(
            "INSERT INTO assistant_main VALUES(1,?) ON CONFLICT(singleton) DO UPDATE SET session_id=excluded.session_id",
            [&orig],
        )?;
        write_main_setting(&tx, Some(&current))?;
        let changed = prev.as_deref() != Some(current.as_str());
        let moved = match prev.as_deref() {
            Some(old) if old != current => {
                let now = jiff::Timestamp::now().as_millisecond();
                super::telegram::binding::follow_main_session(&tx, old, &current, now)?
            }
            _ => Vec::new(),
        };
        tx.commit()?;
        Ok((current, changed, moved))
    })
    .await?;
    if changed {
        announce(&events, Some(&id));
    }
    for (chat_id, session_id, provider_id) in moved {
        super::telegram::binding::announce(&events, &chat_id, Some(&session_id), Some(&provider_id));
    }
    Ok(api::ok(json!({"main":main_ref(Some(id))})))
}
pub(crate) async fn create(
    s: Server,
    title: String,
    provider: String,
) -> Result<(StatusCode, axum::Json<Value>), Failure> {
    let path = api::assistant_work_dir(&s.home);
    std::fs::create_dir_all(&path).map_err(|e| api::bad(e.to_string()))?;
    let events = s.clone();
    let (id, created, adopted, out_provider, out_title) = api::db(s, move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id = uuid::Uuid::new_v4().to_string();
        let created = jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        tx.execute("INSERT INTO assistant_sessions VALUES(?,?,?,?)", params![id, provider, title, created])?;
        let adopted = provider == "claude" && tx.execute("INSERT OR IGNORE INTO assistant_main VALUES(1,?)", [&id])? == 1;
        if adopted {
            write_main_setting(&tx, Some(&id))?;
        }
        tx.commit()?;
        Ok((id, created, adopted, provider, title))
    })
    .await?;
    if adopted {
        announce(&events, Some(&id));
    }
    crate::basic::announce_list(&events, PROJECT, None);
    Ok((
        StatusCode::CREATED,
        api::ok(json!({"id":id,"providerId":out_provider,"title":out_title,"projectName":PROJECT,"projectPath":path,"createdAt":created})),
    ))
}

pub(crate) async fn remove(s: Server, id: String, raw: Option<String>) -> Reply {
    let q = crate::basic::query_first(raw.as_deref());
    let stop = q.get("stopRunning").is_some_and(|v| v == "1");
    if stop && s.chats.live(PROJECT, &id).is_some_and(|l| l.running) {
        let _ = s.chats.cancel(PROJECT, &id);
        let mut idle = false;
        for _ in 0..100 {
            if !s.chats.live(PROJECT, &id).is_some_and(|l| l.running) {
                idle = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        if !idle {
            return Err(Failure(
                StatusCode::CONFLICT,
                "The turn did not stop, so the chat was not deleted".into(),
            ));
        }
    }
    let events = s.clone();
    let tabs = s.tab_tokens.clone();
    let path = api::assistant_work_dir(&s.home).to_string_lossy().into_owned();
    let requested = id.clone();
    let (was_main, deleted_ids) = api::db(s, move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some((orig, current, _)) = resolve_assistant(&tx, &id)? else {
            return Err(Failure(StatusCode::NOT_FOUND, "Session not found".into()));
        };
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_branches WHERE parent=?1 OR parent=?2)",
            params![orig, current],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Failure(
                StatusCode::CONFLICT,
                "Cannot delete: this session has edited versions branched from it".into(),
            ));
        }
        let was_main = main_id(&tx)?.is_some_and(|m| m == orig || m == current);
        tx.execute("DELETE FROM assistant_sessions WHERE id=?", [&orig])?;
        let mut ids = crate::basic::sessions::delete_session(&tx, &tabs, PROJECT, &path, &orig)?;
        if current != orig && !ids.contains(&current) {
            ids.push(current.clone());
            for sql in [
                "DELETE FROM session_pins WHERE session_id=?1",
                "DELETE FROM session_archive WHERE session_id=?1",
                "DELETE FROM session_titles WHERE session_id=?1",
                "DELETE FROM session_tags WHERE session_id=?1",
                "DELETE FROM session_unread WHERE session_id=?1",
                "DELETE FROM chat_branches WHERE child=?1 OR parent=?1",
            ] {
                tx.execute(sql, [&current])?;
            }
            tx.execute(
                "DELETE FROM chat_drafts WHERE project_path=?1 AND session_id=?2",
                params![path, current],
            )?;
        }
        if !ids.contains(&id) {
            ids.push(id.clone());
        }
        if was_main {
            write_main_setting(&tx, None)?;
        }
        tx.commit()?;
        Ok((was_main, ids))
    })
    .await?;
    if was_main {
        // The main-session pointer and the row were removed together.
        announce(&events, None);
    }
    for sid in &deleted_ids {
        events.chats.delete_session(PROJECT, sid).await;
        events
            .vault
            .broker
            .revoke_session(&events.vault.grants, sid, "The chat was deleted.");
        events.devices.drop_session(&events.chats.assistant_canonical(sid));
        super::device_broker::forget_session(sid);
    }
    crate::basic::announce_list(&events, PROJECT, None);
    Ok(api::ok(json!({"deleted":requested})))
}
