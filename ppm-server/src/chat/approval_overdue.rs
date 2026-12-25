//! One timer per card on a chat's screen (TS `src/server/ws/chat-approval-overdue.ts`): a card still there after
//! `delay_ms` is overdue, and `fire` is told (round 0); with `repeats_ms`, it is told again at each of those times after
//! it was shown (rounds 1, 2…). A card that leaves (answered, given up, the turn ended) cancels its timer. The clock is
//! passed in, so the timing is testable with a fake one.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// When a card still unanswered is told again, counted from when it was shown: after the first mark at
/// `APPROVAL_OVERDUE_MS` (silent on the phone, unless the card is urgent or nobody is at its chat), once at 20 minutes,
/// which rings. Until 25/12/2026 the 3-minute mark rang too and an hour rang again: the user found two or three
/// reminders per card too many (ppm/343). The 3-minute ring was what failed on 03/12/2026 (a card waited an hour after
/// it), so the one ring left is the later one.
pub(crate) const APPROVAL_OVERDUE_REPEATS_MS: [u64; 1] = [20 * 60_000];

pub(crate) type TimerFn = Box<dyn FnOnce() + Send>;

/// Time as the timers see it.
pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> i64;
    fn set_timer(&self, f: TimerFn, ms: u64) -> u64;
    fn clear_timer(&self, handle: u64);
}

pub(crate) struct Deps {
    /// Read at each arm, so a test can shorten it for the cards shown after.
    pub delay_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// Later reminders, as times after the card was shown; empty for none.
    pub repeats_ms: Arc<dyn Fn() -> Vec<u64> + Send + Sync>,
    pub clock: Arc<dyn Clock>,
    /// `(session, request, shown_at, round)`.
    pub fire: Arc<dyn Fn(&str, &str, i64, u32) + Send + Sync>,
}

struct Shared {
    deps: Deps,
    /// The timer of each card on a screen, by (session, request): (timer handle, its generation). Keyed by the chat too,
    /// because ppm-rs keeps the provider's own request id (TS mints a UUID per card): two Claude chats waiting at once can
    /// show cards under the same id, and keyed by the id alone the second one was never timed (ppm/173).
    timers: Mutex<HashMap<Key, (u64, u64)>>,
    next_gen: std::sync::atomic::AtomicU64,
}

#[derive(Clone)]
pub(crate) struct OverdueTimers(Arc<Shared>);

type Key = (String, String);

fn key(session_id: &str, request_id: &str) -> Key {
    (session_id.to_owned(), request_id.to_owned())
}

impl OverdueTimers {
    pub(crate) fn new(deps: Deps) -> Self {
        Self(Arc::new(Shared { deps, timers: Mutex::default(), next_gen: Default::default() }))
    }

    /// The card `request_id` is now on `session_id`'s screen. Arming it again keeps the first timer. The check and the
    /// timer are one step under the lock, so two arms racing set one timer.
    pub(crate) fn arm(&self, session_id: &str, request_id: &str) {
        let mut timers = self.0.timers.lock().unwrap();
        if timers.contains_key(&key(session_id, request_id)) {
            return;
        }
        let shown_at = self.0.deps.clock.now();
        let first = (self.0.deps.delay_ms)();
        let mut at = vec![first];
        at.extend((self.0.deps.repeats_ms)().into_iter().filter(|&ms| ms > first));
        let card = Arc::new(Card { session: session_id.to_owned(), request: request_id.to_owned(), shown_at, at });
        schedule(&self.0, &mut timers, card, 0);
    }

    /// The card left `session_id`'s screen. Also while its reminder is being told: the next round is then never set.
    pub(crate) fn cancel(&self, session_id: &str, request_id: &str) {
        let Some((handle, _)) = self.0.timers.lock().unwrap().remove(&key(session_id, request_id)) else { return };
        self.0.deps.clock.clear_timer(handle);
    }

    /// For tests and shutdown. A card counts until its last round has been told.
    pub(crate) fn size(&self) -> usize {
        self.0.timers.lock().unwrap().len()
    }
}

struct Card {
    session: String,
    request: String,
    shown_at: i64,
    at: Vec<u64>,
}

/// Sets `card`'s timer for `round`, with the timers' lock held, so a timer that runs at once waits until its entry is
/// recorded. Each timer carries a generation: it acts only while its entry is still its own, so a card cancelled (or
/// cancelled and shown again) between its timer running and the next round being set is never told again — the server
/// runs timers on many threads, where TS has one.
fn schedule(shared: &Arc<Shared>, timers: &mut HashMap<Key, (u64, u64)>, card: Arc<Card>, round: usize) {
    let elapsed = u64::try_from(shared.deps.clock.now() - card.shown_at).unwrap_or(0);
    let wait = card.at[round].saturating_sub(elapsed);
    let generation = shared.next_gen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (me, this) = (Arc::downgrade(shared), card.clone());
    let handle = shared.deps.clock.set_timer(
        Box::new(move || {
            let Some(me) = me.upgrade() else { return };
            let ours = |timers: &HashMap<Key, (u64, u64)>| timers.get(&key(&this.session, &this.request)).is_some_and(|e| e.1 == generation);
            if !ours(&me.timers.lock().unwrap()) {
                return;
            }
            (me.deps.fire)(&this.session, &this.request, this.shown_at, round as u32);
            let mut timers = me.timers.lock().unwrap();
            if !ours(&timers) {
                return;
            }
            if round + 1 < this.at.len() {
                schedule(&me, &mut timers, this, round + 1);
            } else {
                timers.remove(&key(&this.session, &this.request));
            }
        }),
        wait,
    );
    timers.insert(key(&card.session, &card.request), (handle, generation));
}

