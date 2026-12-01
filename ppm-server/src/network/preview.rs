use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde_json::{json, Value};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/preview/tunnel", post(start_tunnel))
        .route("/api/preview/tunnel/{port}", delete(stop_tunnel))
        .route("/api/preview/tunnels", get(list_tunnels))
}

async fn start_tunnel(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let body: Option<Value> = serde_json::from_slice(&raw).ok();
    let port = body
        .as_ref()
        .and_then(|v| v.get("port"))
        .and_then(|v| v.as_u64())
        .filter(|&p| (1..=65535).contains(&p))
        .map(|p| p as u16);
    let Some(port) = port else {
        return Err(api::bad("Invalid port (1-65535)"));
    };

    if let Some(url) = s.network.active_tunnels.get_url(port) {
        return Ok(api::ok(json!({ "port": port, "url": url })));
    }

    match s
        .network
        .active_tunnels
        .start_or_reuse(&s.home, port, s.network.frame_ancestors.clone())
        .await
    {
        Ok(url) => Ok(api::ok(json!({ "port": port, "url": url }))),
        Err(msg) => Err(api::Failure(StatusCode::INTERNAL_SERVER_ERROR, msg)),
    }
}

async fn stop_tunnel(State(s): State<Server>, Path(raw_port): Path<String>) -> Response {
    // TS registers DELETE /api/preview/tunnel/:port{[0-9]+}; non-numeric falls through to 404.
    if raw_port.is_empty() || !raw_port.bytes().all(|b| b.is_ascii_digit()) {
        return (StatusCode::NOT_FOUND, "404 Not Found").into_response();
    }
    let port = raw_port.parse::<u16>().ok();
    let stopped = port.is_some_and(|p| s.network.active_tunnels.stop_port(p));
    if !stopped {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "No tunnel running for this port" })),
        )
            .into_response();
    }
    api::ok(json!({ "port": port.unwrap() })).into_response()
}

async fn list_tunnels(State(s): State<Server>) -> api::Reply {
    Ok(api::ok(Value::Array(
        s.network.active_tunnels.list_preview(),
    )))
}
