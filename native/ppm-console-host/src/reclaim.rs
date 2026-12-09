//! Bringing the relay client's own Windows session back to the console, when a Remote Desktop (RDP)
//! connection took it away and nobody is signed in at the machine's screen any more.
//!
//! The decisions only, no Win32: which session (if any) the client could bring back, and how often
//! the relay may do it. `windows::console_reclaim` reads the sessions and makes the one call; the
//! relay (`windows::relay_pipe`) asks it only for a viewer that signed in with a fresh scan or
//! enrolment and then sent a sealed `reclaim`.
//!
//! Security design D8 forbids moving a session to the console. This is the second exception after
//! the lock (02/12), approved by the owner on 09/12 (card a185d048); `tests/forbidden_calls.rs` holds it to one call in
//! one function, reached only from the viewer's `reclaim`.

use crate::frame_link::FrameLink;
use crate::gatekeeper::{short_id, Clock, Gatekeeper, Grant};
use crate::handshake_server::seal_json;
use crate::service_messages::{ByeReason, ReclaimOffer, ServiceMsg};
use crate::session_loop;
use crate::viewer_messages::ViewerMsg;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A session's state as far as bringing it back is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// Signed in, with no screen at all: what an RDP connection leaves when it closes.
    Disconnected,
    /// Signed in and shown over an RDP connection right now.
    Remote,
    /// Shown on the machine's own screen.
    Console,
    /// Anything else (starting, ending, a listener).
    Other,
}

/// One signed-in session: its id, its user's SID bytes and its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSession {
    pub id: u32,
    pub sid: Vec<u8>,
    pub state: SessionState,
}

/// What the client (`client`: its user's SID bytes) could bring back, and which session. Only the
/// client's own session, and only when there is exactly one of them: two sessions of one user is
/// rare enough (a policy change) that guessing which one is meant is worse than asking the person
/// to sign in at the machine.
pub fn offer_for(sessions: &[UserSession], client: Option<&[u8]>) -> (ReclaimOffer, Option<u32>) {
    let Some(client) = client else { return (ReclaimOffer::None, None) };
    let mine: Vec<&UserSession> = sessions.iter().filter(|s| s.sid == client).collect();
    match mine.as_slice() {
        [one] => match one.state {
            SessionState::Disconnected => (ReclaimOffer::Disconnected, Some(one.id)),
            SessionState::Remote => (ReclaimOffer::Remote, Some(one.id)),
            SessionState::Console | SessionState::Other => (ReclaimOffer::None, None),
        },
        _ => (ReclaimOffer::None, None),
    }
}

/// Least time between two attempts: an RDP client that reconnects by itself and a viewer that
/// brings the session back would otherwise pull the screen to and fro.
pub const MIN_GAP_MS: u64 = 60_000;
/// Most attempts in any hour.
pub const PER_HOUR: usize = 5;
const HOUR_MS: u64 = 3_600_000;

/// How often the relay brings a session back, machine-wide. Attempts count whether or not Windows
/// then managed it, so a failing call cannot be hammered either.
#[derive(Debug, Default)]
pub struct ReclaimLimiter {
    /// Unix ms of the attempts within the last hour, oldest first.
    recent: Vec<u64>,
}

impl ReclaimLimiter {
    pub const fn new() -> Self {
        Self { recent: Vec::new() }
    }

    /// Takes one attempt at `now_ms`, or says why not.
    pub fn try_take(&mut self, now_ms: u64) -> Result<(), &'static str> {
        self.recent.retain(|&t| now_ms.saturating_sub(t) < HOUR_MS);
        if self.recent.last().is_some_and(|&t| now_ms.saturating_sub(t) < MIN_GAP_MS) {
            return Err("less than a minute since the last one");
        }
        if self.recent.len() >= PER_HOUR {
            return Err("five already this hour");
        }
        self.recent.push(now_ms);
        Ok(())
    }
}

/// What the reclaim step needs from the machine.
pub trait ReclaimHost {
    /// Whether the relay client's own user is the one signed in at the console now.
    fn client_at_console(&self) -> bool;
    /// Whether moving the session is still right now (checked again inside `bring_back`): nobody
    /// signed in at the console meanwhile, and the session is still this user's to bring back.
    fn ready(&self) -> Result<(), String>;
    /// Move the client's session onto the console (`windows::console_reclaim`).
    fn bring_back(&self) -> Result<(), String>;
}

/// After a session was brought back, how long the console may stay unlocked with no viewer
/// connected (a tab closed, or a connection that dropped and was not resumed) before it is locked.
pub const LOCK_AFTER_UNWATCHED: Duration = Duration::from_secs(20);

/// The console a reclaim unlocked is locked again once nobody has watched it for
/// [`LOCK_AFTER_UNWATCHED`] (the owner's decision of 09/12, card 632ddb62: only after a reclaim).
/// Fed one reading at a time; says when to lock, once.
#[derive(Debug, Default)]
pub struct UnwatchedLock {
    /// When the last viewer went away, while none has come back since.
    unwatched_since_ms: Option<u64>,
    done: bool,
}

