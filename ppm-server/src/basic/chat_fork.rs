//! `POST /chat/sessions/:id/fork`: a new chat that carries on from another, whole (no `messageId`) or up to one message.
//!
//! Without a message the fork is an empty chat that inherits the title. With one, the conversation up to that message is
//! copied into a new file under fresh record ids, as the reference's SDK does with its `forkSession`.
use super::{json_body, not_found};
use crate::api::{chat_project_path, db, Failure};
use crate::vault::redactor::{redact_jsonl_file, RedactOutcome};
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

/// Where a Codex chat is cut: its thread, the rollout holding it and the turn of the message the fork keeps last.
struct CodexCut {
    thread: String,
    rollout: std::path::PathBuf,
    turn: String,
}

/// The id of the turn a rollout line opens.
fn opened_turn(line: &[u8]) -> Option<String> {
    const MARK: &[u8] = b"\"task_started\"";
    if !line.windows(MARK.len()).any(|w| w == MARK) {
        return None;
    }
    let rec: Value = serde_json::from_slice(line).ok()?;
    let p = &rec["payload"];
    (rec["type"] == "event_msg" && p["type"] == "task_started").then(|| p["turn_id"].as_str().map(str::to_owned)).flatten()
}

/// The chat up to the end of `cut.turn`, written as a rollout of its own beside its source: a header naming the new thread,
/// then the source's records byte for byte. Codex's own `thread/fork` is not asked: a current one answers with two lines
/// that point into the source's file (`history_base`), which no reader here follows and which cannot be resumed under
/// another account, and `thread/rollback`, which the reference cuts the copy with, is gone (measured on codex 0.177.3).
/// `secrets` are the vault values the source may still hold: its redaction rewrites the source's file only.
fn fork_rollout(cut: &CodexCut, new_id: &str, now: &str, secrets: &[(String, String)], protected: &crate::protected::Protected) -> Result<std::path::PathBuf, String> {
    use std::io::{BufRead, BufReader, BufWriter, Read, Write};
    let io = |e: std::io::Error| format!("the chat's transcript could not be copied: {e}");
    let file = crate::platform::open_regular_nofollow(&cut.rollout).map_err(io)?;
    let meta = file.metadata().map_err(io)?;
    if !meta.is_file() || protected.refuses(&meta).unwrap_or(true) {
        return Err("the chat's transcript is not a file PPM may read".into());
    }
    let mut source = BufReader::new(file.take(meta.len()));
    let mut line = Vec::new();
    source.read_until(b'\n', &mut line).map_err(io)?;
    let mut header: Value = serde_json::from_slice(&line).unwrap_or_default();
    if header["type"] != "session_meta" || header["payload"]["id"] != cut.thread.as_str() {
        return Err("the chat's transcript does not begin with its own header".into());
    }
    if header["payload"]["parent_thread_id"].as_str().is_some_and(|p| !p.is_empty()) {
        return Err("this is a subagent's transcript, not a chat's".into());
    }
    if !header["payload"]["history_base"].is_null() {
        return Err("this chat was forked outside PPM, and its earlier messages are in another chat's transcript".into());
    }
    header["timestamp"] = json!(now);
    for (key, value) in [("id", new_id), ("session_id", new_id), ("forked_from_id", &cut.thread), ("timestamp", now)] {
        header["payload"][key] = json!(value);
    }
    let dir = cut.rollout.parent().ok_or("the chat's transcript has no folder")?;
    let mut copy = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
    let mut out = BufWriter::new(copy.as_file_mut());
    writeln!(out, "{header}").map_err(io)?;
    let mut kept = false;
    loop {
        line.clear();
        // A record still being written is not one yet.
        if source.read_until(b'\n', &mut line).map_err(io)? == 0 || line.last() != Some(&b'\n') {
            break;
        }
        if let Some(turn) = opened_turn(&line) {
            if kept && turn != cut.turn {
                break;
            }
            kept |= turn == cut.turn;
        }
        out.write_all(&line).map_err(io)?;
    }
    if !kept {
        return Err("that message is not in a turn the transcript marks; pick another message".into());
    }
    out.flush().map_err(io)?;
    drop(out);
    if !matches!(redact_jsonl_file(copy.path(), secrets), RedactOutcome::Changed | RedactOutcome::Clean) {
        return Err("a vault value in the chat's transcript could not be hidden in the copy".into());
    }
    let stamp: String = now.chars().take(19).map(|c| if c == ':' { '-' } else { c }).collect();
    let to = dir.join(format!("rollout-{stamp}-{new_id}.jsonl"));
    copy.persist_noclobber(&to).map_err(|e| io(e.error))?;
    Ok(to)
}

