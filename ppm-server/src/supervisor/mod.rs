//! PPM Supervisor core (`__supervise__ <port> <host> [profile] [--share] [--minimal]`),
//! edge forwarder (`__edge__`), state machine, start reasons, ordered stop notes, stopped page,
//! and self-replace (`b22b8718:src/services/supervisor.ts`).
//!
//! Clean hook traits (`MemoryGuardHook`, `ProcessRecycleHook`, `TunnelHook`) are left for the
//! follow-up memory-guard, memory-watchdog, and recycle slices.
pub mod autostart;
pub mod cloud_ws;
pub mod edge;
pub mod instance_locks;
pub mod process_lock;
pub mod recycle;
pub mod sd_notify;
pub mod self_replace;
pub mod share_host;
pub mod share_host_gateway;
pub mod start_reason;
pub mod state;
pub mod stopped_page;
pub(crate) mod too_old;
pub mod tunnel;
pub mod ts_upgrade;
mod start_refusal_log;
pub(crate) mod stalled_027;
pub(crate) mod stalled_027_serve_role;
// Reads the Windows process table (`win_proc_tree`, built on Windows and for tests only).
#[cfg(any(windows, test))]
pub(crate) mod stuck_task_run;
pub mod watchdog;

use crate::{
    assistant::restart_news::StartReason,
    network::supervisor_state::{parse_positive_pid, pid_alive},
    platform, storage,
};
use chrono::Utc;
use serde_json::{json, Map, Value};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use std::collections::{HashMap, HashSet, VecDeque};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    sync::{watch, Notify},
};

use self::{
    cloud_ws::CloudWsController,
    edge::{parse_bind_ip, resolve_target_port},
    sd_notify::{sd_notify, strip_notify_socket_tokio},
    self_replace::{service_manager_kind, wait_for_replacement, ReplacementOutcome},
    start_reason::{
        clear_restart_request, decide_server_exit, drop_ordered_stop, drop_stale_restart_request,
        health_kill_applies, health_probe_answered, initial_start_reason, now_ms,
        peek_restart_requester, previous_supervisor_died, requester_note,
        restart_without_child_reason, resume_after_pause_reason, resume_after_stop_reason,
        revive_reason, start_reason_env, take_restart_request, upgrade_failed_reason,
        write_ordered_stop, write_restart_request, HealthKillMark, ServerExit, ServerExitDecision,
    },
    state::{
        log_file, pid_file, read_and_delete_cmd, read_status, restarting_flag, server_port_file,
        server_shutdown_file, status_written_at, update_status, write_status, CmdAction,
        SupervisorState,
    },
    share_host::{ReconcileOptions, ShareHostController},
    stopped_page::StoppedPageHandle,
    tunnel::{StartupTunnelPlan, TunnelController},
};

pub const STDIO_IS_LOG_ENV: &str = "PPM_STDIO_IS_LOG";
pub const EDGE_PRIOR_DEATHS_ENV: &str = "PPM_EDGE_PRIOR_DEATHS";

const DEFAULT_MAX_RESTARTS: u32 = 10;
const DEFAULT_BACKOFF_BASE_MS: u64 = 1_000;
const BACKOFF_MAX_MS: u64 = 60_000;
pub(super) const STABLE_WINDOW_MS: i64 = 300_000;
const DEFAULT_SERVER_HEALTH_INTERVAL_MS: u64 = 30_000;
const DEFAULT_SERVER_HEALTH_TIMEOUT_MS: u64 = 5_000;
const SERVER_HEALTH_FAIL_THRESHOLD: u32 = 3;
const PORT_PROBE_TIMEOUT_MS: u64 = 2_000;
const SERVER_REVIVE_AFTER_MS: u64 = 90_000;
const SELF_REPLACE_TIMEOUT_MS: u64 = 30_000;
const EDGE_PROBE_INTERVAL_MS: u64 = 10_000;
const EDGE_DEATHS_BEFORE_ERROR: u32 = 3;
/// Periodic upgrade check cadence (matching TS `supervisor.ts`: 5 min initial delay, then 15 min).
const UPGRADE_SKIP_INITIAL_MS: u64 = 5 * 60_000;
const UPGRADE_CHECK_INTERVAL_MS: u64 = 15 * 60_000;
const SERVER_PORT_MIRROR_TIMEOUT_MS: u64 = 30_000;
const RESUME_TICK_MS: u64 = 30_000;
const RESUME_GAP_MS: i64 = 90_000;

// ─── Future-slice extension hooks ────────────────────────────────────────────

/// Hook for the memory guard slice (`supervisor-memory-guard.ts`).
pub trait MemoryGuardHook: Send + Sync {
    /// Reads current system commit (`None` when unreadable or mocked as no-op).
    fn read_commit(&self) -> Option<crate::metrics::SystemCommit> {
        None
    }
    /// Whether system commit is currently exhausted (defers health kills / OOM backoff).
    fn memory_exhausted(&self) -> bool {
        false
    }
    /// Whether a failed health probe counts toward the kill threshold while memory is low.
    fn health_miss_counts(&self, _now_ms: i64) -> bool {
        true
    }
    /// Clears any low-memory health-miss grace window once a probe succeeds.
    fn reset_health_grace(&self) {}
    /// Backoff delay (ms) for the `n`th consecutive OOM restart (1-based).
    fn oom_backoff_ms(&self, n: u32) -> u64 {
        crate::memory_guard::supervisor::oom_backoff_ms(n)
    }
    /// Maximum time (ms) to wait for free commit to recover after an OOM exit.
    fn max_memory_wait_ms(&self) -> u64 {
        crate::memory_guard::supervisor::MAX_MEMORY_WAIT_MS
    }
    /// Polling interval (ms) while waiting for free commit to recover.
    fn memory_poll_ms(&self) -> u64 {
        crate::memory_guard::supervisor::MEMORY_POLL_MS
    }
}

#[derive(Default)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct NoopMemoryGuardHook;
impl MemoryGuardHook for NoopMemoryGuardHook {}

/// Hook for the process-recycle slice (`process-recycle-policy.ts`).
pub trait ProcessRecycleHook: Send + Sync {
    fn limits(&self) -> recycle::RecycleLimits {
        recycle::RecycleLimits {
            supervisor_mb: None,
            server_mb: None,
        }
    }
    fn evaluate(
        &self,
        _now_ms: i64,
        _supervisor_mb: Option<u64>,
        _server_mb: Option<u64>,
        _server_pid: Option<u32>,
        _activity: Option<&recycle::ServerActivity>,
    ) -> recycle::RecycleAction {
        recycle::RecycleAction::None
    }
    /// Returns `true` when transitioning to a newly waited-on target so the wait log fires once.
    fn note_waiting(&self, _target: Option<recycle::RecycleTarget>) -> bool {
        false
    }
}

#[derive(Default)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct NoopProcessRecycleHook;
impl ProcessRecycleHook for NoopProcessRecycleHook {}

/// Live OS-backed `ProcessRecycleHook` installed by `run_supervisor`.
pub struct LiveProcessRecycleHook {
    limits: recycle::RecycleLimits,
    quiet_ms: i64,
    cooldown_ms: i64,
    state: Mutex<recycle::RecycleState>,
    waiting_for: Mutex<Option<recycle::RecycleTarget>>,
}

impl LiveProcessRecycleHook {
    pub fn from_env() -> Self {
        Self {
            limits: recycle::RecycleLimits {
                supervisor_mb: recycle::supervisor_recycle_limit_mb(),
                server_mb: recycle::server_recycle_limit_mb(),
            },
            quiet_ms: recycle::recycle_quiet_ms(),
            cooldown_ms: recycle::recycle_cooldown_ms(),
            state: Mutex::new(recycle::RecycleState::default()),
            waiting_for: Mutex::new(None),
        }
    }
}

impl ProcessRecycleHook for LiveProcessRecycleHook {
    fn limits(&self) -> recycle::RecycleLimits {
        self.limits
    }

    fn evaluate(
        &self,
        now_ms: i64,
        supervisor_mb: Option<u64>,
        server_mb: Option<u64>,
        server_pid: Option<u32>,
        activity: Option<&recycle::ServerActivity>,
    ) -> recycle::RecycleAction {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (next, action) = recycle::decide_recycle(
            *st,
            &recycle::RecycleReadings {
                now_ms,
                supervisor_mb,
                server_mb,
                server_pid,
                activity,
            },
            self.limits,
            self.quiet_ms,
            self.cooldown_ms,
        );
        *st = next;
        action
    }

    fn note_waiting(&self, target: Option<recycle::RecycleTarget>) -> bool {
        let mut cur = self.waiting_for.lock().unwrap_or_else(|e| e.into_inner());
        let changed = target.is_some() && *cur != target;
        *cur = target;
        changed
    }
}

/// Hook for tunnel / share-host lifecycle actions (`retunnel`, `reshare`).
pub trait TunnelHook: Send + Sync {
    fn on_retunnel(&self, _home: &Path, _public_port: u16) {}
    fn on_reshare(&self, _home: &Path) {}
}

#[derive(Default)]
pub struct NoopTunnelHook;
impl TunnelHook for NoopTunnelHook {}

