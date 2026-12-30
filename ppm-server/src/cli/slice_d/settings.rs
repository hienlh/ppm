//! Slice (d) Family 1 — settings & preference CLI commands (`b22b8718`, with the `update_channel`
//! and `memory_wait` / `session_set_mode` additions of `76b70b9d1` where the guard lists name
//! them):
//! - `ppm theme` (6): `get`, `set`, `list`, `import`, `remove`, `rename`
//! - `ppm ai` (5): `get`, `set`, `providers`, `probe`, `models`
//! - `ppm keybindings` (3): `list`, `set`, `reset`
//! - `ppm proxy` (3): `get`, `set`, `key generate`
//! - `ppm device-name` (1)
//! - `ppm settings` (6): `files get|set`, `query-audit get|set|clear`, `trace set`
//!
//! Each family declares its Commander tree in `family()`; `cmdr` does the parsing, the usage
//! errors and the help pages, and `run()` dispatches on the matched path.

use super::{
    ai_chat_refusal_text, cmdr, coerce_config_value, config_key_has_prefix, encode_uri_component,
    fail, flatten_config, get_nested_value, js_field, js_truthy, js_value_string, pretty_json,
    refuse_in_ai_chat, settings_request, ConfigValueType, C_CYAN, C_DIM, C_GREEN,
    C_RESET, C_YELLOW, DEFAULT_TIMEOUT,
};
use crate::{
    assistant::private_paths::resolve as lexical_resolve,
    basic::{
        appearance::{js_trim, utf16_len},
        settings_config::{is_secret_key, js_number, redact_secret_value},
    },
    cli::client::{in_ai_chat, CliClient, CliContext},
};
use cmdr::{Cmd, Matches};
use serde_json::{json, Map, Value};
use std::{fs, path::Path, time::Duration};

const LONG_TIMEOUT: Duration = Duration::from_secs(60);

/// The Commander tree of the family `name` (`theme`, `ai`, …).
pub(super) fn family(name: &str) -> Cmd {
    match name {
        "theme" => Cmd::new("theme", "Show, pick, import or remove PPM's themes")
            .sub(Cmd::new("get", "Show the theme in use").opt("--json", "Print JSON"))
            .sub(
                Cmd::new(
                    "set <theme>",
                    "Use a theme: aurora, slate, precision, or an imported theme's id or name",
                )
                .opt("--mode <mode>", "light, dark or system (default: keep the current one)"),
            )
            .sub(
                Cmd::new("list", "List the built-in styles and the imported themes")
                    .opt("--json", "Print JSON"),
            )
            .sub(
                Cmd::new(
                    "import <fileOrUrl>",
                    "Import a VS Code color theme from a JSON file, or from a URL (JSON or .vsix)",
                )
                .opt("--name <name>", "Name to show it under"),
            )
            .sub(Cmd::new("remove <id>", "Delete an imported theme"))
            .sub(Cmd::new("rename <id> <name>", "Rename an imported theme")),
        "ai" => Cmd::new("ai", "Show or change the AI provider settings")
            .sub(
                Cmd::new(
                    "get [key]",
                    "Show the AI settings, or one of them (e.g. default_provider, providers.claude.model); secrets are never shown",
                )
                .opt("--json", "Print JSON"),
            )
            .sub(Cmd::new(
                "set <key> <value>",
                "Change one AI setting (e.g. default_provider codex, providers.claude.effort high, ppm_tools.open_url false)",
            ))
            .sub(
                Cmd::new("providers", "Which providers chat can use now, and why one cannot")
                    .opt("--json", "Print JSON"),
            )
            .sub(Cmd::new(
                "probe <provider>",
                "Check a provider again now, ahead of its next scheduled try",
            ))
            .sub(
                Cmd::new("models <provider>", "List the models a provider offers")
                    .opt("--json", "Print JSON"),
            ),
        "keybindings" => Cmd::new("keybindings", "List or change PPM's keyboard shortcuts")
            .sub(
                Cmd::new("list", "List the shortcuts changed from their defaults")
                    .opt("--json", "Print JSON"),
            )
            .sub(Cmd::new(
                "set <command> <keys>",
                "Bind a command to keys, e.g. open-chat Mod+Shift+L (Mod is Ctrl, or Cmd on a Mac)",
            ))
            .sub(Cmd::new(
                "reset [command]",
                "Put one shortcut, or every one, back to its default",
            )),
        "proxy" => Cmd::new(
            "proxy",
            "Show or change the API proxy that lends your accounts to other tools",
        )
        .sub(
            Cmd::new(
                "get",
                "Show the proxy's state and endpoints; the auth key only as its first characters",
            )
            .opt("--reveal", "Print the whole auth key")
            .opt("--json", "Print JSON"),
        )
        .sub(Cmd::new(
            "set <setting> <value>",
            "Switch the proxy on or off: set enabled true|false",
        ))
        .sub(Cmd::new("key", "Manage the proxy's auth key").sub(Cmd::new(
            "generate",
            "Replace the auth key with a new random one; the old key stops working",
        ))),
        "device-name" => Cmd::new(
            "device-name <name>",
            "Name this machine, as PPM's title and PPM Cloud show it (\"\" clears it)",
        ),
        "settings" => Cmd::new("settings", "PPM's file filters and how long it keeps its logs")
            .sub(
                Cmd::new("files", "The file filters every project uses unless it sets its own")
                    .sub(Cmd::new("get", "Show the global file filters").opt("--json", "Print JSON"))
                    .sub(
                        Cmd::new(
                            "set",
                            "Replace the global file filters; a list option replaces that whole list (\"\" empties it)",
                        )
                        .opt("--exclude <globs...>", "Globs hidden from the file tree")
                        .opt("--search-exclude <globs...>", "Globs left out of search")
                        .opt("--use-ignore-files <bool>", "Honour .gitignore: true or false"),
                    ),
            )
            .sub(
                Cmd::new("query-audit", "The log of every database statement PPM ran")
                    .sub(
                        Cmd::new("get", "Show how long the log is kept and what it holds")
                            .opt("--json", "Print JSON"),
                    )
                    .sub(
                        Cmd::new("set", "Change how long the log is kept")
                            .opt("--retention-days <n>", "Days to keep a statement (at least 1)")
                            .opt("--max-size-mb <n>", "Size the log is cut back to (at least 10)"),
                    )
                    .sub(
                        Cmd::new("clear", "Delete every recorded statement (cannot be undone)")
                            .opt("--yes", "Confirm the deletion"),
                    ),
            )
            .sub(
                Cmd::new("trace", "The session trace: what every chat turn did").sub(
                    Cmd::new("set", "Change how long the session trace is kept")
                        .opt("--retention-days <n>", "Days to keep a session's trace")
                        .opt("--max-size-mb <n>", "Size the trace is cut back to"),
                ),
            ),
        other => unreachable!("not a slice (d) family 1 command: {other}"),
    }
}

