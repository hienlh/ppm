//! One shared stop signal for every thread of the service, and the wait loop that ends a run at
//! its deadline. The first reason recorded wins; every later request is ignored, so the log says
//! why the run really ended.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// The 15-minute run limit (or the install's expiry) was reached.
    Deadline,
    /// `off` arrived on the control pipe.
    OffCommand,
    /// The Service Control Manager asked (`sc stop`, shutdown).
    ServiceStop,
    /// Something the service cannot run without failed.
    Fatal(String),
    /// A newer core was staged (`stage-core`); the launcher starts it.
    Update,
}

#[derive(Clone, Default)]
pub struct StopSignal {
    inner: Arc<(Mutex<Option<StopReason>>, Condvar)>,
}

impl StopSignal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record `reason` unless a stop was already requested. Returns true when this call stopped it.
    pub fn request(&self, reason: StopReason) -> bool {
        let (lock, cvar) = &*self.inner;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_some() {
            return false;
        }
        *guard = Some(reason);
        cvar.notify_all();
        true
    }

    pub fn reason(&self) -> Option<StopReason> {
        self.inner.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn is_stopped(&self) -> bool {
        self.reason().is_some()
    }

    /// Sleep up to `timeout`, waking early on a stop. Returns true if stopped.
    pub fn wait(&self, timeout: Duration) -> bool {
        let (lock, cvar) = &*self.inner;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_some() {
            return true;
        }
        // wait_timeout_while keeps waiting through spurious wake-ups until a stop or the timeout.
        let (guard, _) = cvar.wait_timeout_while(guard, timeout, |r| r.is_none()).unwrap_or_else(|e| e.into_inner());
        guard.is_some()
    }
}

/// Block until something stops the run or `run_for` has passed on the monotonic clock (then record
/// [`StopReason::Deadline`]). A wall-clock change cannot make the run longer. `None` (a real
/// install) waits only for a stop.
pub fn run_until_stopped(signal: &StopSignal, run_for: Option<Duration>) -> StopReason {
    let end = run_for.map(|d| Instant::now() + d);
    loop {
        if let Some(reason) = signal.reason() {
            return reason;
        }
        let now = Instant::now();
        match end {
            Some(end) if now >= end => {
                signal.request(StopReason::Deadline);
            }
            Some(end) => {
                signal.wait((end - now).min(Duration::from_millis(500)));
            }
            None => {
                signal.wait(Duration::from_secs(5));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_lasts_its_full_timeout_when_nothing_stops_it() {
        let s = StopSignal::new();
        let started = Instant::now();
        assert!(!s.wait(Duration::from_millis(400)));
        assert!(started.elapsed() >= Duration::from_millis(390), "{:?}", started.elapsed());
    }

    #[test]
    fn first_reason_wins() {
        let s = StopSignal::new();
        assert!(s.request(StopReason::OffCommand));
        assert!(!s.request(StopReason::Deadline));
        assert_eq!(s.reason(), Some(StopReason::OffCommand));
    }

    #[test]
    fn a_run_ends_by_itself_at_its_deadline() {
        let s = StopSignal::new();
        let started = Instant::now();
        let reason = run_until_stopped(&s, Some(Duration::from_secs(2)));
        assert_eq!(reason, StopReason::Deadline);
        let took = started.elapsed();
        assert!(took >= Duration::from_secs(1) && took < Duration::from_secs(4), "took {took:?}");
    }

    #[test]
    fn off_ends_a_run_long_before_its_deadline() {
        let s = StopSignal::new();
        let other = s.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            other.request(StopReason::OffCommand);
        });
        let started = Instant::now();
        assert_eq!(run_until_stopped(&s, Some(Duration::from_secs(900))), StopReason::OffCommand);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
