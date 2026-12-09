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

/// What the machine's own screen shows, for the lock after a reclaim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleLock {
    /// Someone's session is on the console and Windows says it is locked.
    Locked,
    /// Someone's session is on the console, unlocked (or its lock state cannot be read).
    Unlocked,
    /// Nobody is signed in at the console: nothing there to lock.
    Nobody,
}

/// How often the lock is sent again until Windows says the console is locked: a lock asked for
/// while a UAC prompt or the Ctrl+Alt+Del screen is up, or while no worker is attached, is dropped.
pub const LOCK_RETRY: Duration = Duration::from_secs(3);
/// Past this, the watch gives up sending the lock (and says so in the log).
pub const LOCK_GIVE_UP: Duration = Duration::from_secs(30 * 60);

/// How the watch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchEnd {
    /// Windows says the console is locked, or nobody is signed in there any more.
    Locked,
    /// The service is stopping: the stop path locks before the worker ends (`lock_before_stop`).
    Stopping,
    /// The lock never took within `LOCK_GIVE_UP`.
    GaveUp,
}

/// How long a "locked" reading must hold, after the lock was sent twice, before it is believed
/// when no "unlocked" reading was ever seen (see `watch_until_unwatched`).
pub const LOCKED_BELIEVED_AFTER: Duration = Duration::from_secs(10);

