//! Locking the console again after a reclaim unlocked it (security design D8, the owner's decision
//! of 09/12, card 632ddb62: only after a reclaim). The decisions are `reclaim::watch_until_unwatched`;
//! this file holds the machine's side and the three ways in, each held by `tests/forbidden_calls.rs`:
//!
//! - `start_lock_watch`: from the relay, right after `take_reclaim` moved a session; and at service
//!   start when the last run ended owing a lock (the marker file).
//! - `lock_before_stop`: from the worker supervisor, before it ends the worker when the service
//!   stops, while a lock is owed (once the worker is gone, a lock request has nowhere to go).
//!
//! A lock is owed from the moment a reclaim moves a session until Windows says the console is
//! locked (or nobody is signed in there). It is kept in a marker file under the service's state
//! folder too, so a crash or an update in between still ends with a locked console.

use super::session::{console_session, session_locked, user_signed_in};
use crate::gatekeeper::{Clock, Gatekeeper};
use crate::reclaim::{watch_until_unwatched, ConsoleLock, WatchEnd, LOCK_RETRY};
use crate::session_loop::Screen;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Where the owed lock is remembered across runs (set once, at service start).
static MARKER: OnceLock<PathBuf> = OnceLock::new();

#[derive(Default)]
struct State {
    /// A lock is owed (a reclaim moved a session, and the console was not seen locked since).
    owed: bool,
    /// A watch thread is running.
    watching: bool,
    /// Bumped by every reclaim, so a watch that finishes can tell a newer reclaim came meanwhile.
    generation: u64,
}

static STATE: Mutex<State> = Mutex::new(State { owed: false, watching: false, generation: 0 });

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn set_owed(st: &mut State, owed: bool) {
    st.owed = owed;
    if let Some(m) = MARKER.get() {
        let _ = if owed { std::fs::write(m, b"a reclaim unlocked the console\n") } else { std::fs::remove_file(m) };
    }
}

/// Called once, at service start: where the marker lives. True when the last run ended owing a lock.
pub fn init(marker: PathBuf) -> bool {
    let owed = marker.exists();
    let _ = MARKER.set(marker);
    state().owed = owed;
    owed
}

/// What the machine's own screen shows now.
pub fn console_lock() -> ConsoleLock {
    let Some(session) = console_session() else { return ConsoleLock::Unlocked };
    if !user_signed_in(session) {
        return ConsoleLock::Nobody;
    }
    match session_locked(session) {
        Some(true) => ConsoleLock::Locked,
        _ => ConsoleLock::Unlocked,
    }
}

/// Owe a lock and make sure a watch is running to pay it: after `grace` with no viewer connected
/// (`reclaim::LOCK_AFTER_UNWATCHED` after a reclaim; zero at a start that found the marker).
pub fn start_lock_watch(gate: Arc<Gatekeeper>, screen: Arc<dyn Screen + Send + Sync>, clock: Arc<Clock>, stopping: Arc<dyn Fn() -> bool + Send + Sync>, log: Arc<dyn Fn(&str) + Send + Sync>, grace: Duration) {
    {
        let mut st = state();
        st.generation += 1;
        set_owed(&mut st, true);
        if st.watching {
            return;
        }
        st.watching = true;
    }
    std::thread::spawn(move || loop {
        let generation = state().generation;
        let end = watch_until_unwatched(&|| gate.viewer_connected(), &console_lock, &|| screen.lock_console(), &*clock, &*stopping, &*log, grace, Duration::from_secs(1), LOCK_RETRY);
        let mut st = state();
        if end == WatchEnd::Locked && st.generation != generation {
            // Another reclaim came while this one locked: watch for that one too.
            continue;
        }
        if end == WatchEnd::Locked {
            set_owed(&mut st, false);
        }
        // Stopping: `lock_before_stop` pays it. Gave up: the marker stays for the next start.
        st.watching = false;
        return;
    });
}

/// The service is stopping while a lock is owed: lock before the worker is ended, waiting up to
/// 3 s for Windows to say so. A lock still not seen stays in the marker for the next start.
pub fn lock_before_stop(screen: &dyn Screen, log: &dyn Fn(&str)) {
    if !state().owed {
        return;
    }
    let until = Instant::now() + Duration::from_secs(3);
    let mut next_send = Instant::now();
    loop {
        if console_lock() != ConsoleLock::Unlocked {
            set_owed(&mut state(), false);
            log("stopping: the console a reclaim unlocked is locked");
            return;
        }
        if Instant::now() >= until {
            log("stopping: could not confirm the console locked; the next start locks it");
            return;
        }
        if Instant::now() >= next_send {
            screen.lock_console();
            next_send = Instant::now() + Duration::from_secs(1);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
