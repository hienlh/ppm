//! User-facing `ppm` CLI skeleton, pre-subcommand profile/instance dispatch, and Slice (a)
//! foundation commands (`--version`, `--help`, `status`, `config get|set`).

pub(crate) mod client;
pub(crate) mod direct;
pub(crate) mod discovery;
mod export;
pub(crate) mod http_loopback;
mod lifecycle;
mod leaf_help;
mod logs;
pub(crate) mod profile_argv;
mod projects;
pub(crate) mod qr;
mod skills;
mod slice_c;
pub(crate) mod slice_d;
mod strict_args;
pub(crate) mod unknown_command;

use crate::{
    basic::{settings_config, system_procs::redact_secrets},
    ops::upgrade::VERSION,
    storage,
};
use client::{in_ai_chat, note_direct_write, CliClient, CliContext, ClientError};
use profile_argv::{resolve_cli_profile, ProfileArgv, PROFILE_ENV};
use serde::Serialize;
use serde_json::{json, Value};
use std::{env, fs, path::Path, process::Command, time::Duration};

/// Returns true when `stripped_argv` (after leading `--profile`/`--instance` extraction) names a
/// user-facing CLI subcommand (or empty invocation of the `ppm` binary name).
pub fn is_cli_subcommand(stripped_argv: &[String]) -> bool {
    let bin_is_ppm = stripped_argv
        .first()
        .and_then(|s| Path::new(s).file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|n| {
            let lower = n.to_ascii_lowercase();
            lower == "ppm" || lower == "ppm.exe"
        });
    let Some(first) = stripped_argv.get(1).map(String::as_str) else {
        return bin_is_ppm;
    };
    matches!(
        first,
        "-h" | "--help"
            | "help"
            | "-V"
            | "--version"
            | "status"
            | "config"
            | "start"
            | "stop"
            | "down"
            | "restart"
            | "init"
            | "open"
            | "upgrade"
            | "report"
            | "projects"
            | "logs"
            | "backup"
            | "restore"
            | "autostart"
            | "skills"
            | "export"
    ) || slice_c::COMMANDS.contains(&first)
        || slice_d::owns_command(first)
}

/// Whether the first token names a `ppm <alias>` that an enabled extension contributes
/// (`contributes.cli`). Asked only for a token that is no built-in command, after the built-in
/// check; any trouble reading the extensions answers "no".
pub fn is_extension_alias(parsed: &ProfileArgv) -> bool {
    let Some(first) = parsed.argv.get(1) else {
        return false;
    };
    let env_profile = env::var(PROFILE_ENV).ok();
    let Ok(profile) = resolve_cli_profile(parsed.profile.as_deref(), env_profile.as_deref()) else {
        return false;
    };
    match CliContext::from_profile(profile, parsed.instance.clone()) {
        Ok(ctx) => slice_d::names_extension_alias(&ctx, first),
        Err(_) => false,
    }
}

fn print_root_help(extension_aliases: &str) {
    println!(
        "Usage: ppm [options] [command]\n\n\
         Personal Project Manager — mobile-first web IDE\n\n\
         Options:\n\
         \x20 -V, --version          output the version number\n\
         \x20 --profile <name>       DB profile name before subcommand (e.g. 'dev' -> ppm.dev.db)\n\
         \x20 --instance <pid|id>    select a specific running PPM server sharing the database\n\
         \x20 -h, --help             display help for command\n\n\
         Commands:\n\
         \x20 start [options]        Start the PPM server (background by default)\n\
         \x20 stop [options]         Stop the PPM server (supervisor stays alive)\n\
         \x20 down                   Fully shut down PPM (supervisor + server + tunnel)\n\
         \x20 restart [options]      Restart the server (keeps tunnel alive)\n\
         \x20 status [options]       Show PPM daemon status\n\
         \x20 open                   Open PPM in browser\n\
         \x20 init [options]         Interactive setup wizard for PPM\n\
         \x20 upgrade [options]      Check for and install PPM updates\n\
         \x20 report                 Open GitHub issue form pre-filled with system info\n\
         \x20 logs [options]         View PPM daemon logs, AI-sorted issues, and report drafts\n\
         \x20 config <get|set> ...   Get or set PPM configuration\n\
         \x20 projects ...           Manage registered projects\n\
         \x20 theme ...              Show, pick, import or remove PPM's themes\n\
         \x20 ai ...                 Show or change the AI provider settings\n\
         \x20 keybindings ...        List or change PPM's keyboard shortcuts\n\
         \x20 proxy ...              Show or change the API proxy that lends your accounts to other tools\n\
         \x20 device-name <name>     Name this machine, as PPM's title and PPM Cloud show it (\"\" clears it)\n\
         \x20 settings ...           PPM's file filters and how long it keeps its logs\n\
         \x20 notify ...             What PPM notifies you about, and through which channels\n\
         \x20 telegram-bot ...       The Telegram bot notifications are sent through\n\
         \x20 ppmbot ...             PPM Assistant on Telegram: its switch, bot and connected chats\n\
         \x20 mcp ...                The MCP servers every chat starts with\n\
         \x20 accounts ...           The Claude and Codex accounts chats rotate across\n\
         \x20 backup [options]       Snapshot the PPM config database now\n\
         \x20 restore [options]      Restore the PPM config database from a snapshot\n\
         \x20 skills ...             Manage and inspect discovered skills & commands\n\
         \x20 export ...             Export PPM metadata for external tools (AI agents, editors)\n\
         {slice_c_help}\
         \x20 autostart ...          Manage auto-start on boot (enable/disable/status)\n\
         {extension_aliases}\
         \x20 help [command]         display help for command",
        slice_c_help = slice_c::HELP_LINES
    );
}

