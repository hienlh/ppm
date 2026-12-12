//! Chats of a manager that stopped where nothing will start them again (TS `child-chat-alerts.ts`), found from what the
//! chat itself says rather than from a task's transcript, and told through the handed-off work checker (`runner.rs`: one
//! unattended wake of the manager per project, its card fallback):
//!
//! - `turn_failed`: a turn of the chat ended `failed` (the provider threw, or PPM released its subprocess mid-turn). The
//!   chat sits idle after it, and the manager that handed it work would otherwise only find out by looking. Told at the
//!   next tick. A turn the user stopped, or one cut short by a rate limit or an overloaded provider, is not told.
//! - `memory_wait`: the chat has waited [`MEMORY_WAIT_ALERT_MS`] for free memory. PPM put it there and wakes it, so a wait
//!   that lasts is PPM's to say: what the chat waits to run, how much it asked for and how much is free. Told to the
//!   manager (when the chat is one of its) and, as one news line, to the PPM Assistant, whatever chat waits.
//! - `wake_unanswered`: PPM woke the chat, or a background task it started ended, and no turn has answered
//!   (`wake_debts.rs`).
//!
//! A manager hears of a chat only when it handed that chat work: it opened the chat (directly or through its children),
//! or the chat works on an open task of the project. A chat the user opened themself is not the manager's to nudge, and
//! the manager's own failures are `manager_signals.rs`'s.
//!
//! Duplicates: a chat's failures form an episode that ends with a turn that ends normally or that someone stopped; an
//! episode is told at most [`MAX_FAILED_ALERTS_PER_EPISODE`] times, each time for a new failure. Until someone writes to
//! the chat after a failure was told, the checker does not also call it "went idle" ([`ChatAlerts::covers`]); once
//! someone has, a stall of the turn that follows is the checker's again. A memory wait — or several asked one after
//! another, at most [`MEMORY_WAIT_CHAIN_GAP_MS`] apart — is told once when it reaches [`MEMORY_WAIT_ALERT_MS`], and once
//! more at [`MEMORY_WAIT_REPEAT_MS`] only if the chat asked for a new wait in between. Everything is kept in memory: a
//! restart forgets it, and restart news already names the chats a restart cut off.
//!
//! Every id given here is the one the chat goes by now (the runner resolves it). The lifecycle listeners only record; the
//! work happens in [`ChatAlerts::collect`], on the checker's tick, with the chats' targets read from the database first.
use super::findings::{cleaned_detail, Finding, FindingState, FindingTask, MAX_QUOTED_CHARS};
use super::wake_debts::{DueWake, Ordered, TurnEnded, WakeDebts, Woken};
use crate::memory_guard::waits::MemoryWait;
use std::collections::{HashMap, HashSet};

/// How long a memory wait goes untold. The thresholds are proposals, not yet tuned on real data.
pub(crate) const MEMORY_WAIT_ALERT_MS: i64 = 30 * 60_000;
/// When a chain of memory waits is told a second time.
pub(crate) const MEMORY_WAIT_REPEAT_MS: i64 = 2 * MEMORY_WAIT_ALERT_MS;
/// A new memory_wait asked within this long of the previous one carries the same wait on.
pub(crate) const MEMORY_WAIT_CHAIN_GAP_MS: i64 = 10 * 60_000;
/// Failed turns told per chat between two turns that end normally.
pub(crate) const MAX_FAILED_ALERTS_PER_EPISODE: u32 = 2;

/// A chat as the alerts see it; `None` for a PPM Assistant session or an unknown chat.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatTarget {
    pub project_key: String,
    pub project_name: String,
    /// Its manager hears of it: the project has a manager chat, and that manager handed this chat work.
    pub managed: bool,
    /// The open task the chat works on, named in the line; `None` when none.
    pub task: Option<FindingTask>,
    pub chat_title: Option<String>,
}

/// One line for the PPM Assistant about a memory wait.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MemoryWaitNews {
    pub key: String,
    pub session_id: String,
    pub project_name: String,
    pub text: String,
    pub at: i64,
}

#[derive(Clone, Debug, Default)]
struct FailedEpisode {
    pending: Option<(i64, String)>,
    told: u32,
    /// Told, and nobody has written to the chat since: its idleness is that failure's.
    quiet: bool,
}

#[derive(Clone, Debug)]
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

fn minutes(ms: i64) -> i64 {
    ((ms as f64 / 60_000.0 + 0.5).floor() as i64).max(1)
}

/// `(mb / 1024).toFixed(1)`.
fn gb(mb: i64) -> String {
    format!("{:.1}", mb as f64 / 1024.0)
}

