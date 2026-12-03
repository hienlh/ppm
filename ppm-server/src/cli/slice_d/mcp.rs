//! Slice (d) Family 2b — `ppm mcp` (`settings-mcp-cmd.ts` and `utils/mcp-server-config-edit.ts`,
//! `b22b8718`): the MCP servers every chat starts with, through `/api/settings/mcp`.
//!
//! An env or header value is typed at the terminal (`--env NAME`, `--header NAME`), never passed
//! as an argument and never printed: the list shows names only.

use super::{
    cmdr::{Cmd, Matches},
    encode_uri_component, fail,
    jsc_json::{self, js_normalize},
    js_field, js_truthy, js_value_string, pretty_json, refuse_in_ai_chat,
    secret::prompt_secret,
    settings::{js_ordered, node_read_error},
    settings_request, C_DIM, C_GREEN, C_RESET, DEFAULT_TIMEOUT,
};
use crate::cli::client::CliClient;
use serde_json::{json, Map, Value};
use std::{collections::HashSet, fs, path::Path};

const WHERE: &str = "Settings → MCP";
const REDACTED: &str = "[REDACTED]";

fn with_edit_options(cmd: Cmd) -> Cmd {
    cmd.opt("--command <cmd>", "A local server: the program to run")
        .collect_opt("--arg <value>", "An argument for --command (repeat for each)")
        .opt("--url <url>", "A remote server's address")
        .opt("--type <type>", "http or sse, for --url (default http)")
        .collect_opt(
            "--env <name>",
            "Set an environment variable; its value is typed at the terminal (repeat)",
        )
        .collect_opt(
            "--header <name>",
            "Set a header; its value is typed at the terminal (repeat)",
        )
}

pub(super) fn family() -> Cmd {
    Cmd::new("mcp", "The MCP servers every chat starts with")
        .sub(
            Cmd::new("list", "List the servers; env and header values are never shown")
                .opt("--json", "Print JSON (values redacted)"),
        )
        .sub(with_edit_options(Cmd::new(
            "add <name>",
            "Add a server: --command (with --arg) or --url",
        )))
        .sub(
            with_edit_options(Cmd::new(
                "edit <name>",
                "Change a server; what is not given is kept",
            ))
            .collect_opt("--unset-env <name>", "Remove an environment variable (repeat)")
            .collect_opt("--unset-header <name>", "Remove a header (repeat)"),
        )
        .sub(Cmd::new(
            "remove <name>",
            "Remove a server; chats started after this do not get it",
        ))
        .sub(Cmd::new(
            "import [file]",
            "Add the servers from ~/.claude.json, or from a JSON file (`{ mcpServers: {...} }`); existing names are kept",
        ))
}

pub(super) async fn run(client: &mut CliClient, m: Matches) {
    let path: Vec<&str> = m.path.iter().map(String::as_str).collect();
    match path.as_slice() {
        ["mcp", "list"] => list(client, &m).await,
        ["mcp", "add"] => add(client, &m).await,
        ["mcp", "edit"] => edit(client, &m).await,
        ["mcp", "remove"] => remove(client, &m).await,
        ["mcp", "import"] => import(client, &m).await,
        other => unreachable!("cmdr matched a path no handler owns: {other:?}"),
    }
}

fn arg<'a>(m: &'a Matches, i: usize) -> &'a str {
    m.arg(i).expect("cmdr checked the required operands")
}

/// A call to `/api/settings/mcp<sub>`; what comes back is held the way `JSON.parse` would.
async fn mcp(client: &mut CliClient, method: &str, sub: &str, body: Option<Value>) -> Value {
    let answer = settings_request(client, method, &format!("/mcp{sub}"), body, DEFAULT_TIMEOUT, None)
        .await
        .unwrap_or_else(|e| fail(&e));
    js_normalize(&answer)
}

// =========================================================================
// JS object helpers
// =========================================================================