/// Runs a matched command (the banner has been printed by `dispatch`).
pub(super) async fn run(ctx: CliContext, m: Matches) {
    let path: Vec<&str> = m.path.iter().map(String::as_str).collect();
    let mut client = CliClient::new(ctx);
    let c = &mut client;
    match path.as_slice() {
        ["theme", "get"] => theme_get(c, &m).await,
        ["theme", "set"] => theme_set(c, &m).await,
        ["theme", "list"] => theme_list(c, &m).await,
        ["theme", "import"] => theme_import(c, &m).await,
        ["theme", "remove"] => theme_remove(c, &m).await,
        ["theme", "rename"] => theme_rename(c, &m).await,
        ["ai", "get"] => ai_get(c, &m).await,
        ["ai", "set"] => ai_set(c, &m).await,
        ["ai", "providers"] => ai_providers(c, &m).await,
        ["ai", "probe"] => ai_probe(c, &m).await,
        ["ai", "models"] => ai_models(c, &m).await,
        ["keybindings", "list"] => keybindings_list(c, &m).await,
        ["keybindings", "set"] => keybindings_set(c, &m).await,
        ["keybindings", "reset"] => keybindings_reset(c, &m).await,
        ["proxy", "get"] => proxy_get(c, &m).await,
        ["proxy", "set"] => proxy_set(c, &m).await,
        ["proxy", "key", "generate"] => proxy_key_generate(c).await,
        ["device-name"] => device_name(c, &m).await,
        ["settings", "files", "get"] => files_get(c, &m).await,
        ["settings", "files", "set"] => files_set(c, &m).await,
        ["settings", "query-audit", "get"] => audit_get(c, &m).await,
        ["settings", "query-audit", "set"] => audit_set(c, &m).await,
        ["settings", "query-audit", "clear"] => audit_clear(c, &m).await,
        ["settings", "trace", "set"] => trace_set(c, &m).await,
        other => unreachable!("cmdr matched a path no handler owns: {other:?}"),
    }
}

async fn call(
    client: &mut CliClient,
    method: &str,
    sub: &str,
    body: Option<Value>,
    timeout: Duration,
) -> Value {
    settings_request(client, method, sub, body, timeout, None)
        .await
        .unwrap_or_else(|e| fail(&e))
}

fn arg<'a>(m: &'a Matches, i: usize) -> &'a str {
    m.arg(i).expect("cmdr checked the required operands")
}

// =========================================================================
// JS conversions the commands rely on
// =========================================================================

/// `Object.entries(obj)` order: array-index keys ascending first, then the rest as inserted.
pub(super) fn js_ordered(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    fn index(k: &str) -> Option<u32> {
        let canonical = k == "0" || (!k.starts_with('0') && !k.is_empty());
        if !canonical || !k.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        k.parse::<u32>().ok().filter(|n| *n != u32::MAX)
    }
    let mut indexed: Vec<(u32, (&String, &Value))> = Vec::new();
    let mut named: Vec<(&String, &Value)> = Vec::new();
    for (k, v) in map {
        match index(k) {
            Some(n) => indexed.push((n, (k, v))),
            None => named.push((k, v)),
        }
    }
    indexed.sort_by_key(|(n, _)| *n);
    indexed.into_iter().map(|(_, kv)| kv).chain(named).collect()
}

/// `(bytes ?? 0) / 1024 / 1024).toFixed(1)` + " MB": `toFixed` rounds an exact tie up, where
/// Rust's formatter rounds it to even (0.25 → "0.3" in JS, "0.2" in Rust).
fn format_mb(bytes: Option<f64>) -> String {
    format!("{} MB", to_fixed1(bytes.unwrap_or(0.0) / 1024.0 / 1024.0))
}

fn to_fixed1(x: f64) -> String {
    if x < 0.0 {
        return format!("-{}", to_fixed1(-x));
    }
    let wide = format!("{x:.60}");
    let frac = wide.split('.').nth(1).unwrap_or("");
    let tie = frac.as_bytes().get(1) == Some(&b'5') && frac[2..].bytes().all(|b| b == b'0');
    let x = if tie { f64::from_bits(x.to_bits() + 1) } else { x };
    format!("{x:.1}")
}

