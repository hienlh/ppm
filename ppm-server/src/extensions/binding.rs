use crate::storage::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
fn field<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p[k].as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("{k} is required").into())
}
pub fn worker(db: &mut Connection, generation: &str, method: &str, p: &Value) -> Result<Value> {
    let owner = field(p, "extensionId")?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM extension_catalog WHERE id=? AND enabled)",
        [owner],
        |r| r.get::<_, bool>(0),
    )? {
        return Err("extensionId must name an installed, enabled extension".into());
    }
    let result = match method {
        "mcp:registerToolset" => {
            let def = &p["toolset"];
            let id = field(def, "id")?;
            let handle = uuid::Uuid::new_v4().to_string();
            let changed=tx.execute("INSERT INTO extension_toolsets VALUES(?,?,?,?,?) ON CONFLICT(owner,id) DO UPDATE SET definition=excluded.definition,handle=excluded.handle,generation=excluded.generation WHERE handle IS NULL OR generation!=excluded.generation",params![owner,id,def.to_string(),handle,generation])?;
            if changed == 0 {
                return Err(
                    format!("Toolset \"{id}\" is already registered; dispose it first").into(),
                );
            }
            let names: Vec<_> = def["tools"]
                .as_array()
                .ok_or("toolset.tools must be an array")?
                .iter()
                .map(|t| format!("{id}_{}", t["name"].as_str().unwrap_or("")))
                .collect();
            json!({"handle":handle,"tools":names})
        }
        "mcp:unregisterToolset" => {
            let changed=tx.execute("UPDATE extension_toolsets SET handle=NULL WHERE owner=? AND id=? AND handle=? AND generation=?",params![owner,field(p,"toolsetId")?,field(p,"handle")?,generation])?;
            json!({"unregistered":changed==1})
        }
        "chat:createSession" => {
            let project = field(p, "projectName")?;
            let provider = field(p, "providerId")?;
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE name=?)",
                [project],
                |r| r.get::<_, bool>(0),
            )? {
                return Err(format!("Project \"{project}\" is not registered").into());
            }
            // TS asks the provider registry (`providerRegistry.get`), which holds every provider a chat can run on.
            if !matches!(provider, "claude" | "codex" | "antigravity" | "cursor" | "mock") {
                return Err(format!("Provider \"{provider}\" not found").into());
            }
            if p.get("bindable").is_some_and(|v| !v.is_boolean()) {
                return Err("bindable must be a boolean".into());
            }
            let bindable = p["bindable"] == true;
            // provider-lint: allow(TS extension-chat-handlers.ts:77 providerSupportsBinding: only the Claude provider can be bound)
            if bindable && provider != "claude" {
                return Err("Chỉ hỗ trợ Claude".into());
            }
            let id = uuid::Uuid::new_v4().to_string();
            let title = p["title"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or("New Chat");
            let now = jiff::Timestamp::now().to_string();
            let b = json!({"sessionId":id,"extensionId":owner,"instructions":null,"toolsets":[],"toolPolicy":null,"updatedAt":now});
            tx.execute(
                "INSERT INTO chat_sessions VALUES(?,?,?,?)",
                params![id, project, title, now],
            )?;
            crate::schedules::record_provider(&tx, &id, provider)?;
            tx.execute(
                "INSERT INTO extension_sessions(id,owner,bindable,binding) VALUES(?,?,?,?)",
                params![id, owner, bindable, b.to_string()],
            )?;
            json!({"sessionId":id,"projectName":project,"title":title,"providerId":provider})
        }
        _ => {
            let id = field(p, "sessionId")?;
            let raw:Option<String>=tx.query_row("SELECT binding FROM extension_sessions WHERE id=? AND owner=? AND bindable AND NOT closed",params![id,owner],|r|r.get(0)).optional()?;
            let mut b: Value = serde_json::from_str(
                &raw.ok_or("Session was not created as bindable by this extension")?,
            )?;
            if method == "chat:getBinding" {
                return Ok(b);
            }
            let change = if method == "chat:unbind" {
                json!({"instructions":null,"toolsets":[],"toolPolicy":null})
            } else {
                p["binding"].clone()
            };
            for key in ["instructions", "toolsets", "toolPolicy"] {
                if let Some(v) = change.get(key) {
                    b[key] = v.clone();
                }
            }
            b["updatedAt"] = json!(jiff::Timestamp::now().to_string());
            tx.execute(
                "UPDATE extension_sessions SET binding=? WHERE id=?",
                params![b.to_string(), id],
            )?;
            if method == "chat:unbind" {
                json!({"unbound":true,"pendingRestart":false})
            } else {
                b["pendingRestart"] = json!(false);
                b
            }
        }
    };
    tx.commit()?;
    Ok(result)
}
