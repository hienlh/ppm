//! Learning (ppm/154): PPM measuring how chats go and, in later phases, learning from it. Phase A is the run scorecard
//! (`scorecard.rs`): a grade per finished turn from what the session trace already sees, no model call, shown under a
//! chat's last turn when it was not clean and in the Learning window. ppm-rs only; design in
//! `plans/261215-ppm154-self-improving-agents-design.md`, user docs in `docs/learning.md`.
pub(crate) mod adopt;
pub(crate) mod auto_save;
pub(crate) mod cards;
pub(crate) mod daily;
pub(crate) mod effects;
pub(crate) mod items;
pub(crate) mod ledger;
pub(crate) mod lint;
pub(crate) mod one_shot;
pub(crate) mod reflect;
pub(crate) mod runner;
pub(crate) mod schema;
pub(crate) mod scorecard;
pub(crate) mod settings;
pub(crate) mod skills;
pub(crate) mod triggers;
pub(crate) mod turn_text;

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
use rusqlite::{Connection, OptionalExtension};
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
        // Schema 8 (phase C): each lesson's measured effect, the newest 30 per lesson.
        "CREATE TABLE IF NOT EXISTS learn_effects(
           id INTEGER PRIMARY KEY,
           item_id TEXT NOT NULL,
           computed_at INTEGER NOT NULL,
           runs_before INTEGER NOT NULL,
           runs_after INTEGER NOT NULL,
           rate_before REAL,
           rate_after REAL,
           corr_before INTEGER NOT NULL,
           corr_after INTEGER NOT NULL,
           in_play INTEGER NOT NULL,
           verdict TEXT NOT NULL,
           runs_since INTEGER NOT NULL DEFAULT 0,
           confounded_with INTEGER NOT NULL DEFAULT 0,
           line TEXT NOT NULL DEFAULT '')",
        "CREATE INDEX IF NOT EXISTS idx_learn_effects_item ON learn_effects(item_id, id)",
    ] {
        db.execute(sql, [])?;
    }
    // Schema 8: which lessons were in force for a run, and which it used (`effects::in_force_json`).
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('run_outcomes') WHERE name='in_force_json')", [], |r| r.get::<_, bool>(0))? {
        db.execute("ALTER TABLE run_outcomes ADD COLUMN in_force_json TEXT", [])?;
    }
    // Schema 8: Claude's running totals, so a row keeps only its own turn's cost and tokens (`scorecard::insert`).
    // Rows stored before held the running total itself; they are put right once, when the columns arrive. One
    // transaction: the columns' presence is what says it was done, so a stop halfway must leave neither.
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('run_outcomes') WHERE name='cost_total_usd')", [], |r| r.get::<_, bool>(0))? {
        let tx = db.unchecked_transaction()?;
        for sql in [
            "ALTER TABLE run_outcomes ADD COLUMN cost_total_usd REAL",
            "ALTER TABLE run_outcomes ADD COLUMN tokens_in_total INTEGER",
            "ALTER TABLE run_outcomes ADD COLUMN tokens_out_total INTEGER",
        ] {
            tx.execute(sql, [])?;
        }
        scorecard::backfill_turn_parts(&tx)?;
        tx.commit()?;
    }
    schema::ensure_d(db)
}

/// A deleted chat's graded turns go with it.
pub(crate) fn forget_session(db: &Connection, session: &str) -> rusqlite::Result<()> {
    db.execute("DELETE FROM run_outcomes WHERE session_id=?1", [session])?;
    triggers::forget(session);
    items::forget_session(db, session)
}

