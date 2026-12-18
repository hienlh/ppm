//! Whether the owner's own Tailscale devices open Remote Desktop's admin screens without a passkey
//! (`ops/console_host_admin_unlock.rs`), for the PPM Assistant.
//!
//! - `remote_desktop_admin_unlock_get` reads it directly: nothing changes.
//! - `remote_desktop_admin_unlock_set` always waits for a concrete card, Full mode included: both ways lower or
//!   restore a protection, and the model cannot supply approval or warning text. It can only choose inside the
//!   ceiling an administrator allowed on the machine; above it the answer is the command to run there.
//!   The answer carries `undo`, which the chat card turns into an Undo button (the person's own press).
//!
//! The card is a guardrail for an AI that goes through this tool. It is not a boundary against a program running as
//! the signed-in user, which can write the service's control pipe itself: only the ceiling holds against that.
use super::approval_broker::{self as broker, Ask, Verdict};
use super::card_summary::fact;
use super::settings_write::{not_approved, Refusal};
use crate::ops::console_host_admin_unlock::{self as unlock, ABOVE_CEILING, PASSKEY, TAILSCALE_DEVICE};
use crate::ops::console_host_pipe::{pipes, CONTROL_TIMEOUT};
use crate::Server;
use serde_json::{json, Value};

pub(crate) const TOOLS: &[&str] = &["remote_desktop_admin_unlock_get", "remote_desktop_admin_unlock_set"];
const ALWAYS: &str = "Changing how Remote Desktop's admin screens open always requires your approval.";
const RISK: &str = "Any device on your own Tailscale account can then open the sign-in, lock and administrator screens of this machine without a passkey. A stolen unlocked phone or a taken-over Tailscale login would be enough. Keep Tailscale device approval and key expiry on.";
const SAFE: &str = "Admin screens will ask for a passkey scan again. A session that was opened without a passkey ends.";

fn label(mode: &str) -> &'static str {
    if mode == TAILSCALE_DEVICE { "Your own Tailscale devices, no passkey" } else { "Passkey" }
}

/// What the card shows: the change, and the risk line only when protection goes down.
pub(crate) fn card_summary(from: &str, to: &str) -> Value {
    let mut s = json!({"headline": "Change how admin screens open", "facts": [
        fact("Now", label(from), None),
        fact("After", label(to), if to == TAILSCALE_DEVICE { Some("warning") } else { None }),
    ]});
    s["warning"] = json!(if to == TAILSCALE_DEVICE { RISK } else { SAFE });
    s
}

fn read_answer(state: &Value) -> Value {
    json!({
        "adminUnlock": state,
        "summary": unlock::describe(state),
        "canTurnOn": state["ceiling"] == TAILSCALE_DEVICE,
        "howToAllow": if state["ceiling"] == TAILSCALE_DEVICE { Value::Null } else { json!(ABOVE_CEILING) },
    })
}

