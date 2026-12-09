//! What one authenticated session may do, decided by the service whatever the viewer asks.
//!
//! - **View only until asked.** A session starts with control off: input and Ctrl+Alt+Del are
//!   dropped (and the viewer told why) until it sends `control{enabled:true}`. A touch on a phone
//!   that was only meant to scroll must not click on the sign-in screen.
//! - **Letting go always passes.** Key-up, button-up and release-all go through even with control
//!   off, so turning control off mid-drag never leaves a button held on the console.
//! - **The relay has the direct path's rights.** The owner chose this knowing the cost (security
//!   design D18.4): while a relay session is open, any program running as the signed-in user,
//!   PPM included, can act through it on sign-in, lock, UAC, the secure desktop and admin windows.
//!   Only the tunnel door keeps the signed-in user's rights by default (`blocked{needs-direct}` on
//!   those surfaces) unless an administrator gave it full rights. The per-action passkey
//!   confirmation for capped sessions is kept, switched off by [`RELAY_CONFIRMATIONS`].
//! - **Pinned to who opened it.** A session belongs to one passkey, one path and, on the direct
//!   path, one Tailscale device; a resume from anywhere else is refused. It lasts at most eight
//!   hours and can be resumed for 60 seconds after the connection drops.
//!
//! Times are milliseconds passed in by the caller, so tests drive the clock.

use crate::handshake::Path;
use crate::input_approval::Approval;
use crate::service_messages::BlockedReason;
use crate::surface::SurfaceKind;
use crate::viewer_messages::ViewerMsg;

