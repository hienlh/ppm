//! Learning (ppm/154): PPM measuring how chats go and, in later phases, learning from it. Phase A is the run scorecard
//! (`scorecard.rs`): a grade per finished turn from what the session trace already sees, no model call, shown under a
//! chat's last turn when it was not clean and in the Learning window. ppm-rs only; design in
//! `plans/261215-ppm154-self-improving-agents-design.md`, user docs in `docs/learning.md`.
pub(crate) mod scorecard;

use crate::{
    api::{self, bad, ok, Reply},
    Server,
};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::get,
    Json, Router,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The tables, one statement per call: bun:sqlite and rusqlite both report only a batch's last error.
pub(crate) fn ensure_schema(db: &Connection) -> rusqlite::Result<()> {
    for sql in [
        "CREATE TABLE IF NOT EXISTS run_outcomes(
           id INTEGER PRIMARY KEY,
           session_id TEXT NOT NULL,
           project TEXT NOT NULL,
           provider_id TEXT NOT NULL,
           turn_id TEXT,
           origin TEXT NOT NULL,
           started_at INTEGER NOT NULL,
           ended_at INTEGER NOT NULL,
           grade TEXT NOT NULL CHECK (grade IN ('clean','rough','failed','cancelled')),
           end_kind TEXT NOT NULL,
           subtype TEXT,
           tool_errors INTEGER NOT NULL DEFAULT 0,
           errors INTEGER NOT NULL DEFAULT 0,
           approvals_denied INTEGER NOT NULL DEFAULT 0,
           hard_limits INTEGER NOT NULL DEFAULT 0,
           corrected INTEGER NOT NULL DEFAULT 0,
           cost_usd REAL,
           tokens_in INTEGER,
           tokens_out INTEGER,
           spec_slug TEXT,
           spec_task TEXT,
           spec_verdict TEXT)",
        "CREATE INDEX IF NOT EXISTS idx_run_outcomes_project ON run_outcomes(project, ended_at)",
        "CREATE INDEX IF NOT EXISTS idx_run_outcomes_session ON run_outcomes(session_id, id)",
    ] {
        db.execute(sql, [])?;
    }
    Ok(())
}

/// A deleted chat's graded turns go with it.
pub(crate) fn forget_session(db: &Connection, session: &str) -> rusqlite::Result<()> {
    db.execute("DELETE FROM run_outcomes WHERE session_id=?1", [session])?;
    Ok(())
}

/// A removed project's graded turns go with it.
pub(crate) fn forget_project(db: &Connection, project: &str) -> rusqlite::Result<()> {
    db.execute("DELETE FROM run_outcomes WHERE project=?1", [project])?;
    Ok(())
}

/// The sink a chat gives its trace recorder: grades and stores each finished turn off the chat's thread, then tells the
/// chat's tabs (`run_outcome`), every device (`learn:changed` on `/ws/global`, for the Learning window) and keeps the
/// row in the chat's state for the next greeting while the chat is idle. One writer per chat takes the events in the
/// order the trace saw them, so a correction never lands before the row it marks.
/// A row is keyed by the chat's id as its tabs and its greeting know it (`state.sessionId`, which follows a Claude
/// rename), never by the provider's own id: a Codex chat keeps its id while its thread has another.
pub(crate) fn chat_sink(
    server: Server,
    project: String,
    provider: &'static str,
    fallback_id: String,
    events: tokio::sync::broadcast::Sender<Value>,
    state: std::sync::Arc<std::sync::Mutex<Value>>,
) -> scorecard::ScoreSink {
    let queue: std::sync::Arc<std::sync::Mutex<(std::collections::VecDeque<scorecard::ScoreEvent>, bool)>> = Default::default();
    std::sync::Arc::new(move |event: scorecard::ScoreEvent| {
        {
            let mut q = queue.lock().unwrap();
            q.0.push_back(event);
            if q.1 {
                return; // the writer already running takes it next
            }
            q.1 = true;
        }
        let (server, project, fallback_id, events, state, queue) =
            (server.clone(), project.clone(), fallback_id.clone(), events.clone(), state.clone(), queue.clone());
        let work = move || loop {
            let Some(event) = ({
                let mut q = queue.lock().unwrap();
                let next = q.0.pop_front();
                if next.is_none() {
                    q.1 = false;
                }
                next
            }) else {
                return;
            };
            write_one(&server, &project, provider, &fallback_id, &events, &state, event);
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => drop(rt.spawn_blocking(work)),
            Err(_) => drop(std::thread::spawn(work)),
        }
    })
}

