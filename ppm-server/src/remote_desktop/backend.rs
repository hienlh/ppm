//! Real Linux host backends (X11 XTEST input, X11 privacy grabs + DPMS, X11 XRandR resolution
//! switching, Wayland `/dev/uinput` input, Wayland `org.freedesktop.portal.ScreenCast` over
//! `libdbus-1.so.3`, GStreamer Wayland capture argv) behind an injectable `HostBackend` trait
//! so tests can exercise every success & error path with a disposable fake backend without
//! touching the real desktop.
use super::{
    host::{detect_linux_session, probe_x11, HostResolutions, LinuxSession, RemoteDisplay, X11Probe},
    quality::{QualityPreset, DEFAULT_FPS},
};
#[cfg(any(target_os = "linux", all(unix, test)))]
use std::fs;
#[cfg(any(target_os = "linux", test))]
use std::{sync::Arc, time::Duration};
use std::{
    env,
    future::Future,
    path::Path,
    pin::Pin,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};
use tokio::process::Command;

// -----------------------------------------------------------------------------
// Evdev key map (`remote-desktop-evdev-key-map.ts`)
// -----------------------------------------------------------------------------

#[cfg(target_os = "linux")]
pub const X11_KEYCODE_OFFSET: u32 = 8;
#[cfg(target_os = "linux")]
pub const MODIFIER_EVDEV_CODES: &[u16] = &[42, 54, 29, 97, 56, 100, 125, 126];

#[cfg(any(target_os = "linux", test))]
pub fn code_to_evdev(code: &str) -> Option<u16> {
    Some(match code {
        "Escape" => 1,
        "Digit1" => 2,
        "Digit2" => 3,
        "Digit3" => 4,
        "Digit4" => 5,
        "Digit5" => 6,
        "Digit6" => 7,
        "Digit7" => 8,
        "Digit8" => 9,
        "Digit9" => 10,
        "Digit0" => 11,
        "Minus" => 12,
        "Equal" => 13,
        "Backspace" => 14,
        "Tab" => 15,
        "KeyQ" => 16,
        "KeyW" => 17,
        "KeyE" => 18,
        "KeyR" => 19,
        "KeyT" => 20,
        "KeyY" => 21,
        "KeyU" => 22,
        "KeyI" => 23,
        "KeyO" => 24,
        "KeyP" => 25,
        "BracketLeft" => 26,
        "BracketRight" => 27,
        "Enter" => 28,
        "ControlLeft" => 29,
        "KeyA" => 30,
        "KeyS" => 31,
        "KeyD" => 32,
        "KeyF" => 33,
        "KeyG" => 34,
        "KeyH" => 35,
        "KeyJ" => 36,
        "KeyK" => 37,
        "KeyL" => 38,
        "Semicolon" => 39,
        "Quote" => 40,
        "Backquote" => 41,
        "ShiftLeft" => 42,
        "Backslash" => 43,
        "KeyZ" => 44,
        "KeyX" => 45,
        "KeyC" => 46,
        "KeyV" => 47,
        "KeyB" => 48,
        "KeyN" => 49,
        "KeyM" => 50,
        "Comma" => 51,
        "Period" => 52,
        "Slash" => 53,
        "ShiftRight" => 54,
        "NumpadMultiply" => 55,
        "AltLeft" => 56,
        "Space" => 57,
        "CapsLock" => 58,
        "F1" => 59,
        "F2" => 60,
        "F3" => 61,
        "F4" => 62,
        "F5" => 63,
        "F6" => 64,
        "F7" => 65,
        "F8" => 66,
        "F9" => 67,
        "F10" => 68,
        "NumLock" => 69,
        "ScrollLock" => 70,
        "Numpad7" => 71,
        "Numpad8" => 72,
        "Numpad9" => 73,
        "NumpadSubtract" => 74,
        "Numpad4" => 75,
        "Numpad5" => 76,
        "Numpad6" => 77,
        "NumpadAdd" => 78,
        "Numpad1" => 79,
        "Numpad2" => 80,
        "Numpad3" => 81,
        "Numpad0" => 82,
        "NumpadDecimal" => 83,
        "IntlBackslash" => 86,
        "F11" => 87,
        "F12" => 88,
        "IntlRo" => 89,
        "NumpadEnter" => 96,
        "ControlRight" => 97,
        "NumpadDivide" => 98,
        "PrintScreen" => 99,
        "AltRight" => 100,
        "Home" => 102,
        "ArrowUp" => 103,
        "PageUp" => 104,
        "ArrowLeft" => 105,
        "ArrowRight" => 106,
        "End" => 107,
        "ArrowDown" => 108,
        "PageDown" => 109,
        "Insert" => 110,
        "Delete" => 111,
        "Pause" => 119,
        "IntlYen" => 124,
        "MetaLeft" => 125,
        "MetaRight" => 126,
        "ContextMenu" => 127,
        "F13" => 183,
        "F14" => 184,
        "F15" => 185,
        "F16" => 186,
        "F17" => 187,
        "F18" => 188,
        "F19" => 189,
        "F20" => 190,
        "F21" => 191,
        "F22" => 192,
        "F23" => 193,
        "F24" => 194,
        _ => return None,
    })
}

#[cfg(target_os = "linux")]
pub const ALL_EVDEV_CODES: &[u16] = &[
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26,
    27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50,
    51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74,
    75, 76, 77, 78, 79, 80, 81, 82, 83, 86, 87, 88, 89, 96, 97, 98, 99, 100, 102, 103, 104, 105,
    106, 107, 108, 109, 110, 111, 119, 124, 125, 126, 127, 183, 184, 185, 186, 187, 188, 189, 190,
    191, 192, 193, 194,
];

// -----------------------------------------------------------------------------
// Wayland GStreamer capture argv (`remote-desktop-capture-wayland.ts`)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct GstElements {
    pub launch: Option<String>,
    pub pipewiresrc: bool,
    pub vapostproc: bool,
    pub vah264enc: bool,
    pub x264enc: bool,
}

pub fn bitrate_kbps(bitrate: &str) -> u32 {
    let t = bitrate.trim();
    if t.is_empty() {
        return 1000;
    }
    let last = t.as_bytes()[t.len() - 1];
    let (num_str, mult) = match last {
        b'm' | b'M' => (&t[..t.len() - 1], 1000.0),
        b'k' | b'K' => (&t[..t.len() - 1], 1.0),
        _ => (t, 0.001),
    };
    match num_str.trim().parse::<f64>() {
        Ok(n) if n.is_finite() => (n * mult).round().max(1.0) as u32,
        _ => 1000,
    }
}

pub fn build_wayland_capture_args(
    node_id: u32,
    els: &GstElements,
    preset: &QualityPreset,
) -> (String, Vec<String>) {
    let fps = preset.fps.max(1);
    let kbps = bitrate_kbps(&preset.bitrate);
    let launch = els
        .launch
        .clone()
        .unwrap_or_else(|| "gst-launch-1.0".to_string());
    let gpu = els.vapostproc && els.vah264enc;
    let mut args = vec![
        "-q".into(),
        "pipewiresrc".into(),
        format!("path={node_id}"),
        "!".into(),
        "video/x-raw".into(),
        "!".into(),
        "videorate".into(),
        "!".into(),
        format!("video/x-raw,framerate={fps}/1"),
        "!".into(),
    ];
    if gpu {
        args.extend([
            "vapostproc".into(),
            "!".into(),
            "video/x-raw(memory:VAMemory),format=NV12".into(),
            "!".into(),
            "vah264enc".into(),
            format!("bitrate={kbps}"),
            format!("key-int-max={fps}"),
        ]);
    } else {
        args.extend([
            "videoconvert".into(),
            "!".into(),
            "video/x-raw,format=I420".into(),
            "!".into(),
            "x264enc".into(),
            format!("bitrate={kbps}"),
            format!("key-int-max={fps}"),
            "tune=zerolatency".into(),
            "speed-preset=veryfast".into(),
        ]);
    }
    args.extend([
        "!".into(),
        "video/x-h264,stream-format=byte-stream,alignment=au".into(),
        "!".into(),
        "fdsink".into(),
        "fd=1".into(),
    ]);
    (launch, args)
}

pub fn build_wayland_publish_args(publish_url: &str) -> Vec<String> {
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
        "h264".into(),
        "-i".into(),
        "pipe:0".into(),
        "-c:v".into(),
        "copy".into(),
        "-flush_packets".into(),
        "1".into(),
        "-f".into(),
        "rtsp".into(),
        "-rtsp_transport".into(),
        "tcp".into(),
        publish_url.to_string(),
    ]
}

// -----------------------------------------------------------------------------
// Resolution switch planner (`remote-desktop-resolution.ts`)
// -----------------------------------------------------------------------------

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionSwitchPlan {
    pub noop: bool,
    pub grow: Option<(u32, u32)>,
    pub final_size: (u32, u32),
}

#[cfg(any(target_os = "linux", test))]
pub fn plan_resolution_switch(
    old_w: u32,
    old_h: u32,
    new_w: u32,
    new_h: u32,
) -> ResolutionSwitchPlan {
    if old_w == new_w && old_h == new_h {
        return ResolutionSwitchPlan {
            noop: true,
            grow: None,
            final_size: (new_w, new_h),
        };
    }
    let grows = new_w > old_w || new_h > old_h;
    ResolutionSwitchPlan {
        noop: false,
        grow: if grows {
            Some((old_w.max(new_w), old_h.max(new_h)))
        } else {
            None
        },
        final_size: (new_w, new_h),
    }
}

#[cfg(any(target_os = "linux", test))]
pub fn mode_refresh(dot_clock: u64, h_total: u32, v_total: u32, flags: u64) -> f64 {
    if h_total == 0 || v_total == 0 || dot_clock == 0 {
        return 0.0;
    }
    const RR_INTERLACE: u64 = 0x10;
    const RR_DOUBLE_SCAN: u64 = 0x20;
    let mut vt = v_total as f64;
    if (flags & RR_DOUBLE_SCAN) != 0 {
        vt *= 2.0;
    }
    if (flags & RR_INTERLACE) != 0 {
        vt /= 2.0;
    }
    ((dot_clock as f64 / (h_total as f64 * vt)) * 10.0).round() / 10.0
}

// -----------------------------------------------------------------------------
// HostBackend trait (real host + disposable test double)
// -----------------------------------------------------------------------------

pub struct PortalHandle {
    pub node_id: u32,
    stopped: AtomicBool,
    stop_fn: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl PortalHandle {
    #[cfg(any(target_os = "linux", all(unix, test)))]
    pub fn new(node_id: u32, stop_fn: impl FnOnce() + Send + 'static) -> Self {
        Self {
            node_id,
            stopped: AtomicBool::new(false),
            stop_fn: Mutex::new(Some(Box::new(stop_fn))),
        }
    }

    pub fn stop(&self) {
        if !self.stopped.swap(true, Ordering::SeqCst) {
            if let Some(f) = self.stop_fn.lock().unwrap().take() {
                f();
            }
        }
    }
}

impl Drop for PortalHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct PrivacyGuard {
    pub blanked: bool,
    released: AtomicBool,
    release_fn: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl PrivacyGuard {
    #[cfg(any(target_os = "linux", test))]
    pub fn new(blanked: bool, release_fn: impl FnOnce() + Send + 'static) -> Self {
        Self {
            blanked,
            released: AtomicBool::new(false),
            release_fn: Mutex::new(Some(Box::new(release_fn))),
        }
    }

    pub fn release(&self) {
        if !self.released.swap(true, Ordering::SeqCst) {
            if let Some(f) = self.release_fn.lock().unwrap().take() {
                f();
            }
        }
    }
}

impl Drop for PrivacyGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// Atomically publishes a private token file (e.g., Wayland portal restore token) with mode 0600
/// from creation via a sibling temp file, fsync, and rename. Never leaves a world-readable window
/// or partially overwritten existing file, and propagates every I/O or permission error.
#[cfg(any(target_os = "linux", all(unix, test)))]
pub fn write_private_token_atomic(path: &Path, token: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    #[cfg(unix)]
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "token path has no parent")
    })?;
    fs::create_dir_all(parent)?;
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "token path has no file name")
        })?;
    let tmp_path = parent.join(format!(".{fname}.tmp.{}", uuid::Uuid::new_v4().simple()));

    #[cfg(unix)]
    let mut file = {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true).mode(0o600);
        opts.open(&tmp_path)?
    };
    #[cfg(not(unix))]
    let mut file = crate::storage::platform_win::open_private_create_new(&tmp_path)?;

    let write_res = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

