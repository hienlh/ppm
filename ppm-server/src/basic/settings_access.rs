//! Settings about who and what may reach this PPM: the API proxy and the access password.
use super::{json_body, settings_store as store};
use crate::api::{bad, db, ok, Failure, Reply};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    routing::{get, put},
    Router,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

pub fn routes() -> Router<Server> {
    use crate::proxy::oauth_passthrough::TOOL_PASSTHROUGH_ROUTE;
    Router::new()
        .route("/api/settings/proxy", get(proxy).put(set_proxy))
        .route(TOOL_PASSTHROUGH_ROUTE, put(set_tool_passthrough))
        .route("/api/settings/auth/password", put(change_password))
}

// ---- a row of the reference's `config` table: text, never null

fn config_get(c: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    c.query_row("SELECT value FROM config WHERE key=?1", [key], |r| r.get(0)).optional()
}

/// The reference binds whatever JSON it was given into a TEXT column: numbers and booleans come back as text, null is refused.
fn config_put(c: &Connection, key: &str, value: &Value) -> Result<(), Failure> {
    let bound = super::sql_value(value).map_err(|f| bad(f.1))?;
    c.execute("INSERT INTO config(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", rusqlite::params![key, bound]).map_err(|e| bad(e.to_string()))?;
    Ok(())
}

// ---- API proxy

/// The key as a read that did not ask to reveal it sees it: its first characters, then an ellipsis; fewer for a short key.
fn redact(key: &str) -> String {
    let units: Vec<u16> = key.encode_utf16().collect();
    let keep = (units.len() / 2).min(4);
    format!("{}…", String::from_utf16_lossy(&units[..keep]))
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(t) => !t.is_empty(),
        _ => true,
    }
}

fn reveals(raw: Option<&str>) -> bool {
    matches!(super::query_first(raw).get("reveal").map(String::as_str), Some("1" | "true"))
}

fn proxy_view(c: &Connection, reveal: bool, request_count: u64, tunnel_url: Option<&str>) -> Result<Value, Failure> {
    let key = config_get(c, "proxy_auth_key")?.filter(|k| !k.is_empty());
    let port = store::get(c, "port")?.and_then(|p| p.as_i64()).unwrap_or(8080);
    let origin = format!("http://localhost:{port}");
    let proxy_endpoint = tunnel_url.map(|u| format!("{u}/proxy/v1/messages"));
    let open_ai_endpoint = tunnel_url.map(|u| format!("{u}/proxy/v1/chat/completions"));
    Ok(json!({
        "enabled": config_get(c, "proxy_enabled")?.as_deref() == Some("true"),
        "oauthToolPassthrough": crate::proxy::oauth_passthrough::tool_passthrough_on(c),
        "authKey": key.as_ref().map(|k| if reveal { k.clone() } else { redact(k) }),
        "authKeyRevealed": reveal && key.is_some(),
        "requestCount": request_count,
        "localEndpoint": format!("{origin}/proxy/v1/messages"),
        "localOpenAiEndpoint": format!("{origin}/proxy/v1/chat/completions"),
        "tunnelUrl": tunnel_url,
        "proxyEndpoint": proxy_endpoint,
        "openAiEndpoint": open_ai_endpoint,
    }))
}

async fn proxy(State(s): State<Server>, RawQuery(query): RawQuery) -> Reply {
    let reveal = reveals(query.as_deref());
    let count = s.proxy.request_count();
    let tunnel_url = s.network.tunnel_service.get_tunnel_url(&s.home);
    db(s, move |c| Ok(ok(proxy_view(c, reveal, count, tunnel_url.as_deref())?))).await
}

