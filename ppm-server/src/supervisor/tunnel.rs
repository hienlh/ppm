//! Supervisor-managed Cloudflare tunnel lifecycle (`b22b8718:src/services/supervisor.ts`,
//! `src/services/named-tunnel/named-tunnel-{runtime,retry,probe-state,readiness}.ts`,
//! `src/services/named-tunnel/network-ready.ts`).
//!
//! Owns:
//! - Fresh SQLite reads of `settings.tunnel` (`enabled` defaults to `true` when DB/row absent;
//!   fails closed to `false` when an existing DB cannot be read).
//! - Quick + named `cloudflared` spawn attempts, `--token-file` (0600, token never on argv),
//!   offset-anchored `cloudflared.log` readiness wait, and redacted stderr cause extraction.
//! - Startup adoption of a live `cloudflared` across upgrades/restarts, stale kill, orphan reap,
//!   and public-port continuity with the edge forwarder.
//! - Named → quick downgrade + bounded named retry ladder (`60s, 300s, 900s`) with Cloudflare
//!   reachability gate and offline deferrals.
//! - 30s health probe (quick zombie regeneration; named restart-once-then-warn with
//!   `public_hostname_is_ours` identity verification).
//! - `retunnel` live reload/toggle, resume-from-sleep regen throttle (`300s`), clean shutdown kill,
//!   and non-blocking Cloud URL sync.

use crate::{
    network::{
        cloud::{get_cloud_device, send_heartbeat},
        cloudflared::{ensure_cloudflared, quick_tunnel_args_to},
        named_tunnel_core::named_run_args,
        supervisor_state::parse_positive_pid,
        tunnel_registry::is_cloudflared_pid,
        tunnel_service::{resolve_tunnel_config, ResolvedTunnelConfig},
    },
    notifications::http,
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
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};

#[cfg(not(windows))]
use crate::network::cloudflared::cloudflared_path;
use super::{
    edge::resolve_target_port,
    is_pid_running,
    sd_notify::strip_notify_socket_tokio,
    start_reason::now_ms,
    state::{read_status, update_status, SupervisorState},
    Supervisor, STABLE_WINDOW_MS,
};
#[cfg(not(windows))]
use super::extract_exit_code_and_signal;
#[cfg(windows)]
use super::configure_detached;

// ─── Constants (exact TS b22b8718 parity) ────────────────────────────────────

pub const DEFAULT_TUNNEL_PROBE_INTERVAL_MS: u64 = 30_000;
pub const DEFAULT_TUNNEL_ZOMBIE_THRESHOLD: u32 = 10;
pub const DEFAULT_TUNNEL_EARLY_WARN_AT: u32 = 2;
pub const DEFAULT_TUNNEL_READINESS_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_TUNNEL_READINESS_POLL_MS: u64 = 200;
pub const DEFAULT_NETWORK_WAIT_MS: u64 = 60_000;
pub const DEFAULT_NETWORK_WAIT_INTERVAL_MS: u64 = 2_000;
pub const DEFAULT_NETWORK_PROBE_TIMEOUT_MS: u64 = 3_000;
pub const DEFAULT_NAMED_RETRY_DELAYS_MS: [u64; 3] = [60_000, 300_000, 900_000];
pub const MAX_NAMED_RETRY_DEFERRALS: usize = 10;
pub const DEFAULT_TUNNEL_REGEN_MIN_INTERVAL_MS: i64 = 300_000;

pub const DEFAULT_CF_PROBE_URL: &str = "https://api.cloudflare.com/client/v4/";
pub const NAMED_WARNING_CHECKING: &str = "checking the connection to your domain\u{2026}";
pub const NAMED_WARNING_UNREACHABLE: &str = "hostname unreachable \u{2014} check DNS/Cloudflare";
pub const NAMED_WARNING_DOWNGRADED: &str =
    "Named tunnel failed to start \u{2014} using a temporary quick URL";

// ─── Timing configuration (env-overridable for fast tests, TS defaults) ──────

#[derive(Clone, Debug)]
pub struct TunnelTimingConfig {
    pub probe_interval_ms: u64,
    pub zombie_threshold: u32,
    pub early_warn_at: u32,
    pub readiness_timeout_ms: u64,
    pub readiness_poll_ms: u64,
    pub network_wait_ms: u64,
    pub network_wait_interval_ms: u64,
    pub network_probe_timeout_ms: u64,
    pub named_retry_delays_ms: Vec<u64>,
    pub regen_min_interval_ms: i64,
    pub cf_probe_url: String,
    pub probe_base_url_override: Option<String>,
}

impl Default for TunnelTimingConfig {
    fn default() -> Self {
        Self {
            probe_interval_ms: DEFAULT_TUNNEL_PROBE_INTERVAL_MS,
            zombie_threshold: DEFAULT_TUNNEL_ZOMBIE_THRESHOLD,
            early_warn_at: DEFAULT_TUNNEL_EARLY_WARN_AT,
            readiness_timeout_ms: DEFAULT_TUNNEL_READINESS_TIMEOUT_MS,
            readiness_poll_ms: DEFAULT_TUNNEL_READINESS_POLL_MS,
            network_wait_ms: DEFAULT_NETWORK_WAIT_MS,
            network_wait_interval_ms: DEFAULT_NETWORK_WAIT_INTERVAL_MS,
            network_probe_timeout_ms: DEFAULT_NETWORK_PROBE_TIMEOUT_MS,
            named_retry_delays_ms: DEFAULT_NAMED_RETRY_DELAYS_MS.to_vec(),
            regen_min_interval_ms: DEFAULT_TUNNEL_REGEN_MIN_INTERVAL_MS,
            cf_probe_url: DEFAULT_CF_PROBE_URL.into(),
            probe_base_url_override: None,
        }
    }
}

impl TunnelTimingConfig {
    pub fn from_env() -> Self {
        let env_u64 = |k: &str, def: u64, allow_zero: bool| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|&n| allow_zero || n > 0)
                .unwrap_or(def)
        };
        let env_u32 = |k: &str, def: u32| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(def)
        };
        let named_retry_delays_ms = std::env::var("PPM_SUPERVISOR_NAMED_RETRY_DELAYS_MS")
            .ok()
            .map(|raw| {
                raw.split(',')
                    .filter_map(|s| s.trim().parse::<u64>().ok())
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_NAMED_RETRY_DELAYS_MS.to_vec());
        let cf_probe_url = std::env::var("PPM_SUPERVISOR_CF_PROBE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CF_PROBE_URL.into());
        let probe_base_url_override = std::env::var("PPM_SUPERVISOR_TUNNEL_PROBE_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());

        Self {
            probe_interval_ms: env_u64(
                "PPM_SUPERVISOR_TUNNEL_PROBE_INTERVAL_MS",
                DEFAULT_TUNNEL_PROBE_INTERVAL_MS,
                false,
            ),
            zombie_threshold: env_u32(
                "PPM_SUPERVISOR_TUNNEL_ZOMBIE_THRESHOLD",
                DEFAULT_TUNNEL_ZOMBIE_THRESHOLD,
            ),
            early_warn_at: env_u32(
                "PPM_SUPERVISOR_TUNNEL_EARLY_WARN_AT",
                DEFAULT_TUNNEL_EARLY_WARN_AT,
            ),
            readiness_timeout_ms: env_u64(
                "PPM_SUPERVISOR_TUNNEL_TIMEOUT_MS",
                DEFAULT_TUNNEL_READINESS_TIMEOUT_MS,
                false,
            ),
            readiness_poll_ms: env_u64(
                "PPM_SUPERVISOR_TUNNEL_POLL_MS",
                DEFAULT_TUNNEL_READINESS_POLL_MS,
                false,
            ),
            network_wait_ms: env_u64(
                "PPM_SUPERVISOR_NETWORK_WAIT_MS",
                DEFAULT_NETWORK_WAIT_MS,
                true,
            ),
            network_wait_interval_ms: env_u64(
                "PPM_SUPERVISOR_NETWORK_WAIT_INTERVAL_MS",
                DEFAULT_NETWORK_WAIT_INTERVAL_MS,
                false,
            ),
            network_probe_timeout_ms: env_u64(
                "PPM_SUPERVISOR_NETWORK_PROBE_TIMEOUT_MS",
                DEFAULT_NETWORK_PROBE_TIMEOUT_MS,
                false,
            ),
            named_retry_delays_ms,
            regen_min_interval_ms: env_u64(
                "PPM_SUPERVISOR_TUNNEL_REGEN_MIN_INTERVAL_MS",
                DEFAULT_TUNNEL_REGEN_MIN_INTERVAL_MS as u64,
                true,
            ) as i64,
            cf_probe_url,
            probe_base_url_override,
        }
    }
}

// ─── Pure types & decision helpers ───────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelMode {
    Quick,
    Named,
}

impl TunnelMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TunnelMode::Quick => "quick",
            TunnelMode::Named => "named",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "quick" => Some(TunnelMode::Quick),
            "named" => Some(TunnelMode::Named),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngressRule {
    pub hostname: String,
    pub port: u16,
}

