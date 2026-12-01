//! Web Browser host, tab manager, viewer hub, page features, and input/screencast bridge
//! (`browser-host.ts`, `browser-tabs.ts`, `viewer-hub.ts`, `page-features.ts`, `input-bridge.ts`).
use super::{
    cdp::{
        self, chrome_memory_mb, downloads_dir, free_loopback_port, kill_orphan_chrome,
        preferred_transport, start_chrome, uploads_dir, CdpConnection, CdpEvent, CdpTransportKind,
        RunningChrome,
    },
    egress::{EgressGuard, EgressOptions, EGRESS_CANARY_HOST},
    files::DownloadManager,
    locate::{install_hint, pick_browser},
    protocol::{
        encode_picture_frame, idle_deadline, resolve_address, AddressResult, ClientMessage,
    },
    settings::{
        forwarded_public_hosts, is_allowed_by_env, parse_settings, NonceStore, WebBrowserSettings,
    },
};
use crate::{api, bootstrap::choices, Server};
use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    sync::mpsc,
    task::JoinHandle,
};

const CANARY_TIMEOUT: Duration = Duration::from_secs(6);
const DIALOG_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
pub struct Viewport {
    pub css_width: i64,
    pub css_height: i64,
    pub dpr: f64,
    pub mobile: bool,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            css_width: 1280,
            css_height: 800,
            dpr: 1.0,
            mobile: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabInfo {
    pub id: String,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_back: bool,
    pub can_forward: bool,
    pub ai: bool,
}

#[derive(Debug, Clone)]
pub struct TabRecord {
    pub info: TabInfo,
    pub session_id: String,
}

#[derive(Debug, Clone)]
pub enum OutboundFrame {
    Text(String),
    Binary(Vec<u8>),
    Close(u16, String),
}

#[derive(Clone)]
pub struct ViewerHandle {
    pub id: String,
    pub is_public: bool,
    pub tx: mpsc::UnboundedSender<OutboundFrame>,
}

impl ViewerHandle {
    pub fn send_json(&self, v: &Value) {
        let _ = self.tx.send(OutboundFrame::Text(v.to_string()));
    }
    pub fn send_binary(&self, bytes: Vec<u8>) {
        let _ = self.tx.send(OutboundFrame::Binary(bytes));
    }
    pub fn close(&self, code: u16, reason: &str) {
        let _ = self.tx.send(OutboundFrame::Close(code, reason.to_string()));
    }
}

struct PendingDialog {
    session_id: String,
    timer: JoinHandle<()>,
}

struct PendingChooser {
    session_id: String,
    backend_node_id: i64,
}

struct Inner {
    state: &'static str, // "stopped" | "starting" | "running" | "stopping" | "crashed"
    generation: u64,
    chrome: Option<RunningChrome>,
    egress: Option<EgressGuard>,
    tabs: Vec<TabRecord>,
    active_tab_id: Option<String>,
    streamed_tab_id: Option<String>,
    viewers: HashMap<String, ViewerHandle>,
    controller_id: Option<String>,
    visible_viewers: HashSet<String>,
    viewport: Viewport,
    ram_mb: Option<u64>,
    last_visible_at: i64,
    last_input_at: i64,
    last_ai_at: i64,
    idle_stop_minutes: i64,
    jpeg_quality: i64,
    max_tabs: i64,
    ai_held_by_user: bool,
    dialogs: HashMap<String, PendingDialog>,
    choosers: HashMap<String, PendingChooser>,
    bg_tasks: Vec<JoinHandle<()>>,
    own_ports: HashSet<u16>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            state: "stopped",
            generation: 0,
            chrome: None,
            egress: None,
            tabs: Vec::new(),
            active_tab_id: None,
            streamed_tab_id: None,
            viewers: HashMap::new(),
            controller_id: None,
            visible_viewers: HashSet::new(),
            viewport: Viewport::default(),
            ram_mb: None,
            last_visible_at: 0,
            last_input_at: 0,
            last_ai_at: 0,
            idle_stop_minutes: 10,
            jpeg_quality: 55,
            max_tabs: 4,
            ai_held_by_user: false,
            dialogs: HashMap::new(),
            choosers: HashMap::new(),
            bg_tasks: Vec::new(),
            own_ports: HashSet::new(),
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone)]
pub struct WebBrowserState {
    inner: Arc<Mutex<Inner>>,
    start_lock: Arc<tokio::sync::Mutex<()>>,
    pub nonces: Arc<NonceStore>,
    pub downloads: Arc<DownloadManager>,
    frame_seq: Arc<AtomicU32>,
}

