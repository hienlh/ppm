//! Overnight mode (ppm/162): AI agents keep developing a project while the user sleeps, on what is left of the
//! subscriptions' windows. Design: `plans/261215-ppm162-overnight-mode-design.md`.
//!
//! - `settings`: a project's settings and who may change what (only a person raises autonomy).
//! - `danger` + `policy`: the dangerous list and what each autonomy level does with a call.
//! - `budget`: what an account may spend tonight.
//! - `store`: the tables.
//! - `hook`: the check every tool call of a night's chat goes through.
//! - `night`: the controller that plans, starts, watches and ends a night, and its cards and report.
//! - `raise`: No limits and a dangerous category switched off, which only a person's press on a card applies.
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
pub(crate) mod raise;
mod scope;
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

/// Who is asking: an AI chat's shell says so (`x-ppm-ai-chat: 1`); anything else with the token may be a person.
/// That is a hint, not proof (a chat's own `curl` can leave the header out), so the riskiest changes
/// (`settings::needs_confirm`) are never made by a request at all: they raise a card a person must press (`raise`),
/// and `/api/overnight/` is a hard limit for every chat's shell.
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

fn settings_json(project: &str, s: &Settings, pending: Option<String>) -> Value {
    json!({
        "pendingCard": pending,
        "project": project,
        "settings": s,
        "badge": s.autonomy.badge(),
        "latestWake": settings::LATEST_WAKE,
        "providers": settings::PROVIDERS,
        "categories": danger::Category::ALL.iter().map(|c| json!({"key": c.key(), "label": c.label(), "on": !s.dangerous.off.contains(c)})).collect::<Vec<_>>(),
    })
}

async fn read_settings(State(s): State<Server>, Path(name): Path<String>) -> api::Reply {
    raise::apply_now(&s).await;
    api::db(s, move |db| {
        api::project_path(db, &name)?;
        let st = store::load_settings(db, &name)?;
        Ok(api::ok(settings_json(&name, &st, raise::pending(db, &name)?)))
    })
    .await
}