// ─── CLI argument parsing ────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisorOpts {
    pub port: u16,
    pub host: String,
    pub profile: Option<String>,
    pub share: bool,
    pub minimal: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServeOpts {
    pub port: u16,
    pub host: String,
    pub profile: Option<String>,
    pub minimal: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeOpts {
    pub public_port: u16,
    pub host: String,
}

/// Parse `<bin> __supervise__ <port> <host> [profile] [--share] [--minimal]`.
pub fn parse_supervise_args(args: &[String]) -> Option<SupervisorOpts> {
    let idx = args.iter().position(|a| a == "__supervise__")?;
    let port = args
        .get(idx + 1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(8080);
    let host = args
        .get(idx + 2)
        .cloned()
        .unwrap_or_else(|| "0.0.0.0".into());
    let profile = args
        .get(idx + 3)
        .filter(|s| !s.is_empty() && s.as_str() != "_" && !s.starts_with("--"))
        .cloned();
    let minimal = args.iter().any(|a| a == "--minimal");
    Some(SupervisorOpts {
        port,
        host,
        profile,
        share: true,
        minimal,
    })
}

/// Parse `<bin> __serve__ <port> <host> [profile] [--minimal]`.
pub fn parse_serve_args(args: &[String]) -> Option<ServeOpts> {
    let idx = args.iter().position(|a| a == "__serve__")?;
    let port = args
        .get(idx + 1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(8080);
    let host = args
        .get(idx + 2)
        .cloned()
        .unwrap_or_else(|| "0.0.0.0".into());
    let profile = args
        .get(idx + 3)
        .filter(|s| !s.is_empty() && s.as_str() != "_" && !s.starts_with("--"))
        .cloned();
    let minimal = args.iter().any(|a| a == "--minimal");
    Some(ServeOpts {
        port,
        host,
        profile,
        minimal,
    })
}

/// Parse `<bin> __edge__ <publicPort> <host>`.
pub fn parse_edge_args(args: &[String]) -> Option<EdgeOpts> {
    let idx = args.iter().position(|a| a == "__edge__")?;
    let public_port = args
        .get(idx + 1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let host = args
        .get(idx + 2)
        .cloned()
        .unwrap_or_else(|| "0.0.0.0".into());
    Some(EdgeOpts { public_port, host })
}

// ─── Timing configuration ────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
pub struct SupervisorConfig {
    pub max_restarts: u32,
    pub backoff_base_ms: u64,
    pub health_interval_ms: u64,
    pub health_timeout_ms: u64,
}

impl SupervisorConfig {
    pub fn from_env() -> Self {
        let env_u64 = |k: &str, def: u64| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(def)
        };
        let env_u32 = |k: &str, def: u32| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(def)
        };
        Self {
            max_restarts: env_u32("PPM_SUPERVISOR_MAX_RESTARTS", DEFAULT_MAX_RESTARTS),
            backoff_base_ms: env_u64("PPM_SUPERVISOR_BACKOFF_BASE_MS", DEFAULT_BACKOFF_BASE_MS),
            health_interval_ms: env_u64(
                "PPM_SUPERVISOR_HEALTH_INTERVAL_MS",
                DEFAULT_SERVER_HEALTH_INTERVAL_MS,
            ),
            health_timeout_ms: env_u64(
                "PPM_SUPERVISOR_HEALTH_TIMEOUT_MS",
                DEFAULT_SERVER_HEALTH_TIMEOUT_MS,
            ),
        }
    }

    pub fn backoff_delay_ms(&self, restart_count: u32) -> u64 {
        let exp = restart_count.saturating_sub(1).min(20);
        self.backoff_base_ms
            .saturating_mul(1u64 << exp)
            .min(BACKOFF_MAX_MS)
    }
}

// ─── Logging ─────────────────────────────────────────────────────────────────

pub(crate) fn write_log_line(home: &Path, level: &str, msg: &str) {
    let ts = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let line = format!("[{ts}] [{level}] [supervisor] {msg}\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_file(home)) {
        let _ = f.write_all(line.as_bytes());
    }
    if std::env::var(STDIO_IS_LOG_ENV).ok().as_deref() != Some("1") {
        eprint!("{line}");
    }
}

// ─── Runtime state & orchestrator ────────────────────────────────────────────

struct EdgeReplacingInfo {
    old_pid: u32,
    private_mb: Option<u64>,
    reason: &'static str,
}

struct RuntimeState {
    state: SupervisorState,
    shutting_down: bool,
    hard_shutdown: bool,
    server_pid: Option<u32>,
    server_published_port: Option<u16>,
    server_backoff_pending: bool,
    server_restart_requested: bool,
    health_fail_count: u32,
    health_kill_mark: Option<HealthKillMark>,
    no_server_child_cycles: u32,
    server_restarts: u32,
    last_server_crash_ms: i64,
    oom_restarts: u32,
    last_oom_restart_ms: i64,
    edge_pid: Option<u32>,
    edge_death_streak: u32,
    edge_last_private_mb: Option<u64>,
    edge_replacing: Option<EdgeReplacingInfo>,
    edge_recycle_watch_abort: Option<(u32, tokio::task::AbortHandle)>,
    recycle_in_progress: bool,
    public_port: u16,
    soft_stop_running: bool,
    self_replace_running: bool,
}

#[cfg(test)]
struct BarrierPair {
    arrived: Mutex<Option<tokio::sync::oneshot::Sender<Option<u32>>>>,
    release: tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

#[cfg(test)]
impl BarrierPair {
    fn new() -> (
        Arc<Self>,
        tokio::sync::oneshot::Receiver<Option<u32>>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        (
            Arc::new(Self {
                arrived: Mutex::new(Some(arrived_tx)),
                release: tokio::sync::Mutex::new(Some(release_rx)),
            }),
            arrived_rx,
            release_tx,
        )
    }

    async fn wait(&self, pid: Option<u32>) {
        if let Some(tx) = self.arrived.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(pid);
        }
        let rx = self.release.lock().await.take();
        if let Some(rx) = rx {
            let _ = rx.await;
        }
    }
}

#[cfg(test)]
#[derive(Default)]
struct TestHooks {
    before_startup: Option<Arc<BarrierPair>>,
    after_edge_spawn: Option<Arc<BarrierPair>>,
    after_server_spawn: Option<Arc<BarrierPair>>,
    #[cfg_attr(not(unix), allow(dead_code))]
    edge_exe_override: Option<PathBuf>,
    edge_args_override: Option<Vec<String>>,
    #[cfg_attr(not(unix), allow(dead_code))]
    server_exe_override: Option<PathBuf>,
    #[cfg_attr(not(unix), allow(dead_code))]
    server_args_override: Option<Vec<String>>,
    #[cfg_attr(not(unix), allow(dead_code))]
    memory_guard_override: Option<Arc<dyn MemoryGuardHook>>,
    server_start_reasons: Arc<Mutex<Vec<StartReason>>>,
    skip_edge: bool,
    server_spawn_count: Arc<std::sync::atomic::AtomicUsize>,
}

pub struct Supervisor {
    pub(super) home: PathBuf,
    pub(super) work_dir: Option<PathBuf>,
    pub(super) opts: SupervisorOpts,
    pub(super) cfg: SupervisorConfig,
    pub(super) exe_path: PathBuf,
    original_argv: Vec<String>,
    server_args: Vec<String>,
    pub(super) probe_spawn_gate: tokio::sync::Mutex<()>,
    stopped_page: tokio::sync::Mutex<Option<StoppedPageHandle>>,
    inner: Mutex<RuntimeState>,
    resume_tx: watch::Sender<u64>,
    soft_stop_done_tx: watch::Sender<u64>,
    upgrade_failed_tx: watch::Sender<u64>,
    revive_tx: watch::Sender<Option<StartReason>>,
    shutdown_done_tx: watch::Sender<bool>,
    skip_backoff: Notify,
    memory_guard: Arc<dyn MemoryGuardHook>,
    process_recycle: Arc<dyn ProcessRecycleHook>,
    pub(super) tunnel: Arc<TunnelController>,
    pub(super) share_host: Arc<ShareHostController>,
    pub(super) cloud_ws: Arc<CloudWsController>,
    tunnel_hook: Arc<dyn TunnelHook>,
    #[cfg(test)]
    test_hooks: TestHooks,
}

impl Supervisor {
    pub(super) fn is_hard_shutdown(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .hard_shutdown
    }

    pub(super) fn current_public_port(&self) -> u16 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .public_port
    }

    pub(super) fn current_state_and_server_pid(&self) -> (SupervisorState, Option<u32>, bool) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (inner.state, inner.server_pid, inner.shutting_down || inner.hard_shutdown)
    }

    pub(super) fn snapshot_for_cloud(&self) -> (SupervisorState, Option<u32>, u32, bool) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            inner.state,
            inner.server_pid,
            inner.server_restarts,
            inner.server_backoff_pending,
        )
    }

    pub(super) fn mark_restart_requested(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .server_restart_requested = true;
    }

    pub(super) fn skip_backoff_wait(&self) {
        self.skip_backoff.notify_waiters();
    }

    pub(super) fn log(&self, level: &str, msg: &str) {
        write_log_line(&self.home, level, msg);
    }

    pub(super) fn trigger_resume(&self) {
        let next = self.resume_tx.borrow().wrapping_add(1);
        let _ = self.resume_tx.send(next);
    }

    #[cfg(test)]
    pub(super) fn new_for_cloud_ws_test(
        home: PathBuf,
        timing: cloud_ws::CloudWsTimingConfig,
    ) -> Arc<Self> {
        let (resume_tx, _) = watch::channel(0u64);
        let (soft_stop_done_tx, _) = watch::channel(0u64);
        let (upgrade_failed_tx, _) = watch::channel(0u64);
        let (revive_tx, _) = watch::channel(None);
        let (shutdown_done_tx, _) = watch::channel(false);
        Arc::new(Self {
            home,
            work_dir: None,
            opts: SupervisorOpts {
                port: 0,
                host: "127.0.0.1".into(),
                profile: None,
                share: false,
                minimal: false,
            },
            cfg: SupervisorConfig {
                max_restarts: 10,
                backoff_base_ms: 100,
                health_interval_ms: 30_000,
                health_timeout_ms: 5_000,
            },
            exe_path: PathBuf::from("ppm"),
            original_argv: vec!["ppm".into(), "__supervise__".into()],
            server_args: Vec::new(),
            probe_spawn_gate: tokio::sync::Mutex::new(()),
            stopped_page: tokio::sync::Mutex::new(None),
            inner: Mutex::new(RuntimeState {
                state: SupervisorState::Running,
                shutting_down: false,
                hard_shutdown: false,
                server_pid: None,
                server_published_port: None,
                server_backoff_pending: false,
                server_restart_requested: false,
                health_fail_count: 0,
                health_kill_mark: None,
                no_server_child_cycles: 0,
                server_restarts: 0,
                last_server_crash_ms: 0,
                oom_restarts: 0,
                last_oom_restart_ms: 0,
                edge_pid: None,
                edge_death_streak: 0,
                edge_last_private_mb: None,
                edge_replacing: None,
                edge_recycle_watch_abort: None,
                recycle_in_progress: false,
                public_port: 0,
                soft_stop_running: false,
                self_replace_running: false,
            }),
            resume_tx,
            soft_stop_done_tx,
            upgrade_failed_tx,
            revive_tx,
            shutdown_done_tx,
            skip_backoff: Notify::new(),
            memory_guard: Arc::new(NoopMemoryGuardHook),
            process_recycle: Arc::new(NoopProcessRecycleHook),
            tunnel: Arc::new(TunnelController::new(tunnel::TunnelTimingConfig::default())),
            share_host: Arc::new(ShareHostController::new()),
            cloud_ws: Arc::new(CloudWsController::new(timing)),
            tunnel_hook: Arc::new(NoopTunnelHook),
            test_hooks: TestHooks::default(),
        })
    }

    fn take_request(&self) -> Option<StartReason> {
        take_restart_request(&self.home, now_ms())
    }

    pub(super) fn update_status_fields(&self, pairs: &[(&str, Value)]) {
        let mut patch = Map::new();
        for (k, v) in pairs {
            patch.insert((*k).into(), v.clone());
        }
        if let Err(e) = update_status(&self.home, &patch) {
            self.log("ERROR", &format!("Failed to write status.json: {e}"));
        }
    }

    fn protected_pids(&self) -> Vec<u32> {
        let st = read_status(&self.home);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = vec![std::process::id()];
        if let Some(p) = inner.edge_pid {
            out.push(p);
        }
        drop(inner);
        for p in self.tunnel.protected_pids() {
            if !out.contains(&p) {
                out.push(p);
            }
        }
        for p in self.share_host.protected_pids() {
            if !out.contains(&p) {
                out.push(p);
            }
        }
        for key in ["edgePid", "tunnelPid", "shareHostPid", "shareHostTunnelPid"] {
            if let Some(p) = st.get(key).and_then(parse_positive_pid) {
                let raw = p.as_raw_nonzero().get() as u32;
                if !out.contains(&raw) {
                    out.push(raw);
                }
            }
        }
        out
    }

    fn note_ordered_stop(&self, pid: Option<u32>, why: &str) {
        write_ordered_stop(&self.home, pid, why, now_ms());
    }

    /// Serialized port bind probe (drops incoming connections, bounded by timeout).
    async fn is_port_bindable(&self, port: u16, host: &str) -> bool {
        let _gate = self.probe_spawn_gate.lock().await;
        let ip = parse_bind_ip(host);
        let addr = SocketAddr::new(ip, port);
        match tokio::time::timeout(
            Duration::from_millis(PORT_PROBE_TIMEOUT_MS),
            TcpListener::bind(addr),
        )
        .await
        {
            Ok(Ok(listener)) => {
                drop(listener);
                true
            }
            Ok(Err(_)) => false,
            Err(_) => {
                self.log(
                    "WARN",
                    &format!("Port probe for {port} timed out — treating as unbindable"),
                );
                false
            }
        }
    }

    async fn ensure_bindable_port(&self, preferred: u16, host: &str) -> u16 {
        if self.is_hard_shutdown() {
            return preferred;
        }
        if self.is_port_bindable(preferred, host).await {
            return preferred;
        }
        if self.is_hard_shutdown() {
            return preferred;
        }
        #[cfg(windows)]
        {
            let holder = find_port_listener_pid(preferred);
            if holder > 0 {
                let alive = is_pid_running(holder);
                if holder != std::process::id() && alive && is_ppm_process(holder) {
                    self.log(
                        "WARN",
                        &format!("Port {preferred} held by stale PPM process (PID {holder}) — reclaiming"),
                    );
                    let protected: Vec<u32> = self
                        .protected_pids()
                        .into_iter()
                        .filter(|&p| p != holder)
                        .collect();
                    kill_process_tree_protecting(holder, &protected);
                    tokio::time::sleep(Duration::from_millis(800)).await;
                }
            }
            if self.is_hard_shutdown() || self.is_port_bindable(preferred, host).await {
                return preferred;
            }
            for p in (preferred.saturating_add(1))..=(preferred.saturating_add(20)) {
                if self.is_hard_shutdown() {
                    return preferred;
                }
                if p > 0 && self.is_port_bindable(p, host).await {
                    self.log(
                        "WARN",
                        &format!("Port {preferred} unbindable (zombie socket) — falling back to {p}"),
                    );
                    return p;
                }
            }
            self.log(
                "ERROR",
                &format!("No bindable port in [{preferred}, {}] — keeping {preferred}", preferred.saturating_add(20)),
            );
            return preferred;
        }
        #[cfg(not(windows))]
        {
            let holder = find_port_listener_pid(preferred);
            if holder > 0 && holder != std::process::id() && is_ppm_process(holder) {
                self.log(
                    "WARN",
                    &format!("Port {preferred} held by orphaned PPM process (PID {holder}) — reclaiming"),
                );
                let protected: Vec<u32> = self
                    .protected_pids()
                    .into_iter()
                    .filter(|&p| p != holder)
                    .collect();
                kill_process_tree_protecting(holder, &protected);
                tokio::time::sleep(Duration::from_millis(800)).await;
                if self.is_hard_shutdown() || self.is_port_bindable(preferred, host).await {
                    return preferred;
                }
            }
            if self.is_hard_shutdown() {
                return preferred;
            }
            if holder > 0 {
                self.log(
                    "ERROR",
                    &format!("Port {preferred} is held by PID {holder} and could not be reclaimed. Not falling back to another port — that would start a duplicate PPM. Run 'ppm stop', or free the port."),
                );
            } else {
                self.log(
                    "ERROR",
                    &format!("Port {preferred} is unbindable and no listener could be identified. Not falling back to another port."),
                );
            }
            preferred
        }
    }

    async fn adopt_edge(&self, public_port: u16, host: &str) -> bool {
        if self.is_hard_shutdown() {
            return false;
        }
        let Some(pid_val) = read_status(&self.home).get("edgePid").and_then(parse_positive_pid) else {
            return false;
        };
        let pid = pid_val.as_raw_nonzero().get() as u32;
        if !is_pid_running(pid) {
            self.log("INFO", &format!("adoptEdge: recorded edge PID {pid} is dead"));
            return false;
        }
        let listener = find_port_listener_pid(public_port);
        if listener > 0 && listener != pid {
            self.log(
                "WARN",
                &format!("adoptEdge: PID {pid} alive but port {public_port} is held by PID {listener} — not adopting"),
            );
            return false;
        }
        if listener == 0 {
            if self.is_port_bindable(public_port, host).await {
                self.log(
                    "INFO",
                    &format!("adoptEdge: PID {pid} alive but port {public_port} is free — stale record, not adopting"),
                );
                return false;
            }
            self.log(
                "DEBUG",
                &format!("adoptEdge: cannot identify the listener on {public_port}; port is occupied and PID {pid} is alive — adopting"),
            );
        }
        let adopted_private_mb = if let Some(limit_mb) = recycle::edge_recycle_limit_mb() {
            let private_mb = recycle::read_process_private_mb(pid);
            if recycle::edge_over_limit(private_mb, Some(limit_mb)) && listener == pid {
                self.log(
                    "WARN",
                    &format!(
                        "adoptEdge: edge PID {pid} holds {}MB private (limit {limit_mb}MB) — replacing it instead of adopting",
                        private_mb.unwrap_or(0)
                    ),
                );
                if let Some(pid_t) = parse_positive_pid(&json!(pid)) {
                    let _ = platform::kill_pid(pid_t);
                }
                {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    inner.edge_replacing = Some(EdgeReplacingInfo {
                        old_pid: pid,
                        private_mb,
                        reason: "over its limit at adoption",
                    });
                }
                for _ in 0..20 {
                    if self.is_port_bindable(public_port, host).await {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                return false;
            }
            private_mb
        } else {
            None
        };
        let lost_to_shutdown = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.hard_shutdown || (inner.shutting_down && inner.state != SupervisorState::Upgrading) {
                true
            } else {
                inner.edge_pid = Some(pid);
                inner.edge_last_private_mb = adopted_private_mb;
                false
            }
        };
        if lost_to_shutdown {
            if let Some(pid_t) = parse_positive_pid(&json!(pid)) {
                let _ = platform::kill_pid(pid_t);
            }
            return false;
        }
        self.log(
            "INFO",
            &format!("Adopted existing edge forwarder (PID: {pid}, port: {public_port})"),
        );
        true
    }

    async fn spawn_edge(self: &Arc<Self>, public_port: u16, host: &str) -> std::io::Result<()> {
        let streak = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.hard_shutdown || (inner.shutting_down && inner.state != SupervisorState::Upgrading) {
                return Ok(());
            }
            inner.edge_death_streak
        };
        let log_out = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_file(&self.home))?;
        #[cfg(test)]
        let mut cmd = crate::hidden_spawn::tokio_command(
            self.test_hooks
                .edge_exe_override
                .as_deref()
                .unwrap_or(&self.exe_path),
        );
        #[cfg(not(test))]
        let mut cmd = crate::hidden_spawn::tokio_command(&self.exe_path);
        #[cfg(test)]
        if let Some(ref override_args) = self.test_hooks.edge_args_override {
            cmd.args(override_args);
        } else {
            cmd.args(["__edge__", &public_port.to_string(), host]);
        }
        #[cfg(not(test))]
        cmd.args(["__edge__", &public_port.to_string(), host]);

        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log_out))
            .env(STDIO_IS_LOG_ENV, "1")
            .env(EDGE_PRIOR_DEATHS_ENV, streak.to_string());
        strip_notify_socket_tokio(&mut cmd);
        configure_detached(&mut cmd);

        let mut child = {
            let _gate = self.probe_spawn_gate.lock().await;
            {
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if inner.hard_shutdown
                    || (inner.shutting_down && inner.state != SupervisorState::Upgrading)
                {
                    return Ok(());
                }
            }
            cmd.spawn()?
        };
        let pid = child.id();

        #[cfg(test)]
        if let Some(ref barrier) = self.test_hooks.after_edge_spawn {
            barrier.wait(pid).await;
        }

        let (lost_to_shutdown, replacing) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.hard_shutdown || (inner.shutting_down && inner.state != SupervisorState::Upgrading) {
                (true, None)
            } else {
                inner.edge_pid = pid;
                inner.edge_last_private_mb = None;
                (false, inner.edge_replacing.take())
            }
        };
        if lost_to_shutdown {
            let _ = child.start_kill();
            if let Some(p) = pid {
                if let Some(pid_t) = parse_positive_pid(&json!(p)) {
                    let _ = platform::kill_pid(pid_t);
                }
            }
            let _ = child.wait().await;
            return Ok(());
        }

        self.update_status_fields(&[("edgePid", json!(pid))]);
        if let Some(info) = replacing {
            let mem = match info.private_mb {
                Some(mb) => format!("{mb}MB private"),
                None => "private unknown".into(),
            };
            let lim = recycle::edge_recycle_limit_mb()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "null".into());
            self.log(
                "INFO",
                &format!(
                    "Edge forwarder replaced: PID {} ({mem}, limit {lim}MB, {}) \u{2192} PID {:?} on {host}:{public_port}",
                    info.old_pid, info.reason, pid
                ),
            );
        } else {
            let level = if streak > 1 { "DEBUG" } else { "INFO" };
            self.log(
                level,
                &format!("Edge forwarder started on {host}:{public_port} (PID: {:?}, detached)", pid),
            );
        }
        // Reap exit status asynchronously; if the edge exited with EDGE_RECYCLE_EXIT_CODE,
        // spawn its successor immediately rather than waiting for the 10s probe tick.
        let sup_weak = Arc::downgrade(self);
        let host_owned = host.to_owned();
        tokio::spawn(async move {
            if let Ok(status) = child.wait().await {
                if status.code() == Some(recycle::EDGE_RECYCLE_EXIT_CODE) {
                    if let (Some(sup), Some(spawned_pid)) = (sup_weak.upgrade(), pid) {
                        if let Some(handle) =
                            sup.replace_recycled_edge(spawned_pid, public_port, host_owned, true)
                        {
                            let _ = handle.await;
                        }
                    }
                }
            }
        });
        Ok(())
    }

    fn stop_edge_recycle_watch(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, h)) = inner.edge_recycle_watch_abort.take() {
            h.abort();
        }
    }

    /// Claim replacement of a recycled edge and spawn its successor in a dedicated task.
    /// Watch cancellation is decoupled from successor spawning: external callers pass
    /// `cancel_watch = true` to abort any running watch task, while the watch task itself
    /// passes `cancel_watch = false` so it clears its registration and exits cleanly without
    /// cancelling the successor handoff.
    fn replace_recycled_edge(
        self: &Arc<Self>,
        old_pid: u32,
        public_port: u16,
        host: String,
        cancel_watch: bool,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let watch_to_abort = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.hard_shutdown
                || inner.shutting_down
                || inner.state == SupervisorState::Upgrading
                || inner.edge_pid != Some(old_pid)
            {
                return None;
            }
            inner.edge_pid = None;
            inner.edge_death_streak = 0;
            let watch = inner.edge_recycle_watch_abort.take();
            let private_mb = inner.edge_last_private_mb;
            inner.edge_replacing = Some(EdgeReplacingInfo {
                old_pid,
                private_mb,
                reason: "recycled itself at a quiet moment",
            });
            watch
        };
        if cancel_watch {
            if let Some((_, h)) = watch_to_abort {
                h.abort();
            }
        }
        let sup = self.clone();
        Some(tokio::spawn(async move {
            if let Err(e) = sup.spawn_edge(public_port, &host).await {
                sup.log("ERROR", &format!("Edge respawn after recycle failed: {e}"));
            }
        }))
    }

    fn read_edge_memory_and_watch(self: &Arc<Self>, pid: u32, public_port: u16, host: String) {
        let limit_mb = recycle::edge_recycle_limit_mb();
        let private_mb = limit_mb.and_then(|_| recycle::read_process_private_mb(pid));
        self.read_edge_memory_and_watch_with(pid, public_port, host, limit_mb, private_mb);
    }

    fn read_edge_memory_and_watch_with(
        self: &Arc<Self>,
        pid: u32,
        public_port: u16,
        host: String,
        limit_mb: Option<u64>,
        private_mb: Option<u64>,
    ) {
        let (Some(limit_mb), Some(private_mb)) = (limit_mb, private_mb) else {
            return;
        };
        let start_watch = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.edge_pid != Some(pid) {
                return;
            }
            inner.edge_last_private_mb = Some(private_mb);
            if !recycle::edge_over_limit(Some(private_mb), Some(limit_mb)) {
                if let Some((_, h)) = inner.edge_recycle_watch_abort.take() {
                    h.abort();
                }
                false
            } else {
                if inner
                    .edge_recycle_watch_abort
                    .as_ref()
                    .is_some_and(|(watch_pid, _)| *watch_pid != pid)
                {
                    if let Some((_, old)) = inner.edge_recycle_watch_abort.take() {
                        old.abort();
                    }
                }
                inner.edge_recycle_watch_abort.is_none()
            }
        };
        if !start_watch {
            return;
        }
        let sup_weak = Arc::downgrade(self);
        let handle = tokio::spawn(async move {
            let tick = Duration::from_millis(recycle::EDGE_RECYCLE_WATCH_MS);
            loop {
                tokio::time::sleep(tick).await;
                let Some(sup) = sup_weak.upgrade() else { break };
                let still_same = {
                    let mut inner = sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let same = !inner.shutting_down
                        && inner.state != SupervisorState::Upgrading
                        && inner.edge_pid == Some(pid);
                    if !same
                        && inner
                            .edge_recycle_watch_abort
                            .as_ref()
                            .is_some_and(|(watch_pid, _)| *watch_pid == pid)
                    {
                        inner.edge_recycle_watch_abort = None;
                    }
                    same
                };
                if !still_same {
                    break;
                }
                if !is_pid_running(pid) {
                    let _ = sup.replace_recycled_edge(pid, public_port, host.clone(), false);
                    break;
                }
            }
        });
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.edge_pid == Some(pid) && inner.edge_recycle_watch_abort.is_none() {
            inner.edge_recycle_watch_abort = Some((pid, handle.abort_handle()));
        } else {
            handle.abort();
        }
    }

    async fn check_process_recycle(self: &Arc<Self>) {
        let limits = self.process_recycle.limits();
        if limits.supervisor_mb.is_none() && limits.server_mb.is_none() {
            return;
        }
        let server_pid = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.recycle_in_progress
                || inner.hard_shutdown
                || inner.shutting_down
                || inner.state != SupervisorState::Running
            {
                return;
            }
            inner.server_pid
        };
        let supervisor_mb = limits
            .supervisor_mb
            .and_then(|_| recycle::read_process_private_mb(std::process::id()));
        let server_mb = limits
            .server_mb
            .and_then(|_| server_pid.and_then(recycle::read_process_private_mb));
        let activity = server_pid.and_then(|pid| recycle::read_server_activity(&self.home, pid));
        let action = self.process_recycle.evaluate(
            now_ms(),
            supervisor_mb,
            server_mb,
            server_pid,
            activity.as_ref(),
        );

        match action {
            recycle::RecycleAction::None => {
                self.process_recycle.note_waiting(None);
            }
            recycle::RecycleAction::Wait { target, why } => {
                if self.process_recycle.note_waiting(Some(target)) {
                    self.log(
                        "INFO",
                        &format!(
                            "The {} is over its memory limit; recycling it once PPM is quiet ({why})",
                            target.as_str()
                        ),
                    );
                }
            }
            recycle::RecycleAction::Server { detail } => {
                self.process_recycle.note_waiting(None);
                let Some(pid) = server_pid else { return };
                let still_same = {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if inner.server_pid == Some(pid) && !inner.shutting_down {
                        inner.server_restart_requested = true;
                        true
                    } else {
                        false
                    }
                };
                if !still_same {
                    return;
                }
                let _ = write_restart_request(
                    &self.home,
                    &StartReason {
                        kind: "recycle".into(),
                        detail: Some(detail.clone()),
                        requested_by: None,
                    },
                    now_ms(),
                );
                self.log(
                    "WARN",
                    &format!("Memory recycle: restarting the server, {detail}, and PPM has been quiet"),
                );
                self.request_server_shutdown(pid, &format!("memory recycle: {detail}"), 2_000)
                    .await;
            }
            recycle::RecycleAction::Supervisor { detail } => {
                self.process_recycle.note_waiting(None);
                {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if inner.recycle_in_progress || inner.shutting_down {
                        return;
                    }
                    inner.recycle_in_progress = true;
                }
                let _ = write_restart_request(
                    &self.home,
                    &StartReason {
                        kind: "recycle".into(),
                        detail: Some(detail.clone()),
                        requested_by: None,
                    },
                    now_ms(),
                );
                self.log(
                    "WARN",
                    &format!("Memory recycle: replacing the supervisor, {detail}, and PPM has been quiet (tunnel and edge kept)"),
                );
                self.clone().self_replace().await;
                // Only reached when self_replace failed and rolled back.
                clear_restart_request(&self.home);
                self.inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .recycle_in_progress = false;
            }
        }
    }

    async fn spawn_server_child(&self, start: &StartReason) -> std::io::Result<Child> {
        // A release folder left holding parts of two builds by a failed swap (`release_upgrade::BROKEN_FILE`) is put
        // back first; while it cannot be, no server starts from it.
        if let Some(dir) = crate::ops::release_upgrade::release_folder(&self.exe_path) {
            let repaired = tokio::task::spawn_blocking(move || crate::ops::release_upgrade::repair(&dir))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            if let Err(e) = repaired {
                self.log("ERROR", &e);
                return Err(std::io::Error::other(e));
            }
        }
        let log_out = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_file(&self.home))?;
        let log_err = log_out.try_clone()?;

        let public_port = self.inner.lock().unwrap_or_else(|e| e.into_inner()).public_port;
        let mut cmd = crate::hidden_spawn::tokio_command(&self.exe_path);
        cmd.args(&self.server_args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err))
            .env(STDIO_IS_LOG_ENV, "1")
            .env("PPM_PUBLIC_PORT", public_port.to_string())
            .env_remove("PPM_START_REASON")
            .env_remove("PPM_START_DETAIL")
            .env_remove("PPM_START_REQUESTED_BY");
        if let Some(ref work_dir) = self.work_dir {
            // Recreate `<home>/work` if it was deleted while the supervisor was running, so the
            // server child always starts in a live, private empty directory (ppm/138 nit (a)).
            autostart::ensure_work_dir(&self.home)?;
            cmd.current_dir(work_dir);
        }
        for (k, v) in start_reason_env(start) {
            cmd.env(k, v);
        }
        strip_notify_socket_tokio(&mut cmd);

        let _gate = self.probe_spawn_gate.lock().await;
        cmd.spawn()
    }

    fn repair_server_port_file(&self) {
        let expected = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.server_pid.is_none() {
                return;
            }
            inner.server_published_port
        };
        let Some(expected_port) = expected else { return };
        let on_disk = resolve_target_port(&self.home);
        if on_disk == Some(expected_port) {
            return;
        }
        self.log(
            "WARN",
            &format!(
                ".server-port says {} but our server child is on {expected_port} — another process hijacked the edge's target; restoring",
                on_disk.map(|p| p.to_string()).unwrap_or_else(|| "nothing".into())
            ),
        );
        if let Err(e) = fs::write(server_port_file(&self.home), expected_port.to_string()) {
            self.log("ERROR", &format!("Failed to restore .server-port: {e}"));
        }
    }

    pub(super) async fn request_server_shutdown(&self, pid: u32, why: &str, timeout_ms: u64) {
        self.note_ordered_stop(Some(pid), why);
        let protected = self.protected_pids();
        request_pid_shutdown(&self.home, pid, &protected, timeout_ms).await;
    }

    pub(super) async fn soft_stop(self: Arc<Self>) {
        let mut resume_rx = self.resume_tx.subscribe();
        resume_rx.borrow_and_update();

        let (prev_state, target_pid) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.state == SupervisorState::Stopped || inner.soft_stop_running || inner.shutting_down {
                return;
            }
            let prev = inner.state;
            inner.soft_stop_running = true;
            inner.state = SupervisorState::Stopped;
            inner.health_fail_count = 0;
            (prev, inner.server_pid)
        };

        self.log("INFO", "Soft stop: killing server, supervisor stays alive");
        self.cloud_ws
            .notify_state_change(prev_state.as_str(), "stopped", "user_stop");
        if let Some(pid) = target_pid {
            self.request_server_shutdown(pid, "ppm stop", 1_000).await;
        }

        let stopped_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        self.update_status_fields(&[
            ("state", json!("stopped")),
            ("pid", Value::Null),
            ("stoppedAt", json!(stopped_at)),
        ]);

        if self.is_hard_shutdown() {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.soft_stop_running = false;
            return;
        }

        match StoppedPageHandle::start(&self.home, 0, "127.0.0.1").await {
            Ok(handle) => {
                if self.is_hard_shutdown() {
                    handle.stop().await;
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    inner.soft_stop_running = false;
                    return;
                }
                self.log("INFO", &format!("Stopped page serving on 127.0.0.1:{}", handle.port));
                *self.stopped_page.lock().await = Some(handle);
            }
            Err(e) => {
                self.log("WARN", &format!("Failed to start stopped page: {e}"));
            }
        }

        // Wait until resume or shutdown
        let _ = resume_rx.changed().await;

        if let Some(handle) = self.stopped_page.lock().await.take() {
            handle.stop().await;
            self.log("INFO", "Stopped page server shut down");
        }

        let is_shutting_down = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.soft_stop_running = false;
            if inner.shutting_down {
                true
            } else {
                inner.state = SupervisorState::Running;
                false
            }
        };
        if is_shutting_down {
            return;
        }

        tokio::time::sleep(Duration::from_millis(200)).await;
        self.cloud_ws
            .notify_state_change("stopped", "running", "user_start");
        self.update_status_fields(&[("state", json!("running")), ("stoppedAt", Value::Null)]);
        self.log("INFO", "Resuming server from stopped state");
        let next = self.soft_stop_done_tx.borrow().wrapping_add(1);
        let _ = self.soft_stop_done_tx.send(next);
    }

    async fn self_replace(self: Arc<Self>) {
        let (prev_state, target_pid, cur_edge, host, port) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.self_replace_running || inner.shutting_down {
                return;
            }
            let prev = inner.state;
            inner.self_replace_running = true;
            inner.shutting_down = true;
            inner.state = SupervisorState::Upgrading;
            (
                prev,
                inner.server_pid,
                inner.edge_pid,
                self.opts.host.clone(),
                inner.public_port,
            )
        };

        self.log("INFO", "Starting self-replace for upgrade");
        self.cloud_ws
            .notify_state_change(prev_state.as_str(), "upgrading", "self_replace");
        self.update_status_fields(&[("state", json!("upgrading"))]);
        let _ = fs::write(restarting_flag(&self.home), "");

        if let Some(pid) = target_pid {
            self.log("INFO", "Stopping server before upgrade (tunnel kept alive)");
            self.request_server_shutdown(pid, "PPM is being upgraded", 2_000).await;
        }

        // An npm or bun install on Windows (`ops::pm_upgrade`): the package manager cannot replace the folder this
        // binary, the edge and the server run from, so a helper copied out of it installs once all of them have exited
        // and starts this supervisor again.
        #[cfg(windows)]
        {
            let edge = cur_edge;
            // The npm package's launcher, when it started this supervisor, and the share host run from the folder
            // being replaced too.
            // The share host this supervisor runs (in memory, not a status field that can be stale), and only while
            // that PID is still a `__share_host__` process.
            let share_host = self.share_host.protected_pids().into_iter().find(|&pid| {
                crate::platform::ProcessId::from_raw(pid as i32)
                    .and_then(crate::platform::PinnedProcess::open)
                    .and_then(|p| p.cmdline_args())
                    .is_some_and(|a| a.iter().any(|t| t == "__share_host__"))
            });
            let wait_for: Vec<u32> = std::iter::once(std::process::id())
                .chain(edge)
                .chain(share_host)
                .chain(sd_notify::launched_by_shim())
                .collect();
            match crate::ops::pm_upgrade::hand_over(&self.home, &self.exe_path, &self.original_argv, &wait_for) {
                Ok(true) => {
                    self.log("INFO", "Upgrade handed to the installer: stopping the edge and share host, then exiting");
                    for pid in edge.into_iter().chain(share_host) {
                        if let Some(p) = crate::platform::ProcessId::from_raw(pid as i32).and_then(crate::platform::PinnedProcess::open) {
                            let _ = p.kill();
                        }
                    }
                    self.cloud_ws.shutdown().await;
                    std::process::exit(0);
                }
                Ok(false) => {}
                Err(e) => {
                    self.recover_failed_self_replace(&e);
                    return;
                }
            }
        }

        // A release folder (`ops::release_upgrade`): the parts the server staged go in now, with the server and every
        // process under it stopped (Windows will not rename a folder whose files are in use), before the new build
        // starts, whether this process starts it or a service manager does.
        let release_dir = crate::ops::release_upgrade::release_folder(&self.exe_path);
        let mut swapped = false;
        if let Some(dir) = &release_dir {
            match crate::ops::release_upgrade::swap_in(dir, &self.home) {
                Ok(Some((from, to))) => {
                    swapped = true;
                    self.log("INFO", &format!("Release folder upgraded in place: v{from} -> v{to}; the previous build is kept"));
                }
                Ok(None) => {}
                Err(e) => {
                    self.recover_failed_self_replace(&e);
                    return;
                }
            }
        }

        if let Some(mgr) = service_manager_kind() {
            self.log(
                "INFO",
                &format!("Under {mgr}: exiting for automatic restart with updated code"),
            );
            self.cloud_ws.shutdown().await;
            std::process::exit(0);
        }

        if cur_edge.is_none() {
            let timeout = if cfg!(windows) {
                Duration::from_secs(3)
            } else {
                Duration::from_secs(10)
            };
            let start = Instant::now();
            while start.elapsed() < timeout {
                if self.is_port_bindable(port, &host).await {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        } else {
            self.log(
                "INFO",
                &format!("Edge forwarder (PID: {:?}) holds port {port} — leaving it for the new supervisor to adopt", cur_edge),
            );
        }

        let spawn_result = async {
            let log_out = OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_file(&self.home))?;
            let log_err = log_out.try_clone()?;
            let mut cmd = crate::hidden_spawn::tokio_command(&self.exe_path);
            if self.original_argv.len() > 1 {
                cmd.args(&self.original_argv[1..]);
            }
            // Keep NOTIFY_SOCKET so the replacement can take over MainPID.
            cmd.stdin(Stdio::null())
                .stdout(Stdio::from(log_out))
                .stderr(Stdio::from(log_err))
                .env(STDIO_IS_LOG_ENV, "1");
            configure_detached(&mut cmd);
            let _gate = self.probe_spawn_gate.lock().await;
            // The replacement takes the one-supervisor lock before anything else; it waits for this hand-over.
            instance_locks::hand_off_supervisor_instance();
            cmd.spawn()
        }
        .await;

        let mut new_child = match spawn_result {
            Ok(c) => c,
            Err(e) => {
                self.swap_back_failed_release(release_dir.as_deref().filter(|_| swapped), None, cur_edge);
                self.reclaim_supervisor_lock().await;
                self.recover_failed_self_replace(&format!("spawn failed: {e}"));
                return;
            }
        };
        // Read now: once `try_wait` has reaped the child, tokio no longer reports its PID.
        let new_pid = new_child.id();

        let old_pid = std::process::id();
        let home_clone = self.home.clone();
        let outcome = wait_for_replacement(
            old_pid,
            || {
                read_status(&home_clone)
                    .get("supervisorPid")
                    .and_then(|v| v.as_u64())
                    .and_then(|n| u32::try_from(n).ok())
            },
            || match new_child.try_wait() {
                Ok(Some(st)) => Some(st.code()),
                _ => None,
            },
            Duration::from_millis(SELF_REPLACE_TIMEOUT_MS),
            Duration::from_millis(250),
            tokio::time::sleep,
        )
        .await;

        match outcome {
            ReplacementOutcome::Replaced(new_pid) => {
                self.log(
                    "INFO",
                    &format!("New supervisor detected (PID: {new_pid}), handing off MainPID to systemd"),
                );
                if let Err(e) = sd_notify(&format!("MAINPID={new_pid}")) {
                    self.log("WARN", &format!("sd_notify MAINPID={new_pid} failed ({e})"));
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
                self.cloud_ws.shutdown().await;
                self.log("INFO", "Old supervisor exiting");
                std::process::exit(0);
            }
            ReplacementOutcome::Exited(code) => {
                let _ = new_child.start_kill();
                self.swap_back_failed_release(release_dir.as_deref().filter(|_| swapped), new_pid, cur_edge);
                self.reclaim_supervisor_lock().await;
                self.recover_failed_self_replace(&format!(
                    "New supervisor exited (code {:?}) before taking over",
                    code
                ));
            }
            ReplacementOutcome::Timeout => {
                let _ = new_child.start_kill();
                self.swap_back_failed_release(release_dir.as_deref().filter(|_| swapped), new_pid, cur_edge);
                self.reclaim_supervisor_lock().await;
                self.recover_failed_self_replace("New supervisor failed to start within 30s");
            }
        }
    }

    /// The new build never took over: everything it started is stopped (a server it began would hold `app/` open, and
    /// Windows will not move a folder whose files are open), then its parts go back out of the release folder before
    /// this supervisor restarts its own server, which would otherwise start the build that just failed.
    fn swap_back_failed_release(&self, dir: Option<&Path>, new_supervisor: Option<u32>, edge: Option<u32>) {
        let Some(dir) = dir else { return };
        if let Some(pid) = new_supervisor {
            let protect: Vec<u32> = std::iter::once(std::process::id()).chain(edge).collect();
            kill_process_tree_protecting(pid, &protect);
        }
        match crate::ops::release_upgrade::swap_back(dir) {
            Ok(v) => self.log("WARN", &format!("Upgrade did not take over: v{v} is back in the release folder")),
            Err(e) => self.log("ERROR", &format!("Upgrade did not take over, and putting the previous build back failed: {e}")),
        }
    }

    /// A build that a release-folder upgrade just put in place serves on probation (`ops::release_upgrade`): when its
    /// server has not answered a health check within `PROBATION`, the previous build goes back in and this supervisor
    /// hands over to it, as an upgrade does.
    fn start_upgrade_probation(self: &Arc<Self>) {
        let Some(dir) = crate::ops::release_upgrade::release_folder(&self.exe_path) else { return };
        let Some((from, to, starts)) = crate::ops::release_upgrade::on_probation(&dir, &self.home) else {
            if crate::install_parts::may_act(&dir, &self.home) {
                crate::ops::release_upgrade::sweep(&dir);
            }
            return;
        };
        self.log("INFO", &format!("v{to} replaced v{from}: on probation until its server answers (start {starts})"));
        let sup = self.clone();
        tokio::spawn(async move {
            // Started this often without passing (a crash at start, brought back by systemd or launchd): give it up now.
            let deadline = if starts > crate::ops::release_upgrade::PROBATION_STARTS {
                Instant::now()
            } else {
                Instant::now() + crate::ops::release_upgrade::PROBATION
            };
            while Instant::now() < deadline {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let Some(port) = resolve_target_port(&sup.home) else { continue };
                if probe_local_health(port, Duration::from_secs(3)).await.is_ok() {
                    crate::ops::release_upgrade::end_probation(&dir);
                    sup.log("INFO", &format!("v{to} answered its health check: probation over"));
                    return;
                }
            }
            if sup.inner.lock().unwrap_or_else(|e| e.into_inner()).shutting_down {
                return;
            }
            // Back through the same path as an upgrade: the previous parts are staged, and the self-replace stops this
            // build's server and everything under it before it swaps them in (Windows will not move open files). Staged
            // as a failed build's way back: no probation for the build gone back to, and the failed one is never offered
            // as the one to go back to, so two builds never take turns failing.
            let (d, h) = (dir.clone(), sup.home.clone());
            let staged = tokio::task::spawn_blocking(move || crate::ops::release_upgrade::stage_after_failed_probation(&d, &h))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            match staged {
                Ok(v) => {
                    sup.log("ERROR", &format!("v{to} never answered a health check: going back to v{v}"));
                    sup.self_replace().await;
                }
                Err(e) => sup.log("ERROR", &format!("v{to} never answered a health check, and v{from} cannot be staged: {e}")),
            }
        });
    }

    /// After a failed self-replace this supervisor carries on, holding the one-supervisor lock again. If a supervisor
    /// still holds it (the replacement outlived the kill), that one runs the database: carrying on beside it would be
    /// the two-PPMs case the lock exists to prevent, so this one exits.
    async fn reclaim_supervisor_lock(&self) {
        match instance_locks::reclaim_supervisor_instance(instance_locks::SUPERVISOR_LOCK_WAIT).await {
            None | Some(instance_locks::Claim::Held) => {}
            Some(instance_locks::Claim::Error(e)) => {
                self.log("WARN", &format!("Could not take the supervisor lock back after a failed self-replace ({e})"));
            }
            Some(instance_locks::Claim::Busy { holder_pid }) => {
                let by = holder_pid.map(|p| p.to_string()).unwrap_or_else(|| "unknown".into());
                self.log(
                    "ERROR",
                    &format!(
                        "Self-replace: supervisor PID {by} holds this database after all — leaving it to run PPM and exiting (PID {})",
                        std::process::id()
                    ),
                );
                std::process::exit(0);
            }
        }
    }

    fn recover_failed_self_replace(self: &Arc<Self>, reason: &str) {
        self.log(
            "ERROR",
            &format!("Self-replace failed: {reason} — keeping this supervisor"),
        );
        let _ = fs::remove_file(restarting_flag(&self.home));
        let (aborted, public_port) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.self_replace_running = false;
            if inner.hard_shutdown {
                (true, inner.public_port)
            } else {
                inner.shutting_down = false;
                inner.state = SupervisorState::Running;
                (false, inner.public_port)
            }
        };
        if aborted {
            return;
        }
        self.cloud_ws
            .notify_state_change("upgrading", "running", "upgrade_failed");
        self.update_status_fields(&[
            ("state", json!("running")),
            ("supervisorPid", json!(std::process::id())),
        ]);
        let next = self.upgrade_failed_tx.borrow().wrapping_add(1);
        let _ = self.upgrade_failed_tx.send(next);
        self.tunnel
            .recover_after_failed_upgrade(self.clone(), public_port);
    }

    pub(super) async fn shutdown(self: Arc<Self>) {
        let (target_pid, cur_edge, protected) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.hard_shutdown {
                return;
            }
            inner.hard_shutdown = true;
            inner.shutting_down = true;
            let srv = inner.server_pid.take();
            let edge = inner.edge_pid.take();
            (srv, edge, vec![std::process::id()])
        };
        self.log("INFO", "Supervisor shutting down");
        self.trigger_resume();
        let next = self.soft_stop_done_tx.borrow().wrapping_add(1);
        let _ = self.soft_stop_done_tx.send(next);
        let next_u = self.upgrade_failed_tx.borrow().wrapping_add(1);
        let _ = self.upgrade_failed_tx.send(next_u);
        let _ = self.revive_tx.send(None);
        self.skip_backoff.notify_waiters();

        if let Some(handle) = self.stopped_page.lock().await.take() {
            handle.stop().await;
        }

        self.tunnel.shutdown(&self);
        self.share_host.shutdown();
        self.cloud_ws.shutdown().await;
        self.stop_edge_recycle_watch();

        if let Some(epid) = cur_edge {
            self.log("INFO", &format!("Killing edge forwarder (PID: {epid})"));
            if let Some(pid_t) = parse_positive_pid(&json!(epid)) {
                let _ = platform::kill_pid(pid_t);
            }
        }

        if let Some(pid) = target_pid {
            self.log("INFO", &format!("Killing server child (PID: {pid})"));
            self.note_ordered_stop(
                Some(pid),
                "the supervisor shut down (ppm stop --kill, or its service stopping)",
            );
            request_pid_shutdown(&self.home, pid, &protected, 2_000).await;
        }

        let _ = self.shutdown_done_tx.send(true);
    }

    async fn handle_cmd(self: Arc<Self>, action: CmdAction, requested_by: Option<String>, source: &str) {
        match action {
            CmdAction::SoftStop => {
                self.log(
                    "INFO",
                    &format!("{source}: soft_stop command received{}", requester_note(requested_by.as_deref())),
                );
                tokio::spawn(self.soft_stop());
            }
            CmdAction::Resume => {
                self.log(
                    "INFO",
                    &format!("{source}: resume command received{}", requester_note(requested_by.as_deref())),
                );
                let cur_state = self.inner.lock().unwrap_or_else(|e| e.into_inner()).state;
                if matches!(cur_state, SupervisorState::Stopped | SupervisorState::Paused) {
                    self.trigger_resume();
                }
            }
            CmdAction::Reshare => {
                self.log("INFO", &format!("{source}: reshare command received"));
                self.share_host.reload(self.clone());
                self.tunnel_hook.on_reshare(&self.home);
            }
            CmdAction::Retunnel => {
                self.log("INFO", &format!("{source}: retunnel command received"));
                let port = self.current_public_port();
                self.tunnel.handle_retunnel(self.clone(), port);
                self.tunnel_hook.on_retunnel(&self.home, port);
            }
            CmdAction::Upgrade => {
                self.log(
                    "INFO",
                    &format!("{source}: upgrade, starting self-replace{}", requester_note(requested_by.as_deref())),
                );
                tokio::spawn(self.self_replace());
            }
            CmdAction::Restart => {
                let req = requested_by.or_else(|| peek_restart_requester(&self.home, now_ms()));
                self.handle_restart_signal(req.as_deref(), source).await;
            }
        }
    }

    async fn handle_restart_signal(self: Arc<Self>, requested_by: Option<&str>, source: &str) {
        let (cur_state, server_pid, backoff_pending) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let st = inner.state;
            let pid = inner.server_pid;
            let bp = inner.server_backoff_pending;
            if st == SupervisorState::Running && pid.is_some() {
                inner.server_restart_requested = true;
            }
            (st, pid, bp)
        };

        if matches!(cur_state, SupervisorState::Paused | SupervisorState::Stopped) {
            self.log(
                "INFO",
                &format!("{source} received while {}, resuming server", cur_state.as_str()),
            );
            self.trigger_resume();
            return;
        }

        self.log(
            "INFO",
            &format!("{source} received, restarting server only{}", requester_note(requested_by)),
        );

        if let Some(pid) = server_pid {
            let s = self.clone();
            tokio::spawn(async move {
                s.request_server_shutdown(pid, "ppm restart", 2_000).await;
            });
        } else if backoff_pending {
            self.log(
                "INFO",
                "Restart asked for while the server waits to be restarted — starting it now",
            );
            self.skip_backoff.notify_waiters();
        } else {
            self.log("WARN", "No server child to restart — spawning one");
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).no_server_child_cycles = 0;
            let reason = restart_without_child_reason(&mut || self.take_request());
            let _ = self.revive_tx.send(Some(reason));
        }
    }

    async fn wait_while_stopped(&self, rx: &mut watch::Receiver<u64>) -> bool {
        loop {
            rx.borrow_and_update();
            let (hard_shutdown, shutting_down, is_stopped) = {
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                (
                    inner.hard_shutdown,
                    inner.shutting_down,
                    inner.state == SupervisorState::Stopped,
                )
            };
            if hard_shutdown || shutting_down {
                return false;
            }
            if !is_stopped {
                return true;
            }
            if rx.changed().await.is_err() {
                return false;
            }
        }
    }

    async fn wait_while_upgrading(&self, rx: &mut watch::Receiver<u64>) -> bool {
        loop {
            rx.borrow_and_update();
            let (hard_shutdown, shutting_down, is_upgrading) = {
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                (
                    inner.hard_shutdown,
                    inner.shutting_down,
                    inner.state == SupervisorState::Upgrading,
                )
            };
            if hard_shutdown {
                return false;
            }
            if !is_upgrading {
                return !shutting_down;
            }
            if rx.changed().await.is_err() {
                return false;
            }
        }
    }

    async fn server_loop(self: Arc<Self>, initial: StartReason) {
        enum PreSpawnAction {
            Proceed,
            WaitStopped,
            WaitUpgrading,
            Exit,
        }
        enum PublishOutcome {
            Published(u32),
            Lost {
                hard_shutdown: bool,
                shutting_down: bool,
                state: SupervisorState,
            },
        }

        let mut next_reason = Some(initial);
        let mut soft_stop_done_rx = self.soft_stop_done_tx.subscribe();
        let mut upgrade_failed_rx = self.upgrade_failed_tx.subscribe();
        let mut revive_rx = self.revive_tx.subscribe();

        loop {
            let reason = match next_reason.take() {
                Some(r) => r,
                None => {
                    revive_rx.borrow_and_update();
                    if self.inner.lock().unwrap_or_else(|e| e.into_inner()).shutting_down {
                        break;
                    }
                    if revive_rx.changed().await.is_err() {
                        break;
                    }
                    if self.inner.lock().unwrap_or_else(|e| e.into_inner()).shutting_down {
                        break;
                    }
                    match revive_rx.borrow().clone() {
                        Some(r) => r,
                        None => continue,
                    }
                }
            };

            let pre_action = {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if inner.hard_shutdown {
                    PreSpawnAction::Exit
                } else if inner.state == SupervisorState::Stopped {
                    PreSpawnAction::WaitStopped
                } else if inner.shutting_down && inner.state == SupervisorState::Upgrading {
                    PreSpawnAction::WaitUpgrading
                } else if inner.shutting_down {
                    PreSpawnAction::Exit
                } else {
                    inner.server_published_port = None;
                    PreSpawnAction::Proceed
                }
            };

            match pre_action {
                PreSpawnAction::Exit => break,
                PreSpawnAction::WaitStopped => {
                    if !self.wait_while_stopped(&mut soft_stop_done_rx).await {
                        break;
                    }
                    next_reason = Some(resume_after_stop_reason(&mut || self.take_request()));
                    continue;
                }
                PreSpawnAction::WaitUpgrading => {
                    if !self.wait_while_upgrading(&mut upgrade_failed_rx).await {
                        break;
                    }
                    next_reason = Some(upgrade_failed_reason());
                    continue;
                }
                PreSpawnAction::Proceed => {}
            }

            drop_stale_restart_request(&self.home, now_ms());
            #[cfg(windows)]
            {
                let reap_home = self.home.clone();
                let protected = self.protected_pids();
                let reaped = tokio::task::spawn_blocking(move || {
                    crate::win_proc_tree::lineage::reap_tracked_descendants(&reap_home, &protected)
                })
                .await
                .unwrap_or(0);
                if reaped > 0 {
                    self.log(
                        "INFO",
                        &format!("Reaped {reaped} orphaned server descendant(s) before spawn"),
                    );
                }
            }
            let _ = fs::remove_file(server_port_file(&self.home));

            #[cfg(test)]
            {
                self.test_hooks
                    .server_spawn_count
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.test_hooks
                    .server_start_reasons
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(reason.clone());
            }

            let mut child = match self.spawn_server_child(&reason).await {
                Ok(c) => c,
                Err(e) => {
                    self.log("ERROR", &format!("Failed to spawn server child: {e}"));
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if self.inner.lock().unwrap_or_else(|e| e.into_inner()).shutting_down {
                        break;
                    }
                    next_reason = Some(reason);
                    continue;
                }
            };

            #[cfg(test)]
            if let Some(ref barrier) = self.test_hooks.after_server_spawn {
                barrier.wait(child.id()).await;
            }

            // Atomically check shutdown/state and publish `server_pid` under the same lock
            // `shutdown()`, `soft_stop()`, and `self_replace()` hold. Any child whose
            // publication loses to shutdown/stop/upgrade is stopped and reaped immediately.
            let publish = {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if inner.hard_shutdown || inner.shutting_down || inner.state != SupervisorState::Running {
                    PublishOutcome::Lost {
                        hard_shutdown: inner.hard_shutdown,
                        shutting_down: inner.shutting_down,
                        state: inner.state,
                    }
                } else {
                    let child_pid = child.id().unwrap_or(0);
                    inner.server_pid = (child_pid > 0).then_some(child_pid);
                    inner.no_server_child_cycles = 0;
                    inner.health_fail_count = 0;
                    PublishOutcome::Published(child_pid)
                }
            };

            let child_pid = match publish {
                PublishOutcome::Published(pid) => pid,
                PublishOutcome::Lost {
                    hard_shutdown,
                    shutting_down,
                    state,
                } => {
                    let why = if hard_shutdown || (shutting_down && state != SupervisorState::Upgrading) {
                        "the supervisor shut down (ppm stop --kill, or its service stopping)"
                    } else if state == SupervisorState::Upgrading {
                        "PPM is being upgraded"
                    } else if state == SupervisorState::Stopped {
                        "ppm stop"
                    } else {
                        "the supervisor stopped"
                    };
                    self.log(
                        "INFO",
                        &format!(
                            "Server child (PID: {:?}) spawned during shutdown/state transition ({}) — stopping and reaping",
                            child.id(),
                            state.as_str()
                        ),
                    );
                    let protected = self.protected_pids();
                    stop_and_reap_child(&mut child, &self.home, &protected, why, 2_000).await;
                    if hard_shutdown {
                        break;
                    }
                    if state == SupervisorState::Stopped {
                        if !self.wait_while_stopped(&mut soft_stop_done_rx).await {
                            break;
                        }
                        next_reason = Some(resume_after_stop_reason(&mut || self.take_request()));
                        continue;
                    }
                    if state == SupervisorState::Upgrading && shutting_down {
                        if !self.wait_while_upgrading(&mut upgrade_failed_rx).await {
                            break;
                        }
                        next_reason = Some(upgrade_failed_reason());
                        continue;
                    }
                    if shutting_down {
                        break;
                    }
                    next_reason = Some(reason);
                    continue;
                }
            };
            self.update_status_fields(&[("pid", json!(child_pid))]);
            let _ = fs::write(pid_file(&self.home), std::process::id().to_string());
            let detail_suffix = reason
                .detail
                .as_deref()
                .map(|d| format!(" — {d}"))
                .unwrap_or_default();
            self.log(
                "INFO",
                &format!("Server started (PID: {child_pid}, reason: {}{detail_suffix})", reason.kind),
            );

            // Mirror .server-port into status.json serverPort
            let mirror_sup = self.clone();
            let mirror_task = tokio::spawn(async move {
                let deadline = Instant::now() + Duration::from_millis(SERVER_PORT_MIRROR_TIMEOUT_MS);
                while Instant::now() < deadline {
                    if let Some(port) = resolve_target_port(&mirror_sup.home) {
                        let still_same = {
                            let mut inner = mirror_sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                            if inner.server_pid == Some(child_pid) && inner.state == SupervisorState::Running {
                                inner.server_published_port = Some(port);
                                true
                            } else {
                                false
                            }
                        };
                        if still_same {
                            mirror_sup.update_status_fields(&[("serverPort", json!(port))]);
                            mirror_sup.log("INFO", &format!("Server bound loopback port {port}"));
                        }
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                mirror_sup.log("WARN", "Server never published its port — status.serverPort left stale");
            });

            soft_stop_done_rx.borrow_and_update();
            upgrade_failed_rx.borrow_and_update();

            let started_at = Instant::now();
            let status_res = child.wait().await;
            mirror_task.abort();

            let (exit_code, exit_signal) = match status_res {
                Ok(st) => extract_exit_code_and_signal(st),
                Err(_) => (None, "none".into()),
            };
            let up_for_s = started_at.elapsed().as_secs();

            let (cur_state, shutting_down, killed_by_health_check, was_restart_req) = {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if inner.server_pid == Some(child_pid) {
                    inner.server_pid = None;
                }
                inner.server_published_port = None;
                let hk = health_kill_applies(inner.health_kill_mark, Some(child_pid));
                inner.health_kill_mark = None;
                let rr = inner.server_restart_requested;
                inner.server_restart_requested = false;
                (inner.state, inner.shutting_down, hk, rr)
            };

            // Soft-stopped: wait until soft_stop finishes its resume cycle (never exit supervisor!).
            if cur_state == SupervisorState::Stopped {
                self.log("INFO", "Server exited, supervisor in stopped state — not respawning");
                if !self.wait_while_stopped(&mut soft_stop_done_rx).await {
                    break;
                }
                next_reason = Some(resume_after_stop_reason(&mut || self.take_request()));
                continue;
            }

            if shutting_down {
                self.log(
                    "INFO",
                    &format!("Server stopped (exit {:?}, signal {exit_signal}) — supervisor shutting down or upgrading", exit_code),
                );
                if cur_state == SupervisorState::Upgrading {
                    self.log("INFO", "Server loop exited during upgrade, waiting for selfReplace to finish");
                    if !self.wait_while_upgrading(&mut upgrade_failed_rx).await {
                        break;
                    }
                    next_reason = Some(upgrade_failed_reason());
                    continue;
                }
                break;
            }

            let decision = decide_server_exit(
                &ServerExit {
                    exit_code,
                    signal: exit_signal.clone(),
                    up_for_s,
                    stopped: false,
                    shutting_down: false,
                    health_kill: killed_by_health_check,
                    restart_requested: was_restart_req,
                },
                &mut || self.take_request(),
            );

            match decision {
                ServerExitDecision::StayDown => break,
                ServerExitDecision::RespawnNow(next_r) => {
                    if exit_code == Some(42) || exit_code == Some(0) {
                        self.log(
                            "INFO",
                            &format!("Server restart requested (code {:?}), respawning immediately", exit_code),
                        );
                    } else {
                        self.log(
                            "INFO",
                            &format!(
                                "Server restarting ({}), no backoff",
                                if was_restart_req { "restart asked for" } else { "requested" }
                            ),
                        );
                    }
                    next_reason = Some(next_r);
                    continue;
                }
                ServerExitDecision::RespawnAfterBackoff(crash_reason) => {
                    // Out of memory: wait for commit to recover on its own backoff outside the
                    // ordinary crash budget (`supervisor-memory-guard.ts`).
                    if let Some(exit_commit) = self
                        .memory_guard
                        .read_commit()
                        .filter(|c| crate::metrics::commit_exhausted(Some(c)))
                    {
                        let pulse = crate::memory_guard::pulse::read_pulse(&self.home, child_pid);
                        let reason = crate::memory_guard::supervisor::oom_exit_reason(
                            exit_code,
                            &exit_signal,
                            up_for_s,
                            &exit_commit,
                            pulse.as_ref(),
                        );
                        let now = now_ms();
                        let oom_count = {
                            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                            if now - inner.last_oom_restart_ms > STABLE_WINDOW_MS {
                                inner.oom_restarts = 0;
                            }
                            inner.oom_restarts += 1;
                            inner.oom_restarts
                        };
                        let delay_ms = self.memory_guard.oom_backoff_ms(oom_count);
                        let max_wait_ms = self.memory_guard.max_memory_wait_ms();
                        let poll_ms = self.memory_guard.memory_poll_ms().max(10);
                        self.log(
                            "ERROR",
                            &format!(
                                "Server went down with the machine out of memory ({}) — {}. Waiting {}s, then until memory is no longer exhausted (at most {} min), before restarting it",
                                crate::metrics::describe_commit(&exit_commit),
                                reason.detail.as_deref().unwrap_or("out of memory"),
                                (delay_ms as f64 / 1000.0).round() as u64,
                                max_wait_ms / 60_000,
                            ),
                        );
                        let skip_sleep = {
                            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                            if inner.hard_shutdown
                                || inner.shutting_down
                                || inner.state == SupervisorState::Stopped
                            {
                                true
                            } else {
                                inner.server_backoff_pending = true;
                                false
                            }
                        };
                        if !skip_sleep {
                            let mut skipped = false;
                            {
                                let skip_notified = self.skip_backoff.notified();
                                tokio::pin!(skip_notified);
                                skip_notified.as_mut().enable();
                                tokio::select! {
                                    _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                                    _ = skip_notified => { skipped = true; }
                                }
                            }
                            let wait_start = Instant::now();
                            let mut waited_for_memory = false;
                            let mut stopped_during_wait = false;
                            while !skipped
                                && (wait_start.elapsed().as_millis() as u64) < max_wait_ms
                            {
                                let stop_now = {
                                    let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                                    inner.hard_shutdown
                                        || inner.shutting_down
                                        || inner.state == SupervisorState::Stopped
                                };
                                if stop_now {
                                    stopped_during_wait = true;
                                    break;
                                }
                                if !self.memory_guard.memory_exhausted() {
                                    break;
                                }
                                waited_for_memory = true;
                                let skip_notified = self.skip_backoff.notified();
                                tokio::pin!(skip_notified);
                                skip_notified.as_mut().enable();
                                tokio::select! {
                                    _ = tokio::time::sleep(Duration::from_millis(poll_ms)) => {}
                                    _ = skip_notified => { skipped = true; }
                                }
                            }
                            let waited_ms = wait_start.elapsed().as_millis() as u64;
                            if waited_for_memory && !stopped_during_wait {
                                self.log(
                                    "INFO",
                                    &format!(
                                        "Free memory {} after {}s — restarting the server",
                                        if waited_ms >= max_wait_ms { "did not come back" } else { "came back" },
                                        (waited_ms as f64 / 1000.0).round() as u64
                                    ),
                                );
                            }
                        }
                        let (still_down, st_now) = {
                            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                            inner.server_backoff_pending = false;
                            inner.last_oom_restart_ms = now_ms();
                            (inner.shutting_down, inner.state)
                        };
                        if still_down {
                            if st_now == SupervisorState::Upgrading {
                                if !self.wait_while_upgrading(&mut upgrade_failed_rx).await {
                                    break;
                                }
                                next_reason = Some(upgrade_failed_reason());
                                continue;
                            }
                            break;
                        }
                        if st_now == SupervisorState::Stopped {
                            if !self.wait_while_stopped(&mut soft_stop_done_rx).await {
                                break;
                            }
                            next_reason = Some(resume_after_stop_reason(&mut || self.take_request()));
                            continue;
                        }
                        next_reason = Some(reason);
                        continue;
                    }

                    let now = now_ms();
                    let restarts = {
                        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        if now - inner.last_server_crash_ms > STABLE_WINDOW_MS {
                            inner.server_restarts = 0;
                        }
                        inner.last_server_crash_ms = now;
                        inner.server_restarts += 1;
                        inner.server_restarts
                    };

                    if restarts > self.cfg.max_restarts {
                        let code_str = exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "null".into());
                        self.log(
                            "FATAL",
                            &format!(
                                "Server crashed {restarts} times in a row, under {} min apart (last exit {code_str}, signal {exit_signal}) — giving up; server paused until 'ppm restart --force' or a Cloud resume",
                                STABLE_WINDOW_MS / 60_000
                            ),
                        );
                        let mut resume_rx = self.resume_tx.subscribe();
                        resume_rx.borrow_and_update();
                        let abort_pause = {
                            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                            if inner.hard_shutdown || inner.shutting_down {
                                true
                            } else {
                                inner.state = SupervisorState::Paused;
                                false
                            }
                        };
                        if abort_pause {
                            break;
                        }
                        self.cloud_ws
                            .notify_state_change("running", "paused", "max_restarts_exceeded");
                        let paused_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                        self.update_status_fields(&[
                            ("state", json!("paused")),
                            ("pid", Value::Null),
                            ("pausedAt", json!(paused_at)),
                            ("pauseReason", json!("max_restarts")),
                            ("lastCrashError", json!(format!("exit {code_str}"))),
                        ]);

                        let _ = resume_rx.changed().await;
                        if self.inner.lock().unwrap_or_else(|e| e.into_inner()).shutting_down {
                            break;
                        }
                        {
                            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                            inner.state = SupervisorState::Running;
                            inner.server_restarts = 0;
                        }
                        self.cloud_ws
                            .notify_state_change("paused", "running", "user_resume");
                        self.update_status_fields(&[
                            ("state", json!("running")),
                            ("pausedAt", Value::Null),
                            ("pauseReason", Value::Null),
                        ]);
                        self.log("INFO", "Resuming server after pause");
                        next_reason = Some(resume_after_pause_reason(&crash_reason, &mut || self.take_request()));
                        continue;
                    }

                    let delay_ms = self.cfg.backoff_delay_ms(restarts);
                    self.log(
                        "ERROR",
                        &format!(
                            "Server crashed (exit {:?}, signal {exit_signal}, up {up_for_s}s) — restart #{restarts}/{}, restarting in {delay_ms}ms",
                            exit_code, self.cfg.max_restarts
                        ),
                    );
                    let skip_notified = self.skip_backoff.notified();
                    tokio::pin!(skip_notified);
                    skip_notified.as_mut().enable();
                    let skip_sleep = {
                        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        if inner.hard_shutdown || inner.shutting_down || inner.state == SupervisorState::Stopped {
                            true
                        } else {
                            inner.server_backoff_pending = true;
                            false
                        }
                    };
                    if !skip_sleep {
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                            _ = skip_notified => {}
                        }
                    }
                    let (still_down, st_now) = {
                        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        inner.server_backoff_pending = false;
                        (inner.shutting_down, inner.state)
                    };
                    if still_down {
                        if st_now == SupervisorState::Upgrading {
                            if !self.wait_while_upgrading(&mut upgrade_failed_rx).await {
                                break;
                            }
                            next_reason = Some(upgrade_failed_reason());
                            continue;
                        }
                        break;
                    }
                    if st_now == SupervisorState::Stopped {
                        if !self.wait_while_stopped(&mut soft_stop_done_rx).await {
                            break;
                        }
                        next_reason = Some(resume_after_stop_reason(&mut || self.take_request()));
                        continue;
                    }
                    next_reason = Some(crash_reason);
                }
            }
        }
    }

    fn start_background_tasks(self: &Arc<Self>) {
        self.start_upgrade_probation();
        // 1. Server health check loop
        let sup = self.clone();
        tokio::spawn(async move {
            let interval = Duration::from_millis(sup.cfg.health_interval_ms);
            let timeout = Duration::from_millis(sup.cfg.health_timeout_ms);
            loop {
                tokio::time::sleep(interval).await;
                let (shutting_down, st, srv_pid, backoff_pending) = {
                    let inner = sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                    (inner.shutting_down, inner.state, inner.server_pid, inner.server_backoff_pending)
                };
                if shutting_down || st == SupervisorState::Stopped {
                    continue;
                }
                if srv_pid.is_none() {
                    if st != SupervisorState::Running || backoff_pending {
                        continue;
                    }
                    let should_revive = {
                        let mut inner = sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                        inner.no_server_child_cycles += 1;
                        let elapsed = (inner.no_server_child_cycles as u64) * sup.cfg.health_interval_ms;
                        if elapsed >= SERVER_REVIVE_AFTER_MS {
                            inner.no_server_child_cycles = 0;
                            true
                        } else {
                            false
                        }
                    };
                    if should_revive {
                        sup.log("WARN", "No server child while state=running — reviving server");
                        let _ = sup.revive_tx.send(Some(revive_reason()));
                    }
                    continue;
                }
                {
                    sup.inner.lock().unwrap_or_else(|e| e.into_inner()).no_server_child_cycles = 0;
                }
                sup.repair_server_port_file();
                let Some(check_port) = resolve_target_port(&sup.home) else {
                    sup.inner.lock().unwrap_or_else(|e| e.into_inner()).health_fail_count = 0;
                    continue;
                };

                match probe_local_health(check_port, timeout).await {
                    Ok(()) => {
                        let home = sup.home.clone();
                        sup.memory_guard.reset_health_grace();
                        let mut inner = sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                        inner.health_fail_count = 0;
                        inner.health_kill_mark = health_probe_answered(
                            inner.health_kill_mark,
                            now_ms(),
                            |pid| drop_ordered_stop(&home, Some(pid)),
                        );
                    }
                    Err(last_probe) => {
                        if !sup.memory_guard.health_miss_counts(now_ms()) {
                            sup.log(
                                "WARN",
                                &format!("Server health probe on port {check_port} failed ({last_probe}) with memory exhausted — not counted"),
                            );
                            continue;
                        }
                        let (fails, kill_pid) = {
                            let mut inner = sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                            if inner.shutting_down || inner.state != SupervisorState::Running {
                                continue;
                            }
                            inner.health_fail_count += 1;
                            let count = inner.health_fail_count;
                            if count >= SERVER_HEALTH_FAIL_THRESHOLD {
                                if let Some(pid) = inner.server_pid {
                                    inner.health_kill_mark = Some(HealthKillMark { pid, at: now_ms() });
                                    inner.health_fail_count = 0;
                                    (count, Some(pid))
                                } else {
                                    (count, None)
                                }
                            } else {
                                (count, None)
                            }
                        };
                        sup.log(
                            "WARN",
                            &format!(
                                "Server health probe on port {check_port} failed ({fails}/{SERVER_HEALTH_FAIL_THRESHOLD}): {last_probe}"
                            ),
                        );
                        if let Some(pid) = kill_pid {
                            sup.log(
                                "ERROR",
                                &format!(
                                    "Server unresponsive for {fails}×{}s (last probe: {last_probe}) — killing PID {pid}",
                                    sup.cfg.health_interval_ms / 1000
                                ),
                            );
                            sup.note_ordered_stop(Some(pid), "the health check found it not answering");
                            let protected = sup.protected_pids();
                            let kill_home = sup.home.clone();
                            tokio::spawn(async move {
                                kill_unresponsive_pid(&kill_home, pid, &protected).await;
                            });
                        }
                    }
                }
            }
        });

        // 2. Edge probe loop
        let sup = self.clone();
        tokio::spawn(async move {
            let interval = Duration::from_millis(EDGE_PROBE_INTERVAL_MS);
            loop {
                tokio::time::sleep(interval).await;
                let (skip, epid, port, host) = {
                    let inner = sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                    (
                        inner.shutting_down || inner.state == SupervisorState::Upgrading,
                        inner.edge_pid,
                        inner.public_port,
                        sup.opts.host.clone(),
                    )
                };
                if skip {
                    continue;
                }
                let Some(pid) = epid else { continue };
                let alive = is_pid_running(pid);
                if alive {
                    let prev_streak = {
                        let mut inner = sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                        let s = inner.edge_death_streak;
                        inner.edge_death_streak = 0;
                        s
                    };
                    if prev_streak >= EDGE_DEATHS_BEFORE_ERROR {
                        sup.log(
                            "INFO",
                            &format!("Edge forwarder up again (PID: {pid}) after {prev_streak} deaths in a row"),
                        );
                    }
                    sup.read_edge_memory_and_watch(pid, port, host);
                } else {
                    let last_mb = {
                        let inner = sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                        inner.edge_last_private_mb
                    };
                    if recycle::edge_over_limit(last_mb, recycle::edge_recycle_limit_mb()) {
                        if let Some(handle) =
                            sup.replace_recycled_edge(pid, port, host.clone(), true)
                        {
                            let _ = handle.await;
                        }
                        continue;
                    }
                    let (streak, watch) = {
                        let mut inner = sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                        if inner.edge_pid != Some(pid) {
                            continue;
                        }
                        let watch = inner.edge_recycle_watch_abort.take();
                        inner.edge_death_streak += 1;
                        inner.edge_pid = None;
                        (inner.edge_death_streak, watch)
                    };
                    if let Some((_, h)) = watch {
                        h.abort();
                    }
                    if streak == 1 {
                        sup.log("WARN", &format!("Edge forwarder (PID: {pid}) died — respawning"));
                    } else if streak == EDGE_DEATHS_BEFORE_ERROR {
                        sup.log(
                            "ERROR",
                            &format!("Edge forwarder died {streak} times in a row — public port {port} is dark"),
                        );
                    } else {
                        sup.log(
                            "DEBUG",
                            &format!("Edge forwarder (PID: {pid}) died again (#{streak} in a row) — respawning"),
                        );
                    }
                    if let Err(e) = sup.spawn_edge(port, &host).await {
                        sup.log("ERROR", &format!("Edge respawn failed: {e}"));
                    }
                }
            }
        });

        // 2b. Process memory recycle loop (Windows / configured limits)
        let limits = self.process_recycle.limits();
        if limits.supervisor_mb.is_some() || limits.server_mb.is_some() {
            let sup = self.clone();
            tokio::spawn(async move {
                let interval = Duration::from_millis(recycle::process_recycle_interval_ms());
                loop {
                    tokio::time::sleep(interval).await;
                    if sup.is_hard_shutdown() {
                        break;
                    }
                    sup.check_process_recycle().await;
                }
            });
        }

        // 3. Resume-from-sleep wall-clock gap detection
        let sup = self.clone();
        tokio::spawn(async move {
            let mut last_tick = now_ms();
            loop {
                tokio::time::sleep(Duration::from_millis(RESUME_TICK_MS)).await;
                let now = now_ms();
                let gap = now - last_tick;
                last_tick = now;
                let (shutting_down, st, srv_pid) = {
                    let inner = sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                    (inner.shutting_down, inner.state, inner.server_pid)
                };
                if shutting_down {
                    break;
                }
                #[cfg(not(windows))]
                let _ = srv_pid;
                #[cfg(windows)]
                if let Some(pid) = srv_pid {
                    let snap_home = sup.home.clone();
                    tokio::task::spawn_blocking(move || {
                        crate::win_proc_tree::lineage::snapshot_server_descendants(&snap_home, pid);
                    });
                }
                if gap >= RESUME_GAP_MS {
                    sup.log(
                        "WARN",
                        &format!("Wall-clock gap {}s — likely resume from sleep; resetting restart budgets + regenerating tunnel", gap / 1000),
                    );
                    {
                        let mut inner = sup.inner.lock().unwrap_or_else(|e| e.into_inner());
                        inner.server_restarts = 0;
                        inner.oom_restarts = 0;
                        inner.health_fail_count = 0;
                    }
                    if st == SupervisorState::Paused {
                        sup.trigger_resume();
                    }
                    sup.tunnel.on_resume_from_sleep(sup.clone(), now);
                }
            }
        });

        // 4. Signal & command-file handlers
        #[cfg(unix)]
        {
            let sup_term = self.clone();
            tokio::spawn(async move {
                use tokio::signal::unix::{signal, SignalKind};
                let mut sigterm = signal(SignalKind::terminate()).ok();
                let mut sigint = signal(SignalKind::interrupt()).ok();
                let sig_name = tokio::select! {
                    _ = async { if let Some(s) = sigterm.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => "SIGTERM",
                    _ = async { if let Some(s) = sigint.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => "SIGINT",
                };
                sup_term.log("INFO", &format!("{sig_name} received"));
                sup_term.shutdown().await;
            });

            let sup_usr2 = self.clone();
            tokio::spawn(async move {
                use tokio::signal::unix::{signal, SignalKind};
                let Ok(mut sigusr2) = signal(SignalKind::user_defined2()) else { return };
                while sigusr2.recv().await.is_some() {
                    if let Some(cmd) = read_and_delete_cmd(&sup_usr2.home) {
                        sup_usr2
                            .clone()
                            .handle_cmd(cmd.action, cmd.requested_by, "SIGUSR2")
                            .await;
                    } else {
                        let req = peek_restart_requester(&sup_usr2.home, now_ms());
                        sup_usr2
                            .clone()
                            .handle_restart_signal(req.as_deref(), "SIGUSR2")
                            .await;
                    }
                }
            });

            let sup_usr1 = self.clone();
            tokio::spawn(async move {
                use tokio::signal::unix::{signal, SignalKind};
                let Ok(mut sigusr1) = signal(SignalKind::user_defined1()) else { return };
                while sigusr1.recv().await.is_some() {
                    sup_usr1.log("INFO", "SIGUSR1 received, starting self-replace for upgrade");
                    tokio::spawn(sup_usr1.clone().self_replace());
                }
            });
        }

        #[cfg(windows)]
        {
            let sup_ctrl = self.clone();
            tokio::spawn(async move {
                use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_shutdown};
                let mut c = ctrl_c().ok();
                let mut b = ctrl_break().ok();
                let mut cl = ctrl_close().ok();
                let mut sh = ctrl_shutdown().ok();
                let name = tokio::select! {
                    _ = async { if let Some(s) = c.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => "SIGINT",
                    _ = async { if let Some(s) = b.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => "SIGTERM",
                    _ = async { if let Some(s) = cl.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => "SIGTERM",
                    _ = async { if let Some(s) = sh.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => "SIGTERM",
                };
                sup_ctrl.log("INFO", &format!("{name} received"));
                sup_ctrl.shutdown().await;
            });

            // Windows has no SIGUSR1/SIGUSR2: poll `.supervisor-cmd` every 1s.
            let sup_poll = self.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if sup_poll.inner.lock().unwrap_or_else(|e| e.into_inner()).shutting_down {
                        continue;
                    }
                    if let Some(cmd) = read_and_delete_cmd(&sup_poll.home) {
                        sup_poll
                            .clone()
                            .handle_cmd(cmd.action, cmd.requested_by, "Windows command")
                            .await;
                    }
                }
            });
        }
        // 5. Periodic upgrade check (5 min initial delay, then every 15 min; reads update_channel fresh from DB)
        let sup_upgrade = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(UPGRADE_SKIP_INITIAL_MS)).await;
            loop {
                if sup_upgrade.inner.lock().unwrap_or_else(|e| e.into_inner()).shutting_down {
                    break;
                }
                sup_upgrade.check_available_version().await;
                tokio::time::sleep(Duration::from_millis(UPGRADE_CHECK_INTERVAL_MS)).await;
            }
        });
    }

    fn apply_version_check(&self, result: &crate::ops::upgrade::UpdateCheck) {
        if let (true, Some(latest)) = (result.available, result.latest.as_deref()) {
            self.update_status_fields(&[("availableVersion", json!(latest))]);
            self.log(
                "INFO",
                &format!(
                    "New version available on the {} channel: {} (current: {})",
                    result.channel.as_str(),
                    latest,
                    result.current
                ),
            );
        } else {
            self.update_status_fields(&[("availableVersion", Value::Null)]);
        }
    }

    async fn check_available_version(&self) {
        let home = self.home.clone();
        let channel = tokio::task::spawn_blocking(move || {
            crate::ops::upgrade::read_update_channel_for_home(&home)
        })
        .await
        .unwrap_or(crate::ops::upgrade::UpdateChannel::Stable);
        let result = crate::ops::upgrade::check_for_update(channel).await;
        self.apply_version_check(&result);
    }

    async fn run_lifecycle(
        self: Arc<Self>,
        is_upgrade: bool,
        uptime_s: Option<f64>,
        prev_share_host_pid: Option<u32>,
        mut shutdown_done_rx: watch::Receiver<bool>,
    ) -> storage::Result<()> {
        #[cfg(test)]
        if let Some(ref barrier) = self.test_hooks.before_startup {
            barrier.wait(None).await;
        }

        // Initialize tunnel BEFORE edge adoption/bind so an adopted tunnel's origin port takes
        // priority for public URL continuity across upgrades.
        let tunnel_plan = if !self.is_hard_shutdown() {
            self.tunnel.init_on_startup(&self).await
        } else {
            StartupTunnelPlan {
                preferred_public_port: None,
                should_spawn_fresh: false,
            }
        };

        // Adopt edge BEFORE any bind probe, and BEFORE spawning server.
        #[cfg(test)]
        let skip_edge = self.test_hooks.skip_edge;
        #[cfg(not(test))]
        let skip_edge = false;

        let mut bound_public_port = tunnel_plan.preferred_public_port.unwrap_or(self.opts.port);
        if bound_public_port != self.opts.port {
            self.log(
                "INFO",
                &format!(
                    "Edge takes tunnel origin port {bound_public_port} over configured {} (public URL continuity)",
                    self.opts.port
                ),
            );
        }

        if !skip_edge && !self.is_hard_shutdown() {
            let preferred = bound_public_port;
            if !self.adopt_edge(preferred, &self.opts.host).await && !self.is_hard_shutdown() {
                bound_public_port = self.ensure_bindable_port(preferred, &self.opts.host).await;
                if bound_public_port != preferred {
                    self.log(
                        "WARN",
                        &format!("Public port {preferred} unbindable — edge moved to {bound_public_port}"),
                    );
                }
                if !self.is_hard_shutdown() {
                    if let Err(e) = self.spawn_edge(bound_public_port, &self.opts.host).await {
                        self.log("ERROR", &format!("Failed to start edge forwarder: {e}"));
                    }
                }
            }
            if !self.is_hard_shutdown() {
                self.inner.lock().unwrap_or_else(|e| e.into_inner()).public_port = bound_public_port;
                self.update_status_fields(&[("port", json!(bound_public_port))]);
            }
        }

        let dropped_adopted = if !self.is_hard_shutdown() {
            self.tunnel.verify_adopted_port(&self, bound_public_port)
        } else {
            false
        };

        // Start share host AFTER edge & orphan sweep and BEFORE fresh PPM tunnel spawn so the
        // worker's loopback port is already known when PPM's ingress connector launches.
        if !self.is_hard_shutdown() && self.opts.share {
            self.share_host
                .init_on_startup(
                    self.clone(),
                    prev_share_host_pid,
                    ReconcileOptions {
                        ppm_restarting: true,
                    },
                )
                .await;
        }

        if !self.is_hard_shutdown() {
            if tunnel_plan.should_spawn_fresh || dropped_adopted {
                self.tunnel
                    .start_fresh_tunnel(self.clone(), bound_public_port);
            }
            self.cloud_ws.connect_cloud(&self);
            self.cloud_ws.start_monitor(&self);
            let mut initial_reason = initial_start_reason(
                is_upgrade,
                uptime_s,
                &mut || self.take_request(),
                None,
            );
            // What the swap that put this build in place left for the person (a viewer package that failed its check):
            // carried in the start detail, which the restart news tells.
            if let Some(notice) = crate::ops::release_upgrade::release_folder(&self.exe_path)
                .and_then(|dir| crate::ops::release_upgrade::take_notice(&dir, &self.home))
            {
                initial_reason.detail = Some(match initial_reason.detail.take() {
                    Some(d) => format!("{d}; {notice}"),
                    None => notice,
                });
            }
            self.clone().server_loop(initial_reason).await;
        }

        let shutting_down = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.hard_shutdown || inner.shutting_down
        };
        if shutting_down {
            if !*shutdown_done_rx.borrow() {
                let _ = tokio::time::timeout(Duration::from_secs(5), shutdown_done_rx.changed()).await;
            }
            self.log("INFO", "Supervisor exiting");
            Ok(())
        } else {
            self.log("FATAL", "Supervisor exiting unexpectedly (exit 1)");
            Err("supervisor exited unexpectedly".into())
        }
    }
}

