//! Full mode for the PPM Assistant (Settings → PPM Assistant → Permissions): in a turn the user started, PPM's own
//! approval cards are answered "approved" by PPM itself, the way a chat in bypass mode runs without asking.
//!
//! What still shows a card whatever the mode (the hard limits):
//!  - a turn PPM started on its own (a watch report, a wake-up, a digest, a task decision) or one whose start PPM did not
//!    see: Full mode applies only to turns the user opened in PPM or on Telegram;
//!  - a tool's own `always_ask` reason (a setting that changes permissions, an install): the tool decides it from its
//!    catalog, this module only honours it;
//!  - more than [`PER_TURN`] actions in one turn or [`PER_HOUR`] in a rolling hour: the next one asks, which stops a
//!    loop running away.
//!
//! The reference's table also names git push, public links, port forwards, database writes, private folders and
//! extension commands; those are the hard limits of tools this build does not have yet, and they join this module
//! with the tools (`hard_limit` is the one place).
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// Actions one turn may run without a card before the next one asks.
pub(crate) const PER_TURN: usize = 10;
/// Actions all Assistant sessions together may run without a card in a rolling hour.
pub(crate) const PER_HOUR: usize = 30;
const HOUR_MS: i64 = 60 * 60_000;

/// How a message arriving during a running turn should be scheduled (`priority` field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessagePriority {
    /// Interrupt or steer immediately (`priority: "now"`, or legacy WS `queued && sendNow`).
    Now,
    /// Steer at the next step when steerable (`priority: "next"`).
    Next,
    /// Wait behind the running turn and open its own turn once it finishes (`priority: "later"`).
    Later,
}

impl MessagePriority {
    /// Explicit priority on the message (`None` for a plain browser WS message that omits `priority` and `sendNow`).
    pub(crate) fn of_message(msg: &Value) -> Option<Self> {
        match msg["priority"].as_str() {
            Some("now") => Some(Self::Now),
            Some("next") => Some(Self::Next),
            Some("later") => Some(Self::Later),
            _ if msg["queued"] == true && msg["sendNow"] == true => Some(Self::Now),
            _ => None,
        }
    }
}

/// Who started a turn, as the server saw its opening message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnOrigin {
    /// Typed in a PPM tab.
    Ws,
    /// Typed in a paired Telegram chat.
    Telegram,
    /// PPM's own message to the chat (a task decision, a spec step).
    PpmUi,
    /// A watch report or wake-up: nobody asked, so nothing in the turn asks anybody.
    Watch,
    /// Another chat's message.
    Session,
    /// An extension or headless REST turn (`_extension`).
    Extension,
}
impl TurnOrigin {
    /// The origin a queued message carries into its turn. Flags are the server's: the socket reader strips
    /// the ones a client could send and adds `_fromUserSocket` itself.
    pub(crate) fn of_message(msg: &Value) -> Self {
        if msg["_fromUserSocket"] == true {
            Self::Ws
        } else if msg["_fromTelegram"] == true {
            Self::Telegram
        } else if msg["_watchTurn"] == true {
            Self::Watch
        } else if msg["_extension"].is_string() {
            Self::Extension
        } else if msg["_systemTurn"] == true || msg["_traceOrigin"].is_string() {
            Self::PpmUi
        } else {
            Self::Session
        }
    }
    /// The user opened this turn.
    pub(crate) fn is_user(self) -> bool {
        matches!(self, Self::Ws | Self::Telegram)
    }
    pub(crate) fn channel(self) -> &'static str {
        match self {
            Self::Ws => "ws",
            Self::Telegram => "telegram",
            Self::Watch => "watch",
            Self::Session => "session",
            Self::PpmUi => "ppm",
            Self::Extension => "extension",
        }
    }
    /// `telegram` when the turn was typed there, else `ppm`: what a settings change records as its origin.
    pub(crate) fn change_origin(self) -> &'static str {
        if self == Self::Telegram {
            "telegram"
        } else {
            "ppm"
        }
    }
    /// Matches TS `chat-turn-origin.ts:49` (`!m.scripted && m.priority !== "later" && m.origin !== "extension"`):
    /// sets `active` when opening from idle or when a non-scripted, non-extension, non-watch message with
    /// priority != `later` joins a running turn (including a `Session` `next` steer, which drops a user turn
    /// from `Ws`/`Telegram` to `Session` so Full mode no longer auto-approves it).
    pub(crate) fn claim_on_arrive(
        active: &mut Option<Self>,
        next: &mut Option<Self>,
        running: bool,
        incoming: Self,
        priority: Option<MessagePriority>,
    ) {
        let joins_running = !matches!(incoming, Self::Extension | Self::Watch) && priority != Some(MessagePriority::Later);
        if !running {
            *active = Some(incoming);
            *next = None;
        } else if joins_running {
            *active = Some(incoming);
        }
    }
    /// Matches TS `noteQueuedTurnOrigin` (+ person overriding queued extension turn): records who will own the
    /// next turn opened from the queue behind a running turn.
    pub(crate) fn note_queued(next: &mut Option<Self>, was_running: bool, incoming: Self) {
        if !was_running {
            return;
        }
        if next.is_none() || (incoming.is_user() && *next == Some(Self::Extension)) {
            *next = Some(incoming);
        }
    }
    /// Matches TS `turnOriginAfterTurn`: promotes the queued message's owner once the running turn ends.
    pub(crate) fn after_turn(active: &mut Option<Self>, next: &mut Option<Self>) {
        *active = next.take();
    }
}

