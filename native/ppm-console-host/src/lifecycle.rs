//! One shared stop signal for every thread of the service, and the wait loop that ends a run at
//! its deadline. The first reason recorded wins; every later request is ignored, so the log says
//! why the run really ended.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// The 15-minute run limit (or the install's expiry) was reached.
    Deadline,
    /// `off` arrived on the control pipe.
    OffCommand,
    /// The Service Control Manager asked (`sc stop`, shutdown).
    ServiceStop,
    /// Too many wrong access codes in this run.
    Lockout,
    /// Something the service cannot run without failed.
    Fatal(String),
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
        let (guard, _) = cvar.wait_timeout(guard, timeout).unwrap_or_else(|e| e.into_inner());
        guard.is_some()
    }
}

/// Block until something stops the run or `deadline_unix` passes (then record
/// [`StopReason::Deadline`]). `now` is injectable so tests can use a short real deadline.
pub fn run_until_stopped(signal: &StopSignal, deadline_unix: u64, now: impl Fn() -> u64) -> StopReason {
    loop {
        if let Some(reason) = signal.reason() {
            return reason;
        }
        let t = now();
        if t >= deadline_unix {
            signal.request(StopReason::Deadline);
            continue;
        }
        let left = Duration::from_secs(deadline_unix - t).min(Duration::from_millis(500));
        signal.wait(left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expiry::unix_now;
    use std::time::Instant;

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
        let reason = run_until_stopped(&s, unix_now() + 2, unix_now);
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
        assert_eq!(run_until_stopped(&s, unix_now() + 900, unix_now), StopReason::OffCommand);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
