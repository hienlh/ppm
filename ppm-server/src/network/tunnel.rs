use crate::{
    api,
    basic::settings_store,
    network::{
        supervisor_state::request_tunnel_reload,
        tunnel_service::{get_local_ip, resolve_tunnel_config},
    },
    Server,
};
use axum::{
    body::Bytes,
    extract::State,
    http::StatusCode,
    routing::{get, post},
    Router,
};
use serde_json::{json, Value};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/tunnel", get(get_tunnel))
        .route("/api/tunnel/enabled", post(set_enabled))
        .route("/api/tunnel/start", post(start_tunnel))
        .route("/api/tunnel/stop", post(stop_tunnel))
}

async fn get_tunnel(State(s): State<Server>) -> api::Reply {
    let url = s.network.tunnel_service.get_tunnel_url(&s.home);
    let (port, enabled) = api::db(s.clone(), |c| {
        let port = settings_store::get(c, "port")?
            .and_then(|v| v.as_u64())
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(8080);
        let raw_tunnel = settings_store::get(c, "tunnel")?;
        let enabled = resolve_tunnel_config(raw_tunnel.as_ref()).enabled;
        Ok((port, enabled))
    })
    .await?;
    let local_url = get_local_ip().map(|ip| format!("http://{ip}:{port}"));
    Ok(api::ok(json!({
        "active": url.is_some(),
        "url": url,
        "localUrl": local_url,
        "enabled": enabled,
    })))
}

async fn set_enabled(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let body: Option<Value> = serde_json::from_slice(&raw).ok();
    let Some(enabled) = body
        .as_ref()
        .and_then(|v| v.get("enabled"))
        .and_then(|v| v.as_bool())
    else {
        return Err(api::bad("`enabled` must be a boolean"));
    };
    api::db(s.clone(), move |c| {
        let mut current = settings_store::get(c, "tunnel")?.unwrap_or_else(|| json!({}));
        if !current.is_object() {
            current = json!({});
        }
        current["enabled"] = json!(enabled);
        settings_store::put(c, "tunnel", &current)?;
        Ok(())
    })
    .await?;
    let reload = request_tunnel_reload(&s.home);
    Ok(api::ok(json!({ "enabled": enabled, "reload": reload })))
}

async fn start_tunnel(State(s): State<Server>) -> api::Reply {
    let (cfg, port) = api::db(s.clone(), |c| {
        let raw_tunnel = settings_store::get(c, "tunnel")?;
        let cfg = resolve_tunnel_config(raw_tunnel.as_ref());
        let port = settings_store::get(c, "port")?
            .and_then(|v| v.as_u64())
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(8080);
        Ok((cfg, port))
    })
    .await?;

    if !cfg.enabled {
        return Err(api::Failure(
            StatusCode::CONFLICT,
            "public tunnel is switched off".into(),
        ));
    }
    if cfg.mode == "named" {
        return Err(api::Failure(
            StatusCode::CONFLICT,
            "named tunnel is supervisor-managed".into(),
        ));
    }
    if let Some(existing) = s.network.tunnel_service.get_tunnel_url(&s.home) {
        return Ok(api::ok(json!({ "url": existing })));
    }
    match s.network.tunnel_service.start_tunnel(&s.home, port).await {
        Ok(url) => Ok(api::ok(json!({ "url": url }))),
        Err(msg) => Err(api::Failure(StatusCode::INTERNAL_SERVER_ERROR, msg)),
    }
}

async fn stop_tunnel(State(s): State<Server>) -> api::Reply {
    s.network.tunnel_service.stop_tunnel(&s.home);
    Ok(api::ok(json!({ "stopped": true })))
}
