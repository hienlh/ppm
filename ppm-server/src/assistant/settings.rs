use super::*;

pub(super) async fn get(State(s): State<Server>) -> Reply {
    api::db(s,|db|{
        let mut settings=json!({"default_provider":null,"providers":{},"instructions":"","persona":{"name":"","address_forms":[],"soul":""},"mcp_servers":[],"manager_default_mode":"default","manager_template":"","quiet_hours":{"enabled":false,"start":"22:00","end":"07:00"},"digest":{"enabled":true,"time":"08:00"},"restart_news":true,"auto_readonly_commands":true,"act_on_own":false,"db_write_connections":[],"report_file_dirs":[]});
        let stored:Option<String>=db.query_row("SELECT value FROM settings WHERE key='assistant'",[],|r|r.get(0)).optional()?;
        if let Some(raw)=stored{
            let saved:Value=serde_json::from_str(&raw)?;
            for (key,value) in settings.as_object_mut().unwrap(){
                if let Some(v)=saved.get(key){
                    if !value.is_boolean() || v.is_boolean(){*value=v.clone();}
                }
            }
            settings["providers"] = provider_defaults(&saved["providers"]);
            settings["default_provider"] = json!(saved["default_provider"].as_str().filter(|id| valid_provider_id(id)));
            if saved.get("main_session")==Some(&Value::Null){settings["main_session"]=Value::Null;}
            if let Some(enabled)=saved["settings_tools"].as_bool(){settings["settings_tools"]=json!(enabled);}
            if let Some(mode @ ("ask"|"full"))=saved["permission_mode"].as_str(){settings["permission_mode"]=json!(mode);}
            if let Some(zone)=saved["timezone"].as_str(){settings["timezone"]=json!(zone);}
        }
        let servers=settings["mcp_servers"].as_array().into_iter().flatten().filter_map(mask_server).collect::<Vec<_>>();
        settings["mcp_servers"]=json!(servers);
        if let Some(id)=sessions::main_id(db)?{settings["main_session"]=json!({"session_id":id,"provider_id":"claude"});}
        let providers:Vec<_>=crate::chat::prepare::available().as_array().unwrap().iter().filter(|p|p["supportsAssistantSessions"]==true).map(|p|json!({"id":p["id"],"name":p["name"]})).collect();
        Ok(api::ok(json!({"settings":settings,"providers":providers,"limits":{"instructionsMaxChars":8000,"maxServers":20,"managerTemplateMaxBytes":16384},"managerTemplateBuiltIn":include_str!("manager-template.md")})))
    }).await
}

fn valid_provider_id(id: &str) -> bool {
    (1..=40).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn provider_defaults(raw: &Value) -> Value {
    let mut providers = json!({});
    if let Some(entries) = raw.as_object() {
        for (id, value) in entries {
            if !valid_provider_id(id) { continue; }
            let model = value["model"].as_str().map(|s| s.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))).filter(|s| !s.is_empty() && s.encode_utf16().count() <= 200);
            if let Some(model) = model { providers[id]["model"] = json!(model); }
            if let Some(effort @ ("low" | "medium" | "high" | "xhigh" | "max")) = value["effort"].as_str() {
                providers[id]["effort"] = json!(effort);
            }
        }
    }
    providers
}

fn mask_server(server: &Value) -> Option<Value> {
    let transport = server["transport"].as_str()?;
    let mut visible = json!({"id":server["id"].as_str().unwrap_or(""),"name":server["name"].as_str()?,"enabled":server["enabled"]!=false,"transport":transport});
    let field = match transport {
        "stdio" => {
            visible["command"] = json!(server["command"].as_str()?);
            visible["args"] = json!(server["args"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>());
            "env"
        }
        "http" => {
            visible["url"] = json!(server["url"].as_str()?);
            "headers"
        }
        _ => return None,
    };
    let mut masked = serde_json::Map::new();
    if let Some(pairs) = server[field].as_object() {
        for k in pairs.keys() {
            masked.insert(k.clone(), json!(""));
        }
    }
    visible[field] = Value::Object(masked);
    Some(visible)
}
