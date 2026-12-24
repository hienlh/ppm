//! A chat's permission mode changing while its provider process runs, a turn in progress included (port of the TS
//! `claude-live-permission-mode.ts`, `codex-mode-switch.ts` and the live half of `applyChatPermissionMode`).
//!
//! - **Claude**: the running CLI is switched with `set_permission_mode`, and PPM's hooks and `canUseTool` answers read the
//!   mode the CLI is in on every call (`Preview::cli_mode`), so the very next tool call is decided in the new mode.
//! - **Codex**: a turn's approval and sandbox policy are fixed when the turn starts and no request changes them mid-turn.
//!   The running turn is interrupted at a *safe point* (no tool call running; a call only waiting for its card has not
//!   started), its open requests are declined and withdrawn, and the chat goes on in the new mode: a message the user
//!   queued opens the next turn, else PPM sends a continue of its own (`mode_change` in the trace). Each Rust turn opens
//!   its own app-server and resumes the thread under the stored mode, so a change across unchecked Bypass (which sets the
//!   user's MCP servers to nothing, every other mode to ask) is re-planned by that very open; a failed open ends the turn
//!   with an error and nothing goes on in the old policy.
//!
//! Everything here is plain data and decisions, so it is tested without a provider; the sockets and loops that use it
//! live in `socket.rs`.

use serde_json::Value;
use std::collections::HashSet;
use tokio::sync::oneshot;

/// When a mode the provider took reaches the chat's decisions (`LiveModeSwitch.takesEffect`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TakesEffect {
    /// The running CLI decides its next tool call in the new mode (Claude).
    NextToolCall,
    /// The running turn is stopped at a safe point and the chat goes on in the new mode (Codex).
    SafePoint,
    /// Nothing was running: the next turn starts in it.
    NextTurn,
}

/// `LiveModeSwitch`: how a chat's new mode reached its live provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LiveSwitch {
    Taken {
        takes_effect: TakesEffect,
        /// `SafePoint` only: a spawned agent runs, so no safe point comes until it finishes and the turn keeps its old
        /// mode until then (an interrupt could cut the agent's own command).
        waiting_for_agent: bool,
    },
    /// The provider cannot or would not switch; the chat restarts the subprocess at its first idle moment instead.
    Refused(String),
}

impl LiveSwitch {
    pub(crate) fn now() -> Self {
        Self::Taken { takes_effect: TakesEffect::NextToolCall, waiting_for_agent: false }
    }
    pub(crate) fn next_turn() -> Self {
        Self::Taken { takes_effect: TakesEffect::NextTurn, waiting_for_agent: false }
    }
}

/// A mode change handed to the Codex turn that is running (answered by the turn's own loop, which owns what it needs).
pub(crate) struct CodexModeRequest {
    pub(crate) mode: String,
    pub(crate) reply: oneshot::Sender<LiveSwitch>,
}

/// The four modes as `'static` text; anything else reads as the one that asks (`default`), never as Bypass.
pub(crate) fn static_mode(mode: &str) -> &'static str {
    match mode {
        "plan" => "plan",
        "acceptEdits" => "acceptEdits",
        "bypassPermissions" => "bypassPermissions",
        _ => "default",
    }
}

/// Design instructions do not downgrade the permission mode the user selected.
pub(crate) fn cli_mode(_design: bool, mode: &str) -> &'static str {
    static_mode(mode)
}

/// `targetMode`: the mode a chat's live subprocess runs in, or will once a pending stop is over.
pub(crate) fn target_mode<'a>(pending: &'a Option<String>, live: &'a Option<String>) -> Option<&'a str> {
    pending.as_deref().or(live.as_deref())
}

/// `byPersonOnSocket`: a browser tab showing the chat. A socket a server door opened carries an `origin` (a script
/// schedule's `ctx.ai.chat` is one), and a non-viewer socket is a background reader.
pub(crate) fn by_person(non_viewer: bool, has_origin: bool) -> bool {
    !has_origin && !non_viewer
}

/// `opensChat`: a message that would open the chat has no mode of its own yet (none stored under any id it had) and no
/// subprocess has run for it. Only then may a server door's socket give it a mode.
pub(crate) fn opens_chat(busy: bool, has_subprocess: bool, has_stored_mode: bool) -> bool {
    !busy && !has_subprocess && !has_stored_mode
}

