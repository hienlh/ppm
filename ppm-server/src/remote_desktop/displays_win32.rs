//! Windows monitor rectangles in physical pixels (`remote-desktop-displays-win32.ts`).
//!
//! Pure decoding, placeholder filtering (`WinDisc` / `\\.\WinDisc`), deduplication, and
//! numeric-aware sorting stay cross-platform so they are unit-tested on Linux and Windows alike.
//! Win32 FFI (`user32.dll` / `kernel32.dll`) is gated behind `#[cfg(windows)]`.

use super::host::RemoteDisplay;
#[cfg(any(windows, test))]
use std::collections::HashSet;

#[cfg(any(windows, test))]
pub(crate) const MONITOR_INFO_EX_SIZE: usize = 104; // MONITORINFO (40 bytes) + WCHAR szDevice[32]

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct VirtualScreen {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Windows' stand-in "display" for a session with no output at all. Measured: the device name
/// comes back as a bare `WinDisc`, with no `\\.\` prefix; both spellings are matched.
#[cfg(any(windows, test))]
pub(crate) fn is_placeholder_display(device_name: &str) -> bool {
    let stripped = device_name.strip_prefix(r"\\.\").unwrap_or(device_name);
    stripped.eq_ignore_ascii_case("windisc")
}

#[cfg(any(windows, test))]
fn display_label(device: &str) -> String {
    const PREFIX: &str = r"\\.\DISPLAY";
    if device
        .get(..PREFIX.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(PREFIX))
    {
        format!("Display {}", &device[PREFIX.len()..])
    } else {
        device.to_string()
    }
}

/// Decode `MONITORINFOEXW`, including signed origins for monitors left/above the primary.
#[cfg(any(windows, test))]
pub(crate) fn decode_windows_monitor_info(info: &[u8]) -> Option<RemoteDisplay> {
    if info.len() < MONITOR_INFO_EX_SIZE {
        return None;
    }
    let x = i32::from_le_bytes(info[4..8].try_into().ok()?);
    let y = i32::from_le_bytes(info[8..12].try_into().ok()?);
    let right = i32::from_le_bytes(info[12..16].try_into().ok()?);
    let bottom = i32::from_le_bytes(info[16..20].try_into().ok()?);
    let width = i64::from(right) - i64::from(x);
    let height = i64::from(bottom) - i64::from(y);
    if width <= 0 || height <= 0 || width > i64::from(u32::MAX) || height > i64::from(u32::MAX) {
        return None;
    }
    let mut units = Vec::with_capacity(32);
    for chunk in info[40..MONITOR_INFO_EX_SIZE].chunks_exact(2) {
        let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    let device = String::from_utf16_lossy(&units);
    if device.is_empty() || is_placeholder_display(&device) {
        return None;
    }
    let flags = u32::from_le_bytes(info[36..40].try_into().ok()?);
    Some(RemoteDisplay {
        label: display_label(&device),
        id: device,
        primary: (flags & 1) != 0,
        x,
        y,
        width: width as u32,
        height: height as u32,
        capture_index: 0,
    })
}

/// Deduplicate by `id`, sort primary first then English numeric-aware order
/// (`localeCompare(..., "en", { numeric: true })`), and assign `capture_index`.
#[cfg(any(windows, test))]
pub(crate) fn finalize_windows_displays(monitors: Vec<RemoteDisplay>) -> Vec<RemoteDisplay> {
    let mut seen = HashSet::with_capacity(monitors.len());
    let mut out: Vec<RemoteDisplay> = monitors
        .into_iter()
        .filter(|d| seen.insert(d.id.clone()))
        .collect();

    let mut prefs = icu_collator::CollatorPreferences::default();
    prefs.numeric_ordering = Some(icu_collator::preferences::CollationNumericOrdering::True);
    let collator = icu_collator::Collator::try_new(prefs, Default::default()).ok();

    out.sort_by(|a, b| {
        b.primary.cmp(&a.primary).then_with(|| {
            if let Some(ref c) = collator {
                c.compare(&a.id, &b.id)
            } else {
                a.id.cmp(&b.id)
            }
        })
    });
    for (index, display) in out.iter_mut().enumerate() {
        display.capture_index = index;
    }
    out
}

#[cfg(windows)]
mod native {
    use super::{
        decode_windows_monitor_info, finalize_windows_displays, VirtualScreen,
        MONITOR_INFO_EX_SIZE,
    };
    use crate::remote_desktop::host::RemoteDisplay;
    use std::{ffi::c_void, ptr, sync::OnceLock};

    const PER_MONITOR_AWARE_V2: *mut c_void = (-4isize) as *mut c_void;
    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;

    type MonitorEnumProc =
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, isize) -> i32;
    type SetThreadDpiAwarenessContextFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;

    #[link(name = "user32")]
    extern "system" {
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn EnumDisplayMonitors(
            hdc: *mut c_void,
            lprc_clip: *const c_void,
            lpfn_enum: MonitorEnumProc,
            dw_data: isize,
        ) -> i32;
        fn GetMonitorInfoW(h_monitor: *mut c_void, lpmi: *mut u8) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
    }

    #[repr(C, align(4))]
    struct RawMonitorInfoEx([u8; MONITOR_INFO_EX_SIZE]);

    fn set_thread_dpi_fn() -> Option<SetThreadDpiAwarenessContextFn> {
        static FN: OnceLock<Option<SetThreadDpiAwarenessContextFn>> = OnceLock::new();
        *FN.get_or_init(|| {
            const USER32_W: [u16; 11] = [
                b'u' as u16,
                b's' as u16,
                b'e' as u16,
                b'r' as u16,
                b'3' as u16,
                b'2' as u16,
                b'.' as u16,
                b'd' as u16,
                b'l' as u16,
                b'l' as u16,
                0,
            ];
            unsafe {
                let hmod = GetModuleHandleW(USER32_W.as_ptr());
                if hmod.is_null() {
                    return None;
                }
                let sym = GetProcAddress(hmod, b"SetThreadDpiAwarenessContext\0".as_ptr());
                if sym.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<
                        *const c_void,
                        SetThreadDpiAwarenessContextFn,
                    >(sym))
                }
            }
        })
    }

    /// Thread-scoped DPI awareness so physical pixels are reported regardless of process DPI mode.
    /// Restores the previous context on drop before control returns to the caller.
    struct DpiAwarenessGuard {
        func: Option<SetThreadDpiAwarenessContextFn>,
        previous: *mut c_void,
    }

    impl DpiAwarenessGuard {
        fn enter() -> Self {
            let func = set_thread_dpi_fn();
            let previous = func
                .map(|f| unsafe { f(PER_MONITOR_AWARE_V2) })
                .unwrap_or(ptr::null_mut());
            Self { func, previous }
        }
    }

    impl Drop for DpiAwarenessGuard {
        fn drop(&mut self) {
            if let Some(f) = self.func {
                if !self.previous.is_null() {
                    unsafe {
                        f(self.previous);
                    }
                }
            }
        }
    }

    unsafe extern "system" fn enum_monitor_cb(
        monitor: *mut c_void,
        _hdc: *mut c_void,
        _rect: *mut c_void,
        lparam: isize,
    ) -> i32 {
        let _ = std::panic::catch_unwind(|| {
            let mut raw = RawMonitorInfoEx([0u8; MONITOR_INFO_EX_SIZE]);
            raw.0[0..4].copy_from_slice(&(MONITOR_INFO_EX_SIZE as u32).to_le_bytes());
            if GetMonitorInfoW(monitor, raw.0.as_mut_ptr()) != 0 {
                if let Some(display) = decode_windows_monitor_info(&raw.0) {
                    let monitors = &mut *(lparam as *mut Vec<RemoteDisplay>);
                    monitors.push(display);
                }
            }
        });
        1
    }

    #[allow(dead_code)]
    pub(super) fn windows_virtual_screen() -> VirtualScreen {
        let _dpi = DpiAwarenessGuard::enter();
        unsafe {
            VirtualScreen {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }

    pub(super) fn list_windows_displays() -> Vec<RemoteDisplay> {
        let mut monitors: Vec<RemoteDisplay> = Vec::new();
        {
            let _dpi = DpiAwarenessGuard::enter();
            let ok = unsafe {
                EnumDisplayMonitors(
                    ptr::null_mut(),
                    ptr::null(),
                    enum_monitor_cb,
                    (&mut monitors as *mut Vec<RemoteDisplay>) as isize,
                )
            };
            if ok == 0 {
                monitors.clear();
            }
        }
        finalize_windows_displays(monitors)
    }
}

#[allow(dead_code)]
#[cfg(windows)]
pub(crate) fn windows_virtual_screen() -> VirtualScreen {
    native::windows_virtual_screen()
}

#[allow(dead_code)]
#[cfg(not(windows))]
pub(crate) fn windows_virtual_screen() -> VirtualScreen {
    VirtualScreen::default()
}

#[cfg(windows)]
pub(crate) fn list_windows_displays() -> Vec<RemoteDisplay> {
    native::list_windows_displays()
}

#[cfg(not(windows))]
pub(crate) fn list_windows_displays() -> Vec<RemoteDisplay> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor_info(device: &str, rect: [i32; 4], primary: bool) -> [u8; MONITOR_INFO_EX_SIZE] {
        let mut bytes = [0u8; MONITOR_INFO_EX_SIZE];
        bytes[0..4].copy_from_slice(&(MONITOR_INFO_EX_SIZE as u32).to_le_bytes());
        for (i, val) in rect.iter().enumerate() {
            let off = 4 + i * 4;
            bytes[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
        bytes[36..40].copy_from_slice(&(if primary { 1u32 } else { 0u32 }).to_le_bytes());
        for (i, unit) in device.encode_utf16().take(31).enumerate() {
            let off = 40 + i * 2;
            bytes[off..off + 2].copy_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn reads_full_monitor_bounds_not_work_area_and_preserves_negative_offsets() {
        let mut bytes = monitor_info(r"\\.\DISPLAY2", [-2560, -1440, 0, 0], false);
        // Shorter work area excludes the taskbar; must be ignored in favor of rcMonitor.
        bytes[32..36].copy_from_slice(&(-40i32).to_le_bytes());
        assert_eq!(
            decode_windows_monitor_info(&bytes),
            Some(RemoteDisplay {
                id: r"\\.\DISPLAY2".into(),
                label: "Display 2".into(),
                primary: false,
                x: -2560,
                y: -1440,
                width: 2560,
                height: 1440,
                capture_index: 0,
            })
        );
    }

    #[test]
    fn identifies_primary_by_flag_and_normalizes_display_label_case_insensitively() {
        let primary = decode_windows_monitor_info(&monitor_info(
            r"\\.\DISPLAY3",
            [0, 0, 3840, 2160],
            true,
        ))
        .unwrap();
        assert_eq!(primary.id, r"\\.\DISPLAY3");
        assert_eq!(primary.label, "Display 3");
        assert!(primary.primary);
        assert_eq!((primary.width, primary.height), (3840, 2160));

        let lower = decode_windows_monitor_info(&monitor_info(
            r"\\.\display12",
            [1920, 0, 3840, 1080],
            false,
        ))
        .unwrap();
        assert_eq!(lower.label, "Display 12");

        let custom =
            decode_windows_monitor_info(&monitor_info("MONITOR_CUSTOM", [0, 0, 800, 600], false))
                .unwrap();
        assert_eq!(custom.label, "MONITOR_CUSTOM");
    }

    #[test]
    fn drops_windisc_placeholders_and_keeps_real_displays() {
        assert!(is_placeholder_display(r"\\.\WinDisc"));
        assert!(is_placeholder_display("WinDisc"));
        assert!(is_placeholder_display("WINDISC"));
        assert!(is_placeholder_display(r"\\.\windisc"));
        assert!(!is_placeholder_display(r"\\.\DISPLAY7"));
        assert!(!is_placeholder_display("WinDisc2"));

        assert_eq!(
            decode_windows_monitor_info(&monitor_info(r"\\.\WinDisc", [0, 0, 1920, 1080], true)),
            None
        );
        assert_eq!(
            decode_windows_monitor_info(&monitor_info("WinDisc", [0, 0, 800, 600], true)),
            None
        );
        assert!(
            decode_windows_monitor_info(&monitor_info(r"\\.\DISPLAY7", [0, 0, 1920, 1080], true))
                .is_some()
        );
    }

    #[test]
    fn ignores_incomplete_or_empty_monitor_records() {
        assert_eq!(decode_windows_monitor_info(&[0u8; 40]), None);
        assert_eq!(
            decode_windows_monitor_info(&monitor_info("", [0, 0, 100, 100], false)),
            None
        );
        assert_eq!(
            decode_windows_monitor_info(&monitor_info(r"\\.\DISPLAY1", [0, 0, 0, 100], false)),
            None
        );
        assert_eq!(
            decode_windows_monitor_info(&monitor_info(r"\\.\DISPLAY1", [100, 0, 50, 100], false)),
            None
        );
    }

    #[test]
    fn deduplicates_sorts_primary_first_then_numeric_en_and_sets_capture_index() {
        let raw = vec![
            decode_windows_monitor_info(&monitor_info(
                r"\\.\DISPLAY10",
                [3840, 0, 5760, 1080],
                false,
            ))
            .unwrap(),
            decode_windows_monitor_info(&monitor_info(
                r"\\.\DISPLAY2",
                [-1920, 0, 0, 1080],
                false,
            ))
            .unwrap(),
            // Duplicate of DISPLAY2 with different geometry must be dropped (first wins).
            decode_windows_monitor_info(&monitor_info(r"\\.\DISPLAY2", [0, 0, 640, 480], false))
                .unwrap(),
            decode_windows_monitor_info(&monitor_info(r"\\.\DISPLAY3", [0, 0, 3840, 2160], true))
                .unwrap(),
            decode_windows_monitor_info(&monitor_info(
                r"\\.\DISPLAY1",
                [1920, 0, 3840, 1080],
                false,
            ))
            .unwrap(),
        ];

        let sorted = finalize_windows_displays(raw);
        let ids: Vec<&str> = sorted.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                r"\\.\DISPLAY3",
                r"\\.\DISPLAY1",
                r"\\.\DISPLAY2",
                r"\\.\DISPLAY10",
            ]
        );
        assert_eq!(
            sorted.iter().map(|d| d.capture_index).collect::<Vec<_>>(),
            vec![0, 1, 2, 3]
        );
        // First DISPLAY2 entry won deduplication.
        assert_eq!((sorted[2].x, sorted[2].width), (-1920, 1920));
    }
}
