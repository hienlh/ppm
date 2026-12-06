// With CLI-owned logins, the default account has no managed account ID.
use crate::basic::settings_store;
use crate::{api, Server};
use axum::extract::State;
use axum::{
    routing::{get, post},
    Router,
};
use serde_json::{json, Value};
mod backup;
mod claude_accounts;
mod claude_usage;
pub(crate) use claude_usage::{fetch_for_token as claude_usage_for_token, latest as claude_usage_latest, legacy_access_token as claude_legacy_access_token, sample as claude_usage_sample};
pub(crate) mod codex_accounts;
pub(crate) mod oauth;
pub(crate) mod store;
pub(crate) mod retry;

fn valid_strategy(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some("round-robin" | "fill-first" | "lowest-usage")
    )
}

fn normalize_max_retry(v: Option<Value>) -> Value {
    match v {
        Some(Value::Number(n)) => {
            if let Some(f) = n.as_f64().filter(|f| f.is_finite() && *f >= 0.0 && f.fract() == 0.0) {
                if f == 0.0 {
                    json!(0)
                } else if f < 9_007_199_254_740_992.0 {
                    json!(f as i64)
                } else {
                    json!(f)
                }
            } else {
                Value::Number(n)
            }
        }
        Some(Value::String(s)) => {
            let trimmed = s.trim_start();
            let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<i64>().map(|n| json!(n)).unwrap_or(json!(0))
        }
        _ => json!(0),
    }
}

fn rotation_settings(db: &rusqlite::Connection) -> Result<Value, api::Failure> {
    let cooldown = settings_store::get(db, "account_cooldown_enabled")?.unwrap_or(json!(false));
    let now = chrono::Utc::now().timestamp();
    let active = store::all(db, "claude")?
        .iter()
        .filter(|a| {
            a["status"] == "active"
                || (a["status"] == "cooldown"
                    && (cooldown != true || a["cooldownUntil"].as_i64().unwrap_or(0) <= now))
        })
        .count();
    Ok(json!({
        "strategy": settings_store::get(db, "account_strategy")?.unwrap_or(json!("round-robin")),
        "maxRetry": normalize_max_retry(settings_store::get(db, "account_max_retry")?),
        "cooldownEnabled": cooldown,
        "activeCount": active
    }))
}

async fn settings(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| Ok(api::ok(rotation_settings(db)?))).await
}

async fn update_settings(State(s): State<Server>, body: axum::body::Bytes) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
    };
    if body.is_null() {
        return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
    }
    api::db(s, move |db| {
        if let Some(v) = body.get("strategy") {
            if !valid_strategy(v) {
                return Err(api::bad(
                    "strategy must be round-robin, fill-first, or lowest-usage",
                ));
            }
            settings_store::put(db, "account_strategy", v)?;
        }
        if let Some(v) = body.get("maxRetry") {
            let Some(n) = v.as_f64().filter(|n| n.is_finite() && *n >= 0.0 && n.fract() == 0.0) else {
                return Err(api::bad("maxRetry must be a non-negative integer"));
            };
            let normalized = if n == 0.0 {
                json!(0)
            } else if n < 9_007_199_254_740_992.0 {
                json!(n as i64)
            } else {
                json!(n)
            };
            settings_store::put(db, "account_max_retry", &normalized)?;
        }
        if let Some(v) = body.get("cooldownEnabled") {
            if !v.is_boolean() {
                return Err(api::bad("cooldownEnabled must be a boolean"));
            }
            settings_store::put(db, "account_cooldown_enabled", v)?;
        }
        Ok(api::ok(rotation_settings(db)?))
    })
    .await
    .into_response()
}

async fn codex_list(State(s): State<Server>) -> api::Reply {
    let accounts_state=s.account_codex.clone();
    api::db(s, move |db| {
        let strategy = stored_codex_strategy(db)?;
        let mut accounts = store::all(db, "codex")?;
        for a in &mut accounts {
            a["signedOut"] = json!(accounts_state.refusal(a["id"].as_str().unwrap_or(""))==Some(None));
        }
        Ok(api::ok(json!({"accounts":accounts,"strategy":strategy})))
    })
    .await
}

async fn codex_strategy(State(s): State<Server>, raw: axum::body::Bytes) -> api::Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let strategy = body["strategy"].clone();
    if !valid_strategy(&strategy) {
        return Err(api::bad(
            "strategy must be one of: round-robin, fill-first, lowest-usage",
        ));
    }
    api::db(s, move |db| {
        let mut ai=settings_store::get(db,"ai")?.unwrap_or(json!({}));
        if ai.pointer("/providers/codex").is_none(){ai["providers"]["codex"]=json!({"type":"cli","cli_command":"codex"});}
        ai["providers"]["codex"]["account_strategy"]=strategy.clone();
        settings_store::put(db,"ai",&ai)?;
        Ok(api::ok(json!({"strategy":strategy})))
    })
    .await
}
fn stored_codex_strategy(db:&rusqlite::Connection)->Result<Value,api::Failure>{
    Ok(settings_store::get(db,"ai")?.and_then(|ai|ai.pointer("/providers/codex/account_strategy").filter(|v|valid_strategy(v)).cloned()).unwrap_or(json!("round-robin")))
}

