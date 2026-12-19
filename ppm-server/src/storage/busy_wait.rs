//! How a connection to a PPM database waits while another connection holds the write lock.
//!
//! SQLite's own `busy_timeout` handler sleeps longer and longer between looks (100 ms each once it has waited a third
//! of a second), and nothing queues the waiters. When many short writes follow each other — every schedule due at :00
//! and :30 starting its turn in the same second — a waiter that looks every 100 ms keeps finding the lock taken by
//! someone who arrived later, and gives up when its timeout runs out although no single write held the lock long.
//! This handler looks again after a few milliseconds, so a lock that is freed is taken soon after.
//!
//! How long a statement may wait is set per thread, not per connection: work run through `api::db` on Tokio's blocking
//! pool can wait much longer than a call made on an async worker thread, which must not stall the runtime. The time a
//! thread spent waiting is counted too, so a slow database call can say how much of it was waiting for someone else.
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

/// How long a statement waits for the lock on a thread that set nothing else: SQLite's old `busy_timeout`, so a call
/// made on an async worker thread stalls it no longer than before.
pub(crate) const DEFAULT_WAIT: Duration = Duration::from_secs(5);
/// The longest pause between two looks at the lock.
const MAX_PAUSE_MS: u64 = 10;

thread_local! {
    static LIMIT: Cell<Duration> = const { Cell::new(DEFAULT_WAIT) };
    static WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// Installs the handler on `db`. Call it before any pragma or statement: a connection opened while another one is
/// mid-write would otherwise fail in 0 ms (`docs/known-gotchas.md` 124).
pub(crate) fn install(db: &mut rusqlite::Connection) -> rusqlite::Result<()> {
    let mut started: Option<Instant> = None;
    db.busy_handler(Some(move |tries: i32| {
        let now = Instant::now();
        // SQLite counts the calls of one wait from 0; a new count is a new wait.
        if tries == 0 || started.is_none() {
            started = Some(now);
        }
        let waited = now.duration_since(started.unwrap_or(now));
        if waited >= LIMIT.with(Cell::get) {
            started = None;
            return false;
        }
        let pause = Duration::from_millis((tries.max(0) as u64 + 1).min(MAX_PAUSE_MS));
        // Counted as slept, not as asked: a loaded machine oversleeps.
        let slept = Instant::now();
        std::thread::sleep(pause);
        WAITED.with(|w| w.set(w.get() + slept.elapsed()));
        true
    }))
}

/// Runs `f` with this thread's statements waiting at most `limit` for another connection's lock. Answers what `f`
/// answered and how long its statements spent waiting.
pub(crate) fn with_limit<T>(limit: Duration, f: impl FnOnce() -> T) -> (T, Duration) {
    /// Puts the thread's own limit back even when `f` panics: blocking-pool threads are reused.
    struct Restore(Duration);
    impl Drop for Restore {
        fn drop(&mut self) {
            LIMIT.with(|l| l.set(self.0));
        }
    }
    let _restore = Restore(LIMIT.with(|l| l.replace(limit)));
    WAITED.with(|w| w.set(Duration::ZERO));
    let out = f();
    (out, WAITED.with(|w| w.replace(Duration::ZERO)))
}

/// Whether an error message is SQLite saying another connection holds a lock it needed (`SQLITE_BUSY` and its
/// extended codes, `SQLITE_LOCKED`). Such an error changed nothing, so the whole call may be tried again.
pub(crate) fn is_busy_message(message: &str) -> bool {
    message.contains("database is locked") || message.contains("database is busy") || message.contains("database table is locked")
}

/// For tests: another connection takes the write lock of the database at `path` and keeps it for `held`, the way a
/// long write elsewhere would. Answers once the lock is taken; join the handle to know it was given back.
#[cfg(test)]
pub(crate) fn hold_write_lock(path: &std::path::Path, held: Duration) -> std::thread::JoinHandle<()> {
    let path = path.to_path_buf();
    let (taken, is_taken) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        taken.send(()).unwrap();
        std::thread::sleep(held);
        db.execute_batch("COMMIT").unwrap();
    });
    is_taken.recv().unwrap();
    holder
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn pair(dir: &std::path::Path) -> (Connection, Connection) {
        let path = dir.join("t.db");
        let a = Connection::open(&path).unwrap();
        a.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(v INTEGER);").unwrap();
        let mut b = Connection::open(&path).unwrap();
        install(&mut b).unwrap();
        (a, b)
    }

    #[test]
    fn a_write_waits_for_a_lock_that_is_freed_and_counts_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let (holder, waiter) = pair(dir.path());
        holder.execute_batch("BEGIN IMMEDIATE; INSERT INTO t VALUES(1);").unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            holder.execute_batch("COMMIT").unwrap();
        });
        let (done, waited) = with_limit(Duration::from_secs(5), || waiter.execute("INSERT INTO t VALUES(2)", []));
        release.join().unwrap();
        assert_eq!(done.unwrap(), 1);
        assert!(waited >= Duration::from_millis(200), "waited {waited:?}");
        let n: i64 = waiter.query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn a_write_gives_up_at_the_thread_limit_with_a_busy_error() {
        let dir = tempfile::tempdir().unwrap();
        let (holder, waiter) = pair(dir.path());
        holder.execute_batch("BEGIN IMMEDIATE; INSERT INTO t VALUES(1);").unwrap();
        let started = Instant::now();
        let (done, _) = with_limit(Duration::from_millis(250), || waiter.execute("INSERT INTO t VALUES(2)", []));
        let took = started.elapsed();
        let error = done.unwrap_err();
        assert_eq!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy), "{error}");
        assert!(is_busy_message(&error.to_string()), "{error}");
        assert!(took >= Duration::from_millis(250) && took < Duration::from_secs(3), "took {took:?}");
        holder.execute_batch("COMMIT").unwrap();
        // The limit was the call's own: the thread is back to the default.
        assert_eq!(LIMIT.with(Cell::get), DEFAULT_WAIT);
    }

    #[test]
    fn only_lock_errors_count_as_busy() {
        assert!(is_busy_message("database is locked"));
        assert!(is_busy_message("Its turn failed: database is locked."));
        assert!(is_busy_message("database table is locked"));
        assert!(!is_busy_message("UNIQUE constraint failed: t.v"));
        assert!(!is_busy_message("no such table: t"));
    }
}
