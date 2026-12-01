//! `/api/tab-tools-mcp`: the AI's tab tools, served to one chat's own agent. It is mounted before the login, because the caller is a
//! Claude process holding a per-chat capability token.
//!
//! This server never mints such a token: a chat here is not given the `ppm-tabs` server, so no request can carry a token that
//! resolves, and every request that gets past the browser check is answered as the reference answers one with an unknown token.
use axum::{
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

pub async fn handle(req: Request) -> Response {
    if req.headers().get("origin").is_some_and(|v| !v.is_empty()) {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "Browser requests are not accepted"}))).into_response();
    }
    (StatusCode::UNAUTHORIZED, Json(json!({"error": "A chat session token is required"}))).into_response()
}
