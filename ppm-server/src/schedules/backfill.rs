//! `GET/POST /api/schedules/owners`: which chat owns a script or prompt schedule made before
//! `created_by_session_id` existed, read back from the session trace (`session-trace.db`) as
//! `schedule-creator-backfill.ts` does. GET plans and writes nothing; POST links what the plan names,
//! only into rows that still have no owner. A match needs the tool's answer to name the schedule's id
//! and name, and the call to come within 15 minutes of the row's `created_at`; when the schedule's
//! inputs name one other chat of its project (`schedule-delivery-chat.ts`), that chat owns it.
use super::{answer, announce, view, Reply};
use crate::{api, Server};
use axum::{extract::State, http::StatusCode};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Map, Value};
use std::{collections::HashSet, path::Path};

const CREATING_TOOLS: [&str; 3] = ["session_schedule_propose_script", "schedule_propose_script", "schedule_save"];
const MATCH_WINDOW_MS: i64 = 15 * 60_000;

struct Row {
    id: i64,
    name: String,
    created_at: String,
    project_path: String,
    inputs_json: Option<String>,
    input_values_json: Option<String>,
}

struct Plan {
    id: i64,
    name: String,
    session_id: String,
    delivers: bool,
    creator: String,
}

/// `bareToolName`: what follows the last `__` or `.`.
fn bare_tool_name(tool: &str) -> &str {
    let after_dots = tool.rsplit("__").next().unwrap_or(tool);
    after_dots.rsplit('.').next().unwrap_or(after_dots)
}

