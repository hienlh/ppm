//! One timer per card on a chat's screen (TS `src/server/ws/chat-approval-overdue.ts`): a card still there after
//! `delay_ms` is overdue, and `fire` is told (round 0); with `repeats_ms`, it is told again at each of those times after
//! it was shown (rounds 1, 2…). A card that leaves (answered, given up, the turn ended) cancels its timer. The clock is
//! passed in, so the timing is testable with a fake one.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// When a card still unanswered is told again, counted from when it was shown: after the first reminder at
/// `APPROVAL_OVERDUE_MS`, at 20 minutes and at an hour (TS `APPROVAL_OVERDUE_REPEATS_MS`). Each rings, quiet hours
/// aside. One reminder was not enough: on 03/12/2026 a card waited an hour after its only one.
pub(crate) const APPROVAL_OVERDUE_REPEATS_MS: [u64; 2] = [20 * 60_000, 60 * 60_000];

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
    timers: Mutex<HashMap<String, u64>>,
}

#[derive(Clone)]
pub(crate) struct OverdueTimers(Arc<Shared>);

impl OverdueTimers {
    pub(crate) fn new(deps: Deps) -> Self {
        Self(Arc::new(Shared { deps, timers: Mutex::default() }))
    }

    /// The card `request_id` is now on `session_id`'s screen. Arming it again keeps the first timer.
    pub(crate) fn arm(&self, session_id: &str, request_id: &str) {
        if self.0.timers.lock().unwrap().contains_key(request_id) {
            return;
        }
        let shown_at = self.0.deps.clock.now();
        let first = (self.0.deps.delay_ms)();
        let mut at = vec![first];
        at.extend((self.0.deps.repeats_ms)().into_iter().filter(|&ms| ms > first));
        schedule(&self.0, Arc::new(Card { session: session_id.to_owned(), request: request_id.to_owned(), shown_at, at }), 0);
    }

    /// The card left the screen.
    pub(crate) fn cancel(&self, request_id: &str) {
        let Some(handle) = self.0.timers.lock().unwrap().remove(request_id) else { return };
        self.0.deps.clock.clear_timer(handle);
    }

    /// For tests and shutdown.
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

fn schedule(shared: &Arc<Shared>, card: Arc<Card>, round: usize) {
    let elapsed = u64::try_from(shared.deps.clock.now() - card.shown_at).unwrap_or(0);
    let wait = card.at[round].saturating_sub(elapsed);
    let (me, this) = (Arc::downgrade(shared), card.clone());
    // Held while the timer is set and recorded, so a timer that runs at once finds its own entry to remove.
    let mut timers = shared.timers.lock().unwrap();
    let handle = shared.deps.clock.set_timer(
        Box::new(move || {
            let Some(me) = me.upgrade() else { return };
            me.timers.lock().unwrap().remove(&this.request);
            (me.deps.fire)(&this.session, &this.request, this.shown_at, round as u32);
            if round + 1 < this.at.len() {
                schedule(&me, this, round + 1);
            }
        }),
        wait,
    );
    timers.insert(card.request.clone(), handle);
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
        t.cancel("req");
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
        t.cancel("req");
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
