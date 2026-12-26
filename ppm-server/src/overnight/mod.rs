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
// The night runs drive a fake Claude CLI written as an executable script.
#[cfg(all(test, unix))]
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

/// Who is asking: a request on an AI chat's own token, or one whose shell says so (`x-ppm-ai-chat: 1`), is an AI;
/// anything else with the user's token may be a person. The header is a hint, not proof (a chat's own `curl` can leave
/// it out), so a change that lets the nights do more
/// (`settings::loosenings`) is never made by a request at all: it raises a card a person must press (`raise`), and
/// `/api/overnight/` is a hard limit for every chat's shell.
fn actor(headers: &HeaderMap, ext: &axum::http::Extensions) -> Actor {
    if crate::chat_cli_token::from_ai_chat(headers, ext) {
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

async fn write_settings(
    State(s): State<Server>,
    Path(name): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    raw: Bytes,
) -> api::Reply {
    let mut body: Value = serde_json::from_slice(&raw).map_err(|e| api::bad(format!("Invalid settings: {e}")))?;
    // The project's name typed in Settings' confirm dialog; No limits and switching a category off need it before
    // their card is even raised.
    let confirm = body.as_object_mut().and_then(|o| o.remove("confirm")).and_then(|v| v.as_str().map(str::to_owned));
    let new: Settings = serde_json::from_value(body).map_err(|e| api::bad(format!("Invalid settings: {e}")))?;
    let who = actor(&headers, &ext);
    let confirmed = confirm.as_deref() == Some(name.as_str());
    let project = name.clone();
    let forbidden = |e: String| api::Failure(axum::http::StatusCode::FORBIDDEN, e);
    let (old, raises) = api::db(s.clone(), {
        let (project, new) = (project.clone(), new.clone());
        move |db| {
            api::project_path(db, &project)?;
            let old = store::load_settings(db, &project)?;
            let raises = !settings::card_lines(&old, &new).is_empty();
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
    let saved = api::db(s.clone(), move |db| Ok(save_request(db, &project, new, who, confirmed, now_ms())?)).await?;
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

/// Saves a request's settings that raised no card, judged again on the settings as they are when written, in one write
/// transaction (review L1 round 3): the settings read before may have been tightened since, and writing this request
/// over them would loosen them with no card.
fn save_request(db: &rusqlite::Connection, project: &str, new: Settings, who: Actor, confirmed: bool, now: i64) -> rusqlite::Result<Result<Settings, String>> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    if who == Actor::Person && !settings::card_lines(&store::load_settings(&tx, project)?, &new).is_empty() {
        return Ok(Err("Overnight's settings changed while this was being saved; reload them and try again".to_owned()));
    }
    // A request is never "the user": Settings and a chat's own `curl` send the same thing.
    let by = if who == Actor::Person { "request" } else { "ai" };
    let saved = store::save_settings(&tx, project, new, who, confirmed, by, None, now)?;
    tx.commit()?;
    Ok(saved)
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

async fn dismiss(State(s): State<Server>, Path(id): Path<i64>, headers: HeaderMap, ext: axum::http::Extensions) -> api::Reply {
    if actor(&headers, &ext) == Actor::Ai {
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

    /// A request that came in on a chat token carries `Caller::Chat` and no header: still an AI.
    #[test]
    fn ai_chat_checks_honour_caller_without_header() {
        let none = axum::http::Extensions::new();
        let mut chat = axum::http::Extensions::new();
        chat.insert(crate::chat_cli_token::Caller::Chat { session: "s".into(), project: "demo".into() });
        assert_eq!(actor(&HeaderMap::new(), &chat), Actor::Ai);
        assert_eq!(actor(&HeaderMap::new(), &none), Actor::Person);
        let mut header = HeaderMap::new();
        header.insert("x-ppm-ai-chat", "1".parse().unwrap());
        assert_eq!(actor(&header, &none), Actor::Ai, "an older CLI's header still counts");
    }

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

    /// A press from an open PPM window: the tab is registered as connected to `/ws/global` and names itself.
    async fn press(s: &Server, card: &str, option: &str) -> (StatusCode, Value) {
        std::mem::forget(crate::assistant::user_devices::TABS.register("route-test-tab".into(), None));
        press_as(s, card, option, json!({"optionId": option, "clientId": "route-test-tab"})).await
    }

    async fn press_as(s: &Server, card: &str, _option: &str, body: Value) -> (StatusCode, Value) {
        let app = crate::assistant::routes().with_state(s.clone());
        let req = Request::post(format!("/api/assistant/cards/{card}/choose")).header("content-type", "application/json");
        let resp = app.oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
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
    /// Puts `body` and presses Allow on the card it raises; answers the card's id.
    async fn put_and_allow(s: &Server, app: &Router, body: Value) -> String {
        let (st, reply) = put(app, body, false).await;
        assert_eq!(st, StatusCode::OK, "{reply}");
        let card = reply["data"]["pending"]["cardId"].as_str().unwrap_or_else(|| panic!("a raise card: {reply}")).to_owned();
        assert_eq!(press(s, &card, raise::ALLOW).await.0, StatusCode::OK);
        card
    }

    #[tokio::test]
    async fn no_limits_and_switching_a_category_off_wait_for_a_persons_press_on_a_card() {
        let (_tmp, s, app) = demo();
        let mut on = serde_json::to_value(Settings { enabled: true, ..Settings::default() }).unwrap();
        put_and_allow(&s, &app, on.clone()).await;
        assert_eq!(get(&app).await["settings"]["enabled"], true);
        assert_eq!(get(&app).await["settings"]["levelSet"], Value::Null, "the level did not change");
        let mut md = on.clone();
        md["autonomy"] = json!("manager_decides");
        put_and_allow(&s, &app, md).await;
        assert_eq!(get(&app).await["settings"]["levelSet"]["by"], "user", "set by the user, on a card");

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

        // A request with the token but no open PPM window cannot press it, whatever tab id it names (review H1 round 3).
        for body in [json!({"optionId": raise::ALLOW}), json!({"optionId": raise::ALLOW, "clientId": "not-a-live-tab"})] {
            let (st, reply) = press_as(&s, &card, raise::ALLOW, body).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{reply}");
            assert!(reply.to_string().contains("open PPM window"), "{reply}");
        }
        assert_eq!(get(&app).await["pendingCard"], card.as_str(), "still waiting");
        // A person presses Allow in PPM: the settings change, set by the user on a card.
        let (st, body) = press(&s, &card, raise::ALLOW).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let now = get(&app).await;
        assert_eq!(now["settings"]["autonomy"], "no_limits");
        assert_eq!(now["settings"]["levelSet"]["by"], "user");
        assert_eq!(now["settings"]["levelSet"]["via"], "ppm");
        assert_eq!(now["pendingCard"], Value::Null);
        let answer = &crate::assistant::card_store::read(&db, &card).unwrap().unwrap()["answer"];
        assert_eq!(answer["applied"], "yes");
        assert_eq!(answer["clientId"], "route-test-tab", "the answer keeps the tab that pressed");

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

    /// An answer PPM did not take from a press (written into the table some other way) is not applied: one from
    /// another channel, and one stamped `ppm` without the tab that pressed.
    #[tokio::test]
    async fn an_answer_that_is_not_a_press_is_refused() {
        let (_tmp, s, app) = demo();
        put_and_allow(&s, &app, serde_json::to_value(Settings { enabled: true, ..Settings::default() }).unwrap()).await;
        let mut db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        for forged in [
            json!({"choice": {"id": "allow", "label": "Allow"}, "by": "user", "channel": "assistant"}),
            json!({"choice": {"id": "allow", "label": "Allow"}, "by": "user", "channel": "ppm"}),
        ] {
            let card = put(&app, json!({"confirm": "demo", "autonomy": "no_limits", "enabled": true}), false).await.1["data"]["pending"]["cardId"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(crate::assistant::card_store::cas(&mut db, &card, "open", "answered", Some(&forged), 5).unwrap().ok);
            assert_eq!(get(&app).await["settings"]["autonomy"], "off");
            assert_eq!(crate::assistant::card_store::read(&db, &card).unwrap().unwrap()["answer"]["applied"], "refused");
        }
    }

    /// Review M2 round 3: a request without the AI header (a person, or a chat's own `curl`) saves only what tightens.
    /// Every change that lets nights do more raises a card, and a chat with the header is refused outright.
    #[tokio::test]
    async fn every_loosening_waits_for_a_press_and_tightening_saves_at_once() {
        let (_tmp, s, app) = demo();
        let mut base = Settings { enabled: true, weekly_cap: 20.0, ..Settings::default() };
        base.dangerous.extra_commands.push("make release".into());
        base.dangerous.extra_paths.push("deploy/".into());
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            store::save_settings(&db, "demo", base.clone(), settings::Actor::Person, true, "user", None, 0).unwrap().unwrap();
        }
        let base = serde_json::to_value(&base).unwrap();
        let change = |f: &dyn Fn(&mut Value)| {
            let mut v = base.clone();
            f(&mut v);
            v
        };
        let loosen: Vec<(&str, Value)> = vec![
            ("Off → Manager decides", change(&|v| v["autonomy"] = json!("manager_decides"))),
            ("clearing the user's commands", change(&|v| v["dangerous"]["extraCommands"] = json!([]))),
            ("clearing the user's paths", change(&|v| v["dangerous"]["extraPaths"] = json!([]))),
            ("a manager entry in the manager's name", change(&|v| v["dangerous"]["managerCommands"] = json!([{"value": "seed", "reason": "x"}]))),
            ("a bigger weekly cap", change(&|v| v["weeklyCap"] = json!(60.0))),
            ("more chats per item", change(&|v| v["maxChildren"] = json!(base["maxChildren"].as_u64().unwrap() + 1))),
            ("a later wake time", change(&|v| v["wakeAt"] = json!("07:40"))),
        ];
        for (what, body) in &loosen {
            let (st, reply) = put(&app, body.clone(), false).await;
            assert_eq!(st, StatusCode::OK, "{what}: {reply}");
            assert!(reply["data"]["pending"]["cardId"].is_string(), "{what} raises a card: {reply}");
            assert_eq!(get(&app).await["settings"], base_settings(&base), "{what} changed nothing yet");
            // The manager may add its own entry with a reason (`settings::apply`); a request may not write one for it.
            if !what.contains("manager") {
                let (st, reply) = put(&app, body.clone(), true).await;
                assert_eq!(st, StatusCode::FORBIDDEN, "{what} from an AI chat: {reply}");
            }
        }
        // Tightening saves at once, with no card.
        let (st, reply) = put(&app, change(&|v| v["weeklyCap"] = json!(10.0)), false).await;
        assert_eq!(st, StatusCode::OK, "{reply}");
        assert!(reply["data"]["pending"].is_null(), "{reply}");
        assert_eq!(get(&app).await["settings"]["weeklyCap"], 10.0);
    }

    /// Review L1 round 4: a request judged against settings that were then tightened is refused when it is written,
    /// not saved over them (the check and the write share one transaction).
    #[tokio::test]
    async fn a_request_judged_before_a_tightening_is_not_written_over_it() {
        let (_tmp, s, _app) = demo();
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        let old = Settings { enabled: true, weekly_cap: 20.0, ..Settings::default() };
        store::save_settings(&db, "demo", old.clone(), Actor::Person, true, "user", None, 0).unwrap().unwrap();
        // The request was judged against weeklyCap 20 (no change, so no card); the user then lowered it to 10.
        let tightened = Settings { weekly_cap: 10.0, ..old.clone() };
        save_request(&db, "demo", tightened, Actor::Person, false, 1).unwrap().unwrap();
        let stale = save_request(&db, "demo", old.clone(), Actor::Person, false, 2).unwrap();
        assert!(stale.unwrap_err().contains("changed while this was being saved"));
        assert_eq!(store::load_settings(&db, "demo").unwrap().weekly_cap, 10.0);
    }

    /// The stored settings as `GET` shows them, for comparing.
    fn base_settings(v: &Value) -> Value {
        let mut v = v.clone();
        v.as_object_mut().unwrap().remove("levelSet");
        v["levelSet"] = Value::Null;
        v
    }
}
