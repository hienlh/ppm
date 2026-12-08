//! `POST /chat/sessions/:id/fork`: a new chat that carries on from another, whole (no `messageId`) or up to one message.
//!
//! Without a message the fork is an empty chat that inherits the title. With one, the conversation up to that message is
//! copied into a new file under fresh record ids, as the reference's SDK does with its `forkSession`.
use super::{json_body, not_found};
use crate::api::{chat_project_path, db, Failure};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{name}/chat/sessions/{id}/fork", post(fork))
}

fn failed(status: StatusCode, message: impl Into<String>) -> Failure {
    Failure(status, message.into())
}

/// The prefix of a conversation up to the record named `message_id`, written under a new session id.
/// Records get new uuids and parents; a record's parent is its nearest kept ancestor.
fn fork_prefix(source: &std::path::Path, source_id: &str, project_path: &str, message_id: &str, new_id: &str, now: &str, title: Option<&str>) -> Result<String, String> {
    let text = std::fs::read_to_string(source).map_err(|_| format!("Session {source_id} not found in project directory for {project_path}"))?;
    let mut records: Vec<Map<String, Value>> = Vec::new();
    for line in text.lines() {
        let Ok(Value::Object(record)) = serde_json::from_str::<Value>(line) else { continue };
        if record.get("uuid").and_then(Value::as_str).is_none() || record.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        records.push(record);
    }
    if records.is_empty() {
        return Err(format!("Session {source_id} has no messages to fork"));
    }
    let uuid_of = |r: &Map<String, Value>| r.get("uuid").and_then(Value::as_str).unwrap_or("").to_string();
    let at = records
        .iter()
        .position(|r| uuid_of(r) == message_id)
        .ok_or_else(|| format!("Message {message_id} not found in session {source_id}"))?;
    records.truncate(at + 1);
    let kept: Vec<Map<String, Value>> = records.iter().filter(|r| r.get("type").and_then(Value::as_str) != Some("progress")).cloned().collect();
    if kept.is_empty() {
        return Err(format!("Session {source_id} has no messages to fork"));
    }
    let fresh: HashMap<String, String> = records.iter().map(|r| (uuid_of(r), uuid::Uuid::new_v4().to_string())).collect();
    let by_uuid: HashMap<String, &Map<String, Value>> = records.iter().map(|r| (uuid_of(r), r)).collect();
    let mut out = String::new();
    for (i, record) in kept.iter().enumerate() {
        let mut parent: Option<String> = None;
        let mut next = record.get("parentUuid").and_then(Value::as_str).map(str::to_string);
        let mut hops = 0;
        while let Some(id) = next {
            hops += 1;
            let Some(ancestor) = by_uuid.get(&id) else { break };
            if hops > records.len() {
                break;
            }
            if ancestor.get("type").and_then(Value::as_str) != Some("progress") {
                parent = fresh.get(&id).cloned();
                break;
            }
            next = ancestor.get("parentUuid").and_then(Value::as_str).map(str::to_string);
        }
        let mut copy = record.clone();
        copy.insert("uuid".into(), json!(fresh[&uuid_of(record)]));
        copy.insert("parentUuid".into(), parent.map_or(Value::Null, Value::String));
        copy.insert("sessionId".into(), json!(new_id));
        if i == kept.len() - 1 {
            copy.insert("timestamp".into(), json!(now));
        }
        copy.insert("forkedFrom".into(), json!({"sessionId": source_id, "messageUuid": uuid_of(record)}));
        out.push_str(&Value::Object(copy).to_string());
        out.push('\n');
    }
    // The fork's name, as the reference's SDK records it: the one given, else the opening prompt marked as a fork.
    let named = title.map(str::to_string).unwrap_or_else(|| {
        let first = kept.iter().find(|r| r.get("type").and_then(Value::as_str) == Some("user")).and_then(|r| r.get("message")).map(|m| &m["content"]);
        let text = match first {
            Some(Value::String(t)) => t.clone(),
            Some(Value::Array(blocks)) => blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join(" "),
            _ => String::new(),
        };
        format!("{} (fork)", text.split_whitespace().collect::<Vec<_>>().join(" "))
    });
    out.push_str(&json!({"type": "custom-title", "sessionId": new_id, "customTitle": named, "uuid": uuid::Uuid::new_v4().to_string(), "timestamp": now, "parentUuid": null}).to_string());
    out.push('\n');
    Ok(out)
}

