// With CLI-owned logins, the default account has no managed account ID.
use crate::{api, Server};
use axum::{
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};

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
        .route("/", get(list))
        .route("/active", get(no_binding))
        .route("/pick", post(no_binding))
        .route("/usage", get(list))
        .route("/{id}/usage", get(no_snapshot))
        .route("/{id}/usage-history", get(list))
        .fallback(unavailable)
        .method_not_allowed_fallback(unavailable);
    let codex = Router::new()
        .route(
            "/",
            get(|| async { api::ok(json!({"accounts":[],"strategy":"round-robin"})) }),
        )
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
pub struct CliLogin {
    pub config_dir: std::path::PathBuf,
}

impl CliLogin {
    pub fn for_claude() -> std::io::Result<Self> {
        let dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".claude"))
            })
            .ok_or_else(|| {
                std::io::Error::other("Claude configuration directory is unavailable")
            })?;
        Ok(Self { config_dir: dir })
    }
}
