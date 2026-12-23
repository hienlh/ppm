//! A chat's permission mode as its running subprocess holds it, which can change while it runs (TS b39b1f736 and its
//! fixes: `claude-live-permission-mode.ts`, `codex-mode-switch.ts`, `followModeLive` in `ws/chat.ts`).
//!
//! - **Claude**: the running CLI is switched with the `set_permission_mode` control request, and PPM's hooks read the mode
//!   on every call from [`LiveMode`] rather than the mode the CLI started in, so the turn's next tool call is decided in
//!   the new mode. Every switchable CLI is spawned with all of PPM's PreToolUse hooks (`capture::hooks`), each of which
//!   stands aside in the modes it does not belong to, and with `--allow-dangerously-skip-permissions`: the CLI refuses a
//!   switch to Bypass otherwise ("Cannot set permission mode to bypassPermissions because the session was not launched
//!   with --dangerously-skip-permissions", measured in TS). The allowance permits the switch and makes none.
//!   While a switch is unanswered, and after a refused one, a call is decided in the stricter of the CLI's mode and
//!   the picked one.
//! - **Codex**: a turn's approval and sandbox policy are fixed when it starts, so the running turn is stopped at the first
//!   safe point (no tool call running) and the chat goes on in the new mode with a continue of PPM's own, unless a queued
//!   message already does. Every Codex turn here opens its own app-server, so the next turn starts in the stored mode with
//!   its MCP setup made for it: there is nothing to respawn.
//! - A PPM Assistant chat and a chat an extension bound with a tool policy are never switched: their policy decides.

use super::permission_mode::rank;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) const BYPASS: &str = "bypassPermissions";

/// The mode one running Claude CLI is in, and the mode picked for its chat. They differ while a switch is being
/// answered, and after the CLI refused one. Every decision is made in the stricter of the two ([`LiveMode::judged`]):
/// a lowering holds from the moment it is picked, a raise once the CLI has taken it.
pub(crate) struct LiveMode {
    modes: Mutex<Modes>,
    /// One switch at a time, so the CLI takes and answers them in the order they were picked.
    switching: tokio::sync::Mutex<()>,
    pub(crate) switchable: bool,
}

struct Modes {
    /// The chat's mode as a message carries it. Only a policy session's differs from `cli`.
    chat: String,
    /// The mode the CLI confirmed: what it was started in, or last answered a switch with.
    cli: String,
    /// The latest pick.
    wanted: String,
    /// The mode each recent tool call is judged in, by `tool_use_id`, oldest first.
    calls: VecDeque<(String, String)>,
}

impl Modes {
    fn judged(&self) -> &str {
        if rank(Some(&self.wanted)) < rank(Some(&self.cli)) { &self.wanted } else { &self.cli }
    }
}

/// How many tool calls' modes are kept: far more than a turn runs at once.
const CALLS_KEPT: usize = 256;

impl LiveMode {
    /// `cli_mode` is the mode the CLI was started in, which for a policy session is its policy's.
    pub(crate) fn new(chat_mode: &str, cli_mode: &str, switchable: bool) -> Arc<Self> {
        let modes = Modes { chat: chat_mode.to_owned(), cli: cli_mode.to_owned(), wanted: cli_mode.to_owned(), calls: VecDeque::new() };
        Arc::new(Self { modes: Mutex::new(modes), switching: tokio::sync::Mutex::new(()), switchable })
    }
    /// The chat's mode, which a message with none of its own carries.
    pub(crate) fn chat(&self) -> String {
        let modes = self.modes.lock().unwrap();
        if self.switchable { modes.judged().to_owned() } else { modes.chat.clone() }
    }
    /// The mode the CLI itself is in, as far as it has said. What to start, park or switch it by, never what to
    /// decide a call by.
    pub(crate) fn cli(&self) -> String {
        self.modes.lock().unwrap().cli.clone()
    }
    pub(crate) fn wanted(&self) -> String {
        self.modes.lock().unwrap().wanted.clone()
    }
    /// The mode to decide by now.
    pub(crate) fn judged(&self) -> String {
        self.modes.lock().unwrap().judged().to_owned()
    }
    /// The mode to decide one tool call by. The CLI asks several hooks about one call, each standing aside in the
    /// modes it is not for: all get the mode the first one got, or a change between two could leave nobody asking.
    pub(crate) fn for_call(&self, call: Option<&str>) -> String {
        let mut modes = self.modes.lock().unwrap();
        let Some(call) = call.filter(|c| !c.is_empty()) else { return modes.judged().to_owned() };
        if let Some((_, mode)) = modes.calls.iter().find(|(id, _)| id == call) {
            return mode.clone();
        }
        let mode = modes.judged().to_owned();
        if modes.calls.len() >= CALLS_KEPT {
            modes.calls.pop_front();
        }
        modes.calls.push_back((call.to_owned(), mode.clone()));
        mode
    }
    /// Records a pick, before the CLI is asked. A policy session's mode is not picked.
    pub(crate) fn want(&self, mode: &str) {
        if self.switchable {
            self.modes.lock().unwrap().wanted = mode.to_owned();
        }
    }
    /// A CLI newly started in `mode` takes the old one's place.
    pub(crate) fn started(&self, mode: &str) {
        let mut modes = self.modes.lock().unwrap();
        modes.cli = mode.to_owned();
        modes.wanted = mode.to_owned();
    }
    fn confirm(&self, mode: &str) {
        self.modes.lock().unwrap().cli = mode.to_owned();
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

/// How long a running CLI has to answer a switch. Short under test, where one is made to say nothing.
const SWITCH_WAIT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 30 });

