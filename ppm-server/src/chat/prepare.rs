pub(crate) const CLAUDE_MODELS: &[&str] = &[
    "claude-opus-5-6",
    "claude-sonnet-5-6",
    "claude-opus-5-5",
    "claude-fable-5-2",
    "claude-fable-5-1",
    "claude-opus-5",
    "claude-fable-5",
    "claude-opus-4-8",
    "claude-opus-4-7",
    "claude-opus-4-6",
    "claude-sonnet-5-5",
    "claude-sonnet-5",
    "claude-sonnet-4-6",
    "claude-haiku-5-5",
    "claude-haiku-4-5",
];
use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::{get, post},
    Router,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{collections::HashMap, time::Duration};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/settings/ai", get(settings).put(update))
        .route("/api/project/{name}/chat/providers", get(providers))
        .route("/api/project/{name}/chat/prepare", post(prepare))
}
fn merge(base: &mut Value, patch: &Value) {
    if let (Some(base), Some(patch)) = (base.as_object_mut(), patch.as_object()) {
        for (key, value) in patch {
            merge(base.entry(key).or_insert(Value::Null), value);
        }
    } else {
        *base = patch.clone();
    }
}
fn is_cli_on_path_for(
    binary: &std::ffi::OsStr,
    path_env: &std::ffi::OsStr,
    win32: bool,
    pathext: Option<&str>,
) -> bool {
    let bin_path = std::path::Path::new(binary);
    if bin_path.is_absolute() {
        return if win32 {
            crate::storage::platform_win::find_file_with_pathext(bin_path, pathext, false).is_some()
        } else {
            bin_path.is_file()
        };
    }
    if win32 {
        return std::env::split_paths(path_env).any(|dir| {
            crate::storage::platform_win::find_file_with_pathext(&dir.join(bin_path), pathext, false)
                .is_some()
        });
    }
    std::env::split_paths(path_env).any(|dir| dir.join(bin_path).is_file())
}

fn is_cli_on_path(default_bin: &str, env_var: &str, path_env: &std::ffi::OsStr) -> bool {
    let binary = std::env::var_os(env_var).unwrap_or_else(|| default_bin.into());
    let pathext = std::env::var("PATHEXT").ok();
    is_cli_on_path_for(&binary, path_env, cfg!(windows), pathext.as_deref())
}

fn is_claude_available() -> bool {
    // The CLI chats really run (`app_files::claude_cli`): the SDK's own counts, not only one on PATH.
    let path_env = std::env::var_os("PATH").unwrap_or_default();
    let pathext = std::env::var("PATHEXT").ok();
    is_cli_on_path_for(&crate::app_files::claude_cli(), &path_env, cfg!(windows), pathext.as_deref())
}

fn is_codex_available() -> bool {
    let path_env = std::env::var_os("PATH").unwrap_or_default();
    is_cli_on_path("codex", "PPM_RS_CODEX_CLI", &path_env)
}

/// TS `sanitizeConfig`'s default-provider repair, run as the server loads its config: a default provider
/// that is neither a known one nor configured goes back to Claude, and a default provider with no entry gets
/// one, in Smart (`acceptEdits`). It runs before Codex's own registration entry (`ensure_codex_config_entry_db`),
/// which then finds the entry and leaves it. Saved only when something changed.
pub(crate) fn repair_default_provider(db: &rusqlite::Connection) -> Result<(), api::Failure> {
    let Some(raw) = db
        .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get::<_, String>(0))
        .optional()?
    else {
        return Ok(());
    };
    let mut ai: Value = serde_json::from_str(&raw)?;
    if !ai.is_object() {
        return Ok(());
    }
    let configured = |ai: &Value, id: &str| !ai["providers"][id].is_null() || id == "claude";
    let mut dirty = false;
    let mut provider = ai["default_provider"].as_str().unwrap_or("claude").to_owned();
    if !matches!(provider.as_str(), "claude" | "cursor" | "codex" | "antigravity") && !configured(&ai, &provider) {
        provider = "claude".into();
        ai["default_provider"] = json!("claude");
        dirty = true;
    }
    if !configured(&ai, &provider) {
        let entry = match provider.as_str() {
            "codex" => json!({"type": "cli", "cli_command": "codex", "permission_mode": "acceptEdits"}),
            "antigravity" => json!({"type": "cli", "cli_command": "agy", "permission_mode": "acceptEdits"}),
            "cursor" => json!({"type": "cli", "cli_command": "cursor-agent", "permission_mode": "acceptEdits"}),
            _ => unreachable!("only a known provider id can lack an entry here"),
        };
        if !ai["providers"].is_object() {
            ai["providers"] = json!({});
        }
        ai["providers"][provider.as_str()] = entry;
        dirty = true;
    }
    if dirty {
        db.execute(
            "INSERT INTO settings(key,value) VALUES('ai',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [ai.to_string()],
        )?;
    }
    Ok(())
}

pub(crate) fn config(db: &rusqlite::Connection) -> Result<Value, api::Failure> {
    config_with_availability(
        db,
        crate::cursor::is_available(),
        crate::antigravity::connection::is_available(None),
        is_codex_available(),
    )
}

