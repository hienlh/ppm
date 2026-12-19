//! `ctx.ai.chat` and `ctx.ai.finished`: one PPM chat per key of a schedule (`chat-bridge.ts`,
//! `chat-loopback.ts`, `schedule-chat-db.ts`). `chat` picks the chat (the session the script names,
//! else the one the key used last, else a new one), runs one turn in it, names it and remembers
//! key → chat. A new chat whose first turn wrote nothing is deleted again rather than left empty in
//! the project's list. A name is given once, after the first turn, and changed later only when the
//! script asks for a different one than it gave before: a name the user typed since is theirs.
use super::ctx::ChatOptions;
use crate::{api, chat::socket::DeliveryChat, Server};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::{broadcast::error::RecvError, oneshot};

const DEFAULT_TIMEOUT_MS: u64 = 30 * 60_000;
/// How long a message may sit before the chat leaves idle; past it PPM did not start the turn.
const START_GUARD: Duration = Duration::from_secs(15);

#[derive(Default, Clone)]
struct Outcome {
    ok: bool,
    text: String,
    session_id: String,
    busy: bool,
    timed_out: bool,
    error: Option<String>,
    cost_usd: Option<f64>,
    waiting_on: Option<Value>,
}

struct Project {
    name: String,
    path: String,
}

struct Turn {
    /// Whether the turn started: false when the chat was busy or PPM did not start it.
    sent: oneshot::Receiver<bool>,
    done: tokio::task::JoinHandle<Outcome>,
}

fn duration_text(ms: u64) -> String {
    if ms >= 60_000 {
        format!("{} min", (ms as f64 / 60_000.0).round() as u64)
    } else {
        format!("{} s", (ms as f64 / 1000.0).round() as u64)
    }
}

/// The mode a `ctx.ai.chat` turn carries: the schedule's, only into a chat it just opened. A mode sent with a message is
/// sticky (the chat stores it as its own), so sending it into a chat that already exists would move that chat, and every
/// later turn in it, the user's included, onto the schedule's mode (`chat-bridge.ts`).
fn turn_mode(schedule: &Value, is_new: bool) -> Option<String> {
    is_new.then(|| schedule["permission_mode"].as_str().map(str::to_owned)).flatten()
}

