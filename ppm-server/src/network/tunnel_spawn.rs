use crate::network::{
    cloudflared,
    forward_hop::{tunnel_url_regex, ForwardHop},
    frame_ancestors::FrameAncestors,
};
use serde_json::{json, Value};
use std::{
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{io::AsyncReadExt, process::Command, sync::oneshot};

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
    hop: Arc<ForwardHop>,
    stop_tx: Mutex<Option<oneshot::Sender<()>>>,
}

impl LiveTunnel {
    fn stop(&self) {
        if let Some(tx) = self.stop_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        self.hop.stop();
    }
}

#[derive(Clone, Default)]
pub struct ActiveTunnels {
    inner: Arc<Mutex<Vec<Arc<LiveTunnel>>>>,
    next_seq: Arc<AtomicU64>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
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

        let bin = cloudflared::ensure_cloudflared(home)?;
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

        let read_url = async {
            let mut buf = String::new();
            let mut chunk = [0u8; 4096];
            loop {
                match stderr.read(&mut chunk).await {
                    Ok(0) => return Err("cloudflared exited without tunnel URL".to_owned()),
                    Ok(n) => {
                        buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
                        if let Some(m) = tunnel_url_regex().find(&buf) {
                            return Ok(m.as_str().to_owned());
                        }
                        // Prevent unbounded memory growth while keeping enough tail for URL match.
                        if buf.len() > 16384 {
                            let keep = buf.len() - 4096;
                            buf.drain(..keep);
                        }
                    }
                    Err(e) => return Err(e.to_string()),
                }
            }
        };

        let url = match tokio::time::timeout(Duration::from_secs(30), read_url).await {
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
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let entry = Arc::new(LiveTunnel {
            seq,
            port,
            url: url.clone(),
            pid,
            started_at: now_ms(),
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
                _ = stop_rx => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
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
}
