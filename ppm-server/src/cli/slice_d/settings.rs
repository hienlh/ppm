//! Slice (d) Family 1 — settings & preference CLI commands (`b22b8718`):
//! - `ppm theme` (6): `get`, `set`, `list`, `import`, `remove`, `rename`
//! - `ppm ai` (5): `get`, `set`, `providers`, `probe`, `models`
//! - `ppm keybindings` (3): `list`, `set`, `reset`
//! - `ppm proxy` (3): `get`, `set`, `key generate`
//! - `ppm device-name` (1)
//! - `ppm settings` (6): `files get|set`, `query-audit get|set|clear`, `trace set`

use super::{
    ai_chat_refusal_text, coerce_config_value, config_key_has_prefix, encode_uri_component, fail,
    flatten_config, get_nested_value, has_help_flag, js_value_string, pretty_json, print_banner,
    print_banner_unless_json, refuse_in_ai_chat, settings_request, ConfigValueType, C_CYAN, C_DIM,
    C_GREEN, C_RESET, C_YELLOW, DEFAULT_TIMEOUT,
};
use crate::{
    assistant::private_paths::resolve as lexical_resolve,
    basic::{
        appearance::{js_trim, utf16_len},
        settings_config::{is_secret_key, js_number, redact_secret_value},
    },
    cli::client::{in_ai_chat, CliClient, CliContext},
};
use serde_json::{json, Map, Value};
use std::{fs, path::Path, time::Duration};

const LONG_TIMEOUT: Duration = Duration::from_secs(60);

// =========================================================================
// `ppm theme`
// =========================================================================

const BUILTIN_STYLES: &[&str] = &["aurora", "slate", "precision"];
const THEME_MODES: &[&str] = &["light", "dark", "system"];

fn describe_theme(t: &Value) -> String {
    let style = t["style"].as_str().unwrap_or("aurora");
    let mode = t["mode"].as_str().unwrap_or("system");
    let label = if style == "custom" {
        t["customThemeId"].as_str().unwrap_or("custom")
    } else {
        style
    };
    format!("{label} ({mode})")
}

async fn current_theme(client: &mut CliClient) -> Result<Value, String> {
    let res = settings_request(client, "GET", "/theme", None, DEFAULT_TIMEOUT, None).await?;
    Ok(res["theme"].clone())
}

async fn theme_for(client: &mut CliClient, name: &str, mode: &str) -> Result<Value, String> {
    if BUILTIN_STYLES.contains(&name) {
        return Ok(json!({ "style": name, "mode": mode }));
    }
    let imported = settings_request(client, "GET", "/themes", None, DEFAULT_TIMEOUT, None).await?;
    let list = imported.as_array().map(Vec::as_slice).unwrap_or(&[]);
    let lower = name.to_lowercase();
    let found = list
        .iter()
        .find(|t| t["id"].as_str() == Some(name))
        .or_else(|| {
            list.iter()
                .find(|t| t["name"].as_str().is_some_and(|n| n.to_lowercase() == lower))
        });
    let Some(found) = found else {
        return Err(format!(
            "No theme \"{name}\". Built-in: {}; imported: see `ppm theme list`",
            BUILTIN_STYLES.join(", ")
        ));
    };
    let id = found["id"].as_str().unwrap_or("");
    Ok(json!({ "style": "custom", "mode": mode, "customThemeId": id }))
}

