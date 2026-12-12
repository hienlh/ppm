//! Wakes no turn answers (TS `child-wake-debts.ts`). When PPM wakes a chat (the memory guard's "Memory is back") or a
//! background task the chat started ends (its notification goes to the CLI), a turn should follow. One that never comes
//! leaves the chat silent for good: on 09/12/2026 chat 97762c36 got both and stood still for nineteen hours. A wake opens
//! a debt; the end of a turn that started after it, or a card the chat shows, pays it. A debt still open
//! [`WAKE_ANSWER_MS`] later, with no turn running, becomes a `wake_unanswered` finding (`chat_alerts.rs` decides who
//! hears of it).
//!
//! - A wake queued behind a running turn is not answered by that turn's end (unless that turn had already ended by the
//!   time the wake was announced), and its 5 minutes start when that turn ends. One inserted into a running turn is
//!   answered by its end.
//! - A turn running at the deadline extends it: that turn's end settles the debt either way (a failed end is told as the
//!   failure).
//! - Not caught: a background task that ends inside a running turn is counted as answered by that turn's end, though the
//!   CLI may answer its notification in a turn of its own afterwards.
//! - The end of a background task within [`STOP_GRACE_MS`] of the user stopping the chat is not a wake: the stop is what
//!   ended it, and nothing is owed.
//! - Once told, further wakes of the chat are not told again until a turn ends.
use super::findings::{cleaned_detail, MAX_QUOTED_CHARS};

/// How long a wake may go unanswered. A proposal, not yet tuned on real data.
pub(crate) const WAKE_ANSWER_MS: i64 = 5 * 60_000;
/// A background task that ends this soon after the user stopped the chat was ended by the stop.
pub(crate) const STOP_GRACE_MS: i64 = 60_000;
const MAX_TRACKED: usize = 500;

/// A map kept in insertion order, as the reference's `Map` is; [`Ordered::note`] moves a key to the end, and the oldest
/// keys go first once it holds more than [`MAX_TRACKED`].
#[derive(Debug)]
pub(crate) struct Ordered<V>(Vec<(String, V)>);

impl<V> Default for Ordered<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> Ordered<V> {
    pub(crate) fn get(&self, id: &str) -> Option<&V> {
        self.0.iter().find(|(k, _)| k == id).map(|(_, v)| v)
    }
    pub(crate) fn get_mut(&mut self, id: &str) -> Option<&mut V> {
        self.0.iter_mut().find(|(k, _)| k == id).map(|(_, v)| v)
    }
    pub(crate) fn remove(&mut self, id: &str) -> Option<V> {
        let i = self.0.iter().position(|(k, _)| k == id)?;
        Some(self.0.remove(i).1)
    }
    /// `map.set`: a key already there keeps its place.
    pub(crate) fn set(&mut self, id: &str, value: V) {
        match self.get_mut(id) {
            Some(v) => *v = value,
            None => self.0.push((id.to_owned(), value)),
        }
        self.bound();
    }
    /// `map.delete(id); map.set(id, value)`: the key moves to the end.
    pub(crate) fn note(&mut self, id: &str, value: V) {
        self.remove(id);
        self.0.push((id.to_owned(), value));
        self.bound();
    }
    fn bound(&mut self) {
        while self.0.len() > MAX_TRACKED {
            self.0.remove(0);
        }
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (&str, &mut V)> {
        self.0.iter_mut().map(|(k, v)| (k.as_str(), v))
    }
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&str, &mut V) -> bool) {
        self.0.retain_mut(|(k, v)| keep(k, v));
    }
    /// The provider renamed a chat: what is kept about it follows the new id (`map.delete(old); map.set(new, v)`).
    pub(crate) fn rename(&mut self, old: &str, new: &str) {
        if let Some(v) = self.remove(old) {
            self.set(new, v);
        }
    }
}

pub(crate) use crate::assistant::telegram::ports::WokenKind;

