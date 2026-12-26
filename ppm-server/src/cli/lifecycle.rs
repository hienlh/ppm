//! Daemon lifecycle & core ops CLI commands (`b22b8718`):
//! `start`, `stop`, `down`, `restart`, `init`, `open`, `upgrade`, `report`.

use super::{
    client::CliContext,
    profile_argv::command_profile,
    qr,
};
use crate::{
    basic::{settings_store, system_procs::redact_secrets},
    ops::dev_build,
    ops::upgrade::{self, VERSION},
    platform::{self, ProcessId},
    storage,
    supervisor::{
        self,
        autostart::{self, AutoStartConfig, AutoStartPlatform},
        edge::parse_bind_ip,
        instance_locks,
        process_lock::{self, HoldResult},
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
    io::{self, BufRead, BufReader, IsTerminal, Write},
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

pub(crate) fn read_db_host(home: &Path, db_file: &str) -> Result<String, String> {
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

/// A supervisor status.json does not name still holding this database (the second tree of 09/12/2026, which `ppm
/// stop` could not see): starting would make a second PPM (TS 5884e0be4 + 8e4d7e556). A supervisor just stopped
/// (`ppm down && ppm start`) or just handing over in a self-replace is gone, or named in status.json, within moments,
/// so this waits a little first.
async fn refuse_unnamed_supervisor(home: &Path, db_file: &str) {
    let lock = instance_locks::supervisor_lock_path(home, db_file);
    let unnamed = || {
        let (held, holder) = process_lock::lock_held(&lock);
        let recorded = state::read_status(home)["supervisorPid"].as_u64();
        (held && (holder.is_none() || holder.map(u64::from) != recorded)).then_some(holder)
    };
    let mut sup = unnamed();
    let until = Instant::now() + instance_locks::SUPERVISOR_LOCK_WAIT;
    while sup.is_some() && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(500)).await;
        sup = unnamed();
    }
    let Some(holder) = sup else { return };
    if state::read_status(home)["state"] == "upgrading" {
        let pid = holder.map(|p| format!(" PID {p}")).unwrap_or_default();
        println!("\n  PPM is being upgraded (new supervisor{pid}). Check 'ppm status' in a moment.\n");
        std::process::exit(0);
    }
    let pid = holder.map(|p| format!(" (PID {p})")).unwrap_or_default();
    eprintln!("\n  ✗  A PPM supervisor{pid} is already running on {db_file}, but status.json does not name it.");
    eprintln!("     Starting another would run PPM twice on one database. 'ppm stop --kill' stops it too.\n");
    std::process::exit(1);
}

fn spawn_detached_supervisor(
    home: &Path,
    port: u16,
    host: &str,
    profile: Option<&str>,
    share: bool,
    minimal: bool,
) -> Result<u32, String> {
    let mut args = vec![
        "__supervise__".to_owned(),
        port.to_string(),
        host.to_owned(),
        profile.unwrap_or("_").to_owned(),
    ];
    if share {
        args.push("--share".to_owned());
    }
    if minimal {
        args.push("--minimal".to_owned());
    }
    spawn_detached_process(home, &args)
}

/// Starts `<this binary> <args>` detached from the terminal, its output appended to `ppm.log`.
fn spawn_detached_process(home: &Path, args: &[String]) -> Result<u32, String> {
    let exe = env::current_exe().map_err(|e| format!("cannot locate current executable: {e}"))?;
    let mut cmd = Command::new(&exe);
    cmd.args(args);
    sd_notify::strip_notify_socket_std(&mut cmd);
    cmd.stdin(Stdio::null());

    let log_out = platform::open_append_create_private_0600(&state::log_file(home))
        .map_err(|e| format!("cannot open ppm.log: {e}"))?;
    let log_err = log_out
        .try_clone()
        .map_err(|e| format!("cannot clone ppm.log fd: {e}"))?;
    cmd.stdout(Stdio::from(log_out));
    cmd.stderr(Stdio::from(log_err));
    // Its stderr is `ppm.log`: without this the supervisor wrote every line twice, once to the file and once to stderr.
    cmd.env(crate::supervisor::STDIO_IS_LOG_ENV, "1");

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
        // A piped `ppm start` returned only when the supervisor exited: it inherited the caller's pipe.
        crate::storage::platform_win::clear_std_handles_inherit();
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
    /// `--reason`: why PPM is started, left for the supervisor's start (the restart news says it).
    reason: Option<String>,
}

/// The value of `--reason <text>` / `--reason=<text>` at `args[*i]`, moving `i` past a separate value; `None` when
/// `args[*i]` is not `--reason`.
fn reason_arg(args: &[String], i: &mut usize) -> Option<Result<String, String>> {
    let tok = args[*i].as_str();
    if tok == "--reason" {
        let Some(val) = args.get(*i + 1) else { return Some(Err("--reason requires a value".into())) };
        *i += 1;
        return Some(Ok(val.clone()));
    }
    tok.strip_prefix("--reason=").map(|v| Ok(v.to_owned()))
}

/// Leaves `--reason` for the next server start, as `ppm restart --reason` does: the supervisor takes it when it starts
/// the server, and the PPM Assistant's restart news says it, with who asked. A chat or script that stops or starts PPM
/// names the job and the card it acts on here.
fn leave_reason_arg(home: &Path, reason: &str, requested_by: String) {
    let mut req = parse_reason_arg(Some(reason));
    req.requested_by = Some(requested_by);
    leave_reason(home, &req);
}

fn parse_start_args(args: &[String]) -> Result<StartArgs, String> {
    let mut out = StartArgs::default();
    let mut i = 0;
    while i < args.len() {
        if let Some(reason) = reason_arg(args, &mut i) {
            out.reason = Some(reason?);
            i += 1;
            continue;
        }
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

/// What `ppm start` and `ppm restart` say to a supervisor waiting on data too old to take over
/// (`supervisor::too_old`): the reason it wrote, which holds the steps. Restarting changes nothing until they are done.
fn print_waiting(status: &serde_json::Value) {
    println!("\n  PPM did not start and is waiting:\n");
    for line in status["pauseReason"].as_str().unwrap_or("its data is too old to take over").lines() {
        println!("  {line}");
    }
    println!();
}

/// `ppm restart` while PPM 0.27's supervisor still runs (see `cmd_restart`): SIGUSR1 alone, 0.27's upgrade signal, with
/// no `.supervisor-cmd` (0.27 does not read it on Unix, and this build's supervisor would act on it at its first
/// SIGUSR2), then a wait for a supervisor that is not 0.27's to run a server. The first start imports 0.27's
/// database, hence the longer wait.
#[cfg(unix)]
async fn restart_from_ts(ctx: &CliContext, ts_pid: u32, reason: &crate::assistant::restart_news::StartReason) -> ! {
    println!("\n  PPM 0.27 is still running from before the update: restarting it into v{VERSION}...\n");
    leave_reason(&ctx.home, reason);
    let signalled = ProcessId::from_u32(ts_pid)
        .ok_or_else(|| io::Error::other("invalid pid"))
        .and_then(platform::signal_usr1);
    if let Err(e) = signalled {
        clear_restart_request(&ctx.home);
        fail(&format!("Failed to signal PPM 0.27's supervisor (PID {ts_pid}): {e}"));
    }
    let deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let data = state::read_status(&ctx.home);
        let pid_of = |key: &str| data[key].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|p| *p > 0);
        // 0.27 handed over to a supervisor that found data too old to import: it waits, and says what to do.
        if data["state"].as_str() == Some("waiting")
            && pid_of("supervisorPid").is_some_and(|sup| sup != ts_pid && supervisor::is_pid_running(sup))
        {
            print_waiting(&data);
            std::process::exit(1);
        }
        let (Some(sup), Some(srv)) = (pid_of("supervisorPid"), pid_of("pid")) else { continue };
        if sup != ts_pid
            && supervisor::is_pid_running(sup)
            && supervisor::is_pid_running(srv)
            && !crate::supervisor::ts_upgrade::is_ts_supervisor(sup)
            && data["state"].as_str() == Some("running")
        {
            println!("  ✓  Restart complete: v{VERSION} (supervisor PID: {sup}, server PID: {srv})");
            if let Some(url) = data["shareUrl"].as_str().filter(|s| !s.is_empty()) {
                println!("  ➜  Share:   {url}");
            }
            std::process::exit(0);
        }
    }
    eprintln!("  ⚠  PPM 0.27 did not hand over to v{VERSION} within 90 s. Check: ppm logs");
    std::process::exit(1);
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
        print!("{}", super::family_help::start());
        return;
    }

    let effective_profile = match command_profile(parsed.profile.as_deref(), ctx.profile.as_deref()) {
        Ok(p) => p,
        Err(e) => fail(&e),
    };
    let db_file = match storage::db_file_name(effective_profile.as_deref()) {
        Ok(f) => f,
        Err(e) => fail(&e.to_string()),
    };
    // 0.27's data still to be moved here means `ppm start`'s own import waited (0.27 still runs): the first-run setup
    // must not run as if nothing were configured, nor an open of this version's database answer "run `ppm start`" to
    // the very command typed (ppm/415). Say what to do instead.
    if storage::home_kind() == storage::HomeKind::TsHome
        && storage::ts_adopt::adoption_pending(&ctx.home, &db_file).unwrap_or(false)
    {
        let why = crate::supervisor::ts_upgrade::ts_still_running(&ctx.home)
            .unwrap_or_else(|| "PPM 0.27's data has not been moved to this version yet".into());
        fail(&format!(
            "{why}. Stop PPM 0.27 first (`ppm stop`; if it keeps restarting, `ppm stop --kill`), then run `ppm start` \
             again: it moves 0.27's data into this version. Nothing was changed."
        ));
    }
    // TS 0.27 runs the setup first when nothing is configured. An unreadable database is not
    // "nothing": setup would offer to overwrite it, so that is refused instead.
    match has_existing_config(&ctx.home, &db_file) {
        Ok(true) => {}
        Ok(false) => {
            let init_ctx = CliContext {
                home: ctx.home.clone(),
                profile: effective_profile.clone(),
                db_file: db_file.clone(),
                db_path: ctx.home.join(&db_file),
                strict_instance: None,
            };
            cmd_init(&init_ctx, &[]).await;
        }
        Err(e) => fail(&e),
    }
    if let Some(reason) = parsed.reason.as_deref() {
        let requested_by = record_restart_caller(&ctx.home, "start", Some(reason));
        leave_reason_arg(&ctx.home, reason, requested_by);
    }
    // The tunnel is always on (`-s/--share` is deprecated and ignored): TS sets `share = true`.
    start_daemon(
        &ctx.home,
        &db_file,
        effective_profile.as_deref(),
        parsed.port,
        true,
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
        match tmp_ctx.read_db_port() {
            Ok(p) => p,
            Err(e) => fail(&e),
        }
    };
    let port = port_override.unwrap_or(config_port);
    let host = match read_db_host(home, db_file) {
        Ok(h) => h,
        Err(e) => fail(&e),
    };

    // One start at a time per database (TS 5884e0be4), held until this process exits.
    let _start_lock = match instance_locks::hold_start_lock(home, db_file) {
        HoldResult::Busy { holder_pid } => {
            let by = holder_pid.map(|p| format!(" (PID {p})")).unwrap_or_default();
            println!("\n  Another start of PPM is already in progress{by}. Exiting.\n");
            std::process::exit(1);
        }
        HoldResult::Error(e) => {
            eprintln!("  ⚠  Could not take the start lock ({e}); starting anyway.");
            None
        }
        HoldResult::Held(lock) => Some(lock),
    };
    refuse_unnamed_supervisor(home, db_file).await;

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
                        // Nothing starts: a `--reason` left for this start must not label a later, unrelated one.
                        clear_restart_request(home);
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
                "waiting" => {
                    print_waiting(&status);
                    std::process::exit(1);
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
        // Data too old to take over: the supervisor stays up and waits (`supervisor::too_old`) with no server.
        if fresh && data["state"] == "waiting" {
            print_waiting(&data);
            std::process::exit(1);
        }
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

    // The tunnel needs a little longer than the server: wait for its URL (35 s, as TS does).
    let mut share_url: Option<String> = None;
    if share {
        let deadline = Instant::now() + Duration::from_secs(35);
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let data = state::read_status(home);
            if let Some(url) = data["shareUrl"].as_str().filter(|s| !s.is_empty()) {
                share_url = Some(url.to_owned());
                break;
            }
        }
        if share_url.is_none() {
            eprintln!("  ⚠  Tunnel started but URL not detected yet. Check: ppm status");
        }
    }

    if minimal {
        println!("  Mode: minimal (chat + editor)");
    }
    println!("  Supervisor started (PID: {supervisor_pid}, server PID: {server_pid})\n");
    println!("  ➜  Local:   http://localhost:{port}/");
    if let Some(ref url) = share_url {
        println!("  ➜  Share:   {url}");
        // The quick-tunnel URL rotates on every restart: point at the cloud alias unless linked.
        if crate::network::cloud::get_cloud_device(home).is_none() {
            println!("  ➜  Cloud:   not linked — run 'ppm cloud login' to set up a permanent link");
        }
        if !read_db_auth_enabled(home, db_file) {
            println!("\n  ⚠  Warning: auth is disabled — your IDE is publicly accessible!");
            println!("     Enable auth: run 'ppm config set auth.enabled true' or restart without --share.");
        }
        if let Some(code) = qr::render_terminal_qr(url, true) {
            println!();
            println!("{code}");
        }
    }

    // Boot resilience: tell how the daemon is kept alive, and register it when nothing is.
    if !isolated {
        if let (Some(user_home), Some(plat)) = (platform::user_home_dir(), AutoStartPlatform::current()) {
            let auto_status = autostart::get_autostart_status(&user_home, plat);
            let stale = auto_status.enabled && autostart::is_autostart_unit_stale(&user_home, plat);
            if started_via_service {
                println!(
                    "  ✓  Running under {} — survives terminal close, restarts on crash. Disable: ppm autostart disable",
                    auto_status.platform
                );
            } else if let Some(err) = service_start_err {
                // enable_autostart removed its own files on failure: do not claim auto-restart.
                eprintln!("  ⚠  Could not start via service manager: {err}");
                eprintln!("     Started directly instead — PPM will stop when this terminal window closes.");
                eprintln!("     Fix: ppm stop && ppm autostart enable");
            } else if !auto_status.enabled
                || stale
                || autostart::load_metadata(&user_home).is_some_and(|m| m.config.minimal) != minimal
            {
                let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("ppm"));
                let cfg = AutoStartConfig {
                    port,
                    host: host.to_owned(),
                    share,
                    profile: profile.map(str::to_owned),
                    minimal,
                };
                // skip_start: the supervisor is already running from the direct spawn above.
                if autostart::enable_autostart(&user_home, &exe, plat, &cfg, true).is_ok() {
                    if stale {
                        println!("  ↻  Auto-restart config migrated (Type=notify). Run 'systemctl --user restart ppm.service' to apply.");
                    } else {
                        println!(
                            "  ✓  Auto-restart enabled ({}). Disable: ppm autostart disable",
                            auto_status.platform
                        );
                    }
                }
            }
        }
    }

    println!("  Commands:");
    println!("    ppm restart   Reload config (keeps tunnel URL)");
    println!("    ppm stop      Stop server & tunnel");
    println!("    ppm logs -f   Follow server logs");
    println!();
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

