//! What the console is showing right now, and what the spike may do on it.
//!
//! The worker observes three things on each tick: the name of the desktop that receives input,
//! which processes own the visible windows on the secure (`Winlogon`) desktop, and whether a
//! window running above the signed-in user's integrity level is showing on the normal desktop.
//! [`classify`] turns that into one [`SurfaceKind`]. Frames and input only flow on surfaces PPM's
//! normal viewer cannot handle; on [`SurfaceKind::None`] the spike sends nothing and accepts
//! nothing.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceKind {
    /// Sign-in screen with nobody signed in to the console session.
    Login,
    /// Lock screen (or the Ctrl+Alt+Del screen) of a signed-in session.
    Lock,
    /// A UAC consent or credential prompt.
    Uac,
    /// Something else on the secure desktop (or a screen-saver desktop).
    Secure,
    /// The normal desktop with a window running as administrator (or SYSTEM) showing.
    Elevated,
    /// The normal desktop and nothing elevated: PPM's own viewer handles it.
    None,
    /// The input desktop could not be opened (the worker is not running as SYSTEM, or a switch is
    /// in progress), or it is a desktop some application created for itself.
    Unknown,
}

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
}

pub fn classify(o: &Observation) -> SurfaceKind {
    let Some(desktop) = o.desktop.as_deref() else { return SurfaceKind::Unknown };
    if desktop.eq_ignore_ascii_case("Default") {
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
    /// Whether frames are captured and sent, and pointer/keyboard input accepted.
    pub fn is_served(self) -> bool {
        !matches!(self, SurfaceKind::None | SurfaceKind::Unknown)
    }

    /// Frame-rate cap from the design (D4): 10 on the secure desktop, 20 on an elevated desktop.
    pub fn max_fps(self) -> u32 {
        match self {
            SurfaceKind::Elevated => 20,
            _ => 10,
        }
    }

    /// Ctrl+Alt+Del is only sent from the sign-in or lock screen.
    pub fn accepts_sas(self) -> bool {
        matches!(self, SurfaceKind::Login | SurfaceKind::Lock)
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
    fn normal_desktop_is_served_only_with_an_elevated_window() {
        assert_eq!(classify(&obs(Some("Default"), &[], true, false)), SurfaceKind::None);
        assert_eq!(classify(&obs(Some("Default"), &[], true, true)), SurfaceKind::Elevated);
        assert!(!SurfaceKind::None.is_served());
        assert!(SurfaceKind::Elevated.is_served());
    }

    #[test]
    fn unreadable_input_desktop_is_never_served() {
        let k = classify(&obs(None, &[], true, true));
        assert_eq!(k, SurfaceKind::Unknown);
        assert!(!k.is_served());
        assert!(!k.accepts_sas());
    }

    #[test]
    fn sas_only_from_sign_in_or_lock_and_fps_caps_follow_the_design() {
        assert!(SurfaceKind::Lock.accepts_sas());
        assert!(SurfaceKind::Login.accepts_sas());
        assert!(!SurfaceKind::Uac.accepts_sas());
        assert!(!SurfaceKind::Secure.accepts_sas());
        assert!(!SurfaceKind::Elevated.accepts_sas());
        assert_eq!(SurfaceKind::Elevated.max_fps(), 20);
        assert_eq!(SurfaceKind::Uac.max_fps(), 10);
    }
}
