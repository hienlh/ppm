//! WebRTC MediaMTX relay lifecycle, pinned catalog, atomic single-flight installer/uninstaller,
//! ticket-addressed loopback WHEP registry and HTTP proxy (`mediamtx-catalog.ts`,
//! `mediamtx-paths.ts`, `mediamtx-config.ts`, `mediamtx-process.ts`,
//! `mediamtx-install.service.ts`, `remote-desktop-whep-registry.ts`).
use super::host::{node_arch, node_platform};
use crate::storage::platform_win;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    net::{Ipv4Addr, SocketAddrV4, TcpListener as StdTcpListener, UdpSocket as StdUdpSocket},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command,
    sync::Notify,
};

pub const MEDIAMTX_VERSION: &str = "1.21.1";
const RELEASE_BASE: &str = "https://github.com/bluenviron/mediamtx/releases/download/v1.21.1";
pub const MAX_SDP_BYTES: usize = 64 * 1024;
const MAX_WHEP_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct MediamtxAsset {
    pub file: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub is_zip: bool,
}

pub fn mediamtx_asset(platform: &str, arch: &str) -> Option<MediamtxAsset> {
    match (platform, arch) {
        ("linux", "x64") => Some(MediamtxAsset {
            file: "mediamtx_v1.21.1_linux_amd64.tar.gz",
            url: "https://github.com/bluenviron/mediamtx/releases/download/v1.21.1/mediamtx_v1.21.1_linux_amd64.tar.gz",
            sha256: "653abc672a3e693f8d3b2717752492fdcfb8072291ec108d03d3dd857411b0ee",
            is_zip: false,
        }),
        ("linux", "arm64") => Some(MediamtxAsset {
            file: "mediamtx_v1.21.1_linux_arm64.tar.gz",
            url: "https://github.com/bluenviron/mediamtx/releases/download/v1.21.1/mediamtx_v1.21.1_linux_arm64.tar.gz",
            sha256: "6a3aa635fb60ea9b8d566ec306f0a42ff1b6b52a3942bc2baffbe55880d4c3dd",
            is_zip: false,
        }),
        ("darwin", "x64") => Some(MediamtxAsset {
            file: "mediamtx_v1.21.1_darwin_amd64.tar.gz",
            url: "https://github.com/bluenviron/mediamtx/releases/download/v1.21.1/mediamtx_v1.21.1_darwin_amd64.tar.gz",
            sha256: "be403a36d2225668ea695cbd2c784109bc23ef9a32f886837e43c920b6818813",
            is_zip: false,
        }),
        ("darwin", "arm64") => Some(MediamtxAsset {
            file: "mediamtx_v1.21.1_darwin_arm64.tar.gz",
            url: "https://github.com/bluenviron/mediamtx/releases/download/v1.21.1/mediamtx_v1.21.1_darwin_arm64.tar.gz",
            sha256: "25e20ed41611f1f3103b8359585210b29b11b69fa0d9e11bd11b92f7bbcb42ef",
            is_zip: false,
        }),
        ("win32", "x64") => Some(MediamtxAsset {
            file: "mediamtx_v1.21.1_windows_amd64.zip",
            url: "https://github.com/bluenviron/mediamtx/releases/download/v1.21.1/mediamtx_v1.21.1_windows_amd64.zip",
            sha256: "faa97974861eb75a68b5aa326c78e7e7a6f670b5ef191bace78e715130381f23",
            is_zip: true,
        }),
        _ => None,
    }
}

#[allow(dead_code)]
fn _keep_release_base() -> &'static str {
    RELEASE_BASE
}

pub fn mediamtx_dir(home: &Path) -> PathBuf {
    home.join("mediamtx")
}

pub fn mediamtx_bin_dir(home: &Path) -> PathBuf {
    mediamtx_dir(home).join("bin")
}

pub fn mediamtx_tmp_dir(home: &Path) -> PathBuf {
    mediamtx_dir(home).join("tmp")
}

pub fn mediamtx_config_path(home: &Path, path_name: &str) -> PathBuf {
    mediamtx_dir(home).join("run").join(format!("{path_name}.yml"))
}

pub fn mediamtx_binary_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "mediamtx.exe"
    } else {
        "mediamtx"
    }
}

#[derive(Debug, Clone)]
pub struct MediamtxBinary {
    pub path: PathBuf,
    pub source: &'static str, // "bundled" | "system"
}

