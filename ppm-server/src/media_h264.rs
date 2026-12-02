//! Shared H.264 Annex-B NAL splitter, access-unit assembler, SPS `avc1` codec string parser,
//! and ffmpeg H.264 encoder discovery (`nal-splitter.ts`, `access-unit-assembler.ts`,
//! `avc1-codec-string.ts`, `ffmpeg-capabilities.ts`).
use std::{
    env,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::process::Command;

pub const NAL_TYPE_SLICE_NON_IDR: u8 = 1;
pub const NAL_TYPE_IDR: u8 = 5;
pub const NAL_TYPE_SPS: u8 = 7;
pub const NAL_TYPE_PPS: u8 = 8;

const MAX_BUFFER_BYTES: usize = 8 * 1024 * 1024;
const START_CODE: [u8; 4] = [0, 0, 0, 1];

pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().copied().unwrap_or(0) & 0x1f
}

pub fn is_vcl_nal(nal: &[u8]) -> bool {
    let t = nal_type(nal);
    t == NAL_TYPE_SLICE_NON_IDR || t == NAL_TYPE_IDR
}

pub fn starts_picture(nal: &[u8]) -> bool {
    is_vcl_nal(nal) && (nal.get(1).copied().unwrap_or(0) & 0x80) != 0
}

fn find_start_code(buf: &[u8], from: usize) -> Option<usize> {
    if buf.len() < from + 3 {
        return None;
    }
    for i in from..=(buf.len() - 3) {
        if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
            return Some(i);
        }
    }
    None
}

#[derive(Default)]
pub struct NalSplitter {
    buf: Vec<u8>,
}

impl NalSplitter {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(chunk);
        let mut nals = Vec::new();
        let Some(mut start) = find_start_code(&self.buf, 0) else {
            if self.buf.len() > MAX_BUFFER_BYTES {
                self.buf.clear();
            }
            return nals;
        };
        loop {
            match find_start_code(&self.buf, start + 3) {
                None => {
                    if start > 0 {
                        self.buf.drain(..start);
                    }
                    break;
                }
                Some(next_start) => {
                    let payload_start = start + 3;
                    let mut payload_end = next_start;
                    while payload_end > payload_start && self.buf[payload_end - 1] == 0 {
                        payload_end -= 1;
                    }
                    if payload_end > payload_start {
                        nals.push(self.buf[payload_start..payload_end].to_vec());
                    }
                    start = next_start;
                }
            }
        }
        nals
    }
}

pub struct AccessUnit {
    pub bytes: Vec<u8>,
    pub is_key: bool,
}

#[derive(Default)]
pub struct AccessUnitAssembler {
    splitter: NalSplitter,
    pending: Vec<Vec<u8>>,
    pending_has_vcl: bool,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

impl AccessUnitAssembler {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<AccessUnit> {
        let mut aus = Vec::new();
        for nal in self.splitter.push(chunk) {
            let t = nal_type(&nal);
            if t == NAL_TYPE_SPS {
                self.sps = Some(nal.clone());
            } else if t == NAL_TYPE_PPS {
                self.pps = Some(nal.clone());
            }
            let vcl = is_vcl_nal(&nal);
            if self.pending_has_vcl && starts_picture(&nal) {
                if let Some(au) = self.flush() {
                    aus.push(au);
                }
            }
            self.pending.push(nal);
            if vcl {
                self.pending_has_vcl = true;
            }
        }
        aus
    }

    pub fn cached_sps(&self) -> Option<&[u8]> {
        self.sps.as_deref()
    }

    fn flush(&mut self) -> Option<AccessUnit> {
        if self.pending.is_empty() {
            self.pending_has_vcl = false;
            return None;
        }
        let mut nals = std::mem::take(&mut self.pending);
        self.pending_has_vcl = false;
        let is_key = nals.iter().any(|n| nal_type(n) == NAL_TYPE_IDR);
        if is_key {
            let has_sps = nals.iter().any(|n| nal_type(n) == NAL_TYPE_SPS);
            let has_pps = nals.iter().any(|n| nal_type(n) == NAL_TYPE_PPS);
            let mut prefix = Vec::new();
            if !has_sps {
                if let Some(sps) = &self.sps {
                    prefix.push(sps.clone());
                }
            }
            if !has_pps {
                if let Some(pps) = &self.pps {
                    prefix.push(pps.clone());
                }
            }
            if !prefix.is_empty() {
                prefix.extend(nals);
                nals = prefix;
            }
        }
        let total: usize = nals.iter().map(|n| START_CODE.len() + n.len()).sum();
        let mut bytes = Vec::with_capacity(total);
        for n in &nals {
            bytes.extend_from_slice(&START_CODE);
            bytes.extend_from_slice(n);
        }
        Some(AccessUnit { bytes, is_key })
    }
}

pub fn avc1_codec_string(sps: &[u8]) -> Option<String> {
    if sps.len() < 4 {
        return None;
    }
    Some(format!("avc1.{:02x}{:02x}{:02x}", sps[1], sps[2], sps[3]))
}

#[derive(Debug, Clone)]
pub struct FfmpegCapabilities {
    pub ffmpeg: Option<String>,
    pub ffprobe: Option<String>,
    pub encoder: Option<String>,
}

pub fn encoder_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &["h264_nvenc", "h264_qsv", "h264_amf", "libx264"]
    }
    #[cfg(target_os = "macos")]
    {
        &["h264_videotoolbox", "libx264"]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        &["h264_nvenc", "h264_qsv", "h264_vaapi", "libx264"]
    }
}

