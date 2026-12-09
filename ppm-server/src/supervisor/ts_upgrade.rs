//! The first start of this build on a machine that ran PPM 0.27, the TS build (ppm/95 T4).
//!
//! 0.27 kept its data in `~/.ppm`; this build keeps its own in `~/.ppm-rs` (`storage::data_home_path`). When
//! `__supervise__` or `ppm start` finds no data home of this build yet and a 0.27 database exists, it imports
//! that database before anything creates the home (`import::run_import`: reads only, builds in a temp folder,
//! publishes with a no-replace rename), then stops what 0.27 left running on PPM's ports — its edge forwarder, its
//! share host and their cloudflared — each by the PID 0.27's `status.json` names, and only once that PID is shown to be
//! such a process. Nothing is stopped by name or pattern.
//!
//! Nothing here writes into 0.27's folder, with one exception, the handoff. A 0.27 supervisor that runs without
//! systemd or launchd upgrades by starting its entry again (now the launcher of this binary,
//! `scripts/npm-packages.ts`) and waiting 30 s for its `status.json` to name another supervisor; when none does it
//! kills the launcher and carries on, on code npm has already replaced. So when this process is that launcher's child
//! and the 0.27 supervisor waiting is the launcher's parent, it writes its own PID as `supervisorPid` there — the one
//! signal 0.27 waits for — and changes no other key.
//!
//! Only the real homes take part: an isolated `PPM_RS_HOME` (a test, a second instance) never imports and never stops
//! anything, and `PPM_HOME` is not read — 0.27's autostart never set it, and the paired suites point it at the
//! reference's own folder beside a fresh `PPM_RS_HOME`, whose running edge this must never take for a leftover.
//!
//! A start that cannot import (0.27 still running, a database that does not read) exits non-zero before creating the
//! data home, so the next start tries again and 0.27's data stays where it was. Creating an empty `~/.ppm-rs` folder
//! skips the import for good.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use super::{sd_notify, self_replace};
use crate::{
    assistant::restart_news::StartReason,
    import::{self, ImportOptions},
};
use rusqlite::Connection;
use serde_json::{Map, Value};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

const TS_DB: &str = "ppm.db";
/// How long the 0.27 supervisor that was handed over to may take to exit (it polls once a second, then waits 300 ms).
const HANDOFF_EXIT_WAIT: Duration = Duration::from_secs(10);
/// SIGTERM, then this long, then SIGKILL.
const LEFTOVER_STOP_WAIT: Duration = Duration::from_secs(5);

