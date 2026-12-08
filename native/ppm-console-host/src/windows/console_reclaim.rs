//! The Win32 half of bringing a user's session back to the console (`crate::reclaim` holds the
//! decisions): reading which sessions exist and whose they are, and the one call that moves a
//! session onto the machine's screen.
//!
//! Security design D8 forbids that call everywhere else. `tests/forbidden_calls.rs` holds it to one
//! declaration and one call, inside `bring_session_to_console`, which only the relay's `reclaim`
//! (a sealed message after a fresh sign-in, `relay_pipe`) reaches.

use super::session::{console_session, token_user};
use crate::reclaim::{SessionState, UserSession};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::RemoteDesktop::{WTSActive, WTSDisconnected, WTSEnumerateSessionsW, WTSFreeMemory, WTSQueryUserToken, WTS_SESSION_INFOW};

#[link(name = "wtsapi32")]
#[allow(non_snake_case)]
extern "system" {
    fn WTSConnectSessionW(LogonId: u32, TargetLogonId: u32, pPassword: *const u16, bWait: i32) -> i32;
}

/// Every session someone is signed in to, with its user and state. Session 0 (services) and
/// sessions with no user (the sign-in screen, listeners) are left out. Needs SYSTEM (the user's
/// token of another session is not anyone else's to read).
pub fn user_sessions() -> Vec<UserSession> {
    let console = console_session();
    let mut out = Vec::new();
    unsafe {
        let mut list: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count = 0u32;
        if WTSEnumerateSessionsW(None, 0, 1, &mut list, &mut count).is_err() || list.is_null() {
            return out;
        }
        for info in std::slice::from_raw_parts(list, count as usize) {
            if info.SessionId == 0 {
                continue;
            }
            let mut token = HANDLE::default();
            if WTSQueryUserToken(info.SessionId, &mut token).is_err() {
                continue;
            }
            let sid = token_user(token);
            let _ = CloseHandle(token);
            let Some(sid) = sid else { continue };
            let state = if info.State == WTSDisconnected {
                SessionState::Disconnected
            } else if info.State == WTSActive && Some(info.SessionId) == console {
                SessionState::Console
            } else if info.State == WTSActive {
                SessionState::Remote
            } else {
                SessionState::Other
            };
            out.push(UserSession { id: info.SessionId, sid, state });
        }
        WTSFreeMemory(list.cast());
    }
    out
}

/// Moves `session` onto the machine's screen, in place of whatever the console shows now (the
/// sign-in screen). From SYSTEM no password is asked, which is exactly why only a viewer that
/// signed in with a fresh scan and then asked may reach this. Waits for Windows to finish.
pub fn bring_session_to_console(session: u32, console: u32) -> Result<(), String> {
    let empty: [u16; 1] = [0];
    if unsafe { WTSConnectSessionW(session, console, empty.as_ptr(), 1) } != 0 {
        Ok(())
    } else {
        Err(format!("moving session {session} to the console: {}", std::io::Error::last_os_error()))
    }
}