/// `Array.prototype.join(", ")`: `null` and a missing element join as nothing.
fn js_join(list: Option<&Vec<Value>>) -> String {
    list.into_iter()
        .flatten()
        .map(|v| if v.is_null() { String::new() } else { js_value_string(v) })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn pad_end(text: &str, width: usize) -> String {
    format!("{text}{}", " ".repeat(width.saturating_sub(utf16_len(text))))
}

/// A JS array index key never exceeds what this prints; used by the list helpers' tests only.
#[cfg(test)]
fn keys_of(entries: &[(&String, &Value)]) -> Vec<String> {
    entries.iter().map(|(k, _)| (*k).clone()).collect()
}

// =========================================================================
// `ppm theme`
// =========================================================================

const BUILTIN_STYLES: &[&str] = &["aurora", "slate", "precision"];
const THEME_MODES: &[&str] = &["light", "dark", "system"];

fn describe_theme(t: &Value) -> String {
    let label = if js_field(t, "style") == "custom" {
        t.get("customThemeId")
            .filter(|v| !v.is_null())
            .map(js_value_string)
            .unwrap_or_else(|| "custom".into())
    } else {
        js_field(t, "style")
    };
    format!("{label} ({})", js_field(t, "mode"))
}

async fn current_theme(client: &mut CliClient) -> Value {
    call(client, "GET", "/theme", None, DEFAULT_TIMEOUT).await["theme"].clone()
}

async fn theme_for(client: &mut CliClient, name: &str, mode: &str) -> Value {
    if BUILTIN_STYLES.contains(&name) {
        return json!({ "style": name, "mode": mode });
    }
    let imported = call(client, "GET", "/themes", None, DEFAULT_TIMEOUT).await;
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
        fail(&format!(
            "No theme \"{name}\". Built-in: {}; imported: see `ppm theme list`",
            BUILTIN_STYLES.join(", ")
        ));
    };
    json!({ "style": "custom", "mode": mode, "customThemeId": found["id"] })
}

async fn theme_get(client: &mut CliClient, m: &Matches) {
    let t = current_theme(client).await;
    if m.flag("--json") {
        println!("{}", pretty_json(&t));
    } else {
        println!("{}", describe_theme(&t));
    }
}

async fn theme_set(client: &mut CliClient, m: &Matches) {
    let given = m.value("--mode");
    if let Some(mode) = given {
        if !THEME_MODES.contains(&mode) {
            fail(&format!("--mode must be one of: {}", THEME_MODES.join(", ")));
        }
    }
    let mode = match given {
        Some(mode) => mode.to_owned(),
        None => js_field(&current_theme(client).await, "mode"),
    };
    let body = theme_for(client, arg(m, 0), &mode).await;
    let saved = call(client, "PUT", "/theme", Some(body), DEFAULT_TIMEOUT).await;
    println!("{C_GREEN}Theme:{C_RESET} {}", describe_theme(&saved["theme"]));
}

async fn theme_list(client: &mut CliClient, m: &Matches) {
    let imported = call(client, "GET", "/themes", None, DEFAULT_TIMEOUT).await;
    let list = imported.as_array().map(Vec::as_slice).unwrap_or(&[]);
    if m.flag("--json") {
        // `imported.map(({ id, name, mode }) => ({ id, name, mode }))`: an absent field is dropped.
        let items: Vec<Value> = list
            .iter()
            .map(|t| {
                let mut o = Map::new();
                for k in ["id", "name", "mode"] {
                    if let Some(v) = t.get(k) {
                        o.insert(k.into(), v.clone());
                    }
                }
                Value::Object(o)
            })
            .collect();
        println!(
            "{}",
            pretty_json(&json!({ "builtin": BUILTIN_STYLES, "imported": items }))
        );
        return;
    }
    println!("Built-in: {} (each in light, dark or system)", BUILTIN_STYLES.join(", "));
    if list.is_empty() {
        println!("{C_DIM}No imported themes.{C_RESET}");
    }
    for t in list {
        println!(
            "{}  {}  {C_DIM}{}{C_RESET}",
            js_field(t, "id"),
            js_field(t, "name"),
            js_field(t, "mode")
        );
    }
}

/// Node's `fs.readFileSync` error text for the failures a typo produces.
pub(super) fn node_read_error(e: &std::io::Error, abs: &Path) -> String {
    match e.raw_os_error() {
        Some(2) => format!("ENOENT: no such file or directory, open '{}'", abs.display()),
        Some(13) => format!("EACCES: permission denied, open '{}'", abs.display()),
        Some(20) => format!("ENOTDIR: not a directory, open '{}'", abs.display()),
        Some(21) => "EISDIR: illegal operation on a directory, read".to_owned(),
        _ => e.to_string(),
    }
}

