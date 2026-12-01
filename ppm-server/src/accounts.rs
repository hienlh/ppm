// With CLI-owned logins, the default account has no managed account ID.
use crate::basic::settings_store;
use crate::{api, Server};
use axum::extract::State;
use axum::{
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
mod claude_accounts;
mod backup;
mod store;

fn valid_strategy(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some("round-robin" | "fill-first" | "lowest-usage")
    )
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
        "maxRetry": settings_store::get(db, "account_max_retry")?.unwrap_or(json!(0)),
        "cooldownEnabled": cooldown,
        "activeCount": active
    }))
}

async fn settings(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| Ok(api::ok(rotation_settings(db)?))).await
}

async fn update_settings(State(s): State<Server>, Json(body): Json<Value>) -> api::Reply {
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
            if !v.as_f64().is_some_and(|n| n >= 0.0 && n.fract() == 0.0) {
                return Err(api::bad("maxRetry must be a non-negative integer"));
            }
            settings_store::put(db, "account_max_retry", v)?;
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
}

async fn codex_list(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| {
        let strategy = settings_store::get(db, "codex_strategy")?.unwrap_or(json!("round-robin"));
        let mut accounts=store::all(db,"codex")?;
        for a in &mut accounts {a["signedOut"]=json!(false);}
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
        settings_store::put(db, "codex_strategy", &strategy)?;
        Ok(api::ok(json!({"strategy":strategy})))
    })
    .await
}

async fn list() -> Json<Value> {
    api::ok(json!([]))
}
async fn no_binding() -> Json<Value> {
    api::ok(Value::Null)
}
async fn no_snapshot() -> Json<Value> {
    api::ok(json!({}))
}
async fn unavailable() -> api::Reply {
    Err(api::Failure(
        axum::http::StatusCode::NOT_IMPLEMENTED,
        "Feature unavailable in this build".into(),
    ))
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
        .route("/export", post(backup::export))
        .route("/import", post(backup::import))
        .route("/test-export", post(backup::test_export))
        .route("/usage", get(list))
        .route("/{id}/usage", get(no_snapshot))
        .route("/{id}/usage-history", get(list))
        .fallback(unavailable)
        .method_not_allowed_fallback(unavailable);
    let codex = Router::new()
        .route("/", get(codex_list))
        .route("/export", post(backup::export))
        .route("/import", post(backup::import))
        .route("/strategy", axum::routing::put(codex_strategy))
        .route("/usage", get(no_snapshot))
        .route("/pick", post(no_binding))
        .fallback(unavailable)
        .method_not_allowed_fallback(unavailable);
    Router::new()
        .nest("/api/accounts", claude)
        .nest("/api/codex-accounts", codex)
}

/// A CLI login is selected by its configuration directory. The host passes
/// this context to each child so concurrent logins never change process env.
#[derive(Default)]
pub struct CliLogin {
    pub config_dir: Option<std::path::PathBuf>,
}