/// A removed project's graded turns go with it.
pub(crate) fn forget_project(db: &Connection, project: &str) -> rusqlite::Result<()> {
    db.execute("DELETE FROM run_outcomes WHERE project=?1", [project])?;
    items::forget_project(db, project)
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
            // A panic in one row must not leave the writer marked running, or this chat's scorecard stops until restart.
            let wrote = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                write_one(&server, &project, provider, &fallback_id, &events, &state, event)
            }));
            if wrote.is_err() {
                log_warn!("learn", "session={fallback_id} scorecard row dropped: the writer panicked");
            }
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
    let st = settings::read(&db);
    if !st.scorecard {
        return;
    }
    let reflector = st.reflector;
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
                announce_chat(server, project, &id);
                if reflector {
                    triggers::note(&id, project, &row);
                }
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
                announce_chat(server, project, &id);
                if reflector {
                    triggers::note(&id, project, &row);
                }
            }
            Ok(None) => {}
            Err(e) => log_warn!("learn", "session={id} correction not stored: {e}"),
        },
    }
}

/// The morning digest's Learning line: how many lessons wait on the person (proposed and not yet saved to rules).
/// None when nothing waits, so the digest says nothing.
pub(crate) fn digest_line(db: &Connection) -> Option<Value> {
    let waiting: i64 = db
        .query_row("SELECT count(*) FROM learn_items WHERE status='proposed' AND base_revision IS NULL", [], |r| r.get(0))
        .ok()?;
    (waiting > 0).then(|| json!({"waiting": waiting}))
}

/// `learn:changed` on `/ws/global`: the Learning window reads again.
pub(crate) fn announce(server: &Server, project: &str) {
    let _ = server.events.send(json!({"type": "learn:changed", "projects": [project]}).to_string());
}

/// `learn:changed` for the turns of one chat: it also names the chat, so the line under every other open chat, which
/// shows only its own chat's lessons, knows it has nothing to read again.
fn announce_chat(server: &Server, project: &str, session: &str) {
    let _ = server.events.send(json!({"type": "learn:changed", "projects": [project], "sessions": [session]}).to_string());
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
        .route("/api/learn/items", get(list_items))
        .route("/api/learn/items/{id}/{action}", axum::routing::post(item_action))
        .route("/api/learn/turn", axum::routing::post(learn_turn))
        .route("/api/learn/effects/run", axum::routing::post(run_effects))
        .route("/api/learn/room", get(room))
        .route("/api/learn/ledger", get(ledger_list))
        .route("/api/learn/ledger/{id}/undo", axum::routing::post(ledger_undo))
        .route("/api/learn/unused", get(unused_list))
        .route("/api/learn/daily/{action}", axum::routing::post(daily_action))
        .route("/api/learn/sessions/{id}/lessons", get(session_lessons))
}

/// `?item=<id>&target=memory|agent_rules|project_rules`: how full that place is, and what is in force there with each
/// one's effect line, so Save can ask which lesson to retire when it is full.
async fn room(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let id = q.get("item").cloned().unwrap_or_default();
    let target = q.get("target").and_then(|t| reflect::Target::parse(t)).ok_or_else(|| bad("target must be skill, memory, agent_rules or project_rules"))?;
    api::db(s, move |db| {
        let it = items::get(db, &id)?.ok_or_else(|| api::Failure(axum::http::StatusCode::NOT_FOUND, "No such lesson".into()))?;
        Ok(ok(effects::room(db, &it, target)?))
    })
    .await
}

/// The ledger (phase D5): `?project=<name>`, `?since=<ms>`, newest first, 200 at most.
async fn ledger_list(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let project = q.get("project").filter(|p| !p.is_empty()).cloned();
    let since = q.get("since").and_then(|v| v.parse::<i64>().ok());
    api::db(s, move |db| Ok(ok(json!({"entries": ledger::list(db, project.as_deref(), since, 200)?})))).await
}

/// Undo one change in the ledger: a person's press, never an AI's.
async fn ledger_undo(State(s): State<Server>, Path(id): Path<i64>) -> Reply {
    let out = ledger::undo(&s, id).await?;
    daily::refresh(&s).await;
    Ok(ok(out))
}

/// Lessons in force nobody used for 30 days (`?project=<name>`), offered for archive. Empty when offers are off.
async fn unused_list(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let project = q.get("project").filter(|p| !p.is_empty()).cloned();
    api::db(s, move |db| {
        if !settings::read(db).archive_offers {
            return Ok(ok(json!({"items": []})));
        }
        let mut list: Vec<Value> = ledger::unused(db, jiff::Timestamp::now().as_millisecond())?
            .into_iter()
            .filter(|i| project.as_deref().is_none_or(|p| i["project"] == p))
            .collect();
        effects::attach(db, &mut list)?;
        Ok(ok(json!({"items": list})))
    })
    .await
}

