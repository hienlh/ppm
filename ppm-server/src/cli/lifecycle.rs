//! Daemon lifecycle & core ops CLI commands (`b22b8718`):
//! `start`, `stop`, `down`, `restart`, `init`, `open`, `upgrade`, `report`.

use super::{
    client::CliContext,
    profile_argv::command_profile,
    qr,
};
use crate::{
    basic::{settings_store, system_procs::redact_secrets},
    ops::upgrade::{self, VERSION},
    platform::{self, ProcessId},
    storage,
    supervisor::{
        self,
        autostart::{self, AutoStartConfig, AutoStartPlatform},
        edge::parse_bind_ip,
        sd_notify,
        start_reason::{
            clear_restart_request, now_ms, parse_reason_arg, write_ordered_stop,
            write_restart_request,
        },
        state::{self, CmdAction},
        watchdog::{edge_holds_port, is_live_recorded_pid, leftover_pids_to_kill},
    },
};
use regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    env, fs,
    io::{self, BufRead, IsTerminal, Write},
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

const DEFAULT_INIT_PORT: u16 = 3210;
const REPORT_REPO: &str = "hienlh/ppm";

fn fail(msg: &str) -> ! {
    eprintln!("  ✗  {msg}");
    std::process::exit(1);
}

/// Refusal when `stop`/`down`/`restart` targets a non-default profile not served by the live
/// supervisor (`b22b8718:src/cli/utils/supervised-profile-check.ts`).
pub(crate) fn supervised_profile_refusal(profile: Option<&str>, status: &Value) -> Option<String> {
    let p = profile.filter(|s| !s.is_empty())?;
    let served = status["profile"].as_str().filter(|s| !s.is_empty());
    let sup_pid = status["supervisorPid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok());
    if sup_pid.is_some_and(supervisor::is_pid_running) && served == Some(p) {
        return None;
    }
    Some(format!(
        "The PPM on ppm.{p}.db is not supervisor-managed; stop it where it runs."
    ))
}

fn exit_unless_supervised_profile(ctx: &CliContext) {
    let status = state::read_status(&ctx.home);
    if let Some(refusal) = supervised_profile_refusal(ctx.profile.as_deref(), &status) {
        fail(&refusal);
    }
}

fn is_isolated_runtime() -> bool {
    match platform::user_home_dir() {
        Some(h) => autostart::is_isolated_home(&h),
        None => true,
    }
}

fn read_db_host(home: &Path, db_file: &str) -> Result<String, String> {
    let path = home.join(db_file);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok("0.0.0.0".into()),
        Err(e) => return Err(format!("Failed to inspect {}: {e}", path.display())),
        Ok(_) => {}
    }
    let db = storage::open_db_file_readonly(home, db_file)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let has_settings: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='settings')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    if !has_settings {
        return Ok("0.0.0.0".into());
    }
    let host = db
        .query_row("SELECT value FROM settings WHERE key='host'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "0.0.0.0".into());
    Ok(host)
}

fn read_db_auth_enabled(home: &Path, db_file: &str) -> bool {
    let Ok(db) = storage::open_db_file_readonly(home, db_file) else {
        return true;
    };
    settings_store::get(&db, "auth")
        .ok()
        .flatten()
        .and_then(|v| v["enabled"].as_bool())
        .unwrap_or(true)
}

fn caller_description(action: &str, detail: Option<&str>) -> String {
    let pid = std::process::id();
    match detail.filter(|s| !s.trim().is_empty()) {
        Some(d) => format!("ppm {action} ({d}) pid {pid}"),
        None => format!("ppm {action} pid {pid}"),
    }
}

fn append_ppm_log(home: &Path, level: &str, msg: &str) {
    let _ = fs::create_dir_all(home);
    let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if let Ok(mut f) = platform::open_append_create_private_0600(&state::log_file(home)) {
        let _ = writeln!(f, "[{ts}] [{level}] {msg}");
    }
}

fn record_restart_caller(home: &Path, action: &str, detail: Option<&str>) -> String {
    let who = caller_description(action, detail);
    append_ppm_log(home, "INFO", &format!("Restart/stop caller: {who}"));
    who
}

fn port_in_use(host: &str, port: u16) -> bool {
    let ip = parse_bind_ip(host);
    match TcpListener::bind(SocketAddr::new(ip, port)) {
        Ok(l) => {
            drop(l);
            false
        }
        Err(e) => e.kind() == io::ErrorKind::AddrInUse,
    }
}

