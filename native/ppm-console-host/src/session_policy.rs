//! What one authenticated session may do, decided by the service whatever the viewer asks.
//!
//! - **View only until asked.** A session starts with control off: input and Ctrl+Alt+Del are
//!   dropped (and the viewer told why) until it sends `control{enabled:true}`. A touch on a phone
//!   that was only meant to scroll must not click on the sign-in screen.
//! - **Letting go always passes.** Key-up, button-up and release-all go through even with control
//!   off, so turning control off mid-drag never leaves a button held on the console.
//! - **Both doors reach the same surfaces.** The relay through PPM clicks and types wherever the
//!   direct port does, sign-in, lock, UAC and elevated windows included. The owner chose this
//!   knowing that whoever can change PPM can serve a fake relay viewer and act through any session
//!   the owner opens with it; the security design records the trade.
//! - **Pinned to who opened it.** A session belongs to one passkey, one path and, on the direct
//!   path, one Tailscale device; a resume from anywhere else is refused. It lasts at most eight
//!   hours and can be resumed for 60 seconds after the connection drops.
//!
//! Times are milliseconds passed in by the caller, so tests drive the clock.

use crate::handshake::Path;
use crate::service_messages::BlockedReason;
use crate::surface::SurfaceKind;
use crate::viewer_messages::ViewerMsg;