/// The server's clock: wall-clock milliseconds, timers on the tokio runtime. With no runtime a timer never runs.
#[derive(Default)]
pub(crate) struct TokioClock {
    next: std::sync::atomic::AtomicU64,
    tasks: Mutex<HashMap<u64, tokio::task::AbortHandle>>,
}

impl Clock for TokioClock {
    fn now(&self) -> i64 {
        crate::notifications::now_ms()
    }
    fn set_timer(&self, f: TimerFn, ms: u64) -> u64 {
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return id };
        let task = rt.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            f();
        });
        let mut tasks = self.tasks.lock().unwrap();
        tasks.retain(|_, t| !t.is_finished());
        tasks.insert(id, task.abort_handle());
        id
    }
    fn clear_timer(&self, handle: u64) {
        if let Some(task) = self.tasks.lock().unwrap().remove(&handle) {
            task.abort();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// TS `fakeClock()` in `tests/unit/ws/chat-approval-overdue.test.ts`.
    #[derive(Default)]
    pub(crate) struct FakeClock {
        now: Mutex<i64>,
        next: Mutex<u64>,
        timers: Mutex<Vec<(u64, i64, Option<TimerFn>)>>,
    }
    impl FakeClock {
        pub(crate) fn advance(&self, ms: i64) {
            let now = {
                let mut n = self.now.lock().unwrap();
                *n += ms;
                *n
            };
            let due: Vec<TimerFn> = {
                let mut timers = self.timers.lock().unwrap();
                let fns = timers.iter_mut().filter(|(_, at, _)| *at <= now).filter_map(|(_, _, f)| f.take()).collect();
                timers.retain(|(_, _, f)| f.is_some());
                fns
            };
            for f in due {
                f();
            }
        }
    }
    impl Clock for FakeClock {
        fn now(&self) -> i64 {
            *self.now.lock().unwrap()
        }
        fn set_timer(&self, f: TimerFn, ms: u64) -> u64 {
            let mut next = self.next.lock().unwrap();
            *next += 1;
            let at = self.now() + ms as i64;
            self.timers.lock().unwrap().push((*next, at, Some(f)));
            *next
        }
        fn clear_timer(&self, handle: u64) {
            self.timers.lock().unwrap().retain(|(id, _, _)| *id != handle);
        }
    }

    type Fired = Arc<Mutex<Vec<(String, String, i64, u32, i64)>>>;

    fn timers(clock: &Arc<FakeClock>, repeats: Vec<u64>) -> (OverdueTimers, Fired) {
        let fired: Fired = Arc::default();
        let (log, at) = (fired.clone(), clock.clone());
        let t = OverdueTimers::new(Deps {
            delay_ms: Arc::new(|| 180_000),
            repeats_ms: Arc::new(move || repeats.clone()),
            clock: clock.clone(),
            fire: Arc::new(move |s, r, shown, round| log.lock().unwrap().push((s.into(), r.into(), shown, round, at.now()))),
        });
        (t, fired)
    }

    #[test]
    fn fires_once_for_a_card_still_shown_after_the_delay_with_when_it_was_shown() {
        let clock = Arc::new(FakeClock::default());
        let (t, fired) = timers(&clock, Vec::new());
        clock.advance(5_000);
        t.arm("chat", "req");
        t.arm("chat", "req");
        clock.advance(179_999);
        assert!(fired.lock().unwrap().is_empty());
        clock.advance(1);
        assert_eq!(*fired.lock().unwrap(), vec![("chat".to_owned(), "req".to_owned(), 5_000, 0, 185_000)]);
        clock.advance(600_000);
        assert_eq!(fired.lock().unwrap().len(), 1);
        assert_eq!(t.size(), 0);
    }

    #[test]
    fn tells_a_card_still_shown_again_at_each_later_reminder_counted_from_when_it_was_shown_and_stops_when_it_leaves() {
        let clock = Arc::new(FakeClock::default());
        let (t, fired) = timers(&clock, vec![1_200_000, 3_600_000]);
        t.arm("chat", "req");
        clock.advance(180_000);
        clock.advance(1_020_000);
        let rounds: Vec<(i64, u32)> = fired.lock().unwrap().iter().map(|f| (f.4, f.3)).collect();
        assert_eq!(rounds, vec![(180_000, 0), (1_200_000, 1)]);
        t.cancel("chat", "req");
        clock.advance(3_600_000);
        assert_eq!(fired.lock().unwrap().len(), 2);
        assert_eq!(t.size(), 0);
    }

    #[test]
    fn never_fires_for_a_card_that_left_first() {
        let clock = Arc::new(FakeClock::default());
        let (t, fired) = timers(&clock, Vec::new());
        t.arm("chat", "req");
        clock.advance(60_000);
        t.cancel("chat", "req");
        clock.advance(600_000);
        assert!(fired.lock().unwrap().is_empty());
    }

    /// A reminder no later than the first wait is dropped, as the TS filter does (an end-to-end test's short wait keeps
    /// only the first), and a late timer still fires each round once.
    #[test]
    fn a_reminder_before_the_first_wait_is_dropped_and_a_late_clock_fires_each_round_once() {
        let clock = Arc::new(FakeClock::default());
        let (t, fired) = timers(&clock, vec![60_000, 180_000, 1_200_000]);
        t.arm("chat", "req");
        clock.advance(2_000_000);
        clock.advance(0);
        let rounds: Vec<u32> = fired.lock().unwrap().iter().map(|f| f.3).collect();
        assert_eq!(rounds, vec![0, 1], "round 1 is the 20-minute reminder; 60 s and the duplicate 180 s are dropped");
        assert_eq!(t.size(), 0);
    }

    /// A card answered while its reminder is being told is never told again, and leaves nothing behind (the server's
    /// timers run on many threads, so `cancel` can land between a timer running and the next round being set).
    #[test]
    fn a_card_cancelled_while_its_reminder_is_told_gets_no_next_round() {
        let clock = Arc::new(FakeClock::default());
        let fired: Fired = Arc::default();
        let slot: Arc<Mutex<Option<OverdueTimers>>> = Arc::default();
        let (log, at, me) = (fired.clone(), clock.clone(), slot.clone());
        let t = OverdueTimers::new(Deps {
            delay_ms: Arc::new(|| 180_000),
            repeats_ms: Arc::new(|| vec![1_200_000, 3_600_000]),
            clock: clock.clone(),
            fire: Arc::new(move |s, r, shown, round| {
                log.lock().unwrap().push((s.into(), r.into(), shown, round, at.now()));
                // The card is answered at this very moment.
                me.lock().unwrap().as_ref().unwrap().cancel(s, r);
            }),
        });
        *slot.lock().unwrap() = Some(t.clone());
        t.arm("chat", "req");
        clock.advance(180_000);
        assert_eq!(fired.lock().unwrap().len(), 1);
        assert_eq!(t.size(), 0, "no timer is left for the next round");
        assert!(clock.timers.lock().unwrap().is_empty());
        clock.advance(3_600_000);
        assert_eq!(fired.lock().unwrap().len(), 1);
        // Shown again later, it is a card of its own with a timer of its own.
        *slot.lock().unwrap() = None;
        let (t2, fired2) = timers(&clock, vec![1_200_000]);
        t2.arm("chat", "req");
        t2.cancel("chat", "req");
        t2.arm("chat", "req");
        assert_eq!(t2.size(), 1);
        clock.advance(180_000);
        assert_eq!(fired2.lock().unwrap().len(), 1, "the cleared first timer never runs; the new one does once");
        drop(t);
    }

    /// ppm-rs keeps the CLI's request id, so two chats can show cards under the same one (the fixture CLI numbers every
    /// approval `fixture-approval`): each chat's card is timed, told and cancelled on its own (ppm/173).
    #[test]
    fn two_chats_waiting_under_the_same_request_id_are_each_timed_on_their_own() {
        let clock = Arc::new(FakeClock::default());
        let (t, fired) = timers(&clock, vec![1_200_000]);
        t.arm("one", "fixture-approval");
        clock.advance(1_000);
        t.arm("two", "fixture-approval");
        assert_eq!(t.size(), 2);
        clock.advance(179_000);
        clock.advance(1_000);
        let told: Vec<(String, i64)> = fired.lock().unwrap().iter().map(|f| (f.0.clone(), f.2)).collect();
        assert_eq!(told, vec![("one".to_owned(), 0), ("two".to_owned(), 1_000)]);
        // The second chat's answer leaves the first chat's card timed.
        t.cancel("two", "fixture-approval");
        assert_eq!(t.size(), 1);
        clock.advance(1_200_000);
        let rounds: Vec<(String, u32)> = fired.lock().unwrap().iter().map(|f| (f.0.clone(), f.3)).collect();
        assert_eq!(rounds, vec![("one".to_owned(), 0), ("two".to_owned(), 0), ("one".to_owned(), 1)]);
        assert_eq!(t.size(), 0);
    }

    /// The server's clock runs a timer on the runtime, and a cleared one never.
    #[tokio::test]
    async fn the_tokio_clock_runs_a_timer_and_never_a_cleared_one() {
        let clock = TokioClock::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tx2 = tx.clone();
        let cleared = clock.set_timer(Box::new(move || tx2.send("cleared").unwrap()), 20);
        clock.set_timer(Box::new(move || tx.send("ran").unwrap()), 30);
        clock.clear_timer(cleared);
        assert_eq!(rx.recv().await, Some("ran"));
        assert_eq!(rx.recv().await, None);
    }
}