/// `kill_tracked_pid` for a pid some file recorded: skipped when it is no longer that process.
fn kill_recorded_pid(pid: u32, label: &str, status_written: Option<i64>) -> bool {
    is_live_recorded_pid(pid, status_written) && kill_tracked_pid(pid, label)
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

/// The processes `stop --all` goes after, in TS's order (the supervisor first, its children after).
fn stop_all_targets(status: &Value) -> Vec<(u32, &'static str)> {
    [
        ("supervisorPid", "supervisor"),
        ("pid", "server"),
        ("tunnelPid", "tunnel"),
        ("edgePid", "edge"),
    ]
    .into_iter()
    .filter_map(|(field, label)| {
        status[field]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|p| *p > 0)
            .map(|p| (p, label))
    })
    .collect()
}

/// Pids of this user's processes whose *name* is exactly `name` (`pgrep -x -u`, never `-f`: a command
/// line that only mentions the word — `vim cloudflared.yml`, a chat's shell, a container's — is not
/// a match), never this process.
#[cfg(unix)]
fn find_pids_by_name(name: &str) -> Vec<u32> {
    let me = std::process::id();
    let Some(uid) = platform::current_uid() else {
        return Vec::new();
    };
    match Command::new("pgrep").args(["-x", "-u", &uid.to_string(), name]).output() {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().parse::<u32>().ok())
            .filter(|p| *p != me)
            .collect(),
        Err(_) => Vec::new(),
    }
}

