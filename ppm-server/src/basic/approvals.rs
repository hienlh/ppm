//! Remembered approvals: the list, the switch and removing a rule, plus the older per-project rules Settings shows.
use super::{json_body, not_found};
use crate::api::{bad, db, ok, Failure, Reply};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, State},
    routing::{delete, get, post, put},
    Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/approval-rules", get(list))
        .route("/api/approval-rules/enabled", put(set_enabled))
        .route(
            "/api/approval-rules/hard-limits-in-bypass",
            put(set_hard_limits_in_bypass),
        )
        .route("/api/approval-rules/{id}", delete(remove))
        .route("/api/approval-rules/{id}/restore", post(restore))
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
        Ok(ok(json!({
            "enabled": enabled(c)?,
            "rules": rules,
            "hardLimitsInBypass": crate::smart_approval::hard_limits_in_bypass::hard_limits_in_bypass(c),
        })))
    })
    .await
}

async fn set_hard_limits_in_bypass(State(s): State<Server>, body: Bytes) -> Reply {
    let Ok(body) = json_body(&body) else {
        return Err(bad("Expected a JSON body"));
    };
    let Some(on) = body.get("enabled").and_then(Value::as_bool) else {
        return Err(bad("enabled must be true or false"));
    };
    let events = s.clone();
    let reply = db(s, move |c| {
        crate::smart_approval::hard_limits_in_bypass::set_hard_limits_in_bypass(c, on)?;
        let now = crate::smart_approval::hard_limits_in_bypass::hard_limits_in_bypass(c);
        Ok(ok(json!({ "hardLimitsInBypass": now })))
    })
    .await?;
    tell(&events);
    Ok(reply)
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

pub(crate) fn rule_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// How long a removed rule is kept so it can be put back (the PPM Assistant's Undo): as long as its change log.
const REMOVED_KEPT_MS: i64 = crate::assistant::settings_log::RETENTION_DAYS * 24 * 60 * 60_000;

pub(crate) const RULE_COLUMNS: &str = "id, project_key, project_name, kind, pattern, label, created_at, created_via, last_used_at, use_count";

/// Removes a rule, keeping a copy in `approval_rules_removed` so it can be put back.
async fn remove(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let events = s.clone();
    let reply = db(s, move |c| {
        if !rule_id(&id) {
            return Err(not_found("No such rule"));
        }
        let now = crate::notifications::now_ms();
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM approval_rules_removed WHERE removed_at < ?1", [now - REMOVED_KEPT_MS])?;
        tx.execute(
            &format!("INSERT OR REPLACE INTO approval_rules_removed({RULE_COLUMNS}, removed_at) SELECT {RULE_COLUMNS}, ?2 FROM approval_rules WHERE id=?1"),
            params![id, now],
        )?;
        if tx.execute("DELETE FROM approval_rules WHERE id=?1", params![id])? == 0 {
            return Err(not_found("No such rule"));
        }
        tx.commit()?;
        Ok(ok(json!({ "removed": id })))
    })
    .await?;
    tell(&events);
    Ok(reply)
}

/// Puts a removed rule back as it was (its uses and last use included). Only the PPM Assistant's Undo or a change the
/// user allowed on its card calls this: a rule is never made from nothing here.
async fn restore(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let events = s.clone();
    let reply = db(s, move |c| {
        if !rule_id(&id) {
            return Err(not_found("No such rule"));
        }
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM approval_rules WHERE id=?1)", [&id], |r| r.get::<_, bool>(0))? {
            return Ok(ok(json!({ "restored": id })));
        }
        let restored = tx.execute(
            &format!("INSERT OR IGNORE INTO approval_rules({RULE_COLUMNS}) SELECT {RULE_COLUMNS} FROM approval_rules_removed WHERE id=?1"),
            [&id],
        )?;
        if restored == 0 {
            let removed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM approval_rules_removed WHERE id=?1)", [&id], |r| r.get(0))?;
            return Err(if removed {
                Failure(axum::http::StatusCode::CONFLICT, "A rule for the same kind of request was made again since; that one stays".into())
            } else {
                not_found("No such rule was removed recently")
            });
        }
        tx.execute("DELETE FROM approval_rules_removed WHERE id=?1", [&id])?;
        tx.commit()?;
        Ok(ok(json!({ "restored": id })))
    })
    .await?;
    tell(&events);
    Ok(reply)
}

// ---- per-project rules saved from a card's "Always allow in this project"

async fn project_rules(State(s): State<Server>) -> Reply {
    let rows = s
        .chat_approval_rules
        .list_project_rules(&s.home)
        .map_err(|e| Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(ok(json!(rows)))
}

async fn remove_project_rule(State(s): State<Server>, body: Bytes) -> Reply {
    let body = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    let (Some(path), Some(key)) = (body["projectPath"].as_str(), body["key"].as_str()) else {
        return Err(bad("projectPath and key are required"));
    };
    let removed = s
        .chat_approval_rules
        .remove_project_rule(&s.home, path, key)
        .map_err(|e| Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !removed {
        return Err(not_found("No such rule"));
    }
    Ok(ok(json!({ "removed": true })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::{Request, StatusCode}};
    use tower::ServiceExt;

    const ID: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

    fn insert(server: &Server, id: &str, pattern: &str) {
        let c = crate::storage::open_db_file(&server.home, &server.db_file, Some(server.db_id)).unwrap();
        c.execute(
            "INSERT INTO approval_rules(id,project_key,project_name,kind,pattern,label,created_at,created_via,use_count) VALUES(?1,'/p','ppm','bash',?2,'Run it',1,'ws',4)",
            params![id, pattern],
        )
        .unwrap();
    }

    async fn call(app: &Router, method: &str, path: &str) -> StatusCode {
        let req = Request::builder().method(method).uri(path).body(Body::empty()).unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }

    /// A removed rule is kept, and putting it back restores it as it was, uses included; a rule made again for the
    /// same request meanwhile is left in place and the old one is not put back over it.
    #[tokio::test]
    async fn a_removed_rule_can_be_put_back_once_and_never_over_a_newer_one() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let app = routes().with_state(server.clone());
        insert(&server, ID, "git status");
        assert_eq!(call(&app, "DELETE", &format!("/api/approval-rules/{ID}")).await, StatusCode::OK);
        assert_eq!(call(&app, "DELETE", &format!("/api/approval-rules/{ID}")).await, StatusCode::NOT_FOUND);
        assert_eq!(call(&app, "POST", &format!("/api/approval-rules/{ID}/restore")).await, StatusCode::OK);
        let c = crate::storage::open_db_file(&server.home, &server.db_file, Some(server.db_id)).unwrap();
        let uses: i64 = c.query_row("SELECT use_count FROM approval_rules WHERE id=?1", [ID], |r| r.get(0)).unwrap();
        assert_eq!(uses, 4);
        let kept: i64 = c.query_row("SELECT count(*) FROM approval_rules_removed", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, 0, "a rule put back is no longer listed as removed");
        assert_eq!(call(&app, "POST", &format!("/api/approval-rules/{ID}/restore")).await, StatusCode::OK, "already in force");

        assert_eq!(call(&app, "DELETE", &format!("/api/approval-rules/{ID}")).await, StatusCode::OK);
        insert(&server, "7c9e6679-7425-40de-944b-e07fc1f90ae7", "git status");
        assert_eq!(call(&app, "POST", &format!("/api/approval-rules/{ID}/restore")).await, StatusCode::CONFLICT);
        assert_eq!(call(&app, "POST", "/api/approval-rules/1e9b2a6c-0000-4000-8000-000000000000/restore").await, StatusCode::NOT_FOUND);
    }
}
