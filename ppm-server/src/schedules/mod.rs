//! Scheduled agents (`/api/schedules`): the routes, the overview each schedule goes out as, and
//! the scheduler in `scheduler.rs` covering prompt, script, and session schedules (see
//! `docs/p8-schedules.md`).
pub(crate) mod cron;
mod backfill;
mod codex_guard;
pub(crate) mod definition;
mod dispatch;
pub(crate) mod edit;
mod notify;
pub(crate) mod owner;
mod pause_notice;
mod problem;
pub(crate) mod proposals;
pub(crate) mod providers;
pub(crate) use providers::{insert_provider_session, record_provider};
mod run;
pub(crate) mod run_block;
pub(crate) use run_block::neutralize_ppm_tags;
pub(crate) mod scheduler;
mod script;
mod script_routes;
pub(crate) mod secrets;
pub(crate) mod session;
pub(crate) mod store;
pub(crate) mod task_milestones;
pub(crate) mod task_reminder;
pub(crate) mod view;

use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, patch, post},
    Json, Router,
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub(crate) use scheduler::{serve, stop, State as Scheduler};

type Out = (StatusCode, Json<Value>);
type Reply = Result<Out, api::Failure>;

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/schedules", get(list).post(create))
        .route("/api/tasks/{id}/reminders", post(task_reminder::create))
        .route("/api/schedules/owners", get(backfill::dry_run).post(backfill::link))
        .route("/api/schedules/import", post(script_routes::import))
        .route("/api/schedules/{id}", get(read).patch(update).delete(remove))
        .route("/api/schedules/{id}/dismiss", post(dismiss))
        .route("/api/schedules/{id}/run-now", post(run_now))
        .route("/api/schedules/{id}/runs", get(runs))
        .route("/api/schedules/{id}/owner", patch(owner::set))
        .route("/api/schedules/{id}/export", get(script_routes::export))
        .route("/api/schedules/{id}/logs", get(script_routes::logs))
        .route("/api/schedules/{id}/state", get(script_routes::get_state).put(script_routes::put_state))
        .method_not_allowed_fallback(crate::static_files::unmatched_req)
        .layer(axum::middleware::from_fn(numeric_ids))
        // Bun's own limit is 128 MiB; a 1 MB script and a 2 MB state both fit and are refused by their own rules.
        .layer(axum::extract::DefaultBodyLimit::max(128 * 1024 * 1024))
}

/// The reference's id routes match digits only, so any other id is no schedule route at all: GET/HEAD
/// fall to the app shell and every other method to the router's plain 404.
async fn numeric_ids(req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    let first = req.uri().path().strip_prefix("/api/schedules/").and_then(|rest| rest.split('/').next()).unwrap_or("");
    if first.is_empty() || matches!(first, "owners" | "import") || first.bytes().all(|b| b.is_ascii_digit()) {
        return next.run(req).await;
    }
    crate::static_files::unmatched_default(req.method().clone(), req.uri().clone(), req.headers().clone()).await
}

