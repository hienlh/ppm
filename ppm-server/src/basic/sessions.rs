//! What PPM keeps about a chat beside its conversation: title, pin, archive, tag, unread mark, and deleting it.
use super::{announce_list, json_body, not_found};
use crate::api::{bad, chat_project_path, db, ok, Failure, Reply};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    routing::{delete, get, patch, post, put},
    Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/chat/sessions", delete(delete_old))
        .route("/api/project/{name}/chat/sessions/unread", get(unread_list))
        .route("/api/project/{name}/chat/sessions/running", get(running))
        .route("/api/project/{name}/chat/sessions/bulk-tag", patch(bulk_tag))
        .route("/api/project/{name}/chat/sessions/{id}", patch(rename).delete(remove))
        .route("/api/project/{name}/chat/sessions/{id}/pin", put(pin).delete(unpin))
        .route("/api/project/{name}/chat/sessions/{id}/archive", put(archive))
        .route("/api/project/{name}/chat/sessions/{id}/read", post(read))
        .route("/api/project/{name}/chat/sessions/{id}/unread", post(mark_unread))
        .route("/api/project/{name}/chat/sessions/{id}/tag", patch(set_tag).delete(clear_tag))
        .route("/api/chat/sessions/read", post(read_many))
}

fn broadcast(s: &Server, event: Value) {
    let _ = s.events.send(event.to_string());
}

fn server_error(e: Failure) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, e.1)
}

fn is_uuid(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok() && id.len() == 36
}

/// The tables that map a chat's row id to the id its provider gave it later (Codex thread, Antigravity ACP session,
/// Cursor CLI session): the Rust form of the reference's `migrated_to`, the provider's id being the one the chat goes by.
pub(crate) const PROVIDER_ID_MAPS: [(&str, &str); 3] = [("codex_sessions", "thread_id"), ("antigravity_sessions", "acp_id"), ("cursor_sessions", "cli_id")];

/// SQL for every id the chat `?1` went by: `?1` itself and the row whose provider id it is (`sessionIdAliases`).
pub(crate) const ALIASES_OF_P1: &str = "(?1,(SELECT id FROM codex_sessions WHERE thread_id=?1),(SELECT id FROM antigravity_sessions WHERE acp_id=?1),(SELECT id FROM cursor_sessions WHERE cli_id=?1))";

/// The id a chat goes by now (`resolveMigratedSession`): the id its provider gave it, else the id given.
pub(crate) fn live_id(c: &Connection, id: &str) -> String {
    resolve_live_id(c, id).unwrap_or_else(|_| id.to_owned())
}

/// Resolve durable aliases even before the chat is opened after a server restart.
pub(crate) fn live_id_for_server(s: &Server, id: &str) -> String {
    let current = s.chats.canonical_of(id);
    crate::storage::open_db_file(&s.home, &s.db_file, Some(s.db_id))
        .map(|db| live_id(&db, &current)).unwrap_or(current)
}

/// `resolveMigratedSession`: each move to the id a provider gave followed, at most eight, stopping before an id already
/// seen, so a chat renamed twice resolves to its last id and a loop cannot spin.
pub(crate) fn resolve_live_id(c: &Connection, id: &str) -> rusqlite::Result<String> {
    let mut seen = vec![id.to_owned()];
    let mut current = id.to_owned();
    for _ in 0..8 {
        let mut next = None;
        for (table, column) in PROVIDER_ID_MAPS {
            next = c.query_row(&format!("SELECT {column} FROM {table} WHERE id=?1 AND {column} IS NOT NULL"), [&current], |r| r.get::<_, String>(0)).optional()?;
            if next.is_some() {
                break;
            }
        }
        match next {
            Some(next) if !next.is_empty() && !seen.contains(&next) => {
                seen.push(next.clone());
                current = next;
            }
            _ => break,
        }
    }
    Ok(current)
}

/// The row id behind a provider's id, when `id` is one.
pub(crate) fn row_of_provider_id(c: &Connection, id: &str) -> Option<String> {
    PROVIDER_ID_MAPS.iter().find_map(|(table, column)| c.query_row(&format!("SELECT id FROM {table} WHERE {column}=?1"), [id], |r| r.get(0)).ok())
}

/// All persisted names of one chat, oldest first. Durable owners use the first id;
/// runtime delivery uses `resolve_live_id`. Neither changes when a provider starts a thread.
pub(crate) fn identity_ids(c: &Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut ids = vec![resolve_live_id(c, id)?];
    let mut index = 0;
    while index < ids.len() {
        let current = ids[index].clone();
        for (table, column) in PROVIDER_ID_MAPS {
            let mut q = c.prepare(&format!("SELECT id FROM {table} WHERE {column}=?1 AND id<>?1 ORDER BY id"))?;
            for previous in q.query_map([&current], |r| r.get::<_, String>(0))? {
                let previous = previous?;
                if !ids.contains(&previous) {
                    if ids.len() >= 64 { return Err(rusqlite::Error::InvalidQuery); }
                    ids.push(previous);
                }
            }
        }
        index += 1;
    }
    ids.reverse();
    Ok(ids)
}

/// What `row_provider` answers for a chat whose recorded provider this build does not run: the TS import keeps a
/// provider name it does not know as it found it (`import/chat_sessions.rs`), and TS itself finds no registered provider
/// of that name and refuses the chat. Never "claude": a chat PPM cannot place is not a Claude chat.
pub(crate) const UNKNOWN_PROVIDER: &str = "unknown";

/// The provider PPM recorded for a chat row, as recorded: `codex`, `antigravity` or `cursor` from their tables, else the
/// name `other_chat_providers` holds (`mock`, or a provider this build does not run), else `claude` when no table names
/// the row. A database error is the caller's to see, never read as "no row".
pub(crate) fn recorded_provider(c: &Connection, row: &str) -> rusqlite::Result<String> {
    let has = |sql: &str| c.query_row(sql, [row], |r| r.get::<_, bool>(0));
    if has("SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1)")? {
        return Ok("codex".into());
    }
    if has("SELECT EXISTS(SELECT 1 FROM antigravity_sessions WHERE id=?1)")? {
        return Ok("antigravity".into());
    }
    if has("SELECT EXISTS(SELECT 1 FROM cursor_sessions WHERE id=?1)")? {
        return Ok("cursor".into());
    }
    let other: Option<String> = c.query_row("SELECT provider FROM other_chat_providers WHERE id=?1", [row], |r| r.get(0)).optional()?;
    Ok(other.unwrap_or_else(|| "claude".into()))
}

/// A recorded provider name as one this build knows, or `UNKNOWN_PROVIDER`.
pub(crate) fn known_provider(name: &str) -> &'static str {
    match name {
        "claude" => "claude",
        "codex" => "codex",
        "antigravity" => "antigravity",
        "cursor" => "cursor",
        "mock" => "mock",
        _ => UNKNOWN_PROVIDER,
    }
}

/// The provider a chat row runs on, as `open_session_inner` picks it (`recorded_provider`, as a name this build knows).
/// Every door that reports a chat's provider reads it here or in `recorded_provider`, so none can answer "claude" for a
/// chat the opener runs on another provider. A provider this build does not run, or a database that cannot say, is
/// `UNKNOWN_PROVIDER`: the opener refuses such a chat.
pub(crate) fn row_provider(c: &Connection, row: &str) -> &'static str {
    recorded_provider(c, row).map_or(UNKNOWN_PROVIDER, |name| known_provider(&name))
}

/// The provider of a chat named by its row id or by a provider's own id (a Codex thread, an Antigravity ACP id, a
/// Cursor CLI id); `None` when the database knows no such chat. An Assistant session that has no chat row says it
/// itself (`assistant_sessions.provider`). The one door for code that holds an id of either kind: it cannot answer
/// "claude" for an Antigravity or Cursor chat the way a two-way test on `codex_sessions` does.
pub(crate) fn chat_provider(c: &Connection, id: &str) -> Option<&'static str> {
    let (row, _, _) = row_id(c, id).ok().flatten()?;
    let own: Option<String> = c.query_row("SELECT provider FROM assistant_sessions WHERE id=?1", [&row], |r| r.get(0)).optional().ok().flatten();
    let in_chats: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1)", [&row], |r| r.get(0)).unwrap_or(false);
    if in_chats {
        return Some(row_provider(c, &row));
    }
    Some(provider_named(own.as_deref().unwrap_or("")))
}

