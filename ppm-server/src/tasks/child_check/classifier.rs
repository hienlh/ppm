//! The handed-off work checker's decisions (TS `child-check-classifier.ts`), kept pure so a fake clock can replay them:
//! which of the four states a child chat is in, whether that state is worth telling the manager about now, and when the
//! task next needs looking at.
//!
//! - `waiting_card`: a card is on screen in the child — the user, not the manager, is needed.
//! - `running`: a turn runs and something new was written within the last interval.
//! - `stalled`: a turn runs and nothing new was written for a whole interval.
//! - `finished_no_report`: no turn runs, the last one ended at least five minutes ago, and the task has no result; or the
//!   chat never started (one interval after the hand-off), or it was deleted.
//! - `waiting_memory`: no turn runs and the chat waits for free memory (`memory_wait`). PPM put it there and wakes it, so
//!   it is not "went idle"; a wait that lasts is told by the chat alerts (`chat_alerts.rs`) instead. Never stored: the
//!   column holds the four states the UI shows, so it is kept as `running` ([`State::stored`]) and the task is looked at
//!   every tick.
//!
//! Alerts back off: one when a state starts, one more after three intervals if nothing changed, then silence until the
//! state changes or progress resumes; never more than four per hand-off.

pub(crate) const FINISHED_GRACE_MS: i64 = 5 * 60_000;
/// The reason of a chat that worked after the hand-off and has been idle since.
pub(crate) const WENT_IDLE: &str = "went idle";
pub(crate) const MAX_ALERTS_PER_HANDOFF: i64 = 4;
const REPEAT_AFTER_INTERVALS: i64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    WaitingCard,
    Running,
    Stalled,
    FinishedNoReport,
    /// Only ever decided, never stored (see [`State::stored`]).
    WaitingMemory,
}

impl State {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            State::WaitingCard => "waiting_card",
            State::Running => "running",
            State::Stalled => "stalled",
            State::FinishedNoReport => "finished_no_report",
            State::WaitingMemory => "waiting_memory",
        }
    }
    /// The state a verdict is stored as (`task_child_checks.state` takes the four the UI shows).
    pub(crate) fn stored(self) -> State {
        if self == State::WaitingMemory { State::Running } else { self }
    }
    /// A state as `task_child_checks.state` holds it; an unknown one reads as `running`, the state that tells nobody.
    pub(crate) fn parse(s: &str) -> State {
        match s {
            "waiting_card" => State::WaitingCard,
            "stalled" => State::Stalled,
            "finished_no_report" => State::FinishedNoReport,
            _ => State::Running,
        }
    }
    pub(crate) fn is_alert(self) -> bool {
        matches!(self, State::Stalled | State::FinishedNoReport)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Observation {
    /// PPM still has a record of the chat.
    pub exists: bool,
    pub card: bool,
    pub running: bool,
    /// The chat waits for free memory (`memory_wait`).
    pub memory_wait: bool,
    /// The last progress seen (a new line), `None` when none since the hand-off.
    pub last_progress_at: Option<i64>,
    /// The chat's last write to its transcript, `None` when it has none.
    pub last_activity_at: Option<i64>,
    pub handed_off_at: i64,
    pub now: i64,
    pub interval_ms: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Verdict {
    pub state: State,
    /// When this state's episode began: alerts back off from here.
    pub since: i64,
    /// For the manager: why, in a few words.
    pub reason: &'static str,
}

pub(crate) fn classify(o: &Observation) -> Verdict {
    let progress_since = o.last_progress_at.unwrap_or(o.handed_off_at);
    let v = |state, since, reason| Verdict { state, since, reason };
    if !o.exists {
        return v(State::FinishedNoReport, progress_since, "session no longer exists");
    }
    if o.card {
        return v(State::WaitingCard, o.now, "a card is waiting on screen");
    }
    if o.running {
        return if o.now - progress_since >= o.interval_ms {
            v(State::Stalled, progress_since, "no new output")
        } else {
            v(State::Running, progress_since, "working")
        };
    }
    if o.memory_wait {
        return v(State::WaitingMemory, o.now, "waiting for free memory");
    }
    if let Some(last) = o.last_activity_at.filter(|at| *at >= o.handed_off_at) {
        return if o.now - last >= FINISHED_GRACE_MS {
            v(State::FinishedNoReport, progress_since, WENT_IDLE)
        } else {
            v(State::Running, progress_since, "just finished a turn")
        };
    }
    if o.now - o.handed_off_at >= o.interval_ms {
        v(State::FinishedNoReport, o.handed_off_at, "never started on the task")
    } else {
        v(State::Running, o.handed_off_at, "not started yet")
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AlertMemory {
    pub alerts: i64,
    pub last_alert_at: Option<i64>,
    pub last_alert_state: Option<State>,
}

/// Whether `verdict` should be told to the manager now, given what was told before.
pub(crate) fn should_alert(verdict: &Verdict, memory: &AlertMemory, now: i64, interval_ms: i64) -> bool {
    if !verdict.state.is_alert() || memory.alerts >= MAX_ALERTS_PER_HANDOFF {
        return false;
    }
    // A new episode: a state not alerted yet, or one that began after the last alert (progress resumed and stopped again).
    let Some(last) = memory.last_alert_at.filter(|at| memory.last_alert_state == Some(verdict.state) && *at >= verdict.since) else {
        return true;
    };
    let repeat_at = verdict.since + REPEAT_AFTER_INTERVALS * interval_ms;
    last < repeat_at && now >= repeat_at
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CheckMemory {
    pub state: State,
    pub checked_at: i64,
    pub last_progress_at: Option<i64>,
    pub alert: AlertMemory,
}

/// Whether the task needs a check now: a whole interval since the last one, or a decision falls due sooner (a running
/// child reaching an interval without progress; the repeat alert of a state).
pub(crate) fn check_due(memory: Option<&CheckMemory>, handed_off_at: i64, now: i64, interval_ms: i64) -> bool {
    let Some(m) = memory else { return now - handed_off_at >= interval_ms };
    if now - m.checked_at >= interval_ms {
        return true;
    }
    let since = m.last_progress_at.unwrap_or(handed_off_at);
    if m.state == State::Running {
        return now - since >= interval_ms;
    }
    if m.state.is_alert() && m.alert.last_alert_state == Some(m.state) && m.alert.alerts < MAX_ALERTS_PER_HANDOFF {
        let repeat_at = since + REPEAT_AFTER_INTERVALS * interval_ms;
        return m.alert.last_alert_at.is_some_and(|at| at < repeat_at) && now >= repeat_at;
    }
    false
}

#[cfg(test)]
#[path = "classifier_tests.rs"]
mod tests;
