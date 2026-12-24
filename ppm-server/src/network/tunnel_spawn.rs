use crate::network::{
    cloudflared,
    forward_hop::{listening_loopback, tunnel_url_regex, ForwardHop},
    frame_ancestors::FrameAncestors,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::oneshot,
};

pub const MAX_PROBE_FAILURES: u32 = 2;

pub struct ActiveTunnelInfo {
    pub pid: u32,
    pub port: u16,
    pub url: String,
    pub started_at: i64,
}

struct LiveTunnel {
    seq: u64,
    port: u16,
    url: String,
    pid: u32,
    started_at: i64,
    probe_failures: AtomicU32,
    hop: Arc<ForwardHop>,
    stop_tx: Mutex<Option<oneshot::Sender<Option<oneshot::Sender<()>>>>>,
}

impl LiveTunnel {
    fn stop(&self) {
        if let Some(tx) = self.stop_tx.lock().unwrap().take() {
            let _ = tx.send(None);
        }
        self.hop.stop();
    }

    fn stop_with_ack(&self) -> Option<oneshot::Receiver<()>> {
        let rx = self.stop_tx.lock().unwrap().take().map(|tx| {
            let (done_tx, done_rx) = oneshot::channel();
            let _ = tx.send(Some(done_tx));
            done_rx
        });
        self.hop.stop();
        rx
    }
}

#[derive(Clone, Default)]
pub struct ActiveTunnels {
    inner: Arc<Mutex<Vec<Arc<LiveTunnel>>>>,
    next_seq: Arc<AtomicU64>,
    cleanup_running: Arc<AtomicBool>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn is_pid_alive(pid: u32) -> bool {
    crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_is_alive)
}