/// Serializes periodic DPMS Off reassertion with teardown (`release`) so an in-flight tick can
/// never apply DPMS Off after teardown applies DPMS On.
#[cfg(any(target_os = "linux", test))]
pub struct DpmsBlankController {
    stopped: Arc<Mutex<bool>>,
    stop_notify: Arc<tokio::sync::Notify>,
}

#[cfg(any(target_os = "linux", test))]
impl DpmsBlankController {
    pub fn start(
        interval: Duration,
        reassert_off: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let stopped = Arc::new(Mutex::new(false));
        let stop_notify = Arc::new(tokio::sync::Notify::new());
        let stopped_bg = stopped.clone();
        let stop_bg = stop_notify.clone();
        let reassert = Arc::new(reassert_off);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            tick.tick().await;
            loop {
                tokio::select! {
                    biased;
                    _ = stop_bg.notified() => break,
                    _ = tick.tick() => {
                        let lock = stopped_bg.clone();
                        let f = reassert.clone();
                        let keep_going = tokio::task::spawn_blocking(move || {
                            let guard = lock.lock().unwrap();
                            if *guard {
                                return false;
                            }
                            f();
                            true
                        })
                        .await
                        .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                }
            }
        });
        Self {
            stopped,
            stop_notify,
        }
    }

    pub fn release(&self, apply_on: impl FnOnce()) {
        self.stop_notify.notify_one();
        let mut guard = self.stopped.lock().unwrap();
        if !*guard {
            *guard = true;
            apply_on();
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SetResolutionResult {
    pub ok: bool,
    pub width: u32,
    pub height: u32,
    pub error: Option<String>,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait HostBackend: Send + Sync {
    fn detect_session(&self) -> Option<LinuxSession>;
    fn probe_x11(&self, display: &str) -> X11Probe;
    fn list_displays(&self) -> Vec<RemoteDisplay>;
    fn uinput_writable(&self) -> bool;
    fn probe_gst_elements(&self) -> BoxFuture<'_, GstElements>;
    fn start_wayland_portal(
        &self,
        home: &Path,
        draw_mouse: bool,
    ) -> BoxFuture<'_, Result<PortalHandle, String>>;

    fn input_available(&self) -> bool;
    fn inject_pointer(
        &self,
        x_frac: f64,
        y_frac: f64,
        button: Option<&str>,
        down: Option<bool>,
        display: Option<&RemoteDisplay>,
    ) -> Result<(), String>;
    fn inject_wheel(&self, dy: f64) -> Result<(), String>;
    fn inject_key(&self, code: &str, down: bool) -> Result<bool, String>;
    fn inject_text(&self, text: &str) -> Result<bool, String>;
    fn release_all_modifiers(&self) -> Result<(), String>;
    fn release_input(&self);

    fn engage_privacy(&self) -> Result<PrivacyGuard, String>;
    fn list_resolutions(&self) -> HostResolutions;
    fn set_resolution(&self, mode_id: &str) -> SetResolutionResult;
}

// -----------------------------------------------------------------------------
// Real Linux backend implementations (X11 FFI + uinput + libdbus portal)
// -----------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod linux_real {
    use super::super::host::HostMode;
    use super::*;
    use std::{
        collections::HashMap,
        ffi::{CStr, CString},
        os::{
            raw::{c_char, c_int, c_uint, c_ulong, c_ushort, c_void},
            unix::io::AsRawFd,
        },
        sync::OnceLock,
        time::Instant,
    };

    const RTLD_LAZY: c_int = 1;
    const RTLD_LOCAL: c_int = 0;

    extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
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

    // ---- X11 FFI types ----
    type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type XCloseDisplayFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type XDefaultScreenFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type XDefaultRootWindowFn = unsafe extern "C" fn(*mut c_void) -> c_ulong;
    type XDisplayWidthFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type XDisplayHeightFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type XFlushFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type XSyncFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type XSetErrorHandlerFn = unsafe extern "C" fn(Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>) -> *mut c_void;
    type XSetIOErrorHandlerFn = unsafe extern "C" fn(Option<unsafe extern "C" fn(*mut c_void) -> c_int>) -> *mut c_void;
    /// libX11 >= 1.7 only; per display.
    type XSetIOErrorExitHandlerFn = unsafe extern "C" fn(*mut c_void, Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>, *mut c_void);
    type XGrabKeyboardFn = unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_int, c_int, c_ulong) -> c_int;
    type XGrabPointerFn = unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_uint, c_int, c_int, c_ulong, c_ulong, c_ulong) -> c_int;
    type XUngrabKeyboardFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int;
    type XUngrabPointerFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int;
    type XDisplayKeycodesFn = unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int;
    /// `first_keycode` is a `KeyCode` (unsigned char), or `unsigned int` under `NeedWidePrototypes`;
    /// a keycode is always < 256, so passing it widened reads the same under either declaration.
    type XGetKeyboardMappingFn = unsafe extern "C" fn(*mut c_void, c_uint, c_int, *mut c_int) -> *mut c_ulong;
    type XChangeKeyboardMappingFn = unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut c_ulong, c_int) -> c_int;
    type XFreeFn = unsafe extern "C" fn(*mut c_void) -> c_int;

    type XTestQueryExtensionFn = unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int, *mut c_int, *mut c_int) -> c_int;
    type XTestFakeMotionEventFn = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_ulong) -> c_int;
    type XTestFakeButtonEventFn = unsafe extern "C" fn(*mut c_void, c_uint, c_int, c_ulong) -> c_int;
    type XTestFakeKeyEventFn = unsafe extern "C" fn(*mut c_void, c_uint, c_int, c_ulong) -> c_int;
    type XTestGrabControlFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;

    type DPMSCapableFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type DPMSForceLevelFn = unsafe extern "C" fn(*mut c_void, c_ushort) -> c_int;

    type XRRGetScreenResourcesCurrentFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> *mut c_void;
    type XRRFreeScreenResourcesFn = unsafe extern "C" fn(*mut c_void);
    type XRRGetOutputInfoFn = unsafe extern "C" fn(*mut c_void, *mut c_void, c_ulong) -> *mut c_void;
    type XRRFreeOutputInfoFn = unsafe extern "C" fn(*mut c_void);
    type XRRGetCrtcInfoFn = unsafe extern "C" fn(*mut c_void, *mut c_void, c_ulong) -> *mut c_void;
    type XRRFreeCrtcInfoFn = unsafe extern "C" fn(*mut c_void);
    type XRRSetScreenSizeFn = unsafe extern "C" fn(*mut c_void, c_ulong, c_int, c_int, c_int, c_int);
    type XRRSetCrtcConfigFn = unsafe extern "C" fn(*mut c_void, *mut c_void, c_ulong, c_ulong, c_int, c_int, c_ulong, c_ushort, *mut c_ulong, c_int) -> c_int;

    #[repr(C)]
    struct XRRScreenResources {
        timestamp: c_ulong,
        config_timestamp: c_ulong,
        ncrtc: c_int,
        crtcs: *mut c_ulong,
        noutput: c_int,
        outputs: *mut c_ulong,
        nmode: c_int,
        modes: *mut XRRModeInfo,
    }

    #[repr(C)]
    struct XRRModeInfo {
        id: c_ulong,
        width: c_uint,
        height: c_uint,
        dot_clock: c_ulong,
        h_sync_start: c_uint,
        h_sync_end: c_uint,
        h_total: c_uint,
        h_skew: c_uint,
        v_sync_start: c_uint,
        v_sync_end: c_uint,
        v_total: c_uint,
        name: *mut c_char,
        name_length: c_uint,
        mode_flags: c_ulong,
    }

    #[repr(C)]
    struct XRROutputInfo {
        timestamp: c_ulong,
        crtc: c_ulong,
        name: *mut c_char,
        name_len: c_int,
        mm_width: c_ulong,
        mm_height: c_ulong,
        connection: c_ushort,
        subpixel_order: c_ushort,
        ncrtc: c_int,
        crtcs: *mut c_ulong,
        nclone: c_int,
        clones: *mut c_ulong,
        nmode: c_int,
        npreferred: c_int,
        modes: *mut c_ulong,
    }

    #[repr(C)]
    struct XRRCrtcInfo {
        timestamp: c_ulong,
        x: c_int,
        y: c_int,
        width: c_uint,
        height: c_uint,
        mode: c_ulong,
        rotation: c_ushort,
        noutput: c_int,
        outputs: *mut c_ulong,
        rotations: c_ushort,
        npossible: c_int,
        possible: *mut c_ulong,
    }

    unsafe extern "C" fn noop_x_error(_dpy: *mut c_void, _ev: *mut c_void) -> c_int {
        0
    }

    // Xlib's default I/O error handler calls `exit()`: a logout, a GPU reset or a display manager restart would end the
    // whole server, every chat and terminal with it (TS `remote-desktop-x11.ts`). So, as TS does, all three handlers are
    // replaced: protocol errors go to `noop_x_error`, the I/O error handler returns instead of exiting, and libX11 >= 1.7's
    // per-display exit handler cancels the `exit()` that otherwise follows even when that one returns. They are plain
    // `extern "C" fn` items, so they live as long as the process (TS has to pin its `JSCallback`s for the same reason).
    // A display that took an I/O error has no safe call left, not even `XCloseDisplay`, so it is recorded here and
    // dropped un-closed (a few KB, once per lost X server); its address cannot be reused while it is never freed.
    static LOST_DISPLAYS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

    fn mark_display_lost(dpy: *mut c_void) {
        let mut lost = LOST_DISPLAYS.lock().unwrap_or_else(|e| e.into_inner());
        if !lost.contains(&(dpy as usize)) {
            lost.push(dpy as usize);
        }
    }

    /// Whether `dpy` took an I/O error, forgetting it: the caller is about to drop it.
    fn take_display_lost(dpy: *mut c_void) -> bool {
        let mut lost = LOST_DISPLAYS.lock().unwrap_or_else(|e| e.into_inner());
        let before = lost.len();
        lost.retain(|d| *d != dpy as usize);
        lost.len() != before
    }

    fn display_lost(dpy: *mut c_void) -> bool {
        LOST_DISPLAYS.lock().unwrap_or_else(|e| e.into_inner()).contains(&(dpy as usize))
    }

    unsafe extern "C" fn on_x_io_error(dpy: *mut c_void) -> c_int {
        mark_display_lost(dpy);
        0
    }

    unsafe extern "C" fn on_x_io_exit(dpy: *mut c_void, _data: *mut c_void) {
        mark_display_lost(dpy);
    }

    #[allow(dead_code)]
    struct X11Api {
        x11: *mut c_void,
        xtst: *mut c_void,
        xrandr: *mut c_void,
        xext: *mut c_void,
        open_display: XOpenDisplayFn,
        /// Never called directly: `close_display` skips a display that took an I/O error.
        x_close_display: XCloseDisplayFn,
        set_io_exit: Option<XSetIOErrorExitHandlerFn>,
        default_screen: XDefaultScreenFn,
        default_root: XDefaultRootWindowFn,
        display_width: XDisplayWidthFn,
        display_height: XDisplayHeightFn,
        flush: XFlushFn,
        sync: XSyncFn,
        grab_keyboard: XGrabKeyboardFn,
        grab_pointer: XGrabPointerFn,
        ungrab_keyboard: XUngrabKeyboardFn,
        ungrab_pointer: XUngrabPointerFn,
        display_keycodes: Option<XDisplayKeycodesFn>,
        get_keyboard_mapping: Option<XGetKeyboardMappingFn>,
        change_keyboard_mapping: Option<XChangeKeyboardMappingFn>,
        x_free: Option<XFreeFn>,
        xtest_query: Option<XTestQueryExtensionFn>,
        xtest_motion: Option<XTestFakeMotionEventFn>,
        xtest_button: Option<XTestFakeButtonEventFn>,
        xtest_key: Option<XTestFakeKeyEventFn>,
        xtest_grab_control: Option<XTestGrabControlFn>,
        dpms_capable: Option<DPMSCapableFn>,
        dpms_force: Option<DPMSForceLevelFn>,
        xrr_res: Option<XRRGetScreenResourcesCurrentFn>,
        xrr_free_res: Option<XRRFreeScreenResourcesFn>,
        xrr_out: Option<XRRGetOutputInfoFn>,
        xrr_free_out: Option<XRRFreeOutputInfoFn>,
        xrr_crtc: Option<XRRGetCrtcInfoFn>,
        xrr_free_crtc: Option<XRRFreeCrtcInfoFn>,
        xrr_set_screen: Option<XRRSetScreenSizeFn>,
        xrr_set_crtc: Option<XRRSetCrtcConfigFn>,
    }

    unsafe impl Send for X11Api {}
    unsafe impl Sync for X11Api {}

    impl X11Api {
        fn load() -> Option<&'static Self> {
            static API: OnceLock<Option<X11Api>> = OnceLock::new();
            API.get_or_init(|| unsafe {
                let x11 = open_lib(&["libX11.so.6", "libX11.so"]);
                if x11.is_null() {
                    return None;
                }
                if let Some(set_err) = sym::<XSetErrorHandlerFn>(x11, "XSetErrorHandler") {
                    set_err(Some(noop_x_error));
                }
                if let Some(set_io) = sym::<XSetIOErrorHandlerFn>(x11, "XSetIOErrorHandler") {
                    set_io(Some(on_x_io_error));
                }
                let set_io_exit = sym::<XSetIOErrorExitHandlerFn>(x11, "XSetIOErrorExitHandler");
                if set_io_exit.is_none() {
                    log_warn!("remote-desktop", "libX11 < 1.7: losing the X server will terminate PPM");
                }
                let xtst = open_lib(&["libXtst.so.6", "libXtst.so"]);
                let xrandr = open_lib(&["libXrandr.so.2", "libXrandr.so"]);
                let xext = open_lib(&["libXext.so.6", "libXext.so"]);
                Some(Self {
                    open_display: sym(x11, "XOpenDisplay")?,
                    x_close_display: sym(x11, "XCloseDisplay")?,
                    set_io_exit,
                    default_screen: sym(x11, "XDefaultScreen")?,
                    default_root: sym(x11, "XDefaultRootWindow")?,
                    display_width: sym(x11, "XDisplayWidth")?,
                    display_height: sym(x11, "XDisplayHeight")?,
                    flush: sym(x11, "XFlush")?,
                    sync: sym(x11, "XSync")?,
                    grab_keyboard: sym(x11, "XGrabKeyboard")?,
                    grab_pointer: sym(x11, "XGrabPointer")?,
                    ungrab_keyboard: sym(x11, "XUngrabKeyboard")?,
                    ungrab_pointer: sym(x11, "XUngrabPointer")?,
                    display_keycodes: sym(x11, "XDisplayKeycodes"),
                    get_keyboard_mapping: sym(x11, "XGetKeyboardMapping"),
                    change_keyboard_mapping: sym(x11, "XChangeKeyboardMapping"),
                    x_free: sym(x11, "XFree"),
                    xtest_query: sym(xtst, "XTestQueryExtension"),
                    xtest_motion: sym(xtst, "XTestFakeMotionEvent"),
                    xtest_button: sym(xtst, "XTestFakeButtonEvent"),
                    xtest_key: sym(xtst, "XTestFakeKeyEvent"),
                    xtest_grab_control: sym(xtst, "XTestGrabControl"),
                    dpms_capable: sym(xext, "DPMSCapable"),
                    dpms_force: sym(xext, "DPMSForceLevel"),
                    xrr_res: sym(xrandr, "XRRGetScreenResourcesCurrent"),
                    xrr_free_res: sym(xrandr, "XRRFreeScreenResources"),
                    xrr_out: sym(xrandr, "XRRGetOutputInfo"),
                    xrr_free_out: sym(xrandr, "XRRFreeOutputInfo"),
                    xrr_crtc: sym(xrandr, "XRRGetCrtcInfo"),
                    xrr_free_crtc: sym(xrandr, "XRRFreeCrtcInfo"),
                    xrr_set_screen: sym(xrandr, "XRRSetScreenSize"),
                    xrr_set_crtc: sym(xrandr, "XRRSetCrtcConfig"),
                    x11,
                    xtst,
                    xrandr,
                    xext,
                })
            })
            .as_ref()
        }

        /// `XCloseDisplay`, or nothing for a display that took an I/O error (see `LOST_DISPLAYS`).
        unsafe fn close_display(&self, dpy: *mut c_void) {
            if !take_display_lost(dpy) {
                (self.x_close_display)(dpy);
            }
        }

        fn open_display_handle(&self, display: &str) -> Option<(*mut c_void, c_int, c_ulong, bool)> {
            let c_disp = CString::new(display).ok()?;
            unsafe {
                let dpy = (self.open_display)(c_disp.as_ptr());
                if dpy.is_null() {
                    return None;
                }
                // Per display, so only once the connection exists (TS installs it at the same point).
                if let Some(set_io_exit) = self.set_io_exit {
                    set_io_exit(dpy, Some(on_x_io_exit), std::ptr::null_mut());
                }
                let screen = (self.default_screen)(dpy);
                let root = (self.default_root)(dpy);
                let has_xtest = self.xtest_query.map_or(false, |q| {
                    let (mut a, mut b, mut c, mut d) = (0, 0, 0, 0);
                    q(dpy, &mut a, &mut b, &mut c, &mut d) != 0
                });
                Some((dpy, screen, root, has_xtest))
            }
        }
    }

    pub fn x11_inject_pointer(
        display: &str,
        x_frac: f64,
        y_frac: f64,
        button: Option<&str>,
        down: Option<bool>,
        target: Option<&RemoteDisplay>,
    ) -> Result<(), String> {
        let api = X11Api::load().ok_or_else(|| "libX11 is not available".to_string())?;
        let (dpy, screen, _root, has_xtest) = api
            .open_display_handle(display)
            .ok_or_else(|| format!("cannot open X11 display {display}"))?;
        let res = (|| {
            if !has_xtest {
                return Err("the X server has no XTEST extension (install libXtst)".into());
            }
            let (Some(motion), Some(btn_fn)) = (api.xtest_motion, api.xtest_button) else {
                return Err("libXtst functions unavailable".into());
            };
            unsafe {
                let (rx, ry, rw, rh) = match target {
                    Some(d) => (d.x, d.y, d.width as i32, d.height as i32),
                    None => (
                        0,
                        0,
                        (api.display_width)(dpy, screen).max(1),
                        (api.display_height)(dpy, screen).max(1),
                    ),
                };
                let xf = if x_frac.is_finite() {
                    x_frac.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let yf = if y_frac.is_finite() {
                    y_frac.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let px = rx + (xf * (rw - 1).max(0) as f64).round() as i32;
                let py = ry + (yf * (rh - 1).max(0) as f64).round() as i32;
                motion(dpy, screen, px, py, 0);
                if let (Some(b), Some(is_down)) = (button, down) {
                    let bnum = match b {
                        "left" => 1u32,
                        "right" => 3u32,
                        _ => 0u32,
                    };
                    if bnum > 0 {
                        btn_fn(dpy, bnum, if is_down { 1 } else { 0 }, 0);
                    }
                }
                (api.flush)(dpy);
            }
            Ok(())
        })();
        unsafe {
            api.close_display(dpy);
        }
        res
    }

    pub fn x11_inject_wheel(display: &str, dy: f64) -> Result<(), String> {
        let notches = (dy / 120.0).round() as i32;
        if notches == 0 {
            return Ok(());
        }
        let api = X11Api::load().ok_or_else(|| "libX11 is not available".to_string())?;
        let (dpy, _screen, _root, has_xtest) = api
            .open_display_handle(display)
            .ok_or_else(|| format!("cannot open X11 display {display}"))?;
        let res = (|| {
            if !has_xtest {
                return Err("the X server has no XTEST extension (install libXtst)".into());
            }
            let Some(btn_fn) = api.xtest_button else {
                return Err("libXtst unavailable".into());
            };
            let btn = if notches > 0 { 5u32 } else { 4u32 };
            let count = notches.unsigned_abs().min(64);
            unsafe {
                for _ in 0..count {
                    btn_fn(dpy, btn, 1, 0);
                    btn_fn(dpy, btn, 0, 0);
                }
                (api.flush)(dpy);
            }
            Ok(())
        })();
        unsafe {
            api.close_display(dpy);
        }
        res
    }

    pub fn x11_inject_key(display: &str, code: &str, down: bool) -> Result<bool, String> {
        let Some(evdev) = code_to_evdev(code) else {
            return Ok(false);
        };
        let api = X11Api::load().ok_or_else(|| "libX11 is not available".to_string())?;
        let (dpy, _screen, _root, has_xtest) = api
            .open_display_handle(display)
            .ok_or_else(|| format!("cannot open X11 display {display}"))?;
        let res = (|| {
            if !has_xtest {
                return Err("the X server has no XTEST extension (install libXtst)".into());
            }
            let Some(key_fn) = api.xtest_key else {
                return Err("libXtst unavailable".into());
            };
            unsafe {
                key_fn(dpy, evdev as u32 + X11_KEYCODE_OFFSET, if down { 1 } else { 0 }, 0);
                (api.flush)(dpy);
            }
            Ok(true)
        })();
        unsafe {
            api.close_display(dpy);
        }
        res
    }

    /// libX11/libXtst behind `x11_text::XTextOps`, on one open display. Every call is skipped
    /// once the display has taken an I/O error: there is no safe call left on it.
    struct XlibText {
        dpy: *mut c_void,
        flush: XFlushFn,
        sync: XSyncFn,
        key_fn: XTestFakeKeyEventFn,
        display_keycodes: XDisplayKeycodesFn,
        get_mapping: XGetKeyboardMappingFn,
        change_mapping: XChangeKeyboardMappingFn,
        x_free: XFreeFn,
    }

    impl super::super::x11_text::XTextOps for XlibText {
        fn keyboard_mapping(&mut self) -> Option<super::super::x11_text::KeyboardMapping> {
            if display_lost(self.dpy) {
                return None;
            }
            unsafe {
                let (mut min, mut max) = (0 as c_int, 0 as c_int);
                (self.display_keycodes)(self.dpy, &mut min, &mut max);
                let count = max - min + 1;
                if min <= 0 || count <= 0 {
                    return None;
                }
                let mut per: c_int = 0;
                let syms = (self.get_mapping)(self.dpy, min as c_uint, count, &mut per);
                if syms.is_null() {
                    return None;
                }
                let keysyms = if per > 0 {
                    std::slice::from_raw_parts(syms, count as usize * per as usize)
                        .iter()
                        .map(|&k| k as u64)
                        .collect()
                } else {
                    Vec::new()
                };
                (self.x_free)(syms.cast());
                Some(super::super::x11_text::KeyboardMapping {
                    min_keycode: min as u32,
                    per_code: per.max(0) as usize,
                    keysyms,
                })
            }
        }

        fn set_single_keysym(&mut self, keycode: u32, keysym: u64) {
            if display_lost(self.dpy) {
                return;
            }
            let mut ks = keysym as c_ulong;
            unsafe {
                (self.change_mapping)(self.dpy, keycode as c_int, 1, &mut ks, 1);
                (self.sync)(self.dpy, 0);
            }
        }

        fn key(&mut self, keycode: u32, down: bool) {
            if !display_lost(self.dpy) {
                unsafe {
                    (self.key_fn)(self.dpy, keycode, if down { 1 } else { 0 }, 0);
                }
            }
        }

        fn flush(&mut self) {
            if !display_lost(self.dpy) {
                unsafe {
                    (self.flush)(self.dpy);
                }
            }
        }

        fn settle(&mut self, ms: u64) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }

    /// One string at a time, process-wide. The scratch keycode search is deterministic, so two
    /// overlapping strings would borrow the same keycode, and whichever finished first would
    /// unbind it under the other: that one taps a key bound to nothing, or types the first
    /// one's character. The phone keyboard sends a `text` per keystroke plus one at
    /// `compositionend`, and the slow path is exactly the Vietnamese/CJK input where those
    /// arrive fastest (TS chains a promise queue for the same reason).
    static TEXT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Types `text` on the X11 host. Blocks for ~24 ms per character outside the keymap
    /// (`x11_text::REMAP_SETTLE_MS` twice), so callers run it off the async runtime.
    pub fn x11_inject_text(display: &str, text: &str) -> Result<bool, String> {
        let _serial = TEXT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let api = X11Api::load().ok_or_else(|| "libX11 is not available".to_string())?;
        let (dpy, _screen, _root, has_xtest) = api
            .open_display_handle(display)
            .ok_or_else(|| format!("cannot open X11 display {display}"))?;
        let res = (|| {
            if !has_xtest {
                return Err("the X server has no XTEST extension (install libXtst)".to_string());
            }
            let (Some(key_fn), Some(display_keycodes), Some(get_mapping), Some(change_mapping), Some(x_free)) = (
                api.xtest_key,
                api.display_keycodes,
                api.get_keyboard_mapping,
                api.change_keyboard_mapping,
                api.x_free,
            ) else {
                return Err("libX11/libXtst keyboard functions unavailable".to_string());
            };
            let mut ops = XlibText {
                dpy,
                flush: api.flush,
                sync: api.sync,
                key_fn,
                display_keycodes,
                get_mapping,
                change_mapping,
                x_free,
            };
            super::super::x11_text::type_text(&mut ops, text);
            Ok(true)
        })();
        unsafe {
            api.close_display(dpy);
        }
        res
    }

    pub fn x11_release_all_modifiers(display: &str) -> Result<(), String> {
        let api = X11Api::load().ok_or_else(|| "libX11 is not available".to_string())?;
        let (dpy, _screen, _root, has_xtest) = api
            .open_display_handle(display)
            .ok_or_else(|| format!("cannot open X11 display {display}"))?;
        if has_xtest {
            if let Some(key_fn) = api.xtest_key {
                unsafe {
                    for &ev in MODIFIER_EVDEV_CODES {
                        key_fn(dpy, ev as u32 + X11_KEYCODE_OFFSET, 0, 0);
                    }
                    (api.flush)(dpy);
                }
            }
        }
        unsafe {
            api.close_display(dpy);
        }
        Ok(())
    }

    pub fn x11_engage_privacy(display: &str) -> Result<PrivacyGuard, String> {
        let api = X11Api::load().ok_or_else(|| "Cannot reach the host's X server.".to_string())?;
        let (dpy, _screen, root, has_xtest) = api
            .open_display_handle(display)
            .ok_or_else(|| "Cannot reach the host's X server.".to_string())?;
        if !has_xtest {
            unsafe { api.close_display(dpy); }
            return Err("The host's X server has no XTEST extension, so a grab would block remote input too.".into());
        }
        unsafe {
            if let Some(gc) = api.xtest_grab_control {
                gc(dpy, 1);
            }
            const GRAB_SUCCESS: c_int = 0;
            const GRAB_MODE_ASYNC: c_int = 1;
            const POINTER_MASK: c_uint = 0xffff;
            if (api.grab_keyboard)(dpy, root, 0, GRAB_MODE_ASYNC, GRAB_MODE_ASYNC, 0) != GRAB_SUCCESS {
                api.close_display(dpy);
                return Err("Another program already holds the keyboard (a screen lock, or an open menu).".into());
            }
            if (api.grab_pointer)(dpy, root, 0, POINTER_MASK, GRAB_MODE_ASYNC, GRAB_MODE_ASYNC, 0, 0, 0) != GRAB_SUCCESS {
                (api.ungrab_keyboard)(dpy, 0);
                (api.flush)(dpy);
                api.close_display(dpy);
                return Err("Another program already holds the pointer (a screen lock, or an open menu).".into());
            }
            let can_blank = api.dpms_capable.map_or(false, |f| f(dpy) != 0) && api.dpms_force.is_some();
            if can_blank {
                if let Some(force) = api.dpms_force {
                    force(dpy, 3); // DPMSModeOff
                }
            }
            (api.sync)(dpy, 0);
            let dpy_addr = dpy as usize;
            let disp_owned = display.to_string();
            let dpms_ctrl = if can_blank {
                let d_name = disp_owned.clone();
                Some(DpmsBlankController::start(Duration::from_secs(2), move || {
                    if let Some(api) = X11Api::load() {
                        if let Some((d2, _, _, _)) = api.open_display_handle(&d_name) {
                            if let Some(force) = api.dpms_force {
                                force(d2, 3); // DPMSModeOff
                                (api.sync)(d2, 0);
                            }
                            api.close_display(d2);
                        }
                    }
                }))
            } else {
                None
            };
            Ok(PrivacyGuard::new(can_blank, move || {
                let d = dpy_addr as *mut c_void;
                // The X server went away while the grab was held: nothing to release, and no call is safe on `d`.
                if display_lost(d) {
                    if let Some(ctrl) = dpms_ctrl {
                        ctrl.release(|| {});
                    }
                    take_display_lost(d);
                    return;
                }
                if let Some(ctrl) = dpms_ctrl {
                    ctrl.release(|| {
                        if let Some(api) = X11Api::load() {
                            if let Some(force) = api.dpms_force {
                                force(d, 0); // DPMSModeOn
                                (api.sync)(d, 0);
                            }
                        }
                    });
                }
                if let Some(api) = X11Api::load() {
                    (api.ungrab_pointer)(d, 0);
                    (api.ungrab_keyboard)(d, 0);
                    (api.flush)(d);
                    api.close_display(d);
                }
            }))
        }
    }

    pub fn x11_list_resolutions(display: &str) -> HostResolutions {
        let fail = |r: &str| HostResolutions {
            output: None,
            modes: Vec::new(),
            reason: Some(r.into()),
        };
        let Some(api) = X11Api::load() else {
            return fail("The host has no libXrandr.");
        };
        let (
            Some(get_res),
            Some(free_res),
            Some(get_out),
            Some(free_out),
            Some(get_crtc),
            Some(free_crtc),
        ) = (
            api.xrr_res,
            api.xrr_free_res,
            api.xrr_out,
            api.xrr_free_out,
            api.xrr_crtc,
            api.xrr_free_crtc,
        )
        else {
            return fail("The host has no libXrandr.");
        };
        let Some((dpy, _screen, root, _)) = api.open_display_handle(display) else {
            return fail("The host has no libXrandr.");
        };
        let result = unsafe {
            let res_ptr = get_res(dpy, root) as *mut XRRScreenResources;
            if res_ptr.is_null() {
                return {
                    api.close_display(dpy);
                    fail("The X server returned no screen resources.")
                };
            }
            let res = &*res_ptr;
            let mut mode_map: HashMap<u64, (u32, u32, f64)> = HashMap::new();
            if !res.modes.is_null() && res.nmode > 0 {
                let modes = std::slice::from_raw_parts(res.modes, res.nmode as usize);
                for m in modes {
                    mode_map.insert(
                        m.id as u64,
                        (
                            m.width,
                            m.height,
                            mode_refresh(m.dot_clock as u64, m.h_total, m.v_total, m.mode_flags as u64),
                        ),
                    );
                }
            }
            let mut active_out: Option<*mut XRROutputInfo> = None;
            if !res.outputs.is_null() && res.noutput > 0 {
                let outs = std::slice::from_raw_parts(res.outputs, res.noutput as usize);
                for &oid in outs {
                    let info = get_out(dpy, res_ptr as *mut c_void, oid) as *mut XRROutputInfo;
                    if info.is_null() {
                        continue;
                    }
                    let o = &*info;
                    if o.connection == 0 && o.crtc != 0 {
                        active_out = Some(info);
                        break;
                    }
                    free_out(info as *mut c_void);
                }
            }
            let out_res = if let Some(info_ptr) = active_out {
                let o = &*info_ptr;
                let name = if !o.name.is_null() && o.name_len > 0 {
                    let slice = std::slice::from_raw_parts(o.name as *const u8, o.name_len as usize);
                    String::from_utf8_lossy(slice).into_owned()
                } else {
                    String::new()
                };
                let mut current_mode = 0u64;
                let crtc_ptr = get_crtc(dpy, res_ptr as *mut c_void, o.crtc) as *mut XRRCrtcInfo;
                if !crtc_ptr.is_null() {
                    current_mode = (*crtc_ptr).mode as u64;
                    free_crtc(crtc_ptr as *mut c_void);
                }
                let mut modes = Vec::new();
                if !o.modes.is_null() && o.nmode > 0 {
                    let ids = std::slice::from_raw_parts(o.modes, o.nmode as usize);
                    for (idx, &mid) in ids.iter().enumerate() {
                        if let Some(&(w, h, r)) = mode_map.get(&(mid as u64)) {
                            if w > 0 && h > 0 {
                                modes.push(HostMode {
                                    id: mid.to_string(),
                                    width: w,
                                    height: h,
                                    refresh: r,
                                    current: (mid as u64) == current_mode,
                                    preferred: (idx as i32) < o.npreferred,
                                });
                            }
                        }
                    }
                }
                free_out(info_ptr as *mut c_void);
                HostResolutions {
                    output: if name.is_empty() { None } else { Some(name) },
                    modes,
                    reason: None,
                }
            } else {
                fail("No connected output with a CRTC.")
            };
            free_res(res_ptr as *mut c_void);
            api.close_display(dpy);
            out_res
        };
        result
    }

    pub fn x11_set_resolution(display: &str, mode_id: &str) -> SetResolutionResult {
        let fail = |e: &str| SetResolutionResult {
            ok: false,
            width: 0,
            height: 0,
            error: Some(e.into()),
        };
        let Ok(target_id) = mode_id.parse::<u64>() else {
            return fail("That mode is not one this host advertises.");
        };
        let Some(api) = X11Api::load() else {
            return fail("The host has no libXrandr.");
        };
        let (
            Some(get_res),
            Some(free_res),
            Some(get_out),
            Some(free_out),
            Some(get_crtc),
            Some(free_crtc),
            Some(set_screen),
            Some(set_crtc),
        ) = (
            api.xrr_res,
            api.xrr_free_res,
            api.xrr_out,
            api.xrr_free_out,
            api.xrr_crtc,
            api.xrr_free_crtc,
            api.xrr_set_screen,
            api.xrr_set_crtc,
        )
        else {
            return fail("The host has no libXrandr.");
        };
        let Some((dpy, _screen, root, _)) = api.open_display_handle(display) else {
            return fail("The host has no libXrandr.");
        };
        unsafe {
            let res_ptr = get_res(dpy, root) as *mut XRRScreenResources;
            if res_ptr.is_null() {
                api.close_display(dpy);
                return fail("The X server returned no screen resources.");
            }
            let res = &*res_ptr;
            let mut target_dim: Option<(u32, u32)> = None;
            if !res.modes.is_null() && res.nmode > 0 {
                let modes = std::slice::from_raw_parts(res.modes, res.nmode as usize);
                for m in modes {
                    if m.id as u64 == target_id {
                        target_dim = Some((m.width, m.height));
                        break;
                    }
                }
            }
            let Some((new_w, new_h)) = target_dim else {
                free_res(res_ptr as *mut c_void);
                api.close_display(dpy);
                return fail("That mode is not one this host advertises.");
            };
            let mut active: Option<(c_ulong, *mut XRROutputInfo)> = None;
            if !res.outputs.is_null() && res.noutput > 0 {
                let outs = std::slice::from_raw_parts(res.outputs, res.noutput as usize);
                for &oid in outs {
                    let info = get_out(dpy, res_ptr as *mut c_void, oid) as *mut XRROutputInfo;
                    if info.is_null() {
                        continue;
                    }
                    if (*info).connection == 0 && (*info).crtc != 0 {
                        active = Some((oid, info));
                        break;
                    }
                    free_out(info as *mut c_void);
                }
            }
            let Some((oid, info_ptr)) = active else {
                free_res(res_ptr as *mut c_void);
                api.close_display(dpy);
                return fail("No connected output with a CRTC.");
            };
            let o = &*info_ptr;
            let advertised = !o.modes.is_null()
                && o.nmode > 0
                && std::slice::from_raw_parts(o.modes, o.nmode as usize)
                    .iter()
                    .any(|&m| m as u64 == target_id);
            if !advertised {
                free_out(info_ptr as *mut c_void);
                free_res(res_ptr as *mut c_void);
                api.close_display(dpy);
                return fail("That mode is not one this host advertises.");
            }
            let crtc_ptr = get_crtc(dpy, res_ptr as *mut c_void, o.crtc) as *mut XRRCrtcInfo;
            if crtc_ptr.is_null() {
                free_out(info_ptr as *mut c_void);
                free_res(res_ptr as *mut c_void);
                api.close_display(dpy);
                return fail("Could not read the CRTC.");
            }
            let cx = (*crtc_ptr).x;
            let cy = (*crtc_ptr).y;
            let old_w = (*crtc_ptr).width;
            let old_h = (*crtc_ptr).height;
            free_crtc(crtc_ptr as *mut c_void);

            let plan = plan_resolution_switch(old_w, old_h, new_w, new_h);
            let out = if plan.noop {
                SetResolutionResult {
                    ok: true,
                    width: old_w,
                    height: old_h,
                    error: None,
                }
            } else {
                let mm_w = (o.mm_width as c_int).max(1);
                let mm_h = (o.mm_height as c_int).max(1);
                if let Some((gw, gh)) = plan.grow {
                    set_screen(dpy, root, gw as c_int, gh as c_int, mm_w, mm_h);
                    (api.sync)(dpy, 0);
                }
                let mut outputs = [oid];
                let st = set_crtc(
                    dpy,
                    res_ptr as *mut c_void,
                    o.crtc,
                    0,
                    cx,
                    cy,
                    target_id as c_ulong,
                    1, // RR_Rotate_0
                    outputs.as_mut_ptr(),
                    1,
                );
                (api.sync)(dpy, 0);
                if st != 0 {
                    if plan.grow.is_some() {
                        set_screen(dpy, root, old_w as c_int, old_h as c_int, mm_w, mm_h);
                        (api.sync)(dpy, 0);
                    }
                    fail(&format!("The X server refused the mode (status {st})."))
                } else {
                    set_screen(
                        dpy,
                        root,
                        plan.final_size.0 as c_int,
                        plan.final_size.1 as c_int,
                        mm_w,
                        mm_h,
                    );
                    (api.sync)(dpy, 0);
                    SetResolutionResult {
                        ok: true,
                        width: new_w,
                        height: new_h,
                        error: None,
                    }
                }
            };
            free_out(info_ptr as *mut c_void);
            free_res(res_ptr as *mut c_void);
            api.close_display(dpy);
            out
        }
    }

    // ---- Wayland /dev/uinput input backend (`remote-desktop-input-uinput.ts`) ----
    const UI_DEV_CREATE: c_ulong = 0x5501;
    const UI_DEV_DESTROY: c_ulong = 0x5502;
    const UI_DEV_SETUP: c_ulong = 0x405c5503;
    const UI_ABS_SETUP: c_ulong = 0x401c5504;
    const UI_SET_EVBIT: c_ulong = 0x40045564;
    const UI_SET_KEYBIT: c_ulong = 0x40045565;
    const UI_SET_RELBIT: c_ulong = 0x40045566;
    const UI_SET_ABSBIT: c_ulong = 0x40045567;
    const UI_SET_PROPBIT: c_ulong = 0x4004556e;

    const EV_SYN: u16 = 0;
    const EV_KEY: u16 = 1;
    const EV_REL: u16 = 2;
    const EV_ABS: u16 = 3;
    const SYN_REPORT: u16 = 0;
    const ABS_X: u16 = 0;
    const ABS_Y: u16 = 1;
    const REL_WHEEL: u16 = 8;
    const BTN_LEFT: u16 = 0x110;
    const BTN_RIGHT: u16 = 0x111;
    const BTN_MIDDLE: u16 = 0x112;
    const INPUT_PROP_DIRECT: c_ulong = 0x01;
    const ABS_MAX: i32 = 65535;

    struct UinputPair {
        pointer: fs::File,
        keyboard: fs::File,
    }

    impl Drop for UinputPair {
        fn drop(&mut self) {
            unsafe {
                let _ = ioctl(self.pointer.as_raw_fd(), UI_DEV_DESTROY);
                let _ = ioctl(self.keyboard.as_raw_fd(), UI_DEV_DESTROY);
            }
        }
    }

    fn uinput_setup_buf(name: &str, product: u16) -> [u8; 92] {
        let mut buf = [0u8; 92];
        buf[0..2].copy_from_slice(&3u16.to_le_bytes()); // BUS_USB
        buf[2..4].copy_from_slice(&0x1d6bu16.to_le_bytes());
        buf[4..6].copy_from_slice(&product.to_le_bytes());
        buf[6..8].copy_from_slice(&1u16.to_le_bytes());
        let nb = name.as_bytes();
        let n = nb.len().min(79);
        buf[8..8 + n].copy_from_slice(&nb[..n]);
        buf
    }

    fn uinput_abs_setup_buf(code: u16, max: i32) -> [u8; 28] {
        let mut buf = [0u8; 28];
        buf[0..2].copy_from_slice(&code.to_le_bytes());
        buf[8..12].copy_from_slice(&0i32.to_le_bytes());
        buf[12..16].copy_from_slice(&max.to_le_bytes());
        buf
    }

    fn write_input_events(f: &mut fs::File, entries: &[(u16, u16, i32)]) -> Result<(), String> {
        use std::io::Write as _;
        let mut buf = vec![0u8; 24 * entries.len()];
        for (i, &(ty, code, val)) in entries.iter().enumerate() {
            let at = i * 24;
            buf[at + 16..at + 18].copy_from_slice(&ty.to_le_bytes());
            buf[at + 18..at + 20].copy_from_slice(&code.to_le_bytes());
            buf[at + 20..at + 24].copy_from_slice(&val.to_le_bytes());
        }
        f.write_all(&buf)
            .map_err(|e| format!("uinput write failed: {e}"))
    }

    fn ioctl_ok(fd: c_int, req: c_ulong, arg: c_ulong, what: &str) -> Result<(), String> {
        let rc = unsafe { ioctl(fd, req, arg) };
        if rc < 0 {
            Err(format!("uinput {what} failed (is /dev/uinput writable?)"))
        } else {
            Ok(())
        }
    }

    fn open_uinput() -> Result<UinputPair, String> {
        let pointer = fs::OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .map_err(|e| format!("cannot open /dev/uinput: {e}"))?;
        let pfd = pointer.as_raw_fd();
        ioctl_ok(pfd, UI_SET_EVBIT, EV_KEY as c_ulong, "SET_EVBIT EV_KEY")?;
        for b in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
            ioctl_ok(pfd, UI_SET_KEYBIT, b as c_ulong, "SET_KEYBIT")?;
        }
        ioctl_ok(pfd, UI_SET_EVBIT, EV_REL as c_ulong, "SET_EVBIT EV_REL")?;
        ioctl_ok(pfd, UI_SET_RELBIT, REL_WHEEL as c_ulong, "SET_RELBIT")?;
        ioctl_ok(pfd, UI_SET_EVBIT, EV_ABS as c_ulong, "SET_EVBIT EV_ABS")?;
        ioctl_ok(pfd, UI_SET_PROPBIT, INPUT_PROP_DIRECT, "SET_PROPBIT")?;
        for axis in [ABS_X, ABS_Y] {
            ioctl_ok(pfd, UI_SET_ABSBIT, axis as c_ulong, "SET_ABSBIT")?;
            let abs = uinput_abs_setup_buf(axis, ABS_MAX);
            ioctl_ok(pfd, UI_ABS_SETUP, abs.as_ptr() as c_ulong, "ABS_SETUP")?;
        }
        let psetup = uinput_setup_buf("PPM Remote Pointer", 0x0001);
        ioctl_ok(pfd, UI_DEV_SETUP, psetup.as_ptr() as c_ulong, "DEV_SETUP")?;
        ioctl_ok(pfd, UI_DEV_CREATE, 0, "DEV_CREATE")?;

        let keyboard = fs::OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .map_err(|e| format!("cannot open /dev/uinput for keyboard: {e}"))?;
        let kfd = keyboard.as_raw_fd();
        ioctl_ok(kfd, UI_SET_EVBIT, EV_KEY as c_ulong, "SET_EVBIT EV_KEY")?;
        for &c in ALL_EVDEV_CODES {
            ioctl_ok(kfd, UI_SET_KEYBIT, c as c_ulong, "SET_KEYBIT")?;
        }
        let ksetup = uinput_setup_buf("PPM Remote Keyboard", 0x0002);
        ioctl_ok(kfd, UI_DEV_SETUP, ksetup.as_ptr() as c_ulong, "DEV_SETUP")?;
        ioctl_ok(kfd, UI_DEV_CREATE, 0, "DEV_CREATE")?;

        Ok(UinputPair { pointer, keyboard })
    }

    static UINPUT_PAIR: OnceLock<Mutex<Option<UinputPair>>> = OnceLock::new();

    fn with_uinput<T>(f: impl FnOnce(&mut UinputPair) -> Result<T, String>) -> Result<T, String> {
        let lock = UINPUT_PAIR.get_or_init(|| Mutex::new(None));
        let mut g = lock.lock().unwrap();
        if g.is_none() {
            *g = Some(open_uinput()?);
        }
        f(g.as_mut().unwrap())
    }

    pub fn uinput_release() {
        if let Some(lock) = UINPUT_PAIR.get() {
            if let Ok(mut g) = lock.lock() {
                *g = None;
            }
        }
    }

    pub fn uinput_inject_pointer(
        x_frac: f64,
        y_frac: f64,
        button: Option<&str>,
        down: Option<bool>,
    ) -> Result<(), String> {
        let xf = if x_frac.is_finite() { x_frac.clamp(0.0, 1.0) } else { 0.0 };
        let yf = if y_frac.is_finite() { y_frac.clamp(0.0, 1.0) } else { 0.0 };
        let ax = (xf * ABS_MAX as f64).round() as i32;
        let ay = (yf * ABS_MAX as f64).round() as i32;
        let mut evs = vec![(EV_ABS, ABS_X, ax), (EV_ABS, ABS_Y, ay)];
        if let (Some(b), Some(is_down)) = (button, down) {
            let code = match b {
                "left" => Some(BTN_LEFT),
                "right" => Some(BTN_RIGHT),
                _ => None,
            };
            if let Some(c) = code {
                evs.push((EV_KEY, c, if is_down { 1 } else { 0 }));
            }
        }
        evs.push((EV_SYN, SYN_REPORT, 0));
        with_uinput(|p| write_input_events(&mut p.pointer, &evs))
    }

    pub fn uinput_inject_wheel(dy: f64) -> Result<(), String> {
        let notches = (dy / 120.0).round() as i32;
        if notches == 0 {
            return Ok(());
        }
        let val = (-notches).clamp(-64, 64);
        with_uinput(|p| write_input_events(&mut p.pointer, &[(EV_REL, REL_WHEEL, val), (EV_SYN, SYN_REPORT, 0)]))
    }

    pub fn uinput_inject_key(code: &str, down: bool) -> Result<bool, String> {
        let Some(ev) = code_to_evdev(code) else {
            return Ok(false);
        };
        with_uinput(|p| {
            write_input_events(
                &mut p.keyboard,
                &[(EV_KEY, ev, if down { 1 } else { 0 }), (EV_SYN, SYN_REPORT, 0)],
            )
        })?;
        Ok(true)
    }

    pub fn uinput_release_all_modifiers() -> Result<(), String> {
        with_uinput(|p| {
            let mut evs: Vec<(u16, u16, i32)> = MODIFIER_EVDEV_CODES
                .iter()
                .map(|&c| (EV_KEY, c, 0))
                .collect();
            evs.push((EV_SYN, SYN_REPORT, 0));
            write_input_events(&mut p.keyboard, &evs)
        })
    }

    // ---- Wayland org.freedesktop.portal.ScreenCast via libdbus-1.so.3 ----
    type DbusErrInitFn = unsafe extern "C" fn(*mut c_void);
    type DbusErrIsSetFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type DbusErrFreeFn = unsafe extern "C" fn(*mut c_void);
    type DbusBusGetPrivateFn = unsafe extern "C" fn(c_int, *mut c_void) -> *mut c_void;
    type DbusBusGetUniqueNameFn = unsafe extern "C" fn(*mut c_void) -> *const c_char;
    type DbusBusAddMatchFn = unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void);
    type DbusConnCloseFn = unsafe extern "C" fn(*mut c_void);
    type DbusConnUnrefFn = unsafe extern "C" fn(*mut c_void);
    type DbusConnSendReplyFn = unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, *mut c_void) -> *mut c_void;
    type DbusConnReadWriteFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type DbusConnPopMsgFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
    type DbusMsgNewMethodCallFn = unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, *const c_char) -> *mut c_void;
    type DbusMsgUnrefFn = unsafe extern "C" fn(*mut c_void);
    type DbusMsgIsSignalFn = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int;
    type DbusMsgGetPathFn = unsafe extern "C" fn(*mut c_void) -> *const c_char;
    type DbusMsgIterInitFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
    type DbusMsgIterInitAppendFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
    type DbusMsgIterAppendBasicFn = unsafe extern "C" fn(*mut c_void, c_int, *const c_void) -> c_int;
    type DbusMsgIterOpenContainerFn = unsafe extern "C" fn(*mut c_void, c_int, *const c_char, *mut c_void) -> c_int;
    type DbusMsgIterCloseContainerFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
    type DbusMsgIterGetArgTypeFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type DbusMsgIterGetBasicFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
    type DbusMsgIterRecurseFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
    type DbusMsgIterNextFn = unsafe extern "C" fn(*mut c_void) -> c_int;

    struct DbusApi {
        _lib: *mut c_void,
        err_init: DbusErrInitFn,
        err_is_set: DbusErrIsSetFn,
        err_free: DbusErrFreeFn,
        bus_get_private: DbusBusGetPrivateFn,
        bus_get_unique_name: DbusBusGetUniqueNameFn,
        bus_add_match: DbusBusAddMatchFn,
        conn_close: DbusConnCloseFn,
        conn_unref: DbusConnUnrefFn,
        conn_send_reply: DbusConnSendReplyFn,
        conn_read_write: DbusConnReadWriteFn,
        conn_pop_msg: DbusConnPopMsgFn,
        msg_new_call: DbusMsgNewMethodCallFn,
        msg_unref: DbusMsgUnrefFn,
        msg_is_signal: DbusMsgIsSignalFn,
        msg_get_path: DbusMsgGetPathFn,
        iter_init: DbusMsgIterInitFn,
        iter_init_append: DbusMsgIterInitAppendFn,
        iter_append_basic: DbusMsgIterAppendBasicFn,
        iter_open: DbusMsgIterOpenContainerFn,
        iter_close: DbusMsgIterCloseContainerFn,
        iter_arg_type: DbusMsgIterGetArgTypeFn,
        iter_get_basic: DbusMsgIterGetBasicFn,
        iter_recurse: DbusMsgIterRecurseFn,
        iter_next: DbusMsgIterNextFn,
    }
    unsafe impl Send for DbusApi {}
    unsafe impl Sync for DbusApi {}

    impl DbusApi {
        fn load() -> Option<&'static Self> {
            static API: OnceLock<Option<DbusApi>> = OnceLock::new();
            API.get_or_init(|| unsafe {
                let lib = open_lib(&["libdbus-1.so.3", "libdbus-1.so"]);
                if lib.is_null() {
                    return None;
                }
                Some(Self {
                    _lib: lib,
                    err_init: sym(lib, "dbus_error_init")?,
                    err_is_set: sym(lib, "dbus_error_is_set")?,
                    err_free: sym(lib, "dbus_error_free")?,
                    bus_get_private: sym(lib, "dbus_bus_get_private")?,
                    bus_get_unique_name: sym(lib, "dbus_bus_get_unique_name")?,
                    bus_add_match: sym(lib, "dbus_bus_add_match")?,
                    conn_close: sym(lib, "dbus_connection_close")?,
                    conn_unref: sym(lib, "dbus_connection_unref")?,
                    conn_send_reply: sym(lib, "dbus_connection_send_with_reply_and_block")?,
                    conn_read_write: sym(lib, "dbus_connection_read_write")?,
                    conn_pop_msg: sym(lib, "dbus_connection_pop_message")?,
                    msg_new_call: sym(lib, "dbus_message_new_method_call")?,
                    msg_unref: sym(lib, "dbus_message_unref")?,
                    msg_is_signal: sym(lib, "dbus_message_is_signal")?,
                    msg_get_path: sym(lib, "dbus_message_get_path")?,
                    iter_init: sym(lib, "dbus_message_iter_init")?,
                    iter_init_append: sym(lib, "dbus_message_iter_init_append")?,
                    iter_append_basic: sym(lib, "dbus_message_iter_append_basic")?,
                    iter_open: sym(lib, "dbus_message_iter_open_container")?,
                    iter_close: sym(lib, "dbus_message_iter_close_container")?,
                    iter_arg_type: sym(lib, "dbus_message_iter_get_arg_type")?,
                    iter_get_basic: sym(lib, "dbus_message_iter_get_basic")?,
                    iter_recurse: sym(lib, "dbus_message_iter_recurse")?,
                    iter_next: sym(lib, "dbus_message_iter_next")?,
                })
            })
            .as_ref()
        }
    }

    /// Storage for a `DBusMessageIter` (72 bytes on 64-bit) or a `DBusError` (32), which libdbus fills with pointers:
    /// a plain `[u8; N]` only guarantees alignment 1, so the buffer is aligned like the pointers written into it.
    #[repr(C, align(8))]
    struct DbusBuf<const N: usize>([u8; N]);

    impl<const N: usize> DbusBuf<N> {
        fn new() -> Self {
            Self([0; N])
        }
        fn as_mut_ptr(&mut self) -> *mut u8 {
            self.0.as_mut_ptr()
        }
    }

    enum OptVal {
        Str(String),
        U32(u32),
        Bool(bool),
    }

    unsafe fn append_options(d: &DbusApi, iter: *mut c_void, opts: &[(&str, OptVal)]) {
        let mut arr = DbusBuf::<128>::new();
        let sig_sv = CString::new("{sv}").unwrap();
        (d.iter_open)(iter, b'a' as c_int, sig_sv.as_ptr(), arr.as_mut_ptr() as *mut c_void);
        for (k, v) in opts {
            let mut ent = DbusBuf::<128>::new();
            let mut var = DbusBuf::<128>::new();
            (d.iter_open)(arr.as_mut_ptr() as *mut c_void, b'e' as c_int, std::ptr::null(), ent.as_mut_ptr() as *mut c_void);
            let ck = CString::new(*k).unwrap();
            let kp = ck.as_ptr();
            (d.iter_append_basic)(ent.as_mut_ptr() as *mut c_void, b's' as c_int, (&kp) as *const _ as *const c_void);
            match v {
                OptVal::Str(s) => {
                    let sig = CString::new("s").unwrap();
                    let cs = CString::new(s.as_str()).unwrap();
                    let sp = cs.as_ptr();
                    (d.iter_open)(ent.as_mut_ptr() as *mut c_void, b'v' as c_int, sig.as_ptr(), var.as_mut_ptr() as *mut c_void);
                    (d.iter_append_basic)(var.as_mut_ptr() as *mut c_void, b's' as c_int, (&sp) as *const _ as *const c_void);
                }
                OptVal::U32(n) => {
                    let sig = CString::new("u").unwrap();
                    (d.iter_open)(ent.as_mut_ptr() as *mut c_void, b'v' as c_int, sig.as_ptr(), var.as_mut_ptr() as *mut c_void);
                    (d.iter_append_basic)(var.as_mut_ptr() as *mut c_void, b'u' as c_int, n as *const u32 as *const c_void);
                }
                OptVal::Bool(b) => {
                    let sig = CString::new("b").unwrap();
                    let v: u32 = if *b { 1 } else { 0 };
                    (d.iter_open)(ent.as_mut_ptr() as *mut c_void, b'v' as c_int, sig.as_ptr(), var.as_mut_ptr() as *mut c_void);
                    (d.iter_append_basic)(var.as_mut_ptr() as *mut c_void, b'b' as c_int, (&v) as *const u32 as *const c_void);
                }
            }
            (d.iter_close)(ent.as_mut_ptr() as *mut c_void, var.as_mut_ptr() as *mut c_void);
            (d.iter_close)(arr.as_mut_ptr() as *mut c_void, ent.as_mut_ptr() as *mut c_void);
        }
        (d.iter_close)(iter, arr.as_mut_ptr() as *mut c_void);
    }

    struct PortalResponse {
        session_handle: Option<String>,
        restore_token: Option<String>,
        node_id: Option<u32>,
    }

    unsafe fn portal_call(
        d: &DbusApi,
        conn: *mut c_void,
        sender: &str,
        method: &str,
        session_path: Option<&str>,
        parent_window: Option<&str>,
        opts: &[(&str, OptVal)],
        deadline: Instant,
    ) -> Result<PortalResponse, String> {
        let token = format!("ppm{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let expected_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
        let bus = CString::new("org.freedesktop.portal.Desktop").unwrap();
        let obj = CString::new("/org/freedesktop/portal/desktop").unwrap();
        let iface = CString::new("org.freedesktop.portal.ScreenCast").unwrap();
        let meth = CString::new(method).unwrap();
        let msg = (d.msg_new_call)(bus.as_ptr(), obj.as_ptr(), iface.as_ptr(), meth.as_ptr());
        if msg.is_null() {
            return Err("failed allocating D-Bus portal message".into());
        }
        let mut iter = DbusBuf::<128>::new();
        (d.iter_init_append)(msg, iter.as_mut_ptr() as *mut c_void);
        if let Some(sp) = session_path {
            let cs = CString::new(sp).unwrap();
            let p = cs.as_ptr();
            (d.iter_append_basic)(iter.as_mut_ptr() as *mut c_void, b'o' as c_int, (&p) as *const _ as *const c_void);
        }
        if let Some(pw) = parent_window {
            let cs = CString::new(pw).unwrap();
            let p = cs.as_ptr();
            (d.iter_append_basic)(iter.as_mut_ptr() as *mut c_void, b's' as c_int, (&p) as *const _ as *const c_void);
        }
        let mut all_opts: Vec<(&str, OptVal)> = vec![("handle_token", OptVal::Str(token))];
        for (k, v) in opts {
            let cloned = match v {
                OptVal::Str(s) => OptVal::Str(s.clone()),
                OptVal::U32(u) => OptVal::U32(*u),
                OptVal::Bool(b) => OptVal::Bool(*b),
            };
            all_opts.push((k, cloned));
        }
        append_options(d, iter.as_mut_ptr() as *mut c_void, &all_opts);

        let mut err = DbusBuf::<64>::new();
        (d.err_init)(err.as_mut_ptr() as *mut c_void);
        let reply = (d.conn_send_reply)(conn, msg, 15_000, err.as_mut_ptr() as *mut c_void);
        (d.msg_unref)(msg);
        if reply.is_null() || (d.err_is_set)(err.as_mut_ptr() as *mut c_void) != 0 {
            (d.err_free)(err.as_mut_ptr() as *mut c_void);
            if !reply.is_null() {
                (d.msg_unref)(reply);
            }
            return Err(format!("desktop portal {method} failed (is xdg-desktop-portal running?)"));
        }
        (d.msg_unref)(reply);

        let req_iface = CString::new("org.freedesktop.portal.Request").unwrap();
        let sig_name = CString::new("Response").unwrap();
        while Instant::now() < deadline {
            if (d.conn_read_write)(conn, 200) == 0 {
                return Err("D-Bus connection dropped while waiting for portal response".into());
            }
            loop {
                let incoming = (d.conn_pop_msg)(conn);
                if incoming.is_null() {
                    break;
                }
                let matched = (d.msg_is_signal)(incoming, req_iface.as_ptr(), sig_name.as_ptr()) != 0
                    && {
                        let p = (d.msg_get_path)(incoming);
                        !p.is_null() && CStr::from_ptr(p).to_string_lossy() == expected_path
                    };
                if !matched {
                    (d.msg_unref)(incoming);
                    continue;
                }
                let mut riter = DbusBuf::<128>::new();
                if (d.iter_init)(incoming, riter.as_mut_ptr() as *mut c_void) == 0 {
                    (d.msg_unref)(incoming);
                    return Err("portal returned empty Response".into());
                }
                let mut code: u32 = 2;
                if (d.iter_arg_type)(riter.as_mut_ptr() as *mut c_void) == b'u' as c_int {
                    (d.iter_get_basic)(riter.as_mut_ptr() as *mut c_void, (&mut code) as *mut u32 as *mut c_void);
                }
                if code != 0 {
                    (d.msg_unref)(incoming);
                    return Err(if code == 1 {
                        "screen sharing dialog was dismissed on the host".into()
                    } else {
                        format!("desktop portal {method} failed (code {code})")
                    });
                }
                let mut out = PortalResponse {
                    session_handle: None,
                    restore_token: None,
                    node_id: None,
                };
                if (d.iter_next)(riter.as_mut_ptr() as *mut c_void) != 0
                    && (d.iter_arg_type)(riter.as_mut_ptr() as *mut c_void) == b'a' as c_int
                {
                    let mut arr = DbusBuf::<128>::new();
                    (d.iter_recurse)(riter.as_mut_ptr() as *mut c_void, arr.as_mut_ptr() as *mut c_void);
                    while (d.iter_arg_type)(arr.as_mut_ptr() as *mut c_void) == b'e' as c_int {
                        let mut ent = DbusBuf::<128>::new();
                        (d.iter_recurse)(arr.as_mut_ptr() as *mut c_void, ent.as_mut_ptr() as *mut c_void);
                        let mut key_ptr: *const c_char = std::ptr::null();
                        if (d.iter_arg_type)(ent.as_mut_ptr() as *mut c_void) == b's' as c_int {
                            (d.iter_get_basic)(ent.as_mut_ptr() as *mut c_void, (&mut key_ptr) as *mut _ as *mut c_void);
                        }
                        let key = if !key_ptr.is_null() {
                            CStr::from_ptr(key_ptr).to_string_lossy().into_owned()
                        } else {
                            String::new()
                        };
                        if (d.iter_next)(ent.as_mut_ptr() as *mut c_void) != 0
                            && (d.iter_arg_type)(ent.as_mut_ptr() as *mut c_void) == b'v' as c_int
                        {
                            let mut var = DbusBuf::<128>::new();
                            (d.iter_recurse)(ent.as_mut_ptr() as *mut c_void, var.as_mut_ptr() as *mut c_void);
                            match key.as_str() {
                                "session_handle" | "restore_token" => {
                                    let t = (d.iter_arg_type)(var.as_mut_ptr() as *mut c_void);
                                    if t == b's' as c_int || t == b'o' as c_int {
                                        let mut vp: *const c_char = std::ptr::null();
                                        (d.iter_get_basic)(var.as_mut_ptr() as *mut c_void, (&mut vp) as *mut _ as *mut c_void);
                                        if !vp.is_null() {
                                            let s = CStr::from_ptr(vp).to_string_lossy().into_owned();
                                            if key == "session_handle" {
                                                out.session_handle = Some(s);
                                            } else {
                                                out.restore_token = Some(s);
                                            }
                                        }
                                    }
                                }
                                "streams" => {
                                    if (d.iter_arg_type)(var.as_mut_ptr() as *mut c_void) == b'a' as c_int {
                                        let mut sarr = DbusBuf::<128>::new();
                                        (d.iter_recurse)(var.as_mut_ptr() as *mut c_void, sarr.as_mut_ptr() as *mut c_void);
                                        if (d.iter_arg_type)(sarr.as_mut_ptr() as *mut c_void) == b'r' as c_int {
                                            let mut st = DbusBuf::<128>::new();
                                            (d.iter_recurse)(sarr.as_mut_ptr() as *mut c_void, st.as_mut_ptr() as *mut c_void);
                                            if (d.iter_arg_type)(st.as_mut_ptr() as *mut c_void) == b'u' as c_int {
                                                let mut nid: u32 = 0;
                                                (d.iter_get_basic)(st.as_mut_ptr() as *mut c_void, (&mut nid) as *mut u32 as *mut c_void);
                                                out.node_id = Some(nid);
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        (d.iter_next)(arr.as_mut_ptr() as *mut c_void);
                    }
                }
                (d.msg_unref)(incoming);
                return Ok(out);
            }
        }
        Err("timed out waiting for desktop portal response".into())
    }

    pub fn start_portal_blocking(home: &Path, draw_mouse: bool) -> Result<PortalHandle, String> {
        let d = DbusApi::load().ok_or_else(|| "libdbus-1 is not installed on this host".to_string())?;
        unsafe {
            let mut err = DbusBuf::<64>::new();
            (d.err_init)(err.as_mut_ptr() as *mut c_void);
            let conn = (d.bus_get_private)(0, err.as_mut_ptr() as *mut c_void);
            if conn.is_null() {
                (d.err_free)(err.as_mut_ptr() as *mut c_void);
                return Err("no D-Bus session bus (is a desktop session running?)".into());
            }
            let close_conn = |c: *mut c_void| {
                (d.conn_close)(c);
                (d.conn_unref)(c);
            };
            let unique_ptr = (d.bus_get_unique_name)(conn);
            if unique_ptr.is_null() {
                close_conn(conn);
                return Err("the D-Bus connection has no unique name".into());
            }
            let unique = CStr::from_ptr(unique_ptr).to_string_lossy().into_owned();
            let sender = unique.trim_start_matches(':').replace('.', "_");
            let match_rule =
                CString::new("type='signal',interface='org.freedesktop.portal.Request',member='Response'")
                    .unwrap();
            (d.bus_add_match)(conn, match_rule.as_ptr(), err.as_mut_ptr() as *mut c_void);
            (d.err_free)(err.as_mut_ptr() as *mut c_void);

            let deadline = Instant::now() + Duration::from_secs(120);
            let session_tok = format!("ppm{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
            let created = match portal_call(
                d,
                conn,
                &sender,
                "CreateSession",
                None,
                None,
                &[("session_handle_token", OptVal::Str(session_tok))],
                deadline,
            ) {
                Ok(r) => r,
                Err(e) => {
                    close_conn(conn);
                    return Err(e);
                }
            };
            let Some(session_handle) = created.session_handle else {
                close_conn(conn);
                return Err("the portal returned no session handle".into());
            };

            let tok_path = home.join("remote-desktop").join("portal-restore-token");
            let saved_tok = fs::read_to_string(&tok_path)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            let mut select_opts = vec![
                ("types", OptVal::U32(1)), // MONITOR
                ("multiple", OptVal::Bool(false)),
                ("cursor_mode", OptVal::U32(if draw_mouse { 2 } else { 1 })),
                ("persist_mode", OptVal::U32(2)),
            ];
            if let Some(ref rt) = saved_tok {
                select_opts.push(("restore_token", OptVal::Str(rt.clone())));
            }
            if let Err(e) = portal_call(
                d,
                conn,
                &sender,
                "SelectSources",
                Some(&session_handle),
                None,
                &select_opts,
                deadline,
            ) {
                close_conn(conn);
                return Err(e);
            }

            let started = match portal_call(
                d,
                conn,
                &sender,
                "Start",
                Some(&session_handle),
                Some(""),
                &[],
                deadline,
            ) {
                Ok(r) => r,
                Err(e) => {
                    close_conn(conn);
                    return Err(e);
                }
            };
            if let Some(rt) = started.restore_token {
                if let Err(e) = write_private_token_atomic(&tok_path, &rt) {
                    log_warn!("remote-desktop", "could not save portal restore token: {e}");
                }
            }
            let Some(node_id) = started.node_id else {
                close_conn(conn);
                return Err("the portal returned no PipeWire node".into());
            };
            let conn_addr = conn as usize;
            Ok(PortalHandle::new(node_id, move || {
                if let Some(api) = DbusApi::load() {
                    let c = conn_addr as *mut c_void;
                    (api.conn_close)(c);
                    (api.conn_unref)(c);
                }
            }))
        }
    }

    #[allow(dead_code)]
    fn _keep_dlclose() {
        let _ = dlclose as unsafe extern "C" fn(*mut c_void) -> c_int;
    }

    #[cfg(test)]
    mod x_io_error_tests {
        use super::*;
        use std::io::{Read, Write};
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};

        fn u16le(v: u16) -> [u8; 2] { v.to_le_bytes() }
        fn u32le(v: u32) -> [u8; 4] { v.to_le_bytes() }

        /// A connection-setup success for one 1024x768 TrueColor screen, little-endian.
        fn setup_reply() -> Vec<u8> {
            let mut b = Vec::new();
            for v in [0u32, 0x0040_0000, 0x001f_ffff, 0] { b.extend(u32le(v)); }
            b.extend(u16le(3)); // vendor length
            b.extend(u16le(65535)); // maximum request length
            b.extend([1, 1, 0, 0, 32, 32, 8, 255, 0, 0, 0, 0]); // screens, formats, orders, unit, pad, keycodes, unused
            b.extend(b"ppm\0");
            b.extend([24, 32, 32, 0, 0, 0, 0, 0]); // format
            for v in [0x100u32, 0x20, 0xff_ffff, 0, 0] { b.extend(u32le(v)); }
            for v in [1024u16, 768, 270, 203, 1, 1] { b.extend(u16le(v)); }
            b.extend(u32le(0x21));
            b.extend([0, 0, 24, 1]); // backing stores, save-unders, root depth, depths
            b.extend([24, 0]); b.extend(u16le(1)); b.extend([0; 4]); // depth 24, one visual
            b.extend(u32le(0x21)); b.extend([4, 8]); b.extend(u16le(256));
            for v in [0xff_0000u32, 0xff00, 0xff, 0] { b.extend(u32le(v)); }
            let mut out = vec![1, 0];
            out.extend(u16le(11));
            out.extend(u16le(0));
            out.extend(u16le((b.len() / 4) as u16));
            out.extend(b);
            out
        }

        /// Answers the setup and every request that has a reply with an all-zero reply (no extension, no property),
        /// until the test shuts the socket.
        fn serve(mut s: UnixStream) {
            let mut head = [0u8; 12];
            if s.read_exact(&mut head).is_err() { return; }
            let pad = |n: usize| (n + 3) & !3;
            let auth = pad(u16::from_le_bytes([head[6], head[7]]) as usize) + pad(u16::from_le_bytes([head[8], head[9]]) as usize);
            let mut skip = vec![0u8; auth];
            if s.read_exact(&mut skip).is_err() || s.write_all(&setup_reply()).is_err() { return; }
            let mut seq: u16 = 0;
            loop {
                let mut req = [0u8; 4];
                if s.read_exact(&mut req).is_err() { return; }
                let len = u16::from_le_bytes([req[2], req[3]]) as usize * 4;
                let mut rest = vec![0u8; len.saturating_sub(4)];
                if s.read_exact(&mut rest).is_err() { return; }
                seq = seq.wrapping_add(1);
                // GetWindowAttributes, GetGeometry, QueryTree, InternAtom, GetAtomName, GetProperty, GetSelectionOwner,
                // QueryPointer, GetInputFocus, QueryExtension, ListExtensions.
                if [3u8, 14, 15, 16, 17, 20, 23, 38, 43, 98, 99].contains(&req[0]) {
                    let mut reply = [0u8; 32];
                    reply[0] = 1;
                    reply[2..4].copy_from_slice(&u16le(seq));
                    if s.write_all(&reply).is_err() { return; }
                }
            }
        }

        /// Victor M2: the X server going away must not `exit()` the process. A fake X server accepts the display, answers one
        /// round trip, then hangs up; the next `XSync` takes an I/O error that, without the three handlers, ends this test
        /// binary. Afterwards the display is known lost and `close_display` leaves it alone.
        #[test]
        fn a_lost_x_server_does_not_exit_the_process() {
            let Some(api) = X11Api::load() else {
                eprintln!("skipped: no libX11");
                return;
            };
            if api.set_io_exit.is_none() {
                eprintln!("skipped: libX11 < 1.7 cannot cancel the exit");
                return;
            }
            let n = 40_001 + 2 * (std::process::id() % 5_000);
            let addr = SocketAddr::from_abstract_name(format!("/tmp/.X11-unix/X{n}")).unwrap();
            let listener = UnixListener::bind_addr(&addr).unwrap();
            let (stream_tx, stream_rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let (s, _) = listener.accept().unwrap();
                stream_tx.send(s.try_clone().unwrap()).unwrap();
                serve(s);
            });
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let api = X11Api::load().unwrap();
                let (dpy, _, _, _) = api.open_display_handle(&format!(":{n}")).expect("the fake X server is accepted");
                unsafe { (api.sync)(dpy, 0) };
                assert!(!display_lost(dpy), "a working display is not lost");
                let server_side: UnixStream = stream_rx.recv().unwrap();
                server_side.shutdown(std::net::Shutdown::Both).unwrap();
                unsafe { (api.sync)(dpy, 0) };
                let lost = display_lost(dpy);
                unsafe { api.close_display(dpy) };
                done_tx.send((lost, display_lost(dpy))).unwrap();
            });
            let (lost, still_listed) = done_rx.recv_timeout(std::time::Duration::from_secs(20)).expect("Xlib calls returned");
            assert!(lost, "the I/O error handler recorded the display");
            assert!(!still_listed, "close_display dropped the lost display un-closed");
        }

        /// Victor M3: libdbus writes pointers into a `DBusMessageIter` / `DBusError`, so their storage must be aligned like
        /// one (and of the C sizes: 72 and 32 bytes on 64-bit).
        #[test]
        fn dbus_buffers_are_pointer_aligned() {
            assert!(std::mem::align_of::<DbusBuf<128>>() >= std::mem::align_of::<*mut c_void>());
            assert!(std::mem::align_of::<DbusBuf<64>>() >= std::mem::align_of::<u64>());
            let (mut iter, mut err) = (DbusBuf::<128>::new(), DbusBuf::<64>::new());
            assert_eq!(iter.as_mut_ptr() as usize % 8, 0);
            assert_eq!(err.as_mut_ptr() as usize % 8, 0);
            assert!(std::mem::size_of::<DbusBuf<128>>() >= 72 && std::mem::size_of::<DbusBuf<64>>() >= 32);
        }

        #[test]
        fn the_io_handlers_return_and_record_the_display() {
            let fake = 0x5eed_0000usize as *mut c_void;
            assert_eq!(unsafe { on_x_io_error(fake) }, 0);
            assert!(display_lost(fake));
            unsafe { on_x_io_exit(fake, std::ptr::null_mut()) };
            assert!(take_display_lost(fake));
            assert!(!take_display_lost(fake));
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod linux_real {
    use super::*;
    #[cfg(not(windows))]
    pub fn x11_inject_pointer(_: &str, _: f64, _: f64, _: Option<&str>, _: Option<bool>, _: Option<&RemoteDisplay>) -> Result<(), String> {
        Err("input injection unavailable on this platform".into())
    }
    #[cfg(not(windows))]
    pub fn x11_inject_wheel(_: &str, _: f64) -> Result<(), String> {
        Err("input injection unavailable on this platform".into())
    }
    #[cfg(not(windows))]
    pub fn x11_inject_key(_: &str, _: &str, _: bool) -> Result<bool, String> {
        Err("input injection unavailable on this platform".into())
    }
    #[cfg(not(windows))]
    pub fn x11_inject_text(_: &str, _: &str) -> Result<bool, String> {
        Err("input injection unavailable on this platform".into())
    }
    #[cfg(not(windows))]
    pub fn x11_release_all_modifiers(_: &str) -> Result<(), String> {
        Ok(())
    }
    pub fn x11_engage_privacy(_: &str) -> Result<PrivacyGuard, String> {
        Err("Only implemented on Linux (X11) so far.".into())
    }
    pub fn x11_list_resolutions(_: &str) -> HostResolutions {
        HostResolutions { output: None, modes: Vec::new(), reason: Some("Only implemented on Linux (X11) so far.".into()) }
    }
    pub fn x11_set_resolution(_: &str, _: &str) -> SetResolutionResult {
        SetResolutionResult { ok: false, width: 0, height: 0, error: Some("Only implemented on Linux (X11) so far.".into()) }
    }
    #[cfg(not(windows))]
    pub fn uinput_inject_pointer(_: f64, _: f64, _: Option<&str>, _: Option<bool>) -> Result<(), String> {
        Err("uinput unavailable".into())
    }
    #[cfg(not(windows))]
    pub fn uinput_inject_wheel(_: f64) -> Result<(), String> {
        Err("uinput unavailable".into())
    }
    #[cfg(not(windows))]
    pub fn uinput_inject_key(_: &str, _: bool) -> Result<bool, String> {
        Err("uinput unavailable".into())
    }
    #[cfg(not(windows))]
    pub fn uinput_release_all_modifiers() -> Result<(), String> {
        Ok(())
    }
    #[cfg(not(windows))]
    pub fn uinput_release() {}
    pub fn start_portal_blocking(_: &Path, _: bool) -> Result<PortalHandle, String> {
        Err("Wayland portal is Linux-only".into())
    }
}

fn find_on_path(bin: &str) -> Option<String> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let cand = dir.join(bin);
        if cand.is_file() {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

async fn has_gst_element(name: &str) -> bool {
    let Ok(st) = Command::new("gst-inspect-1.0")
        .arg(name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
    else {
        return false;
    };
    st.success()
}

pub async fn probe_gst_elements_real() -> GstElements {
    let launch = find_on_path("gst-launch-1.0");
    if launch.is_none() {
        return GstElements {
            launch: None,
            pipewiresrc: false,
            vapostproc: false,
            vah264enc: false,
            x264enc: false,
        };
    }
    let (pw, vp, va, x264) = tokio::join!(
        has_gst_element("pipewiresrc"),
        has_gst_element("vapostproc"),
        has_gst_element("vah264enc"),
        has_gst_element("x264enc"),
    );
    GstElements {
        launch,
        pipewiresrc: pw,
        vapostproc: vp,
        vah264enc: va,
        x264enc: x264,
    }
}

#[derive(Default)]
pub struct SystemHostBackend;

impl HostBackend for SystemHostBackend {
    fn detect_session(&self) -> Option<LinuxSession> {
        detect_linux_session()
    }

    fn probe_x11(&self, display: &str) -> X11Probe {
        probe_x11(display)
    }

    fn list_displays(&self) -> Vec<RemoteDisplay> {
        #[cfg(target_os = "macos")]
        {
            super::host::list_darwin_displays()
        }
        #[cfg(windows)]
        {
            super::displays_win32::list_windows_displays()
        }
        #[cfg(all(not(target_os = "macos"), not(windows)))]
        match detect_linux_session() {
            Some(LinuxSession::X11 { display, .. }) => probe_x11(&display).displays,
            _ => Vec::new(),
        }
    }

    fn uinput_writable(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            fs::OpenOptions::new().write(true).open("/dev/uinput").is_ok()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    fn probe_gst_elements(&self) -> BoxFuture<'_, GstElements> {
        Box::pin(probe_gst_elements_real())
    }

    fn start_wayland_portal(
        &self,
        home: &Path,
        draw_mouse: bool,
    ) -> BoxFuture<'_, Result<PortalHandle, String>> {
        let home = home.to_path_buf();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || linux_real::start_portal_blocking(&home, draw_mouse))
                .await
                .map_err(|e| format!("portal task failed: {e}"))?
        })
    }

    fn input_available(&self) -> bool {
        #[cfg(windows)]
        {
            true
        }
        #[cfg(not(windows))]
        {
            detect_linux_session().is_some()
        }
    }

    fn inject_pointer(
        &self,
        x_frac: f64,
        y_frac: f64,
        button: Option<&str>,
        down: Option<bool>,
        display: Option<&RemoteDisplay>,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            super::win32_input::inject_pointer(x_frac, y_frac, button, down, display)
        }
        #[cfg(not(windows))]
        match detect_linux_session() {
            Some(LinuxSession::X11 { display: d, .. }) => {
                linux_real::x11_inject_pointer(&d, x_frac, y_frac, button, down, display)
            }
            Some(LinuxSession::Wayland { .. }) => {
                linux_real::uinput_inject_pointer(x_frac, y_frac, button, down)
            }
            None => Err("no graphical session for input injection".into()),
        }
    }

    fn inject_wheel(&self, dy: f64) -> Result<(), String> {
        #[cfg(windows)]
        {
            super::win32_input::inject_wheel(dy)
        }
        #[cfg(not(windows))]
        match detect_linux_session() {
            Some(LinuxSession::X11 { display: d, .. }) => linux_real::x11_inject_wheel(&d, dy),
            Some(LinuxSession::Wayland { .. }) => linux_real::uinput_inject_wheel(dy),
            None => Err("no graphical session for input injection".into()),
        }
    }

    fn inject_key(&self, code: &str, down: bool) -> Result<bool, String> {
        #[cfg(windows)]
        {
            super::win32_input::inject_key(code, down)
        }
        #[cfg(not(windows))]
        match detect_linux_session() {
            Some(LinuxSession::X11 { display: d, .. }) => linux_real::x11_inject_key(&d, code, down),
            Some(LinuxSession::Wayland { .. }) => linux_real::uinput_inject_key(code, down),
            None => Err("no graphical session for input injection".into()),
        }
    }

    fn inject_text(&self, text: &str) -> Result<bool, String> {
        #[cfg(windows)]
        {
            super::win32_input::inject_text(text)
        }
        #[cfg(not(windows))]
        match detect_linux_session() {
            Some(LinuxSession::X11 { display: d, .. }) => linux_real::x11_inject_text(&d, text),
            // uinput carries key codes, not characters: the layout that turns a code into a
            // character lives in the compositor, so there is no text path on Wayland (TS
            // `remote-desktop-input-uinput.ts` has no `text()` either). `false` tells the caller
            // nothing was typed; the client keeps its per-key events, so a phone keyboard that
            // reports no key codes (most Android IMEs) cannot type on a Wayland host.
            Some(LinuxSession::Wayland { .. }) => {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    log_info!(
                        "remote-desktop",
                        "text input dropped: a Wayland host takes key codes only (uinput has no text path)"
                    );
                });
                Ok(false)
            }
            None => Err("no graphical session for input injection".into()),
        }
    }

    fn release_all_modifiers(&self) -> Result<(), String> {
        #[cfg(windows)]
        {
            super::win32_input::release_all_modifiers()
        }
        #[cfg(not(windows))]
        match detect_linux_session() {
            Some(LinuxSession::X11 { display: d, .. }) => linux_real::x11_release_all_modifiers(&d),
            Some(LinuxSession::Wayland { .. }) => linux_real::uinput_release_all_modifiers(),
            None => Ok(()),
        }
    }

    fn release_input(&self) {
        #[cfg(not(windows))]
        linux_real::uinput_release();
    }

    fn engage_privacy(&self) -> Result<PrivacyGuard, String> {
        match detect_linux_session() {
            Some(LinuxSession::X11 { display: d, .. }) => linux_real::x11_engage_privacy(&d),
            _ => Err("Needs an X11 session.".into()),
        }
    }

    fn list_resolutions(&self) -> HostResolutions {
        if super::host::node_platform() != "linux" {
            return HostResolutions {
                output: None,
                modes: Vec::new(),
                reason: Some("Only implemented on Linux (X11) so far.".into()),
            };
        }
        match detect_linux_session() {
            Some(LinuxSession::X11 { display: d, .. }) => linux_real::x11_list_resolutions(&d),
            _ => HostResolutions {
                output: None,
                modes: Vec::new(),
                reason: Some("Changing the host resolution needs an X11 session.".into()),
            },
        }
    }

    fn set_resolution(&self, mode_id: &str) -> SetResolutionResult {
        match detect_linux_session() {
            Some(LinuxSession::X11 { display: d, .. }) => {
                linux_real::x11_set_resolution(&d, mode_id)
            }
            _ => SetResolutionResult {
                ok: false,
                width: 0,
                height: 0,
                error: Some("Needs an X11 session.".into()),
            },
        }
    }
}

#[allow(dead_code)]
fn _keep_default_fps() -> u32 {
    DEFAULT_FPS
}