pub fn routes() -> Router<Server> {
    let claude = Router::new()
        .route("/", get(claude_accounts::list).post(claude_accounts::add))
        .route("/active", get(claude_accounts::active))
        .route("/settings", get(settings).put(update_settings))
        .route("/pick", post(claude_accounts::pick))
        .route(
            "/{id}",
            axum::routing::patch(claude_accounts::patch).delete(claude_accounts::delete),
        )
        .route("/{id}/verify", post(claude_accounts::verify_saved))
        .route("/test-raw-token", post(claude_usage::test_raw))
        .route("/{id}/test-token", post(claude_usage::test_saved))
        .route("/{id}/limit-reset", post(claude_usage::reset))
        .route("/oauth/start", get(oauth::start))
        .route("/oauth/url", get(oauth::url))
        .route("/oauth/exchange", post(oauth::exchange))
        .route("/oauth/callback", get(oauth::callback))
        .route("/oauth/refresh/{id}", post(oauth::refresh_route))
        .route("/export", post(backup::export))
        .route("/import", post(backup::import))
        .route("/test-export", post(backup::test_export))
        .route("/usage", get(claude_usage::all))
        .route("/{id}/usage", get(claude_usage::usage))
        .route("/{id}/usage-history", get(claude_usage::history))
        .fallback(crate::static_files::unmatched_req)
        .method_not_allowed_fallback(crate::static_files::unmatched_req);
    // `PATCH /:id` also answers the one-segment paths that have a route of their own: the reference's
    // router takes `/active` as an id, so `PATCH /api/accounts/active` reaches the same handler.
    let claude = [
        "active", "settings", "pick", "test-raw-token", "export", "import", "test-export", "usage",
    ]
    .into_iter()
    .fold(claude, |router, name| {
        router.route(
            &format!("/{name}"),
            axum::routing::patch(move |s: State<Server>, body: crate::body::Body<Value, crate::body::Uncaught500>| {
                claude_accounts::patch(s, axum::extract::Path(name.to_owned()), body)
            }),
        )
    });
    let codex = Router::new()
        .route("/", get(codex_list))
        .route("/export", post(backup::export))
        .route("/import", post(backup::import))
        .route("/strategy", axum::routing::put(codex_strategy))
        .route("/usage", get(codex_accounts::usage))
        .route("/pick", post(codex_accounts::pick))
        .route("/api-key", post(codex_accounts::add_key))
        .route(
            "/{id}",
            axum::routing::patch(codex_accounts::patch).delete(codex_accounts::delete),
        )
        .route("/browser-login", post(codex_accounts::start))
        .route("/device-login", post(codex_accounts::start))
        .route("/browser-login/{id}/status", get(codex_accounts::status))
        .route("/device-login/{id}/status", get(codex_accounts::status))
        .route(
            "/browser-login/{id}",
            axum::routing::delete(codex_accounts::cancel),
        )
        .route(
            "/device-login/{id}",
            axum::routing::delete(codex_accounts::cancel),
        )
        .route(
            "/browser-login/{id}/callback",
            post(codex_accounts::callback),
        )
        .route("/{id}/reset-credit", post(codex_accounts::reset))
        .fallback(crate::static_files::unmatched_req)
        .method_not_allowed_fallback(crate::static_files::unmatched_req);
    let codex = [
        "export", "import", "strategy", "usage", "pick", "api-key", "browser-login", "device-login",
    ]
    .into_iter()
    .fold(codex, |router, name| {
        router.route(
            &format!("/{name}"),
            axum::routing::patch(move |s: State<Server>, raw: axum::body::Bytes| {
                codex_accounts::patch(s, axum::extract::Path(name.to_owned()), raw)
            }),
        )
    });
    Router::new()
        .nest("/api/accounts", claude)
        .nest("/api/codex-accounts", codex)
}

/// A CLI login is selected by its configuration directory. The host passes
/// this context to each child so concurrent logins never change process env.
#[derive(Default)]
pub struct CliLogin {
    pub config_dir: Option<std::path::PathBuf>,
    pub token: Option<String>,
}

pub(crate) fn bind(
    db: &rusqlite::Connection,
    session: &str,
    provider: &str,
    id: &str,
) -> Result<(), api::Failure> {
    if provider == "antigravity" {
        return crate::antigravity::bind_session_account(db, session, id);
    }
    let account = store::account(db, provider, id)?
        .ok_or_else(|| api::bad("That account no longer exists."))?;
    if account["status"] == "disabled" {
        return Err(api::bad("That account is switched off."));
    }
    db.execute("INSERT OR REPLACE INTO managed_session_accounts(session,provider,account) VALUES (COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?1),?1),?2,?3)",rusqlite::params![session,provider,id])?;
    Ok(())
}

