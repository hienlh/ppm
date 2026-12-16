use crate::{api, basic::settings_store, Server};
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

pub(crate) fn accounts(db: &Connection) -> Result<Vec<Value>, api::Failure> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS antigravity_accounts (
            id TEXT PRIMARY KEY,
            label TEXT,
            email TEXT,
            plan_type TEXT,
            home TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'active',
            added_at TEXT NOT NULL DEFAULT (datetime('now'))
        )",
    )?;
    let mut stmt = db.prepare(
        "SELECT id, coalesce(label, email, substr(id,1,8)), email, plan_type, home, status, added_at
         FROM antigravity_accounts
         ORDER BY CASE WHEN id='default' THEN 0 ELSE 1 END, added_at ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "label": r.get::<_, String>(1)?,
            "email": r.get::<_, Option<String>>(2)?,
            "planType": r.get::<_, Option<String>>(3)?,
            "home": r.get::<_, String>(4)?,
            "status": if r.get::<_, String>(5)? == "disabled" { "disabled" } else { "active" },
            "addedAt": r.get::<_, String>(6)?,
        }))
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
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

async fn list(State(s): State<Server>) -> api::Reply {
    sync_default_account(&s).await;
    api::db(s, |db| {
        let strategy = settings_store::get(db, "ai")?
            .and_then(|v| v.pointer("/providers/antigravity/account_strategy").cloned())
            .unwrap_or(json!("round-robin"));
        Ok(api::ok(json!({"accounts": accounts(db)?, "strategy": strategy})))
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

async fn update(State(s): State<Server>, Path(id): Path<String>, raw: Bytes) -> api::Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let status = match body["status"].as_str() {
        Some("active") => "active",
        Some("disabled") => "disabled",
        _ => return Err(api::bad("status must be active or disabled")),
    };
    let home = s.home.clone();
    let id_for_clear = id.clone();
    let reply = api::db(s, move |db| {
        let Some(mut row) = get_account(db, &id)? else {
            return Err(api::Failure(StatusCode::NOT_FOUND, "Account not found".into()));
        };
        db.execute(
            "UPDATE antigravity_accounts SET status=? WHERE id=?",
            rusqlite::params![status, id],
        )?;
        row["status"] = json!(status);
        Ok(api::ok(row))
    })
    .await?;
    if status == "active" {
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
    db.execute(
        "INSERT OR REPLACE INTO managed_session_accounts(session, provider, account) VALUES (?1, 'antigravity', ?2)",
        rusqlite::params![session_id, account_id],
    )?;
    Ok(())
}

pub(crate) async fn resolve_account_for_session(
    s: &Server,
    session_id: &str,
    brain_dir: Option<&FsPath>,
) -> Option<Value> {
    static NEXT_SESSION: AtomicUsize = AtomicUsize::new(0);
    let sid = session_id.to_owned();
    let brain = brain_dir.map(FsPath::to_path_buf);
    let (rows, strategy, sticky, brain_match) = api::db(s.clone(), move |db| {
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
                let _ = db.execute(
                    "INSERT OR REPLACE INTO managed_session_accounts(session, provider, account) VALUES (?1, 'antigravity', ?2)",
                    rusqlite::params![sid, aid],
                );
            }
        }
        let sticky: Option<String> = db
            .query_row(
                "SELECT account FROM managed_session_accounts WHERE provider='antigravity' AND session=?1",
                [&sid],
                |r| r.get(0),
            )
            .optional()?;
        Ok((rows, strategy, sticky, brain_match))
    })
    .await
    .ok()?;

    if brain_match.is_some() {
        return brain_match;
    }

    if let Some(sticky_id) = sticky {
        if let Some(acc) = rows.iter().find(|r| {
            r["id"] == sticky_id
                && r["status"] != "disabled"
                && !is_auth_failed(&s.home, &sticky_id)
        }) {
            return Some(acc.clone());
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
        return None;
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
            let _ = db.execute(
                "INSERT OR REPLACE INTO managed_session_accounts(session, provider, account) VALUES (?1, 'antigravity', ?2)",
                rusqlite::params![sid, aid],
            );
            Ok(())
        })
        .await;
    }
    Some(picked)
}