/// The lifecycle's `woken`: the chat was handed news it should answer with a turn, with nobody at it.
#[derive(Clone, Debug)]
pub(crate) struct Woken {
    pub session_id: String,
    pub kind: WokenKind,
    pub detail: String,
    /// The news waits behind a running turn, so that turn's end does not answer it.
    pub queued: bool,
    /// When the message was handed to the chat; a turn that ended after it, before this event, was the one it queued
    /// behind.
    pub sent_at: Option<i64>,
}

/// The parts of the lifecycle's `turn_ended` the chat alerts read.
#[derive(Clone, Debug)]
pub(crate) struct TurnEnded {
    pub session_id: String,
    pub turn_still_running: bool,
    pub cancelled_by: Option<String>,
    /// `done`, `stopped` or `failed`.
    pub outcome: &'static str,
    pub error: Option<String>,
    pub stop: Option<serde_json::Value>,
}

#[derive(Clone, Debug)]
struct Debt {
    kind: WokenKind,
    detail: String,
    at: i64,
    skip: u32,
    told: bool,
}

/// A debt due now: the chat and what to say about it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DueWake {
    pub session_id: String,
    pub since: i64,
    pub reason: String,
}

fn minutes(ms: i64) -> i64 {
    ((ms as f64 / 60_000.0 + 0.5).floor() as i64).max(1)
}

#[derive(Default)]
pub(crate) struct WakeDebts {
    debts: Ordered<Debt>,
    stopped_at: Ordered<i64>,
    /// When each chat's last turn ended: tells a `queued` wake whether its turn ended meanwhile.
    ended_at: Ordered<i64>,
}

impl WakeDebts {
    /// `id` is the chat's id as it goes by now.
    pub(crate) fn woken(&mut self, id: &str, p: &Woken, now: i64) {
        if p.kind == WokenKind::Background && self.stopped_at.get(id).is_some_and(|stop| now - stop < STOP_GRACE_MS) {
            return;
        }
        let old = self.debts.get(id).cloned();
        if old.as_ref().is_some_and(|d| d.told) {
            return;
        }
        // The turn it queued behind may have ended while the message was being handed over.
        let behind = p.queued && !p.sent_at.is_some_and(|sent| self.ended_at.get(id).is_some_and(|ended| *ended >= sent));
        // An untold debt keeps its first wake's time: the chat has owed an answer since then.
        let debt = Debt {
            kind: p.kind,
            detail: cleaned_detail(&p.detail, MAX_QUOTED_CHARS),
            at: old.as_ref().map_or(now, |d| d.at),
            skip: if behind { 1 } else { old.as_ref().map_or(0, |d| d.skip) },
            told: false,
        };
        self.debts.note(id, debt);
    }

    pub(crate) fn turn_ended(&mut self, id: &str, p: &TurnEnded, now: i64) {
        if p.turn_still_running {
            return;
        }
        self.ended_at.note(id, now);
        if p.cancelled_by.is_some() {
            self.stopped_at.note(id, now);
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
        if !self.debts.is_empty() {
            self.debts.remove(id);
        }
    }

    /// Debts past their deadline, untold, with no turn running.
    pub(crate) fn due(&self, now: i64, busy: &dyn Fn(&str) -> bool) -> Vec<DueWake> {
        let mut out = vec![];
        for (id, d) in self.debts.iter() {
            if d.told || now - d.at < WAKE_ANSWER_MS || busy(id) {
                continue;
            }
            let ago = format!("{} min ago", minutes(now - d.at));
            let what = match d.kind {
                WokenKind::Memory => format!("PPM woke it {ago} ({})", d.detail),
                WokenKind::Background => format!("{} {ago}", d.detail),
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
        let before = self.debts.len();
        self.debts.retain(|id, d| {
            if d.told {
                return true;
            }
            if running(id) {
                d.skip = 0;
                return true;
            }
            false
        });
        before - self.debts.len()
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

    /// Told, and no turn has ended since: the checker's "went idle" would be the same stop.
    pub(crate) fn covers(&self, id: &str) -> bool {
        self.debts.get(id).is_some_and(|d| d.told)
    }
}
