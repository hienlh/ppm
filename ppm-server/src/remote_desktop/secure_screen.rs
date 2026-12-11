//! Waiting out a secure screen on a Windows host (a UAC prompt, the lock or sign-in screen,
//! Ctrl+Alt+Del). Port of `remote-desktop-win32-input-desktop.ts`,
//! `remote-desktop-secure-screen-wait.ts` and `isSecureScreenFailure` (TS 3d73c58b6, 39d72fb17).
//!
//! Windows puts every one of those screens on the `Winlogon` desktop, which only SYSTEM may open.
//! PPM runs on the user's `Default` desktop, so while such a screen is up gdigrab answers
//! `Failed to capture image (error 5)` and a new ffmpeg cannot even open its output
//! (`Output file does not contain any stream`). Rather than ending the session with ffmpeg's
//! words, the session keeps the socket, tells the viewer (`{type:"secureScreen", active}`), polls
//! the input desktop once a second and captures again by itself once `Default` is back
//! (`RemoteDesktopSession::wait_for_secure_screen`).
//!
//! Built on Windows and in tests; everything but the Win32 calls is pure and tested on Linux.

use super::win32_session::WindowsConnectState as ConnectState;
use regex::Regex;
use std::sync::OnceLock;

/// How often the input desktop is read while a secure screen is up.
pub(crate) const SECURE_SCREEN_POLL_MS: u64 = 1_000;
/// When the input desktop cannot be read, the capture is retried this long after the wait began.
pub(crate) const SECURE_SCREEN_BLIND_RETRY_MS: u64 = 5_000;
/// A capture that fails this soon after a resume gets another wait instead of ending the session:
/// right as a UAC prompt closes, gdigrab can still be refused once.
pub(crate) const SECURE_RESUME_GRACE_MS: u64 = 3_000;
/// Failed resumes in a row before a capture that is truly broken ends the session.
pub(crate) const MAX_SECURE_RESUME_FAILURES: u32 = 3;

/// Said to the viewer when the capture could not start again after the screen closed.
pub(crate) const RESUME_FAILED_MESSAGE: &str =
    "The picture could not be captured again after the secure screen closed. Reconnect to try again.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputDesktopState {
    Default,
    Secure,
    Unknown,
}

/// What the two Win32 calls returned. Refused means a desktop the user may not open, which on an
/// interactive window station is the Winlogon desktop; the name is read back to be sure.
pub(crate) fn classify_input_desktop(opened: bool, name: Option<&str>) -> InputDesktopState {
    if !opened {
        return InputDesktopState::Secure;
    }
    match name {
        None => InputDesktopState::Unknown,
        Some(n) if n.eq_ignore_ascii_case("default") => InputDesktopState::Default,
        Some(_) => InputDesktopState::Secure,
    }
}

fn refused_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\berror 5\)|access is denied|does not contain any stream").unwrap())
}

/// Whether a capture that just died did so because the PC shows a secure screen rather than
/// because something is broken. A disconnected session is never this (it keeps its own message);
/// when the input desktop cannot be read, ffmpeg's refusal on a connected session is taken as the
/// secure screen, which is what it was on every Windows host measured.
pub(crate) fn is_secure_screen_failure(
    reason: &str,
    session: Option<ConnectState>,
    desktop: InputDesktopState,
) -> bool {
    if session == Some(ConnectState::Disconnected) {
        return false;
    }
    match desktop {
        InputDesktopState::Secure => true,
        InputDesktopState::Default => false,
        InputDesktopState::Unknown => refused_regex().is_match(reason),
    }
}

/// The counting half of `waitForSecureScreen`: whether this capture failure starts a wait.
/// A failure inside the grace after a resume counts toward the limit and waits again without
/// asking why; any other failure resets the count (the last resume worked) and waits only for a
/// secure screen. `is_secure` is asked only in that second case.
pub(crate) fn should_wait(
    now: u64,
    last_resume_at: u64,
    failures: &mut u32,
    is_secure: impl FnOnce() -> bool,
) -> bool {
    let just_resumed = last_resume_at != 0 && now.saturating_sub(last_resume_at) < SECURE_RESUME_GRACE_MS;
    if just_resumed {
        *failures += 1;
        return *failures <= MAX_SECURE_RESUME_FAILURES;
    }
    *failures = 0;
    is_secure()
}

/// One poll of the wait: whether to capture again now. A secure desktop keeps waiting; one that
/// cannot be read is retried blind once `SECURE_SCREEN_BLIND_RETRY_MS` has passed.
pub(crate) fn resume_due(desktop: InputDesktopState, waited_ms: u64) -> bool {
    match desktop {
        InputDesktopState::Secure => false,
        InputDesktopState::Unknown => waited_ms >= SECURE_SCREEN_BLIND_RETRY_MS,
        InputDesktopState::Default => true,
    }
}