fn is_http_url(raw: &str) -> bool {
    raw.len() >= 7
        && (raw[..7].eq_ignore_ascii_case("http://")
            || raw.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")))
}

fn print_theme_help() {
    println!(
        "Usage: ppm theme [options] [command]\n\n\
         Show, pick, import or remove PPM's themes\n\n\
         Options:\n\
         \x20 -h, --help                    display help for command\n\n\
         Commands:\n\
         \x20 get [options]                 Show the theme in use\n\
         \x20 set [options] <theme>         Use a theme: aurora, slate, precision, or an imported theme's id or name\n\
         \x20 list [options]                List the built-in styles and the imported themes\n\
         \x20 import [options] <fileOrUrl>  Import a VS Code color theme from a JSON file, or from a URL (JSON or .vsix)\n\
         \x20 remove <id>                   Delete an imported theme\n\
         \x20 rename <id> <name>            Rename an imported theme\n\
         \x20 help [command]                display help for command"
    );
}

pub(super) async fn cmd_theme(ctx: CliContext, args: &[String]) {
    let Some(sub) = args.first().map(String::as_str) else {
        print_theme_help();
        return;
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" | "help" => print_theme_help(),
        "get" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm theme get [options]\n\n\
                     Show the theme in use\n\n\
                     Options:\n\
                     \x20 --json      Print JSON\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let as_json = parse_json_only(rest);
            print_banner_unless_json(as_json);
            let mut client = CliClient::new(ctx);
            let t = current_theme(&mut client).await.unwrap_or_else(|e| fail(&e));
            if as_json {
                println!("{}", pretty_json(&t));
            } else {
                println!("{}", describe_theme(&t));
            }
        }
        "set" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm theme set [options] <theme>\n\n\
                     Use a theme: aurora, slate, precision, or an imported theme's id or name\n\n\
                     Options:\n\
                     \x20 --mode <mode>  light, dark or system (default: keep the current one)\n\
                     \x20 -h, --help     display help for command"
                );
                return;
            }
            let mut mode_opt: Option<String> = None;
            let mut positionals: Vec<String> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--mode" => {
                        let Some(v) = rest.get(i + 1) else {
                            fail("option '--mode <mode>' argument missing");
                        };
                        mode_opt = Some(v.clone());
                        i += 2;
                    }
                    s if s.starts_with("--mode=") => {
                        mode_opt = Some(s["--mode=".len()..].to_owned());
                        i += 1;
                    }
                    s if s.starts_with('-') && s != "-" => fail(&format!("unknown option '{s}'")),
                    _ => {
                        positionals.push(rest[i].clone());
                        i += 1;
                    }
                }
            }
            let Some(name) = positionals.first() else {
                fail("missing required argument 'theme'");
            };
            if positionals.len() > 1 {
                fail(&format!("too many arguments: '{}'", positionals[1]));
            }
            print_banner();
            if let Some(ref m) = mode_opt {
                if !THEME_MODES.contains(&m.as_str()) {
                    fail(&format!("--mode must be one of: {}", THEME_MODES.join(", ")));
                }
            }
            let mut client = CliClient::new(ctx);
            let mode = match mode_opt {
                Some(m) => m,
                None => current_theme(&mut client)
                    .await
                    .unwrap_or_else(|e| fail(&e))["mode"]
                    .as_str()
                    .unwrap_or("system")
                    .to_owned(),
            };
            let body = theme_for(&mut client, name, &mode)
                .await
                .unwrap_or_else(|e| fail(&e));
            let saved = settings_request(&mut client, "PUT", "/theme", Some(body), DEFAULT_TIMEOUT, None)
                .await
                .unwrap_or_else(|e| fail(&e));
            println!("{C_GREEN}Theme:{C_RESET} {}", describe_theme(&saved["theme"]));
        }
        "list" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm theme list [options]\n\n\
                     List the built-in styles and the imported themes\n\n\
                     Options:\n\
                     \x20 --json      Print JSON\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let as_json = parse_json_only(rest);
            print_banner_unless_json(as_json);
            let mut client = CliClient::new(ctx);
            let imported = settings_request(&mut client, "GET", "/themes", None, DEFAULT_TIMEOUT, None)
                .await
                .unwrap_or_else(|e| fail(&e));
            let list = imported.as_array().map(Vec::as_slice).unwrap_or(&[]);
            if as_json {
                let items: Vec<Value> = list
                    .iter()
                    .map(|t| {
                        json!({
                            "id": t["id"],
                            "name": t["name"],
                            "mode": t["mode"],
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    pretty_json(&json!({
                        "builtin": BUILTIN_STYLES,
                        "imported": items,
                    }))
                );
                return;
            }
            println!(
                "Built-in: {} (each in light, dark or system)",
                BUILTIN_STYLES.join(", ")
            );
            if list.is_empty() {
                println!("{C_DIM}No imported themes.{C_RESET}");
            }
            for t in list {
                println!(
                    "{}  {}  {C_DIM}{}{C_RESET}",
                    t["id"].as_str().unwrap_or(""),
                    t["name"].as_str().unwrap_or(""),
                    t["mode"].as_str().unwrap_or(""),
                );
            }
        }
        "import" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm theme import [options] <fileOrUrl>\n\n\
                     Import a VS Code color theme from a JSON file, or from a URL (JSON or .vsix)\n\n\
                     Options:\n\
                     \x20 --name <name>  Name to show it under\n\
                     \x20 -h, --help     display help for command"
                );
                return;
            }
            let mut name_opt: Option<String> = None;
            let mut positionals: Vec<String> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--name" => {
                        let Some(v) = rest.get(i + 1) else {
                            fail("option '--name <name>' argument missing");
                        };
                        name_opt = Some(v.clone());
                        i += 2;
                    }
                    s if s.starts_with("--name=") => {
                        name_opt = Some(s["--name=".len()..].to_owned());
                        i += 1;
                    }
                    s if s.starts_with('-') && s != "-" => fail(&format!("unknown option '{s}'")),
                    _ => {
                        positionals.push(rest[i].clone());
                        i += 1;
                    }
                }
            }
            let Some(source) = positionals.first() else {
                fail("missing required argument 'fileOrUrl'");
            };
            if positionals.len() > 1 {
                fail(&format!("too many arguments: '{}'", positionals[1]));
            }
            print_banner();
            let url = is_http_url(source);
            let value = if url {
                source.clone()
            } else {
                let abs = lexical_resolve(Path::new(source));
                fs::read_to_string(&abs)
                    .unwrap_or_else(|e| fail(&format!("Failed to read {}: {e}", abs.display())))
            };
            let mut body = json!({
                "source": if url { "url" } else { "upload" },
                "value": value,
            });
            if let Some(n) = name_opt.filter(|s| !s.is_empty()) {
                body["name"] = json!(n);
            }
            let mut client = CliClient::new(ctx);
            let res = settings_request(&mut client, "POST", "/themes", Some(body), LONG_TIMEOUT, None)
                .await
                .unwrap_or_else(|e| fail(&e));
            for t in res["themes"].as_array().into_iter().flatten() {
                println!(
                    "{C_GREEN}Imported:{C_RESET} {}  {} ({})",
                    t["id"].as_str().unwrap_or(""),
                    t["name"].as_str().unwrap_or(""),
                    t["mode"].as_str().unwrap_or(""),
                );
            }
        }
        "remove" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm theme remove <id>\n\n\
                     Delete an imported theme\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let id = exact_one_positional(rest, "id");
            print_banner();
            let mut client = CliClient::new(ctx);
            let sub_path = format!("/themes/{}", encode_uri_component(&id));
            settings_request(&mut client, "DELETE", &sub_path, None, DEFAULT_TIMEOUT, None)
                .await
                .unwrap_or_else(|e| fail(&e));
            println!("{C_GREEN}Removed:{C_RESET} {id}");
        }
        "rename" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm theme rename <id> <name>\n\n\
                     Rename an imported theme\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let [id, name] = exact_two_positionals(rest, "<id> <name>");
            print_banner();
            let mut client = CliClient::new(ctx);
            let sub_path = format!("/themes/{}", encode_uri_component(&id));
            let t = settings_request(
                &mut client,
                "PATCH",
                &sub_path,
                Some(json!({ "name": name })),
                DEFAULT_TIMEOUT,
                None,
            )
            .await
            .unwrap_or_else(|e| fail(&e));
            println!(
                "{C_GREEN}Renamed:{C_RESET} {} → {}",
                t["id"].as_str().unwrap_or(&id),
                t["name"].as_str().unwrap_or(&name),
            );
        }
        other => fail(&format!("unknown command '{other}'")),
    }
}

// =========================================================================
// `ppm ai`
// =========================================================================

const AI_TOP_FIELDS: &[(&str, ConfigValueType)] = &[
    ("default_provider", ConfigValueType::String),
    ("new_chat_provider_mode", ConfigValueType::String),
    ("share_provider_context", ConfigValueType::Boolean),
    ("tab_tools", ConfigValueType::Boolean),
    ("hide_builtin_cron", ConfigValueType::Boolean),
    ("resume_recovery", ConfigValueType::Boolean),
    ("leftover_processes_idle_minutes", ConfigValueType::Number),
    ("memory_warn_free_gb", ConfigValueType::Number),
    ("memory_block_free_gb", ConfigValueType::Number),
    ("idle_cli_release_minutes", ConfigValueType::Number),
];

const AI_PROVIDER_FIELDS: &[(&str, ConfigValueType)] = &[
    ("model", ConfigValueType::String),
    ("effort", ConfigValueType::String),
    ("permission_mode", ConfigValueType::String),
    ("system_prompt", ConfigValueType::String),
    ("max_turns", ConfigValueType::Number),
    ("max_budget_usd", ConfigValueType::Number),
    ("thinking_budget_tokens", ConfigValueType::Number),
    ("agent_teams", ConfigValueType::Boolean),
    ("context_1m", ConfigValueType::Boolean),
    ("inherit_claude_mcp", ConfigValueType::Boolean),
    ("cli_command", ConfigValueType::String),
    ("base_url", ConfigValueType::String),
    ("api_key_env", ConfigValueType::String),
    ("model_context_window", ConfigValueType::Number),
    ("model_auto_compact_token_limit", ConfigValueType::Number),
];

const EXPOSURE_AND_PERSISTENCE_KEYS: &[&str] = &[
    // EXPOSURE_CONFIG_KEYS (`config-write-guard.ts`)
    "auth",
    "host",
    "port",
    "tunnel",
    "share_host",
    "cloud_url",
    "ntfy",
    "assistant",
    "android",
    "ai.providers.*.cli_command",
    "ai.providers.*.base_url",
    "ai.providers.*.api_key_env",
    "ai.providers.*.permission_mode",
    "ai.ppm_tools",
    "ai.tab_tools",
    "web_browser",
    "update_channel",
    // AI_CHAT_PERSISTENCE_KEYS (`ai-setting-write.ts`)
    "ai.providers.*.system_prompt",
    "ai.providers.*.inherit_claude_mcp",
    "ai.session_collab",
];