/// A provider name PPM stored beside a chat (`assistant_sessions.provider`), as the name of one of the providers a chat runs on.
pub(crate) fn provider_named(name: &str) -> &'static str {
    match name {
        "codex" => "codex",
        "antigravity" => "antigravity",
        "cursor" => "cursor",
        "mock" => "mock",
        _ => "claude",
    }
}

/// The row id a session is known by here: its own, or the one whose Codex/Antigravity/Cursor provider id it names.
fn row_id(c: &Connection, id: &str) -> rusqlite::Result<Option<(String, bool, String)>> {
    if let Some((row, project)) = c
        .query_row(
            "SELECT s.id, coalesce(s.project,CASE WHEN s.id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END)
         FROM chat_sessions s
         LEFT JOIN codex_sessions c ON c.id=s.id
         LEFT JOIN antigravity_sessions a ON a.id=s.id
         LEFT JOIN cursor_sessions u ON u.id=s.id
         WHERE s.id=?1 OR c.thread_id=?1 OR a.acp_id=?1 OR u.cli_id=?1
         LIMIT 1",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        let codex = row_provider(c, &row) == "codex";
        return Ok(Some((row, codex, project)));
    }
    c.query_row(
        "SELECT id, provider='codex', '__assistant__' FROM assistant_sessions WHERE id=?1 LIMIT 1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
}

fn title_of(c: &Connection, id: &str) -> Option<String> {
    c.query_row("SELECT title FROM session_titles WHERE session_id=?1", [id], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
        .or_else(|| c.query_row("SELECT title FROM chat_sessions WHERE id=?1", [id], |r| r.get(0)).optional().ok().flatten())
        .or_else(|| c.query_row("SELECT title FROM assistant_sessions WHERE id=?1", [id], |r| r.get(0)).optional().ok().flatten())
}

async fn rename(State(s): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Reply {
    let events = s.clone();
    let project = name.clone();
    let renamed_id = id.clone();
    let home = s.home.clone();
    let (reply, renamed) = db(s, move |c| {
        let path = chat_project_path(c, &home, &name)?;
        let body = json_body(&body).map_err(server_error)?;
        let title = match &body["title"] {
            Value::String(t) => {
                let trimmed = t.trim_matches(crate::chat::sessions::is_ecmascript_whitespace);
                if trimmed.is_empty() {
                    return Err(bad("title is required"));
                }
                trimmed.to_owned()
            }
            Value::Null | Value::Bool(false) => return Err(bad("title is required")),
            _ => return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "title?.trim is not a function".into())),
        };
        // The title is kept first; a chat whose conversation is missing then answers with the provider's complaint.
        c.execute("INSERT INTO session_titles(session_id,title) VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET title=excluded.title", params![id, title])?;
        let known = row_id(c, &id)?;
        if crate::chat::sdk_host::enabled() {
            // TS `renameChatSession`: unless the chat is Codex's, `renameSession(id, title, { dir: projectPath })`, whose
            // error is the route's 500; the copies of the title below are written only once it has answered.
            if !known.as_ref().is_some_and(|(_, codex, _)| *codex) {
                crate::chat::sdk_host::rename_session(&id, &title, &path).map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            }
            if let Some((row, _, owner)) = &known {
                c.execute("UPDATE chat_sessions SET title=?1 WHERE id=?2", params![title, row])?;
                if owner == "__assistant__" && name == "__assistant__" {
                    c.execute("UPDATE assistant_sessions SET title=?1 WHERE id=?2", params![title, row])?;
                }
            }
            let renamed = json!({"sessionId":id,"title":title});
            return Ok((ok(json!({"id":id,"title":title})), renamed));
        }
        match &known {
            Some((row, codex, owner)) => {
                if owner != &name && !codex {
                    return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, format!("Session {id} not found in project directory for {path}")));
                }
                let in_chat: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1)", [row], |r| r.get(0))?;
                if owner == "__assistant__" && !in_chat && !codex {
                    return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, format!("Session {id} not found in project directory for {path}")));
                }
                c.execute("UPDATE chat_sessions SET title=?1 WHERE id=?2", params![title, row])?;
                if owner == "__assistant__" && name == "__assistant__" {
                    c.execute("UPDATE assistant_sessions SET title=?1 WHERE id=?2", params![title, row])?;
                }
            }
            None if !is_uuid(&id) => return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, format!("Invalid sessionId: {id}"))),
            None if crate::assistant::project_scope::has_claude_transcript(&id, &path) => {}
            None => return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, format!("Session {id} not found in project directory for {path}"))),
        }
        let renamed = json!({"sessionId":id,"title":title});
        Ok((ok(json!({"id":id,"title":title})), renamed))
    })
    .await?;
    // The live chat greets later sockets with its own copy of the title; it must carry the rename before the event goes out.
    if let Some(title) = renamed["title"].as_str() {
        events.chats.retitle(&project, &renamed_id, title);
    }
    announce_list(&events, &project, Some(renamed));
    crate::assistant::announce_if_manager(&events, &renamed_id).await;
    Ok(reply)
}

async fn pin(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Reply {
    set_pin(s, name, id, true).await
}
async fn unpin(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Reply {
    set_pin(s, name, id, false).await
}
async fn set_pin(s: Server, name: String, id: String, pinned: bool) -> Reply {
    let events = s.clone();
    let project = name.clone();
    let home = s.home.clone();
    let reply = db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        if pinned {
            c.execute("INSERT INTO session_pins(session_id,pinned_at) VALUES(?1,strftime('%Y-%m-%d %H:%M:%S','now')) ON CONFLICT(session_id) DO UPDATE SET pinned_at=excluded.pinned_at", [&id])?;
        } else {
            c.execute("DELETE FROM session_pins WHERE session_id=?1", [&id])?;
        }
        Ok(ok(json!({"id":id,"pinned":pinned})))
    })
    .await?;
    announce_list(&events, &project, None);
    Ok(reply)
}

async fn archive(State(s): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Reply {
    let home = s.home.clone();
    db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        let body = json_body(&body).unwrap_or(json!({}));
        let state = match &body["state"] {
            Value::String(t) if t == "archived" || t == "kept" => Some(t.clone()),
            _ if body.get("state").is_some_and(Value::is_null) => None,
            _ => return Err(bad("state must be \"archived\", \"kept\" or null")),
        };
        match &state {
            None => c.execute("DELETE FROM session_archive WHERE session_id=?1", [&id])?,
            Some(st) => c.execute(
                "INSERT INTO session_archive(session_id,state,changed_at) VALUES(?1,?2,strftime('%Y-%m-%d %H:%M:%S','now')) ON CONFLICT(session_id) DO UPDATE SET state=excluded.state,changed_at=excluded.changed_at",
                params![id, st],
            )?,
        };
        Ok(ok(json!({"id":id,"archive":state})))
    })
    .await
}

// ---- unread marks ----

fn clear_unread(c: &Connection, id: &str) -> rusqlite::Result<()> {
    c.execute("UPDATE session_unread SET count=0,type=NULL WHERE session_id=?1", [id]).map(|_| ())
}

async fn unread_list(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    s.unread_order.flush().await;
    let home = s.home.clone();
    db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        let mut st = c.prepare("SELECT session_id,count,type,project,title FROM session_unread WHERE count>0")?;
        let rows = st
            .query_map([], |r| {
                let id: String = r.get(0)?;
                Ok((id, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let list: Vec<Value> = rows
            .into_iter()
            .map(|(id, count, kind, project, last)| {
                let title = title_of(c, &id).or(last);
                json!({"sessionId":id,"unreadCount":count,"unreadType":kind,"projectName":project,"sessionTitle":title})
            })
            .collect();
        Ok(ok(json!(list)))
    })
    .await
}

pub(crate) async fn mark_session_read_ordered(s: Server, name: String, id: String) -> Reply {
    let _unread_guard = s.unread_order.enter().await;
    let events = s.clone();
    let home = s.home.clone();
    let canonical = s.chats.canonical_of(&id);
    let reply = db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        clear_unread(c, &id)?;
        let mut feed_changed = crate::notifications::feed::mark_session_read(c, &id)?;
        if canonical != id {
            clear_unread(c, &canonical)?;
            feed_changed |= crate::notifications::feed::mark_session_read(c, &canonical)?;
        }
        Ok((ok(json!({"id":id,"unreadCount":0})), id, feed_changed))
    })
    .await?;
    if reply.2 {
        broadcast(&events, json!({"type": crate::notifications::feed::CHANGED_EVENT}));
    }
    broadcast(&events, json!({"type":"session:unread_changed","sessionId":reply.1,"unreadCount":0,"unreadType":Value::Null,"projectName":""}));
    Ok(reply.0)
}