#[cfg(windows)]
fn find_pids_by_name(name: &str) -> Vec<u32> {
    let me = std::process::id();
    // The image name, not the command line, for the same reason as `pgrep -x` on Unix.
    let script = format!(
        "Get-CimInstance Win32_Process -Filter \"Name='{name}.exe'\" | ForEach-Object {{ $_.ProcessId }}"
    );
    let mut ps = Command::new("powershell.exe");
    ps.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    crate::hidden_spawn::hide(&mut ps);
    match ps.output() {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().parse::<u32>().ok())
            .filter(|p| *p != me)
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Stops every one of this user's processes named exactly `name`, answering how many it stopped. It
/// matches across the whole machine, so an isolated run (its own `PPM_RS_HOME`) leaves them alone.
fn kill_all_by_name(name: &str) -> u32 {
    if is_isolated_runtime() {
        return 0;
    }
    find_pids_by_name(name)
        .into_iter()
        .filter(|p| kill_tracked_pid(*p, name))
        .count() as u32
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
    // A supervisor holding this database that status.json does not name (two started side by side before the
    // one-supervisor lock, or one whose status was overwritten): nothing else stops it (TS 8e4d7e556).
    let db_file = storage::db_file_name(status["profile"].as_str()).ok();
    let stray_supervisor = db_file
        .as_deref()
        .and_then(|db| instance_locks::supervisor_lock_holder(home, db))
        .filter(|&p| Some(p) != supervisor_pid);

    if supervisor_pid.is_none()
        && server_pid.is_none()
        && tunnel_pid.is_none()
        && edge_pid.is_none()
        && pid_from_file.is_none()
        && stray_supervisor.is_none()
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

    if let Some(stray) = stray_supervisor {
        let db = db_file.as_deref().unwrap_or_default();
        kill_tracked_pid(stray, &format!("supervisor status.json does not name, holding {db}"));
        wait_pid_exit(stray, Duration::from_secs(1)).await;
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
    let mut reason: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        if let Some(r) = reason_arg(args, &mut i) {
            reason = Some(r.unwrap_or_else(|e| fail(&e)));
            i += 1;
            continue;
        }
        let a = &args[i];
        i += 1;
        match a.as_str() {
            "-h" | "--help" => {
                if force_kill {
                    print!("{}", super::family_help::page_of(super::family_help::down_cmd()));
                } else {
                    print!("{}", super::family_help::page_of(super::family_help::stop_cmd()));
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

    let mode = if all {
        Some("--all")
    } else if kill {
        Some("--kill")
    } else {
        None
    };
    let detail = match (mode, reason.as_deref()) {
        (Some(m), Some(r)) => Some(format!("{m}: {r}")),
        (m, r) => m.or(r).map(str::to_owned),
    };
    let requested_by = record_restart_caller(&ctx.home, "stop", detail.as_deref());
    // Why it stops, for the start that follows (a script that swaps the binary in between, an install a chat runs).
    if let Some(r) = reason.as_deref() {
        leave_reason_arg(&ctx.home, r, requested_by.clone());
    }

    if all {
        println!("  Stopping all PPM and cloudflared processes...\n");
        stop_via_service_manager_if_live().await;
        // Every cloudflared on the machine, not only PPM's own: that is what `--all` means in TS.
        let cf_killed = kill_all_by_name("cloudflared");
        let status = state::read_status(&ctx.home);
        if let Some(sp) = status["pid"].as_u64().and_then(|n| u32::try_from(n).ok()) {
            if supervisor::is_pid_running(sp) {
                write_ordered_stop(&ctx.home, Some(sp), "ppm stop --all", now_ms());
            }
        }
        // TS counts every recorded process it tried to stop, not only the ones that were alive. Only
        // a pid that is still the process the files recorded is stopped: one the OS has since given
        // to another program is not ours. (When the OS cannot say when a process started — always on
        // Linux, whose lookup reads no start time — a live pid counts as the recorded one, as for
        // `restart`.) Read before killing: a dying supervisor rewrites them.
        let written_at = state::status_written_at(&ctx.home);
        let mut killed = 0u32;
        for (p, label) in stop_all_targets(&status) {
            kill_recorded_pid(p, label, written_at);
            killed += 1;
        }
        if let Ok(raw) = fs::read_to_string(state::pid_file(&ctx.home)) {
            if let Ok(p) = raw.trim().parse::<u32>() {
                kill_recorded_pid(p, "supervisor/server (pidfile)", written_at);
                killed += 1;
            }
        }
        #[cfg(windows)]
        {
            let _ = crate::win_proc_tree::lineage::reap_tracked_descendants(&ctx.home, &[]);
        }
        cleanup_daemon_files(&ctx.home);
        println!("\n  Done. Killed {cf_killed} cloudflared + {killed} PPM process(es).");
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

/// `ppm restart` leaves the reason for the next start; a failure is a warning, the restart goes on.
fn leave_reason(home: &Path, reason: &crate::assistant::restart_news::StartReason) {
    if let Err(e) = write_restart_request(home, reason, now_ms()) {
        eprintln!("  ⚠  Could not record the restart reason: {e}");
    }
}

/// A `status.json` that names a server but no supervisor (a server started by `__serve__`): stop
/// that server and start it again by itself, as TS's legacy restart does. Never returns.
async fn restart_without_supervisor(ctx: &CliContext, status: &Value) -> ! {
    let Some(old_pid) = status["pid"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|p| *p > 0) else {
        println!("No server PID found. Use 'ppm stop && ppm start' instead.");
        std::process::exit(1);
    };
    let home = &ctx.home;
    let port = status["port"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .or_else(|| ctx.read_db_port().ok())
        .unwrap_or(8080);
    let host = status["host"]
        .as_str()
        .filter(|h| !h.is_empty())
        .map(str::to_owned)
        .or_else(|| read_db_host(home, &ctx.db_file).ok())
        .unwrap_or_else(|| "0.0.0.0".to_owned());
    let profile = status["profile"].as_str().filter(|p| !p.is_empty()).map(str::to_owned);
    let minimal = status["minimalMode"] == true;

    println!("\n  Restarting PPM server...");
    println!("  If you're using PPM terminal, wait a few seconds for auto-reconnect.\n");

    // Only a process that is still the one `status.json` recorded: a pid the OS has since given to
    // another program is not ours to stop.
    if is_live_recorded_pid(old_pid, state::status_written_at(home)) {
        if let Some(p) = ProcessId::from_u32(old_pid) {
            let _ = platform::terminate_pid(p);
        }
        append_ppm_log(home, "INFO", &format!("Restart: killed old server PID {old_pid}"));
        wait_pid_exit(old_pid, Duration::from_secs(5)).await;
    }

    let mut args = vec![
        "__serve__".to_owned(),
        port.to_string(),
        host.clone(),
        profile.clone().unwrap_or_else(|| "_".to_owned()),
    ];
    if minimal {
        args.push("--minimal".to_owned());
    }
    let child = match spawn_detached_process(home, &args) {
        Ok(pid) => pid,
        Err(e) => {
            append_ppm_log(home, "ERROR", &format!("Failed to restart the server: {e}"));
            eprintln!("  ✗  Failed to start server: {e}");
            std::process::exit(1);
        }
    };
    let mut patch = serde_json::Map::new();
    patch.insert("pid".into(), json!(child));
    let _ = state::update_status(home, &patch);
    let _ = fs::write(state::pid_file(home), child.to_string());

    let mut ready = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if super::probe_health(port).await {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    if ready {
        let after = state::read_status(home);
        let mut msg = format!("Restart complete (PID: {child}, port: {port})");
        let tunnel_pid = after["tunnelPid"].as_u64().and_then(|n| u32::try_from(n).ok());
        if let (Some(_), Some(tp)) = (after["shareUrl"].as_str().filter(|s| !s.is_empty()), tunnel_pid) {
            if supervisor::is_pid_running(tp) {
                msg.push_str(" — tunnel alive");
            } else {
                msg.push_str(" — tunnel dead, run 'ppm stop && ppm start --share'");
            }
        }
        append_ppm_log(home, "INFO", &msg);
        println!("  ✓  {msg}");
        std::process::exit(0);
    }
    let msg = if supervisor::is_pid_running(child) {
        format!("Server started but not responding on port {port}. Check: ppm logs")
    } else {
        "Server crashed on startup. Check: ppm logs".to_owned()
    };
    append_ppm_log(home, "ERROR", &msg);
    // TS prints the same line and still exits 0; a failed restart exits 1 here.
    eprintln!("  ✗  {msg}");
    std::process::exit(1);
}

pub(crate) async fn cmd_restart(ctx: &CliContext, args: &[String]) {
    let mut force = false;
    let mut reason: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print!("{}", super::family_help::restart());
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
        .filter(|p| *p > 0)
    else {
        restart_without_supervisor(ctx, &status).await;
    };

    let mut req_reason = parse_reason_arg(reason.as_deref());
    req_reason.requested_by = Some(requested_by.clone());

    if !supervisor::is_pid_running(sup_pid) {
        println!("\n  Supervisor not running (orphaned after sleep, a crash or running out of memory) — recovering, keeping the public tunnel if it is alive...\n");
        leave_reason(&ctx.home, &req_reason);
        let saved_port = status["port"].as_u64().and_then(|n| u16::try_from(n).ok());
        let saved_profile = status["profile"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let db_file = match storage::db_file_name(saved_profile.as_deref()) {
            Ok(f) => f,
            Err(e) => fail(&e.to_string()),
        };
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

    // PPM 0.27's supervisor, still running after `npm i -g` put this build in its package: restarting only its server
    // runs 0.27's server entry, which is gone (13 crashes, then paused), so it is asked to replace itself, as its own
    // updater does. It exits for systemd or launchd to start the unit again, or starts its entry and hands over; both
    // land in this build, which takes over. Paused or not.
    #[cfg(unix)]
    {
        if crate::supervisor::ts_upgrade::is_ts_supervisor(sup_pid) {
            restart_from_ts(ctx, sup_pid, &req_reason).await;
        }
    }

    let cur_state = status["state"].as_str().unwrap_or("");
    if cur_state == "waiting" {
        print_waiting(&status);
        std::process::exit(1);
    }
    if cur_state == "paused" && !force {
        println!("\n  Server is paused (crashed too many times).");
        println!("  Use 'ppm restart --force' to resume.\n");
        std::process::exit(1);
    }

    if cur_state == "stopped" {
        println!("\n  Server is stopped. Resuming via supervisor...\n");
        leave_reason(&ctx.home, &req_reason);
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
    leave_reason(&ctx.home, &req_reason);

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
    share: Option<bool>,
    yes: bool,
    help: bool,
}

const CLAUDE_INIT_MODELS: &[(&str, &str)] = &[
    ("claude-opus-5-6", "Claude Opus 5.6 (balanced, recommended)"),
    ("claude-sonnet-5-6", "Claude Sonnet 5.6 (fast)"),
    ("claude-opus-5-5", "Claude Opus 5.5 (powerful)"),
    ("claude-fable-5-2", "Claude Fable 5.2 (flagship)"),
    ("claude-fable-5-1", "Claude Fable 5.1 (flagship)"),
    ("claude-opus-5", "Claude Opus 5 (most powerful)"),
    ("claude-fable-5", "Claude Fable 5 (flagship)"),
    ("claude-opus-4-8", "Claude Opus 4.8 (powerful)"),
    ("claude-opus-4-7", "Claude Opus 4.7 (powerful)"),
    ("claude-opus-4-6", "Claude Opus 4.6 (powerful)"),
    ("claude-sonnet-5-5", "Claude Sonnet 5.5 (fast)"),
    ("claude-sonnet-5", "Claude Sonnet 5 (fast)"),
    ("claude-sonnet-4-6", "Claude Sonnet 4.6 (fast)"),
    ("claude-haiku-5-5", "Claude Haiku 5.5 (fast, cheap)"),
    ("claude-haiku-4-5", "Claude Haiku 4.5 (cheap)"),
];

const CLAUDE_INIT_EFFORTS: &[(&str, &str)] = &[
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High (recommended)"),
    ("xhigh", "Extra"),
    ("max", "Max"),
];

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
            "--share" => out.share = Some(true),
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

/// Read-only non-initializing check matching TS `hasConfig()` (`Object.keys(getAllConfig()).length > 0`).
fn has_existing_config(home: &Path, db_file: &str) -> Result<bool, String> {
    if !home.join(db_file).exists() {
        return Ok(false);
    }
    let db = storage::open_db_file_readonly(home, db_file).map_err(|e| e.to_string())?;
    let has_settings: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='settings')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if !has_settings {
        return Ok(false);
    }
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM settings", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    Ok(count > 0)
}

fn prompt_input<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt: &str,
    default: &str,
) -> String {
    let _ = write!(writer, "  {prompt} [{default}]: ");
    let _ = writer.flush();
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => default.to_owned(),
        Ok(_) => {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                default.to_owned()
            } else {
                trimmed.to_owned()
            }
        }
    }
}

fn prompt_confirm<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt: &str,
    default: bool,
) -> bool {
    let hint = if default { "Y/n" } else { "y/N" };
    loop {
        let _ = write!(writer, "  {prompt} [{hint}]: ");
        let _ = writer.flush();
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return default,
            Ok(_) => match line.trim().to_ascii_lowercase().as_str() {
                "" => return default,
                "y" | "yes" | "true" => return true,
                "n" | "no" | "false" => return false,
                _ => {
                    let _ = writeln!(writer, "  Please answer y or n.");
                }
            },
        }
    }
}

#[cfg(unix)]
mod tty_echo {
    use rustix::termios::{tcgetattr, tcsetattr, LocalModes, OptionalActions, Termios};
    use std::{
        cell::UnsafeCell,
        ffi::c_int,
        io,
        os::fd::{AsFd, BorrowedFd},
        sync::atomic::{AtomicBool, Ordering},
    };

    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;
    const SIG_DFL: usize = 0;
    const SIG_ERR: usize = usize::MAX;

    extern "C" {
        fn signal(sig: c_int, handler: usize) -> usize;
        fn raise(sig: c_int) -> c_int;
    }

    struct SavedTermiosCell(UnsafeCell<Option<Termios>>);
    unsafe impl Sync for SavedTermiosCell {}

    static SAVED_ACTIVE: AtomicBool = AtomicBool::new(false);
    static SAVED_TERMIOS: SavedTermiosCell = SavedTermiosCell(UnsafeCell::new(None));

    extern "C" fn restore_echo_on_signal(sig: c_int) {
        if SAVED_ACTIVE.swap(false, Ordering::AcqRel) {
            unsafe {
                if let Some(ref orig) = *SAVED_TERMIOS.0.get() {
                    let stdin = BorrowedFd::borrow_raw(0);
                    let _ = tcsetattr(stdin, OptionalActions::Now, orig);
                }
            }
        }
        unsafe {
            signal(sig, SIG_DFL);
            raise(sig);
        }
    }

    pub(super) struct EchoGuard {
        orig: Termios,
        prev_sigint: usize,
        prev_sigterm: usize,
    }

    impl EchoGuard {
        pub(super) fn disable_stdin_echo() -> Result<Self, String> {
            let stdin = io::stdin();
            let orig = tcgetattr(stdin.as_fd())
                .map_err(|e| format!("Failed to read terminal attributes for hidden password input: {e}"))?;
            let mut no_echo = orig.clone();
            no_echo
                .local_modes
                .remove(LocalModes::ECHO | LocalModes::ECHONL);

            unsafe {
                *SAVED_TERMIOS.0.get() = Some(orig.clone());
            }
            SAVED_ACTIVE.store(true, Ordering::Release);

            let handler = restore_echo_on_signal as *const () as usize;
            let (prev_sigint, prev_sigterm) = match install_signal_handlers(
                handler,
                |sig, h| unsafe { signal(sig, h) },
            ) {
                Ok(prev) => prev,
                Err(e) => {
                    SAVED_ACTIVE.store(false, Ordering::Release);
                    unsafe {
                        *SAVED_TERMIOS.0.get() = None;
                    }
                    return Err(e);
                }
            };

            if let Err(e) = tcsetattr(stdin.as_fd(), OptionalActions::Now, &no_echo) {
                restore_signal_handlers(prev_sigint, prev_sigterm, |sig, h| unsafe {
                    signal(sig, h)
                });
                SAVED_ACTIVE.store(false, Ordering::Release);
                unsafe {
                    *SAVED_TERMIOS.0.get() = None;
                }
                return Err(format!(
                    "Failed to disable terminal echo for password input: {e}"
                ));
            }

            Ok(Self {
                orig,
                prev_sigint,
                prev_sigterm,
            })
        }
    }

    pub(super) fn install_signal_handlers<F>(
        handler: usize,
        mut set_signal: F,
    ) -> Result<(usize, usize), String>
    where
        F: FnMut(c_int, usize) -> usize,
    {
        let prev_sigint = set_signal(SIGINT, handler);
        if prev_sigint == SIG_ERR {
            return Err("Failed to install SIGINT handler for hidden password input".into());
        }
        let prev_sigterm = set_signal(SIGTERM, handler);
        if prev_sigterm == SIG_ERR {
            let _ = set_signal(SIGINT, prev_sigint);
            return Err("Failed to install SIGTERM handler for hidden password input".into());
        }
        Ok((prev_sigint, prev_sigterm))
    }

    pub(super) fn restore_signal_handlers<F>(
        prev_sigint: usize,
        prev_sigterm: usize,
        mut set_signal: F,
    ) where
        F: FnMut(c_int, usize) -> usize,
    {
        let _ = set_signal(SIGINT, prev_sigint);
        let _ = set_signal(SIGTERM, prev_sigterm);
    }

    impl Drop for EchoGuard {
        fn drop(&mut self) {
            let stdin = io::stdin();
            let _ = tcsetattr(stdin.as_fd(), OptionalActions::Now, &self.orig);
            restore_signal_handlers(self.prev_sigint, self.prev_sigterm, |sig, h| unsafe {
                signal(sig, h)
            });
            SAVED_ACTIVE.store(false, Ordering::Release);
            unsafe {
                *SAVED_TERMIOS.0.get() = None;
            }
        }
    }
}

#[cfg(windows)]
mod tty_echo {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const ENABLE_ECHO_INPUT: u32 = 0x0004;
    const INVALID_HANDLE_VALUE: isize = -1;

    extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> isize;
        fn GetConsoleMode(h_console_handle: isize, lp_mode: *mut u32) -> i32;
        fn SetConsoleMode(h_console_handle: isize, dw_mode: u32) -> i32;
        fn SetConsoleCtrlHandler(
            handler_routine: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }

    static SAVED_ACTIVE: AtomicBool = AtomicBool::new(false);
    static SAVED_MODE: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn restore_console_ctrl(_ctrl_type: u32) -> i32 {
        if SAVED_ACTIVE.swap(false, Ordering::AcqRel) {
            let h = GetStdHandle(STD_INPUT_HANDLE);
            if h != 0 && h != INVALID_HANDLE_VALUE {
                let _ = SetConsoleMode(h, SAVED_MODE.load(Ordering::Acquire));
            }
        }
        0
    }

    pub(super) struct EchoGuard {
        handle: isize,
        orig_mode: u32,
    }

    impl EchoGuard {
        pub(super) fn disable_stdin_echo() -> Result<Self, String> {
            unsafe {
                let handle = GetStdHandle(STD_INPUT_HANDLE);
                if handle == 0 || handle == INVALID_HANDLE_VALUE {
                    return Err(
                        "Failed to acquire console input handle for hidden password input".into(),
                    );
                }
                let mut orig_mode: u32 = 0;
                if GetConsoleMode(handle, &mut orig_mode) == 0 {
                    return Err("Failed to read console mode for hidden password input".into());
                }
                SAVED_MODE.store(orig_mode, Ordering::Release);
                SAVED_ACTIVE.store(true, Ordering::Release);
                if SetConsoleCtrlHandler(Some(restore_console_ctrl), 1) == 0 {
                    SAVED_ACTIVE.store(false, Ordering::Release);
                    return Err(
                        "Failed to install console control handler for hidden password input"
                            .into(),
                    );
                }
                if SetConsoleMode(handle, orig_mode & !ENABLE_ECHO_INPUT) == 0 {
                    let _ = SetConsoleCtrlHandler(Some(restore_console_ctrl), 0);
                    SAVED_ACTIVE.store(false, Ordering::Release);
                    return Err(
                        "Failed to disable console echo for password input".into(),
                    );
                }
                Ok(Self { handle, orig_mode })
            }
        }
    }

    impl Drop for EchoGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = SetConsoleMode(self.handle, self.orig_mode);
                let _ = SetConsoleCtrlHandler(Some(restore_console_ctrl), 0);
                SAVED_ACTIVE.store(false, Ordering::Release);
            }
        }
    }
}

type EchoGuardFactory = Box<dyn FnMut() -> Result<Box<dyn std::any::Any>, String>>;

fn prompt_password<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt: &str,
    tty_echo_guard: &mut Option<EchoGuardFactory>,
) -> Result<String, String> {
    // On a real terminal, disable echo BEFORE writing the prompt or reading any input.
    // If guard setup fails, abort immediately so no prompt is shown and zero input is consumed.
    let echo_guard = match tty_echo_guard.as_mut() {
        Some(disable) => Some(disable()?),
        None => None,
    };
    let _ = write!(writer, "  {prompt} ");
    let _ = writer.flush();
    let mut line = String::new();
    let res = reader.read_line(&mut line);
    let hid = echo_guard.is_some();
    drop(echo_guard);
    if hid {
        let _ = writeln!(writer);
        let _ = writer.flush();
    }
    Ok(match res {
        Ok(0) | Err(_) => String::new(),
        Ok(_) => line.trim_end_matches(&['\r', '\n'][..]).to_owned(),
    })
}

fn prompt_port<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt: &str,
    default: u16,
) -> u16 {
    loop {
        let _ = write!(writer, "  {prompt} [{default}]: ");
        let _ = writer.flush();
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return default,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    return default;
                }
                if trimmed.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(p) = trimmed.parse::<u16>() {
                        if p > 0 {
                            return p;
                        }
                    }
                }
                let _ = writeln!(writer, "  Enter valid port (1-65535)");
            }
        }
    }
}

