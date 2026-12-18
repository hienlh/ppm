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
    };
    write(&record_path(home), &rec)
}

/// Drops a pending install nothing will run (its supervisor could not be told). True when there was one.
pub(crate) fn drop_pending(home: &Path) -> bool {
    fs::remove_file(record_path(home)).is_ok()
}

/// Step 2, in the supervisor with its server stopped: when an install is pending, starts the helper and returns
/// `Ok(true)`; the caller then stops the edge and exits. `Ok(false)` when nothing is pending.
pub(crate) fn hand_over(home: &Path, own_exe: &Path, argv: &[String], wait_for: &[u32]) -> Result<bool, String> {
    let path = record_path(home);
    let Some(mut rec) = read(&path) else { return Ok(false) };
    rec.argv = argv.to_vec();
    rec.wait_for = wait_for
        .iter()
        .filter_map(|&pid| {
            let p = crate::platform::PinnedProcess::open(crate::platform::ProcessId::from_raw(pid as i32)?)?;
            Some(Waited { pid, birth: p.birth().encode() })
        })
        .collect();
    write(&path, &rec)?;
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
    cmd.arg("__pm_upgrade__").arg(&path).current_dir(home).stdin(std::process::Stdio::null());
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
}