async fn read(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Reply {
    mark_session_read_ordered(s, name, id).await
}

async fn mark_unread(State(s): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Reply {
    let _unread_guard = s.unread_order.enter().await;
    let events = s.clone();
    let home = s.home.clone();
    let (reply, project, title) = db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        let body = json_body(&body).unwrap_or(json!({}));
        let project = body["projectName"].as_str().unwrap_or("").to_owned();
        let title = title_of(c, &id);
        c.execute(
            "INSERT INTO session_unread(session_id,count,type,project,title) VALUES(?1,1,'done',?2,?3)
             ON CONFLICT(session_id) DO UPDATE SET count=1,type='done',title=coalesce(excluded.title,session_unread.title),project=coalesce(session_unread.project,excluded.project)",
            params![id, if project.is_empty() { None } else { Some(project.clone()) }, title],
        )?;
        Ok((ok(json!({"id":id,"unreadCount":1})), (id, project), title))
    })
    .await?;
    broadcast(&events, json!({"type":"session:unread_changed","sessionId":project.0,"unreadCount":1,"unreadType":"done","projectName":project.1,"sessionTitle":title,"manual":true}));
    Ok(reply)
}

async fn read_many(State(s): State<Server>, body: Bytes) -> Reply {
    let _unread_guard = s.unread_order.enter().await;
    let events = s.clone();
    let ids = db(s, move |c| {
        let body = json_body(&body).map_err(server_error)?;
        let ids: Vec<String> = body["sessionIds"]
            .as_array()
            .ok_or_else(|| bad("sessionIds must be an array of session ids"))?
            .iter()
            .filter_map(|v| v.as_str().filter(|t| !t.is_empty()).map(str::to_owned))
            .collect();
        // PPM's own chats in a folder that is no project (`chat::internal`) have no unread state to clear.
        let mut cleared = Vec::with_capacity(ids.len());
        for id in ids {
            if crate::chat::internal::is_internal(c, &id)? {
                continue;
            }
            clear_unread(c, &id)?;
            cleared.push(id);
        }
        Ok(cleared)
    })
    .await?;
    for id in &ids {
        broadcast(&events, json!({"type":"session:unread_changed","sessionId":id,"unreadCount":0,"unreadType":Value::Null,"projectName":""}));
    }
    Ok(ok(json!({"cleared":ids.len()})))
}

// ---- tags ----

fn tag_of_project(c: &Connection, tag: &Value, name: &str) -> Result<bool, Failure> {
    Ok(super::tags::tag_json(c, tag)?.is_some_and(|(_, owner)| owner == name))
}

fn put_tag(c: &Connection, id: &str, tag: Option<i64>, project: &str) -> rusqlite::Result<()> {
    match tag {
        Some(t) => c.execute("INSERT INTO session_tags(session_id,tag_id,project) VALUES(?1,?2,?3) ON CONFLICT(session_id) DO UPDATE SET tag_id=excluded.tag_id", params![id, t, project]),
        None => c.execute("DELETE FROM session_tags WHERE session_id=?1", [id]),
    }
    .map(|_| ())
}

async fn set_tag(State(s): State<Server>, Path((name, id)): Path<(String, String)>, body: Bytes) -> Reply {
    let events = s.clone();
    let project = name.clone();
    let home = s.home.clone();
    let reply = db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        let body = json_body(&body).map_err(server_error)?;
        let tag = match &body["tagId"] {
            Value::Number(_) => body["tagId"].clone(),
            _ => return Err(bad("tagId is required")),
        };
        if !tag_of_project(c, &tag, &name)? {
            return Err(not_found("Tag not found"));
        }
        put_tag(c, &id, tag.as_i64(), &name)?;
        Ok(ok(json!({"id":id,"tagId":tag})))
    })
    .await?;
    announce_list(&events, &project, None);
    Ok(reply)
}

async fn clear_tag(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> Reply {
    let events = s.clone();
    let project = name.clone();
    let home = s.home.clone();
    let reply = db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        put_tag(c, &id, None, &name)?;
        Ok(ok(json!({"id":id,"tagId":Value::Null})))
    })
    .await?;
    announce_list(&events, &project, None);
    Ok(reply)
}

async fn bulk_tag(State(s): State<Server>, Path(name): Path<String>, body: Bytes) -> Reply {
    let events = s.clone();
    let project = name.clone();
    let home = s.home.clone();
    let reply = db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        let body = json_body(&body).map_err(server_error)?;
        let ids = body["sessionIds"].as_array().filter(|a| !a.is_empty()).ok_or_else(|| bad("sessionIds array required"))?;
        if ids.len() > 100 {
            return Err(bad("Max 100 sessions per bulk operation"));
        }
        let tag = body.get("tagId").cloned().unwrap_or(Value::Null);
        let clearing = body.get("tagId").is_some_and(Value::is_null);
        if !clearing && !tag_of_project(c, &tag, &name)? {
            return Err(not_found("Tag not found"));
        }
        let tx = c.unchecked_transaction()?;
        for id in ids {
            let id = id.as_str().map(str::to_owned).unwrap_or_else(|| id.to_string());
            put_tag(&tx, &id, if clearing { None } else { tag.as_i64() }, &name)?;
        }
        tx.commit()?;
        Ok(ok(json!({"updated":ids.len()})))
    })
    .await?;
    announce_list(&events, &project, None);
    Ok(reply)
}

// ---- running ----

async fn running(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    let chats = s.chats.clone();
    let home = s.home.clone();
    db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        Ok(ok(json!(chats.running(Some(&name)))))
    })
    .await
}

// ---- deleting ----

/// Result of deleting one chat's rows inside a SQLite transaction. Non-DB side effects
/// (`tab_tools::forget_session`, transcript file removal) are deferred to [`apply_side_effects`]
/// so a rolled-back transaction never revokes tokens or removes files.
pub(crate) struct DeletedSession {
    pub(crate) ids: Vec<String>,
    pub(crate) removed_schedules: usize,
    transcripts: Vec<std::path::PathBuf>,
}

