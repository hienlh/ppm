//! A chat's permission mode as its running subprocess holds it, which can change while it runs (TS b39b1f736 and its
//! fixes: `claude-live-permission-mode.ts`, `codex-mode-switch.ts`, `followModeLive` in `ws/chat.ts`).
//!
//! - **Claude**: the running CLI is switched with the `set_permission_mode` control request, and PPM's hooks read the mode
//!   on every call from [`LiveMode`] rather than the mode the CLI started in, so the turn's next tool call is decided in
//!   the new mode. Every switchable CLI is spawned with all of PPM's PreToolUse hooks (`capture::hooks`), each of which
//!   stands aside in the modes it does not belong to, and with `--allow-dangerously-skip-permissions`: the CLI refuses a
//!   switch to Bypass otherwise ("Cannot set permission mode to bypassPermissions because the session was not launched
//!   with --dangerously-skip-permissions", measured in TS). The allowance permits the switch and makes none.
//! - **Codex**: a turn's approval and sandbox policy are fixed when it starts, so the running turn is stopped at the first
//!   safe point (no tool call running) and the chat goes on in the new mode with a continue of PPM's own, unless a queued
//!   message already does. Every Codex turn here opens its own app-server, so the next turn starts in the stored mode with
//!   its MCP setup made for it: there is nothing to respawn.
//! - A PPM Assistant chat and a chat an extension bound with a tool policy are never switched: their policy decides.

use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

pub(crate) const BYPASS: &str = "bypassPermissions";

/// The mode a design chat's CLI runs in for the chat's mode: Bypass is Smart there (`socket.rs`, the turn's mode).
pub(crate) fn cli_mode_of(chat_mode: &str, design: bool) -> String {
    if design && chat_mode == BYPASS { "acceptEdits".into() } else { chat_mode.to_owned() }
}

/// The mode one running Claude CLI is in, read by its hooks on every call (`LivePermissionMode`).
pub(crate) struct LiveMode {
    /// The chat's mode (what a message carries) and the CLI's (what its hooks act on).
    modes: Mutex<(String, String)>,
    pub(crate) switchable: bool,
    design: bool,
}

impl LiveMode {
    /// `cli_mode` is the mode the CLI was started in, which for a policy session is its policy's.
    pub(crate) fn new(chat_mode: &str, cli_mode: &str, switchable: bool, design: bool) -> Arc<Self> {
        Arc::new(Self { modes: Mutex::new((chat_mode.to_owned(), cli_mode.to_owned())), switchable, design })
    }
    pub(crate) fn chat(&self) -> String {
        self.modes.lock().unwrap().0.clone()
    }
    pub(crate) fn cli(&self) -> String {
        self.modes.lock().unwrap().1.clone()
    }
    pub(crate) fn is_bypass(&self) -> bool {
        self.modes.lock().unwrap().1 == BYPASS
    }
    /// The CLI mode the chat's mode `chat_mode` runs in.
    pub(crate) fn cli_for(&self, chat_mode: &str) -> String {
        cli_mode_of(chat_mode, self.design)
    }
    /// Records a mode the CLI accepted.
    pub(crate) fn set(&self, chat_mode: &str) {
        *self.modes.lock().unwrap() = (chat_mode.to_owned(), cli_mode_of(chat_mode, self.design));
    }
}

/// When a new mode reaches a live subprocess (`LiveModeSwitch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TakesEffect {
    /// The running CLI took it: the turn's next tool call is decided in it (Claude).
    NextToolCall,
    /// The running turn stops between two tool calls and the chat goes on in it (Codex).
    SafePoint,
    /// Nothing was running: the next turn starts in it.
    NextTurn,
}