/// Where the Codex half of a fork cuts, before anything is written. A message that is not in the source's transcript is a
/// 400, and so is one Codex could not end a turn at: its turn still runs, or a later message was typed into that turn.
async fn codex_cut(s: &Server, name: &str, source: &str, message: &str) -> Result<CodexCut, Failure> {
    let (server, home, project, source_id, anchor) = (s.clone(), s.home.clone(), name.to_owned(), source.to_owned(), message.to_owned());
    db(s.clone(), move |c| {
        let refused = |why: &str| failed(StatusCode::BAD_REQUEST, format!("Cannot fork at message: {why}"));
        let cwd = chat_project_path(c, &home, &project)?;
        let thread: Option<String> = c
            .query_row(
                "SELECT c.thread_id FROM codex_sessions c JOIN chat_sessions s ON s.id=c.id WHERE coalesce(s.project,CASE WHEN s.id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END)=?1 AND (c.id=?2 OR c.thread_id=?2)",
                rusqlite::params![project, source_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let thread = thread.unwrap_or_else(|| source_id.clone());
        let (messages, rollout) = crate::chat::rollout::read_located(&server, &cwd, &thread)?;
        let at = messages
            .iter()
            .position(|m| m["sdkUuid"].as_str().or_else(|| m["id"].as_str()) == Some(anchor.as_str()))
            .ok_or_else(|| refused("fork anchor message not found in transcript"))?;
        let turn = messages[at]["turnId"].as_str().filter(|t| !t.is_empty()).ok_or_else(|| refused("that message belongs to no turn; pick another message"))?.to_owned();
        let after = &messages[at + 1..];
        if after.iter().any(|m| m["role"] == "user" && m["turnId"] == turn.as_str()) {
            return Err(refused("a later message was sent while that turn was still running, and a Codex chat can only be cut between turns; pick a message of another turn"));
        }
        let newest = after.iter().all(|m| m["turnId"].as_str().is_none_or(|t| t == turn));
        if newest && [&source_id, &thread].iter().any(|id| server.chats.live(&project, id).is_some_and(|l| l.running)) {
            return Err(refused("that turn is still running; wait for it to end, or stop it"));
        }
        let rollout = rollout.ok_or_else(|| refused("the chat's transcript was not found"))?;
        Ok(CodexCut { thread, rollout, turn })
    })
    .await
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
        (true, Some(message)) => Some(codex_cut(&s, &name, &source, message).await?),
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
        let source_key = codex_fork.as_ref().map_or(source.as_str(), |cut| cut.thread.as_str());
        let inherited: Option<String> = c.query_row("SELECT title FROM session_titles WHERE session_id=?1", [source_key], |r| r.get(0)).optional()?;
        let design: Option<String> = if assistant { None } else { c.query_row("SELECT design_slug FROM session_designs WHERE session_id=?1", [source_key], |r| r.get(0)).optional()? };
        let title = inherited.clone().unwrap_or_else(|| "Forked Chat".into());
        let now: String = c.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| r.get(0))?;
        // Every row of the fork, its title, design and binding, is written in one transaction: a failure anywhere (a binding
        // that cannot be copied, say) leaves no half-made chat behind, under the PPM row id or the Codex thread id. Only the
        // transcript file lives outside the database, so it is removed when the transaction does not commit.
        let mut fork_file: Option<std::path::PathBuf> = None;
        let written = (|| -> Result<(String, String), Failure> {
            // Copied before the first row, so a long chat does not hold the database while it is written.
            let mut copied: Option<String> = None;
            if let Some(cut) = &codex_fork {
                let thread = uuid::Uuid::new_v4().to_string();
                let secrets = [server.vault.redactor.values_for(&cut.thread), server.vault.redactor.values_for(&source)].concat();
                fork_file = Some(fork_rollout(cut, &thread, &now, &secrets, &server.protected).map_err(|e| failed(StatusCode::BAD_REQUEST, format!("Cannot fork at message: {e}")))?);
                copied = Some(thread);
            }
            let tx = c.transaction()?;
            let (id, created_at) = if let Some(thread) = copied {
                // The chat is PPM's row; the copy is its thread, and the thread id is what the chat goes by.
                let new_id = uuid::Uuid::new_v4().to_string();
                tx.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES (?1,nullif(?2,'__assistant__'),?3,?4)", rusqlite::params![new_id, name, title, now])?;
                tx.execute("INSERT INTO codex_sessions(id,thread_id) VALUES (?1,?2)", rusqlite::params![new_id, thread])?;
                if assistant {
                    tx.execute("INSERT OR IGNORE INTO assistant_sessions VALUES(?1,'codex',?2,?3)", rusqlite::params![new_id, title, now])?;
                }
                (thread, now.clone())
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
            if let Err(e) = record_fork_branch(&server, c, &path, &source, codex_fork.as_ref().map(|cut| cut.thread.as_str()), &id, message, is_edit) {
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

    /// A Codex chat with a rollout on disk, in a registered project or in the Assistant's.
    struct CodexChat {
        home: std::path::PathBuf,
        server: Server,
        thread: &'static str,
        cwd: String,
        messages: Vec<Value>,
        source: std::path::PathBuf,
        sessions: std::path::PathBuf,
        name: &'static str,
    }

    const THREAD: &str = "11111111-1111-4111-8111-111111111111";

    fn event(kind: &str, extra: Value) -> Value {
        let mut payload = json!({ "type": kind });
        payload.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        json!({"type": "event_msg", "payload": payload})
    }

    /// A turn as Codex writes it: opened under its id, `asked`, answered, and closed unless it was cut.
    fn turn(id: &str, asked: &str, closed: bool) -> Vec<Value> {
        let mut out = vec![event("task_started", json!({"turn_id": id})), event("user_message", json!({"message": asked})), event("agent_message", json!({"message": format!("answer to {asked}")}))];
        if closed {
            out.push(event("task_complete", json!({"turn_id": id})));
        }
        out
    }

    fn lines(records: &[Value]) -> String {
        records.iter().map(|r| format!("{r}\n")).collect()
    }

    /// A chat whose transcript is a header and `records`.
    fn codex_chat(tmp: &std::path::Path, assistant: bool, records: &[Value]) -> CodexChat {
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
        let source = sessions.join(format!("rollout-2026-{THREAD}.jsonl"));
        std::fs::write(&source, lines(&[json!({"type": "session_meta", "payload": {"id": THREAD, "cwd": cwd}})]) + &lines(records)).unwrap();
        let messages = crate::chat::rollout::read(&server, &cwd, THREAD).unwrap();
        CodexChat { home, server, thread: THREAD, cwd, messages, source, sessions, name }
    }

    impl CodexChat {
        async fn fork(&self, message: &str) -> Result<(StatusCode, Json<Value>), Failure> {
            let path = Path((self.name.to_owned(), "ppm-src".to_owned()));
            super::fork(State(self.server.clone()), path, RawQuery(Some("providerId=codex&mode=edit".into())), Bytes::from(json!({"messageId": message}).to_string())).await
        }
        /// Forks at the last message whose text holds `text`: the new chat's id.
        async fn fork_at(&self, text: &str) -> Result<String, String> {
            let at = self.messages.iter().rfind(|m| m["content"].as_str().is_some_and(|c| c.contains(text))).expect("the message is shown");
            self.fork(at["id"].as_str().unwrap()).await.map(|(_, body)| body.0["data"]["id"].as_str().unwrap().to_owned()).map_err(|e| {
                assert_eq!(e.0, StatusCode::BAD_REQUEST, "{}", e.1);
                e.1
            })
        }
        fn transcripts(&self) -> usize {
            std::fs::read_dir(&self.sessions).unwrap().count()
        }
        /// What the chat's history shows.
        fn shown(&self, thread: &str) -> Vec<String> {
            crate::chat::rollout::read(&self.server, &self.cwd, thread).unwrap().iter().map(|m| m["content"].as_str().unwrap_or("").to_owned()).collect()
        }
        fn db(&self) -> rusqlite::Connection {
            crate::storage::open(&self.home).unwrap().detach()
        }
    }

    #[tokio::test]
    async fn forking_a_codex_chat_at_a_message_makes_its_thread_a_chat_and_records_the_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let chat = codex_chat(tmp.path(), false, &[turn("t1", "first", true), turn("t2", "second", true)].concat());
        let before = std::fs::read(&chat.source).unwrap();

        // an anchor that is not in the transcript is a 400, and nothing is written
        let missing = chat.fork("rollout-99").await.unwrap_err();
        assert_eq!((missing.0, missing.1.as_str()), (StatusCode::BAD_REQUEST, "Cannot fork at message: fork anchor message not found in transcript"));
        assert_eq!(chat.transcripts(), 1);

        // an edit of the second question keeps the first turn, shown at once, beside a source nothing touched
        let (status, body) = chat.fork(chat.messages[1]["id"].as_str().unwrap()).await.unwrap();
        assert_eq!(status, StatusCode::CREATED);
        let data = &body.0["data"];
        assert_eq!((data["providerId"].as_str(), data["forkedFrom"].as_str()), (Some("codex"), Some("ppm-src")));
        let fork = data["id"].as_str().unwrap();
        assert_eq!(chat.shown(fork), ["first", "answer to first"]);
        assert_eq!(chat.shown(chat.thread), ["first", "answer to first", "second", "answer to second"]);
        assert_eq!(std::fs::read(&chat.source).unwrap(), before);

        let c = chat.db();
        // the copy's thread is a chat of the project, found by the id the list and history go by
        let row: String = c.query_row("SELECT s.project FROM codex_sessions c JOIN chat_sessions s ON s.id=c.id WHERE c.thread_id=?1", [fork], |r| r.get(0)).unwrap();
        assert_eq!(row, "demo");
        // the edit is in the tree under the source's thread, at the second user message
        let branch = crate::chat::branches::branch_row(&c, fork).unwrap().unwrap();
        assert_eq!((branch.parent.as_str(), branch.fork_ordinal, branch.kind.as_deref(), branch.root_id.as_deref()), (chat.thread, Some(2), Some("edit"), Some(chat.thread)));
        let map = crate::chat::branches::resolve_version_map(&c, chat.thread).unwrap();
        assert_eq!(map, json!({"2": {"ids": [chat.thread, fork], "currentIndex": 0}}));
    }

    /// A turn PPM's restart or a crash cut has no end in the transcript, ever. It is over all the same unless it runs now.
    #[tokio::test]
    async fn a_codex_chat_forks_at_a_turn_that_was_cut_and_not_at_one_that_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let chat = codex_chat(tmp.path(), false, &[turn("t1", "first", false), turn("t2", "second", false)].concat());
        for (at, kept) in [("answer to first", 2), ("answer to second", 4)] {
            let fork = chat.fork_at(at).await.unwrap();
            assert_eq!(chat.shown(&fork).len(), kept, "{at}");
        }
        // The tab knows the chat by either id.
        for id in ["ppm-src", THREAD] {
            let (_commands, state) = chat.server.chats.insert_test_handle(&chat.server, chat.name, tmp.path().join("demo"), id, "streaming");
            let files = chat.transcripts();
            assert_eq!(chat.fork_at("answer to second").await.unwrap_err(), "Cannot fork at message: that turn is still running; wait for it to end, or stop it");
            assert_eq!(chat.transcripts(), files);
            assert_eq!(chat.shown(&chat.fork_at("answer to first").await.unwrap()).len(), 2, "an earlier turn is over");
            state.lock().unwrap()["phase"] = json!("idle");
        }
    }

    /// Codex cuts between turns only. A message no turn boundary follows is refused, and nothing is written.
    #[tokio::test]
    async fn a_codex_chat_is_not_forked_inside_a_turn_or_at_a_message_of_no_turn() {
        let tmp = tempfile::tempdir().unwrap();
        let steered = [vec![event("task_started", json!({"turn_id": "t2"})), event("user_message", json!({"message": "do it"})), event("agent_message", json!({"message": "doing"}))], vec![event("user_message", json!({"message": "and that"})), event("agent_message", json!({"message": "did both"})), event("task_complete", json!({"turn_id": "t2"}))]].concat();
        let chat = codex_chat(tmp.path(), false, &[turn("t1", "first", true), steered, turn("t3", "third", true)].concat());
        for at in ["do it", "doing"] {
            let why = chat.fork_at(at).await.unwrap_err();
            assert!(why.contains("a later message was sent while that turn was still running"), "{at}: {why}");
        }
        assert_eq!(chat.transcripts(), 1);
        let fork = chat.fork_at("did both").await.unwrap();
        assert_eq!(chat.shown(&fork).last().unwrap(), "did both");

        let tmp = tempfile::tempdir().unwrap();
        // A transcript of an old Codex, which opened its turns under no id.
        let chat = codex_chat(tmp.path(), false, &[event("user_message", json!({"message": "old"})), event("agent_message", json!({"message": "old answer"}))]);
        let why = chat.fork_at("old answer").await.unwrap_err();
        assert!(why.contains("pick another message"), "{why}");
        assert_eq!((chat.transcripts(), fork_tables(&chat.db())[0].1), (1, 1));
    }

    fn cut(dir: &std::path::Path, header: Value, rest: &str, turn: &str) -> CodexCut {
        let rollout = dir.join("rollout-source.jsonl");
        std::fs::write(&rollout, format!("{}\n{rest}", json!({"timestamp": "2026-01-01T00:00:00Z", "type": "session_meta", "payload": header}))).unwrap();
        CodexCut { thread: THREAD.into(), rollout, turn: turn.into() }
    }

    fn copy(cut: &CodexCut, secrets: &[(String, String)]) -> Result<String, String> {
        let ppm = tempfile::tempdir().unwrap();
        let protected = crate::protected::Protected::new(ppm.path(), ppm.path()).unwrap();
        let to = fork_rollout(cut, "new-id", "2026-12-24T01:02:03.456Z", secrets, &protected)?;
        assert_eq!(to.file_name().unwrap(), "rollout-2026-12-24T01-02-03-new-id.jsonl");
        Ok(std::fs::read_to_string(to).unwrap())
    }

    #[test]
    fn a_codex_copy_is_the_source_word_for_word_under_a_header_of_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        // Text that looks like the start of a turn, in a tool's output and in a record that is no event.
        let lookalikes = lines(&[
            json!({"type": "response_item", "payload": {"type": "function_call_output", "output": event("task_started", json!({"turn_id": "t9"})).to_string()}}),
            json!({"type": "response_item", "payload": {"type": "task_started", "turn_id": "t9"}}),
            event("agent_message", json!({"message": "x", "note": {"type": "task_started", "turn_id": "t9"}})),
        ]);
        // Spacing and a field order no serializer would write, and the same turn opened again.
        let kept = format!("{}{lookalikes}{{ \"zeta\" : 1, \"type\":\"other\" }}\n{}", lines(&turn("t1", "first", true)), lines(&turn("t1", "again", true)));
        let rest = format!("{kept}{}", lines(&turn("t2", "second", true)));
        let cut = cut(tmp.path(), json!({"id": THREAD, "session_id": THREAD, "timestamp": "2026-01-01T00:00:00Z", "cwd": "/w", "a_field_ppm_does_not_know": {"k": [1]}}), &rest, "t1");
        let copy = copy(&cut, &[]).unwrap();
        let (header, body) = copy.split_once('\n').unwrap();
        assert_eq!(body, kept);
        assert_eq!(
            serde_json::from_str::<Value>(header).unwrap(),
            json!({"timestamp": "2026-12-24T01:02:03.456Z", "type": "session_meta", "payload": {"id": "new-id", "session_id": "new-id", "forked_from_id": THREAD,
                "timestamp": "2026-12-24T01:02:03.456Z", "cwd": "/w", "a_field_ppm_does_not_know": {"k": [1]}}})
        );
    }

    /// The source may be written to while it is copied: what ends without its newline is not a record yet.
    #[test]
    fn a_codex_copy_ends_at_the_last_whole_record() {
        let tmp = tempfile::tempdir().unwrap();
        let whole = lines(&turn("t1", "first", false));
        let cut = cut(tmp.path(), json!({"id": THREAD}), &format!("{whole}{{\"type\":\"event_msg\",\"payl"), "t1");
        assert_eq!(copy(&cut, &[]).unwrap().split_once('\n').unwrap().1, whole);
    }

    /// A vault value the source has yet to lose is not in the copy, whose file no later redaction would reach.
    #[test]
    fn a_codex_copy_holds_no_vault_value_that_waits_to_be_hidden_in_its_source() {
        let tmp = tempfile::tempdir().unwrap();
        let records = [turn("t1", "log in with hunter2-correct-horse", true), turn("t2", "second", true)].concat();
        let cut = cut(tmp.path(), json!({"id": THREAD}), &lines(&records), "t1");
        let copy = copy(&cut, &[("Mail".into(), "hunter2-correct-horse".into())]).unwrap();
        assert!(!copy.contains("hunter2") && copy.contains("log in with [vault:Mail]"), "{copy}");
        assert_eq!(copy.lines().count(), 5);
        assert!(std::fs::read_to_string(&cut.rollout).unwrap().contains("hunter2"), "the source is its own redaction's");
    }

    #[test]
    fn a_rollout_that_is_not_a_chat_of_its_own_is_not_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let rest = lines(&turn("t1", "first", true));
        for (header, turn, why) in [
            (json!({"id": "another"}), "t1", "its own header"),
            (json!({"id": THREAD, "parent_thread_id": "p"}), "t1", "a subagent's"),
            (json!({"id": THREAD, "history_base": {"thread_id": "p"}}), "t1", "forked outside PPM"),
            (json!({"id": THREAD}), "t7", "not in a turn"),
        ] {
            let refused = copy(&cut(tmp.path(), header, &rest, turn), &[]).unwrap_err();
            assert!(refused.contains(why), "{refused}");
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1, "{why}: nothing is left behind");
        }
        #[cfg(unix)]
        {
            let link = tmp.path().join("link.jsonl");
            std::os::unix::fs::symlink(tmp.path().join("rollout-source.jsonl"), &link).unwrap();
            assert!(copy(&CodexCut { thread: THREAD.into(), rollout: link, turn: "t1".into() }, &[]).is_err());
        }
    }

    /// Every table a fork writes, as (table, rows) counted whatever their keys, so an orphan under any id shows.
    fn fork_tables(c: &rusqlite::Connection) -> Vec<(String, i64)> {
        ["chat_sessions", "codex_sessions", "assistant_sessions", "session_titles", "session_designs", "extension_sessions", "chat_branches"]
            .iter()
            .map(|t| (t.to_string(), c.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0)).unwrap()))
            .collect()
    }

    #[tokio::test]
    async fn a_binding_that_cannot_be_copied_leaves_no_row_of_the_codex_fork_in_any_table() {
        for assistant in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let chat = codex_chat(tmp.path(), assistant, &[turn("t1", "first", true), turn("t2", "second", true)].concat());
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
            let err = chat.fork(chat.messages[1]["id"].as_str().unwrap()).await.unwrap_err();
            assert_eq!((err.0, err.1.contains("injected binding failure")), (StatusCode::INTERNAL_SERVER_ERROR, true), "assistant={assistant}: {}", err.1);
            assert_eq!(fork_tables(&chat.db()), before, "assistant={assistant}");
            assert_eq!(chat.transcripts(), 1, "assistant={assistant}: the copy went with its rows");
        }
    }
}
