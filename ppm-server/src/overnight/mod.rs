//! Overnight mode (ppm/162): AI agents keep developing a project while the user sleeps, on what is left of the
//! subscriptions' windows. Design: `plans/261215-ppm162-overnight-mode-design.md`.
//!
//! - `settings`: a project's settings and who may change what (only a person raises autonomy).
//! - `danger` + `policy`: the dangerous list and what each autonomy level does with a call.
//! - `budget`: what an account may spend tonight.
//! - `store`: the tables.
//! - `hook`: the check every tool call of a night's chat goes through.
//! - `night`: the controller that plans, starts, watches and ends a night, and its cards and report.
//!
//! These routes are not merged into the PPM Assistant's in-process route table (`assistant/settings_route.rs`), so
//! no AI tool can reach them; a request from an AI chat's shell (`x-ppm-ai-chat: 1`) is treated as an AI too.

pub(crate) mod budget;
pub(crate) mod danger;
#[cfg(test)]
mod e2e_tests;
pub(crate) mod hook;
pub(crate) mod night;
pub(crate) mod policy;
pub(crate) mod settings;
pub(crate) mod store;
pub(crate) mod tools;
pub(crate) mod worktree;

use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::{get, post},
    Router,
};
use serde_json::{json, Value};
use settings::{Actor, Settings};
use std::collections::HashMap;

pub(crate) use store::ensure_schema;

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/overnight/status", get(status))
        .route("/api/overnight/projects/{name}/settings", get(read_settings).put(write_settings))
        .route("/api/overnight/nights", get(list_nights))
        .route("/api/overnight/nights/{id}", get(read_night))
        .route("/api/overnight/nights/{id}/stop", post(stop_night))
        .route("/api/overnight/waiting/{id}/dismiss", post(dismiss))
}

pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Who is asking: an AI chat's shell says so (`x-ppm-ai-chat: 1`); anything else with the token is a person.
fn actor(headers: &HeaderMap) -> Actor {
    if headers.get("x-ppm-ai-chat").and_then(|v| v.to_str().ok()) == Some("1") {
        Actor::Ai
    } else {
        Actor::Person
    }
}

pub(crate) fn announce(s: &Server, project: &str) {
    let _ = s.events.send(json!({"type": "overnight:changed", "project": project}).to_string());
}

/// For the host's nightly poweroff watcher: true while a night is armed or running and its wake time is ahead.
async fn status(State(s): State<Server>) -> api::Reply {
    let now = now_ms();
    let nights = api::db(s, move |db| Ok(store::open_nights(db)?)).await?;
    let live: Vec<&store::Night> =
        nights.iter().filter(|n| matches!(n.state.as_str(), "armed" | "running") && n.wake_at > now).collect();
    let until = live.iter().map(|n| n.wake_at).max();
    Ok(api::ok(json!({
        "active": !live.is_empty(),
        "until": until,
        "reason": if live.is_empty() { Value::Null } else { json!(format!("Overnight is working on {}", live.iter().map(|n| n.project.as_str()).collect::<Vec<_>>().join(", "))) },
        "nights": nights.iter().map(|n| json!({"id": n.id, "project": n.project, "state": n.state, "autonomy": n.autonomy.key(), "startsAt": n.starts_at, "wakeAt": n.wake_at})).collect::<Vec<_>>(),
    })))
}

fn settings_json(project: &str, s: &Settings) -> Value {
    json!({
        "project": project,
        "settings": s,
        "badge": s.autonomy.badge(),
        "latestWake": settings::LATEST_WAKE,
        "providers": settings::PROVIDERS,
        "categories": danger::Category::ALL.iter().map(|c| json!({"key": c.key(), "label": c.label(), "on": !s.dangerous.off.contains(c)})).collect::<Vec<_>>(),
    })
}

async fn read_settings(State(s): State<Server>, Path(name): Path<String>) -> api::Reply {
    api::db(s, move |db| {
        api::project_path(db, &name)?;
        let st = store::load_settings(db, &name)?;
        Ok(api::ok(settings_json(&name, &st)))
    })
    .await
}

