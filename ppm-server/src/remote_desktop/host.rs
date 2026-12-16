//! Remote desktop host readiness, Linux session detection (Wayland before X11), optional X11
//! dynamic-library probing (libX11/libXtst/libXrandr), clipboard helpers, audio/Ogg-Opus
//! support, ffmpeg/win32 headless-helper status (`remote-desktop-flag.ts`,
//! `remote-desktop-linux-session.ts`, `remote-desktop-requirements.ts`,
//! `remote-desktop-displays.ts`, `remote-desktop-clipboard.ts`, `remote-desktop-audio.ts`,
//! `remote-desktop-ogg-opus.ts`, `remote-desktop-privacy.ts`, `remote-desktop-resolution.ts`,
//! `ffmpeg-install.ts`, `win32-helper/helper-service.ts`).
use super::backend::HostBackend;
use crate::media_h264;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    env,
    fs,
    os::raw::{c_uchar, c_uint},
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
#[cfg(target_os = "linux")]
use std::{
    ffi::{CStr, CString},
    os::raw::{c_char, c_int, c_ulong, c_void},
};
use tokio::{io::AsyncWriteExt, process::Command};

pub const MAX_CLIPBOARD_CHARS: usize = 64 * 1024;
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
const AUDIO_BITRATE: &str = "96k";
const AUDIO_FRAME_MS: u32 = 20;
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(2);

pub const HOST_ACTIONS: &[&str] = &["request", "open-settings", "reattach", "display-on"];
pub const WIN_SESSION_ID: &str = "win-session";
pub const WIN_DISPLAY_ID: &str = "win-display";

/// ON by default; `REMOTE_DESKTOP_ENABLED=0` or `false` disables the surface.
pub fn is_remote_desktop_enabled() -> bool {
    match env::var("REMOTE_DESKTOP_ENABLED") {
        Ok(v) => {
            let t = v.trim().to_ascii_lowercase();
            t != "0" && t != "false"
        }
        Err(_) => true,
    }
}

pub fn node_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

pub fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    }
}

// -----------------------------------------------------------------------------
// Linux session detection (`remote-desktop-linux-session.ts`)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxSession {
    X11 {
        display: String,
        xauthority: Option<String>,
    },
    Wayland {
        display: String,
        runtime_dir: String,
    },
}

fn runtime_dir_from(env_map: Option<&HashMap<String, String>>) -> String {
    let from_env = match env_map {
        Some(m) => m.get("XDG_RUNTIME_DIR").cloned(),
        None => env::var("XDG_RUNTIME_DIR").ok(),
    };
    if let Some(v) = from_env {
        let t = v.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    crate::platform::current_uid()
        .map(|uid| format!("/run/user/{uid}"))
        .unwrap_or_default()
}

fn sockets_matching(dir: &str, prefix: &str, digits_only_after_prefix: bool) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| {
            let Some(rest) = name.strip_prefix(prefix) else {
                return false;
            };
            if digits_only_after_prefix {
                !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
            } else {
                true
            }
        })
        .collect();
    out.sort();
    out
}

fn find_wayland_display(env_map: Option<&HashMap<String, String>>) -> Option<String> {
    let from_env = match env_map {
        Some(m) => m.get("WAYLAND_DISPLAY").cloned(),
        None => env::var("WAYLAND_DISPLAY").ok(),
    };
    if let Some(v) = from_env {
        let t = v.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    sockets_matching(&runtime_dir_from(env_map), "wayland-", true)
        .into_iter()
        .next()
}

fn find_x11_display(env_map: Option<&HashMap<String, String>>) -> Option<String> {
    let from_env = match env_map {
        Some(m) => m.get("DISPLAY").cloned(),
        None => env::var("DISPLAY").ok(),
    };
    if let Some(v) = from_env {
        let t = v.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    sockets_matching("/tmp/.X11-unix", "X", true)
        .into_iter()
        .next()
        .map(|s| format!(":{}", &s[1..]))
}

fn find_xauthority(env_map: Option<&HashMap<String, String>>) -> Option<String> {
    let from_env = match env_map {
        Some(m) => m.get("XAUTHORITY").cloned(),
        None => env::var("XAUTHORITY").ok(),
    };
    if let Some(v) = from_env {
        let t = v.trim();
        if !t.is_empty() && Path::new(t).exists() {
            return Some(t.to_string());
        }
    }
    let rt = runtime_dir_from(env_map);
    if let Some(name) = sockets_matching(&rt, "xauth_", false).into_iter().next() {
        return Some(format!("{rt}/{name}"));
    }
    let home = env::var("HOME").ok()?;
    let legacy = format!("{home}/.Xauthority");
    if Path::new(&legacy).exists() {
        Some(legacy)
    } else {
        None
    }
}

pub fn detect_linux_session_with_env(env_map: Option<&HashMap<String, String>>) -> Option<LinuxSession> {
    let declared = match env_map {
        Some(m) => m.get("XDG_SESSION_TYPE").cloned(),
        None => env::var("XDG_SESSION_TYPE").ok(),
    }
    .map(|s| s.trim().to_ascii_lowercase());

    if declared.as_deref() != Some("x11") {
        if let Some(display) = find_wayland_display(env_map) {
            return Some(LinuxSession::Wayland {
                display,
                runtime_dir: runtime_dir_from(env_map),
            });
        }
    }
    if declared.as_deref() != Some("wayland") {
        if let Some(display) = find_x11_display(env_map) {
            return Some(LinuxSession::X11 {
                display,
                xauthority: find_xauthority(env_map),
            });
        }
    }
    None
}

pub fn detect_linux_session() -> Option<LinuxSession> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    detect_linux_session_with_env(None)
}

pub fn linux_session_env(session: &LinuxSession) -> Vec<(String, String)> {
    match session {
        LinuxSession::Wayland {
            display,
            runtime_dir,
        } => vec![
            ("WAYLAND_DISPLAY".into(), display.clone()),
            ("XDG_RUNTIME_DIR".into(), runtime_dir.clone()),
        ],
        LinuxSession::X11 {
            display,
            xauthority,
        } => {
            let mut v = vec![("DISPLAY".into(), display.clone())];
            if let Some(xa) = xauthority {
                v.push(("XAUTHORITY".into(), xa.clone()));
            }
            v
        }
    }
}

// -----------------------------------------------------------------------------
// Optional X11 dynamic-library inspection (graceful fallback when no X server)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDisplay {
    pub id: String,
    pub label: String,
    pub primary: bool,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub capture_index: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct HostMode {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub refresh: f64,
    pub current: bool,
    pub preferred: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct HostResolutions {
    pub output: Option<String>,
    pub modes: Vec<HostMode>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct X11Probe {
    pub connected: bool,
    pub has_xtest: bool,
    #[cfg(target_os = "linux")]
    pub has_xrandr: bool,
    pub has_dpms: bool,
    pub displays: Vec<RemoteDisplay>,
}

#[cfg(target_os = "linux")]
mod x11_dl {
    use super::*;

    const RTLD_LAZY: c_int = 1;
    const RTLD_LOCAL: c_int = 0;

    extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }

    type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type XCloseDisplayFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type XDefaultScreenFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type XDefaultRootWindowFn = unsafe extern "C" fn(*mut c_void) -> c_ulong;
    type XDisplayWidthFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type XDisplayHeightFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type XGetAtomNameFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> *mut c_char;
    type XFreeFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type XTestQueryExtensionFn =
        unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int, *mut c_int, *mut c_int) -> c_int;
    type XRRGetMonitorsFn =
        unsafe extern "C" fn(*mut c_void, c_ulong, c_int, *mut c_int) -> *mut c_void;
    type XRRFreeMonitorsFn = unsafe extern "C" fn(*mut c_void);
    type DPMSCapableFn = unsafe extern "C" fn(*mut c_void) -> c_int;

    #[repr(C)]
    struct XRRMonitorInfo {
        name: c_ulong,
        primary: c_int,
        automatic: c_int,
        noutput: c_int,
        x: c_int,
        y: c_int,
        width: c_int,
        height: c_int,
        mwidth: c_int,
        mheight: c_int,
        outputs: *mut c_ulong,
    }

    unsafe fn open_lib(names: &[&str]) -> *mut c_void {
        for name in names {
            if let Ok(c) = CString::new(*name) {
                let h = dlopen(c.as_ptr(), RTLD_LAZY | RTLD_LOCAL);
                if !h.is_null() {
                    return h;
                }
            }
        }
        std::ptr::null_mut()
    }

    unsafe fn sym<T>(lib: *mut c_void, name: &str) -> Option<T> {
        if lib.is_null() {
            return None;
        }
        let c = CString::new(name).ok()?;
        let p = dlsym(lib, c.as_ptr());
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute_copy(&p))
        }
    }

    pub fn probe_x11(display: &str) -> X11Probe {
        let mut out = X11Probe {
            connected: false,
            has_xtest: false,
            has_xrandr: false,
            has_dpms: false,
            displays: Vec::new(),
        };
        let Ok(c_disp) = CString::new(display) else {
            return out;
        };
        unsafe {
            let x11 = open_lib(&["libX11.so.6", "libX11.so"]);
            if x11.is_null() {
                return out;
            }
            let (
                Some(open_dpy),
                Some(close_dpy),
                Some(def_screen),
                Some(def_root),
                Some(disp_w),
                Some(disp_h),
                Some(atom_name),
                Some(xfree),
            ) = (
                sym::<XOpenDisplayFn>(x11, "XOpenDisplay"),
                sym::<XCloseDisplayFn>(x11, "XCloseDisplay"),
                sym::<XDefaultScreenFn>(x11, "XDefaultScreen"),
                sym::<XDefaultRootWindowFn>(x11, "XDefaultRootWindow"),
                sym::<XDisplayWidthFn>(x11, "XDisplayWidth"),
                sym::<XDisplayHeightFn>(x11, "XDisplayHeight"),
                sym::<XGetAtomNameFn>(x11, "XGetAtomName"),
                sym::<XFreeFn>(x11, "XFree"),
            )
            else {
                dlclose(x11);
                return out;
            };

            let dpy = open_dpy(c_disp.as_ptr());
            if dpy.is_null() {
                dlclose(x11);
                return out;
            }
            out.connected = true;

            let screen = def_screen(dpy);
            let root = def_root(dpy);
            let w = disp_w(dpy, screen).max(0) as u32;
            let h = disp_h(dpy, screen).max(0) as u32;

            let xtst = open_lib(&["libXtst.so.6", "libXtst.so"]);
            if let Some(q) = sym::<XTestQueryExtensionFn>(xtst, "XTestQueryExtension") {
                let (mut a, mut b, mut c, mut d) = (0, 0, 0, 0);
                out.has_xtest = q(dpy, &mut a, &mut b, &mut c, &mut d) != 0;
            }
            if !xtst.is_null() {
                dlclose(xtst);
            }

            let xext = open_lib(&["libXext.so.6", "libXext.so"]);
            if let Some(cap) = sym::<DPMSCapableFn>(xext, "DPMSCapable") {
                out.has_dpms = cap(dpy) != 0;
            }
            if !xext.is_null() {
                dlclose(xext);
            }

            let xrr = open_lib(&["libXrandr.so.2", "libXrandr.so"]);
            if let (Some(get_m), Some(free_m)) = (
                sym::<XRRGetMonitorsFn>(xrr, "XRRGetMonitors"),
                sym::<XRRFreeMonitorsFn>(xrr, "XRRFreeMonitors"),
            ) {
                out.has_xrandr = true;
                let mut count: c_int = 0;
                let ptr = get_m(dpy, root, 1, &mut count) as *const XRRMonitorInfo;
                if !ptr.is_null() && count > 0 {
                    let slice = std::slice::from_raw_parts(ptr, count as usize);
                    for (i, m) in slice.iter().enumerate() {
                        let name_ptr = atom_name(dpy, m.name);
                        let label = if !name_ptr.is_null() {
                            let s = CStr::from_ptr(name_ptr).to_string_lossy().into_owned();
                            xfree(name_ptr as *mut c_void);
                            s
                        } else {
                            format!("Display {}", i + 1)
                        };
                        out.displays.push(RemoteDisplay {
                            id: label.clone(),
                            label,
                            primary: m.primary != 0,
                            x: m.x,
                            y: m.y,
                            width: m.width.max(0) as u32,
                            height: m.height.max(0) as u32,
                            capture_index: i,
                        });
                    }
                    free_m(ptr as *mut c_void);
                }
            }
            if !xrr.is_null() {
                dlclose(xrr);
            }

            if out.displays.is_empty() && w > 0 && h > 0 {
                out.displays.push(RemoteDisplay {
                    id: "screen".into(),
                    label: "Whole screen".into(),
                    primary: true,
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                    capture_index: 0,
                });
            }

            close_dpy(dpy);
            dlclose(x11);
        }
        out
    }
}

