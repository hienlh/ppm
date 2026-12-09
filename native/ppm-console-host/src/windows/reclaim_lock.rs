//! Locking the console again after a reclaim unlocked it (security design D8, the owner's decision
//! of 09/12, card 632ddb62: only after a reclaim). The decisions are `reclaim::watch_until_unwatched`;
//! this file holds the machine's side and the three ways in, each held by `tests/forbidden_calls.rs`:
//!
//! - `start_lock_watch`: from the relay, once `take_reclaim` asked Windows to move a session; and at
//!   service start when the last run ended owing a lock (the marker file).
//! - `lock_before_stop`: from the worker supervisor, before it ends the worker when the service
//!   stops, while a lock is owed (once the worker is gone, a lock request has nowhere to go).
//!
//! A lock is owed for one session (the one a reclaim moved) from the moment Windows is asked to
//! move it until the console is seen locked, nobody is signed in there, or another session holds
//! it. It is kept in a marker file under the service's state folder too, naming that session and
//! when Windows started, so a crash or an update in between still ends with a locked console, and a
//! reboot (which ends every session) does not lock whoever signs in afterwards.

use super::session::{console_session, session_locked, user_signed_in};
use crate::expiry::unix_now;
use crate::gatekeeper::{Clock, Gatekeeper};
use crate::reclaim::{watch_until_unwatched, ConsoleLock, WatchEnd, LOCK_AFTER_UNWATCHED, LOCK_RETRY};
use crate::session_loop::Screen;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[link(name = "kernel32")]
extern "system" {
    fn GetTickCount64() -> u64;
}

/// When Windows started, in Unix seconds (to the minute: the two readings are a few seconds apart).
fn boot_minute() -> u64 {
    let up = unsafe { GetTickCount64() } / 1000;
    unix_now().saturating_sub(up) / 60
}

/// Where the owed lock is remembered across runs (set once, at service start).
static MARKER: OnceLock<PathBuf> = OnceLock::new();

struct State {
    /// The session a lock is owed for (a reclaim moved it, and it was not seen locked since).
    owed: Option<u32>,
    /// When it became owed: a session Windows is still moving can take a while to show.
    owed_since: Option<Instant>,
    /// A watch thread is running.
    watching: bool,
    /// Bumped by every reclaim, so a watch that finishes can tell a newer reclaim came meanwhile.
    generation: u64,
}

static STATE: Mutex<State> = Mutex::new(State { owed: None, owed_since: None, watching: false, generation: 0 });

/// How long a moved session may take to show on the console before an empty sign-in screen there
/// means there is nothing of it to lock.
const SHOWS_WITHIN: Duration = Duration::from_secs(120);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Owes (or clears) the lock, in memory and in the marker file; a marker that cannot be written
/// or removed is said in the log, since a crash would then lose the lock, or lock for nothing.
fn set_owed(st: &mut State, owed: Option<u32>, log: &dyn Fn(&str)) {
    st.owed = owed;
    st.owed_since = owed.map(|_| Instant::now());
    let Some(m) = MARKER.get() else { return };
    let result = match owed {
        Some(session) => std::fs::write(m, format!("session={session} boot={}\n", boot_minute())),
        None => match std::fs::remove_file(m) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
    };
    if let Err(e) = result {
        log(&format!("the owed-lock marker {}: {e}", m.display()));
    }
}

/// Called once, at service start: where the marker lives. Returns the session the last run still
/// owed a lock for, when that session is the one on the console now (same Windows start); any
/// other marker is dropped.
pub fn init(marker: PathBuf, log: &dyn Fn(&str)) -> Option<u32> {
    let text = std::fs::read_to_string(&marker).ok();
    let _ = MARKER.set(marker);
    let text = text?;
    let field = |k: &str| text.split_whitespace().find_map(|w| w.strip_prefix(k)).and_then(|v| v.parse::<u64>().ok());
    let owed = match (field("session="), field("boot=")) {
        (Some(session), Some(boot)) if boot.abs_diff(boot_minute()) <= 2 && console_session() == Some(session as u32) => Some(session as u32),
        _ => None,
    };
    if owed.is_none() {
        log("the owed-lock marker is from another Windows start or another session: dropped");
        set_owed(&mut state(), None, log);
    } else {
        let mut st = state();
        st.owed = owed;
        st.owed_since = Some(Instant::now());
    }
    owed
}

