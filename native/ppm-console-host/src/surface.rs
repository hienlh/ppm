//! What the console is showing right now, and what the service may do on it.
//!
//! The worker observes, on each tick: the name of the desktop that receives input, which processes
//! own the visible windows on the secure (`Winlogon`) desktop, whether a window above the signed-in
//! user's integrity level is showing on the normal desktop, which process owns the foreground
//! window, and whether Windows marks the session as locked. [`classify`] turns that into one
//! [`SurfaceKind`].
//!
//! The service streams every surface except [`SurfaceKind::Unknown`] (a desktop some application
//! created for itself): one source of pictures for sign-in, lock, UAC and the normal desktop alike.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceKind {
    /// Sign-in screen with nobody signed in to the console session.
    Login,
    /// A signed-in session that is locked: the lock screen's curtain (LockApp) on the normal
    /// desktop, or the PIN/password prompt (or the Ctrl+Alt+Del screen) on the secure desktop.
    Lock,
    /// A UAC consent or credential prompt.
    Uac,
    /// Something else on the secure desktop (or a screen-saver desktop).
    Secure,
    /// The normal desktop with a window running as administrator (or SYSTEM) showing.
    Elevated,
    /// The normal desktop, nothing elevated showing, session not locked.
    None,
    /// The input desktop could not be opened (the worker is not running as SYSTEM, or a switch is
    /// in progress), or it is a desktop some application created for itself.
    Unknown,
}

/// Image name of the lock screen's curtain, which Windows 10 and 11 show on the **normal**
/// desktop after a lock, before the PIN prompt moves to the secure desktop.
pub const LOCK_CURTAIN_IMAGE: &str = "lockapp.exe";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observation {
    /// Name of the input desktop, `None` if it could not be opened.
    pub desktop: Option<String>,
    /// Lower-case image names (`logonui.exe`) of processes with a visible window on the secure desktop.
    pub secure_window_processes: Vec<String>,
    /// Whether a user is signed in to the console session.
    pub user_signed_in: bool,
    /// Whether an elevated window is visible on the normal desktop.
    pub elevated_window: bool,
    /// Lower-case image name of the process owning the foreground window, if it could be read.
    pub foreground_image: Option<String>,
    /// The lock flag Windows keeps for the session; `None` when it could not be read.
    pub session_locked: Option<bool>,
}