async fn write_settings(State(s): State<Server>, Path(name): Path<String>, headers: HeaderMap, raw: Bytes) -> api::Reply {
    let new: Settings = serde_json::from_slice(&raw).map_err(|e| api::bad(format!("Invalid settings: {e}")))?;
    let who = actor(&headers);
    let project = name.clone();
    let saved = api::db(s.clone(), move |db| {
        api::project_path(db, &project)?;
        let by = if who == Actor::Person { "user" } else { "ai" };
        Ok(store::save_settings(db, &project, new, who, by, now_ms())?)
    })
    .await?;
    match saved {
        Ok(st) => {
            announce(&s, &name);
            Ok(api::ok(settings_json(&name, &st)))
        }
        Err(e) => Err(api::Failure(axum::http::StatusCode::FORBIDDEN, e)),
    }
}

pub(crate) fn night_json(db: &rusqlite::Connection, n: &store::Night) -> rusqlite::Result<Value> {
    let items = store::items(db, &n.id)?;
    let waiting = store::events(db, &n.id, Some(&["deferred"]))?;
    let outbound = store::events(db, &n.id, Some(&["outbound", "refused"]))?;
    Ok(json!({
        "id": n.id,
        "project": n.project,
        "night": n.night,
        "state": n.state,
        "autonomy": n.autonomy.key(),
        "badge": n.autonomy.badge(),
        "startsAt": n.starts_at,
        "wakeAt": n.wake_at,
        "approvedBy": n.approved_by,
        "endedAt": n.ended_at,
        "endReason": n.end_reason,
        "budget": n.budget,
        "planCard": n.plan_card,
        "reportCard": n.report_card,
        "items": items.iter().map(|i| json!({
            "id": i.id, "slug": i.slug, "kind": i.kind, "title": i.title, "why": i.why, "brief": i.brief,
            "taskId": i.task_id, "branch": i.branch, "baseSha": i.base_sha, "worktree": i.worktree,
            "sessionId": i.session_id, "accountId": i.account_id, "state": i.state, "runs": i.runs, "result": i.result,
        })).collect::<Vec<_>>(),
        "waiting": waiting,
        "outbound": outbound,
    }))
}

async fn list_nights(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> api::Reply {
    let project = q.get("project").cloned();
    api::db(s, move |db| {
        let list = store::nights(db, project.as_deref(), 30)?;
        let out: Vec<Value> = list.iter().map(|n| night_json(db, n)).collect::<rusqlite::Result<_>>()?;
        Ok(api::ok(json!(out)))
    })
    .await
}

async fn read_night(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    api::db(s, move |db| {
        let n = store::night_by_id(db, &id)?.ok_or_else(|| api::missing("night"))?;
        let events = store::events(db, &n.id, None)?;
        let mut v = night_json(db, &n)?;
        v["events"] = json!(events);
        Ok(api::ok(v))
    })
    .await
}

/// A person stops a night: running chats are stopped, the report is written as for the wake time.
async fn stop_night(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    let night = api::db(s.clone(), move |db| Ok(store::night_by_id(db, &id)?)).await?.ok_or_else(|| api::missing("night"))?;
    night::finish(&s, &night, "stopped", "You stopped the night.").await;
    announce(&s, &night.project);
    Ok(api::ok(json!({"stopped": true})))
}

async fn dismiss(State(s): State<Server>, Path(id): Path<i64>, headers: HeaderMap) -> api::Reply {
    if actor(&headers) == Actor::Ai {
        return Err(api::Failure(axum::http::StatusCode::FORBIDDEN, "Only a person decides what waited for the morning.".into()));
    }
    let project = api::db(s.clone(), move |db| {
        let project: Option<String> = rusqlite::OptionalExtension::optional(db.query_row(
            "SELECT n.project FROM overnight_events e JOIN overnight_nights n ON n.id=e.night_id WHERE e.id=?1 AND e.kind='deferred'",
            [id],
            |r| r.get(0),
        ))?;
        let project = project.ok_or_else(|| api::missing("waiting entry"))?;
        store::dismiss_waiting(db, id, "dismissed")?;
        Ok(project)
    })
    .await?;
    announce(&s, &project);
    Ok(api::ok(json!({"dismissed": true})))
}