async fn theme_import(client: &mut CliClient, m: &Matches) {
    let source = arg(m, 0);
    let lower = source.to_ascii_lowercase();
    let url = lower.starts_with("http://") || lower.starts_with("https://");
    let value = if url {
        source.to_owned()
    } else {
        let abs = lexical_resolve(Path::new(source));
        match fs::read(&abs) {
            // Node's utf8 decoder replaces what is not valid.
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) => fail(&node_read_error(&e, &abs)),
        }
    };
    let mut body = json!({ "source": if url { "url" } else { "upload" }, "value": value });
    if let Some(name) = m.value("--name").filter(|n| !n.is_empty()) {
        body["name"] = json!(name);
    }
    let res = call(client, "POST", "/themes", Some(body), LONG_TIMEOUT).await;
    for t in res["themes"].as_array().into_iter().flatten() {
        println!(
            "{C_GREEN}Imported:{C_RESET} {}  {} ({})",
            js_field(t, "id"),
            js_field(t, "name"),
            js_field(t, "mode")
        );
    }
}

async fn theme_remove(client: &mut CliClient, m: &Matches) {
    let id = arg(m, 0);
    let sub = format!("/themes/{}", encode_uri_component(id));
    call(client, "DELETE", &sub, None, DEFAULT_TIMEOUT).await;
    println!("{C_GREEN}Removed:{C_RESET} {id}");
}

async fn theme_rename(client: &mut CliClient, m: &Matches) {
    let sub = format!("/themes/{}", encode_uri_component(arg(m, 0)));
    let t = call(client, "PATCH", &sub, Some(json!({ "name": arg(m, 1) })), DEFAULT_TIMEOUT).await;
    println!(
        "{C_GREEN}Renamed:{C_RESET} {} → {}",
        js_field(&t, "id"),
        js_field(&t, "name")
    );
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
    ("feature_hints", ConfigValueType::Boolean),
    ("leftover_processes_idle_minutes", ConfigValueType::Number),
    ("memory_warn_free_gb", ConfigValueType::Number),
    ("memory_block_free_gb", ConfigValueType::Number),
    ("idle_cli_release_minutes", ConfigValueType::Number),
    ("stall_wake_minutes", ConfigValueType::Number),
    ("wait_chain_wake_minutes", ConfigValueType::Number),
    ("chat_memory_max_gb", ConfigValueType::Number),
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

/// `EXPOSURE_CONFIG_KEYS` (`config-write-guard.ts`, `76b70b9d1`: `update_channel` joined the
/// list after `b22b8718`) and `AI_CHAT_PERSISTENCE_KEYS` (`ai-setting-write.ts`).
const EXPOSURE_AND_PERSISTENCE_KEYS: &[&str] = &[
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
    "ai.providers.*.system_prompt",
    "ai.providers.*.inherit_claude_mcp",
    "ai.session_collab",
];

/// `PPM_TOOLS` of `76b70b9d1:src/shared/ppm-tools.ts`, in its order (the chat's tool-name list).
fn is_ppm_tool(name: &str) -> bool {
    static NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    NAMES
        .get_or_init(|| {
            serde_json::from_str(include_str!("../../chat/tool-names.json"))
                .expect("tool-names.json is a list of names")
        })
        .iter()
        .any(|n| n == name)
}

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
            // An AI chat never lowers the memory guard's floor (the Settings pane or the Assistant's card do).
            if ai_chat && key == "memory_block_free_gb" {
                if let Some(refusal) = crate::memory_guard::config::lowered_floor_refusal(current, v.as_f64().unwrap_or(0.0)) {
                    return Err(refusal);
                }
            }
            return Ok((json!({ key: v.clone() }), v));
        }
    }
    if parts.len() == 2 && parts[0] == "ppm_tools" {
        let tool = parts[1];
        if !is_ppm_tool(tool) {
            return Err(format!("\"{tool}\" is not one of PPM's tools"));
        }
        let v = typed(Some(ConfigValueType::Boolean))?;
        return Ok((json!({ "ppm_tools": { tool: v.clone() } }), v));
    }
    // One project's or one pair's limit: `session_collab.projectPairLimits.<project>` (a name may hold dots) or
    // `session_collab.pairLimits.<id>|<id>`, a number 0..200 (0 = no limit) or `null` to drop it.
    if parts.len() >= 3 && parts[0] == "session_collab" && matches!(parts[1], "projectPairLimits" | "pairLimits") {
        let (map, name) = (parts[1], parts[2..].join("."));
        let v = if js_trim(raw) == "null" {
            Value::Null
        } else {
            coerce_config_value(None, raw, Some(ConfigValueType::Number)).map_err(|e| format!("\"{full}\" {e}, or null"))?
        };
        // Checked here so a bad key or number is refused before anything is sent.
        crate::collab::pair_limit::patch_overrides(map, &current["session_collab"][map], &json!({ name.clone(): v.clone() }))?;
        return Ok((json!({ "session_collab": { map: { name: v.clone() } } }), v));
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
                .map(|p| js_ordered(p).into_iter().map(|(k, _)| k.as_str()).collect())
                .unwrap_or_default();
            return Err(format!("No provider \"{id}\" (configured: {})", configured.join(", ")));
        }
        let Some(&(_, ty)) = AI_PROVIDER_FIELDS.iter().find(|(k, _)| *k == field) else {
            let allowed: Vec<&str> = AI_PROVIDER_FIELDS.iter().map(|(k, _)| *k).collect();
            return Err(format!("\"{field}\" is not a provider setting ({})", allowed.join(", ")));
        };
        let v = typed(Some(ty))?;
        return Ok((json!({ "providers": { id: { field: v.clone() } } }), v));
    }
    Err(format!(
        "\"{full}\" is not an AI setting `ppm ai set` changes. See `ppm ai get` for the keys."
    ))
}

async fn ai_settings(client: &mut CliClient) -> Value {
    let raw = call(client, "GET", "/ai", None, DEFAULT_TIMEOUT).await;
    redact_secret_value("ai", &raw)
}