/// What a chat message that carries a `permissionMode` does, by who sent it and whether it opens the chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessageMode {
    /// A person's pick: stored for the chat and put in force before the message reaches the subprocess.
    Pick,
    /// A server door's mode for a chat it opens: it gives the chat its mode.
    Give,
    /// A server door's mode for a chat that has its own: dropped, the message runs in the chat's mode. Stored into an
    /// existing chat it would reach the user's tab with the next greeting and then the running turn.
    Drop,
}

pub(crate) fn message_mode(by_person: bool, opens_chat: bool) -> MessageMode {
    if by_person {
        MessageMode::Pick
    } else if opens_chat {
        MessageMode::Give
    } else {
        MessageMode::Drop
    }
}

/// What the model reads after a turn was stopped to put a new mode in force. It stopped once no command PPM knew of was
/// running, but codex may have started the next call of the same response before the interrupt landed, so it does not
/// claim nothing was cut short.
pub(crate) fn continue_message(mode: &str) -> String {
    let label = super::permission_mode::label(mode);
    format!(
        "Continue where you left off. PPM stopped the turn to switch this chat to {label}, and every step from \
         here runs in the new mode. It stopped once no command it knew of was running, but if your last step's result \
         is missing or looks cut short, check it before relying on it."
    )
}

/// What the chat is told when the turn that was to continue it in the new mode could not start (the app-server could not
/// be opened and planned for the mode). Nothing goes on in the old mode; the next message starts afresh in the new one.
pub(crate) const CONTINUE_FAILED: &str =
    "Codex could not be restarted in the chat's new permission mode, so this chat stopped. Send a message to go on in the new mode.";

/// What a failed turn says when it was PPM's own continue after a mode stop: the chat is closed rather than left on a
/// session still set up for the old mode (fail closed).
pub(crate) fn continue_failure(was_mode_continue: bool, failed: bool) -> Option<&'static str> {
    (was_mode_continue && failed).then_some(CONTINUE_FAILED)
}

/// `takes_effect` of `session_set_mode`: `now`, `after_pause`, `after_agent`, `next_message` (nothing was running, or an
/// idle session was restarted) or `next_turn` (it could not switch live: the running turn finishes in the old mode).
pub(crate) fn takes_effect_label(restart: &str, live: Option<TakesEffect>, waiting_for_agent: bool) -> &'static str {
    match live {
        Some(TakesEffect::NextToolCall) => "now",
        Some(TakesEffect::SafePoint) if waiting_for_agent => "after_agent",
        Some(TakesEffect::SafePoint) => "after_pause",
        _ if restart == "after-turn" => "next_turn",
        _ => "next_message",
    }
}

/// `isUncheckedBypass`: the policy that sets the user's MCP servers to nothing at all (every other policy sets them to ask).
pub(crate) fn is_unchecked_bypass(policy: &Value) -> bool {
    policy["sandbox"] == "danger-full-access" && policy["approvalPolicy"] == "never"
}

/// `needsRespawnForMode`: whether moving from one policy to another changes how the thread's own MCP servers are set up.
pub(crate) fn needs_respawn_for_mode(from: &Value, to: &Value) -> bool {
    is_unchecked_bypass(from) != is_unchecked_bypass(to)
}

/// `atSafePoint`: every tool call still open is one codex is waiting to have approved, which has not started.
pub(crate) fn at_safe_point(running: &HashSet<String>, waiting_for_approval: &HashSet<String>) -> bool {
    running.iter().all(|id| waiting_for_approval.contains(id))
}

/// A tool call id of a spawned agent (`item_event`'s `subagent-<thread>`).
const AGENT_PREFIX: &str = "subagent-";

/// A new mode waiting for the running Codex turn to reach a safe point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModeStop {
    pub(crate) mode: String,
    /// The turn was interrupted.
    pub(crate) sent: bool,
}

/// What the turn's end tells the chat.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModeEnd {
    /// A stop was asked for: the old policy is gone with this turn, so this mode is in force now (`mode_applied`).
    pub(crate) applied: Option<String>,
    /// The turn was really interrupted for it: the chat goes on in this mode (`mode_continue`).
    pub(crate) stopped_for: Option<String>,
}

