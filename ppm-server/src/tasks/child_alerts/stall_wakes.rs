//! Stall wakes (ppm/371): a chat that ended its turn on duty, with nothing that will wake it, is woken by PPM after
//! `ai.stall_wake_minutes` (10 by default) of quiet.
//!
//! - On duty: the chat works on a task of the project that is In progress (`active`), or its turn's last words promise
//!   to go on ("I'll continue when…", "sẽ tiếp tục khi…"). The promise counts only for a chat another chat opened or a
//!   schedule woke, never for a turn the user started by typing (the user is there).
//! - Nothing will wake it: no turn runs, no card waits for the user, nothing is queued, no background task of its CLI
//!   runs, no memory wait, no enabled session schedule (`ChatFacts::waker`). Any of them drops the watch: whatever
//!   comes next starts a turn, and that turn's end is looked at again.
//! - Never after a turn the user stopped, nor after a failed turn (the failed-turn alert is about those).
//! - At most [`MAX_STALL_WAKES`] wakes in a row: a turn that someone else started (the user, a chat, a schedule, a
//!   background task's end) starts the count again. Past the cap the chat's owner (the chat that opened it, else the
//!   project's manager) is told once, and PPM stops until the chat's next real turn.
//!
//! The rules are pure: the runner feeds the lifecycle in and acts on what [`StallWakes::due`] returns.
use super::{
    findings::{cleaned_detail, minutes},
    ordered::Ordered,
};
use regex::Regex;
use std::sync::LazyLock;

/// Wakes in a row before the owner is told instead.
pub(crate) const MAX_STALL_WAKES: u32 = 2;
/// The first words of a stall wake: its own turn does not count as someone else's.
pub(crate) const STALL_WAKE_HEAD: &str = "[PPM] This message was written by PPM, not by a person. Reason: stall check.";
const MAX_TRACKED: usize = 500;
const PROMISE_CHARS: usize = 160;

/// What PPM reads about a chat on its tick, when a watch is due.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ChatFacts {
    pub project_name: String,
    pub project_key: String,
    pub title: Option<String>,
    /// The task it works on that is In progress, as `ppm/371`.
    pub active_task: Option<String>,
    /// The chat that opened it, by the id it goes by now.
    pub parent: Option<String>,
    /// The project's manager chat.
    pub manager: Option<String>,
    /// A PPM Assistant session or a Design chat: never woken.
    pub excluded: bool,
    /// What will wake it, or keeps it busy: `running`, `card`, `queued`, `background`, `followup`, `memory_wait`,
    /// `schedule`.
    pub waker: Option<&'static str>,
}

