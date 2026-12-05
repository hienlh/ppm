//! The OS calls the CLI registry needs: a process's start time (so a reused pid is never taken for the CLI), and
//! ending a CLI with whatever it started. On Unix the host spawns each CLI as the leader of its own process group
//! (`scripts/sdk-host/cli-group.ts`), so the group is signalled. Windows has no groups: the CLI's tree is ended by
//! lineage, a child counted only when it started no earlier than its parent (a parent pid on Windows may name a
//! process that is long gone, its pid reused).

/// A process's start time as an opaque string, `None` when it is not running (or cannot be read).
pub fn start_time(pid: u32) -> Option<String> {
    imp::start_time(pid)
}

/// The CLI is still there: its leader with the recorded start time, or (Unix) any member of its group.
pub fn alive(pid: u32, start: Option<&str>) -> bool {
    let leader = match (start_time(pid), start) {
        (Some(now), Some(then)) => now == then,
        (Some(_), None) => true,
        (None, _) => false,
    };
    leader || imp::group_alive(pid)
}

/// Asks the CLI and everything it started to stop (SIGTERM to its group; on Windows the same as [`kill`]).
pub fn terminate(pid: u32, start: Option<&str>) {
    imp::terminate(pid, start)
}

/// Ends the CLI and everything it started (SIGKILL to its group; on Windows its tree by lineage).
pub fn kill(pid: u32, start: Option<&str>) {
    imp::kill(pid, start)
}

#[cfg(unix)]
mod imp {
    pub fn start_time(pid: u32) -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let rest = &stat[stat.rfind(')')? + 2..];
            let fields: Vec<&str> = rest.split(' ').collect();
            // Field 3 (state) is fields[0]; a zombie has exited. Field 22 (starttime) is fields[19].
            if matches!(fields.first(), Some(&"Z") | Some(&"X")) {
                return None;
            }
            fields.get(19).map(|s| (*s).to_owned())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let out = std::process::Command::new("ps").args(["-o", "lstart=", "-p", &pid.to_string()]).output().ok()?;
            let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            (out.status.success() && !text.is_empty()).then_some(text)
        }
    }

    fn signal_group(pgid: u32, signal: libc::c_int) -> bool {
        let Ok(pgid) = libc::pid_t::try_from(pgid) else { return false };
        if pgid <= 1 {
            return false;
        }
        // SAFETY: kill(2) with a negative pid signals that process group; it touches no memory.
        unsafe { libc::kill(-pgid, signal) == 0 }
    }

    pub fn group_alive(pgid: u32) -> bool {
        signal_group(pgid, 0)
    }

    pub fn terminate(pid: u32, _start: Option<&str>) {
        signal_group(pid, libc::SIGTERM);
    }

    pub fn kill(pid: u32, _start: Option<&str>) {
        signal_group(pid, libc::SIGKILL);
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_TERMINATE,
    };

    const STILL_ACTIVE: u32 = 259;

    struct Owned(HANDLE);
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: the handle came from OpenProcess/CreateToolhelp32Snapshot and is closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn open(pid: u32, access: u32) -> Option<Owned> {
        // SAFETY: OpenProcess takes plain values; a null result is checked.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        (!handle.is_null()).then_some(Owned(handle))
    }

    /// Creation time (100 ns since 1601) of a running process.
    fn created(pid: u32) -> Option<u64> {
        let handle = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let mut code = 0u32;
        // SAFETY: valid handle and out-pointers to locals.
        if unsafe { GetExitCodeProcess(handle.0, &mut code) } == 0 || code != STILL_ACTIVE {
            return None;
        }
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut c, mut e, mut k, mut u) = (zero, zero, zero, zero);
        // SAFETY: valid handle and out-pointers to locals.
        if unsafe { GetProcessTimes(handle.0, &mut c, &mut e, &mut k, &mut u) } == 0 {
            return None;
        }
        Some(((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64)
    }

    pub fn start_time(pid: u32) -> Option<String> {
        created(pid).map(|t| t.to_string())
    }

    pub fn group_alive(_pid: u32) -> bool {
        false
    }

    /// (pid, parent pid) of every process.
    fn processes() -> Vec<(u32, u32)> {
        // SAFETY: plain values; the result is checked against INVALID_HANDLE_VALUE.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let snap = Owned(snap);
        let mut out = Vec::new();
        // SAFETY: PROCESSENTRY32W is plain data; dwSize is set before the first call as the API requires.
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: valid snapshot handle and entry.
        let mut more = unsafe { Process32FirstW(snap.0, &mut entry) } != 0;
        while more {
            out.push((entry.th32ProcessID, entry.th32ParentProcessID));
            // SAFETY: as above.
            more = unsafe { Process32NextW(snap.0, &mut entry) } != 0;
        }
        out
    }

    /// The root (when it still has the recorded start time) and its descendants, each child started no earlier
    /// than its parent.
    fn lineage(pid: u32, start: Option<&str>) -> Vec<u32> {
        let Some(root) = created(pid) else { return Vec::new() };
        if start.is_some_and(|s| s != root.to_string()) {
            return Vec::new();
        }
        let all = processes();
        let mut found = vec![(pid, root)];
        let mut at = 0;
        while at < found.len() {
            let (parent, parent_start) = found[at];
            for &(child, ppid) in &all {
                if ppid != parent || child == parent || found.iter().any(|(p, _)| *p == child) {
                    continue;
                }
                if let Some(child_start) = created(child).filter(|c| *c >= parent_start) {
                    found.push((child, child_start));
                }
            }
            at += 1;
        }
        found.into_iter().map(|(p, _)| p).collect()
    }

    pub fn terminate(pid: u32, start: Option<&str>) {
        kill(pid, start)
    }

    pub fn kill(pid: u32, start: Option<&str>) {
        // Children first, so none is left running under a dead parent while we walk.
        for p in lineage(pid, start).into_iter().rev() {
            if let Some(handle) = open(p, PROCESS_TERMINATE) {
                // SAFETY: valid handle with PROCESS_TERMINATE access.
                unsafe { TerminateProcess(handle.0, 1) };
            }
        }
    }

    /// The Job object every host generation is put in, with `KILL_ON_JOB_CLOSE`: the handle is never closed, so
    /// the host and the CLIs it starts end when the Rust process does, however it ends.
    pub fn job() -> Option<HANDLE> {
        use std::sync::OnceLock;
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        static JOB: OnceLock<Option<usize>> = OnceLock::new();
        JOB.get_or_init(|| {
            // SAFETY: null attributes and name are allowed.
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                return None;
            }
            // SAFETY: plain data, zero is a valid starting value.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: valid job handle; the pointer and size describe `info`.
            let ok = unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            (ok != 0).then_some(job as usize)
        })
        .map(|h| h as HANDLE)
    }

    /// Puts the host in [`job`]. False when Windows refused (the host still runs; it only loses the tie).
    ///
    /// # Safety
    /// `process` must be a valid process handle (the spawned host's) for the duration of the call.
    pub unsafe fn assign_to_job(process: HANDLE) -> bool {
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        // SAFETY: the job handle is valid for the life of the process; the caller vouches for `process`.
        job().is_some_and(|job| unsafe { AssignProcessToJobObject(job, process) } != 0)
    }
}