/// What the machine's own screen shows, for the session `owed`. Nothing of it to lock when its
/// user is signed out, or another user's session is on the console, or (after `SHOWS_WITHIN`) the
/// console shows anything else. Before that, an empty sign-in screen may only mean Windows is still
/// moving the session there: read again later, as an unlocked console would be.
fn console_lock(owed: u32) -> ConsoleLock {
    let still_moving = state().owed_since.is_some_and(|t| t.elapsed() < SHOWS_WITHIN);
    match console_session() {
        Some(s) if s == owed && user_signed_in(s) => match session_locked(s) {
            Some(true) => ConsoleLock::Locked,
            _ => ConsoleLock::Unlocked,
        },
        _ if !user_signed_in(owed) => ConsoleLock::Nobody,
        // Windows switching the console: read again later.
        None => ConsoleLock::Unlocked,
        Some(s) if !user_signed_in(s) && still_moving => ConsoleLock::Unlocked,
        _ => ConsoleLock::Nobody,
    }
}

/// Owe a lock for `session` and make sure a watch is running to pay it: after `grace` with no viewer
/// connected (`reclaim::LOCK_AFTER_UNWATCHED` after a reclaim; zero at a start owing one).
pub fn start_lock_watch(session: u32, gate: Arc<Gatekeeper>, screen: Arc<dyn Screen + Send + Sync>, clock: Arc<Clock>, stopping: Arc<dyn Fn() -> bool + Send + Sync>, log: Arc<dyn Fn(&str) + Send + Sync>, grace: Duration) {
    {
        let mut st = state();
        st.generation += 1;
        set_owed(&mut st, Some(session), &*log);
        if st.watching {
            return;
        }
        st.watching = true;
    }
    std::thread::spawn(move || {
        let mut grace = grace;
        loop {
            let (generation, owed) = {
                let st = state();
                (st.generation, st.owed)
            };
            let Some(owed) = owed else { break };
            let end = watch_until_unwatched(&|| gate.viewer_connected(), &|| console_lock(owed), &|| screen.lock_console(), &*clock, &*stopping, &*log, grace, Duration::from_secs(1), LOCK_RETRY);
            let mut st = state();
            if end == WatchEnd::Locked && st.generation != generation {
                // Another reclaim came while this one locked: watch for that one, with the usual grace.
                grace = LOCK_AFTER_UNWATCHED;
                continue;
            }
            if end == WatchEnd::Locked {
                set_owed(&mut st, None, &*log);
            }
            // Stopping: `lock_before_stop` pays it. Gave up: the marker stays for the next start.
            break;
        }
        state().watching = false;
    });
}

/// The service is stopping while a lock is owed: lock before the worker is ended, for up to 3 s.
/// The marker is cleared only when the console was seen unlocked and then locked within that
/// window; otherwise it stays, and the next start locks at once (a second lock does no harm).
pub fn lock_before_stop(screen: &dyn Screen, log: &dyn Fn(&str)) {
    let Some(owed) = state().owed else { return };
    let until = Instant::now() + Duration::from_secs(3);
    let mut next_send = Instant::now();
    let mut seen_unlocked = false;
    loop {
        match console_lock(owed) {
            ConsoleLock::Nobody => {
                set_owed(&mut state(), None, log);
                log("stopping: the session a reclaim unlocked is not on the console: nothing to lock");
                return;
            }
            ConsoleLock::Locked if seen_unlocked => {
                set_owed(&mut state(), None, log);
                log("stopping: the console a reclaim unlocked is locked");
                return;
            }
            ConsoleLock::Unlocked => seen_unlocked = true,
            ConsoleLock::Locked => {}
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
