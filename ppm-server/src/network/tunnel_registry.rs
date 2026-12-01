use crate::network::{
    tailscale_cli::run_command_timeout,
    tunnel_spawn::ActiveTunnelInfo,
};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const CACHE_TTL: Duration = Duration::from_millis(4000);
const CLOCK_TICKS_PER_SEC: f64 = 100.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelSource {
    External,
    Ppm,
    App,
}

impl TunnelSource {
    fn rank(self) -> u8 {
        match self {
            TunnelSource::External => 0,
            TunnelSource::Ppm => 1,
            TunnelSource::App => 2,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            TunnelSource::External => "external",
            TunnelSource::Ppm => "ppm",
            TunnelSource::App => "app",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TunnelEntry {
    pub pid: u32,
    pub port: Option<u16>,
    pub url: Option<String>,
    pub source: TunnelSource,
    pub protected: bool,
    pub started_at: Option<i64>,
    pub identity: Option<String>,
    /// `None` = field omitted in JSON; `Some(None)` = `"runRef": null`; `Some(Some(s))` = `"runRef": s`.
    pub run_ref: Option<Option<String>>,
}

impl TunnelEntry {
    pub fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("pid".into(), json!(self.pid));
        obj.insert("port".into(), json!(self.port));
        obj.insert("url".into(), json!(self.url));
        obj.insert("source".into(), json!(self.source.as_str()));
        obj.insert("protected".into(), json!(self.protected));
        obj.insert("status".into(), json!("running"));
        if let Some(started_at) = self.started_at {
            obj.insert("startedAt".into(), json!(started_at));
        }
        if let Some(identity) = &self.identity {
            obj.insert("identity".into(), json!(identity));
        }
        if let Some(run_ref) = &self.run_ref {
            obj.insert("runRef".into(), json!(run_ref));
        }
        Value::Object(obj)
    }
}

#[derive(Clone, Debug, Default)]
pub struct AppShare {
    pub share_url: Option<String>,
    pub tunnel_pid: Option<u32>,
    pub server_port: Option<u16>,
    pub share_host_tunnel_pid: Option<u32>,
    pub share_host_url: Option<String>,
}

pub fn read_app_share(home: &Path, server_port: Option<u16>) -> AppShare {
    let mut app = AppShare {
        server_port,
        ..Default::default()
    };
    let status_file = home.join("status.json");
    if let Ok(raw) = fs::read_to_string(status_file) {
        if let Ok(s) = serde_json::from_str::<Value>(&raw) {
            app.share_url = s.get("shareUrl").and_then(|v| v.as_str()).map(str::to_owned);
            app.tunnel_pid = s
                .get("tunnelPid")
                .and_then(|v| v.as_u64())
                .and_then(|n| u32::try_from(n).ok());
            app.share_host_tunnel_pid = s
                .get("shareHostTunnelPid")
                .and_then(|v| v.as_u64())
                .and_then(|n| u32::try_from(n).ok());
            app.share_host_url = s
                .get("shareHostUrl")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
        }
    }
    app
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ParsedCmdline {
    pub target_port: Option<u16>,
    pub metrics_addr: Option<String>,
    pub run_ref: Option<String>,
}

fn tokenize(cmdline: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#""([^"]*)"|'([^']*)'|(\S+)"#).unwrap());
    re.captures_iter(cmdline)
        .map(|cap| {
            cap.get(1)
                .or_else(|| cap.get(2))
                .or_else(|| cap.get(3))
                .map(|m| m.as_str().to_owned())
                .unwrap_or_default()
        })
        .collect()
}

fn port_from_url_value(value: &str) -> Option<u16> {
    static SCHEME: OnceLock<Regex> = OnceLock::new();
    static PORT: OnceLock<Regex> = OnceLock::new();
    let stripped = SCHEME
        .get_or_init(|| Regex::new(r"(?i)^[a-z]+://").unwrap())
        .replace(value, "");
    let cap = PORT
        .get_or_init(|| Regex::new(r":(\d{1,5})(?:/|$)").unwrap())
        .captures(&stripped)?;
    let port: u16 = cap.get(1)?.as_str().parse().ok()?;
    (port >= 1).then_some(port)
}

pub fn parse_cloudflared_cmdline(cmdline: &str) -> ParsedCmdline {
    let argv = tokenize(cmdline);
    let mut parsed = ParsedCmdline::default();
    for i in 0..argv.len() {
        let arg = argv[i].as_str();
        if arg == "--url" || arg == "-url" {
            if let Some(v) = argv.get(i + 1).filter(|s| !s.starts_with('-')) {
                parsed.target_port = port_from_url_value(v);
            }
        } else if let Some(v) = arg.strip_prefix("--url=") {
            parsed.target_port = port_from_url_value(v);
        } else if arg == "--metrics" {
            if let Some(v) = argv.get(i + 1).filter(|s| !s.starts_with('-')) {
                parsed.metrics_addr = Some(v.clone());
            }
        } else if let Some(v) = arg.strip_prefix("--metrics=") {
            parsed.metrics_addr = Some(v.to_owned());
        } else if arg == "run" {
            if let Some(v) = argv.get(i + 1).filter(|s| !s.starts_with('-')) {
                parsed.run_ref = Some(v.clone());
            }
        }
    }
    parsed
}

pub fn extract_metrics_port(metrics_addr: Option<&str>) -> Option<u16> {
    let addr = metrics_addr?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let cap = RE
        .get_or_init(|| Regex::new(r":(\d{1,5})$").unwrap())
        .captures(addr)?;
    let port: u16 = cap.get(1)?.as_str().parse().ok()?;
    (port >= 1).then_some(port)
}

pub fn parse_quick_tunnel_response(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let hostname = v.get("hostname")?.as_str()?;
    static RE: OnceLock<Regex> = OnceLock::new();
    if !RE
        .get_or_init(|| Regex::new(r"(?i)^[a-z0-9-]+\.trycloudflare\.com$").unwrap())
        .is_match(hostname)
    {
        return None;
    }
    Some(format!("https://{hostname}"))
}

pub fn is_app_tunnel(entry: &TunnelEntry, app: &AppShare) -> bool {
    if app.tunnel_pid.is_some_and(|p| p == entry.pid) {
        return true;
    }
    if app.share_host_tunnel_pid.is_some_and(|p| p == entry.pid) {
        return true;
    }
    if let (Some(share_url), Some(url)) = (&app.share_url, &entry.url) {
        if share_url == url {
            return true;
        }
    }
    if entry.source == TunnelSource::Ppm {
        return false;
    }
    if app.server_port.is_some_and(|p| entry.port == Some(p)) {
        return true;
    }
    false
}

pub fn merge_tunnel_sources(external: Vec<TunnelEntry>, ppm: Vec<TunnelEntry>) -> Vec<TunnelEntry> {
    let mut order: Vec<u32> = Vec::new();
    let mut by_pid: HashMap<u32, TunnelEntry> = HashMap::new();
    for entry in external.into_iter().chain(ppm.into_iter()) {
        if let Some(existing) = by_pid.get(&entry.pid).cloned() {
            let (winner, other) = if entry.source.rank() >= existing.source.rank() {
                (entry, existing)
            } else {
                (existing, entry)
            };
            let merged = TunnelEntry {
                pid: winner.pid,
                port: winner.port.or(other.port),
                url: winner.url.or(other.url),
                source: winner.source,
                protected: winner.protected,
                started_at: winner.started_at.or(other.started_at),
                identity: winner.identity.or(other.identity),
                run_ref: match (winner.run_ref, other.run_ref) {
                    (Some(Some(v)), _) => Some(Some(v)),
                    (_, Some(Some(v))) => Some(Some(v)),
                    (Some(None), _) | (_, Some(None)) => Some(None),
                    (None, None) => None,
                },
            };
            by_pid.insert(merged.pid, merged);
        } else {
            order.push(entry.pid);
            by_pid.insert(entry.pid, entry);
        }
    }
    order
        .into_iter()
        .filter_map(|pid| by_pid.remove(&pid))
        .collect()
}

#[derive(Clone, Debug)]
struct RawProc {
    pid: u32,
    cmdline: String,
    identity: String,
}

fn read_proc_stat_start_ticks_and_ppid(pid: u32) -> Option<(u32, u64)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close = stat.rfind(')')?;
    let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    let ppid: u32 = fields.get(1)?.parse().ok()?;
    let start_ticks: u64 = fields.get(19)?.parse().ok()?;
    Some((ppid, start_ticks))
}

fn enumerate_cloudflared_proc() -> Result<Vec<RawProc>, String> {
    let entries = fs::read_dir("/proc").map_err(|e| e.to_string())?;
    let stat_content = fs::read_to_string("/proc/stat").map_err(|e| e.to_string())?;
    let btime_sec: f64 = stat_content
        .lines()
        .find_map(|l| l.strip_prefix("btime "))
        .and_then(|v| v.trim().parse::<f64>().ok())
        .unwrap_or(0.0);
    let boot_time_ms = btime_sec * 1000.0;

    static CF_RE: OnceLock<Regex> = OnceLock::new();
    let cf_re = CF_RE.get_or_init(|| Regex::new(r"(^|/)cloudflared(\s|$)").unwrap());

    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if !name_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name_str.parse::<u32>() else { continue };
        let Some((_, start_ticks)) = read_proc_stat_start_ticks_and_ppid(pid) else {
            continue;
        };
        let Ok(cmdline_bytes) = fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let args = cmdline_bytes
            .split(|&b| b == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part))
            .collect::<Vec<_>>()
            .join(" ");
        if !cf_re.is_match(&args) {
            continue;
        }
        let started_ms = (boot_time_ms + (start_ticks as f64 / CLOCK_TICKS_PER_SEC) * 1000.0) as i64;
        let identity = DateTime::<Utc>::from_timestamp_millis(started_ms)
            .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
            .unwrap_or_default();
        out.push(RawProc {
            pid,
            cmdline: args,
            identity,
        });
    }
    Ok(out)
}

