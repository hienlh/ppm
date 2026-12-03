//! The "Windows session on screen" checklist row (`remote-desktop-win32-session-row.ts`).
//!
//! Pure builder formatting the requirement row for a Windows session based on whether a usable
//! SYSTEM helper is installed. Kept self-contained (without touching `host.rs` or pulling in
//! `win32-helper`) so capabilities wiring can plug it in cleanly in Stage 3.

use super::win32_session::{WindowsConnectState, WindowsSessionInfo};
use serde_json::{json, Value};

/// How long after `Reattach`/`DisplayOn` the safety net runs unless confirmed (`helper-paths.ts`).
#[allow(dead_code)] // Ready for capabilities wiring (Stage 3).
pub(crate) const RESCUE_MINUTES: u32 = 5;

/// Said wherever the user can bring the session back: it is what that action costs.
#[allow(dead_code)]
pub(crate) const UNLOCK_WARNING: &str = "Bringing the session back signs it in at this PC's own screen and leaves it unlocked: anyone at the PC, or anyone who plugs a monitor in, sees and can use your desktop.";

/// Where the helper is set up, as the user would find it.
#[allow(dead_code)]
const SETUP_PLACE: &str = "Settings → Remote Desktop → Run without a monitor (Windows)";

#[allow(dead_code)]
pub(crate) const WIN_SESSION_ID: &str = "win-session";

/// What the row needs to know about the helper; every field besides `usable` defaults to `false`.
#[allow(dead_code)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SessionRowHelper {
    /// Installed for this user, recent enough, every task present.
    pub usable: bool,
    pub installed: bool,
    /// A newer helper exists; this one still works.
    pub outdated: bool,
    /// Installed by a PPM from before the safety net: PPM will not use it.
    pub too_old: bool,
    pub other_user: bool,
    pub virtual_display: bool,
}

#[allow(dead_code)]
fn why(session: &WindowsSessionInfo) -> String {
    format!(
        "Your Windows session (#{}) is disconnected, usually because a Remote Desktop \
         (RDP) app on another device was closed. Windows keeps your apps running but draws nothing, so \
         there is no picture to send here.",
        session.session_id
    )
}

/// Why the button is safe to press from afar. Each claim is one the helper enforces.
#[allow(dead_code)]
fn safety_note(helper: &SessionRowHelper) -> String {
    let net = if helper.virtual_display {
        format!(
            "Safe to press from here: for {RESCUE_MINUTES} minutes afterwards a safety net watches the PC, and if \
             your session ends up with no screen, Windows turns the virtual display on for it. PPM never turns \
             the virtual display off while it is the PC's only screen, and never signs you out."
        )
    } else {
        format!(
            "Safe to press from here: it never signs you out, and for {RESCUE_MINUTES} minutes afterwards a \
             safety net watches the PC."
        )
    };
    if helper.outdated {
        format!(
            "{net} This PC's helper is an older version with the same safety rules; updating it at the PC \
             ({SETUP_PLACE} → Reinstall) is optional."
        )
    } else {
        net
    }
}

/// Why there is no button, when the helper exists but PPM will not use it.
#[allow(dead_code)]
fn unusable_reason(helper: &SessionRowHelper) -> Option<&'static str> {
    if helper.other_user {
        return Some("The helper on this PC was set up for another Windows user.");
    }
    if helper.too_old {
        return Some(
            "The helper on this PC is from an older PPM without the safety net, so PPM will not use it.",
        );
    }
    if helper.installed {
        return Some("The helper on this PC is damaged (some of its tasks are missing).");
    }
    None
}

