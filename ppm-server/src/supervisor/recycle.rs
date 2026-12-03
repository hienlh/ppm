//! Supervisor / server / edge memory recycle policies and server activity file
//! (`b22b8718:src/services/{process-recycle-policy,edge-recycle-policy,server-activity-file,memory-diagnostics-native}.ts`).
//!
//! Pure policy state machines (`decide_recycle`, `quiet_enough`, `should_recycle_edge`,
//! `next_server_activity`), atomic `<home>/server-activity.<pid>.json` persistence, and
//! cross-platform per-PID private bytes reader (Windows `K32GetProcessMemoryInfo` /
//! Linux `/proc/<pid>/status` `RssAnon + VmSwap`).

use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

// ─── Process recycle constants (`process-recycle-policy.ts`) ─────────────────

pub const SUPERVISOR_RECYCLE_MB_ENV: &str = "PPM_SUPERVISOR_RECYCLE_MB";
pub const SERVER_RECYCLE_MB_ENV: &str = "PPM_SERVER_RECYCLE_MB";
pub const DEFAULT_SUPERVISOR_RECYCLE_MB: u64 = 2048;
pub const DEFAULT_SERVER_RECYCLE_MB: u64 = 3584;
pub const RECYCLE_QUIET_MS: i64 = 5 * 60_000;
pub const RECYCLE_CONFIRM_READINGS: u32 = 3;
pub const RECYCLE_COOLDOWN_MS: i64 = 30 * 60_000;
pub const ACTIVITY_MAX_AGE_MS: i64 = 2 * 60_000;
pub const PROCESS_RECYCLE_INTERVAL_MS: u64 = 60_000;

// ─── Edge recycle constants (`edge-recycle-policy.ts`) ───────────────────────

pub const EDGE_RECYCLE_MB_ENV: &str = "PPM_EDGE_RECYCLE_MB";
pub const DEFAULT_EDGE_RECYCLE_MB: u64 = 1536;
pub const EDGE_RECYCLE_QUIET_CONNECTIONS: usize = 2;
pub const EDGE_RECYCLE_CHECK_MS: u64 = 60_000;
pub const EDGE_RECYCLE_CONFIRM_READINGS: u32 = 2;
pub const EDGE_RECYCLE_EXIT_CODE: i32 = 75;
pub const EDGE_RECYCLE_WATCH_MS: u64 = 250;

// ─── Server activity constants (`server-activity-file.ts`) ───────────────────

pub const SERVER_ACTIVITY_INTERVAL_MS: u64 = 30_000;
pub const TERMINAL_ACTIVE_MS: i64 = 15 * 60_000;

// ─── Limit parsers ───────────────────────────────────────────────────────────

/// Parse a recycle limit in MB from `raw` env value, or `None` when recycling is off
/// (`!is_windows` or `0`). Matches TS `recycleLimitMB` / `edgeRecycleLimitMB`.
pub fn recycle_limit_mb(raw: Option<&str>, fallback_mb: u64, is_windows: bool) -> Option<u64> {
    if !is_windows {
        return None;
    }
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some(fallback_mb);
    };
    let Ok(mb) = trimmed.parse::<f64>() else {
        return Some(fallback_mb);
    };
    if !mb.is_finite() || mb < 0.0 {
        return Some(fallback_mb);
    }
    if mb == 0.0 {
        None
    } else {
        Some(mb.round() as u64)
    }
}

pub fn recycle_platform_is_windows() -> bool {
    if cfg!(windows) {
        return true;
    }
    std::env::var("PPM_RECYCLE_FORCE_PLATFORM")
        .ok()
        .is_some_and(|v| v == "win32")
}

pub fn supervisor_recycle_limit_mb() -> Option<u64> {
    let raw = std::env::var(SUPERVISOR_RECYCLE_MB_ENV).ok();
    recycle_limit_mb(
        raw.as_deref(),
        DEFAULT_SUPERVISOR_RECYCLE_MB,
        recycle_platform_is_windows(),
    )
}

pub fn server_recycle_limit_mb() -> Option<u64> {
    let raw = std::env::var(SERVER_RECYCLE_MB_ENV).ok();
    recycle_limit_mb(
        raw.as_deref(),
        DEFAULT_SERVER_RECYCLE_MB,
        recycle_platform_is_windows(),
    )
}