pub fn is_cloudflared_pid(pid: u32) -> bool {
    if pid < 1 {
        return false;
    }
    let Ok(comm) = fs::read_to_string(format!("/proc/{pid}/comm")) else {
        return false;
    };
    let trimmed = comm.trim();
    Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        == Some("cloudflared")
}

pub fn kill_process_tree(root_pid: u32) {
    let mut ppid_of: HashMap<u32, u32> = HashMap::new();
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else { continue };
            if !name_str.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if let Ok(pid) = name_str.parse::<u32>() {
                if let Some((ppid, _)) = read_proc_stat_start_ticks_and_ppid(pid) {
                    ppid_of.insert(pid, ppid);
                }
            }
        }
    }
    let mut pids = vec![root_pid];
    let mut i = 0;
    while i < pids.len() {
        let parent = pids[i];
        for (&child, &ppid) in &ppid_of {
            if ppid == parent && !pids.contains(&child) {
                pids.push(child);
            }
        }
        i += 1;
    }
    for pid in pids {
        if let Some(raw) = rustix::process::Pid::from_raw(pid as i32) {
            let _ = rustix::process::kill_process(raw, rustix::process::Signal::KILL);
        }
    }
}

async fn pid_loopback_ports(pid: u32) -> Vec<u16> {
    let r = run_command_timeout(
        &[
            "lsof".into(),
            "-nP".into(),
            "-iTCP".into(),
            "-sTCP:LISTEN".into(),
            "-a".into(),
            "-p".into(),
            pid.to_string(),
        ],
        5000,
    )
    .await;
    if r.timed_out {
        return Vec::new();
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?:127\.0\.0\.1|\[::1\]):(\d+)\b").unwrap());
    let mut ports = HashSet::new();
    for line in r.stdout.lines() {
        if let Some(cap) = re.captures(line) {
            if let Some(p) = cap.get(1).and_then(|m| m.as_str().parse::<u16>().ok()) {
                ports.insert(p);
            }
        }
    }
    ports.into_iter().collect()
}