fn print_banner() {
    println!("  PPM v{VERSION}\n");
}

fn print_banner_unless_help(args: &[String]) {
    if !args.iter().any(|a| a == "-h" || a == "--help") {
        print_banner();
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("Error: {msg}");
    std::process::exit(1);
}

pub async fn run_parsed(parsed: ProfileArgv) -> storage::Result<()> {
    let env_profile = env::var(PROFILE_ENV).ok();
    let profile = match resolve_cli_profile(parsed.profile.as_deref(), env_profile.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("✗ {e}");
            std::process::exit(1);
        }
    };

    // The root help also lists the `ppm <alias>` commands extensions contribute.
    let alias_help = || -> String {
        CliContext::from_profile(profile.clone(), parsed.instance.clone())
            .map(|ctx| slice_d::extension_alias_help_lines(&ctx))
            .unwrap_or_default()
    };
    let cmd_args = &parsed.argv[1..];
    if let Some(page) = leaf_help::page_for(cmd_args) {
        println!("{page}");
        return Ok(());
    }
    let Some(cmd) = cmd_args.first().map(String::as_str) else {
        print_root_help(&alias_help());
        return Ok(());
    };
    match cmd {
        "-V" | "--version" => {
            println!("{VERSION}");
            return Ok(());
        }
        "-h" | "--help" | "help" => {
            print_root_help(&alias_help());
            return Ok(());
        }
        "autostart" => {
            return crate::supervisor::autostart::run_autostart_cli(&parsed.argv, profile.as_deref());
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
        "start" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            print_banner_unless_help(&cmd_args[1..]);
            lifecycle::cmd_start(&ctx, &cmd_args[1..]).await;
            return Ok(());
        }
        "stop" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            print_banner_unless_help(&cmd_args[1..]);
            lifecycle::cmd_stop(&ctx, &cmd_args[1..], false).await;
            return Ok(());
        }
        "down" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            print_banner_unless_help(&cmd_args[1..]);
            lifecycle::cmd_stop(&ctx, &cmd_args[1..], true).await;
            return Ok(());
        }
        "restart" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            print_banner_unless_help(&cmd_args[1..]);
            lifecycle::cmd_restart(&ctx, &cmd_args[1..]).await;
            return Ok(());
        }
        "init" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            print_banner_unless_help(&cmd_args[1..]);
            lifecycle::cmd_init(&ctx, &cmd_args[1..]).await;
            return Ok(());
        }
        "open" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            print_banner_unless_help(&cmd_args[1..]);
            lifecycle::cmd_open(&ctx, &cmd_args[1..]);
            return Ok(());
        }
        "upgrade" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            print_banner_unless_help(&cmd_args[1..]);
            lifecycle::cmd_upgrade(&ctx, &cmd_args[1..]).await;
            return Ok(());
        }
        "report" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            print_banner_unless_help(&cmd_args[1..]);
            lifecycle::cmd_report(&ctx, &cmd_args[1..]);
            return Ok(());
        }
        "projects" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            projects::cmd_projects(ctx, &cmd_args[1..]).await;
            return Ok(());
        }
        "logs" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            logs::cmd_logs(ctx, &cmd_args[1..]).await;
            return Ok(());
        }
        "backup" => {
            cmd_backup(profile.as_deref(), &cmd_args[1..]);
            return Ok(());
        }
        "restore" => {
            cmd_restore(profile.as_deref(), &cmd_args[1..]);
            return Ok(());
        }
        "skills" => {
            skills::cmd_skills(&cmd_args[1..]);
            return Ok(());
        }
        "export" => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            export::cmd_export(&ctx, &cmd_args[1..]);
            return Ok(());
        }
        cmd if slice_c::COMMANDS.contains(&cmd) => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            slice_c::dispatch(cmd, ctx, &cmd_args[1..]).await;
            return Ok(());
        }
        cmd if slice_d::owns_command(cmd) => {
            let ctx = match CliContext::from_profile(profile, parsed.instance) {
                Ok(c) => c,
                Err(e) => fail(&e),
            };
            slice_d::dispatch(ctx, cmd, &cmd_args[1..]).await;
            return Ok(());
        }
        other => {
            if let Ok(ctx) = CliContext::from_profile(profile, parsed.instance.clone()) {
                if slice_d::names_extension_alias(&ctx, other) {
                    slice_d::run_extension_alias(ctx, other, &cmd_args[1..]).await;
                }
            }
            eprintln!("error: unknown command '{other}'");
            std::process::exit(1);
        }
    }
}

