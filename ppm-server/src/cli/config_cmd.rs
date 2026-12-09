//! `ppm config get|set`, as TS 0.27 prints it (`src/cli/commands/config-cmd.ts`):
//! - arguments are checked by Commander first: a bare `ppm config` is the help on stderr with exit 1,
//!   an unknown subcommand is `error: unknown command 'x'`, a missing key `error: missing required argument 'key'`;
//! - the labels carry ANSI colour even when piped (`config get` bolds the key and greens the value);
//! - a key that does not exist lists every key (`Available keys:`), a failure is a red `Error:`.

use super::{
    client::{in_ai_chat, note_direct_write, CliClient, CliContext, ClientError},
    family_help::config_cmd,
    print_banner,
    slice_d::cmdr::{self, Cmd},
};
use crate::{basic::settings_config, ops::upgrade::VERSION, storage};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, time::Duration};

const RESET: &str = "\x1b[0m";
const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const CYAN: &str = "\x1b[36m";
const BOLD: &str = "\x1b[1m";

fn fail(msg: &str) -> ! {
    eprintln!("{RED}Error:{RESET} {msg}");
    std::process::exit(1);
}

/// The settings a fresh database holds, by top-level key (the rest come from the database itself).
const DEFAULT_TOP_KEYS: &[&str] = &[
    "device_name", "update_channel", "port", "host", "log_level", "auth", "query_audit", "session_trace",
    "tunnel", "share_host", "web_browser", "assistant", "ai",
];

/// TS `flattenConfig`: dotted keys for every leaf; an array or `null` is a leaf, `{}` has none.
fn flatten(value: &Value, prefix: &str, out: &mut BTreeMap<String, Value>) {
    let Some(object) = value.as_object() else { return };
    for (k, v) in object {
        let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        if v.is_object() {
            flatten(v, &key, out);
        } else {
            out.insert(key, v.clone());
        }
    }
}

/// The lines `config get` prints for a key that does not exist (stderr line, then stdout lines).
fn not_found_report(key: &str, all: &Value) -> (String, Vec<String>) {
    let mut flat = BTreeMap::new();
    flatten(all, "", &mut flat);
    let mut lines = vec![String::new(), "Available keys:".to_owned()];
    lines.extend(flat.keys().map(|k| format!("  {CYAN}{k}{RESET}")));
    (format!("{RED}Error:{RESET} Config key \"{key}\" not found"), lines)
}

/// What `config get` prints for a found value: JSON for anything that is not a plain scalar
/// (`typeof x === "object"` in TS, so an array and `null` too), else `key = value` in colour.
fn render_value(key: &str, display: &Value) -> String {
    if display.is_object() || display.is_array() || display.is_null() {
        serde_json::to_string_pretty(display).unwrap_or_else(|_| display.to_string())
    } else {
        format!("{BOLD}{key}{RESET} = {GREEN}{}{RESET}", settings_config::js_string(display))
    }
}

fn whole_config(ctx: &CliContext) -> Value {
    let mut tops: Vec<String> = DEFAULT_TOP_KEYS.iter().map(|s| (*s).to_owned()).collect();
    let mut all = serde_json::Map::new();
    if let Ok(db) = storage::open_db_file_readonly(&ctx.home, &ctx.db_file) {
        if let Ok(mut stmt) = db.prepare("SELECT key FROM settings") {
            if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
                tops.extend(rows.flatten());
            }
        }
        for top in tops {
            if let Ok(Some(v)) = settings_config::read_key(&db, &top) {
                all.insert(top, v);
            }
        }
    } else {
        for top in tops {
            if let Some(v) = settings_config::read_default_key(&top) {
                all.insert(top, v);
            }
        }
    }
    Value::Object(all)
}

fn check_arguments(args: &[String]) -> Vec<String> {
    let root = Cmd::program("ppm", "Personal Project Manager — mobile-first web IDE", VERSION).sub(config_cmd());
    let mut argv = vec!["config".to_owned()];
    argv.extend(args.iter().cloned());
    match cmdr::parse(&root, &argv) {
        Ok(matched) => {
            // `path` is [config, <subcommand>]; the operands follow.
            let mut parsed = vec![matched.path[1].clone()];
            parsed.extend(matched.args.iter().cloned());
            parsed
        }
        Err(exit) => exit.emit(),
    }
}

pub(super) async fn run(ctx: CliContext, args: &[String]) {
    // [subcommand, operands…]
    let parsed = check_arguments(args);
    let (sub, operands) = (parsed[0].as_str(), &parsed[1..]);
    print_banner();
    match sub {
        "get" => get(&ctx, &operands[0]),
        "set" => set(ctx, &operands[0], &operands[1]).await,
        other => unreachable!("Commander accepted an unknown config subcommand: {other}"),
    }
}

fn get(ctx: &CliContext, key: &str) {
    if settings_config::is_secret_key(key) {
        println!("(secret — use the API's masked status endpoint)");
        return;
    }
    let value = match fs::symlink_metadata(&ctx.db_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => settings_config::read_default_key(key),
        Err(e) => fail(&format!("Failed to inspect {}: {e}", ctx.db_path.display())),
        Ok(_) => {
            let db = storage::open_db_file_readonly(&ctx.home, &ctx.db_file).unwrap_or_else(|e| fail(&e.to_string()));
            settings_config::read_key(&db, key).unwrap_or_else(|e| fail(&e.1))
        }
    };
    let Some(value) = value else {
        let (error, lines) = not_found_report(key, &whole_config(ctx));
        eprintln!("{error}");
        for line in lines {
            println!("{line}");
        }
        std::process::exit(1);
    };
    // A leaf secret key is answered above; an ancestor of one is redacted all the way down.
    println!("{}", render_value(key, &settings_config::redact_secret_value(key, &value)));
}