pub const MAX_SESSION_MS: u64 = 8 * 60 * 60 * 1000;
pub const RESUME_WINDOW_MS: u64 = 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Pass,
    /// Drop it; tell the viewer `blocked{reason}` when there is a reason worth showing.
    Drop(Option<BlockedReason>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPolicy {
    pub path: Path,
    pub control: bool,
    credential_id: String,
    /// Tailscale node of the device that opened it; `None` on the relay, where PPM is the peer.
    node_id: Option<String>,
    started_ms: u64,
    dropped_at_ms: Option<u64>,
}

impl SessionPolicy {
    pub fn open(path: Path, credential_id: &str, node_id: Option<&str>, now_ms: u64) -> Self {
        Self { path, control: false, credential_id: credential_id.into(), node_id: node_id.map(str::to_string), started_ms: now_ms, dropped_at_ms: None }
    }

    pub fn expires_at_ms(&self) -> u64 {
        self.started_ms + MAX_SESSION_MS
    }

    pub fn expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms()
    }

    /// Whether this viewer message may act now, on `surface`.
    pub fn decide(&self, msg: &ViewerMsg, surface: SurfaceKind) -> Decision {
        let is_input = matches!(msg, ViewerMsg::Input { .. });
        let is_sas = matches!(msg, ViewerMsg::Sas {});
        if !is_input && !is_sas {
            return Decision::Pass;
        }
        if msg.is_release() {
            return Decision::Pass;
        }
        if !surface.is_served() {
            return Decision::Drop(None);
        }
        if !self.control {
            return Decision::Drop(Some(BlockedReason::ViewOnly));
        }
        if is_sas && !surface.accepts_sas() {
            return Decision::Drop(None);
        }
        Decision::Pass
    }

    pub fn connection_dropped(&mut self, now_ms: u64) {
        self.dropped_at_ms.get_or_insert(now_ms);
    }

    /// Whether a new connection may take this session over without a fresh passkey scan.
    pub fn may_resume(&self, path: Path, credential_id: &str, node_id: Option<&str>, now_ms: u64) -> Result<(), &'static str> {
        if self.expired(now_ms) {
            return Err("the session reached its eight-hour cap");
        }
        match self.dropped_at_ms {
            Some(t) if now_ms.saturating_sub(t) <= RESUME_WINDOW_MS => {}
            Some(_) => return Err("more than 60 seconds since the connection dropped"),
            None => return Err("the session is still connected"),
        }
        if path != self.path {
            return Err("resumed on the other path");
        }
        if credential_id != self.credential_id {
            return Err("resumed with another passkey");
        }
        if node_id != self.node_id.as_deref() {
            return Err("resumed from another Tailscale device");
        }
        Ok(())
    }

    /// The new connection took over.
    pub fn resumed(&mut self) {
        self.dropped_at_ms = None;
    }

    /// Nobody can resume it any more: dropped more than 60 seconds ago, or past eight hours.
    pub fn abandoned(&self, now_ms: u64) -> bool {
        self.expired(now_ms) || self.dropped_at_ms.is_some_and(|t| now_ms.saturating_sub(t) > RESUME_WINDOW_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer_messages::parse_viewer;

    fn msg(json: &str) -> ViewerMsg {
        parse_viewer(json.as_bytes()).unwrap()
    }

    const PRESSES: &[&str] = &[
        r#"{"t":"input","e":{"k":"pointer","x":0.5,"y":0.5}}"#,
        r#"{"t":"input","e":{"k":"pointer","x":0.5,"y":0.5,"button":"left","down":true}}"#,
        r#"{"t":"input","e":{"k":"wheel","dy":-120}}"#,
        r#"{"t":"input","e":{"k":"key","code":"KeyA","down":true}}"#,
        r#"{"t":"input","e":{"k":"text","text":"1234"}}"#,
        r#"{"t":"sas"}"#,
    ];
    const RELEASES: &[&str] = &[
        r#"{"t":"input","e":{"k":"key","code":"KeyA","down":false}}"#,
        r#"{"t":"input","e":{"k":"pointer","x":0.5,"y":0.5,"button":"left","down":false}}"#,
        r#"{"t":"input","e":{"k":"release-all"}}"#,
    ];
    const ALL_SURFACES: &[SurfaceKind] =
        &[SurfaceKind::Login, SurfaceKind::Lock, SurfaceKind::Uac, SurfaceKind::Secure, SurfaceKind::Elevated, SurfaceKind::None];

    #[test]
    fn a_new_session_is_view_only_and_drops_every_input_on_every_surface() {
        for path in [Path::Direct, Path::Relay] {
            let s = SessionPolicy::open(path, "cred", Some("nPHONE"), 0);
            assert!(!s.control);
            for surface in ALL_SURFACES {
                for m in PRESSES {
                    assert_eq!(s.decide(&msg(m), *surface), Decision::Drop(Some(BlockedReason::ViewOnly)), "{path:?} {surface:?} {m}");
                }
            }
        }
    }

    #[test]
    fn letting_go_passes_even_with_control_off() {
        let s = SessionPolicy::open(Path::Direct, "cred", Some("nPHONE"), 0);
        for m in RELEASES {
            assert_eq!(s.decide(&msg(m), SurfaceKind::Login), Decision::Pass, "{m}");
        }
    }

    #[test]
    fn settings_messages_are_not_input() {
        let s = SessionPolicy::open(Path::Relay, "cred", None, 0);
        for m in [r#"{"t":"quality","tier":"best"}"#, r#"{"t":"control","enabled":true}"#, r#"{"t":"ping","n":1}"#, r#"{"t":"audio","on":true}"#] {
            assert_eq!(s.decide(&msg(m), SurfaceKind::Uac), Decision::Pass, "{m}");
        }
    }

    #[test]
    fn with_control_on_the_direct_path_reaches_every_windows_surface() {
        let mut s = SessionPolicy::open(Path::Direct, "cred", Some("nPHONE"), 0);
        s.control = true;
        for surface in ALL_SURFACES {
            assert_eq!(s.decide(&msg(PRESSES[1]), *surface), Decision::Pass, "{surface:?}");
        }
        assert_eq!(s.decide(&msg(r#"{"t":"sas"}"#), SurfaceKind::Lock), Decision::Pass);
        assert_eq!(s.decide(&msg(r#"{"t":"sas"}"#), SurfaceKind::None), Decision::Drop(None), "Ctrl+Alt+Del only from sign-in or lock");
        assert_eq!(s.decide(&msg(PRESSES[1]), SurfaceKind::Unknown), Decision::Drop(None), "an application's own desktop is never touched");
    }

    #[test]
    fn the_relay_reaches_every_surface_the_direct_port_does() {
        let mut relay = SessionPolicy::open(Path::Relay, "cred", None, 0);
        let mut direct = SessionPolicy::open(Path::Direct, "cred", Some("nPHONE"), 0);
        relay.control = true;
        direct.control = true;
        for surface in ALL_SURFACES.iter().chain([SurfaceKind::Unknown].iter()) {
            for m in PRESSES.iter().chain(RELEASES.iter()) {
                assert_eq!(relay.decide(&msg(m), *surface), direct.decide(&msg(m), *surface), "{surface:?} {m}");
            }
        }
        assert_eq!(relay.decide(&msg(r#"{"t":"sas"}"#), SurfaceKind::Lock), Decision::Pass);
        assert_eq!(relay.decide(&msg(PRESSES[1]), SurfaceKind::Uac), Decision::Pass);
    }

    #[test]
    fn a_session_is_pinned_to_its_passkey_path_and_device() {
        let mut s = SessionPolicy::open(Path::Direct, "cred", Some("nPHONE"), 0);
        assert!(s.may_resume(Path::Direct, "cred", Some("nPHONE"), 1_000).is_err(), "still connected");
        s.connection_dropped(10_000);
        assert!(s.may_resume(Path::Direct, "cred", Some("nPHONE"), 10_000 + RESUME_WINDOW_MS).is_ok());
        assert!(s.may_resume(Path::Direct, "cred", Some("nLAPTOP"), 20_000).is_err(), "another Tailscale device");
        assert!(s.may_resume(Path::Direct, "other", Some("nPHONE"), 20_000).is_err(), "another passkey");
        assert!(s.may_resume(Path::Relay, "cred", Some("nPHONE"), 20_000).is_err(), "the other path");
        assert!(s.may_resume(Path::Direct, "cred", Some("nPHONE"), 10_001 + RESUME_WINDOW_MS).is_err(), "past 60 s");
    }

    #[test]
    fn a_dropped_session_is_abandoned_after_the_resume_window() {
        let mut s = SessionPolicy::open(Path::Direct, "cred", Some("nPHONE"), 0);
        assert!(!s.abandoned(1_000_000), "still connected");
        s.connection_dropped(1_000);
        assert!(!s.abandoned(1_000 + RESUME_WINDOW_MS));
        assert!(s.abandoned(1_001 + RESUME_WINDOW_MS));
    }

    #[test]
    fn a_session_ends_after_eight_hours_even_if_resumed() {
        let mut s = SessionPolicy::open(Path::Relay, "cred", None, 0);
        assert!(!s.expired(MAX_SESSION_MS - 1));
        assert!(s.expired(MAX_SESSION_MS));
        s.connection_dropped(MAX_SESSION_MS - 10);
        assert!(s.may_resume(Path::Relay, "cred", None, MAX_SESSION_MS).is_err());
    }
}
