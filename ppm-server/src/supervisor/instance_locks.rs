//! The locks that keep PPM to one instance per database (`ppm-instance-locks.ts`, TS 5884e0be4 + 8e4d7e556;
//! `process_lock` says how they hold).
//!
//! - **start** (`start.<db>.lock`): held by whatever is starting PPM — `ppm start`, `ppm restart` recovering a dead
//!   supervisor, and the Windows watchdog run (`__ensure_supervisor__`), which takes it before it even reads
//!   `status.json`. A second starter finds it held and stops. On 09/12/2026 two watchdog runs 12 s apart both decided
//!   PPM was down and both started it.
//! - **supervisor** (`supervisor.<db>.lock`): held by the supervisor for its whole life, taken before it touches
//!   `status.json` or spawns anything. A supervisor that cannot take it exits (or, under systemd or launchd, waits),
//!   so even a start that bypasses the start lock cannot put a second tree on the database. Self-replace hands it
//!   over: the old supervisor lets go right before it spawns the new one, which waits up to `SUPERVISOR_LOCK_WAIT`.
//!
//! Both are per database file, so a `ppm.dev.db` instance never blocks a `ppm-rs.db` one, and ppm-rs's file names
//! never meet PPM 0.27's (`ppm.db`) in a shared `~/.ppm`.
use super::process_lock::{self, HoldResult, ProcessLock};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

/// How long a new supervisor waits for the lock: a self-replace hands it over within this.
pub const SUPERVISOR_LOCK_WAIT: Duration = Duration::from_secs(5);
const STEP: Duration = Duration::from_millis(200);

pub fn start_lock_path(home: &Path, db_file: &str) -> PathBuf {
    home.join(format!("start.{db_file}.lock"))
}

pub fn supervisor_lock_path(home: &Path, db_file: &str) -> PathBuf {
    home.join(format!("supervisor.{db_file}.lock"))
}

/// Takes the start lock without waiting. Held until the returned lock is dropped or the process exits.
pub fn hold_start_lock(home: &Path, db_file: &str) -> HoldResult {
    process_lock::try_hold(&start_lock_path(home, db_file))
}

/// What taking the supervisor lock came to; the lock itself stays with this module for the process's life.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    Held,
    Busy { holder_pid: Option<u32> },
    Error(String),
}

struct Supervisor {
    path: PathBuf,
    lock: Option<ProcessLock>,
}

static SUPERVISOR: Mutex<Option<Supervisor>> = Mutex::new(None);

fn keep(path: PathBuf, r: HoldResult) -> Claim {
    let mut slot = SUPERVISOR.lock().unwrap_or_else(|e| e.into_inner());
    match r {
        HoldResult::Held(lock) => {
            *slot = Some(Supervisor { path, lock: Some(lock) });
            Claim::Held
        }
        HoldResult::Busy { holder_pid } => Claim::Busy { holder_pid },
        HoldResult::Error(e) => Claim::Error(e),
    }
}

/// Takes the supervisor lock for this process's life, waiting `wait` for a handover.
pub async fn claim_supervisor_instance(home: &Path, db_file: &str, wait: Duration) -> Claim {
    let path = supervisor_lock_path(home, db_file);
    let r = process_lock::hold(&path, wait, STEP).await;
    keep(path, r)
}

/// Self-replace: lets go right before the replacement is spawned, so it can take the lock.
pub fn hand_off_supervisor_instance() {
    if let Some(s) = SUPERVISOR.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        s.lock = None;
    }
}

/// Self-replace failed and this supervisor carries on: it takes the lock back, waiting for the replacement it just
/// killed to let go of it. `None` when it never claimed one, or still holds it.
pub async fn reclaim_supervisor_instance(wait: Duration) -> Option<Claim> {
    let path = {
        let slot = SUPERVISOR.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_ref() {
            Some(s) if s.lock.is_none() => s.path.clone(),
            _ => return None,
        }
    };
    let r = process_lock::hold(&path, wait, STEP).await;
    Some(keep(path, r))
}