impl Default for WebBrowserState {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner::default())),
            start_lock: Arc::new(tokio::sync::Mutex::new(())),
            nonces: Arc::new(NonceStore::default()),
            downloads: Arc::new(DownloadManager::default()),
            frame_seq: Arc::new(AtomicU32::new(0)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StartError {
    pub code: &'static str,
    pub message: String,
}

impl WebBrowserState {
    pub fn register_own_port(&self, port: u16) {
        if port > 0 {
            self.inner.lock().unwrap().own_ports.insert(port);
        }
    }

    pub fn state_name(&self) -> &'static str {
        self.inner.lock().unwrap().state
    }

    pub fn status_message(&self, message: Option<&str>) -> Value {
        let g = self.inner.lock().unwrap();
        let idle_stop_at = if g.state == "running" {
            let now = now_ms();
            let last_vis = if g.visible_viewers.is_empty() {
                g.last_visible_at
            } else {
                now
            };
            Some(idle_deadline(
                g.idle_stop_minutes * 60_000,
                g.visible_viewers.len(),
                last_vis,
                g.last_input_at,
                g.last_ai_at,
            ))
        } else {
            None
        };
        let mut obj = json!({
            "type": "status",
            "state": g.state,
            "ramMB": g.ram_mb,
            "tabCount": g.tabs.len(),
            "idleStopAt": idle_stop_at,
        });
        if let Some(m) = message {
            obj["message"] = json!(m);
        }
        obj
    }

    pub fn tabs_message(&self) -> Value {
        let g = self.inner.lock().unwrap();
        let list: Vec<TabInfo> = g.tabs.iter().map(|t| t.info.clone()).collect();
        json!({
            "type": "tabs",
            "list": list,
            "activeTabId": g.active_tab_id,
        })
    }

    pub fn broadcast(&self, msg: &Value) {
        let viewers: Vec<ViewerHandle> = {
            let g = self.inner.lock().unwrap();
            g.viewers.values().cloned().collect()
        };
        for v in viewers {
            v.send_json(msg);
        }
    }

    pub fn add_viewer(&self, viewer: ViewerHandle, settings: &WebBrowserSettings) {
        let (hello, status, ai, controllers) = {
            let mut g = self.inner.lock().unwrap();
            g.idle_stop_minutes = settings.idle_stop_minutes;
            g.jpeg_quality = settings.jpeg_quality;
            g.max_tabs = settings.max_tabs;
            let tabs: Vec<TabInfo> = g.tabs.iter().map(|t| t.info.clone()).collect();
            let hello = json!({
                "type": "hello",
                "tabs": tabs,
                "activeTabId": g.active_tab_id,
                "limits": {
                    "maxTabs": settings.max_tabs,
                    "idleStopMinutes": settings.idle_stop_minutes,
                    "fpsCap": settings.stream_fps_cap(),
                    "audio": settings.audio,
                }
            });
            let ai = json!({
                "type": "ai",
                "active": false,
                "sessionTitle": Value::Null,
                "heldByUser": g.ai_held_by_user,
            });
            g.viewers.insert(viewer.id.clone(), viewer.clone());
            g.controller_id = Some(viewer.id.clone());
            let controllers: Vec<(ViewerHandle, bool)> = g
                .viewers
                .values()
                .map(|v| (v.clone(), v.id == viewer.id))
                .collect();
            drop(g);
            let status = self.status_message(None);
            (hello, status, ai, controllers)
        };
        viewer.send_json(&hello);
        viewer.send_json(&status);
        viewer.send_json(&ai);
        for (v, is_you) in controllers {
            v.send_json(&json!({ "type": "controller", "isYou": is_you }));
        }
        let me = self.clone();
        tokio::spawn(async move {
            me.restream().await;
        });
    }

    pub fn remove_viewer(&self, viewer_id: &str) {
        let cdp_to_stop = {
            let mut g = self.inner.lock().unwrap();
            g.viewers.remove(viewer_id);
            g.visible_viewers.remove(viewer_id);
            g.last_visible_at = now_ms();
            if g.controller_id.as_deref() == Some(viewer_id) {
                g.controller_id = None;
                let sid = g
                    .streamed_tab_id
                    .take()
                    .and_then(|id| g.tabs.iter().find(|t| t.info.id == id))
                    .map(|t| t.session_id.clone());
                sid.and_then(|s| g.chrome.as_ref().map(|c| (c.cdp.clone(), s)))
            } else {
                None
            }
        };
        if let Some((cdp, sid)) = cdp_to_stop {
            tokio::spawn(async move {
                let _ = cdp.send("Page.stopScreencast", json!({}), Some(&sid)).await;
            });
        }
    }

    pub fn drop_public_viewers(&self) {
        let dropped: Vec<ViewerHandle> = {
            let mut g = self.inner.lock().unwrap();
            let ids: Vec<String> = g
                .viewers
                .values()
                .filter(|v| v.is_public)
                .map(|v| v.id.clone())
                .collect();
            let mut out = Vec::new();
            for id in ids {
                if let Some(v) = g.viewers.remove(&id) {
                    g.visible_viewers.remove(&id);
                    if g.controller_id.as_deref() == Some(id.as_str()) {
                        g.controller_id = None;
                        g.streamed_tab_id = None;
                    }
                    out.push(v);
                }
            }
            out
        };
        for v in dropped {
            v.close(1008, "the web browser is turned off for public links");
        }
    }

    pub fn apply_settings(&self, s: &Server, settings: &WebBrowserSettings, share_host: &Value) {
        let mut g = self.inner.lock().unwrap();
        g.idle_stop_minutes = settings.idle_stop_minutes;
        g.jpeg_quality = settings.jpeg_quality;
        g.max_tabs = settings.max_tabs;
        if let Some(egress) = &g.egress {
            let devtools_port = g.chrome.as_ref().and_then(|c| c.devtools_port);
            egress.update(build_egress_options(
                &s.home,
                s.port,
                &g.own_ports,
                settings,
                devtools_port,
                share_host,
            ));
        }
    }

    fn set_state(&self, state: &'static str, message: Option<&str>) {
        {
            let mut g = self.inner.lock().unwrap();
            g.state = state;
            if state != "running" {
                g.streamed_tab_id = None;
            }
        }
        let msg = self.status_message(message);
        self.broadcast(&msg);
    }

    pub async fn ensure_started(&self, s: &Server) -> Result<(), StartError> {
        if self.state_name() == "running" {
            return Ok(());
        }
        let _guard = self.start_lock.lock().await;
        if self.state_name() == "running" {
            return Ok(());
        }
        self.start_locked(s).await
    }

    async fn start_locked(&self, s: &Server) -> Result<(), StartError> {
        let gen = self.inner.lock().unwrap().generation;
        let check_live = || -> Result<(), StartError> {
            if self.inner.lock().unwrap().generation != gen {
                return Err(StartError {
                    code: "start-failed",
                    message: "The browser was stopped while it was starting.".into(),
                });
            }
            Ok(())
        };

        if !is_allowed_by_env() {
            return Err(StartError {
                code: "disabled",
                message: "WEB_BROWSER_ENABLED=0 turns the browser off on this host.".into(),
            });
        }
        let (settings, share_host, cfg_port) = api::db(s.clone(), |db| {
            let wb = choices::read(db, "web_browser")?;
            let sh = choices::read(db, "share_host")?;
            let port_v = choices::read(db, "port").unwrap_or(Value::Null);
            let cfg_port = port_v.as_u64().and_then(|n| u16::try_from(n).ok());
            Ok((parse_settings(&wb), sh, cfg_port))
        })
        .await
        .map_err(|e| StartError {
            code: "start-failed",
            message: e.1,
        })?;

        if settings.enabled != Some(true) {
            return Err(StartError {
                code: if settings.enabled == Some(false) {
                    "disabled"
                } else {
                    "not-decided"
                },
                message: "The web browser is turned off in Settings.".into(),
            });
        }
        let browser = pick_browser(settings.browser_path.as_deref())
            .await
            .ok_or_else(|| StartError {
                code: "no-browser",
                message: format!("No Chrome or Edge found. {}", install_hint()),
            })?;

        {
            let mut g = self.inner.lock().unwrap();
            g.idle_stop_minutes = settings.idle_stop_minutes;
            g.jpeg_quality = settings.jpeg_quality;
            g.max_tabs = settings.max_tabs;
        }
        self.set_state("starting", None);

        let res: Result<(), StartError> = async {
            kill_orphan_chrome(&s.home).await;
            check_live()?;

            let transport = preferred_transport();
            let devtools_port = if transport == CdpTransportKind::Port {
                Some(free_loopback_port().map_err(|e| StartError {
                    code: "start-failed",
                    message: e,
                })?)
            } else {
                None
            };

            let own_ports = self.inner.lock().unwrap().own_ports.clone();
            let mut egress_opts = build_egress_options(
                &s.home,
                s.port,
                &own_ports,
                &settings,
                devtools_port,
                &share_host,
            );
            if let Some(p) = cfg_port {
                egress_opts.blocked_local_ports.insert(p);
            }
            let egress = EgressGuard::start(egress_opts)
                .await
                .map_err(|e| StartError {
                    code: "start-failed",
                    message: e,
                })?;
            let egress_port = egress.port;
            let mut blocked_rx = egress.subscribe_blocked();
            {
                let mut g = self.inner.lock().unwrap();
                g.egress = Some(egress);
            }
            check_live()?;

            let me_b = self.clone();
            let blocked_task = tokio::spawn(async move {
                while let Ok(ev) = blocked_rx.recv().await {
                    me_b.broadcast(&json!({
                        "type": "blocked",
                        "url": ev.url,
                        "reason": ev.reason,
                    }));
                }
            });

            let chrome = start_chrome(&s.home, &browser.path, egress_port, transport, devtools_port)
                .await
                .map_err(|e| StartError {
                    code: "start-failed",
                    message: e,
                })?;
            let cdp = chrome.cdp.clone();
            let chrome_pid = chrome.pid;
            let mut exited_rx = chrome.exited_rx.clone();
            {
                let mut g = self.inner.lock().unwrap();
                g.chrome = Some(chrome);
                g.bg_tasks.push(blocked_task);
            }
            check_live()?;

            // Spawn Chrome unexpected-exit watcher.
            let me_exit = self.clone();
            let exit_task = tokio::spawn(async move {
                while exited_rx.changed().await.is_ok() {
                    if exited_rx.borrow().is_some() {
                        if me_exit.state_name() == "running" {
                            me_exit.teardown().await;
                            me_exit.set_state("crashed", Some("The browser closed unexpectedly."));
                        }
                        break;
                    }
                }
            });

            // Spawn CDP event dispatcher.
            let mut cdp_rx = cdp.subscribe();
            let me_cdp = self.clone();
            let home_c = s.home.clone();
            let cdp_c = cdp.clone();
            let cdp_task = tokio::spawn(async move {
                while let Ok(ev) = cdp_rx.recv().await {
                    me_cdp.on_cdp_event(&cdp_c, &home_c, ev).await;
                }
            });
            {
                let mut g = self.inner.lock().unwrap();
                g.bg_tasks.push(exit_task);
                g.bg_tasks.push(cdp_task);
            }

            // Enable target discovery & auto-attach, and configure download directory.
            cdp.send("Target.setDiscoverTargets", json!({"discover": true}), None)
                .await
                .map_err(|e| StartError {
                    code: "start-failed",
                    message: e,
                })?;
            cdp.send(
                "Target.setAutoAttach",
                json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}),
                None,
            )
            .await
            .map_err(|e| StartError {
                code: "start-failed",
                message: e,
            })?;

            let dl_dir = downloads_dir(&s.home);
            let _ = std::fs::create_dir_all(&dl_dir);
            self.downloads.prune_old(&dl_dir);
            let _ = cdp
                .send(
                    "Browser.setDownloadBehavior",
                    json!({
                        "behavior": "allowAndName",
                        "downloadPath": dl_dir.to_string_lossy(),
                        "eventsEnabled": true,
                    }),
                    None,
                )
                .await;

            // Wait briefly for initial about:blank tab; open one if none auto-attached.
            for _ in 0..50 {
                if !self.inner.lock().unwrap().tabs.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let probe = {
                let first = self
                    .inner
                    .lock()
                    .unwrap()
                    .tabs
                    .first()
                    .map(|t| t.info.id.clone());
                match first {
                    Some(id) => Some(id),
                    None => self.open_tab(&cdp, &format!("http://{EGRESS_CANARY_HOST}/")).await,
                }
            };
            if let Some(ref id) = probe {
                let _ = self
                    .navigate_tab(&cdp, id, &format!("http://{EGRESS_CANARY_HOST}/"))
                    .await;
            }

            let canary_ok = {
                let handle = {
                    let g = self.inner.lock().unwrap();
                    g.egress.as_ref().map(|e| e.canary_handle())
                };
                match handle {
                    None => false,
                    Some((notify, seen)) => {
                        if seen.load(Ordering::SeqCst) {
                            true
                        } else {
                            let deadline = tokio::time::Instant::now() + CANARY_TIMEOUT;
                            loop {
                                if seen.load(Ordering::SeqCst) {
                                    break true;
                                }
                                if self.inner.lock().unwrap().generation != gen {
                                    break false;
                                }
                                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                                if rem.is_zero() {
                                    break seen.load(Ordering::SeqCst);
                                }
                                let step = rem.min(Duration::from_millis(50));
                                let _ = tokio::time::timeout(step, notify.notified()).await;
                            }
                        }
                    }
                }
            };
            check_live()?;
            if !canary_ok {
                return Err(StartError {
                    code: "proxy-bypassed",
                    message: "Chrome did not use PPM's network guard (a machine policy may override its proxy), so it was stopped.".into(),
                });
            }
            if let Some(ref id) = probe {
                let _ = self.navigate_tab(&cdp, id, "about:blank").await;
            }
            check_live()?;

            {
                let mut g = self.inner.lock().unwrap();
                g.active_tab_id = probe.or_else(|| g.tabs.first().map(|t| t.info.id.clone()));
                g.last_input_at = now_ms();
                g.ram_mb = chrome_memory_mb(chrome_pid);
            }
            self.set_state("running", None);
            let tabs_msg = self.tabs_message();
            self.broadcast(&tabs_msg);
            self.restream().await;
            Ok(())
        }
        .await;

        if let Err(err) = res {
            self.teardown().await;
            self.set_state("crashed", Some(&err.message));
            return Err(err);
        }
        Ok(())
    }

    pub async fn stop(&self) {
        {
            let mut g = self.inner.lock().unwrap();
            g.generation = g.generation.wrapping_add(1);
        }
        let _guard = self.start_lock.lock().await;
        if self.state_name() == "stopped" {
            return;
        }
        self.set_state("stopping", None);
        self.teardown().await;
        self.set_state("stopped", None);
    }

    async fn teardown(&self) {
        let (chrome, egress, tasks, dialogs) = {
            let mut g = self.inner.lock().unwrap();
            g.ram_mb = None;
            g.tabs.clear();
            g.active_tab_id = None;
            g.streamed_tab_id = None;
            g.choosers.clear();
            let dialogs: Vec<PendingDialog> = g.dialogs.drain().map(|(_, d)| d).collect();
            let tasks: Vec<JoinHandle<()>> = g.bg_tasks.drain(..).collect();
            (g.chrome.take(), g.egress.take(), tasks, dialogs)
        };
        for d in dialogs {
            d.timer.abort();
        }
        for t in tasks {
            t.abort();
        }
        if let Some(c) = chrome {
            c.stop().await;
        }
        if let Some(e) = egress {
            e.stop();
        }
    }

    async fn on_cdp_event(&self, cdp: &Arc<CdpConnection>, home: &std::path::Path, ev: CdpEvent) {
        let p = &ev.params;
        match ev.method.as_str() {
            "Target.attachedToTarget" if ev.session_id.is_none() => {
                let info = &p["targetInfo"];
                let target_type = info["type"].as_str().unwrap_or("");
                let target_id = info["targetId"].as_str().unwrap_or("").to_string();
                let session_id = p["sessionId"].as_str().unwrap_or("").to_string();
                let waiting = p["waitingForDebugger"].as_bool().unwrap_or(false);
                if target_type != "page" || target_id.is_empty() || session_id.is_empty() {
                    if waiting && !session_id.is_empty() {
                        let _ = cdp
                            .send("Runtime.runIfWaitingForDebugger", json!({}), Some(&session_id))
                            .await;
                    }
                    return;
                }
                let url = info["url"].as_str().unwrap_or("about:blank").to_string();
                let title = info["title"].as_str().unwrap_or("").to_string();
                let over_limit = {
                    let g = self.inner.lock().unwrap();
                    !g.tabs.iter().any(|t| t.info.id == target_id)
                        && (g.tabs.len() as i64) >= g.max_tabs
                };
                if over_limit {
                    self.broadcast(&json!({
                        "type": "blocked",
                        "url": url,
                        "reason": "tab-limit",
                    }));
                    let _ = cdp
                        .send("Target.closeTarget", json!({"targetId": target_id}), None)
                        .await;
                    return;
                }
                let vp = {
                    let mut g = self.inner.lock().unwrap();
                    if let Some(existing) = g.tabs.iter_mut().find(|t| t.info.id == target_id) {
                        existing.session_id = session_id.clone();
                        existing.info.url = url;
                        existing.info.title = title;
                    } else {
                        g.tabs.push(TabRecord {
                            info: TabInfo {
                                id: target_id.clone(),
                                url,
                                title,
                                loading: false,
                                can_back: false,
                                can_forward: false,
                                ai: false,
                            },
                            session_id: session_id.clone(),
                        });
                    }
                    if g.active_tab_id.is_none() {
                        g.active_tab_id = Some(target_id.clone());
                    }
                    g.viewport
                };
                let _ = cdp.send("Page.enable", json!({}), Some(&session_id)).await;
                let _ = cdp
                    .send(
                        "Page.setInterceptFileChooserDialog",
                        json!({"enabled": true}),
                        Some(&session_id),
                    )
                    .await;
                apply_viewport(cdp, &session_id, vp).await;
                if waiting {
                    let _ = cdp
                        .send("Runtime.runIfWaitingForDebugger", json!({}), Some(&session_id))
                        .await;
                }
                let msg = self.tabs_message();
                self.broadcast(&msg);
            }
            "Target.detachedFromTarget" if ev.session_id.is_none() => {
                let target_id = p["targetId"].as_str().unwrap_or("");
                let sid = p["sessionId"].as_str().unwrap_or("");
                let (changed, needs_restream) = {
                    let mut g = self.inner.lock().unwrap();
                    let before = g.tabs.len();
                    g.tabs.retain(|t| t.info.id != target_id && t.session_id != sid);
                    let removed = g.tabs.len() != before;
                    if g.active_tab_id.as_deref() == Some(target_id) {
                        g.active_tab_id = g.tabs.first().map(|t| t.info.id.clone());
                    }
                    let nr = g.controller_id.is_some() && g.active_tab_id != g.streamed_tab_id;
                    (removed, nr)
                };
                if changed {
                    let msg = self.tabs_message();
                    self.broadcast(&msg);
                }
                if needs_restream {
                    self.restream().await;
                }
            }
            "Target.targetInfoChanged" => {
                let info = &p["targetInfo"];
                let target_id = info["targetId"].as_str().unwrap_or("");
                let changed = {
                    let mut g = self.inner.lock().unwrap();
                    if let Some(t) = g.tabs.iter_mut().find(|t| t.info.id == target_id) {
                        let url = info["url"].as_str().unwrap_or(&t.info.url).to_string();
                        let title = info["title"].as_str().unwrap_or(&t.info.title).to_string();
                        if t.info.url != url || t.info.title != title {
                            t.info.url = url;
                            t.info.title = title;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if changed {
                    let msg = self.tabs_message();
                    self.broadcast(&msg);
                }
            }
            "Page.frameNavigated" | "Page.loadEventFired" => {
                if let Some(sid) = ev.session_id.as_deref() {
                    if let Some(url) = p["frame"]["url"].as_str() {
                        let mut g = self.inner.lock().unwrap();
                        if let Some(t) = g.tabs.iter_mut().find(|t| t.session_id == sid) {
                            t.info.url = url.to_string();
                            t.info.loading = false;
                        }
                    }
                    if let Ok(hist) = cdp
                        .send("Page.getNavigationHistory", json!({}), Some(sid))
                        .await
                    {
                        let idx = hist["currentIndex"].as_i64().unwrap_or(0);
                        let len = hist["entries"].as_array().map(|a| a.len() as i64).unwrap_or(0);
                        let mut g = self.inner.lock().unwrap();
                        if let Some(t) = g.tabs.iter_mut().find(|t| t.session_id == sid) {
                            t.info.can_back = idx > 0;
                            t.info.can_forward = idx < len - 1;
                            t.info.loading = false;
                        }
                    }
                    let msg = self.tabs_message();
                    self.broadcast(&msg);
                }
            }
            "Page.screencastFrame" => {
                let Some(sid) = ev.session_id.as_deref() else {
                    return;
                };
                let (controller, active_match) = {
                    let g = self.inner.lock().unwrap();
                    let active = g
                        .active_tab_id
                        .as_ref()
                        .and_then(|id| g.tabs.iter().find(|t| &t.info.id == id))
                        .is_some_and(|t| t.session_id == sid);
                    let ctrl = g
                        .controller_id
                        .as_ref()
                        .and_then(|id| g.viewers.get(id))
                        .cloned();
                    (ctrl, active)
                };
                if active_match {
                    if let (Some(ctrl), Some(b64)) = (controller, p["data"].as_str()) {
                        if let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(b64) {
                            let seq = self.frame_seq.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
                            let w = p["metadata"]["deviceWidth"]
                                .as_f64()
                                .unwrap_or(1280.0)
                                .round()
                                .clamp(0.0, 65535.0) as u16;
                            let h = p["metadata"]["deviceHeight"]
                                .as_f64()
                                .unwrap_or(800.0)
                                .round()
                                .clamp(0.0, 65535.0) as u16;
                            ctrl.send_binary(encode_picture_frame(seq, w, h, &jpeg));
                        }
                    }
                }
                if let Some(frame_sid) = p["sessionId"].as_i64() {
                    let _ = cdp
                        .send(
                            "Page.screencastFrameAck",
                            json!({"sessionId": frame_sid}),
                            Some(sid),
                        )
                        .await;
                }
            }
            "Page.javascriptDialogOpening" => {
                let Some(sid) = ev.session_id.clone() else {
                    return;
                };
                let id = uuid::Uuid::new_v4().to_string();
                let kind = match p["type"].as_str() {
                    Some(k @ ("alert" | "confirm" | "prompt" | "beforeunload")) => k,
                    _ => "alert",
                };
                let message: String = p["message"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(4000)
                    .collect();
                let default_text = p["defaultPrompt"].as_str().unwrap_or("").to_string();
                let origin = {
                    let g = self.inner.lock().unwrap();
                    g.tabs
                        .iter()
                        .find(|t| t.session_id == sid)
                        .and_then(|t| url::Url::parse(&t.info.url).ok())
                        .map(|u| u.origin().ascii_serialization())
                        .unwrap_or_default()
                };
                let me = self.clone();
                let cdp_c = cdp.clone();
                let id_c = id.clone();
                let sid_c = sid.clone();
                let timer = tokio::spawn(async move {
                    tokio::time::sleep(DIALOG_TIMEOUT).await;
                    me.inner.lock().unwrap().dialogs.remove(&id_c);
                    let _ = cdp_c
                        .send(
                            "Page.handleJavaScriptDialog",
                            json!({"accept": false}),
                            Some(&sid_c),
                        )
                        .await;
                    me.broadcast(&json!({"type": "dialog.closed", "id": id_c}));
                });
                self.inner.lock().unwrap().dialogs.insert(
                    id.clone(),
                    PendingDialog {
                        session_id: sid,
                        timer,
                    },
                );
                self.broadcast(&json!({
                    "type": "dialog",
                    "id": id,
                    "kind": kind,
                    "origin": origin,
                    "message": message,
                    "defaultText": default_text,
                }));
            }
            "Page.javascriptDialogClosed" => {
                let Some(sid) = ev.session_id.as_deref() else {
                    return;
                };
                let closed_ids: Vec<String> = {
                    let mut g = self.inner.lock().unwrap();
                    let ids: Vec<String> = g
                        .dialogs
                        .iter()
                        .filter(|(_, d)| d.session_id == sid)
                        .map(|(k, _)| k.clone())
                        .collect();
                    for id in &ids {
                        if let Some(d) = g.dialogs.remove(id) {
                            d.timer.abort();
                        }
                    }
                    ids
                };
                for id in closed_ids {
                    self.broadcast(&json!({"type": "dialog.closed", "id": id}));
                }
            }
            "Page.fileChooserOpened" => {
                let Some(sid) = ev.session_id.clone() else {
                    return;
                };
                let Some(backend_node_id) = p["backendNodeId"].as_i64() else {
                    return;
                };
                let chooser_id = uuid::Uuid::new_v4().to_string();
                let multiple = p["mode"].as_str() == Some("selectMultiple");
                let ctrl = {
                    let mut g = self.inner.lock().unwrap();
                    g.choosers.insert(
                        chooser_id.clone(),
                        PendingChooser {
                            session_id: sid,
                            backend_node_id,
                        },
                    );
                    g.controller_id
                        .as_ref()
                        .and_then(|id| g.viewers.get(id))
                        .cloned()
                };
                if let Some(c) = ctrl {
                    c.send_json(&json!({
                        "type": "fileChooser",
                        "chooserId": chooser_id,
                        "multiple": multiple,
                        "accept": "",
                    }));
                }
            }
            "Browser.downloadWillBegin" => {
                let guid = p["guid"].as_str().unwrap_or("").to_string();
                if guid.is_empty() {
                    return;
                }
                let suggested = p["suggestedFilename"]
                    .as_str()
                    .unwrap_or("download")
                    .to_string();
                let rec = self.downloads.on_will_begin(guid, suggested);
                let mut v = serde_json::to_value(&rec).unwrap_or(json!({}));
                v["type"] = json!("download");
                self.broadcast(&v);
            }
            "Browser.downloadProgress" => {
                let guid = p["guid"].as_str().unwrap_or("");
                let received = p["receivedBytes"].as_u64().unwrap_or(0);
                let total = p["totalBytes"].as_u64();
                let state = p["state"].as_str().unwrap_or("");
                if let Some((rec, cancel)) = self.downloads.on_progress(guid, received, total, state)
                {
                    if cancel {
                        let _ = cdp
                            .send("Browser.cancelDownload", json!({"guid": rec.id}), None)
                            .await;
                    }
                    let mut v = serde_json::to_value(&rec).unwrap_or(json!({}));
                    v["type"] = json!("download");
                    self.broadcast(&v);
                }
            }
            "Target.targetCreated" => {
                let info = &p["targetInfo"];
                if info["type"].as_str() == Some("page")
                    && info["openerId"].as_str().is_some_and(|s| !s.is_empty())
                {
                    if let Some(id) = info["targetId"].as_str().map(str::to_owned) {
                        let me = self.clone();
                        tokio::spawn(async move {
                            for _ in 0..50 {
                                if me.inner.lock().unwrap().tabs.iter().any(|t| t.info.id == id) {
                                    me.activate_tab(&id).await;
                                    return;
                                }
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                        });
                    }
                }
            }
            _ => {
                let _ = home;
            }
        }
    }

    async fn open_tab(&self, cdp: &Arc<CdpConnection>, url: &str) -> Option<String> {
        let at_limit = {
            let g = self.inner.lock().unwrap();
            (g.tabs.len() as i64) >= g.max_tabs
        };
        if at_limit {
            self.broadcast(&json!({
                "type": "blocked",
                "url": url,
                "reason": "tab-limit",
            }));
            return None;
        }
        let res = cdp
            .send("Target.createTarget", json!({"url": "about:blank"}), None)
            .await
            .ok()?;
        let target_id = res["targetId"].as_str()?.to_string();
        for _ in 0..100 {
            if self
                .inner
                .lock()
                .unwrap()
                .tabs
                .iter()
                .any(|t| t.info.id == target_id)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if !url.is_empty() && url != "about:blank" {
            let _ = self.navigate_tab(cdp, &target_id, url).await;
        }
        Some(target_id)
    }

    async fn navigate_tab(&self, cdp: &Arc<CdpConnection>, tab_id: &str, url: &str) -> Result<(), String> {
        let sid = self
            .inner
            .lock()
            .unwrap()
            .tabs
            .iter()
            .find(|t| t.info.id == tab_id)
            .map(|t| t.session_id.clone())
            .ok_or_else(|| "no such tab".to_string())?;
        cdp.send("Page.navigate", json!({"url": url}), Some(&sid))
            .await
            .map(|_| ())
    }

    pub async fn activate_tab(&self, tab_id: &str) {
        let cdp = {
            let mut g = self.inner.lock().unwrap();
            if !g.tabs.iter().any(|t| t.info.id == tab_id) {
                return;
            }
            g.active_tab_id = Some(tab_id.to_string());
            g.chrome.as_ref().map(|c| c.cdp.clone())
        };
        if let Some(cdp) = cdp {
            let _ = cdp
                .send("Target.activateTarget", json!({"targetId": tab_id}), None)
                .await;
        }
        let msg = self.tabs_message();
        self.broadcast(&msg);
        self.restream().await;
    }

    async fn restream(&self) {
        let work = {
            let mut g = self.inner.lock().unwrap();
            let has_ctrl = g
                .controller_id
                .as_ref()
                .is_some_and(|id| g.viewers.contains_key(id));
            let cdp = g.chrome.as_ref().map(|c| c.cdp.clone());
            let tab = g
                .active_tab_id
                .as_ref()
                .and_then(|id| g.tabs.iter().find(|t| &t.info.id == id))
                .cloned();
            if !has_ctrl || cdp.is_none() || tab.is_none() {
                g.streamed_tab_id = None;
                return;
            }
            let tab = tab.unwrap();
            g.streamed_tab_id = Some(tab.info.id.clone());
            (cdp.unwrap(), tab.session_id, g.viewport, g.jpeg_quality)
        };
        let (cdp, sid, vp, quality) = work;
        apply_viewport(&cdp, &sid, vp).await;
        let _ = cdp
            .send(
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": quality,
                    "maxWidth": (vp.css_width as f64 * vp.dpr).round() as i64,
                    "maxHeight": (vp.css_height as f64 * vp.dpr).round() as i64,
                    "everyNthFrame": 1,
                }),
                Some(&sid),
            )
            .await;
    }

    pub async fn on_client_message(&self, home: &std::path::Path, viewer: &ViewerHandle, msg: ClientMessage) {
        match msg {
            ClientMessage::Visibility { visible } => {
                let mut g = self.inner.lock().unwrap();
                if visible {
                    g.visible_viewers.insert(viewer.id.clone());
                } else {
                    g.visible_viewers.remove(&viewer.id);
                }
                g.last_visible_at = now_ms();
                return;
            }
            ClientMessage::Takeover => {
                let controllers: Vec<(ViewerHandle, bool)> = {
                    let mut g = self.inner.lock().unwrap();
                    g.controller_id = Some(viewer.id.clone());
                    g.viewers
                        .values()
                        .map(|v| (v.clone(), v.id == viewer.id))
                        .collect()
                };
                for (v, is_you) in controllers {
                    v.send_json(&json!({ "type": "controller", "isYou": is_you }));
                }
                self.restream().await;
                return;
            }
            _ => {}
        }

        let (is_controller, cdp, active_tab, vp) = {
            let g = self.inner.lock().unwrap();
            let is_ctrl = g.controller_id.as_deref() == Some(viewer.id.as_str());
            let cdp = g.chrome.as_ref().map(|c| c.cdp.clone());
            let active = g
                .active_tab_id
                .as_ref()
                .and_then(|id| g.tabs.iter().find(|t| &t.info.id == id))
                .cloned();
            (is_ctrl, cdp, active, g.viewport)
        };
        if !is_controller {
            return;
        }

        match msg {
            ClientMessage::AiRelease => {
                let changed = {
                    let mut g = self.inner.lock().unwrap();
                    let prev = g.ai_held_by_user;
                    g.ai_held_by_user = true;
                    !prev
                };
                if changed {
                    self.broadcast(&json!({
                        "type": "ai",
                        "active": false,
                        "sessionTitle": Value::Null,
                        "heldByUser": true,
                    }));
                }
            }
            ClientMessage::AiReturn => {
                let changed = {
                    let mut g = self.inner.lock().unwrap();
                    let prev = g.ai_held_by_user;
                    g.ai_held_by_user = false;
                    prev
                };
                if changed {
                    self.broadcast(&json!({
                        "type": "ai",
                        "active": false,
                        "sessionTitle": Value::Null,
                        "heldByUser": false,
                    }));
                }
            }
            ClientMessage::Viewport {
                css_width,
                css_height,
                dpr,
                mobile,
            } => {
                self.inner.lock().unwrap().viewport = Viewport {
                    css_width,
                    css_height,
                    dpr,
                    mobile,
                };
                self.restream().await;
            }
            ClientMessage::Navigate { url } => {
                self.inner.lock().unwrap().last_input_at = now_ms();
                match resolve_address(&url) {
                    AddressResult::Ok(resolved) => {
                        if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                            let _ = self.navigate_tab(&cdp, &tab.info.id, &resolved).await;
                        }
                    }
                    AddressResult::Scheme => {
                        viewer.send_json(&json!({
                            "type": "blocked",
                            "url": url,
                            "reason": "scheme",
                        }));
                    }
                    AddressResult::Empty => {}
                }
            }
            ClientMessage::Back | ClientMessage::Forward => {
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    if let Ok(h) = cdp
                        .send("Page.getNavigationHistory", json!({}), Some(&tab.session_id))
                        .await
                    {
                        let idx = h["currentIndex"].as_i64().unwrap_or(0);
                        let delta = if matches!(msg, ClientMessage::Back) { -1 } else { 1 };
                        let target = idx + delta;
                        if target >= 0 {
                            if let Some(entry_id) = h["entries"]
                                .as_array()
                                .and_then(|a| a.get(target as usize))
                                .and_then(|e| e["id"].as_i64())
                            {
                                let _ = cdp
                                    .send(
                                        "Page.navigateToHistoryEntry",
                                        json!({"entryId": entry_id}),
                                        Some(&tab.session_id),
                                    )
                                    .await;
                            }
                        }
                    }
                }
            }
            ClientMessage::Reload => {
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let _ = cdp.send("Page.reload", json!({}), Some(&tab.session_id)).await;
                }
            }
            ClientMessage::Stop => {
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let _ = cdp
                        .send("Page.stopLoading", json!({}), Some(&tab.session_id))
                        .await;
                }
            }
            ClientMessage::TabOpen { url } => {
                let target_url = match url {
                    Some(raw) => match resolve_address(&raw) {
                        AddressResult::Ok(u) => u,
                        AddressResult::Scheme => {
                            viewer.send_json(&json!({
                                "type": "blocked",
                                "url": raw,
                                "reason": "scheme",
                            }));
                            return;
                        }
                        AddressResult::Empty => "about:blank".into(),
                    },
                    None => "about:blank".into(),
                };
                if let Some(cdp) = cdp {
                    if let Some(id) = self.open_tab(&cdp, &target_url).await {
                        self.activate_tab(&id).await;
                    }
                }
            }
            ClientMessage::TabClose { tab_id } => {
                if let Some(cdp) = cdp {
                    let _ = cdp
                        .send("Target.closeTarget", json!({"targetId": tab_id}), None)
                        .await;
                }
                let next_id = {
                    let g = self.inner.lock().unwrap();
                    if g.active_tab_id.as_deref() == Some(tab_id.as_str())
                        || g.active_tab_id.is_none()
                    {
                        g.tabs
                            .iter()
                            .find(|t| t.info.id != tab_id)
                            .map(|t| t.info.id.clone())
                    } else {
                        None
                    }
                };
                if let Some(next) = next_id {
                    self.activate_tab(&next).await;
                }
            }
            ClientMessage::TabActivate { tab_id } => {
                self.activate_tab(&tab_id).await;
            }
            ClientMessage::Pointer {
                x_frac,
                y_frac,
                button,
                down,
                click_count,
            } => {
                self.inner.lock().unwrap().last_input_at = now_ms();
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let x = (x_frac * vp.css_width as f64).round();
                    let y = (y_frac * vp.css_height as f64).round();
                    let kind = match down {
                        Some(true) => "mousePressed",
                        Some(false) => "mouseReleased",
                        None => "mouseMoved",
                    };
                    let mut params = json!({
                        "type": kind,
                        "x": x,
                        "y": y,
                        "button": button,
                    });
                    if let Some(cc) = click_count {
                        params["clickCount"] = json!(cc);
                    }
                    let _ = cdp
                        .send("Input.dispatchMouseEvent", params, Some(&tab.session_id))
                        .await;
                }
            }
            ClientMessage::Wheel {
                x_frac,
                y_frac,
                dx,
                dy,
            } => {
                self.inner.lock().unwrap().last_input_at = now_ms();
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let x = (x_frac * vp.css_width as f64).round();
                    let y = (y_frac * vp.css_height as f64).round();
                    let _ = cdp
                        .send(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseWheel",
                                "x": x,
                                "y": y,
                                "deltaX": dx,
                                "deltaY": dy,
                            }),
                            Some(&tab.session_id),
                        )
                        .await;
                }
            }
            ClientMessage::Key {
                down,
                key,
                code,
                location,
                modifiers,
                repeat,
            } => {
                self.inner.lock().unwrap().last_input_at = now_ms();
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let mods = (if modifiers.alt { 1 } else { 0 })
                        | (if modifiers.ctrl { 2 } else { 0 })
                        | (if modifiers.meta { 4 } else { 0 })
                        | (if modifiers.shift { 8 } else { 0 });
                    let _ = cdp
                        .send(
                            "Input.dispatchKeyEvent",
                            json!({
                                "type": if down { "keyDown" } else { "keyUp" },
                                "key": key,
                                "code": code,
                                "location": location,
                                "modifiers": mods,
                                "autoRepeat": repeat,
                            }),
                            Some(&tab.session_id),
                        )
                        .await;
                }
            }
            ClientMessage::Text { text } => {
                self.inner.lock().unwrap().last_input_at = now_ms();
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let _ = cdp
                        .send(
                            "Input.insertText",
                            json!({"text": text}),
                            Some(&tab.session_id),
                        )
                        .await;
                }
            }
            ClientMessage::Compose {
                text,
                sel_start,
                sel_end,
            } => {
                self.inner.lock().unwrap().last_input_at = now_ms();
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let _ = cdp
                        .send(
                            "Input.imeSetComposition",
                            json!({"text": text, "selectionStart": sel_start, "selectionEnd": sel_end}),
                            Some(&tab.session_id),
                        )
                        .await;
                }
            }
            ClientMessage::Touch { phase, points } => {
                self.inner.lock().unwrap().last_input_at = now_ms();
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let kind = match phase.as_str() {
                        "start" => "touchStart",
                        "move" => "touchMove",
                        "end" => "touchEnd",
                        _ => "touchCancel",
                    };
                    let pts: Vec<Value> = points
                        .iter()
                        .map(|p| {
                            json!({
                                "id": p.id,
                                "x": (p.x_frac * vp.css_width as f64).round(),
                                "y": (p.y_frac * vp.css_height as f64).round(),
                            })
                        })
                        .collect();
                    let _ = cdp
                        .send(
                            "Input.dispatchTouchEvent",
                            json!({"type": kind, "touchPoints": pts}),
                            Some(&tab.session_id),
                        )
                        .await;
                }
            }
            ClientMessage::ReleaseAll | ClientMessage::FrameAck { .. } => {}
            ClientMessage::ClipboardPaste { text } => {
                self.inner.lock().unwrap().last_input_at = now_ms();
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let _ = cdp
                        .send(
                            "Input.insertText",
                            json!({"text": text}),
                            Some(&tab.session_id),
                        )
                        .await;
                }
            }
            ClientMessage::ClipboardCopyRequest => {
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    const COPY_SCRIPT: &str = r#"(() => { const a = document.activeElement; if (a && (a.tagName === "INPUT" || a.tagName === "TEXTAREA") && typeof a.selectionStart === "number") return a.value.slice(a.selectionStart, a.selectionEnd); return String(getSelection() ?? ""); })()"#;
                    if let Ok(world) = cdp
                        .send(
                            "Page.createIsolatedWorld",
                            json!({"frameId": tab.info.id, "worldName": "ppm-copy"}),
                            Some(&tab.session_id),
                        )
                        .await
                    {
                        if let Some(ctx_id) = world["executionContextId"].as_i64() {
                            if let Ok(eval) = cdp
                                .send(
                                    "Runtime.evaluate",
                                    json!({
                                        "expression": COPY_SCRIPT,
                                        "contextId": ctx_id,
                                        "returnByValue": true,
                                    }),
                                    Some(&tab.session_id),
                                )
                                .await
                            {
                                let text = eval["result"]["value"].as_str().unwrap_or("");
                                viewer.send_json(&json!({
                                    "type": "clipboard.copy",
                                    "text": text,
                                }));
                            }
                        }
                    }
                }
            }
            ClientMessage::DialogAnswer { id, accept, text } => {
                let dialog = self.inner.lock().unwrap().dialogs.remove(&id);
                if let (Some(d), Some(cdp)) = (dialog, cdp) {
                    d.timer.abort();
                    let mut params = json!({"accept": accept});
                    if let Some(t) = text {
                        params["promptText"] = json!(t);
                    }
                    let _ = cdp
                        .send("Page.handleJavaScriptDialog", params, Some(&d.session_id))
                        .await;
                    self.broadcast(&json!({"type": "dialog.closed", "id": id}));
                }
            }
            ClientMessage::FileChoose {
                chooser_id,
                upload_ids,
            } => {
                let chooser = self.inner.lock().unwrap().choosers.remove(&chooser_id);
                if let (Some(ch), Some(cdp)) = (chooser, cdp) {
                    let up_dir = uploads_dir(home);
                    let files: Vec<String> = upload_ids
                        .iter()
                        .filter_map(|id| super::files::upload_path(&up_dir, id))
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    let _ = cdp
                        .send(
                            "DOM.setFileInputFiles",
                            json!({"backendNodeId": ch.backend_node_id, "files": files}),
                            Some(&ch.session_id),
                        )
                        .await;
                }
            }
            ClientMessage::FileCancel { chooser_id } => {
                let chooser = self.inner.lock().unwrap().choosers.remove(&chooser_id);
                if let (Some(ch), Some(cdp)) = (chooser, cdp) {
                    let _ = cdp
                        .send(
                            "DOM.setFileInputFiles",
                            json!({"backendNodeId": ch.backend_node_id, "files": []}),
                            Some(&ch.session_id),
                        )
                        .await;
                }
            }
            ClientMessage::Auth { .. } | ClientMessage::Visibility { .. } | ClientMessage::Takeover => {}
        }
    }
}

