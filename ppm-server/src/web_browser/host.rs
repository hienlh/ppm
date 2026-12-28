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
        encode_picture_frame, encode_video_frame, idle_deadline, resolve_address, AddressResult,
        ClientMessage,
    },
    settings::{
        forwarded_public_hosts, is_allowed_by_env, parse_settings, NonceStore, WebBrowserSettings,
    },
    video::{self, VideoEncoder, VideoOut},
};
use crate::media_h264;
use crate::{api, bootstrap::choices, Server};
use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc,
    task::JoinHandle,
};

const CANARY_TIMEOUT: Duration = Duration::from_secs(6);
const DIALOG_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_IN_FLIGHT_FRAMES: usize = 2;
/// The same bound for video, which also counts the pictures in the encoder: one more slot, for
/// the picture being encoded, or encoding time would come out of the frame rate (measured on
/// loopback: 56 fps with JPEG, 46 with video at 2).
const MAX_IN_FLIGHT_VIDEO: usize = MAX_IN_FLIGHT_FRAMES + 1;
/// JPEG quality Chrome is asked for when its pictures are re-encoded as video: high enough that
/// the second encode does not stack on the first one's artefacts (ppm/90 D).
const VIDEO_SOURCE_QUALITY: i64 = 90;
/// A page that stops changing sends nothing more, and the last picture of a scroll was encoded
/// for motion. After this long without a picture the last one is encoded again, `REFINE_PASSES`
/// times, which brings a still page to full detail.
const REFINE_AFTER: Duration = Duration::from_millis(150);
const REFINE_PASSES: usize = 2;
const REFINE_GAP: Duration = Duration::from_millis(40);
/// Refine passes wait for the link to be idle; past this they are given up.
const REFINE_TRIES: usize = 50;
/// A picture handed to the encoder holds a pacer slot until its unit comes out; one with no unit
/// this long after it went in gives its slot back, so a swallowed picture cannot stall the pacer.
const VIDEO_STALE_PICTURE: Duration = Duration::from_secs(1);
/// A viewer whose queue overflowed this many times within `VIDEO_RESTART_WINDOW` (each one a new
/// encoder and a full key picture) is on a link too slow for video: back to JPEG.
const VIDEO_RESTART_LIMIT: usize = 3;
const VIDEO_RESTART_WINDOW: Duration = Duration::from_secs(30);
pub const MAX_QUEUED_FRAMES: usize = 4;
const SETTLE_MS: Duration = Duration::from_millis(120);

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
pub enum OutboundControl {
    Text(String),
    Close(u16, String),
}

#[derive(Clone)]
pub struct ViewerHandle {
    pub id: String,
    pub is_public: bool,
    pub ctrl_tx: mpsc::UnboundedSender<OutboundControl>,
    pub frame_tx: mpsc::Sender<Vec<u8>>,
}

impl ViewerHandle {
    pub fn send_json(&self, v: &Value) {
        let _ = self.ctrl_tx.send(OutboundControl::Text(v.to_string()));
    }
    /// Bounded non-blocking enqueue: a stalled viewer drops excess JPEGs instead of growing RAM.
    pub fn send_binary(&self, bytes: Vec<u8>) -> bool {
        self.frame_tx.try_send(bytes).is_ok()
    }
    pub fn close(&self, code: u16, reason: &str) {
        let _ = self
            .ctrl_tx
            .send(OutboundControl::Close(code, reason.to_string()));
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

#[derive(Default)]
struct HeldInput {
    buttons: u32,
    /// Ordered `(code, key, vk)` matching JS `Map` iteration order.
    keys: Vec<(String, String, u32)>,
}

impl HeldInput {
    fn key_down(&mut self, code: String, key: String, vk: u32) {
        if let Some(slot) = self.keys.iter_mut().find(|(c, _, _)| c == &code) {
            slot.1 = key;
            slot.2 = vk;
        } else {
            self.keys.push((code, key, vk));
        }
    }

    fn key_up(&mut self, code: &str) {
        self.keys.retain(|(c, _, _)| c != code);
    }

    /// CDP `modifiers` bits of the Alt/Ctrl/Meta/Shift keys held now: a pointer message carries
    /// none, and Shift+click only extends a selection when the mouse event says Shift is down.
    fn modifiers(&self) -> u32 {
        self.keys.iter().fold(0, |m, (code, _, _)| {
            m | match code.as_str() {
                "AltLeft" | "AltRight" => 1,
                "ControlLeft" | "ControlRight" => 2,
                "MetaLeft" | "MetaRight" => 4,
                "ShiftLeft" | "ShiftRight" => 8,
                _ => 0,
            }
        })
    }

    fn drain_release_calls(&mut self) -> Vec<(&'static str, Value)> {
        let mut calls = Vec::new();
        for (code, key, vk) in self.keys.drain(..) {
            calls.push((
                "Input.dispatchKeyEvent",
                json!({
                    "type": "keyUp",
                    "key": key,
                    "code": code,
                    "windowsVirtualKeyCode": vk,
                }),
            ));
        }
        if self.buttons != 0 {
            self.buttons = 0;
            calls.push((
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseReleased",
                    "x": 0,
                    "y": 0,
                    "button": "left",
                    "buttons": 0,
                    "clickCount": 1,
                }),
            ));
        }
        calls
    }
}

const LINK_WINDOW_MS: i64 = 2000;
const SCROLL_TARGET_FPS: f64 = 12.0;

#[derive(Default)]
pub(crate) struct LinkMonitor {
    acks: Vec<i64>,
    limited: Vec<i64>,
}

impl LinkMonitor {
    pub(crate) fn on_viewer_ack(&mut self, at: i64) {
        self.acks.push(at);
        self.prune(at);
    }

    pub(crate) fn on_viewer_limited(&mut self, at: i64) {
        if self.limited.last().copied() == Some(at) {
            return;
        }
        self.limited.push(at);
        self.prune(at);
    }

    pub(crate) fn link_fps(&mut self, now: i64) -> Option<f64> {
        self.prune(now);
        if self.limited.is_empty() || self.acks.len() < 3 {
            return None;
        }
        let span = self.acks.last()? - self.acks.first()?;
        (span > 0).then(|| ((self.acks.len() - 1) as f64 * 1000.0) / span as f64)
    }

    pub(crate) fn reset(&mut self) {
        self.acks.clear();
        self.limited.clear();
    }

    fn prune(&mut self, now: i64) {
        let from = now - LINK_WINDOW_MS;
        self.acks.retain(|&t| t >= from);
        self.limited.retain(|&t| t >= from);
    }
}

pub(crate) fn choose_scale(moving: bool, link_fps: Option<f64>, cap_fps: f64) -> f64 {
    let Some(fps) = link_fps else {
        return 1.0;
    };
    if !moving {
        return 1.0;
    }
    let target = cap_fps.min(SCROLL_TARGET_FPS);
    for (scale, bytes_ratio) in [(1.0, 1.0), (0.75, 0.57), (0.5, 0.29)] {
        if fps / bytes_ratio >= target {
            return scale;
        }
    }
    0.5
}

pub(crate) struct PacerState {
    session_id: Option<String>,
    pub(crate) in_flight: usize,
    pub(crate) chrome_unacked: usize,
    chrome_session: i64,
    last_ack_at: Option<Instant>,
    ack_timer: Option<JoinHandle<()>>,
    settle_timer: Option<JoinHandle<()>>,
    input_pending: bool,
    held_since_input: bool,
    scale: f64,
    link: LinkMonitor,
}

impl Default for PacerState {
    fn default() -> Self {
        Self {
            session_id: None,
            in_flight: 0,
            chrome_unacked: 0,
            chrome_session: 0,
            last_ack_at: None,
            ack_timer: None,
            settle_timer: None,
            input_pending: false,
            held_since_input: false,
            scale: 1.0,
            link: LinkMonitor::default(),
        }
    }
}

impl PacerState {
    fn clear_timers(&mut self) {
        if let Some(t) = self.ack_timer.take() {
            t.abort();
        }
        if let Some(t) = self.settle_timer.take() {
            t.abort();
        }
    }

