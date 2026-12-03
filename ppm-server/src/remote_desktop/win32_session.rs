//! Windows session state detection (`remote-desktop-win32-session.ts`).
//!
//! Reads the current process's Windows session id, its `WTS_CONNECTSTATE_CLASS`, and whether it is
//! attached to the physical console. Pure enum mapping stays cross-platform (`#[cfg(any(windows, test))]`)
//! for unit tests on Linux and Windows; Win32 FFI (`kernel32.dll`, `wtsapi32.dll`) is `#[cfg(windows)]`.

/// `WTS_CONNECTSTATE_CLASS`, in enum order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowsConnectState {
    Active,
    Connected,
    ConnectQuery,
    Shadow,
    Disconnected,
    Idle,
    Listen,
    Reset,
    Down,
    Init,
}

impl WindowsConnectState {
    /// `WTS_CONNECTSTATE_CLASS` value -> state; `None` for anything outside `0..=9`.
    #[cfg(any(windows, test))]
    pub(crate) fn from_wts_code(value: i32) -> Option<Self> {
        Some(match value {
            0 => Self::Active,
            1 => Self::Connected,
            2 => Self::ConnectQuery,
            3 => Self::Shadow,
            4 => Self::Disconnected,
            5 => Self::Idle,
            6 => Self::Listen,
            7 => Self::Reset,
            8 => Self::Down,
            9 => Self::Init,
            _ => return None,
        })
    }

    #[allow(dead_code)] // Mirrors TS `WindowsConnectState` wire/display spellings.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Connected => "connected",
            Self::ConnectQuery => "connect-query",
            Self::Shadow => "shadow",
            Self::Disconnected => "disconnected",
            Self::Idle => "idle",
            Self::Listen => "listen",
            Self::Reset => "reset",
            Self::Down => "down",
            Self::Init => "init",
        }
    }
}

/// Which Windows session this PPM process lives in, and whether it is attached to the console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowsSessionInfo {
    /// The PPM process's own session id.
    #[allow(dead_code)] // Consumed by `win32_session_row` and future capabilities wiring.
    pub session_id: u32,
    pub state: WindowsConnectState,
    /// Whether this session is the one on the PC's physical console right now.
    #[allow(dead_code)] // Consumed by capabilities / live checks.
    pub is_console: bool,
}

#[cfg(windows)]
mod imp {
    use super::{WindowsConnectState, WindowsSessionInfo};
    use std::ffi::c_void;

    /// `WTS_INFO_CLASS.WTSConnectState`.
    const WTS_CONNECT_STATE: i32 = 8;
    /// `WTSGetActiveConsoleSessionId` when no session is attached to the console.
    const NO_CONSOLE_SESSION: u32 = 0xffff_ffff;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn ProcessIdToSessionId(dw_process_id: u32, p_session_id: *mut u32) -> i32;
        fn WTSGetActiveConsoleSessionId() -> u32;
    }

    #[link(name = "wtsapi32")]
    extern "system" {
        fn WTSQuerySessionInformationW(
            h_server: *mut c_void,
            session_id: u32,
            wts_info_class: i32,
            pp_buffer: *mut *mut c_void,
            p_bytes_returned: *mut u32,
        ) -> i32;
        fn WTSFreeMemory(p_memory: *mut c_void);
    }

    struct WtsBuf(*mut c_void);

    impl Drop for WtsBuf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { WTSFreeMemory(self.0) };
            }
        }
    }

    fn query_session_state(session_id: u32) -> Option<WindowsConnectState> {
        let mut raw: *mut c_void = std::ptr::null_mut();
        let mut bytes: u32 = 0;
        let ok = unsafe {
            WTSQuerySessionInformationW(
                std::ptr::null_mut(),
                session_id,
                WTS_CONNECT_STATE,
                &mut raw,
                &mut bytes,
            )
        };
        if ok == 0 || raw.is_null() {
            return None;
        }
        let _guard = WtsBuf(raw);
        if bytes < 4 {
            return None;
        }
        let code = unsafe { std::ptr::read_unaligned(raw as *const i32) };
        WindowsConnectState::from_wts_code(code)
    }

    /// This process's session and its state; `None` when Windows refuses to answer.
    pub(crate) fn read_windows_session() -> Option<WindowsSessionInfo> {
        let mut session_id: u32 = 0;
        let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) };
        if ok == 0 {
            return None;
        }
        let state = query_session_state(session_id)?;
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        Some(WindowsSessionInfo {
            session_id,
            state,
            is_console: console != NO_CONSOLE_SESSION && console == session_id,
        })
    }
}

#[cfg(windows)]
pub(crate) use imp::read_windows_session;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_state_maps_all_wts_enum_values_and_rejects_out_of_range() {
        let expected = [
            (0, WindowsConnectState::Active, "active"),
            (1, WindowsConnectState::Connected, "connected"),
            (2, WindowsConnectState::ConnectQuery, "connect-query"),
            (3, WindowsConnectState::Shadow, "shadow"),
            (4, WindowsConnectState::Disconnected, "disconnected"),
            (5, WindowsConnectState::Idle, "idle"),
            (6, WindowsConnectState::Listen, "listen"),
            (7, WindowsConnectState::Reset, "reset"),
            (8, WindowsConnectState::Down, "down"),
            (9, WindowsConnectState::Init, "init"),
        ];
        for (code, variant, name) in expected {
            let parsed = WindowsConnectState::from_wts_code(code);
            assert_eq!(parsed, Some(variant));
            assert_eq!(parsed.unwrap().as_str(), name);
        }
        assert_eq!(WindowsConnectState::from_wts_code(-1), None);
        assert_eq!(WindowsConnectState::from_wts_code(10), None);
        assert_eq!(WindowsConnectState::from_wts_code(i32::MAX), None);
    }

    #[cfg(windows)]
    #[test]
    fn read_windows_session_returns_current_process_session() {
        let info = read_windows_session().expect("Windows session query must succeed on Windows");
        assert!(!info.state.as_str().is_empty());
    }
}