fn build_egress_options(
    home: &std::path::Path,
    server_port: u16,
    own_ports: &HashSet<u16>,
    settings: &WebBrowserSettings,
    devtools_port: Option<u16>,
    share_host: &Value,
) -> EgressOptions {
    let mut blocked_local_ports: HashSet<u16> = own_ports.iter().copied().filter(|&p| p > 0).collect();
    if server_port > 0 {
        blocked_local_ports.insert(server_port);
    }
    if let Some(dp) = devtools_port {
        blocked_local_ports.insert(dp);
    }
    let blocked_host_names: HashSet<String> = forwarded_public_hosts(home, share_host)
        .into_iter()
        .map(|h| super::settings::host_name(Some(&h)))
        .filter(|h| !h.is_empty())
        .collect();
    EgressOptions {
        allow_localhost: settings.allow_localhost,
        allow_lan: settings.allow_lan,
        blocked_local_ports,
        blocked_host_names,
    }
}

async fn apply_viewport(cdp: &Arc<CdpConnection>, sid: &str, vp: Viewport) {
    let _ = cdp
        .send(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": vp.css_width,
                "height": vp.css_height,
                "deviceScaleFactor": vp.dpr,
                "mobile": vp.mobile,
            }),
            Some(sid),
        )
        .await;
    let _ = cdp
        .send(
            "Emulation.setTouchEmulationEnabled",
            json!({"enabled": vp.mobile, "maxTouchPoints": if vp.mobile { 5 } else { 1 }}),
            Some(sid),
        )
        .await;
}

pub fn clear_data_dirs(home: &std::path::Path) {
    for dir in [cdp::profile_dir(home), downloads_dir(home), uploads_dir(home)] {
        let _ = std::fs::remove_dir_all(dir);
    }
    let _ = std::fs::remove_file(cdp::tabs_file(home));
}