impl DeletedSession {
    pub(crate) fn apply_side_effects(&self, tabs: &crate::tab_tools::Tokens) {
        for id in &self.ids {
            // The chat's tab-tools token stops working with it, and its tab calls' rate window goes.
            crate::tab_tools::forget_session(tabs, id);
        }
        for file in &self.transcripts {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Every row PPM keeps about one chat across all its aliases (row id, mapped Codex/Antigravity/Cursor
/// provider ids, and any caller-supplied seed ids). Must be called inside an active SQLite transaction;
/// performs DB mutations only and returns a [`DeletedSession`] whose side effects run only after commit.
pub(crate) fn delete_session_in_tx(
    c: &Connection,
    path: &str,
    seed_ids: &[&str],
) -> Result<DeletedSession, Failure> {
    let mut rows: Vec<String> = Vec::new();
    for &seed in seed_ids {
        if !rows.iter().any(|r| r == seed) {
            rows.push(seed.to_owned());
        }
        if let Some((r, _, _)) = row_id(c, seed)? {
            if !rows.iter().any(|x| x == &r) {
                rows.push(r.clone());
            }
            for (table, column) in PROVIDER_ID_MAPS {
                if let Some(m) = c
                    .query_row(&format!("SELECT {column} FROM {table} WHERE id=?1"), [&r], |x| {
                        x.get::<_, Option<String>>(0)
                    })
                    .optional()?
                    .flatten()
                {
                    if !rows.iter().any(|x| x == &m) {
                        rows.push(m);
                    }
                }
            }
        }
    }
    rows.sort();
    rows.dedup();
    let mut transcripts: Vec<std::path::PathBuf> = Vec::new();
    for id in &rows {
        if let Some(file) = super::transcript_of(path, id) {
            if !transcripts.contains(&file) {
                transcripts.push(file);
            }
        }
    }
    let mut removed_schedules = 0usize;
    for id in &rows {
        // Remove session schedules targeting any alias of this chat before deleting chat_sessions
        // inside the same transaction so a later failure rolls back both, and on commit we know
        // whether to broadcast `schedules:changed` and re-arm the scheduler.
        removed_schedules += c.execute(
            "DELETE FROM schedules WHERE kind='session' AND target_session_id=?1",
            [id],
        )?;
        // Watches the chat set or was the target of go with it (`chat.service.ts:318`).
        crate::assistant::watch::delete_for(c, id)?;
        c.execute("DELETE FROM chat_sessions WHERE id=?1", [id])?;
        crate::chat::session_picks::forget(c, id)?;
        c.execute("DELETE FROM session_pins WHERE session_id=?1", [id])?;
        c.execute("DELETE FROM session_archive WHERE session_id=?1", [id])?;
        c.execute("DELETE FROM session_titles WHERE session_id=?1", [id])?;
        c.execute("DELETE FROM session_tags WHERE session_id=?1", [id])?;
        c.execute("DELETE FROM session_unread WHERE session_id=?1", [id])?;
        c.execute("DELETE FROM chat_branches WHERE child=?1 OR parent=?1", [id])?;
        c.execute("DELETE FROM chat_drafts WHERE project_path=?1 AND session_id=?2", params![path, id])?;
        // How its turns went (ppm/154) goes with the chat.
        crate::learn::forget_session(c, id)?;
    }
    Ok(DeletedSession { ids: rows, removed_schedules, transcripts })
}

/// Deletes one chat (all its aliases) in a single `BEGIN IMMEDIATE` transaction and runs
/// non-DB side effects only after the transaction commits.
fn delete_session_transactional(
    c: &mut Connection,
    tabs: &crate::tab_tools::Tokens,
    path: &str,
    seed_ids: &[&str],
) -> Result<DeletedSession, Failure> {
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let deleted = delete_session_in_tx(&tx, path, seed_ids)?;
    tx.commit()?;
    deleted.apply_side_effects(tabs);
    Ok(deleted)
}

async fn remove(State(s): State<Server>, Path((name, id)): Path<(String, String)>, RawQuery(raw): RawQuery) -> Reply {
    if name == crate::assistant::sessions::PROJECT {
        return crate::assistant::sessions::remove(s, id, raw).await;
    }
    let q = super::query_first(raw.as_deref());
    let events = s.clone();
    let project = name.clone();
    let stop = q.get("stopRunning").is_some_and(|v| v == "1");
    if stop && s.chats.live(&name, &id).is_some_and(|l| l.running) {
        let _ = s.chats.cancel(&name, &id);
        let mut idle = false;
        for _ in 0..100 {
            if !s.chats.live(&name, &id).is_some_and(|l| l.running) {
                idle = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        if !idle {
            return Err(Failure(StatusCode::CONFLICT, "The turn did not stop, so the chat was not deleted".into()));
        }
    }
    let _unread_guard = s.unread_order.enter().await;
    let tabs = s.tab_tokens.clone();
    let home = s.home.clone();
    let (reply, deleted_ids, manager_projects, org_projects, removed_schedules) = db(s, move |c| {
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let path = chat_project_path(&tx, &home, &name).map_err(|e| Failure(StatusCode::NOT_FOUND, e.1))?;
        if let Some((_, _, owner)) = row_id(&tx, &id)? {
            if owner != name {
                return Err(not_found("Session not found"));
            }
        }
        let children: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM chat_branches WHERE parent=?1)", [&id], |r| r.get(0))?;
        if children {
            return Err(Failure(StatusCode::CONFLICT, "Cannot delete: this session has edited versions branched from it".into()));
        }
        if stop {
            let manager = crate::assistant::report_tools::is_reporting_manager(&tx, &id)?;
            if manager {
                return Err(Failure(StatusCode::CONFLICT, "This is the project's manager chat; delete it from PPM's session list, which ends that role".into()));
            }
        }
        let deleted = delete_session_in_tx(&tx, &path, &[&id])?;
        let manager_projects = crate::assistant::forget_manager_session_in_db(&tx, &deleted.ids)?;
        let org_projects = crate::org::forget_session_in_db(&tx, &deleted.ids)?;
        tx.commit()?;
        deleted.apply_side_effects(&tabs);
        Ok((ok(json!({"deleted":id})), deleted.ids, manager_projects, org_projects, deleted.removed_schedules))
    })
    .await?;
    finish_delete_side_effects(&events, &project, &deleted_ids, &manager_projects, &org_projects, removed_schedules).await;
    Ok(reply)
}

/// Deletes a chat PPM made for its own work (a group member's or router chat, the agent proxy's chat) through the same delete as
/// the session list's: rows, transcript, live actor (which settles a waiting card as denied), vault and tab grants.
/// `path` is the chat's folder (its project's, or the internal folder of a `__internal__` chat).
pub(crate) async fn delete_owned_chat(s: &Server, project: &str, path: &str, id: &str) -> Result<(), Failure> {
    let _ = s.chats.cancel(project, id);
    let tabs = s.tab_tokens.clone();
    let (path, seed) = (path.to_owned(), id.to_owned());
    let (ids, managers, orgs, removed) = db(s.clone(), move |c| {
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let deleted = delete_session_in_tx(&tx, &path, &[&seed])?;
        let managers = crate::assistant::forget_manager_session_in_db(&tx, &deleted.ids)?;
        let orgs = crate::org::forget_session_in_db(&tx, &deleted.ids)?;
        tx.commit()?;
        deleted.apply_side_effects(&tabs);
        Ok((deleted.ids, managers, orgs, deleted.removed_schedules))
    })
    .await?;
    finish_delete_side_effects(s, project, &ids, &managers, &orgs, removed).await;
    Ok(())
}

async fn finish_delete_side_effects(
    events: &Server,
    project: &str,
    deleted_ids: &[String],
    manager_projects: &[String],
    org_projects: &[String],
    removed_schedules: usize,
) {
    for sid in deleted_ids {
        // The chat's shell loses its PPM token before its process is stopped.
        events.chat_cli_tokens.revoke(sid);
        events.chats.delete_session(project, sid).await;
        events
            .vault
            .broker
            .revoke_session(&events.vault.grants, sid, "The chat was deleted.");
        events.vault.scrubber.release(sid);
        events.vault.redactor.forget(sid);
        events.shared_context.forget_session_all_providers(sid);
    }
    crate::tab_tools::delete_turn_grants(&events.home, &deleted_ids);
    // Their voice replies' audio and index go with them.
    crate::speech::voice_reply::index::delete_all(&events.home, &deleted_ids);
    // So do the review's "before" copies and the history of the files they wrote.
    super::file_changes::retention::delete_all(&events.home, &deleted_ids);
    if !manager_projects.is_empty() {
        crate::assistant::announce_managers_for(events, manager_projects).await;
    }
    if !org_projects.is_empty() {
        crate::org::announce_org_changed(events, org_projects);
    }
    if removed_schedules > 0 {
        crate::schedules::announce(events);
        events.schedules.rearm();
    }
    // `__internal__` is no project: no session list shows its chats.
    if project != crate::chat::internal::PROJECT {
        // A list re-sync alone keeps a chat announced as created that the server never listed (it had no transcript
        // yet), so each deleted chat is named for the browsers to drop.
        for sid in deleted_ids {
            let _ = events.events.send(json!({"type":"session:deleted","sessionId":sid,"projectName":project}).to_string());
        }
        announce_list(events, project, None);
    }
}

/// Snapshot expectations verified inside the same `BEGIN IMMEDIATE` transaction that deletes a
/// chat on behalf of the PPM Assistant (`chat_delete`). Direct user `DELETE` never goes through
/// this guard, so user-initiated deletes keep their exact existing semantics.
pub(crate) struct AssistantDeleteGuard<'a> {
    pub project_name: &'a str,
    pub expected_project_path: &'a str,
    pub chat_name: &'a str,
    pub expected_pinned: bool,
}

pub(crate) struct AssistantDeleted {
    pub deleted: DeletedSession,
    pub manager_projects: Vec<String>,
    pub org_projects: Vec<String>,
}

pub(crate) fn session_aliases_in_db(c: &Connection, id: &str) -> Result<Vec<String>, Failure> {
    let mut ids = vec![id.to_owned()];
    for (table, column) in PROVIDER_ID_MAPS {
        let forward: Option<String> = c
            .query_row(
                &format!("SELECT {column} FROM {table} WHERE id=?1 AND {column} IS NOT NULL"),
                [id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(alias) = forward {
            if !alias.is_empty() && !ids.iter().any(|x| x == &alias) {
                ids.push(alias);
            }
        }
        let reverse: Option<String> = c
            .query_row(
                &format!("SELECT id FROM {table} WHERE {column}=?1"),
                [id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(alias) = reverse {
            if !alias.is_empty() && !ids.iter().any(|x| x == &alias) {
                ids.push(alias);
            }
        }
    }
    Ok(ids)
}

fn verify_assistant_delete_guards_in_tx(
    tx: &rusqlite::Transaction<'_>,
    home: &std::path::Path,
    id: &str,
    guard: &AssistantDeleteGuard<'_>,
) -> Result<String, Failure> {
    let path = chat_project_path(tx, home, guard.project_name)
        .map_err(|e| Failure(StatusCode::NOT_FOUND, e.1))?;
    if path != guard.expected_project_path {
        return Err(Failure(
            StatusCode::CONFLICT,
            format!(
                "Project \"{}\" moved while the card waited. Ask again if it should still go.",
                guard.project_name
            ),
        ));
    }
    let is_assistant = crate::assistant::sessions::resolve_assistant(tx, id)?.is_some();
    if is_assistant {
        return Err(Failure(
            StatusCode::CONFLICT,
            "That is a PPM Assistant chat, not one of the project's chats.".into(),
        ));
    }
    if let Some((_, _, owner)) = row_id(tx, id)? {
        if owner != guard.project_name {
            return Err(not_found("Session not found"));
        }
    }
    let is_manager: bool = tx.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM manager_chats WHERE session_id IN {ALIASES_OF_P1})"),
        [id],
        |r| r.get(0),
    )?;
    if is_manager {
        return Err(Failure(
            StatusCode::CONFLICT,
            format!(
                "\"{}\" is the project's manager chat. The user ends that role in PPM's session list; the Assistant does not delete it. Ask again if it should still go.",
                guard.chat_name
            ),
        ));
    }
    let has_children: bool = tx.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM chat_branches WHERE parent IN {ALIASES_OF_P1})"),
        [id],
        |r| r.get(0),
    )?;
    if has_children {
        return Err(Failure(
            StatusCode::CONFLICT,
            format!(
                "\"{}\" has edited versions branched from it; deleting it would orphan them. Ask again if it should still go.",
                guard.chat_name
            ),
        ));
    }
    let current_pinned: bool = tx.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM session_pins WHERE session_id IN {ALIASES_OF_P1})"),
        [id],
        |r| r.get(0),
    )?;
    if current_pinned != guard.expected_pinned {
        return Err(Failure(
            StatusCode::CONFLICT,
            format!(
                "\"{}\" was {} while the card waited. Ask again if it should still go.",
                guard.chat_name,
                if current_pinned { "pinned" } else { "unpinned" }
            ),
        ));
    }
    Ok(path)
}

/// Checks all Assistant DB guards inside a `BEGIN IMMEDIATE` transaction without modifying any
/// row. Used before sending `cancel` on a running chat so a stale guard never stops a live turn.
fn verify_assistant_delete_in_tx(
    c: &mut Connection,
    home: &std::path::Path,
    id: &str,
    guard: &AssistantDeleteGuard<'_>,
) -> Result<(), Failure> {
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    verify_assistant_delete_guards_in_tx(&tx, home, id, guard)?;
    Ok(())
}

/// Atomically verifies the Assistant's DB invariants (`projects.path`, non-Assistant, project
/// ownership, not a manager chat, no branched children, unchanged pin state) and deletes the chat
/// in one `BEGIN IMMEDIATE` transaction. Any SQL error propagates (fail closed) and rolls back.
pub(crate) fn delete_session_for_assistant_in_tx(
    c: &mut Connection,
    home: &std::path::Path,
    id: &str,
    guard: &AssistantDeleteGuard<'_>,
) -> Result<AssistantDeleted, Failure> {
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let path = verify_assistant_delete_guards_in_tx(&tx, home, id, guard)?;
    let deleted = delete_session_in_tx(&tx, &path, &[id])?;
    let manager_projects = crate::assistant::forget_manager_session_in_db(&tx, &deleted.ids)?;
    let org_projects = crate::org::forget_session_in_db(&tx, &deleted.ids)?;
    tx.commit()?;
    Ok(AssistantDeleted { deleted, manager_projects, org_projects })
}

fn format_assistant_delete_failure(err: Failure) -> String {
    match err {
        Failure(StatusCode::CONFLICT, msg) => format!("Not deleted: {msg}"),
        Failure(status, msg) => format!("Not deleted (PPM answered {}): {msg}", status.as_u16()),
    }
}

/// Assistant-guarded chat deletion:
/// 1. Coordinates with turn start (`Chats::try_begin_assistant_delete`) so no new turn can start
///    on the session while delete waits on `unread_order` or SQLite (and refuses immediately if an
///    idle-approved chat already started a turn).
/// 2. When a running turn must be stopped (`was_running == true`), verifies all DB invariants
///    BEFORE sending `cancel` so a stale manager/branch/pin/path guard never interrupts the turn.
/// 3. Re-verifies all DB invariants and deletes inside a single `BEGIN IMMEDIATE` transaction
///    while holding the session delete lock, committing the lock only after SQLite commits.
pub(crate) async fn delete_session_for_assistant(
    s: &Server,
    project_name: &str,
    expected_project_path: &str,
    id: &str,
    chat_name: &str,
    expected_pinned: bool,
    was_running: bool,
) -> Result<(), String> {
    let id_for_aliases = id.to_owned();
    let aliases = db(s.clone(), move |c| session_aliases_in_db(c, &id_for_aliases))
        .await
        .map_err(format_assistant_delete_failure)?;

    let delete_lock = match s
        .chats
        .try_begin_assistant_delete(project_name, &aliases, was_running)
    {
        Ok(lock) => lock,
        Err(crate::chat::socket::BeginDeleteError::StartedWhileWaiting) => {
            return Err(format!(
                "Not deleted: \"{chat_name}\" started a turn while the card waited. Ask again if it should still go."
            ));
        }
        Err(crate::chat::socket::BeginDeleteError::AlreadyDeleting) => {
            return Err(format!("Not deleted: \"{chat_name}\" is already being deleted."));
        }
    };

    if delete_lock.was_live_running {
        // Verify DB guards BEFORE cancelling the running turn so stale manager/branch/pin/path
        // state never stops a turn whose delete will be refused.
        let home = s.home.clone();
        let project_owned = project_name.to_owned();
        let expected_path_owned = expected_project_path.to_owned();
        let id_owned = id.to_owned();
        let chat_name_owned = chat_name.to_owned();
        db(s.clone(), move |c| {
            let guard = AssistantDeleteGuard {
                project_name: &project_owned,
                expected_project_path: &expected_path_owned,
                chat_name: &chat_name_owned,
                expected_pinned,
            };
            verify_assistant_delete_in_tx(c, &home, &id_owned, &guard)
        })
        .await
        .map_err(format_assistant_delete_failure)?;

        s.chats.cancel_any(project_name, delete_lock.aliases());
        let mut idle = false;
        for _ in 0..100 {
            if !s.chats.is_any_running(project_name, delete_lock.aliases()) {
                idle = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        if !idle {
            return Err(
                "Not deleted (PPM answered 409): The turn did not stop, so the chat was not deleted".into(),
            );
        }
    }

    let _unread_guard = s.unread_order.enter().await;
    let tabs = s.tab_tokens.clone();
    let home = s.home.clone();
    let project_owned = project_name.to_owned();
    let expected_path_owned = expected_project_path.to_owned();
    let id_owned = id.to_owned();
    let chat_name_owned = chat_name.to_owned();
    let outcome = db(s.clone(), move |c| {
        let guard = AssistantDeleteGuard {
            project_name: &project_owned,
            expected_project_path: &expected_path_owned,
            chat_name: &chat_name_owned,
            expected_pinned,
        };
        let done = delete_session_for_assistant_in_tx(c, &home, &id_owned, &guard)?;
        done.deleted.apply_side_effects(&tabs);
        Ok((done.deleted.ids, done.manager_projects, done.org_projects, done.deleted.removed_schedules))
    })
    .await;
    let (deleted_ids, manager_projects, org_projects, removed_schedules) =
        outcome.map_err(format_assistant_delete_failure)?;
    delete_lock.mark_deleted(&deleted_ids);
    finish_delete_side_effects(s, project_name, &deleted_ids, &manager_projects, &org_projects, removed_schedules).await;
    Ok(())
}

async fn delete_old(State(s): State<Server>, Path(name): Path<String>, RawQuery(raw): RawQuery) -> Reply {
    let q = super::query_first(raw.as_deref());
    let events = s.clone();
    let project = name.clone();
    let running: Vec<String> = s.chats.running(Some(&name)).into_iter().filter_map(|v| v["sessionId"].as_str().map(str::to_owned)).collect();
    let _unread_guard = s.unread_order.enter().await;
    let tabs = s.tab_tokens.clone();
    let home = s.home.clone();
    let (reply, deleted_ids, removed_schedules) = db(s, move |c| {
        let path = chat_project_path(c, &home, &name)?;
        let provider = q.get("providerId").map(String::as_str).unwrap_or("claude").to_owned();
        let days = super::parse_int_prefix(q.get("olderThanDays").map(String::as_str).unwrap_or("0")).unwrap_or(0);
        if days < 1 {
            return Err(bad("olderThanDays must be >= 1"));
        }
        let old: Vec<(String, String)> = {
            let mut st = c.prepare(
                "SELECT s.id, coalesce(x.thread_id,s.id), julianday('now') - julianday(s.created) FROM chat_sessions s LEFT JOIN codex_sessions x ON x.id=s.id
                 WHERE coalesce(s.project,CASE WHEN s.id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END)=?1
                   AND NOT EXISTS(SELECT 1 FROM session_pins p WHERE p.session_id IN (s.id, x.thread_id))
                   AND NOT EXISTS(SELECT 1 FROM chat_branches b WHERE b.parent=s.id OR b.parent=x.thread_id)
                   AND NOT EXISTS(SELECT 1 FROM manager_chats m WHERE m.session_id IN (s.id, x.thread_id))
                   AND NOT EXISTS(SELECT 1 FROM org_members o WHERE o.session_id IN (s.id, x.thread_id))
                   AND NOT EXISTS(SELECT 1 FROM assistant_main am WHERE am.session_id IN (s.id, x.thread_id))",
            )?;
            let rows = st
                .query_map(params![name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<f64>>(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                // The provider a chat runs on is `row_provider`'s to say, not a two-way guess in the query.
                .filter(|(row, _, _)| row_provider(c, row) == provider)
                // The reference ages a chat by when its conversation file last changed; a chat with no file yet by its creation.
                .filter(|(row, shown, since_created)| {
                    let modified = super::transcript_of(&path, shown)
                        .and_then(|f| std::fs::metadata(f).ok())
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.elapsed().ok())
                        .map(|e| e.as_secs_f64() / 86400.0);
                    modified.or(*since_created).is_some_and(|age| age > days as f64) && !running.contains(row) && !running.contains(shown)
                })
                .map(|(row, shown, _)| (row, shown))
                .collect();
            rows
        };
        let mut deleted = 0;
        let mut ids = Vec::new();
        let mut removed_schedules = 0usize;
        for (row, shown) in &old {
            match delete_session_transactional(c, &tabs, &path, &[shown.as_str(), row.as_str()]) {
                Ok(done) => {
                    ids.extend(done.ids);
                    removed_schedules += done.removed_schedules;
                    deleted += 1;
                }
                Err(e) => {
                    log_warn!("chat", "bulk-delete skipped session {row} ({shown}): {}", e.1);
                }
            }
        }
        // The reference then deletes orphaned drafts, ignoring a failure.
        let _ = crate::chat::drafts::delete_orphaned(c);
        Ok((ok(json!({"deleted":deleted,"total":old.len()})), ids, removed_schedules))
    })
    .await?;
    for sid in &deleted_ids {
        events.chat_cli_tokens.revoke(sid);
        events.chats.delete_session(&project, sid).await;
        events
            .vault
            .broker
            .revoke_session(&events.vault.grants, sid, "The chat was deleted.");
        events.vault.scrubber.release(sid);
        events.vault.redactor.forget(sid);
        events.shared_context.forget_session_all_providers(sid);
    }
    crate::tab_tools::delete_turn_grants(&events.home, &deleted_ids);
    // Their voice replies' audio and index go with them.
    crate::speech::voice_reply::index::delete_all(&events.home, &deleted_ids);
    // So do the review's "before" copies and the history of the files they wrote.
    super::file_changes::retention::delete_all(&events.home, &deleted_ids);
    if removed_schedules > 0 {
        crate::schedules::announce(&events);
        events.schedules.rearm();
    }
    announce_list(&events, &project, None);
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::{redactor::TranscriptRedactor, scrubber::TurnSecretScrubber};

    #[test]
    fn live_id_follows_renames_like_resolve_migrated_session() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [dir.path().to_string_lossy()]).unwrap();
        let rename = |from: &str, to: &str| {
            db.execute("INSERT OR IGNORE INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Chat','2026-12-04T00:00:00.000Z')", [from]).unwrap();
            db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES(?1,?2)", [from, to]).unwrap();
        };
        // a → b → c, across providers: c.
        rename("a", "b");
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('b','demo','Chat','2026-12-04T00:00:00.000Z')", []).unwrap();
        db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES('b','c')", []).unwrap();
        assert_eq!(resolve_live_id(&db, "a").unwrap(), "c");
        assert_eq!(live_id(&db, "b"), "c");
        assert_eq!(live_id(&db, "c"), "c");
        // Ten in a row: eight followed.
        for n in 0..9 {
            rename(&format!("h{n}"), &format!("h{}", n + 1));
        }
        assert_eq!(live_id(&db, "h0"), "h8");
        // A loop stops before the id it started from.
        rename("x", "y");
        rename("y", "z");
        rename("z", "x");
        assert_eq!(live_id(&db, "x"), "z");
        assert_eq!(live_id(&db, "y"), "x");
        // An empty rename is none.
        rename("e", "");
        assert_eq!(live_id(&db, "e"), "e");
    }

    #[test]
    fn identity_ids_are_the_same_from_every_alias_and_include_all_predecessors() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE codex_sessions(id TEXT PRIMARY KEY,thread_id TEXT);
            CREATE TABLE antigravity_sessions(id TEXT PRIMARY KEY,acp_id TEXT);
            CREATE TABLE cursor_sessions(id TEXT PRIMARY KEY,cli_id TEXT);
            INSERT INTO codex_sessions VALUES('old','middle'),('sibling','live');
            INSERT INTO antigravity_sessions VALUES('middle','live');").unwrap();
        let ids = identity_ids(&db, "old").unwrap();
        assert_eq!(ids.first().unwrap(), "old");
        for id in ["old", "middle", "live", "sibling"] {
            assert_eq!(identity_ids(&db, id).unwrap(), ids);
            assert!(ids.contains(&id.to_owned()));
        }
    }

    #[test]
    fn migrated_session_single_and_bulk_delete_release_only_deleted_vault_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = crate::storage::open(dir.path()).unwrap();
        let proj_path = dir.path().to_string_lossy().into_owned();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj_path]).unwrap();

        for (id, title, created) in [
            ("orig-codex", "Codex chat", "2020-01-01T00:00:00.000Z"),
            ("orig-agy", "Agy chat", "2020-01-01T00:00:00.000Z"),
            ("orig-cursor", "Cursor chat", "2020-01-01T00:00:00.000Z"),
            ("active-keep", "Active chat", "2026-12-01T00:00:00.000Z"),
        ] {
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo',?2,?3)", params![id, title, created]).unwrap();
        }
        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('orig-codex','thread-codex-99')", []).unwrap();
        db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES('orig-agy','acp-agy-88')", []).unwrap();
        db.execute("INSERT INTO cursor_sessions(id,cli_id) VALUES('orig-cursor','cli-cur-77')", []).unwrap();

        let tabs = crate::tab_tools::Tokens::default();
        let scrubber = TurnSecretScrubber::default();
        let redactor = TranscriptRedactor::default();

        scrubber.hold("orig-codex", &[("CodexKey".into(), "SYNTH-CODEX-1111".into())]);
        redactor.note("orig-codex", &[("CodexKey".into(), "SYNTH-CODEX-1111".into())]);
        scrubber.rekey("orig-codex", "thread-codex-99");
        redactor.rekey("orig-codex", "thread-codex-99");

        scrubber.hold("orig-agy", &[("AgyKey".into(), "SYNTH-AGY-2222".into())]);
        redactor.note("orig-agy", &[("AgyKey".into(), "SYNTH-AGY-2222".into())]);
        scrubber.rekey("orig-agy", "acp-agy-88");
        redactor.rekey("orig-agy", "acp-agy-88");

        scrubber.hold("orig-cursor", &[("CurKey".into(), "SYNTH-CUR-3333".into())]);
        redactor.note("orig-cursor", &[("CurKey".into(), "SYNTH-CUR-3333".into())]);
        scrubber.rekey("orig-cursor", "cli-cur-77");
        redactor.rekey("orig-cursor", "cli-cur-77");

        scrubber.hold("active-keep", &[("ActiveKey".into(), "SYNTH-KEEP-4444".into())]);
        redactor.note("active-keep", &[("ActiveKey".into(), "SYNTH-KEEP-4444".into())]);

        // 1. Single delete by migrated Antigravity ID (`acp-agy-88`).
        let agy_ids = delete_session_transactional(&mut db, &tabs, &proj_path, &["acp-agy-88"]).unwrap().ids;
        assert!(agy_ids.contains(&"orig-agy".to_owned()) && agy_ids.contains(&"acp-agy-88".to_owned()));
        for sid in &agy_ids {
            scrubber.release(sid);
            redactor.forget(sid);
        }
        assert_eq!(scrubber.find("SYNTH-AGY-2222", None), None);
        assert!(redactor.values_for("acp-agy-88").is_empty());
        assert_eq!(scrubber.find("SYNTH-KEEP-4444", None).as_deref(), Some("ActiveKey"));

        // 2. Single delete by migrated Cursor ID (`cli-cur-77`).
        let cur_ids = delete_session_transactional(&mut db, &tabs, &proj_path, &["cli-cur-77"]).unwrap().ids;
        assert!(cur_ids.contains(&"orig-cursor".to_owned()) && cur_ids.contains(&"cli-cur-77".to_owned()));
        for sid in &cur_ids {
            scrubber.release(sid);
            redactor.forget(sid);
        }
        assert_eq!(scrubber.find("SYNTH-CUR-3333", None), None);
        assert!(redactor.values_for("cli-cur-77").is_empty());

        // 3. Bulk-delete path (`delete_old` query selecting `(row, coalesce(thread_id, row))` for codex).
        let old: Vec<(String, String)> = db
            .prepare("SELECT s.id, coalesce(x.thread_id,s.id) FROM chat_sessions s LEFT JOIN codex_sessions x ON x.id=s.id WHERE s.project='demo' AND x.id IS NOT NULL")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(old, vec![("orig-codex".to_owned(), "thread-codex-99".to_owned())]);
        let mut bulk_ids = Vec::new();
        for (row, shown) in &old {
            bulk_ids.extend(
                delete_session_transactional(&mut db, &tabs, &proj_path, &[shown.as_str(), row.as_str()])
                    .unwrap()
                    .ids,
            );
        }
        for sid in &bulk_ids {
            scrubber.release(sid);
            redactor.forget(sid);
        }
        assert_eq!(scrubber.find("SYNTH-CODEX-1111", None), None);
        assert!(redactor.values_for("thread-codex-99").is_empty());
        assert_eq!(scrubber.find("SYNTH-KEEP-4444", None).as_deref(), Some("ActiveKey"));
        assert!(!redactor.values_for("active-keep").is_empty());
    }