/// The processes 0.27 runs beside its supervisor, by `status.json` key, and how each is recognised.
const LEFTOVERS: [(&str, Identity); 4] = [
    ("edgePid", Identity::Arg("__edge__")),
    ("shareHostPid", Identity::Arg("__share_host__")),
    ("tunnelPid", Identity::Cloudflared),
    ("shareHostTunnelPid", Identity::Cloudflared),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Identity {
    /// A PPM mode of 0.27 (`bun … __edge__ <port> <host>`), not one of this build's binary.
    Arg(&'static str),
    /// A `cloudflared` executable.
    Cloudflared,
}

/// Where a first start looks and what it may do.
pub struct FirstStart {
    /// 0.27's data folder.
    pub ts_home: PathBuf,
    /// This build's data home, which must not exist yet.
    pub rs_home: PathBuf,
    /// The TS entry launcher's PID when it is this process's parent (`sd_notify::launched_by_shim`).
    pub shim: Option<u32>,
    /// Under systemd or launchd, where 0.27 exits for the upgrade and nothing waits for a handoff.
    pub managed: bool,
    pub own_pid: u32,
    /// This binary, never stopped as a leftover.
    pub own_exe: Option<PathBuf>,
}

/// Runs the first-start import for `rs_home` when it is due (`due`). `Ok(None)` when there was nothing to do.
pub fn first_start(rs_home: &Path) -> Result<Option<String>, String> {
    #[cfg(unix)]
    {
        let Ok(user_home) = super::autostart::user_home_dir() else { return Ok(None) };
        if super::autostart::is_isolated_home(&user_home) {
            return Ok(None);
        }
        let fs = FirstStart {
            ts_home: user_home.join(".ppm"),
            rs_home: rs_home.to_path_buf(),
            shim: sd_notify::launched_by_shim(),
            managed: self_replace::service_manager_kind().is_some(),
            own_pid: std::process::id(),
            own_exe: std::env::current_exe().ok(),
        };
        if !due(&fs.rs_home, &fs.ts_home) {
            return Ok(None);
        }
        run(&fs).map(Some)
    }
    #[cfg(not(unix))]
    {
        // 0.28 does not install on Windows (the npm package's `os`); its first start would need the leftover checks
        // written for Windows' process table.
        let _ = rs_home;
        Ok(None)
    }
}

/// A first start: this build has no data home yet and 0.27 left a database.
pub fn due(rs_home: &Path, ts_home: &Path) -> bool {
    if fs::symlink_metadata(rs_home).map_or_else(|e| e.kind() != ErrorKind::NotFound, |_| true) {
        return false;
    }
    fs::symlink_metadata(ts_home.join(TS_DB)).is_ok_and(|m| m.is_file())
}

#[cfg(unix)]
fn run(fs_: &FirstStart) -> Result<String, String> {
    let status_path = fs_.ts_home.join("status.json");
    let status = read_status(&status_path);
    say(&format!(
        "First start of this build: importing PPM 0.27's data from {} into {}",
        fs_.ts_home.display(),
        fs_.rs_home.display()
    ));

    if let Some(ts_supervisor) = handoff_target(&status, fs_) {
        write_supervisor_pid(&status_path, fs_.own_pid)?;
        say(&format!("Told PPM 0.27's supervisor (PID {ts_supervisor}) that this one takes over"));
        if !wait_exit(ts_supervisor, HANDOFF_EXIT_WAIT) {
            return Err(format!(
                "PPM 0.27's supervisor (PID {ts_supervisor}) did not exit after the handoff; nothing was imported"
            ));
        }
    }
    if let Some(why) = still_running(&status, fs_) {
        return Err(format!("{why}; stop it first. Nothing was imported, and {} was not created", fs_.rs_home.display()));
    }

    let keep_alive = ExtendStartTimeout::start();
    let imported = import_snapshot(fs_);
    drop(keep_alive);
    let report = imported?;

    let summary = summarize(&report);
    let log = |level: &str, msg: &str| super::write_log_line(&fs_.rs_home, level, msg);
    log("INFO", &format!("Imported PPM 0.27's data from {}: {summary}", fs_.ts_home.display()));
    for warning in &report.warnings {
        log("WARN", &format!("Import: {warning}"));
    }
    let profile_dbs = other_ts_databases(&fs_.ts_home);
    if !profile_dbs.is_empty() {
        log(
            "WARN",
            &format!(
                "Not imported: PPM 0.27's profile database(s) {} (only {TS_DB} is; `ppm import-snapshot` reads one into a new folder)",
                profile_dbs.join(", ")
            ),
        );
    }
    let record = serde_json::json!({
        "at": now_ms(),
        "from": fs_.ts_home.to_string_lossy(),
        "report": report,
    });
    let _ = fs::write(fs_.rs_home.join("ts-import.json"), format!("{record:#}\n"));
    let reason = StartReason {
        kind: "upgrade".into(),
        detail: Some(format!("from PPM 0.27; its data was imported ({summary})")),
        requested_by: None,
    };
    if let Err(e) = super::start_reason::write_restart_request(&fs_.rs_home, &reason, now_ms()) {
        log("WARN", &format!("Could not record the start reason: {e}"));
    }

    for line in stop_leftovers(&status, fs_) {
        log("INFO", &line);
    }
    Ok(summary)
}

/// The 0.27 supervisor waiting for this process to take over, when there is one (see the module comment).
#[cfg(unix)]
fn handoff_target(status: &Map<String, Value>, fs_: &FirstStart) -> Option<u32> {
    if fs_.managed || status.get("state").and_then(Value::as_str) != Some("upgrading") {
        return None;
    }
    let shim = fs_.shim?;
    let ts_supervisor = pid_at(status, "supervisorPid")?;
    let ok = ts_supervisor != fs_.own_pid
        && parent_of(shim) == Some(ts_supervisor)
        && proc_info::args(ts_supervisor).is_some_and(|a| a.iter().any(|t| t == "__supervise__"));
    ok.then_some(ts_supervisor)
}

/// Why the import cannot run yet: 0.27's server or supervisor is still alive. Its database is in use then, and its
/// supervisor would start a server again on code npm has replaced.
#[cfg(unix)]
fn still_running(status: &Map<String, Value>, fs_: &FirstStart) -> Option<String> {
    for (key, mode, what) in [("pid", "__serve__", "server"), ("supervisorPid", "__supervise__", "supervisor")] {
        let Some(pid) = pid_at(status, key) else { continue };
        if pid == fs_.own_pid || Some(pid) == fs_.shim || !super::is_pid_running(pid) {
            continue;
        }
        if is_ts_mode(pid, mode, fs_.own_exe.as_deref()) {
            return Some(format!("PPM 0.27's {what} is still running (PID {pid})"));
        }
    }
    None
}

#[cfg(unix)]
fn import_snapshot(fs_: &FirstStart) -> Result<import::ImportReport, String> {
    let scratch = tempfile::tempdir().map_err(|e| format!("cannot create a temp folder for the import: {e}"))?;
    let snapshot = snapshot_db(&fs_.ts_home.join(TS_DB), scratch.path())?;
    import::run_import(&ImportOptions {
        source_db: snapshot,
        source_home: Some(fs_.ts_home.clone()),
        dest_home: fs_.rs_home.clone(),
        json: false,
        include_large_dbs: false,
    })
    .map_err(|e| format!("importing PPM 0.27's data failed: {e}"))
}

/// A consistent copy of 0.27's database in `dir`, with whatever only its WAL holds folded in (0.27 checkpoints
/// lazily, and a server that was killed leaves its last writes there). Only the copy is opened
/// (`import::copy_with_wal`), so not even an `-shm` appears beside the source.
pub fn snapshot_db(src: &Path, dir: &Path) -> Result<PathBuf, String> {
    let dst = import::copy_with_wal(src, dir)?;
    let db = Connection::open(&dst).map_err(|e| format!("cannot open the copy of {}: {e}", src.display()))?;
    let check: String = db
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(|e| format!("cannot read the copy of {}: {e}", src.display()))?;
    if check != "ok" {
        return Err(format!("{} does not read as a sound database ({check})", src.display()));
    }
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")
        .map_err(|e| format!("cannot fold the WAL of the copy of {}: {e}", src.display()))?;
    Ok(dst)
}

/// Stops each process 0.27's status names as its edge, share host or their tunnel, once it is shown to be one.
/// Returns a log line per process it found.
#[cfg(unix)]
fn stop_leftovers(status: &Map<String, Value>, fs_: &FirstStart) -> Vec<String> {
    let mut lines = Vec::new();
    for (key, identity) in LEFTOVERS {
        let Some(pid) = pid_at(status, key) else { continue };
        if pid == fs_.own_pid || Some(pid) == fs_.shim || !super::is_pid_running(pid) {
            continue;
        }
        let matches = match identity {
            Identity::Arg(mode) => is_ts_mode(pid, mode, fs_.own_exe.as_deref()),
            Identity::Cloudflared => proc_info::is_cloudflared(pid),
        };
        if !matches {
            lines.push(format!("PPM 0.27's {key} {pid} is now another process; left alone"));
            continue;
        }
        let stopped = stop(pid);
        lines.push(format!(
            "Stopped PPM 0.27's {} (PID {pid}){}",
            leftover_name(key),
            if stopped { "" } else { " — it did not exit" }
        ));
    }
    lines
}

fn leftover_name(key: &str) -> &'static str {
    match key {
        "edgePid" => "edge forwarder",
        "shareHostPid" => "share host",
        "tunnelPid" => "tunnel",
        _ => "share host tunnel",
    }
}

/// True when `pid` runs 0.27's `mode` (`__edge__`, `__serve__`…): the word is one of its arguments and its
/// executable is not this binary.
#[cfg(unix)]
fn is_ts_mode(pid: u32, mode: &str, own_exe: Option<&Path>) -> bool {
    let Some(args) = proc_info::args(pid) else { return false };
    if !args.iter().any(|a| a == mode) {
        return false;
    }
    match (proc_info::exe(pid), own_exe) {
        (Some(exe), Some(own)) => exe != own,
        _ => true,
    }
}

#[cfg(unix)]
fn stop(pid: u32) -> bool {
    let Some(p) = crate::platform::ProcessId::from_raw(pid as i32) else { return false };
    let _ = crate::platform::terminate_pid(p);
    if wait_exit(pid, LEFTOVER_STOP_WAIT) {
        return true;
    }
    let _ = crate::platform::kill_pid(p);
    wait_exit(pid, Duration::from_secs(2))
}

fn wait_exit(pid: u32, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if !super::is_pid_running(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Sets `supervisorPid` in 0.27's `status.json` and nothing else, by an atomic rename like 0.27's own writes.
pub fn write_supervisor_pid(status_path: &Path, pid: u32) -> Result<(), String> {
    let raw = fs::read_to_string(status_path).map_err(|e| format!("cannot read {}: {e}", status_path.display()))?;
    let mut status: Map<String, Value> =
        serde_json::from_str(&raw).map_err(|e| format!("cannot parse {}: {e}", status_path.display()))?;
    status.insert("supervisorPid".into(), Value::from(pid));
    let tmp = sibling(status_path, &format!(".{}.tmp", std::process::id()));
    let body = serde_json::to_string_pretty(&Value::Object(status)).map_err(|e| e.to_string())?;
    let written = fs::write(&tmp, body).and_then(|_| {
        if let Ok(meta) = fs::metadata(status_path) {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        fs::rename(&tmp, status_path)
    });
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", status_path.display()));
    }
    Ok(())
}

fn read_status(path: &Path) -> Map<String, Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default()
}

fn pid_at(status: &Map<String, Value>, key: &str) -> Option<u32> {
    status.get(key)?.as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&p| p > 1)
}

/// 0.27's databases other than `ppm.db` (`ppm.<profile>.db`), which the import leaves out.
fn other_ts_databases(ts_home: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(ts_home)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|n| n.starts_with("ppm.") && n.ends_with(".db") && n != TS_DB)
        .collect();
    names.sort();
    names
}

