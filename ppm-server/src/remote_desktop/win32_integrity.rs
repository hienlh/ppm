//! Process mandatory integrity levels on Windows (`remote-desktop-win32-integrity.ts`).
//!
//! Reads PPM's own integrity level (once, by opening our own pid rather than the pseudo-handle
//! `-1`) and the foreground window's owning process integrity level (cached by pid, not HWND), so
//! `win32_input` can distinguish UIPI-blocked sends to elevated windows from normal input.

/// A token's mandatory integrity level, the RID of its label SID: Medium = `0x2000`, High = `0x3000`.
#[allow(dead_code)] // Used by tests and Windows UIPI diagnostics.
pub(crate) const INTEGRITY_LOW: u32 = 0x1000;
#[allow(dead_code)]
pub(crate) const INTEGRITY_MEDIUM: u32 = 0x2000;
#[allow(dead_code)]
pub(crate) const INTEGRITY_HIGH: u32 = 0x3000;
#[allow(dead_code)]
pub(crate) const INTEGRITY_SYSTEM: u32 = 0x4000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ForegroundProcess {
    pub pid: u32,
    /// Executable file name, when it could be read.
    pub exe: Option<String>,
    /// `None` when the process's token cannot be opened from PPM, which itself means it outranks
    /// PPM (an elevated process of the same user refuses a Medium caller).
    pub integrity: Option<u32>,
}

/// Extract the file basename from a Win32 full image path (`full.split("\\").pop() || null`).
pub(crate) fn exe_basename_from_win_path(full: &str) -> Option<String> {
    full.rsplit('\\')
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(windows)]
mod imp {
    use super::{exe_basename_from_win_path, ForegroundProcess};
    use std::{
        ffi::c_void,
        sync::{Mutex, OnceLock},
    };

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_INTEGRITY_LEVEL: u32 = 25;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const MAX_TOKEN_INFO_BYTES: usize = 4096;

    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> *mut c_void;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn GetLastError() -> u32;
        fn QueryFullProcessImageNameW(
            h_process: *mut c_void,
            dw_flags: u32,
            lp_exe_name: *mut u16,
            lpdw_size: *mut u32,
        ) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(
            process_handle: *mut c_void,
            desired_access: u32,
            token_handle: *mut *mut c_void,
        ) -> i32;
        fn GetTokenInformation(
            token_handle: *mut c_void,
            token_information_class: u32,
            token_information: *mut c_void,
            token_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
        fn GetSidSubAuthorityCount(p_sid: *mut c_void) -> *mut u8;
        fn GetSidSubAuthority(p_sid: *mut c_void, n_sub_authority: u32) -> *mut u32;
    }