/// The text of an MCP content array, or `None` when it holds no text block.
fn content_array_text(items: &[Value]) -> Option<String> {
    let texts: Vec<&str> = items
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

/// `parseJsonObject`: the whole text, an MCP content array's text, or the first `{...}` inside a wrapper.
fn parse_json_object(text: &str, depth: u8) -> Option<Map<String, Value>> {
    if depth > 3 {
        return None;
    }
    let braced = match (text.find('{'), text.rfind('}')) {
        (Some(a), Some(b)) if a <= b => &text[a..=b],
        _ => "",
    };
    for candidate in [text, braced] {
        if candidate.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(candidate) {
            Ok(Value::Array(items)) => match content_array_text(&items) {
                Some(inner) => return parse_json_object(&inner, depth + 1),
                None => continue,
            },
            Ok(Value::Object(o)) => return Some(o),
            Ok(Value::String(s)) => return parse_json_object(&s, depth + 1),
            _ => {}
        }
    }
    None
}

/// `createdScheduleOf`: the schedule a creating tool's answer reports.
fn created_schedule(output: &str) -> Option<(i64, Option<String>)> {
    let parsed = parse_json_object(output, 0)?;
    let schedule = parsed.get("schedule")?.as_object()?;
    if parsed.get("created") != Some(&Value::Bool(true)) {
        return None;
    }
    let id = schedule.get("id")?.as_f64().filter(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0)? as i64;
    Some((id, schedule.get("name").and_then(Value::as_str).map(str::to_owned)))
}

/// SQLite's `datetime('now')` text (UTC, no zone) as epoch milliseconds.
fn sqlite_utc_ms(text: &str) -> Option<i64> {
    chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").ok().map(|t| t.and_utc().timestamp_millis())
}

fn is_uuid(v: &str) -> bool {
    let parts: Vec<&str> = v.split('-').collect();
    [8, 4, 4, 4, 12].iter().zip(&parts).all(|(n, p)| p.len() == *n && p.bytes().all(|b| b.is_ascii_hexdigit())) && parts.len() == 5
}

/// `deliveryChatOf`: the one chat of the schedule's own project that its input values name.
fn delivery_chat(db: &Connection, row: &Row) -> Option<String> {
    let decls: Value = row.inputs_json.as_deref().and_then(|t| serde_json::from_str(t).ok()).unwrap_or(json!([]));
    let values: Value = row.input_values_json.as_deref().and_then(|t| serde_json::from_str(t).ok()).unwrap_or(json!({}));
    let mut effective: Vec<Value> = Vec::new();
    let mut keys: HashSet<String> = HashSet::new();
    if let Some(set) = values.as_object() {
        for (k, v) in set {
            keys.insert(k.clone());
            effective.push(v.clone());
        }
    }
    for d in decls.as_array().into_iter().flatten() {
        if let (Some(key), Some(def)) = (d["key"].as_str(), d.get("default")) {
            if keys.insert(key.to_owned()) {
                effective.push(def.clone());
            }
        }
    }
    let mut ids: Vec<String> = Vec::new();
    for v in effective.iter().filter_map(Value::as_str).filter(|v| is_uuid(v)) {
        if !ids.iter().any(|i| i == v) {
            ids.push(v.to_owned());
        }
    }
    if ids.is_empty() {
        return None;
    }
    let project = view::folder_key(&row.project_path);
    let ours: Vec<&String> = ids
        .iter()
        .filter(|id| {
            let folder: Option<String> = db
                .query_row("SELECT p.path FROM chat_sessions s JOIN projects p ON p.name=s.project WHERE s.id=?", [id.as_str()], |r| r.get(0))
                .optional()
                .ok()
                .flatten();
            folder.is_some_and(|f| view::folder_key(&f) == project)
        })
        .collect();
    (ours.len() == 1).then(|| ours[0].clone())
}

/// What the trace says should own each script and prompt schedule that has no owner yet. Never fails:
/// anything unreadable is an empty plan.
fn plan(db: &Connection, trace_path: &Path) -> Vec<Plan> {
    plan_inner(db, trace_path).unwrap_or_default()
}

fn plan_inner(db: &Connection, trace_path: &Path) -> rusqlite::Result<Vec<Plan>> {
    let unlinked: Vec<Row> = {
        let mut st = db.prepare(
            "SELECT id,name,created_at,project_path,inputs_json,input_values_json FROM schedules WHERE created_by_session_id IS NULL AND kind IN ('script','prompt')",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(Row { id: r.get(0)?, name: r.get(1)?, created_at: r.get(2)?, project_path: r.get(3)?, inputs_json: r.get(4)?, input_values_json: r.get(5)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    if unlinked.is_empty() || !trace_path.exists() {
        return Ok(vec![]);
    }
    let trace = Connection::open_with_flags(trace_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    trace.busy_timeout(std::time::Duration::from_millis(2000))?;
    let has_events: Option<i64> = trace.query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name='session_events'", [], |r| r.get(0)).optional()?;
    if has_events.is_none() {
        return Ok(vec![]);
    }
    let mut rows_by_id: Vec<Row> = unlinked;
    let since = rows_by_id.iter().filter_map(|r| sqlite_utc_ms(&r.created_at)).min().map(|m| m - MATCH_WINDOW_MS).unwrap_or(0);
    let calls: Vec<(String, i64, String)> = {
        let mut st = trace.prepare(
            "SELECT trace_id,ts,payload_json FROM session_events WHERE ts >= ? AND type='tool_use' AND payload_json LIKE '%schedule_%' ORDER BY ts, trace_id, seq",
        )?;
        let rows = st.query_map([since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut plans: Vec<Plan> = Vec::new();
    for (trace_id, ts, payload) in calls {
        let Ok(payload) = serde_json::from_str::<Value>(&payload) else { continue };
        let (Some(tool), Some(tool_use_id)) = (payload["tool"].as_str(), payload["toolUseId"].as_str()) else { continue };
        if !CREATING_TOOLS.contains(&bare_tool_name(tool)) {
            continue;
        }
        let answer: Option<String> = trace
            .query_row(
                "SELECT payload_json FROM session_events WHERE trace_id=? AND type='tool_result' AND ts >= ? AND json_extract(payload_json,'$.toolUseId')=? LIMIT 1",
                rusqlite::params![trace_id, ts, tool_use_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(answer) = answer else { continue };
        let Some(output) = serde_json::from_str::<Value>(&answer).ok().and_then(|v| v["output"].as_str().map(str::to_owned)) else { continue };
        let Some((created_id, created_name)) = created_schedule(&output) else { continue };
        let Some(index) = rows_by_id.iter().position(|r| r.id == created_id) else { continue };
        if created_name.as_deref() != Some(rows_by_id[index].name.as_str()) {
            continue;
        }
        let Some(created_at) = sqlite_utc_ms(&rows_by_id[index].created_at) else { continue };
        if (created_at - ts).abs() > MATCH_WINDOW_MS {
            continue;
        }
        let row = rows_by_id.remove(index);
        let delivers = delivery_chat(db, &row).filter(|d| *d != trace_id);
        plans.push(Plan { id: row.id, name: row.name, delivers: delivers.is_some(), session_id: delivers.unwrap_or_else(|| trace_id.clone()), creator: trace_id });
    }
    plans.sort_by_key(|p| p.id);
    Ok(plans)
}

fn titles(db: &Connection, id: &str) -> Value {
    db.query_row("SELECT title FROM session_titles WHERE session_id=?", [id], |r| r.get::<_, String>(0)).optional().ok().flatten().map_or(Value::Null, Value::from)
}

fn view_of(db: &Connection, plans: &[Plan]) -> Value {
    Value::Array(
        plans
            .iter()
            .map(|p| {
                json!({"id":p.id,"name":p.name,"sessionId":p.session_id,"reason":if p.delivers {"delivers-to"} else {"creator"},"creator":p.creator,
                    "ownerTitle":titles(db,&p.session_id),"creatorTitle":titles(db,&p.creator)})
            })
            .collect(),
    )
}

pub async fn dry_run(State(s): State<Server>) -> Reply {
    let trace = s.home.join("session-trace.db");
    api::db(s, move |db| {
        let plans = plan(db, &trace);
        Ok(answer(StatusCode::OK, api::ok(json!({"dryRun":true,"plans":view_of(db, &plans)})).0))
    })
    .await
}

pub async fn link(State(s): State<Server>) -> Reply {
    let trace = s.home.join("session-trace.db");
    let out = api::db(s.clone(), move |db| {
        let plans = plan(db, &trace);
        let mut linked = 0;
        for p in &plans {
            linked += db.execute(
                "UPDATE schedules SET created_by_session_id=? WHERE id=? AND created_by_session_id IS NULL AND kind IN ('script','prompt')",
                rusqlite::params![p.session_id, p.id],
            ).unwrap_or(0);
        }
        Ok(answer(StatusCode::OK, api::ok(json!({"dryRun":false,"linked":linked,"plans":view_of(db, &plans)})).0))
    })
    .await?;
    announce(&s);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_created_schedule_in_every_wrapping() {
        let plain = r#"{"created":true,"schedule":{"id":7,"name":"N"}}"#;
        let wrapped = serde_json::to_string(&json!([{"type":"text","text":plain}])).unwrap();
        let stringy = serde_json::to_string(plain).unwrap();
        for text in [plain.to_owned(), wrapped, stringy, format!("ok: {plain} done")] {
            assert_eq!(created_schedule(&text), Some((7, Some("N".into()))), "{text}");
        }
        assert_eq!(created_schedule(r#"{"created":false,"schedule":{"id":7}}"#), None);
        assert_eq!(created_schedule(r#"{"created":true,"schedule":{"id":7.5}}"#), None);
        assert_eq!(created_schedule("[]"), None);
    }

    #[test]
    fn names_a_tool_by_its_last_segment() {
        assert_eq!(bare_tool_name("mcp__ppm-sessions__session_schedule_propose_script"), "session_schedule_propose_script");
        assert_eq!(bare_tool_name("ppm_sessions.schedule_save"), "schedule_save");
        assert_eq!(bare_tool_name("schedule_save"), "schedule_save");
    }
}
