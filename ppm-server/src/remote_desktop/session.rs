//! Single-active-session remote desktop coordinator, consume-once nonce store, capture
//! process + Annex-B H.264 framing + bounded frame delivery + adaptive backpressure, optional
//! WebRTC MediaMTX relay integration, audio Opus streaming, clipboard sync, and heartbeat/TTL
//! teardown (`remote-desktop-nonce.ts`, `remote-desktop-session.ts`,
//! `remote-desktop-capture.ts`).
use super::{
    backend::{self, HostBackend, PortalHandle, PrivacyGuard},
    host::{
        self, audio_support, build_audio_args, linux_session_env, read_host_clipboard,
        resolve_display_with, write_host_clipboard, LinuxSession, OggOpusDemuxer, RemoteDisplay,
        AUDIO_SAMPLE_RATE, MAX_CLIPBOARD_CHARS,
    },
    quality::{
        build_capture_args, clamp_custom_fps, clamp_custom_quality_percent, congestion_state,
        custom_bitrate_arg, explain_capture_failure, ratio_bitrate_arg, AdaptiveState,
        CaptureInput, CaptureRect, CustomQuality, QualityPreset, QualityPresetId,
        BACKPRESSURE_THRESHOLD_BYTES, DEFAULT_FPS,
    },
    relay::{start_relay, RelayHandle, WhepTicketRegistry},
};
use crate::media_h264::{self, avc1_codec_string, AccessUnitAssembler};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{mpsc, Notify},
};

const NONCE_TTL: Duration = Duration::from_secs(30);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
const HEARTBEAT_TIMEOUT_MS: u64 = 30_000;
const MAX_TEXT_CHARS: usize = 1024;
pub const MAX_QUEUED_VIDEO_FRAMES: usize = 8;

pub const FRAME_VIDEO_DELTA: u8 = 0;
pub const FRAME_VIDEO_KEY: u8 = 1;
pub const FRAME_AUDIO: u8 = 2;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// -----------------------------------------------------------------------------
// Consume-once nonce store (`remote-desktop-nonce.ts`)
// -----------------------------------------------------------------------------

#[derive(Default)]
pub struct RemoteDesktopNonceStore {
    nonces: Mutex<HashMap<String, Instant>>,
}

impl RemoteDesktopNonceStore {
    pub fn mint(&self) -> String {
        let token = uuid::Uuid::new_v4().to_string();
        let now = Instant::now();
        let mut g = self.nonces.lock().unwrap();
        g.retain(|_, t| now.duration_since(*t) <= NONCE_TTL);
        g.insert(token.clone(), now);
        token
    }

    pub fn consume(&self, token: &str) -> bool {
        let mut g = self.nonces.lock().unwrap();
        let Some(minted) = g.remove(token) else {
            return false;
        };
        minted.elapsed() <= NONCE_TTL
    }
}

// -----------------------------------------------------------------------------
// Outbound socket split channels (unbounded control, bounded binary frames)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum OutboundControl {
    Text(String),
    Close(u16, String),
}

#[derive(Clone)]
pub struct RemoteDesktopSocketHandle {
    pub ctrl_tx: mpsc::UnboundedSender<OutboundControl>,
    pub frame_tx: mpsc::Sender<Vec<u8>>,
    pub queued_bytes: Arc<AtomicUsize>,
    pub closed: Arc<AtomicBool>,
}

impl RemoteDesktopSocketHandle {
    pub fn send_json(&self, v: &Value) {
        if !self.closed.load(Ordering::SeqCst) {
            let _ = self.ctrl_tx.send(OutboundControl::Text(v.to_string()));
        }
    }

    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes.load(Ordering::SeqCst)
    }

    /// Effective userspace queue pressure for `congestion_state`: tracked queued bytes, or
    /// `BACKPRESSURE_THRESHOLD_BYTES + 1` whenever the bounded frame channel has zero free slots
    /// so a continuously full queue of small frames still accumulates sustain time.
    pub fn effective_buffered_bytes(&self) -> usize {
        let bytes = self.queued_bytes();
        if self.frame_tx.capacity() == 0 {
            bytes.max(BACKPRESSURE_THRESHOLD_BYTES + 1)
        } else {
            bytes
        }
    }

    pub fn note_dequeued(queued_bytes: &AtomicUsize, len: usize) {
        let _ = queued_bytes.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
            Some(v.saturating_sub(len))
        });
    }

    pub fn try_send_binary(&self, bytes: Vec<u8>) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        let len = bytes.len();
        match self.frame_tx.try_reserve() {
            Ok(permit) => {
                self.queued_bytes.fetch_add(len, Ordering::SeqCst);
                permit.send(bytes);
                true
            }
            Err(_) => false,
        }
    }

    pub fn close(&self, code: u16, reason: &str) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self
                .ctrl_tx
                .send(OutboundControl::Close(code, reason.to_string()));
        }
    }
}

// -----------------------------------------------------------------------------
// Running capture process (ffmpeg -> H.264 pipe:1 or RTSP push)
// -----------------------------------------------------------------------------

pub(crate) struct RunningCapture {
    stopped: Arc<AtomicBool>,
    kill_notify: Arc<Notify>,
    exited: Arc<Notify>,
    has_exited: Arc<AtomicBool>,
}

impl RunningCapture {
    fn stop(&self) {
        if !self.stopped.swap(true, Ordering::SeqCst) {
            self.kill_notify.notify_one();
        }
    }

    async fn wait_exit(&self, timeout: Duration) -> bool {
        if self.has_exited.load(Ordering::SeqCst) {
            return true;
        }
        let n = self.exited.notified();
        tokio::pin!(n);
        n.as_mut().enable();
        if self.has_exited.load(Ordering::SeqCst) {
            return true;
        }
        tokio::time::timeout(timeout, n).await.is_ok()
    }
}

struct RunningAudio {
    stopped: Arc<AtomicBool>,
    kill_notify: Arc<Notify>,
}

impl RunningAudio {
    fn stop(&self) {
        if !self.stopped.swap(true, Ordering::SeqCst) {
            self.kill_notify.notify_one();
        }
    }
}

// -----------------------------------------------------------------------------
// Active RemoteDesktopSession
// -----------------------------------------------------------------------------

struct SessionState {
    display: Option<RemoteDisplay>,
    draw_mouse: bool,
    encoder: Option<String>,
    prefer_webrtc: bool,
    preset: QualityPresetId,
    custom: Option<CustomQuality>,
    ratio_scale: f64,
    adaptive: AdaptiveState,
    backpressure_since: Option<u64>,
    sent_config: bool,
    dropping_until_key: bool,
    capture_generation: u64,
    switching_capture: bool,
    switching_resolution: bool,
    capture: Option<Arc<RunningCapture>>,
    audio: Option<Arc<RunningAudio>>,
    relay: Option<Arc<RelayHandle>>,
    whep_ticket: Option<String>,
    privacy: Option<PrivacyGuard>,
    original_mode_id: Option<String>,
    held_keys: HashSet<String>,
    last_clipboard_text: Option<String>,
    #[cfg(any(windows, test))]
    input_block_sub: Option<super::win32_input::InputBlockSubscription>,
    display_lease: Option<Arc<super::win32_helper::lease::VirtualDisplayLease>>,
    /// Set while the PC shows a secure screen this path cannot capture (UAC, lock, sign-in,
    /// Ctrl+Alt+Del); the session waits instead of ending (`secure_screen.rs`).
    secure_wait: Option<tokio::task::AbortHandle>,
    last_secure_resume_at: u64,
    secure_resume_failures: u32,
    closed: bool,
}

pub struct RemoteDesktopSession {
    pub id: String,
    home: PathBuf,
    requested_display_id: Option<String>,
    ws: RemoteDesktopSocketHandle,
    whep: Arc<WhepTicketRegistry>,
    active_relays: Arc<AtomicUsize>,
    backend: Arc<dyn HostBackend>,
    last_ping_ms: AtomicU64,
    state: Mutex<SessionState>,
    exited: Arc<Notify>,
    has_exited: AtomicBool,
}

pub struct CreateSessionOpts {
    pub display_id: Option<String>,
    pub show_cursor: bool,
    pub encoder: Option<String>,
    pub webrtc: bool,
    /// The virtual display lease a Windows session holds while it runs (`virtual-display-lease.ts`).
    pub display_lease: Option<Arc<super::win32_helper::lease::VirtualDisplayLease>>,
    /// The rung this device restores, `auth.quality` as received (TS 3d73c58b6); see
    /// `apply_initial_quality`.
    pub quality: Option<Value>,
}

/// Port of `setInitialQuality`: the client's pinned rung, applied before the first ffmpeg
/// starts. It used to arrive as a `quality` message right after `auth`, which restarted the
/// capture a few ms after it began; the synced web now sends it only inside `auth`. A rung
/// that is not an object, or arrives once a capture runs, changes nothing; `custom` is
/// re-clamped like the `quality` message.
fn apply_initial_quality(st: &mut SessionState, q: Option<&Value>) {
    let Some(q) = q.filter(|q| q.is_object()) else { return };
    if st.capture.is_some() {
        return;
    }
    let preset = q.get("preset").and_then(Value::as_str);
    if preset == Some("custom") {
        st.custom = Some(CustomQuality {
            percent: clamp_custom_quality_percent(q.get("percent").and_then(Value::as_f64), true),
            fps: clamp_custom_fps(q.get("fps").and_then(Value::as_f64)),
        });
        return;
    }
    if let Some(chosen) = QualityPresetId::parse(preset) {
        st.preset = chosen;
    }
}