/// The lines that promise to go on later, in English and Vietnamese.
static PROMISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        \b(i['’]?ll|i\s+will)\s+(continue|carry\s+on|resume|report\s+back|get\s+back|check\s+back|pick\s+(it|this|that)\s+up|follow\s+up|be\s+notified|get\s+notified)\b
        | \b(once|when|after)\s+(it|they|the\s+\w+|this|that|both|all|each)\b[^.\n]{0,60}\b(finish(es|ed)?|done|complete[sd]?|ends?|returns?|arrives?|lands?|pass(es)?)\b
        | \bstill\s+running\b
        | \b(i['’]?m|i\s+am)\s+waiting\s+(for|on)\s+(it|them|the\s+(build|run|tests?|job|e2e|copy|upload|install|mac|gate|results?))\b
        | sẽ\s+tiếp\s+tục | khi\s+(nào\s+)?(chạy\s+)?xong | xong\s+(thì|rồi)\s+(em|tôi|mình) | báo\s+lại\s+khi
        ",
    )
    .expect("promise pattern")
});

/// The sentence of `text` that promises to go on, cut and cleaned; `None` when none does.
pub(crate) fn promise_in(text: &str) -> Option<String> {
    let m = PROMISE.find(text)?;
    let start = text[..m.start()].rfind(['.', '\n', '!', '?']).map_or(0, |i| i + 1);
    let end = text[m.end()..].find(['.', '\n', '!', '?']).map_or(text.len(), |i| m.end() + i + 1);
    Some(cleaned_detail(text[start..end].trim(), PROMISE_CHARS))
}

/// Whether the user started the turn by typing (a PPM tab or Telegram).
fn by_user(origin: Option<&str>) -> bool {
    matches!(origin, Some("ws" | "telegram"))
}

#[derive(Clone, Debug)]
struct Watch {
    ended_at: i64,
    promise: Option<String>,
    origin: Option<String>,
}

/// After its owner was told, a chat is not stall-woken again until the user writes to it or this long has passed: the
/// owner's own nudge must not start another round of wakes, or a chat stuck on something that never ends is woken all
/// night.
pub(crate) const TOLD_HOLD_MS: i64 = 6 * 60 * 60_000;

#[derive(Clone, Debug, Default)]
struct ChatState {
    watch: Option<Watch>,
    streak: u32,
    /// When the owner was told; see [`TOLD_HOLD_MS`].
    told_at: Option<i64>,
    /// The last thing that started a turn was a schedule.
    by_schedule: bool,
}

impl ChatState {
    fn held(&self, now: i64) -> bool {
        self.told_at.is_some_and(|t| now - t < TOLD_HOLD_MS)
    }
}

/// What the runner should do for one chat.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum StallAction {
    /// Send the chat this note (the `n`-th wake in a row).
    Wake { session_id: String, project_name: String, text: String, n: u32, reason: String },
    /// Tell the owner, once: `parent` when the chat that opened it is not the manager, else the manager.
    TellOwner { session_id: String, facts: ChatFacts, reason: String, since: i64 },
}

#[derive(Default)]
pub(crate) struct StallWakes {
    chats: Ordered<ChatState>,
}

impl StallWakes {
    fn state(&mut self, id: &str) -> &mut ChatState {
        if self.chats.get(id).is_none() {
            self.chats.set(id, ChatState::default());
            self.chats.bound(MAX_TRACKED);
        }
        self.chats.get_mut(id).expect("just set")
    }

    /// A turn ended. `stopped`: the user (or anyone) stopped it; `failed`: it ended in an error.
    pub(crate) fn turn_ended(&mut self, id: &str, now: i64, still_running: bool, stopped: bool, failed: bool, final_text: Option<&str>, origin: Option<&str>) {
        if still_running {
            return;
        }
        // A turn the user typed that ends asking the user something waits on the user, as a card would.
        let asks_user = by_user(origin) && final_text.is_some_and(|t| t.trim_end().ends_with('?'));
        let st = self.state(id);
        st.watch = if stopped || failed || asks_user {
            None
        } else {
            Some(Watch { ended_at: now, promise: final_text.and_then(promise_in), origin: origin.map(str::to_owned) })
        };
    }

    /// A turn ended because its account is at its usage cap and no other account could take it (ppm/481). The chat is
    /// held, not failed, so it stays watched: a card says so, but one dismissed or left unread wakes nothing, and the
    /// chat would stand still unseen. After the quiet time PPM wakes it as any chat on duty; that turn moves to an
    /// account under its caps, or is held again.
    pub(crate) fn turn_held(&mut self, id: &str, now: i64, still_running: bool) {
        if still_running {
            return;
        }
        self.state(id).watch = Some(Watch { ended_at: now, promise: None, origin: None });
    }

    /// A message reached the chat. PPM's own stall wake keeps the count; anything else is someone else's turn and
    /// starts it again. Only the user's own message lifts the hold after the owner was told.
    pub(crate) fn message(&mut self, id: &str, text: &str, origin: &str, now: i64) {
        let st = self.state(id);
        st.watch = None;
        if text.starts_with(STALL_WAKE_HEAD) {
            return;
        }
        st.streak = 0;
        if by_user(Some(origin)) || !st.held(now) {
            st.told_at = None;
        }
        st.by_schedule = origin == "schedule";
    }

    /// A background task's end or the memory guard woke the chat: new news, so the count starts again.
    pub(crate) fn woken(&mut self, id: &str) {
        if let Some(st) = self.chats.get_mut(id) {
            st.streak = 0;
        }
    }