fn config_with_availability(
    db: &rusqlite::Connection,
    has_cursor: bool,
    has_antigravity: bool,
    has_codex: bool,
) -> Result<Value, api::Failure> {
    let mut result = json!({"default_provider":"claude","new_chat_provider_mode":"follow-focus","share_provider_context":true,
        "providers":{"claude":{"type":"agent-sdk","model":"claude-opus-5-6","effort":"high","max_turns":1000,"permission_mode":"acceptEdits","inherit_claude_mcp":true}},
        "session_collab":{"askBeforeCreate":true,"askBeforeManagerCreate":true,"maxDepth":3,"maxAutoMessagesPerPair":20,"maxRunningSpawned":5,"waitTimeoutMinutes":10,"pairLimitWindowMinutes":60}});
    if let Some(raw) = db
        .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
    {
        merge(&mut result, &serde_json::from_str(&raw)?);
    }
    // Match TS `bootstrapProviders` (`src/providers/registry.ts`): auto-populate detected CLI
    // providers in registration order (`cursor`, `antigravity`, `codex`) when not yet configured.
    if has_cursor && result["providers"]["cursor"].is_null() {
        result["providers"]["cursor"] = json!({
            "type": "cli",
            "cli_command": "cursor-agent",
            "permission_mode": "bypassPermissions"
        });
    }
    if has_antigravity && result["providers"]["antigravity"].is_null() {
        result["providers"]["antigravity"] = json!({
            "type": "cli",
            "cli_command": "agy",
            "permission_mode": "bypassPermissions"
        });
    }
    if has_codex && result["providers"]["codex"].is_null() {
        result["providers"]["codex"] = json!({
            "type": "cli",
            "cli_command": "codex",
            "permission_mode": "bypassPermissions"
        });
    }
    Ok(result)
}
fn public(mut value: Value) -> Value {
    if let Some(embedding) = value.pointer_mut("/memory/embedding").and_then(Value::as_object_mut) {
        embedding.remove("api_key");
    }
    for provider in value["providers"]
        .as_object_mut()
        .into_iter()
        .flat_map(|map| map.values_mut())
    {
        if let Some(map) = provider.as_object_mut() {
            map.remove("api_key_env");
            if let Some(key) = map
                .get_mut("api_key")
                .filter(|k| k.as_str().is_some_and(|s| !s.is_empty()))
            {
                let chars: Vec<char> = key.as_str().unwrap().chars().collect();
                *key = json!(format!(
                    "••••{}",
                    chars[chars.len().saturating_sub(4)..]
                        .iter()
                        .collect::<String>()
                ));
            }
        }
    }
    value
}
async fn settings(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| Ok(api::ok(public(config(db)?)))).await
}
fn validate_provider(home: &std::path::Path, id: &str, patch: &Value, current: &Value) -> Result<(), api::Failure> {
    let mut errors = Vec::new();
    let kind = patch
        .get("type")
        .or_else(|| current.get("type"))
        .and_then(Value::as_str);
    let command = patch
        .get("cli_command")
        .or_else(|| current.get("cli_command"))
        .and_then(Value::as_str);
    if kind.is_some_and(|t| !["agent-sdk", "cli", "mock"].contains(&t)) {
        errors.push("type must be one of: agent-sdk, cli, mock".into());
    }
    if kind == Some("cli") {
        match command {
            None | Some("") => errors.push("cli_command is required for CLI providers".into()),
            Some("cursor-agent" | "codex" | "gemini" | "agentapi" | "agy") => {}
            _ => errors.push(
                "cli_command must be one of: cursor-agent, codex, gemini, agentapi, agy".into(),
            ),
        }
    } else if !patch["model"].is_null() {

        let ids = super::claude_models::ids(home);
        if !ids.iter().any(|m| Some(m.as_str()) == patch["model"].as_str()) {
            errors.push(format!("model must be one of: {}", ids.join(", ")));
        }
    }
    if !patch["effort"].is_null()
        && !matches!(
            patch["effort"].as_str(),
            Some("" | "low" | "medium" | "high" | "xhigh" | "max")
        )
    {
        errors.push("effort must be one of: low, medium, high, xhigh, max".into());
    }
    if !patch["max_turns"].is_null() && !patch["max_turns"].as_u64().is_some_and(|v| v <= 1000) {
        errors.push("max_turns must be a whole number from 0 to 1000, 0 for no limit".into());
    }
    if !patch["max_budget_usd"].is_null()
        && !patch["max_budget_usd"]
            .as_f64()
            .is_some_and(|v| (0.01..=50.0).contains(&v))
    {
        errors.push("max_budget_usd must be 0.01-50.00".into());
    }
    if !patch["thinking_budget_tokens"].is_null()
        && patch["thinking_budget_tokens"].as_u64().is_none()
    {
        errors.push("thinking_budget_tokens must be integer >= 0".into());
    }
    if !patch["permission_mode"].is_null()
        && !matches!(
            patch["permission_mode"].as_str(),
            Some("default" | "acceptEdits" | "plan" | "bypassPermissions")
        )
    {
        errors.push(
            "permission_mode must be one of: default, acceptEdits, plan, bypassPermissions".into(),
        );
    }
    if !patch["base_url"].is_null() {
        match patch["base_url"].as_str() {
            None => errors.push("base_url must be a string".into()),
            Some(s)
                if !s.is_empty()
                    && !["https://", "http://"]
                        .iter()
                        .any(|prefix| s.strip_prefix(prefix).is_some_and(|v| !v.is_empty())) =>
            {
                errors.push("base_url must be a valid HTTP(S) URL".into())
            }
            _ => {}
        }
    }
    if !patch["system_prompt"].is_null() {
        match patch["system_prompt"].as_str() {
            None => errors.push("system_prompt must be a string".into()),
            Some(s) if s.encode_utf16().count() > 10000 => {
                errors.push("system_prompt must be 10000 characters or less".into())
            }
            _ => {}
        }
    }
    let mut merged = current.clone();
    merge(&mut merged, patch);
    for k in ["model_context_window", "model_auto_compact_token_limit"] {
        if !merged[k].is_null()
            && !merged[k]
                .as_u64()
                .is_some_and(|n| (1..=9007199254740991).contains(&n))
        {
            errors.push(format!("{k} must be a positive safe integer or null"));
        }
    }
    if let (Some(a), Some(b)) = (
        merged["model_context_window"].as_u64(),
        merged["model_auto_compact_token_limit"].as_u64(),
    ) {
        if b > a {
            errors
                .push("model_auto_compact_token_limit must not exceed model_context_window".into());
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(api::bad(format!(
            "Provider \"{id}\": {}",
            errors.join(", ")
        )))
    }
}

fn apply_changes(
    home: &std::path::Path,
    value: &mut Value,
    changes: serde_json::Map<String, Value>,
) -> Result<(), api::Failure> {
    let default_changed = changes.contains_key("default_provider");
    for (key, mut item) in changes {
        match key.as_str() {
            "codex_cli_version" => {
                if crate::codex::managed::is_default_choice(&item) {
                    value.as_object_mut().map(|map| map.remove(&key));
                    continue;
                }
                if !item.as_str().is_some_and(crate::codex::managed::valid_pin) {
                    return Err(api::bad("codex_cli_version must be a version >= 0.177.4, path or default"));
                }
            }
            "codex_media_enabled" => {
                if !item.is_boolean() {
                    return Err(api::bad("codex_media_enabled must be a boolean"));
                }
            }
            "codex_media_frame_cap" => {
                if !item.as_u64().is_some_and(|n| (1..=120).contains(&n)) {
                    return Err(api::bad("codex_media_frame_cap must be an integer from 1 to 120"));
                }
            }
            "providers" => {
                let providers = item
                    .as_object_mut()
                    .ok_or_else(|| api::bad("providers must be an object"))?;
                for (id, provider) in providers {
                    let patch = provider
                        .as_object_mut()
                        .ok_or_else(|| api::bad("Expected a provider object"))?;
                    if patch
                        .get("api_key")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.starts_with("••••"))
                    {
                        patch.remove("api_key");
                    }
                    validate_provider(home, id, provider, &value["providers"][id])?;
                    let existing = &mut value["providers"][id];
                    merge(existing, provider);
                    for limit in ["model_context_window", "model_auto_compact_token_limit"] {
                        if existing[limit].is_null() {
                            existing.as_object_mut().unwrap().remove(limit);
                        }
                    }
                }
                continue;
            }
            "session_collab" => {
                // The two maps are stored whole here (a `null` drops one number); the plain merge below keeps keys.
                for name in ["projectPairLimits", "pairLimits"] {
                    if let Some(patch) = item.as_object_mut().and_then(|o| o.remove(name)) {
                        let whole = crate::collab::pair_limit::patch_overrides(name, &value["session_collab"][name], &patch)
                            .map_err(api::bad)?;
                        value["session_collab"][name] = whole;
                    }
                }
                for (k, v) in item
                    .as_object_mut()
                    .ok_or_else(|| api::bad("session_collab must be an object"))?
                {
                    if !crate::collab::SETTING_KEYS.contains(&k.as_str()) {
                        return Err(api::bad(format!("session_collab has no setting named \"{k}\"")));
                    }
                    if matches!(k.as_str(), "askBeforeCreate" | "askBeforeManagerCreate" | "pairLimitOn") {
                        if !v.is_boolean() {
                            return Err(api::bad(format!(
                                "session_collab.{k} must be a boolean",
                            )));
                        }
                        continue;
                    }
                    let (lower, upper) = match k.as_str() {
                        "maxDepth" => (1, 5),
                        "maxAutoMessagesPerPair" => (1, 200),
                        "maxRunningSpawned" => (1, 20),
                        "waitTimeoutMinutes" => (1, 60),
                        "pairLimitWindowMinutes" => (5, 1440),
                        _ => {
                            return Err(api::bad(format!(
                                "session_collab has no setting named \"{k}\""
                            )))
                        }
                    };
                    let n = v
                        .as_f64()
                        .ok_or_else(|| api::bad(format!("session_collab.{k} must be a number")))?;
                    *v = json!((n.round() as i64).clamp(lower, upper));
                }
            }
            "ppm_tools" => {
                let allowed: Vec<String> = serde_json::from_str(include_str!("tool-names.json"))?;
                let patch = item
                    .as_object()
                    .filter(|map| {
                        map.iter()
                            .all(|(k, v)| allowed.contains(k) && v.is_boolean())
                    })
                    .ok_or_else(|| api::bad("ppm_tools must map PPM's tool names to booleans"))?;
                let current = value["ppm_tools"].clone();
                let intros: Vec<Value> =
                    serde_json::from_str(include_str!("../bootstrap/intros.json"))?;
                for tools in intros.iter().filter_map(|row| row["tools"].as_array()) {
                    if tools
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|t| patch.contains_key(t))
                    {
                        let any = tools
                            .iter()
                            .filter_map(Value::as_str)
                            .any(|t| current[t] == true);
                        for t in tools.iter().filter_map(Value::as_str) {
                            value["ppm_tools"][t] = json!(current[t].as_bool().unwrap_or(any));
                        }
                    }
                }
            }
            "default_provider" => {
                if item.as_str().is_none_or(str::is_empty) {
                    return Err(api::bad("default_provider must be a non-empty string"));
                }
            }
            "new_chat_provider_mode" => {
                if !matches!(item.as_str(), Some("default" | "follow-focus")) {
                    return Err(api::bad(
                        "new_chat_provider_mode must be one of: default, follow-focus",
                    ));
                }
            }
            "share_provider_context" | "tab_tools" | "hide_builtin_cron" | "resume_recovery" | "feature_hints" | "heavy_queue_enabled" => {
                if !item.is_boolean() {
                    return Err(api::bad(format!("{key} must be a boolean")));
                }
            }
            "leftover_processes_idle_minutes" | "idle_cli_release_minutes" => {
                let max = if key == "idle_cli_release_minutes" {
                    10080
                } else {
                    1440
                };
                if !item.as_u64().is_some_and(|v| v <= max) {
                    return Err(api::bad(format!(
                        "{key} must be a whole number from 0 to {max}, 0 for never"
                    )));
                }
            }
            "stall_wake_minutes" | "wait_chain_wake_minutes" => {
                use crate::tasks::child_alerts::wake_settings::{valid_minutes, MAX_WAKE_MINUTES};
                if valid_minutes(&item).is_none() {
                    return Err(api::bad(format!("{key} must be a whole number from 0 to {MAX_WAKE_MINUTES}, 0 for off")));
                }
            }
            "machine_guard" => {
                crate::machine_guard::GuardSettings::validate_patch(&item).map_err(api::bad)?;
            }
            "heavy_max_parallel" => {
                if crate::memory_guard::heavy_queue::valid_heavy_max_parallel(&item).is_none() {
                    return Err(api::bad("heavy_max_parallel must be a whole number of jobs from 0 to 8, 0 for no limit"));
                }
            }
            "chat_memory_max_gb" => {
                if crate::chat_session_processes::memory::valid_chat_memory_max_gb(&item).is_none() {
                    return Err(api::bad(
                        "chat_memory_max_gb must be a whole number of GB from 0 to 1024, 0 for off",
                    ));
                }
            }
            "memory_warn_free_gb" | "memory_block_free_gb" => {
                if !item
                    .as_f64()
                    .is_some_and(|n| (0.0..=512.0).contains(&n) && (n * 2.0).fract() == 0.0)
                {
                    return Err(api::bad(format!(
                        "{key} must be a number of GB from 0 to 512 (halves allowed), 0 for off"
                    )));
                }
            }
            _ => continue,
        }
        merge(&mut value[&key], &item);
    }
    if default_changed {
        let id = value["default_provider"].as_str().unwrap();
        if value["providers"].get(id).is_none() {
            return Err(api::bad(format!(
                "default_provider \"{id}\" not found in providers"
            )));
        }
    }
    Ok(())
}
async fn update(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> api::Reply {
    let mut parsed = crate::body::parse_or_failure(&body, axum::http::StatusCode::BAD_REQUEST)?;
    // An array, a number or a string holds none of the keys the handler reads: no change.
    if !parsed.is_object() && !parsed.is_null() {
        parsed = json!({});
    }
    let changes: serde_json::Map<String, Value> = serde_json::from_value(parsed).map_err(|e| api::bad(format!("{e}")))?;
    let had_ppm_tools = changes.contains_key("ppm_tools");
    let events = s.clone();
    let reply = api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut value=config(&tx)?;
        apply_changes(&s.home,&mut value,changes)?;
        tx.execute("INSERT INTO settings(key,value) VALUES('ai',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[value.to_string()])?;
        tx.commit()?;
        if had_ppm_tools && crate::bootstrap::choices::settle_decided_in_settings(db)? {
            let _=s.events.send(json!({"type":"feature-intros:changed","change":"settings"}).to_string());
        }
        Ok(api::ok(public(value)))
    }).await?;
    crate::basic::settings_store::announce(&events, &headers, "ai");
    Ok(reply)
}
pub(crate) fn available() -> Value {
    available_with(
        is_claude_available(),
        crate::cursor::is_available(),
        crate::antigravity::connection::is_available(None),
        is_codex_available(),
    )
}

