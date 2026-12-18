//! The "admin screens" setting of the Console Host (`PROTOCOL.md` sections 2.5 and 5): whether the owner's own
//! Tailscale devices may open admin screens without a passkey.
//!
//! Three values, all kept by the service and read here, never copied into PPM's database:
//! - `ceiling`: what an administrator allowed on the machine (`update.ps1 -AdminUnlock`). PPM cannot change it.
//! - `preference`: what the signed-in user chose. This is what `set` writes, through the control pipe.
//! - `effective`: `tailscale-device` only when both say so.
//!
//! A service older than this setting sends no `adminUnlock`: it offers passkeys only, and the setting is hidden.
use super::console_host_pipe::{control_json, control_request, ControlResult, Pipes};
use serde_json::{json, Map, Value};
use std::time::Duration;

pub(crate) const PASSKEY: &str = "passkey";
pub(crate) const TAILSCALE_DEVICE: &str = "tailscale-device";
/// What a person (or the Assistant) is told to run when the ceiling is below what they asked for.
pub(crate) const ABOVE_CEILING: &str =
    "An administrator must allow this on the machine first: update.ps1 -AdminUnlock tailscale-device";
const NEEDS_UPDATE: &str = "The Console Host on this machine is older than this setting. Update it (update.ps1) first.";

/// Why the setting could not be read or changed. `message` is PPM's own words, never the service's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// No service answered (not installed, switched off, or not on Windows).
    NotRunning(String),
    /// The service answers but sends no `adminUnlock`: it is older than the setting.
    NeedsUpdate,
    /// `tailscale-device` was asked for above the administrator's ceiling.
    AboveCeiling,
    /// The mode is not one of the two.
    BadMode,
    /// An Undo asked for the setting to be put back only if it still was what the card left, and it is not.
    Changed,
    /// The service refused or answered something unusable.
    Failed(String),
}

impl Refusal {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NotRunning(why) => why.clone(),
            Self::NeedsUpdate => NEEDS_UPDATE.into(),
            Self::AboveCeiling => ABOVE_CEILING.into(),
            Self::BadMode => "mode must be \"passkey\" or \"tailscale-device\"".into(),
            Self::Changed => "The setting changed since that card. Nothing was changed; look at it in Settings.".into(),
            Self::Failed(why) => why.clone(),
        }
    }
}

fn known_mode(v: Option<&Value>) -> Option<&'static str> {
    match v.and_then(Value::as_str)? {
        PASSKEY => Some(PASSKEY),
        TAILSCALE_DEVICE => Some(TAILSCALE_DEVICE),
        _ => None,
    }
}

/// `{ceiling, preference, effective}` when all three are known modes; anything else (an older service, a field of
/// the wrong kind) is dropped, so the UI falls back to "passkey".
pub(crate) fn state_from(v: Option<&Value>) -> Option<Value> {
    let o = v?.as_object()?;
    Some(json!({
        "ceiling": known_mode(o.get("ceiling"))?,
        "preference": known_mode(o.get("preference"))?,
        "effective": known_mode(o.get("effective"))?,
    }))
}

fn refused(a: &Map<String, Value>) -> bool {
    a.get("ok") != Some(&Value::Bool(true))
}

fn silent(r: &ControlResult) -> Refusal {
    match r {
        ControlResult::Absent => Refusal::NotRunning("the service is not running".into()),
        ControlResult::NotTheService(why) => Refusal::Failed(format!("refused to use the pipe: {why}")),
        other => Refusal::Failed(format!("the service did not answer ({})", other.reason())),
    }
}

/// The setting as the service reports it now. `Ok(None)`: the service is older than the setting.
pub(crate) async fn read(pipes: &Pipes, timeout: Duration) -> Result<Option<Value>, Refusal> {
    if !pipes.supported {
        return Err(Refusal::NotRunning("the service is not running".into()));
    }
    match control_request(pipes, "status", timeout).await {
        ControlResult::Answer(a) if refused(&a) => Err(Refusal::Failed("the service refused status".into())),
        ControlResult::Answer(a) => Ok(state_from(a.get("adminUnlock"))),
        other => Err(silent(&other)),
    }
}