pub(super) fn answer(status: StatusCode, v: Value) -> Out {
    (status, Json(v))
}
pub(super) fn fail(status: StatusCode, message: &str) -> Out {
    (status, Json(json!({"ok":false,"error":message})))
}
pub(super) fn refused(e: edit::EditError) -> Out {
    let message = e.problems.join("\n");
    (StatusCode::from_u16(e.status).unwrap(), Json(json!({"ok":false,"error":message,"problems":e.problems})))
}
/// A session schedule's refusal as the route answers it.
fn session_failure(e: session::Error) -> Out {
    match e {
        session::Error::Edit(problems) => refused(edit::EditError { problems, status: 400 }),
        session::Error::Refused { code, message } => {
            let status = match code {
                "limit" => StatusCode::CONFLICT,
                "not_found" => StatusCode::NOT_FOUND,
                _ => StatusCode::BAD_REQUEST,
            };
            (status, Json(json!({"ok":false,"error":message,"code":code})))
        }
    }
}
pub use task_reminder::after_task_write;
pub(crate) fn announce(s: &Server) {
    let _ = s.events.send(json!({"type":"schedules:changed"}).to_string());
}
/// `schedules:changed` for a schedule running its course (it came due, was delivered, finished, failed or was paused),
/// not for one made, edited, moved or deleted (a one-shot that finished is deleted, so its end is `announce`d: its
/// place in the chat is free for a task time that waited for one). Open windows read the list again on both; the task-time pass
/// (`task_milestones::follow_task_writes`) acts only on the second, because a run changes none of what it looks at.
pub(crate) fn announce_run(s: &Server) {
    let _ = s.events.send(json!({"type":"schedules:changed","run":true}).to_string());
}
/// The schedule an id names; a non-numeric path segment is not a schedule route at all.
pub(super) fn numeric(id: &str) -> Option<i64> {
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.parse().ok()).flatten()
}
pub(super) fn missing() -> Out {
    fail(StatusCode::NOT_FOUND, "Schedule not found")
}
/// The JSON object a write sent, or `None` for anything else.
pub(super) fn read_body(bytes: &Bytes) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(o)) => Some(o),
        _ => None,
    }
}

/// What the schedule routes read once for a response: the scheduler's state, and the open chats' modes, which these
/// routes (not the task-reminder route or the tools) answer a session schedule's mode from (`chatTargetMode`).
fn live_for_routes(s: &Server) -> scheduler::Live {
    let mut live = s.schedules.live();
    live.chats = Some(s.chats.chat_target_states());
    live
}

async fn list(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let live = live_for_routes(&s);
    let home = s.home.clone();
    api::db(s, move |db| {
        let id_ok = |v: &str| (8..=64).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if q.get("session").is_some_and(|v| !id_ok(v)) {
            return Ok(fail(StatusCode::BAD_REQUEST, "session must be a chat id"));
        }
        let uuid = |v: &str| uuid::Uuid::parse_str(v).is_ok() && v.len() == 36;
        if q.get("task").is_some_and(|v| !uuid(v)) {
            return Ok(fail(StatusCode::BAD_REQUEST, "task must be a task id"));
        }
        let rows = if let Some(session) = q.get("session") {
            view::chat_schedules(db, session)?
        } else if let Some(task) = q.get("task") {
            store::query(db, "SELECT * FROM schedules WHERE task_id=? ORDER BY id", [task])?
        } else {
            store::query(db, "SELECT * FROM schedules ORDER BY id", [])?
        };
        let enabled_only = q.get("enabledOnly").is_some_and(|v| v == "true");
        let rows: Vec<Value> = rows.into_iter().filter(|r| !enabled_only || r["enabled"] == 1).collect();
        Ok(answer(StatusCode::OK, api::ok(Value::Array(view::overviews(db, &home, &live, rows)?)).0))
    })
    .await
}

async fn read(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let live = live_for_routes(&s);
    let home = s.home.clone();
    api::db(s, move |db| {
        let Some(id) = numeric(&id) else { return Ok(missing()) };
        Ok(match store::get(db, id)? {
            Some(row) => answer(StatusCode::OK, api::ok(view::overviews(db, &home, &live, vec![row])?.remove(0)).0),
            None => missing(),
        })
    })
    .await
}

/// `insertSchedule`: every column a new schedule has, answering its id.
pub(crate) fn insert(db: &rusqlite::Connection, new: &edit::NewSchedule, provider: &str, creator: Option<&str>) -> rusqlite::Result<i64> {
    db.execute(
        "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,max_turns,timeout_ms,enabled,next_fire_at,kind,mode,description,script,inputs_json,input_values_json,secrets_enc,timezone,created_by_session_id) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![new.name, new.cron_expr, provider, new.project_path, new.prompt, new.permission_mode.as_deref().unwrap_or("bypassPermissions"), new.max_turns, new.timeout_ms, new.enabled as i64, new.next_fire_at, new.kind, new.mode, new.description, new.script, new.inputs_json, new.input_values_json, new.secrets_enc, new.timezone, creator],
    )?;
    Ok(db.last_insert_rowid())
}

