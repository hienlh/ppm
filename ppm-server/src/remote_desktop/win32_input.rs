//! Windows `SendInput` input backend, physical-key VK map, virtual-desktop coordinate mapping,
//! and UIPI/desktop input-block classification + notifications (`remote-desktop-input-win32.ts`,
//! `remote-desktop-vk-map.ts`, `remote-desktop-input-block.ts`).
//!
//! Pure mapping, `INPUT` struct construction, and block-state logic compile on `#[cfg(any(windows, test))]`
//! so Linux and Windows both run the unit suite. Win32 FFI (`user32.dll`) runs only on `#[cfg(windows)]`
//! from a dedicated OS thread so `SetThreadDesktop` never competes with Tokio worker threads or
//! GUI-owning threads and holds at most one `HDESK` at a time.

use super::win32_integrity::ForegroundProcess;
use serde::Serialize;
use std::{
    collections::HashMap,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, Mutex, OnceLock},
};

// -----------------------------------------------------------------------------
// Win32 virtual-key map (`remote-desktop-vk-map.ts`)
// -----------------------------------------------------------------------------

/// All modifier VK codes — used to force-release stuck modifiers on teardown.
pub(crate) const MODIFIER_VK_CODES: &[u16] = &[0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0x5b, 0x5c];

/// Resolve a `KeyboardEvent.code` (physical key, layout-independent) to its Win32 virtual-key
/// code; `None` for anything unmapped rather than guessing and injecting the wrong key.
pub(crate) fn code_to_vk(code: &str) -> Option<u16> {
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

// -----------------------------------------------------------------------------
// Input-block classification and viewer notifications (`remote-desktop-input-block.ts`)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputBlockReason {
    Desktop,
    Rejected,
    ElevatedWindow,
}

impl InputBlockReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Rejected => "rejected",
            Self::ElevatedWindow => "elevated-window",
        }
    }
}

/// What the viewer is told: only the block a user can act on from where they are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct InputBlockNotice {
    pub reason: &'static str,
    pub app: Option<String>,
}

pub(crate) fn classify_input_block(
    attached: bool,
    sent: u32,
    count: u32,
    foreground: Option<&ForegroundProcess>,
    own_integrity: Option<u32>,
) -> Option<InputBlockReason> {
    if !attached {
        return Some(InputBlockReason::Desktop);
    }
    if sent != count {
        return Some(InputBlockReason::Rejected);
    }
    if let (Some(fg), Some(own)) = (foreground, own_integrity) {
        if fg.integrity.is_none_or(|lvl| lvl > own) {
            return Some(InputBlockReason::ElevatedWindow);
        }
    }
    None
}

pub(crate) fn notice_for(
    reason: Option<InputBlockReason>,
    fg: Option<&ForegroundProcess>,
) -> Option<InputBlockNotice> {
    match reason {
        Some(InputBlockReason::ElevatedWindow) => Some(InputBlockNotice {
            reason: "elevated-window",
            app: fg.and_then(|f| f.exe.clone()),
        }),
        _ => None,
    }
}

pub(crate) fn describe_input_block(
    reason: InputBlockReason,
    sent: u32,
    count: u32,
    fg: Option<&ForegroundProcess>,
) -> String {
    match reason {
        InputBlockReason::Desktop => "input blocked: cannot reach input desktop".into(),
        InputBlockReason::Rejected => {
            format!("input blocked: SendInput accepted {sent}/{count} events")
        }
        InputBlockReason::ElevatedWindow => {
            let who = match fg {
                Some(ForegroundProcess {
                    pid,
                    exe: Some(exe),
                    ..
                }) if !exe.is_empty() => format!("{exe} (pid {pid})"),
                Some(ForegroundProcess { pid, .. }) => format!("pid {pid}"),
                None => "pid ?".into(),
            };
            format!(
                "input blocked: the window in front, {who}, runs as administrator, and Windows drops remote input \
                 from a non-administrator process while it has focus (even Alt+Tab). Bring another window to the front \
                 on the PC, or run that app without administrator rights."
            )
        }
    }
}

type BlockListener = Arc<dyn Fn(Option<&InputBlockNotice>) + Send + Sync>;

#[derive(Clone)]
struct BlockSubscriber {
    /// Serializes initial snapshot delivery with all subsequent notifications for this
    /// subscriber and tracks the highest `seq` delivered so a slower thread can never regress it.
    delivery: Arc<Mutex<u64>>,
    listener: BlockListener,
}

#[derive(Default)]
struct InputBlockHub {
    seq: u64,
    current: Option<InputBlockNotice>,
    next_id: u64,
    listeners: HashMap<u64, BlockSubscriber>,
}

fn block_hub() -> &'static Mutex<InputBlockHub> {
    static HUB: OnceLock<Mutex<InputBlockHub>> = OnceLock::new();
    HUB.get_or_init(|| Mutex::new(InputBlockHub::default()))
}

/// Drops the registered listener automatically when the session closes.
pub(crate) struct InputBlockSubscription {
    id: u64,
}

