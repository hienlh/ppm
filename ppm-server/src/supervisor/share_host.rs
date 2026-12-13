//! Share host supervision: config/plan, ingress YAML & cloudflared argv, share-host connector
//! lifecycle, worker supervision, `reshare` live reload, and shared-mode coordination with PPM's
//! own named tunnel (`b22b8718:src/services/share-host/share-host-{config,args,connector,supervision}.ts`).

use crate::{
    network::{
        cloudflared::{ensure_cloudflared, quick_tunnel_args_to},
        named_tunnel_core::write_named_tunnel_token,
        share_host::{resolve_share_host_config, ResolvedShareHostConfig},
        supervisor_state::parse_positive_pid,
        tunnel_service::ResolvedTunnelConfig,
    },
    platform,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{process::Command, sync::watch};

use super::{
    configure_windowless,
    sd_notify::strip_notify_socket_tokio,
    share_host_gateway::share_host_port_file,
    start_reason::now_ms,
    state::{log_file, update_status},
    tunnel::{
        supervisor_db_path, wait_for_log_line, IngressRule, PpmConnectorRoutes, ReadinessKind,
        TunnelMode,
    },
    Supervisor, STDIO_IS_LOG_ENV,
};

// ─── Constants (exact TS b22b8718 parity) ────────────────────────────────────

pub const SHARED_NEEDS_NAMED_PPM: &str =
    "PPM's public link no longer uses your domain, so the review address on its tunnel is down. Set the review address up again.";
pub const SHARE_HOST_DOWN_WARNING: &str = "Not connected to Cloudflare right now \u{2014} reconnecting.";
pub const SHARED_PPM_TEMPORARY_WARNING: &str =
    "PPM's tunnel is on a temporary address for now, so the review address on it is down until your domain reconnects.";
pub const SHARE_HOST_WORKER_START_WARNING: &str =
    "The review address could not start; retrying.";

const PORT_WAIT_MS: u64 = 5_000;
const CONNECTOR_STABLE_MS: i64 = 5 * 60_000;
const WORKER_STABLE_MS: i64 = 5 * 60_000;
const DEFAULT_CONNECTOR_READY_TIMEOUT_MS: u64 = 30_000;

// ─── Pure config, plan, ingress YAML & argv builders ─────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareHostPlan {
    Off,
    Quick,
    Named { hostname: String, token: String },
    SharedOwn { hostname: String, token: String },
    SharedPpm { hostname: String },
    Unavailable { reason: String },
}

/// Pure plan decision matching `share-host-config.ts:planShareHost`.
pub fn plan_share_host(
    share: &ResolvedShareHostConfig,
    ppm: Option<&ResolvedTunnelConfig>,
    ppm_link_on: bool,
) -> ShareHostPlan {
    if !share.enabled {
        return ShareHostPlan::Off;
    }
    if share.mode == "named" {
        if let (Some(h), Some(tok)) = (share.hostname.as_ref(), share.token.as_ref()) {
            return ShareHostPlan::Named {
                hostname: h.clone(),
                token: tok.clone(),
            };
        }
    }
    if share.mode == "shared" {
        if let Some(h) = share.hostname.as_ref() {
            let Some(p) = ppm.filter(|p| {
                p.mode == "named" && p.token.is_some() && p.hostname.is_some()
            }) else {
                return ShareHostPlan::Unavailable {
                    reason: SHARED_NEEDS_NAMED_PPM.into(),
                };
            };
            if ppm_link_on {
                return ShareHostPlan::SharedPpm {
                    hostname: h.clone(),
                };
            }
            return ShareHostPlan::SharedOwn {
                hostname: h.clone(),
                token: p.token.clone().unwrap_or_default(),
            };
        }
    }
    ShareHostPlan::Quick
}