/// The input desktop right now; `Unknown` when the calls fail.
#[cfg(windows)]
pub(crate) use imp::read_input_desktop;

#[cfg(windows)]
mod imp {
    use super::{classify_input_desktop, InputDesktopState};
    use std::ffi::c_void;

    /// `DESKTOP_READOBJECTS`: the least access that still says whether the desktop can be opened.
    const DESKTOP_READOBJECTS: u32 = 0x0001;
    /// `GetUserObjectInformationW` index for the object's name.
    const UOI_NAME: i32 = 2;

    #[link(name = "user32")]
    extern "system" {
        fn OpenInputDesktop(dw_flags: u32, f_inherit: i32, dw_desired_access: u32) -> *mut c_void;
        fn GetUserObjectInformationW(
            h_obj: *mut c_void,
            n_index: i32,
            pv_info: *mut c_void,
            n_length: u32,
            lpn_length_needed: *mut u32,
        ) -> i32;
        fn CloseDesktop(h_desktop: *mut c_void) -> i32;
    }

    struct Desktop(*mut c_void);

    impl Drop for Desktop {
        fn drop(&mut self) {
            unsafe { CloseDesktop(self.0) };
        }
    }

    pub(crate) fn read_input_desktop() -> InputDesktopState {
        let handle = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
        if handle.is_null() {
            return classify_input_desktop(false, None);
        }
        let desktop = Desktop(handle);
        let mut buf = [0u16; 128];
        let mut needed: u32 = 0;
        let ok = unsafe {
            GetUserObjectInformationW(
                desktop.0,
                UOI_NAME,
                buf.as_mut_ptr().cast(),
                std::mem::size_of_val(&buf) as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return classify_input_desktop(true, None);
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let name = String::from_utf16_lossy(&buf[..end]);
        classify_input_desktop(true, Some(&name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_desktop_is_classified_from_the_two_calls() {
        assert_eq!(classify_input_desktop(false, None), InputDesktopState::Secure);
        assert_eq!(classify_input_desktop(true, None), InputDesktopState::Unknown);
        assert_eq!(classify_input_desktop(true, Some("Default")), InputDesktopState::Default);
        assert_eq!(classify_input_desktop(true, Some("default")), InputDesktopState::Default);
        assert_eq!(classify_input_desktop(true, Some("Winlogon")), InputDesktopState::Secure);
    }

    #[test]
    fn only_a_connected_session_on_a_secure_or_unreadable_desktop_waits() {
        let refused = "Failed to capture image (error 5)";
        let other = "Unknown encoder 'h264_nvenc'";
        assert!(is_secure_screen_failure(other, Some(ConnectState::Active), InputDesktopState::Secure));
        assert!(!is_secure_screen_failure(refused, Some(ConnectState::Active), InputDesktopState::Default));
        assert!(is_secure_screen_failure(refused, None, InputDesktopState::Unknown));
        assert!(is_secure_screen_failure(
            "Output file does not contain any stream",
            Some(ConnectState::Active),
            InputDesktopState::Unknown,
        ));
        assert!(!is_secure_screen_failure(other, Some(ConnectState::Active), InputDesktopState::Unknown));
        assert!(!is_secure_screen_failure(refused, Some(ConnectState::Disconnected), InputDesktopState::Secure));
    }

    #[test]
    fn failures_right_after_a_resume_wait_again_three_times_then_end() {
        let mut failures = 0;
        assert!(should_wait(10_000, 0, &mut failures, || true), "first failure on a secure screen");
        let resumed = 20_000;
        for n in 1..=MAX_SECURE_RESUME_FAILURES {
            assert!(should_wait(resumed + 500, resumed, &mut failures, || panic!("not asked in the grace")));
            assert_eq!(failures, n);
        }
        assert!(!should_wait(resumed + 600, resumed, &mut failures, || true), "the fourth ends the session");
    }

    #[test]
    fn a_resume_that_outlived_its_grace_resets_the_count() {
        let mut failures = 2;
        assert!(should_wait(30_000 + SECURE_RESUME_GRACE_MS, 30_000, &mut failures, || true));
        assert_eq!(failures, 0);
        let mut failures = 2;
        assert!(!should_wait(90_000, 30_000, &mut failures, || false), "some other failure ends it");
        assert_eq!(failures, 0);
    }

    #[test]
    fn the_wait_resumes_on_the_default_desktop_or_blind_after_five_seconds() {
        assert!(!resume_due(InputDesktopState::Secure, 60_000));
        assert!(resume_due(InputDesktopState::Default, 1_000));
        assert!(!resume_due(InputDesktopState::Unknown, 4_000));
        assert!(resume_due(InputDesktopState::Unknown, 5_000));
    }
}