/// Main supervisor entry point (`<bin> __supervise__ <port> <host> [profile] [--share] [--minimal]`).
/// Rewrites a TS 0.27 autostart entry (`autostart::autostart_runs_ts_entry`) to run `exe` with the same port, host,
/// profile and switches this supervisor was started with, which are the entry's own (`__supervise__ <port> <host>
/// [profile] [--share] [--minimal]`); `share` is whether the entry carried `--share` (`opts.share` is always on).
/// Only under the service manager that owns the entry, and never for an isolated `PPM_RS_HOME`: the files are
/// machine-global. Windows keeps its task (0.28 does not install there).
fn take_over_ts_autostart(home: &Path, exe: &Path, opts: &SupervisorOpts, share: bool) {
    let platform = match self_replace::service_manager_kind() {
        Some("systemd") => autostart::AutoStartPlatform::Linux,
        Some("launchd") => autostart::AutoStartPlatform::Darwin,
        // Windows: the `\PPM` task's `run-ppm.vbs` ran `bun run <pkg>/src/index.ts __ensure_supervisor__`.
        _ if cfg!(windows) => autostart::AutoStartPlatform::Win32,
        _ => return,
    };
    let Ok(user_home) = autostart::user_home_dir() else { return };
    // Only the build that took 0.27's folder over (see `ts_upgrade::is_ts_home`) takes over its autostart entry, and
    // never from an isolated home, for which `enable_autostart` answers a "skipped" line rather than the entry's path.
    if !ts_upgrade::is_ts_home(home)
        || autostart::is_isolated_home(&user_home)
        || !autostart::autostart_runs_ts_entry(&user_home, platform)
    {
        return;
    }
    let cfg = autostart::AutoStartConfig {
        port: opts.port,
        host: opts.host.clone(),
        share,
        profile: opts.profile.clone(),
        minimal: opts.minimal,
    };
    match autostart::enable_autostart(&user_home, exe, platform, &cfg, true) {
        Ok(path) => write_log_line(
            home,
            "INFO",
            &format!(
                "Autostart entry {path} ran PPM 0.27's TS entry through bun; it now runs {} directly (from the next start)",
                exe.display()
            ),
        ),
        Err(e) => write_log_line(home, "WARN", &format!("Could not rewrite PPM 0.27's autostart entry (non-fatal): {e}")),
    }
}