pub fn find_mediamtx_binary(home: &Path) -> Option<MediamtxBinary> {
    let bundled = mediamtx_bin_dir(home).join(mediamtx_binary_name());
    if bundled.is_file() {
        return Some(MediamtxBinary {
            path: bundled,
            source: "bundled",
        });
    }
    let path_var = std::env::var("PATH").ok()?;
    for dir in path_var.split(':') {
        if dir.is_empty() {
            continue;
        }
        let cand = Path::new(dir).join(mediamtx_binary_name());
        if cand.is_file() {
            return Some(MediamtxBinary {
                path: cand,
                source: "system",
            });
        }
    }
    None
}

pub fn random_stream_path() -> String {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 16];
    let _ = rng.fill(&mut bytes);
    let mut s = String::with_capacity(33);
    s.push('s');
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn rtsp_publish_url(rtsp_port: u16, path_name: &str) -> String {
    format!("rtsp://127.0.0.1:{rtsp_port}/{path_name}")
}

pub fn whep_url(whep_port: u16, path_name: &str) -> String {
    format!("http://127.0.0.1:{whep_port}/{path_name}/whep")
}

pub fn build_mediamtx_config(
    rtsp_port: u16,
    whep_port: u16,
    ice_udp_port: u16,
    path_name: &str,
) -> String {
    [
        "# Generated by PPM for one Remote Desktop session. Edits are overwritten on every start.",
        "logLevel: warn",
        "",
        "# RTSP ingest: loopback only, TCP only. ffmpeg is the only thing that ever publishes.",
        "rtsp: yes",
        "rtspTransports: [tcp]",
        &format!("rtspAddress: 127.0.0.1:{rtsp_port}"),
        "",
        "# WebRTC out. The signalling port stays on loopback and is reached through PPM's",
        "# authenticated proxy; only the ICE/UDP port faces the network.",
        "webrtc: yes",
        &format!("webrtcAddress: 127.0.0.1:{whep_port}"),
        &format!("webrtcLocalUDPAddress: :{ice_udp_port}"),
        "webrtcIPsFromInterfaces: yes",
        "",
        "# Everything else off. MoQ also writes auto.crt/auto.key beside itself when left on.",
        "rtmp: no",
        "hls: no",
        "srt: no",
        "moq: no",
        "api: no",
        "metrics: no",
        "pprof: no",
        "playback: no",
        "",
        "paths:",
        &format!("  {path_name}:"),
        "    source: publisher",
        "",
    ]
    .join("\n")
}

// -----------------------------------------------------------------------------
// Ticket -> loopback WHEP registry & loopback HTTP proxy
// -----------------------------------------------------------------------------

#[derive(Default)]
pub struct WhepTicketRegistry {
    tickets: Mutex<HashMap<String, String>>,
}

impl WhepTicketRegistry {
    pub fn register(&self, loopback_whep_url: String) -> String {
        let rng = SystemRandom::new();
        let mut raw = [0u8; 24];
        let _ = rng.fill(&mut raw);
        let ticket = URL_SAFE_NO_PAD.encode(raw);
        self.tickets
            .lock()
            .unwrap()
            .insert(ticket.clone(), loopback_whep_url);
        ticket
    }

    pub fn resolve(&self, ticket: &str) -> Option<String> {
        self.tickets.lock().unwrap().get(ticket).cloned()
    }

    pub fn release(&self, ticket: &str) {
        self.tickets.lock().unwrap().remove(ticket);
    }
}

/// Forward an SDP offer strictly to a registered `http://127.0.0.1:<port><path>` loopback target.
pub async fn proxy_whep_offer(target: &str, offer: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let parsed = url::Url::parse(target).map_err(|_| "invalid relay target".to_string())?;
    if parsed.scheme() != "http" {
        return Err("relay target must use http".into());
    }
    let host = parsed.host_str().unwrap_or("");
    if host != "127.0.0.1" {
        return Err("relay target must stay on loopback".into());
    }
    let port = parsed
        .port()
        .ok_or_else(|| "relay target missing port".to_string())?;
    let mut path = parsed.path().to_string();
    if let Some(q) = parsed.query() {
        path.push('?');
        path.push_str(q);
    }

    let mut sock = tokio::time::timeout(
        Duration::from_secs(5),
        TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
    )
    .await
    .map_err(|_| "the WebRTC relay is not reachable".to_string())?
    .map_err(|_| "the WebRTC relay is not reachable".to_string())?;
    let _ = sock.set_nodelay(true);

    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        offer.len()
    );
    sock.write_all(req.as_bytes())
        .await
        .map_err(|_| "the WebRTC relay is not reachable".to_string())?;
    sock.write_all(offer)
        .await
        .map_err(|_| "the WebRTC relay is not reachable".to_string())?;
    sock.flush()
        .await
        .map_err(|_| "the WebRTC relay is not reachable".to_string())?;

    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    let read_res = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let n = sock.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            if raw.len() + n > MAX_WHEP_RESPONSE_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "relay response too large",
                ));
            }
            raw.extend_from_slice(&chunk[..n]);
        }
        Ok::<(), std::io::Error>(())
    })
    .await;
    match read_res {
        Ok(Ok(())) => {}
        _ => return Err("the WebRTC relay is not reachable".into()),
    }

    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "the WebRTC relay is not reachable".to_string())?;
    let head_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| "the WebRTC relay is not reachable".to_string())?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "the WebRTC relay is not reachable".to_string())?;

    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    let body_raw = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked(body_raw).unwrap_or_else(|| body_raw.to_vec())
    } else {
        body_raw.to_vec()
    };
    Ok((status, body))
}

