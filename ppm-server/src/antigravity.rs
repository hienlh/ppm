use crate::{accounts::usage_caps, api, basic::settings_store, Server};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch, post, put},
    Router,
};
use futures_util::future::join_all;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path as FsPath, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        LazyLock, Mutex,
    },
    time::{Duration, Instant},
};

pub mod acp;
pub mod background_watch;
pub mod connection;
pub mod history;
mod login;
pub mod models;
pub mod usage;

pub const DEFAULT_ACCOUNT_ID: &str = "default";
const AUTH_FAIL_TTL: Duration = Duration::from_secs(15 * 60);
const DEFAULT_SYNC_TTL: Duration = Duration::from_secs(30);
const FIVE_HOUR_SKIP_THRESHOLD: f64 = 0.95;

struct AuthFailure {
    until: Instant,
    _reason: String,
}

static AUTH_FAILURES: LazyLock<Mutex<HashMap<(PathBuf, String), AuthFailure>>> =
    LazyLock::new(Default::default);
static DEFAULT_SYNC: LazyLock<Mutex<HashMap<PathBuf, (Instant, String)>>> =
    LazyLock::new(Default::default);

pub fn routes() -> Router<Server> {
    Router::new()
        .merge(login::routes())
        .route("/api/antigravity-accounts", get(list))
        .route("/api/antigravity-accounts/strategy", put(strategy))
        .route("/api/antigravity-accounts/usage", get(all_usage))
        .route("/api/antigravity-accounts/pick", post(pick))
        .route("/api/antigravity-accounts/{id}", patch(update).delete(remove))
}

pub fn format_label(row: &Value) -> String {
    let name = row["label"].as_str().unwrap_or("");
    row["planType"]
        .as_str()
        .filter(|p| !p.is_empty())
        .map_or_else(|| name.to_owned(), |p| format!("{name} · {p}"))
}

pub fn mark_auth_failed(ppm_home: &FsPath, account_id: &str, reason: &str) {
    AUTH_FAILURES.lock().unwrap().insert(
        (ppm_home.to_path_buf(), account_id.to_owned()),
        AuthFailure {
            until: Instant::now() + AUTH_FAIL_TTL,
            _reason: reason.to_owned(),
        },
    );
}

pub fn is_auth_failed(ppm_home: &FsPath, account_id: &str) -> bool {
    let key = (ppm_home.to_path_buf(), account_id.to_owned());
    let mut map = AUTH_FAILURES.lock().unwrap();
    let Some(entry) = map.get(&key) else {
        return false;
    };
    if entry.until <= Instant::now() {
        map.remove(&key);
        return false;
    }
    true
}

pub fn clear_auth_failure(ppm_home: &FsPath, account_id: &str) {
    AUTH_FAILURES
        .lock()
        .unwrap()
        .remove(&(ppm_home.to_path_buf(), account_id.to_owned()));
}

/// The accounts table. `usage_caps` (schema 12) holds the account's caps as JSON text, `{"groups": {…}}`.
pub(crate) const ACCOUNTS_DDL: &str = "CREATE TABLE IF NOT EXISTS antigravity_accounts (
    id TEXT PRIMARY KEY,
    label TEXT,
    email TEXT,
    plan_type TEXT,
    home TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active',
    added_at TEXT NOT NULL DEFAULT (datetime('now')),
    usage_caps TEXT,
    daily_guard_enabled INTEGER
)";

/// Creates the accounts table and, on a database that has it from before schema 12, adds `usage_caps`.
pub(crate) fn ensure_accounts_table(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(ACCOUNTS_DDL)?;
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('antigravity_accounts') WHERE name='usage_caps')", [], |r| r.get::<_, bool>(0))? {
        db.execute("ALTER TABLE antigravity_accounts ADD COLUMN usage_caps TEXT", [])?;
    }
    // ppm/232: the Daily guard switch, NULL until set (off).
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('antigravity_accounts') WHERE name='daily_guard_enabled')", [], |r| r.get::<_, bool>(0))? {
        db.execute("ALTER TABLE antigravity_accounts ADD COLUMN daily_guard_enabled INTEGER", [])?;
    }
    Ok(())
}