    #[test]
    fn delete_session_removes_session_schedules_and_reports_count() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = crate::storage::open(dir.path()).unwrap();
        let proj_path = dir.path().to_string_lossy().into_owned();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj_path]).unwrap();
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES('orig-cx','demo','Codex','2026-12-02T00:00:00.000Z')",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('orig-cx','thread-cx')", []).unwrap();
        db.execute(
            "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,target_session_id,enabled)
             VALUES('By thread','0 0 1 1 *','codex',?1,'hi','session','thread-cx',1)",
            [&proj_path],
        )
        .unwrap();
        let tabs = crate::tab_tools::Tokens::default();
        let deleted = delete_session_transactional(&mut db, &tabs, &proj_path, &["orig-cx"]).unwrap();
        assert!(deleted.ids.contains(&"orig-cx".to_owned()) && deleted.ids.contains(&"thread-cx".to_owned()));
        assert_eq!(deleted.removed_schedules, 1);
        let left: i64 = db.query_row("SELECT COUNT(*) FROM schedules WHERE kind='session'", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    /// ppm/154: a deleted chat's graded turns go with it, under its own id and its thread's; another chat's stay.
    #[test]
    fn delete_session_removes_its_run_outcomes() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = crate::storage::open(dir.path()).unwrap();
        let proj_path = dir.path().to_string_lossy().into_owned();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj_path]).unwrap();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('orig-cx','demo','Codex','2026-12-02T00:00:00.000Z')", []).unwrap();
        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('orig-cx','thread-cx')", []).unwrap();
        for session in ["orig-cx", "thread-cx", "other"] {
            let o = crate::learn::scorecard::Tally::new(1, "ws").finish(Some("t".into()), "done", 2);
            crate::learn::scorecard::insert(&db, session, "demo", "codex", &o).unwrap();
        }
        let tabs = crate::tab_tools::Tokens::default();
        delete_session_transactional(&mut db, &tabs, &proj_path, &["orig-cx"]).unwrap();
        let left: Vec<String> = db.prepare("SELECT session_id FROM run_outcomes").unwrap()
            .query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(left, vec!["other".to_owned()]);
    }

    #[test]
    fn delete_session_rolls_back_schedules_and_skips_side_effects_on_db_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = crate::storage::open(dir.path()).unwrap();
        let proj_path = dir.path().to_string_lossy().into_owned();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj_path]).unwrap();
        for (id, title) in [("ok-chat", "Healthy"), ("orig-fail", "Failing")] {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo',?2,'2026-12-02T00:00:00.000Z')",
                params![id, title],
            )
            .unwrap();
        }
        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('orig-fail','thread-fail')", []).unwrap();
        db.execute(
            "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,target_session_id,enabled)
             VALUES('Healthy sched','0 0 1 1 *','claude',?1,'ok','session','ok-chat',1)",
            [&proj_path],
        )
        .unwrap();
        db.execute(
            "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,target_session_id,enabled)
             VALUES('Failing sched','0 0 1 1 *','codex',?1,'stay','session','thread-fail',1)",
            [&proj_path],
        )
        .unwrap();

        // Fail right between `DELETE FROM schedules` and `DELETE FROM chat_sessions` for `orig-fail`.
        db.execute_batch(
            "CREATE TRIGGER fail_chat_delete BEFORE DELETE ON chat_sessions
             WHEN OLD.id = 'orig-fail'
             BEGIN
                 SELECT RAISE(ABORT, 'simulated chat delete failure');
             END;",
        )
        .unwrap();

        let tabs = crate::tab_tools::Tokens::default();
        let tok_ok = tabs.mint("ok-chat");
        let tok_orig = tabs.mint("orig-fail");
        let tok_thread = tabs.mint("thread-fail");

        // Single-chat transaction fails after schedule DELETE -> schedule + chat + tokens remain intact.
        let err = delete_session_transactional(&mut db, &tabs, &proj_path, &["thread-fail", "orig-fail"])
            .err()
            .expect("trigger must fail chat_sessions delete");
        assert!(err.1.contains("simulated chat delete failure"), "unexpected error: {}", err.1);
        let fail_scheds: i64 = db
            .query_row("SELECT COUNT(*) FROM schedules WHERE target_session_id='thread-fail'", [], |r| r.get(0))
            .unwrap();
        let fail_chats: i64 = db
            .query_row("SELECT COUNT(*) FROM chat_sessions WHERE id='orig-fail'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fail_scheds, 1, "schedule delete must roll back when chat_sessions delete fails");
        assert_eq!(fail_chats, 1, "chat row must still exist");
        assert_eq!(tabs.resolve(&tok_orig).as_deref(), Some("orig-fail"), "side effect must not run on rollback");
        assert_eq!(tabs.resolve(&tok_thread).as_deref(), Some("thread-fail"), "side effect must not run on rollback");

        // Bulk-style isolation: healthy chat commits and removes its schedule/token while failing chat stays rolled back.
        let ok_done = delete_session_transactional(&mut db, &tabs, &proj_path, &["ok-chat"]).unwrap();
        assert_eq!(ok_done.removed_schedules, 1);
        assert_eq!(tabs.resolve(&tok_ok), None);
        let ok_scheds: i64 = db
            .query_row("SELECT COUNT(*) FROM schedules WHERE target_session_id='ok-chat'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok_scheds, 0);

        // Once the trigger is gone, retrying the failing chat commits cleanly and applies side effects.
        db.execute_batch("DROP TRIGGER fail_chat_delete;").unwrap();
        let retry = delete_session_transactional(&mut db, &tabs, &proj_path, &["thread-fail", "orig-fail"]).unwrap();
        assert_eq!(retry.removed_schedules, 1);
        let total_scheds: i64 = db.query_row("SELECT COUNT(*) FROM schedules WHERE kind='session'", [], |r| r.get(0)).unwrap();
        assert_eq!(total_scheds, 0);
        assert_eq!(tabs.resolve(&tok_orig), None);
        assert_eq!(tabs.resolve(&tok_thread), None);
    }

    #[test]
    fn delete_session_removes_assistant_watches_for_both_roles_and_migrated_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = crate::storage::open(dir.path()).unwrap();
        let proj_path = dir.path().to_string_lossy().into_owned();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj_path]).unwrap();
        for id in ["orig-target", "asst-owner", "unrelated-a", "unrelated-t"] {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Chat','2026-12-02T00:00:00.000Z')",
                [id],
            )
            .unwrap();
        }
        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('orig-target','thread-target')", []).unwrap();
        for (wid, asst, target) in [
            ("w-by-orig", "asst-owner", "orig-target"),
            ("w-by-thread", "asst-owner", "thread-target"),
            ("w-as-asst", "orig-target", "unrelated-t"),
            ("w-keep", "unrelated-a", "unrelated-t"),
        ] {
            db.execute(
                "INSERT INTO assistant_watches(id,assistant_session_id,target_session_id,target_project,target_provider,created_at,expires_at,armed_running,status)
                 VALUES(?1,?2,?3,'demo','codex',100,200,1,'active')",
                params![wid, asst, target],
            )
            .unwrap();
        }

        let tabs = crate::tab_tools::Tokens::default();
        delete_session_transactional(&mut db, &tabs, &proj_path, &["thread-target"]).unwrap();
        let remaining: Vec<String> = {
            let mut st = db.prepare("SELECT id FROM assistant_watches ORDER BY id").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        assert_eq!(remaining, vec!["w-keep".to_owned()]);
    }
}