/// Exact 56 PPM tools from `b22b8718:src/shared/ppm-tools.ts`.
const PPM_TOOLS: &[&str] = &[
    "open_file",
    "open_preview",
    "open_url",
    "open_branch_review",
    "read_terminal",
    "run_in_terminal",
    "search_sessions",
    "list_session_turns",
    "read_session_turns",
    "memory_search",
    "memory_read",
    "memory_write",
    "memory_forget",
    "journal_append",
    "journal_read",
    "journal_write_section",
    "work_stats",
    "db_query",
    "open_query",
    "db_execute",
    "create_session",
    "send_to_session",
    "session_status",
    "design_screenshot",
    "session_schedule_create",
    "session_schedule_list",
    "session_schedule_delete",
    "session_schedule_set_enabled",
    "session_schedule_propose_script",
    "session_schedule_claim",
    "vault_list",
    "vault_read",
    "vault_propose",
    "ppm_task_list",
    "ppm_task_get",
    "ppm_task_project",
    "ppm_task_create",
    "ppm_task_update",
    "ppm_task_close",
    "ppm_task_reorder",
    "ppm_task_undo",
    "ppm_task_project_update",
    "ppm_task_notify_manager",
    "report_withdraw",
    "session_set_mode",
    "memory_wait",
    "spec_status",
    "spec_create",
    "spec_submit",
    "spec_open_design",
    "task_start",
    "task_done",
    "task_red",
    "task_green",
    "suite_check",
    "spec_run_sessions",
];

pub(crate) fn ai_key(raw: &str) -> &str {
    raw.strip_prefix("ai.").unwrap_or(raw)
}

pub(crate) fn ai_setting_refusal(raw_key: &str, ai_chat: bool) -> Option<String> {
    let key = ai_key(raw_key);
    let full = format!("ai.{key}");
    if is_secret_key(&full) {
        return Some(format!(
            "\"{full}\" is a secret and is never set on a command line: set it in PPM's Settings → AI Provider."
        ));
    }
    if ai_chat
        && EXPOSURE_AND_PERSISTENCE_KEYS
            .iter()
            .any(|p| config_key_has_prefix(&full, p))
    {
        let where_str = if key.starts_with("providers.") {
            "Settings → AI Provider"
        } else {
            "Settings → Tools"
        };
        return Some(ai_chat_refusal_text(&format!("\"{full}\""), where_str));
    }
    None
}

pub(crate) fn plan_ai_setting_write(
    raw_key: &str,
    raw: &str,
    current: &Value,
    ai_chat: bool,
) -> Result<(Value, Value), String> {
    if let Some(refusal) = ai_setting_refusal(raw_key, ai_chat) {
        return Err(refusal);
    }
    let key = ai_key(raw_key);
    let full = format!("ai.{key}");
    let parts: Vec<&str> = key.split('.').collect();
    let typed = |declared: Option<ConfigValueType>| -> Result<Value, String> {
        coerce_config_value(get_nested_value(current, key), raw, declared)
            .map_err(|e| format!("\"{full}\" {e}"))
    };

    if parts.len() == 1 {
        if let Some(&(_, ty)) = AI_TOP_FIELDS.iter().find(|(k, _)| *k == key) {
            let v = typed(Some(ty))?;
            return Ok((json!({ key: v.clone() }), v));
        }
    }
    if parts.len() == 2 && parts[0] == "ppm_tools" {
        let tool = parts[1];
        if !PPM_TOOLS.contains(&tool) {
            return Err(format!("\"{tool}\" is not one of PPM's tools"));
        }
        let v = typed(Some(ConfigValueType::Boolean))?;
        return Ok((json!({ "ppm_tools": { tool: v.clone() } }), v));
    }
    if parts.len() == 2 && parts[0] == "session_collab" {
        let field = parts[1];
        let v = typed(None)?;
        return Ok((json!({ "session_collab": { field: v.clone() } }), v));
    }
    if parts.len() == 3 && parts[0] == "providers" {
        let (id, field) = (parts[1], parts[2]);
        let providers = current["providers"].as_object();
        if !providers.is_some_and(|p| p.contains_key(id)) {
            let configured: Vec<&str> = providers
                .map(|p| p.keys().map(String::as_str).collect())
                .unwrap_or_default();
            return Err(format!(
                "No provider \"{id}\" (configured: {})",
                configured.join(", ")
            ));
        }
        let Some(&(_, ty)) = AI_PROVIDER_FIELDS.iter().find(|(k, _)| *k == field) else {
            let allowed: Vec<&str> = AI_PROVIDER_FIELDS.iter().map(|(k, _)| *k).collect();
            return Err(format!(
                "\"{field}\" is not a provider setting ({})",
                allowed.join(", ")
            ));
        };
        let v = typed(Some(ty))?;
        return Ok((json!({ "providers": { id: { field: v.clone() } } }), v));
    }
    Err(format!(
        "\"{full}\" is not an AI setting `ppm ai set` changes. See `ppm ai get` for the keys."
    ))
}

async fn ai_settings(client: &mut CliClient) -> Result<Value, String> {
    let raw = settings_request(client, "GET", "/ai", None, DEFAULT_TIMEOUT, None).await?;
    Ok(redact_secret_value("ai", &raw))
}

fn print_probe_status(s: &Value) {
    let id = s["id"].as_str().unwrap_or("");
    let registered = s["registered"] == true;
    let state = if registered {
        format!("{C_GREEN}available{C_RESET}")
    } else {
        format!("{C_YELLOW}unavailable{C_RESET}")
    };
    let reason = s["reason"]
        .as_str()
        .filter(|r| !r.is_empty())
        .map(|r| format!("  {C_DIM}{r}{C_RESET}"))
        .unwrap_or_default();
    let next = s["nextProbeAt"]
        .as_str()
        .filter(|n| !n.is_empty())
        .map(|n| format!("  {C_DIM}(next try {n}){C_RESET}"))
        .unwrap_or_default();
    println!("{id:<8} {state}{reason}{next}");
}

fn print_ai_help() {
    println!(
        "Usage: ppm ai [options] [command]\n\n\
         Show or change the AI provider settings\n\n\
         Options:\n\
         \x20 -h, --help                 display help for command\n\n\
         Commands:\n\
         \x20 get [options] [key]        Show the AI settings, or one of them (e.g. default_provider, providers.claude.model); secrets are never shown\n\
         \x20 set <key> <value>          Change one AI setting (e.g. default_provider codex, providers.claude.effort high, ppm_tools.open_url false)\n\
         \x20 providers [options]        Which providers chat can use now, and why one cannot\n\
         \x20 probe <provider>           Check a provider again now, ahead of its next scheduled try\n\
         \x20 models [options] <provider>  List the models a provider offers\n\
         \x20 help [command]             display help for command"
    );
}