/// The supervisor holding `db_file`'s lock, when it is a live process under a supervisor's image — the one
/// `ppm stop --kill` must also stop when status.json names another (or none). `None` when nobody holds the lock, the
/// holder is this process, or its pid cannot be confirmed (a pid file left by an earlier holder must never get an
/// unrelated process killed).
pub fn supervisor_lock_holder(home: &Path, db_file: &str) -> Option<u32> {
    let (held, pid) = process_lock::lock_held(&supervisor_lock_path(home, db_file));
    let pid = pid.filter(|&p| held && p != std::process::id())?;
    super::watchdog::is_live_supervisor_image(pid).then_some(pid)
}

#[cfg(test)]
mod tests {
    use super::super::process_lock::tests::{kill_hard, spawn_holder};
    use super::*;

    #[test]
    fn locks_are_per_database_file() {
        let home = Path::new("/h");
        assert_eq!(start_lock_path(home, "ppm-rs.db"), home.join("start.ppm-rs.db.lock"));
        assert_eq!(supervisor_lock_path(home, "ppm.dev.db"), home.join("supervisor.ppm.dev.db.lock"));
        let dir = tempfile::tempdir().unwrap();
        let a = hold_start_lock(dir.path(), "ppm-rs.db");
        assert!(matches!(a, HoldResult::Held(_)));
        assert!(matches!(hold_start_lock(dir.path(), "ppm.dev.db"), HoldResult::Held(_)), "another database is not blocked");
        assert!(matches!(hold_start_lock(dir.path(), "ppm-rs.db"), HoldResult::Busy { .. }));
    }

    /// One test for the module's process-wide slot, so no two tests share it at once.
    #[tokio::test]
    async fn the_supervisor_lock_is_held_handed_over_and_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = supervisor_lock_path(dir.path(), "ppm-rs.db");
        // Another process holds it: a second supervisor is refused after its wait, naming the holder.
        let (child, status) = spawn_holder(&path);
        assert_eq!(status, "held");
        let other = child.id();
        let claim = claim_supervisor_instance(dir.path(), "ppm-rs.db", Duration::from_millis(300)).await;
        assert_eq!(claim, Claim::Busy { holder_pid: Some(other) });
        kill_hard(child);

        assert_eq!(claim_supervisor_instance(dir.path(), "ppm-rs.db", Duration::ZERO).await, Claim::Held);
        assert_eq!(reclaim_supervisor_instance(Duration::ZERO).await, None, "still held: nothing to take back");
        assert!(process_lock::lock_held(&path).0);
        assert_eq!(supervisor_lock_holder(dir.path(), "ppm-rs.db"), None, "this process is never its own stray");

        // Self-replace: let go, the replacement takes it, and when it dies this one takes it back.
        hand_off_supervisor_instance();
        assert!(!process_lock::held_here(&path));
        let (replacement, status) = spawn_holder(&path);
        assert_eq!(status, "held");
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            kill_hard(replacement);
        });
        assert_eq!(reclaim_supervisor_instance(Duration::from_secs(5)).await, Some(Claim::Held));
        killer.join().unwrap();
        assert!(process_lock::held_here(&path));
        hand_off_supervisor_instance();
    }

    #[test]
    fn a_holder_that_is_not_a_supervisor_is_never_named_for_killing() {
        let dir = tempfile::tempdir().unwrap();
        let path = supervisor_lock_path(dir.path(), "ppm-rs.db");
        assert_eq!(supervisor_lock_holder(dir.path(), "ppm-rs.db"), None, "nobody holds it");
        // The holder here is a test binary, not `ppm`/`ppm-server`/`bun`.
        let (child, status) = spawn_holder(&path);
        assert_eq!(status, "held");
        assert_eq!(supervisor_lock_holder(dir.path(), "ppm-rs.db"), None);
        kill_hard(child);
    }
}
