//! Keeps scratch servers and tests out of a PPM folder a live instance is using: the Rust side of TS
//! `src/services/prod-db-guard.ts`.
//!
//! The data folder is `PPM_RS_HOME`, else `PPM_HOME`, else `~/.ppm` (`storage::resolve_data_home`). `PPM_RS_HOME` wins,
//! and a live ppm-rs started with it (a launchd plist or systemd unit that sets `PPM_RS_HOME=~/.ppm-rs`) hands it to
//! every chat and terminal it spawns. A script in such a chat that isolates itself the TS way, with
//! `PPM_HOME=$(mktemp -d)`, still runs in the live folder: on 13/12/2026 a scratch `__serve__` on the Mac did exactly
//! that and wrote its trace, audit and status files beside the running PPM. Two doors close that:
//!
//! - [`check_server_start`]: a server (`__serve__`, or the bare scratch server) does not open a database another live
//!   server holds (an alive pid in `server-endpoint.<db>.<pid>.json`), unless this process was started by the
//!   supervisor that owns the folder (its pid in `ppm.pid` or `status.json`'s `supervisorPid` is our parent). A pid
//!   counts only while it is still the process that wrote the file (a process started after the file's write time is
//!   a reused pid: Windows hard-kills the server and leaves its endpoint file behind), and a refused server waits up
//!   to 10 s for the holder to finish shutting down (`ppm restart` without a supervisor). The `token` dev door, which
//!   only prints the token of a running scratch server for the contract suites, is not asked. The CLI,
//!   the supervisor, the edge and the server's own helper processes are not asked: as in TS, those entries are the
//!   ones allowed to reach the real folder, and a CLI write goes through the live server anyway.
//! - [`check_test_home`] (`cargo test` only): a unit test that takes the data folder from the environment must have
//!   named a scratch one. The account's real `~/.ppm` and `~/.ppm-rs` and `PPM_LIVE_HOME` are refused.
//!
//! `PPM_ALLOW_PROD_DB=1` lifts both, as in TS. It is an escape hatch for a person who means to reach a live folder,
//! not a setting.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

/// The variable that lifts both checks (TS uses the same name).
pub(crate) const ALLOW_ENV: &str = "PPM_ALLOW_PROD_DB";

fn override_on() -> bool {
    std::env::var(ALLOW_ENV).is_ok_and(|v| v == "1")
}

/// Who holds `db_file` in `home` right now, read from the files a running PPM keeps there.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct LiveHolders {
    /// Pids of other running servers that published an endpoint for this database.
    pub servers: Vec<u32>,
    /// The folder's supervisor (`ppm.pid`, else `status.json`'s `supervisorPid`) when it is running.
    pub supervisors: Vec<u32>,
}

/// When `file` was last written, in ms since the epoch: the moment the pid in it was recorded.
fn written_ms(file: &Path) -> Option<i64> {
    let modified = fs::metadata(file).ok()?.modified().ok()?;
    let ms = modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    i64::try_from(ms).ok()
}

/// Reads [`LiveHolders`] from `home`. `is_alive(pid, recorded_at)` decides whether a recorded pid is still the process
/// that wrote the file at `recorded_at` (a pid the OS gave to a later process is not); `self_pid` is never counted.
pub(crate) fn live_holders_with(
    home: &Path,
    db_file: &str,
    self_pid: u32,
    is_alive: impl Fn(u32, Option<i64>) -> bool,
) -> LiveHolders {
    let servers = crate::ops::endpoint_file::read_server_endpoints_with(db_file, home, |_| true)
        .into_iter()
        .filter(|e| e.endpoint.pid != self_pid && is_alive(e.endpoint.pid, written_ms(&e.file)))
        .map(|e| e.endpoint.pid)
        .collect();
    let mut supervisors = Vec::new();
    let pid_file = home.join("ppm.pid");
    let status_file = home.join("status.json");
    let from_pid_file = fs::read_to_string(&pid_file).ok().and_then(|s| s.trim().parse::<u32>().ok());
    let from_status = fs::read_to_string(&status_file)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("supervisorPid").and_then(|p| p.as_u64()))
        .and_then(|n| u32::try_from(n).ok());
    for (pid, file) in [(from_pid_file, &pid_file), (from_status, &status_file)] {
        let Some(pid) = pid else { continue };
        if pid != 0 && pid != self_pid && !supervisors.contains(&pid) && is_alive(pid, written_ms(file)) {
            supervisors.push(pid);
        }
    }
    LiveHolders { servers, supervisors }
}

