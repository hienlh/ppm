//! User-facing `ppm` CLI skeleton, pre-subcommand profile/instance dispatch, and Slice (a)
//! foundation commands (`--version`, `--help`, `status`, `config get|set`).

pub(crate) mod client;
pub(crate) mod discovery;
pub(crate) mod http_loopback;
pub(crate) mod profile_argv;

use crate::{
    basic::settings_config,
    ops::upgrade::VERSION,
    storage,
};
use client::{in_ai_chat, note_direct_write, CliClient, CliContext, ClientError};
use profile_argv::{extract_profile_argv, resolve_cli_profile, PROFILE_ENV};
use serde_json::{json, Value};
use std::{env, fs, path::Path, time::Duration};

/// Returns true when `args` should be handled by the user CLI rather than the default server
/// entrypoint (`ppm-server` with no args starts the server on `PPM_RS_PORT`).
pub fn is_cli_invocation(args: &[String]) -> bool {
    let bin_is_ppm = args
        .first()
        .and_then(|s| Path::new(s).file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|n| {
            let lower = n.to_ascii_lowercase();
            lower == "ppm" || lower == "ppm.exe"
        });
    let Some(first) = args.get(1).map(String::as_str) else {
        return bin_is_ppm;
    };
    matches!(
        first,
        "-h" | "--help" | "help" | "-V" | "--version" | "--profile" | "--instance" | "status" | "config"
    ) || first.starts_with("--profile=")
        || first.starts_with("--instance=")
}

fn print_root_help() {
    println!(
        "Usage: ppm [options] [command]\n\n\
         Personal Project Manager — mobile-first web IDE\n\n\
         Options:\n\
         \x20 -V, --version          output the version number\n\
         \x20 --profile <name>       DB profile name before subcommand (e.g. 'dev' -> ppm.dev.db)\n\
         \x20 --instance <pid|id>    select a specific running PPM server sharing the database\n\
         \x20 -h, --help             display help for command\n\n\
         Commands:\n\
         \x20 status [options]       Show PPM daemon status\n\
         \x20 config <get|set> ...   Get or set PPM configuration\n\
         \x20 autostart ...          Manage auto-start on boot (enable/disable/status)\n\
         \x20 help [command]         display help for command"
    );
}

fn print_banner() {
    println!("  PPM v{VERSION}\n");
}

fn fail(msg: &str) -> ! {
    eprintln!("Error: {msg}");
    std::process::exit(1);
}

pub async fn run(args: &[String]) -> storage::Result<()> {
    let parsed = match extract_profile_argv(args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("✗ {e}");
            std::process::exit(1);
        }
    };
    let env_profile = env::var(PROFILE_ENV).ok();
    let profile = match resolve_cli_profile(parsed.profile.as_deref(), env_profile.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("✗ {e}");
            std::process::exit(1);
        }
    };

    let cmd_args = &parsed.argv[1..];
    let Some(cmd) = cmd_args.first().map(String::as_str) else {
        print_root_help();
        return Ok(());
    };
    match cmd {
        "-V" | "--version" => {
            println!("{VERSION}");
            return Ok(());
        }
        "-h" | "--help" | "help" => {
            print_root_help();
            return Ok(());
        }
        "autostart" => {
            return crate::supervisor::autostart::run_autostart_cli(&parsed.argv);
        }
        "status" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            cmd_status(&ctx, &cmd_args[1..]).await;
            return Ok(());
        }
        "config" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            cmd_config(ctx, &cmd_args[1..]).await;
            return Ok(());
        }
        other => {
            eprintln!("error: unknown command '{other}'");
            std::process::exit(1);
        }
    }
}

async fn probe_health(port: u16) -> bool {
    let Some(target) = http_loopback::parse_loopback_url(&format!("http://127.0.0.1:{port}")) else {
        return false;
    };
    http_loopback::request(&target, "GET", "/api/health", &[], None, Duration::from_secs(3))
        .await
        .is_ok_and(|r| (200..300).contains(&r.status))
}

