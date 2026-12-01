use crate::network::{
    cloud::CloudState,
    cloudflared,
    supervisor_state::{parse_positive_pid, read_status, update_status_if_exists},
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::oneshot,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedTunnelConfig {
    pub enabled: bool,
    pub mode: String, // "quick" | "named"
    pub hostname: Option<String>,
    pub tunnel_name: Option<String>,
    pub token: Option<String>,
    pub zone_id: Option<String>,
    pub account_id: Option<String>,
    pub dismissed: bool,
}

fn non_empty_str<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
}

pub fn resolve_tunnel_config(raw: Option<&Value>) -> ResolvedTunnelConfig {
    let parsed_owned: Option<Value> = match raw {
        Some(Value::String(s)) => serde_json::from_str(s).ok(),
        Some(v) if v.is_object() => Some(v.clone()),
        _ => None,
    };
    let obj = parsed_owned.as_ref().and_then(|v| v.as_object());
    let dismissed = obj
        .and_then(|o| o.get("dismissed"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let enabled = obj
        .and_then(|o| o.get("enabled"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let named = obj.and_then(|o| {
        if o.get("mode").and_then(|v| v.as_str()) != Some("named") {
            return None;
        }
        let token = non_empty_str(o, "namedTunnelToken")?.to_owned();
        let hostname = non_empty_str(o, "namedTunnelHostname")?.to_owned();
        let zone_id = non_empty_str(o, "zoneID")?.to_owned();
        let account_id = non_empty_str(o, "accountID")?.to_owned();
        let tunnel_name = non_empty_str(o, "namedTunnelName").map(str::to_owned);
        Some((token, hostname, zone_id, account_id, tunnel_name))
    });

    if let Some((token, hostname, zone_id, account_id, tunnel_name)) = named {
        ResolvedTunnelConfig {
            enabled,
            mode: "named".into(),
            hostname: Some(hostname),
            tunnel_name,
            token: Some(token),
            zone_id: Some(zone_id),
            account_id: Some(account_id),
            dismissed,
        }
    } else {
        ResolvedTunnelConfig {
            enabled,
            mode: "quick".into(),
            hostname: None,
            tunnel_name: None,
            token: None,
            zone_id: None,
            account_id: None,
            dismissed,
        }
    }
}

pub fn mask_token(token: Option<&str>) -> Option<String> {
    let t = token?;
    let prefix: String = t.chars().take(6).collect();
    Some(format!("{prefix}..."))
}

pub fn extract_app_tunnel_url(text: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"https://[a-z0-9-]+\.trycloudflare\.com").unwrap());
    for m in re.find_iter(text) {
        if !m.as_str().eq_ignore_ascii_case("https://api.trycloudflare.com") {
            return Some(m.as_str().to_owned());
        }
    }
    None
}

async fn scan_app_stderr_for_url<R: AsyncRead + Unpin>(reader: &mut R) -> Result<String, String> {
    let mut raw: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => return Err("cloudflared exited without providing tunnel URL".to_owned()),
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&raw);
                if let Some(u) = extract_app_tunnel_url(&text) {
                    return Ok(u);
                }
                if raw.len() > 16384 {
                    let drop_len = raw.len() - 4096;
                    raw.drain(..drop_len);
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// First non-loopback IPv4 interface address, matching TS `getLocalIp()`.
pub fn get_local_ip() -> Option<String> {
    let out = std::process::Command::new("ip")
        .args(["-4", "-o", "addr", "show", "scope", "global"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        while let Some(tok) = parts.next() {
            if tok == "inet" {
                if let Some(cidr) = parts.next() {
                    let ip = cidr.split('/').next().unwrap_or("");
                    if !ip.is_empty() && !ip.starts_with("127.") {
                        return Some(ip.to_owned());
                    }
                }
            }
        }
    }
    None
}

#[derive(Default)]
struct Inner {
    child_pid: Option<u32>,
    stop_tx: Option<oneshot::Sender<()>>,
    external_pid: Option<u32>,
    url: Option<String>,
    supervisor_managed: bool,
}

#[derive(Clone, Default)]
pub struct TunnelService {
    inner: Arc<Mutex<Inner>>,
    cloud: CloudState,
}

impl TunnelService {
    pub fn with_cloud(cloud: CloudState) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner::default())),
            cloud,
        }
    }

    pub fn get_tunnel_url(&self, home: &Path) -> Option<String> {
        let mut g = self.inner.lock().unwrap();
        if g.child_pid.is_some() && g.url.is_some() {
            return g.url.clone();
        }
        // Sync from status.json when supervisor-managed or not owned by this server.
        let status = read_status(home);
        let mut changed_url: Option<String> = None;
        if let Some(share_url) = status.get("shareUrl").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            let changed = g.url.as_deref() != Some(share_url);
            g.url = Some(share_url.to_owned());
            g.supervisor_managed = true;
            if let Some(pid) = status
                .get("tunnelPid")
                .and_then(parse_positive_pid)
            {
                g.external_pid = Some(pid.as_raw_nonzero().get() as u32);
            }
            if changed {
                changed_url = Some(share_url.to_owned());
            }
        }
        let out = g.url.clone();
        drop(g);
        if let Some(u) = changed_url {
            self.cloud.sync_if_linked(home, &u);
        }
        out
    }

    pub async fn start_tunnel(&self, home: &Path, port: u16) -> Result<String, String> {
        let bin = cloudflared::ensure_cloudflared(home).await?;
        let args = cloudflared::quick_tunnel_args_to(home, &format!("http://127.0.0.1:{port}"))?;

        let mut child = Command::new(&bin)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;

        let pid = child.id().unwrap_or(0);
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| "cloudflared stderr unavailable".to_owned())?;

        let url = match tokio::time::timeout(
            Duration::from_secs(30),
            scan_app_stderr_for_url(&mut stderr),
        )
        .await
        {
            Ok(Ok(u)) => u,
            Ok(Err(e)) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(e);
            }
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err("Tunnel timed out after 30s — no URL found".to_owned());
            }
        };

        // Drain remaining stderr so child never stalls.
        tokio::spawn(async move {
            let mut sink = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut sink).await {
                if n == 0 {
                    break;
                }
            }
        });

        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        {
            let mut g = self.inner.lock().unwrap();
            if let Some(prev_tx) = g.stop_tx.take() {
                let _ = prev_tx.send(());
            }
            g.child_pid = Some(pid);
            g.stop_tx = Some(stop_tx);
            g.url = Some(url.clone());
            g.supervisor_managed = false;
            Self::persist_to_status_file(home, Some(&url), Some(pid));
        }
        self.cloud.sync_if_linked(home, &url);

        let inner_exit = self.inner.clone();
        let cloud_exit = self.cloud.clone();
        let home_exit = home.to_path_buf();
        tokio::spawn(async move {
            tokio::select! {
                _ = child.wait() => {
                    let lost = {
                        let mut g = inner_exit.lock().unwrap();
                        if g.child_pid == Some(pid) {
                            g.child_pid = None;
                            g.stop_tx = None;
                            g.url = None;
                            true
                        } else {
                            false
                        }
                    };
                    if lost {
                        Self::persist_to_status_file(&home_exit, None, None);
                        cloud_exit.stop_heartbeat();
                    }
                }
                _ = stop_rx => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
            }
        });

        Ok(url)
    }

    pub fn stop_tunnel(&self, home: &Path) {
        let mut g = self.inner.lock().unwrap();
        if home.join(".restarting").exists() {
            g.child_pid = None;
            g.stop_tx = None;
            g.external_pid = None;
            g.url = None;
            return;
        }
        if let Some(tx) = g.stop_tx.take() {
            let _ = tx.send(());
        }
        g.child_pid = None;
        g.external_pid = None;
        g.url = None;
        let sup_managed = g.supervisor_managed;
        drop(g);
        if !sup_managed {
            Self::persist_to_status_file(home, None, None);
        }
        self.cloud.stop_heartbeat();
    }

    fn persist_to_status_file(home: &Path, url: Option<&str>, pid: Option<u32>) {
        let _ = update_status_if_exists(home, |obj| {
            obj.insert("shareUrl".into(), json!(url));
            obj.insert("tunnelPid".into(), json!(pid));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_tunnel_config_and_masks_token() {
        let def = resolve_tunnel_config(None);
        assert!(def.enabled);
        assert_eq!(def.mode, "quick");
        assert!(!def.dismissed);

        let named = resolve_tunnel_config(Some(&json!({
            "enabled": false,
            "mode": "named",
            "namedTunnelToken": "abcdef123456",
            "namedTunnelHostname": "ppm.example.com",
            "namedTunnelName": "ppm-host",
            "zoneID": "a".repeat(32),
            "accountID": "b".repeat(32),
            "dismissed": true
        })));
        assert!(!named.enabled);
        assert_eq!(named.mode, "named");
        assert_eq!(named.hostname.as_deref(), Some("ppm.example.com"));
        assert_eq!(mask_token(named.token.as_deref()).as_deref(), Some("abcdef..."));
    }

    #[test]
    fn extracts_app_tunnel_url_skipping_api_host() {
        assert_eq!(
            extract_app_tunnel_url("ERR https://api.trycloudflare.com/x INF https://good-one.trycloudflare.com"),
            Some("https://good-one.trycloudflare.com".into())
        );
    }
}
