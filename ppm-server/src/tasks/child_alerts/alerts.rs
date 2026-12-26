//! Chats of a manager that stopped where nothing will start them again, found from what the chat itself says, and told
//! through the runner (one unattended wake of the manager per project, an Assistant card when it cannot be woken):
//!
//! - `turn_failed`: a turn of the chat ended `failed` (the provider threw, or PPM released its subprocess mid-turn). The
//!   chat sits idle after it, and the manager that handed it work would otherwise only find out by looking. Told at the
//!   next tick. A turn the user stopped, or one cut short by a rate limit or an overloaded provider, is not told.
//! - `memory_wait`: the chat has waited [`MEMORY_WAIT_ALERT_MS`] for free memory. PPM put it there and wakes it, so a
//!   wait that lasts is PPM's to say: what the chat waits to run, how much it asked for and how much is free. Told to
//!   the manager (when the chat is one of its) and, as one news line, to the PPM Assistant, whatever chat waits.
//! - `wake_unanswered`: PPM woke the chat, or a background task it started ended, and no turn has answered
//!   ([`super::wake_debts`]).
//!
//! A manager hears of a chat only when it handed that chat work: it opened the chat (directly or through its children),
//! or the chat works on an open task of the project. A chat the user opened themself is not the manager's to nudge, and
//! the manager's own failures are the manager signals'.
//!
//! Duplicates: a chat's failures form an episode that ends with a turn that ends normally or that someone stopped; an
//! episode is told at most [`MAX_FAILED_ALERTS_PER_EPISODE`] times, each time for a new failure (the first, and one more
//! if the chat fails again after the manager nudged it). A memory wait — or several asked one after another, at most
//! [`MEMORY_WAIT_CHAIN_GAP_MS`] apart — is told once when it reaches [`MEMORY_WAIT_ALERT_MS`], and once more at
//! [`MEMORY_WAIT_REPEAT_MS`] only if the chat asked for a new wait in between. Everything is kept in memory: a restart
//! forgets it, and restart news already names the chats a restart cut off.
//!
//! The lifecycle listener only records; the work happens in [`ChatAlerts::collect`], on the runner's tick.
use super::{
    findings::{cleaned_detail, minutes, Finding, FindingState, FindingTask, MAX_QUOTED_CHARS},
    ordered::Ordered,
    wake_debts::{Wake, WakeDebts},
};
use crate::{
    assistant::{manager_signals::is_transient_stop, telegram::ports::Outcome},
    memory_guard::{config::fmt_gb_number, waits::MemoryWait},
    notifications::chat_notify::describe_turn_stop,
};
use serde_json::Value;

/// How long a memory wait goes untold. The thresholds are proposals, not yet tuned on real data.
pub(crate) const MEMORY_WAIT_ALERT_MS: i64 = 30 * 60_000;
/// When a chain of memory waits is told a second time.
pub(crate) const MEMORY_WAIT_REPEAT_MS: i64 = 2 * MEMORY_WAIT_ALERT_MS;
/// A new memory_wait asked within this long of the previous one carries the same wait on.
pub(crate) const MEMORY_WAIT_CHAIN_GAP_MS: i64 = 10 * 60_000;
/// Failed turns told per chat between two turns that end normally.
pub(crate) const MAX_FAILED_ALERTS_PER_EPISODE: u32 = 2;
const MAX_TRACKED: usize = 500;

/// A chat as the alerts see it; `None` for a PPM Assistant session or an unknown chat.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatTarget {
    pub project_key: String,
    pub project_name: String,
    /// Its manager hears of it: the project has a manager chat, and that manager handed this chat work.
    pub managed: bool,
    /// The open task the chat works on, named in the line.
    pub task: Option<FindingTask>,
    pub chat_title: Option<String>,
}

/// One line for the PPM Assistant about a memory wait. `text` is the line as noticed; the parts after it let the
/// Assistant's news re-measure it when it is delivered (quiet hours and the hourly cap can hold it for an hour).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MemoryWaitNews {
    pub key: String,
    pub session_id: String,
    pub project_name: String,
    pub text: String,
    pub at: i64,
    /// `"Title" (id)` or the bare id: the chat the line is about.
    pub chat: String,
    /// The free memory the chat asked for, as said ("12").
    pub needs_gb: String,
    /// When the wait (the chain of waits) began.
    pub since: i64,
    /// "; its note: '…'" or "".
    pub note: String,
}

