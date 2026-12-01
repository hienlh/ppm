//! Scheduled agents (`/api/schedules`): the routes, the overview each schedule goes out as, and
//! the scheduler in `scheduler.rs`. Prompt schedules are served; script and session schedules
//! answer 501 until they are built (docs/p8-schedules.md lists every gap).
pub(crate) mod cron;
mod edit;
mod notify;
mod owner;
mod problem;
mod run;
mod scheduler;
mod store;
mod view;

use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{any, get, patch, post},
    Json, Router,
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub(crate) use scheduler::{serve, State as Scheduler};

type Out = (StatusCode, Json<Value>);
type Reply = Result<Out, api::Failure>;

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/schedules", get(list).post(create))
        .route("/api/schedules/owners", any(backfill_unavailable))
        .route("/api/schedules/import", any(unavailable))
        .route("/api/schedules/{id}", get(read).patch(update).delete(remove))
        .route("/api/schedules/{id}/dismiss", post(dismiss))
        .route("/api/schedules/{id}/run-now", post(run_now))
        .route("/api/schedules/{id}/runs", get(runs))
        .route("/api/schedules/{id}/owner", patch(owner::set))
        .route("/api/schedules/{id}/export", any(unavailable))
        .route("/api/schedules/{id}/logs", any(unavailable))
        .route("/api/schedules/{id}/state", any(unavailable))
        .layer(axum::middleware::from_fn(numeric_ids))
}

/// The reference's id routes match digits only, so any other id is no schedule route at all: a GET
/// falls to the app shell and every other method to the router's plain 404.
async fn numeric_ids(req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    use axum::response::IntoResponse;
    let first = req.uri().path().strip_prefix("/api/schedules/").and_then(|rest| rest.split('/').next()).unwrap_or("");
    if first.is_empty() || matches!(first, "owners" | "import") || first.bytes().all(|b| b.is_ascii_digit()) {
        return next.run(req).await;
    }
    if req.method() == axum::http::Method::GET {
        return crate::app_shell(req.uri().clone(), req.headers().clone()).await;
    }
    (StatusCode::NOT_FOUND, "404 Not Found").into_response()
}

pub(super) fn answer(status: StatusCode, v: Value) -> Out {
    (status, Json(v))
}
pub(super) fn fail(status: StatusCode, message: &str) -> Out {
    (status, Json(json!({"ok":false,"error":message})))
}
fn refused(e: edit::EditError) -> Out {
    let message = e.problems.join("\n");
    (StatusCode::from_u16(e.status).unwrap(), Json(json!({"ok":false,"error":message,"problems":e.problems})))
}
fn announce(s: &Server) {
    let _ = s.events.send(json!({"type":"schedules:changed"}).to_string());
}
async fn unavailable() -> Out {
    fail(StatusCode::NOT_IMPLEMENTED, "Feature unavailable in this build")
}
async fn backfill_unavailable() -> Out {
    fail(StatusCode::NOT_IMPLEMENTED, "Linking schedules to chats from the session trace is unavailable in this build")
}
/// The schedule an id names; a non-numeric path segment is not a schedule route at all.
fn numeric(id: &str) -> Option<i64> {
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.parse().ok()).flatten()
}
fn missing() -> Out {
    fail(StatusCode::NOT_FOUND, "Schedule not found")
}
/// The JSON object a write sent, or `None` for anything else.
fn read_body(bytes: &Bytes) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(o)) => Some(o),
        _ => None,
    }
}

async fn list(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let active = s.schedules.active();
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
        Ok(answer(StatusCode::OK, api::ok(Value::Array(view::overviews(db, &active, rows)?)).0))
    })
    .await
}

async fn read(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let active = s.schedules.active();
    api::db(s, move |db| {
        let Some(id) = numeric(&id) else { return Ok(missing()) };
        Ok(match store::get(db, id)? {
            Some(row) => answer(StatusCode::OK, api::ok(view::overviews(db, &active, vec![row])?.remove(0)).0),
            None => missing(),
        })
    })
    .await
}