async fn write_settings(State(s): State<Server>, Path(name): Path<String>, headers: HeaderMap, raw: Bytes) -> api::Reply {
    let mut body: Value = serde_json::from_slice(&raw).map_err(|e| api::bad(format!("Invalid settings: {e}")))?;
    // The project's name typed in Settings' confirm dialog; No limits and switching a category off need it before
    // their card is even raised.
    let confirm = body.as_object_mut().and_then(|o| o.remove("confirm")).and_then(|v| v.as_str().map(str::to_owned));
    let new: Settings = serde_json::from_value(body).map_err(|e| api::bad(format!("Invalid settings: {e}")))?;
    let who = actor(&headers);
    let confirmed = confirm.as_deref() == Some(name.as_str());
    let project = name.clone();
    let forbidden = |e: String| api::Failure(axum::http::StatusCode::FORBIDDEN, e);
    let (old, raises) = api::db(s.clone(), {
        let (project, new) = (project.clone(), new.clone());
        move |db| {
            api::project_path(db, &project)?;
            let old = store::load_settings(db, &project)?;
            let raises = settings::needs_confirm(&old, &new);
            Ok((old, raises))
        }
    })
    .await?;
    if raises && who == Actor::Person {
        // The typed name is still needed to raise the card; anything else wrong with the settings is said now.
        settings::apply(&old, new.clone(), Actor::Person, confirmed).map_err(forbidden)?;
        let card = raise::ask(&s, &name, &old, &new).await.map_err(forbidden)?;
        let mut out = settings_json(&name, &old, Some(card.clone()));
        out["pending"] = json!({"cardId": card});
        return Ok(api::ok(out));
    }
    let saved = api::db(s.clone(), move |db| {
        // A request is never "the user": Settings and a chat's own `curl` send the same thing.
        let by = if who == Actor::Person { "request" } else { "ai" };
        Ok(store::save_settings(db, &project, new, who, confirmed, by, None, now_ms())?)
    })
    .await?;
    match saved {
        Ok(st) => {
            announce(&s, &name);
            let pending = api::db(s.clone(), {
                let name = name.clone();
                move |db| Ok(raise::pending(db, &name)?)
            })
            .await?;
            Ok(api::ok(settings_json(&name, &st, pending)))
        }
        Err(e) => Err(forbidden(e)),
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

#[cfg(test)]
mod route_tests {
    use super::*;
    use axum::{body::Body, http::Request, http::StatusCode};
    use tower::ServiceExt;

    async fn put(app: &Router, body: Value, ai_header: bool) -> (StatusCode, Value) {
        let mut req = Request::put("/api/overnight/projects/demo/settings").header("content-type", "application/json");
        if ai_header {
            req = req.header("x-ppm-ai-chat", "1");
        }
        let resp = app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let status = resp.status();
        let json: Value = serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap_or(Value::Null);
        (status, json)
    }

    async fn press(s: &Server, card: &str, option: &str) -> (StatusCode, Value) {
        let app = crate::assistant::routes().with_state(s.clone());
        let req = Request::post(format!("/api/assistant/cards/{card}/choose")).header("content-type", "application/json");
        let resp = app.oneshot(req.body(Body::from(json!({"optionId": option}).to_string())).unwrap()).await.unwrap();
        let status = resp.status();
        (status, serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap_or(Value::Null))
    }

    async fn get(app: &Router) -> Value {
        let resp = app.clone().oneshot(Request::get("/api/overnight/projects/demo/settings").body(Body::empty()).unwrap()).await.unwrap();
        serde_json::from_slice::<Value>(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap()["data"].clone()
    }

    fn demo() -> (tempfile::TempDir, Server, Router) {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path().join("home"));
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [tmp.path().to_string_lossy()]).unwrap();
        drop(db);
        let app = routes().with_state(s.clone());
        (tmp, s, app)
    }

    /// Review H1 round 2: no request reaches No limits or switches a dangerous category off, whatever it carries (a
    /// chat's own `curl` leaves the AI header out and can type the project's name too). It raises a card; only a
    /// person's press on that card applies the change, and the level then reads as set by the user, on a card.
    #[tokio::test]
    async fn no_limits_and_switching_a_category_off_wait_for_a_persons_press_on_a_card() {
        let (_tmp, s, app) = demo();
        let mut on = serde_json::to_value(Settings { enabled: true, ..Settings::default() }).unwrap();
        let (st, body) = put(&app, on.clone(), false).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["settings"]["levelSet"], Value::Null, "the level did not change");
        let mut md = on.clone();
        md["autonomy"] = json!("manager_decides");
        let (_, body) = put(&app, md, false).await;
        assert_eq!(body["data"]["settings"]["levelSet"]["by"], "request", "a request with no AI header is never the user");

        on["autonomy"] = json!("no_limits");
        let (st, body) = put(&app, on.clone(), false).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
        assert!(body.to_string().contains("confirm"), "{body}");
        assert_eq!(put(&app, json!({"confirm": "demo", "autonomy": "no_limits", "enabled": true}), true).await.0, StatusCode::FORBIDDEN, "an AI chat never");
        let mut wrong = on.clone();
        wrong["confirm"] = json!("other");
        assert_eq!(put(&app, wrong, false).await.0, StatusCode::FORBIDDEN);

        // With the typed name: a card, and nothing changed yet.
        on["confirm"] = json!("demo");
        on["levelSet"] = json!({"by": "user", "at": 1});
        let (st, body) = put(&app, on.clone(), false).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let card = body["data"]["pending"]["cardId"].as_str().expect("a raise card").to_owned();
        assert_eq!(body["data"]["settings"]["autonomy"], "manager_decides");
        assert_eq!(get(&app).await["pendingCard"], card.as_str());
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        let stored = crate::assistant::card_store::read(&db, &card).unwrap().unwrap();
        assert_eq!(stored["kind"], "needs_decision");
        assert_eq!(stored["okOffered"], true, "the card is pressable: {stored}");
        assert!(stored["body"].as_str().unwrap().contains("If you did not ask for this, press Keep"));

        // A person presses Allow in PPM: the settings change, set by the user on a card.
        let (st, body) = press(&s, &card, raise::ALLOW).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let now = get(&app).await;
        assert_eq!(now["settings"]["autonomy"], "no_limits");
        assert_eq!(now["settings"]["levelSet"]["by"], "user");
        assert_eq!(now["settings"]["levelSet"]["via"], "ppm");
        assert_eq!(now["pendingCard"], Value::Null);
        assert_eq!(crate::assistant::card_store::read(&db, &card).unwrap().unwrap()["answer"]["applied"], "yes");

        // Switching a category off: Keep leaves it on.
        let mut off_push = now["settings"].clone();
        off_push["dangerous"]["off"] = json!(["push"]);
        assert_eq!(put(&app, off_push.clone(), false).await.0, StatusCode::FORBIDDEN, "the typed name is still asked first");
        off_push["confirm"] = json!("demo");
        let keep = put(&app, off_push.clone(), false).await.1["data"]["pending"]["cardId"].as_str().unwrap().to_owned();
        assert_eq!(press(&s, &keep, raise::KEEP).await.0, StatusCode::OK);
        assert_eq!(get(&app).await["settings"]["dangerous"]["off"], json!([]));
        assert_eq!(crate::assistant::card_store::read(&db, &keep).unwrap().unwrap()["answer"]["applied"], "kept");

        // Two cards for the same change: the second press finds the settings moved on and changes nothing.
        let a = put(&app, off_push.clone(), false).await.1["data"]["pending"]["cardId"].as_str().unwrap().to_owned();
        let b = put(&app, off_push.clone(), false).await.1["data"]["pending"]["cardId"].as_str().unwrap().to_owned();
        assert_ne!(a, b);
        assert_eq!(press(&s, &a, raise::ALLOW).await.0, StatusCode::OK);
        assert_eq!(get(&app).await["settings"]["dangerous"]["off"], json!(["push"]));
        assert_eq!(press(&s, &b, raise::ALLOW).await.0, StatusCode::OK);
        assert_eq!(crate::assistant::card_store::read(&db, &b).unwrap().unwrap()["answer"]["applied"], "stale");
    }

    /// An answer PPM did not take from a press (written into the table some other way) is not applied.
    #[tokio::test]
    async fn an_answer_that_is_not_a_press_is_refused() {
        let (_tmp, s, app) = demo();
        put(&app, serde_json::to_value(Settings { enabled: true, ..Settings::default() }).unwrap(), false).await;
        let card = put(&app, json!({"confirm": "demo", "autonomy": "no_limits", "enabled": true}), false).await.1["data"]["pending"]["cardId"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        let forged = json!({"choice": {"id": "allow", "label": "Allow"}, "by": "user", "channel": "assistant"});
        assert!(crate::assistant::card_store::cas(&mut db, &card, "open", "answered", Some(&forged), 5).unwrap().ok);
        assert_eq!(get(&app).await["settings"]["autonomy"], "off");
        assert_eq!(crate::assistant::card_store::read(&db, &card).unwrap().unwrap()["answer"]["applied"], "refused");
    }
}