impl TakesEffect {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NextToolCall => "next_tool_call",
            Self::SafePoint => "safe_point",
            Self::NextTurn => "next_turn",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LiveSwitch {
    /// `waiting_for_agent`: a Codex turn runs a spawned agent, so no safe point comes until it finishes.
    Took { takes_effect: TakesEffect, waiting_for_agent: bool },
    Refused(String),
}

impl LiveSwitch {
    pub(crate) fn took(takes_effect: TakesEffect) -> Self {
        Self::Took { takes_effect, waiting_for_agent: false }
    }
}

/// The `set_permission_mode` control request (the SDK's `Query.setPermissionMode`).
pub(crate) fn set_mode_request(cli_mode: &str) -> Value {
    json!({"subtype": "set_permission_mode", "mode": cli_mode})
}

/// Asks the running CLI to take `chat_mode` and, once it has, records it: nothing is recorded when the CLI refuses, so the
/// hooks never act on a mode the CLI itself is not in (`switchLivePermissionMode`).
pub(crate) async fn switch_claude(live: &LiveMode, control: &crate::claude::Controller, chat_mode: &str) -> LiveSwitch {
    if !live.switchable {
        return LiveSwitch::Refused("the session's mode is its policy's".into());
    }
    let cli = live.cli_for(chat_mode);
    if live.cli() != cli {
        let ask = control.request(set_mode_request(&cli), false);
        match tokio::time::timeout(std::time::Duration::from_secs(30), ask).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return LiveSwitch::Refused(e.to_string()),
            Err(_) => return LiveSwitch::Refused("the CLI did not answer".into()),
        }
    }
    live.set(chat_mode);
    LiveSwitch::took(TakesEffect::NextToolCall)
}

/// The value after `--permission-mode` on a command line.
pub(crate) fn mode_arg(args: &[String]) -> Option<&str> {
    args.iter().position(|a| a == "--permission-mode").and_then(|i| args.get(i + 1)).map(String::as_str)
}

/// Puts `mode` after `--permission-mode`: a CLI restarted (a retry) or kept for the next turn is in the mode it was
/// switched to, not the one it started in.
pub(crate) fn set_mode_arg(args: &mut [String], mode: &str) {
    if let Some(i) = args.iter().position(|a| a == "--permission-mode") {
        if let Some(slot) = args.get_mut(i + 1) {
            *slot = mode.to_owned();
        }
    }
}

/// The flag that lets a CLI be switched to Bypass later.
pub(crate) const ALLOW_SWITCH_FLAG: &str = "--allow-dangerously-skip-permissions";

/// Whether a command line is a switchable CLI's: its mode is then not part of what a kept CLI must match, because the
/// turn that takes it switches it (`adopt_in_mode`).
pub(crate) fn switchable_args<S: AsRef<str>>(args: &[S]) -> bool {
    args.iter().any(|a| a.as_ref() == ALLOW_SWITCH_FLAG)
}

/// Switches a kept or spare CLI nobody else reads to `cli_mode` before a turn is sent to it. Its output is read while it
/// answers, and anything but quiet frames means it is not idle: the turn then starts a CLI of its own, as `idle_wait`
/// gives such a CLI up.
pub(crate) async fn switch_idle_cli(conn: &mut crate::claude::Connection, cli_mode: &str) -> std::io::Result<()> {
    let control = conn.controller();
    let ask = control.request(set_mode_request(cli_mode), false);
    tokio::pin!(ask);
    let deadline = tokio::time::sleep(std::time::Duration::from_secs(30));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            answer = &mut ask => return answer.map(|_| ()),
            frame = conn.receive() => match frame {
                Err(e) => return Err(e),
                Ok(f) if matches!(f["type"].as_str(), Some("assistant" | "user" | "result" | "stream_event" | "control_request")) => {
                    return Err(std::io::Error::other("the CLI was not idle"));
                }
                Ok(_) => {}
            },
            _ = &mut deadline => return Err(std::io::Error::other("the CLI did not answer")),
        }
    }
}

/// What the model reads after a turn was stopped to put a new mode in force (`modeChangeContinueMessage`, TS e547d9f21).
pub(crate) fn continue_message(mode: &str) -> String {
    let label = super::permission_mode::label(mode);
    format!(
        "Continue where you left off. PPM stopped the turn to switch this chat to {label}, and every step from here runs in \
         the new mode. It stopped once no command it knew of was running, but if your last step's result is missing or looks \
         cut short, check it before relying on it."
    )
}

/// Whether the running Codex turn may be stopped now: every tool call still open is one codex is waiting to have
/// approved, which has not started and runs nothing (`atSafePoint`).
pub(crate) fn at_safe_point<'a>(running: impl IntoIterator<Item = &'a String>, waiting: &std::collections::HashSet<String>) -> bool {
    running.into_iter().all(|id| waiting.contains(id))
}

