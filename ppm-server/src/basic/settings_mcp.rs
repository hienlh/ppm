//! Settings → MCP: the servers every chat starts with. Quirks of the reference's loose typing are kept on purpose
//! (a number or `true` is accepted as a name and stored as text; a one-element list as a name is a server error).
use super::settings_store as store;
use crate::api::{db, ok, Failure};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/settings/mcp", get(list).post(add))
        .route("/api/settings/mcp/import/preview", get(preview))
        .route("/api/settings/mcp/import", post(import).get(|state: State<Server>| one(state, Path("import".into()))))
        .route("/api/settings/mcp/{name}", get(one).put(update).delete(remove))
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn refuse(status: StatusCode, error: impl Into<String>) -> Response {
    answer(status, json!({"ok": false, "error": error.into()}))
}

/// What the reference answers when its handler throws with nothing to catch it.
fn crash() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

fn failed(f: Failure) -> Response {
    refuse(f.0, f.1)
}

/// The body as `await c.req.json()` reads it; None when that would throw.
fn body_of(bytes: &Bytes) -> Option<Value> {
    serde_json::from_slice(bytes).ok()
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(t) => !t.is_empty(),
        _ => true,
    }
}

/// `String(value)` for the shapes a name can take.
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.as_i64().map(|i| i.to_string()).or_else(|| n.as_u64().map(|u| u.to_string())).unwrap_or_else(|| n.to_string()),
        Value::String(t) => t.clone(),
        Value::Array(items) => items.iter().map(|i| if i.is_null() { String::new() } else { js_string(i) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `validateMcpName`.
fn name_error(name: &Value) -> Option<&'static str> {
    let text = js_string(name);
    let mut chars = text.chars();
    let shape = chars.next().is_some_and(|c| c.is_ascii_alphanumeric()) && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !truthy(name) || !shape {
        return Some("Name must start with a letter/digit, then alphanumeric, hyphens, or underscores");
    }
    let length = match name {
        Value::String(t) => Some(t.encode_utf16().count()),
        Value::Array(a) => Some(a.len()),
        _ => None,
    };
    length.filter(|n| *n > 50).map(|_| "Name max 50 chars")
}

/// `validateMcpConfig`.
fn config_errors(config: &Value) -> Vec<&'static str> {
    let empty = Map::new();
    // A list is an object to the reference (it has no `type` and no `command`).
    let c = match config {
        Value::Object(map) => map,
        Value::Array(_) => &empty,
        _ => return vec!["Config must be an object"],
    };
    let kind = match c.get("type") {
        None | Some(Value::Null) => Some("stdio"),
        Some(Value::String(t)) => Some(t.as_str()),
        Some(_) => None,
    };
    let mut errors = Vec::new();
    match kind {
        Some("stdio") => {
            if !c.get("command").is_some_and(|v| v.as_str().is_some_and(|t| !t.is_empty())) {
                errors.push("command is required for stdio");
            }
        }
        Some(which @ ("http" | "sse")) => {
            let url = c.get("url").and_then(Value::as_str).filter(|u| !u.is_empty());
            if url.is_none() {
                errors.push(if which == "http" { "url is required for http" } else { "url is required for sse" });
            }
            if let Some(url) = url {
                let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
                if !rest.is_some_and(|r| r.chars().next().is_some_and(|ch| !matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}'))) {
                    errors.push("url must be HTTP(S)");
                }
            }
        }
        _ => errors.push("type must be stdio, http, or sse"),
    }
    errors
}

fn transport_of(config: &Value) -> String {
    config.get("type").and_then(Value::as_str).filter(|t| !t.is_empty()).unwrap_or("stdio").to_string()
}

fn exists(c: &Connection, name: &rusqlite::types::Value) -> rusqlite::Result<bool> {
    c.prepare("SELECT 1 FROM mcp_servers WHERE name = ?1")?.exists([name])
}

fn put(c: &Connection, name: &rusqlite::types::Value, config: &Value) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO mcp_servers (name, transport, config, updated_at) VALUES (?1, ?2, ?3, datetime('now'))
         ON CONFLICT(name) DO UPDATE SET transport = excluded.transport, config = excluded.config, updated_at = datetime('now')",
        params![name, transport_of(config), config.to_string()],
    )?;
    Ok(())
}

/// `bulkImport`: new, valid servers only; the rest are counted as skipped.
fn bulk_import(c: &Connection, servers: &Value) -> rusqlite::Result<Value> {
    let entries: Vec<(String, Value)> = match servers {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Value::Array(a) => a.iter().enumerate().map(|(i, v)| (i.to_string(), v.clone())).collect(),
        Value::String(t) => t.encode_utf16().enumerate().map(|(i, u)| (i.to_string(), json!(String::from_utf16_lossy(&[u])))).collect(),
        _ => Vec::new(),
    };
    let (mut imported, mut skipped) = (0, 0);
    for (name, config) in entries {
        let key = rusqlite::types::Value::Text(name.clone());
        if exists(c, &key)? || name_error(&json!(name)).is_some() || !config_errors(&config).is_empty() {
            skipped += 1;
            continue;
        }
        put(c, &key, &config)?;
        imported += 1;
    }
    Ok(json!({"imported": imported, "skipped": skipped}))
}

/// `mcpServers` of `~/.claude.json`, or None when the file is missing, unreadable or says nothing.
fn claude_servers() -> Option<Value> {
    let home = std::env::var_os("HOME")?;
    let text = std::fs::read_to_string(std::path::Path::new(&home).join(".claude.json")).ok()?;
    let data: Value = serde_json::from_str(&text).ok()?;
    data.get("mcpServers").filter(|v| !v.is_null()).cloned()
}