/// `Object.keys(v)`: an object's keys, an array's indices, a string's indices; nothing else.
fn js_keys(v: &Value) -> Vec<String> {
    match v {
        Value::Object(o) => js_ordered(o).into_iter().map(|(k, _)| k.clone()).collect(),
        Value::Array(a) => (0..a.len()).map(|i| i.to_string()).collect(),
        Value::String(s) => (0..s.encode_utf16().count()).map(|i| i.to_string()).collect(),
        _ => Vec::new(),
    }
}

/// `{ ...v }`: the own enumerable properties of what is spread.
fn js_spread(v: &Value) -> Map<String, Value> {
    match v {
        Value::Object(o) => o.clone(),
        Value::Array(a) => a.iter().enumerate().map(|(i, x)| (i.to_string(), x.clone())).collect(),
        Value::String(s) => s
            .encode_utf16()
            .enumerate()
            .map(|(i, u)| (i.to_string(), json!(String::from_utf16_lossy(&[u]))))
            .collect(),
        _ => Map::new(),
    }
}

/// `x ?? {}`
fn or_empty(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => json!({}),
        Some(v) => v.clone(),
    }
}

/// `"url" in config`
fn is_remote(config: &Value) -> bool {
    config.as_object().is_some_and(|o| o.contains_key("url"))
}

/// Valid as an env var or header name, so a typo is caught before the value is asked for.
fn is_secret_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
}

// =========================================================================
// The pure half: building and describing a server's config
// =========================================================================

#[derive(Default)]
struct Edit {
    command: Option<String>,
    arg: Vec<String>,
    url: Option<String>,
    /// As given: an empty `--type ""` is not "no type" for `??`, only for a condition.
    ty: Option<String>,
    env: Map<String, Value>,
    header: Map<String, Value>,
    unset_env: Vec<String>,
    unset_header: Vec<String>,
}

fn nonempty(v: Option<&str>) -> Option<String> {
    v.filter(|s| !s.is_empty()).map(str::to_owned)
}

/// The new config for `existing` (`None` for `add`) with `opts` applied, or the error to print.
fn build_config(existing: Option<&Value>, o: &Edit) -> Result<Value, String> {
    if o.command.is_some() && o.url.is_some() {
        return Err("Give --command or --url, not both".into());
    }
    let typed = o.ty.as_deref().filter(|t| !t.is_empty());
    if typed.is_some_and(|t| t != "http" && t != "sse") {
        return Err("--type is http or sse (a --command server is stdio)".into());
    }
    let mut next: Map<String, Value>;
    if let Some(command) = &o.command {
        let keep = existing.filter(|e| !is_remote(e));
        next = Map::new();
        next.insert("command".into(), json!(command));
        let kept_args = keep.and_then(|k| k.get("args")).filter(|a| js_truthy(a));
        if !o.arg.is_empty() {
            next.insert("args".into(), json!(o.arg));
        } else if let Some(args) = kept_args {
            next.insert("args".into(), args.clone());
        }
        if let Some(env) = keep.and_then(|k| k.get("env")).filter(|e| js_truthy(e)) {
            next.insert("env".into(), Value::Object(js_spread(env)));
        }
    } else if let Some(url) = &o.url {
        let keep = existing.filter(|e| is_remote(e));
        let held_type = keep.and_then(|k| k.get("type")).filter(|t| !t.is_null());
        next = Map::new();
        next.insert(
            "type".into(),
            match (&o.ty, held_type) {
                (Some(t), _) => json!(t),
                (None, Some(t)) => t.clone(),
                (None, None) => json!("http"),
            },
        );
        next.insert("url".into(), json!(url));
        if let Some(h) = keep.and_then(|k| k.get("headers")).filter(|h| js_truthy(h)) {
            next.insert("headers".into(), Value::Object(js_spread(h)));
        }
    } else if let Some(held) = existing {
        next = held.as_object().cloned().unwrap_or_default();
        let remote = next.contains_key("url");
        if !o.arg.is_empty() {
            if remote {
                return Err("--arg is for a --command server".into());
            }
            next.insert("args".into(), json!(o.arg));
        }
        if let Some(t) = typed {
            if !remote {
                return Err("--type is for a --url server".into());
            }
            next.insert("type".into(), json!(t));
        }
    } else {
        return Err("Give --command <cmd> (a local server) or --url <url> (a remote one)".into());
    }

    let remote = next.contains_key("url");
    if remote && (!o.env.is_empty() || !o.unset_env.is_empty()) {
        return Err("--env is for a --command server; a --url server takes --header".into());
    }
    if !remote && (!o.header.is_empty() || !o.unset_header.is_empty()) {
        return Err("--header is for a --url server; a --command server takes --env".into());
    }
    let (field, added, unset) = if remote {
        ("headers", &o.header, &o.unset_header)
    } else {
        ("env", &o.env, &o.unset_env)
    };
    let mut merged = js_spread(&or_empty(next.get(field)));
    for (k, v) in added {
        merged.insert(k.clone(), v.clone());
    }
    for k in unset {
        merged.shift_remove(k);
    }
    if merged.is_empty() {
        next.shift_remove(field);
    } else {
        next.insert(field.into(), Value::Object(merged));
    }
    Ok(Value::Object(next))
}

