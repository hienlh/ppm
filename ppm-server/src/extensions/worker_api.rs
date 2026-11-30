use super::notify;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

fn secret(key: &str) -> bool {
    let keys: Vec<_> = key.split('.').collect();
    [
        "tunnel.namedTunnelToken",
        "share_host.token",
        "auth.token",
        "telegram.bot_token",
        "ntfy.token",
        "fcm",
        "assistant.mcp_servers",
        "ai.providers.*.api_key",
        "ai.memory.embedding.api_key",
    ]
    .iter()
    .any(|pattern| {
        let p: Vec<_> = pattern.split('.').collect();
        p.len() <= keys.len() && p.iter().zip(&keys).all(|(a, b)| *a == "*" || a == b)
    })
}
fn redact(key: &str, value: &mut Value) {
    if secret(key) {
        *value = json!("[REDACTED]");
    } else if let Some(obj) = value.as_object_mut() {
        for (k, v) in obj {
            redact(&format!("{key}.{k}"), v);
        }
    }
}
pub fn state(db: &Connection, id: &str) -> rusqlite::Result<Value> {
    let mut result = json!({"global":{},"workspace":{}});
    let mut stmt = db.prepare("SELECT scope,key,value FROM extension_state WHERE id=?")?;
    let mut rows = stmt.query([id])?;
    while let Some(row) = rows.next()? {
        result[row.get::<_, String>(0)?][row.get::<_, String>(1)?] =
            json!(row.get::<_, Option<String>>(2)?);
    }
    Ok(result)
}
pub fn call(ctx: &notify::Context, method: &str, p: &Value) -> crate::storage::Result<Value> {
    let mut db = crate::storage::open_known(&ctx.home, Some(ctx.db_id))?;
    let string = |i: usize| p[i].as_str().ok_or("Expected a string");
    match method {
        "chat:createSession"|"chat:bind"|"chat:unbind"|"chat:getBinding"|
        "mcp:registerToolset"|"mcp:unregisterToolset"=> super::binding::worker(&mut db,&ctx.generation,method,&p[0]),
        "chat:listProjects" => {
            let mut stmt = db.prepare("SELECT name,path FROM projects ORDER BY sort_order,name")?;
            let all = stmt
                .query_map([], |r| {
                    Ok(json!({"name":r.get::<_,String>(0)?,"path":r.get::<_,String>(1)?}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!(all))
        }
        "notify:send" => {
            let id = p[0]["extensionId"].as_str().unwrap_or("");
            let raw: Option<String> = db
                .query_row(
                    "SELECT manifest FROM extension_catalog WHERE id=? AND enabled=1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?;
            let manifest = raw
                .map(|v| serde_json::from_str(&v))
                .transpose()?
                .unwrap_or(Value::Null);
            Ok(notify::send(ctx, &p[0], &manifest))
        }
        "storage:set" => {
            db.execute(
                "INSERT OR REPLACE INTO extension_state VALUES(?,?,?,?)",
                params![string(0)?, string(1)?, string(2)?, p[3].as_str()],
            )?;
            Ok(json!({"ok":true}))
        }
        "workspace:config:get" | "workspace:config:update" => {
            let key = string(0)?;
            let mut parts = key.split('.');
            let root = parts.next().unwrap();
            if root.is_empty() {
                return Err("Configuration key is required".into());
            }
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let raw: Option<String> = tx
                .query_row("SELECT value FROM settings WHERE key=?", [root], |r| {
                    r.get(0)
                })
                .optional()?;
            let mut value: Value = raw
                .map(|v| serde_json::from_str(&v))
                .transpose()?
                .unwrap_or(Value::Null);
            if method == "workspace:config:get" {
                if secret(key) {
                    return Ok(Value::Null);
                }
                let mut cursor = &value;
                for k in parts {
                    cursor = &cursor[k];
                }
                let mut out = cursor.clone();
                redact(key, &mut out);
                Ok(out)
            } else {
                let mut cursor = &mut value;
                for k in parts {
                    if !cursor.is_object() {
                        *cursor = json!({});
                    }
                    cursor = &mut cursor[k];
                }
                *cursor = p[1].clone();
                tx.execute(
                    "INSERT OR REPLACE INTO settings VALUES(?,?)",
                    params![root, value.to_string()],
                )?;
                tx.commit()?;
                Ok(json!({"ok":true}))
            }
        }
        _ => Err(format!("Unsupported extension host request: {method}").into()),
    }
}