/// Fresh read of `settings.share_host` from the supervisor's selected profile DB.
///
/// - Minimal mode (`--minimal`): always returns disabled default (never spawns worker/connector).
/// - Absent DB file (`ErrorKind::NotFound` via `symlink_metadata`), absent `settings` table, or
///   absent `share_host` row → `Ok(resolve_share_host_config(None))` (`enabled: false`).
/// - Metadata errors (`EACCES`, dangling symlink) or corrupt/unreadable DB → `Err(...)`.
pub fn read_share_host_config_fresh(
    home: &Path,
    profile: Option<&str>,
    minimal_mode: bool,
) -> Result<ResolvedShareHostConfig, String> {
    if minimal_mode {
        return Ok(resolve_share_host_config(None));
    }
    let db_path = supervisor_db_path(home, profile)?;
    match fs::symlink_metadata(&db_path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(resolve_share_host_config(None));
        }
        Err(e) => return Err(format!("cannot stat {}: {e}", db_path.display())),
    }
    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| e.to_string())?;
    let _ = conn.busy_timeout(Duration::from_secs(5));
    match conn.query_row(
        "SELECT value FROM settings WHERE key = 'share_host'",
        [],
        |r| r.get::<_, String>(0),
    ) {
        Ok(raw) => {
            let val = serde_json::from_str::<Value>(&raw).ok();
            Ok(resolve_share_host_config(val.as_ref()))
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(resolve_share_host_config(None)),
        Err(rusqlite::Error::SqliteFailure(_, Some(ref msg))) if msg.contains("no such table") => {
            Ok(resolve_share_host_config(None))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// What PPM's own named connector must route (`share-host-supervision.ts:ppmConnectorRoutes`).
///
/// Once a review hostname was set up (`share.domain_set_up`), PPM's named connector routes by
/// ingress rules ending in 404 (never `--url`) even when the review address is off or down.
pub fn ppm_connector_routes(
    share: &ResolvedShareHostConfig,
    ppm: Option<&ResolvedTunnelConfig>,
    worker_port: Option<u16>,
) -> PpmConnectorRoutes {
    if ppm.map(|p| p.mode.as_str()) != Some("named") {
        return PpmConnectorRoutes::default();
    }
    let next = plan_share_host(share, ppm, true);
    let rule = match (next, worker_port) {
        (ShareHostPlan::SharedPpm { hostname }, Some(port)) => {
            Some(IngressRule { hostname, port })
        }
        _ => None,
    };
    PpmConnectorRoutes {
        by_hostname: share.domain_set_up || rule.is_some(),
        share: rule,
    }
}

/// Build cloudflared ingress YAML routing each hostname to its loopback port and everything else
/// to `http_status:404` (`share-host-args.ts:ingressConfigYaml`).
pub fn ingress_config_yaml(rules: &[IngressRule]) -> Result<String, String> {
    static HOSTNAME_RE: OnceLock<Regex> = OnceLock::new();
    let re = HOSTNAME_RE.get_or_init(|| {
        Regex::new(r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+$")
            .unwrap()
    });
    let mut lines = vec!["no-autoupdate: true".to_owned(), "ingress:".to_owned()];
    for rule in rules {
        if !re.is_match(&rule.hostname) {
            return Err(format!("invalid ingress hostname: {}", rule.hostname));
        }
        if rule.port == 0 {
            return Err(format!("invalid ingress port: {}", rule.port));
        }
        lines.push(format!("  - hostname: {}", rule.hostname));
        lines.push(format!("    service: http://127.0.0.1:{}", rule.port));
    }
    lines.push("  - service: http_status:404".to_owned());
    lines.push(String::new());
    Ok(lines.join("\n"))
}

fn write_private_file(home: &Path, filename: &str, content: &str) -> Result<PathBuf, String> {
    if !home.exists() {
        fs::create_dir_all(home).map_err(|e| e.to_string())?;
    }
    let path = home.join(filename);
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| e.to_string())?;
        f.write_all(content.as_bytes())
            .map_err(|e| e.to_string())?;
        if let Ok(m) = fs::metadata(&path) {
            let mut perms = m.permissions();
            perms.set_mode(0o600);
            let _ = fs::set_permissions(&path, perms);
        }
    }
    #[cfg(not(unix))]
    {
        fs::write(&path, content.as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(path)
}

pub fn share_quick_args(home: &Path, port: u16) -> Result<Vec<String>, String> {
    quick_tunnel_args_to(home, &format!("http://127.0.0.1:{port}"))
}

pub fn share_named_args(home: &Path, token: &str, port: u16) -> Result<Vec<String>, String> {
    let cfg = write_private_file(home, "cloudflared-share.yml", "no-autoupdate: true\n")?;
    let token_path = write_private_file(home, "share-host-tunnel.token", token)?;
    Ok(vec![
        "--config".into(),
        cfg.to_string_lossy().into_owned(),
        "tunnel".into(),
        "run".into(),
        "--token-file".into(),
        token_path.to_string_lossy().into_owned(),
        "--url".into(),
        format!("http://127.0.0.1:{port}"),
    ])
}

pub fn shared_own_args(
    home: &Path,
    ppm_token: &str,
    share: &IngressRule,
) -> Result<Vec<String>, String> {
    let yaml = ingress_config_yaml(std::slice::from_ref(share))?;
    let cfg = write_private_file(home, "cloudflared-share-ingress.yml", &yaml)?;
    let token_path = write_named_tunnel_token(home, ppm_token)?;
    Ok(vec![
        "--config".into(),
        cfg.to_string_lossy().into_owned(),
        "tunnel".into(),
        "run".into(),
        "--token-file".into(),
        token_path.to_string_lossy().into_owned(),
    ])
}

/// Argv for PPM's own named connector when routing by hostname via ingress rules.
pub fn ppm_ingress_run_args(
    home: &Path,
    ppm_token: &str,
    rules: &[IngressRule],
) -> Result<Vec<String>, String> {
    let yaml = ingress_config_yaml(rules)?;
    let cfg = write_private_file(home, "cloudflared-named-ingress.yml", &yaml)?;
    let token_path = write_named_tunnel_token(home, ppm_token)?;
    Ok(vec![
        "--config".into(),
        cfg.to_string_lossy().into_owned(),
        "tunnel".into(),
        "run".into(),
        "--token-file".into(),
        token_path.to_string_lossy().into_owned(),
    ])
}

// ─── ShareConnector (single cloudflared with backoff & offset-anchored readiness) ──

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConnectorPlan {
    label: String,
    args: Vec<String>,
    url: Option<String>,
}

fn share_connector_log_path(home: &Path) -> PathBuf {
    home.join("cloudflared-share.log")
}

/// cloudflared prints this ERR on every start with PPM's deliberately empty config file, the runs that connect
/// included, so naming it as the reason a run failed hid the real one.
const BENIGN_EMPTY_CONFIG: &str = "was empty";
/// How many of cloudflared's last lines a failure carries.
const FAILURE_TAIL_LINES: usize = 3;

fn last_share_connector_error(log_path: &Path, offset: u64) -> String {
    let Ok(bytes) = fs::read(log_path) else {
        return String::new();
    };
    let start = (offset as usize).min(bytes.len());
    connector_failure_tail(&String::from_utf8_lossy(&bytes[start..]))
}

/// The last lines cloudflared wrote before it gave up, without their timestamp and without the empty-config notice,
/// joined: what a failed run says about why.
fn connector_failure_tail(text: &str) -> String {
    let mut tail: Vec<String> = text
        .lines()
        .rev()
        .map(|l| {
            // `2026-12-12T15:29:05Z ERR message` → `ERR message`
            let l = l.trim();
            match l.split_once(' ') {
                Some((stamp, rest)) if stamp.len() >= 20 && stamp.ends_with('Z') && stamp.as_bytes()[4] == b'-' => rest.trim(),
                _ => l,
            }
            .to_owned()
        })
        .filter(|l| !l.is_empty() && !(l.starts_with("ERR ") && l.contains(BENIGN_EMPTY_CONFIG)))
        .take(FAILURE_TAIL_LINES)
        .collect();
    if tail.is_empty() {
        return String::new();
    }
    tail.reverse();
    let clipped: String = tail.join(" | ").chars().take(400).collect();
    format!(" \u{2014} {clipped}")
}

/// A connector run that failed once is retried at once and nearly always connects; only failing again in a row is
/// worth a warning.
fn connector_failure_level(failures_in_a_row: u32) -> &'static str {
    if failures_in_a_row <= 1 {
        "INFO"
    } else {
        "WARN"
    }
}

fn connector_backoff_ms(failures: u32, base_override_ms: Option<u64>) -> u64 {
    let base = base_override_ms.unwrap_or(1_000);
    let exp = failures.saturating_sub(1).min(20);
    let mut rand_buf = [0u8; 2];
    let jitter = if platform::fill_random_bytes(&mut rand_buf).is_ok() {
        (u16::from_le_bytes(rand_buf) as u64) % base.min(1_000).max(1)
    } else {
        0
    };
    base.saturating_mul(1u64 << exp).min(60_000) + jitter
}

fn send_sigterm(pid: u32) {
    if let Some(pid_t) = parse_positive_pid(&json!(pid)) {
        let _ = platform::terminate_pid(pid_t);
    }
}

struct ConnectorInner {
    generation: u64,
    active_pid: Option<u32>,
    current: Option<ConnectorPlan>,
}

struct ShareConnector {
    inner: Mutex<ConnectorInner>,
    gen_tx: watch::Sender<u64>,
}

impl ShareConnector {
    fn new() -> Self {
        let (gen_tx, _) = watch::channel(0u64);
        Self {
            inner: Mutex::new(ConnectorInner {
                generation: 0,
                active_pid: None,
                current: None,
            }),
            gen_tx,
        }
    }

    fn active_pid(&self) -> Option<u32> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_pid
    }

    fn current_plan(&self) -> Option<ConnectorPlan> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current
            .clone()
    }

    fn live(&self, generation: u64) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .generation
            == generation
    }

    fn stop(&self) {
        let pid = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.generation = g.generation.wrapping_add(1);
            let _ = self.gen_tx.send(g.generation);
            g.current = None;
            g.active_pid.take()
        };
        if let Some(p) = pid {
            send_sigterm(p);
        }
    }

    fn start(self: &Arc<Self>, sup: Arc<Supervisor>, plan: ConnectorPlan) {
        let (old_pid, gen) = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.generation = g.generation.wrapping_add(1);
            let _ = self.gen_tx.send(g.generation);
            g.current = Some(plan.clone());
            (g.active_pid.take(), g.generation)
        };
        if let Some(p) = old_pid {
            send_sigterm(p);
        }
        let this = self.clone();
        tokio::spawn(async move {
            this.run_loop(sup, gen, plan).await;
        });
    }

    async fn run_loop(self: Arc<Self>, sup: Arc<Supervisor>, generation: u64, plan: ConnectorPlan) {
        let ready_timeout_ms = std::env::var("PPM_SUPERVISOR_TUNNEL_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_CONNECTOR_READY_TIMEOUT_MS);
        let backoff_base_override = std::env::var("PPM_SUPERVISOR_BACKOFF_BASE_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&n| n > 0);
        let mut failures = 0u32;

        while self.live(generation) {
            let started_at = now_ms();
            let reason = self
                .run_once(&sup, generation, &plan, ready_timeout_ms)
                .await;
            if !self.live(generation) {
                return;
            }
            // onDown: quick URL disappears with its process; named URL stays pinned.
            let mut patch = Map::new();
            if plan.url.is_none() {
                patch.insert("shareHostUrl".into(), Value::Null);
            }
            patch.insert("shareHostTunnelPid".into(), Value::Null);
            patch.insert("shareHostWarning".into(), json!(SHARE_HOST_DOWN_WARNING));
            let _ = update_status(&sup.home, &patch);

            failures = if now_ms() - started_at >= CONNECTOR_STABLE_MS {
                1
            } else {
                failures.saturating_add(1)
            };
            let delay = connector_backoff_ms(failures, backoff_base_override);
            sup.log(
                connector_failure_level(failures),
                &format!(
                    "[share-host] Share host connector ({}) {reason} \u{2014} starting again in {}s",
                    plan.label,
                    (delay + 500) / 1000
                ),
            );
            let mut rx = self.gen_tx.subscribe();
            rx.borrow_and_update();
            if !self.live(generation) {
                return;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                _ = rx.changed() => {}
            }
        }
    }

    async fn run_once(
        &self,
        sup: &Supervisor,
        generation: u64,
        plan: &ConnectorPlan,
        ready_timeout_ms: u64,
    ) -> String {
        let bin = match ensure_cloudflared(&sup.home).await {
            Ok(b) => b,
            Err(e) => return format!("could not get cloudflared ({e})"),
        };
        if !self.live(generation) {
            return "stopped".into();
        }
        let log_path = share_connector_log_path(&sup.home);
        let _ = fs::remove_file(&log_path);
        let offset = fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
        let log_out = match OpenOptions::new().create(true).append(true).open(&log_path) {
            Ok(f) => f,
            Err(e) => return format!("failed to open log ({e})"),
        };

        let mut cmd = Command::new(&bin);
        cmd.args(&plan.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log_out));
        strip_notify_socket_tokio(&mut cmd);
        configure_windowless(&mut cmd);

        let spawn_res = {
            let _gate = sup.probe_spawn_gate.lock().await;
            cmd.spawn()
        };
        let mut child = match spawn_res {
            Ok(c) => c,
            Err(e) => return format!("failed to start ({e})"),
        };
        let child_pid = child.id().unwrap_or(0);

        let published = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.generation != generation {
                false
            } else {
                g.active_pid = (child_pid > 0).then_some(child_pid);
                true
            }
        };
        if !published {
            let _ = child.start_kill();
            if child_pid > 0 {
                send_sigterm(child_pid);
            }
            let _ = child.wait().await;
            return "stopped".into();
        }

        let readiness = if plan.url.is_some() {
            ReadinessKind::NamedReady
        } else {
            ReadinessKind::QuickUrl
        };
        let wait_res = wait_for_log_line(
            &log_path,
            readiness,
            offset,
            ready_timeout_ms,
            200,
            || match child.try_wait() {
                Ok(Some(st)) => Some(st.code().unwrap_or(-1)),
                _ => None,
            },
            || !self.live(generation),
        )
        .await;

        match wait_res {
            Ok(matched) => {
                if self.live(generation) {
                    let url = plan.url.clone().unwrap_or(matched);
                    sup.log(
                        "INFO",
                        &format!(
                            "[share-host] Share host connector ready: {url} ({}, PID {child_pid})",
                            plan.label
                        ),
                    );
                    sup.update_status_fields(&[
                        ("shareHostUrl", json!(url)),
                        ("shareHostTunnelPid", json!(child_pid)),
                        ("shareHostWarning", Value::Null),
                    ]);
                }
            }
            Err(e) => {
                let _ = child.start_kill();
                if child_pid > 0 {
                    send_sigterm(child_pid);
                }
                let _ = child.wait().await;
                {
                    let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if g.active_pid == Some(child_pid) {
                        g.active_pid = None;
                    }
                }
                return format!(
                    "did not connect ({e}){}",
                    last_share_connector_error(&log_path, offset)
                );
            }
        }

        let code = child
            .wait()
            .await
            .ok()
            .and_then(|s| s.code())
            .map(|c| c.to_string())
            .unwrap_or_else(|| "null".into());
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.active_pid == Some(child_pid) {
                g.active_pid = None;
            }
        }
        format!(
            "exited (code {code}){}",
            last_share_connector_error(&log_path, offset)
        )
    }
}