/// Whether a supervisor runs in `home`, whichever database it serves.
pub(crate) fn supervisor_runs(home: &Path, db_file: &str) -> bool {
    !live_holders_with(home, db_file, std::process::id(), recorded_pid_is_live).supervisors.is_empty()
}

/// Whether a server may open a database with these holders: nobody else holds it, or our parent is the folder's own
/// supervisor (its server, including the overlap while it replaces a server that has not exited yet).
pub(crate) fn server_may_open(holders: &LiveHolders, parent: Option<u32>) -> bool {
    holders.servers.is_empty() || parent.is_some_and(|p| holders.supervisors.contains(&p))
}

/// The refusal a scratch server prints, naming which variable chose the folder and how to isolate the run.
pub(crate) fn refusal_message(home: &Path, db_file: &str, holders: &LiveHolders, rs_home: Option<&OsString>, ppm_home: Option<&OsString>) -> String {
    let pids = holders.servers.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
    let set = |v: Option<&OsString>| v.filter(|v| !v.is_empty()).map(|v| PathBuf::from(v));
    let why = match (set(rs_home), set(ppm_home)) {
        (Some(_), Some(ppm)) if !same(&ppm, home) => format!(
            " PPM_HOME is set to {}, but PPM_RS_HOME is set too and wins (a chat or terminal of a running PPM inherits it).",
            ppm.display()
        ),
        (Some(_), _) => " The folder comes from PPM_RS_HOME.".to_owned(),
        (None, Some(_)) => " The folder comes from PPM_HOME.".to_owned(),
        (None, None) => " No PPM_RS_HOME or PPM_HOME is set, so this is the default folder.".to_owned(),
    };
    format!(
        "refusing to start: a running PPM (pid {pids}) already uses {} in {}.{why} For a scratch run set \
         PPM_RS_HOME to a new empty folder (for example PPM_RS_HOME=$(mktemp -d)/ppm-rs) and HOME to a scratch folder \
         (on Windows HOME does not move the data folder, which follows USERPROFILE: PPM_RS_HOME is what isolates). \
         To reach this live folder on purpose, set {ALLOW_ENV}=1.",
        db_file,
        home.display()
    )
}

pub(crate) fn same(a: &Path, b: &Path) -> bool {
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    real(a) == real(b)
}

/// Whether `pid`, recorded in a file last written at `recorded_at` (ms), is still the process that wrote it.
///
/// On Linux `watchdog::is_live_recorded_pid` knows no start time, so any live pid counts: after a crash the endpoint
/// file stays behind, its pid goes to another program (on 17/12/2026 pid 1270 of a dead server was a thread of
/// rustdesk after the reboot), and every server start would be refused for good. Here the pid must be a process (not
/// another process's thread) that started no later than the file was written.
pub(crate) fn recorded_pid_is_live(pid: u32, recorded_at: Option<i64>) -> bool {
    #[cfg(target_os = "linux")]
    {
        linux_recorded_pid_is_live(pid, recorded_at)
    }
    #[cfg(not(target_os = "linux"))]
    {
        crate::supervisor::watchdog::is_live_recorded_pid(pid, recorded_at)
    }
}

#[cfg(target_os = "linux")]
fn linux_recorded_pid_is_live(pid: u32, recorded_at: Option<i64>) -> bool {
    if !crate::supervisor::is_pid_running(pid) {
        return false;
    }
    // `/proc/<tid>` answers for a thread too: its Tgid names the process it belongs to.
    let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else { return false };
    let tgid = status.lines().find_map(|l| l.strip_prefix("Tgid:")).and_then(|v| v.trim().parse::<u32>().ok());
    if tgid != Some(pid) {
        return false;
    }
    crate::supervisor::watchdog::is_recorded_process(true, linux_started_at_ms(pid), recorded_at)
}

/// When `pid` started, in ms since the epoch: `/proc/<pid>/stat` field 22 (clock ticks since boot) plus `btime`.
#[cfg(target_os = "linux")]
fn linux_started_at_ms(pid: u32) -> Option<i64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the `)` that closes the command name start at field 3, so field 22 is the 20th.
    let ticks: i64 = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()?;
    let btime: i64 = fs::read_to_string("/proc/stat").ok()?.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
    // SAFETY: sysconf has no preconditions.
    let hz = i64::from(i32::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?);
    (hz > 0).then(|| btime * 1000 + ticks * 1000 / hz)
}