/// Takes the one-supervisor lock for this process's life, or exits when another supervisor holds the database.
/// Under systemd or launchd exiting only makes the manager start this again every few seconds for as long as the other
/// runs (Restart=always, KeepAlive), so there it waits for the lock instead, holding nothing, and takes over when the
/// other supervisor goes.
async fn claim_supervisor_lock(home: &Path, db_file: String) {
    let mut claim = instance_locks::claim_supervisor_instance(home, &db_file, instance_locks::SUPERVISOR_LOCK_WAIT).await;
    let by = |pid: &Option<u32>| pid.map(|p| format!(" (PID {p})")).unwrap_or_default();
    if let (instance_locks::Claim::Busy { holder_pid }, Some(_)) = (&claim, service_manager_kind()) {
        write_log_line(
            home,
            "WARN",
            &format!("Another supervisor{} already runs PPM on {db_file} — waiting for it to exit before starting", by(holder_pid)),
        );
        while matches!(claim, instance_locks::Claim::Busy { .. }) {
            // Type=notify gives a start 60 s (TimeoutStartSec): each wait asks for more, so systemd does not kill and
            // restart this while it waits. No-op off systemd.
            let _ = sd_notify("EXTEND_TIMEOUT_USEC=90000000");
            let _ = sd_notify("STATUS=Waiting for another PPM supervisor on this database to exit");
            claim = instance_locks::claim_supervisor_instance(home, &db_file, Duration::from_secs(60)).await;
        }
        write_log_line(
            home,
            "INFO",
            &format!("The other supervisor exited — this one (PID {}) starts PPM on {db_file}", std::process::id()),
        );
    }
    match claim {
        instance_locks::Claim::Held => {}
        instance_locks::Claim::Busy { holder_pid } => {
            write_log_line(
                home,
                "ERROR",
                &format!(
                    "Another supervisor{} already runs PPM on {db_file} — this one (PID {}) exits without starting anything",
                    by(&holder_pid),
                    std::process::id()
                ),
            );
            std::process::exit(0);
        }
        instance_locks::Claim::Error(e) => {
            write_log_line(home, "WARN", &format!("Could not take the supervisor lock for {db_file} ({e}); starting without it"));
        }
    }
}

