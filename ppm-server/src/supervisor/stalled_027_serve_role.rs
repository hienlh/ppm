//! A stalled PPM 0.27 binary install that keeps starting this binary as its server (ppm/285).
//!
//! After its updater put this build in place of `ppm.exe`, 0.27 could not respawn itself (`stalled_027`) and keeps
//! running from `ppm.exe.old`. Its supervisor restarts its server with `ppm.exe __serve__ …`, which is now this binary:
//! the server refuses 0.27's unmoved data, and after ten crashes 0.27 pauses. The `\PPM` task that would finish the
//! upgrade (`__ensure_supervisor__`) may never run: 0.27's task runs `wscript run-ppm.vbs`, and on a Windows without
//! VBScript (new Windows 11 installs) wscript stops on an error box before the first line; under `IgnoreNew` with no
//! time limit, every later check is skipped.
//!
//! So the server role hands over itself: when it is proven that its parent is that 0.27 supervisor (the supervisor
//! `status.json` names, running exactly this binary's path plus `.old`, read from the process itself) and 0.27's data
//! has not been moved yet, it starts PPM's watchdog check (`__ensure_supervisor__`) detached, which stops 0.27 and
//! starts this build through the same proven, logged path the task uses. The check runs outside the server's job: 0.27
//! may have put its server in a kill-on-close job, and stopping the supervisor would then end the server and anything
//! it started there. One check every 3 minutes at most, as 0.27 restarts its server up to ten times.
use super::stalled_027::{proven_027, Proven};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The marker a hand-over writes (its time, ms), so 0.27's next restarts of its server do not start another check.
#[cfg_attr(not(windows), allow(dead_code))]
const MARKER: &str = "finish-027-handover";

/// How long one hand-over is given before another server start may start the check again.
#[cfg_attr(not(windows), allow(dead_code))]
const MARKER_TTL_MS: i64 = 3 * 60_000;

/// The proven 0.27 supervisor when it is `parent`: the supervisor `status` names, running this binary renamed aside.
/// `None` for any other parent, an unreadable one, or a supervisor that is not proven (`proven_027`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn proven_parent(
    parent: Option<u32>,
    status: &Value,
    own_exe: &Path,
    image_of: &dyn Fn(u32) -> Option<PathBuf>,
) -> Option<Proven> {
    let parent = parent.filter(|&p| p > 1)?;
    proven_027(status, own_exe, image_of).into_iter().find(|p| p.key == "supervisorPid" && p.pid == parent)
}

/// True while an earlier hand-over (its marker's time, ms) is still within its 3 minutes; a marker from the future
/// (a clock set back) does not count.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn handover_recent(marker_ms: Option<i64>, now_ms: i64) -> bool {
    marker_ms.is_some_and(|at| at <= now_ms && now_ms - at < MARKER_TTL_MS)
}

/// The parent of this process, from the process table: only a parent created before this process counts (a reused
/// PID never does).
#[cfg(windows)]
fn parent_pid() -> Option<u32> {
    let table = crate::win_proc_tree::reaper::read_windows_process_list()?;
    let me = table.iter().find(|e| e.pid == std::process::id())?;
    table.iter().find(|e| e.pid == me.ppid && e.create_time_100ns < me.create_time_100ns).map(|e| e.pid)
}

#[cfg(windows)]
fn image_of(pid: u32) -> Option<PathBuf> {
    let table = crate::win_proc_tree::reaper::read_windows_process_list()?;
    let e = table.into_iter().find(|e| e.pid == pid)?;
    super::ts_upgrade::process_exe_created(pid, e.create_time_100ns)
}

