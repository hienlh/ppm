//! The console session and the worker inside it.
//!
//! The service follows whichever session Windows has put on the console; the one exception is a
//! relay viewer bringing its own user's session back (`console_reclaim`, after a fresh sign-in). The worker is started with a copy of the service's own SYSTEM token
//! retargeted at that session (only SYSTEM can open the secure desktop), initially on
//! `winsta0\winlogon`. Session-placement code is copied from the September helper
//! (`native/ppm-remote-helper/src/session/{inject,privileges}.rs`).

use std::ffi::c_void;
use std::path::Path;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID, WAIT_TIMEOUT};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetLengthSid, GetTokenInformation, TokenUser, TOKEN_USER, DuplicateTokenEx, LookupPrivilegeValueW, SecurityImpersonation, SetTokenInformation,
    TokenPrimary, TokenSessionId, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_ADJUST_SESSIONID, TOKEN_ALL_ACCESS, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSUserName, WTSINFOEXW,
};
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW,
    CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
};

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The session attached to the physical console, or `None` while Windows is switching.
pub fn console_session() -> Option<u32> {
    let id = unsafe { WTSGetActiveConsoleSessionId() };
    (id != 0xFFFF_FFFF).then_some(id)
}

/// The SID bytes of a token's user.
pub unsafe fn token_user(token: HANDLE) -> Option<Vec<u8>> {
    let mut needed = 0u32;
    let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
    let mut buf = vec![0u8; needed as usize];
    GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), needed, &mut needed).ok()?;
    let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
    let len = GetLengthSid(sid) as usize;
    Some(std::slice::from_raw_parts(sid.0 as *const u8, len).to_vec())
}

/// Whether someone is signed in to `session` (an empty user name means the sign-in screen).
pub fn user_signed_in(session: u32) -> bool {
    unsafe {
        let mut buf = PWSTR::null();
        let mut bytes = 0u32;
        if WTSQuerySessionInformationW(None, session, WTSUserName, &mut buf, &mut bytes).is_err() || buf.is_null() {
            return false;
        }
        let signed_in = bytes > 2 && *buf.0 != 0;
        WTSFreeMemory(buf.0.cast());
        signed_in
    }
}

/// The lock flag Windows keeps for `session` (`WTSSessionInfoEx`), `None` when it cannot be read.
/// Read-only: nothing here changes the session.
pub fn session_locked(session: u32) -> Option<bool> {
    unsafe {
        let mut buf = PWSTR::null();
        let mut bytes = 0u32;
        if WTSQuerySessionInformationW(None, session, WTSSessionInfoEx, &mut buf, &mut bytes).is_err() || buf.is_null() {
            return None;
        }
        let mut flags = None;
        if bytes as usize >= std::mem::size_of::<WTSINFOEXW>() {
            let info = &*(buf.0 as *const WTSINFOEXW);
            if info.Level == 1 {
                flags = Some(info.Data.WTSInfoExLevel1.SessionFlags as u32);
            }
        }
        WTSFreeMemory(buf.0.cast());
        flags.and_then(crate::surface::lock_flag)
    }
}

fn enable_privilege(name: &str) -> Result<(), String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token)
            .map_err(|e| format!("OpenProcessToken: {e}"))?;
        let wide = wide_null(name);
        let mut luid = LUID::default();
        let looked_up = LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(wide.as_ptr()), &mut luid);
        let result = looked_up.and_then(|_| {
            let privileges = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
            };
            AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None)
        });
        let _ = CloseHandle(token);
        result.map_err(|e| format!("enable {name}: {e}"))
    }
}

/// A running worker. Dropping it does not stop the process; call [`Worker::terminate`].
pub struct Worker {
    pub pid: u32,
    pub session: u32,
    process: HANDLE,
}

unsafe impl Send for Worker {}

impl Worker {
    pub fn is_running(&self) -> bool {
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_TIMEOUT }
    }

    /// Ends exactly this process (the handle we created), nothing else.
    pub fn terminate(&self) {
        unsafe {
            let _ = TerminateProcess(self.process, 1);
            let _ = WaitForSingleObject(self.process, 5_000);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.process);
        }
    }
}

/// Start `exe worker <args>` as SYSTEM inside `session`, on `winsta0\winlogon`.
pub fn spawn_worker(session: u32, exe: &Path, args: &[String]) -> Result<Worker, String> {
    enable_privilege("SeAssignPrimaryTokenPrivilege")?;
    enable_privilege("SeIncreaseQuotaPrivilege")?;
    unsafe {
        let mut own = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_SESSIONID | TOKEN_ADJUST_DEFAULT,
            &mut own,
        )
        .map_err(|e| format!("OpenProcessToken: {e}"))?;
        let mut token = HANDLE::default();
        let dup = DuplicateTokenEx(own, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut token);
        let _ = CloseHandle(own);
        dup.map_err(|e| format!("DuplicateTokenEx: {e}"))?;

        let sid = session;
        if let Err(e) = SetTokenInformation(token, TokenSessionId, (&sid as *const u32).cast::<c_void>(), 4) {
            let _ = CloseHandle(token);
            return Err(format!("SetTokenInformation(session {session}): {e}"));
        }

        let mut cmdline = wide_null(&format!("\"{}\" worker {}", exe.display(), args.join(" ")));
        let mut desktop = wide_null("winsta0\\winlogon");
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        let created = CreateProcessAsUserW(
            Some(token),
            PCWSTR::null(),
            Some(PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            None,
            PCWSTR::null(),
            &startup,
            &mut info,
        );
        let _ = CloseHandle(token);
        created.map_err(|e| format!("CreateProcessAsUserW(session {session}): {e}"))?;
        let _ = CloseHandle(info.hThread);
        Ok(Worker { pid: info.dwProcessId, session, process: info.hProcess })
    }
}