pub(crate) async fn call(s: &Server, session: &str, tool: &str, args: Value) -> Result<Value, Refusal> {
    let pipes = pipes();
    let state = unlock::read(&pipes, CONTROL_TIMEOUT).await.map_err(|r| Refusal::Text(r.message()))?;
    let Some(state) = state else {
        // A change on an older service must never read as done: only the read has an answer there.
        if tool == "remote_desktop_admin_unlock_set" {
            return Err(Refusal::Text(unlock::Refusal::NeedsUpdate.message()));
        }
        return Ok(json!({"adminUnlock": null, "needsUpdate": true, "summary": "Admin screens need a passkey. The Console Host on this machine is older than this setting: update it (update.ps1) first."}));
    };
    if tool == "remote_desktop_admin_unlock_get" {
        return Ok(read_answer(&state));
    }
    if tool != "remote_desktop_admin_unlock_set" {
        return Err(Refusal::Text("Unknown admin unlock tool".into()));
    }
    let mode = args["mode"].as_str().filter(|m| matches!(*m, PASSKEY | TAILSCALE_DEVICE))
        .ok_or_else(|| Refusal::Text("mode must be \"passkey\" or \"tailscale-device\"".into()))?;
    let before = state["preference"].as_str().unwrap_or(PASSKEY).to_owned();
    if before == mode {
        return Ok(json!({"outcome": "unchanged", "mode": mode, "adminUnlock": state, "summary": unlock::describe(&state)}));
    }
    if mode == TAILSCALE_DEVICE && state["ceiling"] != TAILSCALE_DEVICE {
        return Err(Refusal::Text(ABOVE_CEILING.into()));
    }
    let owner_at_approval = s.token.get();
    let ask = Ask { tool: "remote_desktop_admin_unlock_set", input: json!({"mode": mode}), summary: card_summary(&before, mode),
        connection_id: None, touches_private: false, always_ask: Some(ALWAYS.into()) };
    let verdict = broker::request(s, super::ASSISTANT_PROJECT, session, ask).await;
    // Auto approval is rejected even if a future broker policy changes.
    if !matches!(verdict, Verdict::Approved { auto: false }) {
        return Err(not_approved("change how Remote Desktop's admin screens open", &verdict));
    }
    if !s.token.is(Some(&owner_at_approval)) {
        return Err(Refusal::Text("PPM owner authentication changed; ask again with a new card".into()));
    }
    let done = unlock::set(&pipes, mode, None, CONTROL_TIMEOUT).await.map_err(|r| Refusal::Text(r.message()))?;
    let after = &done["adminUnlock"];
    Ok(json!({
        "outcome": "changed",
        "mode": mode,
        "previous": done["previous"],
        "adminUnlock": after,
        "endedSession": done["endedSession"],
        "summary": unlock::describe(after),
        // The chat card's Undo button puts `mode` back only while the preference still is what this card left
        // (`expect`): the person's own press, so it needs no second card.
        "undo": {"mode": done["previous"], "expect": mode},
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_mode_verdict(ask: &Ask) -> super::super::full_mode::Verdict {
        let action = super::super::full_mode::FullModeAction { tool: ask.tool, input: &ask.input, connection_id: None,
            touches_private: false, always_ask: ask.always_ask.as_deref() };
        super::super::full_mode::FullMode::default().verdict("owner", true, Some(super::super::full_mode::TurnOrigin::Ws), &action, &Default::default(), 0)
    }

    #[test]
    fn the_card_names_both_ways_and_warns_only_when_protection_goes_down() {
        let up = card_summary(PASSKEY, TAILSCALE_DEVICE);
        assert!(up["warning"].as_str().unwrap().contains("without a passkey"));
        assert_eq!(up["facts"][1]["tone"], "warning");
        let down = card_summary(TAILSCALE_DEVICE, PASSKEY);
        assert!(down["warning"].as_str().unwrap().contains("ask for a passkey"));
        assert!(down["facts"][1].get("tone").is_none_or(Value::is_null));
    }

    #[test]
    fn both_directions_always_wait_for_a_card_even_in_full_mode() {
        for mode in [PASSKEY, TAILSCALE_DEVICE] {
            let ask = Ask { tool: "remote_desktop_admin_unlock_set", input: json!({"mode": mode}), summary: card_summary(PASSKEY, mode),
                connection_id: None, touches_private: false, always_ask: Some(ALWAYS.into()) };
            assert!(matches!(full_mode_verdict(&ask), super::super::full_mode::Verdict::Ask(_)), "{mode}: Full mode cannot bypass the card");
        }
    }

    #[test]
    fn a_read_says_what_to_run_when_the_ceiling_is_low_and_nothing_when_it_is_not() {
        let low = read_answer(&json!({"ceiling": "passkey", "preference": "passkey", "effective": "passkey"}));
        assert_eq!(low["canTurnOn"], false);
        assert!(low["howToAllow"].as_str().unwrap().contains("update.ps1 -AdminUnlock tailscale-device"));
        let high = read_answer(&json!({"ceiling": "tailscale-device", "preference": "tailscale-device", "effective": "tailscale-device"}));
        assert_eq!(high["canTurnOn"], true);
        assert!(high["howToAllow"].is_null());
        assert!(high["summary"].as_str().unwrap().contains("without a passkey"));
    }

    #[test]
    fn settings_describe_the_protection_and_cannot_change_it() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        let got = super::super::settings_tools::get(&db, &json!({"keys": ["remote_desktop.admin_unlock"]})).unwrap();
        assert_eq!(got["settings"][0]["protection"], "always-card");
        assert!(super::super::settings_tools::plan_set(&db, &json!({"changes": [{"key": "remote_desktop.admin_unlock", "value": "tailscale-device"}]})).is_err());
    }
}
