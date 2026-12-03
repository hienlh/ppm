use crate::network::{
    forward_hop::ForwardHop,
    frame_ancestors::FrameAncestors,
    tailscale_cli::{is_access_denied, run_json, tailscale_binary},
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::AsyncReadExt,
    process::Command,
    sync::{broadcast, oneshot},
};

const SERVE_READY_TIMEOUT_MS: u64 = 10_000;
const SERVE_POLL_MS: u64 = 250;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TailscaleAvailability {
    Available { dns_name: String },
    Unavailable { reason: String },
}

impl TailscaleAvailability {
    pub fn to_json(&self) -> Value {
        match self {
            TailscaleAvailability::Available { dns_name } => {
                json!({ "available": true, "dnsName": dns_name })
            }
            TailscaleAvailability::Unavailable { reason } => {
                json!({ "available": false, "reason": reason })
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct TailscaleForward {
    pub port: u16,
    #[allow(dead_code)]
    pub serve_port: u16,
    pub url: String,
    pub pid: u32,
    pub started_at: i64,
}

struct LiveForward {
    info: TailscaleForward,
    hop: Arc<ForwardHop>,
    stop_tx: Mutex<Option<oneshot::Sender<Option<oneshot::Sender<()>>>>>,
}

impl LiveForward {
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

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn parse_tailscale_status(status: &Value) -> TailscaleAvailability {
    let Some(obj) = status.as_object() else {
        return TailscaleAvailability::Unavailable {
            reason: "Could not read the Tailscale status on the host".into(),
        };
    };
    let backend = obj.get("BackendState").and_then(|v| v.as_str());
    if backend != Some("Running") {
        let state = match backend {
            Some("NeedsLogin") => "signed out",
            Some("Stopped") => "turned off",
            _ => "not connected",
        };
        return TailscaleAvailability::Unavailable {
            reason: format!("Tailscale is {state} on the host"),
        };
    }
    let dns_name = obj
        .get("Self")
        .and_then(|s| s.get("DNSName"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim_end_matches('.'))
        .unwrap_or("");
    if dns_name.is_empty() {
        return TailscaleAvailability::Unavailable {
            reason: "MagicDNS is off in this tailnet".into(),
        };
    }
    let has_cert = obj
        .get("CertDomains")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(dns_name)));
    if !has_cert {
        return TailscaleAvailability::Unavailable {
            reason: "HTTPS certificates are off in this tailnet (Tailscale admin → DNS)".into(),
        };
    }
    TailscaleAvailability::Available {
        dns_name: dns_name.to_owned(),
    }
}

pub fn parse_serve_ports(serve_status: &Value) -> HashSet<u16> {
    let mut used = HashSet::new();
    let mut add = |tcp: Option<&Value>| {
        if let Some(map) = tcp.and_then(|v| v.as_object()) {
            for key in map.keys() {
                if let Ok(port) = key.parse::<u16>() {
                    used.insert(port);
                }
            }
        }
    };
    add(serve_status.get("TCP"));
    if let Some(fg) = serve_status.get("Foreground").and_then(|v| v.as_object()) {
        for session in fg.values() {
            add(session.get("TCP"));
        }
    }
    used
}

pub fn pick_serve_port(target_port: u16, used: &HashSet<u16>) -> Result<u16, String> {
    for port in target_port..=65535 {
        if !used.contains(&port) {
            return Ok(port);
        }
    }
    for port in 1024..target_port {
        if !used.contains(&port) {
            return Ok(port);
        }
    }
    Err("No free port left for Tailscale Serve".into())
}

pub fn parse_serve_url(output: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"Available within your tailnet:\s+(https://\S+)").unwrap())
        .captures(output)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_owned())
}

pub fn serve_failure_message(output: &str) -> String {
    let text = output.trim();
    if is_access_denied(text) {
        return "Tailscale refused to let PPM run `tailscale serve`. Run `sudo tailscale set --operator=$USER` once on the host, then try again.".into();
    }
    static NOT_ENABLED: OnceLock<Regex> = OnceLock::new();
    static LOGIN_LINK: OnceLock<Regex> = OnceLock::new();
    if NOT_ENABLED
        .get_or_init(|| Regex::new(r"(?i)serve is not enabled").unwrap())
        .is_match(text)
    {
        let link = LOGIN_LINK
            .get_or_init(|| Regex::new(r"https://login\.tailscale\.com\S*").unwrap())
            .find(text)
            .map(|m| m.as_str());
        return match link {
            Some(l) => format!("Tailscale Serve is not enabled in this tailnet: enable it at {l}."),
            None => "Tailscale Serve is not enabled in this tailnet.".into(),
        };
    }
    if !text.is_empty() {
        let preview = text.lines().take(3).collect::<Vec<_>>().join(" ");
        return format!("tailscale serve failed: {preview}");
    }
    "tailscale serve exited without opening the port".into()
}

pub async fn read_tailscale_availability() -> TailscaleAvailability {
    let Some(bin) = tailscale_binary() else {
        return TailscaleAvailability::Unavailable {
            reason: "Tailscale is not installed on the host".into(),
        };
    };
    let argv = vec![
        bin.to_string_lossy().into_owned(),
        "status".into(),
        "--json".into(),
    ];
    match run_json(&argv, 4000).await {
        Ok(val) => parse_tailscale_status(&val),
        Err(_) => TailscaleAvailability::Unavailable {
            reason: "Tailscale is not running on the host".into(),
        },
    }
}

#[derive(Clone, Default)]
pub struct TailscaleForwards {
    forwards: Arc<Mutex<Vec<Arc<LiveForward>>>>,
    held_ports: Arc<Mutex<HashSet<u16>>>,
    starting: Arc<Mutex<HashMap<u16, broadcast::Sender<Result<TailscaleForward, String>>>>>,
}

impl TailscaleForwards {
    pub fn list(&self) -> Vec<TailscaleForward> {
        self.forwards
            .lock()
            .unwrap()
            .iter()
            .map(|f| f.info.clone())
            .collect()
    }