async fn create(State(s): State<Server>, bytes: Bytes) -> Reply {
    let Some(body) = read_body(&bytes) else {
        return Ok(fail(StatusCode::BAD_REQUEST, "The body must be a JSON object"));
    };
    let kind = body.get("kind").filter(|k| !k.is_null());
    let live = live_for_routes(&s);
    let home = s.home.clone();
    let session_kind = kind.is_some_and(|k| k == "session");
    let out = api::db(s.clone(), move |db| {
        if session_kind {
            return Ok(match session::create(db, &body) {
                Ok(id) => {
                    let row = store::get(db, id)?.unwrap();
                    answer(StatusCode::CREATED, api::ok(view::overviews(db, &home, &live, vec![row])?.remove(0)).0)
                }
                Err(e) => session_failure(e),
            });
        }
        let new = match edit::new_schedule(&body, &home) {
            Ok(n) => n,
            Err(e) => return Ok(refused(e)),
        };
        let provider = view::default_provider(db);
        let creator = match body.get("created_by_session_id").filter(|v| !v.is_null()) {
            None => None,
            Some(Value::String(v)) if owner::chat_id(v) => Some(v.clone()),
            Some(_) => return Ok(refused(edit::EditError { problems: vec!["created_by_session_id must be a chat id".into()], status: 400 })),
        };
        let id = insert(db, &new, &provider, creator.as_deref())?;
        let row = store::get(db, id)?.unwrap();
        Ok(answer(StatusCode::CREATED, api::ok(view::overviews(db, &home, &live, vec![row])?.remove(0)).0))
    })
    .await?;
    if out.0.is_success() {
        announce(&s);
        s.schedules.rearm();
    }
    Ok(out)
}

async fn update(State(s): State<Server>, Path(id): Path<String>, bytes: Bytes) -> Reply {
    let live = live_for_routes(&s);
    let home = s.home.clone();
    let out = api::db(s.clone(), move |db| {
        let Some(id) = numeric(&id) else { return Ok(missing()) };
        let Some(current) = store::get(db, id)? else { return Ok(missing()) };
        let Some(body) = read_body(&bytes) else {
            return Ok(fail(StatusCode::BAD_REQUEST, "The body must be a JSON object"));
        };
        if current["kind"] == "session" {
            return Ok(match session::patch(db, &current, &body) {
                Ok(_) => answer(StatusCode::OK, api::ok(view::overviews(db, &home, &live, vec![store::get(db, id)?.unwrap()])?.remove(0)).0),
                Err(e) => session_failure(e),
            });
        }
        let changes = match edit::changes(&current, &body, &home) {
            Ok(c) => c,
            Err(e) => return Ok(refused(e)),
        };
        // The always-on process would find the tick's still there and fail to start.
        let to_always_on = changes.iter().any(|(k, v)| *k == "mode" && matches!(v, rusqlite::types::Value::Text(t) if t == "always-on"));
        if to_always_on && current["mode"] == "tick" && live.scripts.contains_key(&id) {
            return Ok(fail(StatusCode::CONFLICT, "This schedule is running now; change its mode when the run has ended"));
        }
        store::update(db, id, &changes)?;
        let row = store::get(db, id)?.unwrap();
        Ok(answer(StatusCode::OK, api::ok(view::overviews(db, &home, &live, vec![row])?.remove(0)).0))
    })
    .await?;
    if out.0.is_success() {
        announce(&s);
        s.schedules.rearm();
    }
    Ok(out)
}