/// Scans stderr bytes for a trycloudflare URL without ever slicing mid-codepoint.
pub(crate) async fn scan_stderr_for_url<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<String, String> {
    let mut raw: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => return Err("cloudflared exited without tunnel URL".to_owned()),
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&raw);
                if let Some(m) = tunnel_url_regex().find(&text) {
                    return Ok(m.as_str().to_owned());
                }
                // Keep a bounded raw-byte tail (ASCII URLs can never be corrupted across UTF-8 multibyte drops).
                if raw.len() > 16384 {
                    let drop_len = raw.len() - 4096;
                    raw.drain(..drop_len);
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Probes whether `url` still accepts a HEAD request (8s timeout, follows redirects).
/// Any HTTP response (even 404/500) means the tunnel is alive; only transport/DNS/TLS errors fail.
pub async fn probe_tunnel_url(url: &str) -> bool {
    let escaped = url.replace('\\', "\\\\").replace('"', "\\\"");
    if escaped.contains(['\r', '\n', '\0']) {
        return false;
    }
    let Ok(mut child) = crate::hidden_spawn::tokio_command("curl")
        .args([
            "-q",
            "--silent",
            "--head",
            "--location",
            "--max-redirs",
            "5",
            "--max-time",
            "8",
            "--globoff",
            "--proto",
            "=http,https",
            "--output",
            "/dev/null",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin
            .write_all(format!("url = \"{escaped}\"\n").as_bytes())
            .await;
    }
    matches!(
        tokio::time::timeout(Duration::from_secs(9), child.wait()).await,
        Ok(Ok(st)) if st.success()
    )
}

impl ActiveTunnels {
    pub fn get_url(&self, port: u16) -> Option<String> {
        let guard = self.inner.lock().unwrap();
        guard.iter().find(|t| t.port == port).map(|t| t.url.clone())
    }

    pub fn list_preview(&self) -> Vec<Value> {
        let guard = self.inner.lock().unwrap();
        guard
            .iter()
            .map(|t| {
                json!({
                    "port": t.port,
                    "url": t.url,
                    "startedAt": t.started_at,
                })
            })
            .collect()
    }

    #[allow(dead_code)]
    pub fn snapshot(&self) -> Vec<ActiveTunnelInfo> {
        let guard = self.inner.lock().unwrap();
        guard
            .iter()
            .map(|t| ActiveTunnelInfo {
                pid: t.pid,
                port: t.port,
                url: t.url.clone(),
                started_at: t.started_at,
            })
            .collect()
    }

    pub fn stop_port(&self, port: u16) -> bool {
        let removed = {
            let mut guard = self.inner.lock().unwrap();
            if let Some(pos) = guard.iter().position(|t| t.port == port) {
                Some(guard.remove(pos))
            } else {
                None
            }
        };
        if let Some(entry) = removed {
            entry.stop();
            true
        } else {
            false
        }
    }

    /// Stops every server-spawned port-forward tunnel and its loopback hop (clean server shutdown),
    /// awaiting child termination up to a bounded timeout.
    pub async fn stop_all_and_wait(&self) {
        let entries: Vec<Arc<LiveTunnel>> = {
            let mut guard = self.inner.lock().unwrap();
            std::mem::take(&mut *guard)
        };
        let rxs: Vec<_> = entries.iter().filter_map(|e| e.stop_with_ack()).collect();
        let _ = tokio::time::timeout(Duration::from_secs(2), async move {
            for rx in rxs {
                let _ = rx.await;
            }
        })
        .await;
    }

    fn remove_seq(&self, seq: u64) -> Option<Arc<LiveTunnel>> {
        let mut guard = self.inner.lock().unwrap();
        guard
            .iter()
            .position(|t| t.seq == seq)
            .map(|pos| guard.remove(pos))
    }

    #[allow(dead_code)]
    pub fn remove_by_pid(&self, pid: u32) -> Option<u16> {
        let removed = {
            let mut guard = self.inner.lock().unwrap();
            if let Some(pos) = guard.iter().position(|t| t.pid == pid) {
                Some(guard.remove(pos))
            } else {
                None
            }
        };
        removed.map(|entry| {
            let port = entry.port;
            entry.stop();
            port
        })
    }

    pub async fn start_or_reuse(
        &self,
        home: &Path,
        port: u16,
        framers: FrameAncestors,
    ) -> Result<String, String> {
        if let Some(url) = self.get_url(port) {
            return Ok(url);
        }

        let bin = cloudflared::ensure_cloudflared(home).await?;
        let hop = Arc::new(ForwardHop::start(port, framers).await?);
        let args = match cloudflared::quick_tunnel_args_to(
            home,
            &format!("http://127.0.0.1:{}", hop.port()),
        ) {
            Ok(a) => a,
            Err(e) => {
                hop.stop();
                return Err(e);
            }
        };

        let mut child = match Command::new(&bin)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                hop.stop();
                return Err(e.to_string());
            }
        };

        let pid = child.id().unwrap_or(0);
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| "cloudflared stderr unavailable".to_owned())?;

        let url = match tokio::time::timeout(Duration::from_secs(30), scan_stderr_for_url(&mut stderr)).await {
            Ok(Ok(u)) => u,
            Ok(Err(e)) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                hop.stop();
                return Err(e);
            }
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                hop.stop();
                return Err("Tunnel timed out after 30s".to_owned());
            }
        };

        // Keep draining stderr so cloudflared never blocks on a full pipe.
        tokio::spawn(async move {
            let mut sink = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut sink).await {
                if n == 0 {
                    break;
                }
            }
        });

        hop.set_public_url(&url);

        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let (stop_tx, stop_rx) = oneshot::channel::<Option<oneshot::Sender<()>>>();
        let entry = Arc::new(LiveTunnel {
            seq,
            port,
            url: url.clone(),
            pid,
            started_at: now_ms(),
            probe_failures: AtomicU32::new(0),
            hop: hop.clone(),
            stop_tx: Mutex::new(Some(stop_tx)),
        });

        {
            let mut guard = self.inner.lock().unwrap();
            if let Some(pos) = guard.iter().position(|t| t.port == port) {
                let prev = guard.remove(pos);
                prev.stop();
            }
            guard.push(entry);
        }

        let list = self.inner.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = child.wait() => {}
                res = stop_rx => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    if let Ok(Some(tx)) = res {
                        let _ = tx.send(());
                    }
                }
            }
            hop.stop();
            let mut guard = list.lock().unwrap();
            if let Some(pos) = guard.iter().position(|t| t.seq == seq) {
                guard.remove(pos);
            }
        });

        Ok(url)
    }

    /// Mirrors TS `cleanupGhostTunnels` (port-forwarding.ts:102-148):
    /// drops tunnels whose cloudflared died or target port stopped listening, and restarts tunnels
    /// whose public URL fails `MAX_PROBE_FAILURES` consecutive HEAD probes.
    pub async fn cleanup_ghost_tunnels(&self, home: &Path, framers: FrameAncestors) {
        if self
            .cleanup_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let entries: Vec<Arc<LiveTunnel>> = self.inner.lock().unwrap().clone();
        for entry in entries {
            if !is_pid_alive(entry.pid) {
                if let Some(removed) = self.remove_seq(entry.seq) {
                    removed.stop();
                }
                continue;
            }
            if listening_loopback(entry.port).await.is_none() {
                if let Some(removed) = self.remove_seq(entry.seq) {
                    removed.stop();
                }
                continue;
            }
            if probe_tunnel_url(&entry.url).await {
                entry.probe_failures.store(0, Ordering::SeqCst);
                continue;
            }
            let failures = entry.probe_failures.fetch_add(1, Ordering::SeqCst) + 1;
            if failures >= MAX_PROBE_FAILURES {
                if let Some(removed) = self.remove_seq(entry.seq) {
                    removed.stop();
                    let _ = self
                        .start_or_reuse(home, entry.port, framers.clone())
                        .await;
                }
            }
        }
        self.cleanup_running.store(false, Ordering::SeqCst);
    }
}

pub async fn run_ghost_cleanup(
    tunnels: ActiveTunnels,
    home: PathBuf,
    framers: FrameAncestors,
) {
    let interval_ms = std::env::var("PPM_PREVIEW_CLEANUP_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&ms| ms >= 50)
        .unwrap_or(30_000);
    let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
    ticker.tick().await;
    loop {
        ticker.tick().await;
        tunnels.cleanup_ghost_tunnels(&home, framers.clone()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scans_long_multibyte_stderr_without_panicking() {
        // Emit >24 KiB of 4-byte UTF-8 emoji + Vietnamese text before the URL so truncation triggers across multibyte characters.
        let mut payload = Vec::new();
        for _ in 0..2000 {
            payload.extend_from_slice("🔥 tiếng Việt cảnh báo dài ".as_bytes());
        }
        payload.extend_from_slice(b"\nINF | https://multi-byte-safe.trycloudflare.com |\n");
        let mut cursor = std::io::Cursor::new(payload);
        let url = scan_stderr_for_url(&mut cursor).await.unwrap();
        assert_eq!(url, "https://multi-byte-safe.trycloudflare.com");
    }
}
