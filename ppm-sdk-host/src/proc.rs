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

/// A process a CLI started that can outlive it, pinned by its creation time so a reused pid is never ended. Only
/// Windows has them: there a CLI the SDK ends with TerminateProcess (its SIGTERM, the host's grace kill) or that dies
/// with the host leaves its stdio MCP servers running (measured on the Windows VM, sdk-host.md step 8). On Unix the
/// CLI's process group is signalled instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Leftover {
    pub pid: u32,
    pub created: u64,
}

/// Programs a CLI runs its own shell tools in: what runs below them is something a command started (a dev server
/// left in the background), which Linux leaves running too. TS `cli-leftover-reaper.ts` `SHELLS`.
const SHELLS: &[&str] = &["bash", "sh", "zsh", "powershell", "pwsh", "conhost", "git"];

/// A process as the reaper sees it: its parent and its image name (`processName` in TS: lowercased, `.exe`, `.cmd`,
/// `.bat` and `.com` dropped).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcEntry {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
}

pub fn process_name(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    [".exe", ".cmd", ".bat", ".com"]
        .iter()
        .find_map(|ext| lower.strip_suffix(ext))
        .unwrap_or(&lower)
        .to_owned()
}

/// TS `cliDescendants` (`cli-leftover-reaper.ts`): every subtree under a direct child of the CLI `root` (created at
/// `root_created`) that is not a shell. A child counts only when it started no earlier than its parent (`created`
/// gives a running process's creation time), so a parent pid Windows has since reused never pulls in a stranger.
pub fn cli_leftovers_in(list: &[ProcEntry], root: u32, root_created: u64, created: impl Fn(u32) -> Option<u64>) -> Vec<Leftover> {
    let mut out = Vec::new();
    // (pid, created, inside a shell branch)
    let mut queue: std::collections::VecDeque<(u32, u64, bool)> = std::collections::VecDeque::from([(root, root_created, false)]);
    let mut seen = std::collections::HashSet::from([root]);
    while let Some((parent, parent_created, in_shell)) = queue.pop_front() {
        for child in list.iter().filter(|p| p.ppid == parent && p.pid != parent) {
            if !seen.insert(child.pid) {
                continue;
            }
            let Some(child_created) = created(child.pid).filter(|c| *c >= parent_created) else { continue };
            let shell = in_shell || (parent == root && SHELLS.contains(&child.name.as_str()));
            if !shell {
                out.push(Leftover { pid: child.pid, created: child_created });
            }
            queue.push_back((child.pid, child_created, shell));
        }
    }
    out
}

/// What the CLI `pid` (with the recorded `start`) has started that could outlive it; empty off Windows, or when the
/// CLI is no longer that process.
pub fn leftovers(pid: u32, start: Option<&str>) -> Vec<Leftover> {
    imp::leftovers(pid, start)
}

/// Ends each of `leftovers` that is still the same process (same creation time), never this process. Returns how
/// many were ended. A no-op off Windows.
pub fn reap(leftovers: &[Leftover]) -> usize {
    imp::reap(leftovers)
}

#[cfg(unix)]
mod imp {
    pub fn leftovers(_pid: u32, _start: Option<&str>) -> Vec<super::Leftover> {
        Vec::new()
    }

    pub fn reap(_leftovers: &[super::Leftover]) -> usize {
        0
    }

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
        created_by(&open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?)
    }

    /// Creation time of the running process behind `handle` (opened with query access).
    fn created_by(handle: &Owned) -> Option<u64> {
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
        entries().into_iter().map(|e| (e.pid, e.ppid)).collect()
    }

    /// Every process with its parent and image name.
    fn entries() -> Vec<super::ProcEntry> {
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
            let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            out.push(super::ProcEntry {
                pid: entry.th32ProcessID,
                ppid: entry.th32ParentProcessID,
                name: super::process_name(&String::from_utf16_lossy(&entry.szExeFile[..len])),
            });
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

    pub fn leftovers(pid: u32, start: Option<&str>) -> Vec<super::Leftover> {
        let Some(root) = created(pid) else { return Vec::new() };
        if start.is_some_and(|s| s != root.to_string()) {
            return Vec::new();
        }
        super::cli_leftovers_in(&entries(), pid, root, created)
    }

    pub fn reap(leftovers: &[super::Leftover]) -> usize {
        let me = std::process::id();
        let mut ended = 0;
        // Deepest first, as the snapshot lists parents before their children.
        for l in leftovers.iter().rev() {
            if l.pid == me {
                continue;
            }
            // Checked and ended through one handle, so the pid cannot change hands in between.
            let Some(handle) = open(l.pid, PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION) else { continue };
            // SAFETY: valid handle with PROCESS_TERMINATE access.
            if created_by(&handle) == Some(l.created) && unsafe { TerminateProcess(handle.0, 1) } != 0 {
                ended += 1;
            }
        }
        ended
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

#[cfg(test)]
mod leftover_tests {
    use super::*;

    fn p(pid: u32, ppid: u32, name: &str) -> ProcEntry {
        ProcEntry { pid, ppid, name: process_name(name) }
    }

    #[test]
    fn a_cli_s_mcp_subtrees_are_its_leftovers_and_its_shells_are_not() {
        // Measured on the Windows VM: claude.exe (10) ran conhost and `cmd /c bun stub` (with its own conhost).
        let list = vec![
            p(10, 1, "claude.exe"),
            p(11, 10, "conhost.exe"),
            p(12, 10, "cmd.exe"),
            p(13, 12, "conhost.exe"),
            p(14, 12, "bun.exe"),
            p(15, 10, "powershell.exe"),
            p(16, 15, "node.exe"), // a dev server a shell tool left: not the reaper's
            p(17, 10, "node.EXE"),
            p(18, 17, "node.exe"),
            p(20, 99, "unrelated.exe"),
        ];
        let created = |pid: u32| Some(1000 + u64::from(pid));
        let got: Vec<u32> = cli_leftovers_in(&list, 10, 1010, created).into_iter().map(|l| l.pid).collect();
        assert_eq!(got, vec![12, 17, 13, 14, 18]);
        assert_eq!(cli_leftovers_in(&list, 10, 1010, created)[0], Leftover { pid: 12, created: 1012 });
    }

    #[test]
    fn a_child_older_than_its_parent_is_a_reused_parent_pid_and_is_left_alone() {
        let list = vec![p(10, 1, "claude"), p(12, 10, "cmd"), p(14, 12, "bun"), p(30, 10, "stranger")];
        // 30 names 10 as its parent but started before it: it belonged to an earlier owner of that pid.
        let created = |pid: u32| match pid {
            30 => Some(5),
            12 => Some(2000),
            14 => Some(1500), // older than its parent cmd: not under it either
            _ => None,
        };
        let got: Vec<u32> = cli_leftovers_in(&list, 10, 1000, created).into_iter().map(|l| l.pid).collect();
        assert_eq!(got, vec![12]);
        // A process gone by the time it is read is skipped.
        assert!(cli_leftovers_in(&list, 10, 1000, |_| None).is_empty());
    }

    #[test]
    fn names_are_normalised_like_ts() {
        assert_eq!(process_name("Claude.EXE"), "claude");
        assert_eq!(process_name("npx.cmd"), "npx");
        assert_eq!(process_name("bash"), "bash");
    }
}