const BACKUP_SPEC: strict_args::Spec =
    strict_args::Spec { command: "backup", flags: &["--json"], operands: 0 };
const RESTORE_SPEC: strict_args::Spec = strict_args::Spec {
    command: "restore",
    flags: &["--list", "--force", "--json"],
    operands: 1,
};

/// Checks a command's options the way Commander does, before the banner or any work: refused
/// options and surplus operands exit 1, `-h`/`-V` answer and return `None`.
fn strict_args_or_exit(
    spec: &strict_args::Spec,
    args: &[String],
    help: &str,
) -> Option<strict_args::Parsed> {
    match strict_args::parse(spec, args) {
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(1);
        }
        Ok(strict_args::Outcome::Help) => {
            println!("{help}");
            None
        }
        Ok(strict_args::Outcome::Version) => {
            println!("{VERSION}");
            None
        }
        Ok(strict_args::Outcome::Run(p)) => Some(p),
    }
}

fn cmd_backup(profile: Option<&str>, args: &[String]) {
    let Some(parsed) = strict_args_or_exit(
        &BACKUP_SPEC,
        args,
        "Usage: ppm backup [options]\n\n\
         Snapshot the PPM config database now\n\n\
         Options:\n\
         \x20 --json      Output as JSON\n\
         \x20 -h, --help  display help for command",
    ) else {
        return;
    };
    let as_json = parsed.has("--json");
    if !as_json {
        print_banner();
    }
    let home = match storage::data_home_path() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Backup failed: {e}");
            std::process::exit(1);
        }
    };
    let db_path = match storage::db_path_for(&home, profile) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("✗ {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = crate::database::backup::run_backup_cli(as_json, &db_path) {
        eprintln!("Backup failed: {e}");
        std::process::exit(1);
    }
}