pub(crate) fn accounts(db: &Connection) -> Result<Vec<Value>, api::Failure> {
    ensure_accounts_table(db)?;
    let mut stmt = db.prepare(
        "SELECT id, coalesce(label, email, substr(id,1,8)), email, plan_type, home, status, added_at, usage_caps, daily_guard_enabled
         FROM antigravity_accounts
         ORDER BY CASE WHEN id='default' THEN 0 ELSE 1 END, added_at ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        let mut row = json!({
            "id": r.get::<_, String>(0)?,
            "label": r.get::<_, String>(1)?,
            "email": r.get::<_, Option<String>>(2)?,
            "planType": r.get::<_, Option<String>>(3)?,
            "home": r.get::<_, String>(4)?,
            "status": if r.get::<_, String>(5)? == "disabled" { "disabled" } else { "active" },
            "addedAt": r.get::<_, String>(6)?,
            "dailyGuardEnabled": r.get::<_, Option<i64>>(8)?.is_some_and(|v| v != 0),
        });
        if let Some(caps) = r.get::<_, Option<String>>(7)?.and_then(|t| serde_json::from_str::<Value>(&t).ok()).filter(|v| v.is_object()) {
            row["usageCaps"] = caps;
        }
        Ok(row)
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Writes `usage_caps` of account `id`: the record's `usageCaps`, or nothing when it has none.
pub(crate) fn save_usage_caps(db: &Connection, id: &str, record: &Value) -> Result<(), api::Failure> {
    let text = record.get("usageCaps").filter(|v| v.is_object()).map(Value::to_string);
    db.execute("UPDATE antigravity_accounts SET usage_caps=?2 WHERE id=?1", rusqlite::params![id, text])?;
    Ok(())
}

/// Writes the Daily guard switch of account `id`.
pub(crate) fn save_daily_guard(db: &Connection, id: &str, on: bool) -> Result<(), api::Failure> {
    db.execute("UPDATE antigravity_accounts SET daily_guard_enabled=?2 WHERE id=?1", rusqlite::params![id, on])?;
    Ok(())
}

pub(crate) fn get_account(db: &Connection, id: &str) -> Result<Option<Value>, api::Failure> {
    Ok(accounts(db)?.into_iter().find(|v| v["id"] == id))
}

pub(crate) fn update_account_meta(
    db: &Connection,
    id: &str,
    label: Option<&str>,
    email: Option<&str>,
    plan_type: Option<&str>,
) -> Result<(), api::Failure> {
    accounts(db)?;
    let mut sets = Vec::new();
    let mut vals: Vec<&dyn rusqlite::ToSql> = Vec::new();
    if let Some(l) = &label {
        sets.push("label = ?");
        vals.push(l);
    }
    if let Some(e) = &email {
        sets.push("email = ?");
        vals.push(e);
    }
    if let Some(p) = &plan_type {
        sets.push("plan_type = ?");
        vals.push(p);
    }
    if sets.is_empty() {
        return Ok(());
    }
    vals.push(&id);
    let sql = format!("UPDATE antigravity_accounts SET {} WHERE id = ?", sets.join(", "));
    db.execute(&sql, vals.as_slice())?;
    Ok(())
}

pub async fn sync_default_account(s: &Server) {
    let current_home = std::env::var("HOME").unwrap_or_default();
    let cached_fresh = {
        let map = DEFAULT_SYNC.lock().unwrap();
        map.get(s.home.as_ref())
            .is_some_and(|(at, h)| at.elapsed() < DEFAULT_SYNC_TTL && h == &current_home)
    };
    if cached_fresh {
        if api::db(s.clone(), |db| get_account(db, DEFAULT_ACCOUNT_ID))
            .await
            .ok()
            .flatten()
            .is_some()
        {
            return;
        }
    }
    if connection::discover_language_server_connection(None).is_none() {
        return;
    }
    let status = usage::fetch_account_status(None).await;
    if !status.connected || (status.email.is_none() && status.name.is_none()) {
        return;
    }
    DEFAULT_SYNC
        .lock()
        .unwrap()
        .insert(s.home.to_path_buf(), (Instant::now(), current_home));
    let label = status
        .name
        .clone()
        .or_else(|| status.email.clone())
        .unwrap_or_else(|| "Antigravity Desktop".into());
    let email = status.email.clone();
    let plan = status.plan_name.clone();
    let _ = api::db(s.clone(), move |db| {
        let existing = get_account(db, DEFAULT_ACCOUNT_ID)?;
        match existing {
            None => {
                db.execute(
                    "INSERT INTO antigravity_accounts (id, label, email, plan_type, home, status) VALUES (?, ?, ?, ?, '', 'active')",
                    rusqlite::params![DEFAULT_ACCOUNT_ID, label, email, plan],
                )?;
            }
            Some(ex) => {
                let ex_label = ex["label"].as_str().unwrap_or("");
                let ex_email = ex["email"].as_str();
                let next_label = if ex_label == "Default" || ex_email == Some(ex_label) {
                    Some(label.as_str())
                } else {
                    None
                };
                update_account_meta(
                    db,
                    DEFAULT_ACCOUNT_ID,
                    next_label,
                    email.as_deref(),
                    plan.as_deref(),
                )?;
            }
        }
        Ok(())
    })
    .await;
}

async fn account_usage_entry(s: &Server, acct: &Value) -> Value {
    let Some(id) = acct["id"].as_str() else {
        return json!({});
    };
    let mut u = usage::get_or_fetch_usage(s, id).await;
    if !u.is_object() {
        u = json!({});
    }
    let id_owned = id.to_owned();
    let latest = api::db(s.clone(), move |db| get_account(db, &id_owned))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| acct.clone());
    u["activeAccountId"] = latest["id"].clone();
    u["activeAccountLabel"] = json!(format_label(&latest));
    // ppm/232: the guard's reading is the server's, by the server's calendar, and only for a weekly window.
    if let Some(guard) = usage_caps::agy_pacing_json(&latest, &u, chrono::Utc::now().timestamp_millis()) {
        u["dailyGuard"] = guard;
    }
    u
}

async fn all_account_usages(s: &Server, rows: &[Value]) -> HashMap<String, Value> {
    let futs = rows.iter().map(|row| {
        let s = s.clone();
        let row = row.clone();
        async move {
            let id = row["id"].as_str().unwrap_or("").to_owned();
            let entry = account_usage_entry(&s, &row).await;
            (id, entry)
        }
    });
    join_all(futs).await.into_iter().collect()
}

fn usage_level(u: Option<&Value>) -> f64 {
    u.and_then(|v| v["fiveHour"].as_f64().or_else(|| v["sevenDay"].as_f64()))
        .unwrap_or(f64::INFINITY)
}

async fn all_usage(State(s): State<Server>) -> api::Reply {
    let rows = api::db(s.clone(), |db| accounts(db)).await?;
    let map = all_account_usages(&s, &rows).await;
    let mut out = serde_json::Map::new();
    for row in rows {
        if let Some(id) = row["id"].as_str() {
            if let Some(val) = map.get(id) {
                out.insert(id.to_owned(), val.clone());
            }
        }
    }
    Ok(api::ok(Value::Object(out)))
}

pub(crate) async fn pick(State(s): State<Server>) -> api::Reply {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    sync_default_account(&s).await;
    let (rows, strategy) = api::db(s.clone(), |db| {
        Ok((
            accounts(db)?,
            settings_store::get(db, "ai")?
                .and_then(|v| v.pointer("/providers/antigravity/account_strategy").cloned()),
        ))
    })
    .await?;
    if rows.is_empty() {
        return Ok(api::ok(Value::Null));
    }
    let usages = all_account_usages(&s, &rows).await;
    let servable: Vec<Value> = rows
        .into_iter()
        .filter(|r| {
            r["status"] != "disabled"
                && r["id"]
                    .as_str()
                    .is_some_and(|id| !is_auth_failed(&s.home, id))
        })
        .collect();
    if servable.is_empty() {
        return Ok(api::ok(Value::Null));
    }
    // An account at one of its usage caps is left out before anything else, the only one left included: no pick may
    // hand back an account past its cap. This route names no model, so it is the default group's (Gemini) caps.
    let (servable, capped, every) = cap_split(&s, servable, None).await?;
    if servable.is_empty() {
        return Err(usage_caps::refusal_of("Antigravity", &capped, chrono::Utc::now().timestamp_millis(), every));
    }
    if servable.len() == 1 {
        let only = &servable[0];
        return Ok(api::ok(json!({"id": only["id"], "label": format_label(only)})));
    }
    let mut ranked: Vec<(Value, f64)> = servable
        .into_iter()
        .map(|row| {
            let level = usage_level(row["id"].as_str().and_then(|id| usages.get(id)));
            (row, level)
        })
        .collect();
    if ranked
        .iter()
        .any(|(_, v)| !v.is_finite() || *v < FIVE_HOUR_SKIP_THRESHOLD)
    {
        ranked.retain(|(_, v)| !v.is_finite() || *v < FIVE_HOUR_SKIP_THRESHOLD);
    }
    let selected = if ranked.len() == 1 {
        &ranked[0]
    } else {
        match strategy.as_ref().and_then(Value::as_str) {
            Some("fill-first") => &ranked[0],
            Some("lowest-usage") => {
                let mut best = &ranked[0];
                for item in &ranked[1..] {
                    if item.1 < best.1 {
                        best = item;
                    }
                }
                best
            }
            _ => &ranked[NEXT.fetch_add(1, Ordering::Relaxed) % ranked.len()],
        }
    };
    Ok(api::ok(
        json!({"id": selected.0["id"], "label": format_label(&selected.0)}),
    ))
}

/// `servable` split by the usage caps of the model group a turn on `model` draws on: the accounts under their caps,
/// those at one (named for a refusal) and whether the capped ones are all of `servable`. A model that names no group
/// is never held back.
async fn cap_split(s: &Server, servable: Vec<Value>, model: Option<&str>) -> Result<(Vec<Value>, Vec<(String, usage_caps::CapBlock)>, bool), api::Failure> {
    let model = model.map(str::to_owned);
    api::db(s.clone(), move |db| {
        let now = chrono::Utc::now().timestamp_millis();
        let total = servable.len();
        let group = usage_caps::agy_group_of_model(model.as_deref());
        let (mut kept, mut capped) = (Vec::new(), Vec::new());
        for row in servable {
            match usage_caps::agy_block_for(db, &row, model.as_deref(), now) {
                Some(block) => capped.push((format!("{} ({})", usage_caps::label_of(&row), usage_caps::agy_group_label(group.unwrap_or(usage_caps::AGY_GEMINI))), block)),
                None => kept.push(row),
            }
        }
        let every = capped.len() == total;
        Ok((kept, capped, every))
    })
    .await
}

/// What the first turn of an Antigravity chat on `model` would be refused with were it started now (ppm/232): the
/// refusal `resolve_account_for_session` gives when every account that could serve is held back by a usage cap or the
/// Daily guard, `None` otherwise. Read-only.
pub(crate) async fn cold_refusal(s: &Server, session: &str, model: Option<&str>) -> Result<Option<String>, api::Failure> {
    let home = s.home.clone();
    let (session, model) = (session.to_owned(), model.map(str::to_owned));
    api::db(s.clone(), move |db| {
        let now = chrono::Utc::now().timestamp_millis();
        let servable: Vec<Value> = accounts(db)?
            .into_iter()
            .filter(|r| r["status"] != "disabled" && r["id"].as_str().is_some_and(|id| !is_auth_failed(&home, id)))
            .collect();
        let group = usage_caps::agy_group_label(usage_caps::agy_group_of_model(model.as_deref()).unwrap_or(usage_caps::AGY_GEMINI));
        let mut held = Vec::new();
        for row in &servable {
            match usage_caps::agy_block_for(db, row, model.as_deref(), now) {
                Some(block) => held.push((row["id"].as_str().unwrap_or_default().to_owned(), format!("{} ({group})", usage_caps::label_of(row)), block)),
                None => return Ok(None),
            }
        }
        if held.is_empty() {
            return Ok(None);
        }
        usage_caps::log_pacing_refusals(&session, held.iter().map(|(id, _, b)| (id.as_str(), b)));
        let list: Vec<(String, usage_caps::CapBlock)> = held.into_iter().map(|(_, label, b)| (label, b)).collect();
        Ok(Some(usage_caps::refusal_of("Antigravity", &list, now, true).1))
    })
    .await
}

/// Marks each listed account whose Google sign-in was refused lately (`mark_auth_failed`): chats skip it,
/// and Settings shows "Sign in again" instead of a healthy-looking row with its last reading.
fn mark_sign_in_refused(rows: &mut [Value], home: &FsPath) {
    for row in rows {
        let failed = row["id"].as_str().is_some_and(|id| is_auth_failed(home, id));
        row["authFailed"] = json!(failed);
    }
}

async fn list(State(s): State<Server>) -> api::Reply {
    sync_default_account(&s).await;
    let home = s.home.clone();
    api::db(s, move |db| {
        let strategy = settings_store::get(db, "ai")?
            .and_then(|v| v.pointer("/providers/antigravity/account_strategy").cloned())
            .unwrap_or(json!("round-robin"));
        let now = chrono::Utc::now().timestamp_millis();
        let mut rows = accounts(db)?;
        mark_sign_in_refused(&mut rows, &home);
        for row in rows.iter_mut().filter(|r| usage_caps::agy_any(r)) {
            row["capState"] = usage_caps::agy_state_for(db, row, now);
        }
        Ok(api::ok(json!({"accounts": rows, "strategy": strategy})))
    })
    .await
}

async fn strategy(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let value = body["strategy"].clone();
    if !matches!(
        value.as_str(),
        Some("round-robin" | "fill-first" | "lowest-usage")
    ) {
        return Err(api::bad(
            "strategy must be one of: round-robin, fill-first, lowest-usage",
        ));
    }
    api::db(s, move |db| {
        let mut ai = settings_store::get(db, "ai")?.unwrap_or(json!({}));
        if ai.pointer("/providers/antigravity").is_none() {
            ai["providers"]["antigravity"] = json!({"type":"cli"});
        }
        ai["providers"]["antigravity"]["account_strategy"] = value.clone();
        settings_store::put(db, "ai", &ai)?;
        Ok(api::ok(json!({"strategy": value})))
    })
    .await
}

/// Every field `PATCH /api/antigravity-accounts/:id` reads: keep it in step with `update`. The Assistant's catalog
/// must have a row for each (`every_accounts_patch_field_has_a_catalog_row`).
pub(crate) const PATCH_FIELDS: [&str; 3] = ["status", "usageCaps", "dailyGuardEnabled"];

async fn update(State(s): State<Server>, Path(id): Path<String>, raw: Bytes) -> api::Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    // A body naming none of the fields is refused up front, from the same list the Assistant's catalog is checked
    // against, with the reference's own wording (the match below would answer the same).
    if PATCH_FIELDS.iter().all(|k| body.get(k).is_none()) {
        return Err(api::bad("status must be active or disabled"));
    }
    let status = match body["status"].as_str() {
        Some("active") => Some("active"),
        Some("disabled") => Some("disabled"),
        None if body.get("usageCaps").is_some() || body.get("dailyGuardEnabled").is_some() => None,
        _ => return Err(api::bad("status must be active or disabled")),
    };
    let guard_patch = match body.get("dailyGuardEnabled") {
        None => None,
        Some(v) => Some(v.as_bool().ok_or_else(|| api::bad("dailyGuardEnabled must be true or false"))?),
    };
    let caps_patch = body.get("usageCaps").cloned();
    let home = s.home.clone();
    let id_for_clear = id.clone();
    let reply = api::db(s, move |db| {
        let Some(mut row) = get_account(db, &id)? else {
            return Err(api::Failure(StatusCode::NOT_FOUND, "Account not found".into()));
        };
        if let Some(patch) = &caps_patch {
            usage_caps::apply_agy_patch(&mut row, patch).map_err(api::bad)?;
        }
        if let Some(on) = guard_patch {
            save_daily_guard(db, &id, on)?;
            row["dailyGuardEnabled"] = json!(on);
        }
        if let Some(status) = status {
            db.execute("UPDATE antigravity_accounts SET status=? WHERE id=?", rusqlite::params![status, id])?;
            row["status"] = json!(status);
        }
        if caps_patch.is_some() {
            save_usage_caps(db, &id, &row)?;
            if usage_caps::agy_any(&row) {
                row["capState"] = usage_caps::agy_state_for(db, &row, chrono::Utc::now().timestamp_millis());
            }
        }
        Ok(api::ok(row))
    })
    .await?;
    if status == Some("active") {
        clear_auth_failure(&home, &id_for_clear);
    }
    Ok(reply)
}