    pub(crate) fn migrated(&mut self, old: &str, new: &str) {
        self.chats.rename(old, new);
    }

    /// The chats watched now, for the Assistant's `background_work`: id, since, the promise, the wakes so far.
    pub(crate) fn watched(&self) -> Vec<(String, i64, Option<String>, u32)> {
        self.chats.iter().filter_map(|(id, st)| st.watch.as_ref().map(|w| (id.to_owned(), w.ended_at, w.promise.clone(), st.streak))).collect()
    }

    /// What is due now with `stall_minutes` of quiet (0 = off). `facts` reads a chat; `None` drops it.
    pub(crate) fn due(&mut self, now: i64, stall_minutes: u64, facts: &dyn Fn(&str) -> Option<ChatFacts>) -> Vec<StallAction> {
        if stall_minutes == 0 {
            return Vec::new();
        }
        let quiet_ms = stall_minutes as i64 * 60_000;
        let mut out = Vec::new();
        for id in self.chats.keys() {
            let Some(st) = self.chats.get(&id).cloned() else { continue };
            let Some(watch) = st.watch.clone() else { continue };
            if now - watch.ended_at < quiet_ms {
                continue;
            }
            // Looked at once: whatever happens below, this turn's end is settled.
            if let Some(s) = self.chats.get_mut(&id) {
                s.watch = None;
            }
            let Some(f) = facts(&id) else { continue };
            if f.excluded || f.waker.is_some() || st.held(now) {
                continue;
            }
            // The promise counts for a chat another chat opened or a schedule woke, never for a turn the user typed.
            let promise = watch.promise.clone().filter(|_| !by_user(watch.origin.as_deref()) && (f.parent.is_some() || st.by_schedule));
            if f.active_task.is_none() && promise.is_none() {
                continue;
            }
            let why = duty_words(f.active_task.as_deref(), promise.as_deref());
            if st.streak >= MAX_STALL_WAKES {
                if let Some(s) = self.chats.get_mut(&id) {
                    s.told_at = Some(now);
                    s.streak = 0;
                }
                let reason = format!(
                    "went quiet {} min ago {why}, with nothing that will wake it; PPM woke it {} times and it went quiet again each time, so PPM stopped waking it",
                    minutes(now - watch.ended_at),
                    st.streak
                );
                out.push(StallAction::TellOwner { session_id: id.clone(), facts: f, reason, since: watch.ended_at });
                continue;
            }
            let n = st.streak + 1;
            if let Some(s) = self.chats.get_mut(&id) {
                s.streak = n;
            }
            let text = stall_text(watch.ended_at, &why, n);
            out.push(StallAction::Wake { session_id: id.clone(), project_name: f.project_name.clone(), text, n, reason: format!("stall check {n}/{MAX_STALL_WAKES}: quiet {why}") });
        }
        out
    }
}

/// "while your task ppm/371 is In progress, saying 'I'll continue when it finishes.'"
fn duty_words(task: Option<&str>, promise: Option<&str>) -> String {
    match (task, promise) {
        (Some(t), Some(p)) => format!("while your task {t} is In progress, saying '{p}'"),
        (Some(t), None) => format!("while your task {t} is In progress"),
        (None, Some(p)) => format!("saying '{p}'"),
        (None, None) => String::new(),
    }
}

/// The note a stall wake sends.
pub(crate) fn stall_text(ended_at: i64, why: &str, n: u32) -> String {
    format!(
        "{STALL_WAKE_HEAD} You ended your turn at {} {why}, and nothing PPM can see will wake you: no background task of yours runs, and you have no schedule, memory wait or open card. Check on that work now (its logs, its processes, the Mac). If it still runs, wait for it in the foreground (90 minutes at most) or create a session schedule; if it is done or blocked, report to the chat that gave you the work. This is stall wake {n} of {MAX_STALL_WAKES}.",
        crate::chat::background_wake::clock(ended_at)
    )
}

#[cfg(test)]
#[path = "stall_wakes_tests.rs"]
mod tests;