async fn set_proxy(State(s): State<Server>, headers: HeaderMap, RawQuery(query): RawQuery, body: Bytes) -> Reply {
    let body = json_body(&body)?;
    if body.is_null() {
        return Err(bad("null is not an object (evaluating 'body.enabled')"));
    }
    let reveal = reveals(query.as_deref());
    let enabled = body.get("enabled").cloned();
    if enabled.as_ref().is_some_and(|e| !e.is_boolean()) {
        return Err(bad("enabled must be true or false"));
    }
    let (generate, key) = (body.get("generateKey").is_some_and(truthy), body.get("authKey").cloned());
    let events = s.clone();
    let count = s.proxy.request_count();
    let tunnel_url = s.network.tunnel_service.get_tunnel_url(&s.home);
    let reply = db(s, move |c| {
        if let Some(on) = enabled.and_then(|e| e.as_bool()) {
            config_put(c, "proxy_enabled", &json!(on.to_string()))?;
        }
        if generate {
            let bytes: [u8; 16] = *uuid::Uuid::new_v4().as_bytes();
            config_put(c, "proxy_auth_key", &json!(format!("ppm-proxy-{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())))?;
        } else if let Some(key) = key {
            config_put(c, "proxy_auth_key", &key)?;
        }
        Ok(ok(proxy_view(c, reveal, count, tunnel_url.as_deref())?))
    })
    .await?;
    store::announce(&events, &headers, "proxy");
    Ok(reply)
}

/// `PUT /api/settings/proxy/oauth-tool-passthrough` `{"enabled": bool}`: the one switch for passing subscription tool
/// requests straight to Anthropic. A route of its own so the Assistant's settings tools can reach it and nothing else
/// of the proxy (its on/off and its key stay the user's); it answers only the switch, never the key.
async fn set_tool_passthrough(State(s): State<Server>, headers: HeaderMap, ext: axum::http::Extensions, body: Bytes) -> Reply {
    // A chat holding the user's token does not flip it: the Assistant's settings tools (in-process, without this
    // header) ask with a card first, as config-key refuses its guarded keys to chats.
    if crate::chat_cli_token::from_ai_chat(&headers, &ext) {
        return Err(Failure(StatusCode::FORBIDDEN, "Passing subscription tool requests through is not switched from an AI chat; ask the PPM Assistant, which shows a card first".into()));
    }
    let body = json_body(&body)?;
    let Some(on) = body.get("enabled").and_then(Value::as_bool) else {
        return Err(bad("enabled must be true or false"));
    };
    let events = s.clone();
    let reply = db(s, move |c| {
        config_put(c, crate::proxy::oauth_passthrough::TOOL_PASSTHROUGH_CONFIG_KEY, &json!(on.to_string()))?;
        Ok(ok(json!({ "oauthToolPassthrough": crate::proxy::oauth_passthrough::tool_passthrough_on(c) })))
    })
    .await?;
    store::announce(&events, &headers, "proxy");
    Ok(reply)
}

// ---- the access password

async fn change_password(State(s): State<Server>, body: Bytes) -> Reply {
    let body = json_body(&body)?;
    if body.is_null() {
        return Err(bad("Cannot destructure property 'password' from null or undefined value"));
    }
    let required = crate::api::auth_enabled(&s).await;
    if let Some((status, error)) = crate::database::ppm_password::refusal_when(body.get("current"), &s.token.get(), required) {
        return Err(if status == 429 {
            Failure(StatusCode::TOO_MANY_REQUESTS, error)
        } else {
            Failure(StatusCode::FORBIDDEN, "Current password is wrong".into())
        });
    }
    let password = body["password"].as_str().filter(|p| !super::appearance::js_trim(p).is_empty());
    let Some(password) = password else { return Err(bad("Password is required")) };
    if body["confirm"].as_str() != Some(password) {
        return Err(bad("Passwords do not match"));
    }
    let trimmed = super::appearance::js_trim(password).to_string();
    if super::appearance::utf16_len(&trimmed) < 4 {
        return Err(bad("Password must be at least 4 characters"));
    }
    let kept = trimmed.clone();
    let live = s.token.clone();
    db(s, move |c| {
        c.execute("UPDATE auth SET token=?1", [&kept])?;
        live.set(kept.clone());
        Ok(ok(json!({ "token": kept })))
    })
    .await
}