fn summarize(report: &import::ImportReport) -> String {
    let count = |k: &str| report.counts.get(k).copied().unwrap_or(0);
    format!("{} project(s), {} chat(s)", count("projects"), count("chat_sessions"))
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

fn now_ms() -> i64 {
    super::start_reason::now_ms()
}

/// Before the supervisor exists there is no `ppm.log` of this build: say it on stderr (the journal under systemd,
/// 0.27's `ppm.log` when 0.27 started this process).
fn say(msg: &str) {
    eprintln!("[ppm] {msg}");
}

/// Keeps systemd from failing the start while a large database imports (`TimeoutStartSec=60` in 0.27's unit and in
/// this build's): `EXTEND_TIMEOUT_USEC` every 20 s until dropped. Nothing is sent without `NOTIFY_SOCKET`.
struct ExtendStartTimeout(Arc<AtomicBool>);

impl ExtendStartTimeout {
    fn start() -> Self {
        let done = Arc::new(AtomicBool::new(false));
        if std::env::var_os("NOTIFY_SOCKET").is_some() {
            let flag = done.clone();
            thread::spawn(move || {
                let _ = sd_notify::sd_notify("STATUS=Importing PPM 0.27's data");
                while !flag.load(Ordering::Relaxed) {
                    let _ = sd_notify::sd_notify("EXTEND_TIMEOUT_USEC=60000000");
                    for _ in 0..200 {
                        if flag.load(Ordering::Relaxed) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            });
        }
        Self(done)
    }
}

impl Drop for ExtendStartTimeout {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[cfg(unix)]
fn parent_of(pid: u32) -> Option<u32> {
    proc_info::parent(pid)
}

/// What the process table says about one PID.
#[cfg(unix)]
mod proc_info {
    use std::path::PathBuf;

    #[cfg(target_os = "linux")]
    pub fn args(pid: u32) -> Option<Vec<String>> {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        Some(raw.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect())
    }

    #[cfg(target_os = "linux")]
    pub fn exe(pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    }

    #[cfg(target_os = "linux")]
    pub fn parent(pid: u32) -> Option<u32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat[stat.rfind(')')? + 1..].split_whitespace().nth(1)?.parse().ok()
    }

    #[cfg(target_os = "linux")]
    pub fn is_cloudflared(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "cloudflared")
    }

    #[cfg(not(target_os = "linux"))]
    fn ps(pid: u32, field: &str) -> Option<String> {
        let out = std::process::Command::new("ps").args(["-p", &pid.to_string(), "-o", field]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (out.status.success() && !text.is_empty()).then_some(text)
    }

    /// macOS has no `/proc`: `ps` gives the command line as one string, split on spaces (an argument with a space
    /// in it splits too, which a mode word such as `__edge__` never has).
    #[cfg(not(target_os = "linux"))]
    pub fn args(pid: u32) -> Option<Vec<String>> {
        Some(ps(pid, "command=")?.split_whitespace().map(str::to_owned).collect())
    }

    #[cfg(not(target_os = "linux"))]
    pub fn exe(pid: u32) -> Option<PathBuf> {
        ps(pid, "comm=").map(PathBuf::from)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn parent(pid: u32) -> Option<u32> {
        ps(pid, "ppid=")?.parse().ok()
    }

    #[cfg(not(target_os = "linux"))]
    pub fn is_cloudflared(pid: u32) -> bool {
        exe(pid).is_some_and(|p| p.file_name().is_some_and(|n| n == "cloudflared"))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};
    use std::time::SystemTime;

    /// Every entry under `dir`, with each file's bytes, mode and modification time.
    fn files_of(dir: &Path) -> Vec<(PathBuf, Vec<u8>, u32, Option<SystemTime>)> {
        use std::os::unix::fs::PermissionsExt;
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>, u32, Option<SystemTime>)>) {
            for e in fs::read_dir(dir).unwrap().flatten() {
                let meta = fs::symlink_metadata(e.path()).unwrap();
                let bytes = if meta.is_file() { fs::read(e.path()).unwrap() } else { Vec::new() };
                out.push((e.path(), bytes, meta.permissions().mode(), meta.modified().ok()));
                if meta.is_dir() {
                    walk(&e.path(), out);
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, &mut out);
        out.sort();
        out
    }

    /// 0.27 leaves its last writes in the WAL when it is killed. The snapshot carries them, and neither a file nor a
    /// byte appears or changes beside the source, though the source is held open by its writer the whole time.
    #[test]
    fn a_snapshot_carries_what_only_the_wal_holds_and_leaves_the_source_as_it_was() {
        let tmp = tempfile::tempdir().unwrap();
        let ts = tmp.path().join("ts");
        fs::create_dir(&ts).unwrap();
        let writer = Connection::open(ts.join(TS_DB)).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE t(v TEXT); INSERT INTO t VALUES('in the wal');",
            )
            .unwrap();
        assert!(ts.join("ppm.db-wal").metadata().unwrap().len() > 0);
        let before = files_of(&ts);

        let scratch = tmp.path().join("scratch");
        fs::create_dir(&scratch).unwrap();
        let snap = snapshot_db(&ts.join(TS_DB), &scratch).unwrap();
        assert_eq!(files_of(&ts), before);

        let copy = Connection::open_with_flags(&snap, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let v: String = copy.query_row("SELECT v FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(v, "in the wal");
        let mode: String = copy.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "delete");
        assert!(!scratch.join("ppm.db-wal").exists());
        drop(writer);
    }

    #[test]
    fn a_first_start_needs_no_home_of_this_build_and_a_027_database() {
        let tmp = tempfile::tempdir().unwrap();
        let ts = tmp.path().join(".ppm");
        let rs = tmp.path().join(".ppm-rs");
        assert!(!due(&rs, &ts));
        fs::create_dir(&ts).unwrap();
        assert!(!due(&rs, &ts));
        fs::write(ts.join(TS_DB), b"").unwrap();
        assert!(due(&rs, &ts));
        // An empty folder of this build's own is the way to skip the import.
        fs::create_dir(&rs).unwrap();
        assert!(!due(&rs, &ts));
        fs::remove_dir(&rs).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("elsewhere"), &rs).unwrap();
        assert!(!due(&rs, &ts), "a dangling link in its place is not a missing home");
    }

    #[test]
    fn the_handoff_changes_supervisor_pid_and_nothing_else() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("status.json");
        fs::write(&path, r#"{"supervisorPid":4100,"state":"upgrading","edgePid":4200,"shareUrl":"https://a.trycloudflare.com","port":8080}"#)
            .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        write_supervisor_pid(&path, 5150).unwrap();
        let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            after,
            serde_json::json!({"supervisorPid":5150,"state":"upgrading","edgePid":4200,"shareUrl":"https://a.trycloudflare.com","port":8080})
        );
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1, "no temp file left beside it");
    }

    struct Proc(Child);
    impl Drop for Proc {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    impl Proc {
        fn pid(&self) -> u32 {
            self.0.id()
        }
        fn reaped(&mut self) -> bool {
            for _ in 0..50 {
                if self.0.try_wait().unwrap().is_some() {
                    return true;
                }
                thread::sleep(Duration::from_millis(100));
            }
            false
        }
    }

    /// Waits until `p` shows its new image: the spawner is let go inside `execve` (vfork), a moment before the child's
    /// arguments and name are in place, so `/proc/<pid>/cmdline` can still read empty.
    fn settled(p: Proc) -> Proc {
        for _ in 0..100 {
            if proc_info::args(p.pid()).is_some_and(|a| !a.is_empty()) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        p
    }

    /// A process whose arguments carry a 0.27 mode word (`sh -c 'sleep 60; :' __edge__ …`: `$0` is the word, and the
    /// `:` keeps sh from exec'ing sleep in its place).
    fn ts_mode(mode: &str) -> Proc {
        settled(Proc(Command::new("sh").args(["-c", "sleep 60; :", mode, "8080"]).stdin(Stdio::null()).spawn().unwrap()))
    }

    fn fake_cloudflared(dir: &Path) -> Proc {
        // A link, not a copy: a freshly written executable is "text file busy" while another test thread forks.
        let bin = dir.join("cloudflared");
        std::os::unix::fs::symlink("/bin/sleep", &bin).unwrap();
        settled(Proc(Command::new(&bin).arg("60").spawn().unwrap()))
    }

    fn first(tmp: &Path) -> FirstStart {
        FirstStart {
            ts_home: tmp.join(".ppm"),
            rs_home: tmp.join(".ppm-rs"),
            shim: None,
            managed: true,
            own_pid: std::process::id(),
            own_exe: std::env::current_exe().ok(),
        }
    }

    /// Each leftover is stopped only once its PID is shown to be what 0.27's status calls it: a PID now held by
    /// something else (here a plain `sleep` named as the share host, and a `__edge__` process named as the tunnel) is
    /// left alone.
    #[test]
    fn only_what_the_status_names_and_proves_to_be_027s_is_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let mut edge = ts_mode("__edge__");
        let mut tunnel = fake_cloudflared(tmp.path());
        let stranger = Proc(Command::new("sleep").arg("60").spawn().unwrap());
        let edge_as_tunnel = ts_mode("__edge__");
        let status: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "edgePid": edge.pid(),
            "tunnelPid": tunnel.pid(),
            "shareHostPid": stranger.pid(),
            "shareHostTunnelPid": edge_as_tunnel.pid(),
        }))
        .unwrap();
        let lines = stop_leftovers(&status, &first(tmp.path()));
        assert!(edge.reaped() && tunnel.reaped(), "{lines:?}");
        assert!(super::super::is_pid_running(stranger.pid()));
        assert!(super::super::is_pid_running(edge_as_tunnel.pid()));
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[0].starts_with("Stopped PPM 0.27's edge forwarder"), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains(&format!("shareHostPid {} is now another process", stranger.pid()))));
    }

    /// A live 0.27 server or supervisor stops the import (its database is in use); a dead PID, or one that is no
    /// longer 0.27's, does not.
    #[test]
    fn a_running_027_server_or_supervisor_stops_the_import() {
        let tmp = tempfile::tempdir().unwrap();
        let fs_ = first(tmp.path());
        let server = ts_mode("__serve__");
        let status: Map<String, Value> =
            serde_json::from_value(serde_json::json!({ "pid": server.pid(), "supervisorPid": 2_000_000 })).unwrap();
        assert_eq!(
            still_running(&status, &fs_),
            Some(format!("PPM 0.27's server is still running (PID {})", server.pid()))
        );
        let supervisor = ts_mode("__supervise__");
        let status: Map<String, Value> =
            serde_json::from_value(serde_json::json!({ "supervisorPid": supervisor.pid() })).unwrap();
        let why = still_running(&status, &fs_);
        assert!(
            why.as_deref().is_some_and(|w| w.contains("supervisor is still running")),
            "{why:?}: args {:?}, exe {:?}, running {}",
            proc_info::args(supervisor.pid()),
            proc_info::exe(supervisor.pid()),
            super::super::is_pid_running(supervisor.pid())
        );
        let stranger = Proc(Command::new("sleep").arg("60").spawn().unwrap());
        let status: Map<String, Value> =
            serde_json::from_value(serde_json::json!({ "pid": stranger.pid(), "supervisorPid": 2_000_000 })).unwrap();
        assert_eq!(still_running(&status, &fs_), None);
    }

    /// The handoff is only for the 0.27 supervisor that started this process's launcher, outside a service manager,
    /// mid-upgrade. Here the test process plays the launcher (its parent plays 0.27's supervisor when it carries
    /// `__supervise__`, which a test runner's parent never does).
    #[test]
    fn the_handoff_is_only_for_the_027_supervisor_that_started_the_launcher() {
        let tmp = tempfile::tempdir().unwrap();
        let me = std::process::id();
        let parent = parent_of(me).unwrap();
        let mut fs_ = first(tmp.path());
        fs_.managed = false;
        fs_.shim = Some(me);
        fs_.own_pid = 1_999_999;
        let status: Map<String, Value> =
            serde_json::from_value(serde_json::json!({ "state": "upgrading", "supervisorPid": parent })).unwrap();
        // The parent is not a 0.27 supervisor.
        assert_eq!(handoff_target(&status, &fs_), None);

        // A launcher whose parent is a 0.27 supervisor: `sh -c` with `__supervise__` as `$0`, starting a child.
        let mut child = Command::new("sh")
            .args(["-c", "sleep 60 & echo $!; wait", "__supervise__", "8080", "0.0.0.0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = String::new();
        use std::io::BufRead;
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut out).unwrap();
        let launcher_parent = settled(Proc(child));
        let launcher: u32 = out.trim().parse().unwrap();
        fs_.shim = Some(launcher);
        let status: Map<String, Value> = serde_json::from_value(
            serde_json::json!({ "state": "upgrading", "supervisorPid": launcher_parent.pid() }),
        )
        .unwrap();
        assert_eq!(handoff_target(&status, &fs_), Some(launcher_parent.pid()));
        // Not mid-upgrade, under a service manager, or not started by the launcher: no handoff.
        let mut running = status.clone();
        running.insert("state".into(), "running".into());
        assert_eq!(handoff_target(&running, &fs_), None);
        fs_.managed = true;
        assert_eq!(handoff_target(&status, &fs_), None);
        fs_.managed = false;
        fs_.shim = None;
        assert_eq!(handoff_target(&status, &fs_), None);
        let _ = Command::new("kill").arg(launcher.to_string()).status();
    }

    /// The whole first start on a 0.27 folder with a real 0.27-shaped database: imported into a home that did not
    /// exist, the start reason recorded, the edge stopped, and 0.27's folder byte for byte as it was.
    #[test]
    fn a_first_start_imports_027_and_leaves_its_folder_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let fs_ = first(tmp.path());
        crate::import::tests::make_full_source(&fs_.ts_home.join(TS_DB), &fs_.ts_home);
        let mut edge = ts_mode("__edge__");
        fs::write(
            fs_.ts_home.join("status.json"),
            serde_json::json!({ "state": "upgrading", "supervisorPid": 2_000_000, "edgePid": edge.pid() }).to_string(),
        )
        .unwrap();
        fs::write(fs_.ts_home.join("ppm.dev.db"), b"").unwrap();
        let before = files_of(&fs_.ts_home);

        assert!(due(&fs_.rs_home, &fs_.ts_home));
        let summary = run(&fs_).unwrap();
        assert!(summary.starts_with("1 project(s)"), "{summary}");
        assert_eq!(files_of(&fs_.ts_home), before);
        assert!(edge.reaped());

        let db = crate::storage::open(&fs_.rs_home).unwrap();
        let path: String = db.query_row("SELECT path FROM projects WHERE name='demo'", [], |r| r.get(0)).unwrap();
        assert_eq!(path, "/work/demo");
        let log = fs::read_to_string(fs_.rs_home.join("ppm.log")).unwrap();
        assert!(log.contains("Imported PPM 0.27's data from"), "{log}");
        assert!(log.contains("Stopped PPM 0.27's edge forwarder"), "{log}");
        assert!(log.contains("Not imported: PPM 0.27's profile database(s) ppm.dev.db"), "{log}");
        let reason: Value =
            serde_json::from_str(&fs::read_to_string(fs_.rs_home.join(".restart-reason")).unwrap()).unwrap();
        assert_eq!(reason["kind"], "upgrade");
        assert!(fs_.rs_home.join("ts-import.json").exists());
        assert!(!due(&fs_.rs_home, &fs_.ts_home), "a second start imports nothing");
    }
}
