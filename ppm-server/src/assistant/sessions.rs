use super::*;
pub(crate) const PROJECT: &str = "__assistant__";

/// Resolves an Assistant session id (its original id or its migrated Codex/Antigravity/Cursor
/// provider id) to `(original_id, current_id, provider)`.
pub(crate) fn resolve_assistant(db: &Connection, id: &str) -> Result<Option<(String, String, String)>, Failure> {
    Ok(db
        .query_row(
            "SELECT a.id, coalesce(c.thread_id, ag.acp_id, cur.cli_id, a.id), a.provider
             FROM assistant_sessions a
             LEFT JOIN codex_sessions c ON c.id=a.id
             LEFT JOIN antigravity_sessions ag ON ag.id=a.id
             LEFT JOIN cursor_sessions cur ON cur.id=a.id
             WHERE a.id=?1 OR c.thread_id=?1 OR ag.acp_id=?1 OR cur.cli_id=?1 LIMIT 1",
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
        if provider != "claude" { // provider-lint: allow(the Assistant's main session runs on Claude for now)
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
        let adopted = provider == "claude" && tx.execute("INSERT OR IGNORE INTO assistant_main VALUES(1,?)", [&id])? == 1; // provider-lint: allow(the Assistant's main session runs on Claude for now)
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

fn remove_assistant_in_tx(
    tx: &rusqlite::Transaction<'_>,
    path: &str,
    id: &str,
) -> Result<(bool, crate::basic::sessions::DeletedSession), Failure> {
    let Some((orig, current, _)) = resolve_assistant(tx, id)? else {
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
    let was_main = main_id(tx)?.is_some_and(|m| m == orig || m == current);
    tx.execute("DELETE FROM assistant_sessions WHERE id=?", [&orig])?;
    let deleted = crate::basic::sessions::delete_session_in_tx(tx, path, &[&orig, &current, id])?;
    if was_main {
        write_main_setting(tx, None)?;
    }
    Ok((was_main, deleted))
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
        let (was_main, deleted) = remove_assistant_in_tx(&tx, &path, &id)?;
        tx.commit()?;
        deleted.apply_side_effects(&tabs);
        Ok((was_main, deleted.ids))
    })
    .await?;
    if was_main {
        // The main-session pointer and the row were removed together.
        announce(&events, None);
    }
    for sid in &deleted_ids {
        events.chat_cli_tokens.revoke(sid);
        events.chats.delete_session(PROJECT, sid).await;
        events.assistant_tokens.revoke(sid);
        events
            .vault
            .broker
            .revoke_session(&events.vault.grants, sid, "The chat was deleted.");
        events.devices.drop_session(&events.chats.assistant_canonical(sid));
        super::device_broker::forget_session(sid);
        events.shared_context.forget_session_all_providers(sid);
    }
    crate::tab_tools::delete_turn_grants(&events.home, &deleted_ids);
    // Their voice replies' audio and index go with them.
    crate::speech::voice_reply::index::delete_all(&events.home, &deleted_ids);
    crate::basic::file_changes::retention::delete_all(&events.home, &deleted_ids);
    crate::basic::announce_list(&events, PROJECT, None);
    Ok(api::ok(json!({"deleted":requested})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{run_import, ImportOptions};

    #[test]
    fn resolve_and_delete_imported_folded_antigravity_and_cursor_assistant_sessions_by_live_id() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        let dest_home = tmp.path().join("dest-home");
        std::fs::create_dir_all(&src_home).unwrap();

        let conn = Connection::open(&src_db).unwrap();
        conn.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects(id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, path TEXT NOT NULL, sort_order INTEGER DEFAULT 0);
             CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE session_metadata(
               session_id TEXT PRIMARY KEY, project_name TEXT, project_path TEXT,
               created_at TEXT, tag_id INTEGER, unread_count INTEGER, unread_type TEXT,
               last_known_title TEXT, provider_id TEXT, codex_account_id TEXT,
               account_id TEXT, migrated_to TEXT, design_slug TEXT,
               permission_mode TEXT, spawned_by TEXT, assistant INTEGER
             );
             CREATE TABLE session_titles(session_id TEXT PRIMARY KEY, title TEXT);",
        )
        .unwrap();
        // Folded Antigravity Assistant session: ag-orig -> ag-live
        conn.execute(
            "INSERT INTO session_metadata VALUES('ag-orig','__assistant__','/src/assistant/ppm','2026-12-01 00:00:00',NULL,0,NULL,NULL,NULL,NULL,NULL,'ag-live',NULL,NULL,NULL,1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES('ag-live','__assistant__','/src/assistant/ppm','2026-12-01 00:00:05',NULL,0,NULL,NULL,'antigravity',NULL,NULL,NULL,NULL,NULL,NULL,1)",
            [],
        )
        .unwrap();
        // Folded Cursor Assistant session: cur-orig -> cur-live
        conn.execute(
            "INSERT INTO session_metadata VALUES('cur-orig','__assistant__','/src/assistant/ppm','2026-12-01 00:01:00',NULL,0,NULL,NULL,NULL,NULL,NULL,'cur-live',NULL,NULL,NULL,1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES('cur-live','__assistant__','/src/assistant/ppm','2026-12-01 00:01:05',NULL,0,NULL,NULL,'cursor',NULL,NULL,NULL,NULL,NULL,NULL,1)",
            [],
        )
        .unwrap();
        drop(conn);

        run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap();

        let mut db = crate::storage::open(&dest_home).unwrap();
        let path = api::assistant_work_dir(&dest_home).to_string_lossy().into_owned();

        assert_eq!(
            resolve_assistant(&db, "ag-live").unwrap(),
            Some(("ag-orig".into(), "ag-live".into(), "antigravity".into()))
        );
        assert_eq!(
            resolve_assistant(&db, "cur-live").unwrap(),
            Some(("cur-orig".into(), "cur-live".into(), "cursor".into()))
        );

        // Deleting by live ID succeeds and removes both assistant_sessions and chat_sessions rows.
        for live in ["ag-live", "cur-live"] {
            let tx = db.transaction().unwrap();
            let (was_main, _) = remove_assistant_in_tx(&tx, &path, live).unwrap();
            tx.commit().unwrap();
            assert!(!was_main);
            assert_eq!(resolve_assistant(&db, live).unwrap(), None);
        }
        let remaining_asst: i64 = db
            .query_row("SELECT count(*) FROM assistant_sessions", [], |r| r.get(0))
            .unwrap();
        let remaining_chat: i64 = db
            .query_row("SELECT count(*) FROM chat_sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining_asst, 0);
        assert_eq!(remaining_chat, 0);
    }
}