impl Drop for InputBlockSubscription {
    fn drop(&mut self) {
        if let Ok(mut g) = block_hub().lock() {
            g.listeners.remove(&self.id);
        }
    }
}

/// The block in force now (`None` = input gets through), for a session that starts mid-block.
#[cfg(test)]
pub(crate) fn current_input_block() -> Option<InputBlockNotice> {
    block_hub().lock().unwrap().current.clone()
}

fn subscribe_input_block_with_hook(
    emit_initial: bool,
    listener: impl Fn(Option<&InputBlockNotice>) + Send + Sync + 'static,
    after_register: impl FnOnce(),
) -> InputBlockSubscription {
    let listener: BlockListener = Arc::new(listener);
    let delivery = Arc::new(Mutex::new(0u64));
    // Hold this subscriber's delivery lock across registration and initial emission so any
    // concurrent `publish_input_block` waits until the initial snapshot has been enqueued.
    let mut last_seq = delivery.lock().unwrap();
    let (id, init_seq, initial) = {
        let mut g = block_hub().lock().unwrap();
        g.next_id += 1;
        let id = g.next_id;
        g.listeners.insert(
            id,
            BlockSubscriber {
                delivery: delivery.clone(),
                listener: listener.clone(),
            },
        );
        (id, g.seq, g.current.clone())
    };
    after_register();
    if emit_initial {
        if let Some(ref blocked) = initial {
            let _ = catch_unwind(AssertUnwindSafe(|| listener(Some(blocked))));
        }
    }
    *last_seq = init_seq;
    drop(last_seq);
    InputBlockSubscription { id }
}

/// Register a listener for every change, including the change back to `None`. When
/// `emit_initial` is true and a block is currently active, the initial blocked notice is
/// delivered strictly before any subsequent notification to this subscriber.
pub(crate) fn on_input_block_change(
    emit_initial: bool,
    listener: impl Fn(Option<&InputBlockNotice>) + Send + Sync + 'static,
) -> InputBlockSubscription {
    subscribe_input_block_with_hook(emit_initial, listener, || {})
}

#[cfg(test)]
pub(crate) fn on_input_block_change_with_hook(
    emit_initial: bool,
    listener: impl Fn(Option<&InputBlockNotice>) + Send + Sync + 'static,
    after_register: impl FnOnce(),
) -> InputBlockSubscription {
    subscribe_input_block_with_hook(emit_initial, listener, after_register)
}

/// Report a state change; repeats are dropped and a failing listener never stops the others.
pub(crate) fn publish_input_block(notice: Option<InputBlockNotice>) {
    let (seq, subs): (u64, Vec<BlockSubscriber>) = {
        let mut g = block_hub().lock().unwrap();
        if g.current == notice {
            return;
        }
        g.seq += 1;
        g.current = notice.clone();
        (g.seq, g.listeners.values().cloned().collect())
    };
    for sub in subs {
        let mut last_seq = sub.delivery.lock().unwrap_or_else(|e| e.into_inner());
        if seq <= *last_seq {
            continue;
        }
        let _ = catch_unwind(AssertUnwindSafe(|| (sub.listener)(notice.as_ref())));
        *last_seq = seq;
    }
}

#[cfg(test)]
pub(crate) fn block_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) fn reset_input_block_for_tests() {
    let mut g = block_hub().lock().unwrap();
    g.seq = 0;
    g.current = None;
    g.listeners.clear();
}

// -----------------------------------------------------------------------------
// Win32 `INPUT` ABI structs & pure event builders (`remote-desktop-input-win32.ts`)
// -----------------------------------------------------------------------------

pub(crate) const INPUT_MOUSE: u32 = 0;
pub(crate) const INPUT_KEYBOARD: u32 = 1;

pub(crate) const MOUSEEVENTF_MOVE: u32 = 0x0001;
pub(crate) const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
pub(crate) const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
pub(crate) const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
pub(crate) const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
pub(crate) const MOUSEEVENTF_WHEEL: u32 = 0x0800;
pub(crate) const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
pub(crate) const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;

