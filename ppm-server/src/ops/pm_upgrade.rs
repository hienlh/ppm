//! Upgrading an npm or bun install on Windows.
//!
//! A package manager replaces the platform package's folder as a whole, and Windows will not delete a folder whose
//! `ppm.exe` runs: the supervisor, the edge forwarder and the server all run from it, and the server's Claude CLIs
//! from the SDK's folder beside it. So on Windows the install cannot run while PPM does:
//! 1. the server only records what to install ([`write_pending`]) and asks the supervisor for the upgrade;
//! 2. the supervisor stops the server, copies its own binary out of the package (`<home>/upgrade/`), starts that copy
//!    detached as `__pm_upgrade__ <record>`, stops the edge and exits ([`hand_over`]);
//! 3. the helper waits for every PPM process it was named to exit, runs the install with the package manager that made
//!    it, checks the platform package now says the new version, and starts the supervisor again with its own
//!    arguments. When the install fails it installs the version it came from, so PPM comes back either way
//!    ([`run_helper`]).
//!
//! Every step is logged in `ppm.log`. The public address is down for the length of the install (a quick tunnel's
//! address changes; a named tunnel comes back as it was).
use super::upgrade::NpmInstall;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const RECORD: &str = ".upgrade-pm.json";
/// How long the helper waits for the PPM processes it was named to exit before stopping them itself.
const EXIT_WAIT: Duration = Duration::from_secs(60);
/// How long a pending install stays good. The supervisor hands it over within seconds of the server writing it; one
/// older than this was left by a signal that did nothing or a hand-over that failed, and a later self-replace (a memory
/// recycle) must not run it then, when the user may have upgraded by hand since.
const RECORD_TTL_MS: i64 = 30 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Record {
    /// `npm` or `bun`.
    pub method: String,
    /// npm's prefix, or bun's root (`BUN_INSTALL`).
    pub location: PathBuf,
    pub package: String,
    /// The platform package's `ppm.exe`, whose `package.json` says which version is installed.
    pub exe: PathBuf,
    pub from: String,
    pub to: String,
    /// The supervisor's arguments, to start it again (set by the supervisor).
    #[serde(default)]
    pub argv: Vec<String>,
    /// The processes that must have exited before the install, each with its birth (`ProcessBirth::encode`), so a PID
    /// reused by another process is never waited for or stopped (set by the supervisor).
    #[serde(default)]
    pub wait_for: Vec<Waited>,
    /// When the server wrote it (ms since the epoch); 0 in a record from before this field, which counts as stale.
    #[serde(default)]
    pub at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Waited {
    pub pid: u32,
    pub birth: String,
}

/// The process `w` names, while it is still that process.
fn still_running(w: &Waited) -> Option<crate::platform::PinnedProcess> {
    let p = crate::platform::PinnedProcess::open(crate::platform::ProcessId::from_raw(w.pid as i32)?)?;
    (p.birth().encode() == w.birth).then_some(p)
}

impl Record {
    fn install(&self) -> Result<NpmInstall, String> {
        match self.method.as_str() {
            "npm" => Ok(NpmInstall::Npm { prefix: self.location.clone() }),
            "bun" => Ok(NpmInstall::Bun { root: self.location.clone() }),
            other => Err(format!("unknown package manager {other:?}")),
        }
    }
}

fn record_path(home: &Path) -> PathBuf {
    home.join(RECORD)
}

fn read(path: &Path) -> Option<Record> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write(path: &Path, rec: &Record) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(rec).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, body).and_then(|_| fs::rename(&tmp, path)).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Step 1, in the server: what the helper will install.
pub(crate) fn write_pending(home: &Path, install: &NpmInstall, exe: &Path, package: &str, from: &str, to: &str) -> Result<(), String> {
    let (method, location) = match install {
        NpmInstall::Npm { prefix } => ("npm", prefix.clone()),
        NpmInstall::Bun { root } => ("bun", root.clone()),
    };
    let rec = Record {
        method: method.into(),
        location,
        package: package.into(),
        exe: exe.to_path_buf(),
        from: from.into(),
        to: to.into(),
        argv: Vec::new(),
        wait_for: Vec::new(),
        at_ms: crate::supervisor::start_reason::now_ms(),
    };
    write(&record_path(home), &rec)
}

