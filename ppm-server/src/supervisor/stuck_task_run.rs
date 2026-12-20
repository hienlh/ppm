//! Ending a stuck run of the `\PPM` task (ppm/285).
//!
//! TS 0.27's task runs `wscript run-ppm.vbs`, which starts the watchdog check without waiting and exits within a
//! second. Without VBScript (new Windows 11 installs), or when that start fails, wscript waits on an error box instead,
//! and with `IgnoreNew` and no time limit that one run blocks every later check for good. When this build re-registers
//! such a task (`autostart::stale_windows_task_config`), the new definition runs a JScript launcher with errors kept
//! quiet and limits a run to 5 minutes, but a run already stuck keeps going under the old one. So the supervisor ends
//! it, by exact PID and only when proven stuck:
//!
//! - it is `wscript.exe` running this machine's `run-ppm.vbs` (its command line names that file);
//! - it has run for over 2 minutes and has no live child (a working run is gone within a second);
//! - it is not this supervisor or any of its ancestors, so a run that (indirectly) started this supervisor is never
//!   touched;
//! - this supervisor is in no job, so ending a process cannot reach it through a job's kill-on-close.
//!
//! Anything not proven is left alone and logged; the 5-minute limit takes care of it from then on. `schtasks /End` is
//! not used: it ends every instance of the task, whatever started from it.
use crate::win_proc_tree::reaper::ProcessEntry;
use std::path::Path;

/// A working run exits within a second; one older than this is stuck.
#[cfg_attr(not(windows), allow(dead_code))]
const STUCK_AFTER_100NS: u64 = 2 * 60 * 10_000_000;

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

/// True when `cmdline` runs `vbs` (compared without case and with either slash).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn names_vbs(cmdline: &str, vbs: &Path) -> bool {
    let norm = |s: &str| s.replace('/', "\\").to_lowercase();
    let vbs = norm(&vbs.to_string_lossy());
    !vbs.is_empty() && norm(cmdline).contains(&vbs)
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

#[cfg(windows)]
fn in_job() -> Option<bool> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn IsProcessInJob(process: *mut std::ffi::c_void, job: *mut std::ffi::c_void, result: *mut i32) -> i32;
    }
    let mut result = 0i32;
    let ok = unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut result) };
    (ok != 0).then_some(result != 0)
}

#[cfg(windows)]
fn now_filetime() -> u64 {
    // FILETIME counts 100 ns from 1601-01-01; the Unix epoch is 11_644_473_600 s later.
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (unix.as_nanos() / 100) as u64 + 11_644_473_600 * 10_000_000
}

/// Ends each proven stuck run of the task whose wrapper is `vbs`, logging what it did and why it left anything alone.
#[cfg(windows)]
pub(crate) fn end_stuck_runs(home: &Path, vbs: &Path) {
    use crate::metrics_full::win_collect::read_process_command_line;
    use super::watchdog::watchdog_log;
    let Some(list) = crate::win_proc_tree::reaper::read_windows_process_list() else { return };
    let cmdline_of = |e: &ProcessEntry| read_process_command_line(e.pid, e.create_time_100ns);
    let stuck = stuck_runs(&list, std::process::id(), vbs, now_filetime(), &cmdline_of);
    if stuck.is_empty() {
        return;
    }
    if in_job() != Some(false) {
        watchdog_log(
            home,
            "WARN",
            &format!(
                "the PPM task has a stuck run (wscript PID {}), but this supervisor runs in a job (or that cannot be read): \
                 leaving it; the task's 5-minute limit ends it",
                stuck[0].pid
            ),
        );
        return;
    }
    for e in stuck {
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
                "the PPM task's run (wscript PID {}) has been stuck for over 2 minutes with no child (an error box from an \
                 older run-ppm.vbs): ending it so the next check runs",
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
}
