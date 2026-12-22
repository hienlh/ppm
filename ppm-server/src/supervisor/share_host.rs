//! Share host supervision: config/plan, ingress YAML & cloudflared argv, share-host connector
//! lifecycle, worker supervision, `reshare` live reload, and shared-mode coordination with PPM's
//! own named tunnel (`b22b8718:src/services/share-host/share-host-{config,args,connector,supervision}.ts`).

use crate::{
    network::{
        cloudflared::{ensure_cloudflared, quick_tunnel_args_to},
        named_tunnel_core::write_named_tunnel_token,
        share_host::{resolve_share_host_config, ResolvedShareHostConfig},
        share_host_serve::TARGET_PORT_ENV,
        supervisor_state::parse_positive_pid,
        tunnel_service::ResolvedTunnelConfig,
    },
    platform,
};
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    process::Command,
    sync::{oneshot, watch},
};

use super::{
    configure_windowless,
    sd_notify::strip_notify_socket_tokio,
    share_host_gateway::share_host_port_file,
    start_reason::now_ms,
    state::log_file,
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
/// How long a stopped child gets to exit before it is killed.
const CHILD_EXIT_GRACE: Duration = Duration::from_secs(2);

// ─── The process that keeps the share host running ───────────────────────────

/// What the share host needs from the process that runs it: the supervisor, or a server started without one
/// (`network::share_host_serve`).
pub trait ShareHostOwner: Send + Sync + 'static {
    fn home(&self) -> &Path;
    fn profile(&self) -> Option<&str>;
    fn minimal(&self) -> bool;
    fn exe(&self) -> &Path;
    /// Held around every spawn, so that a spawn and recording its pid are one step to whoever stops the share host
    /// (and, in the supervisor, so that a port probe's socket is never inherited).
    fn spawn_gate(&self) -> &tokio::sync::Mutex<()>;
    fn log(&self, level: &str, msg: &str);
    /// Publishes `shareHost*` status fields.
    fn publish(&self, pairs: &[(&str, Value)]);
    fn is_stopping(&self) -> bool;
    /// PPM's own tunnel settings, and whether PPM's public link runs. `Err` when they cannot be read and never were.
    fn ppm_tunnel(&self) -> Result<(Option<ResolvedTunnelConfig>, bool), String>;
    /// Starts PPM's own connector again with the routes it must carry now.
    fn restart_ppm_connector(self: Arc<Self>);
    /// The loopback port the worker forwards to; `None` leaves it to `.server-port`.
    fn worker_target_port(&self) -> Option<u16> {
        None
    }
}

impl ShareHostOwner for Supervisor {
    fn home(&self) -> &Path {
        &self.home
    }
    fn profile(&self) -> Option<&str> {
        self.opts.profile.as_deref()
    }
    fn minimal(&self) -> bool {
        self.opts.minimal
    }
    fn exe(&self) -> &Path {
        &self.exe_path
    }
    fn spawn_gate(&self) -> &tokio::sync::Mutex<()> {
        &self.probe_spawn_gate
    }
    fn log(&self, level: &str, msg: &str) {
        Supervisor::log(self, level, msg);
    }
    fn publish(&self, pairs: &[(&str, Value)]) {
        self.update_status_fields(pairs);
    }
    fn is_stopping(&self) -> bool {
        self.is_hard_shutdown()
    }
    fn ppm_tunnel(&self) -> Result<(Option<ResolvedTunnelConfig>, bool), String> {
        Ok(self.tunnel.current_config_and_link_on())
    }
    fn restart_ppm_connector(self: Arc<Self>) {
        let port = self.current_public_port();
        self.tunnel.clone().restart_tunnel(self, port);
    }
}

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

/// One connector run. Two plans are the same run only when everything cloudflared reads is the same: a `shared` run
/// takes the worker's port and the tunnel token from files, so its argv alone does not change with them.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ConnectorPlan {
    label: String,
    args: Vec<String>,
    url: Option<String>,
    worker_port: u16,
    /// Its SHA-256, so the token itself is in no `{:?}`.
    token_sha256: Option<[u8; 32]>,
}