#[cfg(test)]
mod internal_door_tests {
    use super::*;

    /// The session-id routes see an internal chat (`chat::internal`) as `__internal__`'s, never the Assistant's: neither the
    /// Assistant's delete nor `/api/chat/sessions/read` reaches it.
    #[tokio::test]
    async fn session_routes_never_take_an_internal_chat_for_the_assistants() {
        let f = crate::chat::internal::fixture::new();
        {
            let db = f.db();
            for id in f.internal() {
                assert_eq!(row_id(&db, id).unwrap().map(|r| r.2).as_deref(), Some(crate::chat::internal::PROJECT));
            }
        }
        for id in f.internal() {
            for project in [crate::assistant::sessions::PROJECT, crate::chat::internal::PROJECT] {
                let out = remove(State(f.server.clone()), Path((project.into(), id.to_owned())), RawQuery(None)).await;
                assert_eq!(out.err().map(|e| e.0), Some(StatusCode::NOT_FOUND), "{project}");
            }
            assert!(crate::chat::internal::is_internal(&f.db(), id).unwrap(), "still there");
        }
        let body = Bytes::from(json!({"sessionIds": f.internal()}).to_string());
        let out = read_many(State(f.server.clone()), body).await.unwrap().0.to_string();
        for id in f.internal() {
            assert!(!out.contains(id), "{out}");
        }
    }
}

