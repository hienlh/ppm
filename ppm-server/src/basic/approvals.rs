//! Remembered approvals: the list, the switch and removing a rule, plus the older per-project rules Settings shows.
use super::{json_body, not_found};
use crate::api::{bad, db, ok, Failure, Reply};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, State},
    routing::{delete, get, put},
    Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/approval-rules", get(list))
        .route("/api/approval-rules/enabled", put(set_enabled))
        .route("/api/approval-rules/{id}", delete(remove))
        .route("/api/settings/approval-rules", get(project_rules).delete(remove_project_rule))
}

const CHANGED: &str = "approvals:rules_changed";

fn tell(s: &Server) {
    let _ = s.events.send(json!({ "type": CHANGED }).to_string());
}

fn enabled(c: &Connection) -> Result<bool, Failure> {
    Ok(settings(c)?["enabled"] == true)
}

fn settings(c: &Connection) -> Result<Value, Failure> {
    let raw: Option<String> = c.query_row("SELECT value FROM settings WHERE key='remembered_approvals'", [], |r| r.get(0)).optional()?;
    Ok(raw.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({})))
}

async fn list(State(s): State<Server>) -> Reply {
    db(s, |c| {
        let mut st = c.prepare(
            "SELECT id, project_name, kind, pattern, label, created_at, created_via, last_used_at, use_count FROM approval_rules ORDER BY created_at DESC, rowid DESC",
        )?;
        let rules = st
            .query_map([], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?, "projectName": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?,
                    "pattern": r.get::<_, String>(3)?, "label": r.get::<_, String>(4)?, "createdAt": r.get::<_, i64>(5)?,
                    "createdVia": r.get::<_, String>(6)?, "lastUsedAt": r.get::<_, Option<i64>>(7)?, "useCount": r.get::<_, i64>(8)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ok(json!({ "enabled": enabled(c)?, "rules": rules })))
    })
    .await
}

async fn set_enabled(State(s): State<Server>, body: Bytes) -> Reply {
    let Ok(body) = json_body(&body) else { return Err(bad("Expected a JSON body")) };
    let Some(on) = body.get("enabled").and_then(Value::as_bool) else { return Err(bad("enabled must be true or false")) };
    let events = s.clone();
    let reply = db(s, move |c| {
        let mut value = settings(c)?;
        if !value.is_object() {
            value = json!({});
        }
        value["enabled"] = json!(on);
        c.execute(
            "INSERT INTO settings(key,value) VALUES('remembered_approvals',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [value.to_string()],
        )?;
        Ok(ok(json!({ "enabled": enabled(c)? })))
    })
    .await?;
    tell(&events);
    Ok(reply)
}

fn rule_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

async fn remove(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let events = s.clone();
    let reply = db(s, move |c| {
        if !rule_id(&id) || c.execute("DELETE FROM approval_rules WHERE id=?1", params![id])? == 0 {
            return Err(not_found("No such rule"));
        }
        Ok(ok(json!({ "removed": id })))
    })
    .await?;
    tell(&events);
    Ok(reply)
}

// ---- per-project rules saved from a card's "Always allow in this project"

fn rules_file(s: &Server) -> std::path::PathBuf {
    s.home.join("approval-rules.json")
}

fn read_rules(s: &Server) -> Value {
    std::fs::read_to_string(rules_file(s))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(|v| v["version"] == 1 && v["projects"].is_object())
        .unwrap_or_else(|| json!({ "version": 1, "projects": {} }))
}

async fn project_rules(State(s): State<Server>) -> Reply {
    let file = read_rules(&s);
    let mut rows = Vec::new();
    for (path, list) in file["projects"].as_object().into_iter().flatten() {
        for rule in list.as_array().into_iter().flatten() {
            let mut row = json!({ "projectPath": path });
            for (k, v) in rule.as_object().into_iter().flatten() {
                row[k] = v.clone();
            }
            rows.push(row);
        }
    }
    Ok(ok(json!(rows)))
}

async fn remove_project_rule(State(s): State<Server>, body: Bytes) -> Reply {
    let body = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    let (Some(path), Some(key)) = (body["projectPath"].as_str(), body["key"].as_str()) else {
        return Err(bad("projectPath and key are required"));
    };
    let mut file = read_rules(&s);
    let Some(list) = file["projects"][path].as_array().cloned() else { return Err(not_found("No such rule")) };
    if !list.iter().any(|r| r["key"] == key) {
        return Err(not_found("No such rule"));
    }
    let rest: Vec<Value> = list.into_iter().filter(|r| r["key"] != key).collect();
    if rest.is_empty() {
        file["projects"].as_object_mut().map(|m| m.remove(path));
    } else {
        file["projects"][path] = json!(rest);
    }
    let target = rules_file(&s);
    let tmp = target.with_extension("json.tmp");
    let write = || -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&tmp, serde_json::to_string_pretty(&file).unwrap_or_default())?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, &target)
    };
    write().map_err(|e| Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(ok(json!({ "removed": true })))
}
