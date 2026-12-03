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

enum StopSignal {
    Kill,
    DetachForRestart,
}

#[derive(Default)]
struct Inner {
    generation: u64,
    next_child_id: u64,
    tracked_children: std::collections::HashMap<u64, tokio::sync::watch::Receiver<bool>>,
    pending_pid: Option<u32>,
    pending_stop_tx: Option<oneshot::Sender<StopSignal>>,
    child_generation: u64,
    child_pid: Option<u32>,
    stop_tx: Option<oneshot::Sender<StopSignal>>,
    external_pid: Option<u32>,
    url: Option<String>,
    supervisor_managed: bool,
    recorded_for_adoption: bool,
    shutting_down: bool,
}

struct ChildTrackedGuard {
    inner: Arc<Mutex<Inner>>,
    child_id: u64,
    done_tx: tokio::sync::watch::Sender<bool>,
}

impl Drop for ChildTrackedGuard {
    fn drop(&mut self) {
        self.inner.lock().unwrap().tracked_children.remove(&self.child_id);
        let _ = self.done_tx.send(true);
    }
}

struct PendingCancelGuard {
    inner: Arc<Mutex<Inner>>,
    cloud: CloudState,
    home: std::path::PathBuf,
    generation: u64,
    armed: bool,
}

impl Drop for PendingCancelGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut clear_status = false;
        {
            let mut g = self.inner.lock().unwrap();
            if g.generation == self.generation {
                g.generation = g.generation.wrapping_add(1);
                g.pending_pid = None;
                if let Some(tx) = g.pending_stop_tx.take() {
                    let _ = tx.send(StopSignal::Kill);
                }
                if g.child_pid.is_some()
                    && g.child_generation == self.generation
                    && !g.supervisor_managed
                {
                    g.child_pid = None;
                    g.child_generation = 0;
                    g.url = None;
                    g.recorded_for_adoption = false;
                    if let Some(tx) = g.stop_tx.take() {
                        let _ = tx.send(StopSignal::Kill);
                    }
                    clear_status = true;
                }
            }
        }
        if clear_status {
            let _ = TunnelService::persist_to_status_file(&self.home, None, None);
            self.cloud.stop_heartbeat();
        }
    }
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
        if g.shutting_down {
            return None;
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

    /// PID of the active quick tunnel (server-owned child, else adopted external PID).
    pub fn get_tunnel_pid(&self) -> Option<u32> {
        let g = self.inner.lock().unwrap();
        g.child_pid.or(g.external_pid)
    }

    /// Syncs any supervisor-published `shareUrl` / `tunnelPid` from `status.json` at startup,
    /// starting the PPM Cloud heartbeat immediately when the machine is linked.
    pub fn adopt_from_status_on_startup(&self, home: &Path) {
        let _ = self.get_tunnel_url(home);
    }

    pub async fn start_tunnel(&self, home: &Path, port: u16) -> Result<String, String> {
        self.start_tunnel_with_hooks(home, port, None, None, None).await
    }

    async fn start_tunnel_with_hooks(
        &self,
        home: &Path,
        port: u16,
        pre_spawn_pause: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
        spawned_pid_out: Option<Arc<std::sync::atomic::AtomicU32>>,
        mut before_kill_pause: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
    ) -> Result<String, String> {
        let my_gen = {
            let mut g = self.inner.lock().unwrap();
            if g.shutting_down {
                return Err("Tunnel service is shutting down".to_owned());
            }
            g.generation = g.generation.wrapping_add(1);
            if let Some(prev_pending) = g.pending_stop_tx.take() {
                let _ = prev_pending.send(StopSignal::Kill);
            }
            g.pending_pid = None;
            g.generation
        };

        let mut cancel_guard = PendingCancelGuard {
            inner: self.inner.clone(),
            cloud: self.cloud.clone(),
            home: home.to_path_buf(),
            generation: my_gen,
            armed: true,
        };

        let bin = cloudflared::ensure_cloudflared(home).await?;
        let args = cloudflared::quick_tunnel_args_to(home, &format!("http://127.0.0.1:{port}"))?;

        if let Some((reached_tx, proceed_rx)) = pre_spawn_pause {
            let _ = reached_tx.send(());
            let _ = proceed_rx.await;
        }

        // Serialize the final shutdown/generation check, synchronous spawn, pending registration,
        // tracked-child registration, and owner-task handoff under the same `Inner` lock so
        // `shutdown()` can never observe an empty state while any child is spawning or retiring.
        let url_rx = {
            let mut g = self.inner.lock().unwrap();
            if g.shutting_down || g.generation != my_gen {
                cancel_guard.armed = false;
                return Err("Tunnel start cancelled".to_owned());
            }

            let mut child = match Command::new(&bin)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(false)
                .spawn()
            {
                Ok(child) => child,
                Err(e) => {
                    cancel_guard.armed = false;
                    return Err(e.to_string());
                }
            };

            let pid = child.id().unwrap_or(0);
            if let Some(slot) = spawned_pid_out {
                slot.store(pid, std::sync::atomic::Ordering::SeqCst);
            }
            let child_id = g.next_child_id;
            g.next_child_id = g.next_child_id.wrapping_add(1);
            let (done_tx, done_rx) = tokio::sync::watch::channel(false);
            g.tracked_children.insert(child_id, done_rx);
            let tracked_guard = ChildTrackedGuard {
                inner: self.inner.clone(),
                child_id,
                done_tx,
            };

            let Some(mut stderr) = child.stderr.take() else {
                let _ = child.start_kill();
                tokio::spawn(async move {
                    let _guard = tracked_guard;
                    let _ = child.wait().await;
                });
                cancel_guard.armed = false;
                return Err("cloudflared stderr unavailable".to_owned());
            };

            let (stop_tx, mut stop_rx) = oneshot::channel::<StopSignal>();
            let (url_tx, url_rx) = oneshot::channel::<Result<String, String>>();
            g.pending_pid = Some(pid);
            g.pending_stop_tx = Some(stop_tx);

            let inner_task = self.inner.clone();
            let cloud_task = self.cloud.clone();
            let home_task = home.to_path_buf();
            tokio::spawn(async move {
                let _tracked = tracked_guard;
                // Phase 1: pending startup (awaiting quick-tunnel URL). Never detached for restart.
                let url_res = tokio::select! {
                    res = tokio::time::timeout(Duration::from_secs(30), scan_app_stderr_for_url(&mut stderr)) => {
                        match res {
                            Ok(Ok(u)) => Ok(u),
                            Ok(Err(e)) => Err(e),
                            Err(_) => Err("Tunnel timed out after 30s — no URL found".to_owned()),
                        }
                    }
                    _sig = &mut stop_rx => {
                        if let Some((paused_tx, release_rx)) = before_kill_pause.take() {
                            let _ = paused_tx.send(());
                            let _ = release_rx.await;
                        }
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        {
                            let mut g = inner_task.lock().unwrap();
                            if g.generation == my_gen && g.pending_pid == Some(pid) {
                                g.pending_pid = None;
                                g.pending_stop_tx = None;
                            }
                        }
                        let _ = url_tx.send(Err("Tunnel start cancelled".to_owned()));
                        return;
                    }
                };

                let url = match url_res {
                    Ok(u) => u,
                    Err(err) => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        {
                            let mut g = inner_task.lock().unwrap();
                            if g.generation == my_gen && g.pending_pid == Some(pid) {
                                g.pending_pid = None;
                                g.pending_stop_tx = None;
                            }
                        }
                        let _ = url_tx.send(Err(err));
                        return;
                    }
                };

                // Coordinate URL publication with cancellation/stop/shutdown under the state lock.
                let published = {
                    let mut g = inner_task.lock().unwrap();
                    if g.shutting_down || g.generation != my_gen || g.pending_pid != Some(pid) {
                        false
                    } else {
                        g.pending_pid = None;
                        let active_stop_tx = g.pending_stop_tx.take();
                        if let Some(prev_tx) = g.stop_tx.take() {
                            let _ = prev_tx.send(StopSignal::Kill);
                        }
                        g.child_generation = my_gen;
                        g.child_pid = Some(pid);
                        g.stop_tx = active_stop_tx;
                        g.url = Some(url.clone());
                        g.supervisor_managed = false;
                        g.recorded_for_adoption =
                            Self::persist_to_status_file(&home_task, Some(&url), Some(pid));
                        cloud_task.sync_if_linked(&home_task, &url);
                        true
                    }
                };

                if !published {
                    if let Some((paused_tx, release_rx)) = before_kill_pause.take() {
                        let _ = paused_tx.send(());
                        let _ = release_rx.await;
                    }
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    let _ = url_tx.send(Err("Tunnel start cancelled".to_owned()));
                    return;
                }

                // Drain remaining stderr so child never stalls.
                tokio::spawn(async move {
                    let mut sink = [0u8; 4096];
                    while let Ok(n) = stderr.read(&mut sink).await {
                        if n == 0 {
                            break;
                        }
                    }
                });

                let _ = url_tx.send(Ok(url));

                // Phase 2: published quick tunnel (adoptable across restart only when recorded).
                tokio::select! {
                    _ = child.wait() => {
                        let lost = {
                            let mut g = inner_task.lock().unwrap();
                            if g.child_pid == Some(pid) && g.child_generation == my_gen {
                                g.child_pid = None;
                                g.child_generation = 0;
                                g.stop_tx = None;
                                g.url = None;
                                g.recorded_for_adoption = false;
                                true
                            } else {
                                false
                            }
                        };
                        if lost {
                            let _ = Self::persist_to_status_file(&home_task, None, None);
                            cloud_task.stop_heartbeat();
                        }
                    }
                    sig = stop_rx => {
                        match sig {
                            Ok(StopSignal::DetachForRestart) => {
                                // Recorded tunnel intentionally left running for the restarted process.
                            }
                            Ok(StopSignal::Kill) | Err(_) => {
                                if let Some((paused_tx, release_rx)) = before_kill_pause.take() {
                                    let _ = paused_tx.send(());
                                    let _ = release_rx.await;
                                }
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                            }
                        }
                    }
                }
            });

            url_rx
        };

        let result = match url_rx.await {
            Ok(r) => r,
            Err(_) => Err("Tunnel start cancelled".to_owned()),
        };
        cancel_guard.armed = false;
        result
    }

    fn stop_tunnel_inner(
        &self,
        home: &Path,
        is_shutdown: bool,
    ) -> Vec<tokio::sync::watch::Receiver<bool>> {
        let mut clear_status = false;
        let mut stop_cloud = false;
        let wait_rxs = {
            let mut g = self.inner.lock().unwrap();
            g.generation = g.generation.wrapping_add(1);
            if is_shutdown {
                g.shutting_down = true;
            }
            // Any unrecorded pending startup child is ALWAYS killed, even if `.restarting` exists.
            g.pending_pid = None;
            if let Some(pending_tx) = g.pending_stop_tx.take() {
                let _ = pending_tx.send(StopSignal::Kill);
            }

            let restarting = home.join(".restarting").exists();
            let detach_recorded = restarting
                && g.child_pid.is_some()
                && g.url.is_some()
                && g.recorded_for_adoption;

            if detach_recorded {
                if let Some(tx) = g.stop_tx.take() {
                    let _ = tx.send(StopSignal::DetachForRestart);
                }
                g.child_pid = None;
                g.child_generation = 0;
                g.external_pid = None;
                g.url = None;
                g.recorded_for_adoption = false;
            } else {
                if let Some(tx) = g.stop_tx.take() {
                    let _ = tx.send(StopSignal::Kill);
                }
                let sup_managed = g.supervisor_managed;
                g.child_pid = None;
                g.child_generation = 0;
                g.external_pid = None;
                g.url = None;
                g.recorded_for_adoption = false;
                if !sup_managed && !restarting {
                    clear_status = true;
                }
                stop_cloud = !restarting;
            }
            // Wait for EVERY tracked child (newly stopped, previously cancelled, or superseded)
            // until its owner task finishes reaping or detaches for restart.
            g.tracked_children.values().cloned().collect::<Vec<_>>()
        };
        if clear_status {
            let _ = Self::persist_to_status_file(home, None, None);
        }
        if stop_cloud {
            self.cloud.stop_heartbeat();
        }
        wait_rxs
    }

    async fn drain_tracked(rxs: Vec<tokio::sync::watch::Receiver<bool>>) {
        for mut rx in rxs {
            if !*rx.borrow() {
                let _ = rx.wait_for(|done| *done).await;
            }
        }
    }

    pub fn stop_tunnel(&self, home: &Path) {
        let _ = self.stop_tunnel_inner(home, false);
    }

    #[allow(dead_code)]
    pub async fn stop_tunnel_and_wait(&self, home: &Path) {
        let rxs = self.stop_tunnel_inner(home, false);
        Self::drain_tracked(rxs).await;
    }

    /// Graceful server shutdown: prevents late URL publication, kills and reaps every pending,
    /// retiring (cancelled/superseded), and non-detached server-owned tunnel before returning.
    pub async fn shutdown(&self, home: &Path) {
        let rxs = self.stop_tunnel_inner(home, true);
        Self::drain_tracked(rxs).await;
    }

    fn persist_to_status_file(home: &Path, url: Option<&str>, pid: Option<u32>) -> bool {
        let mut wrote = false;
        let res = update_status_if_exists(home, |obj| {
            obj.insert("shareUrl".into(), json!(url));
            obj.insert("tunnelPid".into(), json!(pid));
            wrote = true;
        });
        res.is_ok() && wrote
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

    #[test]
    fn startup_adoption_populates_url_and_pid_and_stop_preserves_supervisor_status() {
        let dir = tempfile::tempdir().unwrap();
        let status_path = dir.path().join("status.json");
        std::fs::write(
            &status_path,
            r#"{"shareUrl":"https://adopted-demo.trycloudflare.com","tunnelPid":4242}"#,
        )
        .unwrap();
        let svc = TunnelService::default();
        svc.adopt_from_status_on_startup(dir.path());
        assert_eq!(svc.get_tunnel_pid(), Some(4242));
        assert_eq!(
            svc.get_tunnel_url(dir.path()).as_deref(),
            Some("https://adopted-demo.trycloudflare.com")
        );
        // Stopping a supervisor-managed tunnel clears in-memory state without wiping status.json.
        svc.stop_tunnel(dir.path());
        assert_eq!(svc.get_tunnel_pid(), None);
        let status_after: Value =
            serde_json::from_str(&std::fs::read_to_string(&status_path).unwrap()).unwrap();
        assert_eq!(status_after["shareUrl"], "https://adopted-demo.trycloudflare.com");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_tunnel_respects_restarting_marker_and_kills_child_normally() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let fake = bin_dir.join("cloudflared");
        std::fs::write(
            &fake,
            "#!/bin/sh\necho 'INF https://unit-stop.trycloudflare.com' >&2\nexec sleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let status_path = dir.path().join("status.json");
        std::fs::write(&status_path, "{}").unwrap();

        // 1. Normal stop kills and reaps the child and clears status.json.
        let svc = TunnelService::default();
        let url = svc.start_tunnel(dir.path(), 18080).await.unwrap();
        assert_eq!(url, "https://unit-stop.trycloudflare.com");
        let pid = svc.get_tunnel_pid().unwrap();
        assert!(crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_exists));
        svc.stop_tunnel_and_wait(dir.path()).await;
        assert!(!crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_exists));

        // 2. Stop with `.restarting` marker detaches ONLY when recorded in status.json for adoption.
        let url2 = svc.start_tunnel(dir.path(), 18080).await.unwrap();
        assert_eq!(url2, "https://unit-stop.trycloudflare.com");
        let pid2 = svc.get_tunnel_pid().unwrap();
        std::fs::write(dir.path().join(".restarting"), "").unwrap();
        svc.stop_tunnel_and_wait(dir.path()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let still_alive =
            crate::platform::ProcessId::from_u32(pid2).is_some_and(crate::platform::pid_exists);
        // Clean up the intentionally detached sleep child before asserting.
        crate::network::tunnel_registry::kill_process_tree(pid2);
        assert!(still_alive, "expected recorded child to survive stop_tunnel when .restarting exists");

        // 3. Without status.json (not recorded for adoption), even `.restarting` still kills and reaps.
        std::fs::remove_file(&status_path).unwrap();
        let url3 = svc.start_tunnel(dir.path(), 18080).await.unwrap();
        assert_eq!(url3, "https://unit-stop.trycloudflare.com");
        let pid3 = svc.get_tunnel_pid().unwrap();
        svc.stop_tunnel_and_wait(dir.path()).await;
        assert!(
            !crate::platform::ProcessId::from_u32(pid3).is_some_and(crate::platform::pid_exists),
            "expected unrecorded child to be reaped even when .restarting exists"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pending_startup_cancel_and_shutdown_reap_child_and_publish_no_url() {
        use std::os::unix::fs::PermissionsExt;

        async fn wait_for_pid_file(path: &Path) -> u32 {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < deadline {
                if let Ok(raw) = std::fs::read_to_string(path) {
                    if let Ok(pid) = raw.trim().parse::<u32>() {
                        return pid;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("timed out waiting for fake cloudflared start marker at {}", path.display());
        }

        async fn wait_until_reaped(pid: u32) -> bool {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while tokio::time::Instant::now() < deadline {
                if !crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_exists) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            false
        }

        let install_withholding_fake = |home: &Path| {
            let bin_dir = home.join("bin");
            std::fs::create_dir_all(&bin_dir).unwrap();
            let fake = bin_dir.join("cloudflared");
            let marker = home.join("started.pid");
            let marker_tmp = home.join("started.pid.tmp");
            let script = format!(
                "#!/bin/sh\necho $$ > '{}'\nmv '{}' '{}'\nexec sleep 30\n",
                marker_tmp.display(),
                marker_tmp.display(),
                marker.display(),
            );
            std::fs::write(&fake, script).unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(home.join("status.json"), r#"{"shareUrl":null,"tunnelPid":null}"#).unwrap();
            marker
        };

        // Case 1: Cancel `start_tunnel` while the fake child has started and is withholding its URL.
        {
            let dir = tempfile::tempdir().unwrap();
            let marker = install_withholding_fake(dir.path());
            let svc = TunnelService::default();
            let svc_bg = svc.clone();
            let home_bg = dir.path().to_path_buf();
            let handle = tokio::spawn(async move { svc_bg.start_tunnel(&home_bg, 18080).await });

            let pid = wait_for_pid_file(&marker).await;
            assert!(crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_exists));

            handle.abort();
            let _ = handle.await;

            assert!(wait_until_reaped(pid).await, "cancelled pending child pid={pid} was not reaped");
            assert_eq!(svc.get_tunnel_url(dir.path()), None);
            assert_eq!(svc.get_tunnel_pid(), None);
            let status: Value =
                serde_json::from_str(&std::fs::read_to_string(dir.path().join("status.json")).unwrap()).unwrap();
            assert!(status["shareUrl"].is_null());
            assert!(status["tunnelPid"].is_null());
        }

        // Case 2: Shut down while the fake child has started and is withholding its URL.
        {
            let dir = tempfile::tempdir().unwrap();
            let marker = install_withholding_fake(dir.path());
            let svc = TunnelService::default();
            let svc_bg = svc.clone();
            let home_bg = dir.path().to_path_buf();
            let handle = tokio::spawn(async move { svc_bg.start_tunnel(&home_bg, 18080).await });

            let pid = wait_for_pid_file(&marker).await;
            assert!(crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_exists));

            svc.shutdown(dir.path()).await;
            assert!(
                !crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_exists),
                "shutdown returned before pending child pid={pid} was reaped"
            );
            let res = handle.await.unwrap();
            assert!(res.is_err(), "expected start_tunnel to fail on shutdown, got {res:?}");
            assert_eq!(svc.get_tunnel_url(dir.path()), None);
            assert_eq!(svc.get_tunnel_pid(), None);
            let status: Value =
                serde_json::from_str(&std::fs::read_to_string(dir.path().join("status.json")).unwrap()).unwrap();
            assert!(status["shareUrl"].is_null());
            assert!(status["tunnelPid"].is_null());
        }

        // Case 3: Shut down with `.restarting` present while still pending (not yet recorded for adoption).
        {
            let dir = tempfile::tempdir().unwrap();
            let marker = install_withholding_fake(dir.path());
            std::fs::write(dir.path().join(".restarting"), "").unwrap();
            let svc = TunnelService::default();
            let svc_bg = svc.clone();
            let home_bg = dir.path().to_path_buf();
            let handle = tokio::spawn(async move { svc_bg.start_tunnel(&home_bg, 18080).await });

            let pid = wait_for_pid_file(&marker).await;
            svc.shutdown(dir.path()).await;
            assert!(
                !crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_exists),
                "pending child pid={pid} must be reaped even when .restarting exists"
            );
            assert!(handle.await.unwrap().is_err());
            assert_eq!(svc.get_tunnel_url(dir.path()), None);
            let status: Value =
                serde_json::from_str(&std::fs::read_to_string(dir.path().join("status.json")).unwrap()).unwrap();
            assert!(status["shareUrl"].is_null());
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pre_spawn_shutdown_interleaving_never_spawns_late_or_leaks_unregistered_child() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU32, Ordering};

        let install_fake = |home: &Path| {
            let bin_dir = home.join("bin");
            std::fs::create_dir_all(&bin_dir).unwrap();
            let fake = bin_dir.join("cloudflared");
            let marker = home.join("spawned.pid");
            let script = format!(
                "#!/bin/sh\necho $$ > '{}'\necho 'INF https://late-race.trycloudflare.com' >&2\nexec sleep 30\n",
                marker.display(),
            );
            std::fs::write(&fake, script).unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(home.join("status.json"), r#"{"shareUrl":null,"tunnelPid":null}"#).unwrap();
            marker
        };

        // 1. Deterministic pre-spawn interleaving: shutdown runs and returns BEFORE the starter
        // enters the atomic check+spawn+register section. The starter must NOT spawn cloudflared.
        {
            let dir = tempfile::tempdir().unwrap();
            let marker = install_fake(dir.path());
            let svc = TunnelService::default();
            let spawned_pid = Arc::new(AtomicU32::new(0));
            let (reached_tx, reached_rx) = oneshot::channel();
            let (proceed_tx, proceed_rx) = oneshot::channel();

            let svc_bg = svc.clone();
            let home_bg = dir.path().to_path_buf();
            let pid_bg = spawned_pid.clone();
            let start_handle = tokio::spawn(async move {
                svc_bg
                    .start_tunnel_with_hooks(
                        &home_bg,
                        18080,
                        Some((reached_tx, proceed_rx)),
                        Some(pid_bg),
                        None,
                    )
                    .await
            });

            // Starter has completed `ensure_cloudflared` and is paused right before spawn/register.
            reached_rx.await.unwrap();
            // Shutdown runs to completion in that exact window.
            svc.shutdown(dir.path()).await;
            // Release starter; it must observe `shutting_down` under the same lock and never spawn.
            let _ = proceed_tx.send(());
            let res = start_handle.await.unwrap();
            assert!(res.is_err(), "expected start_tunnel to fail after pre-spawn shutdown, got {res:?}");
            assert_eq!(
                spawned_pid.load(Ordering::SeqCst),
                0,
                "cloudflared must never spawn after shutdown completed"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!marker.exists(), "fake cloudflared must never have been executed");
            assert_eq!(svc.get_tunnel_url(dir.path()), None);
            assert_eq!(svc.get_tunnel_pid(), None);
            let status: Value =
                serde_json::from_str(&std::fs::read_to_string(dir.path().join("status.json")).unwrap()).unwrap();
            assert!(status["shareUrl"].is_null());
            assert!(status["tunnelPid"].is_null());
        }

        // 2. Concurrent multithread contention right at the atomic spawn+register vs shutdown lock:
        // whether shutdown or spawn acquires `Inner` first, once `shutdown().await` returns, either
        // nothing ever spawned OR the spawned child is ALREADY killed and reaped, with no URL published.
        for _ in 0..12 {
            let dir = tempfile::tempdir().unwrap();
            let marker = install_fake(dir.path());
            let svc = TunnelService::default();
            let spawned_pid = Arc::new(AtomicU32::new(0));
            let (reached_tx, reached_rx) = oneshot::channel();
            let (proceed_tx, proceed_rx) = oneshot::channel();

            let svc_bg = svc.clone();
            let home_bg = dir.path().to_path_buf();
            let pid_bg = spawned_pid.clone();
            let start_handle = tokio::spawn(async move {
                svc_bg
                    .start_tunnel_with_hooks(
                        &home_bg,
                        18080,
                        Some((reached_tx, proceed_rx)),
                        Some(pid_bg),
                        None,
                    )
                    .await
            });

            reached_rx.await.unwrap();
            let svc_sd = svc.clone();
            let home_sd = dir.path().to_path_buf();
            let shutdown_handle = tokio::spawn(async move {
                svc_sd.shutdown(&home_sd).await;
            });
            let _ = proceed_tx.send(());

            shutdown_handle.await.unwrap();
            // Immediately after `shutdown().await` returns, no spawned child may still exist.
            let pid = spawned_pid.load(Ordering::SeqCst);
            if pid != 0 {
                assert!(
                    !crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_exists),
                    "shutdown returned while spawned child pid={pid} was still alive/unreaped"
                );
            }
            let _ = start_handle.await.unwrap();
            let pid_after = spawned_pid.load(Ordering::SeqCst);
            if pid_after == 0 {
                assert!(!marker.exists(), "child must not spawn after shutdown returned");
            } else {
                assert!(
                    !crate::platform::ProcessId::from_u32(pid_after).is_some_and(crate::platform::pid_exists),
                    "child pid={pid_after} still alive after start_tunnel + shutdown finished"
                );
            }
            assert_eq!(svc.get_tunnel_url(dir.path()), None);
            assert_eq!(svc.get_tunnel_pid(), None);
            let status: Value =
                serde_json::from_str(&std::fs::read_to_string(dir.path().join("status.json")).unwrap()).unwrap();
            assert!(status["shareUrl"].is_null());
            assert!(status["tunnelPid"].is_null());
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_waits_for_retiring_cancelled_and_superseded_children_to_be_reaped() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU32, Ordering};

        let install_withholding_fake = |home: &Path| {
            let bin_dir = home.join("bin");
            std::fs::create_dir_all(&bin_dir).unwrap();
            let fake = bin_dir.join("cloudflared");
            let marker = home.join("started.pid");
            let marker_tmp = home.join("started.pid.tmp");
            let script = format!(
                "#!/bin/sh\necho $$ > '{}'\nmv '{}' '{}'\nexec sleep 30\n",
                marker_tmp.display(),
                marker_tmp.display(),
                marker.display(),
            );
            std::fs::write(&fake, script).unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(home.join("status.json"), r#"{"shareUrl":null,"tunnelPid":null}"#).unwrap();
            marker
        };

        // Case 1: Abort waiting start while owner is paused before kill/reap; shutdown must
        // remain pending until the owner is released and finishes reaping the child.
        {
            let dir = tempfile::tempdir().unwrap();
            let _marker = install_withholding_fake(dir.path());
            let svc = TunnelService::default();
            let spawned_pid = Arc::new(AtomicU32::new(0));
            let (paused_tx, paused_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();

            let svc_bg = svc.clone();
            let home_bg = dir.path().to_path_buf();
            let pid_bg = spawned_pid.clone();
            let start_handle = tokio::spawn(async move {
                svc_bg
                    .start_tunnel_with_hooks(
                        &home_bg,
                        18080,
                        None,
                        Some(pid_bg),
                        Some((paused_tx, release_rx)),
                    )
                    .await
            });

            // Wait until the child is spawned and registered.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let pid = loop {
                let p = spawned_pid.load(Ordering::SeqCst);
                if p != 0 {
                    break p;
                }
                assert!(tokio::time::Instant::now() < deadline, "timed out waiting for child spawn");
                tokio::time::sleep(Duration::from_millis(5)).await;
            };

            // Abort the waiting start -> PendingCancelGuard clears pending_pid/pending_stop_tx
            // and sends Kill, which pauses the owner right before child.kill()/child.wait().
            start_handle.abort();
            let _ = start_handle.await;
            paused_rx.await.unwrap();

            // Start shutdown while the cancelled child is retiring (not yet killed/reaped).
            let svc_sd = svc.clone();
            let home_sd = dir.path().to_path_buf();
            let shutdown_handle = tokio::spawn(async move {
                svc_sd.shutdown(&home_sd).await;
            });

            tokio::time::sleep(Duration::from_millis(80)).await;
            assert!(
                !shutdown_handle.is_finished(),
                "shutdown must stay pending while retiring cancelled child pid={pid} is not yet reaped"
            );
            assert!(
                crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_exists),
                "child pid={pid} should still be alive while owner is paused before kill"
            );

            // Release owner so it kills and reaps the child; shutdown must then complete.
            let _ = release_tx.send(());
            tokio::time::timeout(Duration::from_secs(5), shutdown_handle)
                .await
                .expect("shutdown timed out after releasing retiring owner")
                .unwrap();

            assert!(
                !crate::platform::ProcessId::from_u32(pid).is_some_and(crate::platform::pid_exists),
                "retiring cancelled child pid={pid} must be reaped before shutdown returns"
            );
            assert_eq!(svc.get_tunnel_url(dir.path()), None);
            assert_eq!(svc.get_tunnel_pid(), None);
            let status: Value =
                serde_json::from_str(&std::fs::read_to_string(dir.path().join("status.json")).unwrap()).unwrap();
            assert!(status["shareUrl"].is_null());
            assert!(status["tunnelPid"].is_null());
        }

        // Case 2: Superseding start sends Kill to child #1 while owner #1 is paused before kill;
        // shutdown must wait until BOTH retiring child #1 and active pending child #2 are reaped.
        {
            let dir = tempfile::tempdir().unwrap();
            let _marker = install_withholding_fake(dir.path());
            let svc = TunnelService::default();
            let pid1_slot = Arc::new(AtomicU32::new(0));
            let pid2_slot = Arc::new(AtomicU32::new(0));
            let (paused1_tx, paused1_rx) = oneshot::channel();
            let (release1_tx, release1_rx) = oneshot::channel();

            let svc1 = svc.clone();
            let home1 = dir.path().to_path_buf();
            let p1s = pid1_slot.clone();
            let h1 = tokio::spawn(async move {
                svc1.start_tunnel_with_hooks(&home1, 18080, None, Some(p1s), Some((paused1_tx, release1_rx)))
                    .await
            });

            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let pid1 = loop {
                let p = pid1_slot.load(Ordering::SeqCst);
                if p != 0 {
                    break p;
                }
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(5)).await;
            };

            // Start #2 supersedes #1, triggering Kill on owner #1 (which pauses before kill).
            let svc2 = svc.clone();
            let home2 = dir.path().to_path_buf();
            let p2s = pid2_slot.clone();
            let h2 = tokio::spawn(async move {
                svc2.start_tunnel_with_hooks(&home2, 18080, None, Some(p2s), None)
                    .await
            });

            paused1_rx.await.unwrap();
            let pid2 = loop {
                let p = pid2_slot.load(Ordering::SeqCst);
                if p != 0 {
                    break p;
                }
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(5)).await;
            };

            let svc_sd = svc.clone();
            let home_sd = dir.path().to_path_buf();
            let shutdown_handle = tokio::spawn(async move {
                svc_sd.shutdown(&home_sd).await;
            });

            tokio::time::sleep(Duration::from_millis(80)).await;
            assert!(
                !shutdown_handle.is_finished(),
                "shutdown must remain pending until superseded child pid={pid1} is reaped"
            );

            let _ = release1_tx.send(());
            tokio::time::timeout(Duration::from_secs(5), shutdown_handle)
                .await
                .expect("shutdown timed out after releasing superseded owner")
                .unwrap();
            let _ = h1.await;
            let _ = h2.await;

            assert!(!crate::platform::ProcessId::from_u32(pid1).is_some_and(crate::platform::pid_exists));
            assert!(!crate::platform::ProcessId::from_u32(pid2).is_some_and(crate::platform::pid_exists));
            assert_eq!(svc.get_tunnel_url(dir.path()), None);
            assert_eq!(svc.get_tunnel_pid(), None);
        }
    }
}
