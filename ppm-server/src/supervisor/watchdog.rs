//! Supervisor watchdog (`__ensure_supervisor__`), pure decision table, leftover recovery,
//! recorded-PID reuse guard, and system commit exhaustion checks
//! (`b22b8718:src/services/supervisor-watchdog/*` and `src/services/system-commit.ts`).
//!
//! Designed to run at logon and every 2 minutes from Windows Task Scheduler (`run-ppm.vbs`):
//! when PPM is already running, it reads `status.json` and the process entry and exits at once
//! without opening SQLite or starting a Tokio runtime.
use crate::{
    assistant::restart_news::StartReason,
    notifications, storage,
    supervisor::{
        autostart, instance_locks,
        process_lock::{self, HoldResult},
        start_reason::{now_ms, write_restart_request},
        state::{log_file, read_status, status_written_at},
        is_pid_running, kill_process_tree_protecting, machine_uptime_s,
    },
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    env,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    process::Stdio,
};

pub const MAX_STARTS: usize = 5;
pub const START_WINDOW_MS: i64 = 30 * 60_000;
pub const MAX_MEMORY_WAIT_MS: i64 = 10 * 60_000;
/// An upgrade swaps supervisors: a status this fresh saying "upgrading" is a swap in progress.
pub const UPGRADE_GRACE_MS: i64 = 3 * 60_000;
/// Grace for clock and file-time granularity when comparing process start vs status write time.
pub const START_GRACE_MS: i64 = 2_000;
/// Free commit at or under this share of the limit counts as exhausted.
pub const EXHAUSTED_SHARE: f64 = 0.05;
/// Free commit at or under this many MB counts as exhausted.
pub const EXHAUSTED_MB: i64 = 2048;

const STATE_FILE: &str = "watchdog-state.json";
/// The start reason of a run that finishes a 0.27 upgrade 0.27 could not hand over (`stalled_027`).
const FINISH_027_UPGRADE: &str = "finish-027-upgrade";
/// The longest one watchdog run may take (it holds the start lock meanwhile).
const WATCHDOG_RUN_LIMIT: std::time::Duration = std::time::Duration::from_secs(5 * 60);
const SUPERVISOR_IMAGES: &[&str] = &["bun", "ppm", "ppm-server"];

// ─── Ensure-supervisor decision (pure) ───────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogState {
    #[serde(default)]
    pub starts: Vec<i64>,
    #[serde(rename = "bootHandledAt", skip_serializing_if = "Option::is_none")]
    pub boot_handled_at: Option<i64>,
    #[serde(rename = "waitingSince", skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<i64>,
    #[serde(rename = "gaveUpAt", skip_serializing_if = "Option::is_none")]
    pub gave_up_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnsureFacts {
    pub now: i64,
    #[serde(rename = "bootAt")]
    pub boot_at: Option<i64>,
    #[serde(rename = "statusState")]
    pub status_state: Option<String>,
    #[serde(rename = "statusAgeMs", default)]
    pub status_age_ms: Option<i64>,
    #[serde(rename = "supervisorAlive")]
    pub supervisor_alive: bool,
    pub state: WatchdogState,
    #[serde(rename = "memoryExhausted")]
    pub memory_exhausted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action")]
pub enum EnsureAction {
    #[serde(rename = "none")]
    None { reason: String },
    #[serde(rename = "wait")]
    Wait {
        reason: String,
        #[serde(rename = "waitedMs")]
        waited_ms: i64,
    },
    #[serde(rename = "give-up")]
    GiveUp { starts: usize },
    #[serde(rename = "start")]
    Start {
        why: String,
        #[serde(rename = "afterWaitMs", skip_serializing_if = "Option::is_none")]
        after_wait_ms: Option<i64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnsureOutcome {
    pub decision: EnsureAction,
    pub state: WatchdogState,
}

fn is_live_state(state: Option<&str>) -> bool {
    matches!(state, Some("running" | "paused" | "upgrading"))
}

pub fn decide_ensure(f: &EnsureFacts) -> EnsureOutcome {
    let mut state = f.state.clone();
    state.starts.retain(|&t| f.now - t < START_WINDOW_MS);

    if f.supervisor_alive {
        state.boot_handled_at = Some(f.now);
        state.waiting_since = None;
        return EnsureOutcome {
            decision: EnsureAction::None {
                reason: "running".into(),
            },
            state,
        };
    }

    if f.status_state.as_deref() == Some("upgrading") {
        if let Some(age) = f.status_age_ms {
            if age < UPGRADE_GRACE_MS {
                return EnsureOutcome {
                    decision: EnsureAction::None {
                        reason: "upgrading".into(),
                    },
                    state,
                };
            }
        }
    }

    let boot_pending = f
        .boot_at
        .is_some_and(|boot| state.boot_handled_at.unwrap_or(0) < boot);
    let died = is_live_state(f.status_state.as_deref());
    if !boot_pending && !died {
        state.waiting_since = None;
        return EnsureOutcome {
            decision: EnsureAction::None {
                reason: "not-wanted".into(),
            },
            state,
        };
    }

    if state.starts.len() >= MAX_STARTS {
        let oldest = state.starts[0];
        if state.gave_up_at.is_some_and(|g| g >= oldest) {
            return EnsureOutcome {
                decision: EnsureAction::None {
                    reason: "gave-up".into(),
                },
                state,
            };
        }
        let count = state.starts.len();
        state.gave_up_at = Some(f.now);
        return EnsureOutcome {
            decision: EnsureAction::GiveUp { starts: count },
            state,
        };
    }

    let mut after_wait_ms = None;
    if died && !boot_pending && f.memory_exhausted {
        let since = state.waiting_since.unwrap_or(f.now);
        let waited_ms = f.now - since;
        if waited_ms < MAX_MEMORY_WAIT_MS {
            state.waiting_since = Some(since);
            return EnsureOutcome {
                decision: EnsureAction::Wait {
                    reason: "low-memory".into(),
                    waited_ms,
                },
                state,
            };
        }
        after_wait_ms = Some(waited_ms);
    } else if let (Some(since), true) = (state.waiting_since, died) {
        after_wait_ms = Some(f.now - since);
    }

    state.starts.push(f.now);
    if state.starts.len() > MAX_STARTS {
        let drop_n = state.starts.len() - MAX_STARTS;
        state.starts.drain(0..drop_n);
    }
    state.boot_handled_at = Some(f.now);
    state.waiting_since = None;

    EnsureOutcome {
        decision: EnsureAction::Start {
            why: if boot_pending { "boot" } else { "died" }.into(),
            after_wait_ms,
        },
        state,
    }
}

// ─── Leftover recovery (pure) ────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftoverResult {
    pub pids: Vec<u32>,
    pub tunnel: Option<u32>,
}

fn json_positive_pid(val: Option<&Value>) -> Option<u32> {
    val.and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&p| p > 0)
}

/// Processes from a previous run to kill before starting a new supervisor.
/// Returns empty when `status.json` predates this boot (`status_written_at < boot_at`).
/// Leaves a live run's tunnel untouched so the new supervisor adopts it.
pub fn leftover_pids_to_kill(
    prev: &Value,
    alive: impl Fn(u32) -> bool,
    boot_at: Option<i64>,
    status_written_at: Option<i64>,
) -> LeftoverResult {
    if let (Some(boot), Some(written)) = (boot_at, status_written_at) {
        if written < boot {
            return LeftoverResult {
                pids: Vec::new(),
                tunnel: None,
            };
        }
    }
    let mut pids = Vec::new();
    for key in ["supervisorPid", "pid"] {
        if let Some(p) = json_positive_pid(prev.get(key)) {
            if !pids.contains(&p) && alive(p) {
                pids.push(p);
            }
        }
    }
    let adoptable = is_live_state(prev.get("state").and_then(Value::as_str));
    let tunnel = if !adoptable {
        json_positive_pid(prev.get("tunnelPid")).filter(|t| !pids.contains(t) && alive(*t))
    } else {
        None
    };
    LeftoverResult { pids, tunnel }
}

/// True when `listener` is the previous run's live edge forwarder (so the new supervisor will adopt it).
pub fn edge_holds_port(prev: &Value, alive: impl Fn(u32) -> bool, listener: u32) -> bool {
    json_positive_pid(prev.get("edgePid"))
        .is_some_and(|edge| listener == edge && alive(edge))
}

// ─── Recorded PID check (pure) ───────────────────────────────────────────────

/// Pure: alive, and (when both timestamps are known) started no later than `recorded_at + START_GRACE_MS`.
pub fn is_recorded_process(
    alive: bool,
    started_at: Option<i64>,
    recorded_at: Option<i64>,
) -> bool {
    if !alive {
        return false;
    }
    match (started_at, recorded_at) {
        (Some(start), Some(rec)) => start <= rec + START_GRACE_MS,
        _ => true,
    }
}

// ─── System commit (Linux /proc/meminfo & Windows K32GetPerformanceInfo) ─────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCommit {
    #[serde(rename = "freeMB")]
    pub free_mb: i64,
    #[serde(rename = "limitMB")]
    pub limit_mb: i64,
}