    struct HandleGuard(*mut c_void);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    /// Reads the process's mandatory integrity level, or `None` when its token cannot be opened.
    fn integrity_of_handle(process: *mut c_void) -> Option<u32> {
        let mut token: *mut c_void = std::ptr::null_mut();
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 || token.is_null() {
            return None;
        }
        let _token_guard = HandleGuard(token);

        // 8-byte aligned buffer (`[usize; 16]` = 128 bytes on 64-bit) matching `TOKEN_MANDATORY_LABEL`.
        let mut stack_words = [0usize; 16];
        let mut heap_words: Vec<usize> = Vec::new();
        let mut needed: u32 = 0;
        let stack_bytes = std::mem::size_of_val(&stack_words) as u32;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TOKEN_INTEGRITY_LEVEL,
                stack_words.as_mut_ptr() as *mut c_void,
                stack_bytes,
                &mut needed,
            )
        };
        let (buf_ptr, out_bytes): (*const usize, usize) = if ok != 0 {
            (stack_words.as_ptr(), needed as usize)
        } else if unsafe { GetLastError() } == ERROR_INSUFFICIENT_BUFFER
            && (needed as usize) <= MAX_TOKEN_INFO_BYTES
            && needed > 0
        {
            let word_size = std::mem::size_of::<usize>();
            let words = (needed as usize).div_ceil(word_size);
            heap_words.resize(words, 0);
            let mut needed2: u32 = 0;
            let ok2 = unsafe {
                GetTokenInformation(
                    token,
                    TOKEN_INTEGRITY_LEVEL,
                    heap_words.as_mut_ptr() as *mut c_void,
                    (words * word_size) as u32,
                    &mut needed2,
                )
            };
            if ok2 == 0 {
                return None;
            }
            (heap_words.as_ptr(), needed2 as usize)
        } else {
            return None;
        };

        if out_bytes < std::mem::size_of::<*mut c_void>() {
            return None;
        }
        // `TOKEN_MANDATORY_LABEL { SID_AND_ATTRIBUTES Label }`: the `PSID` pointer comes first.
        let sid = unsafe { *(buf_ptr as *const *mut c_void) };
        if sid.is_null() {
            return None;
        }
        let count_ptr = unsafe { GetSidSubAuthorityCount(sid) };
        if count_ptr.is_null() {
            return None;
        }
        let count = unsafe { *count_ptr };
        if count == 0 {
            return None;
        }
        let rid_ptr = unsafe { GetSidSubAuthority(sid, u32::from(count - 1)) };
        if rid_ptr.is_null() {
            return None;
        }
        Some(unsafe { *rid_ptr })
    }

    fn exe_of_handle(process: *mut c_void) -> Option<String> {
        let mut name = [0u16; 520];
        let mut size = name.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(process, 0, name.as_mut_ptr(), &mut size) };
        if ok == 0 {
            return None;
        }
        let len = (size as usize).min(name.len());
        let full = String::from_utf16_lossy(&name[..len]);
        exe_basename_from_win_path(&full)
    }

    /// Integrity level and executable basename of a process; `integrity: None` when it outranks PPM.
    pub(crate) fn inspect_process(pid: u32) -> ForegroundProcess {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        // A process PPM may not even query (a protected or SYSTEM one) is above it, too.
        if handle.is_null() {
            return ForegroundProcess {
                pid,
                exe: None,
                integrity: None,
            };
        }
        let _guard = HandleGuard(handle);
        ForegroundProcess {
            pid,
            exe: exe_of_handle(handle),
            integrity: integrity_of_handle(handle),
        }
    }

    /// PPM's own integrity level (Medium for a normal user session), read once by pid.
    pub(crate) fn own_integrity() -> Option<u32> {
        static OWN: OnceLock<Option<u32>> = OnceLock::new();
        *OWN.get_or_init(|| inspect_process(std::process::id()).integrity)
    }

    /// The process owning the foreground window of the input desktop this thread is attached to.
    /// Keyed by pid, not window handle: Windows reuses handles, and two windows of one app share
    /// an integrity level.
    pub(crate) fn foreground_process() -> Option<ForegroundProcess> {
        static CACHED: OnceLock<Mutex<Option<(u32, ForegroundProcess)>>> = OnceLock::new();
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            return None;
        }
        let cache = CACHED.get_or_init(|| Mutex::new(None));
        let mut g = cache.lock().unwrap();
        if let Some((cached_pid, ref info)) = *g {
            if cached_pid == pid {
                return Some(info.clone());
            }
        }
        let info = inspect_process(pid);
        *g = Some((pid, info.clone()));
        Some(info)
    }
}

#[cfg(windows)]
pub(crate) use imp::{foreground_process, own_integrity};
#[cfg(all(windows, test))]
pub(crate) use imp::inspect_process;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_basename_extracts_filename_or_none_on_empty() {
        assert_eq!(
            exe_basename_from_win_path(r"C:\Program Files\WireGuard\wireguard.exe").as_deref(),
            Some("wireguard.exe")
        );
        assert_eq!(exe_basename_from_win_path("ppm-server.exe").as_deref(), Some("ppm-server.exe"));
        assert_eq!(exe_basename_from_win_path(""), None);
        assert_eq!(exe_basename_from_win_path(r"C:\Windows\"), None);
    }

    #[cfg(windows)]
    #[test]
    fn reads_own_integrity_and_matches_inspect_process_by_pid() {
        let mine = own_integrity().expect("own integrity level must be readable on Windows");
        assert!(
            [INTEGRITY_MEDIUM, INTEGRITY_HIGH, INTEGRITY_SYSTEM].contains(&mine),
            "unexpected integrity RID: {mine:#x}"
        );
        let me = inspect_process(std::process::id());
        assert_eq!(me.integrity, Some(mine));
        let exe = me.exe.expect("own exe basename must be readable").to_ascii_lowercase();
        assert!(exe.ends_with(".exe"), "unexpected exe name: {exe}");
    }
}