pub fn vaapi_render_node() -> Option<String> {
    let mut nodes: Vec<String> = fs::read_dir("/dev/dri")
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("renderD"))
        .collect();
    nodes.sort();
    nodes.first().map(|n| format!("/dev/dri/{n}"))
}

pub fn encoder_device_args(encoder: &str) -> Vec<String> {
    if encoder != "h264_vaapi" {
        return Vec::new();
    }
    match vaapi_render_node() {
        Some(node) => vec!["-vaapi_device".into(), node],
        None => Vec::new(),
    }
}

pub const VAAPI_UPLOAD_FILTER: &str = "format=nv12,hwupload";

pub fn encoder_args(encoder: &str) -> Vec<String> {
    match encoder {
        "h264_nvenc" => vec![
            "-c:v".into(),
            "h264_nvenc".into(),
            "-preset".into(),
            "p3".into(),
            "-rc".into(),
            "vbr".into(),
            "-cq".into(),
            "26".into(),
            "-b:v".into(),
            "0".into(),
        ],
        "h264_qsv" => vec![
            "-c:v".into(),
            "h264_qsv".into(),
            "-preset".into(),
            "veryfast".into(),
            "-global_quality".into(),
            "26".into(),
        ],
        "h264_amf" => vec![
            "-c:v".into(),
            "h264_amf".into(),
            "-quality".into(),
            "speed".into(),
            "-rc".into(),
            "cqp".into(),
            "-qp_i".into(),
            "24".into(),
            "-qp_p".into(),
            "26".into(),
        ],
        "h264_videotoolbox" => vec![
            "-c:v".into(),
            "h264_videotoolbox".into(),
            "-b:v".into(),
            "6M".into(),
            "-realtime".into(),
            "1".into(),
        ],
        "h264_vaapi" => vec!["-c:v".into(), "h264_vaapi".into(), "-qp".into(), "26".into()],
        _ => vec![
            "-c:v".into(),
            "libx264".into(),
            "-preset".into(),
            "veryfast".into(),
            "-crf".into(),
            "23".into(),
            "-maxrate".into(),
            "8M".into(),
            "-bufsize".into(),
            "16M".into(),
        ],
    }
}

/// Per-encoder bitrate-capped flags for the File Explorer's "Smooth" stream
/// (`ffmpeg-capabilities.ts::encoderArgsAtBitrate`).
pub fn encoder_args_at_bitrate(encoder: &str, kbps: u32) -> Vec<String> {
    let avg = format!("{kbps}k");
    let max = format!("{}k", (kbps as f64 * 1.25).round() as u32);
    let buf = format!("{}k", kbps.saturating_mul(2));
    match encoder {
        "h264_nvenc" => vec![
            "-c:v".into(),
            "h264_nvenc".into(),
            "-preset".into(),
            "p4".into(),
            "-rc".into(),
            "vbr".into(),
            "-b:v".into(),
            avg,
            "-maxrate".into(),
            max,
            "-bufsize".into(),
            buf,
        ],
        "h264_qsv" => vec![
            "-c:v".into(),
            "h264_qsv".into(),
            "-preset".into(),
            "veryfast".into(),
            "-b:v".into(),
            avg,
            "-maxrate".into(),
            max,
            "-bufsize".into(),
            buf,
        ],
        "h264_amf" => vec![
            "-c:v".into(),
            "h264_amf".into(),
            "-quality".into(),
            "speed".into(),
            "-rc".into(),
            "vbr_peak".into(),
            "-b:v".into(),
            avg,
            "-maxrate".into(),
            max,
            "-bufsize".into(),
            buf,
        ],
        "h264_videotoolbox" => vec![
            "-c:v".into(),
            "h264_videotoolbox".into(),
            "-b:v".into(),
            avg,
            "-maxrate".into(),
            max,
            "-realtime".into(),
            "1".into(),
        ],
        "h264_vaapi" => vec![
            "-c:v".into(),
            "h264_vaapi".into(),
            "-b:v".into(),
            avg,
            "-maxrate".into(),
            max,
        ],
        _ => vec![
            "-c:v".into(),
            "libx264".into(),
            "-preset".into(),
            "veryfast".into(),
            "-b:v".into(),
            avg,
            "-maxrate".into(),
            max,
            "-bufsize".into(),
            buf,
        ],
    }
}

fn is_executable(path: &Path) -> bool {
    crate::storage::platform_win::is_executable(path)
}

pub fn which_in_path(name: &str, search_path: Option<&str>) -> Option<String> {
    crate::storage::platform_win::which_in_path(name, search_path.map(std::ffi::OsStr::new))
        .map(|p| p.to_string_lossy().into_owned())
}