/// `startChatTurn`: one message sent into the chat, read to the turn's end.
fn start_turn(chat: DeliveryChat, session: String, content: String, mode: Option<String>, timeout_ms: u64) -> Turn {
    let (sent_tx, sent_rx) = oneshot::channel();
    let done = tokio::spawn(async move {
        let mut sent_tx = Some(sent_tx);
        let mut told = |value: bool| {
            if let Some(tx) = sent_tx.take() {
                let _ = tx.send(value);
            }
        };
        let mut outcome = Outcome { session_id: session.clone(), ..Default::default() };
        let state = chat.state();
        let phase = state["phase"].as_str().unwrap_or("idle").to_owned();
        if phase != "idle" {
            told(false);
            outcome.busy = true;
            outcome.error = Some(format!("PPM session is {phase}"));
            if let Some(card) = state["pendingApproval"].as_object() {
                let tool = card.get("tool").and_then(Value::as_str).unwrap_or("");
                let kind = if tool == "AskUserQuestion" { "question" } else { tool };
                outcome.waiting_on = Some(json!({"requestId":card.get("requestId"),"kind":kind}));
            }
            return outcome;
        }
        let mut events = chat.events();
        let mut message = json!({
            "type": "message",
            "clientMessageId": uuid::Uuid::new_v4().to_string(),
            "content": content,
            "_traceOrigin": "scheduler",
        });
        if let Some(mode) = mode {
            message["permissionMode"] = json!(mode);
        }
        if let Err(e) = chat.submit(message) {
            told(false);
            outcome.error = Some(format!("PPM chat failed: {e}"));
            return outcome;
        }
        let (mut left, mut text, mut last_error) = (false, String::new(), None::<String>);
        let deadline = tokio::time::sleep(Duration::from_millis(timeout_ms));
        let guard = tokio::time::sleep(START_GUARD);
        tokio::pin!(deadline, guard);
        loop {
            tokio::select! {
                event = events.recv() => {
                    let event = match event {
                        Ok(e) => e,
                        Err(RecvError::Lagged(_)) => continue,
                        Err(RecvError::Closed) => {
                            told(left);
                            outcome.error = Some(last_error.unwrap_or_else(|| "The turn ended without a result".into()));
                            break;
                        }
                    };
                    if !event["parentToolUseId"].is_null() {
                        continue;
                    }
                    match event["type"].as_str() {
                        Some("text") => text.push_str(event["content"].as_str().unwrap_or("")),
                        Some("tool_use") => text.clear(),
                        Some("error") => last_error = Some(event["message"].as_str().unwrap_or("PPM reported an error").to_owned()),
                        Some("done") => {
                            let subtype = event["resultSubtype"].as_str().unwrap_or("success").to_owned();
                            told(left);
                            outcome.ok = last_error.is_none() && subtype == "success";
                            outcome.error = last_error.clone().or_else(|| (subtype != "success").then(|| format!("The turn ended with {subtype}")));
                            outcome.cost_usd = event["costUsd"].as_f64();
                            break;
                        }
                        Some("phase_changed") => {
                            if event["phase"] != "idle" {
                                left = true;
                                told(true);
                            } else if left {
                                told(left);
                                outcome.error = Some(last_error.unwrap_or_else(|| "The turn ended without a result".into()));
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                _ = &mut deadline => {
                    if left {
                        let _ = chat.submit(json!({"type":"cancel"}));
                    }
                    told(left);
                    outcome.timed_out = true;
                    outcome.error = Some(format!("No answer after {}", duration_text(timeout_ms)));
                    break;
                }
                _ = &mut guard, if !left => {
                    told(false);
                    outcome.error = Some(last_error.unwrap_or_else(|| "PPM did not start the turn".into()));
                    break;
                }
            }
        }
        outcome.text = text.trim().to_owned();
        outcome
    });
    Turn { sent: sent_rx, done }
}

fn registered_project(db: &Connection, name_or_path: &str) -> rusqlite::Result<Option<Project>> {
    let rows = db
        .prepare("SELECT name,path FROM projects")?
        .query_map([], |r| Ok(Project { name: r.get(0)?, path: r.get(1)? }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let wanted = super::super::view::folder_key(name_or_path);
    let mut found = None;
    for p in rows {
        if p.name == name_or_path {
            return Ok(Some(p));
        }
        if found.is_none() && super::super::view::folder_key(&p.path) == wanted {
            found = Some(p);
        }
    }
    Ok(found)
}

/// The project a chat was made in, when PPM knows the chat and the project.
fn project_of_chat(db: &Connection, id: &str) -> rusqlite::Result<Option<Project>> {
    db.query_row("SELECT p.name,p.path FROM chat_sessions s JOIN projects p ON p.name=s.project WHERE s.id=?", [id], |r| Ok(Project { name: r.get(0)?, path: r.get(1)? })).optional()
}

fn session_known(db: &Connection, id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1) OR EXISTS(SELECT 1 FROM assistant_sessions WHERE id=?1)",
        [id],
        |r| r.get(0),
    )
}

fn explicit_title(db: &Connection, id: &str) -> Option<String> {
    db.query_row("SELECT title FROM session_titles WHERE session_id=?", [id], |r| r.get(0)).optional().ok().flatten()
}

fn bind(db: &Connection, schedule: i64, key: &str, session: &str, title: Option<&str>) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO schedule_chats(schedule_id,key,session_id,title,last_used_at) VALUES(?,?,?,?,datetime('now'))
         ON CONFLICT(schedule_id,key) DO UPDATE SET session_id=excluded.session_id,title=excluded.title,last_used_at=excluded.last_used_at",
        rusqlite::params![schedule, key, session, title],
    )?;
    Ok(())
}

fn result_json(o: &Outcome, session: Option<&str>) -> Value {
    let mut v = json!({"ok":o.ok,"text":o.text,"sessionId":session});
    if let Some(c) = o.cost_usd {
        v["costUsd"] = json!(c);
    }
    if o.busy {
        v["busy"] = json!(true);
        if let Some(w) = &o.waiting_on {
            v["waitingOn"] = w.clone();
        }
    }
    if o.timed_out {
        v["timedOut"] = json!(true);
    }
    if let Some(e) = &o.error {
        v["error"] = json!(e);
    }
    v
}

struct Settle {
    schedule: i64,
    key: String,
    title: Option<String>,
    project: Project,
    is_new: bool,
    bound: Option<(String, Option<String>)>,
}

/// The step after the turn: a new chat that wrote nothing is forgotten, the rest is named and remembered.
async fn settle(s: Server, p: Settle, outcome: Outcome) -> Value {
    if outcome.busy {
        return result_json(&outcome, Some(&outcome.session_id));
    }
    let id = outcome.session_id.clone();
    let empty = p.is_new && !crate::chat::socket::transcript_exists(&p.project.path, &id);
    let (schedule, key) = (p.schedule, p.key.clone());
    let server_cleanup = s.clone();
    let cleanup_id = id.clone();
    let kept = api::db(s, move |db| {
        if empty {
            db.execute("DELETE FROM chat_sessions WHERE id=?", [&id])?;
            crate::chat::session_picks::forget(db, &id)?;
            db.execute("DELETE FROM schedule_chats WHERE schedule_id=? AND key=?", rusqlite::params![schedule, key])?;
            return Ok(false);
        }
        let last = if p.is_new {
            None
        } else if p.bound.as_ref().is_some_and(|(session, _)| *session == id) {
            p.bound.as_ref().and_then(|(_, title)| title.clone())
        } else {
            explicit_title(db, &id)
        };
        let wanted = if p.is_new { Some(p.title.clone().unwrap_or_else(|| key.clone())) } else { p.title.clone() };
        let mut title = last.clone();
        if let Some(wanted) = wanted.clone().filter(|w| Some(w) != last.as_ref()).filter(|_| crate::chat::sdk_host::enabled()) {
            // TS `renameChatSession`: the title is kept, then Claude's `renameSession` (not for a Codex chat); when that
            // throws, a warning, and the chat stays bound under its last title.
            db.execute(
                "INSERT INTO session_titles(session_id,title) VALUES(?,?) ON CONFLICT(session_id) DO UPDATE SET title=excluded.title",
                rusqlite::params![id, wanted],
            )?;
            let codex: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1 OR thread_id=?1) OR EXISTS(SELECT 1 FROM assistant_sessions WHERE id=?1 AND provider='codex')",
                [&id],
                |r| r.get(0),
            )?;
            let named = if codex { Ok(()) } else { crate::chat::sdk_host::rename_session(&id, &wanted, &p.project.path) };
            match named {
                Ok(()) => {
                    db.execute("UPDATE chat_sessions SET title=? WHERE id=?", rusqlite::params![wanted, id])?;
                    title = Some(wanted);
                }
                Err(e) => plog!(Warn, "scheduler", "[WARN] ", "Schedule {schedule}: could not name chat {id} \"{wanted}\": {e}"),
            }
            bind(db, schedule, &key, &id, title.as_deref())?;
            return Ok(true);
        }
        if let Some(wanted) = wanted.filter(|w| Some(w) != last.as_ref()) {
            db.execute("UPDATE chat_sessions SET title=? WHERE id=?", rusqlite::params![wanted, id])?;
            db.execute(
                "INSERT INTO session_titles(session_id,title) VALUES(?,?) ON CONFLICT(session_id) DO UPDATE SET title=excluded.title",
                rusqlite::params![id, wanted],
            )?;
            title = Some(wanted);
        }
        bind(db, schedule, &key, &id, title.as_deref())?;
        Ok(true)
    })
    .await
    .unwrap_or(true);
    if !kept {
        server_cleanup.vault.scrubber.release(&cleanup_id);
        server_cleanup.vault.redactor.forget(&cleanup_id);
    }
    result_json(&outcome, kept.then_some(outcome.session_id.as_str()))
}