/// What the alerts read about chats.
pub(crate) trait AlertDeps {
    fn target(&self, session_id: &str) -> Option<ChatTarget>;
    /// The id a session goes by now (a provider may rename it).
    fn resolve(&self, session_id: &str) -> String;
    /// Whether a turn runs or a card is on screen in the chat now.
    fn busy(&self, session_id: &str) -> bool;
    /// Whether a turn runs in the chat now (a card on screen does not count). Read only after missed lifecycle events.
    fn running(&self, session_id: &str) -> bool {
        self.busy(session_id)
    }
}

/// A turn's end, as the lifecycle's `TurnEnded` carries it.
pub(crate) struct TurnEnd<'a> {
    pub session_id: &'a str,
    pub outcome: &'a Outcome,
    pub error: Option<&'a str>,
    pub cancelled_by: Option<&'a str>,
    pub turn_still_running: bool,
    pub stop: Option<&'a Value>,
}

#[derive(Clone, Default)]
struct FailedEpisode {
    pending: Option<(i64, String)>,
    told: u32,
}

#[derive(Clone)]
struct MemoryChain {
    since: i64,
    chain_start: i64,
    last_seen_at: i64,
    /// The wait the first telling was about: the second needs a new one.
    first_told_since: Option<i64>,
    manager_level: u8,
    assistant_level: u8,
    due_level: u8,
}

/// `(mb / 1024).toFixed(1)`: a tie rounds up, as JavaScript does.
fn gb(mb: i64) -> String {
    if mb < 0 {
        return format!("{:.1}", mb as f64 / 1024.0);
    }
    let tenths = (mb * 20 + 1024) / 2048;
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// "waiting for free memory (memory_wait) for 35 min: needs 12 GB free, 7.5 GB free now; its note: '…'".
pub(crate) fn memory_wait_text(w: &MemoryWait, waited_ms: i64, free_mb: Option<i64>) -> String {
    let free = free_mb.map_or_else(|| "free memory unknown".to_owned(), |mb| format!("{} GB free now", gb(mb)));
    format!("waiting for free memory (memory_wait) for {} min: needs {} GB free, {free}{}", minutes(waited_ms), fmt_gb_number(w.free_gb), note_suffix(w))
}

/// "; its note: '…'" when the chat left a note with its wait, else "".
pub(crate) fn note_suffix(w: &MemoryWait) -> String {
    match w.note.as_deref().map(str::trim) {
        Some(n) if !n.is_empty() => format!("; its note: '{}'", cleaned_detail(w.note.as_deref().unwrap_or(""), MAX_QUOTED_CHARS)),
        _ => String::new(),
    }
}

/// What a wait asks for now: the free memory it needs ("12") and its note suffix, read from the live wait at delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LiveWait {
    pub needs_gb: String,
    pub note: String,
}

/// The Assistant's line about a memory wait, measured when the news is delivered rather than when it was noticed
/// (ppm/404: news held an hour by quiet hours said "7.5 GB free now", and the Assistant told the user the machine was out
/// of memory while 10.8 GB were free). The figure is free commit, the number the gate measures, named as such. Whether
/// the machine itself is short comes from the memory guard's own warning floor (`machine_low`), so a real shortage is
/// still said as one.
pub(crate) fn memory_wait_news_text(n: &MemoryWaitNews, live: &LiveWait, now: i64, free_mb_now: Option<i64>, machine_low: bool) -> String {
    let head = format!(
        "Chat {}: still waiting for free memory (memory_wait) after {} min. It asked for {} GB of free commit before its heavy job: that is the chat's own gate",
        n.chat,
        minutes(now - n.since),
        live.needs_gb
    );
    let state = match free_mb_now {
        None => "; free memory could not be read just now".to_owned(),
        Some(mb) if machine_low => format!("; the machine is low on memory too: {} GB free commit as this news is delivered", gb(mb)),
        Some(mb) => format!("; the machine is not short of memory: {} GB free commit (what the gate measures) as this news is delivered", gb(mb)),
    };
    format!("{head}{state}{}", live.note)
}

#[derive(Default)]
pub(crate) struct ChatAlerts {
    episodes: Ordered<FailedEpisode>,
    chains: Ordered<MemoryChain>,
    wakes: WakeDebts,
}