impl RemoteDesktopSession {
    fn effective_preset(st: &SessionState) -> QualityPreset {
        let (w, h) = match st.display {
            Some(ref d) if d.width > 0 && d.height > 0 => (d.width, d.height),
            _ => (1920, 1080),
        };
        if let Some(c) = st.custom {
            return QualityPreset {
                fps: c.fps,
                bitrate: custom_bitrate_arg(c.percent, w, h),
            };
        }
        let ratio = st.preset.ratio() * st.ratio_scale;
        QualityPreset {
            fps: DEFAULT_FPS,
            bitrate: ratio_bitrate_arg(ratio, w, h),
        }
    }

    fn capture_input_for_host(
        &self,
        display: Option<&RemoteDisplay>,
    ) -> Result<(CaptureInput, Vec<(String, String)>), String> {
        let plat = host::node_platform();
        match plat {
            #[cfg(windows)]
            "win32" => Ok((super::win32_capture::gdigrab_capture_input(display), Vec::new())),
            "linux" => {
                let rect = display
                    .filter(|d| d.width > 0 && d.height > 0)
                    .map(|d| CaptureRect {
                        x: d.x,
                        y: d.y,
                        width: d.width,
                        height: d.height,
                    });
                let Some(session) = self.backend.detect_session() else {
                    return Err("screen capture is not supported on this platform".into());
                };
                match session {
                    LinuxSession::X11 { ref display, .. } => {
                        let env = linux_session_env(&session);
                        Ok((
                            CaptureInput::X11Grab {
                                display: display.clone(),
                                rect,
                            },
                            env,
                        ))
                    }
                    LinuxSession::Wayland { .. } => {
                        Err("Wayland capture is handled by begin_wayland_capture".into())
                    }
                }
            }
            // `captureInputForPlatform`: avfoundation captures one screen at a time, chosen by its index.
            #[cfg(target_os = "macos")]
            "darwin" => Ok((
                CaptureInput::AvFoundation {
                    screen: super::quality::avfoundation_screen_name(display.map_or(0, |d| d.capture_index)),
                },
                Vec::new(),
            )),
            _ => Err("screen capture is not supported on this platform".into()),
        }
    }

    async fn ensure_relay(self: &Arc<Self>) -> Option<String> {
        let prefer = {
            let st = self.state.lock().unwrap();
            if !st.prefer_webrtc || st.closed {
                return None;
            }
            if let Some(ref r) = st.relay {
                if !r.is_stopped() {
                    return Some(r.publish_url.clone());
                }
            }
            true
        };
        if !prefer {
            return None;
        }
        if super::relay::find_mediamtx_binary(&self.home).is_none() {
            return None;
        }
        match start_relay(&self.home, self.active_relays.clone()).await {
            Ok(handle) => {
                let publish_url = handle.publish_url.clone();
                let ticket = self.whep.register(handle.whep_url.clone());
                let handle = Arc::new(handle);
                let mut st = self.state.lock().unwrap();
                if st.closed {
                    self.whep.release(&ticket);
                    handle.stop();
                    return None;
                }
                if let Some(old_t) = st.whep_ticket.take() {
                    self.whep.release(&old_t);
                }
                if let Some(old_r) = st.relay.take() {
                    old_r.stop();
                }
                st.relay = Some(handle);
                st.whep_ticket = Some(ticket);
                Some(publish_url)
            }
            Err(_) => None,
        }
    }

    fn announce_webrtc(&self) {
        let msg = {
            let st = self.state.lock().unwrap();
            if st.closed {
                return;
            }
            let Some(ref ticket) = st.whep_ticket else {
                return;
            };
            json!({
                "type": "webrtc",
                "whepPath": format!("/api/remote-desktop/whep/{ticket}"),
                "preset": st.preset.as_str(),
                "held": st.ratio_scale,
                "encoder": st.encoder,
            })
        };
        self.ws.send_json(&msg);
    }