pub(super) async fn cmd_ai(ctx: CliContext, args: &[String]) {
    let Some(sub) = args.first().map(String::as_str) else {
        print_ai_help();
        return;
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" | "help" => print_ai_help(),
        "get" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm ai get [options] [key]\n\n\
                     Show the AI settings, or one of them (e.g. default_provider, providers.claude.model); secrets are never shown\n\n\
                     Options:\n\
                     \x20 --json      Print JSON\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let mut as_json = false;
            let mut positionals: Vec<String> = Vec::new();
            for tok in rest {
                match tok.as_str() {
                    "--json" => as_json = true,
                    s if s.starts_with('-') && s != "-" => fail(&format!("unknown option '{s}'")),
                    _ => positionals.push(tok.clone()),
                }
            }
            if positionals.len() > 1 {
                fail(&format!("too many arguments: '{}'", positionals[1]));
            }
            print_banner_unless_json(as_json);
            let mut client = CliClient::new(ctx);
            let settings = ai_settings(&mut client).await.unwrap_or_else(|e| fail(&e));
            if let Some(raw_key) = positionals.first() {
                let flat = flatten_config(&settings);
                let k = ai_key(raw_key);
                let value = match flat.get(k).filter(|v| !v.is_null()) {
                    Some(v) => v.clone(),
                    None => {
                        let prefix = format!("{k}.");
                        let sub_map: Map<String, Value> = flat
                            .into_iter()
                            .filter(|(p, _)| p.starts_with(&prefix))
                            .collect();
                        if sub_map.is_empty() {
                            fail(&format!("No AI setting \"{k}\""));
                        }
                        Value::Object(sub_map)
                    }
                };
                if as_json || value.is_object() {
                    println!("{}", pretty_json(&value));
                } else {
                    println!("{k} = {}", js_value_string(&value));
                }
                return;
            }
            if as_json {
                println!("{}", pretty_json(&settings));
                return;
            }
            let mut entries: Vec<(String, Value)> = flatten_config(&settings).into_iter().collect();
            entries.sort_by(|(a, _), (b, _)| {
                a.to_ascii_lowercase()
                    .cmp(&b.to_ascii_lowercase())
                    .then_with(|| a.cmp(b))
            });
            for (k, v) in entries {
                let formatted = if v.is_array() {
                    serde_json::to_string(&v).unwrap_or_else(|_| v.to_string())
                } else {
                    js_value_string(&v)
                };
                println!("{C_CYAN}{k}{C_RESET} = {formatted}");
            }
        }
        "set" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm ai set <key> <value>\n\n\
                     Change one AI setting (e.g. default_provider codex, providers.claude.effort high, ppm_tools.open_url false)\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let [key, value] = exact_two_positionals(rest, "<key> <value>");
            print_banner();
            let ai_chat = in_ai_chat();
            if let Some(refusal) = ai_setting_refusal(&key, ai_chat) {
                fail(&refusal);
            }
            let mut client = CliClient::new(ctx);
            let current = ai_settings(&mut client).await.unwrap_or_else(|e| fail(&e));
            let (body, typed_val) = plan_ai_setting_write(&key, &value, &current, ai_chat)
                .unwrap_or_else(|e| fail(&e));
            settings_request(&mut client, "PUT", "/ai", Some(body), DEFAULT_TIMEOUT, None)
                .await
                .unwrap_or_else(|e| fail(&e));
            println!(
                "{C_GREEN}Updated:{C_RESET} ai.{} = {}",
                ai_key(&key),
                js_value_string(&typed_val)
            );
        }
        "providers" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm ai providers [options]\n\n\
                     Which providers chat can use now, and why one cannot\n\n\
                     Options:\n\
                     \x20 --json      Print JSON\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let as_json = parse_json_only(rest);
            print_banner_unless_json(as_json);
            let mut client = CliClient::new(ctx);
            let statuses = settings_request(
                &mut client,
                "GET",
                "/ai/providers/status",
                None,
                DEFAULT_TIMEOUT,
                None,
            )
            .await
            .unwrap_or_else(|e| fail(&e));
            if as_json {
                println!("{}", pretty_json(&statuses));
            } else {
                let list = statuses.as_array().map(Vec::as_slice).unwrap_or(&[]);
                if list.is_empty() {
                    println!("{C_DIM}No provider is probed; Claude is always available.{C_RESET}");
                } else {
                    for s in list {
                        print_probe_status(s);
                    }
                }
            }
        }
        "probe" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm ai probe <provider>\n\n\
                     Check a provider again now, ahead of its next scheduled try\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let id = exact_one_positional(rest, "provider");
            print_banner();
            let mut client = CliClient::new(ctx);
            let sub_path = format!("/ai/providers/{}/probe", encode_uri_component(&id));
            let res = settings_request(
                &mut client,
                "POST",
                &sub_path,
                Some(json!({})),
                LONG_TIMEOUT,
                None,
            )
            .await
            .unwrap_or_else(|e| fail(&e));
            print_probe_status(&res);
        }
        "models" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm ai models [options] <provider>\n\n\
                     List the models a provider offers\n\n\
                     Options:\n\
                     \x20 --json      Print JSON\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let mut as_json = false;
            let mut positionals: Vec<String> = Vec::new();
            for tok in rest {
                match tok.as_str() {
                    "--json" => as_json = true,
                    s if s.starts_with('-') && s != "-" => fail(&format!("unknown option '{s}'")),
                    _ => positionals.push(tok.clone()),
                }
            }
            let Some(id) = positionals.first() else {
                fail("missing required argument 'provider'");
            };
            if positionals.len() > 1 {
                fail(&format!("too many arguments: '{}'", positionals[1]));
            }
            print_banner_unless_json(as_json);
            let mut client = CliClient::new(ctx);
            let sub_path = format!("/ai/providers/{}/models", encode_uri_component(id));
            let models = settings_request(&mut client, "GET", &sub_path, None, LONG_TIMEOUT, None)
                .await
                .unwrap_or_else(|e| fail(&e));
            if as_json {
                println!("{}", pretty_json(&models));
            } else {
                for m in models.as_array().into_iter().flatten() {
                    println!(
                        "{}  {C_DIM}{}{C_RESET}",
                        m["value"].as_str().unwrap_or(""),
                        m["label"].as_str().unwrap_or(""),
                    );
                }
            }
        }
        other => fail(&format!("unknown command '{other}'")),
    }
}

// =========================================================================
// `ppm keybindings`
// =========================================================================

fn is_valid_command_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn print_keybindings_help() {
    println!(
        "Usage: ppm keybindings [options] [command]\n\n\
         List or change PPM's keyboard shortcuts\n\n\
         Options:\n\
         \x20 -h, --help          display help for command\n\n\
         Commands:\n\
         \x20 list [options]      List the shortcuts changed from their defaults\n\
         \x20 set <command> <keys>  Bind a command to keys, e.g. open-chat Mod+Shift+L (Mod is Ctrl, or Cmd on a Mac)\n\
         \x20 reset [command]     Put one shortcut, or every one, back to its default\n\
         \x20 help [command]      display help for command"
    );
}