#[cfg(test)]
mod provider_door_tests {
    use super::*;

    fn db() -> (tempfile::TempDir, crate::storage::Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo','/tmp/demo',0)", []).unwrap();
        (dir, db)
    }

    fn chat(db: &Connection, id: &str, provider: &str) {
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,?,?,'2026-01-01T00:00:00Z')", [id, "demo", "t"]).unwrap();
        crate::schedules::providers::record_provider(db, id, provider).unwrap();
    }

    /// An Antigravity or Cursor chat is never "claude": by its row id and by the provider's own id alike (ppm/70).
    #[test]
    fn chat_provider_names_every_provider_by_row_or_by_its_own_id() {
        let (_d, db) = db();
        for p in ["claude", "codex", "antigravity", "cursor", "mock"] {
            chat(&db, &format!("row-{p}"), p);
            assert_eq!(chat_provider(&db, &format!("row-{p}")), Some(provider_named(p)), "{p}");
        }
        db.execute("UPDATE codex_sessions SET thread_id='thr-1' WHERE id='row-codex'", []).unwrap();
        db.execute("UPDATE antigravity_sessions SET acp_id='acp-1' WHERE id='row-antigravity'", []).unwrap();
        db.execute("UPDATE cursor_sessions SET cli_id='cur-1' WHERE id='row-cursor'", []).unwrap();
        assert_eq!(chat_provider(&db, "thr-1"), Some("codex"));
        assert_eq!(chat_provider(&db, "acp-1"), Some("antigravity"));
        assert_eq!(chat_provider(&db, "cur-1"), Some("cursor"));
        assert_eq!(chat_provider(&db, "nobody"), None);
    }

    /// `record_provider` writes what `row_provider` reads back, for every provider a chat can be created on.
    #[test]
    fn record_provider_round_trips_through_row_provider() {
        let (_d, db) = db();
        for p in ["claude", "codex", "antigravity", "cursor", "mock"] {
            chat(&db, &format!("rt-{p}"), p);
            assert_eq!(row_provider(&db, &format!("rt-{p}")), p);
        }
    }

    /// A manager chat is Claude's alone; an Antigravity chat is named as such, so the check can refuse it.
    #[test]
    fn manager_facts_report_the_real_provider() {
        let (_d, db) = db();
        chat(&db, "m-ag", "antigravity");
        chat(&db, "m-cl", "claude");
        assert_eq!(crate::assistant::managers::manager_chat_facts(&db, "m-ag").unwrap().unwrap().1, "antigravity");
        assert_eq!(crate::assistant::managers::manager_chat_facts(&db, "m-cl").unwrap().unwrap().1, "claude");
    }

    /// A provider name this build does not run is reported as recorded and dispatched as unknown, never as Claude;
    /// a database that cannot say is an error for `recorded_provider` and unknown for `row_provider`.
    #[test]
    fn an_unknown_provider_is_never_claude() {
        let (_d, db) = db();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('g1','demo','t','2026-01-01T00:00:00Z')", []).unwrap();
        db.execute("INSERT INTO other_chat_providers(id,provider) VALUES('g1','gemini')", []).unwrap();
        assert_eq!(recorded_provider(&db, "g1").unwrap(), "gemini");
        assert_eq!(row_provider(&db, "g1"), UNKNOWN_PROVIDER);
        assert_eq!(chat_provider(&db, "g1"), Some(UNKNOWN_PROVIDER));
        db.execute_batch("DROP TABLE other_chat_providers;").unwrap();
        assert!(recorded_provider(&db, "g1").is_err());
        assert_eq!(row_provider(&db, "g1"), UNKNOWN_PROVIDER);
    }

    /// The Assistant's digest ask names a Cursor sender as Cursor, not as Claude.
    #[test]
    fn digest_ask_blocks_name_a_cursor_sender() {
        let out = crate::assistant::forward_blocks::encode_digest_ask_blocks("hi", "s1", "cursor", "t", 0);
        assert!(out.contains("another AI (cursor, session s1)"), "{out}");
    }
}