fn print_probe_status(s: &Value) {
    let state = if js_truthy(&s["registered"]) {
        format!("{C_GREEN}available{C_RESET}")
    } else {
        format!("{C_YELLOW}unavailable{C_RESET}")
    };
    let reason = if js_truthy(&s["reason"]) {
        format!("  {C_DIM}{}{C_RESET}", js_field(s, "reason"))
    } else {
        String::new()
    };
    let next = if js_truthy(&s["nextProbeAt"]) {
        format!("  {C_DIM}(next try {}){C_RESET}", js_field(s, "nextProbeAt"))
    } else {
        String::new()
    };
    println!("{} {state}{reason}{next}", pad_end(&js_field(s, "id"), 8));
}

async fn ai_get(client: &mut CliClient, m: &Matches) {
    let settings = ai_settings(client).await;
    let json_out = m.flag("--json");
    // `if (key)`: an empty key is no key.
    if let Some(raw_key) = m.arg(0).filter(|k| !k.is_empty()) {
        let flat = flatten_config(&settings);
        let k = ai_key(raw_key);
        let value = match flat.get(k).filter(|v| !v.is_null()) {
            Some(v) => v.clone(),
            None => {
                let prefix = format!("{k}.");
                Value::Object(flat.into_iter().filter(|(p, _)| p.starts_with(&prefix)).collect())
            }
        };
        // `typeof value === "object"` holds for a list as well as a group.
        let is_object = value.is_object() || value.is_array();
        let empty = match &value {
            Value::Object(o) => o.is_empty(),
            Value::Array(a) => a.is_empty(),
            _ => false,
        };
        if is_object && empty {
            fail(&format!("No AI setting \"{k}\""));
        }
        if json_out || is_object {
            println!("{}", pretty_json(&value));
        } else {
            println!("{k} = {}", js_value_string(&value));
        }
        return;
    }
    if json_out {
        println!("{}", pretty_json(&settings));
        return;
    }
    let cmp = cmdr::locale_compare_fn();
    let mut entries: Vec<(String, Value)> = flatten_config(&settings).into_iter().collect();
    entries.sort_by(|(a, _), (b, _)| cmp(a, b));
    for (k, v) in entries {
        let shown = if v.is_array() {
            serde_json::to_string(&v).unwrap_or_else(|_| v.to_string())
        } else {
            js_value_string(&v)
        };
        println!("{C_CYAN}{k}{C_RESET} = {shown}");
    }
}

async fn ai_set(client: &mut CliClient, m: &Matches) {
    let (key, value) = (arg(m, 0), arg(m, 1));
    let ai_chat = in_ai_chat();
    // Refused before anything is asked of PPM: a secret on a command line is already a leak.
    if let Some(refusal) = ai_setting_refusal(key, ai_chat) {
        fail(&refusal);
    }
    let current = ai_settings(client).await;
    let (body, typed) =
        plan_ai_setting_write(key, value, &current, ai_chat).unwrap_or_else(|e| fail(&e));
    call(client, "PUT", "/ai", Some(body), DEFAULT_TIMEOUT).await;
    println!("{C_GREEN}Updated:{C_RESET} ai.{} = {}", ai_key(key), js_value_string(&typed));
}

async fn ai_providers(client: &mut CliClient, m: &Matches) {
    let statuses = call(client, "GET", "/ai/providers/status", None, DEFAULT_TIMEOUT).await;
    if m.flag("--json") {
        println!("{}", pretty_json(&statuses));
        return;
    }
    let list = statuses.as_array().map(Vec::as_slice).unwrap_or(&[]);
    if list.is_empty() {
        println!("{C_DIM}No provider is probed; Claude is always available.{C_RESET}");
    }
    for s in list {
        print_probe_status(s);
    }
}

async fn ai_probe(client: &mut CliClient, m: &Matches) {
    let sub = format!("/ai/providers/{}/probe", encode_uri_component(arg(m, 0)));
    let res = call(client, "POST", &sub, Some(json!({})), LONG_TIMEOUT).await;
    print_probe_status(&res);
}

async fn ai_models(client: &mut CliClient, m: &Matches) {
    let sub = format!("/ai/providers/{}/models", encode_uri_component(arg(m, 0)));
    let models = call(client, "GET", &sub, None, LONG_TIMEOUT).await;
    if m.flag("--json") {
        println!("{}", pretty_json(&models));
        return;
    }
    for model in models.as_array().into_iter().flatten() {
        println!("{}  {C_DIM}{}{C_RESET}", js_field(model, "value"), js_field(model, "label"));
    }
}

// =========================================================================
// `ppm keybindings`
// =========================================================================

const KEYBINDINGS_WHERE: &str = "Settings → Keyboard Shortcuts";

/// `/^[a-z0-9][a-z0-9-]{0,63}$/`
fn is_valid_command_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

async fn keybindings_list(client: &mut CliClient, m: &Matches) {
    let overrides = call(client, "GET", "/keybindings", None, DEFAULT_TIMEOUT).await;
    if m.flag("--json") {
        println!("{}", pretty_json(&overrides));
        return;
    }
    let map = overrides.as_object().cloned().unwrap_or_default();
    if map.is_empty() {
        println!("{C_DIM}Every shortcut is at its default.{C_RESET}");
    }
    for (id, keys) in js_ordered(&map) {
        println!("{id}  {}", js_value_string(keys));
    }
}