pub fn edge_recycle_limit_mb() -> Option<u64> {
    let raw = std::env::var(EDGE_RECYCLE_MB_ENV).ok();
    recycle_limit_mb(
        raw.as_deref(),
        DEFAULT_EDGE_RECYCLE_MB,
        recycle_platform_is_windows(),
    )
}

fn env_u64(key: &str, fallback: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(fallback)
}

pub fn process_recycle_interval_ms() -> u64 {
    env_u64("PPM_PROCESS_RECYCLE_INTERVAL_MS", PROCESS_RECYCLE_INTERVAL_MS)
}

pub fn recycle_quiet_ms() -> i64 {
    env_u64("PPM_RECYCLE_QUIET_MS", RECYCLE_QUIET_MS as u64) as i64
}

pub fn recycle_cooldown_ms() -> i64 {
    env_u64("PPM_RECYCLE_COOLDOWN_MS", RECYCLE_COOLDOWN_MS as u64) as i64
}

pub fn edge_recycle_check_ms() -> u64 {
    env_u64("PPM_EDGE_RECYCLE_CHECK_MS", EDGE_RECYCLE_CHECK_MS)
}

pub fn server_activity_interval_ms() -> u64 {
    env_u64("PPM_SERVER_ACTIVITY_INTERVAL_MS", SERVER_ACTIVITY_INTERVAL_MS)
}

/// Start writing `<home>/server-activity.<pid>.json` on `SERVER_ACTIVITY_INTERVAL_MS` while
/// memory recycling is active (`server-activity-reporter.ts`). Returns a drop guard that removes
/// the server's activity file on clean shutdown.
pub struct ServerActivityGuard {
    home: PathBuf,
    pid: u32,
    abort: Option<tokio::task::AbortHandle>,
}

impl Drop for ServerActivityGuard {
    fn drop(&mut self) {
        if let Some(h) = self.abort.take() {
            h.abort();
        }
        remove_server_activity(&self.home, self.pid);
    }
}

pub fn start_server_activity_reporter(server: crate::Server) -> Option<ServerActivityGuard> {
    if supervisor_recycle_limit_mb().is_none() && server_recycle_limit_mb().is_none() {
        return None;
    }
    let home = (*server.home).clone();
    let pid = std::process::id();
    remove_other_server_activity(&home, pid);

    let tick = move |server: &crate::Server, last: &mut Option<ServerActivity>| {
        let now_ms = super::start_reason::now_ms();
        let now_u64 = now_ms.max(0) as u64;
        let counts = ActivityCounts {
            busy_chats: server.chats.busy_chat_count(),
            active_terminals: server
                .terminals
                .active_count(now_u64, TERMINAL_ACTIVE_MS as u64),
            remote_desktop_sessions: server.remote_desktop.hub.open_sockets_count(),
        };
        let next = next_server_activity(pid, now_ms, counts, last.as_ref());
        *last = Some(next.clone());
        let _ = write_server_activity(&server.home, &next);
    };

    let mut initial_last = None;
    tick(&server, &mut initial_last);

    let interval_ms = server_activity_interval_ms();
    let handle = tokio::spawn(async move {
        let mut last = initial_last;
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(interval_ms));
        interval.tick().await; // skip immediate tick (already written above)
        loop {
            interval.tick().await;
            tick(&server, &mut last);
        }
    });

    Some(ServerActivityGuard {
        home,
        pid,
        abort: Some(handle.abort_handle()),
    })
}

// ─── Edge recycle policy (`edge-recycle-policy.ts`) ──────────────────────────

pub fn edge_over_limit(private_mb: Option<u64>, limit_mb: Option<u64>) -> bool {
    matches!((private_mb, limit_mb), (Some(p), Some(l)) if p >= l)
}

pub fn should_recycle_edge(
    private_mb: Option<u64>,
    open_connections: usize,
    limit_mb: Option<u64>,
    quiet_connections: usize,
) -> bool {
    edge_over_limit(private_mb, limit_mb) && open_connections <= quiet_connections
}

