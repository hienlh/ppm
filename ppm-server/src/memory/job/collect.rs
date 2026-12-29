//! Which turns the job may read. Everything that rules a turn out is decided before its text is used.

use super::{state::State, Config};
use crate::Server;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Turn {
    /// The trace's id, which a chat keeps when its provider renames it.
    pub session: String,
    /// The id the chat goes by in PPM.
    pub chat: String,
    pub turn: String,
    pub project: String,
    pub project_path: String,
    pub ts: i64,
    /// Each message of the turn with where it came from.
    pub messages: Vec<(String, String)>,
    /// A `git commit` that worked ran in it.
    pub commit: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Found {
    pub turns: Vec<Turn>,
    /// `(session, turn)` never to be read, with why.
    pub marked: Vec<((String, String), &'static str)>,
    /// A trace was cleaned up past a turn the job had not read: the time of the oldest turn left of it.
    pub lost_before: Option<i64>,
}

fn err(e: impl std::fmt::Display) -> String {
    format!("memory job: {e}")
}

pub(crate) async fn turns(s: &Server, config: &Config, state: &State) -> Result<Found, String> {
    let projects = config.included_projects.clone();
    let chats = crate::api::db(s.clone(), move |db| Ok(chats(db, &projects)?)).await.map_err(|e| e.1)?;
    let path = s.home.join("session-trace.db");
    if !path.is_file() {
        return Ok(Found::default());
    }
    let trace = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(err)?;
    trace.busy_timeout(Duration::from_millis(500)).map_err(err)?;
    let mut found = Found::default();
    let mut seen = HashSet::new();
    for chat in chats {
        for id in &chat.ids {
            let session: String = trace
                .query_row("SELECT coalesce((SELECT trace_id FROM trace_aliases WHERE alias_id=?1), ?1)", [id], |r| r.get(0))
                .map_err(err)?;
            if !seen.insert(session.clone()) {
                continue;
            }
            let mut names = chat.lineage.clone();
            names.push(session.clone());
            let mut stmt = trace.prepare("SELECT alias_id FROM trace_aliases WHERE trace_id=?1").map_err(err)?;
            for alias in stmt.query_map([&session], |r| r.get::<_, String>(0)).map_err(err)? {
                names.push(alias.map_err(err)?);
            }
            let excluded = names.iter().any(|n| config.excluded_sessions.iter().any(|e| e.len() >= 8 && n.starts_with(e.as_str())));
            let since = config.project_since.get(&chat.project).copied().unwrap_or(i64::MAX).max(config.enabled_at);
            read(&trace, state, &session, &chat, since, excluded, &mut found).map_err(err)?;
        }
    }
    found.turns.sort_by_key(|t| t.ts);
    Ok(found)
}

fn read(trace: &Connection, state: &State, session: &str, chat: &Chat, since: i64, excluded: bool, found: &mut Found) -> Result<(), String> {
    let mut stmt = trace
        .prepare(
            "SELECT turn_id, max(ts), min(seq) FROM session_events WHERE trace_id=?1 AND turn_id IS NOT NULL GROUP BY turn_id
             HAVING max(ts)>=?2 AND sum(type IN ('done','turn_aborted','run_failed'))>0 ORDER BY max(ts)",
        )
        .map_err(err)?;
    let turns: Vec<(String, i64, i64)> =
        stmt.query_map(params![session, since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
    let first: Option<i64> = trace.query_row("SELECT min(seq) FROM session_events WHERE trace_id=?1", [session], |r| r.get(0)).optional().map_err(err)?.flatten();
    for (turn, ts, start) in turns {
        if state.is_done(session, &turn)? {
            continue;
        }
        let key = (session.to_owned(), turn.clone());
        // Before any of its text is read.
        if excluded {
            found.marked.push((key, "excluded"));
            continue;
        }
        let mut stmt = trace.prepare("SELECT origin,type,payload_json FROM session_events WHERE trace_id=?1 AND turn_id=?2 ORDER BY seq").map_err(err)?;
        let rows: Vec<(String, String, String)> =
            stmt.query_map([session, turn.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
        let mut messages = Vec::new();
        let mut commits = HashSet::new();
        let (mut commit, mut private) = (false, false);
        for (origin, kind, payload) in rows {
            let p: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
            match kind.as_str() {
                "user_message" => {
                    let text = p["text"].as_str().or_else(|| p["content"].as_str()).or_else(|| p["head"].as_str()).unwrap_or("");
                    messages.push((origin, text.to_owned()));
                }
                "tool_use" => {
                    private |= is_private(&p);
                    if command(&p).contains("git commit") {
                        commits.insert(p["toolUseId"].as_str().unwrap_or("").to_owned());
                    }
                }
                "tool_result" => commit |= p["isError"] != true && p["toolUseId"].as_str().is_some_and(|id| commits.contains(id)),
                _ => {}
            }
        }
        if private {
            found.marked.push((key, "private"));
        } else if messages.is_empty() {
            // No message opens it: either a turn the machine started, or the start was cleaned away.
            if Some(start) == first && start > 1 {
                found.lost_before = Some(found.lost_before.map_or(ts, |t| t.min(ts)));
                found.marked.push((key, "lost"));
            } else {
                found.marked.push((key, "machine"));
            }
        } else {
            found.turns.push(Turn { session: session.to_owned(), chat: chat.ids[0].clone(), turn, project: chat.project.clone(), project_path: chat.path.clone(), ts, messages, commit });
        }
    }
    Ok(())
}

fn command(p: &Value) -> String {
    ["command", "cmd"]
        .iter()
        .find_map(|k| match &p["input"][*k] {
            Value::String(s) => Some(s.clone()),
            Value::Array(a) => Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")),
            _ => None,
        })
        .unwrap_or_default()
}

/// A call that reads secrets or other people's messages: the vault's tools, and anything touching Slack.
fn is_private(p: &Value) -> bool {
    let tool = p["tool"].as_str().unwrap_or("");
    let short = tool.rsplit("__").next().unwrap_or(tool);
    crate::vault::tools::is_vault_tool(short)
        || tool.to_lowercase().contains("slack")
        || command(p).to_lowercase().contains("slack")
        || (tool == "Skill" && p["input"].to_string().to_lowercase().contains("slack"))
}

struct Chat {
    project: String,
    path: String,
    /// The chat's id first, then what its provider calls it.
    ids: Vec<String>,
    /// Its ids and those of every chat that spawned it.
    lineage: Vec<String>,
}

fn chats(db: &Connection, projects: &[String]) -> rusqlite::Result<Vec<Chat>> {
    let mut out = Vec::new();
    for project in projects {
        // The PPM Assistant's chats hold the person's messages to other people and tasks: never read.
        if project == crate::assistant::ASSISTANT_PROJECT {
            continue;
        }
        let Some(path) = db.query_row("SELECT path FROM projects WHERE name=?1", [project], |r| r.get::<_, String>(0)).optional()? else { continue };
        let mut stmt = db.prepare("SELECT id FROM chat_sessions WHERE project=?1")?;
        let ids: Vec<String> = stmt.query_map([project], |r| r.get(0))?.collect::<Result<_, _>>()?;
        for id in ids {
            let own = names(db, &id)?;
            let mut lineage = own.clone();
            let mut at = 0;
            while at < lineage.len() && lineage.len() < 100 {
                let parent: Option<String> = db.query_row("SELECT parent FROM chat_spawns WHERE child=?1", [&lineage[at]], |r| r.get(0)).optional()?;
                if let Some(parent) = parent {
                    for name in names(db, &parent)? {
                        if !lineage.contains(&name) {
                            lineage.push(name);
                        }
                    }
                }
                at += 1;
            }
            out.push(Chat { project: project.clone(), path: path.clone(), ids: own, lineage });
        }
    }
    Ok(out)
}

fn names(db: &Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut ids = vec![id.to_owned()];
    for (table, column) in crate::basic::sessions::PROVIDER_ID_MAPS {
        if let Some(other) = db.query_row(&format!("SELECT {column} FROM {table} WHERE id=?1 AND {column} IS NOT NULL"), [id], |r| r.get::<_, String>(0)).optional()? {
            ids.push(other);
        }
        if let Some(other) = db.query_row(&format!("SELECT id FROM {table} WHERE {column}=?1"), [id], |r| r.get::<_, String>(0)).optional()? {
            ids.push(other);
        }
    }
    Ok(ids)
}