// ─── Leftover worker identity guard ──────────────────────────────────────────

fn is_share_host_worker_pid(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        fs::read(format!("/proc/{pid}/cmdline"))
            .map(|b| String::from_utf8_lossy(&b).contains("__share_host__"))
            .unwrap_or(false)
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("ps")
            .args(["-o", "args=", "-p", &pid.to_string()])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("__share_host__"))
            .unwrap_or(false)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        false
    }
}

fn kill_leftover_worker(sup: &Supervisor, previous_worker_pid: Option<u32>) {
    let Some(pid) = previous_worker_pid else {
        return;
    };
    if pid == 0 || pid == std::process::id() {
        return;
    }
    if !is_share_host_worker_pid(pid) {
        return;
    }
    send_sigterm(pid);
    sup.log(
        "INFO",
        &format!("[share-host] Stopped the share host worker left by the previous supervisor (PID {pid})"),
    );
}

// ─── ShareHostController owned by Supervisor ─────────────────────────────────

#[derive(Clone, Copy, Debug, Default)]
pub struct ReconcileOptions {
    pub ppm_restarting: bool,
}

struct ShareHostInner {
    stopping: bool,
    config: ResolvedShareHostConfig,
    plan: ShareHostPlan,
    worker_pid: Option<u32>,
    worker_port: Option<u16>,
    worker_started_at_ms: i64,
    worker_deaths: u32,
    worker_retry_abort: Option<tokio::task::AbortHandle>,
    ppm_routes: Option<PpmConnectorRoutes>,
}

