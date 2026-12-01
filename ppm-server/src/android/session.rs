//! Shared per-device Android viewing session, H.264 video pipeline, controller lease,
//! input bridge, and logcat fanout (`android-session.ts`, `android-video.ts`,
//! `android-input.ts`, `android-logcat.ts`, `android-protocol.ts`).
use super::{
    h2_grpc::{
        decode_image, decode_log_message, get_emulator_status, send_key, send_touch, set_clipboard,
        set_rotation, stream_logcat, stream_screenshot_rgb888, EmulatorChannel, GrpcStream,
        TouchPointInput,
    },
    registry::RunningEmulator,
};
use crate::media_h264::{self, avc1_codec_string, AccessUnitAssembler};
use chrono::{Datelike, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::{mpsc, Notify},
    task::JoinHandle,
};

pub const ANDROID_PROTOCOL_VERSION: u8 = 1;
pub const VIDEO_HEADER_BYTES: usize = 22;
pub const VIDEO_FLAG_KEYFRAME: u8 = 1 << 0;
pub const VIDEO_FLAG_CODEC_CONFIG: u8 = 1 << 1;

const MAX_TOUCH_POINTS: usize = 10;
const LEASE_EXPIRY_MS: i64 = 15_000;
const LEASE_SWEEP_MS: u64 = 2_500;
const LOGCAT_RING_SIZE: usize = 2_000;
const LOGCAT_FLUSH_MS: u64 = 120;
const STREAM_BOX: u32 = 1920;
const IDLE_AFTER_MS: u64 = 1_000;
const IDLE_FPS: u32 = 10;
pub const MAX_QUEUED_VIDEO_FRAMES: usize = 16;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidQuality {
    Low,
    Balanced,
    High,
}