pub(crate) const KEYEVENTF_KEYUP: u32 = 0x0002;
pub(crate) const KEYEVENTF_UNICODE: u32 = 0x0004;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InputTargetRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct MouseInput {
    pub dx: i32,
    pub dy: i32,
    pub mouse_data: u32,
    pub dw_flags: u32,
    pub time: u32,
    pub dw_extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct KeybdInput {
    pub w_vk: u16,
    pub w_scan: u16,
    pub dw_flags: u32,
    pub time: u32,
    pub dw_extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct HardwareInput {
    pub u_msg: u32,
    pub w_param_l: u16,
    pub w_param_h: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union WinInputUnion {
    pub mi: MouseInput,
    pub ki: KeybdInput,
    pub hi: HardwareInput,
}

/// Exact C ABI layout of Win32 `INPUT` (40 bytes on x64 / arm64, 28 bytes on x86).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct WinInput {
    pub r#type: u32,
    pub u: WinInputUnion,
}

fn clamp_0_max(value: f64, max: f64) -> f64 {
    if value.is_nan() {
        return 0.0;
    }
    value.clamp(0.0, max)
}

/// Map a captured monitor into `SendInput`'s full virtual-desktop coordinate space (`0..=65535`).
/// Both rectangles use physical pixels, including negative origins for monitors left/above primary.
pub(crate) fn windows_absolute_pointer(
    x_frac: f64,
    y_frac: f64,
    target: Option<InputTargetRect>,
    desktop: InputTargetRect,
) -> Result<(i32, i32), String> {
    let Some(t) = target else {
        return Ok((
            (clamp_0_max(x_frac, 1.0) * 65535.0).round() as i32,
            (clamp_0_max(y_frac, 1.0) * 65535.0).round() as i32,
        ));
    };
    if t == desktop {
        return Ok((
            (clamp_0_max(x_frac, 1.0) * 65535.0).round() as i32,
            (clamp_0_max(y_frac, 1.0) * 65535.0).round() as i32,
        ));
    }
    if desktop.width <= 0 || desktop.height <= 0 || t.width <= 0 || t.height <= 0 {
        return Err("Cannot map pointer without display dimensions".into());
    }
    let axis = |fraction: f64, origin: i32, size: i32, desktop_origin: i32, desktop_size: i32| {
        // Aim at the pixel centre in the 65536-unit input grid so rounding never leaks a
        // right/bottom-edge click onto the adjacent monitor.
        let local = (clamp_0_max(fraction, 1.0) * f64::from(size - 1)).round();
        let pixel = clamp_0_max(
            f64::from(origin - desktop_origin) + local,
            f64::from(desktop_size - 1),
        );
        clamp_0_max(((pixel + 0.5) * 65536.0 / f64::from(desktop_size)).round(), 65535.0) as i32
    };
    Ok((
        axis(x_frac, t.x, t.width, desktop.x, desktop.width),
        axis(y_frac, t.y, t.height, desktop.y, desktop.height),
    ))
}

pub(crate) fn mouse_input(dx: i32, dy: i32, dw_flags: u32, mouse_data: i32) -> WinInput {
    WinInput {
        r#type: INPUT_MOUSE,
        u: WinInputUnion {
            mi: MouseInput {
                dx,
                dy,
                mouse_data: mouse_data as u32,
                dw_flags,
                time: 0,
                dw_extra_info: 0,
            },
        },
    }
}

pub(crate) fn key_input(w_vk: u16, w_scan: u16, dw_flags: u32) -> WinInput {
    WinInput {
        r#type: INPUT_KEYBOARD,
        u: WinInputUnion {
            ki: KeybdInput {
                w_vk,
                w_scan,
                dw_flags,
                time: 0,
                dw_extra_info: 0,
            },
        },
    }
}

pub(crate) fn build_pointer_input(
    x_frac: f64,
    y_frac: f64,
    button: Option<&str>,
    down: Option<bool>,
    target: Option<InputTargetRect>,
    desktop: InputTargetRect,
) -> Result<WinInput, String> {
    let (x_abs, y_abs) = windows_absolute_pointer(x_frac, y_frac, target, desktop)?;
    let mut flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    match button {
        Some("left") => {
            flags |= if down == Some(true) {
                MOUSEEVENTF_LEFTDOWN
            } else {
                MOUSEEVENTF_LEFTUP
            };
        }
        Some("right") => {
            flags |= if down == Some(true) {
                MOUSEEVENTF_RIGHTDOWN
            } else {
                MOUSEEVENTF_RIGHTUP
            };
        }
        _ => {}
    }
    Ok(mouse_input(x_abs, y_abs, flags, 0))
}

pub(crate) fn build_wheel_input(delta_y: f64) -> Option<WinInput> {
    if !delta_y.is_finite() {
        return None;
    }
    let clamped = delta_y.round().clamp(-32768.0, 32767.0) as i32;
    if clamped == 0 {
        return None;
    }
    Some(mouse_input(0, 0, MOUSEEVENTF_WHEEL, clamped))
}

pub(crate) fn build_key_input(code: &str, down: bool) -> Option<WinInput> {
    let vk = code_to_vk(code)?;
    let flags = if down { 0 } else { KEYEVENTF_KEYUP };
    Some(key_input(vk, 0, flags))
}

pub(crate) fn build_text_inputs(text: &str) -> Vec<WinInput> {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(units.len() * 2);
    for unit in units {
        out.push(key_input(0, unit, KEYEVENTF_UNICODE));
        out.push(key_input(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
    }
    out
}

pub(crate) fn build_release_modifiers_inputs() -> Vec<WinInput> {
    MODIFIER_VK_CODES
        .iter()
        .map(|&vk| key_input(vk, 0, KEYEVENTF_KEYUP))
        .collect()
}

// -----------------------------------------------------------------------------
// Real Windows FFI (`user32.dll`) on a dedicated input desktop thread
// -----------------------------------------------------------------------------

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::remote_desktop::{
        host::RemoteDisplay,
        win32_integrity::{foreground_process, own_integrity},
    };
    use std::{
        ffi::c_void,
        mem::size_of,
        sync::mpsc,
        thread,
    };

    /// `((DPI_AWARENESS_CONTEXT)-4)` — `PER_MONITOR_AWARE_V2`.
    const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: *mut c_void = (-4isize) as *mut c_void;

    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;

    /// Real `DESKTOP_*` access rights needed by `OpenInputDesktop` + `SetThreadDesktop` (`0x1A1`).
    const DESKTOP_READOBJECTS: u32 = 0x0001;
    const DESKTOP_JOURNALPLAYBACK: u32 = 0x0020;
    const DESKTOP_WRITEOBJECTS: u32 = 0x0080;
    const DESKTOP_SWITCHDESKTOP: u32 = 0x0100;
    const INPUT_DESKTOP_ACCESS: u32 =
        DESKTOP_READOBJECTS | DESKTOP_JOURNALPLAYBACK | DESKTOP_WRITEOBJECTS | DESKTOP_SWITCHDESKTOP;

    /// `WINSTA_ALL_ACCESS` — enough to attach to `"winsta0"` from a non-interactive station.
    const WINSTA_ALL_ACCESS: u32 = 0x37f;

    #[link(name = "user32")]
    extern "system" {
        fn SendInput(c_inputs: u32, p_inputs: *const WinInput, cb_size: i32) -> u32;
        fn SetProcessDpiAwarenessContext(value: *mut c_void) -> i32;
        fn SetThreadDpiAwarenessContext(dpi_context: *mut c_void) -> *mut c_void;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn OpenInputDesktop(dw_flags: u32, f_inherit: i32, dw_desired_access: u32) -> *mut c_void;
        fn SetThreadDesktop(h_desktop: *mut c_void) -> i32;
        fn CloseDesktop(h_desktop: *mut c_void) -> i32;
        fn OpenWindowStationW(
            lpsz_win_sta: *const u16,
            f_inherit: i32,
            dw_desired_access: u32,
        ) -> *mut c_void;
        fn SetProcessWindowStation(h_win_sta: *mut c_void) -> i32;
    }

    struct ThreadDpiGuard(*mut c_void);

    impl Drop for ThreadDpiGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { SetThreadDpiAwarenessContext(self.0) };
            }
        }
    }

    /// Virtual screen bounds in physical pixels (`windowsVirtualScreen`).
    pub(crate) fn windows_virtual_screen() -> InputTargetRect {
        let prev = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let _guard = ThreadDpiGuard(prev);
        unsafe {
            InputTargetRect {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }

    fn ensure_interactive_station() {
        // `"winsta0\0"` in UTF-16LE
        const WINSTA0: [u16; 8] = [
            b'w' as u16,
            b'i' as u16,
            b'n' as u16,
            b's' as u16,
            b't' as u16,
            b'a' as u16,
            b'0' as u16,
            0,
        ];
        let hwinsta = unsafe { OpenWindowStationW(WINSTA0.as_ptr(), 0, WINSTA_ALL_ACCESS) };
        if !hwinsta.is_null() {
            unsafe { SetProcessWindowStation(hwinsta) };
        }
    }

    fn attach_to_input_desktop(attached_desktop: &mut *mut c_void) -> bool {
        let hdesk = unsafe { OpenInputDesktop(0, 0, INPUT_DESKTOP_ACCESS) };
        if hdesk.is_null() {
            return false;
        }
        let ok = unsafe { SetThreadDesktop(hdesk) } != 0;
        if ok {
            if !attached_desktop.is_null() && *attached_desktop != hdesk {
                unsafe { CloseDesktop(*attached_desktop) };
            }
            *attached_desktop = hdesk;
        } else {
            unsafe { CloseDesktop(hdesk) };
        }
        ok
    }

    /// `WM_COMMAND` the taskbar answers with "minimise all windows" (the Shell's `MinimizeAll`,
    /// what Win+M does). Its own process owns the minimising, so an app running as administrator
    /// goes down too, which a `SendInput` Win+D cannot make it do.
    const WM_COMMAND: u32 = 0x0111;
    const TRAY_MINIMIZE_ALL: usize = 419;
    /// Minimising animates; the foreground is read again only after it has settled.
    const SHOW_DESKTOP_SETTLE: std::time::Duration = std::time::Duration::from_millis(400);

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class_name: *const u16, window_name: *const u16) -> *mut c_void;
        fn PostMessageW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> i32;
    }

    enum Job {
        Send(Vec<WinInput>),
        ShowDesktop,
    }

    struct SendReq {
        job: Job,
        reply: mpsc::SyncSender<Result<(), String>>,
    }

    /// Asks the input desktop's taskbar to minimise every window.
    fn minimise_all_windows() -> Result<(), String> {
        let class: Vec<u16> = "Shell_TrayWnd\0".encode_utf16().collect();
        let tray = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
        if tray.is_null() {
            return Err("The taskbar is not running on this PC, so there is nothing to minimise the windows.".into());
        }
        if unsafe { PostMessageW(tray, WM_COMMAND, TRAY_MINIMIZE_ALL, 0) } == 0 {
            return Err("Windows did not accept the request to show the desktop.".into());
        }
        Ok(())
    }

    /// Works out whether input gets through now and tells the viewers when that changed.
    fn refresh_block(attached: bool, sent: u32, count: u32, last_block: &mut Option<String>) {
        let foreground = if attached { foreground_process() } else { None };
        let reason = classify_input_block(attached, sent, count, foreground.as_ref(), own_integrity());
        let key = reason.map(|r| {
            let pid = foreground.as_ref().map(|f| f.pid.to_string()).unwrap_or_default();
            format!("{}:{pid}", r.as_str())
        });
        if key == *last_block {
            return;
        }
        let was_blocked = last_block.is_some();
        *last_block = key;
        publish_input_block(notice_for(reason, foreground.as_ref()));
        match reason {
            None if was_blocked => {
                log_info!("remote-desktop", "input reaches the input desktop again");
            }
            None => {}
            Some(r) => {
                log_warn!("remote-desktop", "{}", describe_input_block(r, sent, count, foreground.as_ref()));
            }
        }
    }

    fn input_worker() -> &'static mpsc::Sender<SendReq> {
        static WORKER: OnceLock<mpsc::Sender<SendReq>> = OnceLock::new();
        WORKER.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<SendReq>();
            let _ = thread::Builder::new()
                .name("ppm-rd-win32-input".into())
                .spawn(move || {
                    // Best-effort process DPI awareness + interactive window station once.
                    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
                    ensure_interactive_station();

                    let mut attached_desktop: *mut c_void = std::ptr::null_mut();
                    let mut last_block: Option<String> = None;

                    while let Ok(req) = rx.recv() {
                        let outcome = match req.job {
                            Job::Send(inputs) if inputs.is_empty() => Ok(()),
                            Job::Send(inputs) => {
                                let attached = attach_to_input_desktop(&mut attached_desktop);
                                let count = inputs.len() as u32;
                                let sent = unsafe {
                                    SendInput(count, inputs.as_ptr(), size_of::<WinInput>() as i32)
                                };
                                refresh_block(attached, sent, count, &mut last_block);
                                Ok(())
                            }
                            Job::ShowDesktop => {
                                let attached = attach_to_input_desktop(&mut attached_desktop);
                                let outcome = if attached {
                                    minimise_all_windows()
                                } else {
                                    Err("PPM cannot reach the screen the PC shows right now (a lock or sign-in screen?).".into())
                                };
                                if outcome.is_ok() {
                                    thread::sleep(SHOW_DESKTOP_SETTLE);
                                }
                                // The elevated window is gone from the front: say so now instead of
                                // waiting for the next pointer move to find out.
                                refresh_block(attached, 1, 1, &mut last_block);
                                outcome
                            }
                        };
                        let _ = req.reply.send(outcome);
                    }

                    if !attached_desktop.is_null() {
                        unsafe { CloseDesktop(attached_desktop) };
                    }
                });
            tx
        })
    }

    fn run_job(job: Job) -> Result<(), String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        input_worker()
            .send(SendReq {
                job,
                reply: reply_tx,
            })
            .map_err(|_| "Windows input worker stopped".to_string())?;
        reply_rx
            .recv()
            .map_err(|_| "Windows input worker exited before completing the request".to_string())?
    }

    fn send_raw(inputs: Vec<WinInput>) -> Result<(), String> {
        if inputs.is_empty() {
            return Ok(());
        }
        run_job(Job::Send(inputs))
    }

    /// Minimises every window on the PC and reports whether input reaches the front window now.
    /// Blocks for about half a second while the windows go down.
    pub(crate) fn show_desktop() -> Result<(), String> {
        run_job(Job::ShowDesktop)
    }

    pub(crate) fn inject_pointer(
        x_frac: f64,
        y_frac: f64,
        button: Option<&str>,
        down: Option<bool>,
        display: Option<&RemoteDisplay>,
    ) -> Result<(), String> {
        let target = display.map(|d| InputTargetRect {
            x: d.x,
            y: d.y,
            width: i32::try_from(d.width).unwrap_or(i32::MAX),
            height: i32::try_from(d.height).unwrap_or(i32::MAX),
        });
        let desktop = windows_virtual_screen();
        let ev = build_pointer_input(x_frac, y_frac, button, down, target, desktop)?;
        send_raw(vec![ev])
    }

    pub(crate) fn inject_wheel(dy: f64) -> Result<(), String> {
        let Some(ev) = build_wheel_input(dy) else {
            return Ok(());
        };
        send_raw(vec![ev])
    }

    pub(crate) fn inject_key(code: &str, down: bool) -> Result<bool, String> {
        let Some(ev) = build_key_input(code, down) else {
            return Ok(false);
        };
        send_raw(vec![ev])?;
        Ok(true)
    }

    pub(crate) fn inject_text(text: &str) -> Result<bool, String> {
        let inputs = build_text_inputs(text);
        if !inputs.is_empty() {
            send_raw(inputs)?;
        }
        Ok(true)
    }

    pub(crate) fn release_all_modifiers() -> Result<(), String> {
        let _ = send_raw(build_release_modifiers_inputs());
        Ok(())
    }
}