/// Brings the running CLI to the mode last picked ([`LiveMode::want`]). Its answer is recorded by the loop that reads
/// it, before that loop reads the CLI's next frame — the direct CLI only: the SDK host answers a control request from a
/// task of its own, so a call asked right after the CLI took a raise may still be judged in the old mode, and ask once
/// more than it had to. A lowering holds from the pick either way. Nothing is recorded when the CLI refuses or says nothing: its
/// confirmed mode stays, and the calls are still decided in the stricter of that and the pick
/// (`switchLivePermissionMode`).
pub(crate) async fn switch_claude(live: &Arc<LiveMode>, control: &crate::claude::Controller) -> LiveSwitch {
    if !live.switchable {
        return LiveSwitch::Refused("the session's mode is its policy's".into());
    }
    let _one = live.switching.lock().await;
    // A pick made while the CLI was answering goes next; one it replaced is never sent.
    loop {
        let mode = live.wanted();
        if live.cli() == mode {
            return LiveSwitch::took(TakesEffect::NextToolCall);
        }
        let (took, answered) = (live.clone(), mode.clone());
        let ask = control.request_then(set_mode_request(&mode), false, move || took.confirm(&answered));
        let why = match tokio::time::timeout(SWITCH_WAIT, ask).await {
            Ok(Ok(_)) => continue,
            Ok(Err(e)) => e.to_string(),
            Err(_) => "the CLI did not answer".into(),
        };
        if live.wanted() == mode {
            return LiveSwitch::Refused(why);
        }
    }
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
    fn a_lowering_is_judged_at_once_and_a_raise_once_the_cli_took_it() {
        let live = LiveMode::new("default", "default", true);
        live.want(BYPASS);
        assert_eq!((live.judged(), live.cli()), ("default".to_owned(), "default".to_owned()));
        live.confirm(BYPASS);
        assert_eq!(live.judged(), BYPASS);
        for lower in ["acceptEdits", "default", "plan"] {
            live.want(lower);
            assert_eq!((live.judged(), live.cli(), live.chat()), (lower.to_owned(), BYPASS.to_owned(), lower.to_owned()));
        }
        live.started("acceptEdits");
        assert_eq!((live.judged(), live.cli()), ("acceptEdits".to_owned(), "acceptEdits".to_owned()));
    }

    #[test]
    fn one_calls_hooks_all_get_one_mode() {
        let live = LiveMode::new("acceptEdits", "acceptEdits", true);
        assert_eq!(live.for_call(Some("a")), "acceptEdits");
        live.started(BYPASS);
        assert_eq!(live.for_call(Some("a")), "acceptEdits");
        assert_eq!(live.for_call(Some("b")), BYPASS);
        assert_eq!(live.for_call(None), BYPASS);
        for n in 0..CALLS_KEPT {
            live.for_call(Some(&n.to_string()));
        }
        assert_eq!(live.for_call(Some("a")), BYPASS, "the oldest calls are forgotten");
    }

    #[test]
    fn a_policy_sessions_mode_is_not_picked() {
        let live = LiveMode::new(BYPASS, "plan", false);
        live.want("default");
        assert_eq!((live.chat(), live.cli(), live.judged()), (BYPASS.to_owned(), "plan".to_owned(), "plan".to_owned()));
    }

    /// A CLI that answers a mode switch and asks its next tool call in the same write.
    const ANSWERS_THEN_ASKS: &str = r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if m.get("type") == "control_request":
        ok = {"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}}
        ask = {"type": "control_request", "request_id": "r1", "request": {"subtype": "hook_callback"}}
        sys.stdout.write(json.dumps(ok) + "\n" + json.dumps(ask) + "\n"); sys.stdout.flush()
"#;

    #[tokio::test]
    async fn the_call_read_after_the_clis_answer_is_judged_in_the_new_mode() {
        for (from, to) in [(BYPASS, "acceptEdits"), ("acceptEdits", BYPASS)] {
            let dir = tempfile::tempdir().unwrap();
            let cli = dir.path().join("fake-cli.py");
            crate::test_fake_script::write_fake_script(&cli, ANSWERS_THEN_ASKS);
            let mut conn = crate::claude::Connection::spawn(&cli, dir.path(), &Default::default(), &[]).unwrap();
            let live = LiveMode::new(from, from, true);
            let control = conn.controller();
            live.want(to);
            let switch = switch_claude(&live, &control);
            tokio::pin!(switch);
            // The chat's loop holds the CLI's next call before the switching task has run again.
            let frame = tokio::select! {
                biased;
                frame = conn.receive() => frame.unwrap(),
                _ = &mut switch => panic!("the switch ended before the next frame was read"),
            };
            assert_eq!(frame["request_id"], "r1");
            assert_eq!(live.cli(), to, "{from} -> {to}");
        }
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