/// Saves the preference and answers `{adminUnlock, previous, endedSession}`. `previous` is the preference that was
/// in force, which an Undo puts back. Asking for `tailscale-device` above the ceiling is refused here, before the
/// service stores a preference nobody can use yet. `expect`: the change is made only while the preference still is
/// that (an Undo must not undo a newer choice); anything else is `Changed` and nothing is sent.
pub(crate) async fn set(pipes: &Pipes, mode: &str, expect: Option<&str>, timeout: Duration) -> Result<Value, Refusal> {
    let mode = known_mode(Some(&Value::from(mode))).ok_or(Refusal::BadMode)?;
    let expect = expect.map(|e| known_mode(Some(&Value::from(e))).ok_or(Refusal::BadMode)).transpose()?;
    let before = read(pipes, timeout).await?.ok_or(Refusal::NeedsUpdate)?;
    if expect.is_some_and(|e| before["preference"] != e) {
        return Err(Refusal::Changed);
    }
    if mode == TAILSCALE_DEVICE && before["ceiling"] != TAILSCALE_DEVICE {
        return Err(Refusal::AboveCeiling);
    }
    let request = json!({"cmd": "admin-unlock", "mode": mode});
    let answer = match control_json(pipes, &request, timeout).await {
        ControlResult::Answer(a) => a,
        other => return Err(silent(&other)),
    };
    if refused(&answer) {
        return Err(Refusal::Failed("the service refused the change".into()));
    }
    let after = state_from(answer.get("adminUnlock")).ok_or_else(|| Refusal::Failed("the service gave no admin-unlock state".into()))?;
    if mode == TAILSCALE_DEVICE && after["effective"] != TAILSCALE_DEVICE {
        return Err(Refusal::AboveCeiling);
    }
    Ok(json!({
        "adminUnlock": after,
        "previous": before["preference"],
        "endedSession": answer.get("endedSession").and_then(Value::as_bool).unwrap_or(false),
    }))
}