    fn reset(&mut self, reset_in_flight: bool) {
        self.clear_timers();
        self.session_id = None;
        if reset_in_flight {
            self.in_flight = 0;
            self.scale = 1.0;
            self.link.reset();
        }
        self.chrome_unacked = 0;
        self.chrome_session = 0;
        self.last_ack_at = None;
        self.input_pending = false;
        self.held_since_input = false;
    }

    /// Record arrival of a Chrome screencast frame: only frames queued for the viewer
    /// consume an in-flight ACK slot; dropped frames still need Chrome ACK accounting.
    pub(crate) fn note_chrome_frame(&mut self, queued_to_viewer: bool, chrome_session: i64) {
        if queued_to_viewer {
            self.in_flight += 1;
        }
        self.chrome_unacked += 1;
        self.chrome_session = chrome_session;
    }
}

/// Video for the viewer in control (ppm/90 D).
#[derive(Default)]
struct VideoSlot {
    /// Viewers that can decode H.264 and asked for it.
    wanted: HashSet<String>,
    /// Viewers whose video failed on this connection: they get JPEG from then on.
    failed: HashSet<String>,
    running: Option<RunningVideo>,
    /// Restart the encoder at the next restream: the viewer needs a key picture.
    restart: bool,
    gen: u64,
    /// When `overflows_of`'s queue overflowed, newest last (`VIDEO_RESTART_LIMIT`): another
    /// viewer's overflows never count against a new controller.
    overflows: VecDeque<Instant>,
    overflows_of: Option<String>,
}

struct RunningVideo {
    encoder: Arc<VideoEncoder>,
    viewer_id: String,
    size: (u32, u32),
    plan: video::VideoPlan,
    gen: u64,
    configured: bool,
    dropping_until_key: bool,
    refine: Option<JoinHandle<()>>,
    /// Pictures in the encoder that hold a pacer slot, oldest first, by when they went in. With
    /// `-bf 0` each picture gives one unit, in order: the unit takes over its picture's slot.
    encoding: VecDeque<Instant>,
    /// Gives back the slots of pictures that never came out (`VIDEO_STALE_PICTURE`).
    stall_guard: Option<JoinHandle<()>>,
}

impl Drop for RunningVideo {
    fn drop(&mut self) {
        self.encoder.stop();
        for t in [self.refine.take(), self.stall_guard.take()].into_iter().flatten() {
            t.abort();
        }
    }
}

/// Gives back the pacer slots of pictures in the encoder for longer than `VIDEO_STALE_PICTURE`.
fn release_stale_pictures(encoding: &mut VecDeque<Instant>, pacer: &mut PacerState, now: Instant) -> usize {
    let mut n = 0;
    while encoding.front().is_some_and(|t| now.duration_since(*t) >= VIDEO_STALE_PICTURE) {
        encoding.pop_front();
        n += 1;
    }
    pacer.in_flight = pacer.in_flight.saturating_sub(n);
    n
}

/// What a unit out of the encoder asks for once the lock is released.
enum UnitAfter {
    Nothing,
    /// A slot was given back without a viewer ack.
    MaybeAck,
    Restart,
    GiveUp(String, usize),
}

/// The refine pass's answer.
enum Refine {
    Pushed,
    Busy,
    Gone,
}

impl Inner {
    /// Stops the running encoder; the slots its pictures held go back to the pacer.
    fn take_video(&mut self) -> Option<RunningVideo> {
        let run = self.video.running.take();
        if let Some(r) = &run {
            self.pacer.in_flight = self.pacer.in_flight.saturating_sub(r.encoding.len());
        }
        run
    }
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
    auto_fps: bool,
    fps_cap: i64,
    jpeg_quality: i64,
    max_tabs: i64,
    ai_control: super::ai_control::AiControlLock,
    ai_targets: HashSet<String>,
    ai_refs_by_tab: HashMap<String, HashMap<String, i64>>,
    dialogs: HashMap<String, PendingDialog>,
    choosers: HashMap<String, PendingChooser>,
    bg_tasks: Vec<JoinHandle<()>>,
    own_ports: HashSet<u16>,
    held_input: HeldInput,
    pacer: PacerState,
    video: VideoSlot,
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
            auto_fps: true,
            fps_cap: 12,
            jpeg_quality: 55,
            max_tabs: 4,
            ai_control: super::ai_control::AiControlLock::default(),
            ai_targets: HashSet::new(),
            ai_refs_by_tab: HashMap::new(),
            dialogs: HashMap::new(),
            choosers: HashMap::new(),
            bg_tasks: Vec::new(),
            own_ports: HashSet::new(),
            held_input: HeldInput::default(),
            pacer: PacerState::default(),
            video: VideoSlot::default(),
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
    restream_lock: Arc<tokio::sync::Mutex<()>>,
    pub nonces: Arc<NonceStore>,
    pub downloads: Arc<DownloadManager>,
    /// The browser card a chat's AI waits on, shared by that chat's simultaneous calls (ppm/479).
    pub asks: Arc<super::grant_asks::GrantAsks>,
    frame_seq: Arc<AtomicU32>,
}