#[cfg(not(target_os = "linux"))]
mod x11_dl {
    use super::*;
    pub fn probe_x11(_display: &str) -> X11Probe {
        X11Probe {
            connected: false,
            has_xtest: false,
            has_dpms: false,
            displays: Vec::new(),
        }
    }
}

pub fn probe_x11(display: &str) -> X11Probe {
    x11_dl::probe_x11(display)
}

// -----------------------------------------------------------------------------
// Requirements & capabilities (`remote-desktop-requirements.ts`)
// -----------------------------------------------------------------------------

fn find_on_path(bin: &str) -> Option<String> {
    let path_var = env::var("PATH").ok()?;
    for dir in path_var.split(':') {
        if dir.is_empty() {
            continue;
        }
        let cand = Path::new(dir).join(bin);
        if cand.is_file() {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

fn linux_install_action(pkg: &str) -> Option<Value> {
    const PMS: &[(&str, &str, &str)] = &[
        ("/usr/bin/pacman", "Install with pacman", "sudo pacman -S --needed ffmpeg"),
        ("/usr/bin/dnf", "Install with dnf", "sudo dnf install ffmpeg"),
        ("/usr/bin/zypper", "Install with zypper", "sudo zypper install ffmpeg"),
        ("/usr/bin/apt", "Install with apt", "sudo apt install ffmpeg"),
    ];
    for &(bin, label, cmd) in PMS {
        if Path::new(bin).exists() {
            return Some(json!({
                "kind": "terminal",
                "label": label,
                "command": cmd.replace("ffmpeg", pkg),
            }));
        }
    }
    None
}

fn gst_pipewire_packages() -> &'static str {
    if Path::new("/usr/bin/pacman").exists() {
        "gstreamer gst-plugin-pipewire"
    } else if Path::new("/usr/bin/apt").exists() {
        "gstreamer1.0-tools gstreamer1.0-pipewire"
    } else {
        "gstreamer1 pipewire-gstreamer"
    }
}

fn gst_encoder_packages() -> &'static str {
    if Path::new("/usr/bin/pacman").exists() {
        "gst-plugins-bad gst-plugins-ugly"
    } else if Path::new("/usr/bin/apt").exists() {
        "gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly"
    } else {
        "gstreamer1-plugins-bad-free gstreamer1-plugins-ugly-free"
    }
}

fn xtst_package() -> &'static str {
    if Path::new("/usr/bin/pacman").exists() {
        "libxtst"
    } else if Path::new("/usr/bin/apt").exists() {
        "libxtst6"
    } else {
        "libXtst"
    }
}

fn x11_package() -> &'static str {
    if Path::new("/usr/bin/pacman").exists() {
        "libx11"
    } else if Path::new("/usr/bin/apt").exists() {
        "libx11-6"
    } else {
        "libX11"
    }
}

pub fn pulse_available() -> bool {
    let Ok(rt) = env::var("XDG_RUNTIME_DIR") else {
        return false;
    };
    if rt.is_empty() {
        return false;
    }
    Path::new(&format!("{rt}/pulse/native")).exists()
}

pub async fn ffmpeg_has_pulse(ffmpeg: &str) -> bool {
    let Ok(out) = Command::new(ffmpeg)
        .args(["-hide_banner", "-demuxers"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().any(|line| {
        let mut parts = line.split_whitespace();
        let Some(flags) = parts.next() else {
            return false;
        };
        if !flags.starts_with('D') {
            return false;
        }
        parts.take(2).any(|tok| tok == "pulse")
    })
}

pub async fn audio_support() -> Value {
    audio_support_for_platform(node_platform()).await
}

async fn audio_support_for_platform(plat: &str) -> Value {
    if plat == "win32" {
        return json!({
            "available": false,
            "reason": "Windows has no loopback capture ffmpeg can use — enable \"Stereo Mix\" in Sound settings, or install a virtual audio cable.",
        });
    }
    if plat == "darwin" {
        return json!({
            "available": false,
            "reason": "macOS has no system-audio input — install a loopback driver such as BlackHole.",
        });
    }
    if plat != "linux" {
        return json!({ "available": false, "reason": "Not supported on this platform." });
    }
    if !pulse_available() {
        return json!({ "available": false, "reason": "No PulseAudio/PipeWire server is running on the host." });
    }
    let caps = media_h264::get_ffmpeg_capabilities().await;
    let Some(ffmpeg) = caps.ffmpeg else {
        return json!({ "available": false, "reason": "ffmpeg is not installed." });
    };
    if !ffmpeg_has_pulse(&ffmpeg).await {
        return json!({ "available": false, "reason": "This ffmpeg build has no PulseAudio support." });
    }
    json!({ "available": true, "reason": Value::Null })
}

pub fn build_audio_args() -> Vec<String> {
    vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-nostdin".into(),
        "-fflags".into(),
        "nobuffer".into(),
        "-flags".into(),
        "low_delay".into(),
        "-f".into(),
        "pulse".into(),
        "-i".into(),
        "@DEFAULT_MONITOR@".into(),
        "-c:a".into(),
        "libopus".into(),
        "-b:a".into(),
        AUDIO_BITRATE.into(),
        "-application".into(),
        "lowdelay".into(),
        "-frame_duration".into(),
        AUDIO_FRAME_MS.to_string(),
        "-ar".into(),
        AUDIO_SAMPLE_RATE.to_string(),
        "-ac".into(),
        "2".into(),
        "-page_duration".into(),
        (AUDIO_FRAME_MS * 1000).to_string(),
        "-flush_packets".into(),
        "1".into(),
        "-f".into(),
        "ogg".into(),
        "pipe:1".into(),
    ]
}

// -----------------------------------------------------------------------------
// OggOpus demuxer (`remote-desktop-ogg-opus.ts`)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpusStreamInfo {
    pub channels: u8,
    pub pre_skip: u16,
    pub input_sample_rate: u32,
}

