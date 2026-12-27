//! `GET`/`PUT /api/assistant/settings`: Settings → PPM Assistant. Env and header values of the Assistant's MCP
//! servers never leave the server: GET blanks them, and PUT takes a blank as "keep the saved value" — but only
//! for the same server (found by id) and, for an http server, only while its URL keeps the same origin.
use super::settings_read as read;
use super::*;

/// The `assistant` row as stored, or `{}`.
pub(crate) fn stored(db: &Connection) -> Result<Value, Failure> {
    let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key='assistant'", [], |r| r.get(0)).optional()?;
    Ok(match raw {
        Some(raw) => serde_json::from_str(&raw)?,
        None => json!({}),
    })
}

/// The Assistant's settings as the rest of PPM reads them: the stored row, checked and normalised. Secrets included.
pub(crate) fn current(db: &Connection) -> Result<Value, Failure> {
    Ok(read::read(&stored(db)?).0)
}

/// Whether "Let the Assistant change settings" is on: off until the user chooses.
pub(crate) fn settings_tools_on(db: &Connection) -> Result<bool, Failure> {
    Ok(current(db)?["settings_tools"] == true)
}

/// Whether every rule change an AI makes waits for the user's approval (default on).
pub(crate) fn ai_rule_changes_wait_for_approval(db: &Connection) -> bool {
    current(db).ok().is_none_or(|s| s["rule_changes_need_approval"] != false)
}

/// Providers that can run an Assistant session.
fn assistant_providers() -> Vec<Value> {
    crate::chat::prepare::available().as_array().unwrap().iter().filter(|p| p["supportsAssistantSessions"] == true).map(|p| json!({"id":p["id"],"name":p["name"]})).collect()
}

fn payload(db: &Connection) -> Result<Value, Failure> {
    let mut settings = current(db)?;
    read::mask(&mut settings);
    if let Some(id) = sessions::main_id(db)? {
        settings["main_session"] = json!({"session_id":id,"provider_id":"claude"});
    }
    Ok(json!({"settings":settings,"providers":assistant_providers(),"limits":{"instructionsMaxChars":read::INSTRUCTIONS_MAX_CHARS,"maxServers":read::MAX_SERVERS,"managerTemplateMaxBytes":read::TEMPLATE_MAX_BYTES},"managerTemplateBuiltIn":include_str!("manager-template.md")}))
}

pub(super) async fn get(State(s): State<Server>) -> Reply {
    api::db(s, |db| Ok(api::ok(payload(db)?))).await
}

/// Whether two stored URLs share scheme, host and port.
fn same_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin().ascii_serialization() == b.origin().ascii_serialization(),
        _ => false,
    }
}

/// A pair map with every blank value replaced by the saved one; a blank with nothing saved is an error.
fn fill(pairs: &Value, saved: Option<&Value>, name: &str, what: &str, why: &str, errors: &mut Vec<String>) -> Value {
    let mut out = serde_json::Map::new();
    for (key, val) in pairs.as_object().into_iter().flatten() {
        if val.as_str().is_some_and(|v| !v.is_empty()) {
            out.insert(key.clone(), val.clone());
        } else if let Some(old) = saved.and_then(|s| s.get(key)) {
            out.insert(key.clone(), old.clone());
        } else {
            errors.push(format!("MCP server \"{name}\": {what} {key} needs a value{why}"));
        }
    }
    Value::Object(out)
}