fn prompt_max_turns<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt: &str,
    default: u32,
) -> u32 {
    loop {
        let _ = write!(writer, "  {prompt} [{default}]: ");
        let _ = writer.flush();
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return default,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    return default;
                }
                if trimmed.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(n) = trimmed.parse::<u32>() {
                        if (1..=500).contains(&n) {
                            return n;
                        }
                    }
                }
                let _ = writeln!(writer, "  Enter 1-500");
            }
        }
    }
}

fn prompt_select<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt: &str,
    choices: &[(&str, &str)],
    default_value: &str,
) -> String {
    let _ = writeln!(writer, "  {prompt}");
    for (idx, (val, label)) in choices.iter().enumerate() {
        let mark = if *val == default_value { " [default]" } else { "" };
        let _ = writeln!(writer, "    {}. {label}{mark}", idx + 1);
    }
    loop {
        let _ = write!(
            writer,
            "  Select [1-{} or value, default: {default_value}]: ",
            choices.len()
        );
        let _ = writer.flush();
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return default_value.to_owned(),
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    return default_value.to_owned();
                }
                if let Ok(n) = trimmed.parse::<usize>() {
                    if n >= 1 && n <= choices.len() {
                        return choices[n - 1].0.to_owned();
                    }
                }
                if let Some((val, _)) = choices
                    .iter()
                    .find(|(v, _)| v.eq_ignore_ascii_case(trimmed))
                {
                    return (*val).to_owned();
                }
                let _ = writeln!(
                    writer,
                    "  Invalid choice (enter 1-{} or a listed value)",
                    choices.len()
                );
            }
        }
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

