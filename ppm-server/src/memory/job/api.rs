//! `/api/memory/job`: the switch, what it may read, and what it proposed.

use super::{changed, clean, clean::Scanner, config, save, state, ENTRIES_PER_DAY, SETTINGS_KEY, USD_PER_DAY};
use crate::api::{bad, ok, Failure};
use crate::Server;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

pub(crate) fn routes() -> Router<Server> {
    Router::new().route("/api/memory/job", get(read).put(write)).route("/api/memory/job/all/{action}", post(all)).route("/api/memory/job/proposals/{id}/{action}", post(one))
}

fn internal(e: String) -> Failure {
    Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e)
}

async fn read(State(s): State<Server>) -> Result<Json<Value>, Failure> {
    let config = crate::api::db(s.clone(), |db| Ok(config(db))).await?;
    let scanner = clean::Gitleaks::default().available().await;
    let state = state::open(&s.home).map_err(internal)?;
    let day = chrono::Local::now().format("%Y-%m-%d").to_string();
    Ok(ok(json!({
        "config": config,
        "blocked": scanner.err(),
        "lastRun": state.get("status").map_err(internal)?.and_then(|t| serde_json::from_str::<Value>(&t).ok()),
        "lastDay": state.get("last_day").map_err(internal)?,
        "spentUsd": state.spent_on(&day).map_err(internal)?,
        "capUsd": USD_PER_DAY,
        "capEntries": ENTRIES_PER_DAY,
        "proposals": state.proposals(None, 100).map_err(internal)?,
    })))
}

fn names(v: &Value) -> Option<Vec<String>> {
    v.as_array()?.iter().map(|x| x.as_str().map(|s| s.trim().to_owned())).collect()
}

async fn write(State(s): State<Server>, Json(body): Json<Value>) -> Result<Json<Value>, Failure> {
    let (Some(enabled), Some(projects), Some(excluded)) = (body["enabled"].as_bool(), names(&body["includedProjects"]), names(&body["excludedSessions"])) else {
        return Err(bad("Expected enabled, includedProjects and excludedSessions."));
    };
    if excluded.iter().any(|e| e.len() < 8) {
        return Err(bad("An excluded chat needs at least the first 8 characters of its id."));
    }
    let now = chrono::Utc::now().timestamp_millis();
    let saved = crate::api::db(s.clone(), move |db| {
        let next = changed(&config(db), enabled, projects, excluded, now);
        crate::basic::settings_store::put(db, SETTINGS_KEY, &serde_json::to_value(&next)?)?;
        Ok(next)
    })
    .await?;
    Ok(ok(json!(saved)))
}

async fn act(s: &Server, state: &state::State, id: i64, action: &str) -> Result<(), String> {
    let now = chrono::Utc::now().timestamp_millis();
    match action {
        "save" => save::keep(s, state, id, now).await,
        "dismiss" => state.step(id, "proposed", "dismissed", now).and_then(|moved| if moved { Ok(()) } else { Err("This proposal was already decided.".into()) }),
        "undo" => save::undo(s, state, id, now).await,
        _ => Err("Unknown action.".into()),
    }
}

async fn one(State(s): State<Server>, Path((id, action)): Path<(i64, String)>) -> Result<Json<Value>, Failure> {
    let state = state::open(&s.home).map_err(internal)?;
    act(&s, &state, id, &action).await.map_err(bad)?;
    save::settle_card(&s, &state, chrono::Utc::now().timestamp_millis()).await.map_err(internal)?;
    Ok(ok(json!(state.proposal(id).map_err(internal)?)))
}

async fn all(State(s): State<Server>, Path(action): Path<String>) -> Result<Json<Value>, Failure> {
    if action != "save" && action != "dismiss" {
        return Err(bad("Unknown action."));
    }
    let state = state::open(&s.home).map_err(internal)?;
    let (mut done, mut failed) = (0, None);
    for p in state.proposals(Some("proposed"), 1000).map_err(internal)? {
        // One entry that cannot be saved must not keep the rest waiting.
        match act(&s, &state, p.id, &action).await {
            Ok(()) => done += 1,
            Err(e) => failed = Some(e),
        }
    }
    save::settle_card(&s, &state, chrono::Utc::now().timestamp_millis()).await.map_err(internal)?;
    match failed {
        Some(e) => Err(bad(e)),
        None => Ok(ok(json!({"done": done}))),
    }
}
