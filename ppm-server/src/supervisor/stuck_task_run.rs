//! Ending a stuck run of the `\PPM` task (ppm/285).
//!
//! TS 0.27's task runs `wscript run-ppm.vbs`, which starts the watchdog check without waiting and exits within a
//! second. Without VBScript (new Windows 11 installs), or when that start fails, wscript waits on an error box instead,
//! and with `IgnoreNew` and no time limit that one run blocks every later check for good. When this build re-registers
//! such a task (`autostart::stale_windows_task_config`), the new definition runs a JScript launcher with errors kept
//! quiet and limits a run to 5 minutes, but a run already stuck keeps going under the old one (`PT0S`, no limit), and
//! while it holds the task no check runs at all. So every supervisor start of a non-isolated Windows home looks for it
//! at once and then once a minute for 10 minutes (`watch_stuck_runs`): a run 0.27's task started seconds before the
//! hand-over is too young at the first look and old enough at a later one (seen in Windows Sandbox, ppm/394). It ends a
//! run by exact PID and only when proven stuck:
//!
//! - it is `wscript.exe` running this machine's `run-ppm.vbs` (its command line names that file);
//! - it has run for over 2 minutes and has no live child (a working run is gone within a second, even on a slow
//!   machine);
//! - it is not this supervisor or any of its ancestors, so a run that (indirectly) started this supervisor is never
//!   touched;
//! - it cannot share a job with this supervisor: this supervisor is in no job, or the run is in none
//!   (`IsProcessInJob`); a run that might share it is left alone, and that is logged once.
//!
//! Anything not proven is left alone. `schtasks /End` is not used: it ends every instance of the task, whatever
//! started from it.
use crate::win_proc_tree::reaper::ProcessEntry;
use std::path::Path;

/// A working run exits within a second; one older than this is stuck.
#[cfg_attr(not(windows), allow(dead_code))]
const STUCK_AFTER_100NS: u64 = 2 * 60 * 10_000_000;

/// How often, and how many times, the supervisor looks for a stuck run after it starts (`watch_stuck_runs`): at once,
/// then once a minute for 10 minutes. Not for good: only a run started under an older task definition can be stuck
/// for long, and this build's own runs are stopped by the task's 5-minute limit.
#[cfg_attr(not(windows), allow(dead_code))]
const WATCH_EVERY_SECS: u64 = 60;
#[cfg_attr(not(windows), allow(dead_code))]
const WATCH_LOOKS: u32 = 11;

/// The watcher's loop: `look` at once and after each `wait`, `WATCH_LOOKS` times in all, stopping early when a look
/// answers false (it must not try again).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn watch_loop(mut look: impl FnMut(u32) -> bool, mut wait: impl FnMut()) -> u32 {
    let mut looks = 0;
    for n in 0..WATCH_LOOKS {
        if n > 0 {
            wait();
        }
        looks += 1;
        if !look(n) {
            break;
        }
    }
    looks
}

/// Whether a stuck run may be ended given what is known of jobs: never when both this supervisor and the run are in a
/// job (they might share one), nor when either cannot be read.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn may_end_given_jobs(supervisor_in_job: Option<bool>, run_in_job: Option<bool>) -> bool {
    matches!((supervisor_in_job, run_in_job), (Some(false), _) | (Some(true), Some(false)))
}

/// PIDs of this process and its ancestors, following each parent only while it was created before its child (a
/// reused PID ends the chain).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn ancestry(list: &[ProcessEntry], me: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let Some(mut cur) = list.iter().find(|e| e.pid == me) else { return out };
    out.push(cur.pid);
    while let Some(parent) = list.iter().find(|e| e.pid == cur.ppid && e.pid != cur.pid && e.create_time_100ns < cur.create_time_100ns) {
        if out.contains(&parent.pid) {
            break;
        }
        out.push(parent.pid);
        cur = parent;
    }
    out
}

/// True when the script `cmdline` runs is exactly `vbs` (compared without case and with either slash): the first
/// argument after the program that is not a host option (`//B`), quoted or not. Another script that merely mentions the
/// path, or a sibling file (`run-ppm.vbs.bak`), does not count.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn names_vbs(cmdline: &str, vbs: &Path) -> bool {
    let norm = |s: &str| s.replace('/', "\\").to_lowercase();
    let vbs = norm(&vbs.to_string_lossy());
    let (mut args, mut cur, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
    for c in cmdline.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    args.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        args.push(cur);
    }
    let script = args.iter().skip(1).find(|a| !a.starts_with("//"));
    !vbs.is_empty() && script.is_some_and(|s| norm(s) == vbs)
}

