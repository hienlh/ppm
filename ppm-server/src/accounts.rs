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
pub(crate) use claude_accounts::{priority_of, MAX_PRIORITY, MIN_PRIORITY, PATCH_FIELDS as CLAUDE_PATCH_FIELDS};
pub(crate) mod claude_usage;
mod usage_reset_retry;
pub(crate) mod claude_fable;
pub(crate) use claude_usage::{fetch_for_token as claude_usage_for_token, latest as claude_usage_latest, legacy_access_token as claude_legacy_access_token, sample as claude_usage_sample};
pub(crate) mod codex_accounts;
pub(crate) mod codex_usage_cache;
pub(crate) mod codex_credit_hold;
pub(crate) mod codex_fallback;
pub(crate) mod daily_guard;
pub(crate) mod codex_reserve;
pub(crate) mod codex_reserve_route;
pub(crate) mod chat_work_kind;
pub(crate) mod usage_caps;
pub(crate) mod orphans;
pub(crate) mod oauth;
pub(crate) mod store;
pub(crate) mod retry;
pub(crate) mod session_status;
pub(crate) mod running_chats;
mod hold_reports;

fn valid_strategy(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some("round-robin" | "fill-first" | "lowest-usage")
    )
}

pub(crate) fn normalize_max_retry(v: Option<Value>) -> Value {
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
        let now = chrono::Utc::now().timestamp_millis();
        for a in &mut accounts {
            a["signedOut"] = json!(accounts_state.refusal(a["id"].as_str().unwrap_or(""))==Some(None));
            a["capState"] = usage_caps::state_for(db, "codex", a, now);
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
        .route("/running-chats", get(running_chats::list))
        .route("/{id}/usage", get(claude_usage::usage))
        .route("/{id}/usage/refresh", post(claude_usage::refresh_usage))
        .route("/{id}/usage-history", get(claude_usage::history))
        .fallback(crate::static_files::unmatched_req)
        .method_not_allowed_fallback(crate::static_files::unmatched_req);
    // `PATCH /:id` also answers the one-segment paths that have a route of their own: the reference's
    // router takes `/active` as an id, so `PATCH /api/accounts/active` reaches the same handler.
    let claude = [
        "active", "settings", "pick", "test-raw-token", "export", "import", "test-export", "usage", "running-chats",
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
        .route("/api/codex-fallback", axum::routing::put(codex_fallback::set_route))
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
    // One statement that checks the account again as it writes: a delete between the read above and this write must not leave
    // a binding behind (ppm/184).
    if !orphans::bind_if_account_exists(db, session, provider, id)? {
        return Err(api::bad("That account no longer exists."));
    }
    Ok(())
}

/// `pick_account` for a request on `model`: for Claude, a Fable model also honours each account's Fable cap.
pub(crate) async fn pick_account_for(s: Server, provider: &str, model: Option<&str>) -> Result<Value, api::Failure> {
    if provider == "claude" { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
        return claude_accounts::pick_for(s, usage_caps::is_fable_model(model)).await;
    }
    pick_account(s, provider).await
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

/// When a sweep of the Claude accounts last ended, by anything. Settings' last refresh is kept apart, outside this
/// lock (`Usage::claude_refreshed`), so a click within the gap answers without waiting for a sweep.
#[derive(Default)]
pub(crate) struct ClaudeSweep {
    done: Option<std::time::Instant>,
}
/// TS `ACCOUNTS_REFRESH_MIN_GAP_MS`: a Settings refresh this soon after the last one asks nothing.
pub(crate) const ACCOUNTS_REFRESH_MIN_GAP: std::time::Duration = std::time::Duration::from_secs(30);
/// TS `ACCOUNT_STAGGER_MS`: the gap between two accounts in one sweep.
const ACCOUNT_STAGGER: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(test)]
#[path = "accounts/usage_recovery_tests.rs"]
mod usage_recovery_tests;

/// One pass over the Claude accounts, in series (TS `sweepSource` over `claudeUsageSource`).
async fn sweep_claude_accounts(s:&Server){
    let Ok(rows)=api::db(s.clone(),|db|store::all(db,"claude")).await else{return};
    let mut asked=false;
    for row in rows{
        let Some(id)=row["id"].as_str()else{continue};
        if row["status"]=="disabled"{claude_usage::record_skip(id,"disabled","Usage refresh skipped: account disabled");continue}
        if row["reauthRequired"]==true{claude_usage::record_skip(id,"reauth","Usage refresh skipped: sign in again");continue}
        if row["expiresAt"].as_i64().is_some_and(|t|t<=chrono::Utc::now().timestamp()+60) {
            // `oauth::refresh` says why in its own line; this one says what the sweep did about it.
            if let Err(e)=oauth::refresh(s.clone(),id.into(),false).await{
                log_info!("usage", "{}: token expired and could not be renewed, skipped this pass ({})",row["label"].as_str().unwrap_or(id),e.1.chars().take(120).collect::<String>());
                claude_usage::record_skip(id,"refresh_failed","Usage token refresh failed; sign in again");
                continue;
            }
        }
        if let Some(left)=claude_usage::cooling_down(id){
            log_info!("usage", "{} ({id}): rate-limited, {}s remaining",row["label"].as_str().unwrap_or(id),left.as_millis().div_ceil(1000));
            continue;
        }
        if asked{tokio::time::sleep(ACCOUNT_STAGGER).await}
        asked=true;
        let _=claude_usage::sample(s.clone(),id.to_owned()).await;
    }
}
/// A sweep unless one that ended after `asked` already covered it (TS `sweepUsageSource`: callers share the pass in flight).
async fn sweep_claude_usage(s:&Server,asked:std::time::Instant,refresh:bool){
    // TS checks the gap before it joins or starts a pass, so a click this soon answers at once, even while the
    // poller sweeps. A refresh still running has not set the mark yet, so a second click joins it below, as in TS.
    let refreshed=||*s.usage.claude_refreshed.lock().unwrap()=Some(std::time::Instant::now());
    if refresh && s.usage.claude_refreshed.lock().unwrap().is_some_and(|r|r.elapsed()<ACCOUNTS_REFRESH_MIN_GAP){return}
    let mut marks=s.usage.claude_sweep.lock().await;
    if marks.done.is_some_and(|d|d>=asked){
        if refresh{refreshed()}
        return;
    }
    sweep_claude_accounts(s).await;
    marks.done=Some(std::time::Instant::now());
    if refresh{refreshed()}
}
/// TS `refreshAllAccountUsages`: Settings → Accounts' refresh button asks Anthropic for every Claude account now. It
/// runs apart from the request, so a client that hangs up does not cut the sweep short (TS keeps going).
pub(crate) async fn refresh_claude_usage(s:Server){
    let asked=std::time::Instant::now();
    let _=tokio::spawn(async move{sweep_claude_usage(&s,asked,true).await}).await;
}

pub(crate) async fn poll_managed_usage(s:Server){
    loop{
        sweep_claude_usage(&s,std::time::Instant::now(),false).await;
        tokio::time::sleep(std::time::Duration::from_secs(300)).await;
    }
}

/// Which login a session-less listing (the Codex model list) reads on (TS `CodexListingLogin`).
#[derive(Debug, PartialEq)]
pub(crate) enum CodexListingLogin {
    /// No account is switched on: a new chat runs on the machine's own `~/.codex`, so the listing does too.
    Ambient,
    /// The `CODEX_HOME` of an account a new chat could get.
    Account(String),
    /// Accounts are on but a new chat would be refused (all signed out, or all held by their daily guard): nothing to
    /// read on, and never the machine's own login.
    None,
}

/// TS `codexLoginForListing`: the login a new chat would run on, without moving the round-robin cursor. An account
/// with quota left is preferred; with every account out of quota a chat still gets one, and so does the listing.
pub(crate) async fn codex_login_for_listing(s: &Server) -> Result<CodexListingLogin, api::Failure> {
    let rows = api::db(s.clone(), |db| store::all(db, "codex")).await?;
    if !rows.iter().any(|a| a["status"] != "disabled") {
        return Ok(CodexListingLogin::Ambient);
    }
    let refusal = |a: &Value| s.account_codex.refusal(a["id"].as_str().unwrap_or(""));
    let servable: Vec<&Value> = rows.iter().filter(|a| a["status"] != "disabled" && refusal(a) != Some(None)).collect();
    if servable.is_empty() {
        return Ok(CodexListingLogin::None);
    }
    let usable: Vec<&Value> = servable.iter().copied().filter(|a| refusal(a).is_none()).collect();
    let mut candidates = if usable.is_empty() { servable } else { usable.clone() };
    // A listing is no work of any kind, so the reserve does not shape which login it reads on.
    let blocked = codex_accounts::guard_blocked(s, &usable, codex_reserve::WorkClass::UserOwned).await;
    if !blocked.is_empty() {
        if blocked.len() == usable.len() {
            return Ok(CodexListingLogin::None);
        }
        candidates.retain(|a| !blocked.iter().any(|b| a["id"] == b.id.as_str()));
    }
    Ok(CodexListingLogin::Account(candidates[0]["home"].as_str().unwrap_or_default().to_owned()))
}

/// TS `dailyGuardError`, checked at every turn of a live Codex chat: the refusal when the account the chat is bound to
/// opted into pacing and is over its cap. The chat does not move to another account, as it would on a connect.
pub(crate) async fn codex_turn_guard(s: Server, session: String) -> Result<Option<String>, api::Failure> {
    use rusqlite::OptionalExtension;
    let key = session.clone();
    let account = api::db(s.clone(), move |db| {
        let id: Option<String> = db
            .query_row("SELECT account FROM managed_session_accounts WHERE provider='codex' AND session=COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?1),?1)", [&key], |r| r.get(0))
            .optional()?;
        match id {
            Some(id) => store::account(db, "codex", &id),
            None => Ok(None),
        }
    })
    .await?;
    Ok(match account {
        Some(account) if codex_credit_hold::active(&account,chrono::Utc::now().timestamp()) => None,
        Some(account) => {
            let quota=codex_accounts::usage_of(&s,&account).await;
            // Let session_login create the incident and choose only an authorized fallback.
            if !codex_credit_hold::reading_current(&account,&quota,chrono::Utc::now().timestamp()) || codex_credit_hold::depletion(&quota).is_some() { None }
            // The reserve is not judged here: this check cannot move the chat, and `session_login`, which runs at
            // every turn right after it, either moves an ordinary chat to an account below its line or refuses it.
            else { codex_accounts::guard_refusal(&s,&account,codex_reserve::WorkClass::UserOwned,&session).await }
        },
        None => None,
    })
}

/// The heads-up for a chat the user opened whose Codex account is past its reserve line: once a day, never a refusal.
/// `None` for every other chat, for a chat on no account yet, and after the day's notice.
pub(crate) async fn codex_reserve_notice(s: Server, session: String) -> Option<String> {
    use rusqlite::OptionalExtension;
    let key = session.clone();
    let account = api::db(s.clone(), move |db| {
        if chat_work_kind::class_of_session(db, &key) != codex_reserve::WorkClass::UserOwned {
            return Ok(None);
        }
        let id: Option<String> = db
            .query_row("SELECT account FROM managed_session_accounts WHERE provider='codex' AND session=COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?1),?1)", [&key], |r| r.get(0))
            .optional()?;
        match id {
            Some(id) => store::account(db, "codex", &id),
            None => Ok(None),
        }
    })
    .await
    .ok()
    .flatten()?;
    codex_accounts::reserve_notice(&s, &account, &session).await
}

/// What a first turn of a Codex chat that no app-server holds yet would be refused with, were it started now: the
/// words `session_login_for` refuses with when every usable account is held back by its daily guard, a usage cap or,
/// for ordinary work, its Codex reserve. Read-only (ppm/232): it never moves the round-robin cursor and writes nothing,
/// so a message sent to a chat can be refused before it goes in, instead of being answered "started" and failing
/// inside the chat.
pub(crate) async fn codex_cold_refusal(s: &Server, session: &str) -> Result<Option<String>, api::Failure> {
    // The same work class `session_login_for` reads: what the chat's creator said its work is.
    let class = {
        let key = session.to_owned();
        api::db(s.clone(), move |db| Ok(chat_work_kind::class_of_session(db, &key))).await?
    };
    codex_cold_refusal_for(s, session, class).await
}

/// `codex_cold_refusal` for a chat whose work class is known before it is recorded: `create_session` checks the chat
/// it is about to make with the kind its caller declared, so ordinary work is held to the reserve and media, scripts
/// and codex-only work may spend it, exactly as the chat's first turn will be.
pub(crate) async fn codex_cold_refusal_for(s: &Server, session: &str, class: codex_reserve::WorkClass) -> Result<Option<String>, api::Failure> {
    let rows = api::db(s.clone(), |db| store::all(db, "codex")).await?;
    let usable: Vec<&Value> = rows
        .iter()
        .filter(|a| a["status"] == "active" && s.account_codex.refusal(a["id"].as_str().unwrap_or("")).is_none())
        .collect();
    if usable.is_empty() {
        return Ok(None);
    }
    let blocked = codex_accounts::guard_blocked(s, &usable, class).await;
    if blocked.len() != usable.len() {
        return Ok(None);
    }
    codex_accounts::log_blocks(session, &blocked);
    let capped: Vec<(String, usage_caps::CapBlock)> = blocked.iter().filter_map(|b| b.cap.clone()).collect();
    if capped.len() == blocked.len() {
        return Ok(Some(usage_caps::refusal("Codex", &capped, chrono::Utc::now().timestamp_millis()).1));
    }
    Ok(Some(blocked.iter().find(|b| b.cap.is_none()).unwrap_or(&blocked[0]).message.clone()))
}

/// What the next message to the existing chat `session` would be refused with, when the chat runs on Codex (ppm/232):
/// a chat whose app-server is still warm is held to its own account like every later turn (`codex_turn_guard`, which
/// does not move it to another account), any other by the cold rule above. `None` for a chat on another provider.
pub(crate) async fn codex_first_turn_refusal(s: &Server, project: &str, session: &str) -> Result<Option<String>, api::Failure> {
    let id = session.to_owned();
    let codex = api::db(s.clone(), move |db| Ok(crate::basic::sessions::row_provider(db, &id) == "codex")).await?;
    if !codex {
        return Ok(None);
    }
    if s.chats.is_warm(project, session) {
        return codex_turn_guard(s.clone(), session.to_owned()).await;
    }
    codex_cold_refusal(s, session).await
}

/// What the first turn of Claude chat `session` would be refused with, were it started now (ppm/232): every Claude
/// account that could serve is held back by a usage cap or the Daily guard, so the turn would be refused where a chat
/// picks its account (`session_login_for`). Read-only. `None` when any account can take it.
pub(crate) async fn claude_cold_refusal(s: &Server, session: &str) -> Result<Option<String>, api::Failure> {
    let now = chrono::Utc::now().timestamp_millis();
    let (held, every) = api::db(s.clone(), move |db| usage_caps::claude_capped_ids(db, now, false)).await?;
    if held.is_empty() || !every {
        return Ok(None);
    }
    usage_caps::log_pacing_refusals(session, held.iter().map(|(id, _, b)| (id.as_str(), b)));
    let capped: Vec<(String, usage_caps::CapBlock)> = held.into_iter().map(|(_, label, b)| (label, b)).collect();
    Ok(Some(usage_caps::refusal_of("Claude", &capped, now, true).1))
}

/// Whether a Claude turn started now would find an account to run on (one with room, under its caps, signed in, not
/// held), asked without moving the rotation. A turn the CLI opened by itself on an account at its cap cannot move, so
/// PPM closes that CLI and starts a turn of its own instead; it does so only when this says another account can take it
/// (ppm/481).
pub(crate) async fn claude_account_can_take_turn(s: Server, fable: bool) -> bool {
    claude_accounts::can_pick(s, fable).await
}

/// What the next message to the existing chat `session` would be refused with, for a chat on any provider that has
/// accounts (ppm/232): the provider's name and the reason, `None` when the turn would start. Warm Codex chats are held
/// to their own account, every other by the cold rule of its provider.
pub(crate) async fn first_turn_refusal(s: &Server, project: &str, session: &str) -> Result<Option<(&'static str, String)>, api::Failure> {
    let id = session.to_owned();
    let provider = api::db(s.clone(), move |db| Ok(crate::basic::sessions::row_provider(db, &id).to_owned())).await?;
    Ok(match provider.as_str() {
        "codex" => codex_first_turn_refusal(s, project, session).await?.map(|why| ("Codex", why)),
        "claude" => claude_cold_refusal(s, session).await?.map(|why| ("Claude", why)),
        "antigravity" => {
            let model = s.chats.collab_status(project, session)["model"].as_str().map(str::to_owned);
            crate::antigravity::cold_refusal(s, session, model.as_deref()).await?.map(|why| ("Antigravity", why))
        }
        _ => None,
    })
}

/// `first_turn_refusal` for a chat about to be created on `provider`, whose first turn is `child`'s. `class` is the
/// Codex reserve's view of the work its creator declared (the chat is not recorded yet, so it cannot be read back).
pub(crate) async fn cold_refusal_for(s: &Server, provider: &str, child: &str, class: codex_reserve::WorkClass) -> Result<Option<(&'static str, String)>, api::Failure> {
    Ok(match provider {
        "codex" => codex_cold_refusal_for(s, child, class).await?.map(|why| ("Codex", why)),
        "claude" => claude_cold_refusal(s, child).await?.map(|why| ("Claude", why)),
        "antigravity" => crate::antigravity::cold_refusal(s, child, None).await?.map(|why| ("Antigravity", why)),
        _ => None,
    })
}

/// Whether a chat's stored binding still names an account a turn may run on: one that exists, is switched on and needs
/// no new sign-in. `session_login` drops any other binding at the next turn; the usage answers read it too, so that
/// what a chat shows is the account its next turn will use and not a frozen reading of one that is gone (ppm/184).
pub(crate) fn binding_usable(rows: &[Value], id: &str) -> bool {
    rows.iter().any(|a| a["id"] == id && a["status"] == "active" && a["reauthRequired"] != true)
}

pub(crate) async fn session_login(
    s: Server,
    session: String,
    provider: &'static str,
) -> Result<Option<(String,String)>, api::Failure> {
    session_login_for(s, session, provider, None).await
}

/// `session_login` for a turn on `model`: a Fable model also honours each account's Fable cap.
pub(crate) async fn session_login_for(
    s: Server,
    session: String,
    provider: &'static str,
    model: Option<&str>,
) -> Result<Option<(String,String)>, api::Failure> {
    use rusqlite::OptionalExtension;
    let fable = usage_caps::is_fable_model(model);
    // An account held back only by a projection on an old reading is read again before anything is decided.
    if provider == "claude" { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
        usage_caps::reread_claude_near_line(&s, &session, fable).await;
    }
    let key = session.clone();
    let home = s.home.clone();
    let counts = s.account_retries.clone();
    let (mut bound,managed,lapsed,raw_pin)=api::db(s.clone(),move|db|{
        if provider=="claude"{claude_accounts::clear_expired_cooldowns(db,&home,&counts)?;} // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
        let id:Option<String>=db.query_row("SELECT account FROM managed_session_accounts WHERE provider=? AND session=COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?2),?2)",rusqlite::params![provider,key],|r|r.get(0)).optional()?;
        let rows=store::all(db,provider)?;
        // TS `forSession`: a binding whose prompt cache has lapsed is routed like a new chat's (`bindingOutlivedCache`).
        let lapsed=match id.as_deref(){
            Some(bound) if provider=="claude" => { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
                crate::chat::prompt_cache::binding_outlived_cache(db,&home,&key,bound,chrono::Utc::now().timestamp_millis())?.then(||bound.to_owned())
            }
            _=>None,
        };
        let mut bound=id.clone().filter(|id|lapsed.is_none() && binding_usable(&rows,id));
        if provider=="claude"{ // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
            if let Some(id)=&bound{
                let usage=claude_usage::latest(db,id)?;
                let parked=settings_store::get(db,&format!("claude_limit_until/{id}"))?.and_then(|v|v.as_i64()).unwrap_or(0)>chrono::Utc::now().timestamp();
                // A usage cap the account has reached lets go of the chat too: it moves at this turn's start.
                let capped=rows.iter().find(|a|a["id"]==id.as_str()).and_then(|a|usage_caps::block_for(db,"claude",a,chrono::Utc::now().timestamp_millis(),fable)).is_some();
                if parked || capped || usage["session"]["utilization"].as_f64().unwrap_or(0.)>=0.95 || usage["weekly"]["utilization"].as_f64().unwrap_or(0.)>=1.{bound=None;}
            }
        }
        Ok((bound,!rows.is_empty(),lapsed,id))
    }).await?;
    // A durable depletion hold never silently releases the session pin into global rotation.
    // Healthy pins and unconfigured projects retain their existing normal-account behavior.
    if provider == "codex" { // provider-lint: allow(managed Codex depletion holds)
        if let Some(current) = raw_pin {
            let lookup = current.clone();
            let held = api::db(s.clone(), move |db| Ok(match store::account(db,"codex",&lookup)? {
                Some(a) => codex_credit_hold::active(&a,chrono::Utc::now().timestamp()).then_some(a),
                None => Some(json!({"creditHold":{"reason":"the pinned account was removed"}})),
            })).await?;
            if let Some(held) = held {
                return codex_fallback::held_login(s,session,&current,&held).await;
            }
        }
    }
    if !managed { return Ok(None); }
    if provider=="codex"{ // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
        if bound.as_ref().is_some_and(|id|s.account_codex.refusal(id).is_some()){bound=None;}
    }
    // TS `resolveCodexAccountForSession`: an account held back by its daily guard lets go of its chats and is not picked;
    // with every usable account held back the turn is refused in the guard's words.
    let mut exclude: Vec<String> = Vec::new();
    if provider == "codex" { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
        let rows = api::db(s.clone(), |db| store::all(db, "codex")).await?;
        let usable: Vec<&Value> = rows
            .iter()
            .filter(|a| a["status"] == "active" && s.account_codex.refusal(a["id"].as_str().unwrap_or("")).is_none())
            .collect();
        // The bound account's own quota check and every guarded or capped account's read run together: one read per
        // account at a time (`usage_of`), so the bound account, when guarded, is read once and both callers share it.
        let record = bound.as_ref().and_then(|id| rows.iter().find(|a| a["id"] == id.as_str()));
        // What the chat's creator said its work is decides whether the account's reserve holds it back.
        let class = {
            let key = session.clone();
            api::db(s.clone(), move |db| Ok(chat_work_kind::class_of_session(db, &key))).await?
        };
        let (mut bound_usage, mut blocked) = tokio::join!(
            async {
                match record {
                    Some(record) => Some(codex_accounts::usage_of(&s, record).await),
                    None => None,
                }
            },
            codex_accounts::guard_blocked(&s, &usable, class)
        );
        if let (Some(account),Some(quota))=(record,&bound_usage) {
            if !codex_credit_hold::reading_current(account,quota,chrono::Utc::now().timestamp()) {
                bound_usage=None;
                blocked.retain(|b| b.cap.is_some() || account["id"]!=b.id.as_str());
            }
        }
        // A fresh account/read refusal must follow the same scoped route as a turn notification.
        if let (Some(id),Some(quota))=(&bound,&bound_usage) {
            if codex_credit_hold::observe(&s,id,&session,quota).await? {
                let lookup=id.clone();
                let held=api::db(s.clone(),move|db|Ok(store::account(db,"codex",&lookup)?.unwrap_or_default())).await?;
                return codex_fallback::held_login(s,session,id,&held).await;
            }
        }
        if bound_usage.is_some_and(|q| ["fiveHour", "sevenDay"].iter().any(|k| q[*k].as_f64().unwrap_or(0.) >= 1.)) {
            bound = None;
        }
        if !blocked.is_empty() {
            if bound.as_ref().is_some_and(|id| blocked.iter().any(|b| &b.id == id)) {
                bound = None;
            }
            if bound.is_none() && blocked.len() == usable.len() {
                // Every account held back by its own usage cap: the chat says so as such, with when each frees up.
                codex_accounts::log_blocks(&session, &blocked);
                let capped: Vec<(String, usage_caps::CapBlock)> = blocked.iter().filter_map(|b| b.cap.clone()).collect();
                if capped.len() == blocked.len() {
                    return Err(usage_caps::refusal("Codex", &capped, chrono::Utc::now().timestamp_millis()));
                }
                return Err(api::bad(blocked.iter().find(|b| b.cap.is_none()).unwrap_or(&blocked[0]).message.clone()));
            }
            exclude = blocked.into_iter().map(|b| b.id).collect();
        }
    }
    let id = match bound {
        Some(id) => id,
        None => {
            let picked = if provider == "codex" { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
                codex_accounts::select_excluding(&s, None, &exclude).await?
            } else if provider == "claude" { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
                claude_accounts::pick_for(s.clone(), fable).await?
            } else {
                pick_account(s.clone(), provider).await?
            };
            match picked["id"].as_str() {
                Some(id) => id.to_owned(),
                None if provider == "claude" => { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
                    // Nothing left to pick: when caps are why, the refusal names them, and nothing goes over them.
                    let now = chrono::Utc::now().timestamp_millis();
                    let (with_ids, every) = api::db(s.clone(), move |db| usage_caps::claude_capped_ids(db, now, fable)).await?;
                    if with_ids.is_empty() {
                        let reason = api::db(s.clone(), |db| claude_accounts::unavailable_reason(db)).await?;
                        return Err(api::bad(reason));
                    }
                    usage_caps::log_pacing_refusals(&session, with_ids.iter().map(|(id, _, b)| (id.as_str(), b)));
                    let capped: Vec<(String, usage_caps::CapBlock)> = with_ids.into_iter().map(|(_, label, b)| (label, b)).collect();
                    return Err(usage_caps::refusal_of("Claude", &capped, now, every));
                }
                None => return Err(api::bad("No account is available.")),
            }
        }
    };
    if let Some(old) = lapsed.filter(|old| *old != id) {
        log_info!("accounts", "session={session} prompt cache lapsed on {old} — routed to {id}");
    }
    let home = s.home.clone();
    api::db(s, move |db| {
        bind(db, &session, provider, &id)?;
        let value = if provider == "claude" { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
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
    claude_one_shot_login_for(s, None).await
}

/// `claude_one_shot_login` for a call on `model`: a Fable model also honours each account's Fable cap.
pub(crate) async fn claude_one_shot_login_for(s: Server, model: Option<&str>) -> Result<Option<(String, String)>, String> {
    let fable = usage_caps::is_fable_model(model);
    let managed = api::db(s.clone(), |db| Ok(!store::all(db, "claude")?.is_empty()))
        .await
        .map_err(|e| e.1)?;
    if !managed {
        return Ok(None);
    }
    usage_caps::reread_claude_near_line(&s, "", fable).await;
    let picked = claude_accounts::pick_for(s.clone(), fable).await.map_err(|e| e.1)?;
    let Some(id) = picked["id"].as_str().map(str::to_owned) else {
        let now = chrono::Utc::now().timestamp_millis();
        let (capped, every) = api::db(s.clone(), move |db| usage_caps::claude_capped(db, now, fable)).await.map_err(|e| e.1)?;
        if !capped.is_empty() {
            return Err(usage_caps::refusal_of("Claude", &capped, now, every).1);
        }
        return Err("No Claude account can take a request right now".into());
    };
    let token = claude_fresh_token(s, id.clone()).await?;
    Ok(Some((id, token)))
}

/// TS `accountService.ensureFreshToken(id)`: the account's access token, refreshed when it is about to expire.
async fn claude_fresh_token(s: Server, id: String) -> Result<String, String> {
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
    token.ok_or_else(|| "The Claude account's sign-in has expired".to_string())
}

/// Why a one-shot found no account to run on: TS `OneShotError`'s code and message.
#[derive(Debug, PartialEq)]
pub(crate) struct PickRefusal {
    pub code: &'static str,
    pub message: String,
}

impl PickRefusal {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

/// TS `accountSelector.canServe`: switched on, holding a token it can authenticate with, and not at a cap.
fn claude_can_serve(db: &rusqlite::Connection, home: &std::path::Path, a: &Value, now: i64, cooldown_on: bool, fable: bool) -> Result<bool, api::Failure> {
    let selectable = a["status"] == "active" || (!cooldown_on && a["status"] == "cooldown");
    if !selectable || a["reauthRequired"] == true {
        return Ok(false);
    }
    let id = a["id"].as_str().unwrap_or_default();
    let token_ok = match a["expiresAt"].as_i64() {
        None => true,
        Some(at) if at >= now => true,
        // Undecryptable credentials are not this filter's call to make (TS returns true).
        Some(_) => store::tokens(db, home, "claude", id).map_or(true, |t| {
            t.is_none_or(|t| t["refreshToken"].as_str().is_some_and(|r| !r.is_empty()))
        }),
    };
    let (five_hour, weekly) = claude_utilization(db, id)?;
    let at_cap = |u: f64| (u * 100.0).round() >= 100.0;
    let capped = usage_caps::block_for(db, "claude", a, now * 1000, fable).is_some();
    Ok(token_ok && !capped && !at_cap(five_hour) && !at_cap(weekly))
}

/// The latest 5-hour and weekly use of an account (TS `getLatestSnapshotForAccount`), 0 when unknown.
fn claude_utilization(db: &rusqlite::Connection, id: &str) -> Result<(f64, f64), api::Failure> {
    let u = claude_usage::latest(db, id)?;
    Ok((u["session"]["utilization"].as_f64().unwrap_or(0.0), u["weekly"]["utilization"].as_f64().unwrap_or(0.0)))
}

/// TS `pickOneShotAccount("claude", explicit)` (`extension-ai-account.ts` `pickClaude`), then the fresh token
/// `claudeCompleteOnce`'s `resolveAccount(accountId)` gets. The git message and extensions' `ai:complete` run on it.
/// Never the router's pick: that would move the round-robin cursor chats rotate on. The named account when it can
/// serve now, else the usable account with the lowest 5-hour use, then weekly use, then the oldest. `Ok(None)` with
/// no Claude account set up (the CLI's own sign-in answers).
pub(crate) async fn claude_one_shot_pick(s: Server, explicit: Option<String>) -> Result<Option<(String, String)>, PickRefusal> {
    claude_one_shot_pick_for(s, explicit, None).await
}

/// `claude_one_shot_pick` for a call on `model`: a Fable model also honours each account's Fable cap.
pub(crate) async fn claude_one_shot_pick_for(s: Server, explicit: Option<String>, model: Option<&str>) -> Result<Option<(String, String)>, PickRefusal> {
    let fable = usage_caps::is_fable_model(model);
    let home = s.home.clone();
    usage_caps::reread_claude_near_line(&s, "", fable).await;
    let picked = api::db(s.clone(), move |db| {
        let rows = store::all(db, "claude")?;
        let now = chrono::Utc::now().timestamp();
        let cooldown_on = settings_store::get(db, "account_cooldown_enabled")? == Some(json!(true));
        if let Some(explicit) = &explicit {
            let Some(named) = rows.iter().find(|a| a["id"] == explicit.as_str()) else {
                return Ok(Err(PickRefusal::new("BAD_REQUEST", "accountId does not name an active Claude account")));
            };
            if named["status"] == "disabled" {
                return Ok(Err(PickRefusal::new("BAD_REQUEST", "accountId does not name an active Claude account")));
            }
            if claude_can_serve(db, &home, named, now, cooldown_on, fable)? {
                return Ok(Ok(Some(explicit.clone())));
            }
        }
        if rows.is_empty() {
            return Ok(Ok(None));
        }
        let mut usable = Vec::new();
        for a in &rows {
            if claude_can_serve(db, &home, a, now, cooldown_on, fable)? {
                let id = a["id"].as_str().unwrap_or_default().to_owned();
                let (five_hour, weekly) = claude_utilization(db, &id)?;
                usable.push((five_hour, weekly, a["createdAt"].as_i64().unwrap_or(0), id));
            }
        }
        usable.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)).then(a.2.cmp(&b.2)));
        if usable.is_empty() {
            let (capped, every) = usage_caps::claude_capped(db, now * 1000, fable)?;
            if !capped.is_empty() {
                return Ok(Err(PickRefusal::new("NO_ACCOUNT", usage_caps::refusal_of("Claude", &capped, now * 1000, every).1)));
            }
        }
        Ok(usable.into_iter().next().map(|(_, _, _, id)| Some(id))
            .ok_or_else(|| PickRefusal::new("NO_ACCOUNT", "No Claude account can take a request right now")))
    })
    .await
    .map_err(|e| PickRefusal::new("PROVIDER_ERROR", e.1))??;
    let Some(id) = picked else { return Ok(None) };
    let token = claude_fresh_token(s, id.clone()).await.map_err(|e| PickRefusal::new("NO_ACCOUNT", e))?;
    Ok(Some((id, token)))
}

/// Resolve the Codex account `CODEX_HOME` for a one-shot call, matching TS `pickOneShotAccount("codex")`:
/// returns `Ok(None)` when no managed Codex accounts exist (fall back to ambient `~/.codex`), else picks
/// the lowest-usage active, non-parked account without touching the chat round-robin cursor.
pub(crate) async fn codex_one_shot_home(s: Server) -> Result<Option<(String, String)>, String> {
    codex_one_shot_pick(s, None).await.map_err(|e| e.message)
}

/// TS `pickOneShotAccount("codex", explicit)` (`pickCodex`) and the account's `CODEX_HOME`: the named account when it
/// is not disabled and not refused (parked or signed out), else `select_one_shot`'s lowest-usage pick, which moves
/// no cursor. `Ok(None)` with no Codex account set up (the machine's own `~/.codex` answers).
pub(crate) async fn codex_one_shot_pick(s: Server, explicit: Option<String>) -> Result<Option<(String, String)>, PickRefusal> {
    let rows = api::db(s.clone(), |db| store::all(db, "codex")).await.map_err(|e| PickRefusal::new("PROVIDER_ERROR", e.1))?;
    if let Some(explicit) = &explicit {
        let named = rows.iter().find(|a| a["id"] == explicit.as_str());
        if named.is_none_or(|a| a["status"] == "disabled") {
            return Err(PickRefusal::new("BAD_REQUEST", "accountId does not name an active Codex account"));
        }
        if let Some(a)=named.filter(|a|codex_credit_hold::active(a,chrono::Utc::now().timestamp())) {
            return Err(PickRefusal::new("NO_ACCOUNT",codex_credit_hold::message(a)));
        }
    }
    if rows.is_empty() {
        return Ok(None);
    }
    // TS `assertSomeAccountSignedIn`: every enabled account signed out is `NO_ACCOUNT`, in TS's words.
    let enabled: Vec<&Value> = rows.iter().filter(|a| a["status"] != "disabled").collect();
    if !enabled.is_empty() && enabled.iter().all(|a| s.account_codex.refusal(a["id"].as_str().unwrap_or("")) == Some(None)) {
        let labels: Vec<&str> = enabled.iter().map(|a| a["label"].as_str().unwrap_or("")).collect();
        let message = match labels[..] {
            [""] => "The Codex account is signed out (its login was revoked or expired). Press \"Sign in again\" on its card in Settings → Accounts → Codex.".to_owned(),
            [label] => format!("Codex account {label} is signed out (its login was revoked or expired). Press \"Sign in again\" on its card in Settings → Accounts → Codex."),
            _ => format!("Every Codex account is signed out ({}). Press \"Sign in again\" on their cards in Settings → Accounts → Codex.", labels.join(", ")),
        };
        return Err(PickRefusal::new("NO_ACCOUNT", message));
    }
    // TS `pickCodex`: the daily guard holds an account back like a park does, and a named account under it is not taken.
    // A signed-out account is not asked: its usage cannot be read (TS gets `{}`, which is never over a cap). A parked one
    // is, as TS reads it: under its guard it still makes the refusal name the guard.
    let readable: Vec<&Value> = enabled.iter().copied().filter(|a| s.account_codex.refusal(a["id"].as_str().unwrap_or("")) != Some(None)).collect();
    // A one-shot request is ordinary work: it stops at the reserve line too.
    let blocked = codex_accounts::guard_blocked(&s, &readable, codex_reserve::WorkClass::Ordinary).await;
    let chosen = explicit.filter(|id| s.account_codex.refusal(id).is_none() && !blocked.iter().any(|b| &b.id == id));
    let id = match chosen {
        Some(id) => id,
        None => {
            let exclude: Vec<String> = blocked.iter().map(|b| b.id.clone()).collect();
            let picked = codex_accounts::select_one_shot(&s, &exclude).await.map_err(|e| PickRefusal::new("PROVIDER_ERROR", e.1))?;
            picked["id"].as_str().map(str::to_owned).ok_or_else(|| {
                codex_accounts::log_blocks("", &blocked);
                let capped: Vec<(String, usage_caps::CapBlock)> = blocked.iter().filter_map(|b| b.cap.clone()).collect();
                if blocked.is_empty() {
                    PickRefusal::new("NO_ACCOUNT", "No Codex account can take a request right now")
                } else if let Some(reserve) = blocked.iter().find(|b| b.reserve) {
                    PickRefusal::new("NO_ACCOUNT", reserve.message.clone())
                } else if capped.len() == blocked.len() {
                    PickRefusal::new("NO_ACCOUNT", usage_caps::refusal_message("Codex", &capped, chrono::Utc::now().timestamp_millis()))
                } else {
                    PickRefusal::new("NO_ACCOUNT", "No Codex account is left under its daily guard or with quota")
                }
            })?
        }
    };
    let read_id = id.clone();
    let home = api::db(s, move |db| {
        Ok(store::account(db, "codex", &read_id)?
            .and_then(|a| a["home"].as_str().filter(|v| !v.is_empty()).map(str::to_owned)))
    })
    .await
    .map_err(|e| PickRefusal::new("PROVIDER_ERROR", e.1))?;
    let Some(home) = home else {
        return Err(PickRefusal::new("NO_ACCOUNT", "That Codex account no longer exists"));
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
            let _ = retry::park(s, id, until, "Usage limit reached").await;
        }
        retry::Failure::Transient | retry::Failure::Overloaded => {
            let _ = retry::rate_limited(s, id).await;
        }
        // Not the account's limit: it stays usable, only off 1M for a while.
        retry::Failure::LongContext => retry::mark_no_long_context(&id),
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

/// Test seed: the latest usage of a Claude account (5-hour and weekly use, as fractions).
#[cfg(test)]
pub(crate) fn seed_claude_usage(s: &Server, id: &str, five_hour: f64, weekly: f64) {
    let usage = json!({"session":{"utilization":five_hour},"weekly":{"utilization":weekly}});
    let db = s._db_anchor.lock().unwrap();
    db.execute("INSERT INTO managed_usage(account_id,usage) VALUES(?,?)", rusqlite::params![id, usage.to_string()]).unwrap();
}

/// Test seed: one active Codex account whose `CODEX_HOME` is `home`.
#[cfg(test)]
pub(crate) fn seed_codex_account(s: &Server, id: &str, home: &std::path::Path) {
    let record = json!({"id":id,"label":id,"type":"chatgpt","home":home,"status":"active","dailyGuardEnabled":false});
    let db = s._db_anchor.lock().unwrap();
    store::save(&db, &s.home, "codex", &record, &Value::Null).unwrap();
}

/// Test seed: a Codex account with its daily guard on or off.
#[cfg(test)]
pub(crate) fn seed_codex_guarded(s: &Server, id: &str, home: &std::path::Path, guard: bool) {
    let record = json!({"id":id,"label":id,"type":"chatgpt","home":home,"status":"active","dailyGuardEnabled":guard});
    let db = s._db_anchor.lock().unwrap();
    store::save(&db, &s.home, "codex", &record, &Value::Null).unwrap();
}

/// The chats' round-robin cursor (`account_round_robin_last`), which a one-shot pick must leave alone.
#[cfg(test)]
#[path = "accounts/codex_reserve_tests.rs"]
mod codex_reserve_tests;

#[cfg(test)]
pub(crate) fn round_robin_cursor(s: &Server) -> Option<Value> {
    let db = s._db_anchor.lock().unwrap();
    settings_store::get(&db, "account_round_robin_last").unwrap()
}

#[cfg(test)]
mod refresh_gap_tests {
    use super::*;

    /// TS `refreshAllAccountUsages` checks the 30 s gap before anything else: a click that soon after the last
    /// refresh answers the stored numbers at once, even while the poller is in the middle of a sweep.
    #[tokio::test]
    async fn a_refresh_within_the_gap_answers_at_once_while_a_sweep_runs() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        // No accounts: a refresh that asks nothing, and is now the last one.
        refresh_claude_usage(server.clone()).await;
        // The poller, mid-sweep.
        let sweeping = server.usage.claude_sweep.lock().await;
        let answered = tokio::time::timeout(std::time::Duration::from_secs(2), refresh_claude_usage(server.clone())).await;
        drop(sweeping);
        assert!(answered.is_ok(), "a click within 30 s of the last refresh waited for the poller's sweep");
    }
}

#[cfg(test)]
mod one_shot_pick_tests {
    use super::*;

    fn refusal(code: &'static str, message: &str) -> PickRefusal {
        PickRefusal { code, message: message.into() }
    }

    /// TS `pickClaude`: lowest 5-hour use, then weekly, then oldest; an account at a cap is never taken; a named
    /// account that can serve wins, one that cannot falls back to the pick; none set up answers `None`.
    #[tokio::test]
    async fn claude_one_shot_pick_is_ts_pick_claude() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let pick = |explicit: Option<&str>| claude_one_shot_pick(server.clone(), explicit.map(str::to_owned));
        assert_eq!(pick(None).await, Ok(None));

        seed_claude_account(&server, "a1", "sk-ant-oat-a1");
        seed_claude_account(&server, "a2", "sk-ant-oat-a2");
        seed_claude_account(&server, "a3", "sk-ant-oat-a3");
        seed_claude_usage(&server, "a1", 0.30, 0.50);
        seed_claude_usage(&server, "a2", 0.30, 0.20);
        seed_claude_usage(&server, "a3", 1.00, 0.00);
        assert_eq!(pick(None).await, Ok(Some(("a2".into(), "sk-ant-oat-a2".into()))));
        assert_eq!(pick(Some("a1")).await, Ok(Some(("a1".into(), "sk-ant-oat-a1".into()))));
        // a3 is at its 5-hour cap: named, it falls back to the pick.
        assert_eq!(pick(Some("a3")).await, Ok(Some(("a2".into(), "sk-ant-oat-a2".into()))));
        assert_eq!(pick(Some("nope")).await, Err(refusal("BAD_REQUEST", "accountId does not name an active Claude account")));
        assert_eq!(round_robin_cursor(&server), None, "a one-shot pick must not move the chats' cursor");

        seed_claude_usage(&server, "a1", 1.0, 0.0);
        seed_claude_usage(&server, "a2", 0.0, 1.0);
        assert_eq!(pick(None).await, Err(refusal("NO_ACCOUNT", "No Claude account can take a request right now")));
    }

    /// TS `pickCodex`: an unknown or disabled named account is `BAD_REQUEST`; a named one not refused is taken with
    /// its home; none set up answers `None`.
    #[tokio::test]
    async fn codex_one_shot_pick_takes_a_named_account() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        assert_eq!(codex_one_shot_pick(server.clone(), None).await, Ok(None));
        // c0 comes first, so the pick takes it when nothing is named; naming c1 must take c1.
        seed_codex_account(&server, "c0", std::path::Path::new("/homes/c0"));
        seed_codex_account(&server, "c1", std::path::Path::new("/homes/c1"));
        assert_eq!(codex_one_shot_pick(server.clone(), None).await, Ok(Some(("c0".into(), "/homes/c0".into()))));
        assert_eq!(codex_one_shot_pick(server.clone(), Some("c1".into())).await, Ok(Some(("c1".into(), "/homes/c1".into()))));
        assert_eq!(
            codex_one_shot_pick(server.clone(), Some("nope".into())).await,
            Err(refusal("BAD_REQUEST", "accountId does not name an active Codex account"))
        );
    }


    /// Monday 2026-12-07 10:00Z, in a week that resets Monday 2026-12-14: weekday 1 of 5, so the daily guard allows 20%.
    const MONDAY: i64 = 1_796_637_600_000;

    /// A plan that only exposes its weekly bucket, used at `used` (as `codex_usage::quota` shapes it).
    fn weekly_only(used: f64) -> Value {
        json!({"sevenDay":used,"weekly":{"utilization":used,"windowHours":168.0,"resetsAt":"2026-12-14T00:00:00Z"}})
    }

    fn guard_server(dir: &std::path::Path, accounts: &[(&str, bool, f64)]) -> Server {
        let server = crate::test_server(dir);
        server.account_codex.set_clock(MONDAY);
        for (id, guard, used) in accounts {
            seed_codex_guarded(&server, id, std::path::Path::new(&format!("/homes/{id}")), *guard);
            server.account_codex.set_quota(id, weekly_only(*used));
        }
        server
    }

    const GUARD_MESSAGE: &str = "Daily guard reached: 30% used; weekday 1/5 allows 20%. The cap increases on weekdays only. Turn off Daily guard on this account to continue.";

    /// TS `pickCodex`: an account its daily guard holds back is not used, named or not, even when its usage is the lowest;
    /// when none is left the refusal says so.
    #[tokio::test]
    async fn codex_one_shot_pick_leaves_out_an_account_under_its_daily_guard() {
        let dir = tempfile::tempdir().unwrap();
        // c0 is the least used but over Monday's 20%; c1 has no guard.
        let server = guard_server(dir.path(), &[("c0", true, 0.3), ("c1", false, 0.5)]);
        let home = |id: &str| Ok(Some((id.to_owned(), format!("/homes/{id}"))));
        assert_eq!(codex_one_shot_pick(server.clone(), None).await, home("c1"));
        assert_eq!(codex_one_shot_pick(server.clone(), Some("c0".into())).await, home("c1"), "a named account under its guard is not taken");
        assert_eq!(codex_one_shot_pick(server.clone(), Some("c1".into())).await, home("c1"));

        // Under the cap the guard lets it through. Plus-shaped usage (a five-hour window too) is paced like any other
        // that reports a weekly window (anh's choice, ppm/232): over the cap it is left out as well.
        server.account_codex.set_quota("c0", weekly_only(0.1));
        assert_eq!(codex_one_shot_pick(server.clone(), None).await, home("c0"));
        let plus = json!({"fiveHour":0.0,"sevenDay":0.3,"session":{"utilization":0.0,"windowHours":5.0},"weekly":weekly_only(0.3)["weekly"].clone()});
        server.account_codex.set_quota("c0", plus);
        assert_eq!(codex_one_shot_pick(server.clone(), None).await, home("c1"), "Plus over Monday's 20% is held back too");
        let plus_under = json!({"fiveHour":0.0,"sevenDay":0.1,"session":{"utilization":0.0,"windowHours":5.0},"weekly":weekly_only(0.1)["weekly"].clone()});
        server.account_codex.set_quota("c0", plus_under);
        assert_eq!(codex_one_shot_pick(server.clone(), None).await, home("c0"));

        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", true, 0.3), ("c1", true, 0.4)]);
        assert_eq!(
            codex_one_shot_pick(server.clone(), None).await,
            Err(refusal("NO_ACCOUNT", "No Codex account is left under its daily guard or with quota"))
        );
        assert_eq!(round_robin_cursor(&server), None);
    }

    /// TS `resolveCodexAccountForSession`: a new chat skips an account under its daily guard, a chat on one moves off it,
    /// a chat on an account under its cap keeps it, and with every account held back the chat's turn is refused in the guard's words.
    #[tokio::test]
    async fn a_codex_chat_is_kept_off_an_account_under_its_daily_guard() {
        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", true, 0.3), ("c1", false, 0.5)]);
        let login = |session: &str| session_login(server.clone(), session.to_owned(), "codex");
        // Round-robin starts at c0, which the guard holds back.
        assert_eq!(login("s1").await.unwrap(), Some(("c1".into(), "/homes/c1".into())));
        // Bound to c0 before the guard was reached: it lets go.
        {
            let db = server._db_anchor.lock().unwrap();
            bind(&db, "s2", "codex", "c0").unwrap();
        }
        assert_eq!(login("s2").await.unwrap(), Some(("c1".into(), "/homes/c1".into())));
        // Under its cap, a bound account stays.
        server.account_codex.set_quota("c0", weekly_only(0.1));
        {
            let db = server._db_anchor.lock().unwrap();
            bind(&db, "s3", "codex", "c0").unwrap();
        }
        assert_eq!(login("s3").await.unwrap(), Some(("c0".into(), "/homes/c0".into())));

        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", true, 0.3), ("c1", true, 0.4)]);
        let refused = session_login(server.clone(), "s4".into(), "codex").await.unwrap_err();
        assert_eq!(refused.1, GUARD_MESSAGE);
    }

    /// TS `dailyGuardError`: a turn of a live chat is refused while its own account is over its cap, even with another
    /// account free (a live chat keeps its account); an account with its guard off, or under its cap, and a chat on no
    /// account are let through.
    #[tokio::test]
    async fn a_live_codex_chat_turn_is_refused_while_its_account_is_over_its_guard() {
        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", true, 0.3), ("c1", false, 0.0)]);
        {
            let db = server._db_anchor.lock().unwrap();
            bind(&db, "s1", "codex", "c0").unwrap();
            bind(&db, "s2", "codex", "c1").unwrap();
        }
        let check = |session: &str| codex_turn_guard(server.clone(), session.to_owned());
        assert_eq!(check("s1").await.unwrap().as_deref(), Some(GUARD_MESSAGE));
        assert_eq!(check("s2").await.unwrap(), None);
        assert_eq!(check("unbound").await.unwrap(), None);
        server.account_codex.set_quota("c0", weekly_only(0.1));
        assert_eq!(check("s1").await.unwrap(), None);
        server.account_codex.set_quota("c0", weekly_only(0.3));
        seed_codex_guarded(&server, "c0", std::path::Path::new("/homes/c0"), false);
        assert_eq!(check("s1").await.unwrap(), None);
    }

    /// ppm/232: the week resets Sunday 07:28:49Z. On the machine's calendar (Vietnam, +7) Monday 10:17 is the first
    /// weekday and allows a fifth, so a chat with 8% used runs; counted in UTC it was a "Sunday" and was refused.
    #[tokio::test]
    async fn a_turn_on_monday_morning_local_time_runs_in_a_week_that_resets_on_sunday_afternoon() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        server.account_codex.set_clock(1_797_823_020_000); // 2026-12-21T03:17:00Z
        seed_codex_guarded(&server, "c0", std::path::Path::new("/homes/c0"), true);
        let week = json!({"sevenDay":0.08,"weekly":{"utilization":0.08,"windowHours":168.0,"resetsAt":"2026-12-27T07:28:49Z"}});
        server.account_codex.set_quota("c0", week);
        {
            let db = server._db_anchor.lock().unwrap();
            bind(&db, "s1", "codex", "c0").unwrap();
        }
        server.account_codex.set_zone_hours(7);
        assert_eq!(codex_turn_guard(server.clone(), "s1".into()).await.unwrap(), None);
        assert_eq!(session_login(server.clone(), "s1".into(), "codex").await.unwrap(), Some(("c0".into(), "/homes/c0".into())));
        // The same instant on a UTC calendar is Monday 03:17, which also opens a fifth; Sunday evening local does not.
        server.account_codex.set_clock(1_797_785_940_000); // 2026-12-20T16:59:00Z, Sunday 23:59 in Vietnam
        let refused = codex_turn_guard(server.clone(), "s1".into()).await.unwrap().unwrap();
        assert_eq!(refused, "Daily guard reached: 8% used; weekday 0/5 allows 0%. The cap increases on weekdays only. Turn off Daily guard on this account to continue.");
    }

    /// ppm/232: the usage answer carries the server's own reading of the guard, for an account that reports a weekly
    /// window (a five-hour window beside it makes no difference) and for none that does not.
    #[tokio::test]
    async fn the_usage_answer_carries_the_daily_guard_of_an_account_with_a_weekly_window_only() {
        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", true, 0.3), ("c1", true, 0.3)]);
        let plus = json!({"fiveHour":0.0,"sevenDay":0.3,"session":{"utilization":0.0,"windowHours":5.0},"weekly":weekly_only(0.3)["weekly"].clone()});
        server.account_codex.set_quota("c1", plus);
        let answer = codex_accounts::usage(axum::extract::State(server.clone())).await.unwrap().0;
        let data = &answer["data"];
        assert_eq!(data["c0"]["dailyGuard"]["enabled"], true);
        assert_eq!(data["c0"]["dailyGuard"]["day"], 1);
        assert_eq!(data["c0"]["dailyGuard"]["blocked"], true);
        assert_eq!(data["c0"]["dailyGuard"]["message"], GUARD_MESSAGE);
        assert_eq!(data["c1"]["dailyGuard"]["blocked"], true, "a five-hour window beside the weekly one is paced too");
        server.account_codex.set_quota("c1", json!({"fiveHour":0.0,"session":{"utilization":0.0,"windowHours":5.0}}));
        let answer = codex_accounts::usage(axum::extract::State(server.clone())).await.unwrap().0;
        assert!(answer["data"]["c1"].get("dailyGuard").is_none(), "no weekly window, no guard");
    }

    /// TS `codexLoginForListing`: the machine's own login only with no account on; an account a new chat could get,
    /// skipping one held by its daily guard; nothing while every account is signed out or held back; and with every
    /// account out of quota, the first one, as a chat would still get one.
    #[tokio::test]
    async fn the_codex_model_list_reads_on_the_login_a_new_chat_would_get() {
        use CodexListingLogin::*;
        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[]);
        assert_eq!(codex_login_for_listing(&server).await.unwrap(), Ambient);
        {
            let db = server._db_anchor.lock().unwrap();
            let off = json!({"id":"c9","label":"c9","type":"chatgpt","home":"/homes/c9","status":"disabled","dailyGuardEnabled":true});
            store::save(&db, &server.home, "codex", &off, &Value::Null).unwrap();
        }
        assert_eq!(codex_login_for_listing(&server).await.unwrap(), Ambient, "an account switched off does not count");

        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", true, 0.3), ("c1", false, 0.5)]);
        assert_eq!(codex_login_for_listing(&server).await.unwrap(), Account("/homes/c1".into()), "c0 is over its guard");
        server.account_codex.set_quota("c0", weekly_only(0.1));
        assert_eq!(codex_login_for_listing(&server).await.unwrap(), Account("/homes/c0".into()));
        assert_eq!(round_robin_cursor(&server), Option::None, "a listing moves no cursor");

        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", true, 0.3), ("c1", true, 0.4)]);
        assert_eq!(codex_login_for_listing(&server).await.unwrap(), None, "every account is held by its guard");

        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", false, 0.1), ("c1", false, 0.1)]);
        let later = chrono::Utc::now().timestamp() + 3600;
        server.account_codex.refuse("c0", Some(later));
        assert_eq!(codex_login_for_listing(&server).await.unwrap(), Account("/homes/c1".into()), "c0 is parked");
        server.account_codex.refuse("c1", Some(later));
        assert_eq!(codex_login_for_listing(&server).await.unwrap(), Account("/homes/c0".into()), "every account out of quota");
        server.account_codex.refuse("c0", Option::None);
        server.account_codex.refuse("c1", Option::None);
        assert_eq!(codex_login_for_listing(&server).await.unwrap(), None, "every account signed out");
    }

    /// A one-shot pick does not ask a signed-out account for its usage: it cannot answer, and no guard can hold it back.
    #[tokio::test]
    async fn codex_one_shot_pick_reads_no_signed_out_account() {
        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", true, 0.3), ("c1", true, 0.1)]);
        server.account_codex.refuse("c0", None);
        assert_eq!(codex_one_shot_pick(server.clone(), None).await, Ok(Some(("c1".into(), "/homes/c1".into()))));
        assert_eq!(server.account_codex.usage_reads(), 1, "only c1 is read");
    }

    /// TS's shared usage cache: one read per account serves a chat's connect, its pick and its next turn's check, the
    /// bound account included, and the accounts are read side by side rather than one app-server after another.
    #[tokio::test]
    async fn a_codex_chat_reads_each_account_once_and_side_by_side() {
        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", true, 0.1), ("c1", true, 0.1), ("c2", true, 0.1)]);
        {
            let db = server._db_anchor.lock().unwrap();
            bind(&db, "s1", "codex", "c0").unwrap();
        }
        // Each read waits long enough that reads taken one after another could never overlap. A new chat reads every
        // account for the guard at once.
        server.account_codex.set_read_delay(50);
        assert!(session_login(server.clone(), "s2".into(), "codex").await.unwrap().is_some());
        assert_eq!(server.account_codex.usage_reads(), 3, "each account is read once");
        assert_eq!(server.account_codex.most_reads_at_once(), 3, "the three accounts are read side by side");
        // The bound chat's own check, its connect and a one-shot pick are answered from those reads.
        assert_eq!(session_login(server.clone(), "s1".into(), "codex").await.unwrap(), Some(("c0".into(), "/homes/c0".into())));
        assert_eq!(codex_turn_guard(server.clone(), "s1".into()).await.unwrap(), None);
        assert!(codex_one_shot_pick(server.clone(), None).await.unwrap().is_some());
        assert_eq!(server.account_codex.usage_reads(), 3, "the turn's check and the next picks read nothing again");
        // A reset reads the account again (TS `refreshUsage`); the next check answers from that read.
        codex_usage_cache::refresh(&server, "c0").await;
        assert_eq!(codex_turn_guard(server.clone(), "s1".into()).await.unwrap(), None);
        assert_eq!(server.account_codex.usage_reads(), 4);
    }

    /// A chat bound to an account reads that account's usage in the same beat as the others', not one beat before: on a
    /// cold cache the three reads overlap and the chat's total wait is about one read, not two. The account kept is unchanged.
    #[tokio::test]
    async fn a_bound_codex_chat_reads_its_account_with_the_others_not_before_them() {
        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", true, 0.1), ("c1", true, 0.1), ("c2", true, 0.1)]);
        {
            let db = server._db_anchor.lock().unwrap();
            bind(&db, "s1", "codex", "c0").unwrap();
        }
        server.account_codex.set_read_delay(200);
        assert_eq!(session_login(server.clone(), "s1".into(), "codex").await.unwrap(), Some(("c0".into(), "/homes/c0".into())));
        assert_eq!(server.account_codex.usage_reads(), 3, "each account is read once, the bound one too");
        assert_eq!(server.account_codex.most_reads_at_once(), 3, "the bound account is read beside the others");

        // A bound account with no guard is still read, beside the guarded ones, and its full window still moves the chat.
        let dir = tempfile::tempdir().unwrap();
        let server = guard_server(dir.path(), &[("c0", false, 0.1), ("c1", true, 0.1), ("c2", true, 0.1)]);
        server.account_codex.set_quota("c0", json!({"fiveHour":1.0,"sevenDay":0.2}));
        {
            let db = server._db_anchor.lock().unwrap();
            bind(&db, "s1", "codex", "c0").unwrap();
        }
        server.account_codex.set_read_delay(200);
        let moved = session_login(server.clone(), "s1".into(), "codex").await.unwrap().unwrap();
        assert_ne!(moved.0, "c0", "an account at its five-hour limit lets go of the chat");
        assert_eq!(server.account_codex.most_reads_at_once(), 3);
    }

    /// TS `assertSomeAccountSignedIn` + `codexSignedOutMessage`: with every enabled account signed out, the refusal
    /// names them in TS's words, not the generic "No Codex account can take a request right now".
    #[tokio::test]
    async fn codex_one_shot_pick_says_every_account_is_signed_out() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed_codex_account(&server, "c1", std::path::Path::new("/homes/c1"));
        server.account_codex.refuse("c1", None);
        assert_eq!(
            codex_one_shot_pick(server.clone(), None).await,
            Err(refusal("NO_ACCOUNT", "Codex account c1 is signed out (its login was revoked or expired). Press \"Sign in again\" on its card in Settings → Accounts → Codex."))
        );
        seed_codex_account(&server, "c2", std::path::Path::new("/homes/c2"));
        server.account_codex.refuse("c2", None);
        assert_eq!(
            codex_one_shot_pick(server.clone(), None).await,
            Err(refusal("NO_ACCOUNT", "Every Codex account is signed out (c1, c2). Press \"Sign in again\" on their cards in Settings → Accounts → Codex."))
        );
    }
}