/// Ensure `<home>/work` exists with private permissions (`0o700` on Unix, owner-only DACL on
/// Windows) and return it when the supervisor / spawned server should enter it.
pub(crate) fn prepare_supervisor_work_dir(
    home: &Path,
    self_contained: bool,
    cwd: Option<&Path>,
) -> std::io::Result<Option<PathBuf>> {
    let dir = autostart::ensure_work_dir(home)?;
    Ok(autostart::should_enter_work_dir(self_contained, cwd).then_some(dir))
}

pub async fn run_supervisor(
    home: PathBuf,
    opts: SupervisorOpts,
    original_argv: Vec<String>,
) -> storage::Result<()> {
    if !home.exists() {
        fs::create_dir_all(&home)?;
    }

    // One supervisor per database (TS 5884e0be4 + 8e4d7e556), taken before this process touches status.json or
    // spawns anything. The lock dies with the process, so a crash never leaves it behind.
    claim_supervisor_lock(&home, storage::db_file_name(opts.profile.as_deref())?).await;

    // Recreate `<home>/work` (private 0700 / owner-only DACL) and move into it before spawning
    // any child (`__serve__`, edge, share-host). Covers macOS launchd (started in `<data_dir>`),
    // Windows Task Scheduler (started without `<WorkingDirectory>`), and Linux `WorkingDirectory=-`
    // fallbacks when `<data_dir>/work` was deleted (ppm/138 nit (a)).
    let work_dir = prepare_supervisor_work_dir(
        &home,
        crate::app_files::has_self_contained_files(),
        std::env::current_dir().ok().as_deref(),
    )?;
    if let Some(ref dir) = work_dir {
        std::env::set_current_dir(dir)?;
    }

    let _ = fs::remove_file(restarting_flag(&home));
    let _ = fs::remove_file(server_shutdown_file(&home));
    if let Some(dir) = std::env::current_exe().ok().and_then(|exe| crate::ops::release_upgrade::release_folder(&exe)) {
        crate::ops::release_upgrade::count_probation_start(&dir, &home);
    }

    // The first start after PPM 0.27 (ppm/95 T4): hand over from its supervisor and stop the edge, share host and
    // tunnels it left running, before anything here binds the port. Once per data home.
    match ts_upgrade::take_over(&home) {
        Ok(lines) => {
            for line in lines {
                write_log_line(&home, "INFO", &line);
            }
        }
        Err(e) => {
            start_refusal_log::log_refusal(&home, &e);
            eprintln!("✗ {e}");
            std::process::exit(1);
        }
    }

    // Then, with no 0.27 process left holding it, the first start in TS's folder adopts PPM 0.27's database before
    // anything opens this build's (`storage::ts_adopt`, ppm/100). Every later open would do it too; here it is
    // logged, and a refusal stops the start.
    if storage::home_kind() == storage::HomeKind::TsHome {
        let db_file = storage::db_file_name(opts.profile.as_deref())?;
        match storage::ts_adopt::adopt_if_needed(&home, &db_file) {
            Ok(storage::ts_adopt::Adopted::Nothing) => {}
            Ok(storage::ts_adopt::Adopted::Imported { ts_schema, backup, report }) => {
                let projects = report.counts.get("projects").copied().unwrap_or(0);
                write_log_line(
                    &home,
                    "INFO",
                    &format!(
                        "Imported {}'s data (schema v{ts_schema}, {projects} projects) into {db_file}; its database is kept as {backup}",
                        storage::ts_adopt::ts_release_of(ts_schema)
                    ),
                );
                for w in &report.warnings {
                    write_log_line(&home, "WARN", &format!("Import: {w}"));
                }
            }
            Ok(storage::ts_adopt::Adopted::Finished { backup }) => {
                write_log_line(&home, "INFO", &format!("Finished adopting the TS data; its database is kept as {backup}"));
            }
            // Data from before 0.26.52: wait, telling the user what to do, rather than exit and be started again
            // every few seconds by the service manager.
            Err(e) if e.downcast_ref::<storage::ts_adopt::TooOld>().is_some() => {
                let old = e.downcast_ref::<storage::ts_adopt::TooOld>().expect("matched above");
                too_old::hold(&home, &opts, &old.ts_db, old.ts_schema).await;
            }
            Err(e) => {
                // A refusal can span lines (the commands that fix it): see `start_refusal_log`.
                start_refusal_log::log_refusal(&home, &e.to_string());
                // Where stderr is ppm.log itself (a 0.27 supervisor started this one for its upgrade), the lines are
                // already there.
                if std::env::var(STDIO_IS_LOG_ENV).ok().as_deref() != Some("1") {
                    eprintln!("✗ {e}");
                }
                std::process::exit(1);
            }
        }
    }

    let exe_path = std::env::current_exe()?;
    let cfg = SupervisorConfig::from_env();

    // Linux systemd self-heal: if started under systemd with an outdated unit (missing Type=notify
    // or using Restart=on-failure), regenerate it and restart through a separate systemd-run scope.
    #[cfg(target_os = "linux")]
    if std::env::var_os("INVOCATION_ID").is_some() {
        if let Ok(user_home) = autostart::user_home_dir() {
            if !autostart::is_isolated_home(&user_home)
                && autostart::is_autostart_unit_stale(&user_home, autostart::AutoStartPlatform::Linux)
            {
                write_log_line(
                    &home,
                    "INFO",
                    "Stale systemd unit detected — regenerating and restarting through systemd for proper process tracking",
                );
                let cfg_auto = autostart::AutoStartConfig {
                    port: opts.port,
                    host: opts.host.clone(),
                    share: opts.share,
                    profile: opts.profile.clone(),
                    minimal: opts.minimal,
                };
                match autostart::enable_autostart(
                    &user_home,
                    &exe_path,
                    autostart::AutoStartPlatform::Linux,
                    &cfg_auto,
                    true,
                ) {
                    Ok(_) => {
                        let _ = crate::hidden_spawn::command("systemd-run")
                            .args([
                                "--user", "--scope", "--quiet", "--collect", "--",
                                "systemctl", "--user", "restart", "ppm.service",
                            ])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn();
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        std::process::exit(0);
                    }
                    Err(e) => {
                        write_log_line(&home, "WARN", &format!("Systemd self-heal failed (non-fatal): {e}"));
                    }
                }
            }
        }
    }

    // An autostart entry TS 0.27 wrote (ppm/95 T3): systemd or launchd started this binary through the npm
    // package's TS entry launcher, so point the entry at this binary itself and nothing runs through bun from the
    // next start on. No restart: this run carries on under the launcher, which forwards signals and exit codes, and
    // READY names this process the unit's main PID (`sd_notify::ready_state`).
    if sd_notify::launched_by_shim().is_some() {
        take_over_ts_autostart(&home, &exe_path, &opts, original_argv.iter().any(|a| a == "--share"));
    }

    // Windows task self-heal: re-register tasks created by an older definition (TS 0.27's included) so they carry
    // the 2-minute watchdog trigger (`__ensure_supervisor__`), Priority 5, a wrapper that never stops on an error box
    // and a 5-minute limit on a stuck run.
    #[cfg(windows)]
    if let Ok(user_home) = autostart::user_home_dir() {
        if !autostart::is_isolated_home(&user_home) {
            // A run stuck under an older definition (no time limit, IgnoreNew) would keep skipping every check. Looked
            // for on every start, not only the one that re-registers the task, at once and then once a minute for 10
            // minutes; ended only when proven stuck (`stuck_task_run`).
            stuck_task_run::watch_stuck_runs(home.clone(), autostart::get_vbs_path(&user_home));
            if let Some(stale_cfg) = autostart::stale_windows_task_config(&user_home) {
                match autostart::enable_autostart(
                    &user_home,
                    &exe_path,
                    autostart::AutoStartPlatform::Win32,
                    &stale_cfg,
                    true,
                ) {
                    Ok(_) => {
                        write_log_line(
                            &home,
                            "INFO",
                            "Autostart task re-registered with the watchdog trigger (PPM is started again within 2 minutes if it goes down)",
                        );
                    }
                    Err(e) => {
                        write_log_line(
                            &home,
                            "WARN",
                            &format!("Autostart task re-registration failed (non-fatal): {e}"),
                        );
                    }
                }
            }
        }
    }

    let mut server_args = vec!["__serve__".into(), "0".into(), "127.0.0.1".into()];
    if let Some(ref p) = opts.profile {
        server_args.push(p.clone());
    }
    if opts.minimal {
        server_args.push("--minimal".into());
    }

    write_log_line(
        &home,
        "INFO",
        &format!(
            "Supervisor started (PID: {}, port: {}, share: {})",
            std::process::id(),
            opts.port,
            opts.share
        ),
    );
    // Raise before spawning any child so edge and server inherit normal CPU/memory/I/O priority.
    #[cfg(windows)]
    crate::win_proc_tree::priority::log_priority_raise("supervisor");

    let _ = fs::write(pid_file(&home), std::process::id().to_string());
    let prev_status = read_status(&home);
    let prev_share_host_pid = prev_status
        .get("shareHostPid")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&p| p > 0);
    let is_upgrade = prev_status.get("state").and_then(|v| v.as_str()) == Some("upgrading");
    let uptime_s = machine_uptime_s();
    let boot_at = uptime_s.map(|up| now_ms() - (up * 1000.0) as i64);
    let written_at = status_written_at(&home);
    let keep_detached = is_upgrade || previous_supervisor_died(&prev_status, boot_at, written_at);

    let keep_field = |k: &str| {
        if keep_detached {
            prev_status.get(k).cloned().unwrap_or(Value::Null)
        } else {
            Value::Null
        }
    };

    let initial_status = json!({
        "supervisorPid": std::process::id(),
        "port": opts.port,
        "host": opts.host,
        "availableVersion": Value::Null,
        "profile": opts.profile,
        "minimalMode": opts.minimal,
        "state": "running",
        "pausedAt": Value::Null,
        "pauseReason": Value::Null,
        "lastCrashError": Value::Null,
        "pid": Value::Null,
        "tunnelPid": keep_field("tunnelPid"),
        "shareUrl": keep_field("shareUrl"),
        "tunnelPort": keep_field("tunnelPort"),
        "edgePid": keep_field("edgePid"),
        "tunnelMode": keep_field("tunnelMode"),
        "tunnelWarning": keep_field("tunnelWarning"),
        "capabilities": ["retunnel", "reshare"],
        "serverPort": Value::Null,
    });
    let _ = write_status(&home, &initial_status);

    write_log_line(
        &home,
        "INFO",
        &format!(
            "Startup: isUpgrade={is_upgrade} keepDetached={keep_detached} prevState={}",
            prev_status
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("undefined")
        ),
    );

    let (resume_tx, _) = watch::channel(0u64);
    let (soft_stop_done_tx, _) = watch::channel(0u64);
    let (upgrade_failed_tx, _) = watch::channel(0u64);
    let (revive_tx, _) = watch::channel(None);
    let (shutdown_done_tx, shutdown_done_rx) = watch::channel(false);

    let sup = Arc::new(Supervisor {
        home: home.clone(),
        work_dir,
        opts: opts.clone(),
        cfg,
        exe_path,
        original_argv,
        server_args,
        probe_spawn_gate: tokio::sync::Mutex::new(()),
        stopped_page: tokio::sync::Mutex::new(None),
        inner: Mutex::new(RuntimeState {
            state: SupervisorState::Running,
            shutting_down: false,
            hard_shutdown: false,
            server_pid: None,
            server_published_port: None,
            server_backoff_pending: false,
            server_restart_requested: false,
            health_fail_count: 0,
            health_kill_mark: None,
            no_server_child_cycles: 0,
            server_restarts: 0,
            last_server_crash_ms: 0,
            oom_restarts: 0,
            last_oom_restart_ms: 0,
            edge_pid: None,
            edge_death_streak: 0,
            edge_last_private_mb: None,
            edge_replacing: None,
            edge_recycle_watch_abort: None,
            recycle_in_progress: false,
            public_port: opts.port,
            soft_stop_running: false,
            self_replace_running: false,
        }),
        resume_tx,
        soft_stop_done_tx,
        upgrade_failed_tx,
        revive_tx,
        shutdown_done_tx,
        skip_backoff: Notify::new(),
        memory_guard: Arc::new(crate::memory_guard::supervisor::LiveMemoryGuardHook::new()),
        process_recycle: Arc::new(LiveProcessRecycleHook::from_env()),
        tunnel: Arc::new(TunnelController::from_env()),
        share_host: Arc::new(ShareHostController::new()),
        cloud_ws: Arc::new(CloudWsController::from_env()),
        tunnel_hook: Arc::new(NoopTunnelHook),
        #[cfg(test)]
        test_hooks: TestHooks::default(),
    });

    sup.start_background_tasks();

    // Notify systemd (Type=notify) AFTER signal handlers + status.json are ready.
    let ready = sd_notify::ready_state_here();
    if let Err(e) = sd_notify(&ready) {
        let what = ready.replace('\n', " ");
        sup.log("WARN", &format!("sd_notify {what} failed ({e}) — systemd may time the unit out"));
    }

    if let Err(e) = sup
        .run_lifecycle(is_upgrade, uptime_s, prev_share_host_pid, shutdown_done_rx)
        .await
    {
        log_fatal!("supervisor", "{e}");
        std::process::exit(1);
    }
    Ok(())
}