/// A fork of a chat an extension bound keeps that binding, owner and closed mark included, so editing a message or forking
/// can never yield a chat more open than its source. Only a bindable row is a binding (a plain extension-created chat is
/// not), and the copy names the fork and the time it was made, as the reference's `copyExtensionSessionBinding` does.
fn carry_binding(c: &rusqlite::Connection, source: &str, fork: &str) -> rusqlite::Result<()> {
    let row: Option<(String, String, bool)> = c
        .query_row("SELECT owner,binding,closed FROM extension_sessions WHERE id=?1 AND bindable", [source], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((owner, binding, closed)) = row else { return Ok(()) };
    // A binding that does not read back is copied as it is: the fork is then as unreadable as its source, never more open.
    let binding = match serde_json::from_str::<Value>(&binding) {
        Ok(Value::Object(mut b)) => {
            b.insert("sessionId".into(), json!(fork));
            b.insert("updatedAt".into(), json!(jiff::Timestamp::now().to_string()));
            Value::Object(b).to_string()
        }
        _ => binding,
    };
    c.execute("INSERT OR REPLACE INTO extension_sessions(id,owner,bindable,binding,closed) VALUES(?1,?2,1,?3,?4)", rusqlite::params![fork, owner, binding, closed])?;
    Ok(())
}

/// Record the fork in the edit-version tree. Anchored on the divergent message's user ordinal (stable across forks): the
/// edited message is the first user message after the fork point, so its ordinal is the user messages up to and including
/// the fork point, plus one. All edits of one message share an identical prefix, so they are siblings under the one
/// original at that ordinal, not a chain. A plain fork is a thread of its own and must never collapse with its source.
fn record_fork_branch(server: &Server, c: &rusqlite::Connection, path: &str, source: &str, codex_source: Option<&str>, fork: &str, message: &str, is_edit: bool) -> Result<(), String> {
    // A Codex chat is read from its rollout and keyed in the tree by its thread id, the id its list row and history go by.
    let messages = match codex_source {
        Some(thread) => crate::chat::rollout::read(server, path, thread),
        None => crate::chat::history::transcript(server, path, source),
    }
    .map_err(|e| e.1)?;
    let source = codex_source.unwrap_or(source);
    let position = messages.iter().position(|m| m["sdkUuid"].as_str().or_else(|| m["id"].as_str()) == Some(message));
    let users_up_to_fork = position.map_or(0, |k| messages[..=k].iter().filter(|m| m["role"] == "user").count());
    let ordinal = users_up_to_fork as i64 + 1;
    let parent = crate::chat::branches::resolve_version_group(c, source, ordinal).map_err(|e| e.to_string())?.map_or_else(|| source.to_owned(), |g| g.ids[0].clone());
    let tx = c.unchecked_transaction().map_err(|e| e.to_string())?;
    crate::chat::branches::record_branch(&tx, fork, &parent, message, ordinal, if is_edit { "edit" } else { "fork" }).map_err(|e| e.to_string())?;
    if is_edit {
        // An edited version shows the group root's clean title: a provider names a fork "<title> (fork)", which would compound.
        let root_title: Option<String> = tx
            .query_row("SELECT title FROM session_titles WHERE session_id=?1", [&parent], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?
            .or_else(|| super::turns::session_file(path, &parent).ok().and_then(|f| crate::chat::history::claude_transcript_title(Some(path), &f)));
        if let Some(t) = root_title {
            tx.execute("INSERT INTO session_titles(session_id,title) VALUES (?1,?2) ON CONFLICT(session_id) DO UPDATE SET title=excluded.title", rusqlite::params![fork, t]).map_err(|e| e.to_string())?;
            tx.execute("UPDATE chat_sessions SET title=?1 WHERE id=?2 OR id IN (SELECT id FROM codex_sessions WHERE thread_id=?2)", rusqlite::params![t, fork]).map_err(|e| e.to_string())?;
        }
    }
    tx.commit().map_err(|e| e.to_string())
}

/// Codex has no "fork up to a message": `thread/fork` copies the whole thread, then `thread/rollback` drops the turns after
/// the anchor (one user message per turn). A throwaway app-server serves it; the source's thread is never touched, since the
/// rollback targets the copy. Answers the new thread's id.
async fn codex_fork_thread(cli: &std::ffi::OsStr, cwd: &std::path::Path, thread: &str, turns_to_keep: usize) -> Result<String, String> {
    let mut rpc = crate::codex::Client::open_with_cli(cli, cwd, None, None, None, None, None, None).await.map_err(|e| e.to_string())?;
    let result = async {
        let forked = rpc.request("thread/fork", json!({"threadId": thread, "cwd": cwd})).await.map_err(|e| e.to_string())?;
        // The reference's `extractThreadId` (`thread.id ?? threadId ?? id`, where only null and a missing field fall through)
        // followed by `if (!forkId) throw`: an empty id is refused before anything is rolled back or written.
        let id = forked["thread"]["id"].as_str().or_else(|| forked["threadId"].as_str()).or_else(|| forked["id"].as_str()).filter(|id| !id.is_empty()).ok_or("thread/fork returned no thread id")?.to_owned();
        let total = forked["thread"]["turns"].as_array().map_or(turns_to_keep, Vec::len);
        let drop = total.saturating_sub(turns_to_keep);
        if drop > 0 {
            rpc.request("thread/rollback", json!({"threadId": id, "numTurns": drop})).await.map_err(|e| e.to_string())?;
        }
        Ok::<String, String>(id)
    }
    .await;
    rpc.close().await;
    result
}

/// The Codex half of a fork at a message, before any row is written: the source's thread id and the id of its copy cut at
/// the anchor. A message that is not in the source's transcript is a 400, as is any refusal from Codex.
async fn fork_codex_thread(s: &Server, name: &str, source: &str, message: &str, cli: &std::ffi::OsStr) -> Result<(String, String), Failure> {
    let (server, home, project, source_id, anchor) = (s.clone(), s.home.clone(), name.to_owned(), source.to_owned(), message.to_owned());
    let (thread, keep, cwd) = db(s.clone(), move |c| {
        let cwd = chat_project_path(c, &home, &project)?;
        let thread: Option<String> = c
            .query_row(
                "SELECT c.thread_id FROM codex_sessions c JOIN chat_sessions s ON s.id=c.id WHERE coalesce(s.project,CASE WHEN s.id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END)=?1 AND (c.id=?2 OR c.thread_id=?2)",
                rusqlite::params![project, source_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let thread = thread.unwrap_or(source_id);
        let messages = crate::chat::rollout::read(&server, &cwd, &thread)?;
        let at = messages
            .iter()
            .position(|m| m["sdkUuid"].as_str().or_else(|| m["id"].as_str()) == Some(anchor.as_str()))
            .ok_or_else(|| failed(StatusCode::BAD_REQUEST, "Cannot fork at message: fork anchor message not found in transcript"))?;
        let keep = messages[..=at].iter().filter(|m| m["role"] == "user").count();
        Ok((thread, keep, cwd))
    })
    .await?;
    let fork = codex_fork_thread(cli, std::path::Path::new(&cwd), &thread, keep).await.map_err(|e| failed(StatusCode::BAD_REQUEST, format!("Cannot fork at message: {e}")))?;
    Ok((thread, fork))
}

/// TS `provider.forkAtMessage(sourceId, messageId, { title: inheritedTitle, dir: projectPath })` through the SDK host:
/// the new session's id. Whatever the SDK throws is TS's 400, `Cannot fork at message: <its message>`.
async fn fork_claude_session(s: &Server, name: &str, source: &str, message: &str) -> Result<String, Failure> {
    let (home, project, source_id) = (s.home.clone(), name.to_owned(), source.to_owned());
    let (path, inherited) = db(s.clone(), move |c| {
        let path = chat_project_path(c, &home, &project)?;
        let inherited: Option<String> = c.query_row("SELECT title FROM session_titles WHERE session_id=?1", [&source_id], |r| r.get(0)).optional()?;
        Ok((path, inherited))
    })
    .await?;
    let (source, message) = (source.to_owned(), message.to_owned());
    tokio::task::spawn_blocking(move || crate::chat::sdk_host::fork_session(&source, &message, inherited.as_deref(), &path))
        .await
        .map_err(|e| failed(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| {
            plog!(Warn, "chat", "[WARN] ", "forkAtMessage failed: {e}");
            failed(StatusCode::BAD_REQUEST, format!("Cannot fork at message: {e}"))
        })
}

async fn fork(State(s): State<Server>, Path((name, source)): Path<(String, String)>, RawQuery(raw): RawQuery, body: Bytes) -> Result<(StatusCode, Json<Value>), Failure> {
    let cli = crate::codex::cli::cli().unwrap_or_default();
    fork_with_cli(s, name, source, raw, body, &cli).await
}

async fn fork_with_cli(s: Server, name: String, source: String, raw: Option<String>, body: Bytes, cli: &std::ffi::OsStr) -> Result<(StatusCode, Json<Value>), Failure> {
    let q = super::query_first(raw.as_deref());
    let provider = q.get("providerId").cloned().unwrap_or_else(|| "claude".into());
    let is_edit = q.get("mode").is_some_and(|m| m == "edit");
    let message_id = json_body(&body).ok().and_then(|b| b["messageId"].as_str().filter(|m| !m.is_empty()).map(str::to_string));
    // TS asks the provider registry, so every provider a chat can run on is accepted here; only Claude and Codex fork at a message.
    let codex = match provider.as_str() {
        "claude" | "antigravity" | "cursor" | "mock" => false,
        "codex" => true,
        _ => return Err(not_found("Provider not found")),
    };
    // provider-lint: allow(TS chat.ts:659 `!provider.forkAtMessage`: only the Claude and Codex providers define forkAtMessage)
    if message_id.is_some() && !matches!(provider.as_str(), "claude" | "codex") {
        return Err(failed(StatusCode::BAD_REQUEST, "Provider does not support forking"));
    }
    let codex_fork = match (codex, message_id.as_deref()) {
        (true, Some(message)) => Some(fork_codex_thread(&s, &name, &source, message, cli).await?),
        _ => None,
    };
    // With the SDK host on, a Claude fork at a message is the SDK's `forkSession`, called as TS calls it.
    let claude_fork = match (codex, message_id.as_deref()) {
        (false, Some(message)) if crate::chat::sdk_host::enabled() => Some(fork_claude_session(&s, &name, &source, message).await?),
        _ => None,
    };
    let home = s.home.clone();
    let server = s.clone();
    let created = db(s.clone(), move |c| {
        let path = chat_project_path(c, &home, &name)?;
        let assistant = name == crate::assistant::sessions::PROJECT;
        // A Codex chat's title and design are kept under its thread id.
        let source_key = codex_fork.as_ref().map_or(source.as_str(), |(thread, _)| thread.as_str());
        let inherited: Option<String> = c.query_row("SELECT title FROM session_titles WHERE session_id=?1", [source_key], |r| r.get(0)).optional()?;
        let design: Option<String> = if assistant { None } else { c.query_row("SELECT design_slug FROM session_designs WHERE session_id=?1", [source_key], |r| r.get(0)).optional()? };
        let title = inherited.clone().unwrap_or_else(|| "Forked Chat".into());
        let now: String = c.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| r.get(0))?;
        // Every row of the fork, its title, design and binding, is written in one transaction: a failure anywhere (a binding
        // that cannot be copied, say) leaves no half-made chat behind, under the PPM row id or the Codex thread id. Only the
        // Claude transcript file lives outside the database, so it is removed when the transaction does not commit.
        let mut fork_file: Option<std::path::PathBuf> = None;
        let written = (|| -> Result<(String, String), Failure> {
            let tx = c.transaction()?;
            let (id, created_at) = if let Some((_, thread)) = &codex_fork {
                // The chat is PPM's row; the copy Codex made is its thread, and the thread id is what the chat goes by.
                let new_id = uuid::Uuid::new_v4().to_string();
                tx.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES (?1,nullif(?2,'__assistant__'),?3,?4)", rusqlite::params![new_id, name, title, now])?;
                tx.execute("INSERT INTO codex_sessions(id,thread_id) VALUES (?1,?2)", rusqlite::params![new_id, thread])?;
                if assistant {
                    tx.execute("INSERT OR IGNORE INTO assistant_sessions VALUES(?1,'codex',?2,?3)", rusqlite::params![new_id, title, now])?;
                }
                (thread.clone(), now.clone())
            } else if let Some(new_id) = &claude_fork {
                // The SDK wrote the fork beside its source; it goes again when the rows are not written.
                fork_file = super::turns::session_file(&path, new_id).ok();
                tx.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES (?1,nullif(?2,'__assistant__'),?3,?4)", rusqlite::params![new_id, name, title, now])?;
                if assistant {
                    tx.execute("INSERT OR IGNORE INTO assistant_sessions VALUES(?1,'claude',?2,?3)", rusqlite::params![new_id, title, now])?;
                }
                (new_id.clone(), now.clone())
            } else if let Some(message) = message_id.as_deref() {
                let new_id = uuid::Uuid::new_v4().to_string();
                let from = super::turns::session_file(&path, &source).map_err(|e| failed(StatusCode::BAD_REQUEST, format!("Cannot fork at message: {}", e.1)))?;
                let text = fork_prefix(&from, &source, &path, message, &new_id, &now, inherited.as_deref()).map_err(|e| failed(StatusCode::BAD_REQUEST, format!("Cannot fork at message: {e}")))?;
                let to = from.with_file_name(format!("{new_id}.jsonl"));
                std::fs::write(&to, text).map_err(|e| failed(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                fork_file = Some(to);
                tx.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES (?1,nullif(?2,'__assistant__'),?3,?4)", rusqlite::params![new_id, name, title, now])?;
                if assistant {
                    tx.execute("INSERT OR IGNORE INTO assistant_sessions VALUES(?1,'claude',?2,?3)", rusqlite::params![new_id, title, now])?;
                }
                (new_id, now.clone())
            } else if assistant {
                let new_id = uuid::Uuid::new_v4().to_string();
                tx.execute("INSERT INTO assistant_sessions VALUES(?1,?2,?3,?4)", rusqlite::params![new_id, provider, title, now])?;
                (new_id, now.clone())
            } else {
                crate::schedules::insert_provider_session(&tx, &name, &title, &provider)?
            };
            if let Some(t) = &inherited {
                tx.execute("INSERT INTO session_titles(session_id,title) VALUES (?1,?2) ON CONFLICT(session_id) DO UPDATE SET title=excluded.title", rusqlite::params![id, t])?;
            }
            if let Some(slug) = &design {
                tx.execute("INSERT OR REPLACE INTO session_designs(session_id,design_slug) VALUES (?1,?2)", rusqlite::params![id, slug])?;
            }
            // A fork of a chat an extension bound is bound too, or it is not made: never an ordinary chat where a bound one was meant.
            carry_binding(&tx, &source, &id).map_err(|e| failed(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            tx.commit()?;
            Ok((id, created_at))
        })();
        let (id, created_at) = match written {
            Ok(done) => done,
            Err(e) => {
                if let Some(file) = &fork_file {
                    let _ = std::fs::remove_file(file);
                }
                return Err(e);
            }
        };
        if let Some(message) = message_id.as_deref() {
            // Bookkeeping only: a failure here must not break the fork the user just performed.
            if let Err(e) = record_fork_branch(&server, c, &path, &source, codex_fork.as_ref().map(|(thread, _)| thread.as_str()), &id, message, is_edit) {
                log_warn!("chat", "recordBranch failed: {e}");
            }
        }
        let shown = if message_id.is_some() { now } else { created_at };
        Ok(json!({"id": id, "providerId": provider, "title": title, "projectName": name, "projectPath": path, "createdAt": shown, "forkedFrom": source}))
    })
    .await?;
    super::announce_list(&s, created["projectName"].as_str().unwrap_or(""), None);
    Ok((StatusCode::CREATED, crate::api::ok(created)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (tempfile::TempDir, rusqlite::Connection) {
        let tmp = tempfile::tempdir().unwrap();
        let c = crate::storage::open(tmp.path()).unwrap().detach();
        c.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo','/tmp/demo',0)", []).unwrap();
        for id in ["src", "fork"] {
            c.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','T','2026-12-03')", [id]).unwrap();
        }
        (tmp, c)
    }

    fn binding_of(c: &rusqlite::Connection, id: &str) -> Option<(String, bool, Value, bool)> {
        c.query_row("SELECT owner,bindable,binding,closed FROM extension_sessions WHERE id=?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, serde_json::from_str::<Value>(&r.get::<_, String>(2)?).unwrap(), r.get(3)?))
        })
        .optional()
        .unwrap()
    }

    #[test]
    fn a_fork_of_a_bound_chat_keeps_the_owner_the_binding_and_the_closed_mark_under_its_own_id() {
        let (_tmp, c) = db();
        let binding = json!({"sessionId":"src","extensionId":"ext-1","instructions":"stay in scope","toolsets":["a"],"toolPolicy":{"allow":[]},"updatedAt":"2020-01-01T00:00:00Z"});
        c.execute("INSERT INTO extension_sessions(id,owner,bindable,binding,closed) VALUES('src','ext-1',1,?1,1)", [binding.to_string()]).unwrap();
        carry_binding(&c, "src", "fork").unwrap();
        let (owner, bindable, copy, closed) = binding_of(&c, "fork").expect("the fork is bound");
        assert_eq!((owner.as_str(), bindable, closed), ("ext-1", true, true));
        assert_eq!(copy["sessionId"], "fork");
        assert_ne!(copy["updatedAt"], "2020-01-01T00:00:00Z");
        for key in ["extensionId", "instructions", "toolsets", "toolPolicy"] {
            assert_eq!(copy[key], binding[key], "{key}");
        }
        // the source is untouched
        assert_eq!(binding_of(&c, "src").unwrap().2, binding);
    }

    #[test]
    fn a_chat_that_is_not_a_binding_is_not_copied_and_an_unreadable_binding_is_copied_as_it_is() {
        let (_tmp, c) = db();
        carry_binding(&c, "src", "fork").unwrap();
        assert_eq!(binding_of(&c, "fork"), None);
        // created by an extension but never bindable: the reference copies only binding rows
        c.execute("INSERT INTO extension_sessions(id,owner,bindable,binding) VALUES('src','ext-1',0,'{}')", []).unwrap();
        carry_binding(&c, "src", "fork").unwrap();
        assert_eq!(binding_of(&c, "fork"), None);
        c.execute("UPDATE extension_sessions SET bindable=1, binding='not json' WHERE id='src'", []).unwrap();
        carry_binding(&c, "src", "fork").unwrap();
        let raw: String = c.query_row("SELECT binding FROM extension_sessions WHERE id='fork'", [], |r| r.get(0)).unwrap();
        assert_eq!(raw, "not json");
    }

    /// A stand-in for `codex app-server`: logs every frame it is sent and answers the three calls a fork makes.
    #[cfg(unix)]
    fn fake_codex(dir: &std::path::Path, turns: usize, mode: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("rpc.jsonl");
        let script = dir.join("fake-codex.py");
        std::fs::write(
            &script,
            format!(
                r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    with open({log:?}, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        print(json.dumps({{"id": mid, "result": {{}}}}), flush=True)
    elif method == "thread/fork":
        if {mode:?} == "refuse":
            print(json.dumps({{"id": mid, "error": {{"message": "thread is not rolled out yet"}}}}), flush=True)
        else:
            print(json.dumps({{"id": mid, "result": {{"thread": {{"id": "" if {mode:?} == "empty" else "thr-copy", "turns": [{{}}] * {turns}}}}}}}), flush=True)
    elif method == "thread/rollback":
        print(json.dumps({{"id": mid, "result": {{}}}}), flush=True)
"#,
                log = log.to_str().unwrap(),
                turns = turns,
                mode = mode,
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        (script, log)
    }

    #[cfg(unix)]
    fn frames(log: &std::path::Path) -> Vec<Value> {
        std::fs::read_to_string(log).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_codex_fork_copies_the_thread_then_rolls_back_the_turns_after_the_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        // five turns in the copy, the anchor is in the second: three are dropped, from the copy and not from the source
        let (cli, log) = fake_codex(dir.path(), 5, "ok");
        let id = codex_fork_thread(cli.as_os_str(), &cwd, "thr-source", 2).await.unwrap();
        assert_eq!(id, "thr-copy");
        let calls: Vec<Value> = frames(&log).into_iter().filter(|f| f["method"].as_str().is_some_and(|m| m.starts_with("thread/"))).collect();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!((calls[0]["method"].as_str(), calls[0]["params"]["threadId"].as_str()), (Some("thread/fork"), Some("thr-source")));
        assert_eq!((calls[1]["method"].as_str(), calls[1]["params"]["threadId"].as_str(), calls[1]["params"]["numTurns"].as_u64()), (Some("thread/rollback"), Some("thr-copy"), Some(3)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_codex_fork_at_the_last_turn_rolls_nothing_back_and_a_refusal_comes_back_as_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        let (cli, log) = fake_codex(dir.path(), 2, "ok");
        assert_eq!(codex_fork_thread(cli.as_os_str(), &cwd, "thr-source", 2).await.unwrap(), "thr-copy");
        assert!(frames(&log).iter().all(|f| f["method"] != "thread/rollback"));
        let refused = tempfile::tempdir().unwrap();
        let (cli, log) = fake_codex(refused.path(), 2, "refuse");
        let err = codex_fork_thread(cli.as_os_str(), &cwd, "thr-source", 1).await.unwrap_err();
        assert_eq!(err, "thread is not rolled out yet");
        assert!(frames(&log).iter().all(|f| f["method"] != "thread/rollback"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_empty_thread_id_from_codex_is_refused_before_anything_is_rolled_back() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        // five turns in the copy and one to keep: a rollback would follow if the id were accepted
        let (cli, log) = fake_codex(dir.path(), 5, "empty");
        let err = codex_fork_thread(cli.as_os_str(), &cwd, "thr-source", 1).await.unwrap_err();
        assert_eq!(err, "thread/fork returned no thread id");
        assert!(frames(&log).iter().all(|f| f["method"] != "thread/rollback"));
    }

    /// A Codex chat with a rollout on disk, in a registered project or in the Assistant's, and a fake Codex to fork it.
    #[cfg(unix)]
    struct CodexChat {
        home: std::path::PathBuf,
        server: Server,
        thread: &'static str,
        anchor: String,
        cli: std::path::PathBuf,
        log: std::path::PathBuf,
        name: &'static str,
    }

    #[cfg(unix)]
    const THREAD: &str = "11111111-1111-4111-8111-111111111111";

    #[cfg(unix)]
    fn codex_chat(tmp: &std::path::Path, assistant: bool, mode: &str) -> CodexChat {
        let home = tmp.join("ppm-home");
        let proj = tmp.join("demo");
        std::fs::create_dir_all(&proj).unwrap();
        let server = crate::test_server(&home);
        let c = crate::storage::open(&home).unwrap();
        let name = if assistant { crate::assistant::sessions::PROJECT } else { "demo" };
        c.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy().as_ref()]).unwrap();
        // the PPM row ('ppm-src') and the thread Codex knows the chat by are different ids
        c.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('ppm-src',nullif(?1,'__assistant__'),'Codex chat','2026-12-03')", [name]).unwrap();
        c.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('ppm-src',?1)", [THREAD]).unwrap();
        if assistant {
            c.execute("INSERT INTO assistant_sessions VALUES('ppm-src','codex','Codex chat','2026-12-03')", []).unwrap();
        }
        let cwd = crate::api::chat_project_path(&c, &home, name).unwrap();
        let sessions = home.join("codex-accounts/acct1/sessions/2026");
        std::fs::create_dir_all(&sessions).unwrap();
        // The account's home is searched because the account is registered (`codexSessionsDirs` lists the accounts PPM knows).
        let account = json!({"id": "acct1", "home": home.join("codex-accounts/acct1")});
        c.execute("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('codex','acct1',?1,'')", [account.to_string()]).unwrap();
        let event = |kind: &str, extra: Value| {
            let mut payload = json!({ "type": kind });
            payload.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            json!({"type": "event_msg", "payload": payload}).to_string()
        };
        let rollout = [
            json!({"type": "session_meta", "payload": {"id": THREAD, "cwd": cwd}}).to_string(),
            event("task_started", json!({"turn_id": "t1"})),
            event("user_message", json!({"message": "first question"})),
            event("agent_message", json!({"message": "first answer"})),
            event("task_complete", json!({})),
            event("task_started", json!({"turn_id": "t2"})),
            event("user_message", json!({"message": "second question"})),
            event("agent_message", json!({"message": "second answer"})),
            event("task_complete", json!({})),
        ];
        std::fs::write(sessions.join(format!("rollout-2026-{THREAD}.jsonl")), rollout.join("\n") + "\n").unwrap();
        let messages = crate::chat::rollout::read(&server, &cwd, THREAD).unwrap();
        assert_eq!(messages.iter().map(|m| m["role"].as_str().unwrap()).collect::<Vec<_>>(), ["user", "assistant", "user", "assistant"]);
        let anchor = messages[1]["id"].as_str().unwrap().to_owned();
        let (cli, log) = fake_codex(tmp, 2, mode);
        CodexChat { home, server, thread: THREAD, anchor, cli, log, name }
    }

    #[cfg(unix)]
    impl CodexChat {
        async fn fork(&self, message: &str) -> Result<(StatusCode, Json<Value>), Failure> {
            fork_with_cli(
                self.server.clone(),
                self.name.into(),
                "ppm-src".into(),
                Some("providerId=codex&mode=edit".into()),
                Bytes::from(json!({"messageId": message}).to_string()),
                self.cli.as_os_str(),
            )
            .await
        }
        fn db(&self) -> rusqlite::Connection {
            crate::storage::open(&self.home).unwrap().detach()
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn forking_a_codex_chat_at_a_message_makes_its_thread_a_chat_and_records_the_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let chat = codex_chat(tmp.path(), false, "ok");

        // an anchor that is not in the transcript is a 400 and Codex is never asked
        let missing = chat.fork("rollout-99").await.unwrap_err();
        assert_eq!((missing.0, missing.1.as_str()), (StatusCode::BAD_REQUEST, "Cannot fork at message: fork anchor message not found in transcript"));
        assert!(frames(&chat.log).is_empty());

        // an edit at the first answer keeps one turn of two: the copy is rolled back by one
        let (status, body) = chat.fork(&chat.anchor).await.unwrap();
        assert_eq!(status, StatusCode::CREATED);
        let data = &body.0["data"];
        assert_eq!((data["id"].as_str(), data["providerId"].as_str(), data["forkedFrom"].as_str()), (Some("thr-copy"), Some("codex"), Some("ppm-src")));
        let calls: Vec<Value> = frames(&chat.log).into_iter().filter(|f| f["method"].as_str().is_some_and(|m| m.starts_with("thread/"))).collect();
        assert_eq!((calls[0]["method"].as_str(), calls[0]["params"]["threadId"].as_str()), (Some("thread/fork"), Some(chat.thread)));
        assert_eq!((calls[1]["method"].as_str(), calls[1]["params"]["numTurns"].as_u64()), (Some("thread/rollback"), Some(1)));

        let c = chat.db();
        // the copy's thread is a chat of the project, found by the id the list and history go by
        let row: (String, Option<String>) = c
            .query_row("SELECT s.project, c.thread_id FROM codex_sessions c JOIN chat_sessions s ON s.id=c.id WHERE c.thread_id='thr-copy'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(row, ("demo".into(), Some("thr-copy".into())));
        // the edit is in the tree under the source's thread, at the second user message
        let branch = crate::chat::branches::branch_row(&c, "thr-copy").unwrap().unwrap();
        assert_eq!((branch.parent.as_str(), branch.fork_ordinal, branch.kind.as_deref(), branch.root_id.as_deref()), (chat.thread, Some(2), Some("edit"), Some(chat.thread)));
        let map = crate::chat::branches::resolve_version_map(&c, chat.thread).unwrap();
        assert_eq!(map, json!({"2": {"ids": [chat.thread, "thr-copy"], "currentIndex": 0}}));
    }

    /// Every table a fork writes, as (table, rows) counted whatever their keys, so an orphan under any id shows.
    #[cfg(unix)]
    fn fork_tables(c: &rusqlite::Connection) -> Vec<(String, i64)> {
        ["chat_sessions", "codex_sessions", "assistant_sessions", "session_titles", "session_designs", "extension_sessions", "chat_branches"]
            .iter()
            .map(|t| (t.to_string(), c.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0)).unwrap()))
            .collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_binding_that_cannot_be_copied_leaves_no_row_of_the_codex_fork_in_any_table() {
        for assistant in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let chat = codex_chat(tmp.path(), assistant, "ok");
            {
                let c = chat.db();
                // the source's own title and design (kept under its thread id), and a binding row to be copied
                c.execute("INSERT INTO session_titles(session_id,title) VALUES(?1,'Source title')", [chat.thread]).unwrap();
                if !assistant {
                    c.execute("INSERT INTO session_designs(session_id,design_slug) VALUES(?1,'a-design')", [chat.thread]).unwrap();
                }
                c.execute("INSERT INTO extension_sessions(id,owner,bindable,binding) VALUES('ppm-src','ext-1',1,'{}')", []).unwrap();
            }
            let before = fork_tables(&chat.db());
            // the copy fails after the chat, the title and the design were written
            chat.db().execute_batch("CREATE TRIGGER no_binding_copy BEFORE INSERT ON extension_sessions BEGIN SELECT RAISE(ABORT,'injected binding failure'); END;").unwrap();
            let err = chat.fork(&chat.anchor).await.unwrap_err();
            assert_eq!((err.0, err.1.contains("injected binding failure")), (StatusCode::INTERNAL_SERVER_ERROR, true), "assistant={assistant}: {}", err.1);
            // Codex was asked, so the failure is the binding's and not an earlier refusal
            assert!(frames(&chat.log).iter().any(|f| f["method"] == "thread/fork"));
            assert_eq!(fork_tables(&chat.db()), before, "assistant={assistant}");
            let c = chat.db();
            for (table, key) in [("chat_sessions", "id"), ("codex_sessions", "thread_id"), ("session_titles", "session_id"), ("session_designs", "session_id")] {
                let n: i64 = c.query_row(&format!("SELECT count(*) FROM {table} WHERE {key}='thr-copy'"), [], |r| r.get(0)).unwrap();
                assert_eq!(n, 0, "{table} assistant={assistant}");
            }
        }
    }
}