impl AndroidQuality {
    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("low") => Self::Low,
            Some("high") => Self::High,
            _ => Self::Balanced,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Balanced => "balanced",
            Self::High => "high",
        }
    }

    pub fn preset(self) -> (u32, u32, &'static str) {
        match self {
            Self::Low => (720, 24, "1.5M"),
            Self::Balanced => (1280, 30, "4M"),
            Self::High => (1920, 30, "8M"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameGeometry {
    pub width: u32,
    pub height: u32,
    pub rotation: u16,
}

fn even_down(n: u32) -> u32 {
    let e = if n % 2 == 0 { n } else { n.saturating_sub(1) };
    e.max(2)
}

pub fn fit_long_edge(width: u32, height: u32, ceiling: u32) -> (u32, u32) {
    let long_edge = width.max(height);
    if long_edge <= ceiling || long_edge == 0 {
        return (even_down(width), even_down(height));
    }
    let scale = ceiling as f64 / long_edge as f64;
    let w = (width as f64 * scale).round() as u32;
    let h = (height as f64 * scale).round() as u32;
    (even_down(w), even_down(h))
}

pub fn encode_video_frame(
    keyframe: bool,
    codec_config: bool,
    session_gen: u16,
    geometry_gen: u16,
    sequence: u32,
    pts_ms: f64,
    payload: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(VIDEO_HEADER_BYTES + payload.len());
    out.push(ANDROID_PROTOCOL_VERSION);
    let flags = (if keyframe { VIDEO_FLAG_KEYFRAME } else { 0 })
        | (if codec_config { VIDEO_FLAG_CODEC_CONFIG } else { 0 });
    out.push(flags);
    out.extend_from_slice(&session_gen.to_le_bytes());
    out.extend_from_slice(&geometry_gen.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&pts_ms.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn is_injectable_ascii(text: &str) -> bool {
    text.chars().all(|c| {
        let code = c as u32;
        (32..127).contains(&code)
    })
}

pub async fn release_all_touches(ch: &EmulatorChannel) -> Result<(), String> {
    let touches: Vec<TouchPointInput> = (0..MAX_TOUCH_POINTS as i32)
        .map(|i| TouchPointInput {
            x: 0,
            y: 0,
            identifier: i,
            pressure: 0,
        })
        .collect();
    send_touch(ch, &touches, Duration::from_secs(2)).await
}

pub async fn send_text_auto(ch: &EmulatorChannel, text: &str) -> Result<(), String> {
    if is_injectable_ascii(text) {
        let bytes = text.as_bytes();
        for chunk in bytes.chunks(256) {
            let s = std::str::from_utf8(chunk).unwrap_or("");
            send_key(ch, 0, None, Some(s), Duration::from_secs(3)).await?;
        }
        Ok(())
    } else {
        set_clipboard(ch, text, Duration::from_secs(3)).await?;
        send_key(ch, 0, Some("Control"), None, Duration::from_secs(2)).await?;
        send_key(ch, 2, Some("v"), None, Duration::from_secs(2)).await?;
        send_key(ch, 1, Some("Control"), None, Duration::from_secs(2)).await
    }
}

fn hardware_key_name(key: &str) -> Option<&'static str> {
    Some(match key {
        "home" => "GoHome",
        "back" => "GoBack",
        "recent" => "AppSwitch",
        "power" => "Power",
        "volume-up" => "AudioVolumeUp",
        "volume-down" => "AudioVolumeDown",
        _ => return None,
    })
}

// -----------------------------------------------------------------------------
// Logcat parser + per-device ring
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct AndroidLogEntry {
    pub id: u64,
    pub timestamp: i64,
    pub pid: u32,
    pub tid: u32,
    pub level: &'static str,
    pub tag: String,
    pub message: String,
}

pub fn parse_logcat_line(line: &str, id: u64) -> Option<AndroidLogEntry> {
    if line.is_empty() {
        return None;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"^(\d{2})-(\d{2}) (\d{2}):(\d{2}):(\d{2})\.(\d{3})\s+(\d+)\s+(\d+)\s+([A-Z])\s+([^:]*?)\s*:\s?(.*)$",
        )
        .unwrap()
    });
    let now = Local::now();
    let Some(caps) = re.captures(line) else {
        return Some(AndroidLogEntry {
            id,
            timestamp: now.timestamp_millis(),
            pid: 0,
            tid: 0,
            level: "verbose",
            tag: String::new(),
            message: line.to_string(),
        });
    };
    let mo: u32 = caps[1].parse().unwrap_or(1);
    let day: u32 = caps[2].parse().unwrap_or(1);
    let hh: u32 = caps[3].parse().unwrap_or(0);
    let mm: u32 = caps[4].parse().unwrap_or(0);
    let ss: u32 = caps[5].parse().unwrap_or(0);
    let ms: u32 = caps[6].parse().unwrap_or(0);
    let pid: u32 = caps[7].parse().unwrap_or(0);
    let tid: u32 = caps[8].parse().unwrap_or(0);
    let level = match &caps[9] {
        "D" => "debug",
        "I" => "info",
        "W" => "warn",
        "E" => "error",
        "F" | "A" => "fatal",
        _ => "verbose",
    };
    let mut ts = NaiveDate::from_ymd_opt(now.year(), mo, day)
        .and_then(|d| NaiveTime::from_hms_milli_opt(hh, mm, ss, ms).map(|t| NaiveDateTime::new(d, t)))
        .and_then(|ndt| Local.from_local_datetime(&ndt).earliest())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| now.timestamp_millis());
    if ts - now.timestamp_millis() > 24 * 60 * 60 * 1000 {
        ts -= 365 * 24 * 60 * 60 * 1000;
    }
    Some(AndroidLogEntry {
        id,
        timestamp: ts,
        pid,
        tid,
        level,
        tag: caps[10].to_string(),
        message: caps[11].to_string(),
    })
}

// -----------------------------------------------------------------------------
// Outbound viewer channel
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum OutboundControl {
    Text(String),
    Close(u16, String),
}

#[derive(Clone)]
pub struct AndroidViewerHandle {
    pub id: String,
    pub ctrl_tx: mpsc::UnboundedSender<OutboundControl>,
    pub frame_tx: mpsc::Sender<Vec<u8>>,
    pub closed: Arc<AtomicBool>,
}

impl AndroidViewerHandle {
    pub fn send_json(&self, v: &Value) {
        let _ = self.ctrl_tx.send(OutboundControl::Text(v.to_string()));
    }

    pub fn send_binary(&self, bytes: Vec<u8>) -> bool {
        self.frame_tx.try_send(bytes).is_ok()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

struct ViewerRecord {
    handle: AndroidViewerHandle,
    last_seen: i64,
    sequence: u32,
    saw_keyframe: bool,
    visible: bool,
    logcat_subscribed: bool,
    logcat_batch: Vec<AndroidLogEntry>,
}

// -----------------------------------------------------------------------------
// Video pipeline (gRPC streamScreenshot -> ffmpeg rawvideo -> H.264 AUs)
// -----------------------------------------------------------------------------

fn pick_encoder(available: &[String]) -> String {
    for pref in ["h264_vaapi", "h264_qsv", "h264_nvenc", "h264_amf"] {
        if available.iter().any(|e| e == pref) {
            return pref.to_string();
        }
    }
    available
        .first()
        .cloned()
        .unwrap_or_else(|| "libx264".into())
}

fn build_video_encoder_args(
    encoder: &str,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: &str,
    out_w: u32,
    out_h: u32,
) -> Vec<String> {
    let mut args = Vec::new();
    let scale = if out_w != width || out_h != height {
        format!("scale={out_w}:{out_h},")
    } else {
        String::new()
    };
    let gop = (fps / 2).max(1).to_string();
    let mut input = vec![
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "rgb24".into(),
        "-s".into(),
        format!("{width}x{height}"),
        "-framerate".into(),
        fps.to_string(),
        "-use_wallclock_as_timestamps".into(),
        "1".into(),
        "-i".into(),
        "pipe:0".into(),
    ];
    match encoder {
        "h264_vaapi" => {
            let dev = media_h264::vaapi_render_node()
                .unwrap_or_else(|| "/dev/dri/renderD128".into());
            args.extend(["-vaapi_device".into(), dev]);
            args.append(&mut input);
            args.extend([
                "-vf".into(),
                format!("{scale}format=nv12,hwupload"),
                "-c:v".into(),
                "h264_vaapi".into(),
                "-b:v".into(),
                bitrate.into(),
                "-g".into(),
                gop,
                "-f".into(),
                "h264".into(),
                "pipe:1".into(),
            ]);
        }
        "h264_qsv" => {
            args.append(&mut input);
            args.extend([
                "-vf".into(),
                format!("{scale}format=nv12"),
                "-c:v".into(),
                "h264_qsv".into(),
                "-b:v".into(),
                bitrate.into(),
                "-low_power".into(),
                "1".into(),
                "-g".into(),
                gop,
                "-f".into(),
                "h264".into(),
                "pipe:1".into(),
            ]);
        }
        "h264_nvenc" => {
            args.append(&mut input);
            args.extend([
                "-vf".into(),
                format!("{scale}format=yuv420p"),
                "-c:v".into(),
                "h264_nvenc".into(),
                "-b:v".into(),
                bitrate.into(),
                "-preset".into(),
                "p1".into(),
                "-tune".into(),
                "ll".into(),
                "-g".into(),
                gop,
                "-f".into(),
                "h264".into(),
                "pipe:1".into(),
            ]);
        }
        other => {
            args.append(&mut input);
            args.extend([
                "-vf".into(),
                format!("{scale}format=yuv420p"),
                "-c:v".into(),
                other.into(),
                "-b:v".into(),
                bitrate.into(),
                "-preset".into(),
                "veryfast".into(),
                "-tune".into(),
                "zerolatency".into(),
                "-g".into(),
                gop,
                "-f".into(),
                "h264".into(),
                "pipe:1".into(),
            ]);
        }
    }
    args
}

struct RunningEncoder {
    frame_tx: mpsc::Sender<Vec<u8>>,
    stop_flag: Arc<AtomicBool>,
    child_kill: Arc<Notify>,
    out_task: JoinHandle<()>,
    in_task: JoinHandle<()>,
}

impl RunningEncoder {
    fn spawn(
        ffmpeg: &str,
        args: &[String],
        session: Arc<DeviceSession>,
        started_at: Instant,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(ffmpeg);
        cmd.arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-nostdin")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child: Child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn ffmpeg encoder: {e}"))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "ffmpeg stdin unavailable".to_string())?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ffmpeg stdout unavailable".to_string())?;
        let stderr = child.stderr.take();

        let stop_flag = Arc::new(AtomicBool::new(false));
        let child_kill = Arc::new(Notify::new());
        // Bounded 2-frame channel: drops unstarted frames under backpressure, never partial frames.
        let (frame_tx, mut frame_rx) = mpsc::channel::<Vec<u8>>(2);

        let sf_in = stop_flag.clone();
        let in_task = tokio::spawn(async move {
            while let Some(frame) = frame_rx.recv().await {
                if sf_in.load(Ordering::SeqCst) {
                    break;
                }
                if stdin.write_all(&frame).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
            drop(stdin);
        });

        let sf_out = stop_flag.clone();
        let sess_out = session.clone();
        let out_task = tokio::spawn(async move {
            let mut assembler = AccessUnitAssembler::default();
            let mut buf = [0u8; 64 * 1024];
            loop {
                match stdout.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if sf_out.load(Ordering::SeqCst) {
                            break;
                        }
                        for au in assembler.push(&buf[..n]) {
                            let codec = if au.is_key {
                                assembler.cached_sps().and_then(avc1_codec_string)
                            } else {
                                None
                            };
                            let pts_ms = started_at.elapsed().as_secs_f64() * 1000.0;
                            sess_out.on_access_unit(au.bytes, au.is_key, codec, pts_ms);
                        }
                    }
                }
            }
        });

        let sf_err = stop_flag.clone();
        let sess_err = session.clone();
        tokio::spawn(async move {
            if let Some(err) = stderr {
                let mut reader = tokio::io::BufReader::new(err);
                let mut buf = Vec::new();
                let mut last_line = String::new();
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if buf.len() > 2048 {
                                buf.truncate(2048);
                            }
                            let line = String::from_utf8_lossy(&buf).trim().to_string();
                            if !line.is_empty() {
                                last_line = line;
                            }
                        }
                    }
                }
                if !last_line.is_empty() && !sf_err.load(Ordering::SeqCst) {
                    sess_err.broadcast_error(&format!("encoder: {last_line}"));
                }
            }
        });

        let kill_wait = child_kill.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = kill_wait.notified() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                _ = child.wait() => {}
            }
        });

        Ok(Self {
            frame_tx,
            stop_flag,
            child_kill,
            out_task,
            in_task,
        })
    }

    fn feed(&self, frame: Vec<u8>) {
        if !self.stop_flag.load(Ordering::SeqCst) {
            let _ = self.frame_tx.try_send(frame);
        }
    }

    fn stop(self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.child_kill.notify_waiters();
        self.in_task.abort();
        self.out_task.abort();
    }
}