async fn create(State(s): State<Server>, bytes: Bytes) -> Reply {
    let Some(body) = read_body(&bytes) else {
        return Ok(fail(StatusCode::BAD_REQUEST, "The body must be a JSON object"));
    };
    let kind = body.get("kind").filter(|k| !k.is_null());
    if kind.is_some_and(|k| k == "session" || k == "script") {
        return Ok(fail(StatusCode::NOT_IMPLEMENTED, &format!("A {} schedule is unavailable in this build", kind.unwrap().as_str().unwrap())));
    }
    let active = s.schedules.active();
    let out = api::db(s.clone(), move |db| {
        let new = match edit::new_schedule(&body) {
            Ok(n) => n,
            Err(e) => return Ok(refused(e)),
        };
        let provider = view::default_provider(db);
        let creator = match body.get("created_by_session_id").filter(|v| !v.is_null()) {
            None => None,
            Some(Value::String(v)) if owner::chat_id(v) => Some(v.clone()),
            Some(_) => return Ok(refused(edit::EditError { problems: vec!["created_by_session_id must be a chat id".into()], status: 400 })),
        };
        db.execute(
            "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,permission_mode,max_turns,timeout_ms,enabled,next_fire_at,kind,mode,description,created_by_session_id) VALUES(?,?,?,?,?,?,?,?,?,?,'prompt','tick',?,?)",
            rusqlite::params![new.name, new.cron_expr, provider, new.project_path, new.prompt, new.permission_mode.as_deref().unwrap_or("bypassPermissions"), new.max_turns, new.timeout_ms, new.enabled as i64, new.next_fire_at, new.description, creator],
        )?;
        let row = store::get(db, db.last_insert_rowid())?.unwrap();
        Ok(answer(StatusCode::CREATED, api::ok(view::overviews(db, &active, vec![row])?.remove(0)).0))
    })
    .await?;
    if out.0.is_success() {
        announce(&s);
        s.schedules.rearm();
    }
    Ok(out)
}

async fn update(State(s): State<Server>, Path(id): Path<String>, bytes: Bytes) -> Reply {
    let active = s.schedules.active();
    let out = api::db(s.clone(), move |db| {
        let Some(id) = numeric(&id) else { return Ok(missing()) };
        let Some(current) = store::get(db, id)? else { return Ok(missing()) };
        let Some(body) = read_body(&bytes) else {
            return Ok(fail(StatusCode::BAD_REQUEST, "The body must be a JSON object"));
        };
        if current["kind"] != "prompt" {
            return Ok(fail(StatusCode::NOT_IMPLEMENTED, &format!("A {} schedule is unavailable in this build", current["kind"].as_str().unwrap_or(""))));
        }
        let changes = match edit::changes(&current, &body) {
            Ok(c) => c,
            Err(e) => return Ok(refused(e)),
        };
        store::update(db, id, &changes)?;
        let row = store::get(db, id)?.unwrap();
        Ok(answer(StatusCode::OK, api::ok(view::overviews(db, &active, vec![row])?.remove(0)).0))
    })
    .await?;
    if out.0.is_success() {
        announce(&s);
        s.schedules.rearm();
    }
    Ok(out)
}

async fn remove(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let out = api::db(s.clone(), move |db| {
        let Some(id) = numeric(&id) else { return Ok(missing()) };
        if store::get(db, id)?.is_none() {
            return Ok(missing());
        }
        db.execute("DELETE FROM schedules WHERE id=?", [id])?;
        Ok(answer(StatusCode::OK, api::ok(json!(true)).0))
    })
    .await?;
    if out.0.is_success() {
        announce(&s);
        s.schedules.rearm();
    }
    Ok(out)
}

async fn dismiss(State(s): State<Server>, Path(id): Path<String>, bytes: Bytes) -> Reply {
    let active = s.schedules.active();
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
        Ok(answer(StatusCode::OK, api::ok(view::overviews(db, &active, vec![row])?.remove(0)).0))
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
        Err(message) => fail(StatusCode::BAD_REQUEST, &message),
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