/// Measure every lesson now rather than at the next daily run (Learning → Learned → Measure now). SQL only.
async fn run_effects(State(s): State<Server>) -> Reply {
    let (measured, cards) = effects::run_now(&s).await?;
    Ok(ok(json!({"measured": measured, "retireCards": cards})))
}

/// `?project=<name>` (absent = every project), `?status=proposed,adopted,…` (absent = every status). Held rules lines
/// are read back first, so a rules card decided anywhere shows here at once.
async fn list_items(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let project = q.get("project").filter(|p| !p.is_empty()).cloned();
    let statuses: Vec<String> = q.get("status").map(|v| v.split(',').map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned).collect()).unwrap_or_default();
    let server = s.clone();
    let (data, changed) = api::db(s, move |db| {
        let changed = adopt::reconcile(db)?;
        let st: Vec<&str> = statuses.iter().map(String::as_str).collect();
        let mut list = items::list(db, project.as_deref(), &st, 500)?;
        effects::attach(db, &mut list)?;
        let (usd, calls) = items::spent(db, &items::today())?;
        let cfg = settings::read(db);
        Ok((json!({"items": list, "spend": {"usd": usd, "calls": calls, "capUsd": cfg.daily_usd, "maxCalls": items::MAX_REVIEWS_PER_DAY}, "settings": cfg.to_json()}), changed))
    })
    .await?;
    for p in changed {
        announce(&server, &p);
    }
    Ok(ok(data))
}

/// `save` (`{target, lesson?, retire?}`), `reject`, `retire`, `keep`, `restore`, `lock` (`{locked}`): a person's press,
/// never an AI's.
/// A body is optional: Not useful, Remove and Restore carry none, and a client may still label the empty body JSON.
async fn item_action(State(s): State<Server>, Path((id, action)): Path<(String, String)>, body: axum::body::Bytes) -> Reply {
    let body: Value = if body.iter().all(u8::is_ascii_whitespace) {
        Value::Null
    } else {
        serde_json::from_slice(&body).map_err(|e| bad(format!("expected a JSON body: {e}")))?
    };
    let out = match action.as_str() {
        "save" => {
            let (target, lesson, retire) = (body["target"].as_str().unwrap_or("memory"), body["lesson"].as_str().map(str::to_owned), body["retire"].as_str().map(str::to_owned));
            adopt::save_replacing(&s, &id, target, lesson, retire, "ppm").await?
        }
        "reject" => adopt::reject(&s, &id, "ppm").await?,
        // Remove, Keep and Lock answer the lesson's retire card too, if one is open (phase C).
        "retire" => effects::answer_retire(&s, &id, "remove", "ppm").await?.1,
        "keep" => effects::answer_retire(&s, &id, "keep", "ppm").await?.1,
        "restore" => adopt::restore(&s, &id).await?,
        // Archive a lesson nobody used for 30 days (phase D5): the person's press on the offer; Undo in the ledger.
        "archive" => adopt::retire_by(&s, &id, "unused", "person").await?,
        "lock" if body["locked"] != false => effects::answer_retire(&s, &id, "lock", "ppm").await?.1,
        "lock" => adopt::lock(&s, &id, false).await?,
        _ => return Err(api::Failure(axum::http::StatusCode::NOT_FOUND, "Unknown action".into())),
    };
    // The day's card shows what still waits (phase D3).
    daily::refresh(&s).await;
    Ok(ok(out))
}

/// The "Lessons today" card's buttons (phase D3): `save-all`, `review-each`. A person's press.
async fn daily_action(State(s): State<Server>, Path(action): Path<String>) -> Reply {
    let said = match action.as_str() {
        "save-all" => daily::save_all(&s, "ppm").await?,
        "review-each" => daily::review_each(&s).await?,
        _ => return Err(api::Failure(axum::http::StatusCode::NOT_FOUND, "Unknown action".into())),
    };
    Ok(ok(json!({"said": said})))
}