fn decode_chunked(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let rel = input[pos..].windows(2).position(|w| w == b"\r\n")?;
        let line = std::str::from_utf8(&input[pos..pos + rel]).ok()?;
        let hex = line.split(';').next()?.trim();
        let sz = usize::from_str_radix(hex, 16).ok()?;
        pos += rel + 2;
        if sz == 0 {
            return Some(out);
        }
        if pos + sz + 2 > input.len() {
            return None;
        }
        out.extend_from_slice(&input[pos..pos + sz]);
        pos += sz + 2;
    }
}

// -----------------------------------------------------------------------------
// Live MediaMTX relay process (`mediamtx-process.ts`)
// -----------------------------------------------------------------------------

pub struct RelayHandle {
    pub publish_url: String,
    pub whep_url: String,
    pub path_name: String,
    config_path: PathBuf,
    stopped: Arc<AtomicBool>,
    kill_notify: Arc<Notify>,
    active_counter: Arc<AtomicUsize>,
}

impl RelayHandle {
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    pub fn stop(&self) {
        if !self.stopped.swap(true, Ordering::SeqCst) {
            self.active_counter.fetch_sub(1, Ordering::SeqCst);
            self.kill_notify.notify_waiters();
            let _ = fs::remove_file(&self.config_path);
        }
    }
}

impl Drop for RelayHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn free_tcp_port() -> Result<u16, String> {
    let l = StdTcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .map_err(|e| format!("failed to allocate TCP port: {e}"))?;
    Ok(l.local_addr().map_err(|e| e.to_string())?.port())
}

fn free_udp_port() -> Result<u16, String> {
    let s = StdUdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
        .map_err(|e| format!("failed to allocate UDP port: {e}"))?;
    Ok(s.local_addr().map_err(|e| e.to_string())?.port())
}