pub(super) async fn cmd_keybindings(ctx: CliContext, args: &[String]) {
    const WHERE: &str = "Settings → Keyboard Shortcuts";
    let Some(sub) = args.first().map(String::as_str) else {
        print_keybindings_help();
        return;
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" | "help" => print_keybindings_help(),
        "list" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm keybindings list [options]\n\n\
                     List the shortcuts changed from their defaults\n\n\
                     Options:\n\
                     \x20 --json      Print JSON\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let as_json = parse_json_only(rest);
            print_banner_unless_json(as_json);
            let mut client = CliClient::new(ctx);
            let overrides = settings_request(&mut client, "GET", "/keybindings", None, DEFAULT_TIMEOUT, None)
                .await
                .unwrap_or_else(|e| fail(&e));
            if as_json {
                println!("{}", pretty_json(&overrides));
            } else {
                let Some(map) = overrides.as_object() else {
                    println!("{C_DIM}Every shortcut is at its default.{C_RESET}");
                    return;
                };
                if map.is_empty() {
                    println!("{C_DIM}Every shortcut is at its default.{C_RESET}");
                } else {
                    for (id, keys) in map {
                        println!("{id}  {}", js_value_string(keys));
                    }
                }
            }
        }
        "set" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm keybindings set <command> <keys>\n\n\
                     Bind a command to keys, e.g. open-chat Mod+Shift+L (Mod is Ctrl, or Cmd on a Mac)\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let [command, keys] = exact_two_positionals(rest, "<command> <keys>");
            print_banner();
            refuse_in_ai_chat("A keyboard shortcut", WHERE);
            if !is_valid_command_id(&command) {
                fail(&format!(
                    "\"{command}\" is not a command id (e.g. open-chat, toggle-sidebar)"
                ));
            }
            let trimmed = js_trim(&keys);
            if trimmed.is_empty() || utf16_len(&keys) > 60 {
                fail("Give the keys as e.g. Mod+Shift+L");
            }
            let mut client = CliClient::new(ctx);
            let mut body = Map::new();
            body.insert(command.clone(), Value::String(trimmed.to_owned()));
            settings_request(
                &mut client,
                "PUT",
                "/keybindings",
                Some(Value::Object(body)),
                DEFAULT_TIMEOUT,
                None,
            )
            .await
            .unwrap_or_else(|e| fail(&e));
            println!("{C_GREEN}Bound:{C_RESET} {command} → {trimmed}");
        }
        "reset" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm keybindings reset [command]\n\n\
                     Put one shortcut, or every one, back to its default\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let mut positionals: Vec<String> = Vec::new();
            for tok in rest {
                if tok.starts_with('-') && tok != "-" {
                    fail(&format!("unknown option '{tok}'"));
                }
                positionals.push(tok.clone());
            }
            if positionals.len() > 1 {
                fail(&format!("too many arguments: '{}'", positionals[1]));
            }
            print_banner();
            refuse_in_ai_chat("A keyboard shortcut", WHERE);
            let command = positionals.into_iter().next();
            let mut client = CliClient::new(ctx);
            let ids: Vec<String> = match &command {
                Some(c) => vec![c.clone()],
                None => {
                    let overrides = settings_request(
                        &mut client,
                        "GET",
                        "/keybindings",
                        None,
                        DEFAULT_TIMEOUT,
                        None,
                    )
                    .await
                    .unwrap_or_else(|e| fail(&e));
                    overrides
                        .as_object()
                        .map(|m| m.keys().cloned().collect())
                        .unwrap_or_default()
                }
            };
            if ids.is_empty() {
                println!("{C_DIM}Every shortcut is already at its default.{C_RESET}");
                return;
            }
            let mut body = Map::new();
            for id in &ids {
                body.insert(id.clone(), Value::Null);
            }
            settings_request(
                &mut client,
                "PUT",
                "/keybindings",
                Some(Value::Object(body)),
                DEFAULT_TIMEOUT,
                None,
            )
            .await
            .unwrap_or_else(|e| fail(&e));
            let label = command.unwrap_or_else(|| format!("{} shortcut(s)", ids.len()));
            println!("{C_GREEN}Reset:{C_RESET} {label}");
        }
        other => fail(&format!("unknown command '{other}'")),
    }
}

// =========================================================================
// `ppm proxy`
// =========================================================================

fn print_proxy_status(p: &Value) {
    let enabled = p["enabled"] == true;
    let auth_key = p["authKey"].as_str().unwrap_or("(none)");
    let anthropic = p["proxyEndpoint"]
        .as_str()
        .or_else(|| p["localEndpoint"].as_str())
        .unwrap_or("");
    let openai = p["openAiEndpoint"]
        .as_str()
        .or_else(|| p["localOpenAiEndpoint"].as_str())
        .unwrap_or("");
    let requests = p["requestCount"].as_u64().unwrap_or(0);
    println!("Enabled:   {}", if enabled { "yes" } else { "no" });
    println!("Auth key:  {auth_key}");
    println!("Anthropic: {anthropic}");
    println!("OpenAI:    {openai}");
    println!("Requests:  {requests}");
}

fn print_proxy_help() {
    println!(
        "Usage: ppm proxy [options] [command]\n\n\
         Show or change the API proxy that lends your accounts to other tools\n\n\
         Options:\n\
         \x20 -h, --help             display help for command\n\n\
         Commands:\n\
         \x20 get [options]          Show the proxy's state and endpoints; the auth key only as its first characters\n\
         \x20 set <setting> <value>  Switch the proxy on or off: set enabled true|false\n\
         \x20 key                    Manage the proxy's auth key\n\
         \x20 help [command]         display help for command"
    );
}

pub(super) async fn cmd_proxy(ctx: CliContext, args: &[String]) {
    const WHERE: &str = "Settings → API Proxy";
    let Some(sub) = args.first().map(String::as_str) else {
        print_proxy_help();
        return;
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" | "help" => print_proxy_help(),
        "get" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm proxy get [options]\n\n\
                     Show the proxy's state and endpoints; the auth key only as its first characters\n\n\
                     Options:\n\
                     \x20 --reveal    Print the whole auth key\n\
                     \x20 --json      Print JSON\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let mut reveal = false;
            let mut as_json = false;
            for tok in rest {
                match tok.as_str() {
                    "--reveal" => reveal = true,
                    "--json" => as_json = true,
                    other => fail(&format!("unknown option '{other}'")),
                }
            }
            print_banner_unless_json(as_json);
            if reveal {
                refuse_in_ai_chat("Revealing the proxy's auth key", WHERE);
            }
            let mut client = CliClient::new(ctx);
            let sub_path = if reveal { "/proxy?reveal=1" } else { "/proxy" };
            let status = settings_request(&mut client, "GET", sub_path, None, DEFAULT_TIMEOUT, None)
                .await
                .unwrap_or_else(|e| fail(&e));
            if as_json {
                println!("{}", pretty_json(&status));
            } else {
                print_proxy_status(&status);
            }
        }
        "set" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm proxy set <setting> <value>\n\n\
                     Switch the proxy on or off: set enabled true|false\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let [setting, value] = exact_two_positionals(rest, "<setting> <value>");
            print_banner();
            refuse_in_ai_chat("The API proxy", WHERE);
            if setting != "enabled" {
                fail("Only \"enabled\" can be set here; give the key with `ppm proxy key generate`");
            }
            if value != "true" && value != "false" {
                fail("enabled takes true or false");
            }
            let mut client = CliClient::new(ctx);
            let status = settings_request(
                &mut client,
                "PUT",
                "/proxy",
                Some(json!({ "enabled": value == "true" })),
                DEFAULT_TIMEOUT,
                None,
            )
            .await
            .unwrap_or_else(|e| fail(&e));
            println!(
                "{C_GREEN}Proxy:{C_RESET} {}",
                if status["enabled"] == true { "on" } else { "off" }
            );
        }
        "key" => {
            let Some(ksub) = rest.first().map(String::as_str) else {
                println!(
                    "Usage: ppm proxy key [options] [command]\n\n\
                     Manage the proxy's auth key\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command\n\n\
                     Commands:\n\
                     \x20 generate    Replace the auth key with a new random one; the old key stops working"
                );
                return;
            };
            let krest = &rest[1..];
            match ksub {
                "-h" | "--help" | "help" => {
                    println!(
                        "Usage: ppm proxy key [options] [command]\n\n\
                         Manage the proxy's auth key\n\n\
                         Options:\n\
                         \x20 -h, --help  display help for command\n\n\
                         Commands:\n\
                         \x20 generate    Replace the auth key with a new random one; the old key stops working"
                    );
                }
                "generate" => {
                    if has_help_flag(krest) {
                        println!(
                            "Usage: ppm proxy key generate [options]\n\n\
                             Replace the auth key with a new random one; the old key stops working\n\n\
                             Options:\n\
                             \x20 -h, --help  display help for command"
                        );
                        return;
                    }
                    if let Some(tok) = krest.first() {
                        fail(&format!("unknown option '{tok}'"));
                    }
                    print_banner();
                    refuse_in_ai_chat("The proxy's auth key", WHERE);
                    let mut client = CliClient::new(ctx);
                    let status = settings_request(
                        &mut client,
                        "PUT",
                        "/proxy",
                        Some(json!({ "generateKey": true })),
                        DEFAULT_TIMEOUT,
                        None,
                    )
                    .await
                    .unwrap_or_else(|e| fail(&e));
                    println!(
                        "{C_GREEN}New auth key:{C_RESET} {} (see it whole with `ppm proxy get --reveal`)",
                        status["authKey"].as_str().unwrap_or("null")
                    );
                }
                other => fail(&format!("unknown command '{other}'")),
            }
        }
        other => fail(&format!("unknown command '{other}'")),
    }
}