// ─── Platform & probe helpers ────────────────────────────────────────────────

async fn probe_local_health(port: u16, timeout: Duration) -> Result<(), String> {
    let fut = async move {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|e| e.to_string())?;
        let req = format!(
            "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut buf = [0u8; 256];
        let n = stream.read(&mut buf).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("empty response".into());
        }
        let head = String::from_utf8_lossy(&buf[..n]);
        let status_line = head.lines().next().unwrap_or("");
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if (200..300).contains(&code) {
            Ok(())
        } else {
            Err(format!("HTTP {code}"))
        }
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(res) => res,
        Err(_) => Err(format!("timeout after {}s", timeout.as_secs().max(1))),
    }
}

pub(super) fn configure_detached(cmd: &mut Command) {
    #[cfg(windows)]
    {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        unsafe {
            cmd.pre_exec(|| {
                let _ = rustix::process::setsid();
                Ok(())
            });
        }
    }
}

pub(super) fn extract_exit_code_and_signal(st: std::process::ExitStatus) -> (Option<i32>, String) {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = st.signal() {
            // Bun's `await child.exited` reports 128 + sig alongside signalCode ("SIGKILL", …).
            return (Some(128 + sig), unix_signal_name(sig));
        }
    }
    (st.code(), "none".into())
}

#[cfg(unix)]
fn unix_signal_name(sig: i32) -> String {
    match sig {
        1 => "SIGHUP".into(),
        2 => "SIGINT".into(),
        3 => "SIGQUIT".into(),
        4 => "SIGILL".into(),
        5 => "SIGTRAP".into(),
        6 => "SIGABRT".into(),
        8 => "SIGFPE".into(),
        9 => "SIGKILL".into(),
        11 => "SIGSEGV".into(),
        13 => "SIGPIPE".into(),
        14 => "SIGALRM".into(),
        15 => "SIGTERM".into(),
        #[cfg(target_os = "linux")]
        7 => "SIGBUS".into(),
        #[cfg(target_os = "macos")]
        10 => "SIGBUS".into(),
        other => format!("SIG{other}"),
    }
}

/// True if `pid` is alive and (on Linux) not a zombie (`Z`/`X`) waiting to be reaped.
pub fn is_pid_running(pid: u32) -> bool {
    let Some(pid_t) = parse_positive_pid(&json!(pid)) else {
        return false;
    };
    if !pid_alive(pid_t) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some(rparen) = stat.rfind(')') {
                if let Some(state) = stat[rparen + 1..].split_whitespace().next() {
                    if state == "Z" || state == "X" {
                        return false;
                    }
                }
            }
        }
    }
    true
}

pub fn machine_uptime_s() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        let raw = fs::read_to_string("/proc/uptime").ok()?;
        raw.split_whitespace().next()?.parse::<f64>().ok()
    }
    #[cfg(target_os = "macos")]
    {
        let out = crate::hidden_spawn::command("sysctl")
            .args(["-n", "kern.boottime"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let sec_pos = text.find("sec = ")?;
        let rest = &text[sec_pos + 6..];
        let sec: i64 = rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
        let now_s = (now_ms() / 1000) as i64;
        (now_s >= sec).then_some((now_s - sec) as f64)
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetTickCount64() -> u64;
        }
        Some(unsafe { GetTickCount64() } as f64 / 1000.0)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

pub fn find_port_listener_pid(port: u16) -> u32 {
    #[cfg(not(windows))]
    {
        let Ok(out) = crate::hidden_spawn::command("lsof")
            .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"])
            .output()
        else {
            return 0;
        };
        if !out.status.success() {
            return 0;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Ok(pid) = line.trim().parse::<u32>() {
                if pid > 0 {
                    return pid;
                }
            }
        }
        0
    }
    #[cfg(windows)]
    {
        let Ok(out) = crate::hidden_spawn::command("netstat").args(["-ano"]).output() else {
            return 0;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let suffix = format!(":{port}");
        for line in text.lines() {
            if !line.contains("LISTENING") {
                continue;
            }
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.get(1).is_some_and(|local| local.ends_with(&suffix)) {
                if let Some(pid) = cols.last().and_then(|s| s.parse::<u32>().ok()) {
                    if pid > 0 {
                        return pid;
                    }
                }
            }
        }
        0
    }
}

pub fn is_ppm_process(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Ok(raw) = fs::read(format!("/proc/{pid}/cmdline")) {
            let s = String::from_utf8_lossy(&raw).replace('\0', " ");
            return s.contains("__serve__") || s.contains("__supervise__");
        }
        false
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let Ok(out) = crate::hidden_spawn::command("ps")
            .args(["-p", &pid.to_string(), "-o", "command="])
            .output()
        else {
            return false;
        };
        let s = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
        s.contains("__serve__") || s.contains("__supervise__")
    }
    #[cfg(windows)]
    {
        let Ok(out) = crate::hidden_spawn::command("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("(Get-CimInstance Win32_Process -Filter \"ProcessId={pid}\").CommandLine"),
            ])
            .output()
        else {
            return false;
        };
        let s = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
        s.contains("ppm") || s.contains("__serve__") || s.contains("__supervise__")
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProcessTableEntry {
    pid: u32,
    ppid: u32,
    /// Pinned process identity (Linux `/proc/<pid>/stat` starttime ticks; macOS `ps lstart`).
    /// `None` means identity could not be established; delayed kills skip such entries.
    identity: Option<String>,
}

/// Parse Linux `/proc/<pid>/stat`, returning `(ppid, starttime_ticks)` when the process is live
/// (not a zombie `Z` or dead `X`). Handles process names containing spaces and parentheses.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_linux_proc_stat(stat: &str) -> Option<(u32, String)> {
    let rparen = stat.rfind(')')?;
    let fields: Vec<&str> = stat[rparen + 1..].split_whitespace().collect();
    let state = fields.first().copied()?;
    if state == "Z" || state == "X" {
        return None;
    }
    let ppid: u32 = fields.get(1)?.parse().ok()?;
    let starttime_ticks: u64 = fields.get(19)?.parse().ok()?;
    Some((ppid, starttime_ticks.to_string()))
}

/// Walk `table` BFS starting from `root_pid`, returning `(pid, pinned_identity)` for the root and
/// all of its descendants in top-down order.
#[cfg_attr(not(unix), allow(dead_code))]
fn collect_descendants_from_table(
    root_pid: u32,
    table: &[ProcessTableEntry],
) -> Vec<(u32, Option<String>)> {
    let mut children_of: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut identity_of: HashMap<u32, Option<String>> = HashMap::new();
    for entry in table {
        identity_of.insert(entry.pid, entry.identity.clone());
        if entry.pid != entry.ppid {
            children_of.entry(entry.ppid).or_default().push(entry.pid);
        }
    }
    let mut out = vec![(root_pid, identity_of.get(&root_pid).cloned().flatten())];
    let mut visited = HashSet::from([root_pid]);
    let mut queue = VecDeque::from([root_pid]);
    while let Some(cur) = queue.pop_front() {
        if let Some(kids) = children_of.get(&cur) {
            for &kid in kids {
                if visited.insert(kid) {
                    out.push((kid, identity_of.get(&kid).cloned().flatten()));
                    queue.push_back(kid);
                }
            }
        }
    }
    out
}

/// Select PIDs from a pre-wait `snapshot` that are safe to force-kill after waiting.
///
/// Any entry whose pinned identity was unavailable at snapshot time (`None`), whose PID is no
/// longer present in `current`, whose live identity is unavailable (`Some(None)`), or whose live
/// identity changed (PID reused by an unrelated process) is skipped. Protected PIDs, `self_pid`,
/// `<= 1`, and `exclude_root` are never selected. Returned bottom-up (children before parents).
#[cfg_attr(not(unix), allow(dead_code))]
fn select_verified_delayed_kill_targets(
    snapshot: &[(u32, Option<String>)],
    current: &HashMap<u32, Option<String>>,
    self_pid: u32,
    protected: &[u32],
    exclude_root: Option<u32>,
) -> Vec<u32> {
    let mut out = Vec::new();
    for (pid, saved_id) in snapshot.iter().rev() {
        let pid = *pid;
        if pid <= 1 || pid == self_pid || Some(pid) == exclude_root || protected.contains(&pid) {
            continue;
        }
        let Some(expected) = saved_id.as_deref() else {
            continue;
        };
        let Some(Some(live)) = current.get(&pid) else {
            continue;
        };
        if live == expected {
            out.push(pid);
        }
    }
    out
}

#[cfg_attr(not(unix), allow(dead_code))]
struct DelayedKillCandidate<H> {
    pid: u32,
    identity: Option<String>,
    handle: Option<H>,
}

/// Dispatch delayed force-kills ONLY through a verified stable signaling handle (`Some(handle)`).
///
/// Any candidate whose identity is missing, exited, unreadable, rotated, protected, excluded, or
/// lacks a stable signaling handle (`handle: None`) is skipped — never falling back to a separate
/// numeric `kill(pid)` call that could race with PID reassignment.
#[cfg_attr(not(unix), allow(dead_code))]
fn dispatch_delayed_unix_kills<H>(
    candidates: Vec<DelayedKillCandidate<H>>,
    current: &HashMap<u32, Option<String>>,
    self_pid: u32,
    protected: &[u32],
    exclude_root: Option<u32>,
    mut signal_handle: impl FnMut(u32, H),
) -> Vec<u32> {
    let snapshot_pairs: Vec<(u32, Option<String>)> = candidates
        .iter()
        .map(|c| (c.pid, c.identity.clone()))
        .collect();
    let verified = select_verified_delayed_kill_targets(
        &snapshot_pairs,
        current,
        self_pid,
        protected,
        exclude_root,
    );
    let mut by_pid: HashMap<u32, DelayedKillCandidate<H>> =
        candidates.into_iter().map(|c| (c.pid, c)).collect();
    let mut dispatched = Vec::new();
    for pid in verified {
        let Some(candidate) = by_pid.remove(&pid) else {
            continue;
        };
        if let Some(handle) = candidate.handle {
            signal_handle(pid, handle);
            dispatched.push(pid);
        }
    }
    dispatched
}

#[cfg(unix)]
struct PinnedUnixTarget {
    pid: u32,
    identity: Option<String>,
    #[cfg(target_os = "linux")]
    pidfd: Option<std::os::fd::OwnedFd>,
}

#[cfg(unix)]
fn read_unix_process_identity(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        parse_linux_proc_stat(&stat).map(|(_, id)| id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let out = crate::hidden_spawn::command("ps")
            .args(["-p", &pid.to_string(), "-o", "lstart="])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let trimmed = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    }
}

#[cfg(unix)]
fn snapshot_unix_process_tree(root_pid: u32) -> Vec<PinnedUnixTarget> {
    let mut table = Vec::new();
    #[cfg(target_os = "linux")]
    {
        if let Ok(entries) = fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                    continue;
                };
                if let Ok(stat) = fs::read_to_string(entry.path().join("stat")) {
                    if let Some((ppid, starttime)) = parse_linux_proc_stat(&stat) {
                        table.push(ProcessTableEntry {
                            pid,
                            ppid,
                            identity: Some(starttime),
                        });
                    }
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        if let Ok(out) = crate::hidden_spawn::command("ps")
            .args(["-eo", "pid=,ppid=,lstart="])
            .output()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut parts = line.split_whitespace();
                let Some(Ok(pid)) = parts.next().map(str::parse::<u32>) else {
                    continue;
                };
                let Some(Ok(ppid)) = parts.next().map(str::parse::<u32>) else {
                    continue;
                };
                let lstart = parts.collect::<Vec<_>>().join(" ");
                table.push(ProcessTableEntry {
                    pid,
                    ppid,
                    identity: (!lstart.is_empty()).then_some(lstart),
                });
            }
        }
    }

    let raw = collect_descendants_from_table(root_pid, &table);
    raw.into_iter()
        .map(|(pid, mut identity)| {
            #[cfg(target_os = "linux")]
            let mut pidfd = None;
            #[cfg(target_os = "linux")]
            if let Some(ref expected) = identity {
                if let Some(pid_t) = parse_positive_pid(&json!(pid))
                    .and_then(|p| rustix::process::Pid::from_raw(p.as_raw_nonzero().get()))
                {
                    if let Ok(fd) =
                        rustix::process::pidfd_open(pid_t, rustix::process::PidfdFlags::empty())
                    {
                        // Confirm the PID did not rotate between the /proc scan and pidfd_open.
                        if read_unix_process_identity(pid).as_deref() == Some(expected.as_str()) {
                            pidfd = Some(fd);
                        } else {
                            identity = None;
                        }
                    }
                }
            }
            PinnedUnixTarget {
                pid,
                identity,
                #[cfg(target_os = "linux")]
                pidfd,
            }
        })
        .collect()
}