/// Validate and store settings sent from the pane. Answers the settings as saved, or every problem found.
pub(crate) fn save(db: &mut Connection, input: &Value) -> Result<(), Vec<String>> {
    let fail = |e: Failure| vec![e.1];
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| fail(e.into()))?;
    let saved = current(&tx).map_err(fail)?;
    // A body that leaves out the instructions, the providers or the MCP servers keeps the saved ones (ppm/398): a
    // one-field save, such as switching `ai_messaging_level`, used to put them back to their defaults. Naming a key
    // (an empty list included) still decides it.
    let mut merged = input.clone();
    if let Some(body) = merged.as_object_mut() {
        for key in ["instructions", "default_provider", "providers", "mcp_servers"] {
            if let Some(kept) = saved.get(key).filter(|v| !v.is_null() && !body.contains_key(key)) {
                body.insert(key.into(), kept.clone());
            }
        }
    }
    let (mut value, mut errors) = read::read(&merged);
    if let Some(id) = value["default_provider"].as_str() {
        if !assistant_providers().iter().any(|p| p["id"] == id) {
            errors.push(format!("\"{id}\" cannot run PPM Assistant sessions"));
        }
    }
    let stored_servers: std::collections::HashMap<String, Value> = saved["mcp_servers"].as_array().into_iter().flatten().filter_map(|s| Some((s["id"].as_str()?.to_owned(), s.clone()))).collect();
    let mut used = std::collections::HashSet::new();
    let mut servers: Vec<Value> = vec![];
    for server in value["mcp_servers"].as_array().cloned().unwrap_or_default() {
        let sent_id = server["id"].as_str().unwrap_or("");
        let previous = if sent_id.is_empty() { None } else { stored_servers.get(sent_id) };
        let id = match previous {
            Some(_) if !used.contains(sent_id) => sent_id.to_owned(),
            _ => uuid::Uuid::new_v4().to_string(),
        };
        used.insert(id.clone());
        let kept = previous.filter(|p| p["transport"] == server["transport"]);
        let name = server["name"].as_str().unwrap_or("");
        let mut next = server.clone();
        next["id"] = json!(id);
        if server["transport"] == "stdio" {
            next["env"] = fill(&server["env"], kept.map(|k| &k["env"]), name, "variable", "", &mut errors);
        } else {
            let saved_headers = kept.filter(|k| same_origin(k["url"].as_str().unwrap_or(""), server["url"].as_str().unwrap_or(""))).map(|k| &k["headers"]);
            let moved = if kept.is_some() && saved_headers.is_none() { " (the URL now points at a different server, so the saved value is not reused)" } else { "" };
            next["headers"] = fill(&server["headers"], saved_headers, name, "header", moved, &mut errors);
        }
        servers.push(next);
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    // The main session is PPM's to pick: a save keeps the stored one. A key the body does not name keeps the saved value.
    let sent = |key: &str| input.as_object().is_some_and(|o| o.contains_key(key));
    let mut next = value.clone();
    let fields = next.as_object_mut().unwrap();
    fields.remove("main_session");
    fields.remove("timezone");
    fields.remove("timezone_secondary");
    fields.remove("watched_machines");
    fields.remove("permission_mode");
    fields.remove("settings_tools");
    fields.insert("mcp_servers".into(), json!(servers));
    if let Some(main) = saved.get("main_session") {
        fields.insert("main_session".into(), main.clone());
    }
    for key in ["manager_default_mode", "manager_template", "quiet_hours", "digest", "persona", "restart_news", "waiting_task_reminders", "rule_changes_need_approval", "auto_readonly_commands", "act_on_own", "db_write_connections", "report_file_dirs", "card_button_ai", "card_weekly_stats", "card_queue", "card_lint", "report_expiry_days", "duplicate_card_guard", "duplicate_title_percent", "unattended_budget", "ai_messaging_level", "ai_messaging_per_hour", "ai_pair_cap", "ai_pair_cap_assistant", "ai_pair_reopen_minutes", "full_mode_uncapped", "full_mode_escalation", "telegram_script_approval"] {
        if !sent(key) {
            fields.insert(key.into(), saved[key].clone());
        }
    }
    for key in ["timezone", "timezone_secondary", "watched_machines", "permission_mode", "settings_tools"] {
        let chosen = if sent(key) { value.get_mut(key).map(Value::take) } else { saved.get(key).cloned() };
        // "" or [] clears the key; anything else is kept (it was validated above).
        if let Some(v) = chosen.filter(|v| !v.is_null() && v.as_str() != Some("") && v.as_array().is_none_or(|a| !a.is_empty())) {
            next[key] = v;
        }
    }
    tx.execute("INSERT INTO settings(key,value) VALUES('assistant',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [next.to_string()]).map_err(|e| fail(e.into()))?;
    tx.commit().map_err(|e| fail(e.into()))?;
    Ok(())
}

pub(super) async fn put(State(s): State<Server>, body: Bytes) -> Reply {
    let input: Value = serde_json::from_slice(&body).map_err(|_| api::bad("Body must be JSON"))?;
    let events = s.events.clone();
    let saves = s.assistant_saves.clone();
    api::db(s, move |db| {
        let before = current(db)?;
        save(db, &input).map_err(|errors| api::bad(errors.join("; ")))?;
        let after = current(db)?;
        saves.notify(&before, &after);
        let named = input.as_object().is_some_and(|o| o.contains_key("permission_mode"));
        let mut settle = false;
        if named {
            let _ = events.send(json!({"type":"assistant:permission-mode","mode":after.get("permission_mode").cloned().unwrap_or(Value::Null)}).to_string());
            settle = true;
        } else if input.as_object().is_some_and(|o| o.contains_key("settings_tools")) {
            settle = true;
        }
        if settle && crate::bootstrap::choices::settle_decided_in_settings(db)? {
            let _ = events.send(json!({"type":"feature-intros:changed","change":"settings"}).to_string());
        }
        Ok(api::ok(payload(db)?))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        db
    }

    fn stored_servers(db: &Connection) -> Value {
        current(db).unwrap()["mcp_servers"].clone()
    }

    #[test]
    fn a_blank_secret_keeps_the_saved_one_for_the_same_server_only() {
        let mut db = scratch();
        save(&mut db, &json!({"mcp_servers":[{"name":"t","transport":"stdio","command":"run","env":{"K":"secret"}},{"name":"h","transport":"http","url":"https://a.example/x","headers":{"Authorization":"Bearer 1"}}]})).unwrap();
        let first = stored_servers(&db);
        let (stdio_id, http_id) = (first[0]["id"].as_str().unwrap().to_owned(), first[1]["id"].as_str().unwrap().to_owned());
        assert_eq!(stdio_id.len(), 36);

        // A rename keeps the secret; the same origin with another path keeps the header.
        save(&mut db, &json!({"mcp_servers":[{"id":stdio_id,"name":"renamed","transport":"stdio","command":"run","env":{"K":""}},{"id":http_id,"name":"h","transport":"http","url":"https://a.example/y","headers":{"Authorization":""}}]})).unwrap();
        let second = stored_servers(&db);
        assert_eq!(second[0]["env"]["K"], "secret");
        assert_eq!(second[1]["headers"]["Authorization"], "Bearer 1");

        // Another origin does not take the saved header, and says so.
        let moved = save(&mut db, &json!({"mcp_servers":[{"id":http_id,"name":"h","transport":"http","url":"https://elsewhere.example/y","headers":{"Authorization":""}}]})).unwrap_err();
        assert_eq!(moved, ["MCP server \"h\": header Authorization needs a value (the URL now points at a different server, so the saved value is not reused)"]);
        // Another port is another origin too.
        assert!(save(&mut db, &json!({"mcp_servers":[{"id":http_id,"name":"h","transport":"http","url":"https://a.example:8443/y","headers":{"Authorization":""}}]})).is_err());
        // Nothing was written by the refused saves.
        assert_eq!(stored_servers(&db)[1]["headers"]["Authorization"], "Bearer 1");

        // A blank with nothing saved, and a blank under an id that is not stored, are errors, not empty secrets.
        let blank = save(&mut db, &json!({"mcp_servers":[{"name":"n","transport":"stdio","command":"x","env":{"NEW":""}}]})).unwrap_err();
        assert_eq!(blank, ["MCP server \"n\": variable NEW needs a value"]);
        let stranger = save(&mut db, &json!({"mcp_servers":[{"id":"not-stored","name":"n","transport":"stdio","command":"x","env":{"K":""}}]})).unwrap_err();
        assert_eq!(stranger, ["MCP server \"n\": variable K needs a value"]);
        // A transport change drops what was saved for the id.
        let switched = save(&mut db, &json!({"mcp_servers":[{"id":stdio_id,"name":"renamed","transport":"http","url":"https://a.example","headers":{"K":""}}]})).unwrap_err();
        assert_eq!(switched, ["MCP server \"renamed\": header K needs a value"]);
    }

    #[test]
    fn keys_the_body_leaves_out_keep_their_saved_value() {
        let mut db = scratch();
        save(&mut db, &json!({"digest":{"enabled":false,"time":"06:30"},"quiet_hours":{"enabled":true},"persona":{"name":"Mi"},"permission_mode":"full","settings_tools":true,"timezone":"UTC","act_on_own":true,"rule_changes_need_approval":false,"main_session":{"provider_id":"claude","session_id":"s-1"}})).unwrap();
        db.execute("UPDATE settings SET value=json_set(value,'$.main_session',json('{\"provider_id\":\"claude\",\"session_id\":\"kept\"}')) WHERE key='assistant'", []).unwrap();
        save(&mut db, &json!({"instructions":"hello","main_session":null})).unwrap();
        let now = current(&db).unwrap();
        assert_eq!(now["instructions"], "hello");
        assert_eq!(now["digest"], json!({"enabled":false,"time":"06:30"}));
        assert_eq!(now["quiet_hours"]["enabled"], true);
        assert_eq!(now["persona"]["name"], "Mi");
        assert_eq!(now["permission_mode"], "full");
        assert_eq!(now["settings_tools"], true);
        assert_eq!(now["timezone"], "UTC");
        assert_eq!(now["act_on_own"], true);
        assert_eq!(now["rule_changes_need_approval"], false);
        assert_eq!(now["main_session"]["session_id"], "kept");
        // Naming a key decides it; null puts the default back and un-chooses the mode.
        save(&mut db, &json!({"act_on_own":null,"rule_changes_need_approval":null,"permission_mode":null,"settings_tools":false,"timezone":""})).unwrap();
        let now = current(&db).unwrap();
        assert_eq!(now["act_on_own"], false);
        assert_eq!(now["rule_changes_need_approval"], true);
        assert!(now.get("permission_mode").is_none());
        assert_eq!(now["settings_tools"], false);
        assert!(now.get("timezone").is_none());
        assert_eq!(now["digest"]["time"], "06:30", "a key the body does not name is kept");
    }

    /// ppm/404: the second clock of the `Now:` line is unset unless chosen, kept when a save leaves it out, and cleared
    /// with "".
    #[test]
    fn the_second_time_zone_is_kept_and_cleared_like_the_first() {
        let mut db = scratch();
        save(&mut db, &json!({"instructions":"x"})).unwrap();
        assert!(current(&db).unwrap().get("timezone_secondary").is_none(), "unset by default");
        save(&mut db, &json!({"timezone":"Europe/London","timezone_secondary":"Asia/Saigon"})).unwrap();
        save(&mut db, &json!({"instructions":"y"})).unwrap();
        let now = current(&db).unwrap();
        assert_eq!((now["timezone"].as_str(), now["timezone_secondary"].as_str()), (Some("Europe/London"), Some("Asia/Saigon")));
        save(&mut db, &json!({"timezone_secondary":""})).unwrap();
        let now = current(&db).unwrap();
        assert!(now.get("timezone_secondary").is_none());
        assert_eq!(now["timezone"], "Europe/London");
    }

    /// ppm/404 P2: the machines the live state watches are none unless chosen, trimmed and de-duplicated, kept when a
    /// save leaves them out, cleared with [], and refused when they are not a short list of names.
    #[test]
    fn watched_machines_are_kept_cleared_and_validated() {
        let mut db = scratch();
        save(&mut db, &json!({"instructions":"x"})).unwrap();
        assert!(current(&db).unwrap().get("watched_machines").is_none(), "none by default");
        save(&mut db, &json!({"watched_machines":[" hienlh-mbp ", "HIENLH-MBP", "contabo", "Ñas", "ñAS"]})).unwrap();
        save(&mut db, &json!({"instructions":"y"})).unwrap();
        assert_eq!(current(&db).unwrap()["watched_machines"], json!(["hienlh-mbp", "contabo", "Ñas"]), "repeats dropped ignoring case, for every letter");
        save(&mut db, &json!({"watched_machines":[]})).unwrap();
        assert!(current(&db).unwrap().get("watched_machines").is_none());
        for bad in [json!("hienlh-mbp"), json!([""]), json!([5]), json!(["x".repeat(65)]), json!((0..9).map(|i| format!("m{i}")).collect::<Vec<_>>())] {
            let errors = save(&mut db, &json!({ "watched_machines": bad })).unwrap_err();
            assert!(errors.iter().any(|e| e.starts_with("watched_machines must be")), "{bad}: {errors:?}");
        }
    }

    /// ppm/398: a save that names one field leaves the instructions, providers and MCP servers (with their secret
    /// values) as they were.
    #[test]
    fn a_one_field_save_keeps_instructions_providers_and_mcp_servers() {
        let mut db = scratch();
        save(&mut db, &json!({"instructions":"Be brief.","mcp_servers":[{"name":"docs","transport":"http","url":"https://docs.example","headers":{"Authorization":"Bearer abc123"}}]})).unwrap();
        let before = current(&db).unwrap();
        save(&mut db, &json!({"ai_messaging_level":"managers"})).unwrap();
        let after = current(&db).unwrap();
        assert_eq!(after["ai_messaging_level"], "managers");
        assert_eq!(after["instructions"], "Be brief.");
        assert_eq!(after["mcp_servers"], before["mcp_servers"], "servers, ids and header values kept");
        assert_eq!(after["mcp_servers"][0]["headers"]["Authorization"], "Bearer abc123");
        assert_eq!(after["providers"], before["providers"]);
        assert_eq!(after["default_provider"], before["default_provider"]);
        // Naming a key still decides it: an empty list clears the servers.
        save(&mut db, &json!({"mcp_servers":[]})).unwrap();
        assert_eq!(current(&db).unwrap()["mcp_servers"], json!([]));
        assert_eq!(current(&db).unwrap()["instructions"], "Be brief.");
    }

    #[test]
    fn invalid_bodies_are_listed_and_change_nothing() {
        let mut db = scratch();
        save(&mut db, &json!({"instructions":"keep"})).unwrap();
        let errors = save(&mut db, &json!({"instructions":5,"permission_mode":"x","timezone":"Nowhere/Land","timezone_secondary":"Also/Nowhere","default_provider":"nope"})).unwrap_err();
        assert_eq!(errors[0], "instructions must be text");
        assert!(errors.contains(&"permission_mode must be one of full, ask".to_owned()));
        assert!(errors.contains(&"timezone must be an IANA time zone name".to_owned()));
        assert!(errors.contains(&"timezone_secondary must be an IANA time zone name".to_owned()));
        assert!(errors.contains(&"\"nope\" cannot run PPM Assistant sessions".to_owned()));
        assert_eq!(current(&db).unwrap()["instructions"], "keep");
    }
}
