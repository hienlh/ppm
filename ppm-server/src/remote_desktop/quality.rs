//! Remote desktop quality ladder, custom bitrate maths (ported from RustDesk's `codec.rs` /
//! `video_qos.rs`), adaptive congestion policy, ffmpeg capture argv builder, and capture error
//! explanations (`remote-desktop-quality.ts`, `remote-desktop-custom-quality.ts`,
//! `remote-desktop-capture-input.ts`, `remote-desktop-encoder-args.ts`,
//! `remote-desktop-capture-error.ts`).
use crate::media_h264;
use serde::Serialize;

pub const DEFAULT_FPS: u32 = 30;

pub const CUSTOM_QUALITY_MIN_PERCENT: u32 = 10;
pub const CUSTOM_QUALITY_DEFAULT_PERCENT: u32 = 50;
pub const CUSTOM_QUALITY_MAX_PERCENT: u32 = 100;
pub const CUSTOM_QUALITY_MAX_MORE_PERCENT: u32 = 2000;

pub const CUSTOM_FPS_MIN: u32 = 5;
pub const CUSTOM_FPS_DEFAULT: u32 = 30;
pub const CUSTOM_FPS_MAX: u32 = 120;

const BR_MIN: f64 = 0.2;
const BR_MAX: f64 = 40.0;

pub const DEGRADE_EVENT_THRESHOLD: usize = 3;
pub const DEGRADE_WINDOW_MS: u64 = 5_000;
pub const UPGRADE_QUIET_MS: u64 = 20_000;
pub const CHANGE_COOLDOWN_MS: u64 = 10_000;
pub const CONGESTION_STEP: f64 = 0.6;
pub const CONGESTION_MIN_SCALE: f64 = 0.2;

pub const BACKPRESSURE_THRESHOLD_BYTES: usize = 512 * 1024;
pub const BACKPRESSURE_SUSTAIN_MS: u64 = 250;