#[cfg(unix)]
fn kill_pinned_unix_targets(
    targets: Vec<PinnedUnixTarget>,
    self_pid: u32,
    protected: &[u32],
    exclude_root: Option<u32>,
) {
    let mut current: HashMap<u32, Option<String>> = HashMap::with_capacity(targets.len());
    for t in &targets {
        current.insert(t.pid, read_unix_process_identity(t.pid));
    }
    #[cfg(target_os = "linux")]
    {
        let candidates: Vec<DelayedKillCandidate<std::os::fd::OwnedFd>> = targets
            .into_iter()
            .map(|t| DelayedKillCandidate {
                pid: t.pid,
                identity: t.identity,
                handle: t.pidfd,
            })
            .collect();
        dispatch_delayed_unix_kills(
            candidates,
            &current,
            self_pid,
            protected,
            exclude_root,
            |_pid, fd| {
                let _ = rustix::process::pidfd_send_signal(fd, rustix::process::Signal::KILL);
            },
        );
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Without a kernel-bound handle (e.g. Linux pidfd), skip delayed numeric kills rather
        // than risking a check-then-kill PID-reuse race. Direct children are still stopped and
        // reaped through their owned `Child` handle.
        let candidates: Vec<DelayedKillCandidate<()>> = targets
            .into_iter()
            .map(|t| DelayedKillCandidate {
                pid: t.pid,
                identity: t.identity,
                handle: None,
            })
            .collect();
        dispatch_delayed_unix_kills(
            candidates,
            &current,
            self_pid,
            protected,
            exclude_root,
            |_pid, ()| {},
        );
    }
}

/// Dispatch immediate tree-kills (no wait window, e.g. reclaiming an occupied port or reaping
/// leftover PIDs at startup). Uses the stable signaling handle (`pidfd`) when available and falls
/// back to an identity-verified immediate signal on Unix platforms without `pidfd` (such as macOS),
/// matching TS `windows-process-tree.ts:190-191` while still rejecting exited, reused, protected,
/// or unidentified PIDs.
#[cfg_attr(not(unix), allow(dead_code))]
fn dispatch_immediate_unix_kills<H>(
    candidates: Vec<DelayedKillCandidate<H>>,
    current: &HashMap<u32, Option<String>>,
    self_pid: u32,
    protected: &[u32],
    mut signal_handle: impl FnMut(u32, H),
    mut signal_pid: impl FnMut(u32),
) -> Vec<u32> {
    let snapshot_pairs: Vec<(u32, Option<String>)> = candidates
        .iter()
        .map(|c| (c.pid, c.identity.clone()))
        .collect();
    let verified = select_verified_delayed_kill_targets(
        &snapshot_pairs,
        current,
        self_pid,
        protected,
        None,
    );
    let mut by_pid: HashMap<u32, DelayedKillCandidate<H>> =
        candidates.into_iter().map(|c| (c.pid, c)).collect();
    let mut dispatched = Vec::new();
    for pid in verified {
        let Some(candidate) = by_pid.remove(&pid) else {
            continue;
        };
        if let Some(handle) = candidate.handle {
            signal_handle(pid, handle);
        } else {
            signal_pid(pid);
        }
        dispatched.push(pid);
    }
    dispatched
}

#[cfg(unix)]
fn kill_immediate_unix_targets(
    targets: Vec<PinnedUnixTarget>,
    self_pid: u32,
    protected: &[u32],
) {
    let mut current: HashMap<u32, Option<String>> = HashMap::with_capacity(targets.len());
    for t in &targets {
        current.insert(t.pid, read_unix_process_identity(t.pid));
    }
    let fallback_kill = |pid: u32| {
        if let Some(pid_t) = parse_positive_pid(&json!(pid)) {
            let _ = platform::kill_pid(pid_t);
        }
    };
    #[cfg(target_os = "linux")]
    {
        let candidates: Vec<DelayedKillCandidate<std::os::fd::OwnedFd>> = targets
            .into_iter()
            .map(|t| DelayedKillCandidate {
                pid: t.pid,
                identity: t.identity,
                handle: t.pidfd,
            })
            .collect();
        dispatch_immediate_unix_kills(
            candidates,
            &current,
            self_pid,
            protected,
            |_pid, fd| {
                let _ = rustix::process::pidfd_send_signal(fd, rustix::process::Signal::KILL);
            },
            fallback_kill,
        );
    }
    #[cfg(not(target_os = "linux"))]
    {
        let candidates: Vec<DelayedKillCandidate<()>> = targets
            .into_iter()
            .map(|t| DelayedKillCandidate {
                pid: t.pid,
                identity: t.identity,
                handle: None,
            })
            .collect();
        dispatch_immediate_unix_kills(
            candidates,
            &current,
            self_pid,
            protected,
            |_pid, ()| {},
            fallback_kill,
        );
    }
}

#[cfg(windows)]
fn kill_windows_tree_lineage_safe(root_pid: u32, protected: &[u32]) {
    let self_pid = std::process::id();
    if root_pid <= 1 || root_pid == self_pid {
        return;
    }
    if let Some(entries) = crate::win_proc_tree::reaper::read_windows_process_list() {
        let procs: HashMap<u32, crate::win_proc_tree::lineage::ProcInfo> = entries
            .into_iter()
            .map(|e| {
                (
                    e.pid,
                    crate::win_proc_tree::lineage::ProcInfo {
                        ppid: e.ppid,
                        ticks: if e.create_time_100ns > 0 {
                            e.create_time_100ns.to_string()
                        } else {
                            String::new()
                        },
                    },
                )
            })
            .collect();
        let own = crate::win_proc_tree::lineage::self_and_ancestors(self_pid, &procs);
        if own.contains(&root_pid) {
            return;
        }
    }
    let Ok(pinned) = crate::terminal::proc_id::win::PinnedProcess::open(root_pid, false) else {
        return;
    };
    let root_ticks = pinned.creation_time_100ns();
    let descendants = crate::win_proc_tree::lineage::collect_live_verified_descendants(
        root_pid,
        root_ticks,
        protected,
    );
    crate::win_proc_tree::lineage::kill_verified_targets(&descendants);
    let _ = pinned.terminate();
}

pub fn kill_process_tree_protecting(root_pid: u32, protected: &[u32]) {
    let self_pid = std::process::id();
    #[cfg(unix)]
    {
        let targets = snapshot_unix_process_tree(root_pid);
        kill_immediate_unix_targets(targets, self_pid, protected);
    }
    #[cfg(windows)]
    {
        let _ = self_pid;
        kill_windows_tree_lineage_safe(root_pid, protected);
    }
}