pub(crate) async fn cmd_init(ctx: &CliContext, args: &[String]) {
    if let Some(why) = init_refusal(args, super::ai_chat_shell::AiShellMarks::from_env()) {
        fail(why);
    }
    let mut tty_echo_guard: Option<EchoGuardFactory> = io::stdin().is_terminal().then(|| {
        Box::new(|| {
            tty_echo::EchoGuard::disable_stdin_echo()
                .map(|g| Box::new(g) as Box<dyn std::any::Any>)
        }) as EchoGuardFactory
    });
    let mut reader = BufReader::new(io::stdin());
    let mut writer = io::stdout();
    if let Err(e) =
        run_init_with_io(ctx, args, &mut reader, &mut writer, &mut tty_echo_guard).await
    {
        fail(&e);
    }
}

/// `ppm init` refuses in an AI chat's shell: every run that gets past its help writes `auth` (`--password`, the
/// password it prompts for or generates, `--no-auth`), and `ppm start` on an unconfigured database runs it too. Advisory:
/// it keys on the shell's marks (`ai_chat_shell`). A malformed command line is left to the parser's own error.
fn init_refusal(args: &[String], marks: super::ai_chat_shell::AiShellMarks) -> Option<&'static str> {
    if !marks.in_ai_chat() {
        return None;
    }
    match parse_init_args(args) {
        Ok(parsed) if parsed.help => None,
        Ok(_) => Some(super::ai_chat_shell::ACCESS_TOKEN_REFUSAL),
        Err(_) => None,
    }
}

async fn run_init_with_io<R: BufRead, W: Write>(
    ctx: &CliContext,
    args: &[String],
    reader: &mut R,
    writer: &mut W,
    tty_echo_guard: &mut Option<EchoGuardFactory>,
) -> Result<(), String> {
    let parsed = parse_init_args(args)?;
    if parsed.help {
        let _ = write!(writer, "{}", super::family_help::init());
        return Ok(());
    }

    let non_interactive = parsed.yes;

    // Check if already initialized (strictly read-only; never mutates DB if declined).
    if !non_interactive && has_existing_config(&ctx.home, &ctx.db_file)? {
        let overwrite = prompt_confirm(
            reader,
            writer,
            "PPM is already configured. Re-initialize? (this will overwrite your config)",
            false,
        );
        if !overwrite {
            let _ = writeln!(writer, "  Cancelled.");
            return Ok(());
        }
    }

    let _ = writeln!(writer, "\n  🔧 PPM Setup\n");

    // 1. Device name
    let default_host = machine_hostname();
    let device_name = parsed.device_name.unwrap_or_else(|| {
        if non_interactive {
            default_host.clone()
        } else {
            prompt_input(
                reader,
                writer,
                "Device name (shown in UI to identify this machine):",
                &default_host,
            )
        }
    });

    // 2. Port
    let port_val = parsed.port.unwrap_or_else(|| {
        if non_interactive {
            DEFAULT_INIT_PORT
        } else {
            prompt_port(reader, writer, "Port:", DEFAULT_INIT_PORT)
        }
    });

    // 3. Scan directory
    let default_scan = platform::user_home_dir().unwrap_or_else(|| PathBuf::from("."));
    let scan_dir = parsed.scan.unwrap_or_else(|| {
        if non_interactive {
            default_scan.clone()
        } else {
            PathBuf::from(prompt_input(
                reader,
                writer,
                "Projects directory to scan:",
                &default_scan.to_string_lossy(),
            ))
        }
    });

    // 4. Auth
    let auth_enabled = parsed.auth.unwrap_or_else(|| {
        if non_interactive {
            true
        } else {
            prompt_confirm(reader, writer, "Enable authentication?", true)
        }
    });

    // 5. Password (if auth enabled)
    let auth_token = if auth_enabled {
        let chosen = match parsed.password {
            Some(pw) => pw,
            None if non_interactive => generate_random_token(),
            None => prompt_password(
                reader,
                writer,
                "Set access password (leave empty to auto-generate):",
                tty_echo_guard,
            )?,
        };
        if chosen.is_empty() {
            generate_random_token()
        } else {
            chosen
        }
    } else {
        String::new()
    };

    // 6. Share (install cloudflared)
    let want_share = parsed.share.unwrap_or_else(|| {
        if non_interactive {
            false
        } else {
            prompt_confirm(
                reader,
                writer,
                "Install cloudflared for public sharing (--share)?",
                false,
            )
        }
    });

    // 7. Advanced AI settings
    let mut ai_model = "claude-opus-5-6".to_owned();
    let mut ai_effort = "high".to_owned();
    let mut ai_max_turns: u32 = 100;
    let mut ai_api_key_env = "ANTHROPIC_API_KEY".to_owned();

    if !non_interactive {
        let want_advanced =
            prompt_confirm(reader, writer, "Configure advanced AI settings?", false);
        if want_advanced {
            ai_model = prompt_select(
                reader,
                writer,
                "AI model:",
                CLAUDE_INIT_MODELS,
                "claude-opus-5-6",
            );
            ai_effort = prompt_select(
                reader,
                writer,
                "Thinking effort:",
                CLAUDE_INIT_EFFORTS,
                "high",
            );
            ai_max_turns = prompt_max_turns(reader, writer, "Max turns per chat:", 100);
            ai_api_key_env = prompt_input(
                reader,
                writer,
                "API key env variable:",
                "ANTHROPIC_API_KEY",
            );
        }
    }

    // Apply config (never overwrites `host`, preserves `ai.new_chat_provider_mode`).
    storage::platform_win::create_private_dir_all(&ctx.home).map_err(|e| e.to_string())?;
    {
        let db = storage::open_db_file(&ctx.home, &ctx.db_file, None).map_err(|e| e.to_string())?;

        let new_chat_provider_mode = settings_store::get(&db, "ai")
            .map_err(|e| e.to_string())?
            .and_then(|v| {
                v.get("new_chat_provider_mode")
                    .and_then(Value::as_str)
                    .filter(|m| matches!(*m, "default" | "follow-focus"))
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "follow-focus".to_owned());

        settings_store::put(&db, "device_name", &json!(device_name)).map_err(|e| e.to_string())?;
        settings_store::put(&db, "port", &json!(port_val)).map_err(|e| e.to_string())?;
        settings_store::put(&db, "auth", &json!({"enabled": auth_enabled, "token": ""}))
            .map_err(|e| e.to_string())?;
        if auth_enabled && !auth_token.is_empty() {
            db.execute("UPDATE auth SET token=?1", [&auth_token])
                .map_err(|e| e.to_string())?;
        }
        settings_store::put(
            &db,
            "ai",
            &json!({
                "default_provider": "claude",
                "new_chat_provider_mode": new_chat_provider_mode,
                "providers": {
                    "claude": {
                        "type": "agent-sdk",
                        "api_key_env": ai_api_key_env,
                        "model": ai_model,
                        "effort": ai_effort,
                        "max_turns": ai_max_turns,
                    }
                }
            }),
        )
        .map_err(|e| e.to_string())?;

        let _ = writeln!(
            writer,
            "\n  Scanning {} for git repositories...",
            scan_dir.display()
        );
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
                let _ = crate::chat::internal::rehome(&db, name, &path_str, &ctx.home);
                existing_names.insert(name.to_owned());
                existing_paths.insert(path_str);
                next_order += 1;
                added += 1;
            }
        }
        let _ = writeln!(
            writer,
            "  Found {} repo(s), added {} new project(s).",
            repos.len(),
            added
        );
    }

    // Install cloudflared if requested (matching TS `ensureCloudflared()`).
    if want_share {
        let _ = writeln!(writer, "\n  Installing cloudflared...");
        let _ = writer.flush();
        crate::network::cloudflared::ensure_cloudflared(&ctx.home)
            .await
            .map_err(|e| format!("Failed to install cloudflared: {e}"))?;
        let _ = writeln!(writer, "  ✓ cloudflared ready");
    }

    let _ = writeln!(writer, "\n  ✓ Config saved to {}\n", ctx.db_path.display());
    let _ = writeln!(writer, "  Next steps:");
    let _ = writeln!(
        writer,
        "    ppm start              # Start (daemon, port {port_val})"
    );
    let _ = writeln!(writer, "    ppm start -f           # Start in foreground");
    if want_share {
        let _ = writeln!(writer, "    ppm start --share      # Start + public URL");
    }
    if auth_enabled {
        let _ = writeln!(writer, "\n  Access password: {auth_token}");
    }
    let _ = writeln!(writer);
    Ok(())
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
    // Only the first argument is read: help leaves, anything else is refused.
    if let Some(a) = args.first() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("Usage: ppm open [options]\n\nOpen PPM in browser\n\nOptions:\n  -h, --help  display help for command");
                return;
            }
            other => fail(&format!("unknown option '{other}'")),
        }
    }
    let port = match ctx.read_db_port() {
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
    let mut from_local: Option<String> = None;
    // `Some(None)`: `--rollback` alone, back to the recorded release.
    let mut rollback: Option<Option<String>> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => {
                println!(
                    "Usage: ppm upgrade [options]\n\n\
                     Check for and install PPM updates\n\n\
                     Options:\n\
                     \x20 --check               Only check for updates, don't install\n\
                     \x20 --from-local <path>   Build the PPM checkout at <path> and install it in place of the\n\
                     \x20                       release (dev channel)\n\
                     \x20 --rollback [version]  Go back: leave a dev build (to the release it replaced, or the\n\
                     \x20                       version named), or a release folder's previous build\n\
                     \x20 -h, --help            display help for command"
                );
                return;
            }
            "--check" => check_only = true,
            "--from-local" => match args.get(i + 1) {
                Some(path) => {
                    from_local = Some(path.clone());
                    i += 1;
                }
                None => fail("option '--from-local <path>' argument missing"),
            },
            "--rollback" => match args.get(i + 1).filter(|v| !v.starts_with('-')) {
                Some(version) => {
                    rollback = Some(Some(version.clone()));
                    i += 1;
                }
                None => rollback = Some(None),
            },
            _ if a.starts_with("--from-local=") => from_local = Some(a["--from-local=".len()..].to_owned()),
            _ if a.starts_with("--rollback=") => rollback = Some(Some(a["--rollback=".len()..].to_owned())),
            other => fail(&format!("unknown option '{other}'")),
        }
        i += 1;
    }
    if from_local.is_some() && rollback.is_some() {
        fail("--from-local and --rollback go one way each — pass one of them.");
    }
    if from_local.is_some() {
        return dev_channel_cmd(ctx, from_local, None);
    }
    if let Some(version) = rollback {
        // A dev build (recorded, or the running binary carries its marker), or a version named: the dev channel's
        // way back. Otherwise the build a release-folder upgrade kept.
        let exe = std::env::current_exe().ok();
        let dev = version.is_some()
            || dev_build::read_dev_channel_state(&ctx.home).is_some()
            || exe.as_deref().and_then(dev_build::running_dev_build).is_some();
        if dev {
            return dev_channel_cmd(ctx, None, version);
        }
        cmd_upgrade_rollback(ctx);
        return;
    }

    // `update_channel` of this command's own database (`ppm config set update_channel beta`); a
    // missing or unreadable database is the stable channel, as it is for the server's check.
    let channel = storage::open_db_file_readonly(&ctx.home, &ctx.db_file)
        .map(|db| upgrade::read_update_channel_from_db(&db))
        .unwrap_or(upgrade::UpdateChannel::Stable);
    let check = upgrade::check_for_update(channel).await;
    let channel_name = check.channel.as_str();
    let up_to_date = format!("  Already on the newest {channel_name} version (v{VERSION})");
    if check_only {
        if check.available {
            if let Some(ref ver) = check.latest {
                println!("  Update available on the {channel_name} channel: v{VERSION} → v{ver}");
                return;
            }
        }
        println!("{up_to_date}");
        if let Some(ref why) = check.not_offered {
            println!("  {why}");
        }
        return;
    }

    let Some(target_ver) = check.latest.filter(|_| check.available) else {
        println!("{up_to_date}");
        if let Some(ref why) = check.not_offered {
            println!("  {why}");
        }
        return;
    };

    println!("  Upgrading from v{VERSION} to v{target_ver}...");
    match upgrade::apply_binary_upgrade(&ctx.home, channel).await {
        Ok(new_ver) => {
            let _ = record_restart_caller(&ctx.home, "upgrade", None);
            match upgrade::signal_supervisor_upgrade(&ctx.home) {
                Ok(()) => println!("  ✓  v{new_ver} is ready. Restarting PPM..."),
                // A staged release folder or a pending Windows install is applied only by the supervisor.
                Err(e) if upgrade::undo_pending_upgrade(&ctx.home) => {
                    fail(&format!("PPM's supervisor could not be told ({e}); nothing was changed. Start PPM and run this again"))
                }
                Err(_) => {
                    println!("  ✓  Upgraded to v{new_ver}");
                    println!("  Restart PPM manually with `ppm restart`");
                }
            }
        }
        Err(e) => fail(&format!("Upgrade failed: {e}")),
    }
}