// ─── Server activity file (`server-activity-file.ts`) ────────────────────────

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerActivity {
    pub pid: u32,
    pub at: i64,
    pub busy: bool,
    #[serde(rename = "quietSince", default, skip_serializing_if = "Option::is_none")]
    pub quiet_since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasons: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActivityCounts {
    pub busy_chats: usize,
    pub active_terminals: usize,
    pub remote_desktop_sessions: usize,
}

pub fn server_activity_path(ppm_dir: &Path, pid: u32) -> PathBuf {
    ppm_dir.join(format!("server-activity.{pid}.json"))
}

pub fn write_server_activity(ppm_dir: &Path, activity: &ServerActivity) -> std::io::Result<()> {
    let path = server_activity_path(ppm_dir, activity.pid);
    let tmp = ppm_dir.join(format!("server-activity.{}.json.tmp", activity.pid));
    let body = serde_json::to_vec(activity)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, body)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn remove_server_activity(ppm_dir: &Path, pid: u32) {
    let _ = fs::remove_file(server_activity_path(ppm_dir, pid));
}

pub fn remove_other_server_activity(ppm_dir: &Path, keep_pid: u32) {
    let Ok(entries) = fs::read_dir(ppm_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("server-activity.") else {
            continue;
        };
        let pid_part = rest
            .strip_suffix(".json.tmp")
            .or_else(|| rest.strip_suffix(".json"));
        let Some(pid) = pid_part.and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid != keep_pid {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub fn read_server_activity(ppm_dir: &Path, pid: u32) -> Option<ServerActivity> {
    let raw = fs::read_to_string(server_activity_path(ppm_dir, pid)).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let obj = val.as_object()?;
    let file_pid = obj.get("pid")?.as_u64().and_then(|n| u32::try_from(n).ok())?;
    let at = obj.get("at")?.as_i64()?;
    let busy = obj.get("busy")?.as_bool()?;
    if file_pid != pid {
        return None;
    }
    let quiet_since = obj.get("quietSince").and_then(|v| v.as_i64());
    let reasons = obj.get("reasons").and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    });
    Some(ServerActivity {
        pid,
        at,
        busy,
        quiet_since,
        reasons,
    })
}

pub fn next_server_activity(
    pid: u32,
    now_ms: i64,
    counts: ActivityCounts,
    previous: Option<&ServerActivity>,
) -> ServerActivity {
    let mut reasons = Vec::new();
    if counts.busy_chats > 0 {
        reasons.push(format!("{} chat(s) working", counts.busy_chats));
    }
    if counts.active_terminals > 0 {
        reasons.push(format!(
            "{} terminal(s) printed in the last {} min",
            counts.active_terminals,
            TERMINAL_ACTIVE_MS / 60_000
        ));
    }
    if counts.remote_desktop_sessions > 0 {
        reasons.push(format!(
            "{} remote desktop session(s) open",
            counts.remote_desktop_sessions
        ));
    }
    if !reasons.is_empty() {
        return ServerActivity {
            pid,
            at: now_ms,
            busy: true,
            quiet_since: None,
            reasons: Some(reasons),
        };
    }
    let quiet_since = match previous {
        Some(prev) if !prev.busy => prev.quiet_since.unwrap_or(now_ms),
        _ => now_ms,
    };
    ServerActivity {
        pid,
        at: now_ms,
        busy: false,
        quiet_since: Some(quiet_since),
        reasons: None,
    }
}

// ─── Process recycle policy (`process-recycle-policy.ts`) ────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecycleLimits {
    pub supervisor_mb: Option<u64>,
    pub server_mb: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct RecycleReadings<'a> {
    pub now_ms: i64,
    pub supervisor_mb: Option<u64>,
    pub server_mb: Option<u64>,
    pub server_pid: Option<u32>,
    pub activity: Option<&'a ServerActivity>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecycleState {
    pub supervisor_over: u32,
    pub server_over: u32,
    pub last_recycle_at: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecycleTarget {
    Supervisor,
    Server,
}

impl RecycleTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Supervisor => "supervisor",
            Self::Server => "server",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecycleAction {
    None,
    Wait { target: RecycleTarget, why: String },
    Server { detail: String },
    Supervisor { detail: String },
}

fn over(mb: Option<u64>, limit: Option<u64>) -> bool {
    matches!((mb, limit), (Some(v), Some(l)) if v >= l)
}

pub fn quiet_enough(
    activity: Option<&ServerActivity>,
    server_pid: Option<u32>,
    now_ms: i64,
    quiet_window_ms: i64,
) -> Result<(), String> {
    let (Some(act), Some(pid)) = (activity, server_pid) else {
        return Err("the server has not reported its activity".into());
    };
    if act.pid != pid {
        return Err("the server has not reported its activity".into());
    }
    if now_ms.saturating_sub(act.at) > ACTIVITY_MAX_AGE_MS {
        return Err("the server's activity report is stale".into());
    }
    let Some(quiet_since) = act.quiet_since.filter(|_| !act.busy) else {
        let detail = act
            .reasons
            .as_deref()
            .filter(|r| !r.is_empty())
            .map(|r| r.join(", "))
            .unwrap_or_else(|| "work is running".into());
        return Err(format!("busy: {detail}"));
    };
    let quiet_for = now_ms.saturating_sub(quiet_since);
    if quiet_for < quiet_window_ms {
        let secs = ((quiet_for as f64) / 1000.0).round().max(0.0) as i64;
        return Err(format!("quiet for only {secs}s"));
    }
    Ok(())
}

pub fn decide_recycle(
    state: RecycleState,
    r: &RecycleReadings<'_>,
    limits: RecycleLimits,
    quiet_window_ms: i64,
    cooldown_ms: i64,
) -> (RecycleState, RecycleAction) {
    let next = RecycleState {
        supervisor_over: if over(r.supervisor_mb, limits.supervisor_mb) {
            state.supervisor_over.saturating_add(1)
        } else {
            0
        },
        server_over: if over(r.server_mb, limits.server_mb) {
            state.server_over.saturating_add(1)
        } else {
            0
        },
        last_recycle_at: state.last_recycle_at,
    };

    let target = if next.supervisor_over >= RECYCLE_CONFIRM_READINGS {
        Some(RecycleTarget::Supervisor)
    } else if next.server_over >= RECYCLE_CONFIRM_READINGS {
        Some(RecycleTarget::Server)
    } else {
        None
    };

    let Some(target) = target else {
        return (next, RecycleAction::None);
    };

    if let Some(last) = state.last_recycle_at {
        if r.now_ms.saturating_sub(last) < cooldown_ms {
            return (
                next,
                RecycleAction::Wait {
                    target,
                    why: "a recycle ran less than 30 minutes ago".into(),
                },
            );
        }
    }

    if let Err(why) = quiet_enough(r.activity, r.server_pid, r.now_ms, quiet_window_ms) {
        return (next, RecycleAction::Wait { target, why });
    }

    let action = match target {
        RecycleTarget::Supervisor => RecycleAction::Supervisor {
            detail: format!(
                "the supervisor held {}MB of private bytes (limit {}MB)",
                r.supervisor_mb.unwrap_or(0),
                limits.supervisor_mb.unwrap_or(0)
            ),
        },
        RecycleTarget::Server => RecycleAction::Server {
            detail: format!(
                "the server held {}MB of private bytes (limit {}MB)",
                r.server_mb.unwrap_or(0),
                limits.server_mb.unwrap_or(0)
            ),
        },
    };
    (
        RecycleState {
            supervisor_over: 0,
            server_over: 0,
            last_recycle_at: Some(r.now_ms),
        },
        action,
    )
}

// ─── Native private bytes reader (`memory-diagnostics-native.ts`) ────────────

/// Parse `RssAnon` + `VmSwap` from Linux `/proc/<pid>/status` (`parseProcStatus`).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub fn parse_proc_status_private_mb(text: &str) -> Option<u64> {
    let kb = |key: &str| -> Option<u64> {
        text.lines().find_map(|line| {
            let rest = line.strip_prefix(key)?;
            let mut parts = rest.split_whitespace();
            let val = parts.next()?.parse::<u64>().ok()?;
            let unit = parts.next()?;
            (unit == "kB").then_some(val)
        })
    };
    let anon = kb("RssAnon:")?;
    let swap = kb("VmSwap:").unwrap_or(0);
    let mb = ((anon.saturating_add(swap)) as f64 / 1024.0).round() as u64;
    (mb > 0).then_some(mb)
}

/// Read one process's private bytes in MB (Windows `PrivateUsage`; Linux `RssAnon + VmSwap`).
/// Returns `None` when unreadable or 0 (never panics).
pub fn read_process_private_mb(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    #[cfg(windows)]
    {
        read_windows_process_private_mb(pid)
    }
    #[cfg(target_os = "linux")]
    {
        let text = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        parse_proc_status_private_mb(&text)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

#[cfg(windows)]
fn read_windows_process_private_mb(pid: u32) -> Option<u64> {
    use std::ffi::c_void;

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    #[repr(C)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::size_of::<ProcessMemoryCountersEx>() == 80);
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::offset_of!(ProcessMemoryCountersEx, private_usage) == 72);

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> *mut c_void;
        fn CloseHandle(hObject: *mut c_void) -> i32;
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            ppsmem_counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
    }

    unsafe {
        let handle = if pid == std::process::id() {
            (-1isize) as *mut c_void
        } else {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
        };
        if handle.is_null() {
            return None;
        }
        let mut counters = ProcessMemoryCountersEx {
            cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
            private_usage: 0,
        };
        let ok = K32GetProcessMemoryInfo(handle, &mut counters, counters.cb);
        if pid != std::process::id() {
            let _ = CloseHandle(handle);
        }
        if ok == 0 {
            return None;
        }
        let mb = ((counters.private_usage as f64) / (1024.0 * 1024.0)).round() as u64;
        (mb > 0).then_some(mb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycle_limit_parses_platform_zero_invalid_and_override() {
        assert_eq!(recycle_limit_mb(None, 2048, false), None);
        assert_eq!(recycle_limit_mb(Some("512"), 2048, false), None);
        assert_eq!(recycle_limit_mb(None, 2048, true), Some(2048));
        assert_eq!(recycle_limit_mb(Some(""), 2048, true), Some(2048));
        assert_eq!(recycle_limit_mb(Some("0"), 2048, true), None);
        assert_eq!(recycle_limit_mb(Some("-5"), 2048, true), Some(2048));
        assert_eq!(recycle_limit_mb(Some("NaN"), 2048, true), Some(2048));
        assert_eq!(recycle_limit_mb(Some("1535.6"), 1536, true), Some(1536));
    }

    #[test]
    fn decide_recycle_confirms_three_readings_prefers_supervisor_and_enforces_quiet_and_cooldown() {
        let limits = RecycleLimits {
            supervisor_mb: Some(2000),
            server_mb: Some(3000),
        };
        let t0 = 1_000_000i64;
        let quiet_act = ServerActivity {
            pid: 42,
            at: t0,
            busy: false,
            quiet_since: Some(t0 - RECYCLE_QUIET_MS - 1_000),
            reasons: None,
        };
        let mut st = RecycleState::default();

        // 1st and 2nd over-limit readings do not trigger yet; a dip resets streak.
        let (s1, a1) = decide_recycle(
            st,
            &RecycleReadings {
                now_ms: t0,
                supervisor_mb: Some(2100),
                server_mb: Some(3200),
                server_pid: Some(42),
                activity: Some(&quiet_act),
            },
            limits,
            RECYCLE_QUIET_MS,
            RECYCLE_COOLDOWN_MS,
        );
        assert_eq!(a1, RecycleAction::None);
        assert_eq!(s1.supervisor_over, 1);
        assert_eq!(s1.server_over, 1);

        let (s2, a2) = decide_recycle(
            s1,
            &RecycleReadings {
                now_ms: t0 + 1_000,
                supervisor_mb: Some(1900),
                server_mb: Some(3200),
                server_pid: Some(42),
                activity: Some(&quiet_act),
            },
            limits,
            RECYCLE_QUIET_MS,
            RECYCLE_COOLDOWN_MS,
        );
        assert_eq!(a2, RecycleAction::None);
        assert_eq!(s2.supervisor_over, 0);
        assert_eq!(s2.server_over, 2);

        // 3rd reading while server is busy -> Wait with busy reason.
        let busy_act = ServerActivity {
            pid: 42,
            at: t0 + 2_000,
            busy: true,
            quiet_since: None,
            reasons: Some(vec!["2 chat(s) working".into()]),
        };
        let (s3, a3) = decide_recycle(
            s2,
            &RecycleReadings {
                now_ms: t0 + 2_000,
                supervisor_mb: Some(1900),
                server_mb: Some(3300),
                server_pid: Some(42),
                activity: Some(&busy_act),
            },
            limits,
            RECYCLE_QUIET_MS,
            RECYCLE_COOLDOWN_MS,
        );
        assert_eq!(
            a3,
            RecycleAction::Wait {
                target: RecycleTarget::Server,
                why: "busy: 2 chat(s) working".into(),
            }
        );

        // Next reading once quiet triggers Server recycle and sets cooldown.
        let (s4, a4) = decide_recycle(
            s3,
            &RecycleReadings {
                now_ms: t0 + 3_000,
                supervisor_mb: Some(1900),
                server_mb: Some(3400),
                server_pid: Some(42),
                activity: Some(&quiet_act),
            },
            limits,
            RECYCLE_QUIET_MS,
            RECYCLE_COOLDOWN_MS,
        );
        assert_eq!(
            a4,
            RecycleAction::Server {
                detail: "the server held 3400MB of private bytes (limit 3000MB)".into(),
            }
        );
        assert_eq!(s4.last_recycle_at, Some(t0 + 3_000));
        assert_eq!(s4.server_over, 0);

        // Tie between supervisor & server: supervisor wins; blocked during 30m cooldown.
        st = RecycleState {
            supervisor_over: 2,
            server_over: 2,
            last_recycle_at: Some(t0 + 3_000),
        };
        let (_, a5) = decide_recycle(
            st,
            &RecycleReadings {
                now_ms: t0 + 10_000,
                supervisor_mb: Some(2500),
                server_mb: Some(3500),
                server_pid: Some(42),
                activity: Some(&quiet_act),
            },
            limits,
            RECYCLE_QUIET_MS,
            RECYCLE_COOLDOWN_MS,
        );
        assert_eq!(
            a5,
            RecycleAction::Wait {
                target: RecycleTarget::Supervisor,
                why: "a recycle ran less than 30 minutes ago".into(),
            }
        );

        let later = t0 + 3_000 + RECYCLE_COOLDOWN_MS + 1;
        let fresh_quiet = ServerActivity {
            pid: 42,
            at: later,
            busy: false,
            quiet_since: Some(later - RECYCLE_QUIET_MS),
            reasons: None,
        };
        let (_, a6) = decide_recycle(
            st,
            &RecycleReadings {
                now_ms: later,
                supervisor_mb: Some(2500),
                server_mb: Some(3500),
                server_pid: Some(42),
                activity: Some(&fresh_quiet),
            },
            limits,
            RECYCLE_QUIET_MS,
            RECYCLE_COOLDOWN_MS,
        );
        assert_eq!(
            a6,
            RecycleAction::Supervisor {
                detail: "the supervisor held 2500MB of private bytes (limit 2000MB)".into(),
            }
        );
    }

    #[test]
    fn server_activity_file_roundtrip_prune_and_quiet_carryover() {
        let dir = tempfile::tempdir().unwrap();
        let a1 = next_server_activity(
            100,
            10_000,
            ActivityCounts {
                busy_chats: 1,
                active_terminals: 2,
                remote_desktop_sessions: 0,
            },
            None,
        );
        assert!(a1.busy);
        assert_eq!(
            a1.reasons.as_deref(),
            Some(&[
                "1 chat(s) working".to_string(),
                "2 terminal(s) printed in the last 15 min".to_string(),
            ][..])
        );

        let a2 = next_server_activity(100, 20_000, ActivityCounts::default(), Some(&a1));
        assert!(!a2.busy);
        assert_eq!(a2.quiet_since, Some(20_000));

        let a3 = next_server_activity(100, 50_000, ActivityCounts::default(), Some(&a2));
        assert!(!a3.busy);
        assert_eq!(a3.quiet_since, Some(20_000));

        write_server_activity(dir.path(), &a3).unwrap();
        let stale = next_server_activity(99, 1_000, ActivityCounts::default(), None);
        write_server_activity(dir.path(), &stale).unwrap();

        assert_eq!(read_server_activity(dir.path(), 100), Some(a3));
        assert_eq!(read_server_activity(dir.path(), 101), None);
        remove_other_server_activity(dir.path(), 100);
        assert!(server_activity_path(dir.path(), 100).exists());
        assert!(!server_activity_path(dir.path(), 99).exists());
        remove_server_activity(dir.path(), 100);
        assert!(!server_activity_path(dir.path(), 100).exists());
    }

    #[test]
    fn edge_policy_and_proc_status_parser_match_ts() {
        assert!(!should_recycle_edge(Some(1535), 0, Some(1536), 2));
        assert!(should_recycle_edge(Some(1536), 2, Some(1536), 2));
        assert!(!should_recycle_edge(Some(2000), 3, Some(1536), 2));
        assert!(!should_recycle_edge(None, 0, Some(1536), 2));
        assert!(!should_recycle_edge(Some(2000), 0, None, 2));

        let sample = "Name:\tppm-server\nRssAnon:\t102400 kB\nVmSwap:\t20480 kB\nThreads:\t8\n";
        assert_eq!(parse_proc_status_private_mb(sample), Some(120));
        assert_eq!(parse_proc_status_private_mb("Name:\tfoo\n"), None);
    }
}
