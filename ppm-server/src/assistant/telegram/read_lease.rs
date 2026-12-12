//! The right to read one Telegram bot's updates, held by one process on this machine at a time
//! (`assistant-telegram-read-lease.ts`, `process-lock.ts`).
//!
//! Telegram gives an unconfirmed update to every reader, so two PPMs reading one bot (two servers started side by side
//! after a reboot, or this server beside TS 0.27 during a switch) each ran every message, and the user got two
//! answers. The lease is keyed by the bot's id, not by database: `ppm.db` and `ppm.dev.db` reading one bot would
//! answer twice just the same.
//!
//! It is a SQLite file held under `BEGIN EXCLUSIVE`: SQLite takes the OS file lock (`LockFileEx` on Windows, `fcntl`
//! elsewhere), which belongs to the process and dies with it, so a crash or a kill releases it and the next reader takes
//! over within one retry. Nothing is written to the file, so a full disk does not stop it being taken once it exists.
use rusqlite::Connection;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

/// Locks this process holds, by path: a second holder in the same process is refused too.
static HELD: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

/// A held lock; dropping it releases it.
pub(crate) struct ProcessLock {
    path: PathBuf,
    conn: Option<Connection>,
}

impl Drop for ProcessLock {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = conn.execute_batch("ROLLBACK");
            drop(conn);
        }
        HELD.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.path);
    }
}

pub(crate) enum Hold {
    Held(ProcessLock),
    /// Another holder has it; the pid it wrote beside the file, when readable.
    Busy(Option<u32>),
    /// The file could not be opened or locked for another reason (no such folder, no permission).
    Error(String),
}

fn pid_file(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(".pid");
    PathBuf::from(p)
}

fn holder_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(pid_file(path)).ok()?.trim().parse().ok().filter(|p| *p > 0)
}

/// Takes the lock at `path` without waiting (`tryHoldProcessLock`).
pub(crate) fn try_hold(path: &Path) -> Hold {
    let file = path.to_path_buf();
    if HELD.lock().unwrap_or_else(|e| e.into_inner()).contains(&file) {
        return Hold::Busy(Some(std::process::id()));
    }
    // Create the folder only when it is missing: mkdir on an existing read-only folder fails on Windows.
    if let Some(dir) = file.parent().filter(|d| !d.exists()) {
        if let Err(e) = std::fs::create_dir_all(dir) {
            return Hold::Error(e.to_string());
        }
    }
    let conn = match Connection::open(&file) {
        Ok(c) => c,
        Err(e) => return Hold::Error(e.to_string()),
    };
    if let Err(e) = conn.busy_timeout(std::time::Duration::ZERO).and_then(|()| conn.execute_batch("BEGIN EXCLUSIVE")) {
        let busy = matches!(
            e.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        );
        return if busy { Hold::Busy(holder_pid(&file)) } else { Hold::Error(e.to_string()) };
    }
    // Only for the message a refused process prints; the lock itself never reads it.
    let _ = std::fs::write(pid_file(&file), std::process::id().to_string());
    HELD.lock().unwrap_or_else(|e| e.into_inner()).insert(file.clone());
    Hold::Held(ProcessLock { path: file, conn: Some(conn) })
}

/// `<ppm dir>/telegram-bot-<id>.lock` (`telegramLeasePath`).
pub(crate) fn lease_path(dir: &Path, bot_id: &str) -> PathBuf {
    let digits: String = bot_id.chars().filter(char::is_ascii_digit).collect();
    dir.join(format!("telegram-bot-{digits}.lock"))
}

/// One bot's read lease (`telegramReadLease`).
pub(crate) struct ReadLease {
    path: PathBuf,
    lock: Mutex<Option<ProcessLock>>,
    holder: Mutex<Option<u32>>,
}

impl ReadLease {
    pub(crate) fn new(dir: &Path, bot_id: &str) -> Self {
        Self { path: lease_path(dir, bot_id), lock: Mutex::new(None), holder: Mutex::new(None) }
    }
    /// Takes the lease, or finds it already taken by this reader. False while another holds it. A file that cannot be
    /// locked at all (no permission, an odd folder) reads as held: reading as before beats never reading.
    pub(crate) fn hold(&self) -> bool {
        let mut lock = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if lock.is_some() {
            return true;
        }
        match try_hold(&self.path) {
            Hold::Held(l) => {
                *lock = Some(l);
                *self.holder.lock().unwrap_or_else(|e| e.into_inner()) = None;
                true
            }
            Hold::Busy(pid) => {
                *self.holder.lock().unwrap_or_else(|e| e.into_inner()) = pid;
                false
            }
            Hold::Error(e) => {
                log_warn!("telegram", "could not lock {}: {e}; reading this bot anyway", self.path.display());
                true
            }
        }
    }
    pub(crate) fn release(&self) {
        self.lock.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    /// Who holds it, for the message, when known.
    pub(crate) fn holder(&self) -> Option<u32> {
        *self.holder.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `process-lock.test.ts` / `ppm-instance-locks.test.ts`: one holder at a time, released when dropped, and a
    /// second reader of the same bot waits while another of another bot reads at once.
    #[test]
    fn one_reader_per_bot_until_it_lets_go() {
        let dir = tempfile::tempdir().unwrap();
        let first = ReadLease::new(dir.path(), "123:abc");
        let second = ReadLease::new(dir.path(), "123");
        let other_bot = ReadLease::new(dir.path(), "456");
        assert_eq!(lease_path(dir.path(), "123:abc"), dir.path().join("telegram-bot-123.lock"));
        assert!(first.hold());
        assert!(first.hold(), "the holder holds it still");
        assert!(!second.hold(), "a second reader of the same bot waits");
        assert_eq!(second.holder(), Some(std::process::id()));
        assert!(other_bot.hold(), "another bot is read at once");
        first.release();
        assert!(second.hold(), "the next reader takes over once the first lets go");
    }
}
