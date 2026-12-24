//! Wakes no turn answers. When PPM wakes a chat (the memory guard's "Memory is back") or a background task the chat
//! started ends (its notification goes to the CLI), a turn should follow. One that never comes leaves the chat silent
//! for good: a chat that got both once stood still for nineteen hours. A wake opens a debt; the end of a turn that
//! started after it, or a card the chat shows, pays it. A debt still open [`WAKE_ANSWER_MS`] later, with no turn
//! running, becomes a `wake_unanswered` finding (the alerts decide who hears of it).
//!
//! - A wake queued behind a running turn is not answered by that turn's end (unless that turn had already ended by the
//!   time the wake was announced), and its 5 minutes start when that turn ends. One inserted into a running turn is
//!   answered by its end.
//! - A turn running at the deadline extends it: that turn's end settles the debt either way (a failed end is told as
//!   the failure).
//! - A background task that ends inside a running turn is counted as answered by that turn's end, though the CLI may
//!   answer its notification in a turn of its own afterwards. When PPM has to close that CLI first, the chat itself is
//!   told what ended (`chat::background_wake`, ppm/371), and that wake opens a debt of its own if it goes unanswered.
//! - The end of a background task within [`STOP_GRACE_MS`] of the user stopping the chat is not a wake: the stop is
//!   what ended it, and nothing is owed.
//! - Once told, further wakes of the chat are not told again until a turn ends.
//!
//! Every id given here is already resolved to the one the chat goes by now.
use super::{
    findings::{cleaned_detail, minutes, MAX_QUOTED_CHARS},
    ordered::Ordered,
};
use crate::assistant::telegram::ports::WokenBy;

/// How long a wake may go unanswered. A proposal, not yet tuned on real data.
pub(crate) const WAKE_ANSWER_MS: i64 = 5 * 60_000;
/// A background task that ends this soon after the user stopped the chat was ended by the stop.
pub(crate) const STOP_GRACE_MS: i64 = 60_000;
const MAX_TRACKED: usize = 500;

#[derive(Clone, Debug)]
struct Debt {
    kind: WokenBy,
    detail: String,
    at: i64,
    skip: u32,
    told: bool,
}

/// A debt due now: the chat and what to say about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DueWake {
    pub session_id: String,
    pub since: i64,
    pub reason: String,
}

/// A wake as the lifecycle tells it.
pub(crate) struct Wake<'a> {
    pub kind: WokenBy,
    pub detail: &'a str,
    /// The news waits behind a running turn.
    pub queued: bool,
    /// When the message was handed to the chat.
    pub sent_at: Option<i64>,
}

#[derive(Default)]
pub(crate) struct WakeDebts {
    debts: Ordered<Debt>,
    stopped_at: Ordered<i64>,
    /// When each chat's last turn ended: tells a queued wake whether its turn ended meanwhile.
    ended_at: Ordered<i64>,
}

fn note<V>(map: &mut Ordered<V>, id: &str, value: V) {
    map.note(id, value);
    map.bound(MAX_TRACKED);
}

impl WakeDebts {
    pub(crate) fn woken(&mut self, id: &str, now: i64, w: &Wake<'_>) {
        if w.kind == WokenBy::Background && self.stopped_at.get(id).is_some_and(|stop| now - stop < STOP_GRACE_MS) {
            return;
        }
        let old = self.debts.get(id).cloned();
        if old.as_ref().is_some_and(|d| d.told) {
            return;
        }
        // The turn it queued behind may have ended while the message was being handed over.
        let ended_meanwhile = w.sent_at.is_some_and(|sent| self.ended_at.get(id).is_some_and(|end| *end >= sent));
        let behind = w.queued && !ended_meanwhile;
        // An untold debt keeps its first wake's time: the chat has owed an answer since then.
        let debt = Debt {
            kind: w.kind,
            detail: cleaned_detail(w.detail, MAX_QUOTED_CHARS),
            at: old.as_ref().map_or(now, |d| d.at),
            skip: if behind { 1 } else { old.as_ref().map_or(0, |d| d.skip) },
            told: false,
        };
        note(&mut self.debts, id, debt);
    }

    pub(crate) fn turn_ended(&mut self, id: &str, now: i64, still_running: bool, cancelled: bool) {
        if still_running {
            return;
        }
        note(&mut self.ended_at, id, now);
        if cancelled {
            note(&mut self.stopped_at, id, now);
            self.debts.remove(id);
            return;
        }
        let Some(debt) = self.debts.get_mut(id) else { return };
        // The turn it waited behind is over: the wake's own turn starts now, and its time with it.
        if debt.skip > 0 {
            debt.skip -= 1;
            debt.at = now;
        } else {
            self.debts.remove(id);
        }
    }

    /// The provider renamed the chat: what is kept about it follows the new id.
    pub(crate) fn migrated(&mut self, old: &str, new: &str) {
        self.debts.rename(old, new);
        self.stopped_at.rename(old, new);
        self.ended_at.rename(old, new);
    }

    /// A card on screen is an answer: the chat is waiting on someone who can see it.
    pub(crate) fn card_shown(&mut self, id: &str) {
        self.debts.remove(id);
    }

    /// Debts past their deadline, untold, with no turn running.
    pub(crate) fn due(&self, now: i64, busy: &dyn Fn(&str) -> bool) -> Vec<DueWake> {
        let mut out = Vec::new();
        for (id, d) in self.debts.iter() {
            if d.told || now - d.at < WAKE_ANSWER_MS || busy(id) {
                continue;
            }
            let ago = format!("{} min ago", minutes(now - d.at));
            let what = match d.kind {
                WokenBy::Memory => format!("PPM woke it {ago} ({})", d.detail),
                WokenBy::Background => format!("{} {ago}", d.detail),
            };
            out.push(DueWake { session_id: id.to_owned(), since: d.at, reason: format!("{what} and no turn has answered; it may be stuck") });
        }
        out
    }

    /// The lifecycle listener missed events (`RecvError::Lagged`): any of them may have been the turn end that paid a
    /// debt. An untold debt of a chat with no turn running is dropped, since telling it could be a false alarm; one of
    /// a running chat is kept, and that turn's end pays it whatever it queued behind. Told debts stay as they are.
    /// Returns how many were dropped.
    pub(crate) fn lagged(&mut self, running: &dyn Fn(&str) -> bool) -> usize {
        let before = self.debts.keys().len();
        let mut keep = Vec::new();
        for (id, d) in self.debts.iter() {
            if !d.told && running(id) {
                keep.push(id.to_owned());
            }
        }
        for id in &keep {
            if let Some(d) = self.debts.get_mut(id) {
                d.skip = 0;
            }
        }
        self.debts.retain(|id, d| d.told || keep.iter().any(|k| k == id));
        before - self.debts.keys().len()
    }

    /// Forgets a debt nobody should hear of.
    pub(crate) fn drop_debt(&mut self, id: &str) {
        self.debts.remove(id);
    }

    pub(crate) fn told(&mut self, id: &str) {
        if let Some(d) = self.debts.get_mut(id) {
            d.told = true;
        }
    }
}