async fn keybindings_set(client: &mut CliClient, m: &Matches) {
    let (command, keys) = (arg(m, 0), arg(m, 1));
    refuse_in_ai_chat("A keyboard shortcut", KEYBINDINGS_WHERE);
    if !is_valid_command_id(command) {
        fail(&format!("\"{command}\" is not a command id (e.g. open-chat, toggle-sidebar)"));
    }
    let trimmed = js_trim(keys);
    if trimmed.is_empty() || utf16_len(keys) > 60 {
        fail("Give the keys as e.g. Mod+Shift+L");
    }
    let mut body = Map::new();
    body.insert(command.to_owned(), Value::String(trimmed.to_owned()));
    call(client, "PUT", "/keybindings", Some(Value::Object(body)), DEFAULT_TIMEOUT).await;
    println!("{C_GREEN}Bound:{C_RESET} {command} → {trimmed}");
}

async fn keybindings_reset(client: &mut CliClient, m: &Matches) {
    refuse_in_ai_chat("A keyboard shortcut", KEYBINDINGS_WHERE);
    // `command ? [command] : …` decides on truthiness (an empty operand is no operand), but the
    // output prints `command ?? count`, so the raw empty operand survives into "Reset: ".
    let command = m.arg(0);
    let ids: Vec<String> = match command.filter(|c| !c.is_empty()) {
        Some(c) => vec![c.to_owned()],
        None => {
            let overrides = call(client, "GET", "/keybindings", None, DEFAULT_TIMEOUT).await;
            overrides
                .as_object()
                .map(|o| js_ordered(o).into_iter().map(|(k, _)| k.clone()).collect())
                .unwrap_or_default()
        }
    };
    if ids.is_empty() {
        println!("{C_DIM}Every shortcut is already at its default.{C_RESET}");
        return;
    }
    let body: Map<String, Value> = ids.iter().map(|id| (id.clone(), Value::Null)).collect();
    call(client, "PUT", "/keybindings", Some(Value::Object(body)), DEFAULT_TIMEOUT).await;
    let label = command.map(str::to_owned).unwrap_or_else(|| format!("{} shortcut(s)", ids.len()));
    println!("{C_GREEN}Reset:{C_RESET} {label}");
}

// =========================================================================
// `ppm proxy`
// =========================================================================

const PROXY_WHERE: &str = "Settings → API Proxy";

/// `a ?? b` on two fields of a parsed answer, as the template literal prints it.
fn js_coalesce(p: &Value, first: &str, second: &str) -> String {
    match p.get(first).filter(|v| !v.is_null()) {
        Some(v) => js_value_string(v),
        None => js_field(p, second),
    }
}

fn print_proxy_status(p: &Value) {
    let auth_key = p
        .get("authKey")
        .filter(|v| !v.is_null())
        .map(js_value_string)
        .unwrap_or_else(|| "(none)".into());
    println!("Enabled:   {}", if js_truthy(&p["enabled"]) { "yes" } else { "no" });
    println!("Auth key:  {auth_key}");
    println!("Anthropic: {}", js_coalesce(p, "proxyEndpoint", "localEndpoint"));
    println!("OpenAI:    {}", js_coalesce(p, "openAiEndpoint", "localOpenAiEndpoint"));
    println!("Requests:  {}", js_field(p, "requestCount"));
}

async fn proxy_get(client: &mut CliClient, m: &Matches) {
    let reveal = m.flag("--reveal");
    if reveal {
        refuse_in_ai_chat("Revealing the proxy's auth key", PROXY_WHERE);
    }
    let sub = if reveal { "/proxy?reveal=1" } else { "/proxy" };
    let status = call(client, "GET", sub, None, DEFAULT_TIMEOUT).await;
    if m.flag("--json") {
        println!("{}", pretty_json(&status));
    } else {
        print_proxy_status(&status);
    }
}

async fn proxy_set(client: &mut CliClient, m: &Matches) {
    let (setting, value) = (arg(m, 0), arg(m, 1));
    refuse_in_ai_chat("The API proxy", PROXY_WHERE);
    if setting != "enabled" {
        fail("Only \"enabled\" can be set here; give the key with `ppm proxy key generate`");
    }
    if value != "true" && value != "false" {
        fail("enabled takes true or false");
    }
    let status =
        call(client, "PUT", "/proxy", Some(json!({ "enabled": value == "true" })), DEFAULT_TIMEOUT)
            .await;
    println!("{C_GREEN}Proxy:{C_RESET} {}", if js_truthy(&status["enabled"]) { "on" } else { "off" });
}

async fn proxy_key_generate(client: &mut CliClient) {
    refuse_in_ai_chat("The proxy's auth key", PROXY_WHERE);
    let status =
        call(client, "PUT", "/proxy", Some(json!({ "generateKey": true })), DEFAULT_TIMEOUT).await;
    println!(
        "{C_GREEN}New auth key:{C_RESET} {} (see it whole with `ppm proxy get --reveal`)",
        js_field(&status, "authKey")
    );
}

// =========================================================================
// `ppm device-name`
// =========================================================================