#[cfg(windows)]
pub use imp::assign_to_job;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};

    fn spawn_group(script: &str) -> std::process::Child {
        // Each script prints `ready` once its traps are set, so no signal lands before them.
        use std::io::BufRead;
        let mut child = std::process::Command::new("sh")
            .args(["-c", script])
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line, "ready\n");
        child
    }

    fn wait_gone(pid: u32, start: Option<&str>) -> bool {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if !alive(pid, start) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn terminate_ends_a_group_and_a_reused_pid_is_not_the_cli() {
        let mut child = spawn_group("sleep 30 & echo ready; sleep 30; wait");
        let pid = child.id();
        let start = start_time(pid);
        assert!(start.is_some());
        assert!(alive(pid, start.as_deref()));
        terminate(pid, start.as_deref());
        child.wait().unwrap();
        assert!(wait_gone(pid, start.as_deref()), "group still alive");
        // A start time that does not match is another process: with no group left, it is not our CLI.
        assert!(!alive(pid, Some("0")));
    }

    #[test]
    fn kill_ends_a_group_that_ignores_sigterm() {
        let mut child = spawn_group(r#"trap "" TERM; sleep 30 & echo ready; while :; do sleep 1; done"#);
        let pid = child.id();
        let start = start_time(pid);
        terminate(pid, start.as_deref());
        std::thread::sleep(Duration::from_millis(300));
        assert!(alive(pid, start.as_deref()), "ignores SIGTERM");
        kill(pid, start.as_deref());
        child.wait().unwrap();
        assert!(wait_gone(pid, start.as_deref()));
    }
}