fn cmd_restore(profile: Option<&str>, args: &[String]) {
    let Some(parsed) = strict_args_or_exit(
        &RESTORE_SPEC,
        args,
        "Usage: ppm restore [options] [backup]\n\n\
         Restore the PPM config database from a snapshot (refused from an AI chat; --list is not)\n\n\
         Arguments:\n\
         \x20 backup      Snapshot filename or path (default: the newest one)\n\n\
         Options:\n\
         \x20 --list      List available snapshots and exit\n\
         \x20 --force     Restore even while PPM is running (stop it first when you can)\n\
         \x20 --json      Output as JSON\n\
         \x20 -h, --help  display help for command",
    ) else {
        return;
    };
    let as_json = parsed.has("--json");
    let list_only = parsed.has("--list");
    if !as_json {
        print_banner();
    }
    let home = match storage::data_home_path() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Restore failed: {e}");
            std::process::exit(1);
        }
    };
    let db_path = match storage::db_path_for(&home, profile) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("✗ {e}");
            std::process::exit(1);
        }
    };
    if !list_only && !in_ai_chat() {
        let _ = storage::data_home();
    }
    if let Err(e) = crate::database::backup::run_restore_cli(
        &crate::database::backup::RestoreCliArgs {
            list: list_only,
            force: parsed.has("--force"),
            json: as_json,
            backup: parsed.operands.first().cloned(),
        },
        &db_path,
    ) {
        if e.starts_with("Restore refused:") || e.starts_with("No snapshot to restore") {
            eprintln!("{e}");
        } else {
            eprintln!("Restore failed: {e}");
        }
        std::process::exit(1);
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ProcessInfo {
    pid: u32,
    command: String,
    args: String,
}

#[cfg(any(not(windows), test))]
fn parse_pgrep_output(output: &str, name: &str) -> Vec<ProcessInfo> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let (pid_str, rest) = trimmed.split_once(' ')?;
            let pid = pid_str.parse::<u32>().ok()?;
            Some(ProcessInfo {
                pid,
                command: name.to_owned(),
                args: rest.to_owned(),
            })
        })
        .collect()
}

fn find_system_processes(name: &str) -> Vec<ProcessInfo> {
    #[cfg(windows)]
    {
        if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Vec::new();
        }
        let script = format!(
            "Get-CimInstance Win32_Process | Where-Object {{ $_.CommandLine -like '*{name}*' }} | ForEach-Object {{ \"$($_.ProcessId)`t$($_.CommandLine)\" }}"
        );
        let Ok(out) = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
        else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&out.stdout);
        return text
            .lines()
            .filter_map(|line| {
                let (pid_str, args) = line.trim().split_once('\t')?;
                let pid = pid_str.parse::<u32>().ok()?;
                if !args.contains(name) {
                    return None;
                }
                Some(ProcessInfo {
                    pid,
                    command: name.to_owned(),
                    args: args.to_owned(),
                })
            })
            .collect();
    }
    #[cfg(not(windows))]
    {
        match Command::new("pgrep").args(["-afl", name]).output() {
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stdout);
                parse_pgrep_output(&text, name)
            }
            Err(_) => Vec::new(),
        }
    }
}