/// Watches the console a reclaim unlocked until it is locked again. First waits until no viewer
/// has been connected for `grace` (zero: at once, as after a restart that found the marker), then
/// sends the lock every `retry` until Windows says the console is locked or nobody is there.
/// Returns early, sending nothing more, when the service is stopping. Runs on its own thread.
///
/// A "locked" reading is not believed by itself: Windows may still report the session as an RDP
/// disconnect left it (locked) right after a reclaim brought it back unlocked. It counts once an
/// "unlocked" reading was seen since the watch began, or, when none ever was, once the lock was
/// sent at least twice and the reading stayed "locked" for `LOCKED_BELIEVED_AFTER`.
#[allow(clippy::too_many_arguments)]
pub fn watch_until_unwatched(viewer_connected: &dyn Fn() -> bool, console: &dyn Fn() -> ConsoleLock, lock: &dyn Fn(), clock: &Clock, stopping: &dyn Fn() -> bool, log: &dyn Fn(&str), grace: Duration, poll: Duration, retry: Duration) -> WatchEnd {
    let mut seen_unlocked = false;
    let mut unwatched_since: Option<u64> = None;
    while !grace.is_zero() {
        if stopping() {
            return WatchEnd::Stopping;
        }
        if console() == ConsoleLock::Unlocked {
            seen_unlocked = true;
        }
        let now = clock();
        if viewer_connected() {
            unwatched_since = None;
        } else if now.saturating_sub(*unwatched_since.get_or_insert(now)) >= grace.as_millis() as u64 {
            break;
        }
        std::thread::sleep(poll);
    }
    let started = clock();
    let mut sent = 0u32;
    let mut first_sent: Option<u64> = None;
    let mut locked_since: Option<u64> = None;
    loop {
        let now = clock();
        match console() {
            ConsoleLock::Nobody => {
                log("relay: nobody is signed in at the console any more: nothing left to lock");
                return WatchEnd::Locked;
            }
            ConsoleLock::Unlocked => {
                seen_unlocked = true;
                locked_since = None;
            }
            ConsoleLock::Locked => {
                let held = now.saturating_sub(*locked_since.get_or_insert(now));
                let believed = seen_unlocked || (sent >= 2 && first_sent.is_some_and(|t| now.saturating_sub(t) >= LOCKED_BELIEVED_AFTER.as_millis() as u64) && held >= LOCKED_BELIEVED_AFTER.as_millis() as u64);
                if believed {
                    if sent > 0 {
                        log(&format!("relay: the console is locked again after the reclaim ({sent} lock request(s))"));
                    } else {
                        log("relay: the console was locked again (by the viewer's Lock) after the reclaim");
                    }
                    return WatchEnd::Locked;
                }
            }
        }
        if stopping() {
            return WatchEnd::Stopping;
        }
        if now.saturating_sub(started) >= LOCK_GIVE_UP.as_millis() as u64 {
            log("relay: the console did not lock within 30 minutes after the reclaim: giving up");
            return WatchEnd::GaveUp;
        }
        if sent == 0 {
            log("relay: no viewer after a reclaim: locking the console");
        }
        lock();
        sent += 1;
        first_sent.get_or_insert(now);
        std::thread::sleep(retry);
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
/// session on (`None` after a `bye`) and whether Windows was told to move a session: then the
/// console is locked again later, even when the session showed too late for this connection.
pub fn take_reclaim(link: &mut dyn FrameLink, mut g: Grant, gate: &Gatekeeper, clock: &Clock, log: &dyn Fn(&str), limiter: &Mutex<ReclaimLimiter>, host: &dyn ReclaimHost) -> (Option<Grant>, bool) {
    let end = |link: &mut dyn FrameLink, g: &mut Grant, reason: ByeReason| {
        let _ = link.send(&seal_json(&mut g.sealer, &ServiceMsg::Bye { reason }));
        gate.connection_closed(g, clock());
    };
    let frame = match link.recv(RECLAIM_WITHIN) {
        Ok(Some(f)) => f,
        _ => {
            log("relay: no reclaim after the sign-in that announced one");
            end(link, &mut g, ByeReason::Timeout);
            return (None, false);
        }
    };
    if !matches!(session_loop::open(&mut g, &frame), Ok(ViewerMsg::Reclaim {})) {
        log("relay: the first message after a reclaim sign-in was not reclaim");
        end(link, &mut g, ByeReason::Protocol);
        return (None, false);
    }
    let who = short_id(&g.ticket.credential_id).to_string();
    if g.resumed {
        log(&format!("relay: passkey {who} asked to bring the session back on a resumed connection: refused, it needs a fresh scan"));
        end(link, &mut g, ByeReason::ReclaimFailed);
        return (None, false);
    }
    if host.client_at_console() {
        log(&format!("relay: passkey {who} asked to bring the session back, and it already is on the console"));
        return (Some(g), false);
    }
    if !gate.holds(&g) {
        log(&format!("relay: passkey {who} asked to bring the session back, but a newer sign-in replaced it"));
        end(link, &mut g, ByeReason::Replaced);
        return (None, false);
    }
    if let Err(why) = host.ready() {
        log(&format!("relay: passkey {who} asked to bring the session back: refused ({why})"));
        end(link, &mut g, ByeReason::ReclaimFailed);
        return (None, false);
    }
    if let Err(why) = limiter.lock().unwrap_or_else(|e| e.into_inner()).try_take(clock()) {
        log(&format!("relay: passkey {who} asked to bring the session back: refused ({why})"));
        end(link, &mut g, ByeReason::ReclaimFailed);
        return (None, false);
    }
    log(&format!("relay: passkey {who} brings the user's session back to the console"));
    if let Err(e) = host.bring_back() {
        log(&format!("relay: bringing the session back failed: {e}"));
        end(link, &mut g, ByeReason::ReclaimFailed);
        return (None, false);
    }
    let until = Instant::now() + BACK_WITHIN;
    while !host.client_at_console() {
        if Instant::now() >= until {
            log("relay: the session did not show on the console within 10 s");
            end(link, &mut g, ByeReason::ReclaimFailed);
            return (None, true);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    log("relay: the user's session is back on the console");
    (Some(g), true)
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

    /// A fake machine for the watch: a clock moving 1 s per reading, whether a viewer is
    /// connected (by reading number), and a console that locks after `drops` lock requests were
    /// lost (a UAC prompt, a worker restarting).
    struct Machine {
        now: std::sync::Arc<std::sync::atomic::AtomicU64>,
        sent: std::sync::atomic::AtomicU32,
        drops: u32,
    }

    impl Machine {
        fn new(drops: u32) -> Self {
            Self { now: Default::default(), sent: Default::default(), drops }
        }
        fn clock(&self) -> impl Fn() -> u64 + Send + Sync + 'static {
            let now = self.now.clone();
            move || now.fetch_add(1_000, std::sync::atomic::Ordering::SeqCst)
        }
        fn console(&self) -> ConsoleLock {
            if self.sent.load(std::sync::atomic::Ordering::SeqCst) > self.drops { ConsoleLock::Locked } else { ConsoleLock::Unlocked }
        }
        fn lock(&self) {
            self.sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        fn sent(&self) -> u32 {
            self.sent.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    fn watch(m: &Machine, connected: &dyn Fn() -> bool, stopping: &dyn Fn() -> bool, grace: Duration) -> (WatchEnd, Vec<String>) {
        let lines = Mutex::new(Vec::new());
        let clock = m.clock();
        let end = watch_until_unwatched(connected, &|| m.console(), &|| m.lock(), &clock, stopping, &|l| lines.lock().unwrap().push(l.to_string()), grace, Duration::ZERO, Duration::ZERO);
        (end, lines.into_inner().unwrap())
    }

    #[test]
    fn nothing_is_locked_while_a_viewer_is_connected_or_back_within_the_grace() {
        let m = Machine::new(0);
        let readings = std::sync::atomic::AtomicU32::new(0);
        // Connected for 30 readings, dropped for 10 (under the 20 s grace), back for 30, then gone.
        let connected = || { let r = readings.fetch_add(1, std::sync::atomic::Ordering::SeqCst); r < 30 || (40..70).contains(&r) };
        let (end, _) = watch(&m, &connected, &|| false, LOCK_AFTER_UNWATCHED);
        assert_eq!(end, WatchEnd::Locked);
        assert_eq!(m.sent(), 1, "locked once, only after the last viewer stayed away for the whole grace");
        assert!(readings.load(std::sync::atomic::Ordering::SeqCst) > 85, "the 10 s drop did not start the lock");
    }

    #[test]
    fn a_lock_that_is_dropped_is_sent_again_until_windows_says_locked() {
        let m = Machine::new(3); // three lost on a UAC prompt
        let (end, lines) = watch(&m, &|| false, &|| false, LOCK_AFTER_UNWATCHED);
        assert_eq!(end, WatchEnd::Locked);
        assert_eq!(m.sent(), 4);
        assert!(lines.iter().any(|l| l.contains("locked again after the reclaim (4 lock request(s))")), "{lines:?}");
    }

    #[test]
    fn a_console_left_empty_gets_no_lock() {
        let m = Machine::new(0);
        let clock = m.clock();
        let end = watch_until_unwatched(&|| false, &|| ConsoleLock::Nobody, &|| m.lock(), &clock, &|| false, &|_| {}, LOCK_AFTER_UNWATCHED, Duration::ZERO, Duration::ZERO);
        assert_eq!(end, WatchEnd::Locked);
        assert_eq!(m.sent(), 0);
    }

    #[test]
    fn a_locked_reading_left_over_from_the_rdp_disconnect_is_not_believed_by_itself() {
        // Windows keeps reporting the session as the RDP disconnect left it: locked, all along.
        let m = Machine::new(0);
        let clock = m.clock();
        let lines = Mutex::new(Vec::<String>::new());
        let end = watch_until_unwatched(&|| false, &|| ConsoleLock::Locked, &|| m.lock(), &clock, &|| false, &|l| lines.lock().unwrap().push(l.to_string()), LOCK_AFTER_UNWATCHED, Duration::ZERO, Duration::ZERO);
        assert_eq!(end, WatchEnd::Locked);
        assert!(m.sent() >= 2, "the lock is still sent, twice at least, before the reading is believed: {}", m.sent());
        // Once an unlocked reading was seen, a locked one is believed at once (the viewer's own Lock).
        let m2 = Machine::new(0);
        let readings = std::sync::atomic::AtomicU32::new(0);
        let console = || if readings.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 3 { ConsoleLock::Unlocked } else { ConsoleLock::Locked };
        let clock2 = m2.clock();
        let end = watch_until_unwatched(&|| false, &console, &|| m2.lock(), &clock2, &|| false, &|_| {}, LOCK_AFTER_UNWATCHED, Duration::ZERO, Duration::ZERO);
        assert_eq!(end, WatchEnd::Locked);
        assert_eq!(m2.sent(), 0, "locked by the viewer before it left: nothing more to send");
    }

    #[test]
    fn a_stopping_service_leaves_the_lock_to_the_stop_path() {
        let m = Machine::new(0);
        let (end, _) = watch(&m, &|| true, &|| true, LOCK_AFTER_UNWATCHED);
        assert_eq!(end, WatchEnd::Stopping);
        assert_eq!(m.sent(), 0, "the stop path locks before the worker ends");
    }

    #[test]
    fn a_restart_that_found_the_marker_locks_at_once_and_a_lock_that_never_takes_gives_up() {
        let m = Machine::new(u32::MAX);
        let (end, lines) = watch(&m, &|| true, &|| false, Duration::ZERO);
        assert_eq!(end, WatchEnd::GaveUp, "zero grace: locks even with a viewer connected");
        assert!(m.sent() > 0);
        assert!(lines.iter().any(|l| l.contains("giving up")));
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