#[cfg(test)]
mod deleted_event_tests {
    use super::*;
    use tokio::sync::broadcast::error::TryRecvError;

    /// A chat deleted through the list's route is named on `/ws/global`: a browser drops it even when it only knew the chat
    /// from its creation announcement, which a list re-sync alone would keep showing.
    #[tokio::test]
    async fn a_deleted_chat_is_announced_as_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let project_dir = dir.path().join("deleted-event-project");
        std::fs::create_dir_all(&project_dir).unwrap();
        {
            let db = s._db_anchor.lock().unwrap();
            db.execute("INSERT OR REPLACE INTO projects(name,path,sort_order) VALUES('gone-demo',?1,0)", [project_dir.to_string_lossy()]).unwrap();
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('c-gone','gone-demo','Helper','2026-12-27T00:00:00.000Z')", []).unwrap();
        }
        let mut rx = s.events.subscribe();
        let out = remove(State(s.clone()), Path(("gone-demo".into(), "c-gone".into())), RawQuery(None)).await;
        assert!(out.is_ok(), "the chat is deleted");
        let mut seen = false;
        loop {
            match rx.try_recv() {
                Ok(text) => {
                    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    seen |= v["type"] == "session:deleted" && v["sessionId"] == "c-gone" && v["projectName"] == "gone-demo";
                }
                Err(TryRecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
        assert!(seen, "the delete was announced as session:deleted");
    }
}