#[cfg(windows)]
pub(crate) use imp::{
    inject_key, inject_pointer, inject_text, inject_wheel, release_all_modifiers, show_desktop,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_desktop::win32_integrity::{INTEGRITY_HIGH, INTEGRITY_LOW, INTEGRITY_MEDIUM};
    use std::mem::{offset_of, size_of};

    fn physical(
        x: f64,
        y: f64,
        target: InputTargetRect,
        desktop: InputTargetRect,
    ) -> (i32, i32) {
        let (ax, ay) = windows_absolute_pointer(x, y, Some(target), desktop).unwrap();
        let px = desktop.x + ((i64::from(ax) * i64::from(desktop.width)) / 65536) as i32;
        let py = desktop.y + ((i64::from(ay) * i64::from(desktop.height)) / 65536) as i32;
        (px, py)
    }

    #[test]
    fn win32_input_struct_matches_x64_abi_size_and_offsets() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<WinInput>(), 40);
            assert_eq!(offset_of!(WinInput, r#type), 0);
            assert_eq!(offset_of!(WinInput, u), 8);
            assert_eq!(offset_of!(MouseInput, dx), 0);
            assert_eq!(offset_of!(MouseInput, dy), 4);
            assert_eq!(offset_of!(MouseInput, mouse_data), 8);
            assert_eq!(offset_of!(MouseInput, dw_flags), 12);
            assert_eq!(offset_of!(MouseInput, time), 16);
            assert_eq!(offset_of!(KeybdInput, w_vk), 0);
            assert_eq!(offset_of!(KeybdInput, w_scan), 2);
            assert_eq!(offset_of!(KeybdInput, dw_flags), 4);
            assert_eq!(offset_of!(KeybdInput, time), 8);
        }
    }

    #[test]
    fn code_to_vk_maps_keys_modifiers_and_rejects_unknown() {
        assert_eq!(code_to_vk("KeyA"), Some(0x41));
        assert_eq!(code_to_vk("KeyZ"), Some(0x5a));
        assert_eq!(code_to_vk("Digit0"), Some(0x30));
        assert_eq!(code_to_vk("Digit9"), Some(0x39));
        assert_eq!(code_to_vk("ShiftLeft"), Some(0xa0));
        assert_eq!(code_to_vk("ControlRight"), Some(0xa3));
        assert_eq!(code_to_vk("ArrowUp"), Some(0x26));
        assert_eq!(code_to_vk("F12"), Some(0x7b));
        assert_eq!(code_to_vk("Quote"), Some(0xde));
        assert_eq!(code_to_vk("SomeMadeUpCode"), None);

        let resolved: Vec<u16> = [
            "ShiftLeft",
            "ShiftRight",
            "ControlLeft",
            "ControlRight",
            "AltLeft",
            "AltRight",
            "MetaLeft",
            "MetaRight",
        ]
        .into_iter()
        .filter_map(code_to_vk)
        .collect();
        for &vk in MODIFIER_VK_CODES {
            assert!(resolved.contains(&vk), "modifier VK {vk:#x} missing");
        }
    }

    #[test]
    fn mobile_function_keys_and_shortcuts_build_balanced_windows_events() {
        // The phone Fn row and shortcut chips send physical KeyboardEvent.code values.
        // Verify the actual SendInput payloads, including VK_SNAPSHOT (Print Screen).
        let mut keys = vec![("PrintScreen".to_string(), 0x2c), ("AltLeft".into(), 0xa4),
            ("ControlLeft".into(), 0xa2), ("ShiftLeft".into(), 0xa0), ("Escape".into(), 0x1b)];
        keys.extend((1..=12).map(|n| (format!("F{n}"), 0x6f + n)));
        for (code, expected_vk) in keys {
            for down in [true, false] {
                let event = build_key_input(&code, down).expect("phone key must be mapped");
                assert_eq!(event.r#type, INPUT_KEYBOARD, "{code}");
                unsafe {
                    assert_eq!(event.u.ki.w_vk, expected_vk, "{code}");
                    assert_eq!(event.u.ki.w_scan, 0, "{code}");
                    assert_eq!(event.u.ki.dw_flags, if down { 0 } else { KEYEVENTF_KEYUP }, "{code}");
                }
            }
        }
    }

    #[test]
    fn windows_absolute_pointer_maps_multi_monitor_negative_origins_and_all_displays() {
        let desktop = InputTargetRect { x: 0, y: 0, width: 3840, height: 1080 };
        let left = InputTargetRect { x: 0, y: 0, width: 1920, height: 1080 };
        let right = InputTargetRect { x: 1920, y: 0, width: 1920, height: 1080 };
        assert_eq!(physical(0.0, 0.0, left, desktop), (0, 0));
        assert_eq!(physical(1.0, 1.0, left, desktop), (1919, 1079));
        assert_eq!(physical(0.0, 0.0, right, desktop), (1920, 0));
        assert_eq!(physical(1.0, 1.0, right, desktop), (3839, 1079));

        // Negative origins and unequal sizes.
        let neg_desktop = InputTargetRect { x: -2560, y: -1440, width: 6000, height: 2880 };
        let upper_left = InputTargetRect { x: -2560, y: -1440, width: 2560, height: 1440 };
        let primary = InputTargetRect { x: 0, y: 0, width: 3440, height: 1440 };
        assert_eq!(physical(0.0, 0.0, upper_left, neg_desktop), (-2560, -1440));
        assert_eq!(physical(1.0, 1.0, upper_left, neg_desktop), (-1, -1));
        assert_eq!(physical(0.5, 0.5, upper_left, neg_desktop), (-1280, -720));
        assert_eq!(physical(0.5, 0.5, primary, neg_desktop), (1720, 720));

        // Stacked layout.
        let stacked = InputTargetRect { x: 0, y: -1440, width: 3440, height: 2880 };
        assert_eq!(
            physical(0.25, 0.5, InputTargetRect { height: 1440, ..stacked }, stacked),
            (860, -720)
        );
        assert_eq!(
            physical(0.25, 0.5, InputTargetRect { y: 0, height: 1440, ..stacked }, stacked),
            (860, 720)
        );

        // Out-of-range fractions clamp inside the selected monitor.
        let clamp_desktop = InputTargetRect { x: -1920, y: 0, width: 3840, height: 1080 };
        let target = InputTargetRect { x: 0, y: 0, width: 1920, height: 1080 };
        assert_eq!(physical(-4.0, 8.0, target, clamp_desktop), (0, 1079));
        assert_eq!(physical(4.0, -8.0, target, clamp_desktop), (1919, 0));

        // Whole-desktop / None target.
        let all_desktop = InputTargetRect { x: -1920, y: -1080, width: 3840, height: 2160 };
        for t in [Some(all_desktop), None] {
            assert_eq!(windows_absolute_pointer(0.5, 0.5, t, all_desktop).unwrap(), (32768, 32768));
            assert_eq!(windows_absolute_pointer(-1.0, 2.0, t, all_desktop).unwrap(), (0, 65535));
        }

        // Missing desktop dimensions refused when target != desktop.
        let err = windows_absolute_pointer(
            0.5,
            0.5,
            Some(target),
            InputTargetRect { x: 0, y: 0, width: 0, height: 0 },
        )
        .unwrap_err();
        assert!(err.contains("Cannot map pointer without display dimensions"));
    }

    #[test]
    fn event_builders_encode_pointer_wheel_key_unicode_and_modifier_release() {
        let desktop = InputTargetRect { x: 0, y: 0, width: 1920, height: 1080 };
        let click = build_pointer_input(0.5, 0.5, Some("left"), Some(true), None, desktop).unwrap();
        assert_eq!(click.r#type, INPUT_MOUSE);
        unsafe {
            assert_eq!(click.u.mi.dx, 32768);
            assert_eq!(click.u.mi.dy, 32768);
            assert_eq!(
                click.u.mi.dw_flags,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_LEFTDOWN
            );
        }

        let r_up = build_pointer_input(0.0, 1.0, Some("right"), Some(false), None, desktop).unwrap();
        unsafe {
            assert_eq!(
                r_up.u.mi.dw_flags,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_RIGHTUP
            );
        }

        assert!(build_wheel_input(0.0).is_none());
        assert!(build_wheel_input(0.4).is_none());
        let w = build_wheel_input(-99999.0).unwrap();
        unsafe {
            assert_eq!(w.u.mi.dw_flags, MOUSEEVENTF_WHEEL);
            assert_eq!(w.u.mi.mouse_data as i32, -32768);
        }
        let w_pos = build_wheel_input(120.0).unwrap();
        unsafe {
            assert_eq!(w_pos.u.mi.mouse_data as i32, 120);
        }

        let kd = build_key_input("KeyA", true).unwrap();
        assert_eq!(kd.r#type, INPUT_KEYBOARD);
        unsafe {
            assert_eq!(kd.u.ki.w_vk, 0x41);
            assert_eq!(kd.u.ki.w_scan, 0);
            assert_eq!(kd.u.ki.dw_flags, 0);
        }
        let ku = build_key_input("KeyA", false).unwrap();
        unsafe {
            assert_eq!(ku.u.ki.w_vk, 0x41);
            assert_eq!(ku.u.ki.dw_flags, KEYEVENTF_KEYUP);
        }
        assert!(build_key_input("UnknownKey", true).is_none());

        // Surrogate pair ("😀" = 2 UTF-16 units) produces 4 events (down/up per unit).
        let text = build_text_inputs("A😀");
        assert_eq!(text.len(), 6);
        unsafe {
            assert_eq!(text[0].u.ki.w_vk, 0);
            assert_eq!(text[0].u.ki.w_scan, b'A' as u16);
            assert_eq!(text[0].u.ki.dw_flags, KEYEVENTF_UNICODE);
            assert_eq!(text[1].u.ki.dw_flags, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
            assert_eq!(text[2].u.ki.w_scan, 0xD83D);
            assert_eq!(text[4].u.ki.w_scan, 0xDE00);
        }
        assert!(build_text_inputs("").is_empty());

        let mods = build_release_modifiers_inputs();
        assert_eq!(mods.len(), MODIFIER_VK_CODES.len());
        for (ev, &vk) in mods.iter().zip(MODIFIER_VK_CODES.iter()) {
            assert_eq!(ev.r#type, INPUT_KEYBOARD);
            unsafe {
                assert_eq!(ev.u.ki.w_vk, vk);
                assert_eq!(ev.u.ki.dw_flags, KEYEVENTF_KEYUP);
            }
        }
    }

    #[test]
    fn input_block_classification_descriptions_and_pubsub_match_ts_oracle() {
        let wireguard = ForegroundProcess {
            pid: 7904,
            exe: Some("wireguard.exe".into()),
            integrity: Some(INTEGRITY_HIGH),
        };
        let browser = ForegroundProcess {
            pid: 2544,
            exe: Some("browser.exe".into()),
            integrity: Some(INTEGRITY_MEDIUM),
        };
        let sandboxed = ForegroundProcess {
            pid: 39864,
            exe: Some("browser.exe".into()),
            integrity: Some(INTEGRITY_LOW),
        };
        let unreadable = ForegroundProcess {
            pid: 5,
            exe: None,
            integrity: None,
        };

        assert_eq!(
            classify_input_block(true, 1, 1, Some(&wireguard), Some(INTEGRITY_MEDIUM)),
            Some(InputBlockReason::ElevatedWindow)
        );
        assert_eq!(
            classify_input_block(true, 1, 1, Some(&unreadable), Some(INTEGRITY_MEDIUM)),
            Some(InputBlockReason::ElevatedWindow)
        );
        assert_eq!(classify_input_block(true, 1, 1, Some(&browser), Some(INTEGRITY_MEDIUM)), None);
        assert_eq!(classify_input_block(true, 1, 1, Some(&sandboxed), Some(INTEGRITY_MEDIUM)), None);
        assert_eq!(classify_input_block(true, 1, 1, None, Some(INTEGRITY_MEDIUM)), None);
        assert_eq!(classify_input_block(true, 1, 1, Some(&wireguard), Some(INTEGRITY_HIGH)), None);
        assert_eq!(classify_input_block(true, 1, 1, Some(&wireguard), None), None);
        assert_eq!(
            classify_input_block(false, 1, 1, Some(&wireguard), Some(INTEGRITY_MEDIUM)),
            Some(InputBlockReason::Desktop)
        );
        assert_eq!(
            classify_input_block(true, 0, 1, Some(&browser), Some(INTEGRITY_MEDIUM)),
            Some(InputBlockReason::Rejected)
        );

        assert_eq!(InputBlockReason::Desktop.as_str(), "desktop");
        assert_eq!(InputBlockReason::Rejected.as_str(), "rejected");
        assert_eq!(InputBlockReason::ElevatedWindow.as_str(), "elevated-window");

        let desc = describe_input_block(InputBlockReason::ElevatedWindow, 1, 1, Some(&wireguard));
        assert!(desc.contains("wireguard.exe (pid 7904)"));
        assert!(desc.contains("administrator"));
        assert!(desc.contains("Bring another window to the front"));
        assert_eq!(
            describe_input_block(InputBlockReason::Rejected, 0, 2, None),
            "input blocked: SendInput accepted 0/2 events"
        );
        assert_eq!(
            describe_input_block(InputBlockReason::Desktop, 0, 1, None),
            "input blocked: cannot reach input desktop"
        );

        assert_eq!(notice_for(Some(InputBlockReason::Desktop), None), None);
        assert_eq!(notice_for(Some(InputBlockReason::Rejected), Some(&browser)), None);

        // Pubsub deduplication, clear, drop-unsubscribe, and panic isolation.
        let _lock = block_test_lock();
        reset_input_block_for_tests();
        let seen: Arc<Mutex<Vec<Option<InputBlockNotice>>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_c = seen.clone();
        let _panicky = on_input_block_change(false, |_| panic!("socket gone"));
        let sub = on_input_block_change(false, move |n| seen_c.lock().unwrap().push(n.cloned()));

        publish_input_block(notice_for(Some(InputBlockReason::ElevatedWindow), Some(&wireguard)));
        publish_input_block(notice_for(Some(InputBlockReason::ElevatedWindow), Some(&wireguard)));
        assert_eq!(
            current_input_block(),
            Some(InputBlockNotice {
                reason: "elevated-window",
                app: Some("wireguard.exe".into()),
            })
        );
        publish_input_block(notice_for(None, Some(&browser)));
        drop(sub);
        publish_input_block(notice_for(Some(InputBlockReason::ElevatedWindow), Some(&wireguard)));

        let got = seen.lock().unwrap().clone();
        assert_eq!(
            got,
            vec![
                Some(InputBlockNotice {
                    reason: "elevated-window",
                    app: Some("wireguard.exe".into()),
                }),
                None,
            ]
        );
        reset_input_block_for_tests();
    }
}