// =========================================================================
// `ppm device-name`
// =========================================================================

pub(super) async fn cmd_device_name(ctx: CliContext, args: &[String]) {
    if has_help_flag(args) {
        println!(
            "Usage: ppm device-name <name>\n\n\
             Name this machine, as PPM's title and PPM Cloud show it (\"\" clears it)\n\n\
             Options:\n\
             \x20 -h, --help  display help for command"
        );
        return;
    }
    let name = exact_one_positional(args, "name");
    print_banner();
    let mut client = CliClient::new(ctx);
    let r = settings_request(
        &mut client,
        "PUT",
        "/device-name",
        Some(json!({ "device_name": name })),
        DEFAULT_TIMEOUT,
        None,
    )
    .await
    .unwrap_or_else(|e| fail(&e));
    let shown = r["device_name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("(none)");
    let synced = if r["cloud_synced"] == true {
        " (PPM Cloud updated)"
    } else {
        ""
    };
    println!("{C_GREEN}Device name:{C_RESET} {shown}{synced}");
    if let Some(err) = r["cloud_error"].as_str().filter(|s| !s.is_empty()) {
        println!("{C_YELLOW}PPM Cloud not updated:{C_RESET} {err}");
    }
}

// =========================================================================
// `ppm settings`
// =========================================================================

fn parse_whole(raw: &str, name: &str) -> i64 {
    let trimmed = js_trim(raw);
    let n = if trimmed.is_empty() {
        Some(0.0)
    } else {
        js_number(trimmed)
    };
    match n {
        Some(f) if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15 => {
            f as i64
        }
        _ => fail(&format!("{name} takes a whole number, got \"{raw}\"")),
    }
}

fn format_mb(bytes: Option<f64>) -> String {
    format!("{:.1} MB", bytes.unwrap_or(0.0) / 1024.0 / 1024.0)
}

fn parse_limits_args(args: &[String]) -> Map<String, Value> {
    let mut retention: Option<String> = None;
    let mut max_size: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--retention-days" => {
                let Some(v) = args.get(i + 1) else {
                    fail("option '--retention-days <n>' argument missing");
                };
                retention = Some(v.clone());
                i += 2;
            }
            s if s.starts_with("--retention-days=") => {
                retention = Some(s["--retention-days=".len()..].to_owned());
                i += 1;
            }
            "--max-size-mb" => {
                let Some(v) = args.get(i + 1) else {
                    fail("option '--max-size-mb <n>' argument missing");
                };
                max_size = Some(v.clone());
                i += 2;
            }
            s if s.starts_with("--max-size-mb=") => {
                max_size = Some(s["--max-size-mb=".len()..].to_owned());
                i += 1;
            }
            other => fail(&format!("unknown option '{other}'")),
        }
    }
    let mut body = Map::new();
    if let Some(ref r) = retention {
        body.insert("retention_days".into(), json!(parse_whole(r, "--retention-days")));
    }
    if let Some(ref m) = max_size {
        body.insert("max_size_mb".into(), json!(parse_whole(m, "--max-size-mb")));
    }
    if body.is_empty() {
        fail("Give --retention-days and/or --max-size-mb");
    }
    body
}

fn print_settings_help() {
    println!(
        "Usage: ppm settings [options] [command]\n\n\
         PPM's file filters and how long it keeps its logs\n\n\
         Options:\n\
         \x20 -h, --help      display help for command\n\n\
         Commands:\n\
         \x20 files           The file filters every project uses unless it sets its own\n\
         \x20 query-audit     The log of every database statement PPM ran\n\
         \x20 trace           The session trace: what every chat turn did\n\
         \x20 help [command]  display help for command"
    );
}

pub(super) async fn cmd_settings(ctx: CliContext, args: &[String]) {
    let Some(group) = args.first().map(String::as_str) else {
        print_settings_help();
        return;
    };
    let rest = &args[1..];
    match group {
        "-h" | "--help" | "help" => print_settings_help(),
        "files" => cmd_settings_files(ctx, rest).await,
        "query-audit" => cmd_settings_query_audit(ctx, rest).await,
        "trace" => cmd_settings_trace(ctx, rest).await,
        other => fail(&format!("unknown command '{other}'")),
    }
}