/// `config` with every env and header value replaced by `[REDACTED]`.
fn redact(config: &Value) -> Value {
    let mut copy = config.clone();
    if let Some(obj) = copy.as_object_mut() {
        for field in ["env", "headers"] {
            let Some(values) = obj.get(field).filter(|v| js_truthy(v)).cloned() else {
                continue;
            };
            let names: Map<String, Value> =
                js_keys(&values).into_iter().map(|k| (k, json!(REDACTED))).collect();
            obj.insert(field.into(), Value::Object(names));
        }
    }
    copy
}

/// `String(x)` inside an array join: `null` and a missing element are empty.
fn join_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(v) => js_value_string(v),
    }
}

/// `[config.command, ...(config.args ?? [])]`
fn command_line(config: &Value) -> String {
    let mut parts = vec![join_text(config.get("command"))];
    match config.get("args") {
        Some(Value::Array(a)) => parts.extend(a.iter().map(|x| join_text(Some(x)))),
        Some(Value::String(s)) => parts.extend(s.chars().map(String::from)),
        _ => {}
    }
    parts.join(" ")
}

/// One line for `ppm mcp list`: what runs or where it connects, and the names of its secrets.
fn describe(name: &str, config: &Value) -> String {
    let names_of = |field: &str| match config.get(field) {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => js_keys(v),
    };
    if is_remote(config) {
        let headers = names_of("headers");
        let tail = if headers.is_empty() {
            String::new()
        } else {
            format!("  headers: {}", headers.join(", "))
        };
        return format!("{name}  {} {}{tail}", js_field(config, "type"), js_field(config, "url"));
    }
    let env = names_of("env");
    let tail = if env.is_empty() { String::new() } else { format!("  env: {}", env.join(", ")) };
    format!("{name}  stdio {}{tail}", command_line(config))
}

// =========================================================================
// Commands
// =========================================================================

/// The values for `--env`/`--header` names, typed at the terminal one by one.
fn typed_values(names: &[String], kind: &str, server: &str) -> Map<String, Value> {
    let mut values = Map::new();
    for name in names {
        if !is_secret_name(name) {
            fail(&format!(
                "\"{name}\" is not a {kind} name; give the name only — its value is asked for"
            ));
        }
        let typed = prompt_secret(
            &format!("{kind} {name} for {server}: "),
            &format!("An MCP server's {kind} value"),
            WHERE,
        );
        // `values["__proto__"] = "text"` sets the prototype slot, which ignores a string.
        if name != "__proto__" {
            values.insert(name.clone(), json!(typed));
        }
    }
    values
}