async fn cmd_status(ctx: &CliContext, args: &[String]) {
    let mut as_json = false;
    for a in args {
        match a.as_str() {
            "--json" => as_json = true,
            "-a" | "--all" => {}
            "-h" | "--help" => {
                println!("Usage: ppm status [options]\n\nShow PPM daemon status\n\nOptions:\n  -a, --all   Show all PPM and cloudflared processes\n  --json      Output as JSON\n  -h, --help  display help for command");
                return;
            }
            other => fail(&format!("unknown option '{other}'")),
        }
    }
    if !as_json {
        print_banner();
    }

    let mut running = false;
    let mut minimal_mode = false;
    let mut pid: Option<u32> = None;
    let mut port: Option<u16> = None;
    let mut host: Option<String> = None;
    let mut share_url: Option<String> = None;
    let mut tunnel_pid: Option<u32> = None;
    let mut tunnel_alive = false;
    let mut supervisor_pid: Option<u32> = None;
    let mut supervisor_alive = false;
    let mut state: Option<String> = None;
    let mut paused_at: Option<String> = None;
    let mut pause_reason: Option<String> = None;
    let mut last_crash_error: Option<String> = None;

    if let Some(data) = ctx.read_supervisor_status() {
        pid = data["pid"].as_u64().and_then(|n| u32::try_from(n).ok());
        running = pid.is_some_and(crate::supervisor::is_pid_running);
        minimal_mode = data["minimalMode"] == true;
        port = data["port"].as_u64().and_then(|n| u16::try_from(n).ok());
        host = data["host"].as_str().map(str::to_owned);
        share_url = data["shareUrl"].as_str().map(str::to_owned);
        tunnel_pid = data["tunnelPid"].as_u64().and_then(|n| u32::try_from(n).ok());
        tunnel_alive = tunnel_pid.is_some_and(crate::supervisor::is_pid_running);
        supervisor_pid = data["supervisorPid"].as_u64().and_then(|n| u32::try_from(n).ok());
        supervisor_alive = supervisor_pid.is_some_and(crate::supervisor::is_pid_running);
        state = data["state"].as_str().map(str::to_owned);
        paused_at = data["pausedAt"].as_str().map(str::to_owned);
        pause_reason = data["pauseReason"].as_str().map(str::to_owned);
        last_crash_error = data["lastCrashError"].as_str().map(str::to_owned);
    } else if let Ok(raw) = fs::read_to_string(ctx.home.join("ppm.pid")) {
        if let Ok(p) = raw.trim().parse::<u32>() {
            pid = Some(p);
            running = crate::supervisor::is_pid_running(p);
        }
    }

    let healthy = match (running, port) {
        (true, Some(p)) => probe_health(p).await,
        _ => false,
    };

    if as_json {
        let out = json!({
            "minimalMode": minimal_mode,
            "running": running,
            "pid": pid,
            "port": port,
            "host": host,
            "shareUrl": share_url,
            "tunnelPid": tunnel_pid,
            "tunnelAlive": tunnel_alive,
            "supervisorPid": supervisor_pid,
            "supervisorAlive": supervisor_alive,
            "state": state,
            "pausedAt": paused_at,
            "pauseReason": pause_reason,
            "lastCrashError": last_crash_error,
            "healthy": healthy,
        });
        println!("{}", serde_json::to_string(&out).unwrap_or_else(|_| out.to_string()));
        return;
    }

    if running {
        println!(
            "  Status: running (pid {}, port {}, healthy: {})",
            pid.unwrap_or(0),
            port.map(|p| p.to_string()).unwrap_or_else(|| "?".into()),
            if healthy { "yes" } else { "no" }
        );
    } else {
        println!("  Status: not running");
    }
}

async fn cmd_config(ctx: CliContext, args: &[String]) {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("Usage: ppm config <get|set> ...\n\nGet or set PPM configuration\n\nCommands:\n  get <key>          Get a config value\n  set <key> <value>  Set a config value");
        return;
    };
    match sub {
        "-h" | "--help" | "help" => {
            println!("Usage: ppm config <get|set> ...\n\nGet or set PPM configuration\n\nCommands:\n  get <key>          Get a config value\n  set <key> <value>  Set a config value");
        }
        "get" => {
            let Some(key) = args.get(1).map(String::as_str) else {
                fail("missing required argument 'key'");
            };
            print_banner();
            if settings_config::is_secret_key(key) {
                println!("(secret — use the API's masked status endpoint)");
                return;
            }
            let value = if ctx.db_path.is_file() {
                let db = storage::open_db_file(&ctx.home, &ctx.db_file, None)
                    .unwrap_or_else(|e| fail(&e.to_string()));
                settings_config::read_key(&db, key).unwrap_or_else(|e| fail(&e.1))
            } else {
                settings_config::read_default_key(key)
            };
            let Some(val) = value else {
                fail(&format!("Config key \"{key}\" not found"));
            };
            let redacted = settings_config::redact_secret_value(key, &val);
            if redacted.is_object() {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&redacted).unwrap_or_else(|_| redacted.to_string())
                );
            } else {
                println!("{key} = {}", settings_config::js_string(&redacted));
            }
        }
        "set" => {
            let (Some(key), Some(raw_val)) = (args.get(1).map(String::as_str), args.get(2).map(String::as_str)) else {
                fail("missing required arguments '<key> <value>'");
            };
            print_banner();
            let ai_chat = in_ai_chat();
            if let Some(why) = settings_config::refusal_for(key, ai_chat) {
                fail(&why);
            }
            let mut cli = CliClient::new(ctx);
            match cli
                .request(
                    "PUT",
                    "/settings/config-key",
                    Some(json!({"key": key, "value": raw_val})),
                    Duration::from_secs(30),
                )
                .await
            {
                Ok(data) => {
                    let k = data["key"].as_str().unwrap_or(key);
                    let v = settings_config::js_string(&data["value"]);
                    println!("Updated: {k} = {v}");
                    if let Some(note) = data["note"].as_str().filter(|s| !s.is_empty()) {
                        println!("Note: {note}");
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
                    let db = storage::open_db_file(&ctx.home, &ctx.db_file, None)
                        .unwrap_or_else(|e| fail(&e.to_string()));
                    let (val, note) = settings_config::write_key_direct(
                        &db,
                        key,
                        &Value::String(raw_val.to_owned()),
                        ai_chat,
                    )
                    .unwrap_or_else(|e| fail(&e.1));
                    println!("Updated: {key} = {}", settings_config::js_string(&val));
                    println!("Saved to: {}", ctx.db_path.display());
                    if let Some(n) = note {
                        println!("Note: {n}");
                    }
                }
                Err(other) => fail(&other.to_string()),
            }
        }
        other => fail(&format!("unknown config subcommand '{other}'")),
    }
}