impl Default for ShareHostInner {
    fn default() -> Self {
        Self {
            stopping: false,
            config: resolve_share_host_config(None),
            plan: ShareHostPlan::Off,
            worker_pid: None,
            worker_port: None,
            worker_started_at_ms: 0,
            worker_deaths: 0,
            worker_retry_abort: None,
            ppm_routes: None,
        }
    }
}

pub struct ShareHostController {
    inner: Mutex<ShareHostInner>,
    connector: Arc<ShareConnector>,
    reconcile_lock: tokio::sync::Mutex<()>,
}

impl Default for ShareHostController {
    fn default() -> Self {
        Self::new()
    }
}

impl ShareHostController {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ShareHostInner::default()),
            connector: Arc::new(ShareConnector::new()),
            reconcile_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn protected_pids(&self) -> Vec<u32> {
        let mut out = Vec::new();
        if let Some(p) = self.inner.lock().unwrap_or_else(|e| e.into_inner()).worker_pid {
            out.push(p);
        }
        if let Some(p) = self.connector.active_pid() {
            if !out.contains(&p) {
                out.push(p);
            }
        }
        out
    }

    /// Startup check used BEFORE `adopt_tunnel()`: if PPM's connector must route by hostname
    /// under current `share_host` settings, skip adoption so a fresh connector is built with
    /// this supervisor's worker port and ingress rules.
    pub fn ppm_connector_routes_by_hostname(
        &self,
        sup: &Supervisor,
        ppm: Option<&ResolvedTunnelConfig>,
    ) -> bool {
        let Ok(share) = read_share_host_config_fresh(
            &sup.home,
            sup.opts.profile.as_deref(),
            sup.opts.minimal,
        ) else {
            return false;
        };
        ppm_connector_routes(&share, ppm, None).by_hostname
    }

    /// Called by PPM's `spawn_tunnel_loop` as it builds attempts; records the routes PPM's
    /// connector is being launched with so later reconciles know whether a restart is needed.
    pub fn routes_for_ppm_connector(&self, ppm: Option<&ResolvedTunnelConfig>) -> PpmConnectorRoutes {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let routes = ppm_connector_routes(&g.config, ppm, g.worker_port);
        g.ppm_routes = Some(routes.clone());
        routes
    }

    /// Called by PPM's `spawn_tunnel_loop` once PPM's connector is ready.
    pub fn note_ppm_connector_ready(&self, sup: &Supervisor, pid: u32, mode: TunnelMode) {
        let (is_shared_ppm, share_host) = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                matches!(g.plan, ShareHostPlan::SharedPpm { .. }),
                g.ppm_routes.as_ref().and_then(|r| r.share.clone()),
            )
        };
        if !is_shared_ppm {
            return;
        }
        if mode == TunnelMode::Named {
            if let Some(rule) = share_host {
                sup.update_status_fields(&[
                    ("shareHostUrl", json!(format!("https://{}", rule.hostname))),
                    ("shareHostTunnelPid", json!(pid)),
                    ("shareHostWarning", Value::Null),
                ]);
                return;
            }
        }
        sup.update_status_fields(&[
            ("shareHostUrl", Value::Null),
            ("shareHostTunnelPid", Value::Null),
            ("shareHostWarning", json!(SHARED_PPM_TEMPORARY_WARNING)),
        ]);
    }

    /// Boot: stop any leftover worker from the previous supervisor, read `share_host` fresh,
    /// and reconcile (before PPM's fresh tunnel spawns so `worker_port` is known in `shared` mode).
    pub async fn init_on_startup(
        self: &Arc<Self>,
        sup: &Arc<Supervisor>,
        previous_worker_pid: Option<u32>,
        opts: ReconcileOptions,
    ) {
        kill_leftover_worker(sup, previous_worker_pid);
        let cfg = match read_share_host_config_fresh(
            &sup.home,
            sup.opts.profile.as_deref(),
            sup.opts.minimal,
        ) {
            Ok(c) => c,
            Err(e) => {
                sup.log(
                    "ERROR",
                    &format!("[share-host] Share host settings unreadable \u{2014} leaving it off: {e}"),
                );
                resolve_share_host_config(None)
            }
        };
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.stopping = false;
            g.config = cfg;
        }
        self.reconcile(sup.clone(), opts).await;
    }

    /// `reshare`: re-read `share_host` row alone (never PPM's `tunnel` row) and reconcile.
    pub fn reload(self: &Arc<Self>, sup: Arc<Supervisor>) {
        match read_share_host_config_fresh(
            &sup.home,
            sup.opts.profile.as_deref(),
            sup.opts.minimal,
        ) {
            Ok(cfg) => {
                let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                g.config = cfg;
            }
            Err(e) => {
                sup.log(
                    "ERROR",
                    &format!("[share-host] Share host settings unreadable \u{2014} keeping the last ones: {e}"),
                );
            }
        }
        let this = self.clone();
        tokio::spawn(async move {
            this.reconcile(sup, ReconcileOptions { ppm_restarting: false })
                .await;
        });
    }

    /// Reconcile worker, connector, and PPM connector routes against current settings (serialized).
    pub async fn reconcile(self: &Arc<Self>, sup: Arc<Supervisor>, opts: ReconcileOptions) {
        let _guard = self.reconcile_lock.lock().await;
        let (stopping, share_cfg) = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (g.stopping, g.config.clone())
        };
        if stopping || sup.is_hard_shutdown() {
            return;
        }

        let (ppm_cfg, ppm_link_on) = sup.tunnel.current_config_and_link_on();
        let next = plan_share_host(&share_cfg, ppm_cfg.as_ref(), ppm_link_on);
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.plan = next.clone();
        }

        match &next {
            ShareHostPlan::Off | ShareHostPlan::Unavailable { .. } => {
                self.connector.stop();
                self.stop_worker();
                let (mode_val, warn_val) = match &next {
                    ShareHostPlan::Off => (Value::Null, Value::Null),
                    ShareHostPlan::Unavailable { reason } => {
                        (json!(share_cfg.mode), json!(reason))
                    }
                    _ => unreachable!(),
                };
                sup.update_status_fields(&[
                    ("shareHostMode", mode_val),
                    ("shareHostPid", Value::Null),
                    ("shareHostPort", Value::Null),
                    ("shareHostUrl", Value::Null),
                    ("shareHostTunnelPid", Value::Null),
                    ("shareHostWarning", warn_val),
                ]);
                self.sync_ppm_connector(&sup, ppm_cfg.as_ref(), ppm_link_on, opts);
                return;
            }
            _ => {}
        }

        sup.update_status_fields(&[("shareHostMode", json!(share_cfg.mode))]);
        let Some(port) = self.ensure_worker(&sup).await else {
            sup.update_status_fields(&[
                ("shareHostUrl", Value::Null),
                ("shareHostTunnelPid", Value::Null),
                ("shareHostWarning", json!(SHARE_HOST_WORKER_START_WARNING)),
            ]);
            self.sync_ppm_connector(&sup, ppm_cfg.as_ref(), ppm_link_on, opts);
            return;
        };

        match next {
            ShareHostPlan::Quick => match share_quick_args(&sup.home, port) {
                Ok(args) => self.run_own_connector(
                    sup.clone(),
                    ConnectorPlan {
                        label: "quick".into(),
                        args,
                        url: None,
                    },
                ),
                Err(e) => sup.log("ERROR", &format!("[share-host] quick args failed: {e}")),
            },
            ShareHostPlan::Named { hostname, token } => {
                match share_named_args(&sup.home, &token, port) {
                    Ok(args) => self.run_own_connector(
                        sup.clone(),
                        ConnectorPlan {
                            label: format!("named {hostname}"),
                            args,
                            url: Some(format!("https://{hostname}")),
                        },
                    ),
                    Err(e) => sup.log("ERROR", &format!("[share-host] named args failed: {e}")),
                }
            }
            ShareHostPlan::SharedOwn { hostname, token } => {
                let rule = IngressRule {
                    hostname: hostname.clone(),
                    port,
                };
                match shared_own_args(&sup.home, &token, &rule) {
                    Ok(args) => self.run_own_connector(
                        sup.clone(),
                        ConnectorPlan {
                            label: format!("shared {hostname}"),
                            args,
                            url: Some(format!("https://{hostname}")),
                        },
                    ),
                    Err(e) => sup.log("ERROR", &format!("[share-host] shared-own args failed: {e}")),
                }
            }
            ShareHostPlan::SharedPpm { .. } => {
                self.connector.stop();
                let need_clear = {
                    let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let cur = g.ppm_routes.clone().unwrap_or_default();
                    let desired = ppm_connector_routes(&g.config, ppm_cfg.as_ref(), Some(port));
                    cur != desired
                };
                if need_clear {
                    sup.update_status_fields(&[
                        ("shareHostUrl", Value::Null),
                        ("shareHostTunnelPid", Value::Null),
                        ("shareHostWarning", Value::Null),
                    ]);
                }
            }
            ShareHostPlan::Off | ShareHostPlan::Unavailable { .. } => unreachable!(),
        }

        self.sync_ppm_connector(&sup, ppm_cfg.as_ref(), ppm_link_on, opts);
    }

    fn run_own_connector(&self, sup: Arc<Supervisor>, next: ConnectorPlan) {
        if self.connector.current_plan().as_ref() == Some(&next) {
            return;
        }
        sup.update_status_fields(&[
            (
                "shareHostUrl",
                match &next.url {
                    Some(u) => json!(u),
                    None => Value::Null,
                },
            ),
            ("shareHostTunnelPid", Value::Null),
            ("shareHostWarning", Value::Null),
        ]);
        self.connector.start(sup, next);
    }

    fn sync_ppm_connector(
        &self,
        sup: &Arc<Supervisor>,
        ppm_cfg: Option<&ResolvedTunnelConfig>,
        ppm_link_on: bool,
        opts: ReconcileOptions,
    ) {
        if !ppm_link_on || opts.ppm_restarting {
            return;
        }
        let changed = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let cur = g.ppm_routes.clone().unwrap_or_default();
            let desired = ppm_connector_routes(&g.config, ppm_cfg, g.worker_port);
            cur != desired
        };
        if changed {
            sup.tunnel
                .restart_tunnel(sup.clone(), sup.current_public_port());
        }
    }

    async fn ensure_worker(self: &Arc<Self>, sup: &Arc<Supervisor>) -> Option<u16> {
        let preferred_port = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.stopping {
                return None;
            }
            if let (Some(pid), Some(port)) = (g.worker_pid, g.worker_port) {
                if super::is_pid_running(pid) {
                    return Some(port);
                }
            }
            g.worker_port.unwrap_or(0)
        };

        let port_file = share_host_port_file(&sup.home);
        let _ = fs::remove_file(&port_file);

        let log_out = match OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_file(&sup.home))
        {
            Ok(f) => f,
            Err(e) => {
                self.retry_worker_later(sup, &format!("Share host worker log open failed: {e}"));
                return None;
            }
        };
        let log_err = match log_out.try_clone() {
            Ok(f) => f,
            Err(e) => {
                self.retry_worker_later(sup, &format!("Share host worker log clone failed: {e}"));
                return None;
            }
        };

        let mut cmd = Command::new(&sup.exe_path);
        cmd.args(["__share_host__", &preferred_port.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err))
            .env(STDIO_IS_LOG_ENV, "1");
        strip_notify_socket_tokio(&mut cmd);
        configure_windowless(&mut cmd);

        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.worker_started_at_ms = now_ms();
        }

        let spawn_res = {
            let _gate = sup.probe_spawn_gate.lock().await;
            cmd.spawn()
        };
        let mut child = match spawn_res {
            Ok(c) => c,
            Err(e) => {
                self.retry_worker_later(sup, &format!("Share host worker could not be started: {e}"));
                return None;
            }
        };
        let pid = child.id().unwrap_or(0);

        let published = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.stopping || sup.is_hard_shutdown() {
                false
            } else {
                g.worker_pid = (pid > 0).then_some(pid);
                true
            }
        };
        if !published {
            let _ = child.start_kill();
            if pid > 0 {
                send_sigterm(pid);
            }
            let _ = child.wait().await;
            return None;
        }

        sup.update_status_fields(&[("shareHostPid", json!(pid))]);

        // Wait for `.share-host-port` while checking early exit.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(PORT_WAIT_MS);
        let mut bound_port: Option<u16> = None;
        while tokio::time::Instant::now() < deadline {
            if let Ok(raw) = fs::read_to_string(&port_file) {
                if let Ok(p) = raw.trim().parse::<u16>() {
                    if p > 0 {
                        bound_port = Some(p);
                        break;
                    }
                }
            }
            if matches!(child.try_wait(), Ok(Some(_))) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let Some(port) = bound_port else {
            sup.log(
                "ERROR",
                &format!(
                    "[share-host] Share host worker (PID {pid}) did not report a port within {PORT_WAIT_MS} ms"
                ),
            );
            let _ = child.start_kill();
            if pid > 0 {
                send_sigterm(pid);
            }
            let _ = child.wait().await;
            {
                let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if g.worker_pid == Some(pid) {
                    g.worker_pid = None;
                }
            }
            self.retry_worker_later(sup, &format!("Share host worker (PID {pid}) failed to report port"));
            return None;
        };

        let prev_port = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let prev = g.worker_port;
            g.worker_port = Some(port);
            prev
        };
        if let Some(old) = prev_port {
            if old != port {
                sup.log(
                    "WARN",
                    &format!("[share-host] Share host worker moved from port {old} to {port}"),
                );
            }
        }
        sup.update_status_fields(&[("shareHostPort", json!(port))]);
        sup.log(
            "INFO",
            &format!("[share-host] Share host worker started on 127.0.0.1:{port} (PID {pid})"),
        );

        // Monitor worker exit asynchronously and trigger backoff restart if unexpectedly gone.
        let this = self.clone();
        let sup_watch = sup.clone();
        tokio::spawn(async move {
            let code = child
                .wait()
                .await
                .ok()
                .and_then(|s| s.code())
                .map(|c| c.to_string())
                .unwrap_or_else(|| "null".into());
            let should_retry = {
                let mut g = this.inner.lock().unwrap_or_else(|e| e.into_inner());
                if g.worker_pid != Some(pid) {
                    return;
                }
                g.worker_pid = None;
                !g.stopping && !matches!(g.plan, ShareHostPlan::Off | ShareHostPlan::Unavailable { .. })
            };
            if should_retry {
                sup_watch.update_status_fields(&[("shareHostPid", Value::Null)]);
                this.retry_worker_later(
                    &sup_watch,
                    &format!("Share host worker exited (code {code})"),
                );
            }
        });

        Some(port)
    }

    fn retry_worker_later(self: &Arc<Self>, sup: &Arc<Supervisor>, why: &str) {
        let delay_ms = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.stopping {
                return;
            }
            g.worker_deaths = if now_ms() - g.worker_started_at_ms > WORKER_STABLE_MS {
                1
            } else {
                g.worker_deaths.saturating_add(1)
            };
            let shift = g.worker_deaths.saturating_sub(1).min(6);
            (500u64 << shift).min(30_000)
        };
        sup.log(
            "WARN",
            &format!("[share-host] {why} \u{2014} starting it again in {delay_ms} ms"),
        );
        let this = self.clone();
        let sup_retry = sup.clone();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            this.reconcile(sup_retry, ReconcileOptions { ppm_restarting: false })
                .await;
        });
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = g.worker_retry_abort.replace(handle.abort_handle()) {
            prev.abort();
        }
        if g.stopping {
            if let Some(h) = g.worker_retry_abort.take() {
                h.abort();
            }
        }
    }

    fn stop_worker(&self) {
        let pid = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = g.worker_retry_abort.take() {
                h.abort();
            }
            g.worker_port = None;
            g.worker_pid.take()
        };
        if let Some(p) = pid {
            send_sigterm(p);
        }
    }

    /// Clean supervisor shutdown: stop retry timer, share connector, and share-host worker.
    pub fn shutdown(&self) {
        let pid = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.stopping = true;
            if let Some(h) = g.worker_retry_abort.take() {
                h.abort();
            }
            g.worker_port = None;
            g.worker_pid.take()
        };
        self.connector.stop();
        if let Some(p) = pid {
            send_sigterm(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::tunnel_service::resolve_tunnel_config;

    #[test]
    fn a_failed_connector_names_cloudflareds_last_lines_not_the_empty_config_notice() {
        // What the share connector's log held when a run failed: the empty-config ERR every run prints, then the
        // real reason.
        let log = "2026-12-12T15:29:02Z ERR Configuration file C:\\Users\\x\\.ppm\\cloudflared-quick.yml was empty\n\
                   2026-12-12T15:29:02Z INF Requesting new quick Tunnel on trycloudflare.com...\n\
                   2026-12-12T15:29:03Z ERR Error unmarshaling QuickTunnel response: error code: 1015\n\
                   2026-12-12T15:29:03Z ERR failed to request quick Tunnel\n";
        assert_eq!(
            connector_failure_tail(log),
            " \u{2014} INF Requesting new quick Tunnel on trycloudflare.com... | ERR Error unmarshaling QuickTunnel response: error code: 1015 | ERR failed to request quick Tunnel"
        );
        // A run that only printed the notice says nothing rather than blame it.
        assert_eq!(connector_failure_tail("2026-12-12T15:29:02Z ERR Configuration file x.yml was empty\n\n"), "");
        assert_eq!(connector_failure_tail(""), "");
        // A line without cloudflared's timestamp is kept as it is.
        assert_eq!(connector_failure_tail("panic: boom\n"), " \u{2014} panic: boom");
    }

    #[test]
    fn only_a_second_failure_in_a_row_is_a_warning() {
        assert_eq!(connector_failure_level(1), "INFO");
        assert_eq!(connector_failure_level(2), "WARN");
        assert_eq!(connector_failure_level(7), "WARN");
    }

    #[test]
    fn plan_share_host_and_ppm_connector_routes_match_ts_invariants() {
        let named_ppm = resolve_tunnel_config(Some(&json!({
            "enabled": true,
            "mode": "named",
            "namedTunnelToken": "ppm-tok",
            "namedTunnelHostname": "ppm.example.com",
            "zoneID": "a".repeat(32),
            "accountID": "b".repeat(32),
        })));
        let quick_ppm = resolve_tunnel_config(None);

        // Disabled share host -> Off
        let off = resolve_share_host_config(None);
        assert_eq!(plan_share_host(&off, Some(&named_ppm), true), ShareHostPlan::Off);

        // Quick enabled
        let q = resolve_share_host_config(Some(&json!({"enabled": true, "mode": "quick"})));
        assert_eq!(plan_share_host(&q, Some(&named_ppm), true), ShareHostPlan::Quick);

        // Named enabled
        let n = resolve_share_host_config(Some(&json!({
            "enabled": true,
            "mode": "named",
            "hostname": "share.example.com",
            "token": "share-tok",
            "zoneID": "a".repeat(32),
            "accountID": "b".repeat(32),
        })));
        assert_eq!(
            plan_share_host(&n, Some(&named_ppm), true),
            ShareHostPlan::Named {
                hostname: "share.example.com".into(),
                token: "share-tok".into(),
            }
        );

        // Shared mode: PPM link on -> SharedPpm; PPM link off -> SharedOwn; PPM quick -> Unavailable
        let sh = resolve_share_host_config(Some(&json!({
            "enabled": true,
            "mode": "shared",
            "hostname": "share.example.com",
        })));
        assert_eq!(
            plan_share_host(&sh, Some(&named_ppm), true),
            ShareHostPlan::SharedPpm {
                hostname: "share.example.com".into()
            }
        );
        assert_eq!(
            plan_share_host(&sh, Some(&named_ppm), false),
            ShareHostPlan::SharedOwn {
                hostname: "share.example.com".into(),
                token: "ppm-tok".into(),
            }
        );
        assert_eq!(
            plan_share_host(&sh, Some(&quick_ppm), true),
            ShareHostPlan::Unavailable {
                reason: SHARED_NEEDS_NAMED_PPM.into()
            }
        );

        // Critical invariant (CLAUDE.md gotcha #2): once a review hostname was set up, switching it
        // off still keeps `by_hostname = true` (with `share = None`) so PPM's named connector
        // answers the review hostname with 404 instead of exposing PPM via `--url`.
        let sh_off_after_setup = resolve_share_host_config(Some(&json!({
            "enabled": false,
            "mode": "shared",
            "hostname": "share.example.com",
        })));
        assert!(sh_off_after_setup.domain_set_up);
        let r_off = ppm_connector_routes(&sh_off_after_setup, Some(&named_ppm), Some(4567));
        assert!(r_off.by_hostname);
        assert_eq!(r_off.share, None);

        // Shared active with worker port -> carries share rule
        let r_on = ppm_connector_routes(&sh, Some(&named_ppm), Some(4567));
        assert!(r_on.by_hostname);
        assert_eq!(
            r_on.share,
            Some(IngressRule {
                hostname: "share.example.com".into(),
                port: 4567,
            })
        );
    }

    #[test]
    fn ingress_yaml_and_private_argv_builders_keep_tokens_off_argv() {
        let dir = tempfile::tempdir().unwrap();
        let yaml = ingress_config_yaml(&[
            IngressRule {
                hostname: "share.example.com".into(),
                port: 4100,
            },
            IngressRule {
                hostname: "ppm.example.com".into(),
                port: 8080,
            },
        ])
        .unwrap();
        assert_eq!(
            yaml,
            "no-autoupdate: true\ningress:\n  - hostname: share.example.com\n    service: http://127.0.0.1:4100\n  - hostname: ppm.example.com\n    service: http://127.0.0.1:8080\n  - service: http_status:404\n"
        );
        assert!(ingress_config_yaml(&[IngressRule {
            hostname: "bad host!".into(),
            port: 8080
        }])
        .is_err());

        let args = ppm_ingress_run_args(
            dir.path(),
            "ppm-secret-tok",
            &[IngressRule {
                hostname: "ppm.example.com".into(),
                port: 8080,
            }],
        )
        .unwrap();
        assert!(!args.iter().any(|a| a.contains("ppm-secret-tok")));
        assert_eq!(args[2], "tunnel");
        assert_eq!(args[3], "run");
        assert_eq!(args[4], "--token-file");
        assert_eq!(
            fs::read_to_string(&args[5]).unwrap(),
            "ppm-secret-tok"
        );
        assert!(fs::read_to_string(&args[1])
            .unwrap()
            .contains("http_status:404"));

        let s_args = share_named_args(dir.path(), "share-secret-tok", 4200).unwrap();
        assert!(!s_args.iter().any(|a| a.contains("share-secret-tok")));
        assert_eq!(fs::read_to_string(&s_args[5]).unwrap(), "share-secret-tok");
        assert_eq!(s_args[7], "http://127.0.0.1:4200");
    }

    #[test]
    fn read_share_host_config_fresh_respects_profile_minimal_and_eacces() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!read_share_host_config_fresh(dir.path(), None, false)
            .unwrap()
            .enabled);

        // Default enabled, dev disabled -> dev reads ppm.dev.db
        let def_db = rusqlite::Connection::open(dir.path().join("ppm-rs.db")).unwrap();
        def_db
            .execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)", [])
            .unwrap();
        def_db
            .execute(
                "INSERT INTO settings (key, value) VALUES ('share_host', '{\"enabled\":true,\"mode\":\"quick\"}')",
                [],
            )
            .unwrap();
        drop(def_db);

        let dev_db = rusqlite::Connection::open(dir.path().join("ppm.dev.db")).unwrap();
        dev_db
            .execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)", [])
            .unwrap();
        dev_db
            .execute(
                "INSERT INTO settings (key, value) VALUES ('share_host', '{\"enabled\":false,\"mode\":\"quick\"}')",
                [],
            )
            .unwrap();
        drop(dev_db);

        assert!(read_share_host_config_fresh(dir.path(), None, false).unwrap().enabled);
        assert!(!read_share_host_config_fresh(dir.path(), Some("dev"), false).unwrap().enabled);
        // Minimal mode always disabled even when DB says enabled=true
        assert!(!read_share_host_config_fresh(dir.path(), None, true).unwrap().enabled);

        // Permission error on directory stat -> Err (fail closed)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = tempfile::tempdir().unwrap();
            let sub = locked.path().join("restricted");
            fs::create_dir(&sub).unwrap();
            let sub_db = sub.join("ppm-rs.db");
            let sc = rusqlite::Connection::open(&sub_db).unwrap();
            sc.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)", [])
                .unwrap();
            drop(sc);
            fs::set_permissions(&sub, fs::Permissions::from_mode(0o000)).unwrap();
            let res = read_share_host_config_fresh(&sub, None, false);
            fs::set_permissions(&sub, fs::Permissions::from_mode(0o700)).unwrap();
            if rustix::process::geteuid().as_raw() != 0 {
                assert!(res.is_err(), "EACCES stat must return Err, got {res:?}");
            }
        }
    }
}