fn signal_supervisor_cmd(home: &Path, supervisor_pid: u32, action: CmdAction, requested_by: Option<&str>) -> Result<(), String> {
    let _ = state::write_cmd(home, action, requested_by);
    #[cfg(unix)]
    {
        let pid = ProcessId::from_u32(supervisor_pid)
            .ok_or_else(|| format!("invalid supervisor pid {supervisor_pid}"))?;
        let res = match action {
            CmdAction::Upgrade => platform::signal_usr1(pid),
            _ => platform::signal_usr2(pid),
        };
        res.map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    {
        let _ = supervisor_pid;
    }
    Ok(())
}

fn recorded_alive_set(home: &Path, status: &Value) -> HashSet<u32> {
    let written_at = state::status_written_at(home);
    let mut set = HashSet::new();
    for key in ["supervisorPid", "pid", "tunnelPid", "edgePid"] {
        if let Some(pid) = status[key].as_u64().and_then(|n| u32::try_from(n).ok()) {
            if pid > 0 && is_live_recorded_pid(pid, written_at) {
                set.insert(pid);
            }
        }
    }
    set
}

struct LockGuard(PathBuf);
impl Drop for LockGuard {
    fn drop(&mut self) {
        state::release_lock(&self.0);
    }
}

fn spawn_detached_supervisor(
    home: &Path,
    port: u16,
    host: &str,
    profile: Option<&str>,
    share: bool,
    minimal: bool,
) -> Result<u32, String> {
    let exe = env::current_exe().map_err(|e| format!("cannot locate current executable: {e}"))?;
    let mut cmd = Command::new(&exe);
    cmd.arg("__supervise__")
        .arg(port.to_string())
        .arg(host)
        .arg(profile.unwrap_or("_"));
    if share {
        cmd.arg("--share");
    }
    if minimal {
        cmd.arg("--minimal");
    }
    sd_notify::strip_notify_socket_std(&mut cmd);
    cmd.stdin(Stdio::null());

    let log_out = platform::open_append_create_private_0600(&state::log_file(home))
        .map_err(|e| format!("cannot open ppm.log: {e}"))?;
    let log_err = log_out
        .try_clone()
        .map_err(|e| format!("cannot clone ppm.log fd: {e}"))?;
    cmd.stdout(Stdio::from(log_out));
    cmd.stderr(Stdio::from(log_err));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid()` is async-signal-safe and detaches the supervisor from the CLI's
        // controlling terminal / process group so closing the shell does not SIGHUP it.
        unsafe {
            cmd.pre_exec(|| {
                let _ = rustix::process::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
    }

    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn supervisor: {e}"))?;
    Ok(child.id())
}

// ---------------------------------------------------------------------------
// `ppm start`
// ---------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq, Eq)]
struct StartArgs {
    port: Option<u16>,
    profile: Option<String>,
    minimal: bool,
    share: bool,
    help: bool,
}

fn parse_start_args(args: &[String]) -> Result<StartArgs, String> {
    let mut out = StartArgs::default();
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        match tok {
            "-h" | "--help" => {
                out.help = true;
                return Ok(out);
            }
            "--minimal" => out.minimal = true,
            "-s" | "--share" => out.share = true,
            "-p" | "--port" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| format!("{tok} requires a port number"))?;
                let p = raw
                    .parse::<u16>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("invalid port \"{raw}\""))?;
                out.port = Some(p);
                i += 1;
            }
            "--profile" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "--profile requires a value".to_owned())?;
                out.profile = Some(raw.clone());
                i += 1;
            }
            other if other.starts_with("--port=") => {
                let raw = &other["--port=".len()..];
                let p = raw
                    .parse::<u16>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("invalid port \"{raw}\""))?;
                out.port = Some(p);
            }
            other if other.starts_with("--profile=") => {
                out.profile = Some(other["--profile=".len()..].to_owned());
            }
            other => return Err(format!("unknown option '{other}'")),
        }
        i += 1;
    }
    Ok(out)
}

async fn wait_for_server_ready(home: &Path, port: u16) -> Option<u32> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let data = state::read_status(home);
        let st = data["state"].as_str().unwrap_or("");
        let pid = data["pid"].as_u64().and_then(|n| u32::try_from(n).ok());
        if st == "running" && pid.is_some_and(supervisor::is_pid_running) {
            println!("  ✓  Server running (PID: {})", pid.unwrap_or(0));
            println!("  ➜  Local:   http://localhost:{port}/");
            if let Some(url) = data["shareUrl"].as_str().filter(|s| !s.is_empty()) {
                println!("  ➜  Share:   {url}");
            }
            return pid;
        }
    }
    None
}

async fn wait_for_new_supervisor(home: &Path, old_supervisor_pid: u32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let data = state::read_status(home);
        let new_sup = data["supervisorPid"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok());
        let new_srv = data["pid"].as_u64().and_then(|n| u32::try_from(n).ok());
        if let (Some(sup), Some(srv)) = (new_sup, new_srv) {
            if sup != old_supervisor_pid
                && supervisor::is_pid_running(sup)
                && supervisor::is_pid_running(srv)
            {
                println!("  ✓  Upgraded supervisor started (PID: {sup}, server PID: {srv})");
                return true;
            }
        }
    }
    false
}

pub(crate) async fn cmd_start(ctx: &CliContext, args: &[String]) {
    let parsed = match parse_start_args(args) {
        Ok(p) => p,
        Err(e) => fail(&e),
    };
    if parsed.help {
        println!(
            "Usage: ppm start [options]\n\n\
             Start the PPM server (background by default)\n\n\
             Options:\n\
             \x20 --minimal           Minimal workspace: chat, files, editor and settings\n\
             \x20 -p, --port <port>   Port to listen on\n\
             \x20 -s, --share         (deprecated) Tunnel is now always enabled\n\
             \x20 --profile <name>    DB profile name (e.g. 'dev' -> ppm.dev.db)\n\
             \x20 -h, --help          display help for command"
        );
        return;
    }

    let effective_profile = match command_profile(parsed.profile.as_deref(), ctx.profile.as_deref()) {
        Ok(p) => p,
        Err(e) => fail(&e),
    };
    let db_file = storage::db_file_name(effective_profile.as_deref());
    start_daemon(
        &ctx.home,
        &db_file,
        effective_profile.as_deref(),
        parsed.port,
        parsed.share,
        parsed.minimal,
    )
    .await;
}

async fn start_daemon(
    home: &Path,
    db_file: &str,
    profile: Option<&str>,
    port_override: Option<u16>,
    share: bool,
    minimal: bool,
) {
    if let Err(e) = storage::platform_win::create_private_dir_all(home) {
        fail(&e.to_string());
    }
    // Ensure database exists (initializes defaults + auth token if brand new).
    if let Err(e) = storage::open_db_file(home, db_file, None) {
        fail(&e.to_string());
    }

    let config_port = {
        let tmp_ctx = CliContext {
            home: home.to_path_buf(),
            profile: profile.map(str::to_owned),
            db_file: db_file.to_owned(),
            db_path: home.join(db_file),
            strict_instance: None,
        };
        match tmp_ctx.read_db_auth_and_port() {
            Ok((_, _, p)) => p,
            Err(e) => fail(&e),
        }
    };
    let port = port_override.unwrap_or(config_port);
    let host = match read_db_host(home, db_file) {
        Ok(h) => h,
        Err(e) => fail(&e),
    };

    if !state::acquire_lock(home) {
        println!("\n  Another 'ppm start' is already in progress. Exiting.\n");
        std::process::exit(1);
    }
    let _lock = LockGuard(home.to_path_buf());

    // ── Check for existing live supervisor ────────────────────────────────
    let status = state::read_status(home);
    let written_at = state::status_written_at(home);
    if let Some(sup_pid) = status["supervisorPid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
    {
        if sup_pid > 0 && is_live_recorded_pid(sup_pid, written_at) {
            let status_minimal = status["minimalMode"] == true;
            if status_minimal != minimal {
                eprintln!(
                    "  PPM is already running in {} mode.",
                    if status_minimal { "minimal" } else { "full" }
                );
                eprintln!(
                    "  To change mode, run: ppm down && ppm start{}",
                    if minimal { " --minimal" } else { "" }
                );
                std::process::exit(1);
            }
            let st = status["state"].as_str().unwrap_or("");
            let running_ver = status["serverVersion"].as_str().unwrap_or(VERSION);
            match st {
                "stopped" => {
                    println!("  Supervisor is alive (stopped state). Resuming server...");
                    if running_ver != VERSION {
                        println!("  Upgrading: {running_ver} -> {VERSION}");
                        let _ = signal_supervisor_cmd(home, sup_pid, CmdAction::Upgrade, None);
                        if !wait_for_new_supervisor(home, sup_pid).await {
                            fail("Upgrade timed out. Check: ppm logs");
                        }
                    } else {
                        let _ = signal_supervisor_cmd(home, sup_pid, CmdAction::Resume, None);
                        if wait_for_server_ready(home, port).await.is_none() {
                            fail("Resume timed out. Check: ppm logs");
                        }
                    }
                    return;
                }
                "running" => {
                    if running_ver != VERSION {
                        println!("  Supervisor running (v{running_ver}). Upgrading to v{VERSION}...");
                        let _ = signal_supervisor_cmd(home, sup_pid, CmdAction::Upgrade, None);
                        if !wait_for_new_supervisor(home, sup_pid).await {
                            fail("Upgrade timed out. Check: ppm logs");
                        }
                    } else {
                        println!("\n  PPM is already running (PID: {sup_pid}).");
                        println!("  Use 'ppm restart' to reload or 'ppm stop' first.\n");
                    }
                    return;
                }
                "paused" => {
                    println!("  Supervisor is paused (max restarts). Sending resume...");
                    let _ = signal_supervisor_cmd(home, sup_pid, CmdAction::Resume, None);
                    if wait_for_server_ready(home, port).await.is_none() {
                        fail("Resume timed out. Check: ppm logs");
                    }
                    return;
                }
                "upgrading" => {
                    println!("  Supervisor is currently upgrading. Please wait...");
                    return;
                }
                _ => {}
            }
        }
    }

    // ── Reap leftover server/supervisor processes from a previous dead run ─
    let recorded = recorded_alive_set(home, &status);
    let is_alive = |pid: u32| recorded.contains(&pid);
    if status.is_object() && !status.as_object().is_some_and(|m| m.is_empty()) {
        let boot_at = supervisor::machine_uptime_s().map(|u| now_ms() - (u * 1000.0) as i64);
        let leftovers = leftover_pids_to_kill(&status, is_alive, boot_at, written_at);
        let self_pid = std::process::id();
        for p in leftovers.pids {
            if p != self_pid {
                supervisor::kill_process_tree_protecting(p, &[self_pid]);
            }
        }
    }

    // ── Port availability check (preserving a live adopted edge forwarder) ─
    let mut busy = port_in_use(&host, port);
    if busy {
        let listener_pid = supervisor::find_port_listener_pid(port);
        if edge_holds_port(&status, is_alive, listener_pid) {
            let edge_pid = status["edgePid"].as_u64().unwrap_or(0);
            println!("  Port {port} is held by the previous run's edge forwarder (PID {edge_pid}) — keeping it for the new supervisor");
            busy = false;
        }
    }
    if busy {
        for attempt in 1..=4 {
            eprintln!("Port {port} in use, retrying in 1s ({attempt}/4)");
            tokio::time::sleep(Duration::from_secs(1)).await;
            busy = port_in_use(&host, port);
            if !busy {
                break;
            }
        }
    }
    if busy {
        eprintln!("\n  ✗  Port {port} is already in use.");
        eprintln!("     Run 'ppm stop' first or use a different port with --port.\n");
        std::process::exit(1);
    }

    // ── Spawn via system service manager (only when non-isolated) or direct ─
    let isolated = is_isolated_runtime();
    let prev_sup_pid = status["supervisorPid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok());
    let mut started_via_service = false;
    let mut service_start_err: Option<String> = None;

    if !isolated {
        if let (Some(user_home), Some(plat)) = (platform::user_home_dir(), AutoStartPlatform::current()) {
            let auto_status = autostart::get_autostart_status(&user_home, plat);
            if autostart::should_start_via_service(
                plat,
                auto_status.enabled,
                auto_status.running,
                isolated,
            ) {
                let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("ppm"));
                let cfg = AutoStartConfig {
                    port,
                    host: host.to_owned(),
                    share,
                    profile: profile.map(str::to_owned),
                    minimal,
                };
                match autostart::enable_autostart(&user_home, &exe, plat, &cfg, false) {
                    Ok(_) => started_via_service = true,
                    Err(e) => service_start_err = Some(e.to_string()),
                }
            }
        }
    }

    let mut supervisor_pid: u32 = if started_via_service {
        0
    } else {
        match spawn_detached_supervisor(home, port, &host, profile, share, minimal) {
            Ok(pid) => pid,
            Err(e) => fail(&e),
        }
    };

    // Wait up to 15s for status.json to report the live server child.
    let mut server_pid: Option<u32> = None;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let data = state::read_status(home);
        let st_sup = data["supervisorPid"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok());
        let st_srv = data["pid"].as_u64().and_then(|n| u32::try_from(n).ok());
        let fresh = if started_via_service {
            st_sup.is_some() && st_sup != prev_sup_pid
        } else {
            st_sup == Some(supervisor_pid)
        };
        if let (Some(sup), Some(srv)) = (st_sup, st_srv) {
            if fresh && srv > 0 {
                if supervisor_pid == 0 {
                    supervisor_pid = sup;
                }
                server_pid = Some(srv);
                break;
            }
        }
        if supervisor_pid > 0 && !supervisor::is_pid_running(supervisor_pid) {
            eprintln!("  ✗  Supervisor exited immediately after start.");
            eprintln!("     Check logs: ppm logs");
            std::process::exit(1);
        }
    }

    let Some(server_pid) = server_pid else {
        eprintln!("  ✗  Server did not start within 15 seconds.");
        eprintln!("     Check logs: ppm logs");
        if started_via_service {
            eprintln!("     launchd/systemd is still supervising it — check 'ppm status' shortly.");
        } else if let Some(pid) = ProcessId::from_u32(supervisor_pid) {
            let _ = platform::terminate_pid(pid);
        }
        std::process::exit(1);
    };

    let final_status = state::read_status(home);
    let share_url = final_status["shareUrl"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if minimal {
        println!("  Mode: minimal (chat + editor)");
    }
    println!("  Supervisor started (PID: {supervisor_pid}, server PID: {server_pid})\n");
    println!("  ➜  Local:   http://localhost:{port}/");
    if let Some(ref url) = share_url {
        println!("  ➜  Share:   {url}");
        if !read_db_auth_enabled(home, db_file) {
            println!("\n  ⚠  Warning: auth is disabled — your IDE is publicly accessible!");
            println!("     Enable auth: run 'ppm config set auth.enabled true' or restart without --share.");
        }
        if let Some(code) = qr::render_terminal_qr(url, true) {
            println!();
            println!("{code}");
        }
    }
    if let Some(err) = service_start_err {
        eprintln!("  ⚠  Could not start via service manager: {err}");
        eprintln!("     Started directly instead — PPM will stop when this terminal window closes.");
    }
}

// ---------------------------------------------------------------------------
// `ppm stop` & `ppm down`
// ---------------------------------------------------------------------------

fn kill_tracked_pid(pid: u32, label: &str) -> bool {
    let Some(p) = ProcessId::from_u32(pid) else {
        return false;
    };
    if !supervisor::is_pid_running(pid) {
        return false;
    }
    match platform::terminate_pid(p) {
        Ok(()) => {
            println!("  Stopped {label} (PID: {pid})");
            true
        }
        Err(e) => {
            eprintln!("  Failed to stop {label}: {e}");
            false
        }
    }
}

fn mark_status_stopping(home: &Path) {
    let mut patch = serde_json::Map::new();
    patch.insert("state".into(), json!("stopping"));
    let _ = state::update_status(home, &patch);
}

fn cleanup_daemon_files(home: &Path) {
    let _ = fs::remove_file(state::status_file(home));
    let _ = fs::remove_file(state::pid_file(home));
}

async fn stop_via_service_manager_if_live() {
    if is_isolated_runtime() {
        return;
    }
    let (Some(user_home), Some(plat)) = (platform::user_home_dir(), AutoStartPlatform::current()) else {
        return;
    };
    let auto_status = autostart::get_autostart_status(&user_home, plat);
    if !(auto_status.enabled && auto_status.running) {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("systemctl")
            .args(["--user", "stop", "ppm.service"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(uid) = platform::current_uid() {
            let plist = autostart::get_plist_path(&user_home);
            let _ = Command::new("launchctl")
                .args(["bootout", &format!("gui/{uid}"), &plist.to_string_lossy()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}

async fn wait_pid_exit(pid: u32, limit: Duration) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if !supervisor::is_pid_running(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn hard_stop(home: &Path) {
    stop_via_service_manager_if_live().await;

    let status = state::read_status(home);
    let pid_from_file = fs::read_to_string(state::pid_file(home))
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    let supervisor_pid = status["supervisorPid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok());
    let server_pid = status["pid"].as_u64().and_then(|n| u32::try_from(n).ok());
    let tunnel_pid = status["tunnelPid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok());
    let edge_pid = status["edgePid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok());

    if supervisor_pid.is_none()
        && server_pid.is_none()
        && tunnel_pid.is_none()
        && edge_pid.is_none()
        && pid_from_file.is_none()
    {
        println!("No PPM daemon running.");
        cleanup_daemon_files(home);
        return;
    }

    if let Some(sp) = server_pid {
        if supervisor::is_pid_running(sp) {
            write_ordered_stop(home, Some(sp), "ppm stop --kill or ppm down", now_ms());
        }
    }
    mark_status_stopping(home);

    if let Some(sup) = supervisor_pid {
        kill_tracked_pid(sup, "supervisor");
        wait_pid_exit(sup, Duration::from_secs(3)).await;
    } else if let Some(fb) = pid_from_file {
        kill_tracked_pid(fb, "supervisor/server (pidfile)");
        wait_pid_exit(fb, Duration::from_secs(2)).await;
    }

    if let Some(sp) = server_pid {
        kill_tracked_pid(sp, "server");
    }
    if let Some(tp) = tunnel_pid {
        kill_tracked_pid(tp, "tunnel");
    }
    if let Some(ep) = edge_pid {
        kill_tracked_pid(ep, "edge");
    }

    #[cfg(windows)]
    {
        let _ = crate::win_proc_tree::lineage::reap_tracked_descendants(home, &[]);
    }

    cleanup_daemon_files(home);
    println!("PPM stopped.");
}

async fn soft_stop(home: &Path, requested_by: &str) {
    let status = state::read_status(home);
    let Some(sup_pid) = status["supervisorPid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
    else {
        hard_stop(home).await;
        return;
    };

    if !supervisor::is_pid_running(sup_pid) {
        println!("Supervisor not running. Cleaning up.");
        cleanup_daemon_files(home);
        return;
    }

    if status["state"].as_str() == Some("stopped") {
        println!("PPM server is already stopped. Supervisor still alive.");
        println!("Use 'ppm stop --kill' or 'ppm down' to fully shut down.");
        return;
    }

    if let Err(e) = signal_supervisor_cmd(home, sup_pid, CmdAction::SoftStop, Some(requested_by)) {
        eprintln!("  Failed to signal supervisor: {e}");
        return;
    }

    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let data = state::read_status(home);
        if data["state"].as_str() == Some("stopped") {
            println!("PPM server stopped. Supervisor still alive (Cloud WS + tunnel).");
            println!("Use 'ppm start' to restart or 'ppm stop --kill' to fully shut down.");
            return;
        }
    }
    println!("PPM server stop requested.");
}

pub(crate) async fn cmd_stop(ctx: &CliContext, args: &[String], force_kill: bool) {
    let mut kill = force_kill;
    let mut all = false;
    for a in args {
        match a.as_str() {
            "-h" | "--help" => {
                if force_kill {
                    println!("Usage: ppm down [options]\n\nFully shut down PPM (supervisor + server + tunnel)\n\nOptions:\n  -h, --help  display help for command");
                } else {
                    println!("Usage: ppm stop [options]\n\nStop the PPM server (supervisor stays alive)\n\nOptions:\n  -a, --all   Kill all PPM and cloudflared processes (including untracked)\n  --kill      Full shutdown (kills supervisor too)\n  -h, --help  display help for command");
                }
                return;
            }
            "--kill" if !force_kill => kill = true,
            "-a" | "--all" if !force_kill => all = true,
            other => fail(&format!("unknown option '{other}'")),
        }
    }

    if !all {
        exit_unless_supervised_profile(ctx);
    }

    let detail = if all {
        Some("--all")
    } else if kill {
        Some("--kill")
    } else {
        None
    };
    let requested_by = record_restart_caller(&ctx.home, "stop", detail);

    if all {
        println!("  Stopping all PPM and cloudflared processes...\n");
        stop_via_service_manager_if_live().await;
        let status = state::read_status(&ctx.home);
        let mut killed = 0u32;
        if let Some(sp) = status["pid"].as_u64().and_then(|n| u32::try_from(n).ok()) {
            if supervisor::is_pid_running(sp) {
                write_ordered_stop(&ctx.home, Some(sp), "ppm stop --all", now_ms());
            }
        }
        for (field, label) in [
            ("supervisorPid", "supervisor"),
            ("pid", "server"),
            ("tunnelPid", "tunnel"),
            ("edgePid", "edge"),
        ] {
            if let Some(p) = status[field].as_u64().and_then(|n| u32::try_from(n).ok()) {
                if kill_tracked_pid(p, label) {
                    killed += 1;
                }
            }
        }
        if let Ok(raw) = fs::read_to_string(state::pid_file(&ctx.home)) {
            if let Ok(p) = raw.trim().parse::<u32>() {
                if kill_tracked_pid(p, "supervisor/server (pidfile)") {
                    killed += 1;
                }
            }
        }
        #[cfg(windows)]
        {
            let _ = crate::win_proc_tree::lineage::reap_tracked_descendants(&ctx.home, &[]);
        }
        cleanup_daemon_files(&ctx.home);
        println!("\n  Done. Killed 0 cloudflared + {killed} PPM process(es).");
        return;
    }

    if kill {
        hard_stop(&ctx.home).await;
    } else {
        soft_stop(&ctx.home, &requested_by).await;
    }
}

// ---------------------------------------------------------------------------
// `ppm restart`
// ---------------------------------------------------------------------------

pub(crate) async fn cmd_restart(ctx: &CliContext, args: &[String]) {
    let mut force = false;
    let mut reason: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: ppm restart [options]\n\n\
                     Restart the server (keeps tunnel alive)\n\n\
                     Options:\n\
                     \x20 --force          Force resume from paused state\n\
                     \x20 --reason <text>  Why PPM is restarted (watchdog, recycle, or free text)\n\
                     \x20 -h, --help       display help for command"
                );
                return;
            }
            "--force" => force = true,
            "--reason" => {
                let Some(val) = args.get(i + 1) else {
                    fail("--reason requires a value");
                };
                reason = Some(val.clone());
                i += 1;
            }
            other if other.starts_with("--reason=") => {
                reason = Some(other["--reason=".len()..].to_owned());
            }
            other => fail(&format!("unknown option '{other}'")),
        }
        i += 1;
    }

    exit_unless_supervised_profile(ctx);

    // Ignore SIGHUP while restarting so a restart triggered from a PPM terminal completes.
    #[cfg(unix)]
    let _sighup_guard = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();

    let requested_by = record_restart_caller(&ctx.home, "restart", reason.as_deref());
    let status_path = state::status_file(&ctx.home);
    if !status_path.exists() {
        println!("No PPM daemon running. Use 'ppm start' instead.");
        std::process::exit(1);
    }
    let raw = match fs::read_to_string(&status_path) {
        Ok(r) => r,
        Err(_) => {
            println!("Corrupt status file. Use 'ppm stop && ppm start' instead.");
            std::process::exit(1);
        }
    };
    let status: Value = match serde_json::from_str::<Value>(&raw) {
        Ok(v) if v.is_object() => v,
        _ => {
            println!("Corrupt status file. Use 'ppm stop && ppm start' instead.");
            std::process::exit(1);
        }
    };

    let Some(sup_pid) = status["supervisorPid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
    else {
        println!("No supervisor PID found. Use 'ppm stop && ppm start' instead.");
        std::process::exit(1);
    };

    let mut req_reason = parse_reason_arg(reason.as_deref());
    req_reason.requested_by = Some(requested_by.clone());

    if !supervisor::is_pid_running(sup_pid) {
        println!("\n  Supervisor not running (orphaned after sleep, a crash or running out of memory) — recovering, keeping the public tunnel if it is alive...\n");
        let _ = write_restart_request(&ctx.home, &req_reason, now_ms());
        let saved_port = status["port"].as_u64().and_then(|n| u16::try_from(n).ok());
        let saved_profile = status["profile"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let db_file = storage::db_file_name(saved_profile.as_deref());
        start_daemon(
            &ctx.home,
            &db_file,
            saved_profile.as_deref(),
            saved_port,
            true,
            status["minimalMode"] == true,
        )
        .await;
        return;
    }

    let cur_state = status["state"].as_str().unwrap_or("");
    if cur_state == "paused" && !force {
        println!("\n  Server is paused (crashed too many times).");
        println!("  Use 'ppm restart --force' to resume.\n");
        std::process::exit(1);
    }

    if cur_state == "stopped" {
        println!("\n  Server is stopped. Resuming via supervisor...\n");
        let _ = write_restart_request(&ctx.home, &req_reason, now_ms());
        if let Err(e) = signal_supervisor_cmd(&ctx.home, sup_pid, CmdAction::Resume, Some(&requested_by)) {
            eprintln!("  ✗  Failed to signal supervisor: {e}");
            clear_restart_request(&ctx.home);
            std::process::exit(1);
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let data = state::read_status(&ctx.home);
            let pid = data["pid"].as_u64().and_then(|n| u32::try_from(n).ok());
            if data["state"].as_str() == Some("running") && pid.is_some_and(supervisor::is_pid_running) {
                println!("  ✓  Server resumed (PID: {})", pid.unwrap_or(0));
                if let Some(url) = data["shareUrl"].as_str().filter(|s| !s.is_empty()) {
                    println!("  ➜  Share:   {url}");
                }
                return;
            }
        }
        eprintln!("  ⚠  Resume timed out. Check: ppm logs");
        std::process::exit(1);
    }

    let old_server_pid = status["pid"].as_u64().and_then(|n| u32::try_from(n).ok());
    println!("\n  Restarting PPM server via supervisor...");
    println!("  If you're using PPM terminal, wait a few seconds for auto-reconnect.\n");
    let _ = write_restart_request(&ctx.home, &req_reason, now_ms());

    if let Err(e) = signal_supervisor_cmd(&ctx.home, sup_pid, CmdAction::Restart, Some(&requested_by)) {
        eprintln!("  ✗  Failed to signal supervisor: {e}");
        clear_restart_request(&ctx.home);
        std::process::exit(1);
    }

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let data = state::read_status(&ctx.home);
        let new_pid = data["pid"].as_u64().and_then(|n| u32::try_from(n).ok());
        if let Some(pid) = new_pid {
            if Some(pid) != old_server_pid && supervisor::is_pid_running(pid) {
                println!("  ✓  Restart complete (new PID: {pid})");
                if let Some(url) = data["shareUrl"].as_str().filter(|s| !s.is_empty()) {
                    println!("  ➜  Share:   {url}");
                }
                return;
            }
        }
    }

    eprintln!("  ⚠  Restart timed out. Check: ppm logs");
    std::process::exit(1);
}

// ---------------------------------------------------------------------------
// `ppm init`
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct InitArgs {
    port: Option<u16>,
    scan: Option<PathBuf>,
    auth: Option<bool>,
    password: Option<String>,
    device_name: Option<String>,
    share: bool,
    yes: bool,
    help: bool,
}

fn parse_init_args(args: &[String]) -> Result<InitArgs, String> {
    let mut out = InitArgs::default();
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        match tok {
            "-h" | "--help" => {
                out.help = true;
                return Ok(out);
            }
            "-y" | "--yes" => out.yes = true,
            "--no-auth" => out.auth = Some(false),
            "--auth" => out.auth = Some(true),
            "--share" => out.share = true,
            "-p" | "--port" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| format!("{tok} requires a port number"))?;
                let p = raw
                    .parse::<u16>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("invalid port \"{raw}\""))?;
                out.port = Some(p);
                i += 1;
            }
            "-s" | "--scan" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| format!("{tok} requires a directory"))?;
                out.scan = Some(PathBuf::from(raw));
                i += 1;
            }
            "--password" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "--password requires a value".to_owned())?;
                out.password = Some(raw.clone());
                i += 1;
            }
            "--device-name" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "--device-name requires a value".to_owned())?;
                out.device_name = Some(raw.clone());
                i += 1;
            }
            other if other.starts_with("--port=") => {
                let raw = &other["--port=".len()..];
                let p = raw
                    .parse::<u16>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("invalid port \"{raw}\""))?;
                out.port = Some(p);
            }
            other if other.starts_with("--scan=") => {
                out.scan = Some(PathBuf::from(&other["--scan=".len()..]));
            }
            other if other.starts_with("--password=") => {
                out.password = Some(other["--password=".len()..].to_owned());
            }
            other if other.starts_with("--device-name=") => {
                out.device_name = Some(other["--device-name=".len()..].to_owned());
            }
            other => return Err(format!("unknown option '{other}'")),
        }
        i += 1;
    }
    Ok(out)
}

fn machine_hostname() -> String {
    #[cfg(windows)]
    {
        if let Ok(name) = env::var("COMPUTERNAME") {
            if !name.trim().is_empty() {
                return name.trim().to_owned();
            }
        }
    }
    #[cfg(unix)]
    {
        if let Ok(raw) = fs::read_to_string("/etc/hostname") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    if let Ok(out) = Command::new("hostname").output() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return s;
        }
    }
    "localhost".to_owned()
}

fn generate_random_token() -> String {
    let mut bytes = [0u8; 16];
    platform::fill_random_bytes(&mut bytes).expect("OS CSPRNG unavailable");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn prompt_line(prompt: &str, default: &str) -> String {
    if !io::stdin().is_terminal() {
        return default.to_owned();
    }
    print!("  {prompt} [{default}]: ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().lock().read_line(&mut line);
    let trimmed = line.trim();
    if trimmed.is_empty() {
        default.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Scans `root` up to depth 2 for directories containing `.git`, skipping hidden & heavy dirs.
pub(crate) fn scan_for_git_repos(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if dir.join(".git").exists() {
            if let Ok(canon) = fs::canonicalize(dir) {
                out.push(canon);
            } else {
                out.push(dir.to_path_buf());
            }
            return;
        }
        if depth == 0 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with('.') || matches!(s.as_ref(), "node_modules" | "target" | "dist" | "vendor") {
                continue;
            }
            walk(&entry.path(), depth - 1, out);
        }
    }
    let mut repos = Vec::new();
    if root.is_dir() {
        walk(root, 2, &mut repos);
    }
    repos.sort();
    repos.dedup();
    repos
}

pub(crate) fn cmd_init(ctx: &CliContext, args: &[String]) {
    let parsed = match parse_init_args(args) {
        Ok(p) => p,
        Err(e) => fail(&e),
    };
    if parsed.help {
        println!(
            "Usage: ppm init [options]\n\n\
             Interactive setup wizard for PPM\n\n\
             Options:\n\
             \x20 -p, --port <port>      Port number (default: 3210)\n\
             \x20 -s, --scan <dir>       Projects directory to scan\n\
             \x20 --no-auth              Disable authentication\n\
             \x20 --password <password>  Access password\n\
             \x20 --share                Install cloudflared for public sharing\n\
             \x20 -y, --yes              Skip prompts, use defaults + flags\n\
             \x20 -h, --help             display help for command"
        );
        return;
    }

    let non_interactive = parsed.yes || !io::stdin().is_terminal();
    println!("\n  PPM Setup\n");

    let default_host = machine_hostname();
    let device_name = parsed.device_name.unwrap_or_else(|| {
        if non_interactive {
            default_host.clone()
        } else {
            prompt_line("Device name", &default_host)
        }
    });
    let port_val = parsed.port.unwrap_or_else(|| {
        if non_interactive {
            DEFAULT_INIT_PORT
        } else {
            prompt_line("Port", &DEFAULT_INIT_PORT.to_string())
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .unwrap_or(DEFAULT_INIT_PORT)
        }
    });
    let default_scan = platform::user_home_dir().unwrap_or_else(|| PathBuf::from("."));
    let scan_dir = parsed.scan.unwrap_or_else(|| {
        if non_interactive {
            default_scan.clone()
        } else {
            PathBuf::from(prompt_line(
                "Projects directory to scan",
                &default_scan.to_string_lossy(),
            ))
        }
    });
    let auth_enabled = parsed.auth.unwrap_or(true);
    let auth_token = if auth_enabled {
        parsed
            .password
            .filter(|s| !s.is_empty())
            .unwrap_or_else(generate_random_token)
    } else {
        String::new()
    };

    if let Err(e) = storage::platform_win::create_private_dir_all(&ctx.home) {
        fail(&e.to_string());
    }
    let db = storage::open_db_file(&ctx.home, &ctx.db_file, None)
        .unwrap_or_else(|e| fail(&e.to_string()));

    settings_store::put(&db, "device_name", &json!(device_name))
        .unwrap_or_else(|e| fail(&e.to_string()));
    settings_store::put(&db, "port", &json!(port_val))
        .unwrap_or_else(|e| fail(&e.to_string()));
    settings_store::put(&db, "host", &json!("0.0.0.0"))
        .unwrap_or_else(|e| fail(&e.to_string()));
    settings_store::put(&db, "auth", &json!({"enabled": auth_enabled, "token": ""}))
        .unwrap_or_else(|e| fail(&e.to_string()));
    if auth_enabled && !auth_token.is_empty() {
        db.execute("UPDATE auth SET token=?1", [&auth_token])
            .unwrap_or_else(|e| fail(&e.to_string()));
    }

    println!("\n  Scanning {} for git repositories...", scan_dir.display());
    let repos = scan_for_git_repos(&scan_dir);
    let mut existing_paths = HashSet::new();
    let mut existing_names = HashSet::new();
    let mut next_order: i64 = 0;
    if let Ok(mut stmt) = db.prepare("SELECT name, path, sort_order FROM projects") {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        }) {
            for row in rows.flatten() {
                existing_names.insert(row.0);
                existing_paths.insert(row.1);
                next_order = next_order.max(row.2 + 1);
            }
        }
    }
    let mut added = 0usize;
    for repo in &repos {
        let Some(name) = repo.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let path_str = repo.to_string_lossy().into_owned();
        if existing_paths.contains(&path_str) || existing_names.contains(name) {
            continue;
        }
        if db
            .execute(
                "INSERT INTO projects(name, path, sort_order) VALUES(?1, ?2, ?3)",
                rusqlite::params![name, path_str, next_order],
            )
            .is_ok()
        {
            existing_names.insert(name.to_owned());
            existing_paths.insert(path_str);
            next_order += 1;
            added += 1;
        }
    }
    println!(
        "  Found {} repo(s), added {} new project(s).",
        repos.len(),
        added
    );

    println!("\n  ✓ Config saved to {}\n", ctx.db_path.display());
    println!("  Next steps:");
    println!("    ppm start              # Start (daemon, port {port_val})");
    println!("    ppm start -f           # Start in foreground");
    if parsed.share {
        println!("    ppm start --share      # Start + public URL");
    }
    if auth_enabled {
        println!("\n  Access password: {auth_token}");
    }
    println!();
}

// ---------------------------------------------------------------------------
// `ppm open`
// ---------------------------------------------------------------------------

fn spawn_open_url(url: &str, wait_status: bool) -> bool {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg(url);
        c
    } else if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/c", "start", "", url]);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if wait_status {
        cmd.status().is_ok_and(|s| s.success())
    } else {
        cmd.spawn().is_ok()
    }
}

pub(crate) fn cmd_open(ctx: &CliContext, args: &[String]) {
    for a in args {
        match a.as_str() {
            "-h" | "--help" => {
                println!("Usage: ppm open [options]\n\nOpen PPM in browser\n\nOptions:\n  -h, --help  display help for command");
                return;
            }
            other => fail(&format!("unknown option '{other}'")),
        }
    }
    let (_, _, port) = match ctx.read_db_auth_and_port() {
        Ok(v) => v,
        Err(e) => fail(&e),
    };
    let url = format!("http://localhost:{port}");
    println!("Opening {url} ...");
    let _ = spawn_open_url(&url, false);
}

// ---------------------------------------------------------------------------
// `ppm upgrade`
// ---------------------------------------------------------------------------

pub(crate) async fn cmd_upgrade(ctx: &CliContext, args: &[String]) {
    let mut check_only = false;
    for a in args {
        match a.as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: ppm upgrade [options]\n\n\
                     Check for and install PPM updates\n\n\
                     Options:\n\
                     \x20 --check     Only check for updates, don't install\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            "--check" => check_only = true,
            other => fail(&format!("unknown option '{other}'")),
        }
    }

    let (available, latest) = upgrade::check_for_update().await;
    if check_only {
        if available {
            if let Some(ref ver) = latest {
                println!("  Update available: v{VERSION} → v{ver}");
                return;
            }
        }
        println!("  Already on latest version (v{VERSION})");
        return;
    }

    let Some(target_ver) = latest.filter(|_| available) else {
        println!("  Already on latest version (v{VERSION})");
        return;
    };

    println!("  Upgrading from v{VERSION} to v{target_ver}...");
    match upgrade::apply_binary_upgrade(&ctx.home).await {
        Ok(new_ver) => {
            println!("  ✓  Upgraded to v{new_ver}");
            let _ = record_restart_caller(&ctx.home, "upgrade", None);
            if upgrade::signal_supervisor_upgrade(&ctx.home).is_ok() {
                println!("  Restarting PPM...");
            } else {
                println!("  Restart PPM manually with `ppm restart`");
            }
        }
        Err(e) => fail(&format!("Upgrade failed: {e}")),
    }
}

// ---------------------------------------------------------------------------
// `ppm report`
// ---------------------------------------------------------------------------

pub(crate) fn redact_for_bug_report(text: &str) -> String {
    static TUNNEL_RE: OnceLock<Regex> = OnceLock::new();
    let re = TUNNEL_RE.get_or_init(|| {
        Regex::new(r"(?i)\b[a-z0-9-]+\.trycloudflare\.com\b").expect("tunnel regex")
    });
    let redacted = redact_secrets(text);
    re.replace_all(&redacted, "[tunnel].trycloudflare.com")
        .into_owned()
}

pub(crate) fn percent_encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3 / 2);
    for &b in input.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if keep {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn read_recent_logs_for_report(home: &Path, lines: usize) -> String {
    let path = state::log_file(home);
    let Ok(raw) = fs::read_to_string(&path) else {
        return "(no logs)".to_owned();
    };
    let all: Vec<&str> = raw.lines().collect();
    let start = all.len().saturating_sub(lines);
    let tail = all[start..].join("\n");
    if tail.trim().is_empty() {
        "(no logs)".to_owned()
    } else {
        redact_for_bug_report(&tail)
    }
}

pub(crate) fn build_report_url(home: &Path) -> String {
    let logs = read_recent_logs_for_report(home, 30);
    let status_info = fs::read_to_string(state::status_file(home))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| redact_for_bug_report(&s))
        .unwrap_or_else(|| "(not running)".to_owned());
    let os_release = {
        #[cfg(unix)]
        {
            Command::new("uname")
                .arg("-r")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".into())
        }
        #[cfg(not(unix))]
        {
            "windows".to_owned()
        }
    };
    let body = [
        "## Environment",
        &format!("- PPM: v{VERSION}"),
        &format!("- OS: {} {} {}", env::consts::OS, env::consts::ARCH, os_release),
        "- Runtime: ppm-rs",
        "",
        "## Description",
        "<!-- Describe the bug -->",
        "",
        "## Steps to Reproduce",
        "1. ",
        "",
        "## Expected Behavior",
        "",
        "## Daemon Status",
        "```json",
        &status_info,
        "```",
        "",
        "## Recent Logs (last 30 lines)",
        "```",
        &logs,
        "```",
    ]
    .join("\n");

    let title = percent_encode_uri_component("bug: ");
    let encoded_body = percent_encode_uri_component(&body);
    format!("https://github.com/{REPORT_REPO}/issues/new?title={title}&body={encoded_body}")
}