async fn probe_quicktunnel(port: u16) -> Option<String> {
    let fut = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        let req = format!(
            "GET /quicktunnel HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.ok()?;
        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).await.ok()?;
        let status: u16 = status_line.split_whitespace().nth(1)?.parse().ok()?;
        if !(200..300).contains(&status) {
            return None;
        }
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.ok()? == 0 || line == "\r\n" || line == "\n" {
                break;
            }
        }
        let mut body = Vec::new();
        reader.take(65536).read_to_end(&mut body).await.ok()?;
        parse_quick_tunnel_response(&String::from_utf8_lossy(&body))
    };
    tokio::time::timeout(Duration::from_secs(2), fut)
        .await
        .ok()
        .flatten()
}

async fn recover_url(pid: u32, metrics_addr: Option<&str>) -> Option<String> {
    let mut candidates = Vec::new();
    if let Some(p) = extract_metrics_port(metrics_addr) {
        candidates.push(p);
    }
    for p in pid_loopback_ports(pid).await {
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    }
    for port in candidates {
        if let Some(url) = probe_quicktunnel(port).await {
            return Some(url);
        }
    }
    None
}

#[derive(Default)]
struct CacheInner {
    cache: Option<(Instant, Vec<TunnelEntry>)>,
    last_good: Option<Vec<TunnelEntry>>,
    url_by_pid: HashMap<u32, String>,
    generation: u64,
}

