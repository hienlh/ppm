//! Whether a turn that just ended gets a suggestion (TS `suggestion-gate.ts`). Pure, so every rule has a table test.
//!
//! A suggestion is a reply the person is about to type, so it is only offered when the person is at the chat: the turn
//! was theirs (typed on a PPM screen or on Telegram), it ended normally, and nothing else is waiting on them or still
//! running. Turns PPM or another chat started (schedules, watches, the session tools, extensions, a script) get none —
//! that is what keeps automated chats such as a manager's from spending on suggestions nobody reads.
use super::Skip;
use crate::assistant::telegram::ports::Outcome;

#[derive(Clone, Debug)]
pub(crate) struct GateInput {
    pub enabled: bool,
    pub outcome: Outcome,
    pub cancelled: bool,
    pub turn_still_running: bool,
    pub running: bool,
    pub card: bool,
    pub queued_cards: usize,
    pub background_work: bool,
    pub turn_origin: Option<String>,
    /// The message came from a socket but a script wrote it (`traceOrigin`).
    pub machine_sent: bool,
    pub plan_mode: bool,
    pub design: bool,
    pub used_vault: bool,
    pub sensitive: bool,
    pub has_context: bool,
}

/// Origins that are a person typing.
const PERSON_ORIGINS: [&str; 2] = ["ws", "telegram"];

pub(crate) fn gate(i: &GateInput) -> Result<(), Skip> {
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
    if !i.turn_origin.as_deref().is_some_and(|o| PERSON_ORIGINS.contains(&o)) || i.machine_sent {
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