pub fn parse_opus_head(bytes: &[u8]) -> Option<OpusStreamInfo> {
    if bytes.len() < 19 || &bytes[..8] != b"OpusHead" {
        return None;
    }
    Some(OpusStreamInfo {
        channels: bytes[9],
        pre_skip: u16::from_le_bytes([bytes[10], bytes[11]]),
        input_sample_rate: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
    })
}

#[derive(Default)]
pub struct OggOpusDemuxer {
    buf: Vec<u8>,
    partial: Vec<u8>,
    pub info: Option<OpusStreamInfo>,
    saw_tags: bool,
}

impl OggOpusDemuxer {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(chunk);
        if self.buf.len() > 2 * 1024 * 1024 {
            let drain = self.buf.len() - 1024 * 1024;
            self.buf.drain(..drain);
        }
        let mut out = Vec::new();
        let mut offset = 0usize;
        loop {
            let Some(rel) = self.buf[offset..].windows(4).position(|w| w == b"OggS") else {
                break;
            };
            let start = offset + rel;
            if self.buf.len() < start + 27 {
                break;
            }
            let seg_count = self.buf[start + 26] as usize;
            let table_end = start + 27 + seg_count;
            if self.buf.len() < table_end {
                break;
            }
            let payload_len: usize = self.buf[start + 27..table_end]
                .iter()
                .map(|&b| b as usize)
                .sum();
            let page_end = table_end + payload_len;
            if self.buf.len() < page_end {
                break;
            }
            let continued = (self.buf[start + 5] & 0x01) != 0;
            if !continued {
                self.partial.clear();
            }
            let mut cursor = table_end;
            let segs: Vec<u8> = self.buf[start + 27..table_end].to_vec();
            for sz in segs {
                let n = sz as usize;
                self.partial.extend_from_slice(&self.buf[cursor..cursor + n]);
                cursor += n;
                if sz == 255 {
                    continue;
                }
                let pkt = std::mem::take(&mut self.partial);
                self.classify(pkt, &mut out);
            }
            offset = page_end;
        }
        if offset > 0 {
            self.buf.drain(..offset);
        }
        out
    }

    fn classify(&mut self, pkt: Vec<u8>, out: &mut Vec<Vec<u8>>) {
        if self.info.is_none() {
            if let Some(info) = parse_opus_head(&pkt) {
                self.info = Some(info);
                return;
            }
        }
        if !self.saw_tags && pkt.len() >= 8 && &pkt[..8] == b"OpusTags" {
            self.saw_tags = true;
            return;
        }
        if self.info.is_some() && !pkt.is_empty() {
            out.push(pkt);
        }
    }
}

// -----------------------------------------------------------------------------
// Clipboard helpers (`remote-desktop-clipboard.ts`)
// -----------------------------------------------------------------------------

const WIN_CLIPBOARD_READ: &str = concat!(
    "$t = Get-Clipboard -Raw; if ($null -eq $t) { '' } else ",
    "{ [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($t)) }",
);
const WIN_CLIPBOARD_WRITE: &str = concat!(
    "Set-Clipboard -Value ",
    "([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String([Console]::In.ReadToEnd())))",
);

#[derive(Debug, Clone)]
pub struct ClipboardTool {
    pub read: Vec<String>,
    pub write: Vec<String>,
    pub base64: bool,
    pub install: Option<&'static str>,
}

/// pbcopy/pbpaste read the text in the locale's encoding, and a server started by launchd has no `LANG`: Unicode
/// then round-trips as MacRoman mojibake or `?` (measured on macOS 15). Every other helper is UTF-8 already.
fn clipboard_locale_env(plat: &str) -> &'static [(&'static str, &'static str)] {
    if plat == "darwin" {
        &[("LANG", "en_US.UTF-8"), ("LC_CTYPE", "en_US.UTF-8")]
    } else {
        &[]
    }
}

pub fn clipboard_tool(session: Option<&LinuxSession>) -> Option<ClipboardTool> {
    clipboard_tool_for_platform(node_platform(), session)
}

fn clipboard_tool_for_platform(plat: &str, session: Option<&LinuxSession>) -> Option<ClipboardTool> {
    if plat == "darwin" {
        if find_on_path("pbpaste").is_some() && find_on_path("pbcopy").is_some() {
            return Some(ClipboardTool {
                read: vec!["pbpaste".into()],
                write: vec!["pbcopy".into()],
                base64: false,
                install: None,
            });
        }
        return None;
    }
    if plat == "win32" {
        let pwsh = [
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
        ];
        let mut read: Vec<String> = pwsh.iter().map(|s| (*s).into()).collect();
        read.push(WIN_CLIPBOARD_READ.into());
        let mut write: Vec<String> = pwsh.iter().map(|s| (*s).into()).collect();
        write.push(WIN_CLIPBOARD_WRITE.into());
        return Some(ClipboardTool {
            read,
            write,
            base64: true,
            install: None,
        });
    }
    if plat != "linux" {
        return None;
    }
    let session = session?;
    match session {
        LinuxSession::Wayland { .. } => {
            if find_on_path("wl-copy").is_some() && find_on_path("wl-paste").is_some() {
                Some(ClipboardTool {
                    read: vec![
                        "wl-paste".into(),
                        "--no-newline".into(),
                        "--type".into(),
                        "text/plain".into(),
                    ],
                    write: vec!["wl-copy".into()],
                    base64: false,
                    install: Some("wl-clipboard"),
                })
            } else {
                Some(ClipboardTool {
                    read: Vec::new(),
                    write: Vec::new(),
                    base64: false,
                    install: Some("wl-clipboard"),
                })
            }
        }
        LinuxSession::X11 { .. } => {
            if find_on_path("xclip").is_some() {
                Some(ClipboardTool {
                    read: vec!["xclip".into(), "-selection".into(), "clipboard".into(), "-o".into()],
                    write: vec!["xclip".into(), "-selection".into(), "clipboard".into(), "-i".into()],
                    base64: false,
                    install: Some("xclip"),
                })
            } else if find_on_path("xsel").is_some() {
                Some(ClipboardTool {
                    read: vec!["xsel".into(), "--clipboard".into(), "--output".into()],
                    write: vec!["xsel".into(), "--clipboard".into(), "--input".into()],
                    base64: false,
                    install: Some("xsel"),
                })
            } else {
                Some(ClipboardTool {
                    read: Vec::new(),
                    write: Vec::new(),
                    base64: false,
                    install: Some("xclip"),
                })
            }
        }
    }
}

fn clipboard_support_for_platform(plat: &str, session: Option<&LinuxSession>) -> Value {
    let tool = clipboard_tool_for_platform(plat, session);
    if tool
        .as_ref()
        .is_some_and(|t| !t.read.is_empty() && !t.write.is_empty())
    {
        return json!({ "available": true, "action": Value::Null });
    }
    let action = tool
        .and_then(|t| t.install)
        .and_then(linux_install_action)
        .unwrap_or(Value::Null);
    json!({ "available": false, "action": action })
}

fn truncate_clipboard_utf16(text: &str, max_utf16: usize) -> String {
    let mut units = 0usize;
    let mut end = 0usize;
    for (idx, ch) in text.char_indices() {
        let need = ch.len_utf16();
        if units + need > max_utf16 {
            return text[..end].to_string();
        }
        units += need;
        end = idx + ch.len_utf8();
    }
    text.to_string()
}

fn decode_clipboard_output(stdout: &[u8], base64: bool) -> Option<String> {
    let raw = String::from_utf8_lossy(stdout);
    let text = if base64 {
        use base64::Engine as _;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .ok()?;
        let decoded = String::from_utf8_lossy(&bytes).into_owned();
        if decoded.is_empty() {
            return None;
        }
        decoded
    } else {
        raw.into_owned()
    };
    Some(truncate_clipboard_utf16(&text, MAX_CLIPBOARD_CHARS))
}