async fn cmd_status(ctx: &CliContext, args: &[String]) {
    let mut as_json = false;
    let mut show_all = false;
    for a in args {
        match a.as_str() {
            "--json" => as_json = true,
            "-a" | "--all" => show_all = true,
            "-h" | "--help" => {
                println!("Usage: ppm status [options]\n\nShow PPM daemon status\n\nOptions:\n  -a, --all   Show all PPM and cloudflared processes\n  --json      Output as JSON\n  -h, --help  display help for command");
                return;
            }
            // Commander expands a short cluster flag by flag: the first unknown flag and everything
            // after it is the unknown option (`-ahx` names `-hx`), refused as `error: …` on stderr.
            other if other.starts_with('-') && !other.starts_with("--") && other.len() > 2 => {
                let flags: Vec<char> = other[1..].chars().collect();
                for (k, c) in flags.iter().enumerate() {
                    if *c == 'a' {
                        show_all = true;
                    } else {
                        let rest: String = flags[k..].iter().collect();
                        eprintln!("error: unknown option '-{rest}'");
                        std::process::exit(1);
                    }
                }
            }
            other => {
                eprintln!("error: unknown option '{other}'");
                std::process::exit(1);
            }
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

    let tracked = json!({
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
    });

    if show_all {
        let ppm_procs = find_system_processes("ppm");
        let cf_procs = find_system_processes("cloudflared");

        if as_json {
            let out = json!({
                "tracked": tracked,
                "ppm": ppm_procs,
                "cloudflared": cf_procs,
            });
            println!("{}", serde_json::to_string(&out).unwrap_or_else(|_| out.to_string()));
            return;
        }

        println!("\n  PPM system processes\n");
        println!("  Tracked daemon:");
        if running {
            println!("    Server:  running (PID: {})", pid.unwrap_or(0));
            if let Some(p) = port {
                println!("    Local:   http://localhost:{p}/");
            }
        } else {
            println!("    Server:  not running");
        }
        if let Some(tpid) = tunnel_pid {
            println!(
                "    Tunnel:  {} (PID: {tpid})",
                if tunnel_alive { "running" } else { "stopped" }
            );
        }
        if let Some(ref url) = share_url {
            println!("    Share:   {url}");
        }

        let server_procs: Vec<&ProcessInfo> = ppm_procs
            .iter()
            .filter(|p| p.args.contains("ppm") && !p.args.contains("pgrep"))
            .collect();
        if !server_procs.is_empty() {
            println!("\n  PPM-related processes ({}):", server_procs.len());
            for p in &server_procs {
                println!("    PID {}  {}", p.pid, redact_secrets(&p.args));
            }
        }
        if !cf_procs.is_empty() {
            println!("\n  Cloudflared processes ({}):", cf_procs.len());
            for p in &cf_procs {
                println!("    PID {}  {}", p.pid, redact_secrets(&p.args));
            }
        }
        if server_procs.is_empty() && cf_procs.is_empty() && !running {
            println!("\n  No PPM or cloudflared processes found.");
        }
        println!();
        return;
    }

    let healthy = match port {
        Some(p) => probe_health(p).await,
        None => false,
    };

    if as_json {
        let mut out = tracked;
        out["healthy"] = json!(healthy);
        println!("{}", serde_json::to_string(&out).unwrap_or_else(|_| out.to_string()));
        return;
    }

    if !running && !tunnel_alive {
        println!("  PPM is not running.");
        return;
    }

    println!("\n  PPM daemon status\n");
    if let Some(spid) = supervisor_pid {
        println!(
            "  Supervisor: {} (PID: {spid})",
            if supervisor_alive { "running" } else { "stopped" }
        );
    }
    println!(
        "  Mode:    {}",
        if minimal_mode {
            "minimal (chat + editor)"
        } else {
            "full"
        }
    );
    let eff_state = state
        .as_deref()
        .unwrap_or(if running { "running" } else { "stopped" });
    if eff_state == "paused" {
        println!(
            "  State:   PAUSED — {}",
            pause_reason.as_deref().unwrap_or("unknown reason")
        );
        if let Some(ref at) = paused_at {
            println!("  Paused:  {at}");
        }
        if let Some(ref err) = last_crash_error {
            println!("  Error:   {err}");
        }
        println!("\n  Resume:  ppm restart --force");
    } else if eff_state == "upgrading" {
        println!("  State:   UPGRADING");
    }
    println!(
        "  Server:  {} (PID: {})",
        if running { "running" } else { "stopped" },
        pid.map(|p| p.to_string()).unwrap_or_else(|| "null".into())
    );
    if let Some(p) = port {
        println!("  Local:   http://localhost:{p}/");
        println!(
            "  Health:  {}",
            if healthy {
                "ok"
            } else {
                "NOT RESPONDING — run: ppm restart"
            }
        );
    }
    if let Some(tpid) = tunnel_pid {
        println!(
            "  Tunnel:  {} (PID: {tpid})",
            if tunnel_alive { "running" } else { "stopped" }
        );
    }
    if let Some(ref url) = share_url {
        println!("  Share:   {url}");
        if let Some(code) = qr::render_terminal_qr(url, false) {
            println!();
            println!("{code}");
        }
    }
    println!();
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
            let value = match fs::symlink_metadata(&ctx.db_path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    settings_config::read_default_key(key)
                }
                Err(e) => fail(&format!("Failed to inspect {}: {e}", ctx.db_path.display())),
                Ok(_) => {
                    let db = storage::open_db_file_readonly(&ctx.home, &ctx.db_file)
                        .unwrap_or_else(|e| fail(&e.to_string()));
                    settings_config::read_key(&db, key).unwrap_or_else(|e| fail(&e.1))
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pgrep_output_extracts_pid_and_args() {
        let sample = "1234 /tools/ppm-server __serve__ 8483 127.0.0.1\n5678 cloudflared tunnel --token=secret123\nbadline\n";
        let procs = parse_pgrep_output(sample, "ppm");
        assert_eq!(procs.len(), 2);
        assert_eq!(procs[0].pid, 1234);
        assert_eq!(procs[0].command, "ppm");
        assert_eq!(procs[0].args, "/tools/ppm-server __serve__ 8483 127.0.0.1");
        assert_eq!(procs[1].pid, 5678);
        assert!(redact_secrets(&procs[1].args).contains("--token=[REDACTED]"));
        assert!(!redact_secrets(&procs[1].args).contains("secret123"));
    }
}