#[cfg(test)]
mod usage_cap_rotation_tests {
    use super::*;

    fn cap(server: &Server, provider: &str, id: &str, caps: Value) {
        let db = server._db_anchor.lock().unwrap();
        let mut a = store::account(&db, provider, id).unwrap().unwrap();
        a["usageCaps"] = caps;
        store::update(&db, provider, &a).unwrap();
    }
    fn bound(server: &Server, session: &str, provider: &str, id: &str) {
        let db = server._db_anchor.lock().unwrap();
        bind(&db, session, provider, id).unwrap();
    }
    fn usage(server: &Server, id: &str, usage: Value) {
        let db = server._db_anchor.lock().unwrap();
        db.execute("INSERT INTO managed_usage(account_id,usage) VALUES(?,?)", rusqlite::params![id, usage.to_string()]).unwrap();
    }

    /// A chat on an account that reached its cap moves at its next turn; without the cap it would have stayed
    /// (96 % weekly is under the router's own 100 %).
    #[tokio::test]
    async fn a_chat_on_a_capped_claude_account_moves_at_its_next_turn() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed_claude_account(&server, "a1", "sk-ant-oat-a1");
        seed_claude_account(&server, "a2", "sk-ant-oat-a2");
        seed_claude_usage(&server, "a1", 0.10, 0.96);
        seed_claude_usage(&server, "a2", 0.10, 0.10);
        bound(&server, "s1", "claude", "a1");
        assert_eq!(session_login(server.clone(), "s1".into(), "claude").await.unwrap().unwrap().0, "a1", "no cap: stays");
        cap(&server, "claude", "a1", json!({"weekly":95}));
        assert_eq!(session_login(server.clone(), "s1".into(), "claude").await.unwrap().unwrap().0, "a2");
        assert_eq!(session_login(server.clone(), "s9".into(), "claude").await.unwrap().unwrap().0, "a2", "a new chat never gets a1");
    }

    /// The Daily guard on Claude (ppm/232): a reading of 50% in a week one or two weekdays old is over the day's cap in
    /// any zone. The account is skipped by a new chat and a bound chat moves off it; with no other account the turn is
    /// refused in the guard's words, and `claude_cold_refusal` says the same before a message goes in.
    #[tokio::test]
    async fn the_daily_guard_holds_a_claude_account_and_the_refusal_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed_claude_account(&server, "a1", "sk-ant-oat-a1");
        let resets = chrono::DateTime::from_timestamp_millis(chrono::Utc::now().timestamp_millis() + 6 * 86_400_000).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        usage(&server, "a1", json!({"session":{"utilization":0.1},"weekly":{"utilization":0.5,"resetsAt":resets}}));
        assert_eq!(session_login(server.clone(), "s1".into(), "claude").await.unwrap().unwrap().0, "a1", "off by default");
        assert!(claude_cold_refusal(&server, "s1").await.unwrap().is_none());
        let on = |id: &str, on: bool| {
            let db = server._db_anchor.lock().unwrap();
            let mut a = store::account(&db, "claude", id).unwrap().unwrap();
            a["dailyGuardEnabled"] = json!(on);
            store::update(&db, "claude", &a).unwrap();
        };
        on("a1", true);
        let refused = session_login(server.clone(), "s2".into(), "claude").await.unwrap_err();
        assert!(usage_caps::is_refusal(&refused), "{}", refused.1);
        assert!(refused.1.starts_with("Every Claude account is at its usage cap.\na1: Daily guard reached: 50% used;"), "{}", refused.1);
        assert!(!refused.1.contains("Raise a cap"), "{}", refused.1);
        assert_eq!(claude_cold_refusal(&server, "s2").await.unwrap(), Some(refused.1.clone()));
        let (name, why) = first_turn_refusal_for_new(&server, "claude").await;
        assert_eq!((name, why.as_str()), ("Claude", refused.1.as_str()));
        // A second account without the guard takes the new chat and the one bound to a1.
        seed_claude_account(&server, "a2", "sk-ant-oat-a2");
        seed_claude_usage(&server, "a2", 0.1, 0.1);
        bound(&server, "s3", "claude", "a1");
        assert_eq!(session_login(server.clone(), "s3".into(), "claude").await.unwrap().unwrap().0, "a2");
        assert!(claude_cold_refusal(&server, "s3").await.unwrap().is_none(), "one account can take it");
        // Switched off again: a1 serves.
        on("a1", false);
        assert_eq!(session_login(server.clone(), "s4".into(), "claude").await.unwrap().unwrap().0, "a1");
    }

    async fn first_turn_refusal_for_new(server: &Server, provider: &str) -> (&'static str, String) {
        // A chat a person opens: the Codex reserve never holds it back, so only the guard and the caps decide.
        cold_refusal_for(server, provider, "new-chat", codex_reserve::WorkClass::UserOwned).await.unwrap().expect("refused")
    }

    /// A chat working for an Overnight night follows the usage caps like any other (anh, 18/12/2026): on an account at
    /// its cap, its next turn moves to one under its caps, and with none left the turn is refused. What Overnight does
    /// change is only the 429 rotation inside a running turn (`retry.rs`), which never swaps its account.
    #[tokio::test]
    async fn an_overnight_chat_on_a_capped_account_moves_at_its_next_turn_or_is_refused() {
        use crate::overnight::{settings::Autonomy, store as night_store};
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed_claude_account(&server, "a1", "sk-ant-oat-a1");
        seed_claude_account(&server, "a2", "sk-ant-oat-a2");
        seed_claude_usage(&server, "a1", 0.10, 0.96);
        seed_claude_usage(&server, "a2", 0.10, 0.10);
        bound(&server, "s1", "claude", "a1");
        {
            let db = server._db_anchor.lock().unwrap();
            let night = night_store::insert_night(&db, "p", "2026-12-18", Autonomy::Off, 0, 0, 0).unwrap();
            let new = night_store::NewItem { slug: "x".into(), kind: "task".into(), title: "t".into(), why: "w".into(), brief: "b".into(), task_id: None };
            let mut item = night_store::replace_items(&db, &night.id, &[new]).unwrap().remove(0);
            item.session_id = Some("s1".into());
            night_store::update_item(&db, &item).unwrap();
            assert!(night_store::move_night(&db, &night.id, &["planning"], "running").unwrap());
            assert!(night_store::binding(&db, "s1").unwrap().is_some(), "s1 is an Overnight chat");
        }
        assert_eq!(session_login(server.clone(), "s1".into(), "claude").await.unwrap().unwrap().0, "a1", "no cap: stays");
        cap(&server, "claude", "a1", json!({"weekly":95}));
        assert_eq!(session_login(server.clone(), "s1".into(), "claude").await.unwrap().unwrap().0, "a2", "capped: moves, Overnight or not");
        // Now every account is at a cap: the next turn is refused with the capped stop, not run past a cap.
        usage(&server, "a2", json!({"session":{"utilization":0.6},"weekly":{"utilization":0.1}}));
        cap(&server, "claude", "a2", json!({"session":50}));
        let refused = session_login(server.clone(), "s1".into(), "claude").await.unwrap_err();
        assert!(usage_caps::is_refusal(&refused), "{}", refused.1);
        assert!(refused.1.starts_with("Every Claude account is at its usage cap.\n"), "{}", refused.1);
    }

    /// With every account at its cap the turn is refused, naming each one; nothing goes over a cap.
    #[tokio::test]
    async fn every_claude_account_capped_refuses_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed_claude_account(&server, "a1", "sk-ant-oat-a1");
        seed_claude_account(&server, "a2", "sk-ant-oat-a2");
        seed_claude_usage(&server, "a1", 0.10, 0.96);
        seed_claude_usage(&server, "a2", 0.60, 0.10);
        cap(&server, "claude", "a1", json!({"weekly":95}));
        cap(&server, "claude", "a2", json!({"session":50}));
        let refused = session_login(server.clone(), "s1".into(), "claude").await.unwrap_err();
        assert!(usage_caps::is_refusal(&refused), "{}", refused.1);
        assert!(refused.1.starts_with("Every Claude account is at its usage cap.\n"), "{}", refused.1);
        assert!(refused.1.contains("a1: weekly cap 95% (96% used") && refused.1.contains("a2: 5-hour cap 50% (60% used"), "{}", refused.1);
        let one_shot = claude_one_shot_pick(server.clone(), None).await.unwrap_err();
        assert_eq!(one_shot.code, "NO_ACCOUNT");
        assert!(one_shot.message.starts_with("Every Claude account is at its usage cap."), "{}", one_shot.message);
    }

    /// An uncapped account keeps today's rule: past 95 % it is still used when nothing else has room.
    #[tokio::test]
    async fn an_uncapped_account_is_still_the_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed_claude_account(&server, "a1", "sk-ant-oat-a1");
        seed_claude_account(&server, "a2", "sk-ant-oat-a2");
        seed_claude_usage(&server, "a1", 0.97, 0.10);
        seed_claude_usage(&server, "a2", 0.97, 0.10);
        cap(&server, "claude", "a2", json!({"session":95}));
        assert_eq!(session_login(server.clone(), "s1".into(), "claude").await.unwrap().unwrap().0, "a1");
    }

    /// TS `forSession`: a Claude binding is held while the prompt cache behind it lives, and lets go once that cache
    /// has lapsed, so the chat is routed like a new one (here by lowest usage, onto a2).
    #[tokio::test]
    async fn a_claude_binding_lapses_with_its_prompt_cache() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed_claude_account(&server, "a1", "sk-ant-oat-a1");
        seed_claude_account(&server, "a2", "sk-ant-oat-a2");
        seed_claude_account(&server, "k3", "sk-ant-api03-k3");
        seed_claude_usage(&server, "a1", 0.50, 0.10);
        seed_claude_usage(&server, "a2", 0.10, 0.10);
        seed_claude_usage(&server, "k3", 0.50, 0.10);
        {
            let db = server._db_anchor.lock().unwrap();
            settings_store::put(&db, "account_strategy", &json!("lowest-usage")).unwrap();
        }
        let turn = |session: &str, account: &str, ttl: Option<i64>, ago: &str| {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO turn_usage(session_id, account_id, cache_ttl_ms, recorded_at) VALUES(?1, ?2, ?3, datetime('now', ?4))",
                rusqlite::params![session, account, ttl, ago],
            )
            .unwrap();
        };
        let login = |session: &'static str| session_login(server.clone(), session.into(), "claude");
        bound(&server, "s1", "claude", "a1");
        assert_eq!(login("s1").await.unwrap().unwrap().0, "a1", "no turn yet: nothing cached, the binding holds");
        turn("s1", "a1", Some(3_600_000), "-30 minutes");
        assert_eq!(login("s1").await.unwrap().unwrap().0, "a1", "the cache still lives");
        turn("s1", "a1", Some(3_600_000), "-61 minutes");
        assert_eq!(login("s1").await.unwrap().unwrap().0, "a2", "lapsed: routed like a new chat");
        assert_eq!(login("s1").await.unwrap().unwrap().0, "a2", "a binding set since the last turn holds");
        // A turn that reported no window: the bound credential's decides (an hour on a subscription, 5 minutes on a key).
        bound(&server, "s2", "claude", "a1");
        turn("s2", "a1", None, "-10 minutes");
        assert_eq!(login("s2").await.unwrap().unwrap().0, "a1");
        bound(&server, "s3", "claude", "k3");
        turn("s3", "k3", None, "-6 minutes");
        assert_eq!(login("s3").await.unwrap().unwrap().0, "a2");
    }

    /// A Fable cap holds back Fable turns only.
    #[tokio::test]
    async fn a_fable_cap_moves_only_a_fable_turn() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed_claude_account(&server, "a1", "sk-ant-oat-a1");
        seed_claude_account(&server, "a2", "sk-ant-oat-a2");
        usage(&server, "a1", json!({"session":{"utilization":0.1},"weekly":{"utilization":0.3},"weeklyScoped":[{"label":"Fable","utilization":0.95}]}));
        seed_claude_usage(&server, "a2", 0.10, 0.10);
        cap(&server, "claude", "a1", json!({"fable":90}));
        bound(&server, "s1", "claude", "a1");
        let login = |model: &'static str| session_login_for(server.clone(), "s1".into(), "claude", Some(model));
        assert_eq!(login("claude-opus-5-5").await.unwrap().unwrap().0, "a1");
        assert_eq!(login("claude-fable-5-2").await.unwrap().unwrap().0, "a2");
    }

    fn weekly(used: f64) -> Value {
        json!({"sevenDay":used,"weekly":{"utilization":used,"windowHours":168.0,"resetsAt":"2099-01-05T00:00:00Z"}})
    }

    /// One-shots and the proxy's router pick honour a Fable cap when the call names a Fable model, and only then.
    #[tokio::test]
    async fn one_shots_and_the_router_honour_a_fable_cap_for_a_fable_model() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed_claude_account(&server, "a1", "sk-ant-oat-a1");
        usage(&server, "a1", json!({"session":{"utilization":0.1},"weekly":{"utilization":0.3},"weeklyScoped":[{"label":"Fable","utilization":0.95}]}));
        cap(&server, "claude", "a1", json!({"fable":90}));
        assert_eq!(claude_one_shot_pick_for(server.clone(), None, Some("claude-haiku-4-5")).await.unwrap().unwrap().0, "a1");
        let refused = claude_one_shot_pick_for(server.clone(), None, Some("claude-fable-5-2")).await.unwrap_err();
        assert!(refused.message.starts_with("Every Claude account is at its usage cap."), "{}", refused.message);
        assert_eq!(pick_account_for(server.clone(), "claude", Some("claude-opus-5-5")).await.unwrap()["id"], "a1");
        assert!(pick_account_for(server.clone(), "claude", Some("claude-fable-5-2")).await.unwrap().is_null());
        let login = claude_one_shot_login_for(server.clone(), Some("claude-fable-5-2")).await.unwrap_err();
        assert!(login.starts_with("Every Claude account is at its usage cap."), "{login}");
    }

    /// Codex: a capped account is passed over, and with every account capped the turn is refused as such.
    #[tokio::test]
    async fn codex_rotation_honours_caps() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        for id in ["c0", "c1"] {
            seed_codex_account(&server, id, std::path::Path::new(&format!("/homes/{id}")));
        }
        server.account_codex.set_quota("c0", weekly(0.96));
        server.account_codex.set_quota("c1", weekly(0.10));
        cap(&server, "codex", "c0", json!({"weekly":95}));
        for session in ["x1", "x2", "x3"] {
            assert_eq!(session_login(server.clone(), session.into(), "codex").await.unwrap().unwrap().0, "c1", "{session}");
        }
        assert_eq!(codex_one_shot_pick(server.clone(), None).await.unwrap().unwrap().0, "c1");
        cap(&server, "codex", "c1", json!({"weekly":5}));
        let refused = session_login(server.clone(), "x4".into(), "codex").await.unwrap_err();
        assert!(usage_caps::is_refusal(&refused), "{}", refused.1);
        assert!(refused.1.starts_with("Every Codex account is at its usage cap.\n"), "{}", refused.1);
        let one_shot = codex_one_shot_pick(server.clone(), None).await.unwrap_err();
        assert!(one_shot.message.starts_with("Every Codex account is at its usage cap."), "{}", one_shot.message);
    }

    /// The account list says what holds each account back, for the card.
    #[tokio::test]
    async fn the_claude_list_carries_cap_state() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed_claude_account(&server, "a1", "sk-ant-oat-a1");
        seed_claude_usage(&server, "a1", 0.10, 0.96);
        cap(&server, "claude", "a1", json!({"weekly":95}));
        let listed = claude_accounts::list(State(server.clone())).await.unwrap().0["data"].clone();
        let state = &listed[0]["capState"]["blocked"];
        assert_eq!((state["window"].as_str(), state["cap"].as_u64(), state["early"].as_bool()), (Some("weekly"), Some(95), Some(false)));
    }
}