impl UnwatchedLock {
    /// `true` exactly once: when no viewer has been connected for the whole grace.
    pub fn tick(&mut self, viewer_connected: bool, now_ms: u64) -> bool {
        if self.done {
            return false;
        }
        if viewer_connected {
            self.unwatched_since_ms = None;
            return false;
        }
        let since = *self.unwatched_since_ms.get_or_insert(now_ms);
        if now_ms.saturating_sub(since) >= LOCK_AFTER_UNWATCHED.as_millis() as u64 {
            self.done = true;
            return true;
        }
        false
    }

    pub fn done(&self) -> bool {
        self.done
    }
}

/// Watches the console a reclaim unlocked until it can be locked: when no viewer has been
/// connected for the grace, or the service is stopping (locked at once then: nobody will be left
/// to watch). Calls `lock` at most once. Runs on its own thread.
pub fn watch_until_unwatched(viewer_connected: &dyn Fn() -> bool, lock: &dyn Fn(), clock: &Clock, stopping: &dyn Fn() -> bool, log: &dyn Fn(&str), poll: Duration) {
    let mut w = UnwatchedLock::default();
    loop {
        if stopping() {
            log("relay: the service is stopping: locking the console the reclaim unlocked");
            lock();
            return;
        }
        if w.tick(viewer_connected(), clock()) {
            log("relay: no viewer for 20 s after a reclaim: locking the console");
            lock();
            return;
        }
        std::thread::sleep(poll);
    }
}

/// How long the viewer has to send its sealed `reclaim` after signing in.
const RECLAIM_WITHIN: Duration = Duration::from_secs(10);
/// How long Windows has to show the session on the console after the call returned.
const BACK_WITHIN: Duration = Duration::from_secs(10);