/// `ppm upgrade --rollback`: stages the build a release-folder upgrade kept (`ops::release_upgrade`) and hands the
/// swap to the supervisor, as an upgrade does.
fn cmd_upgrade_rollback(ctx: &CliContext) {
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| crate::ops::release_upgrade::release_folder(&exe)) else {
        fail("Going back is offered for a release folder only; reinstall the previous version with the tool that installed PPM");
    };
    if crate::ops::release_upgrade::staged(&dir).is_some() {
        fail("An upgrade is already waiting for the supervisor; try again in a minute");
    }
    match crate::ops::release_upgrade::stage_previous(&dir, &ctx.home) {
        Ok(version) => {
            let _ = record_restart_caller(&ctx.home, "upgrade", None);
            match upgrade::signal_supervisor_upgrade(&ctx.home) {
                Ok(()) => println!("  Going back to v{version}. Restarting PPM..."),
                Err(e) => {
                    crate::ops::release_upgrade::drop_stage(&dir);
                    fail(&format!("PPM's supervisor could not be told ({e}); nothing was changed. Start PPM and run this again"));
                }
            }
        }
        Err(e) => fail(&format!("Cannot go back: {e}")),
    }
}

/// Ask the supervisor to restart into whatever is installed now, the way every upgrade does.
fn restart_into_installed(ctx: &CliContext, reason: Option<&str>) {
    let _ = record_restart_caller(&ctx.home, "upgrade", reason);
    if upgrade::signal_supervisor_upgrade(&ctx.home).is_ok() {
        println!("  Restarting PPM...");
    } else {
        println!("  Restart PPM manually with `ppm restart`");
    }
}