fn available_with(
    has_claude: bool,
    has_cursor: bool,
    has_antigravity: bool,
    has_codex: bool,
) -> Value {
    let mut rows = vec![];
    // Match TS `bootstrapProviders` registration order: claude, cursor, antigravity, codex.
    if has_claude {
        rows.push(json!({"id":"claude","name":"Claude","supportsDesignInstructions":true,"supportsAssistantSessions":true}));
    }
    if has_cursor {
        rows.push(json!({"id":"cursor","name":"Cursor","supportsDesignInstructions":false,"supportsAssistantSessions":false}));
    }
    if has_antigravity {
        rows.push(json!({"id":"antigravity","name":"Antigravity","supportsDesignInstructions":false,"supportsAssistantSessions":false}));
    }
    if has_codex {
        rows.push(json!({"id":"codex","name":"Codex","supportsDesignInstructions":true,"supportsAssistantSessions":true}));
    }
    json!(rows)
}
async fn providers(State(s): State<Server>, Path(project): Path<String>) -> api::Reply {
    let home = s.home.clone();
    api::db(s, move |db| api::chat_project_path(db, &home, &project)).await?;
    Ok(api::ok(available()))
}
async fn prepare(State(s): State<Server>, Path(name): Path<String>, body: Bytes) -> api::Reply {
    let input: Value = serde_json::from_slice(&body).unwrap_or_default();
    let home = s.home.clone();
    let check_name = name.clone();
    api::db(s.clone(), move |db| api::chat_project_path(db, &home, &check_name)).await?;
    let ai = api::db(s.clone(), config_for_prepare).await?;
    let mut settings = json!({"default_provider":ai["default_provider"],"new_chat_provider_mode":ai["new_chat_provider_mode"],"providers":{}});
    for (id, provider) in ai["providers"].as_object().into_iter().flatten() {
        let mut row = json!({});
        for k in ["permission_mode", "model", "effort"] {
            if let Some(v) = provider.get(k) {
                row[k] = v.clone();
            }
        }
        settings["providers"][id] = row;
    }
    let mode_project = name.clone();
    if let Some(mode) = api::db(s.clone(), move |db| {
        Ok(super::permission_mode::project_default_mode(db, &mode_project))
    })
    .await?
    {
        settings["project_permission_mode"] = json!(mode);
    }
    let focused = input["focusedProvider"].as_str().filter(|v| {
        !v.is_empty() && *v != "default" && ai["new_chat_provider_mode"] == "follow-focus"
    });
    let resolved = focused
        .or(ai["default_provider"].as_str())
        .unwrap_or("claude");
    let provider = input["providerId"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or(resolved);
    let providers = available();
    if !providers
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["id"] == provider)
    {
        return Err(api::bad(format!("Provider \"{provider}\" not found")));
    }
    let tags_data = if name == crate::assistant::sessions::PROJECT {
        json!({"tags":[],"counts":{},"defaultTagId":null})
    } else {
        api::tags(State(s.clone()), Path(name.clone())).await?.0["data"].clone()
    };
    // The asking tab's own draft (`__new__:<tabId>`).
    let draft_id = super::drafts::new_chat_draft_id(input["tabId"].as_str());
    let draft = super::drafts::load(State(s.clone()), Path((name.clone(), draft_id))).await?;
    let q = HashMap::from([("providerId".into(), provider.to_owned())]);
    let picked=if input["skipPick"]==true{json!("skipped")}else{crate::accounts::pick_account(s.clone(),provider).await?};
    let slash = tokio::time::timeout(
        Duration::from_millis(400),
        super::slash::list(State(s), Path(name), Query(q)),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .map(|r| r.0["data"].clone());
    Ok(api::ok(
        json!({"settings":settings,"providers":providers,"providerId":provider,"resolvedProviderId":resolved,
        "pickedAccount":picked,"usage":null,
        "draft":draft.0["data"],"tags":tags_data,"slash":slash}),
    ))
}
fn config_for_prepare(db: &mut rusqlite::Connection) -> Result<Value, api::Failure> {
    config(db)
}

#[cfg(test)]
mod tests {
    #[test]
    fn codex_media_settings_reject_invalid_limits_and_unpinned_channels() {
        let mut value = json!({});
        let patch = json!({"codex_cli_version":"0.177.4","codex_media_enabled":true,"codex_media_frame_cap":40});
        super::apply_changes(std::path::Path::new("/nonexistent-ppm"), &mut value, patch.as_object().unwrap().clone()).unwrap();
        assert_eq!(value, patch);
        for bad in [json!({"codex_cli_version":"latest"}), json!({"codex_media_enabled":"yes"}),
            json!({"codex_media_frame_cap":0}), json!({"codex_media_frame_cap":121}), json!({"codex_media_frame_cap":1.5})] {
            assert!(super::apply_changes(std::path::Path::new("/nonexistent-ppm"), &mut value.clone(), bad.as_object().unwrap().clone()).is_err());
        }
        super::apply_changes(std::path::Path::new("/nonexistent-ppm"), &mut value, json!({"codex_cli_version":"path"}).as_object().unwrap().clone()).unwrap();
        assert_eq!(value["codex_cli_version"], "path");
    }
    #[test]
    fn codex_cli_choice_is_removed_by_null_or_default() {
        for reset in [json!(null), json!("default")] {
            let mut value = json!({"codex_cli_version":"path","codex_media_frame_cap":20});
            super::apply_changes(std::path::Path::new("/nonexistent-ppm"), &mut value, json!({"codex_cli_version": reset}).as_object().unwrap().clone()).unwrap();
            assert_eq!(value, json!({"codex_media_frame_cap":20}));
        }
    }
    /// Settings' "default" reaches the server as `null`: the stored choice is gone, in the row and in what is read back.
    #[tokio::test]
    async fn put_settings_ai_saves_the_default_codex_cli_as_no_choice() {
        use axum::{body::Body, http::{Request, StatusCode}};
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let app = routes().with_state(server.clone());
        let put = |body: &str| app.clone().oneshot(Request::put("/api/settings/ai").body(Body::from(body.to_owned())).unwrap());
        for reset in [r#"{"codex_cli_version":null}"#, r#"{"codex_cli_version":"default"}"#] {
            for (body, expected) in [(r#"{"codex_cli_version":"path"}"#, Some("path")), (reset, None)] {
                assert_eq!(put(body).await.unwrap().status(), StatusCode::OK, "{body}");
                let ai = crate::codex::managed::settings(&server).await.unwrap();
                assert_eq!(ai.get("codex_cli_version").and_then(Value::as_str), expected, "{body}: {ai}");
            }
        }
    }
    /// The pair-limit maps are stored whole: a number is added or changed, `null` drops it, a bad one refuses the save.
    #[test]
    fn session_collab_pair_limits_are_checked_and_stored_whole() {
        let mut value = json!({"session_collab":{"maxAutoMessagesPerPair":20,"projectPairLimits":{"web":5,"api":7}}});
        let patch = |v: Value| v.as_object().unwrap().clone();
        super::apply_changes(std::path::Path::new("/nonexistent-ppm"), &mut value, patch(json!({"session_collab":{"pairLimitOn":false,"projectPairLimits":{"web":null,"new":3},"pairLimits":{"b|a":0}}}))).unwrap();
        assert_eq!(value["session_collab"]["pairLimitOn"], json!(false));
        assert_eq!(value["session_collab"]["projectPairLimits"], json!({"api":7,"new":3}));
        assert_eq!(value["session_collab"]["pairLimits"], json!({"a|b":0}));
        assert_eq!(value["session_collab"]["maxAutoMessagesPerPair"], json!(20));
        for bad in [json!({"pairLimitOn":"no"}), json!({"pairLimits":{"solo":1}}), json!({"projectPairLimits":{"web":"9"}})] {
            assert!(super::apply_changes(std::path::Path::new("/nonexistent-ppm"), &mut value.clone(), patch(json!({"session_collab": bad.clone()}))).is_err(), "{bad}");
        }
    }

    use super::*;

    fn model_patch(home: &std::path::Path, model: &str) -> Result<(), api::Failure> {
        validate_provider(home, "claude", &json!({"model": model}), &json!({}))
    }

    /// Settings accepts the 5.6 models, a model the CLI reported (once a chat has started), and keeps accepting it after
    /// a later answer that lacks it; anything else is still refused, with the list in the message.
    #[test]
    fn a_saved_claude_model_is_checked_against_the_table_and_what_the_cli_reported() {
        let home = tempfile::tempdir().unwrap();
        let p = home.path();
        for ok in ["claude-opus-5-6", "claude-sonnet-5-6", "claude-opus-5-5"] {
            assert!(model_patch(p, ok).is_ok(), "{ok}");
        }
        assert!(model_patch(p, "claude-opus-5-7").is_err(), "unknown until the CLI names it");
        super::super::claude_models::remember(p, &json!([{"value": "claude-opus-5-7"}]));
        assert!(model_patch(p, "claude-opus-5-7").is_ok());
        super::super::claude_models::remember(p, &json!([{"value": "claude-sonnet-5-7"}]));
        assert!(model_patch(p, "claude-opus-5-7").is_ok(), "a later list without it does not take it back");
        assert!(model_patch(p, "claude-nope").is_err() && model_patch(p, "").is_err());
    }

    #[test]
    fn a_default_provider_with_no_entry_gets_one_in_smart_and_bootstrap_entries_stay_bypass() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        let put = |ai: Value| {
            db.execute("INSERT INTO settings(key,value) VALUES('ai',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [ai.to_string()]).unwrap();
        };
        let stored = || -> Value {
            serde_json::from_str(&db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get::<_, String>(0)).unwrap()).unwrap()
        };
        // Nothing saved: nothing to repair, nothing written.
        repair_default_provider(&db).unwrap();
        assert!(db.query_row("SELECT 1 FROM settings WHERE key='ai'", [], |_| Ok(())).optional().unwrap().is_none());

        put(json!({"default_provider": "codex"}));
        repair_default_provider(&db).unwrap();
        assert_eq!(stored()["providers"]["codex"], json!({"type": "cli", "cli_command": "codex", "permission_mode": "acceptEdits"}));
        // Codex's registration entry then finds it and leaves it.
        let mut conn = crate::storage::open(tmp.path()).unwrap();
        assert!(!crate::basic::settings_ai::ensure_codex_config_entry_db(&mut conn, false, false).unwrap());
        assert_eq!(config_with_availability(&db, false, false, true).unwrap()["providers"]["codex"]["permission_mode"], "acceptEdits");

        put(json!({"default_provider": "antigravity", "providers": {"cursor": {"type": "cli"}}}));
        repair_default_provider(&db).unwrap();
        assert_eq!(stored()["providers"]["antigravity"]["permission_mode"], "acceptEdits");
        assert_eq!(stored()["providers"]["antigravity"]["cli_command"], "agy");
        assert_eq!(stored()["providers"]["cursor"], json!({"type": "cli"}));

        // An unknown, unconfigured default goes back to Claude; a configured custom one stays.
        put(json!({"default_provider": "mystery"}));
        repair_default_provider(&db).unwrap();
        assert_eq!(stored(), json!({"default_provider": "claude"}));
        put(json!({"default_provider": "mine", "providers": {"mine": {"type": "cli"}}}));
        repair_default_provider(&db).unwrap();
        assert_eq!(stored()["default_provider"], "mine");

        // Detected CLIs with no entry still read as Bypass, as TS `bootstrapProviders` writes them.
        put(json!({}));
        let read = config_with_availability(&db, true, true, true).unwrap();
        assert_eq!(read["providers"]["claude"]["permission_mode"], "acceptEdits");
        for id in ["cursor", "antigravity", "codex"] {
            assert_eq!(read["providers"][id]["permission_mode"], "bypassPermissions", "{id}");
        }
    }

    #[test]
    fn available_orders_providers_like_ts_bootstrap_and_config_auto_populates_detected_clis() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();

        // Provider order matches TS bootstrapProviders: claude, cursor, antigravity, codex.
        let list = available_with(true, false, true, true);
        let ids: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["claude", "antigravity", "codex"]);

        let all = available_with(true, true, true, true);
        let all_ids: Vec<&str> = all
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(all_ids, vec!["claude", "cursor", "antigravity", "codex"]);

        // Auto-populated /api/settings/ai entries match TS keys and order.
        let cfg = config_with_availability(&db, false, true, true).unwrap();
        let keys: Vec<&str> = cfg["providers"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, vec!["claude", "antigravity", "codex"]);
        assert_eq!(
            cfg["providers"]["antigravity"],
            json!({"type": "cli", "cli_command": "agy", "permission_mode": "bypassPermissions"})
        );
        assert_eq!(
            cfg["providers"]["codex"],
            json!({"type": "cli", "cli_command": "codex", "permission_mode": "bypassPermissions"})
        );

        // Saved provider settings are preserved rather than overwritten by auto-populate.
        db.execute(
            "INSERT INTO settings(key,value) VALUES('ai',?)",
            [json!({"providers":{"codex":{"type":"cli","cli_command":"codex","permission_mode":"default"}}}).to_string()],
        )
        .unwrap();
        let saved = config_with_availability(&db, false, true, true).unwrap();
        assert_eq!(saved["providers"]["codex"]["permission_mode"], "default");
        assert_eq!(saved["providers"]["antigravity"]["cli_command"], "agy");

        // Fake executables on a scratch PATH directory are detected accurately.
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(bin_dir.join("claude"), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(bin_dir.join("codex"), "#!/bin/sh\nexit 0\n").unwrap();
        let joined = std::env::join_paths([&bin_dir]).unwrap();
        assert!(is_cli_on_path("claude", "PPM_RS_NONEXISTENT_TEST_ENV", &joined));
        assert!(is_cli_on_path("codex", "PPM_RS_NONEXISTENT_TEST_ENV", &joined));
        assert!(!is_cli_on_path("cursor-agent", "PPM_RS_NONEXISTENT_TEST_ENV", &joined));
    }

    #[test]
    fn cli_discovery_resolves_pathext_on_windows_and_exact_on_unix() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("winbin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(bin_dir.join("claude.exe"), b"mz").unwrap();
        std::fs::write(bin_dir.join("codex.cmd"), b"@echo off\r\n").unwrap();
        std::fs::create_dir_all(bin_dir.join("ghost.exe")).unwrap();
        let joined = std::env::join_paths([&bin_dir]).unwrap();

        // Windows resolves bare names via PATHEXT (both explicit and default).
        assert!(is_cli_on_path_for(
            std::ffi::OsStr::new("claude"),
            &joined,
            true,
            Some(".COM;.EXE;.BAT;.CMD")
        ));
        assert!(is_cli_on_path_for(
            std::ffi::OsStr::new("codex"),
            &joined,
            true,
            None
        ));
        assert!(is_cli_on_path_for(
            std::ffi::OsStr::new("claude.exe"),
            &joined,
            true,
            Some(".COM;.EXE;.BAT;.CMD")
        ));
        // Absolute path without extension resolves via PATHEXT on Windows.
        let abs_no_ext = bin_dir.join("claude");
        assert!(is_cli_on_path_for(
            abs_no_ext.as_os_str(),
            std::ffi::OsStr::new(""),
            true,
            Some(".COM;.EXE;.BAT;.CMD")
        ));
        // Directories with matching PATHEXT names are rejected.
        assert!(!is_cli_on_path_for(
            std::ffi::OsStr::new("ghost"),
            &joined,
            true,
            Some(".COM;.EXE;.BAT;.CMD")
        ));
        // Unix keeps exact filename matching (no PATHEXT expansion).
        assert!(!is_cli_on_path_for(
            std::ffi::OsStr::new("claude"),
            &joined,
            false,
            Some(".COM;.EXE;.BAT;.CMD")
        ));
        assert!(!is_cli_on_path_for(
            std::ffi::OsStr::new("codex"),
            &joined,
            false,
            Some(".COM;.EXE;.BAT;.CMD")
        ));
    }

    /// Keys an older build wrote for the queue (`heavy_jobs_max`, `heavy_gate_enabled`; any chat could write them then)
    /// are never read, so a machine that kept them queues one heavy job at a time. A save neither reads nor writes them,
    /// and fills in no default for the new keys; the new switch and limit are saved and checked.
    #[tokio::test]
    async fn keys_an_older_build_wrote_for_the_heavy_queue_are_not_read_or_written() {
        use axum::{body::Body, http::{Request, StatusCode}};
        use tower::ServiceExt;
        use crate::memory_guard::heavy_queue::{heavy_max_parallel_from_ai, heavy_queue_enabled_from_ai};

        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let app = routes().with_state(server.clone());
        let stored = || {
            api::db(server.clone(), |db| {
                Ok(db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get::<_, String>(0))?)
            })
        };
        api::db(server.clone(), |db| {
            db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)", [r#"{"heavy_jobs_max":0,"heavy_gate_enabled":false}"#])?;
            Ok(())
        })
        .await
        .unwrap();
        let put = |body: &str| app.clone().oneshot(Request::put("/api/settings/ai").body(Body::from(body.to_owned())).unwrap());
        assert_eq!(put(r#"{"feature_hints":false}"#).await.unwrap().status(), StatusCode::OK);
        let ai: Value = serde_json::from_str(&stored().await.unwrap()).unwrap();
        assert_eq!(ai["feature_hints"], false);
        assert!(heavy_queue_enabled_from_ai(&ai), "the old switch key does not turn the queue off: {ai}");
        assert_eq!(heavy_max_parallel_from_ai(&ai), 1, "the old limit key does not lift the limit: {ai}");
        assert!(ai.get("heavy_max_parallel").is_none() && ai.get("heavy_queue_enabled").is_none(), "nothing filled in: {ai}");

        // The new switch and limit are saved and checked; old names in a request are not written.
        let saved = r#"{"heavy_queue_enabled":true,"heavy_max_parallel":0,"heavy_jobs_max":7,"heavy_gate_enabled":true}"#;
        assert_eq!(put(saved).await.unwrap().status(), StatusCode::OK);
        let ai: Value = serde_json::from_str(&stored().await.unwrap()).unwrap();
        assert_eq!((&ai["heavy_queue_enabled"], &ai["heavy_max_parallel"]), (&json!(true), &json!(0)));
        assert_eq!((&ai["heavy_jobs_max"], &ai["heavy_gate_enabled"]), (&json!(0), &json!(false)), "old names left as they were: {ai}");
        assert_eq!(heavy_max_parallel_from_ai(&ai), 0);
        for bad in [r#"{"heavy_queue_enabled":"off"}"#, r#"{"heavy_max_parallel":9}"#, r#"{"heavy_max_parallel":-1}"#] {
            assert_eq!(put(bad).await.unwrap().status(), StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    #[tokio::test]
    async fn put_settings_ai_broadcasts_client_id_from_header() {
        use axum::{body::Body, http::{Request, StatusCode}};
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let app = routes().with_state(server.clone());
        let mut rx = server.events.subscribe();

        let put = |headers: &[(&str, &str)], body: &str| {
            let mut req = Request::put("/api/settings/ai");
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            app.clone().oneshot(req.body(Body::from(body.to_owned())).unwrap())
        };

        let next_settings_changed = |rx: &mut tokio::sync::broadcast::Receiver<String>| -> Value {
            let raw = rx.try_recv().expect("expected settings:changed event");
            let v: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(v["type"], "settings:changed");
            assert_eq!(v["section"], "ai");
            assert!(rx.try_recv().is_err(), "unexpected extra event");
            v
        };

        // Carrying a valid x-ppm-settings-client header includes clientId.
        let client_id = "550e8400-e29b-41d4-a716-446655440000";
        let resp = put(&[("x-ppm-settings-client", client_id)], r#"{"share_provider_context":false}"#).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ev = next_settings_changed(&mut rx);
        assert_eq!(ev["clientId"], client_id);

        // Without the header, clientId is omitted (matching TS).
        let resp = put(&[], r#"{"share_provider_context":true}"#).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ev = next_settings_changed(&mut rx);
        assert!(ev.get("clientId").is_none());

        // Malformed or duplicate headers omit clientId.
        for bad in ["short", "../../not an id", "bad_underscore"] {
            let resp = put(&[("x-ppm-settings-client", bad)], r#"{"share_provider_context":false}"#).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let ev = next_settings_changed(&mut rx);
            assert!(ev.get("clientId").is_none(), "header {bad:?} should be ignored");
        }
        let resp = put(
            &[("x-ppm-settings-client", "page-1234-abcd"), ("x-ppm-settings-client", "page-5678-efgh")],
            r#"{"share_provider_context":true}"#,
        ).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ev = next_settings_changed(&mut rx);
        assert!(ev.get("clientId").is_none(), "duplicate header should be ignored");

        // A rejected PUT emits nothing, even with a valid client header.
        let resp = put(&[("x-ppm-settings-client", client_id)], r#"{"share_provider_context":"nope"}"#).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert!(rx.try_recv().is_err());
    }
}