impl ChatAlerts {
    pub(crate) fn turn_ended<D: AlertDeps + ?Sized>(&mut self, deps: &D, now: i64, p: &TurnEnd<'_>) {
        let id = deps.resolve(p.session_id);
        self.wakes.turn_ended(&id, now, p.turn_still_running, p.cancelled_by.is_some());
        if p.turn_still_running {
            return;
        }
        let ends = *p.outcome == Outcome::Done || p.cancelled_by.is_some();
        if ends {
            self.episodes.remove(&id);
            return;
        }
        if *p.outcome != Outcome::Failed || is_transient_stop(p.stop, p.error) {
            return;
        }
        let mut ep = self.episodes.get(&id).cloned().unwrap_or_default();
        if ep.told >= MAX_FAILED_ALERTS_PER_EPISODE {
            return;
        }
        let why = p.stop.and_then(describe_turn_stop).map_or_else(|| "an error".to_owned(), |(title, _)| title);
        let parts: Vec<&str> = [Some(why.as_str()), p.error].into_iter().flatten().filter(|s| !s.is_empty()).collect();
        ep.pending = Some((now, cleaned_detail(&parts.join(": "), MAX_QUOTED_CHARS)));
        self.episodes.set(&id, ep);
        self.episodes.bound(MAX_TRACKED);
    }

    /// A chat stopped at an account's usage cap with no other account able to take it (ppm/481): told to its manager like
    /// a failed turn, whether or not the lifecycle carried the stop (the end of an internal turn is not on it). The
    /// lifecycle's own report of the same stop replaces this one's words, so the manager hears of it once.
    pub(crate) fn held_by_account<D: AlertDeps + ?Sized>(&mut self, deps: &D, now: i64, session_id: &str, reason: &str) {
        let id = deps.resolve(session_id);
        let mut ep = self.episodes.get(&id).cloned().unwrap_or_default();
        if ep.told >= MAX_FAILED_ALERTS_PER_EPISODE {
            return;
        }
        ep.pending = Some((now, cleaned_detail(&format!("Stopped at an account's usage cap: {reason}"), MAX_QUOTED_CHARS)));
        self.episodes.set(&id, ep);
        self.episodes.bound(MAX_TRACKED);
    }

    /// Someone wrote to the chat: a failure not told yet is theirs to see now, and what follows is new.
    pub(crate) fn user_message<D: AlertDeps + ?Sized>(&mut self, deps: &D, session_id: &str) {
        if self.episodes.is_empty() {
            return;
        }
        if let Some(ep) = self.episodes.get_mut(&deps.resolve(session_id)) {
            ep.pending = None;
        }
    }

    pub(crate) fn woken<D: AlertDeps + ?Sized>(&mut self, deps: &D, now: i64, session_id: &str, wake: &Wake<'_>) {
        self.wakes.woken(&deps.resolve(session_id), now, wake);
    }

    pub(crate) fn card_shown<D: AlertDeps + ?Sized>(&mut self, deps: &D, session_id: &str) {
        self.wakes.card_shown(&deps.resolve(session_id));
    }

    /// The lifecycle listener missed events; see [`WakeDebts::lagged`].
    pub(crate) fn lagged<D: AlertDeps + ?Sized>(&mut self, deps: &D) -> usize {
        self.wakes.lagged(&|id| deps.running(id))
    }

    fn chain_of(&mut self, id: &str, since: i64, now: i64) -> MemoryChain {
        if let Some(old) = self.chains.get_mut(id) {
            if old.since == since {
                old.last_seen_at = now;
                return old.clone();
            }
        }
        let carried = self.chains.get(id).filter(|old| since - old.last_seen_at <= MEMORY_WAIT_CHAIN_GAP_MS).cloned();
        let chain = match carried {
            Some(old) => MemoryChain { since, last_seen_at: now, ..old },
            None => MemoryChain {
                since,
                chain_start: since,
                last_seen_at: now,
                first_told_since: None,
                manager_level: 0,
                assistant_level: 0,
                due_level: 0,
            },
        };
        self.chains.set(id, chain.clone());
        self.chains.bound(MAX_TRACKED);
        chain
    }