/// Why a call in a watch turn is refused without a card: such a turn carries another chat's words, and a card there —
/// one tap on a phone, at a moment the user did not choose — is the shortest path from injected text to an action.
pub(crate) const UNATTENDED_REFUSAL: &str = "Refused without asking the user: PPM started this turn on its own to report news, so nothing that changes data or needs approval runs in it. Tell the user what you would do and let them ask for it.";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Run,
    Ask(String),
}

/// Why `always_ask` or a hard limit makes this action ask, or None.
fn hard_limit(always_ask: Option<&str>) -> Option<String> {
    always_ask.map(str::to_owned)
}

#[derive(Default)]
struct State {
    per_turn: HashMap<String, usize>,
    recent: Vec<i64>,
}
#[derive(Clone, Default)]
pub(crate) struct FullMode(Arc<Mutex<State>>);

impl FullMode {
    /// Whether PPM may answer this card itself. The caller reads the switch and the turn per call, so a switch turned
    /// off takes effect at the next action. A `Run` is counted against the turn and the hour.
    pub(crate) fn verdict(&self, session: &str, full_mode_on: bool, origin: Option<TurnOrigin>, always_ask: Option<&str>, now_ms: i64) -> Verdict {
        if !full_mode_on {
            return Verdict::Ask("the Assistant is in Ask mode".into());
        }
        if !origin.is_some_and(TurnOrigin::is_user) {
            return Verdict::Ask("Full mode applies only to turns the user started".into());
        }
        if let Some(reason) = hard_limit(always_ask) {
            return Verdict::Ask(reason);
        }
        let mut state = self.0.lock().unwrap();
        state.recent.retain(|t| now_ms - t < HOUR_MS);
        let used = state.per_turn.get(session).copied().unwrap_or(0);
        if used >= PER_TURN {
            return Verdict::Ask(format!("{PER_TURN} actions already ran without a card in this turn"));
        }
        if state.recent.len() >= PER_HOUR {
            return Verdict::Ask(format!("{PER_HOUR} actions already ran without a card in the last hour"));
        }
        state.per_turn.insert(session.to_owned(), used + 1);
        state.recent.push(now_ms);
        Verdict::Run
    }
    /// The session's turn ended: its count starts again.
    pub(crate) fn turn_ended(&self, session: &str) {
        self.0.lock().unwrap().per_turn.remove(session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(f: &FullMode, session: &str, now: i64) -> Verdict {
        f.verdict(session, true, Some(TurnOrigin::Ws), None, now)
    }

    #[test]
    fn full_mode_answers_only_a_user_turn_with_no_hard_limit() {
        let f = FullMode::default();
        assert_eq!(f.verdict("s", false, Some(TurnOrigin::Ws), None, 0), Verdict::Ask("the Assistant is in Ask mode".into()));
        for origin in [None, Some(TurnOrigin::PpmUi), Some(TurnOrigin::Watch), Some(TurnOrigin::Session)] {
            assert_eq!(f.verdict("s", true, origin, None, 0), Verdict::Ask("Full mode applies only to turns the user started".into()), "{origin:?}");
        }
        assert_eq!(f.verdict("s", true, Some(TurnOrigin::Ws), Some("it changes who can reach PPM"), 0), Verdict::Ask("it changes who can reach PPM".into()));
        assert_eq!(f.verdict("s", true, Some(TurnOrigin::Telegram), None, 0), Verdict::Run);
        assert_eq!(f.verdict("s", true, Some(TurnOrigin::Ws), None, 0), Verdict::Run);
    }

    #[test]
    fn the_eleventh_action_of_a_turn_asks_and_a_new_turn_starts_again() {
        let f = FullMode::default();
        for _ in 0..PER_TURN {
            assert_eq!(run(&f, "s", 0), Verdict::Run);
        }
        assert!(matches!(run(&f, "s", 0), Verdict::Ask(reason) if reason.starts_with("10 actions already ran")));
        assert_eq!(run(&f, "other", 0), Verdict::Run, "another session has its own turn");
        f.turn_ended("s");
        assert_eq!(run(&f, "s", 0), Verdict::Run);
    }

    #[test]
    fn the_thirty_first_action_in_an_hour_asks_and_the_hour_rolls() {
        let f = FullMode::default();
        for i in 0..PER_HOUR {
            let session = format!("s{i}");
            assert_eq!(run(&f, &session, i as i64), Verdict::Run);
        }
        assert!(matches!(run(&f, "fresh", 100), Verdict::Ask(reason) if reason.starts_with("30 actions already ran")));
        assert_eq!(run(&f, "fresh", HOUR_MS + 29), Verdict::Run, "the earliest ones are an hour old");
    }

    #[test]
    fn a_card_that_asks_is_not_counted() {
        let f = FullMode::default();
        for _ in 0..50 {
            f.verdict("s", true, Some(TurnOrigin::Ws), Some("always"), 0);
        }
        assert_eq!(run(&f, "s", 0), Verdict::Run);
    }

    #[test]
    fn a_message_says_who_started_its_turn() {
        assert_eq!(TurnOrigin::of_message(&json!({"_fromUserSocket":true})), TurnOrigin::Ws);
        assert_eq!(TurnOrigin::of_message(&json!({"_fromTelegram":true})), TurnOrigin::Telegram);
        assert_eq!(TurnOrigin::of_message(&json!({"_extension":"rest"})), TurnOrigin::Extension);
        assert_eq!(TurnOrigin::of_message(&json!({"_systemTurn":true})), TurnOrigin::PpmUi);
        assert_eq!(TurnOrigin::of_message(&json!({"_traceOrigin":"scheduler"})), TurnOrigin::PpmUi);
        assert!(!TurnOrigin::of_message(&json!({"_traceOrigin":"scheduler"})).is_user());
        assert_eq!(TurnOrigin::of_message(&json!({"_watchTurn":true})), TurnOrigin::Watch);
        assert_eq!(TurnOrigin::of_message(&json!({})), TurnOrigin::Session);
        assert_eq!(TurnOrigin::of_message(&json!({"_systemTurn":true,"_fromUserSocket":true})), TurnOrigin::Ws);
        assert_eq!((TurnOrigin::Ws.change_origin(), TurnOrigin::Telegram.change_origin(), TurnOrigin::PpmUi.change_origin(), TurnOrigin::Extension.change_origin()), ("ppm", "telegram", "ppm", "ppm"));
    }

    #[test]
    fn turn_origin_transitions_respect_later_and_user_takeover() {
        let mut active = None;
        let mut next = None;
        // Watch opens from idle.
        TurnOrigin::claim_on_arrive(&mut active, &mut next, false, TurnOrigin::Watch, None);
        assert_eq!(active, Some(TurnOrigin::Watch));
        // User's `later` message leaves running watch turn untouched and claims next turn.
        TurnOrigin::claim_on_arrive(&mut active, &mut next, true, TurnOrigin::Ws, Some(MessagePriority::Later));
        TurnOrigin::note_queued(&mut next, true, TurnOrigin::Ws);
        assert_eq!(active, Some(TurnOrigin::Watch));
        assert_eq!(next, Some(TurnOrigin::Ws));
        // When watch turn ends, queued Ws message owns the next turn.
        TurnOrigin::after_turn(&mut active, &mut next);
        assert_eq!(active, Some(TurnOrigin::Ws));
        assert_eq!(next, None);
        // Session `later` digest ask behind running user turn keeps user origin active.
        TurnOrigin::claim_on_arrive(&mut active, &mut next, true, TurnOrigin::Session, Some(MessagePriority::Later));
        TurnOrigin::note_queued(&mut next, true, TurnOrigin::Session);
        assert_eq!(active, Some(TurnOrigin::Ws));
        assert_eq!(next, Some(TurnOrigin::Session));
        // User typing `next` into a running Watch/Extension turn takes ownership immediately.
        active = Some(TurnOrigin::Extension);
        next = None;
        TurnOrigin::claim_on_arrive(&mut active, &mut next, true, TurnOrigin::Telegram, Some(MessagePriority::Next));
        assert_eq!(active, Some(TurnOrigin::Telegram));
        // Person queued behind an extension overrides queued extension ownership.
        next = None;
        TurnOrigin::note_queued(&mut next, true, TurnOrigin::Extension);
        assert_eq!(next, Some(TurnOrigin::Extension));
        TurnOrigin::note_queued(&mut next, true, TurnOrigin::Ws);
        assert_eq!(next, Some(TurnOrigin::Ws));
        // Non-scripted Session priority `next` joining a running Ws turn takes active ownership (TS chat-turn-origin.ts:49),
        // dropping the running turn out of Full mode's user-started scope while preserving any subsequent queued owner.
        active = Some(TurnOrigin::Ws);
        next = Some(TurnOrigin::Ws);
        TurnOrigin::claim_on_arrive(&mut active, &mut next, true, TurnOrigin::Session, Some(MessagePriority::Next));
        assert_eq!(active, Some(TurnOrigin::Session));
        assert_eq!(next, Some(TurnOrigin::Ws));
        let full = FullMode::default();
        assert_eq!(
            full.verdict("s-steer", true, active, None, 1_000),
            Verdict::Ask("Full mode applies only to turns the user started".into())
        );
        // After the steered turn finishes, the queued Ws message regains ownership of the subsequent turn.
        TurnOrigin::after_turn(&mut active, &mut next);
        assert_eq!(active, Some(TurnOrigin::Ws));
        assert_eq!(next, None);
        // Extension priority `next` never takes over a running Ws turn.
        TurnOrigin::claim_on_arrive(&mut active, &mut next, true, TurnOrigin::Extension, Some(MessagePriority::Next));
        assert_eq!(active, Some(TurnOrigin::Ws));
    }

    #[test]
    fn message_priority_parsing_handles_explicit_and_legacy_send_now() {
        assert_eq!(MessagePriority::of_message(&json!({"priority":"now"})), Some(MessagePriority::Now));
        assert_eq!(MessagePriority::of_message(&json!({"priority":"next"})), Some(MessagePriority::Next));
        assert_eq!(MessagePriority::of_message(&json!({"priority":"later"})), Some(MessagePriority::Later));
        assert_eq!(MessagePriority::of_message(&json!({"queued":true,"sendNow":true})), Some(MessagePriority::Now));
        assert_eq!(MessagePriority::of_message(&json!({"queued":true,"sendNow":false})), None);
        assert_eq!(MessagePriority::of_message(&json!({})), None);
    }
}