/// The running Codex turn's side of a mode change: its policy, the tool calls it has open, the stop it owes and the
/// requests it withdrew.
pub(crate) struct CodexModeState {
    turn_policy: Value,
    stop: Option<ModeStop>,
    running: HashSet<String>,
    withdrawn: HashSet<String>,
}

impl CodexModeState {
    /// `turn_policy`: the approval and sandbox policy the running turn's thread was started with.
    pub(crate) fn new(turn_policy: Value) -> Self {
        Self { turn_policy, stop: None, running: HashSet::new(), withdrawn: HashSet::new() }
    }

    pub(crate) fn tool_started(&mut self, id: &str) {
        if !id.is_empty() {
            self.running.insert(id.to_owned());
        }
    }

    pub(crate) fn tool_finished(&mut self, id: &str) {
        self.running.remove(id);
    }

    /// A spawned agent runs: no safe point comes until it finishes.
    pub(crate) fn agent_running(&self) -> bool {
        self.running.iter().any(|id| id.starts_with(AGENT_PREFIX))
    }

    /// A stop is wanted, sent or not: a message the user queues now waits for the next turn instead of joining this one.
    pub(crate) fn stopping(&self) -> bool {
        self.stop.is_some()
    }

    /// `setLivePermissionMode` while the turn runs. `policy` is what `mode` means to codex; `waiting` the item ids of the
    /// calls waiting for their card. The latest change wins; a change back to the running turn's own policy before the
    /// interrupt was sent leaves nothing to stop for (so up and down in one turn ends in the lower mode).
    pub(crate) fn request(&mut self, mode: &str, policy: &Value, waiting: &HashSet<String>) -> LiveSwitch {
        let sent = self.stop.as_ref().is_some_and(|s| s.sent);
        if !sent && *policy == self.turn_policy {
            self.stop = None;
            return LiveSwitch::now();
        }
        self.stop = Some(ModeStop { mode: mode.to_owned(), sent });
        // The turn is stopped at the next look when it is at a safe point already (`stop_due`); a running agent holds it back.
        let due = !sent && at_safe_point(&self.running, waiting);
        LiveSwitch::Taken { takes_effect: TakesEffect::SafePoint, waiting_for_agent: !sent && !due && self.agent_running() }
    }

    /// Whether the turn is to be interrupted now: a stop is wanted, not sent, and no tool call runs. Marks it sent.
    pub(crate) fn stop_due(&mut self, waiting: &HashSet<String>) -> bool {
        if self.stop.as_ref().is_some_and(|s| s.sent) || self.stop.is_none() || !at_safe_point(&self.running, waiting) {
            return false;
        }
        if let Some(stop) = self.stop.as_mut() {
            stop.sent = true;
        }
        true
    }

    /// The user's Stop interrupts the turn. An interrupt already sent for a mode change ends the turn as well, so no second
    /// one goes (it could only come back as an error); a stop still waiting for its safe point is never sent later, the
    /// user's own interrupt standing for it. Returns whether the caller sends the interrupt.
    pub(crate) fn user_stop(&mut self) -> bool {
        match self.stop.as_mut() {
            Some(stop) if stop.sent => false,
            Some(stop) => {
                stop.sent = true;
                true
            }
            None => true,
        }
    }

    /// The requests a stop declined, remembered so a check still running asynchronously offers no card for them.
    pub(crate) fn withdraw(&mut self, ids: impl IntoIterator<Item = String>) {
        self.withdrawn.extend(ids);
    }

    pub(crate) fn is_withdrawn(&self, id: &str) -> bool {
        self.withdrawn.contains(id)
    }

    /// The turn is over, however it ended.
    pub(crate) fn turn_over(&mut self) -> ModeEnd {
        self.running.clear();
        match self.stop.take() {
            Some(stop) => ModeEnd { stopped_for: stop.sent.then(|| stop.mode.clone()), applied: Some(stop.mode) },
            None => ModeEnd::default(),
        }
    }
}