/// Why a pending install must not run now, or `None` when it may: it was written by another version than the one
/// running (the user has upgraded or gone back since), it is older than [`RECORD_TTL_MS`], or it is not an upgrade.
fn stale_reason(rec: &Record, now_ms: i64, running: &str) -> Option<String> {
    if rec.from != running {
        return Some(format!("it was written by v{}, and v{running} runs now", rec.from));
    }
    if rec.at_ms <= 0 || now_ms.saturating_sub(rec.at_ms) > RECORD_TTL_MS {
        return Some("it is older than 30 minutes".into());
    }
    if super::upgrade::compare_semver(&rec.from, &rec.to) >= 0 {
        return Some(format!("v{} is not newer than v{}", rec.to, rec.from));
    }
    None
}

/// Drops a pending install nothing will run (its supervisor could not be told). True when there was one.
pub(crate) fn drop_pending(home: &Path) -> bool {
    fs::remove_file(record_path(home)).is_ok()
}

/// Step 2, in the supervisor with its server stopped: when an install is pending, starts the helper and returns
/// `Ok(true)`; the caller then stops the edge and exits. `Ok(false)` when nothing is pending.
pub(crate) fn hand_over(home: &Path, own_exe: &Path, argv: &[String], wait_for: &[u32]) -> Result<bool, String> {
    let path = record_path(home);
    let Some(rec) = read(&path) else { return Ok(false) };
    if let Some(why) = stale_reason(&rec, crate::supervisor::start_reason::now_ms(), super::upgrade::VERSION) {
        log(home, "WARN", &format!("dropped a pending install of v{}: {why}", rec.to));
        let _ = fs::remove_file(&path);
        return Ok(false);
    }
    // A hand-over that fails leaves nothing behind: a later self-replace never runs this install.
    let started = start_helper(home, &path, rec, own_exe, argv, wait_for);
    if started.is_err() {
        let _ = fs::remove_file(&path);
    }
    started
}