pub fn parse_linux_meminfo(text: &str) -> Option<SystemCommit> {
    let kb = |key: &str| -> Option<f64> {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix(key) {
                if let Some(rest) = rest.strip_prefix(':') {
                    let num = rest.split_whitespace().next()?;
                    return num.parse::<f64>().ok();
                }
            }
        }
        None
    };
    let total = kb("MemTotal")?;
    let available = kb("MemAvailable")?;
    let swap_total = kb("SwapTotal").unwrap_or(0.0);
    let swap_free = kb("SwapFree").unwrap_or(0.0);
    Some(SystemCommit {
        free_mb: ((available + swap_free) / 1024.0).round() as i64,
        limit_mb: ((total + swap_total) / 1024.0).round() as i64,
    })
}

pub fn commit_exhausted(c: Option<&SystemCommit>) -> bool {
    c.is_some_and(|c| {
        c.free_mb <= EXHAUSTED_MB || (c.free_mb as f64) <= (c.limit_mb as f64) * EXHAUSTED_SHARE
    })
}

fn format_gb_1dp(mb: i64) -> String {
    // Match JS `Number.prototype.toFixed(1)` (round half away from zero, not Rust's
    // round-half-to-even `{:.1}` which prints 31.25 as "31.2" instead of "31.3").
    let tenths = ((mb as f64 / 1024.0) * 10.0).round() as i64;
    if tenths < 0 {
        let abs = tenths.unsigned_abs();
        format!("-{}.{}", abs / 10, abs % 10)
    } else {
        format!("{}.{}", tenths / 10, tenths % 10)
    }
}

pub fn describe_commit(c: &SystemCommit) -> String {
    format!(
        "{} of {} GB free",
        format_gb_1dp(c.free_mb),
        format_gb_1dp(c.limit_mb)
    )
}

pub fn read_system_commit() -> Option<SystemCommit> {
    #[cfg(target_os = "linux")]
    {
        let text = fs::read_to_string("/proc/meminfo").ok()?;
        parse_linux_meminfo(&text)
    }
    #[cfg(windows)]
    {
        read_windows_system_commit()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

#[cfg(windows)]
fn read_windows_system_commit() -> Option<SystemCommit> {
    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)]
    struct PerformanceInformation {
        cb: u32,
        commit_total: usize,
        commit_limit: usize,
        commit_peak: usize,
        physical_total: usize,
        physical_available: usize,
        system_cache: usize,
        kernel_total: usize,
        kernel_paged: usize,
        kernel_nonpaged: usize,
        page_size: usize,
        handle_count: u32,
        process_count: u32,
        thread_count: u32,
    }
    let mut info = PerformanceInformation {
        cb: std::mem::size_of::<PerformanceInformation>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        crate::platform::K32GetPerformanceInfo(
            (&mut info as *mut PerformanceInformation).cast::<core::ffi::c_void>(),
            info.cb,
        )
    };
    if ok == 0 || info.commit_limit == 0 || info.page_size == 0 {
        return None;
    }
    let page = info.page_size as u128;
    let limit_mb = ((info.commit_limit as u128 * page) / (1024 * 1024)) as i64;
    let used_mb = ((info.commit_total as u128 * page) / (1024 * 1024)) as i64;
    if limit_mb <= 0 {
        return None;
    }
    Some(SystemCommit {
        free_mb: (limit_mb - used_mb).max(0),
        limit_mb,
    })
}

// ─── Process identity check for `supervisorRuns` ─────────────────────────────

#[cfg(unix)]
fn normalize_image_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw)
        .trim()
        .to_ascii_lowercase();
    let stripped = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".bat"))
        .or_else(|| base.strip_suffix(".com"))
        .unwrap_or(&base);
    stripped.chars().take(40).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProcessLookup {
    Found { image: String, started_at: Option<i64> },
    NotFound,
    Unavailable,
}