    fn send_sigint(child: &tokio::process::Child) {
        #[cfg(unix)]
        if let Some(pid) = child.id().and_then(|n| rustix::process::Pid::from_raw(n as i32)) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::INT);
        }
        #[cfg(not(unix))]
        let _ = child;
    }

    async fn begin_wayland_capture(
        self: &Arc<Self>,
        session: LinuxSession,
    ) -> Result<(), String> {
        let els = self.backend.probe_gst_elements().await;
        if els.launch.is_none() {
            return Err("gst-launch-1.0 is not installed (Wayland capture needs GStreamer)".into());
        }
        if !els.pipewiresrc {
            return Err("the GStreamer PipeWire plugin is missing (gst-plugin-pipewire)".into());
        }
        if !els.vah264enc && !els.x264enc {
            return Err(
                "no GStreamer H.264 encoder (install gst-plugins-ugly for x264enc)".into(),
            );
        }

        let publish_url = self.ensure_relay().await;
        let remux_ffmpeg = if publish_url.is_some() {
            Some(
                media_h264::get_ffmpeg_capabilities()
                    .await
                    .ffmpeg
                    .ok_or_else(|| {
                        "ffmpeg is needed to publish the Wayland stream to the relay".to_string()
                    })?,
            )
        } else {
            None
        };

        let (gen, preset, draw_mouse) = {
            let mut st = self.state.lock().unwrap();
            if st.closed {
                return Err("session closed".into());
            }
            st.capture_generation += 1;
            st.sent_config = false;
            st.dropping_until_key = false;
            st.backpressure_since = None;
            (st.capture_generation, Self::effective_preset(&st), st.draw_mouse)
        };

        let portal: Arc<PortalHandle> = Arc::new(
            self.backend
                .start_wayland_portal(&self.home, draw_mouse)
                .await?,
        );
        {
            let st = self.state.lock().unwrap();
            if st.closed || st.capture_generation != gen {
                portal.stop();
                return Ok(());
            }
        }

        let extra_env = linux_session_env(&session);
        let (gst_bin, gst_args) = backend::build_wayland_capture_args(portal.node_id, &els, &preset);
        let mut gst_cmd = Command::new(&gst_bin);
        gst_cmd
            .args(&gst_args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in &extra_env {
            gst_cmd.env(k, v);
        }
        let mut gst = match gst_cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                portal.stop();
                return Err(format!("failed to spawn gst-launch-1.0: {e}"));
            }
        };

        let mut remux = if let (Some(url), Some(ff)) = (&publish_url, &remux_ffmpeg) {
            let mut rcmd = Command::new(ff);
            rcmd.args(backend::build_wayland_publish_args(url))
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            for (k, v) in &extra_env {
                rcmd.env(k, v);
            }
            match rcmd.spawn() {
                Ok(c) => Some(c),
                Err(e) => {
                    let _ = gst.kill().await;
                    let _ = gst.wait().await;
                    portal.stop();
                    return Err(format!("failed to spawn Wayland relay remux: {e}"));
                }
            }
        } else {
            None
        };

        let gst_stdout = gst.stdout.take();
        let gst_stderr = gst.stderr.take();
        let remux_stdin = remux.as_mut().and_then(|c| c.stdin.take());
        let remux_stderr = remux.as_mut().and_then(|c| c.stderr.take());

        let stopped = Arc::new(AtomicBool::new(false));
        let kill_notify = Arc::new(Notify::new());
        let exited = Arc::new(Notify::new());
        let has_exited = Arc::new(AtomicBool::new(false));
        let gst_err_tail = Arc::new(Mutex::new(String::new()));
        let remux_err_tail = Arc::new(Mutex::new(String::new()));

        let cap = Arc::new(RunningCapture {
            stopped: stopped.clone(),
            kill_notify: kill_notify.clone(),
            exited: exited.clone(),
            has_exited: has_exited.clone(),
        });

        let stale = {
            let mut st = self.state.lock().unwrap();
            if st.closed || st.capture_generation != gen {
                true
            } else {
                st.capture = Some(cap.clone());
                false
            }
        };
        if stale {
            drop(remux_stdin);
            if let Some(ref mut r) = remux {
                let _ = r.kill().await;
                let _ = r.wait().await;
            }
            let _ = gst.kill().await;
            let _ = gst.wait().await;
            portal.stop();
            return Ok(());
        }

        fn spawn_stderr_collector(
            stderr: Option<tokio::process::ChildStderr>,
            tail: Arc<Mutex<String>>,
        ) -> tokio::task::JoinHandle<()> {
            tokio::spawn(async move {
                let Some(mut err) = stderr else { return };
                let mut buf = [0u8; 2048];
                while let Ok(n) = err.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let s = String::from_utf8_lossy(&buf[..n]);
                    let mut g = tail.lock().unwrap();
                    g.push_str(&s);
                    if g.len() > 4096 {
                        let mut cut = g.len() - 4096;
                        while cut < g.len() && !g.is_char_boundary(cut) {
                            cut += 1;
                        }
                        g.drain(..cut);
                    }
                }
            })
        }

        let gst_err_task = spawn_stderr_collector(gst_stderr, gst_err_tail.clone());
        let remux_err_task = spawn_stderr_collector(remux_stderr, remux_err_tail.clone());

        if let Some(mut r_in) = remux_stdin {
            let stopped_p = stopped.clone();
            let kill_p = kill_notify.clone();
            tokio::spawn(async move {
                let Some(mut out) = gst_stdout else { return };
                let mut buf = [0u8; 64 * 1024];
                loop {
                    match out.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stopped_p.load(Ordering::SeqCst) {
                                break;
                            }
                            if r_in.write_all(&buf[..n]).await.is_err()
                                || r_in.flush().await.is_err()
                            {
                                kill_p.notify_waiters();
                                break;
                            }
                        }
                    }
                }
                let _ = r_in.shutdown().await;
            });
        } else {
            let sess_out = self.clone();
            let stopped_out = stopped.clone();
            tokio::spawn(async move {
                let Some(mut out) = gst_stdout else { return };
                let mut assembler = AccessUnitAssembler::default();
                let mut buf = [0u8; 64 * 1024];
                loop {
                    match out.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stopped_out.load(Ordering::SeqCst) {
                                break;
                            }
                            for au in assembler.push(&buf[..n]) {
                                let codec = if au.is_key {
                                    assembler.cached_sps().and_then(avc1_codec_string)
                                } else {
                                    None
                                };
                                sess_out.handle_access_unit(au.bytes, au.is_key, codec, gen);
                            }
                        }
                    }
                }
            });
        }

        let sess_w = self.clone();
        let stopped_w = stopped.clone();
        let kill_w = kill_notify.clone();
        let exited_w = exited.clone();
        let has_exited_w = has_exited.clone();
        let portal_w = portal.clone();
        let stream_path_secret = publish_url
            .as_deref()
            .and_then(|u| u.rsplit('/').next())
            .filter(|s| s.len() >= 16)
            .map(str::to_string);
        tokio::spawn(async move {
            let mut remux_failed_code: Option<i32> = None;
            let mut gst_code: Option<i32> = None;

            let stop_wait = async {
                if stopped_w.load(Ordering::SeqCst) {
                    return;
                }
                kill_w.notified().await;
            };

            if let Some(mut r) = remux {
                tokio::select! {
                    _ = stop_wait => {
                        let _ = r.kill().await;
                        let _ = r.wait().await;
                        Self::send_sigint(&gst);
                        if tokio::time::timeout(Duration::from_millis(500), gst.wait()).await.is_err() {
                            let _ = gst.kill().await;
                            let _ = gst.wait().await;
                        }
                    }
                    st = gst.wait() => {
                        gst_code = st.ok().and_then(|s| s.code());
                        let _ = r.kill().await;
                        let _ = r.wait().await;
                    }
                    st = r.wait() => {
                        remux_failed_code = Some(st.ok().and_then(|s| s.code()).unwrap_or(1));
                        Self::send_sigint(&gst);
                        if tokio::time::timeout(Duration::from_millis(500), gst.wait()).await.is_err() {
                            let _ = gst.kill().await;
                            let _ = gst.wait().await;
                        }
                    }
                }
            } else {
                tokio::select! {
                    _ = stop_wait => {
                        Self::send_sigint(&gst);
                        if tokio::time::timeout(Duration::from_millis(500), gst.wait()).await.is_err() {
                            let _ = gst.kill().await;
                            let _ = gst.wait().await;
                        }
                    }
                    st = gst.wait() => {
                        gst_code = st.ok().and_then(|s| s.code());
                    }
                }
            }

            // Portal closes LAST, strictly after both gst and remux have exited.
            portal_w.stop();
            let _ = tokio::time::timeout(Duration::from_millis(200), gst_err_task).await;
            let _ = tokio::time::timeout(Duration::from_millis(200), remux_err_task).await;
            has_exited_w.store(true, Ordering::SeqCst);
            exited_w.notify_waiters();

            if stopped_w.load(Ordering::SeqCst) {
                return;
            }
            let is_current = {
                let st = sess_w.state.lock().unwrap();
                !st.closed && st.capture_generation == gen
            };
            if is_current {
                let reason = if let Some(rc) = remux_failed_code {
                    let raw = remux_err_tail.lock().unwrap().trim().to_string();
                    let cleaned = match stream_path_secret.as_deref() {
                        Some(sec) => raw.replace(sec, "[path]"),
                        None => raw,
                    };
                    if !cleaned.is_empty() {
                        cleaned
                    } else {
                        format!("the relay publisher exited with code {rc}")
                    }
                } else {
                    let tail = gst_err_tail.lock().unwrap().trim().to_string();
                    if !tail.is_empty() {
                        tail
                    } else {
                        format!("gst-launch-1.0 exited with code {}", gst_code.unwrap_or(1))
                    }
                };
                sess_w.ws.send_json(&json!({
                    "type": "error",
                    "message": explain_capture_failure(&reason),
                }));
                sess_w.close("capture-exit");
            }
        });

        if publish_url.is_some() {
            self.announce_webrtc();
        }
        Ok(())
    }

    async fn begin_capture(self: &Arc<Self>) -> Result<(), String> {
        let refreshed_display =
            resolve_display_with(self.backend.as_ref(), self.requested_display_id.as_deref());
        {
            let mut st = self.state.lock().unwrap();
            st.display = refreshed_display;
        }
        if let Some(session @ LinuxSession::Wayland { .. }) = self.backend.detect_session() {
            return self.begin_wayland_capture(session).await;
        }

        let ffmpeg = media_h264::get_ffmpeg_capabilities()
            .await
            .ffmpeg
            .ok_or_else(|| "ffmpeg is not installed (screen capture requires it)".to_string())?;
        let publish_url = self.ensure_relay().await;
        let (gen, preset, draw_mouse, encoder, display) = {
            let mut st = self.state.lock().unwrap();
            if st.closed {
                return Err("session closed".into());
            }
            st.capture_generation += 1;
            st.sent_config = false;
            st.dropping_until_key = false;
            st.backpressure_since = None;
            let enc = st
                .encoder
                .clone()
                .unwrap_or_else(|| "libx264".to_string());
            (
                st.capture_generation,
                Self::effective_preset(&st),
                st.draw_mouse,
                enc,
                st.display.clone(),
            )
        };
        let (input, extra_env) = self.capture_input_for_host(display.as_ref())?;
        let args = build_capture_args(
            &encoder,
            &input,
            &preset,
            draw_mouse,
            publish_url.as_deref(),
        );

        let mut cmd = Command::new(&ffmpeg);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn capture ffmpeg: {e}"))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stopped = Arc::new(AtomicBool::new(false));
        let kill_notify = Arc::new(Notify::new());
        let exited = Arc::new(Notify::new());
        let has_exited = Arc::new(AtomicBool::new(false));
        let stderr_tail = Arc::new(Mutex::new(String::new()));

        let cap = Arc::new(RunningCapture {
            stopped: stopped.clone(),
            kill_notify: kill_notify.clone(),
            exited: exited.clone(),
            has_exited: has_exited.clone(),
        });

        {
            let mut st = self.state.lock().unwrap();
            if st.closed || st.capture_generation != gen {
                cap.stop();
                return Ok(());
            }
            st.capture = Some(cap.clone());
        }

        // Bounded stderr tail (last 4 KiB, fixed-chunk read + UTF-8 boundary safe)
        let st_err_tail = stderr_tail.clone();
        let err_task = tokio::spawn(async move {
            let Some(mut err) = stderr else { return };
            let mut buf = [0u8; 2048];
            while let Ok(n) = err.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let s = String::from_utf8_lossy(&buf[..n]);
                let mut g = st_err_tail.lock().unwrap();
                g.push_str(&s);
                if g.len() > 4096 {
                    let mut cut = g.len() - 4096;
                    while cut < g.len() && !g.is_char_boundary(cut) {
                        cut += 1;
                    }
                    g.drain(..cut);
                }
            }
        });

        // Stdout H.264 AccessUnit pump (only for WS transport; RTSP mode still drains stdout)
        let sess_out = self.clone();
        let stopped_out = stopped.clone();
        let is_ws_mode = publish_url.is_none();
        tokio::spawn(async move {
            let Some(mut out) = stdout else { return };
            let mut assembler = AccessUnitAssembler::default();
            let mut buf = [0u8; 64 * 1024];
            loop {
                match out.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stopped_out.load(Ordering::SeqCst) {
                            break;
                        }
                        if !is_ws_mode {
                            continue;
                        }
                        for au in assembler.push(&buf[..n]) {
                            let codec = if au.is_key {
                                assembler.cached_sps().and_then(avc1_codec_string)
                            } else {
                                None
                            };
                            sess_out.handle_access_unit(au.bytes, au.is_key, codec, gen);
                        }
                    }
                }
            }
        });

        // Child exit watcher
        let sess_w = self.clone();
        let stopped_w = stopped.clone();
        let kill_w = kill_notify.clone();
        let exited_w = exited.clone();
        let has_exited_w = has_exited.clone();
        let err_tail_w = stderr_tail.clone();
        tokio::spawn(async move {
            let stop_wait = async {
                if stopped_w.load(Ordering::SeqCst) {
                    return;
                }
                kill_w.notified().await;
            };
            let status = tokio::select! {
                _ = stop_wait => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    None
                }
                st = child.wait() => st.ok(),
            };
            let _ = tokio::time::timeout(Duration::from_millis(200), err_task).await;
            has_exited_w.store(true, Ordering::SeqCst);
            exited_w.notify_waiters();

            if stopped_w.load(Ordering::SeqCst) {
                return;
            }
            let is_current = {
                let st = sess_w.state.lock().unwrap();
                !st.closed && st.capture_generation == gen
            };
            if is_current {
                let tail = err_tail_w.lock().unwrap().trim().to_string();
                let reason = if !tail.is_empty() {
                    tail
                } else {
                    format!(
                        "ffmpeg exited with code {}",
                        status.and_then(|s| s.code()).unwrap_or(1)
                    )
                };
                #[cfg(windows)]
                if sess_w.wait_for_secure_screen(&reason) {
                    return;
                }
                #[cfg(windows)]
                let explained = super::win32_capture::explain_current_capture_failure(&reason);
                #[cfg(not(windows))]
                let explained = explain_capture_failure(&reason);
                sess_w.ws.send_json(&json!({
                    "type": "error",
                    "message": explained,
                }));
                sess_w.close("capture-exit");
            }
        });

        if publish_url.is_some() {
            self.announce_webrtc();
        }
        Ok(())
    }

    /// The capture died. If the PC shows a secure screen (a UAC prompt, the lock or sign-in
    /// screen, Ctrl+Alt+Del), keep the session, tell the viewer, and capture again once the screen
    /// closes. False for any other failure, which then ends the session as before. Port of
    /// `waitForSecureScreen` (TS 3d73c58b6, 39d72fb17).
    #[cfg(windows)]
    fn wait_for_secure_screen(self: &Arc<Self>, reason: &str) -> bool {
        use super::secure_screen as ss;
        let session = super::win32_session::read_windows_session().map(|s| s.state);
        if session == Some(super::win32_session::WindowsConnectState::Disconnected) {
            return false;
        }
        let wait = {
            let mut st = self.state.lock().unwrap();
            let last = st.last_secure_resume_at;
            !st.closed
                && ss::should_wait(now_ms(), last, &mut st.secure_resume_failures, || {
                    ss::is_secure_screen_failure(reason, session, ss::read_input_desktop())
                })
        };
        if !wait {
            return false;
        }
        log_info!("remote-desktop", "secure screen on the PC (UAC prompt, lock or sign-in screen): waiting for it to close");
        self.start_secure_wait(ss::read_input_desktop, Duration::from_millis(ss::SECURE_SCREEN_POLL_MS));
        true
    }

    /// Tells the viewer and polls `read` every `poll` (a second) until `resume_due`; the first
    /// look is a poll away, never immediate, because a capture retried the instant a prompt
    /// closes can still be refused once.
    #[cfg(any(windows, test))]
    fn start_secure_wait(
        self: &Arc<Self>,
        read: impl Fn() -> super::secure_screen::InputDesktopState + Send + 'static,
        poll: Duration,
    ) {
        use super::secure_screen as ss;
        self.ws.send_json(&json!({ "type": "secureScreen", "active": true }));
        let me = self.clone();
        let task = tokio::spawn(async move {
            let started = tokio::time::Instant::now();
            loop {
                tokio::time::sleep(poll).await;
                if me.state.lock().unwrap().closed {
                    return;
                }
                if ss::resume_due(read(), started.elapsed().as_millis() as u64) {
                    break;
                }
            }
            me.resume_after_secure_screen().await;
        });
        let mut st = self.state.lock().unwrap();
        if st.closed {
            task.abort();
            return;
        }
        // The decision to wait and this line take the lock twice: a quality change landing in
        // between starts an ffmpeg Windows refuses, whose exit starts a second wait. Only one
        // may poll, or the screen closing would resume twice (two grabbers on one display).
        if let Some(older) = st.secure_wait.replace(task.abort_handle()) {
            older.abort();
        }
    }

    #[cfg(any(windows, test))]
    async fn resume_after_secure_screen(self: &Arc<Self>) {
        {
            let mut st = self.state.lock().unwrap();
            st.secure_wait = None;
            if st.closed {
                return;
            }
            st.last_secure_resume_at = now_ms();
            // Held like a restart, so a quality change or the adaptive ladder cannot start a
            // second grabber while this one is still coming up.
            st.switching_capture = true;
        }
        log_info!("remote-desktop", "secure screen closed: capturing again");
        self.ws.send_json(&json!({ "type": "secureScreen", "active": false }));
        let started = self.begin_capture().await;
        self.state.lock().unwrap().switching_capture = false;
        if let Err(e) = started {
            log_error!("remote-desktop", "capture after the secure screen failed: {e}");
            self.ws.send_json(&json!({
                "type": "error",
                "message": super::secure_screen::RESUME_FAILED_MESSAGE,
            }));
            self.close("capture-exit");
        }
    }

    fn consider_ratio_scale(self: &Arc<Self>) {
        self.consider_ratio_scale_at(now_ms());
    }

    fn consider_ratio_scale_at(self: &Arc<Self>, now: u64) {
        let next_scale = {
            let st = self.state.lock().unwrap();
            if st.closed || st.switching_capture || st.custom.is_some() {
                None
            } else {
                st.adaptive.next_ratio_scale(st.ratio_scale, now)
            }
        };
        if let Some(scale) = next_scale {
            let me = self.clone();
            tokio::spawn(async move {
                let _ = me
                    .restart_capture(move |st| {
                        st.ratio_scale = scale;
                        st.adaptive = AdaptiveState::initial(now_ms());
                    })
                    .await;
                me.send_quality();
            });
        }
    }

    fn handle_access_unit(self: &Arc<Self>, bytes: Vec<u8>, is_key: bool, codec: Option<String>, gen: u64) {
        self.handle_access_unit_at(bytes, is_key, codec, gen, now_ms());
    }

    pub(super) fn handle_access_unit_at(
        self: &Arc<Self>,
        bytes: Vec<u8>,
        is_key: bool,
        codec: Option<String>,
        gen: u64,
        now: u64,
    ) {
        let buffered = self.ws.effective_buffered_bytes();
        let (config_msg, drop_frame, check_ratio) = {
            let mut st = self.state.lock().unwrap();
            if st.closed || st.capture_generation != gen {
                return;
            }
            st.secure_resume_failures = 0;
            let mut cfg = None;
            if !st.sent_config {
                let Some(c) = codec else {
                    return;
                };
                st.sent_config = true;
                cfg = Some(json!({
                    "type": "config",
                    "codec": c,
                    "preset": st.preset.as_str(),
                    "encoder": st.encoder,
                }));
            }
            let (since, congested) = congestion_state(st.backpressure_since, buffered, now);
            st.backpressure_since = since;
            if congested && !is_key {
                st.dropping_until_key = true;
                st.adaptive.note_backpressure(now);
                (cfg, true, true)
            } else if st.dropping_until_key && !is_key {
                (cfg, true, false)
            } else {
                if is_key {
                    st.dropping_until_key = false;
                }
                (cfg, false, false)
            }
        };

        if let Some(msg) = config_msg {
            self.ws.send_json(&msg);
        }
        if check_ratio {
            self.consider_ratio_scale_at(now);
        }
        if drop_frame {
            return;
        }

        let mut framed = Vec::with_capacity(1 + bytes.len());
        framed.push(if is_key {
            FRAME_VIDEO_KEY
        } else {
            FRAME_VIDEO_DELTA
        });
        framed.extend_from_slice(&bytes);

        if !self.ws.try_send_binary(framed) {
            // Bounded viewer channel saturated: drop deltas until next keyframe, and only feed
            // adaptive degradation once backpressure is sustained for `BACKPRESSURE_SUSTAIN_MS`.
            let should_consider = {
                let mut st = self.state.lock().unwrap();
                st.dropping_until_key = true;
                let (since, congested) =
                    congestion_state(st.backpressure_since, BACKPRESSURE_THRESHOLD_BYTES + 1, now);
                st.backpressure_since = since;
                if congested {
                    st.adaptive.note_backpressure(now);
                }
                congested
            };
            if should_consider {
                self.consider_ratio_scale_at(now);
            }
        }
    }

    async fn restart_capture<F>(self: &Arc<Self>, mutate: F) -> bool
    where
        F: FnOnce(&mut SessionState),
    {
        let prev = {
            let mut st = self.state.lock().unwrap();
            if st.closed || st.switching_capture {
                return false;
            }
            // No capture runs while a secure screen is up: the setting is kept for the capture
            // that starts when it closes, rather than spawning an ffmpeg Windows will refuse.
            if st.secure_wait.is_some() {
                mutate(&mut st);
                return false;
            }
            st.switching_capture = true;
            mutate(&mut st);
            st.capture_generation += 1;
            st.capture.take()
        };
        if let Some(p) = prev {
            p.stop();
            let _ = p.wait_exit(Duration::from_secs(2)).await;
        }
        let closed = self.state.lock().unwrap().closed;
        let ok = if closed {
            false
        } else {
            self.begin_capture().await.is_ok()
        };
        self.state.lock().unwrap().switching_capture = false;
        ok
    }

    fn send_quality(&self) {
        let msg = {
            let st = self.state.lock().unwrap();
            if st.closed {
                return;
            }
            let mut obj = json!({
                "type": "quality",
                "preset": st.preset.as_str(),
            });
            if st.ratio_scale < 1.0 {
                let rounded = (st.ratio_scale * 100.0).round() / 100.0;
                obj["held"] = json!(rounded);
            }
            if let Some(c) = st.custom {
                obj["custom"] = json!(c);
            }
            obj
        };
        self.ws.send_json(&msg);
    }

    fn send_codec(&self) {
        let enc = self.state.lock().unwrap().encoder.clone();
        self.ws.send_json(&json!({ "type": "codec", "encoder": enc }));
    }

    pub async fn handle_message(self: &Arc<Self>, raw: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let Some(mtype) = msg.get("type").and_then(Value::as_str) else {
            return;
        };

        match mtype {
            "ping" => {
                self.last_ping_ms.store(now_ms(), Ordering::SeqCst);
            }
            "stop" => {
                self.close("client-stop");
            }
            "quality" => {
                let preset_str = msg.get("preset").and_then(Value::as_str);
                if preset_str == Some("custom") {
                    let next = CustomQuality {
                        percent: clamp_custom_quality_percent(
                            msg.get("percent").and_then(Value::as_f64),
                            true,
                        ),
                        fps: clamp_custom_fps(msg.get("fps").and_then(Value::as_f64)),
                    };
                    if self.state.lock().unwrap().custom == Some(next) {
                        return;
                    }
                    if self
                        .restart_capture(|st| {
                            st.custom = Some(next);
                            st.ratio_scale = 1.0;
                            st.adaptive = AdaptiveState::initial(now_ms());
                        })
                        .await
                    {
                        self.send_quality();
                    }
                    return;
                }
                let Some(chosen) = QualityPresetId::parse(preset_str) else {
                    return;
                };
                let (was_custom, same_preset, same_scale) = {
                    let st = self.state.lock().unwrap();
                    (
                        st.custom.is_some(),
                        st.preset == chosen,
                        (st.ratio_scale - 1.0).abs() < 1e-6,
                    )
                };
                if !was_custom && same_preset && same_scale {
                    return;
                }
                if self
                    .restart_capture(|st| {
                        st.custom = None;
                        st.preset = chosen;
                        st.ratio_scale = 1.0;
                        st.adaptive = AdaptiveState::initial(now_ms());
                    })
                    .await
                {
                    self.send_quality();
                }
            }
            "codec" => {
                let Some(enc) = msg.get("encoder").and_then(Value::as_str) else {
                    return;
                };
                if self.state.lock().unwrap().encoder.as_deref() == Some(enc) {
                    return;
                }
                let encoders = media_h264::working_encoders().await;
                if !encoders.iter().any(|e| e == enc) {
                    return;
                }
                let enc_owned = enc.to_string();
                if self
                    .restart_capture(|st| {
                        st.encoder = Some(enc_owned);
                    })
                    .await
                {
                    self.send_codec();
                }
            }
            "cursor" => {
                let Some(show) = msg.get("show").and_then(Value::as_bool) else {
                    return;
                };
                if self.state.lock().unwrap().draw_mouse == show {
                    return;
                }
                let _ = self
                    .restart_capture(|st| {
                        st.draw_mouse = show;
                    })
                    .await;
            }
            "audio" => {
                let Some(enabled) = msg.get("enabled").and_then(Value::as_bool) else {
                    return;
                };
                self.set_audio(enabled).await;
            }
            "privacy" => {
                let Some(enabled) = msg.get("enabled").and_then(Value::as_bool) else {
                    return;
                };
                self.set_privacy(enabled);
            }
            "resolution" => {
                let Some(mode_id) = msg.get("modeId").and_then(Value::as_str) else {
                    return;
                };
                if mode_id.is_empty() {
                    return;
                }
                self.apply_resolution(mode_id).await;
            }
            "clipboard" => {
                let Some(text) = msg.get("text").and_then(Value::as_str) else {
                    return;
                };
                if text.is_empty() || text.encode_utf16().count() > MAX_CLIPBOARD_CHARS {
                    return;
                }
                let wrote = write_host_clipboard(text).await;
                if wrote {
                    self.state.lock().unwrap().last_clipboard_text = Some(text.to_string());
                }
                let paste = msg.get("paste").and_then(Value::as_bool) == Some(true);
                if !paste || !self.backend.input_available() {
                    return;
                }
                if wrote {
                    let shift = msg.get("shift").and_then(Value::as_bool) == Some(true);
                    self.release_held_keys();
                    let combo: &[&str] = if shift {
                        &["ControlLeft", "ShiftLeft", "KeyV"]
                    } else {
                        &["ControlLeft", "KeyV"]
                    };
                    for &code in combo {
                        let _ = self.backend.inject_key(code, true);
                    }
                    for &code in combo.iter().rev() {
                        let _ = self.backend.inject_key(code, false);
                    }
                } else if text.encode_utf16().count() <= MAX_TEXT_CHARS {
                    self.type_text(text).await;
                }
            }
            "clipboardRead" => {
                if let Some(text) = read_host_clipboard().await {
                    if !text.is_empty() {
                        let send = {
                            let mut st = self.state.lock().unwrap();
                            if st.last_clipboard_text.as_deref() == Some(text.as_str()) {
                                false
                            } else {
                                st.last_clipboard_text = Some(text.clone());
                                true
                            }
                        };
                        if send {
                            self.ws
                                .send_json(&json!({ "type": "clipboard", "text": text }));
                        }
                    }
                }
            }
            "pointer" => {
                if !self.backend.input_available() {
                    return;
                }
                let (Some(x_frac), Some(y_frac)) = (
                    msg.get("xFrac").and_then(Value::as_f64),
                    msg.get("yFrac").and_then(Value::as_f64),
                ) else {
                    return;
                };
                let btn = match msg.get("button").and_then(Value::as_str) {
                    Some("left") => Some("left"),
                    Some("right") => Some("right"),
                    _ => None,
                };
                let down = msg.get("down").and_then(Value::as_bool);
                let display = self.state.lock().unwrap().display.clone();
                let _ = self
                    .backend
                    .inject_pointer(x_frac, y_frac, btn, down, display.as_ref());
            }
            "wheel" => {
                if !self.backend.input_available() {
                    return;
                }
                let Some(dy) = msg.get("dy").and_then(Value::as_f64) else {
                    return;
                };
                if dy.is_finite() && dy.round() != 0.0 {
                    let _ = self.backend.inject_wheel(dy);
                }
            }
            "key" => {
                if !self.backend.input_available() {
                    return;
                }
                let (Some(code), Some(down)) = (
                    msg.get("code").and_then(Value::as_str),
                    msg.get("down").and_then(Value::as_bool),
                ) else {
                    return;
                };
                {
                    let mut st = self.state.lock().unwrap();
                    if down {
                        st.held_keys.insert(code.to_string());
                    } else {
                        st.held_keys.remove(code);
                    }
                }
                let _ = self.backend.inject_key(code, down);
            }
            "text" => {
                if !self.backend.input_available() {
                    return;
                }
                let Some(text) = msg.get("text").and_then(Value::as_str) else {
                    return;
                };
                if text.is_empty() || text.encode_utf16().count() > MAX_TEXT_CHARS {
                    return;
                }
                self.type_text(text).await;
            }
            "releaseAll" => {
                if !self.backend.input_available() {
                    return;
                }
                self.release_held_keys();
            }
            "showDesktop" => self.show_desktop().await,
            _ => {}
        }
    }

    /// The viewer's "Show desktop" button, for a window running as administrator that Windows will
    /// not take input for. Only this session's own socket reaches it (the viewer authenticated with
    /// the owner's token and this session's nonce), and it is logged, because it changes what the
    /// person at the PC sees. The answer is always sent, so the button never waits in silence.
    async fn show_desktop(self: &Arc<Self>) {
        if self.state.lock().unwrap().closed {
            return;
        }
        let result = if !self.backend.show_desktop_available() || !self.backend.input_available() {
            Err("Show desktop is not available on this host.".to_string())
        } else {
            log_info!("remote-desktop", "show desktop requested from the viewer");
            let backend = self.backend.clone();
            tokio::task::spawn_blocking(move || backend.show_desktop())
                .await
                .unwrap_or_else(|e| Err(format!("show desktop task failed: {e}")))
        };
        match result {
            Ok(()) => self.ws.send_json(&json!({ "type": "showDesktop", "ok": true })),
            Err(error) => {
                log_warn!("remote-desktop", "show desktop failed: {error}");
                self.ws.send_json(&json!({ "type": "showDesktop", "ok": false, "error": error }));
            }
        }
    }

    fn set_privacy(&self, enabled: bool) {
        if !enabled {
            let prev = {
                let mut st = self.state.lock().unwrap();
                if st.closed {
                    return;
                }
                st.privacy.take()
            };
            if let Some(p) = prev {
                p.release();
            }
            self.ws
                .send_json(&json!({ "type": "privacy", "enabled": false, "blanked": false }));
            return;
        }
        {
            let st = self.state.lock().unwrap();
            if st.closed || st.privacy.is_some() {
                return;
            }
        }
        match self.backend.engage_privacy() {
            Ok(guard) => {
                let blanked = guard.blanked;
                let was_closed = {
                    let mut st = self.state.lock().unwrap();
                    if st.closed {
                        true
                    } else {
                        st.privacy = Some(guard);
                        false
                    }
                };
                if was_closed {
                    return;
                }
                self.ws.send_json(&json!({
                    "type": "privacy",
                    "enabled": true,
                    "blanked": blanked,
                }));
            }
            Err(reason) => {
                if self.state.lock().unwrap().closed {
                    return;
                }
                self.ws.send_json(&json!({
                    "type": "privacy",
                    "enabled": false,
                    "blanked": false,
                    "reason": reason,
                }));
            }
        }
    }

    async fn apply_resolution(self: &Arc<Self>, mode_id: &str) {
        let need_orig = {
            let mut st = self.state.lock().unwrap();
            if st.closed || st.switching_resolution {
                return;
            }
            st.switching_resolution = true;
            st.original_mode_id.is_none()
        };
        if need_orig {
            let list = self.backend.list_resolutions();
            if let Some(cur) = list.modes.into_iter().find(|m| m.current) {
                let mut st = self.state.lock().unwrap();
                if st.original_mode_id.is_none() {
                    st.original_mode_id = Some(cur.id);
                }
            }
        }
        let res = self.backend.set_resolution(mode_id);
        if !res.ok {
            self.state.lock().unwrap().switching_resolution = false;
            self.ws.send_json(&json!({
                "type": "resolutionError",
                "message": res.error.unwrap_or_else(|| "The host refused the mode.".to_string()),
            }));
            return;
        }
        let _ = self.restart_capture(|_| {}).await;
        let list = self.backend.list_resolutions();
        let current = list.modes.iter().find(|m| m.current);
        let (closed, orig) = {
            let mut st = self.state.lock().unwrap();
            st.switching_resolution = false;
            (st.closed, st.original_mode_id.clone())
        };
        if !closed {
            self.ws.send_json(&json!({
                "type": "resolution",
                "output": list.output,
                "modeId": current.map(|m| m.id.as_str()),
                "width": current.map(|m| m.width).unwrap_or(0),
                "height": current.map(|m| m.height).unwrap_or(0),
                "original": orig,
            }));
        }
    }

    /// Typing blocks on an X11 host: each character outside the keymap borrows a keycode and
    /// waits for clients to see the remap (~24 ms), so 1,024 of them take ~25 s. It runs on the
    /// blocking pool rather than a runtime worker, and is awaited so text keeps its order against
    /// the socket's next message, as TS awaits `injectText`.
    async fn type_text(&self, text: &str) {
        let backend = self.backend.clone();
        let text = text.to_string();
        let _ = tokio::task::spawn_blocking(move || backend.inject_text(&text)).await;
    }

    fn release_held_keys(&self) {
        let mut codes: Vec<String> = {
            let mut st = self.state.lock().unwrap();
            st.held_keys.drain().collect()
        };
        codes.sort();
        for code in codes {
            let _ = self.backend.inject_key(&code, false);
        }
        let _ = self.backend.release_all_modifiers();
    }

    async fn set_audio(self: &Arc<Self>, enabled: bool) {
        if !enabled {
            let prev = self.state.lock().unwrap().audio.take();
            if let Some(a) = prev {
                a.stop();
            }
            self.ws.send_json(&json!({ "type": "audio", "enabled": false }));
            return;
        }
        if self.state.lock().unwrap().audio.is_some() {
            return;
        }
        let support = audio_support().await;
        if support["available"].as_bool() != Some(true) {
            self.ws.send_json(&json!({ "type": "audio", "enabled": false }));
            return;
        }
        let Some(ffmpeg) = media_h264::get_ffmpeg_capabilities().await.ffmpeg else {
            self.ws.send_json(&json!({ "type": "audio", "enabled": false }));
            return;
        };
        let Ok(mut child) = Command::new(&ffmpeg)
            .args(build_audio_args())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        else {
            self.ws.send_json(&json!({ "type": "audio", "enabled": false }));
            return;
        };
        let stdout = child.stdout.take();
        let stopped = Arc::new(AtomicBool::new(false));
        let kill_notify = Arc::new(Notify::new());
        let handle = Arc::new(RunningAudio {
            stopped: stopped.clone(),
            kill_notify: kill_notify.clone(),
        });
        {
            let mut st = self.state.lock().unwrap();
            if st.closed {
                handle.stop();
                return;
            }
            st.audio = Some(handle.clone());
        }

        let ws_a = self.ws.clone();
        let st_a = stopped.clone();
        tokio::spawn(async move {
            let Some(mut out) = stdout else { return };
            let mut demux = OggOpusDemuxer::default();
            let mut announced = false;
            let mut buf = [0u8; 8192];
            while let Ok(n) = out.read(&mut buf).await {
                if n == 0 || st_a.load(Ordering::SeqCst) {
                    break;
                }
                let pkts = demux.push(&buf[..n]);
                if !announced {
                    if let Some(info) = demux.info {
                        announced = true;
                        ws_a.send_json(&json!({
                            "type": "audio",
                            "enabled": true,
                            "channels": info.channels,
                            "sampleRate": AUDIO_SAMPLE_RATE,
                        }));
                    }
                }
                for pkt in pkts {
                    let mut framed = Vec::with_capacity(1 + pkt.len());
                    framed.push(FRAME_AUDIO);
                    framed.extend_from_slice(&pkt);
                    let _ = ws_a.try_send_binary(framed);
                }
            }
        });

        let me_a = self.clone();
        let kn_a = kill_notify.clone();
        let st_w = stopped.clone();
        tokio::spawn(async move {
            let stop_wait = async {
                if st_w.load(Ordering::SeqCst) {
                    return;
                }
                kn_a.notified().await;
            };
            tokio::select! {
                _ = stop_wait => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                _ = child.wait() => {
                    if !st_w.load(Ordering::SeqCst) {
                        let mut st = me_a.state.lock().unwrap();
                        st.audio = None;
                        if !st.closed {
                            me_a.ws.send_json(&json!({ "type": "audio", "enabled": false }));
                        }
                    }
                }
            }
        });
    }

    #[cfg(any(windows, test))]
    pub(super) fn attach_input_block_notices(&self) {
        if self.state.lock().unwrap().closed {
            return;
        }
        let ws = self.ws.clone();
        let sub = super::win32_input::on_input_block_change(true, move |blocked| {
            ws.send_json(&json!({ "type": "inputBlocked", "blocked": blocked }));
        });
        let mut st = self.state.lock().unwrap();
        if !st.closed {
            st.input_block_sub = Some(sub);
        }
    }

    #[cfg(test)]
    fn attach_input_block_notices_with_hook(&self, after_register: impl FnOnce()) {
        if self.state.lock().unwrap().closed {
            return;
        }
        let ws = self.ws.clone();
        let sub = super::win32_input::on_input_block_change_with_hook(
            true,
            move |blocked| {
                ws.send_json(&json!({ "type": "inputBlocked", "blocked": blocked }));
            },
            after_register,
        );
        let mut st = self.state.lock().unwrap();
        if !st.closed {
            st.input_block_sub = Some(sub);
        }
    }

    pub fn close(&self, reason: &str) -> Option<Arc<RunningCapture>> {
        #[cfg(any(windows, test))]
        let input_block_sub: Option<super::win32_input::InputBlockSubscription>;
        let display_lease;
        let (cap, aud, rel, ticket, privacy, orig_mode, mut held_keys) = {
            let mut st = self.state.lock().unwrap();
            if st.closed {
                return None;
            }
            st.closed = true;
            if let Some(wait) = st.secure_wait.take() {
                wait.abort();
            }
            display_lease = st.display_lease.take();
            #[cfg(any(windows, test))]
            {
                input_block_sub = st.input_block_sub.take();
            }
            let held: Vec<String> = st.held_keys.drain().collect();
            (
                st.capture.take(),
                st.audio.take(),
                st.relay.take(),
                st.whep_ticket.take(),
                st.privacy.take(),
                st.original_mode_id.take(),
                held,
            )
        };
        #[cfg(any(windows, test))]
        drop(input_block_sub);
        // Release privacy grab first so the host is never left locked out.
        if let Some(p) = privacy {
            p.release();
        }
        if let Some(orig) = orig_mode {
            let _ = self.backend.set_resolution(&orig);
        }
        if !held_keys.is_empty() {
            held_keys.sort();
            for code in held_keys {
                let _ = self.backend.inject_key(&code, false);
            }
            let _ = self.backend.release_all_modifiers();
        }
        self.backend.release_input();
        if let Some(t) = ticket {
            self.whep.release(&t);
        }
        if let Some(ref c) = cap {
            c.stop();
        }
        if let Some(lease) = display_lease {
            lease.release();
        }
        if let Some(a) = aud {
            a.stop();
        }
        if let Some(r) = rel {
            r.stop();
        }
        self.ws.close(1000, reason);
        self.has_exited.store(true, Ordering::SeqCst);
        self.exited.notify_waiters();
        cap
    }

    pub async fn wait_exited(&self, cap: Option<Arc<RunningCapture>>, timeout: Duration) {
        if let Some(c) = cap {
            let _ = c.wait_exit(timeout).await;
            return;
        }
        if self.has_exited.load(Ordering::SeqCst) {
            return;
        }
        let n = self.exited.notified();
        tokio::pin!(n);
        n.as_mut().enable();
        if self.has_exited.load(Ordering::SeqCst) {
            return;
        }
        let _ = tokio::time::timeout(timeout, n).await;
    }
}