fn token_sha256(token: &str) -> Option<[u8; 32]> {
    Some(Sha256::digest(token.as_bytes()).into())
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

/// Children spawned here and not reaped yet. A pid leaves the list only after its own `wait()` returned, so until then
/// it cannot name another process and killing it is safe.
#[derive(Default)]
struct Children(Mutex<Vec<u32>>);

impl Children {
    fn list(&self) -> std::sync::MutexGuard<'_, Vec<u32>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add(&self, pid: u32) {
        self.list().push(pid);
    }

    fn remove(&self, pid: u32) {
        self.list().retain(|&p| p != pid);
    }

    fn kill(&self) {
        for pid in self.list().iter() {
            if let Some(pid_t) = parse_positive_pid(&json!(pid)) {
                let _ = platform::kill_pid(pid_t);
            }
        }
    }

    async fn empty_within(&self, wait: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if self.list().is_empty() {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits for children already told to stop; kills what is left after `CHILD_EXIT_GRACE`. False when one is still
    /// there even then.
    async fn gone(&self) -> bool {
        if self.empty_within(CHILD_EXIT_GRACE).await {
            return true;
        }
        self.kill();
        self.empty_within(CHILD_EXIT_GRACE).await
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
    children: Children,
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
            children: Children::default(),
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

    fn start(self: &Arc<Self>, sup: Arc<dyn ShareHostOwner>, plan: ConnectorPlan) {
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

    async fn run_loop(self: Arc<Self>, sup: Arc<dyn ShareHostOwner>, generation: u64, plan: ConnectorPlan) {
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

        while self.live(generation) && !sup.is_stopping() {
            let started_at = now_ms();
            let reason = self
                .run_once(sup.as_ref(), generation, &plan, ready_timeout_ms)
                .await;
            if !self.live(generation) || sup.is_stopping() {
                return;
            }
            // onDown: quick URL disappears with its process; named URL stays pinned.
            if plan.url.is_none() {
                sup.publish(&[("shareHostUrl", Value::Null)]);
            }
            sup.publish(&[
                ("shareHostTunnelPid", Value::Null),
                ("shareHostWarning", json!(SHARE_HOST_DOWN_WARNING)),
            ]);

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
        sup: &dyn ShareHostOwner,
        generation: u64,
        plan: &ConnectorPlan,
        ready_timeout_ms: u64,
    ) -> String {
        let bin = match ensure_cloudflared(sup.home()).await {
            Ok(b) => b,
            Err(e) => return format!("could not get cloudflared ({e})"),
        };
        // Cloudflare spreads a tunnel's requests over all its connectors, so the one before this must be gone first.
        if !self.children.gone().await {
            return "is waiting for the one before it to exit".into();
        }
        if !self.live(generation) {
            return "stopped".into();
        }
        let log_path = share_connector_log_path(sup.home());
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

        let (mut child, child_pid, published) = {
            let _gate = sup.spawn_gate().lock().await;
            if !self.live(generation) || sup.is_stopping() {
                return "stopped".into();
            }
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => return format!("failed to start ({e})"),
            };
            let child_pid = child.id().unwrap_or(0);
            self.children.add(child_pid);
            let published = {
                let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let current = g.generation == generation;
                if current {
                    g.active_pid = (child_pid > 0).then_some(child_pid);
                }
                current
            };
            if !published {
                let _ = child.start_kill();
            }
            (child, child_pid, published)
        };
        if !published {
            self.reap(&mut child, child_pid).await;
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
                    sup.publish(&[
                        ("shareHostUrl", json!(url)),
                        ("shareHostTunnelPid", json!(child_pid)),
                        ("shareHostWarning", Value::Null),
                    ]);
                }
            }
            Err(e) => {
                let _ = child.start_kill();
                self.reap(&mut child, child_pid).await;
                return format!(
                    "did not connect ({e}){}",
                    last_share_connector_error(&log_path, offset)
                );
            }
        }

        let code = self.reap(&mut child, child_pid).await;
        format!(
            "exited (code {code}){}",
            last_share_connector_error(&log_path, offset)
        )
    }

    /// Waits for the child to exit and forgets its pid.
    async fn reap(&self, child: &mut tokio::process::Child, child_pid: u32) -> String {
        let code = exit_code_text(child).await;
        self.children.remove(child_pid);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.active_pid == Some(child_pid) {
            g.active_pid = None;
        }
        code
    }
}

async fn exit_code_text(child: &mut tokio::process::Child) -> String {
    child
        .wait()
        .await
        .ok()
        .and_then(|s| s.code())
        .map(|c| c.to_string())
        .unwrap_or_else(|| "null".into())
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

fn kill_leftover_worker(sup: &dyn ShareHostOwner, previous_worker_pid: Option<u32>) {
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
    /// When the worker started, or when the first failure beside a worker that had run for long was counted.
    worker_deaths_from_ms: i64,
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
            worker_deaths_from_ms: 0,
            worker_deaths: 0,
            worker_retry_abort: None,
            ppm_routes: None,
        }
    }
}

pub struct ShareHostController {
    inner: Mutex<ShareHostInner>,
    connector: Arc<ShareConnector>,
    workers: Arc<Children>,
    reconcile_lock: tokio::sync::Mutex<()>,
    /// Held from reading the settings to storing them, so an older read never replaces a newer one.
    reload_lock: Mutex<()>,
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
            workers: Arc::new(Children::default()),
            reconcile_lock: tokio::sync::Mutex::new(()),
            reload_lock: Mutex::new(()),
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
        sup: Arc<dyn ShareHostOwner>,
        previous_worker_pid: Option<u32>,
        opts: ReconcileOptions,
    ) {
        kill_leftover_worker(sup.as_ref(), previous_worker_pid);
        let cfg = match read_share_host_config_fresh(sup.home(), sup.profile(), sup.minimal()) {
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
        self.reconcile(sup, opts).await;
    }

    /// `reshare`: re-read `share_host` row alone (never PPM's `tunnel` row) and reconcile.
    pub fn reload(self: &Arc<Self>, sup: Arc<dyn ShareHostOwner>) {
        let reading = self.reload_lock.lock().unwrap_or_else(|e| e.into_inner());
        match read_share_host_config_fresh(sup.home(), sup.profile(), sup.minimal()) {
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
        drop(reading);
        let this = self.clone();
        tokio::spawn(async move {
            this.reconcile(sup, ReconcileOptions { ppm_restarting: false })
                .await;
        });
    }

    /// Reconcile worker, connector, and PPM connector routes against current settings (serialized).
    pub async fn reconcile(self: &Arc<Self>, sup: Arc<dyn ShareHostOwner>, opts: ReconcileOptions) {
        let _guard = self.reconcile_lock.lock().await;
        let (stopping, share_cfg) = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (g.stopping, g.config.clone())
        };
        if stopping || sup.is_stopping() {
            return;
        }

        let (ppm_cfg, ppm_link_on) = match sup.ppm_tunnel() {
            Ok(v) => v,
            Err(e) => {
                self.retry_worker_later(&sup, &format!("PPM's tunnel settings unreadable: {e}"));
                return;
            }
        };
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
                sup.publish(&[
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

        sup.publish(&[("shareHostMode", json!(share_cfg.mode))]);
        let Some(port) = self.ensure_worker(&sup).await else {
            sup.publish(&[
                ("shareHostUrl", Value::Null),
                ("shareHostTunnelPid", Value::Null),
                ("shareHostWarning", json!(SHARE_HOST_WORKER_START_WARNING)),
            ]);
            self.sync_ppm_connector(&sup, ppm_cfg.as_ref(), ppm_link_on, opts);
            return;
        };

        let named_url = |hostname: &str| Some(format!("https://{hostname}"));
        let own = match next {
            ShareHostPlan::Quick => Some(("quick".to_owned(), None, None, share_quick_args(sup.home(), port))),
            ShareHostPlan::Named { hostname, token } => Some((
                format!("named {hostname}"),
                named_url(&hostname),
                token_sha256(&token),
                share_named_args(sup.home(), &token, port),
            )),
            ShareHostPlan::SharedOwn { hostname, token } => Some((
                format!("shared {hostname}"),
                named_url(&hostname),
                token_sha256(&token),
                shared_own_args(sup.home(), &token, &IngressRule { hostname, port }),
            )),
            ShareHostPlan::SharedPpm { .. } => {
                self.connector.stop();
                let need_clear = {
                    let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let cur = g.ppm_routes.clone().unwrap_or_default();
                    let desired = ppm_connector_routes(&g.config, ppm_cfg.as_ref(), Some(port));
                    cur != desired
                };
                if need_clear {
                    sup.publish(&[
                        ("shareHostUrl", Value::Null),
                        ("shareHostTunnelPid", Value::Null),
                        ("shareHostWarning", Value::Null),
                    ]);
                }
                None
            }
            ShareHostPlan::Off | ShareHostPlan::Unavailable { .. } => unreachable!(),
        };
        match own {
            Some((label, url, token_sha256, Ok(args))) => {
                self.run_own_connector(sup.clone(), ConnectorPlan { label, args, url, worker_port: port, token_sha256 });
            }
            Some((label, url, _, Err(e))) => self.own_connector_not_written(&sup, &label, url, port, &e),
            None => {}
        }

        self.sync_ppm_connector(&sup, ppm_cfg.as_ref(), ppm_link_on, opts);
    }

    /// The own connector's files could not be written (a full disk): tried again after the backoff. The connector that
    /// runs meanwhile stays only when nothing but its token is out of date. On another port than the worker's it would
    /// publish whatever program listens there now, and under another label an address the user has left.
    fn own_connector_not_written(
        self: &Arc<Self>,
        sup: &Arc<dyn ShareHostOwner>,
        label: &str,
        url: Option<String>,
        port: u16,
        error: &str,
    ) {
        if !self.connector.current_plan().is_some_and(|p| p.label == label && p.worker_port == port) {
            self.connector.stop();
            sup.publish(&[
                ("shareHostUrl", json!(url)),
                ("shareHostTunnelPid", Value::Null),
                ("shareHostWarning", json!(SHARE_HOST_DOWN_WARNING)),
            ]);
        }
        self.retry_worker_later(sup, &format!("Share host connector ({label}) could not be set up: {error}"));
    }

    fn run_own_connector(&self, sup: Arc<dyn ShareHostOwner>, next: ConnectorPlan) {
        if self.connector.current_plan().as_ref() == Some(&next) {
            return;
        }
        sup.publish(&[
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
        sup: &Arc<dyn ShareHostOwner>,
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
            sup.clone().restart_ppm_connector();
        }
    }

    async fn ensure_worker(self: &Arc<Self>, sup: &Arc<dyn ShareHostOwner>) -> Option<u16> {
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

        let port_file = share_host_port_file(sup.home());
        let _ = fs::remove_file(&port_file);

        let log_out = match OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_file(sup.home()))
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

        let mut cmd = Command::new(sup.exe());
        cmd.args(["__share_host__", &preferred_port.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err))
            .env(STDIO_IS_LOG_ENV, "1")
            .env_remove(TARGET_PORT_ENV);
        if let Some(target) = sup.worker_target_port() {
            cmd.env(TARGET_PORT_ENV, target.to_string());
        }
        strip_notify_socket_tokio(&mut cmd);
        configure_windowless(&mut cmd);

        let (pid, mut exited) = {
            let _gate = sup.spawn_gate().lock().await;
            {
                let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if g.stopping || sup.is_stopping() {
                    return None;
                }
                g.worker_deaths_from_ms = now_ms();
            }
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    self.retry_worker_later(sup, &format!("Share host worker could not be started: {e}"));
                    return None;
                }
            };
            let pid = child.id().unwrap_or(0);
            self.workers.add(pid);
            let published = {
                let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let run = !g.stopping && !sup.is_stopping();
                if run {
                    g.worker_pid = (pid > 0).then_some(pid);
                }
                run
            };
            if !published {
                let _ = child.start_kill();
            }
            // Its own task: this one may be aborted while it waits for the port, and the child must be reaped anyway.
            let (exit_tx, exited) = oneshot::channel::<String>();
            let workers = self.workers.clone();
            tokio::spawn(async move {
                let code = exit_code_text(&mut child).await;
                workers.remove(pid);
                let _ = exit_tx.send(code);
            });
            if !published {
                return None;
            }
            (pid, exited)
        };

        sup.publish(&[("shareHostPid", json!(pid))]);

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
            if !matches!(exited.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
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
            self.workers.kill();
            self.workers.empty_within(CHILD_EXIT_GRACE).await;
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
        sup.publish(&[("shareHostPort", json!(port))]);
        sup.log(
            "INFO",
            &format!("[share-host] Share host worker started on 127.0.0.1:{port} (PID {pid})"),
        );

        // Monitor worker exit asynchronously and trigger backoff restart if unexpectedly gone.
        let this = self.clone();
        let sup_watch = sup.clone();
        tokio::spawn(async move {
            let code = exited.await.unwrap_or_else(|_| "null".into());
            let should_retry = {
                let mut g = this.inner.lock().unwrap_or_else(|e| e.into_inner());
                if g.worker_pid != Some(pid) {
                    return;
                }
                g.worker_pid = None;
                !g.stopping && !matches!(g.plan, ShareHostPlan::Off | ShareHostPlan::Unavailable { .. })
            };
            if should_retry {
                sup_watch.publish(&[("shareHostPid", Value::Null)]);
                this.retry_worker_later(
                    &sup_watch,
                    &format!("Share host worker exited (code {code})"),
                );
            }
        });

        Some(port)
    }

    fn retry_worker_later(self: &Arc<Self>, sup: &Arc<dyn ShareHostOwner>, why: &str) {
        let delay_ms = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.stopping {
                return;
            }
            g.worker_deaths = if now_ms() - g.worker_deaths_from_ms > WORKER_STABLE_MS {
                // Failures beside a worker that lives on count from here, or each would be the first one and be tried
                // again in 500 ms. One that lasts starts over every five minutes, with a few quick tries.
                g.worker_deaths_from_ms = now_ms();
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
            // Its own task: only the wait may be aborted. A run cut short leaves a worker that nobody watches.
            tokio::spawn(async move {
                this.reconcile(sup_retry, ReconcileOptions { ppm_restarting: false })
                    .await;
            });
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

    /// `shutdown`, then waits until every child is gone. Taking the spawn gate once lets a spawn that was under way
    /// finish and see the stop; none starts after that.
    pub async fn shutdown_and_wait(&self, sup: &dyn ShareHostOwner) {
        self.shutdown();
        drop(sup.spawn_gate().lock().await);
        tokio::join!(self.connector.children.gone(), self.workers.gone());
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
    fn a_new_port_or_token_is_a_new_run_and_the_token_is_in_no_debug_text() {
        let plan = |port, token: &str| ConnectorPlan {
            label: "shared r.test".into(),
            args: vec!["tunnel".into(), "run".into()],
            url: Some("https://r.test".into()),
            worker_port: port,
            token_sha256: token_sha256(token),
        };
        assert_eq!(plan(4001, "secret-a"), plan(4001, "secret-a"));
        assert_ne!(plan(4001, "secret-a"), plan(4002, "secret-a"));
        assert_ne!(plan(4001, "secret-a"), plan(4001, "secret-b"));
        assert!(!format!("{:?}", plan(4001, "secret-a")).contains("secret"));
    }

    #[cfg(unix)]
    struct TestOwner {
        home: tempfile::TempDir,
        exe: PathBuf,
        gate: tokio::sync::Mutex<()>,
        stopping: std::sync::atomic::AtomicBool,
        token: Mutex<String>,
        status: Mutex<serde_json::Map<String, Value>>,
        /// Holds back the news of a dead worker until this many workers were started; 0 again once they were.
        hold_death_until: std::sync::atomic::AtomicUsize,
    }

    #[cfg(unix)]
    impl TestOwner {
        /// A folder whose cloudflared ignores SIGTERM and notes when another one still runs as it starts, and a worker
        /// that only reports the port in `port`, late when `slow` exists.
        fn new() -> Arc<Self> {
            let home = tempfile::tempdir().unwrap();
            let h = home.path().display();
            fs::create_dir(home.path().join("bin")).unwrap();
            for (file, body) in [
                (
                    "bin/cloudflared",
                    format!(
                        "trap '' TERM\nif [ -f {h}/last ] && kill -0 $(cat {h}/last) 2>/dev/null; then echo overlap >> {h}/events; fi\n\
                         echo $$ > {h}/last\necho start >> {h}/events\necho 'INF Registered tunnel connection https://old-quick.trycloudflare.com' >&2\n\
                         while :; do sleep 0.05; done\n"
                    ),
                ),
                (
                    "worker",
                    format!(
                        "echo worker >> {h}/events\nif [ -f {h}/slow ]; then sleep 0.4; fi\n\
                         cat {h}/port > {h}/.share-host-port\nexec sleep 60\n"
                    ),
                ),
            ] {
                crate::test_fake_script::write_fake_script(&home.path().join(file), &format!("#!/bin/sh\n{body}"));
            }
            fs::write(home.path().join("port"), "4001").unwrap();
            let owner = Self {
                exe: home.path().join("worker"),
                home,
                gate: Default::default(),
                stopping: Default::default(),
                token: Mutex::new("one".into()),
                status: Default::default(),
                hold_death_until: Default::default(),
            };
            owner.set_enabled(true);
            Arc::new(owner)
        }

        fn set_enabled(&self, on: bool) {
            self.set_share_host(json!({"enabled": on, "mode": "shared", "hostname": "review.example.test"}));
        }

        fn set_share_host(&self, value: Value) {
            let conn = rusqlite::Connection::open(self.home.path().join("ppm-rs.db")).unwrap();
            conn.execute("CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)", []).unwrap();
            conn.execute("INSERT OR REPLACE INTO settings VALUES ('share_host', ?1)", [value.to_string()]).unwrap();
        }

        fn events(&self, what: &str) -> usize {
            let all = fs::read_to_string(self.home.path().join("events")).unwrap_or_default();
            all.lines().filter(|l| *l == what).count()
        }

        fn status(&self, key: &str) -> Value {
            self.status.lock().unwrap().get(key).cloned().unwrap_or_default()
        }

        async fn until(&self, what: &str, ok: impl Fn() -> bool) {
            for _ in 0..600 {
                if ok() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("never {what}");
        }
    }

    #[cfg(unix)]
    impl ShareHostOwner for TestOwner {
        fn home(&self) -> &Path {
            self.home.path()
        }
        fn profile(&self) -> Option<&str> {
            None
        }
        fn minimal(&self) -> bool {
            false
        }
        fn exe(&self) -> &Path {
            &self.exe
        }
        fn spawn_gate(&self) -> &tokio::sync::Mutex<()> {
            &self.gate
        }
        fn log(&self, _level: &str, _msg: &str) {}
        fn publish(&self, pairs: &[(&str, Value)]) {
            let hold = self.hold_death_until.load(std::sync::atomic::Ordering::SeqCst);
            if hold > 0 && pairs == [("shareHostPid", Value::Null)] {
                // Hands tokio's timers to another thread meanwhile. Gives up after 3 s, so that no run hangs.
                tokio::task::block_in_place(|| {
                    for _ in 0..300 {
                        if self.events("worker") >= hold {
                            self.hold_death_until.store(0, std::sync::atomic::Ordering::SeqCst);
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                });
            }
            let mut status = self.status.lock().unwrap();
            for (k, v) in pairs {
                status.insert((*k).to_owned(), v.clone());
            }
        }
        fn is_stopping(&self) -> bool {
            self.stopping.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn ppm_tunnel(&self) -> Result<(Option<ResolvedTunnelConfig>, bool), String> {
            let cfg = resolve_tunnel_config(Some(&json!({
                "mode": "named", "namedTunnelToken": *self.token.lock().unwrap(), "namedTunnelHostname": "ppm.example.test",
                "zoneID": "a".repeat(32), "accountID": "b".repeat(32),
            })));
            Ok((Some(cfg), false))
        }
        fn restart_ppm_connector(self: Arc<Self>) {
            panic!("PPM's link is off");
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_new_token_and_off_then_on_never_run_two_connectors_even_when_one_ignores_sigterm() {
        let owner = TestOwner::new();
        let host = Arc::new(ShareHostController::new());
        host.init_on_startup(owner.clone(), None, ReconcileOptions::default()).await;
        owner.until("started", || owner.events("start") == 1).await;

        *owner.token.lock().unwrap() = "two".into();
        host.reload(owner.clone());
        owner.until("restarted for the new token", || owner.events("start") == 2).await;
        host.reload(owner.clone());

        owner.set_enabled(false);
        host.reload(owner.clone());
        owner.until("off", || owner.status.lock().unwrap()["shareHostMode"].is_null()).await;
        owner.set_enabled(true);
        host.reload(owner.clone());
        owner.until("on again", || owner.events("start") == 3).await;

        owner.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        host.shutdown_and_wait(owner.as_ref()).await;
        assert_eq!((owner.events("start"), owner.events("overlap")), (3, 0));
        assert!(host.connector.children.list().is_empty() && host.workers.list().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_shutdown_at_any_moment_of_a_start_leaves_no_child_behind() {
        for delay_ms in [0, 5, 20, 60, 90, 120, 200] {
            let owner = TestOwner::new();
            let host = Arc::new(ShareHostController::new());
            let boot = tokio::spawn({
                let (host, owner) = (host.clone(), owner.clone());
                async move { host.init_on_startup(owner, None, ReconcileOptions::default()).await }
            });
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            owner.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
            host.shutdown_and_wait(owner.as_ref()).await;
            let started = owner.events("start");
            boot.await.unwrap();
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert!(host.connector.children.list().is_empty() && host.workers.list().is_empty(), "after {delay_ms} ms");
            assert_eq!(owner.events("start"), started, "after {delay_ms} ms");
        }
    }

    /// A started host whose connector is ready, and `file` (a connector's config) replaced by a folder, so that writing
    /// it fails.
    #[cfg(unix)]
    async fn started_with_an_unwritable(file: &str, share_host: Value) -> (Arc<TestOwner>, Arc<ShareHostController>, PathBuf) {
        let owner = TestOwner::new();
        owner.set_share_host(share_host);
        let host = Arc::new(ShareHostController::new());
        host.init_on_startup(owner.clone(), None, ReconcileOptions::default()).await;
        owner.until("connected", || owner.status("shareHostTunnelPid").is_number()).await;
        let config = owner.home.path().join(file);
        let _ = fs::remove_file(&config);
        fs::create_dir(&config).unwrap();
        (owner, host, config)
    }

    #[cfg(unix)]
    async fn started_with_an_unwritable_ingress() -> (Arc<TestOwner>, Arc<ShareHostController>, PathBuf) {
        let shared = json!({"enabled": true, "mode": "shared", "hostname": "review.example.test"});
        started_with_an_unwritable("cloudflared-share-ingress.yml", shared).await
    }

    #[cfg(unix)]
    async fn stop(owner: &TestOwner, host: &ShareHostController) {
        owner.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        host.shutdown_and_wait(owner).await;
        assert!(host.connector.children.list().is_empty() && host.workers.list().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_worker_on_a_new_port_gets_a_connector_once_its_ingress_can_be_written() {
        let (owner, host, ingress) = started_with_an_unwritable_ingress().await;
        fs::write(owner.home.path().join("port"), "4002").unwrap();
        host.workers.kill();
        // The old port is free for any other program now: the connector may not go on publishing it.
        owner.until("told that it is down", || owner.status("shareHostWarning") == SHARE_HOST_DOWN_WARNING).await;
        assert!(owner.status("shareHostTunnelPid").is_null());
        assert_eq!((owner.events("worker"), owner.events("start")), (2, 1));

        fs::remove_dir(&ingress).unwrap();
        owner.until("connected again", || owner.status("shareHostTunnelPid").is_number()).await;
        assert!(fs::read_to_string(&ingress).unwrap().contains("http://127.0.0.1:4002\n"));
        assert!(owner.status("shareHostWarning").is_null());
        assert_eq!((owner.events("worker"), owner.events("start"), owner.events("overlap")), (2, 2, 0));
        stop(&owner, &host).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_connector_on_the_right_port_stays_until_its_new_token_can_be_written() {
        let (owner, host, ingress) = started_with_an_unwritable_ingress().await;
        let connector = owner.status("shareHostTunnelPid");
        *owner.token.lock().unwrap() = "two".into();
        host.reload(owner.clone());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!((owner.status("shareHostTunnelPid"), owner.status("shareHostWarning")), (connector.clone(), Value::Null));

        fs::remove_dir(&ingress).unwrap();
        owner.until("restarted for the new token", || owner.events("start") == 2).await;
        owner.until("connected", || owner.status("shareHostTunnelPid").is_number()).await;
        assert_ne!(owner.status("shareHostTunnelPid"), connector);
        assert_eq!(owner.events("worker"), 1);
        stop(&owner, &host).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_address_just_left_is_taken_down_even_when_the_new_one_cannot_be_written() {
        let quick = json!({"enabled": true, "mode": "quick"});
        let (owner, host, config) = started_with_an_unwritable("cloudflared-share.yml", quick).await;
        assert_eq!(owner.status("shareHostUrl"), "https://old-quick.trycloudflare.com");
        owner.set_share_host(json!({
            "enabled": true, "mode": "named", "hostname": "new.example.test", "token": "t",
            "zoneID": "a".repeat(32), "accountID": "b".repeat(32),
        }));
        host.reload(owner.clone());
        owner.until("told that it is down", || owner.status("shareHostWarning") == SHARE_HOST_DOWN_WARNING).await;
        assert!(host.connector.current_plan().is_none() && owner.status("shareHostTunnelPid").is_null());
        assert_eq!(owner.status("shareHostUrl"), "https://new.example.test");

        fs::remove_dir(&config).unwrap();
        owner.until("connected again", || owner.status("shareHostTunnelPid").is_number()).await;
        assert_eq!((owner.events("worker"), owner.events("start"), owner.events("overlap")), (1, 2, 0));
        stop(&owner, &host).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn retries_beside_a_long_lived_worker_slow_down() {
        let owner = TestOwner::new();
        let host = Arc::new(ShareHostController::new());
        let sup: Arc<dyn ShareHostOwner> = owner.clone();
        // `worker_deaths_from_ms` is 0 here: long ago.
        for deaths in 1..=3 {
            host.retry_worker_later(&sup, "test");
            assert_eq!(host.inner.lock().unwrap().worker_deaths, deaths);
        }
        stop(&owner, &host).await;
    }

    /// The worker of a running retry dies unseen when the retry is aborted before it watches that worker. It takes the
    /// news of the death before it to arrive while that retry already waits for the new worker's port.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_worker_started_by_a_retry_is_watched_although_the_death_before_it_is_handled_late() {
        let owner = TestOwner::new();
        let host = Arc::new(ShareHostController::new());
        host.init_on_startup(owner.clone(), None, ReconcileOptions::default()).await;
        host.workers.kill();
        owner.until("seen the first one die", || owner.status("shareHostPid").is_null()).await;
        // A change of the settings starts the second one before the retry does.
        host.reload(owner.clone());
        owner.until("started a second one", || owner.status("shareHostPid").is_number()).await;
        drop(host.reconcile_lock.lock().await);

        fs::write(owner.home.path().join("slow"), "").unwrap();
        owner.hold_death_until.store(3, std::sync::atomic::Ordering::SeqCst);
        host.workers.kill();
        owner.until("started a third one", || owner.events("worker") == 3).await;
        // Past the retry that the late news asked for (1 s).
        tokio::time::sleep(Duration::from_millis(1_600)).await;
        assert_eq!((owner.events("worker"), owner.hold_death_until.load(std::sync::atomic::Ordering::SeqCst)), (3, 0));
        host.workers.kill();
        owner.until("replaced the third one", || owner.events("worker") == 4).await;
        stop(&owner, &host).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_shutdown_around_a_retry_leaves_no_child_behind() {
        for delay_ms in [450, 495, 500, 505, 515, 540, 600] {
            let owner = TestOwner::new();
            let host = Arc::new(ShareHostController::new());
            host.init_on_startup(owner.clone(), None, ReconcileOptions::default()).await;
            host.workers.kill();
            owner.until("seen it die", || owner.status("shareHostPid").is_null()).await;
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            stop(&owner, &host).await;
            let started = (owner.events("worker"), owner.events("start"));
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert!(host.connector.children.list().is_empty() && host.workers.list().is_empty(), "after {delay_ms} ms");
            assert_eq!((owner.events("worker"), owner.events("start")), started, "after {delay_ms} ms");
        }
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