#[derive(Clone, Default)]
pub struct TunnelRegistry {
    inner: Arc<Mutex<CacheInner>>,
}

pub struct TunnelListing {
    pub tunnels: Vec<TunnelEntry>,
    pub scan_failed: bool,
}

impl TunnelRegistry {
    pub fn invalidate(&self) {
        let mut g = self.inner.lock().unwrap();
        g.cache = None;
        g.generation += 1;
    }

    pub async fn list(
        &self,
        ppm_tunnels: Vec<ActiveTunnelInfo>,
        app: AppShare,
        force: bool,
    ) -> TunnelListing {
        let gen = {
            let g = self.inner.lock().unwrap();
            if !force {
                if let Some((at, data)) = &g.cache {
                    if at.elapsed() < CACHE_TTL {
                        return TunnelListing {
                            tunnels: data.clone(),
                            scan_failed: false,
                        };
                    }
                }
            }
            g.generation
        };

        let ppm: Vec<TunnelEntry> = ppm_tunnels
            .into_iter()
            .map(|t| TunnelEntry {
                pid: t.pid,
                port: Some(t.port),
                url: Some(t.url),
                source: TunnelSource::Ppm,
                protected: false,
                started_at: Some(t.started_at),
                identity: None,
                run_ref: None,
            })
            .collect();

        let raw = match tokio::task::spawn_blocking(enumerate_cloudflared_proc).await {
            Ok(Ok(list)) => list,
            _ => {
                let g = self.inner.lock().unwrap();
                let last = g
                    .last_good
                    .clone()
                    .or_else(|| g.cache.as_ref().map(|(_, d)| d.clone()))
                    .unwrap_or_default();
                let own: HashSet<u32> = ppm.iter().map(|t| t.pid).collect();
                let external: Vec<TunnelEntry> = last
                    .into_iter()
                    .filter(|e| e.source != TunnelSource::Ppm && !own.contains(&e.pid))
                    .collect();
                return TunnelListing {
                    tunnels: merge_tunnel_sources(external, ppm),
                    scan_failed: true,
                };
            }
        };

        let mut metrics_by_pid = HashMap::new();
        let external: Vec<TunnelEntry> = raw
            .into_iter()
            .map(|p| {
                let parsed = parse_cloudflared_cmdline(&p.cmdline);
                metrics_by_pid.insert(p.pid, parsed.metrics_addr);
                TunnelEntry {
                    pid: p.pid,
                    port: parsed.target_port,
                    url: None,
                    source: TunnelSource::External,
                    protected: false,
                    started_at: None,
                    identity: Some(p.identity),
                    run_ref: Some(parsed.run_ref),
                }
            })
            .collect();

        let mut merged = merge_tunnel_sources(external, ppm);

        for entry in &mut merged {
            if is_app_tunnel(entry, &app) {
                entry.source = TunnelSource::App;
                entry.protected = true;
                if entry.url.is_none() {
                    entry.url = if app.share_host_tunnel_pid == Some(entry.pid) {
                        app.share_host_url.clone()
                    } else {
                        app.share_url.clone()
                    };
                }
            }
        }

        let live_pids: HashSet<u32> = merged.iter().map(|e| e.pid).collect();
        let cached_urls: HashMap<u32, String> = {
            let mut g = self.inner.lock().unwrap();
            g.url_by_pid.retain(|pid, _| live_pids.contains(pid));
            g.url_by_pid.clone()
        };

        let mut recovered = Vec::new();
        for entry in &mut merged {
            if entry.url.is_some() {
                continue;
            }
            if let Some(u) = cached_urls.get(&entry.pid) {
                entry.url = Some(u.clone());
                continue;
            }
            let metrics = metrics_by_pid.get(&entry.pid).and_then(|o| o.as_deref());
            if let Some(u) = recover_url(entry.pid, metrics).await {
                recovered.push((entry.pid, u.clone()));
                entry.url = Some(u);
            }
        }

        {
            let mut g = self.inner.lock().unwrap();
            for (pid, u) in recovered {
                g.url_by_pid.insert(pid, u);
            }
            if g.generation == gen {
                g.last_good = Some(merged.clone());
                g.cache = Some((Instant::now(), merged.clone()));
            }
        }

        TunnelListing {
            tunnels: merged,
            scan_failed: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cloudflared_cmdline_safely() {
        let p = parse_cloudflared_cmdline(
            "/usr/bin/cloudflared tunnel --url http://127.0.0.1:4123 --metrics=127.0.0.1:20245 --token secret-jwt",
        );
        assert_eq!(p.target_port, Some(4123));
        assert_eq!(p.metrics_addr.as_deref(), Some("127.0.0.1:20245"));
        assert_eq!(p.run_ref, None);
        assert_eq!(extract_metrics_port(p.metrics_addr.as_deref()), Some(20245));

        let named = parse_cloudflared_cmdline("cloudflared tunnel run my-named-tunnel");
        assert_eq!(named.run_ref.as_deref(), Some("my-named-tunnel"));

        let tok = parse_cloudflared_cmdline("cloudflared tunnel run --token supersecret");
        assert_eq!(tok.run_ref, None);
    }

    #[test]
    fn parses_quicktunnel_json_and_protects_app() {
        assert_eq!(
            parse_quick_tunnel_response(r#"{"hostname":"foo-bar.trycloudflare.com"}"#),
            Some("https://foo-bar.trycloudflare.com".into())
        );
        assert_eq!(
            parse_quick_tunnel_response(r#"{"hostname":"evil.example.com"}"#),
            None
        );

        let entry = TunnelEntry {
            pid: 99,
            port: Some(8080),
            url: None,
            source: TunnelSource::External,
            protected: false,
            started_at: None,
            identity: None,
            run_ref: None,
        };
        let app = AppShare {
            server_port: Some(8080),
            ..Default::default()
        };
        assert!(is_app_tunnel(&entry, &app));
    }
}
