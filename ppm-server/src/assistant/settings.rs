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
        let mut names=std::collections::HashSet::new();
        let servers=settings["mcp_servers"].as_array().into_iter().flatten().take(20).filter_map(mask_server).filter(|server| names.insert(server["name"].as_str().unwrap().to_ascii_lowercase().replace('_', "-"))).collect::<Vec<_>>();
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
    let name = server["name"].as_str()?.trim();
    if name.is_empty() || name.len() > 48 || !name.as_bytes()[0].is_ascii_alphanumeric()
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        || name.contains("__") {
        return None;
    }
    let folded = name.to_ascii_lowercase().replace('_', "-");
    if matches!(folded.trim_end_matches('-'), "ppm-assistant" | "ppm-sessions") {
        return None;
    }
    let id = server["id"].as_str().filter(|s| s.len() <= 64 && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))).unwrap_or("");
    let mut visible = json!({"id":id,"name":name,"enabled":server["enabled"]!=false,"transport":transport});
    let field = match transport {
        "stdio" => {
            let command = server["command"].as_str()?.trim();
            if command.is_empty() || command.encode_utf16().count() > 1024 { return None; }
            let args = match &server["args"] {
                Value::Null => vec![],
                Value::Array(args) if args.len() <= 64 => args.iter().map(|v| v.as_str().filter(|s| s.encode_utf16().count() <= 4096)).collect::<Option<Vec<_>>>()?,
                _ => return None,
            };
            visible["command"] = json!(command);
            visible["args"] = json!(args);
            "env"
        }
        "http" => {
            let url = server["url"].as_str()?.trim();
            let parsed = url::Url::parse(url).ok()?;
            if !matches!(parsed.scheme(), "http" | "https") { return None; }
            visible["url"] = json!(url);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_servers_cannot_take_builtin_names() {
        for name in ["ppm-assistant", "PPM_Assistant_", "ppm-sessions-", "a__b"] {
            let server = json!({"transport":"stdio","name":name,"command":"fixture"});
            assert!(mask_server(&server).is_none());
        }
        let server = json!({"transport":"stdio","name":"local-tools","command":"fixture"});
        assert!(mask_server(&server).is_some());
    }
}
