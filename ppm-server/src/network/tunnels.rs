use crate::{
    api,
    basic::settings_store,
    network::{
        tailscale_forward::read_tailscale_availability,
        tunnel_registry::{is_cloudflared_pid, kill_process_tree, read_app_share},
    },
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/tunnels", get(list_all).post(start_forward))
        .route("/api/tunnels/transports", get(transports))
        .route("/api/tunnels/frame-ancestors", post(frame_ancestors))
        .route("/api/tunnels/{pid}", delete(stop_by_pid))
}

async fn server_port_from_db(s: &Server) -> Option<u16> {
    api::db(s.clone(), |c| {
        let port = settings_store::get(c, "port")?
            .and_then(|v| v.as_u64())
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(8080);
        Ok(Some(port))
    })
    .await
    .ok()
    .flatten()
}

fn tailscale_entries(s: &Server) -> Vec<Value> {
    s.network
        .tailscale_forwards
        .list()
        .into_iter()
        .map(|f| {
            json!({
                "pid": f.pid,
                "port": f.port,
                "url": f.url,
                "source": "ppm",
                "protected": false,
                "status": "running",
                "startedAt": f.started_at,
                "via": "tailscale",
            })
        })
        .collect()
}

async fn list_all(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    let force = q.get("force").map(String::as_str) == Some("1");
    let detail = q.get("detail").map(String::as_str) == Some("1");
    let server_port = server_port_from_db(&s).await;
    let app = read_app_share(&s.home, server_port);
    let listing = s
        .network
        .registry
        .list(s.network.active_tunnels.snapshot(), app, force)
        .await;
    let mut all: Vec<Value> = listing.tunnels.iter().map(|e| e.to_json()).collect();
    all.extend(tailscale_entries(&s));
    if detail {
        Ok(api::ok(json!({
            "tunnels": all,
            "scanFailed": listing.scan_failed,
        })))
    } else {
        Ok(api::ok(Value::Array(all)))
    }
}

async fn transports() -> api::Reply {
    let avail = read_tailscale_availability().await;
    Ok(api::ok(json!({ "tailscale": avail.to_json() })))
}

async fn frame_ancestors(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let body: Option<Value> = serde_json::from_slice(&raw).ok();
    let origin_val = body
        .as_ref()
        .and_then(|v| v.get("origin"))
        .cloned()
        .unwrap_or(Value::Null);
    let Some(origin) = s.network.frame_ancestors.allow(&origin_val) else {
        return Err(api::bad(
            "origin must be an http(s) origin with a host name or IPv4 address",
        ));
    };
    Ok(api::ok(json!({ "origin": origin })))
}

async fn start_forward(State(s): State<Server>, raw: Bytes) -> api::Reply {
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

    let via_val = body.as_ref().and_then(|v| v.get("via"));
    let via = match via_val {
        None | Some(Value::Null) => "cloudflare",
        Some(Value::String(v)) if v == "cloudflare" || v == "tailscale" => v.as_str(),
        _ => return Err(api::bad("via must be cloudflare or tailscale")),
    };

    if via == "tailscale" {
        match s
            .network
            .tailscale_forwards
            .start(port, s.network.frame_ancestors.clone())
            .await
        {
            Ok(f) => return Ok(api::ok(json!({ "port": port, "url": f.url, "via": via }))),
            Err(msg) => return Err(api::Failure(StatusCode::INTERNAL_SERVER_ERROR, msg)),
        }
    }

    if let Some(url) = s.network.active_tunnels.get_url(port) {
        return Ok(api::ok(json!({ "port": port, "url": url, "via": via })));
    }

    match s
        .network
        .active_tunnels
        .start_or_reuse(&s.home, port, s.network.frame_ancestors.clone())
        .await
    {
        Ok(url) => {
            s.network.registry.invalidate();
            Ok(api::ok(json!({ "port": port, "url": url, "via": via })))
        }
        Err(msg) => Err(api::Failure(StatusCode::INTERNAL_SERVER_ERROR, msg)),
    }
}

async fn stop_by_pid(State(s): State<Server>, Path(raw_pid): Path<String>) -> Response {
    // TS registers DELETE /api/tunnels/:pid{[0-9]+}; non-numeric falls through to 404.
    if raw_pid.is_empty() || !raw_pid.bytes().all(|b| b.is_ascii_digit()) {
        return (StatusCode::NOT_FOUND, "404 Not Found").into_response();
    }
    let pid = raw_pid.parse::<u32>().ok().filter(|&p| p >= 1);
    let Some(pid) = pid else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "Invalid pid" })),
        )
            .into_response();
    };

    if s.network.tailscale_forwards.stop_by_pid(pid) {
        return api::ok(json!({ "pid": pid })).into_response();
    }

    let server_port = server_port_from_db(&s).await;
    let app = read_app_share(&s.home, server_port);
    let listing = s
        .network
        .registry
        .list(s.network.active_tunnels.snapshot(), app, true)
        .await;

    let Some(entry) = listing.tunnels.iter().find(|t| t.pid == pid) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "No tunnel found for this PID" })),
        )
            .into_response();
    };

    if entry.protected {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "error": "Protected app tunnel; not stoppable from panel" })),
        )
            .into_response();
    }

    if !is_cloudflared_pid(pid) {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "error": "PID is no longer a cloudflared process" })),
        )
            .into_response();
    }

    kill_process_tree(pid);
    s.network.active_tunnels.remove_by_pid(pid);
    s.network.registry.invalidate();
    api::ok(json!({ "pid": pid })).into_response()
}