fn edit_from(m: &Matches, name: &str, with_unset: bool) -> Edit {
    let many = |long: &str| m.many(long).map(<[String]>::to_vec).unwrap_or_default();
    // Refused from an AI chat before any value is asked for.
    let command = nonempty(m.value("--command"));
    let url = nonempty(m.value("--url"));
    let ty = m.value("--type").map(str::to_owned);
    let arg = many("--arg");
    if command.is_some() || url.is_some() || !arg.is_empty() || ty.as_deref().is_some_and(|t| !t.is_empty()) {
        refuse_in_ai_chat("An MCP server's command, arguments or address", WHERE);
    }
    let env = typed_values(&many("--env"), "env", name);
    let header = typed_values(&many("--header"), "header", name);
    Edit {
        command,
        arg,
        url,
        ty,
        env,
        header,
        unset_env: if with_unset { many("--unset-env") } else { Vec::new() },
        unset_header: if with_unset { many("--unset-header") } else { Vec::new() },
    }
}

async fn list(client: &mut CliClient, m: &Matches) {
    let servers = mcp(client, "GET", "", None).await;
    let entries = servers.as_array().cloned().unwrap_or_default();
    if m.flag("--json") {
        let redacted: Vec<Value> = entries
            .iter()
            .map(|s| {
                let mut s = s.clone();
                if let Some(o) = s.as_object_mut() {
                    let config = redact(o.get("config").unwrap_or(&Value::Null));
                    o.insert("config".into(), config);
                }
                s
            })
            .collect();
        return println!("{}", pretty_json(&Value::Array(redacted)));
    }
    if entries.is_empty() {
        println!("{C_DIM}No MCP servers.{C_RESET}");
    }
    for s in &entries {
        println!("{}", describe(&js_field(s, "name"), s.get("config").unwrap_or(&Value::Null)));
    }
}

async fn add(client: &mut CliClient, m: &Matches) {
    let name = arg(m, 0);
    let edits = edit_from(m, name, false);
    let config = build_config(None, &edits).unwrap_or_else(|e| fail(&e));
    mcp(client, "POST", "", Some(json!({ "name": name, "config": config }))).await;
    println!("{C_GREEN}Added:{C_RESET} {}", describe(name, &config));
}

async fn edit(client: &mut CliClient, m: &Matches) {
    let name = arg(m, 0);
    // Values are typed first, so a command with no terminal stops before any request.
    let edits = edit_from(m, name, true);
    let held = mcp(client, "GET", &format!("/{}", encode_uri_component(name)), None).await;
    let config = build_config(Some(&held), &edits).unwrap_or_else(|e| fail(&e));
    mcp(
        client,
        "PUT",
        &format!("/{}", encode_uri_component(name)),
        Some(config.clone()),
    )
    .await;
    println!("{C_GREEN}Saved:{C_RESET} {}", describe(name, &config));
}

async fn remove(client: &mut CliClient, m: &Matches) {
    let name = arg(m, 0);
    mcp(client, "DELETE", &format!("/{}", encode_uri_component(name)), None).await;
    println!("{C_GREEN}Removed:{C_RESET} {name}");
}

fn cannot_read(file: &str, why: &str) -> ! {
    fail(&format!("Cannot read {file}: {why}"))
}

/// JavaScript keeps an escaped lone surrogate (`"x\ud800"`) as its own character, so two names
/// differing only in one are two servers there. A Rust string cannot hold it, and swapping it for
/// U+FFFD would merge them (or change a value) without a word, so the file is refused.
fn lone_surrogate_refusal(file: &str, unit: u16) -> String {
    format!(
        "{file} holds a lone UTF-16 surrogate (\\u{unit:04x}) in a name or value, which PPM cannot store; nothing was imported. Remove it and run this again."
    )
}