async fn request_pid_shutdown(home: &Path, pid: u32, protected: &[u32], timeout_ms: u64) {
    let self_pid = std::process::id();
    if pid <= 1 || pid == self_pid {
        return;
    }
    #[cfg(unix)]
    {
        let _ = home;
        let targets = snapshot_unix_process_tree(pid);
        if let Some(pid_t) = parse_positive_pid(&json!(pid)) {
            let _ = platform::terminate_pid(pid_t);
        }
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        while Instant::now() < deadline {
            if !is_pid_running(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Force-kill only surviving processes whose pinned identity still matches the snapshot.
        kill_pinned_unix_targets(targets, self_pid, protected, None);
    }
    #[cfg(windows)]
    {
        let _ = timeout_ms;
        let protected = protected.to_vec();
        let home = home.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || {
            kill_windows_tree_lineage_safe(pid, &protected);
            let _ = crate::win_proc_tree::lineage::reap_tracked_descendants(&home, &protected);
        })
        .await;
    }
}

/// Stop and reap a directly-owned `Child` handle whose publication lost to shutdown/stop/upgrade.
async fn stop_and_reap_child(
    child: &mut Child,
    home: &Path,
    protected: &[u32],
    why: &str,
    timeout_ms: u64,
) {
    let pid = child.id().filter(|&p| p > 0);
    if let Some(pid) = pid {
        write_ordered_stop(home, Some(pid), why, now_ms());
        #[cfg(unix)]
        {
            let targets = snapshot_unix_process_tree(pid);
            if let Some(pid_t) = parse_positive_pid(&json!(pid)) {
                let _ = platform::terminate_pid(pid_t);
            }
            if tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait())
                .await
                .is_err()
            {
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
            // Kill only surviving descendants whose pinned identity still matches the snapshot;
            // skip exited, reused, or unidentifiable PIDs.
            kill_pinned_unix_targets(targets, std::process::id(), protected, Some(pid));
            return;
        }
        #[cfg(windows)]
        {
            let _ = timeout_ms;
            let protected_vec = protected.to_vec();
            let descendants = tokio::task::spawn_blocking(move || {
                let Ok(pinned) = crate::terminal::proc_id::win::PinnedProcess::open(pid, false)
                else {
                    return Vec::new();
                };
                crate::win_proc_tree::lineage::collect_live_verified_descendants(
                    pid,
                    pinned.creation_time_100ns(),
                    &protected_vec,
                )
            })
            .await
            .unwrap_or_default();
            let _ = child.start_kill();
            let _ = child.wait().await;
            let home_buf = home.to_path_buf();
            let protected_vec = protected.to_vec();
            let _ = tokio::task::spawn_blocking(move || {
                crate::win_proc_tree::lineage::kill_verified_targets(&descendants);
                let _ = crate::win_proc_tree::lineage::reap_tracked_descendants(
                    &home_buf,
                    &protected_vec,
                );
            })
            .await;
            return;
        }
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

async fn kill_unresponsive_pid(home: &Path, pid: u32, protected: &[u32]) {
    let self_pid = std::process::id();
    if pid <= 1 || pid == self_pid {
        return;
    }
    #[cfg(unix)]
    {
        let _ = home;
        let targets = snapshot_unix_process_tree(pid);
        if let Some(pid_t) = parse_positive_pid(&json!(pid)) {
            let _ = platform::terminate_pid(pid_t);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        kill_pinned_unix_targets(targets, self_pid, protected, None);
    }
    #[cfg(windows)]
    {
        let protected = protected.to_vec();
        let home = home.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || {
            kill_windows_tree_lineage_safe(pid, &protected);
            let _ = crate::win_proc_tree::lineage::reap_tracked_descendants(&home, &protected);
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supervise_serve_and_edge_sentinels() {
        let s = parse_supervise_args(&[
            "ppm".into(),
            "__supervise__".into(),
            "8413".into(),
            "127.0.0.1".into(),
            "dev".into(),
            "--minimal".into(),
        ])
        .unwrap();
        assert_eq!(s.port, 8413);
        assert_eq!(s.host, "127.0.0.1");
        assert_eq!(s.profile.as_deref(), Some("dev"));
        assert!(s.minimal);
        assert!(s.share);

        let sv = parse_serve_args(&[
            "ppm".into(),
            "__serve__".into(),
            "0".into(),
            "127.0.0.1".into(),
            "_".into(),
        ])
        .unwrap();
        assert_eq!(sv.port, 0);
        assert_eq!(sv.host, "127.0.0.1");
        assert_eq!(sv.profile, None);
        assert!(!sv.minimal);

        let e = parse_edge_args(&["ppm".into(), "__edge__".into(), "8413".into(), "127.0.0.1".into()]).unwrap();
        assert_eq!(e.public_port, 8413);
        assert_eq!(e.host, "127.0.0.1");
    }

    #[test]
    fn backoff_delay_doubles_and_caps_at_60s() {
        let cfg = SupervisorConfig {
            max_restarts: 10,
            backoff_base_ms: 1_000,
            health_interval_ms: 30_000,
            health_timeout_ms: 5_000,
        };
        assert_eq!(cfg.backoff_delay_ms(1), 1_000);
        assert_eq!(cfg.backoff_delay_ms(2), 2_000);
        assert_eq!(cfg.backoff_delay_ms(3), 4_000);
        assert_eq!(cfg.backoff_delay_ms(7), 60_000);
        assert_eq!(cfg.backoff_delay_ms(20), 60_000);
    }

    fn sleeper_command() -> (PathBuf, Vec<String>) {
        #[cfg(unix)]
        {
            (PathBuf::from("/bin/sh"), vec!["-c".into(), "exec sleep 30".into()])
        }
        #[cfg(windows)]
        {
            (
                PathBuf::from("cmd.exe"),
                vec!["/C".into(), "ping".into(), "-n".into(), "31".into(), "127.0.0.1".into()],
            )
        }
    }

    fn test_supervisor(
        home: PathBuf,
        port: u16,
        hooks: TestHooks,
    ) -> (Arc<Supervisor>, watch::Receiver<bool>) {
        let (default_exe, default_server_args) = sleeper_command();
        let exe_path = hooks.server_exe_override.clone().unwrap_or(default_exe);
        let server_args = hooks.server_args_override.clone().unwrap_or(default_server_args);
        let memory_guard: Arc<dyn MemoryGuardHook> = hooks
            .memory_guard_override
            .clone()
            .unwrap_or_else(|| Arc::new(NoopMemoryGuardHook));
        let (resume_tx, _) = watch::channel(0u64);
        let (soft_stop_done_tx, _) = watch::channel(0u64);
        let (upgrade_failed_tx, _) = watch::channel(0u64);
        let (revive_tx, _) = watch::channel(None);
        let (shutdown_done_tx, shutdown_done_rx) = watch::channel(false);
        let sup = Arc::new(Supervisor {
            work_dir: Some(autostart::work_dir_for_home(&home)),
            home,
            opts: SupervisorOpts {
                port,
                host: "127.0.0.1".into(),
                profile: None,
                share: false,
                minimal: false,
            },
            cfg: SupervisorConfig {
                max_restarts: 10,
                backoff_base_ms: 100,
                health_interval_ms: 30_000,
                health_timeout_ms: 5_000,
            },
            exe_path,
            original_argv: vec!["ppm".into(), "__supervise__".into()],
            server_args,
            probe_spawn_gate: tokio::sync::Mutex::new(()),
            stopped_page: tokio::sync::Mutex::new(None),
            inner: Mutex::new(RuntimeState {
                state: SupervisorState::Running,
                shutting_down: false,
                hard_shutdown: false,
                server_pid: None,
                server_published_port: None,
                server_backoff_pending: false,
                server_restart_requested: false,
                health_fail_count: 0,
                health_kill_mark: None,
                no_server_child_cycles: 0,
                server_restarts: 0,
                last_server_crash_ms: 0,
                oom_restarts: 0,
                last_oom_restart_ms: 0,
                edge_pid: None,
                edge_death_streak: 0,
                edge_last_private_mb: None,
                edge_replacing: None,
                edge_recycle_watch_abort: None,
                recycle_in_progress: false,
                public_port: port,
                soft_stop_running: false,
                self_replace_running: false,
            }),
            resume_tx,
            soft_stop_done_tx,
            upgrade_failed_tx,
            revive_tx,
            shutdown_done_tx,
            skip_backoff: Notify::new(),
            memory_guard,
            process_recycle: Arc::new(NoopProcessRecycleHook),
            tunnel: Arc::new(TunnelController::new(tunnel::TunnelTimingConfig::default())),
            share_host: Arc::new(ShareHostController::new()),
            cloud_ws: Arc::new(CloudWsController::new(cloud_ws::CloudWsTimingConfig::default())),
            tunnel_hook: Arc::new(NoopTunnelHook),
            test_hooks: hooks,
        });
        (sup, shutdown_done_rx)
    }

    #[tokio::test]
    async fn shutdown_during_startup_before_server_loop_never_spawns_and_exits() {
        let dir = tempfile::tempdir().unwrap();
        let (barrier, arrived_rx, release_tx) = BarrierPair::new();
        let spawn_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (sup, shutdown_done_rx) = test_supervisor(
            dir.path().to_path_buf(),
            0,
            TestHooks {
                before_startup: Some(barrier),
                server_spawn_count: spawn_count.clone(),
                ..Default::default()
            },
        );

        let lifecycle = tokio::spawn(sup.clone().run_lifecycle(false, None, None, shutdown_done_rx));
        // Wait until startup is deterministically paused before edge adoption / server_loop.
        let _ = tokio::time::timeout(Duration::from_secs(5), arrived_rx)
            .await
            .expect("startup barrier timed out")
            .expect("startup barrier dropped");

        // Run shutdown to completion while startup has not yet entered server_loop.
        sup.clone().shutdown().await;
        let _ = release_tx.send(());

        let res = tokio::time::timeout(Duration::from_secs(5), lifecycle)
            .await
            .expect("supervisor did not exit after startup shutdown")
            .expect("lifecycle task panicked");
        assert!(res.is_ok(), "expected clean exit, got {res:?}");
        assert_eq!(spawn_count.load(std::sync::atomic::Ordering::SeqCst), 0);
        let inner = sup.inner.lock().unwrap();
        assert_eq!(inner.server_pid, None);
        assert_eq!(inner.edge_pid, None);
    }

    #[tokio::test]
    async fn shutdown_between_server_spawn_and_publish_stops_and_reaps_child_and_exits() {
        let dir = tempfile::tempdir().unwrap();
        let (barrier, arrived_rx, release_tx) = BarrierPair::new();
        let spawn_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (sup, shutdown_done_rx) = test_supervisor(
            dir.path().to_path_buf(),
            0,
            TestHooks {
                after_server_spawn: Some(barrier),
                skip_edge: true,
                server_spawn_count: spawn_count.clone(),
                ..Default::default()
            },
        );

        let lifecycle = tokio::spawn(sup.clone().run_lifecycle(false, None, None, shutdown_done_rx));

        // Wait until the real child is spawned and paused BEFORE publishing `server_pid`.
        let child_pid = tokio::time::timeout(Duration::from_secs(5), arrived_rx)
            .await
            .expect("post-spawn barrier timed out")
            .expect("post-spawn barrier dropped")
            .expect("spawned child must have a PID");
        assert!(is_pid_running(child_pid), "child {child_pid} should be running before shutdown");

        // Complete shutdown while server_pid is still None (shutdown misses the child).
        sup.clone().shutdown().await;
        assert!(
            is_pid_running(child_pid),
            "child {child_pid} should still be alive when shutdown completes before publication"
        );

        // Release publication: server_loop must see hard_shutdown under the same lock,
        // decline publication, stop+reap the child, and exit cleanly.
        let _ = release_tx.send(());

        let res = tokio::time::timeout(Duration::from_secs(5), lifecycle)
            .await
            .expect("supervisor hung after spawn/shutdown race")
            .expect("lifecycle task panicked");
        assert!(res.is_ok(), "expected clean exit, got {res:?}");
        assert!(
            !is_pid_running(child_pid),
            "losing child {child_pid} must be stopped and reaped"
        );
        assert_eq!(spawn_count.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(sup.inner.lock().unwrap().server_pid, None);
    }

    #[tokio::test]
    async fn shutdown_between_edge_spawn_and_publish_stops_and_reaps_edge_and_exits() {
        let dir = tempfile::tempdir().unwrap();
        let (barrier, arrived_rx, release_tx) = BarrierPair::new();
        let spawn_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (_, sleeper_args) = sleeper_command();
        // Pick an ephemeral free port so ensure_bindable_port succeeds immediately.
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let (sup, shutdown_done_rx) = test_supervisor(
            dir.path().to_path_buf(),
            port,
            TestHooks {
                after_edge_spawn: Some(barrier),
                edge_args_override: Some(sleeper_args),
                server_spawn_count: spawn_count.clone(),
                ..Default::default()
            },
        );

        let lifecycle = tokio::spawn(sup.clone().run_lifecycle(false, None, None, shutdown_done_rx));
        let edge_pid = tokio::time::timeout(Duration::from_secs(5), arrived_rx)
            .await
            .expect("post-edge-spawn barrier timed out")
            .expect("post-edge-spawn barrier dropped")
            .expect("spawned edge child must have a PID");
        assert!(is_pid_running(edge_pid), "edge {edge_pid} should be running before shutdown");

        sup.clone().shutdown().await;
        assert!(is_pid_running(edge_pid), "edge {edge_pid} still alive before publication check");

        let _ = release_tx.send(());
        let res = tokio::time::timeout(Duration::from_secs(5), lifecycle)
            .await
            .expect("supervisor hung after edge spawn/shutdown race")
            .expect("lifecycle task panicked");
        assert!(res.is_ok(), "expected clean exit, got {res:?}");
        assert!(
            !is_pid_running(edge_pid),
            "losing edge child {edge_pid} must be stopped and reaped"
        );
        assert_eq!(spawn_count.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(sup.inner.lock().unwrap().edge_pid, None);
    }

    #[test]
    fn parse_linux_proc_stat_extracts_ppid_and_starttime_and_skips_zombies() {
        // Comm with spaces and nested parentheses; field 19 after ')' is starttime = 472887.
        let live = "714346 (my app (v2)) R 714345 714345 714345 34817 714345 4194304 94 0 0 0 0 0 0 0 20 0 1 0 472887 9592832";
        assert_eq!(
            parse_linux_proc_stat(live),
            Some((714345, "472887".to_string()))
        );

        let zombie = "714346 (my app) Z 714345 714345 714345 0 0 0 0 0 0 0 0 0 0 0 20 0 1 0 472887 0";
        assert_eq!(parse_linux_proc_stat(zombie), None);
    }

    #[test]
    fn delayed_kill_skips_exited_descendant_whose_pid_was_reused_and_unidentified_entries() {
        let table = vec![
            // Root server child (PID 100)
            ProcessTableEntry { pid: 100, ppid: 50, identity: Some("1000".into()) },
            // Descendant 101: exits during wait, PID 101 reused by unrelated work (new identity "9999")
            ProcessTableEntry { pid: 101, ppid: 100, identity: Some("1010".into()) },
            // Descendant 102: exits during wait and is gone
            ProcessTableEntry { pid: 102, ppid: 100, identity: Some("1020".into()) },
            // Descendant 103: genuinely survives with same pinned identity
            ProcessTableEntry { pid: 103, ppid: 100, identity: Some("1030".into()) },
            // Grandchild 104 under 103: genuinely survives with same pinned identity
            ProcessTableEntry { pid: 104, ppid: 103, identity: Some("1040".into()) },
            // Descendant 105: identity could not be established at snapshot time -> must skip
            ProcessTableEntry { pid: 105, ppid: 100, identity: None },
            // Descendant 106: identity became unreadable after wait -> must skip
            ProcessTableEntry { pid: 106, ppid: 100, identity: Some("1060".into()) },
            // Descendant 107: in protected list (e.g., edge/tunnel) -> must skip
            ProcessTableEntry { pid: 107, ppid: 100, identity: Some("1070".into()) },
            // Unrelated process 200 (not under 100)
            ProcessTableEntry { pid: 200, ppid: 1, identity: Some("2000".into()) },
        ];

        let snapshot = collect_descendants_from_table(100, &table);
        let mut current: HashMap<u32, Option<String>> = HashMap::new();
        current.insert(100, Some("1000".into()));
        current.insert(101, Some("9999".into())); // PID 101 reused by unrelated process!
        // 102 absent (exited)
        current.insert(103, Some("1030".into())); // surviving descendant
        current.insert(104, Some("1040".into())); // surviving grandchild
        current.insert(105, Some("1050".into())); // live now, but snapshot had None identity
        current.insert(106, None);                // live identity unreadable
        current.insert(107, Some("1070".into())); // protected
        current.insert(200, Some("2000".into())); // unrelated

        // Like `stop_and_reap_child`: root 100 is already reaped (`exclude_root = Some(100)`).
        let targets = select_verified_delayed_kill_targets(
            &snapshot,
            &current,
            50,
            &[107],
            Some(100),
        );
        // Only surviving genuine descendants 104 (grandchild) and 103 (child), bottom-up.
        assert_eq!(targets, vec![104, 103]);

        // Without excluding root (like `request_pid_shutdown`), root 100 is included last.
        let targets_with_root = select_verified_delayed_kill_targets(
            &snapshot,
            &current,
            50,
            &[107],
            None,
        );
        assert_eq!(targets_with_root, vec![104, 103, 100]);
    }

    #[test]
    fn delayed_kill_skips_descendant_without_stable_handle_and_never_dispatches_numeric_kill() {
        let candidates = vec![
            // Root already reaped via owned Child handle
            DelayedKillCandidate { pid: 100, identity: Some("1000".into()), handle: Some("fd-100") },
            // Surviving descendant WITH a stable handle -> dispatched via handle
            DelayedKillCandidate { pid: 103, identity: Some("1030".into()), handle: Some("fd-103") },
            // Surviving descendant WITHOUT a stable handle -> MUST be skipped (no numeric kill)
            DelayedKillCandidate { pid: 104, identity: Some("1040".into()), handle: None },
            // Exited descendant whose PID was reused -> MUST be skipped even if handle present
            DelayedKillCandidate { pid: 101, identity: Some("1010".into()), handle: Some("fd-101") },
        ];
        let mut current: HashMap<u32, Option<String>> = HashMap::new();
        current.insert(100, Some("1000".into()));
        current.insert(103, Some("1030".into()));
        current.insert(104, Some("1040".into()));
        current.insert(101, Some("9999".into())); // reused!

        let mut signaled: Vec<(u32, &str)> = Vec::new();
        let dispatched = dispatch_delayed_unix_kills(
            candidates,
            &current,
            50,
            &[],
            Some(100),
            |pid, handle| signaled.push((pid, handle)),
        );
        assert_eq!(dispatched, vec![103]);
        assert_eq!(signaled, vec![(103, "fd-103")]);

        // When NO descendant has a stable handle, zero kills are dispatched.
        let no_handles: Vec<DelayedKillCandidate<()>> = vec![
            DelayedKillCandidate { pid: 103, identity: Some("1030".into()), handle: None },
            DelayedKillCandidate { pid: 104, identity: Some("1040".into()), handle: None },
        ];
        let mut called = 0usize;
        let dispatched_none = dispatch_delayed_unix_kills(
            no_handles,
            &current,
            50,
            &[],
            Some(100),
            |_pid, ()| called += 1,
        );
        assert!(dispatched_none.is_empty());
        assert_eq!(called, 0);
    }

    #[test]
    fn immediate_kill_signals_verified_targets_without_handle_while_delayed_skips_them() {
        // Simulates macOS (no pidfd handle) and mixed Linux targets on immediate port-reclaim kill.
        let candidates = vec![
            DelayedKillCandidate { pid: 100, identity: Some("1000".into()), handle: None },
            DelayedKillCandidate { pid: 103, identity: Some("1030".into()), handle: Some("fd-103") },
            DelayedKillCandidate { pid: 104, identity: Some("1040".into()), handle: None },
            // Reused PID -> MUST still be skipped!
            DelayedKillCandidate { pid: 101, identity: Some("1010".into()), handle: None },
            // Protected PID -> MUST still be skipped!
            DelayedKillCandidate { pid: 107, identity: Some("1070".into()), handle: None },
            // Unidentified PID -> MUST still be skipped!
            DelayedKillCandidate { pid: 105, identity: None, handle: None },
        ];
        let mut current: HashMap<u32, Option<String>> = HashMap::new();
        current.insert(100, Some("1000".into()));
        current.insert(103, Some("1030".into()));
        current.insert(104, Some("1040".into()));
        current.insert(101, Some("9999".into())); // reused
        current.insert(107, Some("1070".into())); // protected
        current.insert(105, Some("1050".into())); // snapshot had None

        let mut via_handle = Vec::new();
        let mut via_pid = Vec::new();
        let dispatched = dispatch_immediate_unix_kills(
            candidates,
            &current,
            50,
            &[107],
            |pid, h| via_handle.push((pid, h)),
            |pid| via_pid.push(pid),
        );
        // Bottom-up: 104 (pid), 103 (handle), 100 (root via pid); 101/105/107 skipped.
        assert_eq!(dispatched, vec![104, 103, 100]);
        assert_eq!(via_handle, vec![(103, "fd-103")]);
        assert_eq!(via_pid, vec![104, 100]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn adopted_edge_watch_spawns_listening_successor_when_probe_spawn_gate_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let listener_script = format!(
            "import socket, time; \
             s = socket.socket(socket.AF_INET, socket.SOCK_STREAM); \
             s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); \
             s.bind(('127.0.0.1', {port})); \
             s.listen(4); \
             time.sleep(30)"
        );
        let (sup, _shutdown_done_rx) = test_supervisor(
            dir.path().to_path_buf(),
            port,
            TestHooks {
                edge_exe_override: Some(PathBuf::from("python3")),
                edge_args_override: Some(vec!["-c".into(), listener_script]),
                ..Default::default()
            },
        );

        // Spawn an external process to stand in for an adopted edge (no supervisor child.wait()).
        let mut adopted = Command::new("sleep").arg("30").spawn().unwrap();
        let adopted_pid = adopted.id().expect("adopted edge must have a PID");
        assert!(is_pid_running(adopted_pid));

        {
            let mut inner = sup.inner.lock().unwrap();
            inner.edge_pid = Some(adopted_pid);
        }

        sup.read_edge_memory_and_watch_with(
            adopted_pid,
            port,
            "127.0.0.1".into(),
            Some(100),
            Some(256),
        );
        assert!(
            sup.inner.lock().unwrap().edge_recycle_watch_abort.is_some(),
            "watch must be active while adopted edge is over limit"
        );

        // Hold probe_spawn_gate so spawn_edge yields before cmd.spawn().
        let gate = sup.probe_spawn_gate.lock().await;

        let _ = adopted.kill().await;
        let _ = adopted.wait().await;
        assert!(!is_pid_running(adopted_pid));

        // Wait until the adopted-edge watch detects the exit and claims replacement.
        let detect_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let claimed = {
                let inner = sup.inner.lock().unwrap();
                inner.edge_pid.is_none()
                    && inner.edge_recycle_watch_abort.is_none()
                    && inner.edge_replacing.as_ref().map(|r| r.old_pid) == Some(adopted_pid)
            };
            if claimed {
                break;
            }
            assert!(
                tokio::time::Instant::now() < detect_deadline,
                "adopted-edge watch did not detect edge exit while gate was held"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        // Keep the gate held across a short yield so any self-aborted task would be cancelled now.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err(),
            "no successor should be listening while probe_spawn_gate is still held"
        );

        // Release the gate and verify the successor spawns and listens on public_port.
        drop(gate);

        let listen_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let successor_pid = loop {
            let maybe_pid = sup.inner.lock().unwrap().edge_pid;
            if let Some(new_pid) = maybe_pid {
                if new_pid != adopted_pid
                    && tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok()
                {
                    break new_pid;
                }
            }
            assert!(
                tokio::time::Instant::now() < listen_deadline,
                "successor edge did not spawn and listen after releasing probe_spawn_gate (edge_pid={:?})",
                sup.inner.lock().unwrap().edge_pid
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        };

        let log_text = fs::read_to_string(log_file(dir.path())).unwrap_or_default();
        assert!(
            log_text.contains(&format!("Edge forwarder replaced: PID {adopted_pid}")),
            "expected replacement log entry, got:\n{log_text}"
        );

        // Clean up the spawned listener process.
        if let Some(pid_t) = parse_positive_pid(&json!(successor_pid)) {
            let _ = platform::kill_pid(pid_t);
        }
        let kill_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while is_pid_running(successor_pid) && tokio::time::Instant::now() < kill_deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            !is_pid_running(successor_pid),
            "test successor listener {successor_pid} should exit on cleanup"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn oom_exit_waits_for_memory_skips_crash_budget_and_records_oom_reason() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct MockOomGuard {
            exhausted: Arc<AtomicBool>,
            poll_hits: Arc<AtomicUsize>,
        }

        impl MemoryGuardHook for MockOomGuard {
            fn read_commit(&self) -> Option<crate::metrics::SystemCommit> {
                if self.exhausted.load(Ordering::SeqCst) {
                    Some(crate::metrics::SystemCommit {
                        free_mb: 512,
                        limit_mb: 32 * 1024,
                    })
                } else {
                    Some(crate::metrics::SystemCommit {
                        free_mb: 16 * 1024,
                        limit_mb: 32 * 1024,
                    })
                }
            }

            fn memory_exhausted(&self) -> bool {
                self.poll_hits.fetch_add(1, Ordering::SeqCst);
                self.exhausted.load(Ordering::SeqCst)
            }

            fn oom_backoff_ms(&self, _n: u32) -> u64 {
                20
            }

            fn max_memory_wait_ms(&self) -> u64 {
                5_000
            }

            fn memory_poll_ms(&self) -> u64 {
                20
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("first-run.flag");
        let script = format!(
            "if [ ! -f '{0}' ]; then : > '{0}'; exit 137; else exec sleep 30; fi",
            marker.display()
        );
        let exhausted = Arc::new(AtomicBool::new(true));
        let poll_hits = Arc::new(AtomicUsize::new(0));
        let spawn_count = Arc::new(AtomicUsize::new(0));
        let start_reasons = Arc::new(Mutex::new(Vec::<StartReason>::new()));

        let (sup, shutdown_done_rx) = test_supervisor(
            dir.path().to_path_buf(),
            0,
            TestHooks {
                server_exe_override: Some(PathBuf::from("/bin/sh")),
                server_args_override: Some(vec!["-c".into(), script]),
                memory_guard_override: Some(Arc::new(MockOomGuard {
                    exhausted: exhausted.clone(),
                    poll_hits: poll_hits.clone(),
                })),
                server_start_reasons: start_reasons.clone(),
                skip_edge: true,
                server_spawn_count: spawn_count.clone(),
                ..Default::default()
            },
        );

        let lifecycle = tokio::spawn(sup.clone().run_lifecycle(false, None, None, shutdown_done_rx));

        // Wait until first server exits 137 while commit is exhausted and the OOM wait polls >= 2 times.
        let poll_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while poll_hits.load(Ordering::SeqCst) < 2 {
            assert!(
                tokio::time::Instant::now() < poll_deadline,
                "supervisor did not enter OOM memory-wait polling loop"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            spawn_count.load(Ordering::SeqCst),
            1,
            "supervisor must hold restart while memory stays exhausted"
        );
        {
            let inner = sup.inner.lock().unwrap();
            assert_eq!(inner.server_restarts, 0, "OOM exit must not consume crash budget");
            assert_eq!(inner.oom_restarts, 1, "OOM exit must increment oom_restarts");
        }

        // Release memory exhaustion and verify the supervisor respawns with an `oom` StartReason.
        exhausted.store(false, Ordering::SeqCst);
        let respawn_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while spawn_count.load(Ordering::SeqCst) < 2 {
            assert!(
                tokio::time::Instant::now() < respawn_deadline,
                "supervisor did not respawn after memory recovered"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let reasons = start_reasons.lock().unwrap().clone();
        assert_eq!(reasons.len(), 2);
        assert_eq!(reasons[1].kind, "oom");
        assert!(
            reasons[1]
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("exit 137") && d.contains("0.5 of 32.0 GB of commit free")),
            "unexpected OOM start reason detail: {:?}",
            reasons[1].detail
        );
        assert_eq!(
            sup.inner.lock().unwrap().server_restarts,
            0,
            "crash budget must remain 0 after OOM recovery"
        );

        sup.clone().shutdown().await;
        let res = tokio::time::timeout(Duration::from_secs(5), lifecycle)
            .await
            .expect("supervisor did not exit on shutdown")
            .expect("lifecycle panicked");
        assert!(res.is_ok(), "expected clean shutdown exit, got {res:?}");

        let log_text = fs::read_to_string(log_file(dir.path())).unwrap_or_default();
        assert!(log_text.contains("Server went down with the machine out of memory"));
        assert!(log_text.contains("Free memory came back"));
    }

    #[tokio::test]
    async fn version_check_updates_status_and_logs_channel_or_clears_when_up_to_date() {
        let dir = tempfile::tempdir().unwrap();
        let (sup, _rx) = test_supervisor(dir.path().to_path_buf(), 8799, TestHooks::default());

        sup.apply_version_check(&crate::ops::upgrade::UpdateCheck {
            available: true,
            current: "0.26.48",
            latest: Some("0.27.0-beta.2".into()),
            channel: crate::ops::upgrade::UpdateChannel::Beta,
            not_offered: None,
        });
        let status_raw = fs::read_to_string(crate::supervisor::state::status_file(dir.path())).unwrap();
        let status_val: Value = serde_json::from_str(&status_raw).unwrap();
        assert_eq!(status_val["availableVersion"], "0.27.0-beta.2");
        let log_text = fs::read_to_string(log_file(dir.path())).unwrap_or_default();
        assert!(
            log_text.contains("New version available on the beta channel: 0.27.0-beta.2 (current: 0.26.48)"),
            "unexpected log: {log_text}"
        );

        sup.apply_version_check(&crate::ops::upgrade::UpdateCheck {
            available: false,
            current: "0.26.48",
            latest: Some("0.26.48".into()),
            channel: crate::ops::upgrade::UpdateChannel::Stable,
            not_offered: None,
        });
        let status_raw = fs::read_to_string(crate::supervisor::state::status_file(dir.path())).unwrap();
        let status_val: Value = serde_json::from_str(&status_raw).unwrap();
        assert!(status_val["availableVersion"].is_null());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn supervisor_spawn_server_recreates_deleted_work_dir_with_private_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let work = home.join("work");
        let cwd_out = home.join("child-cwd.txt");

        // Simulate `<home>/work` created earlier by `autostart enable`, then deleted before spawn.
        storage::platform_win::create_private_dir_all(&work).unwrap();
        fs::remove_dir_all(&work).unwrap();
        assert!(!work.exists());

        let (sup, _rx) = test_supervisor(
            home.to_path_buf(),
            0,
            TestHooks {
                server_exe_override: Some(PathBuf::from("/bin/sh")),
                server_args_override: Some(vec![
                    "-c".into(),
                    "pwd > \"$1\"".into(),
                    "sh".into(),
                    cwd_out.to_string_lossy().into_owned(),
                ]),
                skip_edge: true,
                ..Default::default()
            },
        );

        let mut child = sup
            .spawn_server_child(&StartReason {
                kind: "manual".into(),
                detail: None,
                requested_by: None,
            })
            .await
            .expect("spawn_server_child should recreate deleted work dir");
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("child timed out")
            .expect("wait failed");
        assert!(status.success(), "child exited with {status}");

        assert!(work.is_dir(), "expected supervisor to recreate {}", work.display());
        let mode = fs::metadata(&work).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "recreated work dir must be private (0700), got {mode:o}");

        let got_cwd = fs::read_to_string(&cwd_out).unwrap();
        assert_eq!(
            fs::canonicalize(got_cwd.trim()).unwrap(),
            fs::canonicalize(&work).unwrap(),
            "server child must run inside the recreated work dir, not parent home"
        );
    }

    #[test]
    fn prepare_supervisor_work_dir_recreates_deleted_dir_and_respects_bare_checkout_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let work = home.join("work");

        // Self-contained install started in `<home>` (macOS launchd) or `System32` (Windows):
        // recreates deleted `<home>/work` with private permissions and returns it to enter.
        storage::platform_win::create_private_dir_all(&work).unwrap();
        fs::remove_dir_all(&work).unwrap();
        let chosen = prepare_supervisor_work_dir(&home, true, Some(&home)).unwrap();
        assert_eq!(chosen.as_deref(), Some(work.as_path()));
        assert!(work.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&work).unwrap().permissions().mode() & 0o777, 0o700);
        }

        // Bare binary in a paired contract checkout sandbox (`cwd` has `dist/web/index.html`):
        // still recreates deleted `<home>/work` with private permissions, but returns `None` so
        // `cwd` stays on the checkout.
        let checkout = dir.path().join("oracle");
        fs::create_dir_all(checkout.join("dist/web")).unwrap();
        fs::write(checkout.join("dist/web/index.html"), "<html>").unwrap();
        fs::remove_dir_all(&work).unwrap();
        let chosen_sandbox = prepare_supervisor_work_dir(&home, false, Some(&checkout)).unwrap();
        assert_eq!(chosen_sandbox, None);
        assert!(work.is_dir());

        // Bare binary NOT in a checkout (e.g. `cwd = <home>` or `/`): still enters `<home>/work`.
        fs::remove_dir_all(&work).unwrap();
        let chosen_non_checkout = prepare_supervisor_work_dir(&home, false, Some(&home)).unwrap();
        assert_eq!(chosen_non_checkout.as_deref(), Some(work.as_path()));
        assert!(work.is_dir());
    }
}