// -----------------------------------------------------------------------------
// DeviceSession
// -----------------------------------------------------------------------------

struct SessionInner {
    viewers: HashMap<String, ViewerRecord>,
    controller_id: Option<String>,
    session_gen: u16,
    geometry_gen: u16,
    geometry: FrameGeometry,
    source_geom: Option<FrameGeometry>,
    quality: AndroidQuality,
    codec: Option<String>,
    paused: bool,
    last_frame: Option<Vec<u8>>,
    last_change_at: Instant,
    encoder: Option<RunningEncoder>,
    logcat_ring: VecDeque<AndroidLogEntry>,
    logcat_next_id: u64,
    logcat_task: Option<JoinHandle<()>>,
    closed: bool,
}

pub struct DeviceSession {
    pub device_id: String,
    pub emulator: RunningEmulator,
    pub channel: Arc<EmulatorChannel>,
    pub video_channel: Arc<EmulatorChannel>,
    pub ffmpeg_bin: String,
    pub encoder_name: String,
    pub device_width: u32,
    pub device_height: u32,
    started_at: Instant,
    inner: Mutex<SessionInner>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl DeviceSession {
    fn geometry_json_locked(s: &SessionInner, device_w: u32, device_h: u32) -> Value {
        json!({
            "width": s.geometry.width,
            "height": s.geometry.height,
            "deviceWidth": device_w,
            "deviceHeight": device_h,
            "rotation": s.geometry.rotation,
            "generation": s.geometry_gen,
        })
    }

    fn broadcast_error(&self, message: &str) {
        let handles: Vec<AndroidViewerHandle> = {
            let g = self.inner.lock().unwrap();
            g.viewers.values().map(|v| v.handle.clone()).collect()
        };
        let msg = json!({"type": "error", "message": message});
        for h in handles {
            h.send_json(&msg);
        }
    }

    fn on_access_unit(&self, bytes: Vec<u8>, is_key: bool, new_codec: Option<String>, pts_ms: f64) {
        let mut codec_broadcast: Option<(String, Vec<AndroidViewerHandle>)> = None;
        let mut to_send: Vec<(AndroidViewerHandle, Vec<u8>)> = Vec::new();
        {
            let mut g = self.inner.lock().unwrap();
            if g.closed {
                return;
            }
            if is_key {
                if let Some(c) = new_codec {
                    if g.codec.as_deref() != Some(c.as_str()) {
                        g.codec = Some(c.clone());
                        codec_broadcast = Some((
                            c,
                            g.viewers.values().map(|v| v.handle.clone()).collect(),
                        ));
                    }
                }
            }
            let sgen = g.session_gen;
            let ggen = g.geometry_gen;
            for v in g.viewers.values_mut() {
                if !v.visible {
                    continue;
                }
                if is_key {
                    v.saw_keyframe = true;
                } else if !v.saw_keyframe {
                    continue;
                }
                let seq = v.sequence;
                v.sequence = v.sequence.wrapping_add(1);
                let frame = encode_video_frame(is_key, false, sgen, ggen, seq, pts_ms, &bytes);
                to_send.push((v.handle.clone(), frame));
            }
        }
        if let Some((codec, viewers)) = codec_broadcast {
            let msg = json!({"type": "codec", "codec": codec});
            for h in viewers {
                h.send_json(&msg);
            }
        }
        for (h, frame) in to_send {
            let _ = h.send_binary(frame);
        }
    }

    fn respawn_encoder_locked(
        self: &Arc<Self>,
        g: &mut SessionInner,
        src: FrameGeometry,
    ) -> FrameGeometry {
        let (max_h, fps, bitrate) = g.quality.preset();
        let (out_w, out_h) = fit_long_edge(src.width, src.height, max_h);
        if let Some(prev) = g.encoder.take() {
            prev.stop();
        }
        let args = build_video_encoder_args(
            &self.encoder_name,
            src.width,
            src.height,
            fps,
            bitrate,
            out_w,
            out_h,
        );
        if let Ok(enc) = RunningEncoder::spawn(&self.ffmpeg_bin, &args, self.clone(), self.started_at) {
            g.encoder = Some(enc);
        }
        FrameGeometry {
            width: out_w,
            height: out_h,
            rotation: src.rotation,
        }
    }

    fn on_source_frame(self: &Arc<Self>, raw: Vec<u8>, width: u32, height: u32, rotation: u16) {
        let expected = (width as usize).saturating_mul(height as usize).saturating_mul(3);
        if width == 0 || height == 0 || raw.len() != expected {
            return;
        }
        let geom_broadcast: Option<(Value, Vec<AndroidViewerHandle>)> = {
            let mut g = self.inner.lock().unwrap();
            if g.closed || g.paused {
                return;
            }
            let src = FrameGeometry {
                width,
                height,
                rotation,
            };
            let changed = g.source_geom != Some(src);
            let mut bcast = None;
            if changed {
                let had_prev = g.source_geom.is_some();
                g.source_geom = Some(src);
                g.geometry = self.respawn_encoder_locked(&mut g, src);
                if had_prev {
                    g.geometry_gen = g.geometry_gen.wrapping_add(1);
                    g.codec = None;
                    for v in g.viewers.values_mut() {
                        v.saw_keyframe = false;
                    }
                    bcast = Some((
                        json!({
                            "type": "geometry",
                            "geometry": Self::geometry_json_locked(&g, self.device_width, self.device_height),
                        }),
                        g.viewers.values().map(|v| v.handle.clone()).collect(),
                    ));
                }
            }
            g.last_change_at = Instant::now();
            g.last_frame = Some(raw.clone());
            if let Some(ref enc) = g.encoder {
                enc.feed(raw);
            }
            bcast
        };
        if let Some((msg, viewers)) = geom_broadcast {
            for h in viewers {
                h.send_json(&msg);
            }
        }
    }

    fn ensure_logcat_running(self: &Arc<Self>, g: &mut SessionInner) {
        if g.logcat_task.is_some() || g.closed {
            return;
        }
        let Ok(mut stream) = stream_logcat(&self.channel) else {
            return;
        };
        let me = self.clone();
        g.logcat_task = Some(tokio::spawn(async move {
            while let Some(item) = stream.next().await {
                match item {
                    Ok(raw) => {
                        let contents = decode_log_message(&raw);
                        if contents.is_empty() {
                            continue;
                        }
                        let mut g = me.inner.lock().unwrap();
                        if g.closed {
                            break;
                        }
                        let mut entries = Vec::new();
                        for line in contents.split('\n') {
                            let clean = line.strip_suffix('\r').unwrap_or(line);
                            let id = g.logcat_next_id;
                            if let Some(entry) = parse_logcat_line(clean, id) {
                                g.logcat_next_id += 1;
                                entries.push(entry);
                            }
                        }
                        if entries.is_empty() {
                            continue;
                        }
                        for e in &entries {
                            g.logcat_ring.push_back(e.clone());
                            while g.logcat_ring.len() > LOGCAT_RING_SIZE {
                                g.logcat_ring.pop_front();
                            }
                        }
                        for v in g.viewers.values_mut() {
                            if v.logcat_subscribed {
                                v.logcat_batch.extend(entries.iter().cloned());
                                if v.logcat_batch.len() > LOGCAT_RING_SIZE {
                                    let drop_n = v.logcat_batch.len() - LOGCAT_RING_SIZE;
                                    v.logcat_batch.drain(..drop_n);
                                }
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            stream.cancel();
        }));
    }

    fn maybe_stop_logcat_locked(g: &mut SessionInner) {
        let any = g.viewers.values().any(|v| v.logcat_subscribed);
        if !any {
            if let Some(t) = g.logcat_task.take() {
                t.abort();
            }
        }
    }

    fn flush_logcat_batches(&self) {
        let sends: Vec<(AndroidViewerHandle, Vec<AndroidLogEntry>)> = {
            let mut g = self.inner.lock().unwrap();
            if g.closed {
                return;
            }
            let mut out = Vec::new();
            for v in g.viewers.values_mut() {
                if v.logcat_subscribed && !v.logcat_batch.is_empty() {
                    let batch = std::mem::take(&mut v.logcat_batch);
                    out.push((v.handle.clone(), batch));
                }
            }
            out
        };
        for (h, entries) in sends {
            h.send_json(&json!({"type": "log", "entries": entries}));
        }
    }

    fn sweep_lease(self: &Arc<Self>) {
        let (expired_ctrl, next_ctrl) = {
            let mut g = self.inner.lock().unwrap();
            if g.closed {
                return;
            }
            let now = now_ms();
            let Some(cid) = g.controller_id.clone() else {
                return;
            };
            let is_expired = g
                .viewers
                .get(&cid)
                .is_some_and(|v| now - v.last_seen > LEASE_EXPIRY_MS);
            if !is_expired {
                return;
            }
            let old = g.viewers.get(&cid).map(|v| v.handle.clone());
            g.controller_id = None;
            g.session_gen = g.session_gen.wrapping_add(1);
            let next = g
                .viewers
                .values()
                .filter(|v| v.handle.id != cid && now - v.last_seen <= LEASE_EXPIRY_MS)
                .max_by_key(|v| v.last_seen)
                .map(|v| (v.handle.id.clone(), v.handle.clone()));
            if let Some((ref nid, _)) = next {
                g.controller_id = Some(nid.clone());
            }
            (old, next.map(|(_, h)| h))
        };
        let ch = self.channel.clone();
        tokio::spawn(async move {
            let _ = release_all_touches(&ch).await;
        });
        if let Some(old) = expired_ctrl {
            old.send_json(&json!({"type": "controller", "controller": false, "reason": "lease expired"}));
        }
        if let Some(next) = next_ctrl {
            next.send_json(&json!({"type": "controller", "controller": true, "reason": "the previous controller went away"}));
        }
    }

    pub async fn handle_message(self: &Arc<Self>, viewer_id: &str, text: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let Some(mtype) = msg.get("type").and_then(Value::as_str) else {
            return;
        };

        let viewer_handle = {
            let mut g = self.inner.lock().unwrap();
            let Some(v) = g.viewers.get_mut(viewer_id) else {
                return;
            };
            v.last_seen = now_ms();
            v.handle.clone()
        };

        match mtype {
            "heartbeat" => {
                viewer_handle.send_json(&json!({"type": "heartbeat"}));
                return;
            }
            "visibility" => {
                let visible = msg["visible"].as_bool().unwrap_or(true);
                let mut g = self.inner.lock().unwrap();
                if let Some(v) = g.viewers.get_mut(viewer_id) {
                    v.visible = visible;
                    if visible {
                        v.saw_keyframe = false;
                    }
                }
                g.paused = !g.viewers.values().any(|v| v.visible);
                return;
            }
            "take-control" => {
                let prev = {
                    let mut g = self.inner.lock().unwrap();
                    if g.controller_id.as_deref() == Some(viewer_id) {
                        return;
                    }
                    let prev = g
                        .controller_id
                        .as_ref()
                        .and_then(|id| g.viewers.get(id))
                        .map(|v| v.handle.clone());
                    g.controller_id = Some(viewer_id.to_string());
                    g.session_gen = g.session_gen.wrapping_add(1);
                    prev
                };
                let ch = self.channel.clone();
                tokio::spawn(async move {
                    let _ = release_all_touches(&ch).await;
                });
                if let Some(p) = prev {
                    p.send_json(&json!({"type": "controller", "controller": false, "reason": "another viewer took control"}));
                }
                viewer_handle.send_json(&json!({"type": "controller", "controller": true}));
                return;
            }
            "logcat" => {
                let sub = msg["subscribe"].as_bool().unwrap_or(false);
                let backlog: Option<Vec<AndroidLogEntry>> = {
                    let mut g = self.inner.lock().unwrap();
                    if sub {
                        let ring: Vec<AndroidLogEntry> = g.logcat_ring.iter().cloned().collect();
                        if let Some(v) = g.viewers.get_mut(viewer_id) {
                            v.logcat_subscribed = true;
                        }
                        self.ensure_logcat_running(&mut g);
                        (!ring.is_empty()).then_some(ring)
                    } else {
                        if let Some(v) = g.viewers.get_mut(viewer_id) {
                            v.logcat_subscribed = false;
                            v.logcat_batch.clear();
                        }
                        Self::maybe_stop_logcat_locked(&mut g);
                        None
                    }
                };
                if let Some(entries) = backlog {
                    viewer_handle.send_json(&json!({"type": "log", "entries": entries}));
                }
                return;
            }
            "quality" => {
                let is_ctrl = self.inner.lock().unwrap().controller_id.as_deref() == Some(viewer_id);
                if !is_ctrl {
                    return;
                }
                let q = AndroidQuality::parse(msg["quality"].as_str());
                let broadcasts: Option<(Value, Value, Vec<AndroidViewerHandle>)> = {
                    let mut g = self.inner.lock().unwrap();
                    if g.quality == q {
                        None
                    } else {
                        g.quality = q;
                        g.codec = None;
                        if let Some(src) = g.source_geom {
                            g.geometry = self.respawn_encoder_locked(&mut g, src);
                            g.geometry_gen = g.geometry_gen.wrapping_add(1);
                        }
                        for v in g.viewers.values_mut() {
                            v.saw_keyframe = false;
                        }
                        let viewers: Vec<AndroidViewerHandle> =
                            g.viewers.values().map(|v| v.handle.clone()).collect();
                        let geom = json!({
                            "type": "geometry",
                            "geometry": Self::geometry_json_locked(&g, self.device_width, self.device_height),
                        });
                        let qual = json!({"type": "quality", "quality": q.as_str()});
                        Some((geom, qual, viewers))
                    }
                };
                if let Some((geom, qual, viewers)) = broadcasts {
                    for h in &viewers {
                        h.send_json(&geom);
                        h.send_json(&qual);
                    }
                }
                return;
            }
            "input-reset" => {
                let is_ctrl = self.inner.lock().unwrap().controller_id.as_deref() == Some(viewer_id);
                if !is_ctrl {
                    return;
                }
                if let Err(e) = release_all_touches(&self.channel).await {
                    viewer_handle.send_json(&json!({"type": "error", "message": e}));
                }
                return;
            }
            _ => {}
        }

        // Everything below requires the controller lease.
        let (is_ctrl, current_geom_gen) = {
            let g = self.inner.lock().unwrap();
            (
                g.controller_id.as_deref() == Some(viewer_id),
                g.geometry_gen,
            )
        };
        if !is_ctrl {
            viewer_handle.send_json(&json!({
                "type": "controller",
                "controller": false,
                "reason": "another viewer holds control",
            }));
            return;
        }

        let res: Result<(), String> = match mtype {
            "touch" => {
                if msg["geometryGeneration"].as_u64() != Some(current_geom_gen as u64) {
                    return;
                }
                let mut touches = Vec::new();
                if let Some(arr) = msg["touches"].as_array() {
                    for t in arr.iter().take(MAX_TOUCH_POINTS) {
                        let x = t["x"].as_f64().unwrap_or(0.0).round() as i32;
                        let y = t["y"].as_f64().unwrap_or(0.0).round() as i32;
                        let id = t["id"].as_f64().unwrap_or(0.0).round().max(0.0) as i32;
                        let p_raw = t["pressure"].as_f64().unwrap_or(0.0);
                        let pressure = if p_raw > 0.0 {
                            (p_raw.round() as i32).max(1)
                        } else {
                            0
                        };
                        touches.push(TouchPointInput {
                            x,
                            y,
                            identifier: id,
                            pressure,
                        });
                    }
                }
                send_touch(&self.channel, &touches, Duration::from_secs(2)).await
            }
            "key" => {
                if msg["geometryGeneration"].as_u64() != Some(current_geom_gen as u64) {
                    return;
                }
                let Some(key) = msg["key"].as_str() else {
                    return;
                };
                let et = match msg["action"].as_str() {
                    Some("down") => 0,
                    Some("up") => 1,
                    _ => 2,
                };
                send_key(&self.channel, et, Some(key), None, Duration::from_secs(2)).await
            }
            "text" | "paste" => {
                let Some(t) = msg["text"].as_str() else {
                    return;
                };
                send_text_auto(&self.channel, t).await
            }
            "hardware" => {
                let Some(hw) = msg["key"].as_str().and_then(hardware_key_name) else {
                    return;
                };
                send_key(&self.channel, 2, Some(hw), None, Duration::from_secs(2)).await
            }
            "rotate" => {
                let deg = match msg["rotation"].as_u64() {
                    Some(0) => 0,
                    Some(90) => 90,
                    Some(180) => 180,
                    Some(270) => 270,
                    _ => return,
                };
                set_rotation(&self.channel, deg, Duration::from_secs(3)).await
            }
            _ => Ok(()),
        };
        if let Err(e) = res {
            viewer_handle.send_json(&json!({"type": "error", "message": e}));
        }
    }

    pub async fn close(&self) {
        let (enc, logcat_t, tasks) = {
            let mut g = self.inner.lock().unwrap();
            if g.closed {
                return;
            }
            g.closed = true;
            (
                g.encoder.take(),
                g.logcat_task.take(),
                self.tasks.lock().unwrap().drain(..).collect::<Vec<_>>(),
            )
        };
        if let Some(t) = logcat_t {
            t.abort();
        }
        for t in tasks {
            t.abort();
        }
        if let Some(e) = enc {
            e.stop();
        }
        let _ = release_all_touches(&self.channel).await;
        self.video_channel.close();
        self.channel.close();
    }
}

// -----------------------------------------------------------------------------
// AndroidSessionHub
// -----------------------------------------------------------------------------

#[derive(Default)]
pub struct AndroidSessionHub {
    sessions: Mutex<HashMap<String, Arc<DeviceSession>>>,
    open_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl AndroidSessionHub {
    fn lock_for(&self, device_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut g = self.open_locks.lock().unwrap();
        g.entry(device_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub async fn attach(
        self: &Arc<Self>,
        handle: AndroidViewerHandle,
        device_id: &str,
        emulator: RunningEmulator,
        quality: AndroidQuality,
    ) -> Result<Arc<DeviceSession>, String> {
        let session = {
            let lock = self.lock_for(device_id);
            let _guard = lock.lock().await;
            let existing = self.sessions.lock().unwrap().get(device_id).cloned();
            if let Some(existing) = existing {
                existing
            } else {
                let opened = open_device_session(device_id, emulator, quality).await?;
                self.sessions
                    .lock()
                    .unwrap()
                    .insert(device_id.to_string(), opened.clone());
                opened
            }
        };

        if handle.is_closed() {
            self.maybe_close_empty(device_id, &session).await;
            return Ok(session);
        }

        let ready_msg = {
            let mut g = session.inner.lock().unwrap();
            if g.controller_id.is_none() {
                g.controller_id = Some(handle.id.clone());
            }
            let is_ctrl = g.controller_id.as_deref() == Some(handle.id.as_str());
            g.viewers.insert(
                handle.id.clone(),
                ViewerRecord {
                    handle: handle.clone(),
                    last_seen: now_ms(),
                    sequence: 0,
                    saw_keyframe: false,
                    visible: true,
                    logcat_subscribed: false,
                    logcat_batch: Vec::new(),
                },
            );
            g.paused = false;
            json!({
                "type": "ready",
                "sessionId": handle.id,
                "sessionGeneration": g.session_gen,
                "geometry": DeviceSession::geometry_json_locked(&g, session.device_width, session.device_height),
                "controller": is_ctrl,
                "codec": g.codec,
                "encoder": session.encoder_name,
            })
        };
        handle.send_json(&ready_msg);
        Ok(session)
    }

    pub async fn detach(&self, session: &Arc<DeviceSession>, viewer_id: &str) {
        let (should_close, next_ctrl, was_ctrl) = {
            let mut g = session.inner.lock().unwrap();
            g.viewers.remove(viewer_id);
            DeviceSession::maybe_stop_logcat_locked(&mut g);
            let was_ctrl = g.controller_id.as_deref() == Some(viewer_id);
            let mut next_ctrl = None;
            if was_ctrl {
                g.controller_id = None;
                g.session_gen = g.session_gen.wrapping_add(1);
                let next_pair = g
                    .viewers
                    .values()
                    .max_by_key(|v| v.last_seen)
                    .map(|v| (v.handle.id.clone(), v.handle.clone()));
                if let Some((nid, nhandle)) = next_pair {
                    g.controller_id = Some(nid);
                    next_ctrl = Some(nhandle);
                }
            }
            g.paused = !g.viewers.values().any(|v| v.visible);
            (g.viewers.is_empty(), next_ctrl, was_ctrl)
        };
        if was_ctrl && !should_close {
            let ch = session.channel.clone();
            tokio::spawn(async move {
                let _ = release_all_touches(&ch).await;
            });
        }
        if let Some(next) = next_ctrl {
            next.send_json(&json!({"type": "controller", "controller": true, "reason": "the previous controller left"}));
        }
        if should_close {
            self.maybe_close_empty(&session.device_id, session).await;
        }
    }

    async fn maybe_close_empty(&self, device_id: &str, session: &Arc<DeviceSession>) {
        let remove = {
            let g = session.inner.lock().unwrap();
            g.viewers.is_empty()
        };
        if remove {
            let removed = {
                let mut map = self.sessions.lock().unwrap();
                if map
                    .get(device_id)
                    .is_some_and(|cur| Arc::ptr_eq(cur, session))
                {
                    map.remove(device_id)
                } else {
                    None
                }
            };
            if let Some(s) = removed {
                s.close().await;
            }
        }
    }
}

async fn open_device_session(
    device_id: &str,
    emulator: RunningEmulator,
    quality: AndroidQuality,
) -> Result<Arc<DeviceSession>, String> {
    let caps = media_h264::get_ffmpeg_capabilities().await;
    let ffmpeg_bin = caps
        .ffmpeg
        .ok_or_else(|| "ffmpeg is not installed on this host".to_string())?;
    let encoders = media_h264::working_encoders().await;
    let encoder_name = pick_encoder(&encoders);

    let channel = EmulatorChannel::connect(emulator.grpc_port, emulator.grpc_token.clone()).await?;
    let status = match get_emulator_status(&channel, Duration::from_secs(5)).await {
        Ok(s) => s,
        Err(e) => {
            channel.close();
            return Err(e);
        }
    };
    let video_channel = match EmulatorChannel::connect(emulator.grpc_port, emulator.grpc_token.clone()).await {
        Ok(v) => v,
        Err(e) => {
            channel.close();
            return Err(e);
        }
    };
    let mut screenshot_stream: GrpcStream =
        match stream_screenshot_rgb888(&video_channel, STREAM_BOX, STREAM_BOX) {
            Ok(s) => s,
            Err(e) => {
                video_channel.close();
                channel.close();
                return Err(e);
            }
        };

    // Wait up to 10s for the first real frame to discover geometry.
    let first_img = match tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(item) = screenshot_stream.next().await {
            match item {
                Ok(raw) => {
                    let img = decode_image(&raw);
                    let expected = (img.width as usize)
                        .saturating_mul(img.height as usize)
                        .saturating_mul(3);
                    if img.width > 0 && img.height > 0 && img.data.len() == expected {
                        return Ok(img);
                    }
                }
                Err(e) => return Err(format!("frame stream failed: {e}")),
            }
        }
        Err("emulator closed screenshot stream before first frame".into())
    })
    .await
    {
        Ok(Ok(img)) => img,
        Ok(Err(e)) => {
            screenshot_stream.cancel();
            video_channel.close();
            channel.close();
            return Err(e);
        }
        Err(_) => {
            screenshot_stream.cancel();
            video_channel.close();
            channel.close();
            return Err("no frame from the emulator within 10s".into());
        }
    };

    let (max_h, _, _) = quality.preset();
    let (out_w, out_h) = fit_long_edge(first_img.width, first_img.height, max_h);
    let initial_geom = FrameGeometry {
        width: out_w,
        height: out_h,
        rotation: first_img.rotation,
    };

    let session = Arc::new(DeviceSession {
        device_id: device_id.to_string(),
        emulator,
        channel,
        video_channel,
        ffmpeg_bin,
        encoder_name,
        device_width: status.display_width.unwrap_or(initial_geom.width),
        device_height: status.display_height.unwrap_or(initial_geom.height),
        started_at: Instant::now(),
        inner: Mutex::new(SessionInner {
            viewers: HashMap::new(),
            controller_id: None,
            session_gen: 1,
            geometry_gen: 1,
            geometry: initial_geom,
            source_geom: None,
            quality,
            codec: None,
            paused: false,
            last_frame: None,
            last_change_at: Instant::now(),
            encoder: None,
            logcat_ring: VecDeque::new(),
            logcat_next_id: 1,
            logcat_task: None,
            closed: false,
        }),
        tasks: Mutex::new(Vec::new()),
    });

    // Feed first frame to spawn encoder with initial source geometry.
    session.on_source_frame(
        first_img.data,
        first_img.width,
        first_img.height,
        first_img.rotation,
    );

    // Screenshot reader loop
    let s_stream = session.clone();
    let stream_task = tokio::spawn(async move {
        while let Some(item) = screenshot_stream.next().await {
            match item {
                Ok(raw) => {
                    let img = decode_image(&raw);
                    s_stream.on_source_frame(img.data, img.width, img.height, img.rotation);
                }
                Err(e) => {
                    s_stream.broadcast_error(&format!("frame stream failed: {e}"));
                    break;
                }
            }
        }
        screenshot_stream.cancel();
    });

    // Pacer loop (keeps motionless screens generating periodic keyframes)
    let s_pace = session.clone();
    let pacer_task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(1000 / IDLE_FPS as u64));
        loop {
            tick.tick().await;
            let frame_opt = {
                let g = s_pace.inner.lock().unwrap();
                if g.closed {
                    break;
                }
                if g.paused || g.last_change_at.elapsed() < Duration::from_millis(IDLE_AFTER_MS) {
                    None
                } else {
                    g.last_frame.clone()
                }
            };
            if let Some(frame) = frame_opt {
                let g = s_pace.inner.lock().unwrap();
                if let Some(ref enc) = g.encoder {
                    enc.feed(frame);
                }
            }
        }
    });

    // Lease sweep + logcat flush loop
    let s_lease = session.clone();
    let lease_task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(LEASE_SWEEP_MS));
        loop {
            tick.tick().await;
            if s_lease.inner.lock().unwrap().closed {
                break;
            }
            s_lease.sweep_lease();
        }
    });

    let s_log = session.clone();
    let log_task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(LOGCAT_FLUSH_MS));
        loop {
            tick.tick().await;
            if s_log.inner.lock().unwrap().closed {
                break;
            }
            s_log.flush_logcat_batches();
        }
    });

    session
        .tasks
        .lock()
        .unwrap()
        .extend([stream_task, pacer_task, lease_task, log_task]);

    Ok(session)
}