/// Read `(normalized_image_name, started_at_unix_ms)` for a live PID.
/// Distinguishes `NotFound` (process exited) from `Unavailable` (process table unreadable,
/// where `supervisor_runs` trusts liveness rather than spawning a duplicate).
fn inspect_process_image_and_start(pid: u32) -> ProcessLookup {
    #[cfg(target_os = "linux")]
    {
        match fs::read_to_string(format!("/proc/{pid}/comm")) {
            Ok(comm) => {
                let trimmed = comm.trim();
                if !trimmed.is_empty() {
                    return ProcessLookup::Found {
                        image: normalize_image_name(trimmed),
                        started_at: None,
                    };
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ProcessLookup::NotFound,
            Err(_) => {}
        }
        match fs::read(format!("/proc/{pid}/cmdline")) {
            Ok(cmdline) => {
                if let Some(first) = cmdline.split(|&b| b == 0).next() {
                    let s = String::from_utf8_lossy(first);
                    if !s.is_empty() {
                        return ProcessLookup::Found {
                            image: normalize_image_name(&s),
                            started_at: None,
                        };
                    }
                }
                ProcessLookup::Unavailable
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => ProcessLookup::NotFound,
            Err(_) => ProcessLookup::Unavailable,
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let Ok(out) = crate::hidden_spawn::command("ps")
            .args(["-p", &pid.to_string(), "-o", "comm="])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        else {
            return ProcessLookup::Unavailable;
        };
        if !out.status.success() {
            return ProcessLookup::NotFound;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if s.is_empty() {
            ProcessLookup::NotFound
        } else {
            // macOS reports when the process started, so a recorded pid that another process took over since the
            // record is not ours (`is_recorded_process`); without it `ppm stop` stopped whatever held the pid now.
            #[cfg(target_os = "macos")]
            let started_at = crate::terminal::proc_id::started_at_ms(pid);
            #[cfg(not(target_os = "macos"))]
            let started_at = None;
            ProcessLookup::Found {
                image: normalize_image_name(&s),
                started_at,
            }
        }
    }
    #[cfg(windows)]
    {
        let Some(list) = crate::win_proc_tree::reaper::read_windows_process_list() else {
            return ProcessLookup::Unavailable;
        };
        let Some(p) = list.into_iter().find(|e| e.pid == pid) else {
            return ProcessLookup::NotFound;
        };
        let started_at = (p.started_at > 0).then_some(p.started_at as i64);
        ProcessLookup::Found {
            image: p.name,
            started_at,
        }
    }
}

/// Whether `pid`, recorded in a file last written at `status_written` (ms), is still the process that wrote it. After a
/// crash that file stays behind and its pid goes to another program, which must not count as PPM: `ppm start` would
/// not start, a server would refuse its own data folder, and `ppm stop` or `ppm restart` would stop that program.
pub(crate) fn is_live_recorded_pid(pid: u32, status_written: Option<i64>) -> bool {
    if !is_pid_running(pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        is_a_process(pid) && is_recorded_process(true, super::ts_upgrade::process_started_at_ms(pid), status_written)
    }
    #[cfg(not(target_os = "linux"))]
    match inspect_process_image_and_start(pid) {
        ProcessLookup::Found { started_at, .. } => is_recorded_process(true, started_at, status_written),
        ProcessLookup::NotFound => false,
        ProcessLookup::Unavailable => true,
    }
}

/// False for a thread of another process: Linux answers `kill(tid, 0)` and has a `/proc/<tid>` for it too (on
/// 17/12/2026 the pid of a dead server was a thread of rustdesk after the reboot), and its `Tgid` names its process.
/// Also false once `pid` is gone; anything else unreadable says nothing against it.
#[cfg(target_os = "linux")]
fn is_a_process(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/status")) {
        Ok(status) => {
            let tgid = status.lines().find_map(|l| l.strip_prefix("Tgid:")).and_then(|v| v.trim().parse::<u32>().ok());
            tgid.is_none_or(|tgid| tgid == pid)
        }
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

fn supervisor_runs(pid_val: Option<&Value>, status_written: Option<i64>) -> bool {
    let Some(pid) = json_positive_pid(pid_val) else {
        return false;
    };
    if !is_pid_running(pid) {
        return false;
    }
    match inspect_process_image_and_start(pid) {
        ProcessLookup::Found { image, started_at } => {
            if !SUPERVISOR_IMAGES.contains(&image.as_str()) {
                return false;
            }
            is_recorded_process(true, started_at, status_written)
        }
        ProcessLookup::NotFound => false,
        // Unreadable process info: trust liveness rather than spawning a duplicate supervisor.
        ProcessLookup::Unavailable => true,
    }
}

// ─── State & log helpers ─────────────────────────────────────────────────────

fn read_watchdog_state(home: &Path) -> WatchdogState {
    let path = home.join(STATE_FILE);
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}

fn write_watchdog_state(home: &Path, state: &WatchdogState) {
    let _ = fs::create_dir_all(home);
    let path = home.join(STATE_FILE);
    let tmp = home.join(format!("{STATE_FILE}.{}.tmp", std::process::id()));
    if let Ok(body) = serde_json::to_string(state) {
        if fs::write(&tmp, body).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

pub(crate) fn watchdog_log(home: &Path, level: &str, msg: &str) {
    let _ = fs::create_dir_all(home);
    let ts = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let line = format!("[{ts}] [{level}] [watchdog] {msg}\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_file(home)) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// The configuration autostart was set up with: `autostart.json` in the data folder, else the user's.
fn autostart_config(home: &Path) -> Option<autostart::AutoStartConfig> {
    fs::read_to_string(home.join("autostart.json"))
        .ok()
        .and_then(|raw| {
            serde_json::from_str::<autostart::AutoStartMetadata>(
                raw.trim_start_matches('\u{feff}'),
            )
            .ok()
        })
        .or_else(|| {
            autostart::user_home_dir()
                .ok()
                .and_then(|uh| autostart::load_metadata(&uh))
        })
        .map(|m| m.config)
}

/// The profile PPM runs under: the running one's, else the one autostart was set up with.
fn profile_of(status: &Value, auto_cfg: Option<&autostart::AutoStartConfig>) -> Option<String> {
    status
        .get("profile")
        .and_then(Value::as_str)
        .map(String::from)
        .or_else(|| auto_cfg.and_then(|c| c.profile.clone()))
}

/// Whether `pid` is a live process under a supervisor's image. An unreadable process table is a no: this names a
/// process to kill (`instance_locks::supervisor_lock_holder`).
pub(crate) fn is_live_supervisor_image(pid: u32) -> bool {
    is_pid_running(pid)
        && matches!(
            inspect_process_image_and_start(pid),
            ProcessLookup::Found { image, .. } if SUPERVISOR_IMAGES.contains(&image.as_str())
        )
}

fn spawn_detached_supervisor(
    home: &Path,
    status: &Value,
    why: &str,
    boot_at: Option<i64>,
    status_written: Option<i64>,
) -> storage::Result<()> {
    let reason = if why == FINISH_027_UPGRADE {
        StartReason {
            kind: "upgrade".into(),
            detail: Some(
                "Finished the upgrade from PPM 0.27: the old version could not restart itself, so PPM's watchdog \
                 stopped it and started this one"
                    .into(),
            ),
            requested_by: Some("PPM's watchdog task (Task Scheduler)".into()),
        }
    } else if why == "boot" {
        StartReason {
            kind: "boot".into(),
            detail: None,
            requested_by: Some("PPM's watchdog task (Task Scheduler), at logon".into()),
        }
    } else {
        StartReason {
            kind: "manual".into(),
            detail: Some("PPM's watchdog task found PPM not running".into()),
            requested_by: Some("PPM's watchdog task (Task Scheduler)".into()),
        }
    };
    let _ = write_restart_request(home, &reason, now_ms());

    // Reap any leftover server/supervisor PIDs from a dead previous run (sparing unrelated PIDs
    // via image + `is_recorded_process` + earlier-boot guard, and sparing adoptable edge/tunnel!).
    let mut protected = vec![std::process::id()];
    for key in ["edgePid", "tunnelPid", "shareHostPid", "shareHostTunnelPid"] {
        if let Some(p) = json_positive_pid(status.get(key)) {
            if !protected.contains(&p) {
                protected.push(p);
            }
        }
    }
    let leftovers = leftover_pids_to_kill(
        status,
        |p| {
            is_pid_running(p)
                && matches!(
                    inspect_process_image_and_start(p),
                    ProcessLookup::Found { image, started_at }
                        if (SUPERVISOR_IMAGES.contains(&image.as_str()) || image == "cloudflared")
                            && is_recorded_process(true, started_at, status_written)
                )
        },
        boot_at,
        status_written,
    );
    for pid in leftovers.pids {
        if matches!(
            inspect_process_image_and_start(pid),
            ProcessLookup::Found { image, .. } if SUPERVISOR_IMAGES.contains(&image.as_str())
        ) {
            kill_process_tree_protecting(pid, &protected);
        }
    }
    if let Some(tpid) = leftovers.tunnel {
        if matches!(
            inspect_process_image_and_start(tpid),
            ProcessLookup::Found { image, .. } if image == "cloudflared"
        ) {
            let t_protected: Vec<u32> = protected.iter().copied().filter(|&p| p != tpid).collect();
            kill_process_tree_protecting(tpid, &t_protected);
        }
    }

    let auto_cfg = autostart_config(home);

    let port = status
        .get("port")
        .and_then(|v| v.as_u64())
        .and_then(|n| u16::try_from(n).ok())
        .filter(|&p| p > 0)
        .or_else(|| auto_cfg.as_ref().map(|c| c.port))
        .unwrap_or(8080);
    let host = status
        .get("host")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| auto_cfg.as_ref().map(|c| c.host.clone()))
        .unwrap_or_else(|| "0.0.0.0".into());
    let profile = profile_of(status, auto_cfg.as_ref());
    let minimal = status.get("minimalMode").and_then(Value::as_bool) == Some(true)
        || auto_cfg.as_ref().is_some_and(|c| c.minimal);

    let work_dir = super::prepare_supervisor_work_dir(
        home,
        crate::app_files::has_self_contained_files(),
        env::current_dir().ok().as_deref(),
    )?;

    let exe = env::current_exe()?;
    let mut cmd = crate::hidden_spawn::command(exe);
    cmd.args(["__supervise__", &port.to_string(), &host]);
    if let Some(ref dir) = work_dir {
        cmd.current_dir(dir);
    }
    if let Some(ref p) = profile {
        if !p.is_empty() {
            cmd.arg(p);
        }
    }
    if minimal {
        cmd.arg("--minimal");
    }
    // The supervisor writes its records on stderr, as when `ppm start` starts it (`spawn_detached_process`): with stderr
    // discarded, a supervisor the watchdog started left no line at all when it failed or panicked.
    cmd.stdin(Stdio::null());
    match crate::platform::open_append_create_private_0600(&log_file(home))
        .and_then(|out| Ok((out.try_clone()?, out)))
    {
        Ok((out, err)) => {
            cmd.stdout(Stdio::from(out)).stderr(Stdio::from(err));
            cmd.env(crate::supervisor::STDIO_IS_LOG_ENV, "1");
        }
        Err(e) => {
            watchdog_log(home, "WARN", &format!("cannot open ppm.log for the supervisor's output: {e}"));
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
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
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }

    let _child = cmd.spawn()?;
    Ok(())
}

/// Best-effort coalesced `"PPM is down"` alert when the watchdog hits its 30-minute restart cap
/// (`notifyGaveUp` in `b22b8718:src/services/supervisor-watchdog/ensure-supervisor.ts`).
/// Only called on `EnsureAction::GiveUp`; the healthy/wait/start paths never open SQLite or Tokio.
fn notify_gave_up_best_effort(home: &Path, starts: usize) {
    let home = home.to_path_buf();
    let deliver = move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        let payload = notifications::Payload {
            title: "PPM is down".into(),
            body: format!(
                "PPM went down {starts} times in 30 minutes; its watchdog stopped restarting it for now. Start it with 'ppm start' once the machine has memory again."
            ),
            project: String::new(),
            session_id: String::new(),
            ..Default::default()
        };
        let _ = rt.block_on(async move {
            tokio::time::timeout(
                std::time::Duration::from_secs(15),
                notifications::broadcast_standalone(
                    &home,
                    "memory",
                    payload,
                    Some("watchdog-gave-up"),
                ),
            )
            .await
        });
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        let _ = std::thread::spawn(deliver).join();
    } else {
        deliver();
    }
}

/// Run one watchdog pass against `home` (`ppm __ensure_supervisor__`).
pub fn run_ensure_supervisor(home: &Path) -> storage::Result<EnsureAction> {
    run_ensure_supervisor_with(home, &mut notify_gave_up_best_effort)
}

/// One watchdog check at a time per data folder: the `\PPM` task's check and the one a stalled 0.27's server starts
/// (`stalled_027_serve_role`) could otherwise both prove the same 0.27, both stop it and both start a supervisor. The
/// file holds the checking process's PID. Removed on drop when still ours.
///
/// A check can be cut off (power cut, sign-out, the task's 5-minute limit) and leave the file behind, and its PID can
/// later belong to any other live process. So the file counts only while its holder is alive AND it is younger than
/// `CHECK_LOCK_MAX_AGE` (longer than any check, and than the task's 5-minute limit) AND its time is not in the future;
/// anything else is taken over. Otherwise one stale file would silence every later check and PPM would never come
/// back after a crash.
pub(crate) struct CheckLock {
    path: std::path::PathBuf,
}

pub(crate) const CHECK_LOCK_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Whether a lock file holding `holder` (its text), last written at `modified`, still counts at `now`.
pub(crate) fn check_lock_held(
    holder: &str,
    modified: std::time::SystemTime,
    now: std::time::SystemTime,
    alive: impl Fn(crate::platform::ProcessId) -> bool,
) -> bool {
    use crate::network::supervisor_state::parse_positive_pid;
    let fresh = now.duration_since(modified).is_ok_and(|age| age < CHECK_LOCK_MAX_AGE);
    let live = holder.trim().parse::<i64>().ok().and_then(|raw| parse_positive_pid(&json!(raw))).is_some_and(alive);
    fresh && live
}

impl CheckLock {
    pub(crate) fn take(home: &Path) -> Option<Self> {
        let path = home.join(".watchdog-check-lock");
        let me = std::process::id().to_string();
        if let Ok(mut f) = OpenOptions::new().write(true).create_new(true).open(&path) {
            return f.write_all(me.as_bytes()).is_ok().then_some(Self { path });
        }
        let holder = fs::read_to_string(&path).ok()?;
        let modified = fs::metadata(&path).and_then(|m| m.modified()).ok()?;
        if check_lock_held(&holder, modified, std::time::SystemTime::now(), crate::network::supervisor_state::pid_alive) {
            return None;
        }
        // Left by a process that is gone, too old, dated in the future, or not a PID: take it over.
        fs::write(&path, me.as_bytes()).ok()?;
        Some(Self { path })
    }
}

impl Drop for CheckLock {
    fn drop(&mut self) {
        if fs::read_to_string(&self.path).is_ok_and(|s| s.trim() == std::process::id().to_string()) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Testable entry point accepting a custom `notify_gave_up` sink (matching TS `EnsureRunOptions`).
pub fn run_ensure_supervisor_with(
    home: &Path,
    notify_gave_up: &mut dyn FnMut(&Path, usize),
) -> storage::Result<EnsureAction> {
    let Some(_check_lock) = CheckLock::take(home) else {
        let holder = fs::read_to_string(home.join(".watchdog-check-lock")).unwrap_or_default();
        watchdog_log(
            home,
            "INFO",
            &format!(
                "another watchdog check (PID {}) holds .watchdog-check-lock: skipping this one",
                holder.trim()
            ),
        );
        return Ok(EnsureAction::None { reason: "another watchdog check is running".into() });
    };
    // Taken before deciding anything (TS 5884e0be4): on 09/12/2026 a run still on its way to starting PPM after a
    // boot was joined 12 s later by the next, which read the same stale status.json and started a second PPM beside
    // it. A run that finds the lock held leaves the start to the one holding it.
    let db_file = storage::db_file_name(profile_of(&read_status(home), autostart_config(home).as_ref()).as_deref())?;
    let _start_lock = match instance_locks::hold_start_lock(home, &db_file) {
        HoldResult::Busy { .. } => return Ok(EnsureAction::None { reason: "starting".into() }),
        held => held,
    };
    // Recreate `<home>/work` with owner-only permissions if it was removed (ppm/138 nit (a)):
    // Windows runs `__ensure_supervisor__` every 2 minutes from Task Scheduler, healing a
    // deleted work folder before any supervisor/server start.
    if let Err(e) = super::autostart::ensure_work_dir(home) {
        watchdog_log(
            home,
            "WARN",
            &format!("Could not ensure work directory under {} ({e})", home.display()),
        );
    }
    let status = read_status(home);
    let has_status = status.is_object() && !status.as_object().is_none_or(|m| m.is_empty());
    let written = status_written_at(home);
    let now = now_ms();
    let status_age_ms = written.map(|w| now - w);
    let state = read_watchdog_state(home);
    let boot_at = machine_uptime_s().map(|up| now - (up * 1000.0) as i64);
    let mut supervisor_alive = supervisor_runs(status.get("supervisorPid"), written);
    // A PPM 0.27 binary install whose upgrade could not hand over keeps running from the binary this one replaced:
    // stopped here (proven, logged) so this build starts and finishes the upgrade (`stalled_027`). Memory is not a
    // reason to wait here or below: that 0.27 restarts its server as this binary, which refuses its unmoved data, until it
    // gives up and pauses, so PPM is down either way (a Windows Sandbox has about 4 GB and always reads as short).
    #[cfg(windows)]
    let finishing_027 = supervisor_alive && super::stalled_027::finish(home, &status, status_age_ms);
    #[cfg(not(windows))]
    let finishing_027 = false;
    if finishing_027 {
        supervisor_alive = false;
    }
    // A supervisor status.json does not name (one just starting, or a stray) still holds the database.
    supervisor_alive = supervisor_alive || process_lock::lock_held(&instance_locks::supervisor_lock_path(home, &db_file)).0;

    // Fast path when PPM is up: no memory read, no config, no DB.
    let commit = if !supervisor_alive && has_status {
        read_system_commit()
    } else {
        None
    };

    let outcome = decide_ensure(&EnsureFacts {
        now,
        boot_at,
        // A 0.27 just stopped to finish its upgrade counts as a run that did not stop, whatever its status says.
        status_state: if finishing_027 {
            Some("running".into())
        } else {
            status.get("state").and_then(Value::as_str).map(String::from)
        },
        status_age_ms,
        supervisor_alive,
        state,
        memory_exhausted: !finishing_027 && commit_exhausted(commit.as_ref()),
    });
    write_watchdog_state(home, &outcome.state);

    match &outcome.decision {
        EnsureAction::None { .. } => {}
        EnsureAction::Wait { waited_ms, .. } => {
            let desc = commit
                .as_ref()
                .map(describe_commit)
                .unwrap_or_else(|| "unreadable".into());
            watchdog_log(
                home,
                "WARN",
                &format!(
                    "PPM is not running, but the machine is out of memory ({desc}): waiting {}s so far before starting it",
                    (*waited_ms as f64 / 1000.0).round() as i64
                ),
            );
        }
        EnsureAction::GiveUp { starts } => {
            watchdog_log(
                home,
                "ERROR",
                &format!(
                    "PPM was started {starts} times in 30 minutes and is down again: not starting it again for now"
                ),
            );
            notify_gave_up(home, *starts);
        }
        EnsureAction::Start { why, after_wait_ms } => {
            let waited = after_wait_ms
                .map(|ms| format!(" after waiting {}s for memory", (ms as f64 / 1000.0).round() as i64))
                .unwrap_or_default();
            let reason_text = if why == "boot" {
                "first run since the machine started"
            } else {
                "its last run did not stop"
            };
            let (why, reason_text) = if finishing_027 {
                (FINISH_027_UPGRADE, "PPM 0.27 could not restart itself after its upgrade")
            } else {
                (why.as_str(), reason_text)
            };
            watchdog_log(
                home,
                "WARN",
                &format!("PPM is not running ({reason_text}) — starting it{waited}"),
            );
            spawn_detached_supervisor(home, &status, why, boot_at, written)?;
        }
    }

    Ok(outcome.decision)
}

// ─── CLI dispatch (`ppm-server __ensure_supervisor__ ...`) ───────────────────

#[derive(Serialize)]
struct CommitEval {
    commit: Option<SystemCommit>,
    exhausted: bool,
    description: Option<String>,
}

fn eval_commit_json(raw: &str) -> storage::Result<String> {
    let input: serde_json::Map<String, Value> = serde_json::from_str(raw)?;
    let mut out = serde_json::Map::with_capacity(input.len());
    for (k, v) in input {
        let text = v
            .as_str()
            .ok_or_else(|| format!("--commit-json entry '{k}' must be a string"))?;
        let commit = parse_linux_meminfo(text);
        let exhausted = commit_exhausted(commit.as_ref());
        let description = commit.as_ref().map(describe_commit);
        out.insert(
            k,
            serde_json::to_value(CommitEval {
                commit,
                exhausted,
                description,
            })?,
        );
    }
    Ok(serde_json::to_string(&Value::Object(out))?)
}

pub fn run_ensure_supervisor_cli(args: &[String]) -> storage::Result<()> {
    match args.get(2).map(String::as_str) {
        Some("--decide-json") => {
            let raw = args.get(3).ok_or("--decide-json requires JSON argument")?;
            let facts: EnsureFacts = serde_json::from_str(raw)?;
            let out = decide_ensure(&facts);
            println!("{}", serde_json::to_string(&out)?);
            Ok(())
        }
        Some("--leftover-json") => {
            let raw = args.get(3).ok_or("--leftover-json requires JSON argument")?;
            let input: Value = serde_json::from_str(raw)?;
            let mut leftover_out = serde_json::Map::new();
            if let Some(arr) = input.get("leftoverCases").and_then(Value::as_array) {
                for c in arr {
                    let name = c.get("name").and_then(Value::as_str).unwrap_or("");
                    let prev = c.get("prev").cloned().unwrap_or(Value::Null);
                    let alive_set: HashSet<u32> = c
                        .get("alivePids")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                                .collect()
                        })
                        .unwrap_or_default();
                    let boot = c.get("boot");
                    let boot_at = boot.and_then(|b| b.get("bootAt")).and_then(Value::as_i64);
                    let written = boot
                        .and_then(|b| b.get("statusWrittenAt"))
                        .and_then(Value::as_i64);
                    let res =
                        leftover_pids_to_kill(&prev, |p| alive_set.contains(&p), boot_at, written);
                    leftover_out.insert(name.into(), serde_json::to_value(res)?);
                }
            }
            let mut edge_out = serde_json::Map::new();
            if let Some(arr) = input.get("edgeCases").and_then(Value::as_array) {
                for c in arr {
                    let name = c.get("name").and_then(Value::as_str).unwrap_or("");
                    let prev = c.get("prev").cloned().unwrap_or(Value::Null);
                    let alive_set: HashSet<u32> = c
                        .get("alivePids")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                                .collect()
                        })
                        .unwrap_or_default();
                    let listener = c
                        .get("listener")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(0);
                    edge_out.insert(
                        name.into(),
                        Value::Bool(edge_holds_port(&prev, |p| alive_set.contains(&p), listener)),
                    );
                }
            }
            let mut rec_out = serde_json::Map::new();
            if let Some(arr) = input.get("recordedCases").and_then(Value::as_array) {
                for c in arr {
                    let name = c.get("name").and_then(Value::as_str).unwrap_or("");
                    let alive = c.get("alive").and_then(Value::as_bool).unwrap_or(false);
                    let started = c.get("startedAt").and_then(Value::as_i64);
                    let recorded = c.get("recordedAt").and_then(Value::as_i64);
                    rec_out.insert(
                        name.into(),
                        Value::Bool(is_recorded_process(alive, started, recorded)),
                    );
                }
            }
            println!(
                "{}",
                json!({
                    "leftover": leftover_out,
                    "edge": edge_out,
                    "recorded": rec_out,
                })
            );
            Ok(())
        }
        Some("--commit-json") => {
            let raw = args.get(3).ok_or("--commit-json requires JSON argument")?;
            println!("{}", eval_commit_json(raw)?);
            Ok(())
        }
        _ => {
            let home = storage::data_home()?;
            // A run holds the start lock until it exits: one that hung would keep every later run from starting PPM.
            let limit_home = home.clone();
            std::thread::spawn(move || {
                std::thread::sleep(WATCHDOG_RUN_LIMIT);
                watchdog_log(&limit_home, "ERROR", "watchdog run did not finish within 5 minutes — exiting so the next run can start PPM");
                std::process::exit(1);
            });
            match run_ensure_supervisor(&home) {
                Ok(_) => Ok(()),
                Err(e) => {
                    watchdog_log(&home, "ERROR", &format!("watchdog run failed: {e}"));
                    Err(e)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One watchdog check at a time: a second check while one holds the lock does nothing; the lock goes with its
    /// holder, and one left by a dead process is taken over.
    #[test]
    fn only_one_watchdog_check_runs_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let first = CheckLock::take(dir.path()).expect("first check takes the lock");
        assert!(CheckLock::take(dir.path()).is_none(), "a second check while the first runs");
        let mut notified = 0;
        let r = run_ensure_supervisor_with(dir.path(), &mut |_, _| notified += 1).unwrap();
        assert_eq!(r, EnsureAction::None { reason: "another watchdog check is running".into() });
        drop(first);
        assert!(!dir.path().join(".watchdog-check-lock").exists(), "released on drop");

        // Left by a process that no longer exists: taken over, then released.
        fs::write(dir.path().join(".watchdog-check-lock"), "4194300").unwrap();
        let taken = CheckLock::take(dir.path()).expect("a dead holder's lock is taken over");
        drop(taken);
        assert!(!dir.path().join(".watchdog-check-lock").exists());
        assert_eq!(notified, 0);
        // A skipped check leaves one line in the watchdog log.
        let log = fs::read_to_string(log_file(dir.path())).unwrap_or_default();
        assert!(log.contains("holds .watchdog-check-lock: skipping this one"), "{log}");
    }

    /// A lock left by a check that was cut off, whose PID now belongs to another live process, must not silence every
    /// later check: an old file is taken over even with a live holder, and so is one dated in the future. A fresh file
    /// with a live holder still blocks.
    #[test]
    fn a_stale_watchdog_lock_with_a_live_pid_is_taken_over() {
        let me = std::process::id().to_string(); // a live PID that is not a check
        let now = std::time::SystemTime::now();
        let alive = crate::network::supervisor_state::pid_alive;
        assert!(check_lock_held(&me, now - std::time::Duration::from_secs(60), now, alive), "fresh + live blocks");
        assert!(!check_lock_held(&me, now - CHECK_LOCK_MAX_AGE - std::time::Duration::from_secs(1), now, alive), "old");
        assert!(!check_lock_held(&me, now + std::time::Duration::from_secs(120), now, alive), "dated in the future");
        assert!(!check_lock_held("4194300", now, now, |_| false), "dead holder");
        assert!(!check_lock_held("not a pid", now, now, alive), "not a PID");

        // On disk: a file 11 minutes old naming a live PID is taken over.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".watchdog-check-lock");
        fs::write(&path, &me).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(now - std::time::Duration::from_secs(11 * 60))
            .unwrap();
        let taken = CheckLock::take(dir.path()).expect("an old lock is taken over though its PID is alive");
        drop(taken);
        assert!(!path.exists());
    }

    const NOW: i64 = 10_000_000_000;
    const BOOT: i64 = NOW - 5 * 60 * 60_000;

    fn base_facts() -> EnsureFacts {
        EnsureFacts {
            now: NOW,
            boot_at: Some(BOOT),
            status_state: Some("running".into()),
            status_age_ms: Some(5_000),
            supervisor_alive: false,
            state: WatchdogState {
                starts: vec![],
                boot_handled_at: Some(BOOT + 1_000),
                waiting_since: None,
                gave_up_at: None,
            },
            memory_exhausted: false,
        }
    }

    #[test]
    fn decide_ensure_covers_all_ts_rules() {
        // 1. Live supervisor marks boot handled and does nothing
        let mut f = base_facts();
        f.supervisor_alive = true;
        f.state = WatchdogState::default();
        let r = decide_ensure(&f);
        assert_eq!(r.decision, EnsureAction::None { reason: "running".into() });
        assert_eq!(r.state.boot_handled_at, Some(NOW));

        // 2. Dead supervisor starts with why=died
        let r = decide_ensure(&base_facts());
        assert_eq!(r.decision, EnsureAction::Start { why: "died".into(), after_wait_ms: None });
        assert_eq!(r.state.starts, vec![NOW]);

        // 3. Taken down stays down until next boot
        for st in [None, Some("stopped"), Some("stopping")] {
            let mut f = base_facts();
            f.status_state = st.map(String::from);
            assert_eq!(
                decide_ensure(&f).decision,
                EnsureAction::None { reason: "not-wanted".into() }
            );
        }

        // 4. First run since boot starts even if memory exhausted
        let mut f = base_facts();
        f.status_state = None;
        f.memory_exhausted = true;
        f.state = WatchdogState::default();
        assert_eq!(
            decide_ensure(&f).decision,
            EnsureAction::Start { why: "boot".into(), after_wait_ms: None }
        );

        // 5. Fresh upgrade stays quiet; expired upgrade starts
        let mut f = base_facts();
        f.status_state = Some("upgrading".into());
        f.status_age_ms = Some(UPGRADE_GRACE_MS - 1);
        assert_eq!(
            decide_ensure(&f).decision,
            EnsureAction::None { reason: "upgrading".into() }
        );
        f.status_age_ms = Some(UPGRADE_GRACE_MS);
        assert_eq!(
            decide_ensure(&f).decision,
            EnsureAction::Start { why: "died".into(), after_wait_ms: None }
        );

        // 6. Low memory waits up to MAX_MEMORY_WAIT_MS then starts
        let mut f = base_facts();
        f.memory_exhausted = true;
        let w1 = decide_ensure(&f);
        assert_eq!(w1.decision, EnsureAction::Wait { reason: "low-memory".into(), waited_ms: 0 });
        f.now = NOW + MAX_MEMORY_WAIT_MS;
        f.state = w1.state;
        assert_eq!(
            decide_ensure(&f).decision,
            EnsureAction::Start { why: "died".into(), after_wait_ms: Some(MAX_MEMORY_WAIT_MS) }
        );

        // 7. Rate limit gives up once, stays quiet, then retries after aging out
        let mut f = base_facts();
        f.state.starts = (0..MAX_STARTS)
            .map(|i| NOW - 60_000 * (MAX_STARTS as i64 - i as i64))
            .collect();
        let g = decide_ensure(&f);
        assert_eq!(g.decision, EnsureAction::GiveUp { starts: MAX_STARTS });
        f.now = NOW + 120_000;
        f.state = g.state.clone();
        assert_eq!(decide_ensure(&f).decision, EnsureAction::None { reason: "gave-up".into() });
        f.now = NOW + START_WINDOW_MS;
        assert!(matches!(decide_ensure(&f).decision, EnsureAction::Start { .. }));
    }

    #[test]
    fn leftover_edge_recorded_pid_and_commit_match_ts() {
        let prev = json!({ "state": "running", "supervisorPid": 10, "pid": 20, "tunnelPid": 30, "edgePid": 40 });
        assert_eq!(
            leftover_pids_to_kill(&prev, |_| true, Some(100), Some(200)),
            LeftoverResult { pids: vec![10, 20], tunnel: None }
        );
        assert_eq!(
            leftover_pids_to_kill(&prev, |_| true, Some(300), Some(200)),
            LeftoverResult { pids: vec![], tunnel: None }
        );
        let stopped = json!({ "state": "stopped", "supervisorPid": 10, "pid": 20, "tunnelPid": 30 });
        assert_eq!(
            leftover_pids_to_kill(&stopped, |p| p != 10, Some(100), Some(200)),
            LeftoverResult { pids: vec![20], tunnel: Some(30) }
        );

        assert!(edge_holds_port(&prev, |p| p == 40, 40));
        assert!(!edge_holds_port(&prev, |p| p == 40, 0));
        assert!(!edge_holds_port(&prev, |p| p == 40, 99));

        assert!(is_recorded_process(true, Some(10_000), Some(20_000)));
        assert!(is_recorded_process(true, Some(21_999), Some(20_000)));
        assert!(!is_recorded_process(true, Some(22_001), Some(20_000)));
        assert!(!is_recorded_process(false, Some(10_000), Some(20_000)));
        assert!(is_recorded_process(true, None, Some(20_000)));
        assert!(is_recorded_process(true, Some(30_000), None));

        let mem = "MemTotal: 32768000 kB\nMemAvailable: 1024000 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n";
        let c = parse_linux_meminfo(mem).unwrap();
        assert_eq!(c, SystemCommit { free_mb: 1000, limit_mb: 32000 });
        assert!(commit_exhausted(Some(&c)));
        assert_eq!(describe_commit(&c), "1.0 of 31.3 GB free");
    }

    /// TS 5884e0be4's start race: after a reboot two watchdog runs 12 s apart both found the old status.json
    /// unanswered and both started PPM. A run now leaves the start to one already holding the start lock, and counts a
    /// supervisor status.json does not name (one just starting) as running.
    #[test]
    fn a_run_leaves_a_start_in_progress_alone_and_sees_an_unnamed_supervisor() {
        use crate::supervisor::process_lock::tests::{kill_hard, spawn_holder};
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        // A previous run that died: nothing named in status.json is alive.
        fs::write(home.join("status.json"), r#"{"state":"running","supervisorPid":999999,"profile":"p89"}"#).unwrap();
        let db_file = storage::db_file_name(Some("p89")).unwrap();
        let mut never = |_: &Path, _: usize| panic!("no give-up here");

        let (starter, status) = spawn_holder(&instance_locks::start_lock_path(home, &db_file));
        assert_eq!(status, "held");
        assert_eq!(run_ensure_supervisor_with(home, &mut never).unwrap(), EnsureAction::None { reason: "starting".into() });
        kill_hard(starter);

        let (supervisor, status) = spawn_holder(&instance_locks::supervisor_lock_path(home, &db_file));
        assert_eq!(status, "held");
        assert_eq!(run_ensure_supervisor_with(home, &mut never).unwrap(), EnsureAction::None { reason: "running".into() });
        kill_hard(supervisor);
        assert!(!process_lock::lock_held(&instance_locks::start_lock_path(home, &db_file)).0, "the run let go of the start lock");
    }

    #[test]
    fn give_up_notifies_once_and_suppresses_next_decision() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let now = now_ms();
        let starts: Vec<i64> = (0..MAX_STARTS)
            .map(|i| now - 60_000 * (MAX_STARTS as i64 - i as i64))
            .collect();
        write_watchdog_state(
            home,
            &WatchdogState {
                starts,
                boot_handled_at: Some(now - 1_000),
                waiting_since: None,
                gave_up_at: None,
            },
        );
        fs::write(
            home.join("status.json"),
            r#"{"state":"running","supervisorPid":999999}"#,
        )
        .unwrap();

        let mut delivered = Vec::new();
        let first = run_ensure_supervisor_with(home, &mut |_h, n| delivered.push(n)).unwrap();
        assert_eq!(first, EnsureAction::GiveUp { starts: MAX_STARTS });
        assert_eq!(delivered, vec![MAX_STARTS]);

        // Second run while rate limit holds: suppressed ("gave-up"), no duplicate notification.
        let second = run_ensure_supervisor_with(home, &mut |_h, n| delivered.push(n)).unwrap();
        assert_eq!(
            second,
            EnsureAction::None {
                reason: "gave-up".into()
            }
        );
        assert_eq!(delivered, vec![MAX_STARTS]);
        assert!(
            !home.join("ppm-rs.db").exists(),
            "custom sink / non-DB path must never create ppm-rs.db"
        );
    }

    #[test]
    fn give_up_best_effort_delivers_to_feed_and_ntfy_once_and_respects_memory_switch() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let srv_received = received.clone();
        let srv_stop = stop.clone();
        let server_thread = std::thread::spawn(move || {
            while !srv_stop.load(std::sync::atomic::Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        srv_received
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        {
            let db = storage::open(home).unwrap();
            notifications::write(
                &db,
                "ntfy",
                &json!({
                    "server": format!("http://{addr}"),
                    "topic": "ppm-watchdog-test",
                    "token": ""
                }),
            )
            .unwrap();
            notifications::write(
                &db,
                "notifications",
                &json!({
                    // "Low memory" off (its default since ppm/343): "PPM is down" goes out all the same.
                    "events": { "memory": false },
                    "delay_seconds": 0,
                    "telegram": false,
                    "ntfy": true
                }),
            )
            .unwrap();
        }

        let now = now_ms();
        let starts: Vec<i64> = (0..MAX_STARTS)
            .map(|i| now - 60_000 * (MAX_STARTS as i64 - i as i64))
            .collect();
        write_watchdog_state(
            home,
            &WatchdogState {
                starts,
                boot_handled_at: Some(now - 1_000),
                waiting_since: None,
                gave_up_at: None,
            },
        );
        fs::write(
            home.join("status.json"),
            r#"{"state":"running","supervisorPid":999999}"#,
        )
        .unwrap();

        // First GiveUp -> records feed row AND posts once to ntfy.
        let first = run_ensure_supervisor(home).unwrap();
        assert_eq!(first, EnsureAction::GiveUp { starts: MAX_STARTS });

        // Second run -> suppressed ("gave-up"), MUST NOT post or insert a second feed row.
        let second = run_ensure_supervisor(home).unwrap();
        assert_eq!(
            second,
            EnsureAction::None {
                reason: "gave-up".into()
            }
        );

        stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = server_thread.join();

        let db = storage::open(home).unwrap();
        let rows: Vec<(String, String, String)> = db
            .prepare("SELECT kind, title, body FROM notification_feed ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows.len(), 1, "expected exactly one feed row, got {rows:?}");
        assert_eq!(rows[0].0, "other");
        assert_eq!(rows[0].1, "PPM is down");
        assert!(rows[0].2.contains("5 times in 30 minutes"));

        let posts = received.lock().unwrap();
        assert_eq!(posts.len(), 1, "expected exactly one ntfy POST, got {}", posts.len());
        assert!(posts[0].contains("PPM is down"));
        assert!(posts[0].contains("5 times in 30 minutes"));
    }

    #[test]
    fn commit_json_preserves_input_key_order_deterministically() {
        let raw = r#"{"healthy":"MemTotal: 32768000 kB\nMemAvailable: 16384000 kB\nSwapTotal: 8192000 kB\nSwapFree: 8192000 kB\n","exhaustedMb":"MemTotal: 32768000 kB\nMemAvailable: 1024000 kB\nSwapTotal: 8192000 kB\nSwapFree: 512000 kB\n","exhaustedShare":"MemTotal: 104857600 kB\nMemAvailable: 4096000 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n","missing":"MemTotal: 1024 kB\n"}"#;
        let expected = r#"{"healthy":{"commit":{"freeMB":24000,"limitMB":40000},"exhausted":false,"description":"23.4 of 39.1 GB free"},"exhaustedMb":{"commit":{"freeMB":1500,"limitMB":40000},"exhausted":true,"description":"1.5 of 39.1 GB free"},"exhaustedShare":{"commit":{"freeMB":4000,"limitMB":102400},"exhausted":true,"description":"3.9 of 100.0 GB free"},"missing":{"commit":null,"exhausted":false,"description":null}}"#;
        for _ in 0..20 {
            assert_eq!(eval_commit_json(raw).unwrap(), expected);
        }
    }

    #[test]
    fn ensure_supervisor_recreates_deleted_work_dir_with_private_permissions() {
        use crate::supervisor::process_lock::tests::{kill_hard, spawn_holder};

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let work = home.join("work");

        // Simulate a working directory previously created by `autostart enable`, then deleted.
        storage::platform_win::create_private_dir_all(&work).unwrap();
        fs::remove_dir_all(&work).unwrap();
        assert!(!work.exists());

        // Fast path: supervisor is alive (holds its instance lock).
        fs::write(
            home.join("status.json"),
            r#"{"state":"running","supervisorPid":999999,"profile":"p138b"}"#,
        )
        .unwrap();
        let db_file = storage::db_file_name(Some("p138b")).unwrap();
        let (supervisor, lock_status) = spawn_holder(&instance_locks::supervisor_lock_path(home, &db_file));
        assert_eq!(lock_status, "held");
        let mut never = |_: &Path, _: usize| panic!("unexpected notify");
        let res = run_ensure_supervisor_with(home, &mut never).unwrap();
        kill_hard(supervisor);
        assert_eq!(res, EnsureAction::None { reason: "running".into() });
        assert!(work.is_dir(), "expected __ensure_supervisor__ to recreate {}", work.display());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&work).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "recreated work dir must be private (0700), got {mode:o}");
        }

        // Delete again and verify the stopped ("not-wanted") path also heals it.
        fs::remove_dir_all(&work).unwrap();
        fs::write(home.join("status.json"), r#"{"state":"stopped"}"#).unwrap();
        assert_eq!(
            run_ensure_supervisor_with(home, &mut never).unwrap(),
            EnsureAction::None { reason: "not-wanted".into() }
        );
        assert!(work.is_dir(), "expected stopped watchdog pass to recreate {}", work.display());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&work).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "recreated work dir must be private (0700), got {mode:o}");
        }
    }

    /// A process of this test's own, stopped when dropped. These tests signal nothing else.
    #[cfg(unix)]
    struct Child(std::process::Child);
    #[cfg(unix)]
    impl Child {
        fn sleep() -> Self {
            Self(std::process::Command::new("sleep").arg("30").spawn().unwrap())
        }
    }
    #[cfg(unix)]
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// After a crash `status.json` stays behind and its pids go to programs started later: none of them is ours.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_live_pid_that_started_after_the_record_is_not_the_recorded_process() {
        let child = Child::sleep();
        assert!(!is_live_recorded_pid(child.0.id(), Some(now_ms() - 3_600_000)));
        assert!(!is_live_recorded_pid(child.0.id(), Some(now_ms() - START_GRACE_MS - 5_000)));
    }

    /// Linux answers `kill(tid, 0)` and has a `/proc/<tid>`: on 17/12/2026 a dead server's pid was a thread of
    /// another program after the reboot. The thread is older than the record here, so only its being a thread tells.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_pid_that_is_now_a_thread_is_not_the_recorded_process() {
        let (tid_tx, tid_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            // SAFETY: gettid has no preconditions.
            tid_tx.send(unsafe { libc::gettid() } as u32).unwrap();
            let _ = stop_rx.recv();
        });
        let tid = tid_rx.recv().unwrap();
        assert_ne!(tid, std::process::id());
        let (recorded, unrecorded) = (is_live_recorded_pid(tid, Some(now_ms())), is_live_recorded_pid(tid, None));
        stop_tx.send(()).unwrap();
        thread.join().unwrap();
        assert!(!recorded && !unrecorded, "{tid} is a thread of this test process");
    }

    /// Never the other way round: a wrong "not running" would start a second PPM, or leave one alive on `ppm stop`.
    #[cfg(unix)]
    #[test]
    fn a_process_still_running_since_the_record_is_the_recorded_process() {
        // Written in the very moment the process starts: the boot time is whole seconds and the start whole ticks, so
        // the computed start may fall a little after the record. The grace covers it.
        let before = now_ms();
        let child = Child::sleep();
        assert!(is_live_recorded_pid(child.0.id(), Some(before)));
        assert!(is_live_recorded_pid(child.0.id(), Some(now_ms())));
        assert!(is_live_recorded_pid(child.0.id(), Some(now_ms() + 3_600_000)));
        assert!(is_live_recorded_pid(child.0.id(), None), "no record time: liveness decides, as before");
        assert!(is_live_recorded_pid(std::process::id(), Some(now_ms())));
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_ended_is_not_the_recorded_process() {
        let mut child = Child::sleep();
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        assert!(!is_live_recorded_pid(child.0.id(), Some(now_ms())));
    }
}