async fn cmd_settings_files(ctx: CliContext, args: &[String]) {
    let help = "Usage: ppm settings files [options] [command]\n\n\
                The file filters every project uses unless it sets its own\n\n\
                Options:\n\
                \x20 -h, --help      display help for command\n\n\
                Commands:\n\
                \x20 get [options]   Show the global file filters\n\
                \x20 set [options]   Replace the global file filters; a list option replaces that whole list (\"\" empties it)";
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{help}");
        return;
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" | "help" => println!("{help}"),
        "get" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm settings files get [options]\n\n\
                     Show the global file filters\n\n\
                     Options:\n\
                     \x20 --json      Print JSON\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let as_json = parse_json_only(rest);
            print_banner_unless_json(as_json);
            let mut client = CliClient::new(ctx);
            let f = settings_request(&mut client, "GET", "/files", None, DEFAULT_TIMEOUT, None)
                .await
                .unwrap_or_else(|e| fail(&e));
            if as_json {
                println!("{}", pretty_json(&f));
                return;
            }
            let join_list = |arr: Option<&Vec<Value>>| -> String {
                let items: Vec<&str> = arr
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                if items.is_empty() {
                    "(none)".into()
                } else {
                    items.join(", ")
                }
            };
            println!("Hidden from the file tree: {}", join_list(f["filesExclude"].as_array()));
            println!("Left out of search:        {}", join_list(f["searchExclude"].as_array()));
            println!(
                "Honour .gitignore:         {}",
                if f["useIgnoreFiles"] == true { "yes" } else { "no" }
            );
        }
        "set" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm settings files set [options]\n\n\
                     Replace the global file filters; a list option replaces that whole list (\"\" empties it)\n\n\
                     Options:\n\
                     \x20 --exclude <globs...>        Globs hidden from the file tree\n\
                     \x20 --search-exclude <globs...> Globs left out of search\n\
                     \x20 --use-ignore-files <bool>   Honour .gitignore: true or false\n\
                     \x20 -h, --help                  display help for command"
                );
                return;
            }
            let mut exclude: Option<Vec<String>> = None;
            let mut search_exclude: Option<Vec<String>> = None;
            let mut use_ignore: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--exclude" => {
                        let vals = take_variadic(rest, &mut i, "--exclude <globs...>");
                        exclude.get_or_insert_with(Vec::new).extend(vals);
                    }
                    s if s.starts_with("--exclude=") => {
                        exclude
                            .get_or_insert_with(Vec::new)
                            .push(s["--exclude=".len()..].to_owned());
                        i += 1;
                    }
                    "--search-exclude" => {
                        let vals = take_variadic(rest, &mut i, "--search-exclude <globs...>");
                        search_exclude.get_or_insert_with(Vec::new).extend(vals);
                    }
                    s if s.starts_with("--search-exclude=") => {
                        search_exclude
                            .get_or_insert_with(Vec::new)
                            .push(s["--search-exclude=".len()..].to_owned());
                        i += 1;
                    }
                    "--use-ignore-files" => {
                        let Some(v) = rest.get(i + 1) else {
                            fail("option '--use-ignore-files <bool>' argument missing");
                        };
                        use_ignore = Some(v.clone());
                        i += 2;
                    }
                    s if s.starts_with("--use-ignore-files=") => {
                        use_ignore = Some(s["--use-ignore-files=".len()..].to_owned());
                        i += 1;
                    }
                    other => fail(&format!("unknown option '{other}'")),
                }
            }
            print_banner();
            let mut body = Map::new();
            if let Some(globs) = exclude {
                let cleaned: Vec<Value> = globs
                    .into_iter()
                    .filter(|g| !js_trim(g).is_empty())
                    .map(Value::String)
                    .collect();
                body.insert("filesExclude".into(), Value::Array(cleaned));
            }
            if let Some(globs) = search_exclude {
                let cleaned: Vec<Value> = globs
                    .into_iter()
                    .filter(|g| !js_trim(g).is_empty())
                    .map(Value::String)
                    .collect();
                body.insert("searchExclude".into(), Value::Array(cleaned));
            }
            if let Some(flag) = use_ignore {
                if flag != "true" && flag != "false" {
                    fail("--use-ignore-files takes true or false");
                }
                body.insert("useIgnoreFiles".into(), Value::Bool(flag == "true"));
            }
            if body.is_empty() {
                fail("Give --exclude, --search-exclude and/or --use-ignore-files");
            }
            let mut client = CliClient::new(ctx);
            settings_request(
                &mut client,
                "PATCH",
                "/files",
                Some(Value::Object(body)),
                DEFAULT_TIMEOUT,
                None,
            )
            .await
            .unwrap_or_else(|e| fail(&e));
            println!("{C_GREEN}Updated:{C_RESET} the global file filters");
        }
        other => fail(&format!("unknown command '{other}'")),
    }
}

async fn cmd_settings_query_audit(ctx: CliContext, args: &[String]) {
    let help = "Usage: ppm settings query-audit [options] [command]\n\n\
                The log of every database statement PPM ran\n\n\
                Options:\n\
                \x20 -h, --help      display help for command\n\n\
                Commands:\n\
                \x20 get [options]   Show how long the log is kept and what it holds\n\
                \x20 set [options]   Change how long the log is kept\n\
                \x20 clear [options] Delete every recorded statement (cannot be undone)";
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{help}");
        return;
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" | "help" => println!("{help}"),
        "get" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm settings query-audit get [options]\n\n\
                     Show how long the log is kept and what it holds\n\n\
                     Options:\n\
                     \x20 --json      Print JSON\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let as_json = parse_json_only(rest);
            print_banner_unless_json(as_json);
            let mut client = CliClient::new(ctx);
            let a = settings_request(&mut client, "GET", "/query-audit", None, DEFAULT_TIMEOUT, None)
                .await
                .unwrap_or_else(|e| fail(&e));
            if as_json {
                println!("{}", pretty_json(&a));
                return;
            }
            println!(
                "Kept for {} days, at most {} MB; now {} statements, {}",
                js_value_string(&a["retention_days"]),
                js_value_string(&a["max_size_mb"]),
                js_value_string(&a["entry_count"]),
                format_mb(a["size_bytes"].as_f64()),
            );
        }
        "set" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm settings query-audit set [options]\n\n\
                     Change how long the log is kept\n\n\
                     Options:\n\
                     \x20 --retention-days <n>  Days to keep a statement (at least 1)\n\
                     \x20 --max-size-mb <n>     Size the log is cut back to (at least 10)\n\
                     \x20 -h, --help            display help for command"
                );
                return;
            }
            let body = parse_limits_args(rest);
            print_banner();
            let mut client = CliClient::new(ctx);
            let a = settings_request(
                &mut client,
                "PUT",
                "/query-audit",
                Some(Value::Object(body)),
                DEFAULT_TIMEOUT,
                None,
            )
            .await
            .unwrap_or_else(|e| fail(&e));
            println!(
                "{C_GREEN}Updated:{C_RESET} kept for {} days, at most {} MB",
                js_value_string(&a["retention_days"]),
                js_value_string(&a["max_size_mb"]),
            );
        }
        "clear" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm settings query-audit clear [options]\n\n\
                     Delete every recorded statement (cannot be undone)\n\n\
                     Options:\n\
                     \x20 --yes       Confirm the deletion\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let mut yes = false;
            for tok in rest {
                match tok.as_str() {
                    "--yes" => yes = true,
                    other => fail(&format!("unknown option '{other}'")),
                }
            }
            print_banner();
            refuse_in_ai_chat("Clearing the query audit log", "Settings → Storage");
            if !yes {
                fail("This deletes every recorded statement. Run it again with --yes to go ahead.");
            }
            let mut client = CliClient::new(ctx);
            let r = settings_request(
                &mut client,
                "DELETE",
                "/query-audit/logs",
                None,
                DEFAULT_TIMEOUT,
                None,
            )
            .await
            .unwrap_or_else(|e| fail(&e));
            println!(
                "{C_GREEN}Cleared:{C_RESET} {} statements",
                js_value_string(&r["deleted"])
            );
        }
        other => fail(&format!("unknown command '{other}'")),
    }
}