    /// What is due now: findings for managers (failed turns, long memory waits and unanswered wakes of their chats) and
    /// news lines for the Assistant. `free_mb` is read only when a memory wait is due.
    pub(crate) fn collect<D: AlertDeps + ?Sized>(
        &mut self,
        deps: &D,
        now: i64,
        waits: &[MemoryWait],
        free_mb: &mut dyn FnMut() -> Option<i64>,
    ) -> (Vec<Finding>, Vec<MemoryWaitNews>) {
        let mut findings = Vec::new();
        let mut news = Vec::new();
        for id in self.episodes.keys() {
            let Some((since, reason)) = self.episodes.get(&id).and_then(|ep| ep.pending.clone()) else { continue };
            match deps.target(&id).filter(|t| t.managed) {
                Some(t) => findings.push(Finding {
                    task: t.task,
                    project_key: t.project_key,
                    session_id: id.clone(),
                    chat_title: t.chat_title,
                    state: FindingState::TurnFailed,
                    reason,
                    since,
                    quoted: vec![],
                }),
                None => {
                    if let Some(ep) = self.episodes.get_mut(&id) {
                        ep.pending = None;
                    }
                }
            }
        }
        for w in self.wakes.due(now, &|id| deps.busy(id)) {
            match deps.target(&w.session_id).filter(|t| t.managed) {
                Some(t) => findings.push(Finding {
                    task: t.task,
                    project_key: t.project_key,
                    session_id: w.session_id,
                    chat_title: t.chat_title,
                    state: FindingState::WakeUnanswered,
                    reason: w.reason,
                    since: w.since,
                    quoted: vec![],
                }),
                None => self.wakes.drop_debt(&w.session_id),
            }
        }
        let mut free: Option<Option<i64>> = None;
        let mut waiting: Vec<String> = Vec::new();
        for w in waits {
            let id = deps.resolve(&w.session_id);
            waiting.push(id.clone());
            let mut chain = self.chain_of(&id, w.since, now);
            let waited = now - chain.chain_start;
            let again = chain.first_told_since.is_some_and(|first| first != chain.since);
            chain.due_level = if waited >= MEMORY_WAIT_REPEAT_MS && again {
                2
            } else if waited >= MEMORY_WAIT_ALERT_MS {
                1
            } else {
                0
            };
            if chain.due_level > chain.manager_level.min(chain.assistant_level) {
                match deps.target(&id) {
                    None => {
                        chain.manager_level = chain.due_level;
                        chain.assistant_level = chain.due_level;
                    }
                    Some(t) => {
                        let free_now = *free.get_or_insert_with(|| free_mb());
                        if chain.first_told_since.is_none() {
                            chain.first_told_since = Some(chain.since);
                        }
                        let text = memory_wait_text(w, waited, free_now);
                        if chain.due_level > chain.assistant_level {
                            let chat = match &t.chat_title {
                                Some(title) => format!("\"{}\" ({id})", cleaned_detail(title, 100)),
                                None => id.clone(),
                            };
                            news.push(MemoryWaitNews {
                                key: format!("memwait:{id}:{}:{}", chain.since, chain.due_level),
                                session_id: id.clone(),
                                project_name: t.project_name.clone(),
                                text: format!("Chat {chat}: {text}"),
                                at: now,
                                chat,
                                needs_gb: fmt_gb_number(w.free_gb),
                                since: chain.chain_start,
                                note: note_suffix(w),
                            });
                            chain.assistant_level = chain.due_level;
                        }
                        if !t.managed {
                            chain.manager_level = chain.due_level;
                        } else if chain.due_level > chain.manager_level {
                            findings.push(Finding {
                                task: t.task,
                                project_key: t.project_key,
                                session_id: id.clone(),
                                chat_title: t.chat_title,
                                state: FindingState::MemoryWait,
                                reason: text,
                                since: chain.chain_start,
                                quoted: vec![],
                            });
                        }
                    }
                }
            }
            self.chains.set(&id, chain);
        }
        self.chains.retain(|id, chain| waiting.iter().any(|w| w == id) || now - chain.last_seen_at <= MEMORY_WAIT_CHAIN_GAP_MS);
        (findings, news)
    }

    /// The manager was told (or a card went out instead): the finding is not told again.
    pub(crate) fn told(&mut self, f: &Finding) {
        match f.state {
            FindingState::TurnFailed => {
                if let Some(ep) = self.episodes.get_mut(&f.session_id) {
                    ep.pending = None;
                    ep.told += 1;
                }
            }
            FindingState::WakeUnanswered => self.wakes.told(&f.session_id),
            FindingState::MemoryWait => {
                if let Some(chain) = self.chains.get_mut(&f.session_id) {
                    chain.manager_level = chain.manager_level.max(chain.due_level);
                }
            }
            // Told once by their own rules (`stall_wakes`, `wait_chains`): a retry needs no bookkeeping here.
            FindingState::Stalled | FindingState::WaitChain => {}
        }
    }

    /// The provider renamed the chat: its failures, memory waits and wakes follow the new id.
    pub(crate) fn migrated(&mut self, old: &str, new: &str) {
        self.wakes.migrated(old, new);
        self.episodes.rename(old, new);
        self.chains.rename(old, new);
    }
}