// -----------------------------------------------------------------------------
// Hub: single active session per host with eviction
// -----------------------------------------------------------------------------

#[derive(Default)]
pub struct RemoteDesktopSessionHub {
    active: Mutex<Option<Arc<RemoteDesktopSession>>>,
    open_sockets: AtomicUsize,
}

impl RemoteDesktopSessionHub {
    pub fn on_socket_open(&self) {
        self.open_sockets.fetch_add(1, Ordering::SeqCst);
    }

    pub fn on_socket_close(&self) {
        let _ = self
            .open_sockets
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
                Some(v.saturating_sub(1))
            });
    }

    pub fn open_sockets_count(&self) -> usize {
        self.open_sockets.load(Ordering::SeqCst)
    }

    /// Whether someone is watching this PC through PPM's viewer right now.
    pub fn has_open_session(&self) -> bool {
        self.active
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|s| !s.state.lock().unwrap().closed)
    }

    pub async fn start_session(
        &self,
        home: PathBuf,
        ws: RemoteDesktopSocketHandle,
        whep: Arc<WhepTicketRegistry>,
        active_relays: Arc<AtomicUsize>,
        backend: Arc<dyn HostBackend>,
        opts: CreateSessionOpts,
    ) -> Result<Arc<RemoteDesktopSession>, String> {
        let prev = self.active.lock().unwrap().take();
        if let Some(old) = prev {
            let old_cap = old.close("evicted");
            old.wait_exited(old_cap, Duration::from_secs(2)).await;
        }

        let encoders = media_h264::working_encoders().await;
        let usable = opts
            .encoder
            .as_deref()
            .filter(|e| encoders.iter().any(|w| w == e))
            .map(str::to_string);
        let display = resolve_display_with(backend.as_ref(), opts.display_id.as_deref());

        let sess = Arc::new(RemoteDesktopSession {
            id: uuid::Uuid::new_v4().to_string(),
            home,
            requested_display_id: opts.display_id,
            ws,
            whep,
            active_relays,
            backend,
            last_ping_ms: AtomicU64::new(now_ms()),
            state: Mutex::new(SessionState {
                display,
                draw_mouse: opts.show_cursor,
                encoder: usable,
                prefer_webrtc: opts.webrtc,
                preset: QualityPresetId::Balanced,
                custom: None,
                ratio_scale: 1.0,
                adaptive: AdaptiveState::initial(now_ms()),
                backpressure_since: None,
                sent_config: false,
                dropping_until_key: false,
                capture_generation: 0,
                switching_capture: false,
                switching_resolution: false,
                capture: None,
                audio: None,
                relay: None,
                whep_ticket: None,
                privacy: None,
                original_mode_id: None,
                held_keys: HashSet::new(),
                last_clipboard_text: None,
                #[cfg(any(windows, test))]
                input_block_sub: None,
                display_lease: None,
                secure_wait: None,
                last_secure_resume_at: 0,
                secure_resume_failures: 0,
                closed: false,
            }),
            exited: Arc::new(Notify::new()),
            has_exited: AtomicBool::new(false),
        });

        apply_initial_quality(&mut sess.state.lock().unwrap(), opts.quality.as_ref());
        // A virtual display PPM turned on stays on while any session runs.
        if let Some(lease) = opts.display_lease.filter(|_| host::node_platform() == "win32") {
            lease.acquire();
            sess.state.lock().unwrap().display_lease = Some(lease);
        }
        if let Err(e) = sess.begin_capture().await {
            sess.close("start-failed");
            return Err(e);
        }
        #[cfg(windows)]
        sess.attach_input_block_notices();

        // Start heartbeat watchdog
        let hb_sess = sess.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(HEARTBEAT_INTERVAL);
            tick.tick().await;
            loop {
                tick.tick().await;
                if hb_sess.state.lock().unwrap().closed {
                    break;
                }
                let last = hb_sess.last_ping_ms.load(Ordering::SeqCst);
                if now_ms().saturating_sub(last) > HEARTBEAT_TIMEOUT_MS {
                    hb_sess.close("heartbeat-timeout");
                    break;
                }
                hb_sess.consider_ratio_scale();
            }
        });

        *self.active.lock().unwrap() = Some(sess.clone());
        Ok(sess)
    }

    pub fn remove_if_current(&self, id: &str) {
        let mut g = self.active.lock().unwrap();
        if g.as_ref().is_some_and(|s| s.id == id) {
            *g = None;
        }
    }
}