const RESOLUTION_BITRATE_PRESETS: &[(u32, u32, u32)] = &[
    (640, 480, 400),
    (800, 600, 500),
    (1024, 768, 800),
    (1280, 720, 1000),
    (1366, 768, 1100),
    (1440, 900, 1300),
    (1600, 900, 1500),
    (1920, 1080, 2073),
    (2048, 1080, 2200),
    (2560, 1440, 3000),
    (3440, 1440, 4000),
    (3840, 2160, 5000),
    (7680, 4320, 12000),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityPresetId {
    Best,
    Balanced,
    Low,
}

impl QualityPresetId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Best => "best",
            Self::Balanced => "balanced",
            Self::Low => "low",
        }
    }

    pub fn ratio(self) -> f64 {
        match self {
            Self::Best => 1.5,
            Self::Balanced => 0.67,
            Self::Low => 0.5,
        }
    }

    pub fn parse(raw: Option<&str>) -> Option<Self> {
        match raw? {
            "best" => Some(Self::Best),
            "balanced" => Some(Self::Balanced),
            "low" => Some(Self::Low),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CustomQuality {
    pub percent: u32,
    pub fps: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityPreset {
    pub fps: u32,
    pub bitrate: String,
}

pub fn base_bitrate_kbps(width: u32, height: u32) -> u32 {
    let pixels = (width as i64).saturating_mul(height as i64).max(1);
    let mut best = RESOLUTION_BITRATE_PRESETS[7];
    let mut best_dist = i64::MAX;
    for &preset in RESOLUTION_BITRATE_PRESETS {
        let p = (preset.0 as i64) * (preset.1 as i64);
        let dist = (p - pixels).abs();
        if dist < best_dist {
            best_dist = dist;
            best = preset;
        }
    }
    let preset_pixels = (best.0 as f64) * (best.1 as f64);
    ((best.2 as f64) * ((pixels as f64) / preset_pixels))
        .round()
        .max(1.0) as u32
}

pub fn clamp_ratio(ratio: f64) -> f64 {
    if !ratio.is_finite() {
        return BR_MIN;
    }
    ratio.clamp(BR_MIN, BR_MAX)
}

pub fn custom_quality_ratio(percent: f64) -> f64 {
    if !percent.is_finite() {
        return (CUSTOM_QUALITY_DEFAULT_PERCENT as f64 * 2.0) / 100.0;
    }
    clamp_ratio((percent * 2.0) / 100.0)
}

pub fn ratio_bitrate_kbps(ratio: f64, width: u32, height: u32) -> u32 {
    ((base_bitrate_kbps(width, height) as f64) * clamp_ratio(ratio))
        .round()
        .max(1.0) as u32
}

pub fn ratio_bitrate_arg(ratio: f64, width: u32, height: u32) -> String {
    format!("{}k", ratio_bitrate_kbps(ratio, width, height))
}

pub fn custom_bitrate_arg(percent: u32, width: u32, height: u32) -> String {
    format!(
        "{}k",
        ratio_bitrate_kbps(custom_quality_ratio(percent as f64), width, height)
    )
}

pub fn clamp_custom_quality_percent(value: Option<f64>, allow_more: bool) -> u32 {
    let max = if allow_more {
        CUSTOM_QUALITY_MAX_MORE_PERCENT
    } else {
        CUSTOM_QUALITY_MAX_PERCENT
    };
    let Some(v) = value else {
        return CUSTOM_QUALITY_DEFAULT_PERCENT;
    };
    if !v.is_finite() {
        return CUSTOM_QUALITY_DEFAULT_PERCENT;
    }
    (v.round() as i64).clamp(CUSTOM_QUALITY_MIN_PERCENT as i64, max as i64) as u32
}

pub fn clamp_custom_fps(value: Option<f64>) -> u32 {
    let Some(v) = value else {
        return CUSTOM_FPS_DEFAULT;
    };
    if !v.is_finite() {
        return CUSTOM_FPS_DEFAULT;
    }
    (v.round() as i64).clamp(CUSTOM_FPS_MIN as i64, CUSTOM_FPS_MAX as i64) as u32
}

#[derive(Debug, Clone)]
pub struct AdaptiveState {
    pub backpressure_events: Vec<u64>,
    pub last_backpressure_at: u64,
    pub last_change_at: u64,
}

impl AdaptiveState {
    pub fn initial(now_ms: u64) -> Self {
        Self {
            backpressure_events: Vec::new(),
            last_backpressure_at: now_ms,
            last_change_at: now_ms,
        }
    }

    pub fn note_backpressure(&mut self, now_ms: u64) {
        self.backpressure_events
            .retain(|&t| now_ms.saturating_sub(t) <= DEGRADE_WINDOW_MS);
        self.backpressure_events.push(now_ms);
        self.last_backpressure_at = now_ms;
    }

    pub fn next_ratio_scale(&self, current_scale: f64, now_ms: u64) -> Option<f64> {
        if now_ms.saturating_sub(self.last_change_at) < CHANGE_COOLDOWN_MS {
            return None;
        }
        let recent = self
            .backpressure_events
            .iter()
            .filter(|&&t| now_ms.saturating_sub(t) <= DEGRADE_WINDOW_MS)
            .count();
        if recent >= DEGRADE_EVENT_THRESHOLD && current_scale > CONGESTION_MIN_SCALE {
            let next = (current_scale * CONGESTION_STEP).max(CONGESTION_MIN_SCALE);
            if (next - current_scale).abs() > 1e-6 {
                return Some(next);
            }
        }
        if current_scale < 1.0 && now_ms.saturating_sub(self.last_backpressure_at) >= UPGRADE_QUIET_MS
        {
            let next = (current_scale / CONGESTION_STEP).min(1.0);
            if (next - current_scale).abs() > 1e-6 {
                return Some(next);
            }
        }
        None
    }
}

pub fn congestion_state(since: Option<u64>, buffered_bytes: usize, now_ms: u64) -> (Option<u64>, bool) {
    if buffered_bytes <= BACKPRESSURE_THRESHOLD_BYTES {
        return (None, false);
    }
    let start = since.unwrap_or(now_ms);
    let congested = now_ms.saturating_sub(start) >= BACKPRESSURE_SUSTAIN_MS;
    (Some(start), congested)
}

#[derive(Debug, Clone)]
pub struct CaptureRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub enum CaptureInput {
    X11Grab {
        display: String,
        rect: Option<CaptureRect>,
    },
    #[cfg(target_os = "windows")]
    #[allow(dead_code)] // TS remote-desktop-capture-input.ts; pending Windows capture wiring in session.rs.
    GdiGrab {
        rect: Option<CaptureRect>,
    },
    #[cfg(target_os = "macos")]
    #[allow(dead_code)] // TS remote-desktop-capture-input.ts; pending macOS capture wiring in session.rs.
    AvFoundation {
        screen: String,
    },
}

pub fn x11_grab_source(display: &str, rect: Option<&CaptureRect>) -> String {
    let with_screen = if display.contains('.') {
        display.to_string()
    } else {
        format!("{display}.0")
    };
    if let Some(r) = rect {
        format!("{with_screen}+{},{}", r.x, r.y)
    } else {
        with_screen
    }
}

pub fn gop_frames(preset: &QualityPreset) -> u32 {
    preset.fps.max(1)
}

pub fn capture_input_args(
    input: &CaptureInput,
    preset: &QualityPreset,
    draw_mouse: bool,
) -> Vec<String> {
    let fps = preset.fps.to_string();
    let mouse = if draw_mouse { "1" } else { "0" };
    match input {
        #[cfg(target_os = "windows")]
        CaptureInput::GdiGrab { rect } => {
            let mut v = vec![
                "-f".into(),
                "gdigrab".into(),
                "-draw_mouse".into(),
                mouse.into(),
                "-framerate".into(),
                fps,
            ];
            if let Some(r) = rect {
                v.extend([
                    "-offset_x".into(),
                    r.x.to_string(),
                    "-offset_y".into(),
                    r.y.to_string(),
                    "-video_size".into(),
                    format!("{}x{}", r.width, r.height),
                ]);
            }
            v.extend(["-i".into(), "desktop".into()]);
            v
        }
        #[cfg(target_os = "macos")]
        CaptureInput::AvFoundation { screen } => vec![
            "-use_wallclock_as_timestamps".into(),
            "1".into(),
            "-f".into(),
            "avfoundation".into(),
            "-capture_cursor".into(),
            mouse.into(),
            "-pixel_format".into(),
            "nv12".into(),
            "-framerate".into(),
            fps,
            "-i".into(),
            screen.clone(),
        ],
        CaptureInput::X11Grab { display, rect } => {
            let mut v = vec![
                "-f".into(),
                "x11grab".into(),
                "-draw_mouse".into(),
                mouse.into(),
                "-framerate".into(),
                fps,
            ];
            if let Some(r) = rect {
                v.extend(["-video_size".into(), format!("{}x{}", r.width, r.height)]);
            }
            v.extend(["-i".into(), x11_grab_source(display, rect.as_ref())]);
            v
        }
    }
}

pub fn capture_video_filter(input: &CaptureInput, encoder: &str, preset: &QualityPreset) -> String {
    let mut parts: Vec<String> = Vec::new();
    #[cfg(target_os = "macos")]
    if matches!(input, CaptureInput::AvFoundation { .. }) {
        parts.push(format!("fps={}", preset.fps));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (input, preset);
    if encoder == "h264_vaapi" {
        parts.push("format=nv12,hwupload".into());
    }
    parts.join(",")
}

pub fn capture_encoder_args(encoder: &str, preset: &QualityPreset) -> Vec<String> {
    let gop = gop_frames(preset).to_string();
    let rate = vec![
        "-b:v".into(),
        preset.bitrate.clone(),
        "-maxrate".into(),
        preset.bitrate.clone(),
        "-g".into(),
        gop,
        "-bf".into(),
        "0".into(),
    ];
    let mut common = rate.clone();
    common.extend(["-pix_fmt".into(), "yuv420p".into()]);
    match encoder {
        "h264_nvenc" => {
            let mut a = vec![
                "-c:v".into(),
                "h264_nvenc".into(),
                "-preset".into(),
                "p2".into(),
                "-tune".into(),
                "ll".into(),
                "-rc".into(),
                "cbr".into(),
                "-zerolatency".into(),
                "1".into(),
                "-delay".into(),
                "0".into(),
                "-bufsize".into(),
                "512k".into(),
            ];
            a.extend(common);
            a
        }
        "h264_qsv" => {
            let mut a = vec![
                "-c:v".into(),
                "h264_qsv".into(),
                "-preset".into(),
                "veryfast".into(),
                "-low_power".into(),
                "1".into(),
                "-bufsize".into(),
                "512k".into(),
            ];
            a.extend(common);
            a
        }
        "h264_vaapi" => {
            let mut a = vec![
                "-c:v".into(),
                "h264_vaapi".into(),
                "-rc_mode".into(),
                "CBR".into(),
            ];
            a.extend(rate);
            a
        }
        "h264_amf" => {
            let mut a = vec![
                "-c:v".into(),
                "h264_amf".into(),
                "-quality".into(),
                "speed".into(),
                "-rc".into(),
                "cbr".into(),
                "-bufsize".into(),
                "512k".into(),
            ];
            a.extend(common);
            a
        }
        "h264_videotoolbox" => {
            let mut a = vec![
                "-c:v".into(),
                "h264_videotoolbox".into(),
                "-realtime".into(),
                "1".into(),
                "-prio_speed".into(),
                "1".into(),
                "-allow_sw".into(),
                "1".into(),
            ];
            a.extend(common);
            a
        }
        _ => {
            let mut a = vec![
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "veryfast".into(),
                "-tune".into(),
                "zerolatency".into(),
                "-profile:v".into(),
                "main".into(),
                "-level".into(),
                "4.0".into(),
                "-bufsize".into(),
                "1M".into(),
            ];
            a.extend(common);
            a
        }
    }
}

pub fn build_capture_args(
    encoder: &str,
    input: &CaptureInput,
    preset: &QualityPreset,
    draw_mouse: bool,
    publish_url: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-nostdin".into(),
        "-fflags".into(),
        "nobuffer".into(),
        "-flags".into(),
        "low_delay".into(),
    ];
    if encoder == "h264_vaapi" {
        if let Some(node) = media_h264::vaapi_render_node() {
            args.extend(["-vaapi_device".into(), node]);
        }
    }
    args.extend(capture_input_args(input, preset, draw_mouse));
    let vf = capture_video_filter(input, encoder, preset);
    if !vf.is_empty() {
        args.extend(["-vf".into(), vf]);
    }
    args.extend(capture_encoder_args(encoder, preset));
    args.extend(["-flush_packets".into(), "1".into()]);
    if let Some(url) = publish_url {
        args.extend([
            "-f".into(),
            "rtsp".into(),
            "-rtsp_transport".into(),
            "tcp".into(),
            url.to_string(),
        ]);
    } else {
        args.extend(["-f".into(), "h264".into(), "pipe:1".into()]);
    }
    args
}

pub fn explain_capture_failure(reason: &str) -> String {
    format!("Capture failed: {reason}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn congestion_state_requires_sustained_250ms_above_512kib() {
        let over = BACKPRESSURE_THRESHOLD_BYTES + 1;
        // At or below threshold: never congested.
        assert_eq!(congestion_state(None, BACKPRESSURE_THRESHOLD_BYTES, 1_000), (None, false));
        // Brief spike shorter than 250ms: records start, not yet congested.
        let (since, congested) = congestion_state(None, over, 1_000);
        assert_eq!((since, congested), (Some(1_000), false));
        assert_eq!(congestion_state(since, over, 1_249), (Some(1_000), false));
        // Sustained >= 250ms: congested.
        assert_eq!(congestion_state(since, over, 1_250), (Some(1_000), true));
        // Draining resets sustain timer.
        assert_eq!(congestion_state(since, BACKPRESSURE_THRESHOLD_BYTES, 1_260), (None, false));
    }

    #[test]
    fn adaptive_state_degrades_after_threshold_and_recovers_after_quiet_stretch() {
        let mut st = AdaptiveState::initial(10_000);
        // Cooldown suppresses changes inside CHANGE_COOLDOWN_MS.
        st.note_backpressure(11_000);
        st.note_backpressure(12_000);
        st.note_backpressure(13_000);
        assert_eq!(st.next_ratio_scale(1.0, 19_999), None);
        // After cooldown with 3 recent events inside DEGRADE_WINDOW_MS -> degrades by CONGESTION_STEP.
        st.note_backpressure(20_000);
        st.note_backpressure(20_500);
        st.note_backpressure(21_000);
        let degraded = st.next_ratio_scale(1.0, 21_000).expect("must degrade");
        assert!((degraded - 0.6).abs() < 1e-6);

        // Reset state as restart_capture does, then wait UPGRADE_QUIET_MS with no backpressure.
        let recovered_state = AdaptiveState::initial(21_000);
        assert_eq!(recovered_state.next_ratio_scale(degraded, 40_999), None);
        let upgraded = recovered_state
            .next_ratio_scale(degraded, 41_000)
            .expect("must recover after quiet stretch");
        assert!((upgraded - 1.0).abs() < 1e-6);
    }
}
