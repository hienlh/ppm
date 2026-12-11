//! A lock one process holds for as long as it runs, released by the OS the moment it exits — a crash,
//! `taskkill /F` and SIGKILL included (`process-lock.ts`, TS 5884e0be4). It is a SQLite file held under
//! `BEGIN EXCLUSIVE`: SQLite takes the OS file lock (`LockFileEx` on Windows, `fcntl` elsewhere), which belongs to the
//! process and dies with it.
//!
//! Why not a pid file: `.start-lock` was one, and on 09/12/2026 two starts racing after a reboot both took it. A pid
//! file cannot tell "empty because the other side has not written its pid yet" or "names a pid that died at the
//! reboot" from "free", so both sides went ahead and PPM ran twice on one database (every Telegram message answered
//! twice).
//!
//! A second holder inside the process that holds a lock is refused too (`held_here` is how a caller asks whether it
//! is itself the holder). Nothing is ever written to the file: an exclusive lock on an empty database creates no
//! journal, so a full disk does not stop a lock from being taken once the file exists.
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

/// Locks this process holds, by absolute path.
static HELD: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

fn held_set() -> std::sync::MutexGuard<'static, HashSet<PathBuf>> {
    HELD.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug)]
pub enum HoldResult {
    Held(ProcessLock),
    /// Another holder has it; `holder_pid` is what it wrote beside the file, when readable.
    Busy { holder_pid: Option<u32> },
    /// The file could not be opened or locked for another reason (no such folder, no permission, a folder there).
    Error(String),
}

/// The lock, released when dropped (or by the OS when the process ends).
#[derive(Debug)]
pub struct ProcessLock {
    path: PathBuf,
    conn: Option<Connection>,
}

impl ProcessLock {
    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ProcessLock {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = conn.execute_batch("ROLLBACK");
            let _ = conn.close();
        }
        held_set().remove(&self.path);
    }
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn pid_file_of(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".pid");
    PathBuf::from(s)
}

fn read_holder_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(pid_file_of(path)).ok()?.trim().parse::<u32>().ok().filter(|&p| p > 0)
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(e.sqlite_error_code(), Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

/// Takes the lock at `path` without waiting.
pub fn try_hold(path: &Path) -> HoldResult {
    let file = absolute(path);
    if held_set().contains(&file) {
        return HoldResult::Busy { holder_pid: Some(std::process::id()) };
    }
    if let Some(dir) = file.parent() {
        if !dir.exists() {
            if let Err(e) = std::fs::create_dir_all(dir) {
                return HoldResult::Error(e.to_string());
            }
        }
    }
    let opened = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE)
        .and_then(|c| {
            // rusqlite waits 5 s on a busy file by default; a lock that is held must answer at once.
            c.busy_timeout(Duration::ZERO)?;
            c.execute_batch("BEGIN EXCLUSIVE")?;
            Ok(c)
        });
    let conn = match opened {
        Ok(c) => c,
        Err(e) if is_busy(&e) => return HoldResult::Busy { holder_pid: read_holder_pid(&file) },
        Err(e) => return HoldResult::Error(e.to_string()),
    };
    // Only for the message a refused process prints; the lock itself never reads it.
    let _ = std::fs::write(pid_file_of(&file), std::process::id().to_string());
    held_set().insert(file.clone());
    HoldResult::Held(ProcessLock { path: file, conn: Some(conn) })
}

/// Takes the lock, retrying every `step` until `wait` has passed.
pub async fn hold(path: &Path, wait: Duration, step: Duration) -> HoldResult {
    let until = Instant::now() + wait;
    loop {
        let r = try_hold(path);
        let now = Instant::now();
        if !matches!(r, HoldResult::Busy { .. }) || now >= until {
            return r;
        }
        tokio::time::sleep(step.min(until - now)).await;
    }
}

/// Whether this process holds the lock at `path`.
pub fn held_here(path: &Path) -> bool {
    held_set().contains(&absolute(path))
}