/// A safe-point stop declines every request still open: the ones with a card, and the ones Smart approvals were still
/// checking. Both maps are emptied; what an asynchronous check then finds under its request id is nothing, so it shows no
/// card for a request that is no longer open.
pub(crate) fn drain_open<A, B>(
    with_card: &mut std::collections::HashMap<String, A>,
    checking: &mut std::collections::HashMap<String, B>,
) -> (Vec<(String, A)>, Vec<(String, B)>) {
    (with_card.drain().collect(), checking.drain().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    fn smart() -> Value {
        json!({"sandbox": "workspace-write", "approvalPolicy": "untrusted"})
    }
    fn bypass() -> Value {
        json!({"sandbox": "danger-full-access", "approvalPolicy": "never"})
    }
    fn ask() -> Value {
        json!({"sandbox": "read-only", "approvalPolicy": "untrusted"})
    }
    fn ids(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }
    fn due_now() -> HashSet<String> {
        HashSet::new()
    }

    #[test]
    fn the_target_is_the_pending_mode_before_the_live_one() {
        assert_eq!(target_mode(&None, &Some("default".into())), Some("default"));
        assert_eq!(target_mode(&Some("bypassPermissions".into()), &Some("default".into())), Some("bypassPermissions"));
        assert_eq!(target_mode(&None, &None), None);
    }

    #[test]
    fn modes_are_static_and_an_unknown_one_asks() {
        assert_eq!(static_mode("bypassPermissions"), "bypassPermissions");
        assert_eq!(static_mode("whatever"), "default");
        assert_eq!(cli_mode(true, "bypassPermissions"), "bypassPermissions");
        assert_eq!(cli_mode(false, "bypassPermissions"), "bypassPermissions");
        assert_eq!(cli_mode(true, "plan"), "plan");
    }

    #[test]
    fn only_a_persons_socket_picks_and_a_script_socket_gives_a_mode_only_to_a_chat_it_opens() {
        assert!(by_person(false, false));
        assert!(!by_person(false, true), "a script schedule's loopback socket carries an origin");
        assert!(!by_person(true, false), "a non-viewer socket is a background reader");
        // A person's message carrying a mode moves the running turn; a script's never does, and never stores.
        assert_eq!(message_mode(true, false), MessageMode::Pick);
        assert_eq!(message_mode(false, true), MessageMode::Give);
        assert_eq!(message_mode(false, false), MessageMode::Drop);
        // A chat is opened by a message only while nothing runs, nothing is warm and no mode is stored.
        assert!(opens_chat(false, false, false));
        assert!(!opens_chat(true, false, false));
        assert!(!opens_chat(false, true, false));
        assert!(!opens_chat(false, false, true));
    }

    #[test]
    fn the_continue_after_a_mode_stop_does_not_claim_nothing_was_cut_short() {
        let text = continue_message("bypassPermissions");
        assert!(text.contains("switch this chat to Bypass permissions"), "{text}");
        assert!(text.contains("check it before relying on it"), "{text}");
        assert!(!text.to_lowercase().contains("nothing was cut"), "{text}");
        assert!(continue_message("acceptEdits").contains("to Smart"));
    }

    #[test]
    fn a_continue_that_could_not_start_fails_closed_and_tells_the_chat() {
        assert_eq!(continue_failure(true, true), Some(CONTINUE_FAILED));
        assert_eq!(continue_failure(true, false), None);
        assert_eq!(continue_failure(false, true), None, "an ordinary turn's failure is reported as before");
        assert!(CONTINUE_FAILED.contains("Send a message to go on in the new mode"));
    }

    #[test]
    fn set_mode_says_when_the_change_applies() {
        assert_eq!(takes_effect_label("none", Some(TakesEffect::NextToolCall), false), "now");
        assert_eq!(takes_effect_label("none", Some(TakesEffect::SafePoint), false), "after_pause");
        assert_eq!(takes_effect_label("none", Some(TakesEffect::SafePoint), true), "after_agent");
        assert_eq!(takes_effect_label("none", Some(TakesEffect::NextTurn), false), "next_message");
        assert_eq!(takes_effect_label("now", None, false), "next_message");
        assert_eq!(takes_effect_label("after-turn", None, false), "next_turn");
    }

    #[test]
    fn a_change_across_unchecked_bypass_changes_how_the_threads_mcp_servers_are_set_up() {
        assert!(needs_respawn_for_mode(&bypass(), &smart()));
        assert!(needs_respawn_for_mode(&ask(), &bypass()));
        assert!(!needs_respawn_for_mode(&smart(), &ask()));
        assert!(!needs_respawn_for_mode(&bypass(), &bypass()));
        // Bypass with the hard limits on asks, so it is not the unchecked kind.
        assert!(!needs_respawn_for_mode(&json!({"sandbox": "danger-full-access", "approvalPolicy": "untrusted"}), &smart()));
    }

    #[test]
    fn a_call_waiting_for_its_card_is_a_safe_point_and_a_running_one_is_not() {
        assert!(at_safe_point(&ids(&[]), &ids(&[])));
        assert!(at_safe_point(&ids(&["c1"]), &ids(&["c1"])), "its card is open: it has not started");
        assert!(!at_safe_point(&ids(&["c1", "c2"]), &ids(&["c1"])), "c2 runs");
    }

    #[test]
    fn a_mode_change_mid_turn_waits_for_the_running_call_and_stops_once_it_finishes() {
        let mut state = CodexModeState::new(smart());
        state.tool_started("cmd-1");
        let answer = state.request("bypassPermissions", &bypass(), &ids(&[]));
        assert_eq!(answer, LiveSwitch::Taken { takes_effect: TakesEffect::SafePoint, waiting_for_agent: false });
        assert!(state.stopping());
        assert!(!state.stop_due(&ids(&[])), "a command runs: never cut it");
        state.tool_finished("cmd-1");
        assert!(state.stop_due(&due_now()));
        assert!(state.stopping(), "sent");
        assert!(!state.stop_due(&due_now()), "interrupted once");
        let end = state.turn_over();
        assert_eq!(end, ModeEnd { applied: Some("bypassPermissions".into()), stopped_for: Some("bypassPermissions".into()) });
    }

    #[test]
    fn a_call_only_waiting_for_approval_does_not_hold_the_stop_back() {
        let mut state = CodexModeState::new(ask());
        state.tool_started("cmd-1");
        let answer = state.request("plan", &json!({"sandbox": "read-only", "approvalPolicy": "never"}), &ids(&["cmd-1"]));
        assert_eq!(answer, LiveSwitch::Taken { takes_effect: TakesEffect::SafePoint, waiting_for_agent: false });
        assert!(state.stop_due(&ids(&["cmd-1"])));
    }

    #[test]
    fn while_an_agent_runs_nothing_is_interrupted_and_the_caller_is_told_to_wait_for_it() {
        let mut state = CodexModeState::new(smart());
        state.tool_started("subagent-t1");
        let answer = state.request("bypassPermissions", &bypass(), &ids(&[]));
        assert_eq!(answer, LiveSwitch::Taken { takes_effect: TakesEffect::SafePoint, waiting_for_agent: true });
        assert!(state.agent_running());
        assert!(!state.stop_due(&ids(&[])), "an interrupt could cut the agent's own command");
        // The turn keeps its old mode: ended by itself, the stop is applied but never sent, so no continue.
        let mut ended = CodexModeState::new(smart());
        ended.tool_started("subagent-t1");
        ended.request("bypassPermissions", &bypass(), &ids(&[]));
        assert_eq!(ended.turn_over(), ModeEnd { applied: Some("bypassPermissions".into()), stopped_for: None });
        // Once the agent finishes the stop goes out.
        state.tool_finished("subagent-t1");
        assert!(state.stop_due(&ids(&[])));
    }

    #[test]
    fn up_then_down_in_one_turn_ends_in_the_lower_mode() {
        let mut state = CodexModeState::new(smart());
        state.tool_started("cmd-1");
        state.request("bypassPermissions", &bypass(), &ids(&[]));
        // Lowered to Ask before the stop was sent: the stop goes on, in the latest mode.
        let down = state.request("default", &ask(), &ids(&[]));
        assert_eq!(down, LiveSwitch::Taken { takes_effect: TakesEffect::SafePoint, waiting_for_agent: false });
        state.tool_finished("cmd-1");
        assert!(state.stop_due(&due_now()));
        assert_eq!(state.turn_over().stopped_for.as_deref(), Some("default"));
    }

    #[test]
    fn changing_back_to_the_running_turns_own_policy_before_the_stop_cancels_it() {
        let mut state = CodexModeState::new(smart());
        state.tool_started("cmd-1");
        state.request("bypassPermissions", &bypass(), &ids(&[]));
        let back = state.request("acceptEdits", &smart(), &ids(&[]));
        assert_eq!(back, LiveSwitch::now(), "the turn already runs in it");
        assert!(!state.stopping());
        state.tool_finished("cmd-1");
        assert!(!state.stop_due(&due_now()));
        assert_eq!(state.turn_over(), ModeEnd::default());
    }

    #[test]
    fn once_the_interrupt_is_sent_a_later_change_is_applied_in_the_latest_mode() {
        let mut state = CodexModeState::new(smart());
        state.request("bypassPermissions", &bypass(), &ids(&[]));
        assert!(state.stop_due(&ids(&[])));
        // Back to the turn's own policy is too late to cancel: the turn is going to stop and continue in it.
        let late = state.request("acceptEdits", &smart(), &ids(&[]));
        assert_eq!(late, LiveSwitch::Taken { takes_effect: TakesEffect::SafePoint, waiting_for_agent: false });
        assert_eq!(state.turn_over().stopped_for.as_deref(), Some("acceptEdits"));
    }

    #[test]
    fn a_stop_declines_the_open_requests_and_an_asynchronous_check_offers_none_for_them() {
        let mut with_card: HashMap<String, &str> = HashMap::from([("r1".to_owned(), "card")]);
        let mut checking: HashMap<String, &str> = HashMap::from([("r2".to_owned(), "judge")]);
        let (declined, dropped) = drain_open(&mut with_card, &mut checking);
        assert_eq!((declined.len(), dropped.len()), (1, 1));
        assert!(with_card.is_empty() && checking.is_empty());
        // What the check answers later finds nothing under its id: no card is shown.
        assert!(checking.remove("r2").is_none());
        let mut state = CodexModeState::new(smart());
        state.withdraw(declined.into_iter().map(|(id, _)| id).chain(dropped.into_iter().map(|(id, _)| id)));
        assert!(state.is_withdrawn("r1") && state.is_withdrawn("r2"));
        assert!(!state.is_withdrawn("r3"));
    }

    #[test]
    fn a_turn_that_ends_with_no_stop_asked_for_applies_nothing() {
        let mut state = CodexModeState::new(smart());
        state.tool_started("c");
        assert_eq!(state.turn_over(), ModeEnd::default());
        assert!(!state.agent_running(), "the turn's calls are forgotten with it");
    }

    #[test]
    fn a_users_stop_after_the_mode_stop_was_sent_sends_no_second_interrupt() {
        let mut state = CodexModeState::new(smart());
        state.request("plan", &json!({"approvalPolicy":"untrusted","sandbox":"read-only"}), &ids(&[]));
        assert!(state.stop_due(&ids(&[])), "the mode's own interrupt");
        assert!(!state.user_stop(), "the turn is already stopping: a second interrupt could only fail");
        // The old policy is gone with the turn all the same.
        assert_eq!(state.turn_over().applied.as_deref(), Some("plan"));
    }

    #[test]
    fn a_users_stop_before_the_safe_point_is_the_only_interrupt() {
        let mut state = CodexModeState::new(bypass());
        state.tool_started("cmd-1");
        state.request("default", &ask(), &ids(&[]));
        assert!(!state.stop_due(&ids(&[])), "the command still runs");
        assert!(state.user_stop(), "the user's Stop interrupts the turn");
        state.tool_finished("cmd-1");
        assert!(!state.stop_due(&ids(&[])), "the mode's stop is not sent after the user's");
        // The caller continues nothing after a user's Stop (`stopped`); the mode is in force for the next message.
        assert_eq!(state.turn_over().applied.as_deref(), Some("default"));
    }

    #[test]
    fn a_users_stop_with_no_mode_change_interrupts_the_turn() {
        let mut state = CodexModeState::new(smart());
        assert!(state.user_stop());
        assert_eq!(state.turn_over(), ModeEnd::default());
    }
}