/// `readServersFile`: the servers a JSON file names, as `Object.entries` lists them.
fn read_servers_file(file: &str) -> Vec<(String, Value)> {
    let bytes = fs::read(file)
        .unwrap_or_else(|e| cannot_read(file, &node_read_error(&e, Path::new(file))));
    let (parsed, lone) = jsc_json::parse_exact(&String::from_utf8_lossy(&bytes))
        .unwrap_or_else(|e| cannot_read(file, &e));
    if let Some(unit) = lone {
        fail(&lone_surrogate_refusal(file, unit));
    }
    // `parsed && typeof parsed === "object" ? parsed : {}`: an array is an object too.
    let root = if parsed.is_object() || parsed.is_array() { parsed } else { json!({}) };
    let servers = match root.get("mcpServers") {
        Some(inner) if inner.is_object() || inner.is_array() => inner.clone(),
        _ => root,
    };
    let entries: Vec<(String, Value)> = match &servers {
        Value::Object(o) => js_ordered(o).into_iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Value::Array(a) => a.iter().enumerate().map(|(i, v)| (i.to_string(), v.clone())).collect(),
        _ => Vec::new(),
    };
    if entries.is_empty() {
        fail(&format!("{file} names no MCP servers"));
    }
    entries
}

async fn import(client: &mut CliClient, m: &Matches) {
    refuse_in_ai_chat("Importing MCP servers", WHERE);
    let Some(file) = m.arg(0).filter(|f| !f.is_empty()) else {
        let r = mcp(client, "POST", "/import", Some(json!({}))).await;
        return println!(
            "{C_GREEN}Imported {}{C_RESET}, skipped {} (from ~/.claude.json)",
            js_field(&r, "imported"),
            js_field(&r, "skipped")
        );
    };
    let servers = read_servers_file(file);
    let listed = mcp(client, "GET", "", None).await;
    let existing: HashSet<String> = listed
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| js_field(s, "name"))
        .collect();
    let mut imported = 0usize;
    for (name, config) in &servers {
        if existing.contains(name) {
            println!("{C_DIM}Kept the existing {name}{C_RESET}");
            continue;
        }
        mcp(client, "POST", "", Some(json!({ "name": name, "config": config }))).await;
        imported += 1;
    }
    println!("{C_GREEN}Imported {imported}{C_RESET} of {}", servers.len());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_with_a_lone_surrogate_is_refused_not_merged() {
        assert_eq!(
            lone_surrogate_refusal("s.json", 0xd800),
            "s.json holds a lone UTF-16 surrogate (\\ud800) in a name or value, which PPM cannot store; nothing was imported. Remove it and run this again."
        );
    }

    fn edit(f: impl FnOnce(&mut Edit)) -> Edit {
        let mut e = Edit::default();
        f(&mut e);
        e
    }

    fn built(existing: Option<Value>, e: &Edit) -> Result<String, String> {
        build_config(existing.as_ref(), e).map(|v| v.to_string())
    }

    #[test]
    fn a_new_local_server_takes_its_command_args_and_typed_env() {
        let e = edit(|e| {
            e.command = Some("npx".into());
            e.arg = vec!["-y".into(), "pkg".into()];
            e.env.insert("TOKEN".into(), json!("s3"));
        });
        assert_eq!(
            built(None, &e).unwrap(),
            r#"{"command":"npx","args":["-y","pkg"],"env":{"TOKEN":"s3"}}"#
        );
    }

    #[test]
    fn a_new_remote_server_defaults_to_http_and_keeps_given_type_even_empty() {
        let e = edit(|e| e.url = Some("https://x.io/mcp".into()));
        assert_eq!(built(None, &e).unwrap(), r#"{"type":"http","url":"https://x.io/mcp"}"#);
        let e = edit(|e| {
            e.url = Some("https://x.io".into());
            e.ty = Some("sse".into());
            e.header.insert("Auth".into(), json!("t"));
        });
        assert_eq!(
            built(None, &e).unwrap(),
            r#"{"type":"sse","url":"https://x.io","headers":{"Auth":"t"}}"#
        );
    }

    #[test]
    fn the_errors_name_what_to_give() {
        assert_eq!(built(None, &Edit::default()).unwrap_err(), "Give --command <cmd> (a local server) or --url <url> (a remote one)");
        let both = edit(|e| {
            e.command = Some("a".into());
            e.url = Some("b".into());
        });
        assert_eq!(built(None, &both).unwrap_err(), "Give --command or --url, not both");
        let bad = edit(|e| e.ty = Some("ws".into()));
        assert_eq!(built(None, &bad).unwrap_err(), "--type is http or sse (a --command server is stdio)");
        let remote = json!({"type":"http","url":"u"});
        let arg = edit(|e| e.arg = vec!["x".into()]);
        assert_eq!(built(Some(remote.clone()), &arg).unwrap_err(), "--arg is for a --command server");
        let env = edit(|e| e.unset_env = vec!["A".into()]);
        assert_eq!(built(Some(remote), &env).unwrap_err(), "--env is for a --command server; a --url server takes --header");
        let local = json!({"command":"c"});
        let ty = edit(|e| e.ty = Some("sse".into()));
        assert_eq!(built(Some(local.clone()), &ty).unwrap_err(), "--type is for a --url server");
        let header = edit(|e| e.unset_header = vec!["H".into()]);
        assert_eq!(built(Some(local), &header).unwrap_err(), "--header is for a --url server; a --command server takes --env");
    }

    #[test]
    fn an_edit_keeps_what_it_is_not_given_and_drops_an_emptied_map() {
        let held = json!({"command":"c","args":["a"],"env":{"A":"1","B":"2"}});
        let e = edit(|e| {
            e.env.insert("C".into(), json!("3"));
            e.unset_env = vec!["A".into()];
        });
        assert_eq!(
            built(Some(held.clone()), &e).unwrap(),
            r#"{"command":"c","args":["a"],"env":{"B":"2","C":"3"}}"#
        );
        let e = edit(|e| e.unset_env = vec!["A".into(), "B".into()]);
        assert_eq!(built(Some(held.clone()), &e).unwrap(), r#"{"command":"c","args":["a"]}"#);
        // A new --command keeps the old args and env when none are given.
        let e = edit(|e| e.command = Some("d".into()));
        assert_eq!(
            built(Some(held), &e).unwrap(),
            r#"{"command":"d","args":["a"],"env":{"A":"1","B":"2"}}"#
        );
        // Switching a local server to --url drops its command, args and env.
        let local = json!({"command":"c","env":{"A":"1"}});
        let e = edit(|e| e.url = Some("https://x".into()));
        assert_eq!(built(Some(local), &e).unwrap(), r#"{"type":"http","url":"https://x"}"#);
    }

    #[test]
    fn redact_and_describe_show_names_only() {
        let config = json!({"command":"c","args":["a","b"],"env":{"TOKEN":"s3"}});
        assert_eq!(redact(&config).to_string(), r#"{"command":"c","args":["a","b"],"env":{"TOKEN":"[REDACTED]"}}"#);
        assert_eq!(describe("srv", &config), "srv  stdio c a b  env: TOKEN");
        let remote = json!({"type":"sse","url":"https://x","headers":{"A":"1","B":"2"}});
        assert_eq!(describe("r", &remote), "r  sse https://x  headers: A, B");
        assert_eq!(describe("bare", &json!({"command":"c"})), "bare  stdio c");
        assert_eq!(describe("odd", &json!({"url":"u"})), "odd  undefined u");
    }

    #[test]
    fn secret_names_are_ascii_identifiers_up_to_128() {
        assert!(is_secret_name("API_KEY"));
        assert!(is_secret_name("x-auth"));
        assert!(is_secret_name("_a"));
        assert!(!is_secret_name(""));
        assert!(!is_secret_name("1A"));
        assert!(!is_secret_name("a b"));
        assert!(!is_secret_name("é"));
        assert!(is_secret_name(&"a".repeat(128)));
        assert!(!is_secret_name(&"a".repeat(129)));
    }

    #[test]
    fn spreading_follows_js() {
        assert_eq!(js_spread(&json!({"a":1})).len(), 1);
        assert_eq!(Value::Object(js_spread(&json!(["x", "y"]))).to_string(), r#"{"0":"x","1":"y"}"#);
        assert_eq!(Value::Object(js_spread(&json!("ab"))).to_string(), r#"{"0":"a","1":"b"}"#);
        assert!(js_spread(&json!(5)).is_empty());
    }
}