async fn cmd_settings_trace(ctx: CliContext, args: &[String]) {
    let help = "Usage: ppm settings trace [options] [command]\n\n\
                The session trace: what every chat turn did\n\n\
                Options:\n\
                \x20 -h, --help      display help for command\n\n\
                Commands:\n\
                \x20 set [options]   Change how long the session trace is kept";
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{help}");
        return;
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" | "help" => println!("{help}"),
        "set" => {
            if has_help_flag(rest) {
                println!(
                    "Usage: ppm settings trace set [options]\n\n\
                     Change how long the session trace is kept\n\n\
                     Options:\n\
                     \x20 --retention-days <n>  Days to keep a session's trace\n\
                     \x20 --max-size-mb <n>     Size the trace is cut back to\n\
                     \x20 -h, --help            display help for command"
                );
                return;
            }
            // Note: refuseInAiChat runs before limits(opts) in TS, after Commander option parsing.
            let mut retention_opt: Option<String> = None;
            let mut max_size_opt: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--retention-days" => {
                        let Some(v) = rest.get(i + 1) else {
                            fail("option '--retention-days <n>' argument missing");
                        };
                        retention_opt = Some(v.clone());
                        i += 2;
                    }
                    s if s.starts_with("--retention-days=") => {
                        retention_opt = Some(s["--retention-days=".len()..].to_owned());
                        i += 1;
                    }
                    "--max-size-mb" => {
                        let Some(v) = rest.get(i + 1) else {
                            fail("option '--max-size-mb <n>' argument missing");
                        };
                        max_size_opt = Some(v.clone());
                        i += 2;
                    }
                    s if s.starts_with("--max-size-mb=") => {
                        max_size_opt = Some(s["--max-size-mb=".len()..].to_owned());
                        i += 1;
                    }
                    other => fail(&format!("unknown option '{other}'")),
                }
            }
            print_banner();
            refuse_in_ai_chat("The session trace limits", "Settings → Storage");
            let mut body = Map::new();
            if let Some(ref r) = retention_opt {
                body.insert("retention_days".into(), json!(parse_whole(r, "--retention-days")));
            }
            if let Some(ref m) = max_size_opt {
                body.insert("max_size_mb".into(), json!(parse_whole(m, "--max-size-mb")));
            }
            if body.is_empty() {
                fail("Give --retention-days and/or --max-size-mb");
            }
            let mut client = CliClient::new(ctx);
            let t = settings_request(
                &mut client,
                "PUT",
                "/session-trace",
                Some(Value::Object(body)),
                DEFAULT_TIMEOUT,
                None,
            )
            .await
            .unwrap_or_else(|e| fail(&e));
            println!(
                "{C_GREEN}Updated:{C_RESET} kept for {} days, at most {} MB (now {})",
                js_value_string(&t["retention_days"]),
                js_value_string(&t["max_size_mb"]),
                format_mb(t["sizeBytes"].as_f64()),
            );
        }
        other => fail(&format!("unknown command '{other}'")),
    }
}

// =========================================================================
// Argument parsing helpers
// =========================================================================

fn parse_json_only(args: &[String]) -> bool {
    let mut as_json = false;
    for tok in args {
        match tok.as_str() {
            "--json" => as_json = true,
            other => fail(&format!("unknown option '{other}'")),
        }
    }
    as_json
}

fn exact_one_positional(args: &[String], name: &str) -> String {
    let mut out = Vec::new();
    let mut past_sep = false;
    for tok in args {
        if !past_sep && tok == "--" {
            past_sep = true;
            continue;
        }
        if !past_sep && tok.starts_with('-') && tok != "-" {
            fail(&format!("unknown option '{tok}'"));
        }
        out.push(tok.clone());
    }
    if out.is_empty() {
        fail(&format!("missing required argument '{name}'"));
    }
    if out.len() > 1 {
        fail(&format!("too many arguments: '{}'", out[1]));
    }
    out.into_iter().next().unwrap()
}

fn exact_two_positionals(args: &[String], usage_names: &str) -> [String; 2] {
    let mut out = Vec::new();
    let mut past_sep = false;
    for tok in args {
        if !past_sep && tok == "--" {
            past_sep = true;
            continue;
        }
        if !past_sep && tok.starts_with('-') && tok != "-" {
            fail(&format!("unknown option '{tok}'"));
        }
        out.push(tok.clone());
    }
    if out.len() < 2 {
        fail(&format!("missing required arguments '{usage_names}'"));
    }
    if out.len() > 2 {
        fail(&format!("too many arguments: '{}'", out[2]));
    }
    let mut it = out.into_iter();
    [it.next().unwrap(), it.next().unwrap()]
}

fn take_variadic(args: &[String], i: &mut usize, opt_label: &str) -> Vec<String> {
    *i += 1;
    let start = *i;
    let mut vals = Vec::new();
    while *i < args.len() {
        let tok = &args[*i];
        // Stop at the next flag (unless this is the very first token and it's empty string `""`).
        if tok.starts_with('-') && tok != "-" {
            break;
        }
        vals.push(tok.clone());
        *i += 1;
    }
    if *i == start {
        fail(&format!("option '{opt_label}' argument missing"));
    }
    vals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_setting_write_plans_all_categories_and_enforces_guards() {
        let current = json!({
            "default_provider": "claude",
            "share_provider_context": true,
            "providers": {
                "claude": { "model": "claude-opus-5-5", "effort": "high", "max_turns": 1000 }
            },
            "session_collab": { "askBeforeCreate": true, "maxDepth": 3 }
        });

        // Secrets always refused, even for human terminal
        let err = ai_setting_refusal("providers.claude.api_key", false).unwrap();
        assert!(err.contains("is a secret and is never set on a command line"));
        let err2 = ai_setting_refusal("ai.memory.embedding.api_key", false).unwrap();
        assert!(err2.contains("is a secret"));

        // Exposure & persistence keys refused from AI chat, allowed from human
        assert!(ai_setting_refusal("providers.claude.permission_mode", false).is_none());
        let refusal = ai_setting_refusal("providers.claude.permission_mode", true).unwrap();
        assert!(refusal.contains("Settings → AI Provider"));
        let refusal2 = ai_setting_refusal("providers.claude.system_prompt", true).unwrap();
        assert!(refusal2.contains("Settings → AI Provider"));
        let refusal3 = ai_setting_refusal("ppm_tools.open_url", true).unwrap();
        assert!(refusal3.contains("Settings → Tools"));
        let refusal4 = ai_setting_refusal("session_collab.maxDepth", true).unwrap();
        assert!(refusal4.contains("Settings → Tools"));

        // Valid writes plan minimal merge bodies
        let (body, val) = plan_ai_setting_write("ai.providers.claude.effort", "low", &current, false).unwrap();
        assert_eq!(body, json!({ "providers": { "claude": { "effort": "low" } } }));
        assert_eq!(val, json!("low"));

        let (body, val) = plan_ai_setting_write("providers.claude.max_turns", "250", &current, false).unwrap();
        assert_eq!(body, json!({ "providers": { "claude": { "max_turns": 250 } } }));
        assert_eq!(val, json!(250));

        let (body, val) = plan_ai_setting_write("ppm_tools.open_url", "false", &current, false).unwrap();
        assert_eq!(body, json!({ "ppm_tools": { "open_url": false } }));
        assert_eq!(val, json!(false));

        let (body, val) = plan_ai_setting_write("session_collab.maxDepth", "4", &current, false).unwrap();
        assert_eq!(body, json!({ "session_collab": { "maxDepth": 4 } }));
        assert_eq!(val, json!(4));

        // Rejects unknown tool / provider / field / bad type
        assert!(plan_ai_setting_write("ppm_tools.bogus", "true", &current, false)
            .unwrap_err()
            .contains("is not one of PPM's tools"));
        assert!(plan_ai_setting_write("providers.nope.effort", "low", &current, false)
            .unwrap_err()
            .contains("No provider \"nope\""));
        assert!(plan_ai_setting_write("providers.claude.nope", "low", &current, false)
            .unwrap_err()
            .contains("is not a provider setting"));
        assert!(plan_ai_setting_write("share_provider_context", "maybe", &current, false)
            .unwrap_err()
            .contains("expects true or false"));
    }

    #[test]
    fn keybinding_command_id_is_strictly_ascii() {
        assert!(is_valid_command_id("open-chat"));
        assert!(is_valid_command_id("0-cmd"));
        assert!(!is_valid_command_id(""));
        assert!(!is_valid_command_id("-leading-dash"));
        assert!(!is_valid_command_id("Open-Chat"));
        assert!(!is_valid_command_id("open_chat"));
        assert!(!is_valid_command_id("café"));
        assert!(!is_valid_command_id(&"a".repeat(65)));
        assert!(is_valid_command_id(&"a".repeat(64)));
    }
}