fn write_one(
    server: &Server,
    project: &str,
    provider: &str,
    fallback_id: &str,
    events: &tokio::sync::broadcast::Sender<Value>,
    state: &std::sync::Mutex<Value>,
    event: scorecard::ScoreEvent,
) {
    let db = match crate::storage::open_db_file(&server.home, &server.db_file, Some(server.db_id)) {
        Ok(db) => db,
        Err(e) => return log_warn!("learn", "scorecard: could not open the database: {e}"),
    };
    if !scorecard::enabled(&db) {
        return;
    }
    let id = state.lock().unwrap()["sessionId"].as_str().filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| fallback_id.to_owned());
    match event {
        scorecard::ScoreEvent::Finished(outcome) => match scorecard::insert(&db, &id, project, provider, &outcome) {
            Ok(row) => {
                let shown = if row["grade"] == "clean" { Value::Null } else { row.clone() };
                {
                    let mut s = state.lock().unwrap();
                    if s["phase"] == "idle" || s["phase"].is_null() {
                        s["runOutcome"] = shown;
                    }
                }
                let _ = events.send(json!({"type": "run_outcome", "sessionId": id, "outcome": row}));
                announce(server, project);
            }
            Err(e) => log_warn!("learn", "session={id} scorecard row not stored: {e}"),
        },
        scorecard::ScoreEvent::Corrected { turn_id } => match scorecard::mark_corrected(&db, &id, &turn_id) {
            Ok(Some(row)) => {
                // The line under the chat follows when it is about this very turn (a reload, or a turn that ended
                // before the correction reached the writer).
                let shown = {
                    let mut s = state.lock().unwrap();
                    let same = s["runOutcome"]["id"] == row["id"] || s["runOutcome"].is_null() && s["phase"] == "idle";
                    if same && (s["phase"] == "idle" || s["phase"].is_null()) {
                        s["runOutcome"] = row.clone();
                    }
                    same
                };
                if shown {
                    let _ = events.send(json!({"type": "run_outcome", "sessionId": id, "outcome": row}));
                }
                announce(server, project);
            }
            Ok(None) => {}
            Err(e) => log_warn!("learn", "session={id} correction not stored: {e}"),
        },
    }
}

/// `learn:changed` on `/ws/global`: the Learning window reads again.
pub(crate) fn announce(server: &Server, project: &str) {
    let _ = server.events.send(json!({"type": "learn:changed", "projects": [project]}).to_string());
}

/// The line under a chat's last turn after a reload: its newest row when that was not clean (`runOutcome` in the
/// greeting; null otherwise, while a turn runs, or with the scorecard off).
pub(crate) async fn greeting_outcome(server: &Server, session: String, idle: bool) -> Value {
    if !idle || session.is_empty() {
        return Value::Null;
    }
    // A row written before a rename the greeting already follows is under the provider's id.
    let canonical = server.chats.canonical_of(&session);
    api::db(server.clone(), move |db| {
        if !scorecard::enabled(db) {
            return Ok(Value::Null);
        }
        Ok(scorecard::latest_for_session(db, &[session.as_str(), canonical.as_str()])?.filter(|r| r["grade"] != "clean").unwrap_or(Value::Null))
    })
    .await
    .unwrap_or(Value::Null)
}

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/learn/runs", get(runs))
        .route("/api/learn/sessions/{id}/runs", get(session_runs))
        .route("/api/settings/learn", get(settings).put(set_settings))
}