/// The line under a chat (phase D3): lessons suggested from it that wait, and what PPM saved from it on its own today.
async fn session_lessons(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    // A Codex tab asks by its thread's id after the first turn; the lessons are under the chat's own id.
    let canonical = s.chats.canonical_of(&id);
    api::db(s, move |db| {
        let mut ids = crate::basic::sessions::session_aliases_in_db(db, &id)?;
        for alias in crate::basic::sessions::session_aliases_in_db(db, &canonical)? {
            if !ids.contains(&alias) {
                ids.push(alias);
            }
        }
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        Ok(ok(daily::for_session(db, &ids)?))
    })
    .await
}

/// Learn from this turn: the chat's newest graded turn reviewed now (one call), whatever its grade. The day's budget
/// holds; the switch, the 6-hour clock and the back-off do not.
async fn learn_turn(State(s): State<Server>, Json(body): Json<Value>) -> Reply {
    let session = body["sessionId"].as_str().filter(|v| !v.is_empty()).ok_or_else(|| bad("sessionId is required"))?.to_owned();
    let canonical = s.chats.canonical_of(&session);
    let (sess, can) = (session.clone(), canonical.clone());
    // A Codex chat's tab may name it by its thread; its rows are keyed by the chat's own id.
    let run = api::db(s.clone(), move |db| {
        let by_thread: Option<String> =
            db.query_row("SELECT id FROM codex_sessions WHERE thread_id=?1", [&sess], |r| r.get(0)).optional()?;
        let mut ids = vec![sess.as_str(), can.as_str()];
        ids.extend(by_thread.as_deref());
        Ok(scorecard::latest_for_session(db, &ids)?)
    })
        .await?
        .ok_or_else(|| api::Failure(axum::http::StatusCode::NOT_FOUND, "This chat has no finished turn to learn from yet".into()))?;
    let ask = runner::Ask {
        session: run["sessionId"].as_str().unwrap_or(&session).to_owned(),
        project: run["project"].as_str().unwrap_or("").to_owned(),
        run,
        manual: true,
    };
    let verdict = runner::review(&s, one_shot::claude_one_shot(s.clone()), ask).await;
    let mut out = json!({"verdict": verdict.name()});
    match &verdict {
        runner::Verdict::Lesson(item) => {
            cards::raise(&s, item).await;
            out["item"] = item.clone();
        }
        runner::Verdict::Failed(m) => out["message"] = json!(m),
        _ => {}
    }
    Ok(ok(out))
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
    settings::read(db).to_json()
}

async fn settings(State(s): State<Server>) -> Reply {
    api::db(s, |db| Ok(ok(read_settings(db)))).await
}