async fn device_name(client: &mut CliClient, m: &Matches) {
    let r = call(
        client,
        "PUT",
        "/device-name",
        Some(json!({ "device_name": arg(m, 0) })),
        DEFAULT_TIMEOUT,
    )
    .await;
    let shown = if js_truthy(&r["device_name"]) { js_field(&r, "device_name") } else { "(none)".into() };
    let synced = if js_truthy(&r["cloud_synced"]) { " (PPM Cloud updated)" } else { "" };
    println!("{C_GREEN}Device name:{C_RESET} {shown}{synced}");
    if js_truthy(&r["cloud_error"]) {
        println!("{C_YELLOW}PPM Cloud not updated:{C_RESET} {}", js_field(&r, "cloud_error"));
    }
}

// =========================================================================
// `ppm settings`
// =========================================================================

/// `Number(raw)` that must be a whole number (`Number.isInteger`): `""` is 0, `0x10` is 16.
fn whole(raw: &str, name: &str) -> Value {
    let trimmed = js_trim(raw);
    let n = if trimmed.is_empty() { Some(0.0) } else { js_number(trimmed) };
    match n {
        Some(f) if f.is_finite() && f.fract() == 0.0 => {
            if f.abs() < 9.007_199_254_740_992e15 {
                json!(f as i64)
            } else {
                json!(f)
            }
        }
        _ => fail(&format!("{name} takes a whole number, got \"{raw}\"")),
    }
}

/// `limits(opts)`: `--retention-days` and/or `--max-size-mb`, at least one.
fn limits(m: &Matches) -> Value {
    let mut body = Map::new();
    if let Some(v) = m.value("--retention-days") {
        body.insert("retention_days".into(), whole(v, "--retention-days"));
    }
    if let Some(v) = m.value("--max-size-mb") {
        body.insert("max_size_mb".into(), whole(v, "--max-size-mb"));
    }
    if body.is_empty() {
        fail("Give --retention-days and/or --max-size-mb");
    }
    Value::Object(body)
}

async fn files_get(client: &mut CliClient, m: &Matches) {
    let f = call(client, "GET", "/files", None, DEFAULT_TIMEOUT).await;
    if m.flag("--json") {
        println!("{}", pretty_json(&f));
        return;
    }
    let list = |key: &str| {
        let joined = js_join(f[key].as_array());
        if joined.is_empty() { "(none)".to_owned() } else { joined }
    };
    println!("Hidden from the file tree: {}", list("filesExclude"));
    println!("Left out of search:        {}", list("searchExclude"));
    println!(
        "Honour .gitignore:         {}",
        if js_truthy(&f["useIgnoreFiles"]) { "yes" } else { "no" }
    );
}

async fn files_set(client: &mut CliClient, m: &Matches) {
    // `v.filter((g) => g.trim() !== "")`
    let globs = |globs: &[String]| -> Value {
        Value::Array(
            globs
                .iter()
                .filter(|g| !js_trim(g).is_empty())
                .map(|g| Value::String(g.clone()))
                .collect(),
        )
    };
    let mut body = Map::new();
    if let Some(v) = m.many("--exclude") {
        body.insert("filesExclude".into(), globs(v));
    }
    if let Some(v) = m.many("--search-exclude") {
        body.insert("searchExclude".into(), globs(v));
    }
    if let Some(v) = m.value("--use-ignore-files") {
        if v != "true" && v != "false" {
            fail("--use-ignore-files takes true or false");
        }
        body.insert("useIgnoreFiles".into(), Value::Bool(v == "true"));
    }
    if body.is_empty() {
        fail("Give --exclude, --search-exclude and/or --use-ignore-files");
    }
    call(client, "PATCH", "/files", Some(Value::Object(body)), DEFAULT_TIMEOUT).await;
    println!("{C_GREEN}Updated:{C_RESET} the global file filters");
}

async fn audit_get(client: &mut CliClient, m: &Matches) {
    let a = call(client, "GET", "/query-audit", None, DEFAULT_TIMEOUT).await;
    if m.flag("--json") {
        println!("{}", pretty_json(&a));
        return;
    }
    println!(
        "Kept for {} days, at most {} MB; now {} statements, {}",
        js_field(&a, "retention_days"),
        js_field(&a, "max_size_mb"),
        js_field(&a, "entry_count"),
        format_mb(a["size_bytes"].as_f64()),
    );
}

async fn audit_set(client: &mut CliClient, m: &Matches) {
    let a = call(client, "PUT", "/query-audit", Some(limits(m)), DEFAULT_TIMEOUT).await;
    println!(
        "{C_GREEN}Updated:{C_RESET} kept for {} days, at most {} MB",
        js_field(&a, "retention_days"),
        js_field(&a, "max_size_mb"),
    );
}

async fn audit_clear(client: &mut CliClient, m: &Matches) {
    refuse_in_ai_chat("Clearing the query audit log", "Settings → Storage");
    if !m.flag("--yes") {
        fail("This deletes every recorded statement. Run it again with --yes to go ahead.");
    }
    let r = call(client, "DELETE", "/query-audit/logs", None, DEFAULT_TIMEOUT).await;
    println!("{C_GREEN}Cleared:{C_RESET} {} statements", js_field(&r, "deleted"));
}