async fn remove(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let home = s.home.clone();
    let schedules = s.schedules.clone();
    let Some(id) = numeric(&id) else { return Ok(missing()) };
    let Some(schedule) = api::db(s.clone(), move |db| Ok(store::get(db, id)?)).await? else { return Ok(missing()) };
    let script = schedule["kind"] == "script";
    if script {
        // Off first, so nothing starts it again; then its process is gone before its row is.
        if schedule["enabled"].as_i64() == Some(1) {
            api::db(s.clone(), move |db| Ok(store::update(db, id, &[("enabled", rusqlite::types::Value::Integer(0))])?)).await?;
        }
        script::always_on::stop(&s, id).await;
        if let Some(child) = schedules.script(id) {
            child.stop("it was deleted", std::time::Duration::from_secs(5)).await;
        }
    }
    api::db(s.clone(), move |db| {
        db.execute("DELETE FROM schedules WHERE id=?", [id])?;
        if script {
            script::files::remove_run_dir(&home, id);
            schedules.drop_ring(id);
        }
        Ok(())
    })
    .await?;
    announce(&s);
    s.schedules.rearm();
    Ok(answer(StatusCode::OK, api::ok(json!(true)).0))
}

async fn dismiss(State(s): State<Server>, Path(id): Path<String>, bytes: Bytes) -> Reply {
    let live = live_for_routes(&s);
    let home = s.home.clone();
    let out = api::db(s.clone(), move |db| {
        let Some(id) = numeric(&id) else { return Ok(missing()) };
        let Some(schedule) = store::get(db, id)? else { return Ok(missing()) };
        let key = read_body(&bytes).and_then(|b| match b.get("key") {
            Some(Value::Null) => Some(None),
            Some(Value::String(k)) => Some(Some(k.clone())),
            _ => None,
        });
        let Some(key) = key else {
            return Ok(fail(StatusCode::BAD_REQUEST, "key must be the problem's key or null"));
        };
        if let Some(key) = &key {
            let last = store::last_run(db, id)?;
            if problem::key(&schedule, last.as_ref(), chrono::Utc::now().timestamp_millis()).as_deref() != Some(key.as_str()) {
                return Ok(fail(StatusCode::CONFLICT, "That problem is no longer the schedule's current one"));
            }
        }
        db.execute("UPDATE schedules SET attention_dismissed=? WHERE id=?", rusqlite::params![key, id])?;
        let row = store::get(db, id)?.unwrap();
        Ok(answer(StatusCode::OK, api::ok(view::overviews(db, &home, &live, vec![row])?.remove(0)).0))
    })
    .await?;
    if out.0.is_success() {
        announce(&s);
    }
    Ok(out)
}

async fn run_now(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let Some(id) = numeric(&id) else { return Ok(missing()) };
    let known = api::db(s.clone(), move |db| Ok(store::get(db, id)?)).await?;
    if known.is_none() {
        return Ok(missing());
    }
    Ok(match scheduler::run_now(&s, id).await {
        Ok(started) => answer(StatusCode::OK, api::ok(started).0),
        Err(scheduler::Failure::Busy(message)) => fail(StatusCode::CONFLICT, &message),
        Err(scheduler::Failure::Plain(message)) => fail(StatusCode::BAD_REQUEST, &message),
    })
}

async fn runs(State(s): State<Server>, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>) -> Reply {
    api::db(s, move |db| {
        let Some(id) = numeric(&id) else { return Ok(missing()) };
        if store::get(db, id)?.is_none() {
            return Ok(missing());
        }
        // `Math.min(Number(limit ?? 20) || 20, 200)`: a negative limit reaches SQLite, which reads it as none.
        let n = q.get("limit").map_or(20.0, |v| view::js_number(v));
        let limit = (if n.is_nan() || n == 0.0 { 20.0 } else { n }).min(200.0) as i64;
        Ok(answer(StatusCode::OK, api::ok(Value::Array(store::runs(db, id, limit)?)).0))
    })
    .await
}