/// Route descriptor for PPM's named connector (`share-host-supervision.ts:PpmConnectorRoutes`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PpmConnectorRoutes {
    pub by_hostname: bool,
    pub share: Option<IngressRule>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TunnelSpawnPlan {
    pub mode: TunnelMode,
    pub args: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadinessKind {
    QuickUrl,
    NamedReady,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UrlSource {
    Regex,
    Hostname,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TunnelAttempt {
    pub mode: TunnelMode,
    pub args: Vec<String>,
    pub readiness: ReadinessKind,
    pub url_from: UrlSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NamedProbeState {
    pub fail_count: u32,
    pub restart_attempted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamedProbeAction {
    Healthy,
    Watch { warn_early: bool },
    RestartOnce,
    WarnAndStop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NamedProbeDecision {
    pub action: NamedProbeAction,
    pub next_state: NamedProbeState,
}

pub fn cloudflared_log_path(home: &Path) -> PathBuf {
    home.join("cloudflared.log")
}

/// Resolve the supervisor's SQLite database file for the given profile:
/// - `None` (default) → `<home>/ppm-rs.db`
/// - `Some(profile)` (e.g. `"dev"`) → `<home>/ppm.<profile>.db` in a folder of ppm-rs's own (`PPM_RS_HOME`), and
///   `<home>/ppm-rs.<profile>.db` in PPM 0.27's folder, where `ppm.<profile>.db` is 0.27's (`storage::db_file_name_in`).
pub fn supervisor_db_path(home: &Path, profile: Option<&str>) -> Result<PathBuf, String> {
    supervisor_db_path_in(crate::storage::home_kind(), home, profile)
}

fn supervisor_db_path_in(kind: crate::storage::HomeKind, home: &Path, profile: Option<&str>) -> Result<PathBuf, String> {
    match profile.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(home.join("ppm-rs.db")),
        Some(p) => {
            if p.contains('/') || p.contains('\\') || p.contains("..") || p.contains('\0') {
                return Err(format!("invalid database profile: {p:?}"));
            }
            Ok(home.join(match kind {
                crate::storage::HomeKind::RsHome => format!("ppm.{p}.db"),
                crate::storage::HomeKind::TsHome => format!("ppm-rs.{p}.db"),
            }))
        }
    }
}

/// Fresh (non-cached) read of `settings.tunnel` from the supervisor's selected profile DB.
///
/// - Absent DB file (`ErrorKind::NotFound` via `symlink_metadata`), absent `settings` table, or
///   absent `tunnel` row → `Ok(resolve_tunnel_config(None))` (`enabled: true`, `mode: "quick"`),
///   matching TS `resolveTunnelConfig(getConfigValue("tunnel"))`.
/// - Metadata permission errors (`EACCES`), dangling symlinks, or existing DBs that cannot be
///   opened/queried → `Err(...)`, so startup logs an error and fails closed (`enabled: false`).
pub fn read_tunnel_config_fresh(
    home: &Path,
    profile: Option<&str>,
) -> Result<ResolvedTunnelConfig, String> {
    let db_path = supervisor_db_path(home, profile)?;
    match fs::symlink_metadata(&db_path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(resolve_tunnel_config(None));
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
        "SELECT value FROM settings WHERE key = 'tunnel'",
        [],
        |r| r.get::<_, String>(0),
    ) {
        Ok(raw) => {
            let val = serde_json::from_str::<Value>(&raw).ok();
            Ok(resolve_tunnel_config(val.as_ref()))
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(resolve_tunnel_config(None)),
        Err(rusqlite::Error::SqliteFailure(_, Some(ref msg))) if msg.contains("no such table") => {
            Ok(resolve_tunnel_config(None))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Pick the argv for the next tunnel spawn from a resolved config (`named-tunnel-runtime.ts`).
pub fn choose_tunnel_spawn(
    home: &Path,
    config: &ResolvedTunnelConfig,
    port: u16,
) -> Result<TunnelSpawnPlan, String> {
    if config.mode == "named" {
        if let Some(ref token) = config.token {
            return Ok(TunnelSpawnPlan {
                mode: TunnelMode::Named,
                args: named_run_args(home, token, port)?,
            });
        }
    }
    Ok(TunnelSpawnPlan {
        mode: TunnelMode::Quick,
        args: quick_tunnel_args_to(home, &format!("http://127.0.0.1:{port}"))?,
    })
}

/// Ordered attempt list: `[named, quick]` when named is configured, else `[quick]`.
/// When `routes.by_hostname` is set, the named attempt routes by ingress rules ending in 404
/// (`ppm_ingress_run_args`) instead of `--url`.
pub fn build_tunnel_attempts(
    home: &Path,
    config: &ResolvedTunnelConfig,
    port: u16,
    routes: &PpmConnectorRoutes,
) -> Result<Vec<TunnelAttempt>, String> {
    let plan = choose_tunnel_spawn(home, config, port)?;
    if plan.mode == TunnelMode::Quick {
        return Ok(vec![TunnelAttempt {
            mode: TunnelMode::Quick,
            args: plan.args,
            readiness: ReadinessKind::QuickUrl,
            url_from: UrlSource::Regex,
        }]);
    }
    let named_args = if routes.by_hostname {
        if let (Some(tok), Some(host)) = (config.token.as_deref(), config.hostname.as_deref()) {
            let mut rules = Vec::new();
            if let Some(ref share) = routes.share {
                rules.push(share.clone());
            }
            rules.push(IngressRule {
                hostname: host.to_owned(),
                port,
            });
            super::share_host::ppm_ingress_run_args(home, tok, &rules)?
        } else {
            plan.args
        }
    } else {
        plan.args
    };
    let quick_args = quick_tunnel_args_to(home, &format!("http://127.0.0.1:{port}"))?;
    Ok(vec![
        TunnelAttempt {
            mode: TunnelMode::Named,
            args: named_args,
            readiness: ReadinessKind::NamedReady,
            url_from: UrlSource::Hostname,
        },
        TunnelAttempt {
            mode: TunnelMode::Quick,
            args: quick_args,
            readiness: ReadinessKind::QuickUrl,
            url_from: UrlSource::Regex,
        },
    ])
}

/// Decide the `tunnelWarning` status patch on spawn success (`supervisor.ts:1270-1281`):
/// - `downgraded`: `Some(Some(NAMED_WARNING_DOWNGRADED))`
/// - `quick` (not downgraded): `Some(None)` (clears any stale named warning)
/// - `named` (not downgraded): `None` (leave untouched; only the health probe clears it)
pub fn tunnel_warning_patch_for_spawn_success(
    successful_mode: TunnelMode,
    downgraded: bool,
) -> Option<Option<&'static str>> {
    if downgraded {
        return Some(Some(NAMED_WARNING_DOWNGRADED));
    }
    if successful_mode == TunnelMode::Quick {
        return Some(None);
    }
    None
}

/// Delay before retry number `attempt` (0-based), or `None` once the schedule is exhausted.
pub fn next_named_retry_delay_ms(attempt: usize, delays: &[u64]) -> Option<u64> {
    delays.get(attempt).copied()
}

/// Identity check for a named hostname's `/api/health` (`named-tunnel-probe-state.ts`).
pub fn public_hostname_is_ours(public_id: Option<&str>, local_id: Option<&str>) -> bool {
    let Some(local) = local_id else {
        return true;
    };
    public_id == Some(local)
}

/// Pure state transition for the named-tunnel probe (`named-tunnel-probe-state.ts`).
pub fn decide_named_probe_action(
    healthy: bool,
    state: NamedProbeState,
    threshold: u32,
    early_warn_at: u32,
) -> NamedProbeDecision {
    if healthy {
        return NamedProbeDecision {
            action: NamedProbeAction::Healthy,
            next_state: NamedProbeState {
                fail_count: 0,
                restart_attempted: false,
            },
        };
    }
    let fail_count = state.fail_count.saturating_add(1);
    if fail_count < threshold {
        return NamedProbeDecision {
            action: NamedProbeAction::Watch {
                warn_early: fail_count == early_warn_at,
            },
            next_state: NamedProbeState {
                fail_count,
                restart_attempted: state.restart_attempted,
            },
        };
    }
    if !state.restart_attempted {
        return NamedProbeDecision {
            action: NamedProbeAction::RestartOnce,
            next_state: NamedProbeState {
                fail_count: 0,
                restart_attempted: true,
            },
        };
    }
    NamedProbeDecision {
        action: NamedProbeAction::WarnAndStop,
        next_state: NamedProbeState {
            fail_count: 0,
            restart_attempted: true,
        },
    }
}

/// Match a quick-tunnel URL (`https://(?!api\.)[a-z0-9-]+\.trycloudflare\.com`).
pub fn match_trycloudflare_url(text: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"https://[a-z0-9-]+\.trycloudflare\.com").unwrap());
    for m in re.find_iter(text) {
        if m.as_str() != "https://api.trycloudflare.com" {
            return Some(m.as_str().to_owned());
        }
    }
    None
}

/// Match named-tunnel readiness (`Registered tunnel connection`).
pub fn match_named_tunnel_ready(text: &str) -> Option<String> {
    if text.contains("Registered tunnel connection") {
        Some("Registered tunnel connection".into())
    } else {
        None
    }
}

pub fn match_readiness(kind: ReadinessKind, text: &str) -> Option<String> {
    match kind {
        ReadinessKind::QuickUrl => match_trycloudflare_url(text),
        ReadinessKind::NamedReady => match_named_tunnel_ready(text),
    }
}

/// Extract the last safe `ERR` line from `cloudflared.log` at/after `from_byte_offset`, preferring
/// lines with `error=`, excluding visitor request errors (`dest=|originService=|cfRay=`),
/// redacting URLs to `<url>`, suppressing lines that may contain credentials/tokens, capped at 240
/// characters (`supervisor.ts:1143-1154`).
pub fn last_cloudflared_error(log_path: &Path, from_byte_offset: u64) -> Option<String> {
    let bytes = fs::read(log_path).ok()?;
    let start = (from_byte_offset as usize).min(bytes.len());
    let text = String::from_utf8_lossy(&bytes[start..]);

    static VISITOR_RE: OnceLock<Regex> = OnceLock::new();
    static PREFIX_RE: OnceLock<Regex> = OnceLock::new();
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    static SECRET_WORD_RE: OnceLock<Regex> = OnceLock::new();
    static LONG_TOKEN_RE: OnceLock<Regex> = OnceLock::new();

    let visitor_re =
        VISITOR_RE.get_or_init(|| Regex::new(r"\b(?:dest|originService|cfRay)=").unwrap());
    let prefix_re = PREFIX_RE.get_or_init(|| Regex::new(r"^\S*\s*ERR\s+").unwrap());
    let url_re = URL_RE.get_or_init(|| Regex::new(r"https?://\S+").unwrap());
    let secret_word_re =
        SECRET_WORD_RE.get_or_init(|| Regex::new(r"(?i)token|secret|password|credential").unwrap());
    let long_token_re =
        LONG_TOKEN_RE.get_or_init(|| Regex::new(r"[A-Za-z0-9+/_=-]{40,}").unwrap());

    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains(" ERR ") && !visitor_re.is_match(l))
        .collect();
    let line = lines
        .iter()
        .rev()
        .find(|l| l.contains("error="))
        .or_else(|| lines.last())?;

    let stripped = prefix_re.replace(line, "");
    let redacted = url_re.replace_all(&stripped, "<url>");
    let msg = redacted.trim();
    if msg.is_empty() || secret_word_re.is_match(msg) || long_token_re.is_match(msg) {
        return None;
    }
    Some(msg.chars().take(240).collect())
}

pub fn cloudflared_cause(log_path: &Path, from_byte_offset: u64) -> String {
    match last_cloudflared_error(log_path, from_byte_offset) {
        Some(line) => format!(" \u{2014} cloudflared: {line}"),
        None => String::new(),
    }
}

/// `pgrep -f` pattern matching PPM's long-lived cloudflared connectors (never `login|create|route|token`).
#[cfg(any(unix, test))]
pub fn orphaned_tunnel_pgrep_pattern(bin: &str) -> String {
    format!("{bin}.*tunnel (run|--url)")
}

/// Offset-anchored readiness reader for `cloudflared.log` (`named-tunnel-readiness.ts`).
pub async fn wait_for_log_line<F, C>(
    path: &Path,
    kind: ReadinessKind,
    from_byte_offset: u64,
    timeout_ms: u64,
    poll_interval_ms: u64,
    mut get_exit_code: F,
    mut cancelled: C,
) -> Result<String, String>
where
    F: FnMut() -> Option<i32>,
    C: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let poll = Duration::from_millis(poll_interval_ms.max(10));
    let label = match kind {
        ReadinessKind::QuickUrl => "/https:\\/\\/(?!api\\.)[a-z0-9-]+\\.trycloudflare\\.com/",
        ReadinessKind::NamedReady => "/Registered tunnel connection/",
    };

    loop {
        if cancelled() {
            return Err("superseded".into());
        }
        if let Ok(buf) = fs::read(path) {
            let start = (from_byte_offset as usize).min(buf.len());
            let tail = String::from_utf8_lossy(&buf[start..]);
            if let Some(matched) = match_readiness(kind, &tail) {
                return Ok(matched);
            }
        }
        if get_exit_code().is_some() {
            return Err(format!("cloudflared exited without matching {label}"));
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(format!("readiness timeout ({timeout_ms}ms)"));
        }
        tokio::time::sleep(poll.min(deadline - now)).await;
    }
}

async fn probe_cloudflare_once(probe_url: &str, probe_timeout_ms: u64) -> bool {
    let timeout_secs = ((probe_timeout_ms + 999) / 1000).max(1);
    let dur = Duration::from_millis(probe_timeout_ms.max(50));
    let fut = http::send("HEAD", probe_url, &[], None, timeout_secs, false);
    match tokio::time::timeout(dur, fut).await {
        Ok(Ok(reply)) => reply.status > 0,
        _ => false,
    }
}

/// Wait until Cloudflare is reachable, or until `timeout_ms` elapses (`network-ready.ts`).
/// Returns `true` if reachable, `false` if budget exhausted or cancelled; never throws.
pub async fn wait_for_cloudflare_reachable<C>(
    probe_url: &str,
    timeout_ms: u64,
    interval_ms: u64,
    probe_timeout_ms: u64,
    mut cancelled: C,
) -> bool
where
    C: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let interval = Duration::from_millis(interval_ms.max(50));
    loop {
        if cancelled() {
            return false;
        }
        if probe_cloudflare_once(probe_url, probe_timeout_ms).await {
            return true;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline || cancelled() {
            return false;
        }
        tokio::time::sleep(interval.min(deadline - now)).await;
    }
}

// ─── Process helpers ─────────────────────────────────────────────────────────

fn send_sigterm(pid: u32) {
    if let Some(pid_t) = parse_positive_pid(&json!(pid)) {
        let _ = platform::terminate_pid(pid_t);
    }
}

fn send_sigkill(pid: u32) {
    if let Some(pid_t) = parse_positive_pid(&json!(pid)) {
        let _ = platform::kill_pid(pid_t);
    }
}

fn random_jitter_ms() -> u64 {
    let mut buf = [0u8; 2];
    if platform::fill_random_bytes(&mut buf).is_ok() {
        (u16::from_le_bytes(buf) as u64) % 1000
    } else {
        (now_ms().unsigned_abs()) % 1000
    }
}

/// Reap orphaned PPM cloudflared connector processes (`supervisor.ts:1925-1946`).
///
/// On Windows only quick tunnels whose parent is gone are reaped: Windows never reparents and
/// does not kill a child with its parent, so every supervisor that died or was replaced left
/// its review-address quick tunnel running (seven of them on one machine in three days), each
/// still publishing a localhost port. A quick tunnel the server runs for a forwarded port has
/// a live parent and is left alone.
pub async fn reap_orphaned_tunnels(home: &Path, keep_pid: Option<u32>) -> usize {
    #[cfg(windows)]
    {
        let home = home.to_path_buf();
        tokio::task::spawn_blocking(move || reap_orphaned_quick_tunnels_windows(&home, keep_pid))
            .await
            .unwrap_or(0)
    }
    #[cfg(target_os = "linux")]
    {
        let bin = cloudflared_path(home);
        let bin_str = bin.to_string_lossy();
        let Ok(re) = Regex::new(&orphaned_tunnel_pgrep_pattern(&regex::escape(&bin_str))) else {
            return 0;
        };
        let self_pid = std::process::id();
        let mut killed = 0usize;
        let Ok(entries) = fs::read_dir("/proc") else {
            return 0;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(s) = name.to_str() else { continue };
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(pid) = s.parse::<u32>() else { continue };
            if pid == self_pid || Some(pid) == keep_pid {
                continue;
            }
            if !is_pid_running(pid) {
                continue;
            }
            let Ok(cmdline_bytes) = fs::read(format!("/proc/{pid}/cmdline")) else {
                continue;
            };
            let cmdline = cmdline_bytes
                .split(|&b| b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| String::from_utf8_lossy(p))
                .collect::<Vec<_>>()
                .join(" ");
            if re.is_match(&cmdline) {
                send_sigterm(pid);
                killed += 1;
            }
        }
        killed
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let bin = cloudflared_path(home);
        let pattern = orphaned_tunnel_pgrep_pattern(&bin.to_string_lossy());
        let Ok(out) = crate::hidden_spawn::tokio_command("pgrep")
            .args(["-f", &pattern])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
        else {
            return 0;
        };
        let self_pid = std::process::id();
        let mut killed = 0usize;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let Ok(pid) = line.trim().parse::<u32>() else {
                continue;
            };
            if pid == self_pid || Some(pid) == keep_pid {
                continue;
            }
            send_sigterm(pid);
            killed += 1;
        }
        killed
    }
}

/// True when `entry`'s parent no longer exists. A process holding the parent's PID but born
/// after the child is a stranger that reused the number, so the parent counts as gone.
#[cfg(any(windows, test))]
fn parent_is_gone(
    entry: &crate::win_proc_tree::reaper::ProcessEntry,
    list: &[crate::win_proc_tree::reaper::ProcessEntry],
) -> bool {
    match list.iter().find(|p| p.pid == entry.ppid) {
        None => true,
        Some(parent) => {
            parent.create_time_100ns > 0
                && entry.create_time_100ns > 0
                && parent.create_time_100ns > entry.create_time_100ns
        }
    }
}

/// True when `argv` is this PPM's own cloudflared running a quick tunnel from this PPM's
/// `cloudflared-quick.yml` (`<home>/bin/cloudflared(.exe) --config <home>/cloudflared-quick.yml
/// tunnel --url …`). Paths are compared case-insensitively, without a `\\?\` prefix, either slash.
#[cfg(any(windows, test))]
fn is_ppm_quick_tunnel_argv(argv: &[String], home: &Path) -> bool {
    fn norm(p: &str) -> String {
        let p = p.strip_prefix(r"\\?\").unwrap_or(p);
        p.replace('/', "\\").to_ascii_lowercase()
    }
    let bin = norm(&crate::network::cloudflared::cloudflared_path(home).to_string_lossy());
    let bin_exe = if bin.ends_with(".exe") { bin.clone() } else { format!("{bin}.exe") };
    let config = norm(&home.join("cloudflared-quick.yml").to_string_lossy());
    let Some(exe) = argv.first().map(|a| norm(a)) else {
        return false;
    };
    if exe != bin && exe != bin_exe {
        return false;
    }
    let config_arg = argv.iter().enumerate().find_map(|(i, a)| {
        if a == "--config" {
            argv.get(i + 1).cloned()
        } else {
            a.strip_prefix("--config=").map(str::to_owned)
        }
    });
    let tunnel_at = argv.iter().position(|a| a == "tunnel");
    let url_after_tunnel = tunnel_at.is_some_and(|t| {
        argv[t + 1..].iter().any(|a| a == "--url" || a.starts_with("--url="))
    });
    config_arg.is_some_and(|c| norm(&c) == config) && url_after_tunnel
}

#[cfg(windows)]
fn reap_orphaned_quick_tunnels_windows(home: &Path, keep_pid: Option<u32>) -> usize {
    use crate::win_proc_tree::reaper::read_windows_process_list;
    let Some(list) = read_windows_process_list() else {
        return 0;
    };
    let self_pid = std::process::id();
    let mut killed = 0usize;
    for entry in list.iter().filter(|p| p.name == "cloudflared") {
        if entry.pid == self_pid || Some(entry.pid) == keep_pid || !parent_is_gone(entry, &list) {
            continue;
        }
        let Some(pinned) = platform::ProcessId::from_u32(entry.pid).and_then(platform::PinnedProcess::open)
        else {
            continue;
        };
        // The handle must be the process the snapshot listed, not a newer one with its PID.
        if entry.create_time_100ns == 0
            || platform::ProcessBirth::decode(&format!("{}:0", entry.create_time_100ns))
                != Some(pinned.birth())
        {
            continue;
        }
        if !pinned.cmdline_args().is_some_and(|argv| is_ppm_quick_tunnel_argv(&argv, home)) {
            continue;
        }
        if pinned.terminate().is_ok() {
            killed += 1;
        }
    }
    killed
}

/// Whether `argv` is a cloudflared of this folder that can take a review address's requests: any `tunnel run`, or the
/// quick tunnel onto the old share host worker's port. `bin` must be a word of its own (the first, or the second behind
/// an interpreter), so a shell whose command line only mentions the path never matches, and Port Forwarding's quick
/// tunnels (`--url` onto other ports) do not either.
fn is_share_tunnel(argv: &[String], bin: &str, old_worker_port: Option<u16>) -> bool {
    let Some(at) = argv.iter().take(2).position(|a| a == bin) else {
        return false;
    };
    let args = &argv[at + 1..];
    let Some(tunnel) = args.iter().position(|a| a == "tunnel") else {
        return false;
    };
    if args.get(tunnel + 1).is_some_and(|a| a == "run") {
        return true;
    }
    old_worker_port.is_some_and(|p| {
        let url = format!("http://127.0.0.1:{p}");
        args.windows(2).any(|w| w[0] == "--url" && w[1] == url)
    })
}

/// Stops the share host tunnels a server that crashed left in this folder, and returns once they are gone. The caller
/// holds the folder's `share-host.lock`, so none of them belongs to a running server.
pub async fn stop_leftover_share_tunnels(home: &Path, old_worker_port: Option<u16>) -> usize {
    #[cfg(windows)]
    {
        let _ = (home, old_worker_port);
        0
    }
    #[cfg(not(windows))]
    {
        let bin = cloudflared_path(home).to_string_lossy().into_owned();
        let left: Vec<platform::PinnedProcess> = pids_that_may_run(&bin)
            .await
            .into_iter()
            .filter(|&pid| pid != std::process::id())
            .filter_map(|pid| parse_positive_pid(&json!(pid)).and_then(platform::PinnedProcess::open))
            .filter(|p| p.cmdline_args().is_some_and(|a| is_share_tunnel(&a, &bin, old_worker_port)))
            .collect();
        for p in &left {
            let _ = p.terminate();
        }
        if !gone_within(&left, Duration::from_secs(2)).await {
            for p in &left {
                let _ = p.kill();
            }
            gone_within(&left, Duration::from_secs(2)).await;
        }
        left.len()
    }
}

#[cfg(not(windows))]
async fn gone_within(processes: &[platform::PinnedProcess], wait: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + wait;
    while processes.iter().any(platform::PinnedProcess::is_alive) {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

/// Every pid on Linux; elsewhere those `pgrep` finds. The caller judges each one's argv.
#[cfg(target_os = "linux")]
async fn pids_that_may_run(_bin: &str) -> Vec<u32> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect()
}

#[cfg(all(unix, not(target_os = "linux")))]
async fn pids_that_may_run(bin: &str) -> Vec<u32> {
    let out = crate::hidden_spawn::tokio_command("pgrep")
        .args(["-f", &regex::escape(bin)])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await;
    out.map(|o| String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.trim().parse().ok()).collect())
        .unwrap_or_default()
}

/// Fetch loopback `/api/health` JSON body (`data.instanceId`).
async fn fetch_local_health_json(port: u16, timeout: Duration) -> Option<Value> {
    let fut = async move {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        let req = format!(
            "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.ok()?;
        let mut buf = Vec::new();
        stream.take(65_536).read_to_end(&mut buf).await.ok()?;
        let text = String::from_utf8_lossy(&buf);
        let (head, body) = text.split_once("\r\n\r\n").or_else(|| text.split_once("\n\n"))?;
        let code: u16 = head
            .lines()
            .next()?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()?;
        if !(200..300).contains(&code) {
            return None;
        }
        serde_json::from_str::<Value>(body.trim()).ok()
    };
    tokio::time::timeout(timeout, fut).await.ok().flatten()
}

async fn probe_named_tunnel_health(
    home: &Path,
    tunnel_url: &str,
    probe_base_override: Option<&str>,
) -> bool {
    let base = probe_base_override.unwrap_or(tunnel_url).trim_end_matches('/');
    let url = format!("{base}/api/health");
    let Ok(reply) = http::send("GET", &url, &[("Connection", "close")], None, 10, true).await else {
        return false;
    };
    if !(200..300).contains(&reply.status) {
        return false;
    }
    let Some(check_port) = resolve_target_port(home) else {
        return true;
    };
    let public_body = serde_json::from_slice::<Value>(&reply.body).ok();
    let Some(local_body) = fetch_local_health_json(check_port, Duration::from_secs(5)).await else {
        return true;
    };
    let public_id = public_body
        .as_ref()
        .and_then(|v| v.get("data"))
        .and_then(|d| d.get("instanceId"))
        .and_then(|v| v.as_str());
    let local_id = local_body
        .get("data")
        .and_then(|d| d.get("instanceId"))
        .and_then(|v| v.as_str());
    public_hostname_is_ours(public_id, local_id)
}

async fn probe_quick_tunnel_health(tunnel_url: &str, probe_base_override: Option<&str>) -> bool {
    let base = probe_base_override.unwrap_or(tunnel_url).trim_end_matches('/');
    let url = format!("{base}/api/health");
    match http::send("GET", &url, &[("Connection", "close")], None, 10, true).await {
        Ok(reply) => (200..300).contains(&reply.status),
        Err(_) => false,
    }
}

async fn sync_url_to_cloud(sup: &Supervisor, url: &str) {
    if get_cloud_device(&sup.home).is_some() {
        let ok = send_heartbeat(&sup.home, url).await;
        if ok {
            sup.log("INFO", &format!("Cloud synced: {url}"));
        } else {
            sup.log("DEBUG", "Cloud sync failed (non-blocking)");
        }
    }
}

// ─── Stateful TunnelController owned by Supervisor ───────────────────────────

struct TunnelState {
    shutting_down: bool,
    generation: u64,
    active_child_pid: Option<u32>,
    adopted_pid: Option<u32>,
    tunnel_url: Option<String>,
    tunnel_port: Option<u16>,
    last_spawn_mode: TunnelMode,
    named_tunnel_mode: Option<ResolvedTunnelConfig>,
    sharing_enabled: bool,
    tunnel_adopted: bool,
    last_tunnel_regen_at_ms: i64,
    tunnel_restarts: u32,
    last_tunnel_crash_ms: i64,
    tunnel_fail_count: u32,
    named_probe_restart_attempted: bool,
    named_retry_attempt: usize,
    named_retry_deferrals: usize,
    named_retry_abort: Option<tokio::task::AbortHandle>,
    probe_abort: Option<tokio::task::AbortHandle>,
    probe_started: bool,
}

impl Default for TunnelState {
    fn default() -> Self {
        Self {
            shutting_down: false,
            generation: 0,
            active_child_pid: None,
            adopted_pid: None,
            tunnel_url: None,
            tunnel_port: None,
            last_spawn_mode: TunnelMode::Quick,
            named_tunnel_mode: None,
            sharing_enabled: false,
            tunnel_adopted: false,
            last_tunnel_regen_at_ms: 0,
            tunnel_restarts: 0,
            last_tunnel_crash_ms: 0,
            tunnel_fail_count: 0,
            named_probe_restart_attempted: false,
            named_retry_attempt: 0,
            named_retry_deferrals: 0,
            named_retry_abort: None,
            probe_abort: None,
            probe_started: false,
        }
    }
}

pub struct StartupTunnelPlan {
    pub preferred_public_port: Option<u16>,
    pub should_spawn_fresh: bool,
}

pub struct TunnelController {
    timing: TunnelTimingConfig,
    state: Mutex<TunnelState>,
    gen_tx: watch::Sender<u64>,
}

impl TunnelController {
    pub fn new(timing: TunnelTimingConfig) -> Self {
        let (gen_tx, _) = watch::channel(0u64);
        Self {
            timing,
            state: Mutex::new(TunnelState::default()),
            gen_tx,
        }
    }

    pub fn from_env() -> Self {
        Self::new(TunnelTimingConfig::from_env())
    }

    fn bump_generation_locked(&self, st: &mut TunnelState) -> u64 {
        st.generation = st.generation.wrapping_add(1);
        let _ = self.gen_tx.send(st.generation);
        st.generation
    }

    fn cancel_named_retry_locked(&self, st: &mut TunnelState) {
        if let Some(handle) = st.named_retry_abort.take() {
            handle.abort();
        }
    }

    fn is_superseded_or_down(&self, generation: u64) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.shutting_down || st.generation != generation
    }

    /// Current cached PPM tunnel config and whether PPM's public link switch is on.
    pub fn current_config_and_link_on(&self) -> (Option<ResolvedTunnelConfig>, bool) {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (st.named_tunnel_mode.clone(), st.sharing_enabled)
    }

    /// Current public PPM tunnel URL (if any), used by Cloud WS heartbeats and `status` command.
    pub fn current_tunnel_url(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tunnel_url
            .clone()
    }

    /// PIDs owned by the tunnel controller that server-tree kills must never touch.
    pub fn protected_pids(&self) -> Vec<u32> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        if let Some(p) = st.active_child_pid {
            out.push(p);
        }
        if let Some(p) = st.adopted_pid {
            if !out.contains(&p) {
                out.push(p);
            }
        }
        out
    }

    /// Startup tunnel setup (BEFORE edge adoption/bind): read config, adopt or kill stale, reap
    /// orphans, start health probe, and report any adopted origin port for edge continuity.
    pub async fn init_on_startup(self: &Arc<Self>, sup: &Arc<Supervisor>) -> StartupTunnelPlan {
        if !sup.opts.share {
            return StartupTunnelPlan {
                preferred_public_port: None,
                should_spawn_fresh: false,
            };
        }

        let cfg = match read_tunnel_config_fresh(&sup.home, sup.opts.profile.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                sup.log(
                    "ERROR",
                    &format!("Tunnel config unreadable \u{2014} continuing with sharing off: {e}"),
                );
                resolve_tunnel_config(Some(&json!({ "enabled": false })))
            }
        };
        let sharing_enabled = sup.opts.share && cfg.enabled;
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.named_tunnel_mode = Some(cfg);
            st.sharing_enabled = sharing_enabled;
            st.tunnel_adopted = false;
            st.named_probe_restart_attempted = false;
        }

        if !sharing_enabled {
            sup.log(
                "INFO",
                "Tunnel off (tunnel.enabled = false) \u{2014} no cloudflared will be started",
            );
            self.kill_stale_tunnel(sup).await;
            let reaped = reap_orphaned_tunnels(&sup.home, None).await;
            if reaped > 0 {
                sup.log(
                    "INFO",
                    &format!("Reaped {reaped} orphaned cloudflared process(es) (kept none)"),
                );
            }
            return StartupTunnelPlan {
                preferred_public_port: None,
                should_spawn_fresh: false,
            };
        }

        self.start_tunnel_probe(sup);

        let ppm_cfg_snapshot = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.named_tunnel_mode.clone()
        };
        let routes_by_hostname = sup
            .share_host
            .ppm_connector_routes_by_hostname(sup, ppm_cfg_snapshot.as_ref());
        if routes_by_hostname {
            sup.log(
                "INFO",
                "Tunnel routes the review address too \u{2014} starting a fresh one with this supervisor's routes",
            );
        }
        let adopted = !routes_by_hostname && self.adopt_tunnel(sup).await;
        let keep_pid = if adopted {
            sup.log(
                "INFO",
                "Tunnel adopted from previous instance \u{2014} public URL preserved",
            );
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.tunnel_adopted = true;
            st.adopted_pid
        } else {
            let (level, line) = fresh_tunnel_log(ppm_cfg_snapshot.as_ref().map(|c| c.mode.as_str()));
            sup.log(level, line);
            self.kill_stale_tunnel(sup).await;
            None
        };

        let reaped = reap_orphaned_tunnels(&sup.home, keep_pid).await;
        if reaped > 0 {
            sup.log(
                "INFO",
                &format!(
                    "Reaped {reaped} orphaned cloudflared process(es) (kept {})",
                    keep_pid
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "none".into())
                ),
            );
        }

        let preferred_public_port = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.tunnel_adopted {
                st.tunnel_port
            } else {
                None
            }
        };

        StartupTunnelPlan {
            preferred_public_port,
            should_spawn_fresh: sharing_enabled && !adopted,
        }
    }

    /// Post-edge continuity check: if the edge could not bind the adopted tunnel's target port,
    /// drop the adopted tunnel so a fresh one is spawned for the actual `bound_public_port`.
    pub fn verify_adopted_port(&self, sup: &Supervisor, bound_public_port: u16) -> bool {
        let drop_pid = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.tunnel_adopted
                && st.tunnel_port.is_some()
                && st.tunnel_port != Some(bound_public_port)
            {
                let old_port = st.tunnel_port.unwrap_or(0);
                let pid = st.adopted_pid.take();
                st.tunnel_url = None;
                st.tunnel_port = None;
                st.tunnel_adopted = false;
                Some((old_port, pid))
            } else {
                None
            }
        };
        if let Some((old_port, pid)) = drop_pid {
            sup.log(
                "WARN",
                &format!(
                    "Adopted tunnel targets origin {old_port} but the edge bound {bound_public_port} \u{2014} the public URL cannot be preserved, replacing the tunnel"
                ),
            );
            if let Some(p) = pid {
                send_sigterm(p);
            }
            sup.update_status_fields(&[
                ("shareUrl", Value::Null),
                ("tunnelPid", Value::Null),
                ("tunnelPort", Value::Null),
            ]);
            return true;
        }
        false
    }

    /// Launch a fresh tunnel loop (bumping generation so any older loop cannot respawn).
    pub fn start_fresh_tunnel(self: &Arc<Self>, sup: Arc<Supervisor>, port: u16) {
        let gen = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.shutting_down || !st.sharing_enabled {
                return;
            }
            self.bump_generation_locked(&mut st)
        };
        let this = self.clone();
        tokio::spawn(async move {
            this.spawn_tunnel_loop(sup, port, gen).await;
        });
    }

    /// Handle `retunnel` command: refresh config from DB, reset probe & retry budgets, and either
    /// restart or tear down the tunnel without restarting the server (`supervisor.ts:2651-2680`).
    pub fn handle_retunnel(self: &Arc<Self>, sup: Arc<Supervisor>, public_port: u16) {
        let cfg = match read_tunnel_config_fresh(&sup.home, sup.opts.profile.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                sup.log(
                    "ERROR",
                    &format!("retunnel: tunnel config unreadable \u{2014} treating as disabled: {e}"),
                );
                resolve_tunnel_config(Some(&json!({ "enabled": false })))
            }
        };
        let sharing_enabled = sup.opts.share && cfg.enabled;
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.shutting_down {
                return;
            }
            st.named_tunnel_mode = Some(cfg);
            st.named_probe_restart_attempted = false;
            st.tunnel_fail_count = 0;
            self.cancel_named_retry_locked(&mut st);
            st.named_retry_attempt = 0;
            st.named_retry_deferrals = 0;
            st.sharing_enabled = sharing_enabled;
        }
        if sharing_enabled {
            self.start_tunnel_probe(&sup);
            let this = self.clone();
            tokio::spawn(async move {
                // Reconcile first so any `shared-own` connector stops and worker port is ready
                // before PPM's ingress connector spawns on the same tunnel.
                sup.share_host
                    .reconcile(
                        sup.clone(),
                        super::share_host::ReconcileOptions {
                            ppm_restarting: true,
                        },
                    )
                    .await;
                this.restart_tunnel(sup, public_port);
            });
        } else {
            sup.log(
                "INFO",
                "Tunnel switched off \u{2014} tearing down the running tunnel",
            );
            self.stop_tunnel_for_disable(&sup);
            tokio::spawn(async move {
                sup.share_host
                    .reconcile(
                        sup.clone(),
                        super::share_host::ReconcileOptions {
                            ppm_restarting: false,
                        },
                    )
                    .await;
            });
        }
    }

    /// Called after a failed `self_replace` so a dead tunnel is revived if sharing is still on.
    pub fn recover_after_failed_upgrade(self: &Arc<Self>, sup: Arc<Supervisor>, public_port: u16) {
        let should_spawn = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            !st.shutting_down
                && st.sharing_enabled
                && st.active_child_pid.is_none()
                && st.adopted_pid.is_none()
                && st.tunnel_url.is_none()
        };
        if should_spawn {
            self.start_fresh_tunnel(sup, public_port);
        }
    }

    /// Resume-from-sleep wall-clock gap handler (`supervisor.ts:2750-2771`).
    pub fn on_resume_from_sleep(self: &Arc<Self>, sup: Arc<Supervisor>, now: i64) {
        let (should_regen, since_regen_s, public_port) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.tunnel_restarts = 0;
            st.tunnel_fail_count = 0;
            if st.shutting_down || !st.sharing_enabled {
                return;
            }
            let has_tunnel = st.tunnel_url.is_some()
                || st.active_child_pid.is_some()
                || st.adopted_pid.is_some();
            if !has_tunnel {
                return;
            }
            let since = now.saturating_sub(st.last_tunnel_regen_at_ms);
            (
                since >= self.timing.regen_min_interval_ms,
                since / 1000,
                sup.current_public_port(),
            )
        };
        let (state, _, _) = sup.current_state_and_server_pid();
        if state != SupervisorState::Running {
            return;
        }
        if should_regen {
            self.restart_tunnel(sup, public_port);
        } else {
            sup.log(
                "INFO",
                &format!(
                    "Resume: tunnel regen skipped (last regen {since_regen_s}s ago); probe will heal if truly dead"
                ),
            );
        }
    }

    /// Clean supervisor shutdown: stop probe & retries, kill active/adopted cloudflared (`SIGKILL`).
    /// Never called on `self_replace` so detached/scoped tunnels survive upgrades.
    pub fn shutdown(&self, sup: &Supervisor) {
        let (child_pid, adopted_pid) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.shutting_down = true;
            self.bump_generation_locked(&mut st);
            self.cancel_named_retry_locked(&mut st);
            if let Some(h) = st.probe_abort.take() {
                h.abort();
            }
            (st.active_child_pid.take(), st.adopted_pid.take())
        };
        if let Some(pid) = child_pid {
            sup.log("INFO", &format!("Killing tunnel child (PID: {pid})"));
            send_sigkill(pid);
        }
        if let Some(pid) = adopted_pid {
            sup.log("INFO", &format!("Killing adopted tunnel (PID: {pid})"));
            send_sigkill(pid);
        }
    }

    pub fn restart_tunnel(self: &Arc<Self>, sup: Arc<Supervisor>, port: u16) {
        let (child_pid, adopted_pid, was_named, gen) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.shutting_down {
                return;
            }
            st.last_tunnel_regen_at_ms = now_ms();
            let gen = self.bump_generation_locked(&mut st);
            let cp = st.active_child_pid.take();
            let ap = st.adopted_pid.take();
            st.tunnel_url = None;
            st.tunnel_adopted = false;
            (cp, ap, st.last_spawn_mode == TunnelMode::Named, gen)
        };
        if let Some(pid) = child_pid {
            send_sigterm(pid);
        }
        if let Some(pid) = adopted_pid {
            send_sigterm(pid);
        }
        if was_named {
            // Named URL is pinned — never flicker shareUrl null mid-respawn.
            sup.update_status_fields(&[("tunnelPid", Value::Null)]);
        } else {
            sup.update_status_fields(&[
                ("shareUrl", Value::Null),
                ("tunnelPid", Value::Null),
                ("tunnelPort", Value::Null),
            ]);
        }
        let this = self.clone();
        tokio::spawn(async move {
            this.spawn_tunnel_loop(sup, port, gen).await;
        });
    }

    fn stop_tunnel_for_disable(&self, sup: &Supervisor) {
        let (child_pid, adopted_pid) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            self.bump_generation_locked(&mut st);
            self.cancel_named_retry_locked(&mut st);
            st.named_retry_attempt = 0;
            st.named_retry_deferrals = 0;
            let cp = st.active_child_pid.take();
            let ap = st.adopted_pid.take();
            st.tunnel_url = None;
            st.tunnel_port = None;
            st.tunnel_adopted = false;
            (cp, ap)
        };
        if let Some(pid) = child_pid {
            send_sigterm(pid);
        }
        if let Some(pid) = adopted_pid {
            send_sigterm(pid);
        }
        sup.update_status_fields(&[
            ("shareUrl", Value::Null),
            ("tunnelPid", Value::Null),
            ("tunnelPort", Value::Null),
        ]);
    }

    async fn adopt_tunnel(&self, sup: &Supervisor) -> bool {
        let status = read_status(&sup.home);
        let pid = status
            .get("tunnelPid")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&p| p > 0);
        let url = status
            .get("shareUrl")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let (Some(pid), Some(url)) = (pid, url.as_deref()) else {
            sup.log(
                "DEBUG",
                &format!(
                    "adoptTunnel: missing tunnelPid({:?}) or shareUrl({:?}) in status",
                    pid, url
                ),
            );
            return false;
        };
        let url = url.to_owned();
        if !is_pid_running(pid) {
            sup.log(
                "WARN",
                &format!("adoptTunnel: tunnel PID {pid} unreachable (process dead)"),
            );
            return false;
        }
        if !is_cloudflared_pid(pid).await {
            sup.log(
                "WARN",
                &format!(
                    "adoptTunnel: PID {pid} is alive but its executable is not cloudflared \u{2014} refusing to adopt"
                ),
            );
            return false;
        }
        let expected_named = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.named_tunnel_mode.as_ref().and_then(|c| {
                if c.mode == "named" {
                    c.hostname.as_ref().map(|h| format!("https://{h}"))
                } else {
                    None
                }
            })
        };
        if let Some(expected) = expected_named {
            if url != expected {
                sup.log(
                    "WARN",
                    &format!(
                        "adoptTunnel: status.shareUrl {url} does not match configured named hostname {expected} \u{2014} refusing to adopt"
                    ),
                );
                return false;
            }
        }
        let tunnel_port = status
            .get("tunnelPort")
            .and_then(|v| v.as_u64())
            .and_then(|n| u16::try_from(n).ok())
            .filter(|&p| p > 0);
        let status_mode = status
            .get("tunnelMode")
            .and_then(|v| v.as_str())
            .and_then(TunnelMode::parse);
        let final_mode = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.shutting_down {
                return false;
            }
            st.adopted_pid = Some(pid);
            st.tunnel_url = Some(url.clone());
            if let Some(tp) = tunnel_port {
                st.tunnel_port = Some(tp);
            }
            if let Some(m) = status_mode {
                st.last_spawn_mode = m;
            }
            st.last_spawn_mode
        };
        sup.log(
            "INFO",
            &format!(
                "Adopted existing tunnel (PID: {pid}, URL: {url}, origin port: {}, mode: {})",
                tunnel_port
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "unknown".into()),
                final_mode.as_str()
            ),
        );
        true
    }

    async fn kill_stale_tunnel(&self, sup: &Supervisor) {
        let status = read_status(&sup.home);
        if let Some(pid) = status
            .get("tunnelPid")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&p| p > 0)
        {
            if is_cloudflared_pid(pid).await {
                send_sigterm(pid);
                sup.log("INFO", &format!("Killed stale tunnel (PID: {pid})"));
            } else {
                sup.log(
                    "INFO",
                    &format!("Stale tunnel record PID {pid} is not a cloudflared \u{2014} leaving it alone"),
                );
            }
        }
        sup.update_status_fields(&[("tunnelPid", Value::Null), ("shareUrl", Value::Null)]);
    }

    fn start_tunnel_probe(self: &Arc<Self>, sup: &Arc<Supervisor>) {
        let already_started = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.probe_started || st.shutting_down {
                true
            } else {
                st.probe_started = true;
                false
            }
        };
        if already_started {
            return;
        }
        let this = self.clone();
        let sup_clone = sup.clone();
        let handle = tokio::spawn(async move {
            let interval = Duration::from_millis(this.timing.probe_interval_ms);
            loop {
                tokio::time::sleep(interval).await;
                this.run_probe_tick(&sup_clone).await;
            }
        });
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.shutting_down {
            handle.abort();
        } else {
            st.probe_abort = Some(handle.abort_handle());
        }
    }

    async fn run_probe_tick(self: &Arc<Self>, sup: &Arc<Supervisor>) {
        let (sup_state, server_pid, sup_down) = sup.current_state_and_server_pid();
        let (shutting_down, url, child_pid, adopted_pid, mode) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.shutting_down
                || sup_down
                || st.tunnel_url.is_none()
                || (st.active_child_pid.is_none() && st.adopted_pid.is_none())
                || sup_state == SupervisorState::Stopped
            {
                st.tunnel_fail_count = 0;
                return;
            }
            (
                st.shutting_down,
                st.tunnel_url.clone().unwrap(),
                st.active_child_pid,
                st.adopted_pid,
                st.last_spawn_mode,
            )
        };
        if shutting_down {
            return;
        }

        // Check adopted tunnel liveness first.
        if let (Some(ap), None) = (adopted_pid, child_pid) {
            if !is_pid_running(ap) {
                sup.log("WARN", "Adopted tunnel process died, respawning");
                let was_named = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.adopted_pid == Some(ap) {
                        st.adopted_pid = None;
                    }
                    st.tunnel_url = None;
                    st.tunnel_adopted = false;
                    st.tunnel_fail_count = 0;
                    st.last_spawn_mode == TunnelMode::Named
                };
                if was_named {
                    sup.update_status_fields(&[("tunnelPid", Value::Null)]);
                } else {
                    sup.update_status_fields(&[
                        ("shareUrl", Value::Null),
                        ("tunnelPid", Value::Null),
                    ]);
                }
                self.start_fresh_tunnel(sup.clone(), sup.current_public_port());
                return;
            }
        }

        // Skip URL health probe while the server is not actually running.
        if sup_state != SupervisorState::Running || server_pid.is_none() {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.tunnel_fail_count = 0;
            return;
        }

        let probe_override = self.timing.probe_base_url_override.as_deref();

        if mode == TunnelMode::Named {
            let healthy = probe_named_tunnel_health(&sup.home, &url, probe_override).await;
            let (decision, cur_child, cur_adopted) = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.shutting_down || st.last_spawn_mode != TunnelMode::Named {
                    return;
                }
                let d = decide_named_probe_action(
                    healthy,
                    NamedProbeState {
                        fail_count: st.tunnel_fail_count,
                        restart_attempted: st.named_probe_restart_attempted,
                    },
                    self.timing.zombie_threshold,
                    self.timing.early_warn_at,
                );
                st.tunnel_fail_count = d.next_state.fail_count;
                st.named_probe_restart_attempted = d.next_state.restart_attempted;
                if matches!(d.action, NamedProbeAction::Healthy) {
                    st.tunnel_restarts = 0;
                }
                (d, st.active_child_pid, st.adopted_pid)
            };

            match decision.action {
                NamedProbeAction::Healthy => {
                    let cur_warn = read_status(&sup.home)
                        .get("tunnelWarning")
                        .cloned()
                        .unwrap_or(Value::Null);
                    if !cur_warn.is_null() {
                        sup.update_status_fields(&[("tunnelWarning", Value::Null)]);
                    }
                }
                NamedProbeAction::Watch { warn_early } => {
                    if warn_early {
                        let cur_warn = read_status(&sup.home)
                            .get("tunnelWarning")
                            .cloned()
                            .unwrap_or(Value::Null);
                        if cur_warn.is_null() {
                            sup.update_status_fields(&[(
                                "tunnelWarning",
                                json!(NAMED_WARNING_CHECKING),
                            )]);
                        }
                    }
                }
                NamedProbeAction::RestartOnce => {
                    sup.log(
                        "WARN",
                        "Named tunnel unreachable at threshold \u{2014} restarting the connector once",
                    );
                    if let Some(pid) = cur_child {
                        // Existing spawn loop handles respawn when child exits.
                        send_sigterm(pid);
                    } else if let Some(pid) = cur_adopted {
                        send_sigterm(pid);
                        {
                            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            if st.adopted_pid == Some(pid) {
                                st.adopted_pid = None;
                            }
                            st.tunnel_adopted = false;
                        }
                        self.start_fresh_tunnel(sup.clone(), sup.current_public_port());
                    }
                }
                NamedProbeAction::WarnAndStop => {
                    sup.log(
                        "WARN",
                        "Named tunnel still unreachable after one restart \u{2014} warning and stopping (shareUrl stays pinned)",
                    );
                    sup.update_status_fields(&[(
                        "tunnelWarning",
                        json!(NAMED_WARNING_UNREACHABLE),
                    )]);
                }
            }
            return;
        }

        // Quick mode: zombie-regen behavior.
        let healthy = probe_quick_tunnel_health(&url, probe_override).await;
        if healthy {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.tunnel_fail_count = 0;
            st.tunnel_restarts = 0;
            return;
        }
        let trigger = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.shutting_down || st.last_spawn_mode != TunnelMode::Quick {
                return;
            }
            st.tunnel_fail_count = st.tunnel_fail_count.saturating_add(1);
            if st.tunnel_fail_count >= self.timing.zombie_threshold {
                let count = st.tunnel_fail_count;
                st.tunnel_fail_count = 0;
                Some((count, st.active_child_pid, st.adopted_pid))
            } else {
                None
            }
        };
        if let Some((fails, cur_child, cur_adopted)) = trigger {
            let secs = (fails as u64).saturating_mul(self.timing.probe_interval_ms / 1000);
            sup.log(
                "WARN",
                &format!(
                    "Tunnel URL zombie ({fails} fails \u{2248} {secs}s, process alive but edge dropped), regenerating"
                ),
            );
            if let Some(pid) = cur_child {
                send_sigterm(pid);
            } else if let Some(pid) = cur_adopted {
                send_sigterm(pid);
                {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.adopted_pid == Some(pid) {
                        st.adopted_pid = None;
                    }
                    st.tunnel_url = None;
                    st.tunnel_adopted = false;
                }
                sup.update_status_fields(&[
                    ("shareUrl", Value::Null),
                    ("tunnelPid", Value::Null),
                ]);
                self.start_fresh_tunnel(sup.clone(), sup.current_public_port());
            }
        }
    }

    fn note_spawn_outcome_for_named_retry(
        self: &Arc<Self>,
        sup: &Arc<Supervisor>,
        mode: TunnelMode,
        downgraded: bool,
        port: u16,
    ) {
        if mode == TunnelMode::Named {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            self.cancel_named_retry_locked(&mut st);
            st.named_retry_attempt = 0;
            st.named_retry_deferrals = 0;
            return;
        }
        if downgraded {
            self.schedule_named_retry(sup.clone(), port);
        }
    }

    fn schedule_named_retry(self: &Arc<Self>, sup: Arc<Supervisor>, port: u16) {
        let (delay_ms, attempt_number) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            self.cancel_named_retry_locked(&mut st);
            if st.shutting_down {
                return;
            }
            let Some(delay) =
                next_named_retry_delay_ms(st.named_retry_attempt, &self.timing.named_retry_delays_ms)
            else {
                sup.log(
                    "WARN",
                    "Named tunnel still failing after the last retry \u{2014} staying on the quick URL",
                );
                return;
            };
            (delay, st.named_retry_attempt + 1)
        };

        sup.log(
            "INFO",
            &format!(
                "Named tunnel downgraded to quick \u{2014} retrying in {}s (#{attempt_number})",
                (delay_ms + 500) / 1000
            ),
        );

        let this = self.clone();
        let sup_task = sup.clone();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            {
                let (sup_state, _, sup_down) = sup_task.current_state_and_server_pid();
                let st = this.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.shutting_down || sup_down || sup_state != SupervisorState::Running {
                    return;
                }
                if st.named_tunnel_mode.as_ref().map(|c| c.mode.as_str()) != Some("named") {
                    return;
                }
                if st.last_spawn_mode == TunnelMode::Named {
                    return;
                }
            }

            let retry_wait_ms = this.timing.network_wait_ms.min(5_000);
            let retry_interval_ms = this.timing.network_wait_interval_ms.min(1_000);
            let reachable = wait_for_cloudflare_reachable(
                &this.timing.cf_probe_url,
                retry_wait_ms,
                retry_interval_ms,
                this.timing.network_probe_timeout_ms,
                || {
                    this.state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .shutting_down
                },
            )
            .await;

            let action = {
                let (sup_state, _, sup_down) = sup_task.current_state_and_server_pid();
                let mut st = this.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.shutting_down || sup_down || sup_state != SupervisorState::Running {
                    return;
                }
                if st.named_tunnel_mode.as_ref().map(|c| c.mode.as_str()) != Some("named")
                    || st.last_spawn_mode == TunnelMode::Named
                {
                    return;
                }
                if !reachable {
                    st.named_retry_deferrals += 1;
                    if st.named_retry_deferrals > MAX_NAMED_RETRY_DEFERRALS {
                        Err(true)
                    } else {
                        Err(false)
                    }
                } else {
                    st.named_retry_deferrals = 0;
                    st.named_retry_attempt = attempt_number;
                    Ok(())
                }
            };

            match action {
                Err(true) => {
                    sup_task.log(
                        "WARN",
                        "Named retry abandoned \u{2014} network still down after repeated attempts",
                    );
                }
                Err(false) => {
                    sup_task.log(
                        "INFO",
                        &format!("Named retry #{attempt_number} deferred \u{2014} network still down"),
                    );
                    this.schedule_named_retry(sup_task, port);
                }
                Ok(()) => {
                    sup_task.log(
                        "INFO",
                        &format!("Retrying the named tunnel (#{attempt_number})"),
                    );
                    let live_port = sup_task.current_public_port();
                    this.restart_tunnel(sup_task, live_port);
                }
            }
        });

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.shutting_down {
            handle.abort();
        } else {
            st.named_retry_abort = Some(handle.abort_handle());
        }
    }

    async fn backoff_before_retry(&self, sup: &Supervisor, generation: u64, failure: Option<&str>) -> bool {
        let (restarts, delay_ms) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.shutting_down || st.generation != generation {
                return false;
            }
            let now = now_ms();
            if now - st.last_tunnel_crash_ms > STABLE_WINDOW_MS {
                st.tunnel_restarts = 0;
            }
            st.last_tunnel_crash_ms = now;
            st.tunnel_restarts = (st.tunnel_restarts + 1).min(sup.cfg.max_restarts);
            let delay = sup.cfg.backoff_delay_ms(st.tunnel_restarts) + random_jitter_ms();
            (st.tunnel_restarts, delay)
        };

        if let Some(msg) = failure {
            sup.log(
                "WARN",
                &format!("{msg} \u{2014} retry #{restarts} in {delay_ms}ms"),
            );
        } else {
            sup.log(
                "WARN",
                &format!("Tunnel failed, retry in {delay_ms}ms (#{restarts})"),
            );
        }

        let mut gen_rx = self.gen_tx.subscribe();
        gen_rx.borrow_and_update();
        if self.is_superseded_or_down(generation) {
            return false;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
            _ = gen_rx.changed() => {}
        }
        !self.is_superseded_or_down(generation)
    }

    /// Main authoritative spawn-and-supervise loop for a single generation token.
    async fn spawn_tunnel_loop(self: Arc<Self>, sup: Arc<Supervisor>, initial_port: u16, generation: u64) {
        let mut port = initial_port;
        loop {
            if self.is_superseded_or_down(generation) {
                return;
            }

            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.tunnel_port = Some(port);
            }

            let config = match read_tunnel_config_fresh(&sup.home, sup.opts.profile.as_deref()) {
                Ok(c) => c,
                Err(e) => {
                    sup.log(
                        "ERROR",
                        &format!("Tunnel config unreadable during spawn \u{2014} aborting spawn: {e}"),
                    );
                    return;
                }
            };
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.named_tunnel_mode = Some(config.clone());
            }
            if !config.enabled {
                sup.log(
                    "INFO",
                    "Public tunnel is switched off \u{2014} not spawning cloudflared",
                );
                return;
            }

            let bin = match ensure_cloudflared(&sup.home).await {
                Ok(b) => b,
                Err(e) => {
                    sup.log("ERROR", &format!("Failed to get cloudflared: {e}"));
                    return;
                }
            };

            let routes = sup.share_host.routes_for_ppm_connector(Some(&config));
            let attempts = match build_tunnel_attempts(&sup.home, &config, port, &routes) {
                Ok(a) => a,
                Err(e) => {
                    sup.log("ERROR", &format!("Failed to prepare tunnel arguments: {e}"));
                    return;
                }
            };

            if attempts.first().is_some_and(|a| a.mode == TunnelMode::Named) {
                let reachable = wait_for_cloudflare_reachable(
                    &self.timing.cf_probe_url,
                    self.timing.network_wait_ms,
                    self.timing.network_wait_interval_ms,
                    self.timing.network_probe_timeout_ms,
                    || self.is_superseded_or_down(generation),
                )
                .await;
                if self.is_superseded_or_down(generation) {
                    return;
                }
                if !reachable {
                    sup.log(
                        "WARN",
                        &format!(
                            "Cloudflare unreachable after {}s \u{2014} attempting the tunnel anyway",
                            self.timing.network_wait_ms / 1000
                        ),
                    );
                }
            }

            let log_path = cloudflared_log_path(&sup.home);
            let _ = fs::remove_file(&log_path);

            #[cfg(target_os = "linux")]
            let under_systemd = std::env::var_os("INVOCATION_ID").is_some();
            #[cfg(not(target_os = "linux"))]
            let under_systemd = false;

            let mut winner: Option<(tokio::process::Child, u32, TunnelMode, String, bool, u64)> =
                None;
            let mut last_failure: Option<String> = None;

            for (i, attempt) in attempts.iter().enumerate() {
                if self.is_superseded_or_down(generation) {
                    return;
                }
                let offset = fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
                let log_file = match OpenOptions::new().create(true).append(true).open(&log_path) {
                    Ok(f) => f,
                    Err(e) => {
                        last_failure = Some(format!(
                            "{} tunnel failed to open log: {e}",
                            attempt.mode.as_str()
                        ));
                        continue;
                    }
                };

                let mut cmd = if under_systemd {
                    let mut c = crate::hidden_spawn::tokio_command("systemd-run");
                    c.args([
                        "--user",
                        "--scope",
                        "--quiet",
                        "--collect",
                        "--",
                        &bin.to_string_lossy(),
                    ]);
                    c.args(&attempt.args);
                    c
                } else {
                    let mut c = crate::hidden_spawn::tokio_command(&bin);
                    c.args(&attempt.args);
                    c
                };
                cmd.stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::from(log_file));
                strip_notify_socket_tokio(&mut cmd);
                #[cfg(windows)]
                configure_detached(&mut cmd);

                let spawn_res = {
                    let _gate = sup.probe_spawn_gate.lock().await;
                    cmd.spawn()
                };
                let mut child = match spawn_res {
                    Ok(c) => c,
                    Err(e) => {
                        last_failure = Some(format!(
                            "{} tunnel failed to spawn: {e}",
                            attempt.mode.as_str()
                        ));
                        if let Some(next) = attempts.get(i + 1) {
                            sup.log(
                                "WARN",
                                &format!(
                                    "{} \u{2014} falling back to {}",
                                    last_failure.as_deref().unwrap_or(""),
                                    next.mode.as_str()
                                ),
                            );
                        }
                        continue;
                    }
                };
                let child_pid = child.id().unwrap_or(0);

                // Atomic publication against shutdown / superseding retunnel.
                let published = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.shutting_down || st.generation != generation {
                        false
                    } else {
                        st.active_child_pid = (child_pid > 0).then_some(child_pid);
                        true
                    }
                };
                if !published {
                    let _ = child.start_kill();
                    if child_pid > 0 {
                        send_sigkill(child_pid);
                    }
                    let _ = child.wait().await;
                    return;
                }

                if under_systemd && i == 0 {
                    sup.log(
                        "INFO",
                        "Tunnel spawned inside transient systemd-run scope (escapes ppm.service cgroup)",
                    );
                }

                let ready_res = wait_for_log_line(
                    &log_path,
                    attempt.readiness,
                    offset,
                    self.timing.readiness_timeout_ms,
                    self.timing.readiness_poll_ms,
                    || match child.try_wait() {
                        Ok(Some(st)) => Some(st.code().unwrap_or(-1)),
                        _ => None,
                    },
                    || self.is_superseded_or_down(generation),
                )
                .await;

                match ready_res {
                    Ok(matched) => {
                        let resolved_url = match attempt.url_from {
                            UrlSource::Hostname => {
                                let host = config.hostname.as_deref().unwrap_or("");
                                format!("https://{host}")
                            }
                            UrlSource::Regex => matched,
                        };
                        winner = Some((child, child_pid, attempt.mode, resolved_url, i > 0, offset));
                        break;
                    }
                    Err(err) => {
                        let cause = cloudflared_cause(&log_path, offset);
                        let failure = format!(
                            "{} tunnel failed to start (Error: {err}){cause}",
                            attempt.mode.as_str()
                        );
                        if let Some(next) = attempts.get(i + 1) {
                            if !self.is_superseded_or_down(generation) {
                                sup.log(
                                    "WARN",
                                    &format!("{failure} \u{2014} falling back to {}", next.mode.as_str()),
                                );
                            }
                        }
                        last_failure = Some(failure);
                        let _ = child.start_kill();
                        if child_pid > 0 {
                            send_sigkill(child_pid);
                        }
                        let _ = child.wait().await;
                        {
                            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            if st.active_child_pid == Some(child_pid) {
                                st.active_child_pid = None;
                            }
                            st.tunnel_url = None;
                        }
                        if self.is_superseded_or_down(generation) {
                            return;
                        }
                    }
                }
            }

            let Some((mut child, child_pid, successful_mode, resolved_url, downgraded, ready_offset)) =
                winner
            else {
                if !self
                    .backoff_before_retry(&sup, generation, last_failure.as_deref())
                    .await
                {
                    return;
                }
                port = sup.current_public_port();
                continue;
            };

            // Check supersession / shutdown before committing status.
            let committed = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.shutting_down || st.generation != generation {
                    if st.active_child_pid == Some(child_pid) {
                        st.active_child_pid = None;
                    }
                    false
                } else {
                    st.last_spawn_mode = successful_mode;
                    st.tunnel_url = Some(resolved_url.clone());
                    st.tunnel_port = Some(port);
                    #[cfg(windows)]
                    {
                        st.adopted_pid = (child_pid > 0).then_some(child_pid);
                        st.active_child_pid = None;
                    }
                    true
                }
            };
            if !committed {
                let _ = child.start_kill();
                if child_pid > 0 {
                    send_sigkill(child_pid);
                }
                let _ = child.wait().await;
                return;
            }

            self.note_spawn_outcome_for_named_retry(&sup, successful_mode, downgraded, port);

            let mut patch = Map::new();
            patch.insert("shareUrl".into(), json!(resolved_url));
            patch.insert("tunnelPid".into(), json!(child_pid));
            patch.insert("tunnelPort".into(), json!(port));
            patch.insert("tunnelMode".into(), json!(successful_mode.as_str()));
            if let Some(warn_val) = tunnel_warning_patch_for_spawn_success(successful_mode, downgraded)
            {
                patch.insert(
                    "tunnelWarning".into(),
                    match warn_val {
                        Some(w) => json!(w),
                        None => Value::Null,
                    },
                );
            }
            if let Err(e) = update_status(&sup.home, &patch) {
                sup.log("ERROR", &format!("Failed to write status.json: {e}"));
            }

            #[cfg(windows)]
            {
                let _ = ready_offset;
                sup.log(
                    "INFO",
                    &format!(
                        "Tunnel ready: {resolved_url} (PID: {child_pid}, detached{})",
                        if downgraded { ", downgraded from named" } else { "" }
                    ),
                );
                sup.share_host
                    .note_ppm_connector_ready(&sup, child_pid, successful_mode);
                // Reap detached handle asynchronously; liveness is owned by start_tunnel_probe.
                tokio::spawn(async move {
                    let _ = child.wait().await;
                });
                sync_url_to_cloud(&sup, &resolved_url).await;
                return;
            }

            #[cfg(not(windows))]
            {
                sup.log(
                    "INFO",
                    &format!(
                        "Tunnel ready: {resolved_url} (PID: {child_pid}{})",
                        if downgraded { ", downgraded from named" } else { "" }
                    ),
                );
                sup.share_host
                    .note_ppm_connector_ready(&sup, child_pid, successful_mode);

                // Sync tunnel URL to cloud (non-blocking if unlinked / unreachable).
                sync_url_to_cloud(&sup, &resolved_url).await;

                let status_res = child.wait().await;
                let (exit_code, exit_signal) = match status_res {
                    Ok(st) => extract_exit_code_and_signal(st),
                    Err(_) => (None, "none".into()),
                };

                let (shutting_down, current_gen, dead_url) = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.active_child_pid == Some(child_pid) {
                        st.active_child_pid = None;
                    }
                    let u = if st.generation == generation {
                        st.tunnel_url.take()
                    } else {
                        Some(resolved_url.clone())
                    };
                    (st.shutting_down, st.generation, u)
                };

                if shutting_down {
                    return;
                }
                if generation != current_gen {
                    sup.log(
                        "INFO",
                        &format!(
                            "Tunnel loop gen {generation} superseded by gen {current_gen}, exiting without respawn"
                        ),
                    );
                    return;
                }

                let code_str = exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "null".into());
                let cause = cloudflared_cause(&log_path, ready_offset);
                let msg = format!(
                    "Tunnel process exited (code={code_str}, signal={exit_signal}, url={}){cause}",
                    dead_url.as_deref().unwrap_or("null")
                );
                if !self
                    .backoff_before_retry(&sup, generation, Some(&msg))
                    .await
                {
                    return;
                }
                port = sup.current_public_port();
            }
        }
    }
}