/// `WTSINFOEX_LEVEL1.SessionFlags` read as "locked?". On Windows 10 and later `0` is
/// `WTS_SESSIONSTATE_LOCK` and `1` is `WTS_SESSIONSTATE_UNLOCK` (Windows 7 had the two swapped, a
/// documented defect; it is not a supported host). Anything else, `WTS_SESSIONSTATE_UNKNOWN`
/// included, is "cannot tell", and classification then falls back to the curtain.
pub fn lock_flag(session_flags: u32) -> Option<bool> {
    match session_flags {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

pub fn classify(o: &Observation) -> SurfaceKind {
    let Some(desktop) = o.desktop.as_deref() else { return SurfaceKind::Unknown };
    if desktop.eq_ignore_ascii_case("Default") {
        // A locked session is the lock screen whichever desktop has the keyboard. The curtain sits
        // on the normal desktop, and reading it as an ordinary desktop is what once left a locked
        // session with no way to raise the PIN prompt.
        let curtain = o.foreground_image.as_deref() == Some(LOCK_CURTAIN_IMAGE);
        if o.user_signed_in && (o.session_locked == Some(true) || curtain) {
            return SurfaceKind::Lock;
        }
        return if o.elevated_window { SurfaceKind::Elevated } else { SurfaceKind::None };
    }
    if desktop.eq_ignore_ascii_case("Winlogon") {
        let has = |name: &str| o.secure_window_processes.iter().any(|p| p == name);
        if has("consent.exe") {
            return SurfaceKind::Uac;
        }
        if has("logonui.exe") {
            return if o.user_signed_in { SurfaceKind::Lock } else { SurfaceKind::Login };
        }
        return SurfaceKind::Secure;
    }
    if desktop.eq_ignore_ascii_case("Screen-saver") {
        return SurfaceKind::Secure;
    }
    // A desktop some application created for itself (a password manager's "secure desktop", say)
    // belongs to that application, not to Windows sign-in: never served.
    SurfaceKind::Unknown
}

impl SurfaceKind {
    /// Whether frames are captured and sent, and input considered at all.
    pub fn is_served(self) -> bool {
        !matches!(self, SurfaceKind::Unknown)
    }

    /// Frame-rate cap until the quality ladder sets it: 10 on the secure desktop, 20 elsewhere.
    pub fn max_fps(self) -> u32 {
        match self {
            SurfaceKind::Elevated | SurfaceKind::None => 20,
            _ => 10,
        }
    }

    /// Where Ctrl+Alt+Del is sent, as the real keys would be: the sign-in and lock screens, and the
    /// normal desktop (with or without an admin window in front), where Windows shows its security
    /// screen. Not on UAC, the secure desktop already showing, or a desktop of unknown kind.
    pub fn accepts_sas(self) -> bool {
        matches!(self, SurfaceKind::Login | SurfaceKind::Lock | SurfaceKind::None | SurfaceKind::Elevated)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SurfaceKind::Login => "login",
            SurfaceKind::Lock => "lock",
            SurfaceKind::Uac => "uac",
            SurfaceKind::Secure => "secure",
            SurfaceKind::Elevated => "elevated",
            SurfaceKind::None => "none",
            SurfaceKind::Unknown => "unknown",
        }
    }

    /// Surfaces where a relay session must confirm each action with a fresh passkey assertion:
    /// everything above the signed-in user's own reach.
    pub fn is_sensitive(self) -> bool {
        matches!(self, SurfaceKind::Login | SurfaceKind::Lock | SurfaceKind::Uac | SurfaceKind::Secure | SurfaceKind::Elevated)
    }

    /// The byte a confirmation challenge carries for this surface (PROTOCOL.md section 3.1).
    pub fn confirm_byte(self) -> u8 {
        match self {
            SurfaceKind::None => 0,
            SurfaceKind::Login => 1,
            SurfaceKind::Lock => 2,
            SurfaceKind::Uac => 3,
            SurfaceKind::Elevated => 5,
            SurfaceKind::Secure => 6,
            SurfaceKind::Unknown => 7,
        }
    }

    /// The name the viewer protocol uses.
    pub fn to_wire(self) -> crate::service_messages::Surface {
        use crate::service_messages::Surface;
        match self {
            SurfaceKind::Login => Surface::Login,
            SurfaceKind::Lock => Surface::Lock,
            SurfaceKind::Uac => Surface::Uac,
            SurfaceKind::Secure => Surface::Secure,
            SurfaceKind::Elevated => Surface::Elevated,
            SurfaceKind::None => Surface::Desktop,
            SurfaceKind::Unknown => Surface::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(desktop: Option<&str>, procs: &[&str], signed_in: bool, elevated: bool) -> Observation {
        Observation {
            desktop: desktop.map(str::to_string),
            secure_window_processes: procs.iter().map(|s| s.to_string()).collect(),
            user_signed_in: signed_in,
            elevated_window: elevated,
            foreground_image: None,
            session_locked: Some(false),
        }
    }

    #[test]
    fn sign_in_lock_and_uac_on_the_secure_desktop() {
        assert_eq!(classify(&obs(Some("Winlogon"), &["logonui.exe"], false, false)), SurfaceKind::Login);
        assert_eq!(classify(&obs(Some("Winlogon"), &["logonui.exe"], true, false)), SurfaceKind::Lock);
        assert_eq!(classify(&obs(Some("winlogon"), &["consent.exe", "logonui.exe"], true, false)), SurfaceKind::Uac);
        assert_eq!(classify(&obs(Some("Winlogon"), &[], true, false)), SurfaceKind::Secure);
        assert_eq!(classify(&obs(Some("Screen-saver"), &[], true, false)), SurfaceKind::Secure);
    }

    #[test]
    fn an_application_desktop_is_never_served() {
        let k = classify(&obs(Some("KeePassSecureDesktop"), &["keepass.exe"], true, false));
        assert_eq!(k, SurfaceKind::Unknown);
        assert!(!k.is_served());
    }

    #[test]
    fn the_normal_desktop_is_served_with_or_without_an_elevated_window() {
        assert_eq!(classify(&obs(Some("Default"), &[], true, false)), SurfaceKind::None);
        assert_eq!(classify(&obs(Some("Default"), &[], true, true)), SurfaceKind::Elevated);
        assert!(SurfaceKind::None.is_served());
        assert!(SurfaceKind::Elevated.is_served());
        assert_eq!(SurfaceKind::None.to_wire(), crate::service_messages::Surface::Desktop);
    }

    #[test]
    fn the_lock_curtain_on_the_normal_desktop_is_the_lock_screen() {
        // Measured on HIEN-PC: after a lock, lockapp.exe is in front on Default before the PIN
        // prompt reaches Winlogon. With no elevated window open it used to read as an ordinary
        // desktop, and nothing could raise the prompt.
        let mut o = obs(Some("Default"), &[], true, false);
        o.foreground_image = Some(LOCK_CURTAIN_IMAGE.into());
        o.session_locked = None;
        assert_eq!(classify(&o), SurfaceKind::Lock);
        o.elevated_window = true;
        assert_eq!(classify(&o), SurfaceKind::Lock, "elevated windows behind the curtain do not make it elevated");
    }

    #[test]
    fn a_session_windows_marks_locked_is_the_lock_screen_on_any_desktop() {
        let mut o = obs(Some("Default"), &[], true, false);
        o.session_locked = Some(true);
        o.foreground_image = Some("explorer.exe".into());
        assert_eq!(classify(&o), SurfaceKind::Lock);
        assert!(SurfaceKind::Lock.accepts_sas());
        // Nobody signed in: the flag alone never turns the sign-in screen into "lock".
        let mut nobody = obs(Some("Winlogon"), &["logonui.exe"], false, false);
        nobody.session_locked = Some(true);
        assert_eq!(classify(&nobody), SurfaceKind::Login);
    }

    #[test]
    fn session_flags_decode_with_unknown_as_cannot_tell() {
        assert_eq!(lock_flag(0), Some(true));
        assert_eq!(lock_flag(1), Some(false));
        assert_eq!(lock_flag(0xFFFF_FFFF), None);
    }

    #[test]
    fn unreadable_input_desktop_is_never_served() {
        let k = classify(&obs(None, &[], true, true));
        assert_eq!(k, SurfaceKind::Unknown);
        assert!(!k.is_served());
        assert!(!k.accepts_sas());
    }

    #[test]
    fn sas_goes_where_the_real_keys_would_and_fps_caps_follow_the_design() {
        assert!(SurfaceKind::Lock.accepts_sas());
        assert!(SurfaceKind::Login.accepts_sas());
        assert!(SurfaceKind::None.accepts_sas(), "on the desktop it brings up the security screen");
        assert!(SurfaceKind::Elevated.accepts_sas());
        assert!(!SurfaceKind::Uac.accepts_sas());
        assert!(!SurfaceKind::Secure.accepts_sas());
        assert!(!SurfaceKind::Unknown.accepts_sas());
        assert_eq!(SurfaceKind::Elevated.max_fps(), 20);
        assert_eq!(SurfaceKind::Uac.max_fps(), 10);
    }
}