/// One plain line for a person or the Assistant.
pub(crate) fn describe(state: &Value) -> &'static str {
    if state["effective"] == TAILSCALE_DEVICE {
        "Admin screens open from your own Tailscale devices without a passkey."
    } else if state["ceiling"] != TAILSCALE_DEVICE {
        "Admin screens need a passkey. An administrator has not allowed Tailscale devices on this machine."
    } else {
        "Admin screens need a passkey. An administrator allowed Tailscale devices; the setting is off."
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn st(c: &str, p: &str, e: &str) -> Value {
        json!({"ceiling": c, "preference": p, "effective": e})
    }

    #[test]
    fn only_a_complete_state_of_known_modes_is_kept() {
        assert_eq!(state_from(Some(&st("tailscale-device", "passkey", "passkey"))), Some(st("tailscale-device", "passkey", "passkey")));
        assert_eq!(state_from(None), None);
        assert_eq!(state_from(Some(&json!({"ceiling": "passkey", "preference": "passkey"}))), None);
        assert_eq!(state_from(Some(&st("anything", "passkey", "passkey"))), None);
        assert_eq!(state_from(Some(&json!("passkey"))), None);
        // Extra fields are not passed on.
        let mut extra = st("passkey", "passkey", "passkey");
        extra["secret"] = json!("x");
        assert_eq!(state_from(Some(&extra)), Some(st("passkey", "passkey", "passkey")));
    }

    #[test]
    fn the_plain_line_follows_the_three_values() {
        assert!(describe(&st("tailscale-device", "tailscale-device", "tailscale-device")).contains("without a passkey"));
        assert!(describe(&st("passkey", "tailscale-device", "passkey")).contains("not allowed"));
        assert!(describe(&st("tailscale-device", "passkey", "passkey")).contains("setting is off"));
    }

    #[test]
    fn the_refusals_say_what_to_run_and_never_repeat_the_service() {
        assert!(Refusal::AboveCeiling.message().ends_with("update.ps1 -AdminUnlock tailscale-device"));
        assert!(Refusal::NeedsUpdate.message().contains("update.ps1"));
        assert!(Refusal::BadMode.message().contains("tailscale-device"));
        assert!(Refusal::Changed.message().contains("Nothing was changed"));
    }

    #[cfg(unix)]
    mod through_a_stand_in_service {
        use super::*;
        use crate::ops::console_host_pipe::tests::{fake_control, stand_in};
        use crate::ops::console_host_pipe::CONTROL_TIMEOUT;

        fn status(c: &str, p: &str, e: &str) -> String {
            json!({"ok": true, "mode": "real", "adminUnlock": st(c, p, e)}).to_string()
        }

        #[tokio::test]
        async fn reads_the_setting_and_treats_an_older_service_as_passkey_only() {
            let (_d, prefix, _) = fake_control(vec![("status", Some(status("tailscale-device", "passkey", "passkey")))]).await;
            assert_eq!(read(&stand_in(&prefix), CONTROL_TIMEOUT).await, Ok(Some(st("tailscale-device", "passkey", "passkey"))));
            let (_d2, old, _) = fake_control(vec![("status", Some(r#"{"ok":true,"mode":"real"}"#.into()))]).await;
            assert_eq!(read(&stand_in(&old), CONTROL_TIMEOUT).await, Ok(None));
            assert_eq!(set(&stand_in(&old), "tailscale-device", None, CONTROL_TIMEOUT).await, Err(Refusal::NeedsUpdate));
        }

        #[tokio::test]
        async fn sets_the_preference_within_the_ceiling_and_remembers_the_previous_one() {
            let answer = json!({"ok": true, "adminUnlock": st("tailscale-device", "tailscale-device", "tailscale-device"), "endedSession": false}).to_string();
            let (_d, prefix, asked) = fake_control(vec![("status", Some(status("tailscale-device", "passkey", "passkey"))), ("admin-unlock", Some(answer))]).await;
            let got = set(&stand_in(&prefix), "tailscale-device", None, CONTROL_TIMEOUT).await.unwrap();
            assert_eq!(got["adminUnlock"]["effective"], "tailscale-device");
            assert_eq!(got["previous"], "passkey");
            assert_eq!(*asked.lock().unwrap(), vec!["status".to_owned(), "admin-unlock".into()]);
        }

        #[tokio::test]
        async fn above_the_ceiling_nothing_is_sent_to_the_service() {
            let (_d, prefix, asked) = fake_control(vec![("status", Some(status("passkey", "passkey", "passkey")))]).await;
            assert_eq!(set(&stand_in(&prefix), "tailscale-device", None, CONTROL_TIMEOUT).await, Err(Refusal::AboveCeiling));
            assert_eq!(*asked.lock().unwrap(), vec!["status".to_owned()]);
        }

        #[tokio::test]
        async fn a_service_that_keeps_the_ceiling_low_is_reported_as_above_it() {
            // The ceiling dropped between the two requests: the service answers effective = passkey.
            let answer = json!({"ok": true, "adminUnlock": st("passkey", "tailscale-device", "passkey"), "endedSession": false}).to_string();
            let (_d, prefix, _) = fake_control(vec![("status", Some(status("tailscale-device", "passkey", "passkey"))), ("admin-unlock", Some(answer))]).await;
            assert_eq!(set(&stand_in(&prefix), "tailscale-device", None, CONTROL_TIMEOUT).await, Err(Refusal::AboveCeiling));
        }

        #[tokio::test]
        async fn lowering_to_passkey_always_goes_through_and_reports_an_ended_session() {
            let answer = json!({"ok": true, "adminUnlock": st("tailscale-device", "passkey", "passkey"), "endedSession": true}).to_string();
            let (_d, prefix, _) = fake_control(vec![("status", Some(status("passkey", "tailscale-device", "passkey"))), ("admin-unlock", Some(answer))]).await;
            let got = set(&stand_in(&prefix), "passkey", None, CONTROL_TIMEOUT).await.unwrap();
            assert_eq!((got["previous"].as_str(), got["endedSession"].as_bool()), (Some("tailscale-device"), Some(true)));
        }

        #[tokio::test]
        async fn an_undo_that_expects_a_setting_that_has_moved_changes_nothing() {
            let answer = json!({"ok": true, "adminUnlock": st("tailscale-device", "passkey", "passkey"), "endedSession": false}).to_string();
            let (_d, prefix, asked) = fake_control(vec![("status", Some(status("tailscale-device", "tailscale-device", "tailscale-device"))), ("admin-unlock", Some(answer))]).await;
            // The card left "passkey"; the setting is "tailscale-device" now: the Undo is refused and sends nothing.
            assert_eq!(set(&stand_in(&prefix), "passkey", Some("passkey"), CONTROL_TIMEOUT).await, Err(Refusal::Changed));
            assert_eq!(*asked.lock().unwrap(), vec!["status".to_owned()]);
            // Still what the card left: the Undo goes through.
            assert!(set(&stand_in(&prefix), "passkey", Some("tailscale-device"), CONTROL_TIMEOUT).await.is_ok());
            assert_eq!(set(&stand_in(&prefix), "passkey", Some("root"), CONTROL_TIMEOUT).await, Err(Refusal::BadMode));
        }

        #[tokio::test]
        async fn a_bad_mode_is_refused_before_any_request() {
            let (_d, prefix, asked) = fake_control(vec![]).await;
            assert_eq!(set(&stand_in(&prefix), "root", None, CONTROL_TIMEOUT).await, Err(Refusal::BadMode));
            assert!(asked.lock().unwrap().is_empty());
        }

        #[tokio::test]
        async fn no_service_reads_as_not_running() {
            let dir = tempfile::tempdir().unwrap();
            let none = stand_in(&dir.path().join("none").to_string_lossy());
            assert!(matches!(read(&none, CONTROL_TIMEOUT).await, Err(Refusal::NotRunning(_))));
        }
    }
}