#[cfg(test)]
#[path = "input_order_tests.rs"]
mod input_order_tests;

#[cfg(test)]
#[path = "show_desktop_tests.rs"]
mod show_desktop_tests;

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn test_session(
        ws: RemoteDesktopSocketHandle,
        initial_now: u64,
    ) -> Arc<RemoteDesktopSession> {
        Arc::new(RemoteDesktopSession {
            id: "test-rd".into(),
            home: PathBuf::new(),
            requested_display_id: None,
            ws,
            whep: Arc::new(WhepTicketRegistry::default()),
            active_relays: Arc::new(AtomicUsize::new(0)),
            backend: Arc::new(backend::SystemHostBackend),
            last_ping_ms: AtomicU64::new(initial_now),
            state: Mutex::new(SessionState {
                display: None,
                draw_mouse: true,
                encoder: Some("libx264".into()),
                prefer_webrtc: false,
                preset: QualityPresetId::Balanced,
                custom: None,
                ratio_scale: 1.0,
                adaptive: AdaptiveState::initial(initial_now),
                backpressure_since: None,
                sent_config: true,
                dropping_until_key: false,
                capture_generation: 1,
                switching_capture: false,
                switching_resolution: false,
                capture: None,
                audio: None,
                relay: None,
                whep_ticket: None,
                privacy: None,
                original_mode_id: None,
                held_keys: HashSet::new(),
                last_clipboard_text: None,
                input_block_sub: None,
                display_lease: None,
                secure_wait: None,
                last_secure_resume_at: 0,
                secure_resume_failures: 0,
                closed: false,
            }),
            exited: Arc::new(Notify::new()),
            has_exited: AtomicBool::new(false),
        })
    }

    pub(super) fn quiet_ws() -> RemoteDesktopSocketHandle {
        let (ctrl_tx, _ctrl_rx) = mpsc::unbounded_channel();
        let (frame_tx, _frame_rx) = mpsc::channel(2);
        RemoteDesktopSocketHandle {
            ctrl_tx,
            frame_tx,
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            closed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// TS 3d73c58b6: a quality change while a secure screen is up starts no ffmpeg (Windows would
    /// refuse it); the setting waits for the capture that follows the screen.
    #[tokio::test]
    async fn a_quality_change_during_a_secure_screen_is_kept_for_the_capture_after_it() {
        let sess = test_session(quiet_ws(), 0);
        sess.start_secure_wait(
            || super::super::secure_screen::InputDesktopState::Secure,
            Duration::from_millis(super::super::secure_screen::SECURE_SCREEN_POLL_MS),
        );
        let gen = sess.state.lock().unwrap().capture_generation;
        let next = CustomQuality { percent: 50, fps: 30 };
        assert!(!sess.restart_capture(move |st| st.custom = Some(next)).await);
        let st = sess.state.lock().unwrap();
        assert_eq!(st.custom, Some(next));
        assert_eq!(st.capture_generation, gen, "no capture was started");
        assert!(!st.switching_capture);
    }

    /// Review nit: a second wait (a refused ffmpeg started between the decision and the record)
    /// replaces the first, which stops polling.
    #[tokio::test]
    async fn a_second_secure_wait_stops_the_first() {
        use super::super::secure_screen::InputDesktopState;
        let sess = test_session(quiet_ws(), 0);
        let (first_tx, mut first_rx) = mpsc::unbounded_channel::<()>();
        sess.start_secure_wait(
            move || {
                let _ = first_tx.send(());
                InputDesktopState::Secure
            },
            Duration::from_millis(20),
        );
        sess.start_secure_wait(|| InputDesktopState::Secure, Duration::from_millis(20));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(first_rx.try_recv().is_err(), "the replaced wait never polls");
        let _ = sess.close("client-stop");
    }

    #[tokio::test]
    async fn the_viewer_is_told_of_a_secure_screen_and_closing_ends_the_wait() {
        use super::super::secure_screen::InputDesktopState;
        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel();
        let (frame_tx, _frame_rx) = mpsc::channel(2);
        let ws = RemoteDesktopSocketHandle {
            ctrl_tx,
            frame_tx,
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            closed: Arc::new(AtomicBool::new(false)),
        };
        let sess = test_session(ws, 0);
        let (read_tx, mut read_rx) = mpsc::unbounded_channel::<()>();
        sess.start_secure_wait(
            move || {
                let _ = read_tx.send(());
                InputDesktopState::Secure
            },
            Duration::from_millis(20),
        );
        match ctrl_rx.recv().await.unwrap() {
            OutboundControl::Text(t) => {
                assert_eq!(serde_json::from_str::<Value>(&t).unwrap(), json!({ "type": "secureScreen", "active": true }));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(read_rx.try_recv().is_err(), "the first look is a poll away");
        for n in 0..3 {
            tokio::time::timeout(Duration::from_secs(10), read_rx.recv())
                .await
                .unwrap_or_else(|_| panic!("poll {n} never came"));
        }
        assert!(sess.state.lock().unwrap().secure_wait.is_some(), "a secure screen keeps waiting");

        let _ = sess.close("client-stop");
        assert!(sess.state.lock().unwrap().secure_wait.is_none());
        tokio::time::sleep(Duration::from_millis(100)).await;
        while read_rx.try_recv().is_ok() {}
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(read_rx.try_recv().is_err(), "a closed session stops polling");
    }

    /// TS 3d73c58b6: the synced web sends the pinned rung only inside `auth`, so it must reach
    /// the session before the first capture or every connect opens at Balanced.
    #[test]
    fn the_rung_pinned_in_auth_is_applied_before_the_first_capture() {
        let sess = test_session(quiet_ws(), 0);
        let mut st = sess.state.lock().unwrap();
        apply_initial_quality(&mut st, Some(&json!({ "preset": "low" })));
        assert_eq!((st.preset, st.custom), (QualityPresetId::Low, None));

        apply_initial_quality(&mut st, Some(&json!({ "preset": "custom", "percent": 1e9, "fps": 1e9 })));
        assert_eq!(
            st.custom,
            Some(CustomQuality {
                percent: clamp_custom_quality_percent(Some(1e9), true),
                fps: clamp_custom_fps(Some(1e9)),
            }),
            "custom is re-clamped like the quality message",
        );
        assert_eq!(st.preset, QualityPresetId::Low, "custom leaves the rung under it alone");
    }

    #[test]
    fn an_absent_or_odd_auth_rung_changes_nothing() {
        let sess = test_session(quiet_ws(), 0);
        let mut st = sess.state.lock().unwrap();
        for q in [None, Some(json!("low")), Some(json!({ "preset": "ultra" })), Some(json!({ "preset": 3 })), Some(json!({}))] {
            apply_initial_quality(&mut st, q.as_ref());
            assert_eq!((st.preset, st.custom), (QualityPresetId::Balanced, None), "{q:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn socket_handle_concurrent_immediate_drain_and_rejected_sends_leave_zero_phantom_bytes() {
        let (ctrl_tx, _ctrl_rx) = mpsc::unbounded_channel();
        let (frame_tx, mut frame_rx) = mpsc::channel(2);
        let queued = Arc::new(AtomicUsize::new(0));
        let ws = RemoteDesktopSocketHandle {
            ctrl_tx,
            frame_tx,
            queued_bytes: queued.clone(),
            closed: Arc::new(AtomicBool::new(false)),
        };

        // Receiver drains each frame immediately on another worker thread to race try_send_binary.
        let q_rx = queued.clone();
        let receiver = tokio::spawn(async move {
            let mut count = 0usize;
            let mut bytes = 0usize;
            while let Some(frame) = frame_rx.recv().await {
                count += 1;
                bytes += frame.len();
                RemoteDesktopSocketHandle::note_dequeued(&q_rx, frame.len());
            }
            (count, bytes)
        });

        let mut accepted_count = 0usize;
        let mut accepted_bytes = 0usize;
        for i in 0..4_000usize {
            let len = 17 + (i % 1024);
            if ws.try_send_binary(vec![0u8; len]) {
                accepted_count += 1;
                accepted_bytes += len;
            }
            if i % 16 == 0 {
                tokio::task::yield_now().await;
            }
        }

        // Closed handle rejects sends without inflating queued_bytes.
        ws.close(1000, "done");
        assert!(!ws.try_send_binary(vec![1u8; 512]));
        drop(ws);

        let (recv_count, recv_bytes) = receiver.await.unwrap();
        assert_eq!(recv_count, accepted_count);
        assert_eq!(recv_bytes, accepted_bytes);
        assert!(accepted_count > 0);
        assert_eq!(
            queued.load(Ordering::SeqCst),
            0,
            "immediate concurrent drain must never leave phantom queued_bytes"
        );

        // Full channel (no receiver polling) rejects sends cleanly without altering queued_bytes.
        let (ctrl_tx2, _ctrl_rx2) = mpsc::unbounded_channel();
        let (frame_tx2, mut frame_rx2) = mpsc::channel(1);
        let queued2 = Arc::new(AtomicUsize::new(0));
        let ws2 = RemoteDesktopSocketHandle {
            ctrl_tx: ctrl_tx2,
            frame_tx: frame_tx2,
            queued_bytes: queued2.clone(),
            closed: Arc::new(AtomicBool::new(false)),
        };
        assert!(ws2.try_send_binary(vec![0u8; 128]));
        assert_eq!(ws2.queued_bytes(), 128);
        assert!(!ws2.try_send_binary(vec![0u8; 256]));
        assert_eq!(ws2.queued_bytes(), 128);
        let f = frame_rx2.try_recv().unwrap();
        RemoteDesktopSocketHandle::note_dequeued(&queued2, f.len());
        assert_eq!(ws2.queued_bytes(), 0);
    }

    #[tokio::test]
    async fn full_queue_of_small_frames_sustains_backpressure_past_250ms_and_recovers_after_drain() {
        let (ctrl_tx, _ctrl_rx) = mpsc::unbounded_channel();
        let (frame_tx, mut frame_rx) = mpsc::channel(MAX_QUEUED_VIDEO_FRAMES);
        let queued = Arc::new(AtomicUsize::new(0));
        let ws = RemoteDesktopSocketHandle {
            ctrl_tx,
            frame_tx,
            queued_bytes: queued.clone(),
            closed: Arc::new(AtomicBool::new(false)),
        };
        let sess = test_session(ws.clone(), 1_000);

        // Fill all 8 slots with tiny frames (total << 512 KiB).
        for i in 0..MAX_QUEUED_VIDEO_FRAMES {
            sess.handle_access_unit_at(vec![0u8; 64], i == 0, None, 1, 1_000);
        }
        assert_eq!(ws.queued_bytes(), MAX_QUEUED_VIDEO_FRAMES * 65);
        assert!(ws.queued_bytes() < BACKPRESSURE_THRESHOLD_BYTES);
        assert_eq!(ws.frame_tx.capacity(), 0);
        assert!(ws.effective_buffered_bytes() > BACKPRESSURE_THRESHOLD_BYTES);

        // First blocked delta at t=1000 starts the sustain timer without degrading yet.
        sess.handle_access_unit_at(vec![0u8; 64], false, None, 1, 1_000);
        {
            let st = sess.state.lock().unwrap();
            assert_eq!(st.backpressure_since, Some(1_000));
            assert!(st.dropping_until_key);
            assert!(st.adaptive.backpressure_events.is_empty());
        }

        // Skipped deltas at t=1100 and t=1249 must NOT reset backpressure_since while full.
        sess.handle_access_unit_at(vec![0u8; 64], false, None, 1, 1_100);
        sess.handle_access_unit_at(vec![0u8; 64], false, None, 1, 1_249);
        {
            let st = sess.state.lock().unwrap();
            assert_eq!(st.backpressure_since, Some(1_000));
            assert!(st.dropping_until_key);
            assert!(st.adaptive.backpressure_events.is_empty());
        }

        // At t=1250 (>= 250ms sustained saturation), congestion fires and records backpressure.
        sess.handle_access_unit_at(vec![0u8; 64], false, None, 1, 1_250);
        sess.handle_access_unit_at(vec![0u8; 64], false, None, 1, 1_300);
        sess.handle_access_unit_at(vec![0u8; 64], false, None, 1, 1_350);
        {
            let st = sess.state.lock().unwrap();
            assert_eq!(st.backpressure_since, Some(1_000));
            assert_eq!(st.adaptive.backpressure_events, vec![1_250, 1_300, 1_350]);
        }

        // Keyframe while still full keeps backpressure_since and records another event.
        sess.handle_access_unit_at(vec![0u8; 64], true, None, 1, 1_400);
        {
            let st = sess.state.lock().unwrap();
            assert_eq!(st.backpressure_since, Some(1_000));
            assert_eq!(st.adaptive.backpressure_events, vec![1_250, 1_300, 1_350, 1_400]);
        }

        // Drain the channel: effective pressure clears and the next keyframe resumes delivery.
        let mut drained = 0;
        while let Ok(frame) = frame_rx.try_recv() {
            RemoteDesktopSocketHandle::note_dequeued(&queued, frame.len());
            drained += 1;
        }
        assert_eq!(drained, MAX_QUEUED_VIDEO_FRAMES);
        assert_eq!(ws.queued_bytes(), 0);
        assert_eq!(ws.effective_buffered_bytes(), 0);

        sess.handle_access_unit_at(vec![9u8; 32], true, None, 1, 1_500);
        {
            let st = sess.state.lock().unwrap();
            assert_eq!(st.backpressure_since, None);
            assert!(!st.dropping_until_key);
            // After UPGRADE_QUIET_MS with no further backpressure, adaptive policy recovers scale.
            let recovered = st
                .adaptive
                .next_ratio_scale(0.6, 1_500 + super::super::quality::UPGRADE_QUIET_MS)
                .expect("quiet stretch after drain must restore ratio_scale");
            assert!((recovered - 1.0).abs() < 1e-6);
        }
        let resumed = frame_rx.try_recv().expect("keyframe after drain must be sent");
        assert_eq!(resumed[0], FRAME_VIDEO_KEY);
        assert_eq!(resumed.len(), 33);
        RemoteDesktopSocketHandle::note_dequeued(&queued, resumed.len());
        assert_eq!(ws.queued_bytes(), 0);
    }

    #[test]
    fn input_block_notices_deliver_initial_changes_and_stop_after_close() {
        use super::super::{
            win32_input::{
                block_test_lock, notice_for, publish_input_block, reset_input_block_for_tests,
                InputBlockReason,
            },
            win32_integrity::{ForegroundProcess, INTEGRITY_HIGH},
        };

        let _lock = block_test_lock();
        reset_input_block_for_tests();
        let elevated = ForegroundProcess {
            pid: 4242,
            exe: Some("wireguard.exe".into()),
            integrity: Some(INTEGRITY_HIGH),
        };
        // Pre-existing block before session attaches is sent immediately on attach.
        publish_input_block(notice_for(Some(InputBlockReason::ElevatedWindow), Some(&elevated)));

        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel();
        let (frame_tx, _frame_rx) = mpsc::channel(2);
        let ws = RemoteDesktopSocketHandle {
            ctrl_tx,
            frame_tx,
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            closed: Arc::new(AtomicBool::new(false)),
        };
        let sess = test_session(ws, 1_000);
        sess.attach_input_block_notices();

        let first = match ctrl_rx.try_recv().unwrap() {
            OutboundControl::Text(t) => serde_json::from_str::<Value>(&t).unwrap(),
            other => panic!("unexpected ctrl msg: {other:?}"),
        };
        assert_eq!(
            first,
            json!({ "type": "inputBlocked", "blocked": { "reason": "elevated-window", "app": "wireguard.exe" } })
        );

        // Clearing the block sends `blocked: null`.
        publish_input_block(None);
        let cleared = match ctrl_rx.try_recv().unwrap() {
            OutboundControl::Text(t) => serde_json::from_str::<Value>(&t).unwrap(),
            other => panic!("unexpected ctrl msg: {other:?}"),
        };
        assert_eq!(cleared, json!({ "type": "inputBlocked", "blocked": null }));

        // After close, further publishes do not reach this session.
        let _ = sess.close("client-stop");
        while ctrl_rx.try_recv().is_ok() {}
        publish_input_block(notice_for(Some(InputBlockReason::ElevatedWindow), Some(&elevated)));
        assert!(ctrl_rx.try_recv().is_err());
        reset_input_block_for_tests();
    }

    #[test]
    fn input_block_clear_between_register_and_initial_send_still_leaves_clear_last() {
        use super::super::{
            win32_input::{
                block_test_lock, current_input_block, notice_for, publish_input_block,
                reset_input_block_for_tests, InputBlockReason,
            },
            win32_integrity::{ForegroundProcess, INTEGRITY_HIGH},
        };

        let _lock = block_test_lock();
        reset_input_block_for_tests();
        let elevated = ForegroundProcess {
            pid: 4242,
            exe: Some("wireguard.exe".into()),
            integrity: Some(INTEGRITY_HIGH),
        };
        publish_input_block(notice_for(Some(InputBlockReason::ElevatedWindow), Some(&elevated)));

        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel();
        let (frame_tx, _frame_rx) = mpsc::channel(2);
        let ws = RemoteDesktopSocketHandle {
            ctrl_tx,
            frame_tx,
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            closed: Arc::new(AtomicBool::new(false)),
        };
        let sess = test_session(ws, 1_000);

        let clear_thread: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
        sess.attach_input_block_notices_with_hook(|| {
            // Fires after the subscriber is registered and `block_hub` is unlocked, but before
            // the initial blocked snapshot is sent: wait until the clearing thread has updated
            // hub state to `None` and is racing to deliver the clear to our subscriber.
            let handle = std::thread::spawn(|| {
                publish_input_block(None);
            });
            while current_input_block().is_some() {
                std::thread::yield_now();
            }
            *clear_thread.lock().unwrap() = Some(handle);
        });
        clear_thread
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .join()
            .unwrap();

        let mut frames = Vec::new();
        while let Ok(msg) = ctrl_rx.try_recv() {
            if let OutboundControl::Text(t) = msg {
                frames.push(serde_json::from_str::<Value>(&t).unwrap());
            }
        }
        assert_eq!(
            frames,
            vec![
                json!({ "type": "inputBlocked", "blocked": { "reason": "elevated-window", "app": "wireguard.exe" } }),
                json!({ "type": "inputBlocked", "blocked": null }),
            ]
        );
        assert_eq!(
            frames.last(),
            Some(&json!({ "type": "inputBlocked", "blocked": null }))
        );
        let _ = sess.close("done");
        reset_input_block_for_tests();
    }
}