pub const MAX_SESSION_MS: u64 = 8 * 60 * 60 * 1000;
pub const RESUME_WINDOW_MS: u64 = 60 * 1000;
/// How long one confirmation lets the relay act on the surface it was given for.
pub const CONFIRM_WINDOW_MS: u64 = 10 * 1000;
/// Whether a passkey confirmation can open sensitive surfaces to a capped session. Off: a capped
/// session (the tunnel door with the signed-in user's rights) stays at those rights. On or off, a
/// capped session never sends Ctrl+Alt+Del or locks the console.
pub const RELAY_CONFIRMATIONS: bool = false;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Pass,
    /// Drop it; tell the viewer `blocked{reason}` when there is a reason worth showing.
    Drop(Option<BlockedReason>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPolicy {
    pub path: Path,
    /// Acts with the signed-in user's rights only: the tunnel door unless an admin gave it full
    /// rights (security design D19.0). The direct path and the relay never are (D18.4).
    capped: bool,
    pub control: bool,
    credential_id: String,
    /// Tailscale node of the device that opened it; `None` on the relay, where PPM is the peer.
    node_id: Option<String>,
    started_ms: u64,
    dropped_at_ms: Option<u64>,
    /// The surface the last confirmation was for, which appearance of it, and until when it holds.
    confirmed: Option<(SurfaceKind, u64, u64)>,
}

impl SessionPolicy {
    pub fn open(path: Path, credential_id: &str, node_id: Option<&str>, now_ms: u64) -> Self {
        Self { path, capped: path == Path::Tunnel, control: false, credential_id: credential_id.into(), node_id: node_id.map(str::to_string), started_ms: now_ms, dropped_at_ms: None, confirmed: None }
    }

    /// Full rights for a tunnel session whose door an admin set up for them; nothing else changes.
    pub fn with_full_rights(mut self) -> Self {
        if self.path == Path::Tunnel {
            self.capped = false;
        }
        self
    }

    pub fn capped(&self) -> bool {
        self.capped
    }

    pub fn started_ms(&self) -> u64 {
        self.started_ms
    }

    pub fn expires_at_ms(&self) -> u64 {
        self.started_ms + MAX_SESSION_MS
    }

    pub fn expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms()
    }

    pub fn credential_id(&self) -> &str {
        &self.credential_id
    }

    /// Whether acting on `surface` needs a confirmation in this session.
    pub fn needs_confirm(&self, surface: SurfaceKind) -> bool {
        self.capped && surface.is_sensitive()
    }

    /// A confirmation for one appearance of `surface` checked out: act there until `until_ms`.
    pub fn grant_confirm(&mut self, surface: SurfaceKind, instance: u64, until_ms: u64) {
        self.confirmed = Some((surface, instance, until_ms));
    }

    /// The open confirmation that covers the console as it is (`surface`, `instance`), if any. A
    /// confirmation for one admin process also covers the normal desktop around it.
    fn covering(&self, surface: SurfaceKind, instance: u64, now_ms: u64) -> Option<(SurfaceKind, u64)> {
        let (k, i, until) = self.confirmed?;
        let covers = (k == surface && i == instance) || (k == SurfaceKind::Elevated && surface == SurfaceKind::None);
        (covers && now_ms < until).then_some((k, i))
    }

    /// What `confirm-begin` confirms: a sensitive surface as it appears now; on the normal desktop,
    /// the admin process the last refused click aimed at (`refused_target`), if there was one.
    pub fn confirm_target(&self, surface: SurfaceKind, instance: u64, refused_target: u64) -> Option<(SurfaceKind, u64)> {
        match surface {
            _ if !self.capped || !RELAY_CONFIRMATIONS => None,
            s if s.is_sensitive() => Some((s, instance)),
            SurfaceKind::None if refused_target != 0 => Some((SurfaceKind::Elevated, refused_target)),
            _ => None,
        }
    }

    /// The console changed: a confirmation ends unless it still covers what shows now.
    pub fn note_surface(&mut self, surface: SurfaceKind, instance: u64) {
        if let Some((k, i, until)) = self.confirmed {
            let still = (k == surface && i == instance) || (k == SurfaceKind::Elevated && surface == SurfaceKind::None);
            if !still {
                self.confirmed = None;
            } else {
                self.confirmed = Some((k, i, until));
            }
        }
    }

    /// The approval a capped session's input carries down to the worker (`None` with full rights).
    pub fn approval(&self, surface: SurfaceKind, instance: u64, now_ms: u64) -> Option<Approval> {
        if !self.capped {
            return None;
        }
        Some(match self.covering(surface, instance, now_ms) {
            Some((kind, instance)) => Approval { kind, instance, confirmed: true },
            None => Approval { kind: SurfaceKind::None, instance: 0, confirmed: false },
        })
    }

    /// Whether this viewer message may act now, on `surface`.
    pub fn decide(&self, msg: &ViewerMsg, surface: SurfaceKind, instance: u64, now_ms: u64) -> Decision {
        self.decide_with(msg, surface, instance, now_ms, RELAY_CONFIRMATIONS)
    }

    /// [`Self::decide`] with the confirmation switch given, so the kept confirmation rules stay
    /// tested while the switch is off.
    fn decide_with(&self, msg: &ViewerMsg, surface: SurfaceKind, instance: u64, now_ms: u64, confirmations: bool) -> Decision {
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
        if self.needs_confirm(surface) && !confirmations {
            return Decision::Drop(Some(BlockedReason::NeedsDirect));
        }
        // Ctrl+Alt+Del is a full-rights session's on every surface, the desktop included, whatever
        // confirmation a capped session holds (confirmations open surfaces, not this).
        if is_sas && self.capped {
            return Decision::Drop(Some(BlockedReason::NeedsDirect));
        }
        if self.needs_confirm(surface) && self.covering(surface, instance, now_ms).is_none() {
            return Decision::Drop(Some(BlockedReason::NeedsConfirm));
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
    /// A viewer's connection holds the session now (it has not dropped, or was resumed).
    pub fn connected(&self) -> bool {
        self.dropped_at_ms.is_none()
    }

    pub fn resumed(&mut self) {
        self.dropped_at_ms = None;
        // A confirmation belongs to the connection that gave it.
        self.confirmed = None;
    }

    /// Nobody can resume it any more: dropped more than 60 seconds ago, or past eight hours.
    pub fn abandoned(&self, now_ms: u64) -> bool {
        self.expired(now_ms) || self.dropped_at_ms.is_some_and(|t| now_ms.saturating_sub(t) > RESUME_WINDOW_MS)
    }
}

/// Whether a session may paste into or read the console's clipboard now (security design D13):
/// with control on, on the normal desktop only, so a password typed at sign-in, lock or UAC never
/// leaves through it. An admin window in front is the direct path's alone, as for input.
pub fn clipboard_decision(control: bool, capped: bool, surface: SurfaceKind) -> Result<(), BlockedReason> {
    if !control {
        return Err(BlockedReason::ViewOnly);
    }
    match surface {
        SurfaceKind::None => Ok(()),
        SurfaceKind::Elevated if !capped => Ok(()),
        SurfaceKind::Elevated => Err(BlockedReason::NeedsDirect),
        _ => Err(BlockedReason::NotDesktop),
    }
}

/// Whether a session may lock the console now: a service that can, control on, full rights (a
/// capped session's user could lock the machine themselves, but the lock screen is a sensitive
/// surface and the door keeps out of it), from the normal desktop. Already locked or signing in:
/// nothing to do.
pub fn lock_decision(can_lock: bool, control: bool, capped: bool, surface: SurfaceKind) -> Result<(), BlockedReason> {
    if !can_lock {
        return Err(BlockedReason::Unsupported);
    }
    if !control {
        return Err(BlockedReason::ViewOnly);
    }
    if capped {
        return Err(BlockedReason::NeedsDirect);
    }
    match surface {
        SurfaceKind::None | SurfaceKind::Elevated => Ok(()),
        _ => Err(BlockedReason::NotDesktop),
    }
}

/// Whether a session may turn privacy mode on now (security design D16): it blocks the machine's
/// own mouse and keyboard, which the signed-in user cannot do, so a capped session never may;
/// with control on, from the normal desktop. Turning it off is always allowed.
pub fn privacy_decision(control: bool, capped: bool, surface: SurfaceKind) -> Result<(), BlockedReason> {
    if !control {
        return Err(BlockedReason::ViewOnly);
    }
    if capped {
        return Err(BlockedReason::NeedsDirect);
    }
    match surface {
        SurfaceKind::None | SurfaceKind::Elevated => Ok(()),
        _ => Err(BlockedReason::NotDesktop),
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
                    assert_eq!(s.decide(&msg(m), *surface, 0, 0), Decision::Drop(Some(BlockedReason::ViewOnly)), "{path:?} {surface:?} {m}");
                }
            }
        }
    }

    #[test]
    fn letting_go_passes_even_with_control_off() {
        let s = SessionPolicy::open(Path::Direct, "cred", Some("nPHONE"), 0);
        for m in RELEASES {
            assert_eq!(s.decide(&msg(m), SurfaceKind::Login, 0, 0), Decision::Pass, "{m}");
        }
    }

    #[test]
    fn settings_messages_are_not_input() {
        let s = SessionPolicy::open(Path::Relay, "cred", None, 0);
        for m in [r#"{"t":"quality","tier":"best"}"#, r#"{"t":"control","enabled":true}"#, r#"{"t":"ping","n":1}"#, r#"{"t":"audio","on":true}"#] {
            assert_eq!(s.decide(&msg(m), SurfaceKind::Uac, 0, 0), Decision::Pass, "{m}");
        }
    }

    #[test]
    fn with_control_on_the_direct_path_reaches_every_windows_surface() {
        let mut s = SessionPolicy::open(Path::Direct, "cred", Some("nPHONE"), 0);
        s.control = true;
        for surface in ALL_SURFACES {
            assert_eq!(s.decide(&msg(PRESSES[1]), *surface, 0, 0), Decision::Pass, "{surface:?}");
        }
        assert_eq!(s.decide(&msg(r#"{"t":"sas"}"#), SurfaceKind::Lock, 0, 0), Decision::Pass);
        assert_eq!(s.decide(&msg(r#"{"t":"sas"}"#), SurfaceKind::None, 0, 0), Decision::Pass, "Ctrl+Alt+Del on the desktop shows the security screen");
        assert_eq!(s.decide(&msg(r#"{"t":"sas"}"#), SurfaceKind::Uac, 0, 0), Decision::Drop(None), "not on UAC");
        assert_eq!(s.decide(&msg(PRESSES[1]), SurfaceKind::Unknown, 0, 0), Decision::Drop(None), "an application's own desktop is never touched");
    }

    /// The owner's decision (security design D18.4): the relay has the direct path's rights, on
    /// every surface, with no confirmation and nothing carried down to the worker to check.
    #[test]
    fn the_relay_has_the_direct_path_s_rights() {
        let mut relay = SessionPolicy::open(Path::Relay, "cred", None, 0);
        assert!(!relay.capped());
        relay.control = true;
        for surface in ALL_SURFACES {
            assert_eq!(relay.decide(&msg(PRESSES[1]), *surface, 0, 0), Decision::Pass, "{surface:?}");
        }
        assert_eq!(relay.decide(&msg(r#"{"t":"sas"}"#), SurfaceKind::Lock, 0, 0), Decision::Pass, "Ctrl+Alt+Del from the lock screen");
        assert_eq!(relay.decide(&msg(r#"{"t":"sas"}"#), SurfaceKind::None, 0, 0), Decision::Pass, "Ctrl+Alt+Del from the desktop too");
        assert_eq!(relay.decide(&msg(PRESSES[1]), SurfaceKind::Unknown, 0, 0), Decision::Drop(None), "an application's own desktop is never touched");
        assert_eq!(relay.approval(SurfaceKind::Uac, 0, 0), None, "no approval to check: full rights");
        assert_eq!(relay.confirm_target(SurfaceKind::Uac, 0, 0), None, "nothing to confirm");
    }

    /// The tunnel door keeps the signed-in user's rights unless an admin gave it full rights:
    /// sensitive surfaces are refused whatever confirmation was granted, while the switch is off.
    #[test]
    fn the_tunnel_door_never_acts_on_a_sensitive_surface_by_default() {
        assert!(!RELAY_CONFIRMATIONS);
        let mut tunnel = SessionPolicy::open(Path::Tunnel, "cred", None, 0);
        assert!(tunnel.capped());
        tunnel.control = true;
        tunnel.grant_confirm(SurfaceKind::Uac, 0, u64::MAX);
        for surface in [SurfaceKind::Login, SurfaceKind::Lock, SurfaceKind::Uac, SurfaceKind::Secure, SurfaceKind::Elevated] {
            for m in PRESSES {
                assert_eq!(tunnel.decide(&msg(m), surface, 0, 0), Decision::Drop(Some(BlockedReason::NeedsDirect)), "{surface:?} {m}");
            }
            for m in RELEASES {
                assert_eq!(tunnel.decide(&msg(m), surface, 0, 0), Decision::Pass, "letting go always passes");
            }
        }
        assert_eq!(tunnel.decide(&msg(PRESSES[1]), SurfaceKind::None, 0, 0), Decision::Pass, "the normal desktop is the user's");
        assert_eq!(tunnel.decide(&msg(r#"{"t":"sas"}"#), SurfaceKind::None, 0, 0), Decision::Drop(Some(BlockedReason::NeedsDirect)), "Ctrl+Alt+Del needs full rights, on the desktop too");
        assert_eq!(tunnel.confirm_target(SurfaceKind::Uac, 0, 0), None, "nothing to confirm");
        let mut full = SessionPolicy::open(Path::Tunnel, "cred", None, 0).with_full_rights();
        assert!(!full.capped());
        full.control = true;
        assert_eq!(full.decide(&msg(PRESSES[1]), SurfaceKind::Uac, 0, 0), Decision::Pass, "a door given full rights reaches UAC");
    }

    #[test]
    fn with_confirmations_on_a_capped_session_needs_one_on_every_sensitive_surface_and_only_there() {
        let mut relay = SessionPolicy::open(Path::Tunnel, "cred", None, 0);
        relay.control = true;
        for surface in [SurfaceKind::Login, SurfaceKind::Lock, SurfaceKind::Uac, SurfaceKind::Secure, SurfaceKind::Elevated] {
            for m in PRESSES {
                // Ctrl+Alt+Del is never a capped session's, confirmed or not.
                let want = if m.contains("\"sas\"") { BlockedReason::NeedsDirect } else { BlockedReason::NeedsConfirm };
                assert_eq!(relay.decide_with(&msg(m), surface, 0, 0, true), Decision::Drop(Some(want)), "{surface:?} {m}");
            }
            for m in RELEASES {
                assert_eq!(relay.decide_with(&msg(m), surface, 0, 0, true), Decision::Pass, "letting go never waits for a fingerprint");
            }
        }
        assert_eq!(relay.decide_with(&msg(PRESSES[1]), SurfaceKind::None, 0, 0, true), Decision::Pass, "the normal desktop needs none");
        let mut direct = SessionPolicy::open(Path::Direct, "cred", Some("nPHONE"), 0);
        direct.control = true;
        assert_eq!(direct.decide(&msg(PRESSES[1]), SurfaceKind::Uac, 0, 0), Decision::Pass, "the direct port is unchanged");
    }

    #[test]
    fn a_confirmation_holds_for_its_surface_until_its_window_ends_or_the_surface_changes() {
        let mut relay = SessionPolicy::open(Path::Tunnel, "cred", None, 0);
        relay.control = true;
        relay.grant_confirm(SurfaceKind::Uac, 0, 1_000 + CONFIRM_WINDOW_MS);
        assert_eq!(relay.decide_with(&msg(PRESSES[1]), SurfaceKind::Uac, 0, 1_000, true), Decision::Pass);
        assert_eq!(relay.decide_with(&msg(PRESSES[1]), SurfaceKind::Uac, 9, 1_000, true), Decision::Drop(Some(BlockedReason::NeedsConfirm)), "another UAC prompt");
        assert_eq!(relay.decide_with(&msg(PRESSES[1]), SurfaceKind::Lock, 0, 1_000, true), Decision::Drop(Some(BlockedReason::NeedsConfirm)), "not for another surface");
        assert_eq!(relay.decide_with(&msg(PRESSES[1]), SurfaceKind::Uac, 0, 1_000 + CONFIRM_WINDOW_MS, true), Decision::Drop(Some(BlockedReason::NeedsConfirm)), "window over");
        relay.grant_confirm(SurfaceKind::Lock, 5, 50_000);
        relay.note_surface(SurfaceKind::None, 0);
        relay.note_surface(SurfaceKind::Lock, 5);
        assert_eq!(relay.decide_with(&msg(PRESSES[1]), SurfaceKind::Lock, 5, 2_000, true), Decision::Drop(Some(BlockedReason::NeedsConfirm)), "leaving the surface ends it");
        assert_eq!(relay.decide_with(&msg(r#"{"t":"sas"}"#), SurfaceKind::Lock, 5, 2_000, true), Decision::Drop(Some(BlockedReason::NeedsDirect)), "Ctrl+Alt+Del never, confirmed or not");
        relay.grant_confirm(SurfaceKind::Elevated, 77, 60_000);
        assert_eq!(relay.approval(SurfaceKind::None, 0, 3_000), Some(Approval { kind: SurfaceKind::Elevated, instance: 77, confirmed: true }));
        relay.resumed();
        assert_eq!(relay.approval(SurfaceKind::None, 0, 3_000), Some(Approval { kind: SurfaceKind::None, instance: 0, confirmed: false }), "a resume drops the confirmation");
    }

    /// Ctrl+Alt+Del and Lock belong to full-rights sessions only (PROTOCOL), so turning
    /// confirmations on later cannot open either to a capped session, on any surface and whatever
    /// confirmation it holds. `lock_decision` takes no confirmation at all.
    #[test]
    fn a_capped_session_never_sends_ctrl_alt_del_or_locks_even_with_confirmations_on() {
        let sas = msg(r#"{"t":"sas"}"#);
        let mut tunnel = SessionPolicy::open(Path::Tunnel, "cred", None, 0);
        assert!(tunnel.capped());
        tunnel.control = true;
        for (n, surface) in ALL_SURFACES.iter().enumerate() {
            tunnel.grant_confirm(*surface, n as u64, u64::MAX);
            for confirmations in [false, true] {
                assert_eq!(tunnel.decide_with(&sas, *surface, n as u64, 0, confirmations), Decision::Drop(Some(BlockedReason::NeedsDirect)), "{surface:?}, confirmations {confirmations}");
            }
            assert_eq!(lock_decision(true, true, tunnel.capped(), *surface), Err(BlockedReason::NeedsDirect), "{surface:?}");
        }
        let mut full = SessionPolicy::open(Path::Tunnel, "cred", None, 0).with_full_rights();
        full.control = true;
        assert_eq!(full.decide_with(&sas, SurfaceKind::None, 0, 0, true), Decision::Pass, "a door given full rights may");
        assert_eq!(lock_decision(true, true, full.capped(), SurfaceKind::None), Ok(()));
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

    #[test]
    fn the_clipboard_is_the_normal_desktop_s_and_needs_control() {
        use SurfaceKind::*;
        assert_eq!(clipboard_decision(false, false, None), Err(BlockedReason::ViewOnly));
        assert_eq!(clipboard_decision(true, false, None), Ok(()));
        assert_eq!(clipboard_decision(true, true, None), Ok(()));
        assert_eq!(clipboard_decision(true, false, Elevated), Ok(()));
        assert_eq!(clipboard_decision(true, true, Elevated), Err(BlockedReason::NeedsDirect));
        for s in [Login, Lock, Uac, Secure, Unknown] {
            assert_eq!(clipboard_decision(true, false, s), Err(BlockedReason::NotDesktop), "{s:?}");
        }
    }

    #[test]
    fn locking_needs_a_service_that_can_control_full_rights_and_the_desktop() {
        use SurfaceKind::*;
        assert_eq!(lock_decision(false, true, false, None), Err(BlockedReason::Unsupported));
        assert_eq!(lock_decision(true, false, false, None), Err(BlockedReason::ViewOnly));
        assert_eq!(lock_decision(true, true, true, None), Err(BlockedReason::NeedsDirect), "a capped session");
        assert_eq!(lock_decision(true, true, false, None), Ok(()));
        assert_eq!(lock_decision(true, true, false, Elevated), Ok(()), "an admin window in front");
        for s in [Login, Lock, Uac, Secure, Unknown] {
            assert_eq!(lock_decision(true, true, false, s), Err(BlockedReason::NotDesktop), "{s:?}");
        }
    }

    #[test]
    fn privacy_mode_is_the_direct_path_s_with_control_on_the_desktop() {
        use SurfaceKind::*;
        assert_eq!(privacy_decision(false, false, None), Err(BlockedReason::ViewOnly));
        assert_eq!(privacy_decision(true, true, None), Err(BlockedReason::NeedsDirect));
        assert_eq!(privacy_decision(true, false, None), Ok(()));
        assert_eq!(privacy_decision(true, false, Elevated), Ok(()));
        assert_eq!(privacy_decision(true, false, Lock), Err(BlockedReason::NotDesktop));
    }
}