#[allow(dead_code)]
pub(crate) fn windows_session_row(session: &WindowsSessionInfo, helper: &SessionRowHelper) -> Value {
    let ok = session.state != WindowsConnectState::Disconnected;
    if helper.usable {
        return json!({
            "id": WIN_SESSION_ID,
            "ok": ok,
            "gates": "video",
            "title": "Windows session on screen",
            "detail": why(session),
            "steps": [
                "Tap Bring session back below.",
                "Wait a few seconds while the PC puts your session on its own screen. This row turns green by itself.",
                "Tap Continue. If the PC has no monitor, the checklist then offers a virtual display.",
            ],
            "warning": UNLOCK_WARNING,
            "safety": safety_note(helper),
            "actions": [
                { "kind": "host", "label": "Bring session back", "action": "reattach" }
            ],
        });
    }
    let reason = unusable_reason(helper)
        .map(|r| format!("{r} "))
        .unwrap_or_default();
    let verb = if helper.installed { "Reinstall" } else { "Set up" };
    json!({
        "id": WIN_SESSION_ID,
        "ok": ok,
        "gates": "video",
        "title": "Windows session on screen",
        "detail": format!(
            "{} {reason}Until PPM's helper is set up, bring the session back by \
             signing in at the PC or connecting with TeamViewer. RDP helps only while it stays open: closing it \
             disconnects the session again. To let PPM do it from any device, set the helper up once:",
            why(session)
        ),
        "steps": [
            format!("At the PC, or over Remote Desktop (RDP): in PPM open {SETUP_PLACE} and press {verb}."),
            "Approve the Windows administrator (UAC) prompt on that screen.",
            "From then on, this row has a Bring session back button you can tap from any device.",
        ],
        "actions": [],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISCONNECTED: WindowsSessionInfo = WindowsSessionInfo {
        session_id: 2,
        state: WindowsConnectState::Disconnected,
        is_console: false,
    };

    #[test]
    fn usable_helper_offers_bring_back_button_steps_warning_and_safety() {
        let current = SessionRowHelper {
            usable: true,
            installed: true,
            outdated: false,
            too_old: false,
            other_user: false,
            virtual_display: true,
        };
        let r = windows_session_row(&DISCONNECTED, &current);
        assert_eq!(r["id"], WIN_SESSION_ID);
        assert_eq!(r["ok"], false);
        assert_eq!(r["gates"], "video");
        assert_eq!(r["title"], "Windows session on screen");
        assert_eq!(
            r["actions"],
            json!([{ "kind": "host", "label": "Bring session back", "action": "reattach" }])
        );
        let steps = r["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 3);
        assert!(steps[0].as_str().unwrap().contains("Bring session back"));
        assert!(steps[1].as_str().unwrap().contains("turns green by itself"));
        assert!(steps[2].as_str().unwrap().contains("Continue"));
        assert_eq!(r["warning"], UNLOCK_WARNING);

        let safety = r["safety"].as_str().unwrap();
        assert!(safety.contains("5 minutes"));
        assert!(safety.contains("never turns the virtual display off while it is the PC's only screen"));
        assert!(safety.contains("never signs you out"));
        assert!(!safety.contains("optional"));

        let detail = r["detail"].as_str().unwrap();
        assert!(detail.contains("Remote Desktop (RDP) app on another device was closed"));
        assert!(detail.contains("#2"));
    }

    #[test]
    fn usable_helper_without_virtual_display_omits_vdd_claim_and_outdated_adds_optional_note() {
        let no_vdd = SessionRowHelper {
            usable: true,
            installed: true,
            virtual_display: false,
            ..Default::default()
        };
        let s1 = windows_session_row(&DISCONNECTED, &no_vdd)["safety"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!s1.contains("virtual display"));
        assert!(s1.contains("never signs you out"));

        let outdated = SessionRowHelper {
            usable: true,
            installed: true,
            outdated: true,
            virtual_display: true,
            ..Default::default()
        };
        let r2 = windows_session_row(&DISCONNECTED, &outdated);
        assert_eq!(r2["actions"].as_array().unwrap().len(), 1);
        let s2 = r2["safety"].as_str().unwrap();
        assert!(s2.contains("older version with the same safety rules"));
        assert!(s2.contains("optional"));
    }

    #[test]
    fn missing_or_unusable_helper_has_no_button_no_warning_and_names_reason() {
        let missing = windows_session_row(&DISCONNECTED, &SessionRowHelper::default());
        assert_eq!(missing["actions"], json!([]));
        assert!(missing.get("warning").is_none());
        assert!(missing.get("safety").is_none());
        let steps = missing["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 3);
        assert!(steps[0].as_str().unwrap().contains("At the PC, or over Remote Desktop (RDP)"));
        assert!(steps[0].as_str().unwrap().contains("press Set up"));
        assert!(steps[1].as_str().unwrap().contains("administrator (UAC) prompt"));
        assert!(steps[2].as_str().unwrap().contains("Bring session back"));
        let detail = missing["detail"].as_str().unwrap();
        assert!(detail.contains("TeamViewer"));
        assert!(detail.contains("closing it disconnects the session again"));

        let cases = [
            (
                SessionRowHelper { installed: true, too_old: true, ..Default::default() },
                "older PPM without the safety net",
            ),
            (
                SessionRowHelper { installed: true, other_user: true, ..Default::default() },
                "another Windows user",
            ),
            (
                SessionRowHelper { installed: true, ..Default::default() },
                "damaged",
            ),
        ];
        for (helper, expected_reason) in cases {
            let r = windows_session_row(&DISCONNECTED, &helper);
            assert_eq!(r["actions"], json!([]));
            assert!(r["detail"].as_str().unwrap().contains(expected_reason));
            assert!(r["steps"][0].as_str().unwrap().contains("press Reinstall"));
        }
    }

    #[test]
    fn active_session_marks_row_ok_regardless_of_helper() {
        let active = WindowsSessionInfo {
            session_id: 1,
            state: WindowsConnectState::Active,
            is_console: true,
        };
        assert_eq!(
            windows_session_row(&active, &SessionRowHelper::default())["ok"],
            true
        );
    }
}
