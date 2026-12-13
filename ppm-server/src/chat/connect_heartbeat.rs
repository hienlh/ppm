//! A turn's `connecting` phase before the first frame: TS goes `initializing` → `connecting` (re-sent with `elapsed` every
//! 5 s while nothing has come) → `thinking` at the first system frame (`startSessionConsumer` in `ws/chat.ts`).
//!
//! The heartbeat only tells open tabs the time; it changes no state, as TS's `broadcast` (not `setPhase`) does, so a tab
//! that joins mid-wait reads `connecting` from the greeting and the next beat. TS stops at 120 s and raises its own timeout
//! error; ppm-rs has no such error, so the beat just stops there (`docs/gaps.md` G12 h).

use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;

/// The beat, in seconds: TS's `setInterval(…, 5_000)`.
pub(crate) const BEAT_SECS: u64 = 5;
/// `CONNECTION_TIMEOUT_S`: no beat is sent from this many seconds on.
pub(crate) const LIMIT_SECS: u64 = 120;

/// Beats until stopped, dropped, or the chat leaves `connecting` (an error that ended the turn before any frame).
pub(crate) struct Heartbeat {
    stopped: Arc<AtomicBool>,
}

impl Heartbeat {
    pub(crate) fn start(events: broadcast::Sender<Value>, state: Arc<Mutex<Value>>) -> Self {
        Self::start_every(events, state, Duration::from_secs(BEAT_SECS), LIMIT_SECS)
    }

    /// `every` is the real time between beats, each of which says `BEAT_SECS` more seconds have passed (a test shortens
    /// `every` and keeps the numbers TS shows).
    fn start_every(events: broadcast::Sender<Value>, state: Arc<Mutex<Value>>, every: Duration, limit_secs: u64) -> Self {
        let stopped = Arc::new(AtomicBool::new(false));
        let flag = stopped.clone();
        tokio::spawn(async move {
            let mut elapsed = 0;
            loop {
                tokio::time::sleep(every).await;
                elapsed += BEAT_SECS;
                if flag.load(Ordering::Relaxed) || elapsed >= limit_secs || state.lock().unwrap()["phase"] != "connecting" {
                    return;
                }
                let _ = events.send(json!({"type": "phase_changed", "phase": "connecting", "elapsed": elapsed}));
            }
        });
        Self { stopped }
    }

    /// The first frame came.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: Duration = Duration::from_millis(20);

    fn rig(phase: &str) -> (broadcast::Sender<Value>, broadcast::Receiver<Value>, Arc<Mutex<Value>>) {
        let (tx, rx) = broadcast::channel(64);
        (tx, rx, Arc::new(Mutex::new(json!({"phase": phase}))))
    }

    async fn beat() -> Duration {
        let wait = TICK + Duration::from_millis(40);
        tokio::time::sleep(wait).await;
        wait
    }

    #[tokio::test]
    async fn it_says_connecting_with_the_elapsed_seconds_every_five_until_stopped() {
        let (tx, mut rx, state) = rig("connecting");
        let hb = Heartbeat::start_every(tx, state, TICK, LIMIT_SECS);
        beat().await;
        assert_eq!(rx.try_recv().unwrap(), json!({"type": "phase_changed", "phase": "connecting", "elapsed": 5}));
        tokio::time::sleep(TICK).await;
        assert_eq!(rx.try_recv().unwrap(), json!({"type": "phase_changed", "phase": "connecting", "elapsed": 10}));
        hb.stop();
        beat().await;
        let rest: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(rest.len() <= 1, "the first frame ends the beat, at most one in flight: {rest:?}");
        beat().await;
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn it_ends_with_its_owner_and_when_the_chat_left_connecting() {
        let (tx, mut rx, state) = rig("connecting");
        drop(Heartbeat::start_every(tx.clone(), state.clone(), TICK, LIMIT_SECS));
        beat().await;
        assert!(rx.try_recv().is_err(), "dropped: no beat");
        let _held = Heartbeat::start_every(tx, state.clone(), TICK, LIMIT_SECS);
        state.lock().unwrap()["phase"] = json!("idle");
        beat().await;
        assert!(rx.try_recv().is_err(), "a turn that ended before any frame is not still connecting");
    }

    #[tokio::test]
    async fn it_stops_at_the_connection_timeout_as_ts_does() {
        let (tx, mut rx, state) = rig("connecting");
        let _beat = Heartbeat::start_every(tx, state, TICK, 20);
        tokio::time::sleep(TICK * 10).await;
        let seen: Vec<u64> = std::iter::from_fn(|| rx.try_recv().ok()).map(|e| e["elapsed"].as_u64().unwrap()).collect();
        assert_eq!(seen, vec![5, 10, 15], "the beat at 20 s is the timeout, which sends none");
    }
}