/// What the supervisor logs when it starts a tunnel instead of taking over the previous instance's (`ppm stop --kill`
/// stops cloudflared too, as every binary swap on Windows does). A named tunnel answers on the same hostname a second
/// later, so that is ordinary news; only a quick tunnel's address really changes, which is worth a warning.
fn fresh_tunnel_log(mode: Option<&str>) -> (&'static str, &'static str) {
    if mode == Some("named") {
        ("INFO", "Tunnel not taken over from the previous instance \u{2014} restarting the named tunnel (URL kept)")
    } else {
        ("WARN", "Tunnel adoption failed/skipped \u{2014} spawning FRESH tunnel (public URL will change)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_entry(pid: u32, ppid: u32, name: &str, born: u64) -> crate::win_proc_tree::reaper::ProcessEntry {
        crate::win_proc_tree::reaper::ProcessEntry {
            pid,
            ppid,
            name: name.to_owned(),
            create_time_100ns: born,
            started_at: 0,
        }
    }

    #[test]
    fn a_tunnel_is_orphaned_only_when_its_parent_is_gone_or_its_pid_was_reused() {
        let child = proc_entry(20, 10, "cloudflared", 500);
        let live_parent = proc_entry(10, 1, "ppm", 400);
        assert!(!parent_is_gone(&child, &[live_parent.clone(), child.clone()]));
        assert!(parent_is_gone(&child, &[child.clone()]), "parent missing from the list");
        let stranger = proc_entry(10, 1, "notepad", 900);
        assert!(parent_is_gone(&child, &[stranger, child.clone()]), "PID 10 reused after the child was born");
        let unknown_birth = proc_entry(10, 1, "ppm", 0);
        assert!(!parent_is_gone(&child, &[unknown_birth, child.clone()]), "unknown birth is not proof of reuse");
    }

    #[test]
    fn only_this_ppms_quick_tunnel_argv_is_reaped() {
        let home = Path::new(r"C:\Users\PC\.ppm");
        let bin = crate::network::cloudflared::cloudflared_path(home).to_string_lossy().into_owned();
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let quick = [bin.as_str(), "--config", r"C:\Users\PC\.ppm\cloudflared-quick.yml", "tunnel", "--url", "http://127.0.0.1:61868"];
        assert!(is_ppm_quick_tunnel_argv(&argv(&quick), home));

        let verbatim_bin = format!(r"\\?\{bin}");
        let verbatim = [verbatim_bin.as_str(), "--config", r"\\?\c:/users/pc/.ppm/CLOUDFLARED-QUICK.yml", "tunnel", "--url", "http://127.0.0.1:1"];
        assert!(is_ppm_quick_tunnel_argv(&argv(&verbatim), home), "verbatim prefix, case and slashes");
        let eq_form = [bin.as_str(), r"--config=C:\Users\PC\.ppm\cloudflared-quick.yml", "tunnel", "--url=http://127.0.0.1:1"];
        assert!(is_ppm_quick_tunnel_argv(&argv(&eq_form), home));

        let named = [bin.as_str(), "--config", r"C:\Users\PC\.ppm\cloudflared-named.yml", "tunnel", "run", "--token-file", "x"];
        assert!(!is_ppm_quick_tunnel_argv(&argv(&named), home), "a named tunnel is not a quick one");
        let other_home = [bin.as_str(), "--config", r"C:\Users\PC\.ppm-dev\cloudflared-quick.yml", "tunnel", "--url", "http://127.0.0.1:1"];
        assert!(!is_ppm_quick_tunnel_argv(&argv(&other_home), home), "another PPM's config");
        let foreign_bin = [r"C:\Tools\cloudflared.exe", "--config", r"C:\Users\PC\.ppm\cloudflared-quick.yml", "tunnel", "--url", "http://127.0.0.1:1"];
        assert!(!is_ppm_quick_tunnel_argv(&argv(&foreign_bin), home), "the user's own cloudflared");
        let no_url = [bin.as_str(), "--config", r"C:\Users\PC\.ppm\cloudflared-quick.yml", "tunnel", "list"];
        assert!(!is_ppm_quick_tunnel_argv(&argv(&no_url), home));
        assert!(!is_ppm_quick_tunnel_argv(&[], home));
    }

    #[test]
    fn a_fresh_named_tunnel_is_news_and_only_a_quick_one_warns_that_its_url_changes() {
        let (level, line) = fresh_tunnel_log(Some("named"));
        assert_eq!(level, "INFO");
        assert!(line.contains("URL kept") && !line.contains("will change"), "{line}");
        for mode in [None, Some("quick")] {
            let (level, line) = fresh_tunnel_log(mode);
            assert_eq!(level, "WARN");
            assert!(line.contains("public URL will change"), "{line}");
        }
    }

    #[test]
    fn the_supervisor_reads_the_same_profile_database_as_the_server_in_either_kind_of_folder() {
        use crate::storage::{db_file_name_in, HomeKind};
        let home = Path::new("/h");
        for kind in [HomeKind::RsHome, HomeKind::TsHome] {
            for profile in [None, Some("dev")] {
                let want = home.join(db_file_name_in(kind, profile).unwrap());
                assert_eq!(supervisor_db_path_in(kind, home, profile).unwrap(), want, "{kind:?} {profile:?}");
            }
        }
        // In PPM 0.27's folder a profile never reads 0.27's own `ppm.<profile>.db`.
        assert_eq!(supervisor_db_path_in(HomeKind::TsHome, home, Some("dev")).unwrap(), home.join("ppm-rs.dev.db"));
    }

    #[test]
    fn only_connectors_that_can_take_review_requests_count_as_leftovers() {
        const BIN: &str = "/h/.ppm-rs/bin/cloudflared";
        let is = |argv: &[&str]| is_share_tunnel(&argv.iter().map(|a| a.to_string()).collect::<Vec<_>>(), BIN, Some(4001));
        assert!(is(&[BIN, "--config", "c.yml", "tunnel", "run", "--token-file", "t"]));
        assert!(is(&["/bin/sh", BIN, "--config", "c.yml", "tunnel", "run"]));
        assert!(is(&[BIN, "--config", "c.yml", "tunnel", "--url", "http://127.0.0.1:4001"]));
        // Port Forwarding of any server of this folder.
        assert!(!is(&[BIN, "--config", "c.yml", "tunnel", "--url", "http://127.0.0.1:5173"]));
        assert!(!is(&[BIN, "tunnel", "route", "dns", "x", "y"]));
        // A shell or an editor whose command line only mentions it, and another folder's cloudflared.
        assert!(!is(&["zsh", "-c", "/h/.ppm-rs/bin/cloudflared tunnel run"]));
        assert!(!is(&["rg", "-n", BIN, "tunnel", "run"]));
        assert!(!is(&["/h/.ppm/bin/cloudflared", "tunnel", "run"]));
        assert!(!is_share_tunnel(&[BIN, "tunnel", "--url", "http://127.0.0.1:4001"].map(String::from), BIN, None));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn leftovers_are_gone_when_it_returns_even_ones_that_ignore_sigterm() {
        let dir = tempfile::tempdir().unwrap();
        let bin = cloudflared_path(dir.path());
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        crate::test_fake_script::write_fake_script(&bin, "#!/bin/sh\ntrap '' TERM\necho up > \"$0.$$\"\nwhile :; do sleep 0.05; done\n");
        let start = |args: &[&str]| std::process::Command::new(&bin).args(args).spawn().unwrap();
        let mut named = start(&["tunnel", "run", "--token-file", "t"]);
        let mut quick = start(&["tunnel", "--url", "http://127.0.0.1:4001"]);
        let mut forward = start(&["tunnel", "--url", "http://127.0.0.1:5173"]);
        for pid in [named.id(), quick.id(), forward.id()] {
            let up = PathBuf::from(format!("{}.{pid}", bin.display()));
            for _ in 0..200 {
                if up.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(up.exists());
        }

        assert_eq!(stop_leftover_share_tunnels(dir.path(), Some(4001)).await, 2);
        assert!(!is_pid_running(named.id()) && !is_pid_running(quick.id()));
        assert!(is_pid_running(forward.id()));
        let _ = forward.kill();
        for child in [&mut named, &mut quick, &mut forward] {
            let _ = child.wait();
        }
    }

    #[test]
    fn read_tunnel_config_fresh_defaults_enabled_when_db_or_row_absent_and_errors_on_corrupt_db() {
        let dir = tempfile::tempdir().unwrap();
        // 1. No ppm-rs.db at all -> defaults to enabled=true, mode=quick
        let c1 = read_tunnel_config_fresh(dir.path(), None).unwrap();
        assert!(c1.enabled);
        assert_eq!(c1.mode, "quick");

        // 2. Empty sqlite DB (no settings table yet) -> defaults to enabled=true
        let db_path = dir.path().join("ppm-rs.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        drop(conn);
        let c2 = read_tunnel_config_fresh(dir.path(), None).unwrap();
        assert!(c2.enabled);
        assert_eq!(c2.mode, "quick");

        // 3. settings table without tunnel row -> defaults to enabled=true
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)", [])
            .unwrap();
        let c3 = read_tunnel_config_fresh(dir.path(), None).unwrap();
        assert!(c3.enabled);

        // 4. Explicit enabled=false -> false
        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('tunnel', '{\"enabled\":false}')",
            [],
        )
        .unwrap();
        let c4 = read_tunnel_config_fresh(dir.path(), None).unwrap();
        assert!(!c4.enabled);

        // 5. Full named config
        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('tunnel', ?1)",
            [json!({
                "enabled": true,
                "mode": "named",
                "namedTunnelToken": "tok-abc",
                "namedTunnelHostname": "ppm.example.com",
                "zoneID": "a".repeat(32),
                "accountID": "b".repeat(32),
            })
            .to_string()],
        )
        .unwrap();
        drop(conn);
        let c5 = read_tunnel_config_fresh(dir.path(), None).unwrap();
        assert!(c5.enabled);
        assert_eq!(c5.mode, "named");
        assert_eq!(c5.hostname.as_deref(), Some("ppm.example.com"));
        assert_eq!(c5.token.as_deref(), Some("tok-abc"));

        // 6. Contradictory profile DB: default enabled=true, dev profile ppm.dev.db enabled=false
        let dev_db_path = dir.path().join("ppm.dev.db");
        let dev_conn = rusqlite::Connection::open(&dev_db_path).unwrap();
        dev_conn
            .execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)", [])
            .unwrap();
        dev_conn
            .execute(
                "INSERT INTO settings (key, value) VALUES ('tunnel', '{\"enabled\":false}')",
                [],
            )
            .unwrap();
        drop(dev_conn);
        let c_dev = read_tunnel_config_fresh(dir.path(), Some("dev")).unwrap();
        assert!(!c_dev.enabled, "dev profile must read ppm.dev.db, not ppm-rs.db");
        assert!(read_tunnel_config_fresh(dir.path(), None).unwrap().enabled);

        // 7. Invalid profile name -> Err (never escapes home)
        assert!(read_tunnel_config_fresh(dir.path(), Some("../escape")).is_err());

        // 8. Corrupt DB file -> Err (startup fails closed to enabled=false)
        fs::write(&db_path, b"not a valid sqlite database file").unwrap();
        assert!(read_tunnel_config_fresh(dir.path(), None).is_err());

        // 9. Permission error on directory stat -> Err (never misread as absent DB -> enabled=true)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = tempfile::tempdir().unwrap();
            let sub = locked.path().join("restricted");
            fs::create_dir(&sub).unwrap();
            // Create a DB with enabled=false inside the restricted directory.
            let sub_db = sub.join("ppm-rs.db");
            let sc = rusqlite::Connection::open(&sub_db).unwrap();
            sc.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)", [])
                .unwrap();
            sc.execute(
                "INSERT INTO settings (key, value) VALUES ('tunnel', '{\"enabled\":false}')",
                [],
            )
            .unwrap();
            drop(sc);
            fs::set_permissions(&sub, fs::Permissions::from_mode(0o000)).unwrap();
            let res = read_tunnel_config_fresh(&sub, None);
            // Restore permissions before asserting so tempdir always cleans up.
            fs::set_permissions(&sub, fs::Permissions::from_mode(0o700)).unwrap();
            // Skip assertion only when running as root (uid 0 bypasses DAC permissions).
            if rustix::process::geteuid().as_raw() != 0 {
                assert!(
                    res.is_err(),
                    "metadata EACCES must fail closed (Err), not default to enabled=true; got {res:?}"
                );
            }
        }
    }

    #[test]
    fn build_tunnel_attempts_and_warning_patches_match_ts() {
        let dir = tempfile::tempdir().unwrap();
        let quick_cfg = resolve_tunnel_config(None);
        let quick_attempts =
            build_tunnel_attempts(dir.path(), &quick_cfg, 8080, &PpmConnectorRoutes::default())
                .unwrap();
        assert_eq!(quick_attempts.len(), 1);
        assert_eq!(quick_attempts[0].mode, TunnelMode::Quick);
        assert_eq!(quick_attempts[0].readiness, ReadinessKind::QuickUrl);

        let named_cfg = resolve_tunnel_config(Some(&json!({
            "enabled": true,
            "mode": "named",
            "namedTunnelToken": "secret-tok-12345",
            "namedTunnelHostname": "ppm.example.com",
            "zoneID": "a".repeat(32),
            "accountID": "b".repeat(32),
        })));
        let named_attempts =
            build_tunnel_attempts(dir.path(), &named_cfg, 8080, &PpmConnectorRoutes::default())
                .unwrap();
        assert_eq!(named_attempts.len(), 2);
        assert_eq!(named_attempts[0].mode, TunnelMode::Named);
        assert_eq!(named_attempts[0].readiness, ReadinessKind::NamedReady);
        assert!(!named_attempts[0]
            .args
            .iter()
            .any(|a| a.contains("secret-tok-12345")));
        assert_eq!(named_attempts[1].mode, TunnelMode::Quick);

        assert_eq!(
            tunnel_warning_patch_for_spawn_success(TunnelMode::Quick, true),
            Some(Some(NAMED_WARNING_DOWNGRADED))
        );
        assert_eq!(
            tunnel_warning_patch_for_spawn_success(TunnelMode::Quick, false),
            Some(None)
        );
        assert_eq!(
            tunnel_warning_patch_for_spawn_success(TunnelMode::Named, false),
            None
        );
    }

    #[test]
    fn decide_named_probe_action_state_machine_matches_ts() {
        let mut st = NamedProbeState {
            fail_count: 0,
            restart_attempted: false,
        };
        // Tick 1: watch (no early warn)
        let d1 = decide_named_probe_action(false, st, 4, 2);
        assert_eq!(d1.action, NamedProbeAction::Watch { warn_early: false });
        st = d1.next_state;

        // Tick 2: watch (warn_early = true)
        let d2 = decide_named_probe_action(false, st, 4, 2);
        assert_eq!(d2.action, NamedProbeAction::Watch { warn_early: true });
        st = d2.next_state;

        // Tick 3: watch (warn_early = false again)
        let d3 = decide_named_probe_action(false, st, 4, 2);
        assert_eq!(d3.action, NamedProbeAction::Watch { warn_early: false });
        st = d3.next_state;

        // Tick 4: threshold -> restart-once, arms restart_attempted
        let d4 = decide_named_probe_action(false, st, 4, 2);
        assert_eq!(d4.action, NamedProbeAction::RestartOnce);
        assert_eq!(
            d4.next_state,
            NamedProbeState {
                fail_count: 0,
                restart_attempted: true
            }
        );
        st = d4.next_state;

        // Next 4 failures -> warn-and-stop (never restarts again)
        for _ in 0..3 {
            st = decide_named_probe_action(false, st, 4, 2).next_state;
        }
        let d_stop = decide_named_probe_action(false, st, 4, 2);
        assert_eq!(d_stop.action, NamedProbeAction::WarnAndStop);
        assert!(d_stop.next_state.restart_attempted);

        // Confirmed healthy -> resets both counters
        let d_ok = decide_named_probe_action(true, d_stop.next_state, 4, 2);
        assert_eq!(d_ok.action, NamedProbeAction::Healthy);
        assert_eq!(
            d_ok.next_state,
            NamedProbeState {
                fail_count: 0,
                restart_attempted: false
            }
        );
    }

    #[test]
    fn public_hostname_is_ours_and_retry_ladder_and_pgrep_pattern() {
        assert!(public_hostname_is_ours(Some("abc"), Some("abc")));
        assert!(!public_hostname_is_ours(Some("other"), Some("abc")));
        assert!(!public_hostname_is_ours(None, Some("abc")));
        assert!(public_hostname_is_ours(None, None));
        assert!(public_hostname_is_ours(Some("anything"), None));

        assert_eq!(
            next_named_retry_delay_ms(0, &DEFAULT_NAMED_RETRY_DELAYS_MS),
            Some(60_000)
        );
        assert_eq!(
            next_named_retry_delay_ms(1, &DEFAULT_NAMED_RETRY_DELAYS_MS),
            Some(300_000)
        );
        assert_eq!(
            next_named_retry_delay_ms(2, &DEFAULT_NAMED_RETRY_DELAYS_MS),
            Some(900_000)
        );
        assert_eq!(
            next_named_retry_delay_ms(3, &DEFAULT_NAMED_RETRY_DELAYS_MS),
            None
        );

        let pat = orphaned_tunnel_pgrep_pattern("/home/u/.ppm/bin/cloudflared");
        assert_eq!(pat, "/home/u/.ppm/bin/cloudflared.*tunnel (run|--url)");
        let re = Regex::new(&pat).unwrap();
        assert!(re.is_match("/home/u/.ppm/bin/cloudflared --config x tunnel --url http://127.0.0.1:8080"));
        assert!(re.is_match("/home/u/.ppm/bin/cloudflared --config x tunnel run --token-file y"));
        assert!(!re.is_match("/home/u/.ppm/bin/cloudflared tunnel login"));
        assert!(!re.is_match("/home/u/.ppm/bin/cloudflared tunnel create ppm-host"));
        assert!(!re.is_match("/home/u/.ppm/bin/cloudflared tunnel route dns ppm-host ppm.ex.com"));
        assert!(!re.is_match("/home/u/.ppm/bin/cloudflared tunnel token ppm-host"));
    }

    #[test]
    fn last_cloudflared_error_filters_visitor_lines_redacts_urls_and_drops_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("cloudflared.log");

        // Visitor lines ignored, prefers error= line, redacts URLs
        let content = concat!(
            "2026-12-03T10:00:00Z ERR generic failure\n",
            "2026-12-03T10:00:01Z ERR Request failed error=\"dial https://api.trycloudflare.com/x: refused\"\n",
            "2026-12-03T10:00:02Z ERR visitor error dest=http://127.0.0.1:8080/secret?token=abc cfRay=123\n",
        );
        fs::write(&log, content).unwrap();
        let err = last_cloudflared_error(&log, 0).unwrap();
        assert_eq!(err, "Request failed error=\"dial <url> refused\"");

        // Secret keyword suppressed
        fs::write(&log, "2026-12-03T10:00:03Z ERR invalid token provided error=bad_token\n").unwrap();
        assert_eq!(last_cloudflared_error(&log, 0), None);

        // Long 40+ base64 blob suppressed
        let blob = "A".repeat(44);
        fs::write(&log, format!("2026-12-03T10:00:04Z ERR error={blob}\n")).unwrap();
        assert_eq!(last_cloudflared_error(&log, 0), None);

        // Offset anchoring skips stale earlier ERR lines
        let stale = "2026-12-03T10:00:00Z ERR old failure error=stale\n";
        let fresh = "2026-12-03T10:00:05Z INF healthy startup\n";
        fs::write(&log, format!("{stale}{fresh}")).unwrap();
        assert_eq!(last_cloudflared_error(&log, stale.len() as u64), None);
    }

    #[tokio::test]
    async fn wait_for_log_line_anchors_to_offset_and_skips_api_trycloudflare() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("cloudflared.log");
        let stale = "2026-12-03 INF https://stale-old-url.trycloudflare.com\n";
        fs::write(&log, stale).unwrap();
        let offset = stale.len() as u64;

        let log_writer = log.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            let mut f = OpenOptions::new().append(true).open(&log_writer).unwrap();
            use std::io::Write;
            writeln!(f, "INF contacting https://api.trycloudflare.com").unwrap();
            writeln!(f, "INF +---------------------------------------+").unwrap();
            writeln!(f, "INF |  https://fresh-live-99.trycloudflare.com  |").unwrap();
        });

        let found = wait_for_log_line(
            &log,
            ReadinessKind::QuickUrl,
            offset,
            2_000,
            20,
            || None,
            || false,
        )
        .await
        .unwrap();
        assert_eq!(found, "https://fresh-live-99.trycloudflare.com");
    }
}