async fn remove(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    let home = s.home.clone();
    let home_db = home.clone();
    let id_clean = id.clone();
    let removed_home = api::db(s, move |db| {
        let row = get_account(db, &id)?;
        // The account and its chats' bindings go together or not at all (ppm/184).
        let tx = db.unchecked_transaction()?;
        tx.execute("DELETE FROM antigravity_accounts WHERE id=?", [&id])?;
        crate::accounts::orphans::forget_account(&tx, "antigravity", &id)?;
        tx.commit()?;
        let mut managed_to_delete = None;
        if let Some(row) = row {
            if let Some(h) = row["home"].as_str().filter(|h| !h.is_empty()) {
                let managed = home_db.join("antigravity-accounts").join(&id);
                if uuid::Uuid::parse_str(&id).is_ok() && Some(h) == managed.to_str() {
                    managed_to_delete = Some(managed);
                } else {
                    connection::stop_managed_language_server(FsPath::new(h));
                }
            }
        }
        Ok(managed_to_delete)
    })
    .await?;
    clear_auth_failure(&home, &id_clean);
    usage::invalidate_usage(&home, Some(&id_clean));
    if let Some(managed) = removed_home {
        connection::stop_managed_language_server(&managed);
        let _ = std::fs::remove_dir_all(managed);
    }
    Ok(api::ok(json!({"removed": true})))
}