/// The stuck runs of the task in `list` (see the module comment). `cmdline_of` reads a process's command line, checked
/// against its creation time; `now_100ns` is the current time in the table's units (FILETIME).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn stuck_runs(
    list: &[ProcessEntry],
    me: u32,
    vbs: &Path,
    now_100ns: u64,
    cmdline_of: &dyn Fn(&ProcessEntry) -> Option<String>,
) -> Vec<ProcessEntry> {
    let mine = ancestry(list, me);
    list.iter()
        // The table's names are lowercased with `.exe` dropped (`reaper::process_name`).
        .filter(|e| e.name == "wscript")
        .filter(|e| !mine.contains(&e.pid))
        .filter(|e| now_100ns.saturating_sub(e.create_time_100ns) > STUCK_AFTER_100NS && e.create_time_100ns > 0)
        .filter(|e| !list.iter().any(|c| c.ppid == e.pid && c.pid != e.pid && c.create_time_100ns >= e.create_time_100ns))
        .filter(|e| cmdline_of(e).is_some_and(|line| names_vbs(&line, vbs)))
        .cloned()
        .collect()
}

#[link(name = "kernel32")]
#[cfg(windows)]
extern "system" {
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
    fn IsProcessInJob(process: *mut std::ffi::c_void, job: *mut std::ffi::c_void, result: *mut i32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
    fn GetProcessTimes(
        process: *mut std::ffi::c_void,
        creation: *mut u64,
        exit: *mut u64,
        kernel: *mut u64,
        user: *mut u64,
    ) -> i32;
    fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
}

/// Whether this process runs in a job; `None` when that cannot be read.
#[cfg(windows)]
fn self_in_job() -> Option<bool> {
    let mut result = 0i32;
    let ok = unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut result) };
    (ok != 0).then_some(result != 0)
}

/// Whether `pid` (created at `created_100ns`, checked on the opened handle) runs in a job; `None` when unreadable.
#[cfg(windows)]
fn process_in_job(pid: u32, created_100ns: u64) -> Option<bool> {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
    let same = unsafe { GetProcessTimes(handle, &mut c, &mut e, &mut k, &mut u) } != 0 && c == created_100ns;
    let mut result = 0i32;
    let ok = same && unsafe { IsProcessInJob(handle, std::ptr::null_mut(), &mut result) } != 0;
    unsafe { CloseHandle(handle) };
    ok.then_some(result != 0)
}

#[cfg(windows)]
fn now_filetime() -> u64 {
    // FILETIME counts 100 ns from 1601-01-01; the Unix epoch is 11_644_473_600 s later.
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (unix.as_nanos() / 100) as u64 + 11_644_473_600 * 10_000_000
}

/// Looks for a stuck run of the task whose wrapper is `vbs` at once and then once a minute for 10 minutes
/// (`watch_loop`), on a thread of its own, ending each proven one (`end_stuck_runs`).
#[cfg(windows)]
pub(crate) fn watch_stuck_runs(home: std::path::PathBuf, vbs: std::path::PathBuf) {
    let _ = std::thread::Builder::new().name("stuck-task-run".into()).spawn(move || {
        let mut told = std::collections::HashSet::new();
        watch_loop(
            |_| {
                end_stuck_runs(&home, &vbs, &mut told);
                true
            },
            || std::thread::sleep(std::time::Duration::from_secs(WATCH_EVERY_SECS)),
        );
    });
}