fn start_helper(home: &Path, path: &Path, mut rec: Record, own_exe: &Path, argv: &[String], wait_for: &[u32]) -> Result<bool, String> {
    rec.argv = argv.to_vec();
    rec.wait_for = wait_for
        .iter()
        .filter_map(|&pid| {
            let p = crate::platform::PinnedProcess::open(crate::platform::ProcessId::from_raw(pid as i32)?)?;
            Some(Waited { pid, birth: p.birth().encode() })
        })
        .collect();
    write(path, &rec)?;
    let dir = home.join("upgrade");
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    // Copies left by earlier upgrades (each about the size of PPM itself) go first, as far as they can.
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            if e.file_name().to_string_lossy().starts_with("ppm-upgrader-") {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    let helper = dir.join(format!("ppm-upgrader-{}.exe", rec.to));
    fs::copy(own_exe, &helper).map_err(|e| format!("cannot copy the upgrader: {e}"))?;
    let mut cmd = std::process::Command::new(&helper);
    cmd.arg("__pm_upgrade__").arg(path).current_dir(home).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    cmd.spawn().map_err(|e| format!("cannot start the upgrader: {e}"))?;
    Ok(true)
}

fn log(home: &Path, level: &str, msg: &str) {
    crate::supervisor::write_log_line(home, level, &format!("[pm-upgrade] {msg}"));
}

fn wait_gone(waited: &[Waited], limit: Duration) -> Vec<Waited> {
    let deadline = Instant::now() + limit;
    loop {
        let left: Vec<Waited> = waited.iter().filter(|w| still_running(w).is_some()).cloned().collect();
        if left.is_empty() || Instant::now() >= deadline {
            return left;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The folders the package manager will replace that a process may run from: the platform package's (`ppm.exe`,
/// `ppm-walk.exe`) and the Claude CLI's.
fn package_folders(exe: &Path) -> Vec<PathBuf> {
    let dir = exe.parent().map(Path::to_path_buf);
    let cli = dir.as_deref().and_then(crate::app_files::bundled_claude_cli_from).and_then(|c| c.parent().map(Path::to_path_buf));
    dir.into_iter().chain(cli).collect()
}

/// Keeps `status.json` saying `upgrading` while the install runs, so the `\PPM` task's watchdog (which waits only while
/// that state is recent) does not start PPM again in the middle of it. Stops when the returned flag is set.
fn keep_upgrading_fresh(home: &Path) -> (std::sync::Arc<std::sync::atomic::AtomicBool>, std::thread::JoinHandle<()>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let (flag, home) = (done.clone(), home.to_path_buf());
    let handle = std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            let _ = crate::network::supervisor_state::update_status_if_exists(&home, |s| {
                s.insert("state".into(), serde_json::Value::from("upgrading"));
            });
            for _ in 0..60 {
                if flag.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    });
    (done, handle)
}

/// Starts the supervisor again with the arguments it ran with, detached, from the PPM folder.
fn restart(home: &Path, argv: &[String]) -> Result<(), String> {
    let (program, args) = argv.split_first().ok_or("no supervisor arguments were recorded")?;
    let mut cmd = crate::hidden_spawn::command(program);
    cmd.args(args).current_dir(home).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0000_0008 | 0x0000_0200 | 0x0800_0000);
    }
    cmd.spawn().map(|_| ()).map_err(|e| format!("cannot start {program}: {e}"))
}

/// Step 3: `ppm __pm_upgrade__ <record>`, the copied binary, detached from everything it replaces.
pub(crate) fn run_helper_cli(args: &[String]) -> crate::storage::Result<()> {
    let path = PathBuf::from(args.get(2).ok_or("usage: __pm_upgrade__ <record>")?);
    let home = path.parent().ok_or("the record has no folder")?.to_path_buf();
    let rec = read(&path).ok_or("no pending upgrade")?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let (fresh, writer) = keep_upgrading_fresh(&home);
    let outcome = rt.block_on(run_helper(&home, &rec));
    // Stopped, and waited for, before the supervisor starts: a late write would put `upgrading` over its status.
    fresh.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = writer.join();
    let _ = fs::remove_file(&path);
    match outcome {
        Ok(line) => log(&home, "INFO", &line),
        Err(line) => log(&home, "ERROR", &line),
    }
    if let Err(e) = restart(&home, &rec.argv) {
        log(&home, "ERROR", &format!("could not start PPM again ({e}); the \\PPM task starts it within 2 minutes"));
    }
    Ok(())
}

async fn run_helper(home: &Path, rec: &Record) -> Result<String, String> {
    // The helper is a copy of the supervisor that wrote `from`: anything else is a record this run must not act on.
    if let Some(why) = stale_reason(rec, crate::supervisor::start_reason::now_ms(), super::upgrade::VERSION) {
        return Err(format!("nothing was installed: the pending install of v{} is stale ({why})", rec.to));
    }
    log(home, "INFO", &format!("waiting for PPM to exit before installing v{} with {}", rec.to, rec.method));
    let left = wait_gone(&rec.wait_for, EXIT_WAIT);
    for w in &left {
        // Stopped through a handle opened on that very process: a PID reused since is never touched.
        if let Some(p) = still_running(w) {
            let _ = p.kill();
        }
    }
    let stuck = wait_gone(&left, Duration::from_secs(5));
    if !stuck.is_empty() {
        let pids: Vec<u32> = stuck.iter().map(|w| w.pid).collect();
        return Err(format!("PPM processes {pids:?} did not exit: nothing was installed"));
    }
    // Anything else still running from the folders the install replaces (a share host, a Claude CLI left behind)
    // would make the package manager fail half way: wait for it, then refuse rather than start.
    let folders = package_folders(&rec.exe);
    let me = [std::process::id()];
    let deadline = Instant::now() + EXIT_WAIT;
    loop {
        let list = super::folder_users::list();
        let busy: Vec<u32> = folders.iter().flat_map(|d| super::folder_users::foreign(&list, d, &me)).collect();
        if busy.is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!("processes {busy:?} still run from {folders:?}: nothing was installed"));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let install = rec.install()?;
    match super::upgrade::install_with(&install, &rec.exe, &rec.package, &rec.to).await {
        Ok(()) => Ok(format!("installed v{} with {}", rec.to, rec.method)),
        Err(e) => {
            log(home, "WARN", &format!("installing v{} failed ({e}); putting v{} back", rec.to, rec.from));
            match super::upgrade::install_with(&install, &rec.exe, &rec.package, &rec.from).await {
                Ok(()) => Err(format!("v{} could not be installed ({e}); v{} is back", rec.to, rec.from)),
                Err(e2) => Err(format!(
                    "v{} could not be installed ({e}), and v{} could not be put back either ({e2}): run `{}` by hand",
                    rec.to,
                    rec.from,
                    install.shown(&format!("{}@{}", rec.package, rec.from))
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_record_round_trips_and_names_the_install_it_came_from() {
        let dir = tempfile::tempdir().unwrap();
        let npm = NpmInstall::Npm { prefix: dir.path().join("npm") };
        write_pending(dir.path(), &npm, &dir.path().join("ppm.exe"), "@hienlh/ppm", "0.28.0", "0.28.1").unwrap();
        let rec = read(&record_path(dir.path())).unwrap();
        assert_eq!((rec.method.as_str(), rec.from.as_str(), rec.to.as_str()), ("npm", "0.28.0", "0.28.1"));
        assert_eq!(rec.install().unwrap(), npm);
        assert!(rec.argv.is_empty() && rec.wait_for.is_empty());
        assert!(rec.at_ms > 0, "the record says when it was written");
        // A process that is gone, or a PID now held by another process (another birth), is not waited for.
        let gone = Waited { pid: u32::MAX - 7, birth: "1:0".into() };
        assert!(still_running(&gone).is_none());
        let me = Waited { pid: std::process::id(), birth: "0:0".into() };
        assert!(still_running(&me).is_none(), "the same PID with another birth");

        let bun = Record { method: "bun".into(), location: dir.path().join(".bun"), ..rec.clone() };
        assert_eq!(bun.install().unwrap(), NpmInstall::Bun { root: dir.path().join(".bun") });
        assert!(Record { method: "pnpm".into(), ..rec }.install().is_err());
    }

    #[test]
    fn nothing_pending_hands_nothing_over() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(hand_over(dir.path(), Path::new("/no/such/exe"), &[], &[]).unwrap(), false);
    }

    /// A pending install runs only while it is fresh, was written by the running version, and is an upgrade: a record
    /// left behind (a signal that did nothing, a failed hand-over) is never run by a later self-replace.
    #[test]
    fn only_a_fresh_upgrade_written_by_the_running_version_may_run() {
        let rec = |from: &str, to: &str, at_ms: i64| Record {
            method: "npm".into(),
            location: PathBuf::from("/p"),
            package: "@hienlh/ppm".into(),
            exe: PathBuf::from("/p/ppm.exe"),
            from: from.into(),
            to: to.into(),
            argv: Vec::new(),
            wait_for: Vec::new(),
            at_ms,
        };
        let now = 10_000_000_000;
        assert_eq!(stale_reason(&rec("0.28.1", "0.28.2", now - 5_000), now, "0.28.1"), None);
        // The user upgraded by hand since: the old record would be a downgrade over 0.28.4.
        assert!(stale_reason(&rec("0.28.1", "0.28.2", now - 5_000), now, "0.28.4").unwrap().contains("written by v0.28.1"));
        assert!(stale_reason(&rec("0.28.1", "0.28.2", now - RECORD_TTL_MS - 1), now, "0.28.1").unwrap().contains("30 minutes"));
        assert!(stale_reason(&rec("0.28.1", "0.28.2", 0), now, "0.28.1").is_some(), "a record with no time is stale");
        assert!(stale_reason(&rec("0.28.2", "0.28.1", now), now, "0.28.2").unwrap().contains("not newer"));
    }

    #[test]
    fn a_stale_record_is_dropped_and_nothing_is_handed_over() {
        let dir = tempfile::tempdir().unwrap();
        let npm = NpmInstall::Npm { prefix: dir.path().join("npm") };
        write_pending(dir.path(), &npm, &dir.path().join("ppm.exe"), "@hienlh/ppm", "0.0.1", "0.0.2").unwrap();
        // Written as if by v0.0.1, which is not this build: dropped, no helper copied or started.
        let handed = hand_over(dir.path(), &std::env::current_exe().unwrap(), &[], &[]).unwrap();
        assert!(!handed);
        assert!(!record_path(dir.path()).exists());
        assert!(!dir.path().join("upgrade").exists());
    }
}
