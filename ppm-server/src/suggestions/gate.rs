//! Whether a turn that just ended gets a suggestion (TS `suggestion-gate.ts`). Pure, so every rule has a table test.
//!
//! A suggestion is a reply the person is about to type, so it is only offered when the person is at the chat: the turn
//! was theirs (typed on a PPM screen or on Telegram), it ended normally, and nothing else is waiting on them or still
//! running. Turns PPM or another chat started (schedules, watches, the session tools, extensions, a script) get none:
//! that is what keeps automated chats such as a manager's from spending on suggestions nobody reads.
use crate::assistant::telegram::ports::Outcome;

/// Why a turn got no suggestion (`SuggestionSkipReason`), for the log and the tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Disabled,
    NotDone,
    Cancelled,
    StillRunning,
    Card,
    BackgroundWork,
    NotAPerson,
    PlanMode,
    Design,
    Vault,
    Budget,
    Backoff,
    Memory,
    NoContext,
    NoProvider,
    Native,
    Superseded,
    Empty,
    Filtered,
    Error,
}

impl Skip {
    pub fn as_str(self) -> &'static str {
        match self {
            Skip::Disabled => "disabled",
            Skip::NotDone => "not-done",
            Skip::Cancelled => "cancelled",
            Skip::StillRunning => "still-running",
            Skip::Card => "card",
            Skip::BackgroundWork => "background-work",
            Skip::NotAPerson => "not-a-person",
            Skip::PlanMode => "plan-mode",
            Skip::Design => "design",
            Skip::Vault => "vault",
            Skip::Budget => "budget",
            Skip::Backoff => "backoff",
            Skip::Memory => "memory",
            Skip::NoContext => "no-context",
            Skip::NoProvider => "no-provider",
            Skip::Native => "native",
            Skip::Superseded => "superseded",
            Skip::Empty => "empty",
            Skip::Filtered => "filtered",
            Skip::Error => "error",
        }
    }
}

#[derive(Clone, Debug)]
pub struct GateInput<'a> {
    pub enabled: bool,
    pub outcome: Outcome,
    pub cancelled: bool,
    pub turn_still_running: bool,
    pub running: bool,
    pub card: bool,
    pub queued_cards: usize,
    pub background_work: bool,
    /// Who started the turn (`ws`, `telegram`, `watch`, `schedule`, `session`…).
    pub turn_origin: Option<&'a str>,
    /// The message came from a socket but a script wrote it (`traceOrigin`).
    pub machine_sent: bool,
    pub plan_mode: bool,
    pub design: bool,
    pub used_vault: bool,
    pub sensitive: bool,
    pub has_context: bool,
}

/// Origins that are a person typing.
fn person(origin: Option<&str>) -> bool {
    matches!(origin, Some("ws" | "telegram"))
}

pub fn gate(i: &GateInput<'_>) -> Result<(), Skip> {
    if !i.enabled {
        return Err(Skip::Disabled);
    }
    if i.turn_still_running || i.running {
        return Err(Skip::StillRunning);
    }
    if i.cancelled {
        return Err(Skip::Cancelled);
    }
    if i.outcome != Outcome::Done {
        return Err(Skip::NotDone);
    }
    if i.card || i.queued_cards > 0 {
        return Err(Skip::Card);
    }
    if i.background_work {
        return Err(Skip::BackgroundWork);
    }
    if !person(i.turn_origin) || i.machine_sent {
        return Err(Skip::NotAPerson);
    }
    if i.plan_mode {
        return Err(Skip::PlanMode);
    }
    if i.design {
        return Err(Skip::Design);
    }
    if i.used_vault || i.sensitive {
        return Err(Skip::Vault);
    }
    if !i.has_context {
        return Err(Skip::NoContext);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> GateInput<'static> {
        GateInput {
            enabled: true,
            outcome: Outcome::Done,
            cancelled: false,
            turn_still_running: false,
            running: false,
            card: false,
            queued_cards: 0,
            background_work: false,
            turn_origin: Some("ws"),
            machine_sent: false,
            plan_mode: false,
            design: false,
            used_vault: false,
            sensitive: false,
            has_context: true,
        }
    }

    #[test]
    fn a_clean_turn_the_person_typed_gets_one() {
        assert_eq!(gate(&base()), Ok(()));
        assert_eq!(gate(&GateInput { turn_origin: Some("telegram"), ..base() }), Ok(()));
    }

    #[test]
    fn every_rule_has_its_reason() {
        let cases: Vec<(GateInput<'static>, Skip)> = vec![
            (GateInput { enabled: false, ..base() }, Skip::Disabled),
            (GateInput { outcome: Outcome::Stopped, ..base() }, Skip::NotDone),
            (GateInput { outcome: Outcome::Failed, ..base() }, Skip::NotDone),
            (GateInput { cancelled: true, ..base() }, Skip::Cancelled),
            (GateInput { running: true, ..base() }, Skip::StillRunning),
            (GateInput { turn_still_running: true, ..base() }, Skip::StillRunning),
            (GateInput { card: true, ..base() }, Skip::Card),
            (GateInput { queued_cards: 1, ..base() }, Skip::Card),
            (GateInput { background_work: true, ..base() }, Skip::BackgroundWork),
            (GateInput { turn_origin: Some("schedule"), ..base() }, Skip::NotAPerson),
            (GateInput { turn_origin: Some("watch"), ..base() }, Skip::NotAPerson),
            (GateInput { turn_origin: Some("session"), ..base() }, Skip::NotAPerson),
            (GateInput { turn_origin: Some("extension"), ..base() }, Skip::NotAPerson),
            (GateInput { turn_origin: Some("assistant"), ..base() }, Skip::NotAPerson),
            (GateInput { turn_origin: None, ..base() }, Skip::NotAPerson),
            (GateInput { machine_sent: true, ..base() }, Skip::NotAPerson),
            (GateInput { plan_mode: true, ..base() }, Skip::PlanMode),
            (GateInput { design: true, ..base() }, Skip::Design),
            (GateInput { used_vault: true, ..base() }, Skip::Vault),
            (GateInput { sensitive: true, ..base() }, Skip::Vault),
            (GateInput { has_context: false, ..base() }, Skip::NoContext),
        ];
        for (input, reason) in cases {
            assert_eq!(gate(&input), Err(reason), "{input:?}");
        }
    }
}