/// Ends each proven stuck run of the task whose wrapper is `vbs`, logging what it did, and once per run (`told`) why
/// it left one alone.
#[cfg(windows)]
pub(crate) fn end_stuck_runs(home: &Path, vbs: &Path, told: &mut std::collections::HashSet<u32>) {
    use crate::metrics_full::win_collect::read_process_command_line;
    use super::watchdog::watchdog_log;
    let Some(list) = crate::win_proc_tree::reaper::read_windows_process_list() else { return };
    let cmdline_of = |e: &ProcessEntry| read_process_command_line(e.pid, e.create_time_100ns);
    let stuck = stuck_runs(&list, std::process::id(), vbs, now_filetime(), &cmdline_of);
    let me_in_job = if stuck.is_empty() { None } else { self_in_job() };
    for e in stuck {
        let run_in_job = process_in_job(e.pid, e.create_time_100ns);
        if !may_end_given_jobs(me_in_job, run_in_job) {
            if told.insert(e.pid) {
                watchdog_log(
                    home,
                    "WARN",
                    &format!(
                        "the PPM task's run (wscript PID {}) looks stuck, but it and this supervisor may share a job \
                         (supervisor in a job: {me_in_job:?}, run in a job: {run_in_job:?}): leaving it; it holds the task \
                         until Windows signs out or restarts",
                        e.pid
                    ),
                );
            }
            continue;
        }
        // Pinned, then its command line read again: the PID cannot be reused while the pin is held.
        let Some(pin) = crate::platform::ProcessId::from_raw(e.pid as i32).and_then(crate::platform::PinnedProcess::open) else {
            continue;
        };
        if !cmdline_of(&e).is_some_and(|line| names_vbs(&line, vbs)) {
            continue;
        }
        watchdog_log(
            home,
            "WARN",
            &format!(
                "the PPM task's run (wscript PID {}) has been stuck for over 2 minutes with no child (an error box from \
                 an older run-ppm.vbs): ending it so the next check runs",
                e.pid
            ),
        );
        if !super::ts_upgrade::stop(&pin) {
            watchdog_log(home, "ERROR", &format!("the PPM task's stuck run (wscript PID {}) did not exit", e.pid));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VBS: &str = r"C:\Users\u\.ppm\run-ppm.vbs";
    const NOW: u64 = 1_000_000 * 10_000_000;
    const MIN: u64 = 60 * 10_000_000;

    fn p(pid: u32, ppid: u32, name: &str, created: u64) -> ProcessEntry {
        ProcessEntry { pid, ppid, name: name.into(), create_time_100ns: created, started_at: 0 }
    }

    fn lines<'a>(map: &'a [(u32, &'a str)]) -> impl Fn(&ProcessEntry) -> Option<String> + 'a {
        move |e| map.iter().find(|(pid, _)| *pid == e.pid).map(|(_, l)| (*l).to_owned())
    }

    const RUN: &str = r#""C:\Windows\System32\WScript.exe" "C:\Users\u\.ppm\run-ppm.vbs""#;

    /// The stuck run: wscript on run-ppm.vbs for 7 minutes, no child, started by Task Scheduler's svchost.
    #[test]
    fn a_childless_wscript_on_run_ppm_vbs_for_minutes_is_stuck() {
        let list = [
            p(900, 4, "svchost", NOW - 600 * MIN),
            p(5488, 900, "wscript", NOW - 7 * MIN),
            p(7000, 1, "ppm", NOW - MIN),
        ];
        let found = stuck_runs(&list, 7000, Path::new(VBS), NOW, &lines(&[(5488, RUN)]));
        assert_eq!(found.iter().map(|e| e.pid).collect::<Vec<_>>(), vec![5488]);
        // Either slash and any case in the command line.
        let found = stuck_runs(&list, 7000, Path::new(VBS), NOW, &lines(&[(5488, r"wscript c:/users/U/.PPM/run-ppm.vbs")]));
        assert_eq!(found.len(), 1);
    }

    /// The script wscript runs must be exactly the task's run-ppm.vbs: host options before it are fine; another
    /// script that mentions the path, or a sibling file, is not it.
    #[test]
    fn only_the_exact_script_argument_counts() {
        let vbs = Path::new(VBS);
        assert!(names_vbs(RUN, vbs));
        assert!(names_vbs(r#"wscript.exe //B //Nologo "C:\Users\u\.ppm\run-ppm.vbs""#, vbs));
        assert!(names_vbs(r"wscript C:\Users\u\.ppm\run-ppm.vbs", vbs));
        assert!(!names_vbs(r#"wscript other.vbs "C:\Users\u\.ppm\run-ppm.vbs""#, vbs));
        assert!(!names_vbs(r#"wscript "C:\Users\u\.ppm\run-ppm.vbs.bak""#, vbs));
        assert!(!names_vbs(r#"wscript "C:\Users\u\.ppm\old\run-ppm.vbs""#, vbs));
        assert!(!names_vbs("wscript", vbs));
        assert!(!names_vbs("", vbs));
    }

    /// A run in this supervisor's ancestry is never ended, even when it looks stuck (no other child, old, on the vbs).
    #[test]
    fn never_ends_a_run_in_the_supervisors_ancestry() {
        // svchost -> wscript (task run) -> ppm __ensure_supervisor__ (gone) ... -> this supervisor 7000, parented to
        // the wscript directly here so the wscript has a live child: it is excluded twice over. Then the same with the
        // supervisor two levels down through a live watchdog.
        let list = [
            p(900, 4, "svchost", NOW - 600 * MIN),
            p(5488, 900, "wscript", NOW - 7 * MIN),
            p(6000, 5488, "ppm", NOW - 6 * MIN),
            p(7000, 6000, "ppm", NOW - 5 * MIN),
        ];
        assert_eq!(ancestry(&list, 7000), vec![7000, 6000, 5488, 900]);
        assert!(stuck_runs(&list, 7000, Path::new(VBS), NOW, &lines(&[(5488, RUN)])).is_empty());

        // The ancestry alone excludes it, with no live child to count: this supervisor is the wscript's only child.
        let list = [p(5488, 900, "wscript", NOW - 7 * MIN), p(7000, 5488, "ppm", NOW - 6 * MIN)];
        assert!(ancestry(&list, 7000).contains(&5488));
        assert!(stuck_runs(&list, 7000, Path::new(VBS), NOW, &lines(&[(5488, RUN)])).is_empty());
    }

    /// Each condition alone keeps a wscript alive.
    #[test]
    fn anything_not_proven_stuck_is_left_alone() {
        let me = p(7000, 1, "ppm", NOW - MIN);
        let cases: [(&str, Vec<ProcessEntry>, &[(u32, &str)]); 6] = [
            ("young", vec![p(5488, 900, "wscript", NOW - MIN), me.clone()], &[(5488, RUN)]),
            ("has a live child", vec![p(5488, 900, "wscript", NOW - 7 * MIN), p(5600, 5488, "ppm", NOW - 6 * MIN), me.clone()], &[(5488, RUN)]),
            ("another script", vec![p(5488, 900, "wscript", NOW - 7 * MIN), me.clone()], &[(5488, r"wscript C:\Users\u\backup.vbs")]),
            ("command line unreadable", vec![p(5488, 900, "wscript", NOW - 7 * MIN), me.clone()], &[]),
            ("not wscript", vec![p(5488, 900, "cscript", NOW - 7 * MIN), me.clone()], &[(5488, RUN)]),
            ("another user's vbs path", vec![p(5488, 900, "wscript", NOW - 7 * MIN), me.clone()], &[(5488, r"wscript C:\Users\v\.ppm\run-ppm.vbs")]),
        ];
        for (what, list, map) in cases {
            assert!(stuck_runs(&list, 7000, Path::new(VBS), NOW, &lines(map)).is_empty(), "{what}");
        }
        // A "child" created before the wscript is a reused PID's leftover, not its child: the wscript counts as childless.
        let list = [p(5488, 900, "wscript", NOW - 7 * MIN), p(5600, 5488, "x", NOW - 9 * MIN), me];
        assert_eq!(stuck_runs(&list, 7000, Path::new(VBS), NOW, &lines(&[(5488, RUN)])).len(), 1);
    }
    /// The Sandbox case (ppm/394): 0.27's task started a run 30 s before this supervisor took over. The first look finds
    /// it too young; a later look of the 10-minute window, once it is over 2 minutes old, ends it.
    #[test]
    fn a_run_30_s_old_at_the_start_is_ended_by_a_later_look() {
        let start = NOW;
        let list = [p(900, 4, "svchost", start - 600 * MIN), p(5488, 900, "wscript", start - 30 * 10_000_000), p(7000, 1, "ppm", start)];
        let mut ended_at = None;
        let looks = watch_loop(
            |n| {
                let now = start + u64::from(n) * WATCH_EVERY_SECS * 10_000_000;
                if ended_at.is_none() && !stuck_runs(&list, 7000, Path::new(VBS), now, &lines(&[(5488, RUN)])).is_empty() {
                    ended_at = Some(n);
                }
                true
            },
            || {},
        );
        // Looks 0 (30 s old) and 1 (90 s) leave it; look 2 (150 s) ends it.
        assert_eq!(ended_at, Some(2));
        assert_eq!(looks, WATCH_LOOKS);
    }

    /// The looks stop after the window: 11 in all (at once, then once a minute for 10 minutes), with a wait between
    /// each, and none after a look that says to stop.
    #[test]
    fn the_looks_stop_after_the_window() {
        let (mut seen, mut waits) = (Vec::new(), 0);
        let looks = watch_loop(|n| { seen.push(n); true }, || waits += 1);
        assert_eq!(looks, 11);
        assert_eq!(seen, (0..11).collect::<Vec<_>>());
        assert_eq!(waits, 10);
        assert_eq!(WATCH_EVERY_SECS * u64::from(WATCH_LOOKS - 1), 600, "the window is 10 minutes");

        let (mut seen, mut waits) = (0, 0);
        assert_eq!(watch_loop(|_| { seen += 1; seen < 3 }, || waits += 1), 3);
        assert_eq!(waits, 2);
    }

    /// Jobs: a run is ended when this supervisor is in no job, or when the run itself is in none; never when both are
    /// (they might share one) or when it cannot be read.
    #[test]
    fn a_run_that_may_share_this_supervisors_job_is_left_alone() {
        assert!(may_end_given_jobs(Some(false), Some(true)));
        assert!(may_end_given_jobs(Some(false), Some(false)));
        assert!(may_end_given_jobs(Some(false), None));
        assert!(may_end_given_jobs(Some(true), Some(false)));
        assert!(!may_end_given_jobs(Some(true), Some(true)));
        assert!(!may_end_given_jobs(Some(true), None));
        assert!(!may_end_given_jobs(None, Some(false)));
        assert!(!may_end_given_jobs(None, None));
    }
}