/// Runs right after a relay sign-in whose `hello` asked to bring the session back, before the
/// session loop. The act waits for the viewer's sealed `reclaim` (the first message after the
/// sign-in), so the relay in between, which only sees `hello`, can never ask for it on its own.
/// Only a sign-in by scan or enrolment counts, never a resume ticket. Returns the grant to run the
/// session on, or `None` after a `bye`.
pub fn take_reclaim(link: &mut dyn FrameLink, mut g: Grant, gate: &Gatekeeper, clock: &Clock, log: &dyn Fn(&str), limiter: &Mutex<ReclaimLimiter>, host: &dyn ReclaimHost) -> Option<Grant> {
    let end = |link: &mut dyn FrameLink, g: &mut Grant, reason: ByeReason| {
        let _ = link.send(&seal_json(&mut g.sealer, &ServiceMsg::Bye { reason }));
        gate.connection_closed(g, clock());
    };
    let frame = match link.recv(RECLAIM_WITHIN) {
        Ok(Some(f)) => f,
        _ => {
            log("relay: no reclaim after the sign-in that announced one");
            end(link, &mut g, ByeReason::Timeout);
            return None;
        }
    };
    if !matches!(session_loop::open(&mut g, &frame), Ok(ViewerMsg::Reclaim {})) {
        log("relay: the first message after a reclaim sign-in was not reclaim");
        end(link, &mut g, ByeReason::Protocol);
        return None;
    }
    let who = short_id(&g.ticket.credential_id).to_string();
    if g.resumed {
        log(&format!("relay: passkey {who} asked to bring the session back on a resumed connection: refused, it needs a fresh scan"));
        end(link, &mut g, ByeReason::ReclaimFailed);
        return None;
    }
    if host.client_at_console() {
        log(&format!("relay: passkey {who} asked to bring the session back, and it already is on the console"));
        return Some(g);
    }
    if !gate.holds(&g) {
        log(&format!("relay: passkey {who} asked to bring the session back, but a newer sign-in replaced it"));
        end(link, &mut g, ByeReason::Replaced);
        return None;
    }
    if let Err(why) = host.ready() {
        log(&format!("relay: passkey {who} asked to bring the session back: refused ({why})"));
        end(link, &mut g, ByeReason::ReclaimFailed);
        return None;
    }
    if let Err(why) = limiter.lock().unwrap_or_else(|e| e.into_inner()).try_take(clock()) {
        log(&format!("relay: passkey {who} asked to bring the session back: refused ({why})"));
        end(link, &mut g, ByeReason::ReclaimFailed);
        return None;
    }
    log(&format!("relay: passkey {who} brings the user's session back to the console"));
    if let Err(e) = host.bring_back() {
        log(&format!("relay: bringing the session back failed: {e}"));
        end(link, &mut g, ByeReason::ReclaimFailed);
        return None;
    }
    let until = Instant::now() + BACK_WITHIN;
    while !host.client_at_console() {
        if Instant::now() >= until {
            log("relay: the session did not show on the console within 10 s");
            end(link, &mut g, ByeReason::ReclaimFailed);
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    log("relay: the user's session is back on the console");
    Some(g)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: u32, sid: &[u8], state: SessionState) -> UserSession {
        UserSession { id, sid: sid.to_vec(), state }
    }
    const ME: &[u8] = b"S-1-5-21-1";
    const OTHER: &[u8] = b"S-1-5-21-2";

    #[test]
    fn only_the_clients_own_single_session_is_offered() {
        assert_eq!(offer_for(&[s(1, ME, SessionState::Disconnected)], Some(ME)), (ReclaimOffer::Disconnected, Some(1)));
        assert_eq!(offer_for(&[s(3, ME, SessionState::Remote)], Some(ME)), (ReclaimOffer::Remote, Some(3)));
        // Another user's disconnected session is never offered to this client.
        assert_eq!(offer_for(&[s(1, OTHER, SessionState::Disconnected)], Some(ME)), (ReclaimOffer::None, None));
        // Signed out: nothing.
        assert_eq!(offer_for(&[], Some(ME)), (ReclaimOffer::None, None));
        // Two sessions of the same user: not guessed.
        assert_eq!(offer_for(&[s(1, ME, SessionState::Disconnected), s(4, ME, SessionState::Disconnected)], Some(ME)), (ReclaimOffer::None, None));
        // A client with no user to read gets nothing.
        assert_eq!(offer_for(&[s(1, ME, SessionState::Disconnected)], None), (ReclaimOffer::None, None));
        assert_eq!(offer_for(&[s(1, ME, SessionState::Other)], Some(ME)), (ReclaimOffer::None, None));
    }

    #[test]
    fn at_most_one_a_minute_and_five_an_hour() {
        let mut l = ReclaimLimiter::default();
        assert!(l.try_take(1_000).is_ok());
        assert!(l.try_take(1_000 + MIN_GAP_MS - 1).is_err(), "within a minute");
        let mut t = 1_000;
        for _ in 0..4 {
            t += MIN_GAP_MS;
            assert!(l.try_take(t).is_ok());
        }
        assert_eq!(l.try_take(t + MIN_GAP_MS), Err("five already this hour"));
        // An hour after the first one, a slot is free again.
        assert!(l.try_take(1_000 + HOUR_MS).is_ok());
    }

    #[test]
    fn the_console_locks_once_nobody_watched_it_for_the_whole_grace() {
        let grace = LOCK_AFTER_UNWATCHED.as_millis() as u64;
        let mut w = UnwatchedLock::default();
        assert!(!w.tick(true, 0), "watched: nothing");
        assert!(!w.tick(false, 1_000), "the tab closed: the grace starts");
        assert!(!w.tick(false, 1_000 + grace - 1));
        assert!(w.tick(false, 1_000 + grace), "a whole grace unwatched: lock");
        assert!(!w.tick(false, 1_000 + 2 * grace), "only once");
        assert!(w.done());
    }

    #[test]
    fn a_connection_that_comes_back_within_the_grace_starts_it_again() {
        let grace = LOCK_AFTER_UNWATCHED.as_millis() as u64;
        let mut w = UnwatchedLock::default();
        assert!(!w.tick(false, 0), "the network dropped");
        assert!(!w.tick(true, grace - 1), "resumed just in time");
        assert!(!w.tick(false, grace), "dropped again: a fresh grace");
        assert!(!w.tick(false, 2 * grace - 1));
        assert!(w.tick(false, 2 * grace));
    }

    #[test]
    fn the_watch_locks_once_and_also_when_the_service_stops() {
        use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
        let locks = AtomicU32::new(0);
        let lines = Mutex::new(Vec::<String>::new());
        // A clock that moves 5 s per reading: 20 s pass in a few polls. (`Clock` is 'static.)
        let now = std::sync::Arc::new(AtomicU64::new(0));
        let clock = move || now.fetch_add(5_000, Ordering::SeqCst);
        watch_until_unwatched(&|| false, &|| { locks.fetch_add(1, Ordering::SeqCst); }, &clock, &|| false, &|l| lines.lock().unwrap().push(l.into()), Duration::ZERO);
        assert_eq!(locks.load(Ordering::SeqCst), 1);
        let stop = AtomicBool::new(true);
        watch_until_unwatched(&|| true, &|| { locks.fetch_add(1, Ordering::SeqCst); }, &clock, &|| stop.load(Ordering::SeqCst), &|l| lines.lock().unwrap().push(l.into()), Duration::ZERO);
        assert_eq!(locks.load(Ordering::SeqCst), 2, "a stopping service locks even while watched");
        assert!(lines.lock().unwrap().iter().any(|l| l.contains("no viewer for 20 s")));
    }

    #[test]
    fn the_offer_is_sent_as_the_viewer_reads_it() {
        assert_eq!(serde_json::to_value(ReclaimOffer::Disconnected).unwrap(), "disconnected");
        assert_eq!(serde_json::to_value(ReclaimOffer::Remote).unwrap(), "remote");
        assert_eq!(serde_json::to_value(ReclaimOffer::None).unwrap(), "none");
        let bye = crate::service_messages::ServiceMsg::no_console_user(ReclaimOffer::Disconnected);
        assert!(bye.is_plaintext());
        assert_eq!(bye.to_json(), r#"{"t":"bye","reason":"no-console-user","reclaim":"disconnected"}"#);
    }
}