/// How long a refused server waits for the holder to go away before giving up: `ppm restart` without a supervisor
/// starts the new server after waiting 5 s for the old one, which may still be shutting down.
const HOLDER_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Refuses to start a server on `db_file` in `home` while another live PPM holds it (see the module docs).
pub(crate) fn check_server_start(home: &Path, db_file: &str) -> Result<(), String> {
    if override_on() {
        return Ok(());
    }
    let parent = crate::platform::parent_pid().and_then(|p| u32::try_from(p).ok());
    let read = || live_holders_with(home, db_file, std::process::id(), recorded_pid_is_live);
    let deadline = std::time::Instant::now() + HOLDER_EXIT_WAIT;
    let mut holders = read();
    while !server_may_open(&holders, parent) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(250));
        holders = read();
    }
    if server_may_open(&holders, parent) {
        return Ok(());
    }
    Err(refusal_message(
        home,
        db_file,
        &holders,
        std::env::var_os("PPM_RS_HOME").as_ref(),
        std::env::var_os("PPM_HOME").as_ref(),
    ))
}

/// Why a test may not use `resolved` as its data folder, or `None` when it is a scratch folder the test named.
/// `named` says whether `PPM_RS_HOME` or `PPM_HOME` chose it; `real_homes` are the account's home folders.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn test_home_refusal(resolved: &Path, named: bool, live_home: Option<&Path>, real_homes: &[PathBuf]) -> Option<String> {
    if !named {
        return Some(format!(
            "a test must not use the default PPM folder {}: set PPM_RS_HOME to a scratch folder",
            resolved.display()
        ));
    }
    let real = real_homes.iter().flat_map(|h| [h.join(".ppm"), h.join(".ppm-rs")]).chain(live_home.map(Path::to_path_buf));
    for forbidden in real {
        if same(resolved, &forbidden) {
            return Some(format!(
                "a test must not use {}: it is a real PPM folder; set PPM_RS_HOME to a scratch folder",
                resolved.display()
            ));
        }
    }
    None
}