/// A number as JavaScript prints it (`12`, `7.5`).
fn js_number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 9.0e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// "waiting for free memory (memory_wait) for 35 min: needs 12 GB free, 7.5 GB free now; its note: '…'".
pub(crate) fn memory_wait_text(w: &MemoryWait, waited_ms: i64, free_mb: Option<i64>) -> String {
    let free = free_mb.map_or_else(|| "free memory unknown".to_owned(), |mb| format!("{} GB free now", gb(mb)));
    let note = w
        .note
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .map(|n| format!("; its note: '{}'", cleaned_detail(n, MAX_QUOTED_CHARS)))
        .unwrap_or_default();
    format!(
        "waiting for free memory (memory_wait) for {} min: needs {} GB free, {free}{note}",
        minutes(waited_ms),
        js_number(w.free_gb)
    )
}

/// What a turn end that failed says, for its line (`describeTurnStop(stop).title`, then the error).
fn failure_reason(p: &TurnEnded) -> String {
    let why = match &p.stop {
        Some(stop) => crate::notifications::chat_notify::describe_turn_stop(stop).map(|(title, _)| title).unwrap_or_else(|| "an error".into()),
        None => "an error".into(),
    };
    let text = [Some(why), p.error.clone()].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(": ");
    cleaned_detail(&text, MAX_QUOTED_CHARS)
}

/// What is due now: findings for managers and news lines for the Assistant.
#[derive(Debug, Default)]
pub(crate) struct Collected {
    pub findings: Vec<Finding>,
    pub news: Vec<MemoryWaitNews>,
}

#[derive(Default)]
pub(crate) struct ChatAlerts {
    episodes: Ordered<FailedEpisode>,
    chains: Ordered<MemoryChain>,
    wakes: WakeDebts,
}

impl ChatAlerts {
    pub(crate) fn turn_ended(&mut self, id: &str, p: &TurnEnded, now: i64) {
        self.wakes.turn_ended(id, p, now);
        if p.turn_still_running {
            return;
        }
        let ends = p.outcome == "done" || p.cancelled_by.is_some();
        if ends {
            self.episodes.remove(id);
            return;
        }
        if p.outcome != "failed" || crate::assistant::manager_signals::is_transient_stop(p.stop.as_ref(), p.error.as_deref()) {
            return;
        }
        let mut ep = self.episodes.get(id).cloned().unwrap_or_default();
        if ep.told >= MAX_FAILED_ALERTS_PER_EPISODE {
            return;
        }
        ep.pending = Some((now, failure_reason(p)));
        self.episodes.set(id, ep);
    }

    /// Someone wrote to the chat: a failure not told yet is theirs to see now, and what follows is new.
    pub(crate) fn user_message(&mut self, id: &str) {
        if let Some(ep) = self.episodes.get_mut(id) {
            ep.pending = None;
            ep.quiet = false;
        }
    }

    pub(crate) fn woken(&mut self, id: &str, p: &Woken, now: i64) {
        self.wakes.woken(id, p, now);
    }

    pub(crate) fn card_shown(&mut self, id: &str) {
        self.wakes.card_shown(id);
    }

    /// The lifecycle listener missed events; see [`WakeDebts::lagged`].
    pub(crate) fn lagged(&mut self, running: &dyn Fn(&str) -> bool) -> usize {
        self.wakes.lagged(running)
    }

    /// The chats whose target `collect` may read: those with a failure to tell, a wake due, or a memory wait.
    pub(crate) fn candidates(&self, waits: &[MemoryWait], now: i64, busy: &dyn Fn(&str) -> bool) -> Vec<String> {
        let mut out: Vec<String> = self.episodes.iter().filter(|(_, ep)| ep.pending.is_some()).map(|(id, _)| id.to_owned()).collect();
        out.extend(self.wakes.due(now, busy).into_iter().map(|d| d.session_id));
        out.extend(waits.iter().map(|w| w.session_id.clone()));
        let mut seen = HashSet::new();
        out.retain(|id| seen.insert(id.clone()));
        out
    }

    fn chain_of(&mut self, w: &MemoryWait, now: i64) -> &mut MemoryChain {
        let id = w.session_id.as_str();
        let old = self.chains.get(id).cloned();
        match old {
            Some(old) if old.since == w.since => {}
            old => {
                let chain = match old {
                    Some(old) if w.since - old.last_seen_at <= MEMORY_WAIT_CHAIN_GAP_MS => MemoryChain { since: w.since, ..old },
                    _ => MemoryChain {
                        since: w.since,
                        chain_start: w.since,
                        last_seen_at: now,
                        first_told_since: None,
                        manager_level: 0,
                        assistant_level: 0,
                        due_level: 0,
                    },
                };
                self.chains.set(id, chain);
            }
        }
        let chain = self.chains.get_mut(id).expect("just set");
        chain.last_seen_at = now;
        chain
    }