pub(crate) async fn pick_account(s: Server, provider: &str) -> Result<Value, api::Failure> {
    let reply = match provider {
        "claude" => claude_accounts::pick(State(s)).await?,
        "codex" => codex_accounts::pick(State(s)).await?,
        "antigravity" => crate::antigravity::pick(State(s)).await?,
        _ => return Ok(Value::Null),
    };
    Ok(reply.0["data"].clone())
}

pub(crate) async fn poll_managed_usage(s:Server){
    use tokio::time::{sleep,Duration};
    loop{
        if let Ok(rows)=api::db(s.clone(),|db|store::all(db,"claude")).await{
            for row in rows{
                let Some(id)=row["id"].as_str()else{continue};
                if row["reauthRequired"]==true{continue}
                if row["expiresAt"].as_i64().is_some_and(|t|t<=chrono::Utc::now().timestamp()+60) && oauth::refresh(s.clone(),id.into(),false).await.is_err(){continue}
                let _=claude_usage::sample(s.clone(),id.to_owned()).await;
                sleep(Duration::from_secs(1)).await;
            }
        }
        sleep(Duration::from_secs(300)).await;
    }
}

pub(crate) async fn session_login(
    s: Server,
    session: String,
    provider: &'static str,
) -> Result<Option<(String,String)>, api::Failure> {
    use rusqlite::OptionalExtension;
    let key = session.clone();
    let home = s.home.clone();
    let counts = s.account_retries.clone();
    let (mut bound,managed)=api::db(s.clone(),move|db|{
        if provider=="claude"{claude_accounts::clear_expired_cooldowns(db,&home,&counts)?;}
        let id:Option<String>=db.query_row("SELECT account FROM managed_session_accounts WHERE provider=? AND session=COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?2),?2)",rusqlite::params![provider,key],|r|r.get(0)).optional()?;
        let rows=store::all(db,provider)?;
        let mut bound=id.filter(|id|rows.iter().any(|a|a["id"]==id.as_str() && a["status"]=="active" && a["reauthRequired"]!=true));
        if provider=="claude"{
            if let Some(id)=&bound{
                let usage=claude_usage::latest(db,id)?;
                let parked=settings_store::get(db,&format!("claude_limit_until/{id}"))?.and_then(|v|v.as_i64()).unwrap_or(0)>chrono::Utc::now().timestamp();
                if parked || usage["session"]["utilization"].as_f64().unwrap_or(0.)>=0.95 || usage["weekly"]["utilization"].as_f64().unwrap_or(0.)>=1.{bound=None;}
            }
        }
        Ok((bound,!rows.is_empty()))
    }).await?;
    if !managed {
        return Ok(None);
    }
    if provider=="codex"{
        if bound.as_ref().is_some_and(|id|s.account_codex.refusal(id).is_some()){bound=None;}
        if let Some(key)=bound.clone(){
            let record=api::db(s.clone(),move|db|store::account(db,"codex",&key)).await?;
            if let Some(record)=record{
                let q=codex_accounts::quota(&record).await.unwrap_or_default();
                if ["fiveHour","sevenDay"].iter().any(|k|q[*k].as_f64().unwrap_or(0.)>=1.){bound=None;}
            }
        }
    }
    let id = match bound {
        Some(id) => id,
        None => pick_account(s.clone(), provider).await?["id"]
            .as_str()
            .ok_or_else(|| api::bad("No account is available."))?
            .to_owned(),
    };
    let home = s.home.clone();
    api::db(s, move |db| {
        bind(db, &session, provider, &id)?;
        let value = if provider == "claude" {
            store::tokens(db, &home, provider, &id)?.unwrap_or_default()["accessToken"].clone()
        } else {
            store::account(db, provider, &id)?.unwrap_or_default()["home"].clone()
        };
        Ok(Some((id,
            value
                .as_str()
                .ok_or_else(|| api::bad("Account login is unavailable."))?
                .to_owned(),
        )))
    })
    .await
}