pub async fn read_host_clipboard() -> Option<String> {
    let session = detect_linux_session();
    let tool = clipboard_tool(session.as_ref())?;
    if tool.read.is_empty() {
        return None;
    }
    let mut cmd = Command::new(&tool.read[0]);
    cmd.args(&tool.read[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .envs(clipboard_locale_env(node_platform()).iter().copied());
    if let Some(ref s) = session {
        for (k, v) in linux_session_env(s) {
            cmd.env(k, v);
        }
    }
    // `powershell.exe` on Windows: no console window flashing on every clipboard sync.
    crate::hidden_spawn::hide(cmd.as_std_mut());
    let out = tokio::time::timeout(CLIPBOARD_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    decode_clipboard_output(&out.stdout, tool.base64)
}

async fn write_clipboard_with_tool(
    tool: &ClipboardTool,
    session: Option<&LinuxSession>,
    text: &str,
    timeout: Duration,
) -> bool {
    if tool.write.is_empty() {
        return false;
    }
    if tool.base64 && (text.is_empty() || text.encode_utf16().count() > MAX_CLIPBOARD_CHARS) {
        return false;
    }
    let payload = if tool.base64 {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .encode(text.as_bytes())
            .into_bytes()
    } else {
        text.as_bytes().to_vec()
    };
    let mut cmd = Command::new(&tool.write[0]);
    cmd.args(&tool.write[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .envs(clipboard_locale_env(node_platform()).iter().copied());
    if let Some(s) = session {
        for (k, v) in linux_session_env(s) {
            cmd.env(k, v);
        }
    }
    crate::hidden_spawn::hide(cmd.as_std_mut());
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let mut stdin = child.stdin.take();
    let outcome = tokio::time::timeout(timeout, async {
        if let Some(mut pipe) = stdin.take() {
            if pipe.write_all(&payload).await.is_err() {
                return false;
            }
            if pipe.shutdown().await.is_err() {
                return false;
            }
            drop(pipe);
        }
        matches!(child.wait().await, Ok(st) if st.success())
    })
    .await;
    match outcome {
        Ok(true) => true,
        Ok(false) | Err(_) => {
            drop(stdin);
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
            false
        }
    }
}

pub async fn write_host_clipboard(text: &str) -> bool {
    let session = detect_linux_session();
    let Some(tool) = clipboard_tool(session.as_ref()) else {
        return false;
    };
    write_clipboard_with_tool(&tool, session.as_ref(), text, CLIPBOARD_TIMEOUT).await
}

// -----------------------------------------------------------------------------
// Capabilities JSON (`GET /api/remote-desktop/capabilities`), macOS displays &
// TCC permissions (`remote-desktop-displays.ts`, `remote-desktop-macos-permissions.ts`)
// -----------------------------------------------------------------------------

pub(crate) const MAC_SCREEN_RECORDING_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
pub(crate) const MAC_ACCESSIBILITY_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

#[cfg(any(target_os = "macos", test))]
pub(crate) const DARWIN_DISPLAYS_JXA_SCRIPT: &str = concat!(
    "ObjC.import(\"AppKit\"); ObjC.import(\"CoreGraphics\"); JSON.stringify($.NSScreen.screens.js.map(s => { ",
    "const id = s.deviceDescription.objectForKey(\"NSScreenNumber\").unsignedIntValue; const b = $.CGDisplayBounds(id); ",
    "return { id, name: s.localizedName.js, x: b.origin.x, y: b.origin.y }; }))",
);

#[cfg(any(target_os = "macos", test))]
pub(crate) fn darwin_displays_jxa_command() -> (&'static str, [&'static str; 4]) {
    ("osascript", ["-l", "JavaScript", "-e", DARWIN_DISPLAYS_JXA_SCRIPT])
}

pub(crate) fn mac_permission_settings_url(id: &str) -> Option<&'static str> {
    match id {
        "screen-recording" => Some(MAC_SCREEN_RECORDING_SETTINGS_URL),
        "accessibility" => Some(MAC_ACCESSIBILITY_SETTINGS_URL),
        _ => None,
    }
}

pub(crate) fn mac_open_settings_command(id: &str) -> Option<(&'static str, [&'static str; 1])> {
    mac_permission_settings_url(id).map(|url| ("open", [url]))
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DarwinDisplayMeta {
    pub id: u32,
    pub name: Option<String>,
    pub x: i32,
    pub y: i32,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DarwinActiveDisplay {
    pub id: u32,
    pub primary: bool,
    pub width: u32,
    pub height: u32,
}

#[cfg(any(target_os = "macos", test))]
fn json_u32(v: &Value) -> Option<u32> {
    if let Some(n) = v.as_u64() {
        u32::try_from(n).ok()
    } else if let Some(f) = v.as_f64() {
        if f.is_finite() && f >= 0.0 && f <= u32::MAX as f64 {
            Some(f as u32)
        } else {
            None
        }
    } else {
        None
    }
}

#[cfg(any(target_os = "macos", test))]
fn json_i32(v: &Value) -> Option<i32> {
    if let Some(n) = v.as_i64() {
        i32::try_from(n).ok()
    } else if let Some(f) = v.as_f64() {
        if f.is_finite() && f >= i32::MIN as f64 && f <= i32::MAX as f64 {
            Some(f as i32)
        } else {
            None
        }
    } else {
        None
    }
}

/// Parses stdout from `osascript -l JavaScript` (`remote-desktop-displays.ts:118`).
/// Any parse failure or non-array output falls back to an empty list so callers fall back
/// to `"Display N"` labels and `(0, 0)` origins.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_darwin_display_meta(stdout: &str) -> Vec<DarwinDisplayMeta> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(trimmed) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj.get("id").and_then(json_u32) else {
            continue;
        };
        let name = obj.get("name").and_then(Value::as_str).map(str::to_owned);
        let x = obj.get("x").and_then(json_i32).unwrap_or(0);
        let y = obj.get("y").and_then(json_i32).unwrap_or(0);
        out.push(DarwinDisplayMeta { id, name, x, y });
    }
    out
}

/// Combines CoreGraphics active display metrics with optional JXA metadata (`listDarwinDisplays`).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn assemble_darwin_displays(
    active: &[DarwinActiveDisplay],
    meta: &[DarwinDisplayMeta],
) -> Vec<RemoteDisplay> {
    active
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let m = meta.iter().find(|x| x.id == d.id);
            RemoteDisplay {
                id: d.id.to_string(),
                label: m
                    .and_then(|x| x.name.clone())
                    .unwrap_or_else(|| format!("Display {}", i + 1)),
                primary: d.primary,
                x: m.map_or(0, |x| x.x),
                y: m.map_or(0, |x| x.y),
                width: d.width,
                height: d.height,
                capture_index: i,
            }
        })
        .collect()
}

#[cfg(target_os = "macos")]
mod darwin_native {
    use super::{
        assemble_darwin_displays, darwin_displays_jxa_command, parse_darwin_display_meta,
        DarwinActiveDisplay, RemoteDisplay,
    };
    use std::{
        ffi::c_void,
        os::raw::c_char,
        process::{Command as StdCommand, Stdio},
        sync::{Mutex, OnceLock},
        time::{Duration, Instant},
    };

    const RTLD_LAZY: i32 = 0x1;
    const DISPLAY_CACHE_TTL: Duration = Duration::from_secs(5);