async fn wait_until_listening(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(Ok(_)) = tokio::time::timeout(
            Duration::from_millis(200),
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
        )
        .await
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

pub async fn start_relay(
    home: &Path,
    active_counter: Arc<AtomicUsize>,
) -> Result<RelayHandle, String> {
    let binary = find_mediamtx_binary(home)
        .ok_or_else(|| "the WebRTC relay is not installed".to_string())?
        .path;

    let rtsp_port = free_tcp_port()?;
    let whep_port = free_tcp_port()?;
    let ice_udp_port = free_udp_port()?;
    let path_name = random_stream_path();

    let config_path = mediamtx_config_path(home, &path_name);
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create relay run dir: {e}"))?;
    }
    let yaml = build_mediamtx_config(rtsp_port, whep_port, ice_udp_port, &path_name);
    {
        use std::io::Write;
        platform_win::open_private_create_new(&config_path)
            .and_then(|mut f| f.write_all(yaml.as_bytes()))
            .map_err(|e| format!("failed to write relay config: {e}"))?;
    }

    let mut child = Command::new(&binary)
        .arg(&config_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            let _ = fs::remove_file(&config_path);
            format!("the WebRTC relay did not start: {e}")
        })?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let tail = Arc::new(Mutex::new(String::new()));

    let drain_pipe = |pipe: Option<tokio::process::ChildStdout>, tail: Arc<Mutex<String>>| {
        tokio::spawn(async move {
            let Some(mut p) = pipe else { return };
            let mut buf = [0u8; 2048];
            while let Ok(n) = p.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let s = String::from_utf8_lossy(&buf[..n]);
                let mut g = tail.lock().unwrap();
                g.push_str(&s);
                if g.len() > 2000 {
                    let mut cut = g.len() - 2000;
                    while cut < g.len() && !g.is_char_boundary(cut) {
                        cut += 1;
                    }
                    g.drain(..cut);
                }
            }
        });
    };
    drain_pipe(stdout, tail.clone());
    let tail_err = tail.clone();
    tokio::spawn(async move {
        let Some(mut p) = stderr else { return };
        let mut buf = [0u8; 2048];
        while let Ok(n) = p.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let s = String::from_utf8_lossy(&buf[..n]);
            let mut g = tail_err.lock().unwrap();
            g.push_str(&s);
            if g.len() > 2000 {
                let mut cut = g.len() - 2000;
                while cut < g.len() && !g.is_char_boundary(cut) {
                    cut += 1;
                }
                g.drain(..cut);
            }
        }
    });

    let stopped = Arc::new(AtomicBool::new(false));
    let kill_notify = Arc::new(Notify::new());
    active_counter.fetch_add(1, Ordering::SeqCst);

    let st_w = stopped.clone();
    let kn_w = kill_notify.clone();
    let ac_w = active_counter.clone();
    let cfg_w = config_path.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = kn_w.notified() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
            _ = child.wait() => {
                if !st_w.swap(true, Ordering::SeqCst) {
                    ac_w.fetch_sub(1, Ordering::SeqCst);
                }
            }
        }
        let _ = fs::remove_file(&cfg_w);
    });

    let handle = RelayHandle {
        publish_url: rtsp_publish_url(rtsp_port, &path_name),
        whep_url: whep_url(whep_port, &path_name),
        path_name: path_name.clone(),
        config_path,
        stopped,
        kill_notify,
        active_counter,
    };

    if !wait_until_listening(whep_port, Duration::from_secs(5)).await {
        handle.stop();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let why = tail.lock().unwrap().trim().replace(&path_name, "[path]");
        let shown: String = why.chars().take(300).collect();
        return Err(if shown.is_empty() {
            "the WebRTC relay did not start".into()
        } else {
            format!("the WebRTC relay did not start: {shown}")
        });
    }

    Ok(handle)
}

// -----------------------------------------------------------------------------
// Single-flight MediaMTX installer/uninstaller (`mediamtx-install.service.ts`)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayInstallJob {
    pub received_bytes: u64,
    pub total_bytes: u64,
    pub done: bool,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct RelayInstallerState {
    job: Arc<Mutex<Option<RelayInstallJob>>>,
    pub active_relays: Arc<AtomicUsize>,
}

impl RelayInstallerState {
    pub fn status(&self, home: &Path) -> Value {
        let plat = node_platform();
        let arch = node_arch();
        let found = find_mediamtx_binary(home);
        let job = self.job.lock().unwrap().clone();
        let available = mediamtx_asset(plat, arch).is_some();
        if let Some(bin) = found {
            json!({
                "installed": true,
                "path": bin.path.to_string_lossy(),
                "source": bin.source,
                "pinnedVersion": MEDIAMTX_VERSION,
                "available": available,
                "job": job,
            })
        } else {
            json!({
                "installed": false,
                "pinnedVersion": MEDIAMTX_VERSION,
                "available": available,
                "job": job,
            })
        }
    }

    /// Atomic single-flight start: holds `self.job` lock while checking and marking running so
    /// two concurrent `POST /relay/install` requests can never race into the same staging file.
    pub fn start_install(&self, home: PathBuf) -> Result<RelayInstallJob, String> {
        let job_arc = self.job.clone();
        let snapshot = {
            let mut g = job_arc.lock().unwrap();
            if g.as_ref().is_some_and(|j| !j.done) {
                return Err("An install is already running".into());
            }
            let fresh = RelayInstallJob {
                received_bytes: 0,
                total_bytes: 0,
                done: false,
                error: None,
            };
            *g = Some(fresh.clone());
            fresh
        };

        tokio::spawn(async move {
            let res = run_install_mediamtx(&home, &job_arc).await;
            let mut g = job_arc.lock().unwrap();
            if let Some(ref mut j) = *g {
                if let Err(e) = res {
                    j.error = Some(e);
                }
                j.done = true;
            }
        });

        Ok(snapshot)
    }

    pub fn uninstall(&self, home: &Path) -> Result<bool, String> {
        let mut g = self.job.lock().unwrap();
        if g.as_ref().is_some_and(|j| !j.done) {
            return Err("An install is running".into());
        }
        if self.active_relays.load(Ordering::SeqCst) > 0 {
            return Err("A Remote Desktop session is using the relay; end it first".into());
        }
        let Some(found) = find_mediamtx_binary(home) else {
            return Ok(false);
        };
        if found.source != "bundled" {
            return Ok(false);
        }
        let _ = fs::remove_dir_all(mediamtx_dir(home));
        *g = None;
        Ok(true)
    }
}