/// `--from-local <path>` / `--rollback [version]`: the dev channel (`ops/dev_build.rs`).
fn dev_channel_cmd(ctx: &CliContext, from_local: Option<String>, rollback_version: Option<String>) {
    let exe = std::env::current_exe().unwrap_or_else(|e| fail(&format!("cannot find the running binary: {e}")));
    let user_home = crate::platform::user_home_dir();
    let xdg = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let platform = upgrade::npm_platform().unwrap_or_else(|e| fail(&e));
    let mut runner = dev_build::SpawnRunner;
    let mut say = |line: &str| println!("{line}");
    let mut env = dev_build::DevEnv {
        home: ctx.home.clone(),
        exe,
        release_roots: dev_build::release_roots(user_home.as_deref(), xdg.as_deref()),
        platform,
        running_schema: storage::SCHEMA_VERSION,
        cargo_target_dir: std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty()),
        run: &mut runner,
        say: &mut say,
    };
    if let Some(path) = from_local {
        match dev_build::install_from_local(Path::new(&path), &mut env) {
            Ok(done) => {
                let short = dev_build::short_commit(&done.build.commit);
                println!(
                    "  ✓  Installed dev build {short} ({}, on top of v{})",
                    done.build.branch, done.build.base_version
                );
                for note in &done.notes {
                    println!("     {note}");
                }
                println!("     Back to the release: ppm upgrade --rollback");
                restart_into_installed(ctx, Some(&format!("dev build {short} from {}", done.build.branch)));
            }
            Err(e) => {
                eprintln!("  ✗  Dev build not installed: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    match dev_build::rollback_to_release(rollback_version.as_deref(), &mut env) {
        Ok(done) => {
            println!("  ✓  Back on v{}", done.version);
            if let Some(note) = &done.schema_note {
                println!("     {note}");
            }
            restart_into_installed(ctx, Some(&format!("rollback from a dev build to v{}", done.version)));
        }
        Err(e) => {
            eprintln!("  ✗  Rollback failed: {e}");
            std::process::exit(1);
        }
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

/// The last `lines` records of `ppm.log` at info or above, redacted: DEBUG can hold tool output
/// and must never reach an issue URL (`getRecentLogs` in TS).
fn read_recent_logs_for_report(home: &Path, lines: usize) -> String {
    let path = state::log_file(home);
    let Ok(raw) = fs::read_to_string(&path) else {
        return "(no logs)".to_owned();
    };
    let all: Vec<&str> = raw.split('\n').collect();
    let kept = super::logs::filter_log_lines(&all, "info");
    let tail = kept[kept.len().saturating_sub(lines)..].join("\n");
    let tail = tail.trim();
    if tail.is_empty() {
        "(empty)".to_owned()
    } else {
        redact_for_bug_report(tail)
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
    // Only the first argument is read: help leaves, anything else is refused.
    if let Some(a) = args.first() {
        match a.as_str() {
            "-h" | "--help" => {
                print!("{}", super::family_help::report());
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

    fn words(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn init_password_refused_in_ai_chat() {
        use super::super::ai_chat_shell::{AiShellMarks, ACCESS_TOKEN_REFUSAL};
        let marked = [
            AiShellMarks { ai_chat: true, chat_token: false },
            AiShellMarks { ai_chat: false, chat_token: true },
            AiShellMarks { ai_chat: true, chat_token: true },
        ];
        for marks in marked {
            for args in [
                words(&["--password", "pw-1234"]),
                words(&["--password=pw-1234", "-y"]),
                words(&["--no-auth", "-y"]),
                words(&["-y"]),
                words(&[]),
                // `-h` here is the password, not a request for help.
                words(&["--password", "-h"]),
            ] {
                assert_eq!(init_refusal(&args, marks), Some(ACCESS_TOKEN_REFUSAL), "{marks:?} {args:?}");
            }
            assert_eq!(init_refusal(&words(&["--help"]), marks), None, "help writes nothing");
            assert_eq!(init_refusal(&words(&["--port"]), marks), None, "the parser's own error answers");
        }
        assert!(ACCESS_TOKEN_REFUSAL.contains("access token") && !ACCESS_TOKEN_REFUSAL.contains('\n'));
    }

    #[test]
    fn init_password_still_allowed_without_the_ai_marks() {
        let plain = super::super::ai_chat_shell::AiShellMarks::default();
        for args in [words(&["--password", "pw-1234"]), words(&["--no-auth", "-y"]), words(&[])] {
            assert_eq!(init_refusal(&args, plain), None, "{args:?}");
        }
        let from_env = super::super::ai_chat_shell::AiShellMarks::from_lookup(|k| match k {
            "PPM_AI_CHAT" => Some("0".into()),
            "PPM_CHAT_TOKEN" => Some("   ".into()),
            _ => None,
        });
        assert!(!from_env.in_ai_chat(), "PPM_AI_CHAT=0 and a blank token are no marks");
        assert_eq!(init_refusal(&words(&["--password", "pw"]), from_env), None);
    }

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
    fn stop_all_goes_after_every_recorded_process_in_ts_order() {
        let status = json!({ "edgePid": 4, "pid": 2, "tunnelPid": 3, "supervisorPid": 1, "port": 3210 });
        assert_eq!(
            stop_all_targets(&status),
            vec![(1, "supervisor"), (2, "server"), (3, "tunnel"), (4, "edge")]
        );
        // A pid of 0 or a missing one is not a process (TS tests them for truth).
        assert_eq!(stop_all_targets(&json!({ "supervisorPid": 0, "pid": 7 })), vec![(7, "server")]);
        assert!(stop_all_targets(&json!({})).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn find_pids_by_name_matches_the_process_name_only_never_a_command_line() {
        let mut child = Command::new("sleep").arg("31337").spawn().unwrap();
        let pid = child.id();
        // Its name matches; a word that only its command line holds does not.
        assert!(find_pids_by_name("sleep").contains(&pid));
        assert!(!find_pids_by_name("31337").contains(&pid));
        assert!(!find_pids_by_name("slee").contains(&pid));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[test]
    fn a_recorded_pid_that_started_after_the_record_is_left_alone() {
        let mut child = Command::new("sleep").arg("31338").spawn().unwrap();
        let pid = child.id();
        // Recorded long before this process started: the pid has been reused, so it is not ours.
        // Only where the OS reports a start time (macOS here); Linux's lookup reads none, so there
        // a live pid always counts as the recorded one.
        #[cfg(target_os = "macos")]
        {
            assert!(!kill_recorded_pid(pid, "test", Some(1)));
            assert!(child.try_wait().unwrap().is_none(), "the unrelated process must still run");
        }
        // With no record time to compare against it counts as the recorded one.
        assert!(kill_recorded_pid(pid, "test", None));
        let _ = child.wait();
        // A pid that is gone is never stopped (nor counted as stopped).
        assert!(!kill_recorded_pid(pid, "test", None));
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
                reason: None,
            }
        );
        let bad: Vec<String> = ["-p", "0"].into_iter().map(str::to_owned).collect();
        assert!(parse_start_args(&bad).is_err());
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        let with = parse_start_args(&args(&["--reason", "upgrade: install build 7d104e6a4 (card e9bcb482)", "--minimal"])).unwrap();
        assert_eq!((with.reason.as_deref(), with.minimal), (Some("upgrade: install build 7d104e6a4 (card e9bcb482)"), true));
        assert_eq!(parse_start_args(&args(&["--reason=swap"])).unwrap().reason.as_deref(), Some("swap"));
        assert!(parse_start_args(&args(&["--reason"])).is_err());
    }

    /// `ppm stop --kill --reason …` then `ppm start` (an install script swapping the binary in between): the next
    /// server start is labelled with that reason and who asked, and the restart news says it.
    #[test]
    fn a_reason_given_to_stop_or_start_is_the_next_starts_reason() {
        use crate::supervisor::start_reason::{initial_start_reason, take_restart_request};
        let dir = tempfile::tempdir().unwrap();
        let requested_by = caller_description("stop", Some("--kill: upgrade: install build 7d104e6a4 (task ppm/283, card e9bcb482)"));
        leave_reason_arg(dir.path(), "upgrade: install build 7d104e6a4 (task ppm/283, card e9bcb482)", requested_by.clone());
        let got = initial_start_reason(false, Some(10_000.0), &mut || take_restart_request(dir.path(), now_ms()), None);
        assert_eq!(got.kind, "upgrade");
        assert_eq!(got.detail.as_deref(), Some("install build 7d104e6a4 (task ppm/283, card e9bcb482)"));
        assert_eq!(got.requested_by.as_deref(), Some(requested_by.as_str()));
        // Free text that names no kind is a manual start with that text as its detail.
        leave_reason_arg(dir.path(), "swap-beta2.ps1 for ppm/283", "ppm start pid 1".into());
        let got = initial_start_reason(false, Some(10_000.0), &mut || take_restart_request(dir.path(), now_ms()), None);
        assert_eq!((got.kind.as_str(), got.detail.as_deref()), ("manual", Some("swap-beta2.ps1 for ppm/283")));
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
            "[2026-12-09T10:00:00.000Z] [INFO] line1 Bearer supersecret999\n\
             [2026-12-09T10:00:01.000Z] [INFO] line2 https://cool-cat.trycloudflare.com\n",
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
    fn the_report_never_carries_debug_lines_and_says_empty_when_nothing_is_left() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_recent_logs_for_report(dir.path(), 30), "(no logs)");
        let log = "[2026-12-09T10:00:00.000Z] [INFO] started\n\
                   [2026-12-09T10:00:01.000Z] [DEBUG] tool output: the-secret-payload\n\
                   continuation of the debug record\n\
                   [2026-12-09T10:00:02.000Z] [WARN] slow\n";
        fs::write(dir.path().join("ppm.log"), log).unwrap();
        let out = read_recent_logs_for_report(dir.path(), 30);
        assert!(out.contains("[INFO] started") && out.contains("[WARN] slow"), "{out}");
        assert!(!out.contains("the-secret-payload") && !out.contains("continuation"), "{out}");
        assert!(!build_report_url(dir.path()).contains("secret-payload"));
        // Only the last N lines (the file's trailing newline is a last, empty line, as in TS).
        assert_eq!(read_recent_logs_for_report(dir.path(), 2), "[2026-12-09T10:00:02.000Z] [WARN] slow");
        // Nothing at info or above: `(empty)`, not `(no logs)`.
        fs::write(dir.path().join("ppm.log"), "[2026-12-09T10:00:01.000Z] [DEBUG] x\n").unwrap();
        assert_eq!(read_recent_logs_for_report(dir.path(), 30), "(empty)");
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

    #[tokio::test]
    async fn init_non_interactive_seeds_db_and_registers_repos_and_ai() {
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
        let mut input = io::Cursor::new(Vec::<u8>::new());
        let mut output = Vec::<u8>::new();
        run_init_with_io(&ctx, &args, &mut input, &mut output, &mut None)
            .await
            .unwrap();

        let (tok, enabled, port) = ctx.read_db_auth_and_port().unwrap();
        assert_eq!(tok, "init-pass-1234");
        assert!(enabled);
        assert_eq!(port, 8489);

        let db = storage::open_db_file_readonly(&home, "ppm-rs.db").unwrap();
        // `init` never writes `host` directly; defaults_of("host") supplies 0.0.0.0 when unset.
        assert_eq!(settings_store::get(&db, "host").unwrap(), None);
        let ai = settings_store::get(&db, "ai").unwrap().unwrap();
        assert_eq!(ai["default_provider"], "claude");
        assert_eq!(ai["new_chat_provider_mode"], "follow-focus");
        assert_eq!(ai["providers"]["claude"]["type"], "agent-sdk");
        assert_eq!(ai["providers"]["claude"]["model"], "claude-opus-5-6");
        assert_eq!(ai["providers"]["claude"]["effort"], "high");
        assert_eq!(ai["providers"]["claude"]["max_turns"], 100);
        assert_eq!(ai["providers"]["claude"]["api_key_env"], "ANTHROPIC_API_KEY");

        let projects: Vec<String> = db
            .prepare("SELECT name FROM projects")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(projects, vec!["demo-app"]);
    }

    #[tokio::test]
    async fn init_declined_reinit_preserves_token_port_host_and_accepted_preserves_host() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-home");
        let scan = dir.path().join("projects");
        fs::create_dir_all(&scan).unwrap();

        let ctx = CliContext {
            home: home.clone(),
            profile: None,
            db_file: "ppm-rs.db".into(),
            db_path: home.join("ppm-rs.db"),
            strict_instance: None,
        };
        // Seed initial config with loopback host and custom new_chat_provider_mode.
        {
            storage::platform_win::create_private_dir_all(&home).unwrap();
            let db = storage::open_db_file(&home, "ppm-rs.db", None).unwrap();
            settings_store::put(&db, "host", &json!("127.0.0.1")).unwrap();
            settings_store::put(&db, "port", &json!(8777)).unwrap();
            settings_store::put(&db, "auth", &json!({"enabled": true, "token": ""})).unwrap();
            db.execute("UPDATE auth SET token=?1", ["keep-token-original"])
                .unwrap();
            settings_store::put(
                &db,
                "ai",
                &json!({"default_provider": "claude", "new_chat_provider_mode": "default"}),
            )
            .unwrap();
        }

        // 1. Declined re-init (explicit "n" AND closed EOF stdin) must leave token/port/host intact.
        for decline_input in ["n\n", ""] {
            let mut reader = io::Cursor::new(decline_input.as_bytes().to_vec());
            let mut out = Vec::<u8>::new();
            run_init_with_io(&ctx, &[], &mut reader, &mut out, &mut None)
                .await
                .unwrap();
            let out_str = String::from_utf8(out).unwrap();
            assert!(out_str.contains("Cancelled."), "expected Cancelled: {out_str}");

            let (tok, enabled, port) = ctx.read_db_auth_and_port().unwrap();
            assert_eq!(tok, "keep-token-original");
            assert!(enabled);
            assert_eq!(port, 8777);
            let db = storage::open_db_file_readonly(&home, "ppm-rs.db").unwrap();
            assert_eq!(settings_store::get(&db, "host").unwrap(), Some(json!("127.0.0.1")));
        }

        // 2. `--yes` re-init also preserves `host` and `ai.new_chat_provider_mode`.
        let yes_args: Vec<String> = [
            "--yes",
            "--port",
            "8779",
            "--scan",
            scan.to_str().unwrap(),
            "--password",
            "yes-rotated-pw",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let mut empty = io::Cursor::new(Vec::<u8>::new());
        let mut out = Vec::<u8>::new();
        run_init_with_io(&ctx, &yes_args, &mut empty, &mut out, &mut None)
            .await
            .unwrap();
        let (tok, enabled, port) = ctx.read_db_auth_and_port().unwrap();
        assert_eq!(tok, "yes-rotated-pw");
        assert!(enabled);
        assert_eq!(port, 8779);
        let db = storage::open_db_file_readonly(&home, "ppm-rs.db").unwrap();
        assert_eq!(settings_store::get(&db, "host").unwrap(), Some(json!("127.0.0.1")));
        assert_eq!(
            settings_store::get(&db, "ai").unwrap().unwrap()["new_chat_provider_mode"],
            "default"
        );
    }

    #[tokio::test]
    async fn init_interactive_persists_auth_password_advanced_ai_and_preserves_host_and_mode() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-home");
        let scan = dir.path().join("projects");
        fs::create_dir_all(&scan).unwrap();

        let ctx = CliContext {
            home: home.clone(),
            profile: None,
            db_file: "ppm-rs.db".into(),
            db_path: home.join("ppm-rs.db"),
            strict_instance: None,
        };
        // Pre-seed host=127.0.0.1 + new_chat_provider_mode=default + pre-existing cloudflared stub
        // so selecting share=y exercises the share branch without external network.
        {
            storage::platform_win::create_private_dir_all(&home).unwrap();
            let db = storage::open_db_file(&home, "ppm-rs.db", None).unwrap();
            settings_store::put(&db, "host", &json!("127.0.0.1")).unwrap();
            settings_store::put(&db, "port", &json!(8111)).unwrap();
            settings_store::put(
                &db,
                "ai",
                &json!({"default_provider": "claude", "new_chat_provider_mode": "default"}),
            )
            .unwrap();
            let cf_path = crate::network::cloudflared::cloudflared_path(&home);
            fs::create_dir_all(cf_path.parent().unwrap()).unwrap();
            fs::write(&cf_path, "#!/bin/sh\necho ok\n").unwrap();
        }

        // Answers:
        // 1. Re-init confirm: y
        // 2. Device name: interactive-box
        // 3. Port: bad -> 99999 -> 8555
        // 4. Scan dir: <scan>
        // 5. Enable auth: y
        // 6. Password: interactive-pw-99
        // 7. Install cloudflared (--share): y
        // 8. Configure advanced AI settings: y
        // 9. AI model: claude-sonnet-5-5
        // 10. Thinking effort: xhigh
        // 11. Max turns: 0 (invalid) -> 250
        // 12. API key env: CUSTOM_CLAUDE_KEY
        let answers = format!(
            "y\ninteractive-box\nbad\n99999\n8555\n{}\ny\ninteractive-pw-99\ny\ny\nclaude-sonnet-5-5\nxhigh\n0\n250\nCUSTOM_CLAUDE_KEY\n",
            scan.display()
        );
        let mut reader = io::Cursor::new(answers.into_bytes());
        let mut out = Vec::<u8>::new();
        run_init_with_io(&ctx, &[], &mut reader, &mut out, &mut None)
            .await
            .unwrap();
        let out_str = String::from_utf8(out).unwrap();
        assert!(out_str.contains("Enter valid port (1-65535)"));
        assert!(out_str.contains("Enter 1-500"));
        assert!(out_str.contains("Installing cloudflared..."));
        assert!(out_str.contains("✓ cloudflared ready"));
        assert!(out_str.contains("ppm start --share"));
        assert!(out_str.contains("Access password: interactive-pw-99"));

        let (tok, enabled, port) = ctx.read_db_auth_and_port().unwrap();
        assert_eq!(tok, "interactive-pw-99");
        assert!(enabled);
        assert_eq!(port, 8555);

        let db = storage::open_db_file_readonly(&home, "ppm-rs.db").unwrap();
        assert_eq!(settings_store::get(&db, "device_name").unwrap(), Some(json!("interactive-box")));
        assert_eq!(settings_store::get(&db, "host").unwrap(), Some(json!("127.0.0.1")));
        let ai = settings_store::get(&db, "ai").unwrap().unwrap();
        assert_eq!(ai["default_provider"], "claude");
        assert_eq!(ai["new_chat_provider_mode"], "default");
        assert_eq!(ai["providers"]["claude"]["type"], "agent-sdk");
        assert_eq!(ai["providers"]["claude"]["model"], "claude-sonnet-5-5");
        assert_eq!(ai["providers"]["claude"]["effort"], "xhigh");
        assert_eq!(ai["providers"]["claude"]["max_turns"], 250);
        assert_eq!(ai["providers"]["claude"]["api_key_env"], "CUSTOM_CLAUDE_KEY");

        // Also test interactive auth=no path (skips password prompt).
        let no_auth_answers = format!("y\nno-auth-box\n8557\n{}\nn\nn\nn\n", scan.display());
        let mut reader2 = io::Cursor::new(no_auth_answers.into_bytes());
        let mut out2 = Vec::<u8>::new();
        run_init_with_io(&ctx, &[], &mut reader2, &mut out2, &mut None)
            .await
            .unwrap();
        let out2_str = String::from_utf8(out2).unwrap();
        assert!(!out2_str.contains("Access password:"));
        let (_, enabled2, port2) = ctx.read_db_auth_and_port().unwrap();
        assert!(!enabled2);
        assert_eq!(port2, 8557);
    }

    #[tokio::test]
    async fn init_tty_echo_setup_failure_aborts_before_prompt_and_reads_zero_password_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-home");
        let scan = dir.path().join("projects");
        fs::create_dir_all(&scan).unwrap();

        let ctx = CliContext {
            home: home.clone(),
            profile: None,
            db_file: "ppm-rs.db".into(),
            db_path: home.join("ppm-rs.db"),
            strict_instance: None,
        };
        let args: Vec<String> = [
            "--port",
            "8597",
            "--scan",
            scan.to_str().unwrap(),
            "--auth",
            "--device-name",
            "guard-fail-box",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        // Provide a password line on stdin; failing TTY guard must abort BEFORE printing
        // the password prompt and BEFORE consuming a single byte from stdin.
        let mut reader = io::Cursor::new(b"must-not-be-consumed\n".to_vec());
        let mut out = Vec::<u8>::new();
        let mut failing_guard: Option<EchoGuardFactory> = Some(Box::new(|| {
            Err("Failed to disable terminal echo for password input: injected EIO".into())
        }));

        let err = run_init_with_io(&ctx, &args, &mut reader, &mut out, &mut failing_guard)
            .await
            .unwrap_err();
        assert!(err.contains("injected EIO"), "unexpected error: {err}");
        assert_eq!(reader.position(), 0, "stdin must not be read when echo guard fails");
        let out_str = String::from_utf8(out).unwrap();
        assert!(
            !out_str.contains("Set access password"),
            "password prompt must not be shown when echo guard fails: {out_str}"
        );
        assert!(!ctx.db_path.exists(), "DB must not be created on guard failure");
    }

    #[cfg(unix)]
    #[test]
    fn unix_signal_handler_install_undoes_sigint_when_sigterm_fails() {
        let mut calls: Vec<(std::ffi::c_int, usize)> = Vec::new();
        let err = tty_echo::install_signal_handlers(0x1234, |sig, h| {
            calls.push((sig, h));
            if sig == 2 && h == 0x1234 {
                0x5678 // original SIGINT handler
            } else if sig == 15 {
                usize::MAX // SIG_ERR on SIGTERM
            } else {
                0
            }
        })
        .unwrap_err();
        assert!(err.contains("SIGTERM"));
        // Verify SIGINT was restored to its original handler 0x5678 after SIGTERM failed.
        assert_eq!(calls, vec![(2, 0x1234), (15, 0x1234), (2, 0x5678)]);
    }

    /// `ppm stop` and `ppm restart` after a crash: `status.json` names a pid another program has now. The "other
    /// program" is this test's own `sleep`, started an hour after the record.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_recorded_pid_another_program_has_now_is_left_alone_and_our_own_is_stopped() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let (pid, now) = (child.id(), now_ms());
        let home = tempfile::tempdir().unwrap();
        let status = json!({"supervisorPid": pid});
        state::write_status(home.path(), &status).unwrap();
        assert!(recorded_alive_set(home.path(), &status).contains(&pid), "written while it runs: ours");
        let old = std::time::SystemTime::now() - Duration::from_secs(3_600);
        fs::File::options().write(true).open(state::status_file(home.path())).unwrap().set_modified(old).unwrap();
        let seen = recorded_alive_set(home.path(), &status).contains(&pid);
        let stopped = kill_recorded_pid(pid, "server", Some(now - 3_600_000));
        let survived = child.try_wait().unwrap().is_none();
        // Ours again: the record is from while it ran.
        let own_stopped = !survived || kill_recorded_pid(pid, "server", Some(now));
        if !own_stopped {
            let _ = child.kill();
        }
        let _ = child.wait();
        assert!(!seen, "a program started an hour after status.json is not a PPM process");
        assert!(!stopped && survived, "it must not be signalled");
        assert!(own_stopped, "a process running since before the record is stopped");
    }
}