/// Resolve the Claude account for a one-shot call (Logs AI issues/report), matching TS
/// `claudeCompleteOnce`: returns `Ok(None)` when no managed accounts exist (fall back to
/// environment credentials), else picks via the configured account router and ensures a
/// fresh access token.
pub(crate) async fn claude_one_shot_login(s: Server) -> Result<Option<(String, String)>, String> {
    let managed = api::db(s.clone(), |db| Ok(!store::all(db, "claude")?.is_empty()))
        .await
        .map_err(|e| e.1)?;
    if !managed {
        return Ok(None);
    }
    let picked = pick_account(s.clone(), "claude").await.map_err(|e| e.1)?;
    let Some(id) = picked["id"].as_str().map(str::to_owned) else {
        return Err("No Claude account can take a request right now".into());
    };
    let home = s.home.clone();
    let check_id = id.clone();
    let (needs_refresh, has_refresh, expired) = api::db(s.clone(), move |db| {
        let now = chrono::Utc::now().timestamp();
        let a = store::account(db, "claude", &check_id)?;
        let t = store::tokens(db, &home, "claude", &check_id)?.unwrap_or_default();
        let exp = a.as_ref().and_then(|v| v["expiresAt"].as_i64());
        let has_rt = t["refreshToken"].as_str().is_some_and(|r| !r.is_empty());
        Ok((
            exp.is_some_and(|e| e <= now + 60),
            has_rt,
            exp.is_some_and(|e| e <= now),
        ))
    })
    .await
    .map_err(|e| e.1)?;
    if needs_refresh && has_refresh {
        if oauth::refresh(s.clone(), id.clone(), false).await.is_err() && expired {
            return Err("The Claude account's sign-in has expired".into());
        }
    }
    let home = s.home.clone();
    let read_id = id.clone();
    let token = api::db(s, move |db| {
        let now = chrono::Utc::now().timestamp();
        let Some(a) = store::account(db, "claude", &read_id)? else {
            return Ok(None);
        };
        if a["reauthRequired"] == true
            || a["expiresAt"].as_i64().is_some_and(|e| e <= now)
        {
            return Ok(None);
        }
        let t = store::tokens(db, &home, "claude", &read_id)?.unwrap_or_default();
        Ok(t["accessToken"]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(str::to_owned))
    })
    .await
    .map_err(|e| e.1)?;
    let Some(token) = token else {
        return Err("The Claude account's sign-in has expired".into());
    };
    Ok(Some((id, token)))
}

/// Resolve the Codex account `CODEX_HOME` for a one-shot call, matching TS `pickOneShotAccount("codex")`:
/// returns `Ok(None)` when no managed Codex accounts exist (fall back to ambient `~/.codex`), else picks
/// the lowest-usage active, non-parked account without touching the chat round-robin cursor.
pub(crate) async fn codex_one_shot_home(s: Server) -> Result<Option<(String, String)>, String> {
    let managed = api::db(s.clone(), |db| Ok(!store::all(db, "codex")?.is_empty()))
        .await
        .map_err(|e| e.1)?;
    if !managed {
        return Ok(None);
    }
    let picked = codex_accounts::select_one_shot(&s).await.map_err(|e| e.1)?;
    let Some(id) = picked["id"].as_str().map(str::to_owned) else {
        return Err("No Codex account can take a request right now".into());
    };
    let read_id = id.clone();
    let home = api::db(s, move |db| {
        Ok(store::account(db, "codex", &read_id)?
            .and_then(|a| a["home"].as_str().filter(|v| !v.is_empty()).map(str::to_owned)))
    })
    .await
    .map_err(|e| e.1)?;
    let Some(home) = home else {
        return Err("That Codex account no longer exists".into());
    };
    Ok(Some((id, home)))
}

pub(crate) async fn record_claude_success(s: Server, id: String) {
    let _ = api::db(s, move |db| {
        if let Some(mut a) = store::account(db, "claude", &id)? {
            let prev = a["totalRequests"].as_i64().unwrap_or(0);
            a["totalRequests"] = json!(prev + 1);
            a["lastUsedAt"] = json!(chrono::Utc::now().timestamp());
            store::update(db, "claude", &a)?;
        }
        Ok(())
    })
    .await;
}

pub(crate) async fn record_claude_problem(s: Server, id: String, failure: retry::Failure) {
    match failure {
        retry::Failure::Auth => {
            let _ = retry::auth_failed(s, id).await;
        }
        retry::Failure::Limit(_, until) => {
            let _ = retry::park(s, id, until).await;
        }
        retry::Failure::Transient | retry::Failure::Overloaded => {
            let _ = retry::rate_limited(s, id).await;
        }
    }
}

/// Test seed: one active Claude account whose access token is `token` (an OAuth token, so the CLI gets it as
/// `CLAUDE_CODE_OAUTH_TOKEN`).
#[cfg(test)]
pub(crate) fn seed_claude_account(s: &Server, id: &str, token: &str) {
    let record = json!({"id":id,"label":id,"email":null,"expiresAt":null,"status":"active","cooldownUntil":null,
        "priority":0,"totalRequests":0,"lastUsedAt":null,"createdAt":0,"reauthRequired":false});
    let db = s._db_anchor.lock().unwrap();
    store::save(&db, &s.home, "claude", &record, &json!({"accessToken":token,"refreshToken":""})).unwrap();
}