    extern "C" {
        fn dlopen(filename: *const c_char, flag: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    type BoolU8Fn = extern "C" fn() -> u8;
    type CgGetActiveDisplayListFn = extern "C" fn(u32, *mut u32, *mut u32) -> i32;
    type CgDisplayDimFn = extern "C" fn(u32) -> usize;
    type CgDisplayIsMainFn = extern "C" fn(u32) -> u32;

    #[derive(Clone, Copy)]
    struct PermissionFns {
        preflight_screen: Option<BoolU8Fn>,
        request_screen: Option<BoolU8Fn>,
        ax_trusted: Option<BoolU8Fn>,
    }

    #[derive(Clone, Copy)]
    struct DisplayFns {
        get_active_list: Option<CgGetActiveDisplayListFn>,
        pixels_wide: Option<CgDisplayDimFn>,
        pixels_high: Option<CgDisplayDimFn>,
        is_main: Option<CgDisplayIsMainFn>,
    }

    fn permission_fns() -> PermissionFns {
        static FUNCS: OnceLock<PermissionFns> = OnceLock::new();
        *FUNCS.get_or_init(|| unsafe {
            let cg = dlopen(
                b"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics\0"
                    .as_ptr()
                    .cast(),
                RTLD_LAZY,
            );
            let preflight_screen = if cg.is_null() {
                None
            } else {
                let sym = dlsym(cg, b"CGPreflightScreenCaptureAccess\0".as_ptr().cast());
                (!sym.is_null()).then(|| std::mem::transmute::<*mut c_void, BoolU8Fn>(sym))
            };
            let request_screen = if cg.is_null() {
                None
            } else {
                let sym = dlsym(cg, b"CGRequestScreenCaptureAccess\0".as_ptr().cast());
                (!sym.is_null()).then(|| std::mem::transmute::<*mut c_void, BoolU8Fn>(sym))
            };
            let ax = dlopen(
                b"/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices\0"
                    .as_ptr()
                    .cast(),
                RTLD_LAZY,
            );
            let ax_trusted = if ax.is_null() {
                None
            } else {
                let sym = dlsym(ax, b"AXIsProcessTrusted\0".as_ptr().cast());
                (!sym.is_null()).then(|| std::mem::transmute::<*mut c_void, BoolU8Fn>(sym))
            };
            PermissionFns {
                preflight_screen,
                request_screen,
                ax_trusted,
            }
        })
    }

    fn display_fns() -> DisplayFns {
        static FUNCS: OnceLock<DisplayFns> = OnceLock::new();
        *FUNCS.get_or_init(|| unsafe {
            let cg = dlopen(
                b"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics\0"
                    .as_ptr()
                    .cast(),
                RTLD_LAZY,
            );
            if cg.is_null() {
                return DisplayFns {
                    get_active_list: None,
                    pixels_wide: None,
                    pixels_high: None,
                    is_main: None,
                };
            }
            let list_sym = dlsym(cg, b"CGGetActiveDisplayList\0".as_ptr().cast());
            let wide_sym = dlsym(cg, b"CGDisplayPixelsWide\0".as_ptr().cast());
            let high_sym = dlsym(cg, b"CGDisplayPixelsHigh\0".as_ptr().cast());
            let main_sym = dlsym(cg, b"CGDisplayIsMain\0".as_ptr().cast());
            DisplayFns {
                get_active_list: (!list_sym.is_null())
                    .then(|| std::mem::transmute::<*mut c_void, CgGetActiveDisplayListFn>(list_sym)),
                pixels_wide: (!wide_sym.is_null())
                    .then(|| std::mem::transmute::<*mut c_void, CgDisplayDimFn>(wide_sym)),
                pixels_high: (!high_sym.is_null())
                    .then(|| std::mem::transmute::<*mut c_void, CgDisplayDimFn>(high_sym)),
                is_main: (!main_sym.is_null())
                    .then(|| std::mem::transmute::<*mut c_void, CgDisplayIsMainFn>(main_sym)),
            }
        })
    }

    pub(super) fn preflight_screen() -> bool {
        permission_fns().preflight_screen.is_some_and(|f| f() != 0)
    }

    pub(super) fn request_screen() -> bool {
        permission_fns().request_screen.is_some_and(|f| f() != 0)
    }

    pub(super) fn ax_trusted() -> bool {
        permission_fns().ax_trusted.is_some_and(|f| f() != 0)
    }

    pub(super) fn list_displays() -> Vec<RemoteDisplay> {
        static CACHE: OnceLock<Mutex<Option<(Instant, Vec<RemoteDisplay>)>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(None));
        if let Ok(guard) = cache.lock() {
            if let Some((at, ref displays)) = *guard {
                if at.elapsed() < DISPLAY_CACHE_TTL {
                    return displays.clone();
                }
            }
        }

        let fns = display_fns();
        let (Some(get_active_list), Some(pixels_wide), Some(pixels_high), Some(is_main)) = (
            fns.get_active_list,
            fns.pixels_wide,
            fns.pixels_high,
            fns.is_main,
        ) else {
            return Vec::new();
        };

        let mut ids = [0u32; 16];
        let mut count: u32 = 0;
        if get_active_list(ids.len() as u32, ids.as_mut_ptr(), &mut count) != 0 {
            return Vec::new();
        }
        let n = (count as usize).min(ids.len());
        let active: Vec<DarwinActiveDisplay> = ids[..n]
            .iter()
            .map(|&id| DarwinActiveDisplay {
                id,
                primary: is_main(id) != 0,
                width: pixels_wide(id).min(u32::MAX as usize) as u32,
                height: pixels_high(id).min(u32::MAX as usize) as u32,
            })
            .collect();

        let (prog, args) = darwin_displays_jxa_command();
        let meta = StdCommand::new(prog)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .map(|out| parse_darwin_display_meta(&String::from_utf8_lossy(&out.stdout)))
            .unwrap_or_default();

        let displays = assemble_darwin_displays(&active, &meta);
        if let Ok(mut guard) = cache.lock() {
            *guard = Some((Instant::now(), displays.clone()));
        }
        displays
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn mac_permission_status() -> (bool, bool) {
    (darwin_native::preflight_screen(), darwin_native::ax_trusted())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn mac_permission_status() -> (bool, bool) {
    (true, true)
}

#[cfg(target_os = "macos")]
pub(crate) fn list_darwin_displays() -> Vec<RemoteDisplay> {
    darwin_native::list_displays()
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn list_darwin_displays() -> Vec<RemoteDisplay> {
    Vec::new()
}

pub async fn build_capabilities(
    auth_enabled: bool,
    backend: &dyn HostBackend,
    helper: &super::win32_helper::service::HelperService,
) -> Value {
    let plat = node_platform();
    let (mac_perms, platform_displays) = if plat == "darwin" {
        let perms = mac_permission_status();
        let displays = tokio::task::spawn_blocking(list_darwin_displays)
            .await
            .unwrap_or_default();
        (perms, displays)
    } else if plat == "win32" {
        let displays = tokio::task::spawn_blocking(super::displays_win32::list_windows_displays)
            .await
            .unwrap_or_default();
        ((true, true), displays)
    } else {
        ((true, true), Vec::new())
    };
    let windows_rows = if plat == "win32" { windows_requirement_rows(helper).await } else { Vec::new() };
    build_capabilities_for_platform(plat, auth_enabled, backend, mac_perms, platform_displays, windows_rows).await
}

/// The `win-session` / `win-display` rows (`remote-desktop-win32-host.ts`).
#[cfg(windows)]
async fn windows_requirement_rows(helper: &super::win32_helper::service::HelperService) -> Vec<Value> {
    use super::win32_host::{snapshot_windows_host, windows_host_requirements, RealWindowsHost};
    windows_host_requirements(&snapshot_windows_host(&RealWindowsHost { helper }).await)
}

#[cfg(not(windows))]
async fn windows_requirement_rows(_helper: &super::win32_helper::service::HelperService) -> Vec<Value> {
    Vec::new()
}

async fn build_capabilities_for_platform(
    plat: &str,
    auth_enabled: bool,
    backend: &dyn HostBackend,
    mac_perms: (bool, bool),
    platform_displays: Vec<RemoteDisplay>,
    windows_rows: Vec<Value>,
) -> Value {
    let session = if plat == "linux" {
        backend.detect_session()
    } else {
        None
    };
    let platform_supported = match plat {
        "linux" => session.is_some(),
        "darwin" | "win32" => true,
        _ => false,
    };

    let (caps, encoders, audio) = tokio::join!(
        media_h264::get_ffmpeg_capabilities(),
        media_h264::working_encoders(),
        audio_support_for_platform(plat),
    );
    let ffmpeg_available = caps.ffmpeg.is_some();

    let mut requirements: Vec<Value> = Vec::new();
    let mut displays: Vec<RemoteDisplay> = if matches!(plat, "darwin" | "win32") {
        platform_displays
    } else {
        Vec::new()
    };
    let mut x11_probe: Option<X11Probe> = None;

    if platform_supported {
        let mut ff_actions = Vec::new();
        if plat == "linux" {
            if let Some(a) = linux_install_action("ffmpeg") {
                ff_actions.push(a);
            }
        } else if plat == "darwin" {
            ff_actions.push(json!({
                "kind": "terminal",
                "label": "Install with Homebrew",
                "command": "brew install ffmpeg",
            }));
        } else if plat == "win32" {
            ff_actions.push(json!({
                "kind": "install",
                "label": "Install ffmpeg",
            }));
        }
        ff_actions.push(json!({
            "kind": "link",
            "label": "Download page",
            "url": "https://ffmpeg.org/download.html",
        }));
        requirements.push(json!({
            "id": "ffmpeg",
            "ok": ffmpeg_available,
            "gates": "video",
            "title": "ffmpeg",
            "detail": "Captures and encodes the screen. PPM checks again automatically after installation.",
            "actions": ff_actions,
        }));

        if plat == "darwin" {
            let (screen_ok, accessibility_ok) = mac_perms;
            requirements.push(json!({
                "id": "screen-recording",
                "ok": screen_ok,
                "gates": "video",
                "title": "Screen Recording permission",
                "detail": "Without it macOS hands PPM a black screen. Allow the PPM process (bun) under Screen & System Audio Recording.",
                "actions": [
                    { "kind": "host", "label": "Ask macOS now", "action": "request" },
                    { "kind": "host", "label": "Open System Settings on the host", "action": "open-settings" },
                ],
            }));
            requirements.push(json!({
                "id": "accessibility",
                "ok": accessibility_ok,
                "gates": "input",
                "title": "Accessibility permission",
                "detail": "Needed to move the mouse and type. Add the PPM process (bun) under Accessibility; until then the view is read-only.",
                "actions": [
                    { "kind": "host", "label": "Open System Settings on the host", "action": "open-settings" },
                ],
            }));
        }

        if let Some(ref s) = session {
            match s {
                LinuxSession::X11 { display, .. } => {
                    let probe = backend.probe_x11(display);
                    if probe.connected {
                        displays = probe.displays.clone();
                        let actions: Vec<Value> =
                            linux_install_action(xtst_package()).into_iter().collect();
                        requirements.push(json!({
                            "id": "xtest",
                            "ok": probe.has_xtest,
                            "gates": "input",
                            "title": "XTEST extension (libXtst)",
                            "detail": "Needed to move the mouse and type on an X11 host. Without it the view is read-only.",
                            "actions": actions,
                        }));
                    } else {
                        let actions: Vec<Value> =
                            linux_install_action(x11_package()).into_iter().collect();
                        requirements.push(json!({
                            "id": "xlib",
                            "ok": false,
                            "gates": "input",
                            "title": "A reachable X server (libX11)",
                            "detail": format!(
                                "PPM could not open {display} through Xlib: either libX11 is missing, or the server refused the connection because PPM cannot read its auth cookie. The picture can still arrive while this is unmet — it is mouse, keyboard and privacy mode that need it."
                            ),
                            "actions": actions,
                        }));
                    }
                    x11_probe = Some(probe);
                }
                LinuxSession::Wayland { .. } => {
                    let gst = backend.probe_gst_elements().await;
                    let have_src = gst.launch.is_some() && gst.pipewiresrc;
                    let pw_actions: Vec<Value> = linux_install_action(gst_pipewire_packages())
                        .into_iter()
                        .collect();
                    requirements.push(json!({
                        "id": "gst-pipewire",
                        "ok": have_src,
                        "gates": "video",
                        "title": "GStreamer PipeWire capture",
                        "detail": "A Wayland compositor only shares the screen through the desktop portal, which hands back a PipeWire stream. PPM reads it with GStreamer — the same way RustDesk does. Install the tools and the PipeWire plugin, then come back; PPM re-checks automatically.",
                        "actions": pw_actions,
                    }));
                    if have_src && !gst.vah264enc && !gst.x264enc {
                        let enc_actions: Vec<Value> = linux_install_action(gst_encoder_packages())
                            .into_iter()
                            .collect();
                        requirements.push(json!({
                            "id": "gst-h264",
                            "ok": false,
                            "gates": "video",
                            "title": "A GStreamer H.264 encoder",
                            "detail": "The screen is captured but nothing can encode it. `vah264enc` uses the GPU and is much cheaper; `x264enc` is the software fallback. Installing either is enough.",
                            "actions": enc_actions,
                        }));
                    }
                    requirements.push(json!({
                        "id": "uinput",
                        "ok": backend.uinput_writable(),
                        "gates": "input",
                        "title": "Write access to /dev/uinput",
                        "detail": "Wayland has no input-injection protocol, so PPM types through a virtual input device. Add yourself to the `input` group, then log out and back in; until then the view is read-only.",
                        "actions": [{
                            "kind": "terminal",
                            "label": "Add me to the input group",
                            "command": "sudo usermod -aG input $USER",
                        }],
                    }));
                }
            }
        }
        if plat == "win32" {
            requirements.extend(windows_rows);
        }
    }

    let video_ready = platform_supported
        && requirements
            .iter()
            .filter(|r| r["gates"].as_str() == Some("video"))
            .all(|r| r["ok"].as_bool() == Some(true));
    let input_supported = match plat {
        "darwin" | "win32" => true,
        "linux" => backend.input_available(),
        _ => false,
    };
    let input_ready = input_supported
        && requirements
            .iter()
            .filter(|r| r["gates"].as_str() == Some("input"))
            .all(|r| r["ok"].as_bool() == Some(true));

    let clipboard = clipboard_support_for_platform(plat, session.as_ref());

    let privacy = if plat != "linux" {
        json!({
            "available": false,
            "reason": "Only implemented on Linux (X11) so far.",
            "canBlank": false,
        })
    } else {
        match (&session, &x11_probe) {
            (Some(LinuxSession::X11 { .. }), Some(p)) if !p.connected => json!({
                "available": false,
                "reason": "Cannot reach the host's X server.",
                "canBlank": false,
            }),
            (Some(LinuxSession::X11 { .. }), Some(p)) if !p.has_xtest => json!({
                "available": false,
                "reason": "The host's X server has no XTEST extension, so a grab would block remote input too.",
                "canBlank": false,
            }),
            (Some(LinuxSession::X11 { .. }), Some(p)) => json!({
                "available": true,
                "reason": Value::Null,
                "canBlank": p.has_dpms,
            }),
            _ => json!({
                "available": false,
                "reason": "Needs an X11 session.",
                "canBlank": false,
            }),
        }
    };

    let resolutions = if plat != "linux" {
        json!({
            "output": Value::Null,
            "modes": [],
            "reason": "Only implemented on Linux (X11) so far.",
        })
    } else {
        json!(backend.list_resolutions())
    };

    json!({
        "displays": displays,
        "encoders": encoders,
        "ffmpegAvailable": ffmpeg_available,
        "videoAvailable": video_ready,
        "inputAvailable": input_ready,
        "authRequired": auth_enabled,
        "platform": plat,
        "platformSupported": platform_supported,
        "requirements": requirements,
        "videoReady": video_ready,
        "inputReady": input_ready,
        "clipboard": clipboard,
        "audio": audio,
        "privacy": privacy,
        "showDesktop": { "available": input_ready && backend.show_desktop_available() },
        "resolutions": resolutions,
    })
}

pub fn resolve_display_with(backend: &dyn HostBackend, display_id: Option<&str>) -> Option<RemoteDisplay> {
    let list = backend.list_displays();
    if let Some(id) = display_id {
        if let Some(found) = list.iter().find(|d| d.id == id) {
            return Some(found.clone());
        }
    }
    list.iter()
        .find(|d| d.primary)
        .or_else(|| list.first())
        .cloned()
}

// -----------------------------------------------------------------------------
// Host actions, FFmpeg installer, and Windows headless helper state
// -----------------------------------------------------------------------------

pub(crate) fn run_mac_permission_action_with(
    plat: &str,
    id: &str,
    action: &str,
    request_screen: impl FnOnce() -> bool,
    preflight_screen: impl FnOnce() -> bool,
    ax_trusted: impl FnOnce() -> bool,
    open_settings: impl FnOnce(&str, &[&str]),
) -> Option<Value> {
    let (prog, args) = mac_open_settings_command(id)?;
    if action != "request" && action != "open-settings" {
        return None;
    }
    if plat != "darwin" {
        // Off darwin, TS `requestMacPermission()` and `macPermissionStatus()` both report granted
        // and never spawn `open`.
        return Some(json!({ "ok": true }));
    }
    if action == "request" {
        let ok = if id == "screen-recording" {
            request_screen()
        } else {
            ax_trusted()
        };
        return Some(json!({ "ok": ok }));
    }
    open_settings(prog, &args);
    let ok = if id == "screen-recording" {
        preflight_screen()
    } else {
        ax_trusted()
    };
    Some(json!({ "ok": ok }))
}

pub async fn run_host_action(
    id: &str,
    action: &str,
    helper: &Arc<super::win32_helper::service::HelperService>,
    lease: &Arc<super::win32_helper::lease::VirtualDisplayLease>,
) -> Option<Value> {
    if id == WIN_SESSION_ID && action == "reattach" {
        return Some(helper.run_action("Reattach").await.to_json());
    }
    if id == WIN_DISPLAY_ID && action == "display-on" {
        return Some(lease.turn_on().await.to_json());
    }
    #[cfg(target_os = "macos")]
    {
        run_mac_permission_action_with(
            "darwin",
            id,
            action,
            darwin_native::request_screen,
            darwin_native::preflight_screen,
            darwin_native::ax_trusted,
            |prog, args| {
                if let Ok(mut child) = Command::new(prog)
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    tokio::spawn(async move {
                        let _ = child.wait().await;
                    });
                }
            },
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        run_mac_permission_action_with(
            node_platform(),
            id,
            action,
            || true,
            || true,
            || true,
            |_, _| {},
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FfmpegInstallStatus {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub struct FfmpegInstallerState {
    status: Mutex<FfmpegInstallStatus>,
}

impl Default for FfmpegInstallerState {
    fn default() -> Self {
        Self {
            status: Mutex::new(FfmpegInstallStatus {
                state: "idle",
                error: None,
            }),
        }
    }
}

impl FfmpegInstallerState {
    pub fn get_status(&self) -> FfmpegInstallStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn start(&self) -> Result<FfmpegInstallStatus, String> {
        if node_platform() != "win32" {
            return Err("Automatic FFmpeg installation is only supported on Windows.".into());
        }
        let mut g = self.status.lock().unwrap();
        if g.state == "installing" {
            return Ok(g.clone());
        }
        if media_h264::find_ffmpeg_binary("ffmpeg").is_some() {
            g.state = "installed";
            g.error = None;
            return Ok(g.clone());
        }
        g.state = "installing";
        g.error = None;
        Ok(g.clone())
    }
}

// Keep unused imports clean across targets
#[allow(dead_code)]
fn _keep_c_types(_: c_uchar, _: c_uint) {}

#[cfg(test)]
mod darwin_caps_tests {
    use super::*;

    #[tokio::test]
    async fn darwin_capabilities_match_ts_shape_requirements_privacy_and_resolutions() {
        let backend = super::super::backend::SystemHostBackend;
        let sample_displays = vec![RemoteDisplay {
            id: "69733248".into(),
            label: "Built-in Retina Display".into(),
            primary: true,
            x: 0,
            y: 0,
            width: 3456,
            height: 2234,
            capture_index: 0,
        }];
        let caps = build_capabilities_for_platform("darwin", true, &backend, (false, false), sample_displays.clone(), Vec::new()).await;
        assert_eq!(caps["platform"], "darwin");
        assert_eq!(caps["platformSupported"], true);
        assert_eq!(caps["videoReady"], false);
        assert_eq!(caps["videoAvailable"], false);
        assert_eq!(caps["inputReady"], false);
        assert_eq!(caps["inputAvailable"], false);
        assert_eq!(
            caps["displays"],
            json!([{
                "id": "69733248",
                "label": "Built-in Retina Display",
                "primary": true,
                "x": 0,
                "y": 0,
                "width": 3456,
                "height": 2234,
                "captureIndex": 0,
            }])
        );
        assert_eq!(
            caps["audio"],
            json!({
                "available": false,
                "reason": "macOS has no system-audio input — install a loopback driver such as BlackHole.",
            })
        );
        assert_eq!(
            caps["privacy"],
            json!({
                "available": false,
                "reason": "Only implemented on Linux (X11) so far.",
                "canBlank": false,
            })
        );
        assert_eq!(
            caps["resolutions"],
            json!({
                "output": null,
                "modes": [],
                "reason": "Only implemented on Linux (X11) so far.",
            })
        );
        let reqs = caps["requirements"].as_array().unwrap();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0]["id"], "ffmpeg");
        assert_eq!(reqs[0]["actions"][0]["command"], "brew install ffmpeg");
        assert_eq!(reqs[1]["id"], "screen-recording");
        assert_eq!(reqs[1]["ok"], false);
        assert_eq!(reqs[1]["gates"], "video");
        assert_eq!(reqs[2]["id"], "accessibility");
        assert_eq!(reqs[2]["ok"], false);
        assert_eq!(reqs[2]["gates"], "input");

        // When TCC grants are present, inputReady becomes true and screen-recording is ok.
        let granted = build_capabilities_for_platform("darwin", true, &backend, (true, true), sample_displays, Vec::new()).await;
        assert_eq!(granted["inputReady"], true);
        assert_eq!(granted["inputAvailable"], true);
        assert_eq!(granted["requirements"][1]["ok"], true);
        assert_eq!(granted["requirements"][2]["ok"], true);
    }

    #[test]
    fn darwin_displays_jxa_command_parsing_and_fallback_match_ts() {
        let (prog, args) = darwin_displays_jxa_command();
        assert_eq!(prog, "osascript");
        assert_eq!(args[0], "-l");
        assert_eq!(args[1], "JavaScript");
        assert_eq!(args[2], "-e");
        assert_eq!(
            args[3],
            "ObjC.import(\"AppKit\"); ObjC.import(\"CoreGraphics\"); JSON.stringify($.NSScreen.screens.js.map(s => { const id = s.deviceDescription.objectForKey(\"NSScreenNumber\").unsignedIntValue; const b = $.CGDisplayBounds(id); return { id, name: s.localizedName.js, x: b.origin.x, y: b.origin.y }; }))"
        );

        // Recorded JXA output with primary + secondary negative-origin external display.
        let jxa_stdout = r#"[{"id":69733248,"name":"Built-in Retina Display","x":0,"y":0},{"id":4128832,"name":"LG ULTRAWIDE","x":-3440,"y":120}]"#;
        let meta = parse_darwin_display_meta(jxa_stdout);
        let active = vec![
            DarwinActiveDisplay { id: 69733248, primary: true, width: 3456, height: 2234 },
            DarwinActiveDisplay { id: 4128832, primary: false, width: 3440, height: 1440 },
        ];
        let displays = assemble_darwin_displays(&active, &meta);
        assert_eq!(
            displays,
            vec![
                RemoteDisplay {
                    id: "69733248".into(),
                    label: "Built-in Retina Display".into(),
                    primary: true,
                    x: 0,
                    y: 0,
                    width: 3456,
                    height: 2234,
                    capture_index: 0,
                },
                RemoteDisplay {
                    id: "4128832".into(),
                    label: "LG ULTRAWIDE".into(),
                    primary: false,
                    x: -3440,
                    y: 120,
                    width: 3440,
                    height: 1440,
                    capture_index: 1,
                },
            ]
        );
        // Serialized JSON matches TS RemoteDisplay camelCase keys exactly.
        assert_eq!(
            serde_json::to_value(&displays[1]).unwrap(),
            json!({
                "id": "4128832",
                "label": "LG ULTRAWIDE",
                "primary": false,
                "x": -3440,
                "y": 120,
                "width": 3440,
                "height": 1440,
                "captureIndex": 1,
            })
        );

        // JXA error / empty / malformed output falls back to "Display N" and origin (0, 0).
        for bad in ["", "   \n", "execution error: AppKit unavailable", "{\"not\":\"array\"}"] {
            assert!(parse_darwin_display_meta(bad).is_empty(), "bad stdout must fall back: {bad:?}");
        }
        let fallback = assemble_darwin_displays(&active, &parse_darwin_display_meta("not json"));
        assert_eq!(fallback[0].label, "Display 1");
        assert_eq!((fallback[0].x, fallback[0].y, fallback[0].capture_index), (0, 0, 0));
        assert_eq!(fallback[1].label, "Display 2");
        assert_eq!((fallback[1].x, fallback[1].y, fallback[1].capture_index), (0, 0, 1));
    }

    #[test]
    fn darwin_permission_actions_match_ts_commands_and_dispatch() {
        assert_eq!(
            mac_open_settings_command("screen-recording"),
            Some(("open", [MAC_SCREEN_RECORDING_SETTINGS_URL]))
        );
        assert_eq!(
            mac_open_settings_command("accessibility"),
            Some(("open", [MAC_ACCESSIBILITY_SETTINGS_URL]))
        );
        assert_eq!(mac_open_settings_command("unknown"), None);

        // Screen Recording request invokes CGRequestScreenCaptureAccess (not open, not preflight).
        let mut opened: Vec<(String, Vec<String>)> = Vec::new();
        let mut req_called = false;
        let res = run_mac_permission_action_with(
            "darwin",
            "screen-recording",
            "request",
            || { req_called = true; true },
            || panic!("preflight must not run on screen-recording request"),
            || panic!("ax_trusted must not run on screen-recording request"),
            |p, a| opened.push((p.into(), a.iter().map(|s| (*s).into()).collect())),
        );
        assert_eq!(res, Some(json!({ "ok": true })));
        assert!(req_called);
        assert!(opened.is_empty());

        // Accessibility request returns AXIsProcessTrusted directly (matches TS).
        let mut ax_called = false;
        let res = run_mac_permission_action_with(
            "darwin",
            "accessibility",
            "request",
            || panic!("request_screen must not run on accessibility request"),
            || panic!("preflight must not run on accessibility request"),
            || { ax_called = true; false },
            |p, a| opened.push((p.into(), a.iter().map(|s| (*s).into()).collect())),
        );
        assert_eq!(res, Some(json!({ "ok": false })));
        assert!(ax_called);
        assert!(opened.is_empty());

        // open-settings spawns `open <deep-link>` and returns current grant state.
        let res = run_mac_permission_action_with(
            "darwin",
            "screen-recording",
            "open-settings",
            || panic!("request_screen must not run on open-settings"),
            || false,
            || panic!("ax_trusted must not run on screen-recording open-settings"),
            |p, a| opened.push((p.into(), a.iter().map(|s| (*s).into()).collect())),
        );
        assert_eq!(res, Some(json!({ "ok": false })));
        assert_eq!(opened, vec![("open".into(), vec![MAC_SCREEN_RECORDING_SETTINGS_URL.into()])]);

        opened.clear();
        let res = run_mac_permission_action_with(
            "darwin",
            "accessibility",
            "open-settings",
            || panic!("request_screen must not run on accessibility open-settings"),
            || panic!("preflight must not run on accessibility open-settings"),
            || true,
            |p, a| opened.push((p.into(), a.iter().map(|s| (*s).into()).collect())),
        );
        assert_eq!(res, Some(json!({ "ok": true })));
        assert_eq!(opened, vec![("open".into(), vec![MAC_ACCESSIBILITY_SETTINGS_URL.into()])]);

        // Off-darwin (Linux/Windows) returns { ok: true } without invoking darwin hooks or `open`.
        opened.clear();
        assert_eq!(
            run_mac_permission_action_with(
                "linux",
                "screen-recording",
                "open-settings",
                || panic!("must not call darwin hook on linux"),
                || panic!("must not call darwin hook on linux"),
                || panic!("must not call darwin hook on linux"),
                |p, a| opened.push((p.into(), a.iter().map(|s| (*s).into()).collect())),
            ),
            Some(json!({ "ok": true }))
        );
        assert!(opened.is_empty());

        // Unknown id or action returns None (route answers 404).
        assert_eq!(
            run_mac_permission_action_with("darwin", "ffmpeg", "request", || true, || true, || true, |_, _| {}),
            None
        );
        assert_eq!(
            run_mac_permission_action_with("darwin", "accessibility", "reattach", || true, || true, || true, |_, _| {}),
            None
        );
    }
}

#[cfg(test)]
mod win32_caps_tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn win32_capabilities_match_ts_shape_displays_ffmpeg_clipboard_audio_privacy_resolutions() {
        let backend = super::super::backend::SystemHostBackend;
        let sample_displays = vec![
            RemoteDisplay {
                id: r"\\.\DISPLAY1".into(),
                label: "Display 1".into(),
                primary: true,
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                capture_index: 0,
            },
            RemoteDisplay {
                id: r"\\.\DISPLAY2".into(),
                label: "Display 2".into(),
                primary: false,
                x: -2560,
                y: 0,
                width: 2560,
                height: 1440,
                capture_index: 1,
            },
        ];

        let caps =
            build_capabilities_for_platform("win32", true, &backend, (true, true), sample_displays, Vec::new())
                .await;
        assert_eq!(caps["platform"], "win32");
        assert_eq!(caps["platformSupported"], true);
        assert_eq!(caps["authRequired"], true);
        assert_eq!(
            caps["displays"],
            json!([
                {
                    "id": r"\\.\DISPLAY1",
                    "label": "Display 1",
                    "primary": true,
                    "x": 0,
                    "y": 0,
                    "width": 1920,
                    "height": 1080,
                    "captureIndex": 0,
                },
                {
                    "id": r"\\.\DISPLAY2",
                    "label": "Display 2",
                    "primary": false,
                    "x": -2560,
                    "y": 0,
                    "width": 2560,
                    "height": 1440,
                    "captureIndex": 1,
                },
            ])
        );
        let reqs = caps["requirements"].as_array().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0]["id"], "ffmpeg");
        assert_eq!(reqs[0]["gates"], "video");
        assert_eq!(
            reqs[0]["actions"],
            json!([
                { "kind": "install", "label": "Install ffmpeg" },
                { "kind": "link", "label": "Download page", "url": "https://ffmpeg.org/download.html" },
            ])
        );
        assert_eq!(caps["videoReady"], reqs[0]["ok"]);
        assert_eq!(caps["videoAvailable"], reqs[0]["ok"]);
        assert_eq!(caps["inputReady"], true);
        assert_eq!(caps["inputAvailable"], true);
        assert_eq!(caps["clipboard"], json!({ "available": true, "action": null }));
        assert_eq!(
            caps["audio"],
            json!({
                "available": false,
                "reason": "Windows has no loopback capture ffmpeg can use — enable \"Stereo Mix\" in Sound settings, or install a virtual audio cable.",
            })
        );
        assert_eq!(
            caps["privacy"],
            json!({
                "available": false,
                "reason": "Only implemented on Linux (X11) so far.",
                "canBlank": false,
            })
        );
        assert_eq!(
            caps["resolutions"],
            json!({
                "output": null,
                "modes": [],
                "reason": "Only implemented on Linux (X11) so far.",
            })
        );

        let tool = clipboard_tool_for_platform("win32", None).expect("win32 clipboard tool");
        assert!(tool.base64);
        assert_eq!(tool.install, None);
        assert_eq!(tool.read[0], "powershell");
        assert!(tool.read.last().unwrap().contains("Get-Clipboard -Raw"));
        assert_eq!(tool.write[0], "powershell");
        assert!(tool.write.last().unwrap().contains("Set-Clipboard -Value"));

        assert_eq!(clipboard_locale_env("darwin"), &[("LANG", "en_US.UTF-8"), ("LC_CTYPE", "en_US.UTF-8")]);
        assert!(clipboard_locale_env("linux").is_empty() && clipboard_locale_env("win32").is_empty());

        // Unsupported platforms stay unsupported.
        let freebsd =
            build_capabilities_for_platform("freebsd", true, &backend, (true, true), Vec::new(), vec![json!({ "id": "win-session" })])
                .await;
        assert_eq!(freebsd["platformSupported"], false);
        assert_eq!(freebsd["requirements"], json!([]));
        assert_eq!(freebsd["displays"], json!([]));
        assert_eq!(freebsd["videoReady"], false);
        assert_eq!(freebsd["inputReady"], false);
    }

    /// The Windows checklist rows follow ffmpeg, as `remoteDesktopReadiness` pushes them, and gate
    /// video like any other row.
    #[tokio::test]
    async fn win32_rows_follow_ffmpeg_and_gate_video() {
        let backend = super::super::backend::SystemHostBackend;
        let rows = vec![
            json!({ "id": WIN_SESSION_ID, "ok": true, "gates": "video" }),
            json!({ "id": WIN_DISPLAY_ID, "ok": false, "gates": "video" }),
        ];
        let caps = build_capabilities_for_platform("win32", true, &backend, (true, true), Vec::new(), rows).await;
        let ids: Vec<&str> = caps["requirements"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["ffmpeg", WIN_SESSION_ID, WIN_DISPLAY_ID]);
        assert_eq!(caps["videoReady"], false);
    }

    #[test]
    fn clipboard_read_bounds_non_bmp_text_by_utf16_code_units() {
        use base64::Engine as _;

        // 32,769 emoji = 65,538 UTF-16 code units; must truncate to 32,768 emoji (65,536 units).
        let emoji_over = "😀".repeat(32_769);
        assert_eq!(emoji_over.encode_utf16().count(), 65_538);
        let b64 = format!(
            "{}\r\n",
            base64::engine::general_purpose::STANDARD.encode(emoji_over.as_bytes())
        );
        let decoded = decode_clipboard_output(b64.as_bytes(), true).expect("base64 clipboard");
        assert_eq!(decoded.chars().count(), 32_768);
        assert_eq!(decoded.encode_utf16().count(), MAX_CLIPBOARD_CHARS);

        // Plain (non-base64) path enforces the same UTF-16 bound.
        let plain = decode_clipboard_output(emoji_over.as_bytes(), false).expect("plain clipboard");
        assert_eq!(plain.chars().count(), 32_768);
        assert_eq!(plain.encode_utf16().count(), MAX_CLIPBOARD_CHARS);

        // Boundary where a surrogate pair would straddle unit 65,536 keeps valid UTF-8 <= 65,536.
        let straddle = format!("a{}", "😀".repeat(32_768));
        assert_eq!(straddle.encode_utf16().count(), 65_537);
        let bounded = truncate_clipboard_utf16(&straddle, MAX_CLIPBOARD_CHARS);
        assert_eq!(bounded.chars().count(), 32_768); // 'a' + 32,767 emoji
        assert_eq!(bounded.encode_utf16().count(), 65_535);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn clipboard_write_enforces_single_deadline_on_stalled_helper_and_fails_on_broken_pipe() {
        // 32,768 emoji = 65,536 UTF-16 units (valid max), 131 KiB UTF-8 -> ~175 KiB base64 payload,
        // larger than the OS pipe buffer so write_all blocks if the helper never reads stdin.
        let large_valid = "😀".repeat(32_768);
        assert_eq!(large_valid.encode_utf16().count(), MAX_CLIPBOARD_CHARS);

        let stalled_tool = ClipboardTool {
            read: Vec::new(),
            write: vec!["sh".into(), "-c".into(), "sleep 30".into()],
            base64: true,
            install: None,
        };
        let start = Instant::now();
        let ok = write_clipboard_with_tool(
            &stalled_tool,
            None,
            &large_valid,
            Duration::from_millis(200),
        )
        .await;
        assert!(!ok, "stalled helper must time out and return false");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "stalled helper exceeded deadline: {:?}",
            start.elapsed()
        );

        // Helper that exits 0 without consuming stdin causes a broken pipe -> must return false.
        let closed_stdin_tool = ClipboardTool {
            read: Vec::new(),
            write: vec!["sh".into(), "-c".into(), "exit 0".into()],
            base64: true,
            install: None,
        };
        let ok = write_clipboard_with_tool(
            &closed_stdin_tool,
            None,
            &large_valid,
            Duration::from_secs(2),
        )
        .await;
        assert!(!ok, "broken pipe on stdin must return false even if helper exits 0");

        // Helper that consumes stdin succeeds and receives exact UTF-8 base64 payload.
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let dest = tmp.path().to_string_lossy().into_owned();
        let ok_tool = ClipboardTool {
            read: Vec::new(),
            write: vec!["sh".into(), "-c".into(), "cat > \"$1\"".into(), "_".into(), dest],
            base64: true,
            install: None,
        };
        let sample = "hello 😀 tiếng Việt";
        let ok = write_clipboard_with_tool(&ok_tool, None, sample, Duration::from_secs(2)).await;
        assert!(ok, "healthy helper must return true");
        let written = std::fs::read(tmp.path()).unwrap();
        assert_eq!(decode_clipboard_output(&written, true).as_deref(), Some(sample));
    }
}