    pub fn stop_by_pid(&self, pid: u32) -> bool {
        let removed = {
            let mut guard = self.forwards.lock().unwrap();
            if let Some(pos) = guard.iter().position(|f| f.info.pid == pid) {
                Some(guard.remove(pos))
            } else {
                None
            }
        };
        if let Some(f) = removed {
            f.stop();
            true
        } else {
            false
        }
    }

    /// Stops every active Tailscale port forward (clean server shutdown), awaiting exit up to 2s.
    pub async fn stop_all_and_wait(&self) {
        let entries: Vec<Arc<LiveForward>> = {
            let mut guard = self.forwards.lock().unwrap();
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

    pub async fn start(
        &self,
        target_port: u16,
        framers: FrameAncestors,
    ) -> Result<TailscaleForward, String> {
        {
            let guard = self.forwards.lock().unwrap();
            if let Some(existing) = guard.iter().find(|f| f.info.port == target_port) {
                return Ok(existing.info.clone());
            }
        }
        let mut rx_existing = None;
        let tx_owner = {
            let mut st = self.starting.lock().unwrap();
            if let Some(tx) = st.get(&target_port) {
                rx_existing = Some(tx.subscribe());
                None
            } else {
                let (tx, _) = broadcast::channel(1);
                st.insert(target_port, tx.clone());
                Some(tx)
            }
        };
        if let Some(mut rx) = rx_existing {
            return rx
                .recv()
                .await
                .unwrap_or_else(|_| Err("tailscale serve start cancelled".into()));
        }

        let res = self.open_forward(target_port, framers).await;
        self.starting.lock().unwrap().remove(&target_port);
        if let Some(tx) = tx_owner {
            let _ = tx.send(res.clone());
        }
        res
    }

    async fn open_forward(
        &self,
        target_port: u16,
        framers: FrameAncestors,
    ) -> Result<TailscaleForward, String> {
        let availability = read_tailscale_availability().await;
        let dns_name = match availability {
            TailscaleAvailability::Available { dns_name } => dns_name,
            TailscaleAvailability::Unavailable { reason } => return Err(reason),
        };
        let bin = tailscale_binary()
            .ok_or_else(|| "Tailscale is not installed on the host".to_owned())?;
        let bin_str = bin.to_string_lossy().into_owned();
        let serve_status = run_json(
            &[
                bin_str.clone(),
                "serve".into(),
                "status".into(),
                "--json".into(),
            ],
            4000,
        )
        .await?;
        let mut used = parse_serve_ports(&serve_status);
        let serve_port = {
            let mut held = self.held_ports.lock().unwrap();
            for &p in held.iter() {
                used.insert(p);
            }
            let picked = pick_serve_port(target_port, &used)?;
            held.insert(picked);
            picked
        };

        let hop = match ForwardHop::start(target_port, framers).await {
            Ok(h) => Arc::new(h),
            Err(e) => {
                self.held_ports.lock().unwrap().remove(&serve_port);
                return Err(e);
            }
        };

        let mut child = match Command::new(&bin)
            .args([
                "serve",
                &format!("--https={serve_port}"),
                &format!("http://127.0.0.1:{}", hop.port()),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                self.held_ports.lock().unwrap().remove(&serve_port);
                hop.stop();
                return Err(e.to_string());
            }
        };

        let pid = child.id().unwrap_or(0);
        let output = Arc::new(Mutex::new(String::new()));
        if let Some(mut stdout) = child.stdout.take() {
            let sink = output.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stdout.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let mut s = sink.lock().unwrap();
                    if s.len() < 32768 {
                        s.push_str(&String::from_utf8_lossy(&buf[..n]));
                    }
                }
            });
        }
        if let Some(mut stderr) = child.stderr.take() {
            let sink = output.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let mut s = sink.lock().unwrap();
                    if s.len() < 32768 {
                        s.push_str(&String::from_utf8_lossy(&buf[..n]));
                    }
                }
            });
        }

        // Poll serve status until serve_port appears, child exits, or timeout.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(SERVE_READY_TIMEOUT_MS);
        let mut ready = false;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(SERVE_POLL_MS)).await;
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
            if let Ok(st) = run_json(
                &[
                    bin_str.clone(),
                    "serve".into(),
                    "status".into(),
                    "--json".into(),
                ],
                4000,
            )
            .await
            {
                if parse_serve_ports(&st).contains(&serve_port) {
                    ready = true;
                    break;
                }
            }
        }

        if !ready {
            let _ = child.kill().await;
            let _ = child.wait().await;
            hop.stop();
            self.held_ports.lock().unwrap().remove(&serve_port);
            tokio::time::sleep(Duration::from_millis(50)).await;
            let text = output.lock().unwrap().clone();
            return Err(serve_failure_message(&text));
        }

        let collected = output.lock().unwrap().clone();
        let url = parse_serve_url(&collected).unwrap_or_else(|| {
            if serve_port == 443 {
                format!("https://{dns_name}/")
            } else {
                format!("https://{dns_name}:{serve_port}/")
            }
        });
        hop.set_public_url(&url);

        let info = TailscaleForward {
            port: target_port,
            serve_port,
            url,
            pid,
            started_at: now_ms(),
        };
        let (stop_tx, stop_rx) = oneshot::channel::<Option<oneshot::Sender<()>>>();
        let live = Arc::new(LiveForward {
            info: info.clone(),
            hop: hop.clone(),
            stop_tx: Mutex::new(Some(stop_tx)),
        });

        {
            let mut guard = self.forwards.lock().unwrap();
            if let Some(pos) = guard.iter().position(|f| f.info.port == target_port) {
                let prev = guard.remove(pos);
                prev.stop();
            }
            guard.push(live.clone());
        }

        let forwards_ref = self.forwards.clone();
        let held_ref = self.held_ports.clone();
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
            held_ref.lock().unwrap().remove(&serve_port);
            hop.stop();
            let mut guard = forwards_ref.lock().unwrap();
            if let Some(pos) = guard.iter().position(|f| Arc::ptr_eq(f, &live)) {
                guard.remove(pos);
            }
        });

        Ok(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tailscale_status_variants() {
        assert_eq!(
            parse_tailscale_status(&json!({"BackendState": "NeedsLogin"})),
            TailscaleAvailability::Unavailable {
                reason: "Tailscale is signed out on the host".into()
            }
        );
        assert_eq!(
            parse_tailscale_status(&json!({"BackendState": "Stopped"})),
            TailscaleAvailability::Unavailable {
                reason: "Tailscale is turned off on the host".into()
            }
        );
        assert_eq!(
            parse_tailscale_status(&json!({
                "BackendState": "Running",
                "Self": { "DNSName": "box.tail.ts.net." },
                "CertDomains": ["box.tail.ts.net"]
            })),
            TailscaleAvailability::Available {
                dns_name: "box.tail.ts.net".into()
            }
        );
    }

    #[test]
    fn picks_free_serve_port_and_formats_errors() {
        let used: HashSet<u16> = [3000, 3001].into_iter().collect();
        assert_eq!(pick_serve_port(3000, &used).unwrap(), 3002);
        assert!(serve_failure_message("Access denied: serve").contains("--operator=$USER"));
        assert!(serve_failure_message("Serve is not enabled on your tailnet https://login.tailscale.com/f/serve?node=1").contains("enable it at https://login.tailscale.com/f/serve?node=1."));
    }
}
