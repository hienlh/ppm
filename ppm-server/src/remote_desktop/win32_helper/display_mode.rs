//! Gives the virtual display a usable size once it is on (`virtual-display-mode.ts`). Windows starts
//! the driver at its first mode, 800x600@30; changing a mode is an ordinary user call
//! (`ChangeDisplaySettingsExW`), so PPM does it itself right after the SYSTEM task enables the device.
//! The change is dynamic only (flags 0): nothing is written to the registry.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
}

pub(crate) const TARGET_WIDTH: u32 = 1920;
pub(crate) const TARGET_HEIGHT: u32 = 1080;
/// `ChangeDisplaySettingsExW` flags: 0 = change now, save nothing.
pub(crate) const MODE_CHANGE_FLAGS: u32 = 0;

/// 1920x1080 at the highest refresh up to 60 Hz; else the largest mode no bigger than that.
pub(crate) fn choose_virtual_display_mode(modes: &[DisplayMode]) -> Option<DisplayMode> {
    let mut exact: Vec<DisplayMode> =
        modes.iter().copied().filter(|m| m.width == TARGET_WIDTH && m.height == TARGET_HEIGHT && m.refresh <= 60).collect();
    exact.sort_by(|a, b| b.refresh.cmp(&a.refresh));
    if let Some(m) = exact.first() {
        return Some(*m);
    }
    let mut fits: Vec<DisplayMode> = modes.iter().copied().filter(|m| m.width <= TARGET_WIDTH && m.height <= TARGET_HEIGHT).collect();
    fits.sort_by(|a, b| {
        (u64::from(b.width) * u64::from(b.height))
            .cmp(&(u64::from(a.width) * u64::from(a.height)))
            .then(b.refresh.cmp(&a.refresh))
    });
    fits.first().copied()
}

#[cfg(windows)]
mod native {
    use super::{choose_virtual_display_mode, DisplayMode, MODE_CHANGE_FLAGS};
    use std::ffi::c_void;

    const DISPLAY_DEVICE_SIZE: usize = 840; // cb + DeviceName[32] + DeviceString[128] + StateFlags + DeviceID[128] + DeviceKey[128]
    const DEVMODE_SIZE: usize = 220;
    const DM_SIZE: usize = 68;
    const DM_FIELDS: usize = 72;
    const DM_WIDTH: usize = 172;
    const DM_HEIGHT: usize = 176;
    const DM_FREQUENCY: usize = 184;
    const DM_PELSWIDTH: u32 = 0x80000;
    const DM_PELSHEIGHT: u32 = 0x100000;
    const DM_DISPLAYFREQUENCY: u32 = 0x400000;
    const DISPLAY_DEVICE_ATTACHED_TO_DESKTOP: u32 = 0x1;
    const ENUM_CURRENT_SETTINGS: u32 = 0xFFFF_FFFF;

    #[link(name = "user32")]
    extern "system" {
        fn EnumDisplayDevicesW(device: *const u16, index: u32, dd: *mut c_void, flags: u32) -> i32;
        fn EnumDisplaySettingsW(device: *const u16, mode: u32, dm: *mut c_void) -> i32;
        fn ChangeDisplaySettingsExW(device: *const u16, dm: *mut c_void, hwnd: *mut c_void, flags: u32, param: *mut c_void) -> i32;
    }

    fn u32_at(b: &[u8], off: usize) -> u32 {
        u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
    }
    fn set_u32(b: &mut [u8], off: usize, v: u32) {
        b[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn read_wide(b: &[u8], off: usize, chars: usize) -> String {
        let units: Vec<u16> = (0..chars).map(|i| u16::from_le_bytes([b[off + i * 2], b[off + i * 2 + 1]])).take_while(|c| *c != 0).collect();
        String::from_utf16_lossy(&units)
    }
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The virtual display's device name (`\\.\DISPLAYn`) when it is attached to this session's desktop.
    fn find_attached() -> Option<String> {
        for i in 0..32 {
            let mut dd = vec![0u8; DISPLAY_DEVICE_SIZE];
            set_u32(&mut dd, 0, DISPLAY_DEVICE_SIZE as u32);
            // SAFETY: `dd` is a zeroed DISPLAY_DEVICEW of the size its `cb` field states.
            if unsafe { EnumDisplayDevicesW(std::ptr::null(), i, dd.as_mut_ptr().cast(), 0) } == 0 {
                break;
            }
            let flags = u32_at(&dd, 324);
            if flags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0 && read_wide(&dd, 68, 128).to_lowercase().contains("virtual display driver") {
                return Some(read_wide(&dd, 4, 32));
            }
        }
        None
    }

    pub(crate) fn is_attached() -> bool {
        find_attached().is_some()
    }

    fn new_devmode() -> Vec<u8> {
        let mut dm = vec![0u8; DEVMODE_SIZE];
        dm[DM_SIZE..DM_SIZE + 2].copy_from_slice(&(DEVMODE_SIZE as u16).to_le_bytes());
        dm
    }

    pub(crate) fn apply() -> bool {
        let Some(device) = find_attached() else {
            log_warn!("remote-desktop", "virtual display mode: no attached Virtual Display Driver device");
            return false;
        };
        let name = wide(&device);
        let mut modes = Vec::new();
        for m in 0..1000 {
            let mut dm = new_devmode();
            // SAFETY: `name` is NUL-terminated and `dm` is a DEVMODEW with its size set.
            if unsafe { EnumDisplaySettingsW(name.as_ptr(), m, dm.as_mut_ptr().cast()) } == 0 {
                break;
            }
            modes.push(DisplayMode { width: u32_at(&dm, DM_WIDTH), height: u32_at(&dm, DM_HEIGHT), refresh: u32_at(&dm, DM_FREQUENCY) });
        }
        let Some(target) = choose_virtual_display_mode(&modes) else {
            log_warn!("remote-desktop", "virtual display mode: nothing suitable among {} modes", modes.len());
            return false;
        };
        let mut dm = new_devmode();
        // SAFETY: as above.
        unsafe { EnumDisplaySettingsW(name.as_ptr(), ENUM_CURRENT_SETTINGS, dm.as_mut_ptr().cast()) };
        if u32_at(&dm, DM_WIDTH) == target.width && u32_at(&dm, DM_HEIGHT) == target.height {
            return true;
        }
        set_u32(&mut dm, DM_WIDTH, target.width);
        set_u32(&mut dm, DM_HEIGHT, target.height);
        set_u32(&mut dm, DM_FREQUENCY, target.refresh);
        set_u32(&mut dm, DM_FIELDS, DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY);
        // SAFETY: as above; the other pointers may be null.
        let result = unsafe {
            ChangeDisplaySettingsExW(name.as_ptr(), dm.as_mut_ptr().cast(), std::ptr::null_mut(), MODE_CHANGE_FLAGS, std::ptr::null_mut())
        };
        log_info!("remote-desktop", "virtual display mode {device} -> {}x{}@{}: result={result}", target.width, target.height, target.refresh);
        result == 0
    }
}

/// Whether this session is showing the virtual display right now. False off Windows.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_virtual_display_attached() -> bool {
    #[cfg(windows)]
    {
        native::is_attached()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Find the virtual display's device and set its mode. Best effort: logs and returns false.
pub(crate) fn apply_virtual_display_mode() -> bool {
    #[cfg(windows)]
    {
        native::apply()
    }
    #[cfg(not(windows))]
    {
        false
    }
}