/// Whether some process holds the lock now (this one included), and the holder's pid when known. Probing takes the
/// lock for an instant, so a holder that is just starting may see it busy once: every holder that can race a probe
/// (the supervisor) retries for a few seconds.
pub fn lock_held(path: &Path) -> (bool, Option<u32>) {
    if held_here(path) {
        return (true, Some(std::process::id()));
    }
    match try_hold(path) {
        HoldResult::Held(lock) => {
            drop(lock);
            (false, None)
        }
        HoldResult::Busy { holder_pid } => (true, holder_pid),
        HoldResult::Error(_) => (false, None),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    const HOLDER_ENV: &str = "PPM_TEST_PROCESS_LOCK_HOLD";
    /// When set (ms since the epoch), the child waits for that instant before asking, so several ask at once, and then
    /// asks through `hold` for `RACE_WAIT`, as the supervisor does: under `BEGIN EXCLUSIVE` with no busy timeout (TS's
    /// `process-lock.ts` too) every racer can find another's shared lock in its way, so a single `try_hold` each may
    /// leave all of them busy (ppm/113).
    const AT_ENV: &str = "PPM_TEST_PROCESS_LOCK_AT";
    const RACE_WAIT: Duration = Duration::from_secs(3);

    /// Run by `spawn_holder` in a child test process: takes the lock named in the environment, says so, and keeps it
    /// until killed.
    #[test]
    #[ignore = "a child process of the cross-process lock tests"]
    fn lock_holder_child() {
        let Some(path) = std::env::var_os(HOLDER_ENV) else { return };
        let at = std::env::var(AT_ENV).ok().and_then(|v| v.parse::<u128>().ok());
        let answer = match at {
            Some(at) => {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
                std::thread::sleep(Duration::from_millis(at.saturating_sub(now) as u64));
                let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
                rt.block_on(hold(Path::new(&path), RACE_WAIT, Duration::from_millis(50)))
            }
            None => try_hold(Path::new(&path)),
        };
        match answer {
            HoldResult::Held(lock) => {
                println!("LOCK-STATUS held {}", std::process::id());
                std::thread::sleep(Duration::from_secs(120));
                drop(lock);
            }
            HoldResult::Busy { .. } => println!("LOCK-STATUS busy"),
            HoldResult::Error(e) => println!("LOCK-STATUS error {e}"),
        }
    }

    fn start_holder(path: &Path, at: Option<u128>) -> Child {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "supervisor::process_lock::tests::lock_holder_child", "--ignored", "--nocapture", "--test-threads=1"])
            .env(HOLDER_ENV, path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(at) = at {
            cmd.env(AT_ENV, at.to_string());
        }
        cmd.spawn().unwrap()
    }

    /// Another process holding the lock at `path`; returns once it answered (`held`, `busy` or `error`).
    pub(crate) fn spawn_holder(path: &Path) -> (Child, String) {
        let mut child = start_holder(path, None);
        let status = holder_status(&mut child);
        (child, status)
    }

    fn holder_status(child: &mut Child) -> String {
        let out = child.stdout.take().unwrap();
        let status = BufReader::new(out)
            .lines()
            .map_while(Result::ok)
            .find_map(|l| l.split_once("LOCK-STATUS ").map(|(_, s)| s.split_whitespace().next().unwrap_or("").to_owned()))
            .unwrap_or_default();
        status
    }

    pub(crate) fn kill_hard(mut child: Child) {
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn refuses_a_second_process_while_one_holds_it_and_names_the_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.lock");
        let (child, status) = spawn_holder(&path);
        assert_eq!(status, "held");
        let pid = child.id();
        assert!(matches!(try_hold(&path), HoldResult::Busy { holder_pid: Some(p) } if p == pid));
        assert_eq!(lock_held(&path), (true, Some(pid)));
        kill_hard(child);
    }

    #[test]
    fn is_free_again_the_moment_its_holder_is_killed_hard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.lock");
        let (child, status) = spawn_holder(&path);
        assert_eq!(status, "held");
        kill_hard(child);
        assert!(matches!(try_hold(&path), HoldResult::Held(_)));
    }

    #[test]
    fn is_taken_by_exactly_one_of_several_processes_asking_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.lock");
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() + 1_500;
        let mut racers: Vec<Child> = (0..4).map(|_| start_holder(&path, Some(at))).collect();
        let answers: Vec<String> = racers.iter_mut().map(holder_status).collect();
        for c in racers {
            kill_hard(c);
        }
        let held = answers.iter().filter(|s| *s == "held").count();
        let busy = answers.iter().filter(|s| *s == "busy").count();
        assert_eq!((held, busy), (1, 3));
    }

    #[test]
    fn excludes_a_second_holder_inside_the_process_that_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("d.lock");
        let first = try_hold(&path);
        assert!(matches!(first, HoldResult::Held(_)));
        assert!(matches!(try_hold(&path), HoldResult::Busy { .. }));
        assert!(held_here(&path));
        drop(first);
        assert!(!held_here(&path));
        assert!(matches!(try_hold(&path), HoldResult::Held(_)));
    }

    #[test]
    fn is_not_fooled_by_a_holder_file_left_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("e.lock");
        // What the old `.start-lock` treated as proof: a pid file, here naming a live process.
        std::fs::write(pid_file_of(&path), std::process::id().to_string()).unwrap();
        assert!(matches!(try_hold(&path), HoldResult::Held(_)));
    }

    #[test]
    fn a_path_it_cannot_lock_is_an_error_not_held_by_someone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a-folder.lock");
        std::fs::create_dir(&path).unwrap();
        assert!(matches!(try_hold(&path), HoldResult::Error(_)));
        assert!(!lock_held(&path).0);
    }

    #[tokio::test]
    async fn waits_for_a_holder_that_lets_go() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.lock");
        let (child, status) = spawn_holder(&path);
        assert_eq!(status, "held");
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            kill_hard(child);
        });
        let t0 = Instant::now();
        let r = hold(&path, Duration::from_secs(5), Duration::from_millis(100)).await;
        assert!(matches!(r, HoldResult::Held(_)));
        assert!(t0.elapsed() >= Duration::from_millis(300));
        killer.join().unwrap();
    }
}