/// `?project=<name>` (absent = every project), `?days=7|30|90` (default 7).
async fn runs(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let days = match q.get("days").map(String::as_str) {
        None => 7,
        Some(d) => d.parse::<i64>().ok().filter(|d| (1..=180).contains(d)).ok_or_else(|| bad("days must be 1 to 180"))?,
    };
    let project = q.get("project").filter(|p| !p.is_empty()).cloned();
    let since = jiff::Timestamp::now().as_millisecond() - days * DAY_MS;
    api::db(s, move |db| {
        let mut data = scorecard::summary(db, project.as_deref(), since, 200)?;
        data["days"] = json!(days);
        data["enabled"] = json!(scorecard::enabled(db));
        Ok(ok(data))
    })
    .await
}

async fn session_runs(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    api::db(s, move |db| Ok(ok(json!(scorecard::for_session(db, &id, 100)?)))).await
}

fn read_settings(db: &Connection) -> Value {
    json!({"scorecard": scorecard::enabled(db)})
}

async fn settings(State(s): State<Server>) -> Reply {
    api::db(s, |db| Ok(ok(read_settings(db)))).await
}

/// `{scorecard: bool}`; other keys are refused so a later phase's switches cannot be set before they exist.
async fn set_settings(State(s): State<Server>, headers: HeaderMap, Json(body): Json<Value>) -> Reply {
    let Some(map) = body.as_object() else { return Err(bad("expected an object")) };
    if let Some(key) = map.keys().find(|k| k.as_str() != "scorecard") {
        return Err(bad(format!("unknown setting: {key}")));
    }
    let scorecard = match map.get("scorecard") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(bad("scorecard must be true or false")),
    };
    let server = s.clone();
    let out = api::db(s, move |db| {
        let mut stored = crate::basic::settings_store::get(db, "learn")?.filter(Value::is_object).unwrap_or_else(|| json!({}));
        if let Some(on) = scorecard {
            stored["scorecard"] = json!(on);
        }
        crate::basic::settings_store::put(db, "learn", &stored)?;
        Ok(read_settings(db))
    })
    .await?;
    crate::basic::settings_store::announce(&server, &headers, "learn");
    Ok(ok(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::{to_bytes, Body}, http::Request};
    use tower::ServiceExt;

    async fn call(app: Router, method: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let req = req.body(body.map_or_else(Body::empty, |b| Body::from(b.to_string()))).unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// A Codex chat keeps its id while its thread has another: the row, the event and the greeting all use the chat's.
    #[tokio::test]
    async fn a_chat_sink_keys_its_rows_by_the_chat_id_and_tells_the_tabs() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        drop(crate::storage::open(tmp.path()).unwrap());
        let (events, mut rx) = tokio::sync::broadcast::channel(8);
        let state = std::sync::Arc::new(std::sync::Mutex::new(json!({"sessionId": "chat-1", "phase": "idle"})));
        let sink = chat_sink(s.clone(), "alpha".into(), "codex", "socket-id".into(), events, state.clone());
        let mut t = scorecard::Tally::new(jiff::Timestamp::now().as_millisecond() - 1000, "ws");
        t.see(&json!({"type": "error", "message": "boom"}));
        sink(scorecard::ScoreEvent::Finished(t.finish(Some("turn-1".into()), "done", jiff::Timestamp::now().as_millisecond())));
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        assert_eq!((event["type"].as_str(), event["sessionId"].as_str()), (Some("run_outcome"), Some("chat-1")));
        assert_eq!(event["outcome"]["grade"], "rough");
        assert_eq!(state.lock().unwrap()["runOutcome"]["sessionId"], "chat-1");
        assert_eq!(greeting_outcome(&s, "chat-1".into(), true).await["grade"], "rough");
        assert!(greeting_outcome(&s, "chat-1".into(), false).await.is_null(), "nothing while a turn runs");
    }

    /// A correction sent right behind the turn it marks lands after that turn's row, every time (one writer per chat).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_correction_right_behind_its_turn_is_never_lost() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        drop(crate::storage::open(tmp.path()).unwrap());
        let mut global = s.events.subscribe();
        let (events, _rx) = tokio::sync::broadcast::channel(64);
        let state = std::sync::Arc::new(std::sync::Mutex::new(json!({"sessionId": "chat-1", "phase": "streaming"})));
        let sink = chat_sink(s.clone(), "alpha".into(), "claude", "chat-1".into(), events, state);
        for n in 0..20 {
            let t = scorecard::Tally::new(1, "ws");
            sink(scorecard::ScoreEvent::Finished(t.finish(Some(format!("turn-{n}")), "done", 2)));
            sink(scorecard::ScoreEvent::Corrected { turn_id: format!("turn-{n}") });
        }
        let db = crate::storage::open(tmp.path()).unwrap();
        for _ in 0..100 {
            let done: i64 = db.query_row("SELECT count(*) FROM run_outcomes WHERE corrected=1", [], |r| r.get(0)).unwrap();
            if done == 20 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let rough: i64 = db.query_row("SELECT count(*) FROM run_outcomes WHERE corrected=1 AND grade='rough'", [], |r| r.get(0)).unwrap();
        assert_eq!(rough, 20, "every turn was stored before its correction");
        assert!(global.try_recv().unwrap().contains("\"learn:changed\""));
    }

    #[test]
    fn forgetting_a_project_keeps_other_projects_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        for p in ["alpha", "beta"] {
            scorecard::insert(&db, "s", p, "claude", &scorecard::Tally::new(1, "ws").finish(None, "done", 2)).unwrap();
        }
        forget_project(&db, "alpha").unwrap();
        let left: String = db.query_row("SELECT group_concat(project) FROM run_outcomes", [], |r| r.get(0)).unwrap();
        assert_eq!(left, "beta");
    }

    #[tokio::test]
    async fn runs_settings_and_session_rows_answer_over_http() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let app = routes().with_state(s.clone());
        {
            let db = crate::storage::open(tmp.path()).unwrap();
            let mut t = scorecard::Tally::new(jiff::Timestamp::now().as_millisecond() - 1000, "ws");
            t.see(&json!({"type": "done", "resultSubtype": "error_max_turns"}));
            let o = t.finish(Some("turn-1".into()), "done", jiff::Timestamp::now().as_millisecond());
            scorecard::insert(&db, "s1", "alpha", "claude", &o).unwrap();
        }
        let (status, body) = call(app.clone(), "GET", "/api/learn/runs?project=alpha&days=7", None).await;
        assert_eq!(status, 200);
        assert_eq!(body["data"]["totals"]["failed"], 1);
        assert_eq!(body["data"]["runs"][0]["grade"], "failed");
        assert_eq!(body["data"]["enabled"], true);
        assert_eq!(call(app.clone(), "GET", "/api/learn/runs?days=0", None).await.0, 400);
        let (_, rows) = call(app.clone(), "GET", "/api/learn/sessions/s1/runs", None).await;
        assert_eq!(rows["data"][0]["turnId"], "turn-1");
        let mut events = s.events.subscribe();
        let (status, set) = call(app.clone(), "PUT", "/api/settings/learn", Some(json!({"scorecard": false}))).await;
        assert_eq!((status, set["data"]["scorecard"].as_bool()), (200, Some(false)));
        assert!(events.try_recv().unwrap().contains("\"section\":\"learn\""));
        assert_eq!(call(app.clone(), "GET", "/api/settings/learn", None).await.1["data"]["scorecard"], false);
        assert_eq!(call(app.clone(), "PUT", "/api/settings/learn", Some(json!({"reflector": true}))).await.0, 400);
        assert_eq!(call(app, "PUT", "/api/settings/learn", Some(json!({"scorecard": "yes"}))).await.0, 400);
    }
}