/// A spawned agent among the running calls holds the safe point back for as long as it runs: interrupting the turn could
/// cut the agent's own command (TS b44f53eeb).
pub(crate) fn agent_running<'a>(running: impl IntoIterator<Item = &'a String>) -> bool {
    running.into_iter().any(|id| id.starts_with("subagent-"))
}

/// What `session_set_mode` says about when the change applies (`takesEffect` in `collab-set-mode.ts`).
pub(crate) fn takes_effect_label(restart: &str, live: Option<&LiveSwitch>) -> &'static str {
    match live {
        Some(LiveSwitch::Took { takes_effect: TakesEffect::NextToolCall, .. }) => "now",
        Some(LiveSwitch::Took { takes_effect: TakesEffect::SafePoint, waiting_for_agent: true }) => "after_agent",
        Some(LiveSwitch::Took { takes_effect: TakesEffect::SafePoint, .. }) => "after_pause",
        _ if restart == "after-turn" => "next_turn",
        _ => "next_message",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_mode_maps_a_design_chat_s_bypass_and_follows_each_change() {
        let live = LiveMode::new("default", "default", true, true);
        assert!(!live.is_bypass());
        live.set(BYPASS);
        assert_eq!((live.chat(), live.cli()), (BYPASS.to_owned(), "acceptEdits".to_owned()), "Bypass is Smart in a design chat");
        let plain = LiveMode::new("default", "default", true, false);
        plain.set(BYPASS);
        assert!(plain.is_bypass());
        plain.set("plan");
        assert_eq!(plain.cli(), "plan");
    }

    #[test]
    fn mode_args_are_read_and_rewritten_in_place() {
        let mut args: Vec<String> = ["--resume", "s", "--permission-mode", "default", ALLOW_SWITCH_FLAG, "--model", "m"].map(String::from).to_vec();
        assert_eq!(mode_arg(&args), Some("default"));
        set_mode_arg(&mut args, BYPASS);
        assert_eq!(mode_arg(&args), Some(BYPASS));
        assert_eq!(args.len(), 7);
        assert!(switchable_args(&args));
        assert!(!switchable_args(&["--permission-mode", "default"]));
    }

    #[test]
    fn the_safe_point_waits_for_every_running_call_but_one_waiting_for_its_card() {
        let waiting: std::collections::HashSet<String> = ["call-2".to_owned()].into();
        let running = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(at_safe_point(&running(&[]), &waiting));
        assert!(at_safe_point(&running(&["call-2"]), &waiting), "a call waiting for its card has not started");
        assert!(!at_safe_point(&running(&["call-1", "call-2"]), &waiting));
        assert!(agent_running(&running(&["subagent-1"])));
        assert!(!agent_running(&running(&["call-1"])));
    }

    #[test]
    fn takes_effect_names_what_happened() {
        let now = LiveSwitch::took(TakesEffect::NextToolCall);
        let pause = LiveSwitch::took(TakesEffect::SafePoint);
        let agent = LiveSwitch::Took { takes_effect: TakesEffect::SafePoint, waiting_for_agent: true };
        let idle = LiveSwitch::took(TakesEffect::NextTurn);
        assert_eq!(takes_effect_label("none", Some(&now)), "now");
        assert_eq!(takes_effect_label("none", Some(&pause)), "after_pause");
        assert_eq!(takes_effect_label("none", Some(&agent)), "after_agent");
        assert_eq!(takes_effect_label("none", Some(&idle)), "next_message");
        assert_eq!(takes_effect_label("after-turn", None), "next_turn");
        assert_eq!(takes_effect_label("now", None), "next_message");
        assert_eq!(takes_effect_label("after-turn", Some(&LiveSwitch::Refused("x".into()))), "next_turn");
    }

    #[test]
    fn the_continue_names_the_mode_and_does_not_claim_nothing_was_cut_short() {
        let text = continue_message("acceptEdits");
        assert!(text.contains("switch this chat to Smart"), "{text}");
        assert!(text.contains("check it before relying on it"));
    }
}