impl Default for WebBrowserState {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner::default())),
            start_lock: Arc::new(tokio::sync::Mutex::new(())),
            restream_lock: Arc::new(tokio::sync::Mutex::new(())),
            nonces: Arc::new(NonceStore::default()),
            downloads: Arc::new(DownloadManager::default()),
            asks: Arc::default(),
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

    pub fn touch_ai(&self) {
        self.inner.lock().unwrap().last_ai_at = now_ms();
    }

    pub fn ai_is_granted(&self, session_id: &str) -> bool {
        self.inner.lock().unwrap().ai_control.is_granted(session_id)
    }

    /// Lets the chat use the browser for [`super::ai_control::AI_GRANT_TTL_MS`] (memory only: a restart ends it).
    pub fn ai_grant(&self, session_id: &str) {
        self.inner.lock().unwrap().ai_control.grant(session_id);
    }

    /// The grants running now: (chat id, when each ends in ms since the epoch), the soonest end first.
    pub fn ai_grants(&self) -> Vec<(String, i64)> {
        self.inner.lock().unwrap().ai_control.grants_at(now_ms())
    }

    /// Ends one chat's grant; false when it had none running.
    pub fn ai_revoke(&self, session_id: &str) -> bool {
        self.inner.lock().unwrap().ai_control.revoke(session_id)
    }

    /// Ends every grant; how many were running.
    pub fn ai_revoke_all(&self) -> usize {
        self.inner.lock().unwrap().ai_control.revoke_all()
    }

    pub(crate) fn has_dialog(&self, session_id: &str) -> bool {
        self.inner.lock().unwrap().dialogs.values().any(|d| d.session_id == session_id)
    }

    pub fn ai_is_held_by_user(&self) -> bool {
        self.inner.lock().unwrap().ai_control.state().held_by_user
    }

    pub fn ai_control_message(&self) -> Value {
        self.inner.lock().unwrap().ai_control.state().to_ws_message()
    }

    pub fn ai_begin(&self, session_id: &str, session_title: Option<String>) -> bool {
        let changed_msg = {
            let mut g = self.inner.lock().unwrap();
            let Some(msg) = g.ai_control.begin_at(session_id, session_title, now_ms()) else {
                return false;
            };
            let me = self.clone();
            let handle = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(
                    (super::ai_control::AI_ACTIVE_WINDOW_MS + 50) as u64,
                ))
                .await;
                let msg = me.ai_control_message();
                me.broadcast(&msg);
            });
            g.ai_control.replace_timer(handle);
            msg
        };
        if let Some(msg) = changed_msg {
            self.broadcast(&msg);
        }
        true
    }

    fn take_back_if_ai_active(&self) {
        let msg = {
            let mut g = self.inner.lock().unwrap();
            if g.ai_control.state().active {
                g.ai_control.take_back()
            } else {
                None
            }
        };
        if let Some(m) = msg {
            self.broadcast(&m);
        }
    }

    pub(crate) fn cdp_connection(&self) -> Option<Arc<CdpConnection>> {
        self.inner
            .lock()
            .unwrap()
            .chrome
            .as_ref()
            .map(|c| c.cdp.clone())
    }

    pub(crate) fn newest_ai_tab(&self) -> Option<TabRecord> {
        self.inner
            .lock()
            .unwrap()
            .tabs
            .iter()
            .rfind(|t| t.info.ai)
            .cloned()
    }

    pub(crate) fn tab_by_id(&self, tab_id: &str) -> Option<TabRecord> {
        self.inner
            .lock()
            .unwrap()
            .tabs
            .iter()
            .find(|t| t.info.id == tab_id)
            .cloned()
    }

    pub(crate) fn active_tab_id(&self) -> Option<String> {
        self.inner.lock().unwrap().active_tab_id.clone()
    }

    pub(crate) fn max_tabs(&self) -> i64 {
        self.inner.lock().unwrap().max_tabs
    }

    pub(crate) fn ai_ref_node(&self, tab_id: &str, ref_name: &str) -> Option<i64> {
        self.inner
            .lock()
            .unwrap()
            .ai_refs_by_tab
            .get(tab_id)
            .and_then(|m| m.get(ref_name))
            .copied()
    }

    pub(crate) fn set_ai_refs(&self, tab_id: &str, refs: HashMap<String, i64>) {
        self.inner
            .lock()
            .unwrap()
            .ai_refs_by_tab
            .insert(tab_id.to_owned(), refs);
    }

    pub(crate) fn clear_ai_refs(&self, tab_id: &str) {
        self.inner.lock().unwrap().ai_refs_by_tab.remove(tab_id);
    }

    pub fn add_viewer(&self, viewer: ViewerHandle, settings: &WebBrowserSettings) {
        let (hello, status, ai, controllers) = {
            let mut g = self.inner.lock().unwrap();
            g.idle_stop_minutes = settings.idle_stop_minutes;
            g.auto_fps = settings.auto_fps;
            g.fps_cap = settings.fps_cap;
            g.jpeg_quality = settings.stream_jpeg_quality();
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
            let ai = g.ai_control.state().to_ws_message();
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
        let cleanup = {
            let mut g = self.inner.lock().unwrap();
            g.viewers.remove(viewer_id);
            g.visible_viewers.remove(viewer_id);
            g.video.wanted.remove(viewer_id);
            g.video.failed.remove(viewer_id);
            if g.video.running.as_ref().is_some_and(|r| r.viewer_id == viewer_id) {
                drop(g.take_video());
            }
            g.last_visible_at = now_ms();
            if g.controller_id.as_deref() == Some(viewer_id) {
                g.controller_id = None;
                let prev_sid = g
                    .pacer
                    .session_id
                    .clone()
                    .or_else(|| {
                        g.streamed_tab_id
                            .as_ref()
                            .and_then(|id| g.tabs.iter().find(|t| &t.info.id == id))
                            .map(|t| t.session_id.clone())
                    });
                g.streamed_tab_id = None;
                g.pacer.reset(true);
                let active_sid = g
                    .active_tab_id
                    .as_ref()
                    .and_then(|id| g.tabs.iter().find(|t| &t.info.id == id))
                    .map(|t| t.session_id.clone());
                let release = g.held_input.drain_release_calls();
                g.chrome
                    .as_ref()
                    .map(|c| (c.cdp.clone(), prev_sid, active_sid, release))
            } else {
                None
            }
        };
        if let Some((cdp, prev_sid, active_sid, release)) = cleanup {
            tokio::spawn(async move {
                if let Some(sid) = active_sid {
                    for (method, params) in release {
                        let _ = cdp.send(method, params, Some(&sid)).await;
                    }
                }
                if let Some(sid) = prev_sid {
                    let _ = cdp.send("Page.stopScreencast", json!({}), Some(&sid)).await;
                }
            });
        }
    }

    pub fn drop_public_viewers(&self) {
        let (dropped, cleanup) = {
            let mut g = self.inner.lock().unwrap();
            let ids: Vec<String> = g
                .viewers
                .values()
                .filter(|v| v.is_public)
                .map(|v| v.id.clone())
                .collect();
            let mut out = Vec::new();
            let mut dropped_ctrl = false;
            for id in ids {
                if let Some(v) = g.viewers.remove(&id) {
                    g.visible_viewers.remove(&id);
                    if g.controller_id.as_deref() == Some(id.as_str()) {
                        g.controller_id = None;
                        dropped_ctrl = true;
                    }
                    out.push(v);
                }
            }
            let cleanup = if dropped_ctrl {
                let prev_sid = g.pacer.session_id.clone();
                g.streamed_tab_id = None;
                g.pacer.reset(true);
                let active_sid = g
                    .active_tab_id
                    .as_ref()
                    .and_then(|id| g.tabs.iter().find(|t| &t.info.id == id))
                    .map(|t| t.session_id.clone());
                let release = g.held_input.drain_release_calls();
                g.chrome
                    .as_ref()
                    .map(|c| (c.cdp.clone(), prev_sid, active_sid, release))
            } else {
                None
            };
            (out, cleanup)
        };
        if let Some((cdp, prev_sid, active_sid, release)) = cleanup {
            tokio::spawn(async move {
                if let Some(sid) = active_sid {
                    for (method, params) in release {
                        let _ = cdp.send(method, params, Some(&sid)).await;
                    }
                }
                if let Some(sid) = prev_sid {
                    let _ = cdp.send("Page.stopScreencast", json!({}), Some(&sid)).await;
                }
            });
        }
        for v in dropped {
            v.close(1008, "the web browser is turned off for public links");
        }
    }

    pub fn apply_settings(&self, s: &Server, settings: &WebBrowserSettings, share_host: &Value) {
        let mut g = self.inner.lock().unwrap();
        // Auto against a preset changes a software encoder's plan (`video::video_plan`).
        if g.video.running.is_some() && g.auto_fps != settings.auto_fps {
            let me = self.clone();
            tokio::spawn(async move { me.restream_inner(false).await });
        }
        g.idle_stop_minutes = settings.idle_stop_minutes;
        g.auto_fps = settings.auto_fps;
        g.fps_cap = settings.fps_cap;
        g.jpeg_quality = settings.stream_jpeg_quality();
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

    /// For tests that must get past `ensure_started` without launching a Chrome: the next call then finds no connection.
    #[cfg(test)]
    pub(crate) fn pretend_running_for_test(&self) {
        self.set_state("running", None);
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
            g.auto_fps = settings.auto_fps;
            g.fps_cap = settings.fps_cap;
            g.jpeg_quality = settings.stream_jpeg_quality();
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

            let ram_mb = chrome_memory_mb(&cdp, chrome_pid).await;
            {
                let mut g = self.inner.lock().unwrap();
                g.active_tab_id = probe.or_else(|| g.tabs.first().map(|t| t.info.id.clone()));
                g.last_input_at = now_ms();
                g.ram_mb = ram_mb;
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
            g.pacer.reset(true);
            g.video.running = None;
            g.held_input = HeldInput::default();
            g.choosers.clear();
            g.ai_targets.clear();
            g.ai_refs_by_tab.clear();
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
                let opener_id = info["openerId"].as_str().map(ToOwned::to_owned);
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
                    let is_ai = g.ai_targets.contains(&target_id)
                        || opener_id
                            .as_deref()
                            .is_some_and(|op| g.tabs.iter().any(|t| t.info.id == op && t.info.ai));
                    if is_ai {
                        g.ai_targets.insert(target_id.clone());
                    }
                    if let Some(existing) = g.tabs.iter_mut().find(|t| t.info.id == target_id) {
                        existing.session_id = session_id.clone();
                        existing.info.url = url;
                        existing.info.title = title;
                        if is_ai {
                            existing.info.ai = true;
                        }
                    } else {
                        g.tabs.push(TabRecord {
                            info: TabInfo {
                                id: target_id.clone(),
                                url,
                                title,
                                loading: false,
                                can_back: false,
                                can_forward: false,
                                ai: is_ai,
                            },
                            session_id: session_id.clone(),
                        });
                    }
                    if g.active_tab_id.is_none() {
                        g.active_tab_id = Some(target_id.clone());
                    }
                    g.viewport
                };
                // Off the event loop: a command to a page whose renderer is busy is held, and every later event
                // (the next tab's attach too) would wait behind it (ppm/271).
                let cdp = cdp.clone();
                tokio::spawn(async move {
                    let _ = cdp.send("Page.enable", json!({}), Some(&session_id)).await;
                    let _ = cdp
                        .send(
                            "Page.setInterceptFileChooserDialog",
                            json!({"enabled": true}),
                            Some(&session_id),
                        )
                        .await;
                    apply_viewport(&cdp, &session_id, vp).await;
                    if waiting {
                        let _ = cdp
                            .send("Runtime.runIfWaitingForDebugger", json!({}), Some(&session_id))
                            .await;
                    }
                });
                let msg = self.tabs_message();
                self.broadcast(&msg);
            }
            "Target.detachedFromTarget" | "Target.targetDestroyed" if ev.session_id.is_none() => {
                let target_id = p["targetId"].as_str().unwrap_or("");
                let sid = p["sessionId"].as_str().unwrap_or("");
                let (changed, needs_restream) = {
                    let mut g = self.inner.lock().unwrap();
                    let before = g.tabs.len();
                    let matches = |t: &TabRecord| {
                        (!target_id.is_empty() && t.info.id == target_id)
                            || (!sid.is_empty() && t.session_id == sid)
                    };
                    let removed_ids: Vec<String> = g
                        .tabs
                        .iter()
                        .filter(|t| matches(t))
                        .map(|t| t.info.id.clone())
                        .collect();
                    g.tabs.retain(|t| !matches(t));
                    if !target_id.is_empty() {
                        g.ai_targets.remove(target_id);
                        g.ai_refs_by_tab.remove(target_id);
                    }
                    for rid in &removed_ids {
                        g.ai_targets.remove(rid);
                        g.ai_refs_by_tab.remove(rid);
                    }
                    let removed = g.tabs.len() != before;
                    if g.active_tab_id
                        .as_deref()
                        .is_some_and(|a| a == target_id || removed_ids.iter().any(|r| r == a))
                    {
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
                    // Off the loop as above: the tab streamed next may share the busy renderer.
                    let me = self.clone();
                    tokio::spawn(async move { me.restream().await });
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
            "Page.frameStartedLoading" | "Page.frameStoppedLoading" => {
                if let Some(sid) = ev.session_id.as_deref() {
                    let frame_id = p["frameId"].as_str().unwrap_or("");
                    let started = ev.method == "Page.frameStartedLoading";
                    let matched_tab = {
                        let mut g = self.inner.lock().unwrap();
                        if let Some(t) = g.tabs.iter_mut().find(|t| t.session_id == sid && t.info.id == frame_id) {
                            t.info.loading = started;
                            Some(t.info.id.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(tab_id) = matched_tab {
                        if !started {
                            if let Ok(ti) = cdp
                                .send("Target.getTargetInfo", json!({"targetId": tab_id}), None)
                                .await
                            {
                                let info = &ti["targetInfo"];
                                let mut g = self.inner.lock().unwrap();
                                if let Some(t) = g.tabs.iter_mut().find(|t| t.info.id == tab_id) {
                                    if let Some(u) = info["url"].as_str() {
                                        t.info.url = u.to_owned();
                                    }
                                    if let Some(title) = info["title"].as_str() {
                                        t.info.title = title.to_owned();
                                    }
                                }
                            }
                            if let Ok(hist) = cdp
                                .send("Page.getNavigationHistory", json!({}), Some(sid))
                                .await
                            {
                                let idx = hist["currentIndex"].as_i64().unwrap_or(0);
                                let len = hist["entries"].as_array().map(|a| a.len() as i64).unwrap_or(0);
                                let mut g = self.inner.lock().unwrap();
                                if let Some(t) = g.tabs.iter_mut().find(|t| t.info.id == tab_id) {
                                    t.info.can_back = idx > 0;
                                    t.info.can_forward = idx < len - 1;
                                }
                            }
                        }
                        let msg = self.tabs_message();
                        self.broadcast(&msg);
                    }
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
                let (controller, session_match) = {
                    let g = self.inner.lock().unwrap();
                    let matched = g.pacer.session_id.as_deref() == Some(sid);
                    let ctrl = g
                        .controller_id
                        .as_ref()
                        .and_then(|id| g.viewers.get(id))
                        .cloned();
                    (ctrl, matched)
                };
                if !session_match {
                    return;
                }
                if let (Some(ctrl), Some(b64)) = (controller, p["data"].as_str()) {
                    if let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(b64) {
                        if self.video_picture(&ctrl.id, sid, p["sessionId"].as_i64().unwrap_or(0), &jpeg) {
                            self.pacer_maybe_ack();
                            return;
                        }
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
                        let queued = ctrl.send_binary(encode_picture_frame(seq, w, h, &jpeg));
                        {
                            let mut g = self.inner.lock().unwrap();
                            if g.pacer.session_id.as_deref() == Some(sid) {
                                g.pacer
                                    .note_chrome_frame(queued, p["sessionId"].as_i64().unwrap_or(0));
                            }
                        }
                        self.pacer_maybe_ack();
                    }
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
        self.open_tab_with_ai(cdp, url, false).await
    }

    pub(crate) async fn open_tab_with_ai(
        &self,
        cdp: &Arc<CdpConnection>,
        url: &str,
        ai: bool,
    ) -> Option<String> {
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
        if ai {
            self.inner.lock().unwrap().ai_targets.insert(target_id.clone());
        }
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
        if ai {
            let promoted = {
                let mut g = self.inner.lock().unwrap();
                if let Some(t) = g.tabs.iter_mut().find(|t| t.info.id == target_id) {
                    let was = t.info.ai;
                    t.info.ai = true;
                    !was
                } else {
                    false
                }
            };
            if promoted {
                let msg = self.tabs_message();
                self.broadcast(&msg);
            }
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
        self.restream_inner(true).await;
    }

    async fn restream_inner(&self, new_viewer: bool) {
        let _guard = self.restream_lock.lock().await;
        let (prev_stop, work) = {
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
            let prev_sid = g.pacer.session_id.clone();
            if let Some(t) = g.pacer.ack_timer.take() {
                t.abort();
            }
            if new_viewer {
                if let Some(t) = g.pacer.settle_timer.take() {
                    t.abort();
                }
            }
            g.pacer.session_id = None;
            if !has_ctrl || cdp.is_none() || tab.is_none() {
                g.streamed_tab_id = None;
                g.pacer.reset(true);
                (prev_sid.and_then(|s| cdp.map(|c| (c, s))), None)
            } else {
                let cdp = cdp.unwrap();
                let tab = tab.unwrap();
                g.streamed_tab_id = Some(tab.info.id.clone());
                if new_viewer {
                    g.pacer.in_flight = 0;
                    g.pacer.scale = 1.0;
                    g.pacer.link.reset();
                }
                g.pacer.chrome_unacked = 0;
                g.pacer.chrome_session = 0;
                g.pacer.last_ack_at = None;
                g.pacer.session_id = Some(tab.session_id.clone());
                let prev = prev_sid.map(|s| (cdp.clone(), s));
                (
                    prev,
                    Some((cdp, tab.session_id, g.viewport, g.jpeg_quality, g.pacer.scale)),
                )
            }
        };
        if let Some((cdp, sid)) = prev_stop {
            let _ = cdp.send("Page.stopScreencast", json!({}), Some(&sid)).await;
        }
        let Some((cdp, sid, vp, quality, pacer_scale)) = work else {
            self.stop_video();
            return;
        };
        if new_viewer {
            apply_viewport(&cdp, &sid, vp).await;
        }
        // Video re-encodes Chrome's pictures, so it asks for them sharp, at the plan's density and
        // never smaller while scrolling.
        let (quality, dpr, pacer_scale) = match self.ensure_video(new_viewer, vp).await {
            Some(dpr) => (VIDEO_SOURCE_QUALITY, dpr, 1.0),
            None => (quality, vp.dpr, pacer_scale),
        };
        // Device pixels per CSS pixel: the viewer's, up to Chrome's own scale, times the pacer's
        // reduction while scrolling over a slow link.
        let scale = dpr.min(super::cdp::MAX_PICTURE_DPR) * pacer_scale;
        let _ = cdp
            .send(
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": quality,
                    "maxWidth": (vp.css_width as f64 * scale).round() as i64,
                    "maxHeight": (vp.css_height as f64 * scale).round() as i64,
                    "everyNthFrame": 1,
                }),
                Some(&sid),
            )
            .await;
    }

    /// Starts, keeps or restarts the controller's encoder for this restream: the density Chrome's
    /// pictures are asked at, or None for JPEG.
    async fn ensure_video(&self, force: bool, vp: Viewport) -> Option<f64> {
        let viewer = {
            let mut g = self.inner.lock().unwrap();
            let viewer = g
                .controller_id
                .as_ref()
                .filter(|id| g.video.wanted.contains(*id) && !g.video.failed.contains(*id))
                .and_then(|id| g.viewers.get(id))
                .cloned();
            if viewer.is_none() {
                drop(g.take_video());
            }
            viewer?
        };
        let ffmpeg = media_h264::get_ffmpeg_capabilities().await.ffmpeg;
        let encoder = media_h264::working_encoders().await.into_iter().next();
        let (Some(ffmpeg), Some(encoder)) = (ffmpeg, encoder) else {
            self.video_failed(&viewer.id, "no working H.264 encoder (ffmpeg) on this machine");
            return None;
        };
        let (gen, plan, size, old) = {
            let mut g = self.inner.lock().unwrap();
            if g.controller_id.as_deref() != Some(viewer.id.as_str())
                || !g.video.wanted.contains(&viewer.id)
                || g.video.failed.contains(&viewer.id)
            {
                drop(g.take_video());
                return None;
            }
            let plan = video::video_plan(&encoder, g.auto_fps, vp.dpr);
            let size = video::picture_size(vp.css_width, vp.css_height, plan.dpr);
            let keep = !force
                && !g.video.restart
                && g.video
                    .running
                    .as_ref()
                    .is_some_and(|r| r.viewer_id == viewer.id && r.size == size && r.plan == plan);
            if keep {
                return Some(plan.dpr);
            }
            g.video.restart = false;
            g.video.gen += 1;
            (g.video.gen, plan, size, g.take_video())
        };
        drop(old);
        let me = self.clone();
        let started = VideoEncoder::start(
            &ffmpeg,
            &encoder,
            size.0,
            size.1,
            Arc::new(move |out| me.on_video_out(gen, out)),
        );
        let encoder_started = match started {
            Ok(enc) => enc,
            Err(e) => {
                self.video_failed(&viewer.id, &e);
                return None;
            }
        };
        {
            let mut g = self.inner.lock().unwrap();
            if g.video.gen != gen || g.controller_id.as_deref() != Some(viewer.id.as_str()) {
                return None;
            }
            g.video.running = Some(RunningVideo {
                encoder: Arc::new(encoder_started),
                viewer_id: viewer.id.clone(),
                size,
                plan,
                gen,
                configured: false,
                dropping_until_key: false,
                refine: None,
                encoding: VecDeque::new(),
                stall_guard: None,
            });
        }
        viewer.send_json(&json!({
            "type": "video.state",
            "on": true,
            "encoder": encoder,
            "width": size.0,
            "height": size.1,
        }));
        Some(plan.dpr)
    }

    fn stop_video(&self) {
        let old = self.inner.lock().unwrap().take_video();
        drop(old);
    }

    /// The viewer's video cannot run: JPEG for it from now on, and it is told why.
    fn video_failed(&self, viewer_id: &str, reason: &str) {
        let (viewer, old) = {
            let mut g = self.inner.lock().unwrap();
            g.video.failed.insert(viewer_id.to_string());
            let old = if g.video.running.as_ref().is_some_and(|r| r.viewer_id == viewer_id) {
                g.take_video()
            } else {
                None
            };
            (g.viewers.get(viewer_id).cloned(), old)
        };
        drop(old);
        log_warn!("web-browser", "video off for a viewer, back to JPEG: {reason}");
        if let Some(v) = viewer {
            v.send_json(&json!({ "type": "video.state", "on": false, "reason": reason }));
        }
    }

    /// A Chrome picture for the controller's encoder; false when the controller gets JPEG.
    ///
    /// The picture holds a pacer slot from now until its unit is acked by the viewer, so Chrome
    /// is acked only while pictures in the encoder plus units on the way number fewer than
    /// `MAX_IN_FLIGHT_VIDEO`.
    fn video_picture(&self, controller_id: &str, sid: &str, chrome_session: i64, jpeg: &[u8]) -> bool {
        let mut g = self.inner.lock().unwrap();
        let inner = &mut *g;
        let Some(run) = inner.video.running.as_mut().filter(|r| r.viewer_id == controller_id) else {
            return false;
        };
        let pushed = run.encoder.push(jpeg.to_vec());
        if pushed {
            run.encoding.push_back(Instant::now());
            self.guard_stalls(run);
        }
        if let Some(t) = run.refine.take() {
            t.abort();
        }
        let me = self.clone();
        let (gen, jpeg) = (run.gen, jpeg.to_vec());
        run.refine = Some(tokio::spawn(async move {
            tokio::time::sleep(REFINE_AFTER).await;
            let mut passes = 0;
            for _ in 0..REFINE_TRIES {
                match me.refine_picture(gen, &jpeg) {
                    Refine::Gone => return,
                    Refine::Pushed => passes += 1,
                    Refine::Busy => {}
                }
                if passes == REFINE_PASSES {
                    return;
                }
                tokio::time::sleep(REFINE_GAP).await;
            }
        }));
        if inner.pacer.session_id.as_deref() == Some(sid) {
            inner.pacer.note_chrome_frame(pushed, chrome_session);
        } else if pushed {
            inner.pacer.in_flight += 1;
        }
        true
    }

    /// One refine pass: the last picture again, only while nothing is on the way, so a slow
    /// link is not given more to carry.
    fn refine_picture(&self, gen: u64, jpeg: &[u8]) -> Refine {
        let mut g = self.inner.lock().unwrap();
        let inner = &mut *g;
        let Some(run) = inner.video.running.as_mut().filter(|r| r.gen == gen) else {
            return Refine::Gone;
        };
        if inner.pacer.in_flight > 0 || !run.encoder.push(jpeg.to_vec()) {
            return Refine::Busy;
        }
        run.encoding.push_back(Instant::now());
        inner.pacer.in_flight += 1;
        self.guard_stalls(run);
        Refine::Pushed
    }

    fn guard_stalls(&self, run: &mut RunningVideo) {
        if run.stall_guard.is_some() {
            return;
        }
        let me = self.clone();
        let gen = run.gen;
        run.stall_guard = Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(VIDEO_STALE_PICTURE).await;
                let (released, more) = {
                    let mut g = me.inner.lock().unwrap();
                    let inner = &mut *g;
                    let Some(run) = inner.video.running.as_mut().filter(|r| r.gen == gen) else {
                        return;
                    };
                    let n = release_stale_pictures(&mut run.encoding, &mut inner.pacer, Instant::now());
                    let more = !run.encoding.is_empty();
                    if !more {
                        run.stall_guard = None;
                    }
                    (n, more)
                };
                if released > 0 {
                    log_warn!("web-browser", "video: {released} picture(s) gave no unit within 1 s");
                    me.pacer_maybe_ack();
                }
                if !more {
                    return;
                }
            }
        }));
    }

    fn on_video_out(&self, gen: u64, out: VideoOut) {
        match out {
            VideoOut::Ended { reason } => {
                let viewer_id = {
                    let g = self.inner.lock().unwrap();
                    g.video.running.as_ref().filter(|r| r.gen == gen).map(|r| r.viewer_id.clone())
                };
                if let Some(id) = viewer_id {
                    self.video_failed(&id, &reason);
                    let me = self.clone();
                    tokio::spawn(async move { me.restream().await });
                }
            }
            VideoOut::Config { codec } => {
                let target = {
                    let mut g = self.inner.lock().unwrap();
                    let Some(r) = g.video.running.as_mut().filter(|r| r.gen == gen) else {
                        return;
                    };
                    r.configured = true;
                    let (id, size) = (r.viewer_id.clone(), r.size);
                    g.viewers.get(&id).cloned().map(|v| (v, size))
                };
                if let Some((v, size)) = target {
                    v.send_json(&json!({
                        "type": "video.config",
                        "codec": codec,
                        "width": size.0,
                        "height": size.1,
                    }));
                }
            }
            VideoOut::Unit { bytes, is_key } => {
                let after = {
                    let mut g = self.inner.lock().unwrap();
                    let inner = &mut *g;
                    let vp = inner.viewport;
                    let Some(r) = inner.video.running.as_mut().filter(|r| r.gen == gen) else {
                        return;
                    };
                    let Some(viewer) = inner.viewers.get(&r.viewer_id).cloned() else {
                        return;
                    };
                    // The unit takes over its picture's slot; one with no picture behind it (the
                    // doubled first, or one whose slot went stale) takes a slot once sent.
                    let held = r.encoding.pop_front().is_some();
                    if !r.configured || (r.dropping_until_key && !is_key) {
                        if held {
                            inner.pacer.in_flight = inner.pacer.in_flight.saturating_sub(1);
                            UnitAfter::MaybeAck
                        } else {
                            UnitAfter::Nothing
                        }
                    } else {
                        if is_key {
                            r.dropping_until_key = false;
                        }
                        let seq = self.frame_seq.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
                        let w = vp.css_width.clamp(0, 65535) as u16;
                        let h = vp.css_height.clamp(0, 65535) as u16;
                        if viewer.send_binary(encode_video_frame(seq, w, h, is_key, &bytes)) {
                            if !held {
                                inner.pacer.in_flight += 1;
                            }
                            UnitAfter::Nothing
                        } else {
                            // The viewer's queue is full: a lost delta breaks every picture after
                            // it, so nothing more until a new key picture.
                            if held {
                                inner.pacer.in_flight = inner.pacer.in_flight.saturating_sub(1);
                            }
                            r.dropping_until_key = true;
                            let now = Instant::now();
                            if inner.video.overflows_of.as_deref() != Some(r.viewer_id.as_str()) {
                                inner.video.overflows.clear();
                                inner.video.overflows_of = Some(r.viewer_id.clone());
                            }
                            let overflows = &mut inner.video.overflows;
                            while overflows.front().is_some_and(|t| now.duration_since(*t) > VIDEO_RESTART_WINDOW) {
                                overflows.pop_front();
                            }
                            overflows.push_back(now);
                            if overflows.len() > VIDEO_RESTART_LIMIT {
                                let n = overflows.len();
                                overflows.clear();
                                UnitAfter::GiveUp(r.viewer_id.clone(), n)
                            } else {
                                inner.video.restart = true;
                                UnitAfter::Restart
                            }
                        }
                    }
                };
                match after {
                    UnitAfter::Nothing => {}
                    UnitAfter::MaybeAck => self.pacer_maybe_ack(),
                    UnitAfter::Restart => {
                        let me = self.clone();
                        tokio::spawn(async move { me.restream_inner(false).await });
                    }
                    UnitAfter::GiveUp(id, n) => {
                        self.video_failed(
                            &id,
                            &format!("the connection is too slow for video ({n} overflows in 30 s)"),
                        );
                        let me = self.clone();
                        tokio::spawn(async move { me.restream().await });
                    }
                }
            }
        }
    }

    fn pacer_maybe_ack(&self) {
        let to_send = {
            let mut g = self.inner.lock().unwrap();
            let Some(sid) = g.pacer.session_id.clone() else {
                return;
            };
            if g.pacer.chrome_unacked == 0 {
                return;
            }
            let limit = if g.video.running.is_some() { MAX_IN_FLIGHT_VIDEO } else { MAX_IN_FLIGHT_FRAMES };
            if g.pacer.in_flight >= limit {
                g.pacer.link.on_viewer_limited(now_ms());
                if g.pacer.input_pending {
                    g.pacer.held_since_input = true;
                }
                return;
            }
            let mut fps = if g.auto_fps {
                super::settings::AUTO_FPS_CAP
            } else {
                g.fps_cap.clamp(5, 30)
            };
            if let Some(cap) = g.video.running.as_ref().and_then(|r| r.plan.fps_cap) {
                fps = fps.min(cap);
            }
            let interval = Duration::from_secs_f64(1.0 / fps as f64);
            let now = Instant::now();
            if let Some(last) = g.pacer.last_ack_at {
                let due = last + interval;
                if now < due {
                    if g.pacer.input_pending {
                        g.pacer.held_since_input = true;
                    }
                    if g.pacer.ack_timer.is_none() {
                        let wait = due.saturating_duration_since(now);
                        let me = self.clone();
                        g.pacer.ack_timer = Some(tokio::spawn(async move {
                            tokio::time::sleep(wait).await;
                            me.inner.lock().unwrap().pacer.ack_timer = None;
                            me.pacer_maybe_ack();
                        }));
                    }
                    return;
                }
            }
            g.pacer.chrome_unacked -= 1;
            g.pacer.last_ack_at = Some(now);
            let chrome_sid = g.pacer.chrome_session;
            if g.pacer.chrome_unacked > 0 && g.pacer.ack_timer.is_none() {
                let me = self.clone();
                g.pacer.ack_timer = Some(tokio::spawn(async move {
                    tokio::time::sleep(interval).await;
                    me.inner.lock().unwrap().pacer.ack_timer = None;
                    me.pacer_maybe_ack();
                }));
            }
            g.chrome.as_ref().map(|c| (c.cdp.clone(), sid, chrome_sid))
        };
        if let Some((cdp, sid, chrome_sid)) = to_send {
            tokio::spawn(async move {
                let _ = cdp
                    .send(
                        "Page.screencastFrameAck",
                        json!({"sessionId": chrome_sid}),
                        Some(&sid),
                    )
                    .await;
            });
        }
    }

    fn pacer_ack(&self) {
        {
            let mut g = self.inner.lock().unwrap();
            g.pacer.link.on_viewer_ack(now_ms());
            if g.pacer.in_flight > 0 {
                g.pacer.in_flight -= 1;
            }
        }
        self.pacer_maybe_ack();
    }

    fn pacer_note_input(&self, scrolling: bool) {
        let refresh_now = {
            let mut g = self.inner.lock().unwrap();
            if g.pacer.session_id.is_none() {
                return;
            }
            g.pacer.input_pending = true;
            if g.pacer.chrome_unacked > 0 {
                g.pacer.held_since_input = true;
            }
            let mut should_refresh = false;
            if scrolling && g.pacer.scale == 1.0 && g.video.running.is_none() {
                let cap_fps = if g.auto_fps {
                    super::settings::AUTO_FPS_CAP
                } else {
                    g.fps_cap.clamp(5, 30)
                } as f64;
                let link_fps = g.pacer.link.link_fps(now_ms());
                let next_scale = choose_scale(true, link_fps, cap_fps);
                if next_scale < 1.0 {
                    g.pacer.scale = next_scale;
                    should_refresh = true;
                }
            }
            if let Some(t) = g.pacer.settle_timer.take() {
                t.abort();
            }
            let me = self.clone();
            g.pacer.settle_timer = Some(tokio::spawn(async move {
                tokio::time::sleep(SETTLE_MS).await;
                let stale = {
                    let mut g = me.inner.lock().unwrap();
                    g.pacer.settle_timer = None;
                    let was_stale = g.pacer.held_since_input || g.pacer.scale < 1.0;
                    g.pacer.input_pending = false;
                    g.pacer.held_since_input = false;
                    g.pacer.scale = 1.0;
                    was_stale
                };
                if stale {
                    me.restream_inner(false).await;
                }
            }));
            should_refresh
        };
        if refresh_now {
            let me = self.clone();
            tokio::spawn(async move {
                me.restream_inner(false).await;
            });
        }
    }

    pub async fn on_client_message(&self, home: &std::path::Path, viewer: &ViewerHandle, msg: ClientMessage) {
        match msg {
            ClientMessage::Video { h264 } => {
                let is_ctrl = {
                    let mut g = self.inner.lock().unwrap();
                    if h264 {
                        g.video.wanted.insert(viewer.id.clone());
                    } else {
                        g.video.wanted.remove(&viewer.id);
                    }
                    g.controller_id.as_deref() == Some(viewer.id.as_str())
                };
                if !h264 {
                    viewer.send_json(&json!({ "type": "video.state", "on": false, "reason": "off" }));
                }
                if is_ctrl {
                    self.restream().await;
                }
                return;
            }
            ClientMessage::VideoKey => {
                let restart = {
                    let mut g = self.inner.lock().unwrap();
                    let mine = g.video.running.as_ref().is_some_and(|r| r.viewer_id == viewer.id);
                    g.video.restart |= mine;
                    mine
                };
                if restart {
                    self.restream_inner(false).await;
                }
                return;
            }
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
                let (controllers, release_work) = {
                    let mut g = self.inner.lock().unwrap();
                    let changed = g.controller_id.as_deref() != Some(viewer.id.as_str());
                    g.controller_id = Some(viewer.id.clone());
                    let rel = if changed {
                        let calls = g.held_input.drain_release_calls();
                        let active_sid = g
                            .active_tab_id
                            .as_ref()
                            .and_then(|id| g.tabs.iter().find(|t| &t.info.id == id))
                            .map(|t| t.session_id.clone());
                        if !calls.is_empty() {
                            g.chrome
                                .as_ref()
                                .zip(active_sid)
                                .map(|(c, sid)| (c.cdp.clone(), sid, calls))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let list: Vec<(ViewerHandle, bool)> = g
                        .viewers
                        .values()
                        .map(|v| (v.clone(), v.id == viewer.id))
                        .collect();
                    (list, rel)
                };
                if let Some((cdp, sid, calls)) = release_work {
                    for (method, params) in calls {
                        let _ = cdp.send(method, params, Some(&sid)).await;
                    }
                }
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

        if matches!(
            msg,
            ClientMessage::Pointer { .. }
                | ClientMessage::Wheel { .. }
                | ClientMessage::Key { .. }
                | ClientMessage::Text { .. }
                | ClientMessage::Compose { .. }
                | ClientMessage::Touch { .. }
        ) {
            self.take_back_if_ai_active();
        }

        match msg {
            ClientMessage::AiRelease => {
                let changed = self.inner.lock().unwrap().ai_control.take_back();
                if let Some(m) = changed {
                    self.broadcast(&m);
                }
            }
            ClientMessage::AiReturn => {
                let changed = self.inner.lock().unwrap().ai_control.give_back();
                if let Some(m) = changed {
                    self.broadcast(&m);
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
                let (buttons_val, modifiers) = {
                    let mut g = self.inner.lock().unwrap();
                    g.last_input_at = now_ms();
                    let bit = button_bit(&button);
                    if down == Some(true) {
                        g.held_input.buttons |= bit;
                    }
                    let current = g.held_input.buttons;
                    if down == Some(false) {
                        g.held_input.buttons &= !bit;
                    }
                    (current, g.held_input.modifiers())
                };
                self.pacer_note_input(false);
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let x = (x_frac.clamp(0.0, 1.0) * vp.css_width as f64).round();
                    let y = (y_frac.clamp(0.0, 1.0) * vp.css_height as f64).round();
                    let params = pointer_params(x, y, &button, down, click_count, buttons_val, modifiers);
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
                self.pacer_note_input(true);
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let x = (x_frac.clamp(0.0, 1.0) * vp.css_width as f64).round();
                    let y = (y_frac.clamp(0.0, 1.0) * vp.css_height as f64).round();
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
                let vk = code_to_vk(&code).unwrap_or(0);
                {
                    let mut g = self.inner.lock().unwrap();
                    g.last_input_at = now_ms();
                    if down {
                        g.held_input.key_down(code.clone(), key.clone(), vk);
                    } else {
                        g.held_input.key_up(&code);
                    }
                }
                self.pacer_note_input(false);
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let mods = (if modifiers.alt { 1 } else { 0 })
                        | (if modifiers.ctrl { 2 } else { 0 })
                        | (if modifiers.meta { 4 } else { 0 })
                        | (if modifiers.shift { 8 } else { 0 });
                    let params = if !down {
                        json!({
                            "type": "keyUp",
                            "key": key,
                            "code": code,
                            "windowsVirtualKeyCode": vk,
                            "modifiers": mods,
                            "location": location,
                        })
                    } else if let Some(text) = key_text(&key, &modifiers) {
                        json!({
                            "type": "keyDown",
                            "key": key,
                            "code": code,
                            "windowsVirtualKeyCode": vk,
                            "modifiers": mods,
                            "location": location,
                            "autoRepeat": repeat,
                            "text": text,
                            "unmodifiedText": text,
                        })
                    } else {
                        json!({
                            "type": "rawKeyDown",
                            "key": key,
                            "code": code,
                            "windowsVirtualKeyCode": vk,
                            "modifiers": mods,
                            "location": location,
                            "autoRepeat": repeat,
                        })
                    };
                    let _ = cdp
                        .send("Input.dispatchKeyEvent", params, Some(&tab.session_id))
                        .await;
                }
            }
            ClientMessage::Text { text } => {
                self.inner.lock().unwrap().last_input_at = now_ms();
                self.pacer_note_input(false);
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
                self.pacer_note_input(false);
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
                self.pacer_note_input(true);
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    let pts: Vec<Value> = points
                        .iter()
                        .map(|p| {
                            json!({
                                "id": p.id,
                                "x": (p.x_frac.clamp(0.0, 1.0) * vp.css_width as f64).round(),
                                "y": (p.y_frac.clamp(0.0, 1.0) * vp.css_height as f64).round(),
                            })
                        })
                        .collect();
                    let params = match phase.as_str() {
                        "cancel" => json!({"type": "touchCancel", "touchPoints": []}),
                        "end" => {
                            if pts.is_empty() {
                                json!({"type": "touchEnd", "touchPoints": []})
                            } else {
                                json!({"type": "touchMove", "touchPoints": pts})
                            }
                        }
                        "start" => json!({"type": "touchStart", "touchPoints": pts}),
                        _ => json!({"type": "touchMove", "touchPoints": pts}),
                    };
                    let _ = cdp
                        .send("Input.dispatchTouchEvent", params, Some(&tab.session_id))
                        .await;
                }
            }
            ClientMessage::ReleaseAll => {
                let calls = {
                    let mut g = self.inner.lock().unwrap();
                    g.last_input_at = now_ms();
                    g.held_input.drain_release_calls()
                };
                if let (Some(cdp), Some(tab)) = (cdp, active_tab) {
                    for (method, params) in calls {
                        let _ = cdp.send(method, params, Some(&tab.session_id)).await;
                    }
                }
            }
            ClientMessage::FrameAck { .. } => {
                self.pacer_ack();
            }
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
            ClientMessage::Auth { .. }
            | ClientMessage::Visibility { .. }
            | ClientMessage::Takeover
            | ClientMessage::Video { .. }
            | ClientMessage::VideoKey => {}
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
                // Rendering finer than the picture can carry costs Chrome for nothing.
                "deviceScaleFactor": vp.dpr.min(super::cdp::MAX_PICTURE_DPR),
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

/// The `Input.dispatchMouseEvent` params of one pointer message. A move made while a button is
/// held must name that button: Chrome starts and keeps a drag selection only for a `mouseMoved`
/// whose `button` is `left` (with `none` the press selects nothing however far it is dragged).
pub(crate) fn pointer_params(
    x: f64,
    y: f64,
    button: &str,
    down: Option<bool>,
    click_count: Option<i64>,
    buttons: u32,
    modifiers: u32,
) -> Value {
    let kind = match down {
        Some(true) => "mousePressed",
        Some(false) => "mouseReleased",
        None => "mouseMoved",
    };
    let button = if down.is_some() {
        button
    } else if buttons & 1 != 0 {
        "left"
    } else if buttons & 4 != 0 {
        "middle"
    } else if buttons & 2 != 0 {
        "right"
    } else {
        "none"
    };
    json!({
        "type": kind,
        "x": x,
        "y": y,
        "button": button,
        "buttons": buttons,
        "clickCount": if down.is_none() { 0 } else { click_count.unwrap_or(1) },
        "modifiers": modifiers,
    })
}

fn button_bit(button: &str) -> u32 {
    match button {
        "left" => 1,
        "right" => 2,
        "middle" => 4,
        _ => 0,
    }
}

pub(crate) fn key_text<'a>(key: &'a str, m: &super::protocol::KeyModifiers) -> Option<&'a str> {
    if key == "Enter" {
        return Some("\r");
    }
    if key.chars().count() == 1 && !m.ctrl && !m.meta && !m.alt {
        return Some(key);
    }
    None
}

pub(crate) fn code_to_vk(code: &str) -> Option<u32> {
    Some(match code {
        "Backspace" => 0x08,
        "Tab" => 0x09,
        "Enter" => 0x0d,
        "ShiftLeft" => 0xa0,
        "ShiftRight" => 0xa1,
        "ControlLeft" => 0xa2,
        "ControlRight" => 0xa3,
        "AltLeft" => 0xa4,
        "AltRight" => 0xa5,
        "Pause" => 0x13,
        "CapsLock" => 0x14,
        "Escape" => 0x1b,
        "Space" => 0x20,
        "PageUp" => 0x21,
        "PageDown" => 0x22,
        "End" => 0x23,
        "Home" => 0x24,
        "ArrowLeft" => 0x25,
        "ArrowUp" => 0x26,
        "ArrowRight" => 0x27,
        "ArrowDown" => 0x28,
        "PrintScreen" => 0x2c,
        "Insert" => 0x2d,
        "Delete" => 0x2e,
        "Digit0" => 0x30,
        "Digit1" => 0x31,
        "Digit2" => 0x32,
        "Digit3" => 0x33,
        "Digit4" => 0x34,
        "Digit5" => 0x35,
        "Digit6" => 0x36,
        "Digit7" => 0x37,
        "Digit8" => 0x38,
        "Digit9" => 0x39,
        "KeyA" => 0x41,
        "KeyB" => 0x42,
        "KeyC" => 0x43,
        "KeyD" => 0x44,
        "KeyE" => 0x45,
        "KeyF" => 0x46,
        "KeyG" => 0x47,
        "KeyH" => 0x48,
        "KeyI" => 0x49,
        "KeyJ" => 0x4a,
        "KeyK" => 0x4b,
        "KeyL" => 0x4c,
        "KeyM" => 0x4d,
        "KeyN" => 0x4e,
        "KeyO" => 0x4f,
        "KeyP" => 0x50,
        "KeyQ" => 0x51,
        "KeyR" => 0x52,
        "KeyS" => 0x53,
        "KeyT" => 0x54,
        "KeyU" => 0x55,
        "KeyV" => 0x56,
        "KeyW" => 0x57,
        "KeyX" => 0x58,
        "KeyY" => 0x59,
        "KeyZ" => 0x5a,
        "MetaLeft" => 0x5b,
        "MetaRight" => 0x5c,
        "ContextMenu" => 0x5d,
        "Numpad0" => 0x60,
        "Numpad1" => 0x61,
        "Numpad2" => 0x62,
        "Numpad3" => 0x63,
        "Numpad4" => 0x64,
        "Numpad5" => 0x65,
        "Numpad6" => 0x66,
        "Numpad7" => 0x67,
        "Numpad8" => 0x68,
        "Numpad9" => 0x69,
        "NumpadMultiply" => 0x6a,
        "NumpadAdd" => 0x6b,
        "NumpadSubtract" => 0x6d,
        "NumpadDecimal" => 0x6e,
        "NumpadDivide" => 0x6f,
        "F1" => 0x70,
        "F2" => 0x71,
        "F3" => 0x72,
        "F4" => 0x73,
        "F5" => 0x74,
        "F6" => 0x75,
        "F7" => 0x76,
        "F8" => 0x77,
        "F9" => 0x78,
        "F10" => 0x79,
        "F11" => 0x7a,
        "F12" => 0x7b,
        "NumLock" => 0x90,
        "ScrollLock" => 0x91,
        "Semicolon" => 0xba,
        "Equal" => 0xbb,
        "Comma" => 0xbc,
        "Minus" => 0xbd,
        "Period" => 0xbe,
        "Slash" => 0xbf,
        "Backquote" => 0xc0,
        "BracketLeft" => 0xdb,
        "Backslash" => 0xdc,
        "BracketRight" => 0xdd,
        "Quote" => 0xde,
        _ => return None,
    })
}

#[cfg(test)]
mod video_slot_tests {
    use super::*;

    #[test]
    fn a_picture_with_no_unit_gives_its_slot_back_after_a_second() {
        let t0 = Instant::now();
        let mut pacer = PacerState { in_flight: 2, ..Default::default() };
        let mut encoding: VecDeque<Instant> = [t0, t0 + Duration::from_millis(600)].into();
        assert_eq!(release_stale_pictures(&mut encoding, &mut pacer, t0 + Duration::from_millis(900)), 0);
        assert_eq!(pacer.in_flight, 2);
        assert_eq!(release_stale_pictures(&mut encoding, &mut pacer, t0 + VIDEO_STALE_PICTURE), 1);
        assert_eq!((pacer.in_flight, encoding.len()), (1, 1));
        assert_eq!(release_stale_pictures(&mut encoding, &mut pacer, t0 + Duration::from_secs(5)), 1);
        assert_eq!((pacer.in_flight, encoding.len()), (0, 0));
        // Never below zero, whatever was reset under it.
        encoding.push_back(t0);
        assert_eq!(release_stale_pictures(&mut encoding, &mut pacer, t0 + Duration::from_secs(5)), 1);
        assert_eq!(pacer.in_flight, 0);
    }
}

#[cfg(test)]
mod pointer_drag_tests {
    use super::*;

    #[test]
    fn a_move_while_left_is_held_names_left_so_chrome_extends_the_selection() {
        let p = pointer_params(40.0, 20.0, "none", None, None, 1, 0);
        assert_eq!(p["type"], "mouseMoved");
        assert_eq!(p["button"], "left");
        assert_eq!(p["buttons"], 1);
        assert_eq!(p["clickCount"], 0);
    }

    #[test]
    fn a_move_with_nothing_held_stays_none() {
        assert_eq!(pointer_params(1.0, 1.0, "none", None, None, 0, 0)["button"], "none");
    }

    #[test]
    fn a_move_names_the_held_button_left_before_middle_before_right() {
        let b = |buttons| pointer_params(0.0, 0.0, "none", None, None, buttons, 0)["button"].clone();
        assert_eq!(b(4), "middle");
        assert_eq!(b(2), "right");
        assert_eq!(b(1 | 2), "left");
        assert_eq!(b(2 | 4), "middle");
    }

    #[test]
    fn press_and_release_keep_their_own_button_and_click_count() {
        let down = pointer_params(5.0, 6.0, "left", Some(true), Some(2), 1, 0);
        assert_eq!((down["type"].as_str(), down["button"].as_str(), down["clickCount"].as_i64()), (Some("mousePressed"), Some("left"), Some(2)));
        let up = pointer_params(5.0, 6.0, "right", Some(false), Some(3), 2, 0);
        assert_eq!((up["type"].as_str(), up["button"].as_str(), up["clickCount"].as_i64()), (Some("mouseReleased"), Some("right"), Some(3)));
    }

    #[test]
    fn held_modifier_keys_reach_the_mouse_event_so_shift_click_extends() {
        let mut held = HeldInput::default();
        assert_eq!(held.modifiers(), 0);
        held.key_down("ShiftLeft".into(), "Shift".into(), 16);
        held.key_down("KeyA".into(), "a".into(), 65);
        assert_eq!(held.modifiers(), 8);
        held.key_down("ControlRight".into(), "Control".into(), 17);
        held.key_down("AltLeft".into(), "Alt".into(), 18);
        held.key_down("MetaLeft".into(), "Meta".into(), 91);
        assert_eq!(held.modifiers(), 1 | 2 | 4 | 8);
        held.key_up("ShiftLeft");
        assert_eq!(held.modifiers(), 1 | 2 | 4);
        let p = pointer_params(1.0, 1.0, "left", Some(true), Some(1), 1, held.modifiers());
        assert_eq!(p["modifiers"], 7);
    }
}