async fn run_install_mediamtx(
    home: &Path,
    job_arc: &Arc<Mutex<Option<RelayInstallJob>>>,
) -> Result<String, String> {
    let plat = node_platform();
    let arch = node_arch();
    let Some(asset) = mediamtx_asset(plat, arch) else {
        return Err(format!(
            "MediaMTX publishes no build for {plat}-{arch}. Install it yourself and put it on PATH."
        ));
    };

    let tmp_dir = mediamtx_tmp_dir(home);
    let bin_dir = mediamtx_bin_dir(home);
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("failed to prepare relay tmp dir: {e}"))?;
    fs::create_dir_all(&bin_dir).map_err(|e| format!("failed to prepare relay bin dir: {e}"))?;

    let archive = tmp_dir.join(asset.file);
    let part = tmp_dir.join(format!("{}.part", asset.file));

    struct FileCleanup(Option<PathBuf>);
    impl Drop for FileCleanup {
        fn drop(&mut self) {
            if let Some(p) = self.0.take() {
                let _ = fs::remove_file(p);
            }
        }
    }
    let mut part_guard = FileCleanup(Some(part.clone()));

    let dl = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "300",
            "--max-filesize",
            "104857600",
            "-o",
            &part.to_string_lossy(),
            asset.url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| format!("download failed: {e}"))?;
    if !dl.status.success() {
        let err = String::from_utf8_lossy(&dl.stderr).trim().to_string();
        return Err(format!(
            "download failed ({}): {}",
            dl.status.code().unwrap_or(1),
            err.chars().take(200).collect::<String>()
        ));
    }

    // Stream SHA-256 verification before finalizing or unpacking (no whole-archive RAM copy).
    let (got_hash, total_len) = {
        use std::io::Read as _;
        let mut f =
            fs::File::open(&part).map_err(|e| format!("failed reading downloaded archive: {e}"))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("failed reading downloaded archive: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total = total.saturating_add(n as u64);
        }
        (format!("{:x}", hasher.finalize()), total)
    };
    {
        let mut g = job_arc.lock().unwrap();
        if let Some(ref mut j) = *g {
            j.received_bytes = total_len;
            j.total_bytes = total_len;
        }
    }
    if got_hash != asset.sha256 {
        return Err(format!(
            "SHA-256 mismatch for {}: expected {}, got {}",
            asset.file, asset.sha256, got_hash
        ));
    }
    fs::rename(&part, &archive).map_err(|e| format!("failed finalizing archive: {e}"))?;
    part_guard.0.take();
    let _archive_guard = FileCleanup(Some(archive.clone()));

    let extract_res = if asset.is_zip {
        Command::new("unzip")
            .args([
                "-o",
                "-q",
                &archive.to_string_lossy(),
                "-d",
                &bin_dir.to_string_lossy(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .await
    } else {
        Command::new("tar")
            .args([
                "-xzf",
                &archive.to_string_lossy(),
                "-C",
                &bin_dir.to_string_lossy(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .await
    };
    let _ = fs::remove_file(&archive);
    let ex = extract_res.map_err(|e| format!("extract failed: {e}"))?;
    if !ex.status.success() {
        let err = String::from_utf8_lossy(&ex.stderr);
        return Err(format!(
            "extract failed (exit {}): {}",
            ex.status.code().unwrap_or(1),
            err.chars().take(200).collect::<String>()
        ));
    }

    let binary = bin_dir.join(mediamtx_binary_name());
    if !binary.is_file() {
        return Err(format!(
            "archive did not contain {}",
            mediamtx_binary_name()
        ));
    }
    let _ = platform_win::set_executable(&binary);
    // Never keep the archive's shipped mediamtx.yml
    let _ = fs::remove_file(bin_dir.join("mediamtx.yml"));

    let probe = Command::new(&binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| format!("mediamtx could not be started: {e}"))?;
    if !probe.status.success() {
        let err = String::from_utf8_lossy(&probe.stderr);
        let out = String::from_utf8_lossy(&probe.stdout);
        let msg = if err.trim().is_empty() {
            out.trim()
        } else {
            err.trim()
        };
        return Err(format!(
            "mediamtx exited {}: {}",
            probe.status.code().unwrap_or(1),
            msg.chars().take(200).collect::<String>()
        ));
    }
    let ver = String::from_utf8_lossy(&probe.stdout).trim().to_string();
    Ok(ver)
}