pub fn find_ffmpeg_binary(name: &str) -> Option<String> {
    if let Some(found) = which_in_path(name, None) {
        return Some(found);
    }
    let home = env::var("HOME").unwrap_or_default();
    let well_known = [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/snap/bin"),
        PathBuf::from(format!("{home}/.local/bin")),
    ];
    for dir in well_known {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

async fn encoder_works(ffmpeg: &str, encoder: &str) -> bool {
    let mut args = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-nostdin".into(),
    ];
    args.extend(encoder_device_args(encoder));
    args.extend([
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        "color=c=black:s=256x256:r=30:d=0.2".into(),
        "-frames:v".into(),
        "3".into(),
    ]);
    if encoder == "h264_vaapi" {
        args.extend(["-vf".into(), VAAPI_UPLOAD_FILTER.into()]);
    } else {
        args.extend(["-pix_fmt".into(), "yuv420p".into()]);
    }
    args.extend(encoder_args(encoder));
    args.extend(["-f".into(), "null".into(), "-".into()]);

    let Ok(mut child) = Command::new(ffmpeg)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    match tokio::time::timeout(Duration::from_secs(10), child.wait()).await {
        Ok(Ok(status)) => status.success(),
        _ => {
            let _ = child.kill().await;
            false
        }
    }
}

static CACHED_CAPS: OnceLock<Mutex<Option<FfmpegCapabilities>>> = OnceLock::new();
static CACHED_ENCODERS: OnceLock<Mutex<Option<Vec<String>>>> = OnceLock::new();
static PROBE_LOCK: OnceLock<Arc<tokio::sync::Mutex<()>>> = OnceLock::new();

fn probe_lock() -> &'static Arc<tokio::sync::Mutex<()>> {
    PROBE_LOCK.get_or_init(|| Arc::new(tokio::sync::Mutex::new(())))
}

pub async fn get_ffmpeg_capabilities() -> FfmpegCapabilities {
    let cell = CACHED_CAPS.get_or_init(|| Mutex::new(None));
    if let Some(c) = cell.lock().unwrap().clone() {
        return c;
    }
    let _guard = probe_lock().lock().await;
    if let Some(c) = cell.lock().unwrap().clone() {
        return c;
    }
    let ffmpeg = find_ffmpeg_binary("ffmpeg");
    let ffprobe = find_ffmpeg_binary("ffprobe");
    let caps = if let Some(ref bin) = ffmpeg {
        let mut found = None;
        for &cand in encoder_candidates() {
            if encoder_works(bin, cand).await {
                found = Some(cand.to_string());
                break;
            }
        }
        FfmpegCapabilities {
            ffmpeg,
            ffprobe,
            encoder: found,
        }
    } else {
        FfmpegCapabilities {
            ffmpeg: None,
            ffprobe,
            encoder: None,
        }
    };
    if caps.ffmpeg.is_some() {
        *cell.lock().unwrap() = Some(caps.clone());
    }
    caps
}

pub async fn working_encoders() -> Vec<String> {
    let cell = CACHED_ENCODERS.get_or_init(|| Mutex::new(None));
    if let Some(list) = cell.lock().unwrap().clone() {
        return list;
    }
    let caps = get_ffmpeg_capabilities().await;
    let Some(ffmpeg) = caps.ffmpeg else {
        return Vec::new();
    };
    let _guard = probe_lock().lock().await;
    if let Some(list) = cell.lock().unwrap().clone() {
        return list;
    }
    let mut found = Vec::new();
    for &cand in encoder_candidates() {
        if encoder_works(&ffmpeg, cand).await {
            found.push(cand.to_string());
        }
    }
    if !found.is_empty() {
        *cell.lock().unwrap() = Some(found.clone());
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoder_args_and_bitrate_args_match_ts_ffmpeg_capabilities() {
        assert_eq!(
            encoder_args("h264_nvenc"),
            vec!["-c:v", "h264_nvenc", "-preset", "p3", "-rc", "vbr", "-cq", "26", "-b:v", "0"]
        );
        assert_eq!(
            encoder_args("h264_videotoolbox"),
            vec!["-c:v", "h264_videotoolbox", "-b:v", "6M", "-realtime", "1"]
        );
        assert_eq!(
            encoder_args("h264_amf"),
            vec!["-c:v", "h264_amf", "-quality", "speed", "-rc", "cqp", "-qp_i", "24", "-qp_p", "26"]
        );
        assert_eq!(
            encoder_args_at_bitrate("libx264", 4000),
            vec!["-c:v", "libx264", "-preset", "veryfast", "-b:v", "4000k", "-maxrate", "5000k", "-bufsize", "8000k"]
        );
        assert_eq!(
            encoder_args_at_bitrate("h264_vaapi", 4000),
            vec!["-c:v", "h264_vaapi", "-b:v", "4000k", "-maxrate", "5000k"]
        );
        assert_eq!(
            encoder_args_at_bitrate("h264_videotoolbox", 4000),
            vec!["-c:v", "h264_videotoolbox", "-b:v", "4000k", "-maxrate", "5000k", "-realtime", "1"]
        );
        assert!(encoder_candidates().contains(&"libx264"));
    }
}