pub async fn account_status_json(custom_home: Option<&FsPath>) -> Value {
    serde_json::to_value(usage::fetch_account_status(custom_home).await)
        .unwrap_or_else(|_| json!({"connected": false, "usage": {}}))
}

pub async fn panel_usage(
    s: &Server,
    session_id: Option<&str>,
    picked_account_id: Option<&str>,
    refresh: bool,
) -> Value {
    if !connection::is_available(Some(&s.home)) {
        return json!({});
    }

    let (rows, strategy, bound_session_acct) = match api::db(s.clone(), {
        let sid = session_id.map(str::to_owned);
        move |db| {
            let accts = accounts(db)?;
            let strat = settings_store::get(db, "ai")?
                .and_then(|v| {
                    v.pointer("/providers/antigravity/account_strategy")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| "round-robin".into());
            let session_acct = match sid {
                Some(ref key) => db
                    .query_row(
                        "SELECT account FROM managed_session_accounts WHERE provider='antigravity' AND session=?1",
                        [key],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?,
                None => None,
            };
            Ok((accts, strat, session_acct))
        }
    })
    .await
    {
        Ok(v) => v,
        Err(_) => return json!({}),
    };

    if refresh {
        let ids: Vec<String> = if rows.is_empty() {
            vec![usage::AMBIENT_ACCOUNT_KEY.to_owned()]
        } else {
            rows.iter()
                .filter_map(|r| r["id"].as_str().map(str::to_owned))
                .collect()
        };
        join_all(ids.iter().map(|id| usage::refresh_usage(s, id))).await;
    }

    let account_id = if session_id.is_some() {
        bound_session_acct.as_deref()
    } else {
        picked_account_id
    };

    if let Some(id) = account_id {
        if let Some(bound) = rows.iter().find(|r| r["id"] == id) {
            return account_usage_entry(s, bound).await;
        }
    }

    if account_id.is_none() {
        let servable: Vec<&Value> = rows
            .iter()
            .filter(|r| {
                r["status"] != "disabled"
                    && r["id"]
                        .as_str()
                        .is_some_and(|id| !is_auth_failed(&s.home, id))
            })
            .collect();
        let peeked = if servable.len() == 1 {
            Some(servable[0])
        } else if !servable.is_empty() && strategy == "fill-first" {
            Some(servable[0])
        } else {
            None
        };
        if let Some(pending) = peeked {
            return account_usage_entry(s, pending).await;
        }
    }

    if let Some(first_active) = rows.iter().find(|r| r["status"] != "disabled") {
        return account_usage_entry(s, first_active).await;
    }

    let mut ambient = usage::get_or_fetch_usage(s, usage::AMBIENT_ACCOUNT_KEY).await;
    if ambient.get("activeAccountLabel").is_none()
        && !usage::is_recently_failed(&s.home, usage::AMBIENT_ACCOUNT_KEY)
    {
        ambient = usage::refresh_usage(s, usage::AMBIENT_ACCOUNT_KEY).await;
    }
    ambient
}

pub(crate) fn bind_session_account(
    db: &Connection,
    session_id: &str,
    account_id: &str,
) -> Result<(), api::Failure> {
    let account = get_account(db, account_id)?
        .ok_or_else(|| api::bad("That account no longer exists."))?;
    if account["status"] == "disabled" {
        return Err(api::bad("That account is switched off."));
    }
    if !crate::accounts::orphans::bind_if_account_exists(db, session_id, "antigravity", account_id)? {
        return Err(api::bad("That account no longer exists."));
    }
    Ok(())
}

/// The account an Antigravity chat's next process runs on. `model` is the model of the turn, whose quota group's usage
/// caps leave an account out; `Err` is the refusal when every account that could serve is at its cap, or when the
/// account holding this chat's history is (moving the chat would lose it).
pub(crate) async fn resolve_account_for_session(
    s: &Server,
    session_id: &str,
    brain_dir: Option<&FsPath>,
    model: Option<&str>,
) -> Result<Option<Value>, String> {
    static NEXT_SESSION: AtomicUsize = AtomicUsize::new(0);
    let sid = session_id.to_owned();
    let brain = brain_dir.map(FsPath::to_path_buf);
    let model_owned = model.map(str::to_owned);
    let now = chrono::Utc::now().timestamp_millis();
    let Ok((rows, strategy, sticky, brain_match, blocks)) = api::db(s.clone(), move |db| {
        let rows = accounts(db)?;
        let strategy = settings_store::get(db, "ai")?
            .and_then(|v| {
                v.pointer("/providers/antigravity/account_strategy")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "round-robin".into());
        let brain_match = brain.as_ref().and_then(|b| {
            rows.iter().find(|acc| {
                acc["home"]
                    .as_str()
                    .filter(|h| !h.is_empty())
                    .is_some_and(|h| b.starts_with(FsPath::new(h)))
            })
        }).cloned();
        if let Some(ref acc) = brain_match {
            if let Some(aid) = acc["id"].as_str() {
                let _ = crate::accounts::orphans::bind_if_account_exists(db, &sid, "antigravity", aid);
            }
        }
        let sticky: Option<String> = db
            .query_row(
                "SELECT account FROM managed_session_accounts WHERE provider='antigravity' AND session=?1",
                [&sid],
                |r| r.get(0),
            )
            .optional()?;
        let blocks: HashMap<String, usage_caps::CapBlock> = rows
            .iter()
            .filter_map(|r| Some((r["id"].as_str()?.to_owned(), usage_caps::agy_block_for(db, r, model_owned.as_deref(), now)?)))
            .collect();
        Ok((rows, strategy, sticky, brain_match, blocks))
    })
    .await
    else {
        return Ok(None);
    };
    let group_label = usage_caps::agy_group_label(usage_caps::agy_group_of_model(model).unwrap_or(usage_caps::AGY_GEMINI));
    let named = |row: &Value| format!("{} ({group_label})", usage_caps::label_of(row));

    if let Some(acc) = brain_match {
        // The account that holds this chat's history: moving to another would start the chat over, so a cap stops it.
        if let Some(block) = acc["id"].as_str().and_then(|id| blocks.get(id)) {
            return Err(format!(
                "{}\nThis chat's history lives in that account, so PPM will not move it to another one. {}",
                usage_caps::describe(&named(&acc), block, now),
                if block.pacing.is_some() { "Turn the Daily guard off on it, or wait." } else { "Raise the cap in Settings → Accounts, or wait." }
            ));
        }
        return Ok(Some(acc));
    }

    if let Some(sticky_id) = sticky {
        if let Some(acc) = rows.iter().find(|r| {
            r["id"] == sticky_id
                && r["status"] != "disabled"
                && !is_auth_failed(&s.home, &sticky_id)
                // A chat on an account at its cap lets go of it: its next turn is where the cap takes effect.
                && !blocks.contains_key(&sticky_id)
        }) {
            return Ok(Some(acc.clone()));
        }
    }

    let servable: Vec<Value> = rows
        .iter()
        .filter(|r| {
            r["status"] != "disabled"
                && r["id"]
                    .as_str()
                    .is_some_and(|id| !is_auth_failed(&s.home, id))
        })
        .cloned()
        .collect();
    if servable.is_empty() {
        return Ok(None);
    }
    let total = servable.len();
    let (servable, capped): (Vec<Value>, Vec<Value>) = servable.into_iter().partition(|r| !r["id"].as_str().is_some_and(|id| blocks.contains_key(id)));
    if servable.is_empty() {
        let list: Vec<(String, usage_caps::CapBlock)> = capped.iter().filter_map(|r| Some((named(r), blocks.get(r["id"].as_str()?)?.clone()))).collect();
        return Err(usage_caps::refusal_of("Antigravity", &list, now, list.len() == total).1);
    }
    let picked = if servable.len() == 1 {
        servable[0].clone()
    } else {
        let usages = all_account_usages(s, &rows).await;
        let mut ranked: Vec<(Value, f64)> = servable
            .into_iter()
            .map(|row| {
                let level = usage_level(row["id"].as_str().and_then(|id| usages.get(id)));
                (row, level)
            })
            .collect();
        if ranked
            .iter()
            .any(|(_, v)| !v.is_finite() || *v < FIVE_HOUR_SKIP_THRESHOLD)
        {
            ranked.retain(|(_, v)| !v.is_finite() || *v < FIVE_HOUR_SKIP_THRESHOLD);
        }
        if ranked.len() == 1 {
            ranked[0].0.clone()
        } else {
            match strategy.as_str() {
                "fill-first" => ranked[0].0.clone(),
                "lowest-usage" => {
                    let mut best = &ranked[0];
                    for item in &ranked[1..] {
                        if item.1 < best.1 {
                            best = item;
                        }
                    }
                    best.0.clone()
                }
                _ => ranked[NEXT_SESSION.fetch_add(1, Ordering::Relaxed) % ranked.len()]
                    .0
                    .clone(),
            }
        }
    };

    if let Some(aid) = picked["id"].as_str().map(str::to_owned) {
        let sid = session_id.to_owned();
        let _ = api::db(s.clone(), move |db| {
            let _ = crate::accounts::orphans::bind_if_account_exists(db, &sid, "antigravity", &aid);
            Ok(())
        })
        .await;
    }
    Ok(Some(picked))
}

#[cfg(test)]
mod usage_cap_tests {
    use super::*;

    fn account(s: &Server, id: &str, home: &str, caps: Option<Value>, status: &str) {
        let db = s._db_anchor.lock().unwrap();
        db.execute(
            "INSERT INTO antigravity_accounts(id,label,home,status,usage_caps) VALUES(?1,?1,?2,?3,?4)",
            rusqlite::params![id, home, status, caps.map(|c| c.to_string())],
        )
        .unwrap();
    }
    /// A stored reading: the Gemini group's weekly figure in the main columns, the Claude and GPT group's in `extra_json`.
    fn reading(s: &Server, id: &str, gemini_weekly: f64, claude_gpt_weekly: f64) {
        let db = s._db_anchor.lock().unwrap();
        usage::ensure_snapshots_table(&db).unwrap();
        let extra = json!({"scoped":[{"label":"Claude and GPT models · Weekly","group":"Claude and GPT models","windowHours":168,"utilization":claude_gpt_weekly,"resetsAt":"2099-01-05T00:00:00Z"}]});
        db.execute(
            "INSERT INTO claude_limit_snapshots(provider,account_id,five_hour_util,weekly_util,weekly_resets_at,extra_json) VALUES('antigravity',?1,0.1,?2,'2099-01-05T00:00:00Z',?3)",
            rusqlite::params![id, gemini_weekly, extra.to_string()],
        )
        .unwrap();
    }
    fn bound(s: &Server, session: &str, id: &str) {
        let db = s._db_anchor.lock().unwrap();
        bind_session_account(&db, session, id).unwrap();
    }
    fn caps(group: &str, c: Value) -> Value {
        json!({"groups": {group: c}})
    }

    /// A body naming none of `PATCH_FIELDS` is refused before anything is read, in the reference's words.
    #[tokio::test]
    async fn a_patch_naming_none_of_its_fields_is_refused_with_the_reference_wording() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        for body in ["{}", "{\"label\":\"x\"}", "not json"] {
            let err = update(State(s.clone()), Path("nope".to_owned()), Bytes::from(body)).await.unwrap_err();
            assert_eq!(err.1, "status must be active or disabled", "{body}");
        }
    }

    #[test]
    fn the_list_marks_an_account_whose_sign_in_was_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut rows = vec![json!({"id": "ok"}), json!({"id": "refused"}), json!({"label": "no id"})];
        mark_auth_failed(dir.path(), "refused", "invalid_grant");
        mark_sign_in_refused(&mut rows, dir.path());
        assert_eq!(rows[0]["authFailed"], json!(false));
        assert_eq!(rows[1]["authFailed"], json!(true));
        assert_eq!(rows[2]["authFailed"], json!(false), "a row without an id is never marked");
        clear_auth_failure(dir.path(), "refused");
        mark_sign_in_refused(&mut rows, dir.path());
        assert_eq!(rows[1]["authFailed"], json!(false), "signing in again clears it");
    }
    async fn resolve(s: &Server, session: &str, brain: Option<&str>, model: Option<&str>) -> Result<Option<Value>, String> {
        resolve_account_for_session(s, session, brain.map(FsPath::new), model).await
    }

    #[tokio::test]
    async fn an_account_at_its_cap_is_left_out_even_when_it_is_the_only_one_left() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        account(&s, "a1", "/homes/a1", Some(caps("gemini", json!({"weekly": 80}))), "active");
        account(&s, "a2", "/homes/a2", None, "active");
        reading(&s, "a1", 0.9, 0.1);
        reading(&s, "a2", 0.9, 0.1);
        // a2 has no cap, a1 is at its: a2, though it is not the one the ranking would have taken.
        assert_eq!(resolve(&s, "s1", None, None).await.unwrap().unwrap()["id"], "a2");
        // With a2 switched off a1 is the only account, which is exactly the branch that used to hand it back.
        db_exec(&s, "UPDATE antigravity_accounts SET status='disabled' WHERE id='a2'");
        let refused = resolve(&s, "s1", None, None).await.unwrap_err();
        assert!(refused.starts_with("Every Antigravity account is at its usage cap.\n"), "{refused}");
        assert!(refused.contains("a1 (Gemini models): weekly cap 80% (90% used"), "{refused}");
        // The pick route answers the same refusal as a 409, not an empty reply. (The machine's own sign-in is on file and
        // switched off, with its sync marked fresh, so the route does not look for a running Antigravity.)
        account(&s, DEFAULT_ACCOUNT_ID, "", None, "disabled");
        DEFAULT_SYNC.lock().unwrap().insert(s.home.to_path_buf(), (Instant::now(), std::env::var("HOME").unwrap_or_default()));
        let failure = pick(State(s.clone())).await.unwrap_err();
        assert!(usage_caps::is_refusal(&failure), "{}", failure.1);
    }

    fn db_exec(s: &Server, sql: &str) {
        s._db_anchor.lock().unwrap().execute_batch(sql).unwrap();
    }

    #[tokio::test]
    async fn a_chat_bound_to_a_capped_account_lets_go_of_it_and_brain_history_refuses_instead() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        account(&s, "a1", "/homes/a1", Some(caps("gemini", json!({"weekly": 80}))), "active");
        account(&s, "a2", "/homes/a2", None, "active");
        reading(&s, "a1", 0.9, 0.1);
        bound(&s, "s1", "a1");
        assert_eq!(resolve(&s, "s1", None, None).await.unwrap().unwrap()["id"], "a2", "sticky, but capped: moves");
        // The account that holds the chat's history is never swapped for another: that would lose the history.
        let refused = resolve(&s, "s2", Some("/homes/a1/brain/x"), None).await.unwrap_err();
        assert!(refused.contains("a1 (Gemini models): weekly cap 80%") && refused.contains("history lives in that account"), "{refused}");
        // Under its cap, the same chat is served on it.
        db_exec(&s, "UPDATE antigravity_accounts SET usage_caps=NULL WHERE id='a1'");
        assert_eq!(resolve(&s, "s2", Some("/homes/a1/brain/x"), None).await.unwrap().unwrap()["id"], "a1");
    }

    #[tokio::test]
    async fn the_group_of_the_model_decides_which_caps_count() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        account(&s, "a1", "/homes/a1", Some(caps("gemini", json!({"weekly": 80}))), "active");
        reading(&s, "a1", 0.9, 0.1);
        // A Gemini model is held; a Claude model draws on the other group, where a1 has no cap and is at 10 %.
        assert!(resolve(&s, "s1", None, Some("gemini-3-pro")).await.is_err());
        assert_eq!(resolve(&s, "s2", None, Some("claude-sonnet-4-5")).await.unwrap().unwrap()["id"], "a1");
        // A cap on the Claude and GPT group reads that group's own figures from the stored readings.
        db_exec(&s, r#"UPDATE antigravity_accounts SET usage_caps='{"groups":{"claudeGpt":{"weekly":50}}}' WHERE id='a1'"#);
        reading(&s, "a1", 0.9, 0.6);
        assert!(resolve(&s, "s3", None, Some("gpt-oss-120b")).await.is_err());
        assert!(resolve(&s, "s4", None, Some("gemini-3-pro")).await.is_ok(), "the Gemini group has no cap now");
        // A model that names no group PPM knows is never held back (unchecked).
        assert!(resolve(&s, "s5", None, Some("mystery-model")).await.unwrap().is_some());
    }

    #[test]
    fn model_groups_follow_the_footer() {
        use usage_caps::{agy_group_of_model as group, AGY_CLAUDE_GPT as CG, AGY_GEMINI as G};
        assert_eq!((group(None), group(Some("")), group(Some("Gemini 3 Pro (High)")), group(Some("orchestrator-fast"))), (Some(G), Some(G), Some(G), Some(G)));
        assert_eq!((group(Some("claude-opus-4-5")), group(Some("GPT-OSS 120B"))), (Some(CG), Some(CG)));
        assert_eq!(group(Some("llama")), None);
    }

    #[test]
    fn a_patch_sets_caps_per_group_and_the_column_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        account(&s, "a1", "/homes/a1", None, "active");
        let db = s._db_anchor.lock().unwrap();
        let mut row = get_account(&db, "a1").unwrap().unwrap();
        usage_caps::apply_agy_patch(&mut row, &json!({"groups": {"gemini": {"weekly": 80, "dailyWeek": 20, "daily5h": 100}, "claudeGpt": {"session": 60}}})).unwrap();
        save_usage_caps(&db, "a1", &row).unwrap();
        let back = get_account(&db, "a1").unwrap().unwrap();
        assert_eq!(back["usageCaps"], json!({"groups": {"gemini": {"weekly": 80, "dailyWeek": 20, "daily5h": 100}, "claudeGpt": {"session": 60}}}));
        assert_eq!(usage_caps::agy_caps(&back, "gemini").daily_5h, Some(100));
        // 100 clears a window (not daily5h), null clears a group, and nothing left removes the column's value.
        usage_caps::apply_agy_patch(&mut row, &json!({"groups": {"gemini": {"weekly": 100, "daily5h": null, "dailyWeek": null}, "claudeGpt": null}})).unwrap();
        save_usage_caps(&db, "a1", &row).unwrap();
        assert!(get_account(&db, "a1").unwrap().unwrap().get("usageCaps").is_none());
        for bad in [json!({"weekly": 50}), json!({"groups": {"cursor": {"weekly": 50}}}), json!({"groups": {"gemini": {"fable": 50}}}), json!({"groups": {"gemini": {"weekly": 0}}}), json!({"groups": {"gemini": 5}}), json!(7)] {
            assert!(usage_caps::apply_agy_patch(&mut row, &bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn the_machines_own_sign_in_takes_caps_and_keeps_them_when_it_is_synced() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        account(&s, DEFAULT_ACCOUNT_ID, "", None, "active");
        let ok = update(State(s.clone()), Path(DEFAULT_ACCOUNT_ID.into()), Bytes::from(json!({"usageCaps": {"groups": {"gemini": {"weekly": 80}}}}).to_string())).await.unwrap();
        assert_eq!(ok.0["data"]["usageCaps"]["groups"]["gemini"]["weekly"], 80);
        // The sync that follows the machine's sign-in rewrites its name, email and plan, never its caps.
        {
            let db = s._db_anchor.lock().unwrap();
            update_account_meta(&db, DEFAULT_ACCOUNT_ID, Some("Lan"), Some("lan@example.com"), Some("Pro")).unwrap();
            let back = get_account(&db, DEFAULT_ACCOUNT_ID).unwrap().unwrap();
            assert_eq!(back["usageCaps"]["groups"]["gemini"]["weekly"], 80);
            assert_eq!(back["label"], "Lan");
        }
        account(&s, "a1", "/homes/a1", None, "active");
        let ok = update(State(s.clone()), Path("a1".into()), Bytes::from(json!({"usageCaps": {"groups": {"gemini": {"weekly": 80}}}}).to_string())).await.unwrap();
        assert_eq!(ok.0["data"]["usageCaps"]["groups"]["gemini"]["weekly"], 80);
        assert_eq!(ok.0["data"]["status"], "active");
    }

    /// The only Antigravity account is the machine's own and it is at its cap: the turn is refused with the account, the
    /// model group and the cap named (the chat then stops with `error_accounts_capped`), never run past the cap.
    #[tokio::test]
    async fn the_machines_own_sign_in_at_its_cap_stops_the_chat_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        account(&s, DEFAULT_ACCOUNT_ID, "", Some(caps("gemini", json!({"weekly": 80}))), "active");
        db_exec(&s, "UPDATE antigravity_accounts SET label='Lan (Antigravity Desktop)' WHERE id='default'");
        reading(&s, DEFAULT_ACCOUNT_ID, 0.9, 0.1);
        let refused = resolve(&s, "s1", None, None).await.unwrap_err();
        assert!(refused.starts_with("Every Antigravity account is at its usage cap.\n"), "{refused}");
        assert!(refused.contains("Lan (Antigravity Desktop) (Gemini models): weekly cap 80% (90% used"), "{refused}");
        // The other group is not capped: a Claude model still runs on it.
        assert_eq!(resolve(&s, "s2", None, Some("claude-sonnet-4-5")).await.unwrap().unwrap()["id"], DEFAULT_ACCOUNT_ID);
        // A second account under its cap takes the chat instead.
        account(&s, "a2", "/homes/a2", None, "active");
        assert_eq!(resolve(&s, "s3", None, None).await.unwrap().unwrap()["id"], "a2");
        // The pick route refuses the same way when no other account is left.
        db_exec(&s, "UPDATE antigravity_accounts SET status='disabled' WHERE id='a2'");
        DEFAULT_SYNC.lock().unwrap().insert(s.home.to_path_buf(), (Instant::now(), std::env::var("HOME").unwrap_or_default()));
        let failure = pick(State(s.clone())).await.unwrap_err();
        assert!(usage_caps::is_refusal(&failure), "{}", failure.1);
        assert!(failure.1.contains("Lan (Antigravity Desktop) (Gemini models)"), "{}", failure.1);
    }

    /// ppm/232: an account on the Daily guard is refused for a turn of the group it is over its day in, and only that
    /// group; the pre-flight (`cold_refusal`) says the same before anything is sent; with the switch off nothing holds.
    #[tokio::test]
    async fn the_daily_guard_holds_an_antigravity_account_per_group_and_the_pre_flight_agrees() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        account(&s, "a1", "/homes/a1", None, "active");
        let now = chrono::Utc::now().timestamp_millis();
        // A week that started a day ago: at most two weekdays have passed, so 50% is over the cap in any zone.
        let resets = chrono::DateTime::from_timestamp_millis(now + 6 * 86_400_000).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        {
            let db = s._db_anchor.lock().unwrap();
            usage::ensure_snapshots_table(&db).unwrap();
            let extra = json!({"scoped":[{"label":"Claude and GPT models · Weekly","group":"Claude and GPT models","windowHours":168,"utilization":0.0,"resetsAt":resets}]});
            db.execute(
                "INSERT INTO claude_limit_snapshots(provider,account_id,five_hour_util,weekly_util,weekly_resets_at,extra_json) VALUES('antigravity','a1',0.1,0.5,?1,?2)",
                rusqlite::params![resets, extra.to_string()],
            )
            .unwrap();
        }
        let refused = |model: Option<&'static str>| {
            let s = s.clone();
            async move { cold_refusal(&s, "s1", model).await.unwrap() }
        };
        assert!(refused(None).await.is_none(), "off by default");
        let patch = |on: bool| update(State(s.clone()), Path("a1".into()), Bytes::from(json!({"dailyGuardEnabled": on}).to_string()));
        assert_eq!(patch(true).await.unwrap().0["data"]["dailyGuardEnabled"], true);
        let why = refused(Some("gemini-3-pro")).await.expect("Gemini is at 50% of a week one or two weekdays old");
        assert!(why.starts_with("Every Antigravity account is at its usage cap.\na1 (Gemini models): Daily guard reached: 50% used;"), "{why}");
        assert!(refused(Some("claude-opus-4-5")).await.is_none(), "the other group is untouched");
        let resolved = resolve_account_for_session(&s, "s1", None, Some("gemini-3-pro")).await.unwrap_err();
        assert_eq!(resolved, why);
        assert_eq!(patch(false).await.unwrap().0["data"]["dailyGuardEnabled"], false);
        assert!(refused(Some("gemini-3-pro")).await.is_none());
        // The switch is in the account record and the list, for every account.
        let listed = list(State(s.clone())).await.unwrap().0;
        assert_eq!(listed["data"]["accounts"][0]["dailyGuardEnabled"], false);
        assert!(update(State(s.clone()), Path("a1".into()), Bytes::from(json!({"dailyGuardEnabled": "yes"}).to_string())).await.is_err());
    }
}