pub async fn chat(s: &Server, schedule: &Value, key: &str, prompt: &str, opts: &ChatOptions) -> Result<Value, String> {
    let id = schedule["id"].as_i64().unwrap_or(0);
    let requested_path = opts.project_path.clone().unwrap_or_else(|| schedule["project_path"].as_str().unwrap_or("").to_owned());
    let (key_owned, wanted_session) = (key.to_owned(), opts.session_id.clone());
    let create_title = opts.title.clone().unwrap_or_else(|| key.to_owned());
    let (session, project, is_new, bound, assistant_provider) = api::db(s.clone(), move |db| {
        let Some(requested) = registered_project(db, &requested_path)? else {
            return Ok(Err(format!("{requested_path} is not a project in PPM")));
        };
        let bound: Option<(String, Option<String>)> = db
            .query_row("SELECT session_id,title FROM schedule_chats WHERE schedule_id=? AND key=?", rusqlite::params![id, key_owned], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let mut chosen = None;
        for candidate in [wanted_session, bound.as_ref().map(|(s, _)| s.clone())].into_iter().flatten().filter(|c| !c.is_empty()) {
            if session_known(db, &candidate)? {
                chosen = Some(candidate);
                break;
            }
        }
        let assistant_provider: Option<String> = chosen
            .as_deref()
            .map(|cid| {
                db.query_row("SELECT provider FROM assistant_sessions WHERE id=?", [cid], |r| r.get(0))
                    .optional()
            })
            .transpose()?
            .flatten();
        Ok(Ok(match chosen {
            Some(session) => {
                // A chat keeps the project it was made in, whatever the script asks for new ones.
                let project = project_of_chat(db, &session)?.unwrap_or(requested);
                (session, project, false, bound, assistant_provider)
            }
            None => {
                let (session, _) = crate::chat::sessions::insert_claude_session(db, &requested.name, &create_title)?;
                (session, requested, true, bound, None)
            }
        }))
    })
    .await
    .map_err(|e| e.1)??;

    let chat = if let Some(ref prov) = assistant_provider {
        crate::chat::socket::open_assistant(s.clone(), session.clone(), prov == "codex")
            .await
            .map_err(|e| e.1)?
    } else {
        crate::chat::socket::open_for_delivery(s.clone(), project.name.clone(), session.clone())
            .await
            .map_err(|e| e.1)?
    };
    let timeout_ms = opts.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    let mode = turn_mode(schedule, is_new);
    let Turn { sent, done } = start_turn(chat, session.clone(), prompt.to_owned(), mode, timeout_ms);
    let parts = Settle { schedule: id, key: key.to_owned(), title: opts.title.clone(), project, is_new, bound: bound.clone() };
    let server = s.clone();
    let settled = tokio::spawn(async move {
        let outcome = done.await.unwrap_or_else(|e| Outcome { error: Some(format!("PPM chat failed: {e}")), ..Default::default() });
        settle(server, parts, outcome).await
    });
    let sent = sent.await.unwrap_or(false);
    // Bound as soon as the turn has started, so the key's next call finds this chat busy rather than opening a second one.
    if sent {
        let (key, session) = (key.to_owned(), session.clone());
        let title = bound.as_ref().filter(|(b, _)| *b == session).and_then(|(_, t)| t.clone());
        let _ = api::db(s.clone(), move |db| Ok(bind(db, id, &key, &session, title.as_deref())?)).await;
    }
    if opts.wait != Some(false) || !sent {
        return settled.await.map_err(|e| e.to_string());
    }
    let (key, started_in) = (key.to_owned(), session.clone());
    let row = api::db(s.clone(), move |db| {
        db.execute("INSERT INTO schedule_ai_turns(schedule_id,key,session_id,status) VALUES(?,?,?,'running')", rusqlite::params![id, key, started_in])?;
        Ok(db.last_insert_rowid())
    })
    .await
    .map_err(|e| e.1)?;
    let server = s.clone();
    let fallback_session = session.clone();
    tokio::spawn(async move {
        let result = settled.await.unwrap_or_else(|e| json!({"ok":false,"text":"","sessionId":fallback_session,"error":e.to_string()}));
        let _ = api::db(server, move |db| {
            db.execute(
                "UPDATE schedule_ai_turns SET status=?,session_id=?,text=?,cost_usd=?,error=?,timed_out=?,finished_at=datetime('now') WHERE id=? AND status='running'",
                rusqlite::params![
                    if result["ok"] == true { "done" } else { "error" },
                    result["sessionId"].as_str().unwrap_or(&fallback_session),
                    result["text"].as_str().unwrap_or(""),
                    result["costUsd"].as_f64(),
                    result["error"].as_str(),
                    result["timedOut"] == true,
                    row
                ],
            )?;
            Ok(())
        })
        .await;
    });
    Ok(json!({"ok":true,"text":"","sessionId":session,"started":true}))
}

/// `collectFinishedTurns`: the turns that ended since the last call, oldest first, each handed out once.
pub async fn finished(s: &Server, id: i64) -> Result<Value, String> {
    api::db(s.clone(), move |db| {
        let rows: Vec<(i64, Value)> = db
            .prepare("SELECT id,key,session_id,status,text,cost_usd,error,timed_out,started_at,finished_at FROM schedule_ai_turns WHERE schedule_id=? AND collected=0 AND status!='running' ORDER BY id")?
            .query_map([id], |r| {
                let iso = |t: String| if t.len() == 19 && t.as_bytes()[10] == b' ' { format!("{}.000Z", t.replacen(' ', "T", 1)) } else { t };
                let started: String = r.get(8)?;
                let finished: Option<String> = r.get(9)?;
                let mut v = json!({"key":r.get::<_,String>(1)?,"sessionId":r.get::<_,String>(2)?,"ok":r.get::<_,String>(3)? == "done",
                    "text":r.get::<_,Option<String>>(4)?.unwrap_or_default(),"startedAt":iso(started.clone()),"finishedAt":iso(finished.unwrap_or(started))});
                if let Some(c) = r.get::<_, Option<f64>>(5)? {
                    v["costUsd"] = json!(c);
                }
                if r.get::<_, i64>(7)? != 0 {
                    v["timedOut"] = json!(true);
                }
                if let Some(e) = r.get::<_, Option<String>>(6)? {
                    v["error"] = json!(e);
                }
                Ok((r.get(0)?, v))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (row, _) in &rows {
            db.execute("UPDATE schedule_ai_turns SET collected=1 WHERE id=?", [row])?;
        }
        Ok(Value::Array(rows.into_iter().map(|(_, v)| v).collect()))
    })
    .await
    .map_err(|e| e.1)
}

/// Boot hygiene: a turn still `running` belonged to the server that went away, so it ends as
/// interrupted (the script hears of it through `finished()`); turns over 30 days old go.
pub fn cleanup_turns(db: &Connection) -> rusqlite::Result<()> {
    use crate::storage::write_guard::any_row;
    // Each asked first: an UPDATE or DELETE takes the write lock for its whole scan even when it changes nothing.
    if any_row(db, "SELECT 1 FROM schedule_ai_turns WHERE status='running'")? {
        db.execute("UPDATE schedule_ai_turns SET status='error',error='interrupted: PPM restarted',finished_at=datetime('now') WHERE status='running'", [])?;
    }
    if any_row(db, "SELECT 1 FROM schedule_ai_turns WHERE started_at < datetime('now','-30 days')")? {
        db.execute("DELETE FROM schedule_ai_turns WHERE started_at < datetime('now','-30 days')", [])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `chat-bridge.test.ts` "permission mode": a chat that already exists keeps its own mode, for this turn and the
    /// ones after (the script names it, or it is the key's chat from an earlier run); a new chat opens in the schedule's.
    #[test]
    fn only_a_chat_the_script_opens_gets_the_schedule_mode() {
        let schedule = json!({"permission_mode": "acceptEdits"});
        assert_eq!(turn_mode(&schedule, false), None);
        assert_eq!(turn_mode(&schedule, true).as_deref(), Some("acceptEdits"));
        assert_eq!(turn_mode(&json!({}), true), None);
    }
}