    /// What is due now. `waits` carry the ids the chats go by now; `targets` holds what the runner read for
    /// [`ChatAlerts::candidates`]; `free_mb` is read only when a memory wait is due.
    pub(crate) fn collect(
        &mut self,
        waits: &[MemoryWait],
        targets: &HashMap<String, Option<ChatTarget>>,
        free_mb: &mut dyn FnMut() -> Option<i64>,
        now: i64,
        busy: &dyn Fn(&str) -> bool,
    ) -> Collected {
        let target = |id: &str| targets.get(id).cloned().flatten();
        let mut out = Collected::default();
        for (id, ep) in self.episodes.iter_mut() {
            let Some((at, reason)) = ep.pending.clone() else { continue };
            let Some(t) = target(id).filter(|t| t.managed) else {
                ep.pending = None;
                continue;
            };
            out.findings.push(Finding {
                task: t.task,
                project_key: t.project_key,
                session_id: id.to_owned(),
                chat_title: t.chat_title,
                state: FindingState::TurnFailed,
                reason,
                since: at,
                quoted: vec![],
            });
        }
        for DueWake { session_id, since, reason } in self.wakes.due(now, busy) {
            let Some(t) = target(&session_id).filter(|t| t.managed) else {
                self.wakes.drop_debt(&session_id);
                continue;
            };
            out.findings.push(Finding {
                task: t.task,
                project_key: t.project_key,
                session_id,
                chat_title: t.chat_title,
                state: FindingState::WakeUnanswered,
                reason,
                since,
                quoted: vec![],
            });
        }
        let mut free: Option<Option<i64>> = None;
        let mut waiting = HashSet::new();
        for w in waits {
            let id = w.session_id.clone();
            waiting.insert(id.clone());
            let chain = self.chain_of(w, now);
            let waited = now - chain.chain_start;
            let again = chain.first_told_since.is_some_and(|first| chain.since != first);
            chain.due_level = if waited >= MEMORY_WAIT_REPEAT_MS && again {
                2
            } else if waited >= MEMORY_WAIT_ALERT_MS {
                1
            } else {
                0
            };
            if chain.due_level <= chain.manager_level.min(chain.assistant_level) {
                continue;
            }
            let Some(t) = target(&id) else {
                chain.manager_level = chain.due_level;
                chain.assistant_level = chain.due_level;
                continue;
            };
            let free_now = *free.get_or_insert_with(|| free_mb());
            let chain = self.chains.get_mut(&id).expect("chain_of set it");
            if chain.first_told_since.is_none() {
                chain.first_told_since = Some(chain.since);
            }
            let text = memory_wait_text(w, waited, free_now);
            if chain.due_level > chain.assistant_level {
                let chat = t.chat_title.as_deref().map_or_else(|| id.clone(), |title| format!("\"{}\" ({id})", cleaned_detail(title, 100)));
                out.news.push(MemoryWaitNews {
                    key: format!("memwait:{id}:{}:{}", chain.since, chain.due_level),
                    session_id: id.clone(),
                    project_name: t.project_name.clone(),
                    text: format!("Chat {chat}: {text}"),
                    at: now,
                });
                chain.assistant_level = chain.due_level;
            }
            if !t.managed {
                chain.manager_level = chain.due_level;
            } else if chain.due_level > chain.manager_level {
                out.findings.push(Finding {
                    task: t.task,
                    project_key: t.project_key,
                    session_id: id,
                    chat_title: t.chat_title,
                    state: FindingState::MemoryWait,
                    reason: text,
                    since: chain.chain_start,
                    quoted: vec![],
                });
            }
        }
        self.chains.retain(|id, chain| waiting.contains(id) || now - chain.last_seen_at <= MEMORY_WAIT_CHAIN_GAP_MS);
        out
    }

    /// The manager was told (or a card went out instead): the finding is not told again.
    pub(crate) fn told(&mut self, f: &Finding) {
        match f.state {
            FindingState::TurnFailed => {
                if let Some(ep) = self.episodes.get_mut(&f.session_id) {
                    ep.pending = None;
                    ep.told += 1;
                    ep.quiet = true;
                }
            }
            FindingState::WakeUnanswered => self.wakes.told(&f.session_id),
            FindingState::MemoryWait => {
                if let Some(chain) = self.chains.get_mut(&f.session_id) {
                    chain.manager_level = chain.manager_level.max(chain.due_level);
                }
            }
            FindingState::Task(_) => {}
        }
    }

    /// A failure or an unanswered wake of this chat was told and is still why it is idle: its idleness is not news.
    pub(crate) fn covers(&self, id: &str) -> bool {
        self.episodes.get(id).is_some_and(|ep| ep.quiet) || self.wakes.covers(id)
    }

    /// The provider renamed the chat: its failures, memory waits and wakes follow the new id.
    pub(crate) fn migrated(&mut self, old: &str, new: &str) {
        self.wakes.migrated(old, new);
        self.episodes.rename(old, new);
        self.chains.rename(old, new);
    }

    #[cfg(test)]
    pub(crate) fn tracked(&self) -> (usize, usize) {
        (self.episodes.len(), self.chains.len())
    }
}