async fn trace_set(client: &mut CliClient, m: &Matches) {
    refuse_in_ai_chat("The session trace limits", "Settings → Storage");
    let t = call(client, "PUT", "/session-trace", Some(limits(m)), DEFAULT_TIMEOUT).await;
    println!(
        "{C_GREEN}Updated:{C_RESET} kept for {} days, at most {} MB (now {})",
        js_field(&t, "retention_days"),
        js_field(&t, "max_size_mb"),
        format_mb(t["sizeBytes"].as_f64()),
    );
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
        let (body, val) =
            plan_ai_setting_write("ai.providers.claude.effort", "low", &current, false).unwrap();
        assert_eq!(body, json!({ "providers": { "claude": { "effort": "low" } } }));
        assert_eq!(val, json!("low"));

        let (body, val) =
            plan_ai_setting_write("providers.claude.max_turns", "250", &current, false).unwrap();
        assert_eq!(body, json!({ "providers": { "claude": { "max_turns": 250 } } }));
        assert_eq!(val, json!(250));

        let (body, val) = plan_ai_setting_write("ppm_tools.open_url", "false", &current, false).unwrap();
        assert_eq!(body, json!({ "ppm_tools": { "open_url": false } }));
        assert_eq!(val, json!(false));

        // One pair's or project's limit, and the window.
        let (body, val) =
            plan_ai_setting_write("session_collab.pairLimits.b|a", "0", &current, false).unwrap();
        assert_eq!(body, json!({ "session_collab": { "pairLimits": { "b|a": 0 } } }));
        assert_eq!(val, json!(0));
        let (body, _) =
            plan_ai_setting_write("ai.session_collab.projectPairLimits.my.app", "null", &current, false).unwrap();
        assert_eq!(body, json!({ "session_collab": { "projectPairLimits": { "my.app": null } } }), "a project name keeps its dots");
        assert!(plan_ai_setting_write("session_collab.pairLimits.lonely", "5", &current, false).is_err());
        assert!(plan_ai_setting_write("session_collab.pairLimits.a|b", "lots", &current, false).is_err());
        assert!(plan_ai_setting_write("session_collab.pairLimits.a|b", "5", &current, true).is_err(), "never from an AI chat");

        // The memory guard's floor: an AI chat may raise it, never lower it; the user's own terminal may do either.
        let guarded = json!({ "memory_block_free_gb": 10 });
        let refused = plan_ai_setting_write("memory_block_free_gb", "6", &guarded, true).unwrap_err();
        assert!(refused.contains("10 GB now, 6 GB asked") && refused.contains("Settings → AI Provider"), "{refused}");
        assert!(plan_ai_setting_write("ai.memory_block_free_gb", "0", &guarded, true).is_err(), "0 switches the guard off");
        assert_eq!(plan_ai_setting_write("memory_block_free_gb", "12", &guarded, true).unwrap().1, json!(12));
        assert_eq!(plan_ai_setting_write("memory_block_free_gb", "6", &guarded, false).unwrap().1, json!(6));
        assert!(plan_ai_setting_write("heavy_max_parallel", "4", &guarded, true).is_err(), "no command line raises the limit");
        assert!(plan_ai_setting_write("heavy_max_parallel", "4", &guarded, false).is_err());
        for (key, value) in [("heavy_queue_enabled", "false"), ("heavy_gate_enabled", "false"), ("heavy_jobs_max", "0")] {
            for ai_chat in [true, false] {
                assert!(plan_ai_setting_write(key, value, &guarded, ai_chat).is_err(), "no command line writes {key}");
            }
        }

        let (body, val) =
            plan_ai_setting_write("session_collab.maxDepth", "4", &current, false).unwrap();
        assert_eq!(body, json!({ "session_collab": { "maxDepth": 4 } }));
        assert_eq!(val, json!(4));

        // The tools of the later references are PPM's tools too.
        for tool in ["memory_wait", "session_set_mode"] {
            assert!(plan_ai_setting_write(&format!("ppm_tools.{tool}"), "true", &current, false).is_ok());
        }
        // `ai.` is prepended, so a top-level exposure key such as `update_channel` never matches here.
        assert!(ai_setting_refusal("update_channel", true).is_none());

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

    #[test]
    fn object_keys_come_out_in_js_order() {
        let map: Map<String, Value> =
            serde_json::from_str(r#"{"b":1,"10":2,"a":3,"2":4,"01":5,"4294967295":6}"#).unwrap();
        assert_eq!(keys_of(&js_ordered(&map)), ["2", "10", "b", "a", "01", "4294967295"]);
    }

    #[test]
    fn to_fixed_rounds_an_exact_tie_up_like_js() {
        assert_eq!(to_fixed1(0.25), "0.3");
        assert_eq!(to_fixed1(0.75), "0.8");
        assert_eq!(to_fixed1(1.25), "1.3");
        assert_eq!(to_fixed1(0.05), "0.1"); // 0.05 is just above the tie in binary
        assert_eq!(to_fixed1(0.15), "0.1"); // …and 0.15 just below
        assert_eq!(to_fixed1(0.0), "0.0");
        assert_eq!(format_mb(Some(262144.0)), "0.3 MB");
        assert_eq!(format_mb(None), "0.0 MB");
    }

    #[test]
    fn sorting_uses_icu_not_ascii() {
        let cmp = cmdr::locale_compare_fn();
        let mut keys = vec!["a.b", "a_b", "a1", "A_b", "ab"];
        keys.sort_by(|a, b| cmp(a, b));
        // Node: [ 'a_b', 'A_b', 'a.b', 'a1', 'ab' ]
        assert_eq!(keys, ["a_b", "A_b", "a.b", "a1", "ab"]);
    }

    #[test]
    fn join_and_pad_follow_js() {
        assert_eq!(js_join(Some(&vec![json!("a"), Value::Null, json!("")])), "a, , ");
        assert_eq!(js_join(Some(&vec![json!("")])), "");
        assert_eq!(pad_end("é", 3), "é  ");
    }
}