pub(crate) fn cmd_report(ctx: &CliContext, args: &[String]) {
    for a in args {
        match a.as_str() {
            "-h" | "--help" => {
                println!("Usage: ppm report [options]\n\nOpen GitHub issue form pre-filled with system info and recent logs\n\nOptions:\n  -h, --help  display help for command");
                return;
            }
            other => fail(&format!("unknown option '{other}'")),
        }
    }

    let url = build_report_url(&ctx.home);
    println!("  Opening GitHub issue form in browser...\n");
    println!("  Environment info and recent logs will be pre-filled.\n");

    if !spawn_open_url(&url, true) {
        println!("  Could not open browser. Copy this URL:\n");
        println!("  {url}\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervised_profile_refusal_blocks_unmanaged_profiles() {
        let empty = json!({});
        assert!(supervised_profile_refusal(None, &empty).is_none());
        let msg = supervised_profile_refusal(Some("dev"), &empty).unwrap();
        assert!(msg.contains("ppm.dev.db") && msg.contains("not supervisor-managed"));

        // Matching live supervisor PID + profile is allowed.
        let own_pid = std::process::id();
        let matching = json!({ "supervisorPid": own_pid, "profile": "dev" });
        assert!(supervised_profile_refusal(Some("dev"), &matching).is_none());
        // Mismatched profile is refused even when supervisor is alive.
        assert!(supervised_profile_refusal(Some("staging"), &matching).is_some());
    }

    #[test]
    fn parse_start_args_handles_flags_and_rejects_bad_ports() {
        let a: Vec<String> = ["--minimal", "-p", "8483", "--profile", "dev", "--share"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let parsed = parse_start_args(&a).unwrap();
        assert_eq!(
            parsed,
            StartArgs {
                port: Some(8483),
                profile: Some("dev".into()),
                minimal: true,
                share: true,
                help: false,
            }
        );
        let bad: Vec<String> = ["-p", "0"].into_iter().map(str::to_owned).collect();
        assert!(parse_start_args(&bad).is_err());
    }

    #[test]
    fn redact_for_bug_report_masks_secrets_and_quick_tunnels() {
        let raw = "Bearer secret_abc_123 connected to https://fast-owl-99.trycloudflare.com/ws";
        let out = redact_for_bug_report(raw);
        assert!(out.contains("Bearer [REDACTED]"));
        assert!(out.contains("[tunnel].trycloudflare.com"));
        assert!(!out.contains("secret_abc_123"));
        assert!(!out.contains("fast-owl-99"));
    }

    #[test]
    fn build_report_url_encodes_and_redacts_logs() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("ppm.log"),
            "line1 Bearer supersecret999\nline2 https://cool-cat.trycloudflare.com\n",
        )
        .unwrap();
        let url = build_report_url(dir.path());
        assert!(url.starts_with("https://github.com/hienlh/ppm/issues/new?title=bug%3A%20&body="));
        assert!(!url.contains("supersecret999"));
        assert!(!url.contains("cool-cat"));
        assert!(url.contains("%5BREDACTED%5D"));
        assert!(url.contains("%5Btunnel%5D.trycloudflare.com"));
    }

    #[test]
    fn scan_for_git_repos_finds_nested_repos_and_skips_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let repo_a = dir.path().join("alpha");
        let hidden = dir.path().join(".hidden");
        let node_mods = dir.path().join("node_modules/pkg");
        fs::create_dir_all(repo_a.join(".git")).unwrap();
        fs::create_dir_all(hidden.join(".git")).unwrap();
        fs::create_dir_all(node_mods.join(".git")).unwrap();

        let found = scan_for_git_repos(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].file_name().unwrap(), "alpha");
    }

    #[test]
    fn init_non_interactive_seeds_db_and_registers_repos() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-home");
        let scan = dir.path().join("projects");
        fs::create_dir_all(scan.join("demo-app/.git")).unwrap();

        let ctx = CliContext {
            home: home.clone(),
            profile: None,
            db_file: "ppm-rs.db".into(),
            db_path: home.join("ppm-rs.db"),
            strict_instance: None,
        };
        let args: Vec<String> = [
            "--yes",
            "--port",
            "8489",
            "--scan",
            scan.to_str().unwrap(),
            "--password",
            "init-pass-1234",
            "--device-name",
            "test-init-box",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        cmd_init(&ctx, &args);

        let (tok, enabled, port) = ctx.read_db_auth_and_port().unwrap();
        assert_eq!(tok, "init-pass-1234");
        assert!(enabled);
        assert_eq!(port, 8489);

        let db = storage::open_db_file_readonly(&home, "ppm-rs.db").unwrap();
        let projects: Vec<String> = db
            .prepare("SELECT name FROM projects")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(projects, vec!["demo-app"]);
    }
}