/// Run by the server role before it opens the database: when the proof holds (see the module comment) and 0.27's
/// data for `rust_db` is not moved yet, starts the watchdog check and waits up to 90 s for it. Returns whether it did;
/// the caller then goes on as before (and refuses the unmoved data, if the check has not moved it).
#[cfg(windows)]
pub(crate) fn hand_over(home: &Path, rust_db: &str) -> bool {
    use super::watchdog::watchdog_log;
    if crate::storage::home_kind() != crate::storage::HomeKind::TsHome
        || !crate::import::adopt::adoption_pending(home, rust_db).unwrap_or(false)
    {
        return false;
    }
    let Ok(own_exe) = std::env::current_exe() else { return false };
    let status = super::state::read_status(home);
    let Some(parent) = proven_parent(parent_pid(), &status, &own_exe, &image_of) else { return false };
    let now = super::start_reason::now_ms();
    let marker = home.join(MARKER);
    let marker_ms = std::fs::read_to_string(&marker).ok().and_then(|s| s.trim().parse::<i64>().ok());
    if handover_recent(marker_ms, now) {
        watchdog_log(
            home,
            "INFO",
            &format!(
                "PPM 0.27's supervisor (PID {}) started this version as its server again; the hand-over started {}s ago \
                 is still under way",
                parent.pid,
                (now - marker_ms.unwrap_or(now)) / 1000
            ),
        );
        return false;
    }
    let _ = std::fs::write(&marker, now.to_string());
    watchdog_log(
        home,
        "WARN",
        &format!(
            "PPM 0.27's supervisor (PID {}) runs from {}, the binary this upgrade replaced, and started this version as \
             its server: starting PPM's watchdog check to finish the upgrade",
            parent.pid,
            parent.image.display()
        ),
    );
    let mut child = match spawn_check(&own_exe) {
        Ok(c) => c,
        Err(e) => {
            watchdog_log(home, "ERROR", &format!("could not start PPM's watchdog check: {e}"));
            let _ = std::fs::remove_file(&marker);
            return false;
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    while std::time::Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    true
}

/// `<this exe> __ensure_supervisor__`, hidden, in its own group, out of this process's job when the job allows it
/// (`CREATE_BREAKAWAY_FROM_JOB`; a job that refuses breakaway fails the spawn, and it is retried without).
#[cfg(windows)]
fn spawn_check(exe: &Path) -> std::io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
    let spawn = |flags: u32| {
        crate::hidden_spawn::command(exe)
            .arg("__ensure_supervisor__")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    spawn(base | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| spawn(base))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const OWN: &str = r"C:\Users\u\.ppm\bin\ppm.exe";
    const OLD: &str = r"C:\Users\u\.ppm\bin\ppm.exe.old";

    fn images<'a>(map: &'a [(u32, &'a str)]) -> impl Fn(u32) -> Option<PathBuf> + 'a {
        move |pid| map.iter().find(|(p, _)| *p == pid).map(|(_, i)| PathBuf::from(*i))
    }

    /// Started by the stalled 0.27's supervisor: proven, whatever runs as its recorded server.
    #[test]
    fn a_server_started_by_the_stalled_027_supervisor_hands_over() {
        let status = json!({ "supervisorPid": 4100, "pid": 4200 });
        let found = proven_parent(Some(4100), &status, Path::new(OWN), &images(&[(4100, OLD), (4200, OLD)]));
        assert_eq!(found.map(|p| (p.key, p.pid)), Some(("supervisorPid", 4100)));
        // Its server PID is often already dead (it is this process's predecessor): the supervisor alone proves it.
        let found = proven_parent(Some(4100), &status, Path::new(OWN), &images(&[(4100, OLD)]));
        assert_eq!(found.map(|p| p.pid), Some(4100));
    }

    /// Any other parent never hands over: a shell, a scheduler, the recorded server, an unknown parent.
    #[test]
    fn a_server_with_another_parent_never_hands_over() {
        let status = json!({ "supervisorPid": 4100, "pid": 4200 });
        let map = [(4100, OLD), (4200, OLD), (5000, r"C:\Windows\explorer.exe")];
        for parent in [Some(5000), Some(4200), Some(1), None] {
            assert!(proven_parent(parent, &status, Path::new(OWN), &images(&map)).is_none(), "{parent:?}");
        }
    }

    /// A parent that is the recorded supervisor but not this binary renamed aside: an ordinary 0.28 supervisor (a
    /// Rust-to-Rust upgrade), 0.27 elsewhere, or an unrelated process with a similar name. Never.
    #[test]
    fn a_supervisor_not_running_this_binary_renamed_aside_never_hands_over() {
        let status = json!({ "supervisorPid": 4100 });
        for image in [
            OWN,
            r"C:\Program Files\Other\ppm.exe.old",
            r"C:\Users\u\Downloads\ppm.exe.old",
            r"C:\Users\u\.ppm\bin\ppm-old.exe",
            r"C:\Users\u\.ppm\bin\ppm.exe.old.bak",
        ] {
            assert!(proven_parent(Some(4100), &status, Path::new(OWN), &images(&[(4100, image)])).is_none(), "{image}");
        }
        // No supervisor recorded, or one that cannot be read.
        assert!(proven_parent(Some(4100), &json!({}), Path::new(OWN), &images(&[(4100, OLD)])).is_none());
        assert!(proven_parent(Some(4100), &status, Path::new(OWN), &images(&[])).is_none());
    }

    #[test]
    fn one_hand_over_every_three_minutes() {
        let now = 10_000_000;
        assert!(!handover_recent(None, now));
        assert!(handover_recent(Some(now - 1_000), now));
        assert!(handover_recent(Some(now - MARKER_TTL_MS + 1), now));
        assert!(!handover_recent(Some(now - MARKER_TTL_MS), now), "an old marker lets the next start try again");
        assert!(!handover_recent(Some(now + 60_000), now), "a marker from the future (clock set back) does not count");
    }
}