fn server_rows(c: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut st = c.prepare("SELECT name, transport, config, created_at, updated_at FROM mcp_servers ORDER BY name")?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(name, transport, config, created, updated)| {
            serde_json::from_str::<Value>(&config).ok().map(|config| json!({"name": name, "transport": transport, "config": config, "createdAt": created, "updatedAt": updated}))
        })
        .collect())
}

async fn list(State(s): State<Server>) -> Response {
    let reply = db(s, |c| {
        let mut servers = server_rows(c)?;
        if servers.is_empty() {
            if let Some(found) = claude_servers().filter(|f| f.as_object().map(|m| !m.is_empty()).or_else(|| f.as_array().map(|a| !a.is_empty())).or_else(|| f.as_str().map(|t| !t.is_empty())).unwrap_or(false)) {
                bulk_import(c, &found)?;
                servers = server_rows(c)?;
            }
        }
        Ok(ok(Value::Array(servers)))
    })
    .await;
    reply.map(IntoResponse::into_response).unwrap_or_else(failed)
}

async fn preview() -> Response {
    let reply = match claude_servers().filter(truthy) {
        Some(servers) => json!({"available": true, "servers": servers}),
        None => json!({"available": false, "servers": {}}),
    };
    answer(StatusCode::OK, json!({"ok": true, "data": reply}))
}

async fn import(State(s): State<Server>, headers: HeaderMap) -> Response {
    let Some(servers) = claude_servers().filter(truthy) else { return refuse(StatusCode::NOT_FOUND, "~/.claude.json not found or has no mcpServers") };
    let events = s.clone();
    let reply = db(s, move |c| {
        let tx = c.unchecked_transaction()?;
        let result = bulk_import(&tx, &servers)?;
        tx.commit()?;
        Ok(ok(result))
    })
    .await;
    match reply {
        Ok(reply) => {
            store::announce(&events, &headers, "mcp");
            reply.into_response()
        }
        Err(f) => failed(f),
    }
}

async fn one(State(s): State<Server>, Path(name): Path<String>) -> Response {
    let reply = db(s, move |c| {
        let stored: Option<String> = rusqlite::OptionalExtension::optional(c.query_row("SELECT config FROM mcp_servers WHERE name = ?1", [&name], |r| r.get(0)))?;
        match stored.and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            Some(config) => Ok(ok(config)),
            None => Err(Failure(StatusCode::NOT_FOUND, "Server not found".into())),
        }
    })
    .await;
    reply.map(IntoResponse::into_response).unwrap_or_else(failed)
}

async fn add(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(body) = body_of(&body).filter(|b| !b.is_null()) else { return crash() };
    let (name, config) = (body.get("name").cloned().unwrap_or(Value::Null), body.get("config").cloned().unwrap_or(Value::Null));
    if let Some(error) = name_error(&name) {
        return refuse(StatusCode::BAD_REQUEST, error);
    }
    let errors = config_errors(&config);
    if !errors.is_empty() {
        return refuse(StatusCode::BAD_REQUEST, errors.join("; "));
    }
    let key = match &name {
        Value::String(t) => rusqlite::types::Value::Text(t.clone()),
        Value::Bool(b) => rusqlite::types::Value::Integer(*b as i64),
        Value::Number(n) => match n.as_i64() {
            Some(i) => rusqlite::types::Value::Integer(i),
            None => rusqlite::types::Value::Real(n.as_f64().unwrap_or_default()),
        },
        // A list cannot be bound as a value: the reference's database driver throws.
        _ => return crash(),
    };
    let events = s.clone();
    let reply = db(s, move |c| {
        if exists(c, &key)? {
            return Ok(refuse(StatusCode::CONFLICT, "Server already exists"));
        }
        put(c, &key, &config)?;
        Ok(answer(StatusCode::CREATED, json!({"ok": true, "data": {"name": name}})))
    })
    .await;
    match reply {
        Ok(reply) => {
            if reply.status() == StatusCode::CREATED {
                store::announce(&events, &headers, "mcp");
            }
            reply
        }
        Err(f) => failed(f),
    }
}

async fn update(State(s): State<Server>, headers: HeaderMap, Path(name): Path<String>, body: Bytes) -> Response {
    let events = s.clone();
    let reply = db(s, move |c| {
        let key = rusqlite::types::Value::Text(name.clone());
        if !exists(c, &key)? {
            return Ok(refuse(StatusCode::NOT_FOUND, "Server not found"));
        }
        let Some(config) = body_of(&body) else { return Ok(crash()) };
        let errors = config_errors(&config);
        if !errors.is_empty() {
            return Ok(refuse(StatusCode::BAD_REQUEST, errors.join("; ")));
        }
        put(c, &key, &config)?;
        Ok(answer(StatusCode::OK, json!({"ok": true, "data": {"name": name}})))
    })
    .await;
    match reply {
        Ok(reply) => {
            if reply.status() == StatusCode::OK {
                store::announce(&events, &headers, "mcp");
            }
            reply
        }
        Err(f) => failed(f),
    }
}

async fn remove(State(s): State<Server>, headers: HeaderMap, Path(name): Path<String>) -> Response {
    let events = s.clone();
    let reply = db(s, move |c| {
        if c.execute("DELETE FROM mcp_servers WHERE name = ?1", [&name])? == 0 {
            return Err(Failure(StatusCode::NOT_FOUND, "Server not found".into()));
        }
        Ok(ok(json!(true)))
    })
    .await;
    match reply {
        Ok(reply) => {
            store::announce(&events, &headers, "mcp");
            reply.into_response()
        }
        Err(f) => failed(f),
    }
}
