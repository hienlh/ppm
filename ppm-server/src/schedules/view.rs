//! The shape a schedule leaves the server in (`scheduler-view.ts`, `schedules-overview.ts`): the row
//! without its secrets or state, the status of its process, and what the Schedules window shows
//! beside it. A prompt schedule's status is whether a run of it is in flight.
use super::{cron, scheduler::Live, secrets, store};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};

/// `Number(text)` for the cases a query string produces.
pub fn js_number(text: &str) -> f64 {
    let t = text.trim();
    if t.is_empty() {
        return 0.0;
    }
    if !t.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) {
        return f64::NAN;
    }
    t.parse().unwrap_or(f64::NAN)
}

/// The provider a new schedule snapshots from the AI settings.
pub fn default_provider(db: &Connection) -> String {
    db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .and_then(|v| v["default_provider"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "claude".into())
}

/// A folder in one spelling (`projectKey`): absolute, with `.` and `..` resolved lexically.
pub fn folder_key(path: &str) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.into());
    let mut out = std::path::PathBuf::new();
    for c in abs.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out.to_string_lossy().into_owned()
}

/// Every id the chat `session` has had: itself, and a Codex chat's id and thread id.
pub fn chat_ids(db: &Connection, session: &str) -> rusqlite::Result<Vec<String>> {
    let mut ids = vec![session.to_owned()];
    let canonical: Option<String> = db.query_row("SELECT id FROM codex_sessions WHERE thread_id=?", [session], |r| r.get(0)).optional()?;
    if let Some(c) = canonical {
        ids.push(c);
    }
    let threads: Vec<String> = ids
        .iter()
        .filter_map(|i| db.query_row("SELECT thread_id FROM codex_sessions WHERE id=?", [i], |r| r.get::<_, Option<String>>(0)).optional().ok().flatten().flatten())
        .collect();
    ids.extend(threads);
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// `chatSchedulesOf`: the session schedules aimed at the chat plus every schedule its AI created, oldest first.
pub fn chat_schedules(db: &Connection, session: &str) -> rusqlite::Result<Vec<Value>> {
    let mut by_id: std::collections::BTreeMap<i64, Value> = Default::default();
    for id in chat_ids(db, session)? {
        for row in store::query(db, "SELECT * FROM schedules WHERE kind='session' AND target_session_id=? ORDER BY id", [&id])? {
            by_id.insert(row["id"].as_i64().unwrap_or(0), row);
        }
        for row in store::query(db, "SELECT * FROM schedules WHERE created_by_session_id=? ORDER BY id", [&id])? {
            by_id.insert(row["id"].as_i64().unwrap_or(0), row);
        }
    }
    Ok(by_id.into_values().collect())
}

fn parse_or(text: Option<&str>, fallback: Value) -> Value {
    text.and_then(|t| serde_json::from_str(t).ok()).unwrap_or(fallback)
}

/// `nextFires`: the next `count` fires as the host reads the cron.
fn next_fires(row: &Value, count: usize) -> Vec<String> {
    let enabled = row["enabled"].as_i64() == Some(1);
    let Some(first) = row["next_fire_at"].as_str().filter(|_| enabled && row["mode"] == "tick") else { return vec![] };
    let mut fires = vec![first.to_owned()];
    if row["kind"] == "session" && row["recurring"].as_i64() == Some(0) {
        return fires;
    }
    while fires.len() < count {
        let Some(last) = chrono::DateTime::parse_from_rfc3339(fires.last().unwrap()).ok() else { break };
        let from = last.with_timezone(&chrono::Utc) + chrono::Duration::seconds(1);
        match cron::next_fire_at(row["cron_expr"].as_str().unwrap_or(""), row["timezone"].as_str(), from) {
            Ok(Some(next)) => fires.push(next),
            _ => break,
        }
    }
    fires
}

/// Each schedule as the Schedules window lists it (`toScheduleOverviews`).
pub fn overviews(db: &Connection, home: &Path, live: &Live, rows: Vec<Value>) -> rusqlite::Result<Vec<Value>> {
    let projects: Vec<(String, String)> = {
        let mut st = db.prepare("SELECT name,path FROM projects")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut titles: HashMap<String, Option<String>> = HashMap::new();
    let mut title = |id: &str| -> Option<String> {
        titles
            .entry(id.to_owned())
            .or_insert_with(|| {
                let direct: Option<String> = db
                    .query_row("SELECT title FROM session_titles WHERE session_id=?", [id], |r| r.get(0))
                    .optional()
                    .ok()
                    .flatten();
                if direct.is_some() {
                    return direct;
                }
                for alias in chat_ids(db, id).unwrap_or_default() {
                    if alias == id {
                        continue;
                    }
                    if let Some(found) = db
                        .query_row("SELECT title FROM session_titles WHERE session_id=?", [&alias], |r| r.get(0))
                        .optional()
                        .ok()
                        .flatten()
                    {
                        return Some(found);
                    }
                }
                None
            })
            .clone()
    };
    let mut out = Vec::new();
    for row in rows {
        let id = row["id"].as_i64().unwrap_or(0);
        let mut v = row.as_object().cloned().unwrap_or_default();
        for k in ["secrets_enc", "state_json", "inputs_json", "input_values_json"] {
            v.remove(k);
        }
        v.insert("inputs".into(), parse_or(row["inputs_json"].as_str(), json!([])));
        v.insert("inputValues".into(), parse_or(row["input_values_json"].as_str(), json!({})));
        v.insert("secretsSet".into(), secret_keys(home, &row));
        v.insert("status".into(), status(db, live, &row));
        if row["kind"] == "session" {
            v.insert("held_after_stop".into(), json!(!row["pending_since"].is_null() && row["target_session_id"].as_str().is_some_and(|t| live.held.contains(t))));
        }
        if row["kind"] == "session" {
            let target = row["target_session_id"].as_str().and_then(|t| title(t));
            v.insert("target_title".into(), json!(target));
        }
        if let Some(owner) = row["created_by_session_id"].as_str().filter(|o| !o.is_empty()) {
            v.insert("owner_title".into(), json!(title(owner)));
        }
        let key = folder_key(row["project_path"].as_str().unwrap_or(""));
        let project = projects.iter().find(|(_, p)| folder_key(p) == key).map(|(n, _)| n.clone());
        v.insert("last_run".into(), store::last_run(db, id)?.unwrap_or(Value::Null));
        v.insert("project_name".into(), json!(project));
        v.insert("effective_permission_mode".into(), row["permission_mode"].clone());
        v.insert("next_fires".into(), json!(next_fires(&row, 3)));
        v.insert("task".into(), super::task_reminder::link_of(db, row["task_id"].as_str()));
        out.push(Value::Object(v));
    }
    Ok(out)
}

/// `secretKeys`: the keys of the secrets saved; none when they cannot be read with this PPM's key.
pub fn secret_keys(home: &Path, row: &Value) -> Value {
    let keys = secrets::read(home, row["secrets_enc"].as_str()).map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default();
    json!(keys)
}

/// `scheduleStatus`: what the schedule's process is doing.
pub fn status(db: &Connection, live: &Live, row: &Value) -> Value {
    let id = row["id"].as_i64().unwrap_or(0);
    let idle = |state: &str| json!({"state":state,"pid":null,"since":null,"restartAt":null,"restarts":0,"lastError":null});
    if row["kind"] == "prompt" {
        return idle(if live.prompt.contains(&id) { "running" } else { "idle" });
    }
    if let Some(pid) = live.blocked.get(&id) {
        let mut s = idle("blocked");
        s["pid"] = json!(pid);
        s["lastError"] = json!(format!("Its previous process (pid {pid}) is still running and could not be stopped"));
        return s;
    }
    if row["mode"] == "always-on" {
        if let Some(status) = live.always_on.get(&id) {
            return status.clone();
        }
        let mut s = idle(if row["enabled"].as_i64() == Some(1) { "starting" } else { "stopped" });
        let last: Option<String> = db.query_row("SELECT last_error FROM schedule_runtime WHERE schedule_id=?", [id], |r| r.get(0)).optional().ok().flatten().flatten();
        s["lastError"] = json!(last);
        return s;
    }
    match live.scripts.get(&id) {
        Some(pid) => {
            let mut s = idle("running");
            s["pid"] = json!(pid);
            s
        }
        None => idle("idle"),
    }
}

/// `projectService.resolve`: a registered project by its name, else by its path; its name and path.
pub fn resolve_project(db: &Connection, name_or_path: &str) -> Option<(String, String)> {
    let mut st = db.prepare("SELECT name,path FROM projects ORDER BY sort_order,rowid").ok()?;
    let all: Vec<(String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).ok()?.filter_map(Result::ok).collect();
    let key = folder_key(name_or_path);
    all.iter().find(|(n, _)| n == name_or_path).or_else(|| all.iter().find(|(_, p)| folder_key(p) == key)).cloned()
}

/// `toScheduleView`: the overview without what only the Schedules window adds (its newest run,
/// project, effective mode, next fires, task and chat titles).
pub fn plain_view(db: &Connection, home: &Path, live: &Live, row: Value) -> rusqlite::Result<Value> {
    let mut v = overviews(db, home, live, vec![row])?.remove(0);
    if let Some(o) = v.as_object_mut() {
        for k in ["last_run", "project_name", "effective_permission_mode", "next_fires", "task", "target_title", "owner_title"] {
            o.remove(k);
        }
    }
    Ok(v)
}