/// The `cargo test` half: refuses a data folder taken from the environment unless it is a scratch folder.
#[cfg(test)]
pub(crate) fn check_test_home(resolved: &Path, rs_home: Option<&OsString>, ppm_home: Option<&OsString>) -> Result<(), String> {
    if override_on() {
        return Ok(());
    }
    let named = rs_home.is_some_and(|v| !v.is_empty()) || ppm_home.is_some_and(|v| !v.is_empty());
    let live = std::env::var_os("PPM_LIVE_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    match test_home_refusal(resolved, named, live.as_deref(), &crate::import::adopt::account_homes()) {
        Some(msg) => Err(msg),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn os(p: &Path) -> Option<OsString> {
        Some(p.as_os_str().to_owned())
    }

    fn publish(home: &Path, db: &str, pid: u32) {
        let info = crate::ops::endpoint_file::PublishEndpointInfo {
            port: 18431,
            host: "127.0.0.1",
            db_file: db,
            version: "test",
            instance_id: "i",
            hello_port: None,
        };
        // Leak the guard: the file has to outlive this helper.
        std::mem::forget(crate::ops::endpoint_file::publish_server_endpoint_for_pid(home, pid, &info).unwrap());
    }

    #[test]
    fn a_folder_nobody_runs_in_is_open_to_any_server() {
        let dir = tempfile::tempdir().unwrap();
        let holders = live_holders_with(dir.path(), "ppm-rs.db", 10, |_, _| true);
        assert_eq!(holders, LiveHolders::default());
        assert!(server_may_open(&holders, Some(1)));
    }

    #[test]
    fn a_scratch_server_is_refused_where_a_live_server_holds_the_same_database() {
        let dir = tempfile::tempdir().unwrap();
        publish(dir.path(), "ppm-rs.db", 4242);
        fs::write(dir.path().join("ppm.pid"), "4241").unwrap();
        let holders = live_holders_with(dir.path(), "ppm-rs.db", 99720, |_, _| true);
        assert_eq!(holders, LiveHolders { servers: vec![4242], supervisors: vec![4241] });
        // Started from a shell (the 13/12 case): refused.
        assert!(!server_may_open(&holders, Some(777)));
        assert!(!server_may_open(&holders, None));
        // Started by the folder's own supervisor (a restart while the old server is still exiting): allowed.
        assert!(server_may_open(&holders, Some(4241)));
    }

    #[test]
    fn the_supervisor_is_also_found_through_status_json() {
        let dir = tempfile::tempdir().unwrap();
        publish(dir.path(), "ppm-rs.db", 4242);
        fs::write(dir.path().join("status.json"), r#"{"supervisorPid":5000,"state":"running"}"#).unwrap();
        let holders = live_holders_with(dir.path(), "ppm-rs.db", 1, |_, _| true);
        assert_eq!(holders.supervisors, vec![5000]);
        assert!(server_may_open(&holders, Some(5000)));
    }

    #[test]
    fn a_dead_server_a_dead_supervisor_another_database_and_ourselves_do_not_count() {
        let dir = tempfile::tempdir().unwrap();
        publish(dir.path(), "ppm-rs.db", 4242);
        publish(dir.path(), "ppm.dev.db", 4343);
        fs::write(dir.path().join("ppm.pid"), "4241").unwrap();
        // Nothing alive: a crashed PPM's leftovers do not block a new server.
        let none = live_holders_with(dir.path(), "ppm-rs.db", 1, |_, _| false);
        assert_eq!(none, LiveHolders::default());
        assert!(server_may_open(&none, None));
        // A dev profile running in the same folder holds only its own database.
        let other_db = live_holders_with(dir.path(), "ppm.prof.db", 1, |_, _| true);
        assert!(other_db.servers.is_empty());
        // The endpoint this very process published is not another server.
        let me = live_holders_with(dir.path(), "ppm-rs.db", 4242, |_, _| true);
        assert!(me.servers.is_empty());
    }

    #[test]
    fn a_pid_the_os_gave_to_a_later_process_is_not_a_live_server() {
        // Windows hard-kills the server, so its endpoint file stays; a process started after the file was written
        // with the same pid must not block a new server.
        let dir = tempfile::tempdir().unwrap();
        publish(dir.path(), "ppm-rs.db", 4242);
        fs::write(dir.path().join("ppm.pid"), "4241").unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let reused = |_: u32, recorded: Option<i64>| {
            crate::supervisor::watchdog::is_recorded_process(true, Some(now + 3_600_000), recorded)
        };
        assert_eq!(live_holders_with(dir.path(), "ppm-rs.db", 1, reused), LiveHolders::default());
        // The same pid started before the file was written is the one that wrote it.
        let original = |_: u32, recorded: Option<i64>| {
            assert!(recorded.is_some(), "the file's write time is passed on");
            crate::supervisor::watchdog::is_recorded_process(true, Some(now - 60_000), recorded)
        };
        let holders = live_holders_with(dir.path(), "ppm-rs.db", 1, original);
        assert_eq!(holders, LiveHolders { servers: vec![4242], supervisors: vec![4241] });
    }

    #[test]
    fn the_refusal_says_which_variable_chose_the_folder_and_how_to_isolate() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("live");
        let scratch = dir.path().join("scratch");
        let holders = LiveHolders { servers: vec![31009], supervisors: vec![30984] };
        // The 13/12 case: PPM_HOME names a scratch folder, an inherited PPM_RS_HOME wins.
        let both = refusal_message(&home, "ppm-rs.db", &holders, os(&home).as_ref(), os(&scratch).as_ref());
        assert!(both.contains("pid 31009"), "{both}");
        assert!(both.contains(&format!("PPM_HOME is set to {}", scratch.display())), "{both}");
        assert!(both.contains("PPM_RS_HOME is set too and wins"), "{both}");
        assert!(both.contains("PPM_ALLOW_PROD_DB=1"), "{both}");
        // Both naming the same folder (an Assistant shell): no talk of one hiding the other.
        let same_folder = refusal_message(&home, "ppm-rs.db", &holders, os(&home).as_ref(), os(&home).as_ref());
        assert!(same_folder.contains("comes from PPM_RS_HOME"), "{same_folder}");
        let rs_only = refusal_message(&home, "ppm-rs.db", &holders, os(&home).as_ref(), None);
        assert!(rs_only.contains("comes from PPM_RS_HOME"), "{rs_only}");
        let ppm_only = refusal_message(&home, "ppm-rs.db", &holders, None, os(&home).as_ref());
        assert!(ppm_only.contains("comes from PPM_HOME"), "{ppm_only}");
        let neither = refusal_message(&home, "ppm-rs.db", &holders, None, None);
        assert!(neither.contains("default folder"), "{neither}");
    }

    #[test]
    fn a_test_must_name_a_scratch_folder() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user");
        let homes = vec![user.clone()];
        let scratch = dir.path().join("scratch");
        assert_eq!(test_home_refusal(&scratch, true, None, &homes), None);
        // Nothing named: the default folder is the user's real one.
        assert!(test_home_refusal(&user.join(".ppm"), false, None, &homes).unwrap().contains("default PPM folder"));
        // Named, but the real folders or the live one.
        assert!(test_home_refusal(&user.join(".ppm"), true, None, &homes).unwrap().contains("real PPM folder"));
        assert!(test_home_refusal(&user.join(".ppm-rs"), true, None, &homes).unwrap().contains("real PPM folder"));
        assert!(test_home_refusal(&scratch, true, Some(&scratch), &homes).unwrap().contains("real PPM folder"));
    }

    #[test]
    fn a_test_resolving_its_folder_from_the_environment_is_refused_the_real_ones() {
        // `cargo test` runs with whatever the shell has; under a live PPM's chat that is `PPM_RS_HOME=~/.ppm-rs`.
        let real = crate::import::adopt::account_homes();
        let Some(user) = real.first() else { return };
        let live = user.join(".ppm-rs");
        let err = check_test_home(&live, os(&live).as_ref(), None);
        if std::env::var(ALLOW_ENV).is_ok_and(|v| v == "1") {
            assert!(err.is_ok());
        } else {
            assert!(err.unwrap_err().contains("real PPM folder"));
        }
    }

    /// A real process for the tests below, stopped when dropped.
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// The endpoint file `publish` wrote for `pid`, with its modification time moved to `at`.
    fn backdate(home: &Path, pid: u32, at: std::time::SystemTime) {
        let file = fs::read_dir(home)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("server-endpoint.") && n.ends_with(&format!(".{pid}.json"))))
            .expect("the endpoint file");
        fs::File::options().write(true).open(&file).unwrap().set_modified(at).unwrap();
    }

    fn holders(home: &Path) -> LiveHolders {
        live_holders_with(home, "ppm-rs.db", std::process::id(), recorded_pid_is_live)
    }

    /// (a) After a crash a server's endpoint file stays behind, and its pid goes to a process started later (on 17/12
    /// pid 1270 of a server that died at 19:25 belonged to rustdesk after the 20:00 boot). That process started after
    /// the file was written, so it holds nothing.
    #[cfg(unix)]
    #[test]
    fn a_process_started_after_its_endpoint_file_was_written_holds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let child = Child(std::process::Command::new("sleep").arg("30").spawn().unwrap());
        let pid = child.0.id();
        publish(dir.path(), "ppm-rs.db", pid);
        backdate(dir.path(), pid, std::time::SystemTime::now() - Duration::from_secs(3600));
        let h = holders(dir.path());
        assert_eq!(h.servers, Vec::<u32>::new(), "pid {pid} started after its file was written");
        assert!(server_may_open(&h, None));
    }

    /// (b) A file written after its process started is that process's own: a live server holds the database.
    #[cfg(unix)]
    #[test]
    fn a_process_running_since_before_its_endpoint_file_was_written_holds_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let child = Child(std::process::Command::new("sleep").arg("30").spawn().unwrap());
        let pid = child.0.id();
        std::thread::sleep(Duration::from_millis(100));
        publish(dir.path(), "ppm-rs.db", pid);
        let h = holders(dir.path());
        assert_eq!(h.servers, vec![pid]);
        assert!(!server_may_open(&h, None));
    }

    /// (c) A recorded pid that is now a thread of another process (Linux answers `kill(tid, 0)` and has a
    /// `/proc/<tid>`) is no server.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_pid_that_is_now_a_thread_of_another_process_holds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (tid_tx, tid_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            // SAFETY: gettid has no preconditions.
            tid_tx.send(unsafe { libc::gettid() } as u32).unwrap();
            let _ = stop_rx.recv();
        });
        let tid = tid_rx.recv().unwrap();
        assert_ne!(tid, std::process::id());
        publish(dir.path(), "ppm-rs.db", tid);
        let h = holders(dir.path());
        stop_tx.send(()).unwrap();
        thread.join().unwrap();
        assert_eq!(h.servers, Vec::<u32>::new(), "{tid} is a thread of this test process");
        assert!(server_may_open(&h, None));
    }
}