/// The keys in `settings.rs`; a body with any other key, or a wrong value, is refused whole.
async fn set_settings(State(s): State<Server>, headers: HeaderMap, Json(body): Json<Value>) -> Reply {
    let mut probe = serde_json::Map::new();
    settings::patch(&mut probe, &body).map_err(bad)?;
    let server = s.clone();
    let out = api::db(s, move |db| {
        let mut stored = crate::basic::settings_store::get(db, "learn")?
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        settings::patch(&mut stored, &body).map_err(bad)?;
        crate::basic::settings_store::put(db, "learn", &Value::Object(stored))?;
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

    /// The line under a Codex chat asks by its thread's id once the first turn named it; its lessons are under the chat's id.
    #[tokio::test]
    async fn a_chats_lessons_are_found_by_its_providers_id_too() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open(tmp.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha','/alpha',0)", []).unwrap();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('chat-1','alpha','t','2026-12-15')", []).unwrap();
        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('chat-1','thread-9')", []).unwrap();
        let lesson = reflect::Lesson {
            cue: "c".into(), lesson: "Run the tests.".into(), evidence: "e".into(), confidence: "high".into(), target: reflect::Target::Memory,
        };
        items::insert(&db, &items::NewItem {
            project: "alpha", scope_kind: "project", scope_id: "alpha", lesson: &lesson, status: "proposed", lint: &[],
            source_session: "chat-1", source_turns: &[], cost_usd: None, now: 1,
        })
        .unwrap();
        for asked in ["chat-1", "thread-9"] {
            let (status, body) = call(routes().with_state(s.clone()), "GET", &format!("/api/learn/sessions/{asked}/lessons"), None).await;
            assert_eq!((status, body["data"]["suggested"].as_i64()), (200, Some(1)), "asked by {asked}: {body}");
        }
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
        // Each graded turn tells every device which chat it was in, so the other chats' lines do not read again.
        let first: Value = serde_json::from_str(&global.try_recv().unwrap()).unwrap();
        assert_eq!((first["type"].as_str(), &first["projects"], &first["sessions"]), (Some("learn:changed"), &json!(["alpha"]), &json!(["chat-1"])));
    }

    /// The totals columns and their backfill land together or not at all: a stop between them must not leave rows
    /// whose cost is still a running total under columns that say they were put right.
    #[test]
    fn the_totals_columns_arrive_only_with_their_backfill() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        let has = |db: &Connection| -> bool {
            db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('run_outcomes') WHERE name='cost_total_usd')", [], |r| r.get(0)).unwrap()
        };
        for col in ["cost_total_usd", "tokens_in_total", "tokens_out_total"] {
            db.execute(&format!("ALTER TABLE run_outcomes DROP COLUMN {col}"), []).unwrap();
        }
        db.execute(
            "INSERT INTO run_outcomes(session_id,project,provider_id,origin,started_at,ended_at,grade,end_kind,cost_usd)
             VALUES('s','alpha','claude','ws',1000,1500,'clean','done',4.0)",
            [],
        )
        .unwrap();
        // The backfill fails halfway (its table is gone): the columns go back out with it.
        db.execute("ALTER TABLE turn_usage RENAME TO turn_usage_away", []).unwrap();
        assert!(ensure_schema(&db).is_err());
        assert!(!has(&db), "no columns without their backfill");
        db.execute("ALTER TABLE turn_usage_away RENAME TO turn_usage", []).unwrap();
        ensure_schema(&db).unwrap();
        assert!(has(&db));
        let (cost, total): (f64, f64) = db.query_row("SELECT cost_usd, cost_total_usd FROM run_outcomes", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((cost, total), (4.0, 4.0));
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

    /// Not useful sends no body, and a browser client still labels the empty body JSON: that is no error.
    #[tokio::test]
    async fn an_item_action_takes_an_empty_json_body() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let app = routes().with_state(s.clone());
        let id = {
            let db = crate::storage::open(tmp.path()).unwrap();
            let lesson = reflect::Lesson { cue: "c".into(), lesson: "Take the lock.".into(), evidence: "t1".into(), confidence: "high".into(), target: reflect::Target::Memory };
            items::insert(&db, &items::NewItem {
                project: "alpha", scope_kind: "project", scope_id: "alpha", lesson: &lesson, status: "blocked", lint: &[],
                source_session: "chat-1", source_turns: &["t1".into()], cost_usd: None, now: 1,
            })
            .unwrap()
        };
        let req = Request::builder().method("POST").uri(format!("/api/learn/items/{id}/reject")).header("content-type", "application/json").body(Body::empty()).unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(call(app, "GET", "/api/learn/items?project=alpha", None).await.1["data"]["items"][0]["status"], "rejected");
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
        assert_eq!(call(app.clone(), "PUT", "/api/settings/learn", Some(json!({"probes": true}))).await.0, 400);
        let (_, set) = call(app.clone(), "PUT", "/api/settings/learn", Some(json!({"reflector": true, "daily_usd": 1}))).await;
        assert_eq!((set["data"]["reflector"].as_bool(), set["data"]["effects"].as_bool(), set["data"]["scorecard"].as_bool()), (Some(true), Some(true), Some(false)));
        assert_eq!(call(app, "PUT", "/api/settings/learn", Some(json!({"scorecard": "yes"}))).await.0, 400);
    }
}