async fn set(ctx: CliContext, key: &str, raw: &str) {
    let ai_chat = in_ai_chat();
    if let Some(why) = settings_config::refusal_for(key, ai_chat) {
        fail(&why);
    }
    let mut cli = CliClient::new(ctx);
    match cli
        .request("PUT", "/settings/config-key", Some(json!({"key": key, "value": raw})), Duration::from_secs(30))
        .await
    {
        Ok(data) => {
            let k = data["key"].as_str().unwrap_or(key);
            println!("{GREEN}Updated:{RESET} {k} = {}", settings_config::js_string(&data["value"]));
            if let Some(note) = data["note"].as_str().filter(|s| !s.is_empty()) {
                println!("{CYAN}Note:{RESET} {note}");
            }
        }
        Err(ClientError::ServerDown(_)) => {
            let ctx = cli.context();
            if let Err(e) = note_direct_write(&ctx.db_path) {
                fail(&e.to_string());
            }
            if let Err(e) = storage::platform_win::create_private_dir_all(&ctx.home) {
                fail(&e.to_string());
            }
            let db = storage::open_db_file(&ctx.home, &ctx.db_file, None).unwrap_or_else(|e| fail(&e.to_string()));
            let (val, note) =
                settings_config::write_key_direct(&db, key, &Value::String(raw.to_owned()), ai_chat)
                    .unwrap_or_else(|e| fail(&e.1));
            println!("{GREEN}Updated:{RESET} {key} = {}", settings_config::js_string(&val));
            println!("{CYAN}Saved to:{RESET} {}", ctx.db_path.display());
            // TS says something here only for the tunnel switch (the supervisor holds that one).
            if key == "tunnel.enabled" {
                if let Some(n) = note {
                    println!("{CYAN}Note:{RESET} {n}");
                }
            }
        }
        Err(other) => fail(&other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_found_scalar_is_bold_key_and_green_value_even_when_piped() {
        assert_eq!(render_value("port", &json!(3210)), "\x1b[1mport\x1b[0m = \x1b[32m3210\x1b[0m");
        assert_eq!(render_value("auth.enabled", &json!(true)), "\x1b[1mauth.enabled\x1b[0m = \x1b[32mtrue\x1b[0m");
    }

    #[test]
    fn objects_arrays_and_null_print_as_json() {
        assert_eq!(render_value("auth", &json!({"enabled": true})), "{\n  \"enabled\": true\n}");
        assert_eq!(render_value("assistant.mcp_servers", &json!([])), "[]");
        assert_eq!(render_value("x", &Value::Null), "null");
    }

    #[test]
    fn a_missing_key_lists_every_leaf_key_sorted_in_cyan() {
        let all = json!({ "port": 1, "auth": { "enabled": true, "token": "x" }, "list": [1], "empty": {} });
        let (error, lines) = not_found_report("nope", &all);
        assert_eq!(error, "\x1b[31mError:\x1b[0m Config key \"nope\" not found");
        assert_eq!(
            lines,
            vec![
                "".to_owned(),
                "Available keys:".to_owned(),
                "  \x1b[36mauth.enabled\x1b[0m".to_owned(),
                "  \x1b[36mauth.token\x1b[0m".to_owned(),
                "  \x1b[36mlist\x1b[0m".to_owned(),
                "  \x1b[36mport\x1b[0m".to_owned(),
            ]
        );
    }

    #[test]
    fn accepted_arguments_come_back_as_subcommand_then_operands() {
        assert_eq!(check_arguments(&strings(&["get", "port"])), strings(&["get", "port"]));
        assert_eq!(check_arguments(&strings(&["set", "port", "9090"])), strings(&["set", "port", "9090"]));
    }

    fn refused(args: &[&str]) -> cmdr::Exit {
        let root = Cmd::program("ppm", "", VERSION).sub(config_cmd());
        let mut argv = strings(&["config"]);
        argv.extend(strings(args));
        cmdr::parse(&root, &argv).expect_err("refused")
    }

    #[test]
    fn commander_answers_what_the_hand_written_parser_did_not() {
        // `ppm config` alone: the help on stderr, exit 1.
        let bare = refused(&[]);
        assert_eq!((bare.code, bare.stdout.is_empty()), (1, true));
        assert!(bare.stderr.starts_with("Usage: ppm config [options] [command]"), "{}", bare.stderr);
        assert_eq!(refused(&["frobnicate"]).stderr, "error: unknown command 'frobnicate'\n");
        assert_eq!(refused(&["get"]).stderr, "error: missing required argument 'key'\n");
        assert_eq!(
            refused(&["set", "port"]).stderr,
            "error: missing required argument 'value'\n"
        );
        assert_eq!(
            refused(&["get", "a", "b"]).stderr,
            "error: too many arguments for 'get'. Expected 1 argument but got 2.\n"
        );
    }
}
