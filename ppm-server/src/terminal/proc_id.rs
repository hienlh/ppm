#[cfg(any(target_os = "macos", test))]
use std::collections::HashMap;

/// Monotonic/wall process start timestamp used to prevent PID reuse from misdirecting signals.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ProcStart {
    pub sec: u64,
    pub usec: u64,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug)]
pub(super) struct ProcRow {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub start: ProcStart,
}

/// Collects a process and all processes belonging to its process group (`pgid == root_pid`) or
/// descended from them, filtering out any process older than its parent/root (reused PID guard).
/// Returns entries parent-before-child so callers can iterate in reverse to kill leaves first.
#[cfg(any(target_os = "macos", test))]
pub(super) fn collect_tree_members(
    root_pid: u32,
    root_start: ProcStart,
    snapshot: &HashMap<u32, ProcRow>,
) -> Vec<(u32, ProcStart)> {
    let mut members: Vec<(u32, ProcStart)> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    if let Some(root) = snapshot.get(&root_pid) {
        if root.start == root_start {
            members.push((root.pid, root.start));
            seen.insert(root.pid);
        }
    }

    // Include any surviving members of the private process group even if the leader exited.
    let mut pgrp_members: Vec<ProcRow> = snapshot
        .values()
        .copied()
        .filter(|row| row.pgid == root_pid && row.start >= root_start && !seen.contains(&row.pid))
        .collect();
    pgrp_members.sort_by_key(|r| (r.start, r.pid));
    for row in pgrp_members {
        if seen.insert(row.pid) {
            members.push((row.pid, row.start));
        }
    }

    // BFS over direct children whose start time is not older than their parent.
    let mut by_ppid: HashMap<u32, Vec<ProcRow>> = HashMap::new();
    for row in snapshot.values().copied() {
        by_ppid.entry(row.ppid).or_default().push(row);
    }
    for list in by_ppid.values_mut() {
        list.sort_by_key(|r| (r.start, r.pid));
    }

    let mut idx = 0;
    while idx < members.len() {
        let (pid, parent_start) = members[idx];
        if let Some(children) = by_ppid.get(&pid) {
            for child in children {
                if child.start >= parent_start && seen.insert(child.pid) {
                    members.push((child.pid, child.start));
                }
            }
        }
        idx += 1;
    }

    members
}

// ---- macOS libproc identity & start-time verified signaling ----

/// When `pid` started, in milliseconds since the epoch, as the kernel records it (`proc_pidinfo`); `None` when the
/// process is gone or cannot be read. What lets `ppm stop` tell a recorded pid from an unrelated process that reused it.
#[cfg(target_os = "macos")]
pub(crate) fn started_at_ms(pid: u32) -> Option<i64> {
    let start = macos::start_time(i32::try_from(pid).ok()?)?;
    Some(i64::try_from(start.sec).ok()?.checked_mul(1000)? + i64::try_from(start.usec / 1000).ok()?)
}

#[cfg(target_os = "macos")]
pub(super) mod macos {
    use super::{ProcRow, ProcStart};
    use std::collections::HashMap;
    use std::ffi::{c_char, c_int, c_void};

    const PROC_ALL_PIDS: u32 = 1;
    const PROC_PIDTBSDINFO: c_int = 3;
    const MAXCOMLEN: usize = 16;

    // Exact Darwin `struct proc_bsdinfo` layout from <sys/proc_info.h> / libc-0.2.191 (136 bytes).
    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ProcBsdInfo {
        pbi_flags: u32,
        pbi_status: u32,
        pbi_xstatus: u32,
        pbi_pid: u32,
        pbi_ppid: u32,
        pbi_uid: u32,
        pbi_gid: u32,
        pbi_ruid: u32,
        pbi_rgid: u32,
        pbi_svuid: u32,
        pbi_svgid: u32,
        rfu_1: u32,
        pbi_comm: [c_char; MAXCOMLEN],
        pbi_name: [c_char; 32],
        pbi_nfiles: u32,
        pbi_pgid: u32,
        pbi_pjobc: u32,
        e_tdev: u32,
        e_tpgid: u32,
        pbi_nice: i32,
        pbi_start_tvsec: u64,
        pbi_start_tvusec: u64,
    }

    extern "C" {
        fn proc_listpids(t: u32, typeinfo: u32, buffer: *mut c_void, buffersize: c_int) -> c_int;
        fn proc_pidinfo(
            pid: c_int,
            flavor: c_int,
            arg: u64,
            buffer: *mut c_void,
            buffersize: c_int,
        ) -> c_int;
    }

    fn bsd_info(pid: i32) -> Option<ProcBsdInfo> {
        if pid <= 0 {
            return None;
        }
        let mut info: ProcBsdInfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<ProcBsdInfo>() as c_int;
        let ret = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut ProcBsdInfo).cast::<c_void>(),
                size,
            )
        };
        if ret == size && info.pbi_pid == pid as u32 {
            Some(info)
        } else {
            None
        }
    }

    pub(in crate::terminal) fn start_time(pid: i32) -> Option<ProcStart> {
        let info = bsd_info(pid)?;
        Some(ProcStart {
            sec: info.pbi_start_tvsec,
            usec: info.pbi_start_tvusec,
        })
    }

    pub(in crate::terminal) fn snapshot() -> HashMap<u32, ProcRow> {
        let bytes = unsafe { proc_listpids(PROC_ALL_PIDS, 0, std::ptr::null_mut(), 0) };
        if bytes <= 0 {
            return HashMap::new();
        }
        let elem = std::mem::size_of::<i32>();
        let cap = (bytes as usize / elem).saturating_add(64);
        let mut pids = vec![0i32; cap];
        let written = unsafe {
            proc_listpids(
                PROC_ALL_PIDS,
                0,
                pids.as_mut_ptr().cast::<c_void>(),
                (pids.len() * elem) as c_int,
            )
        };
        if written <= 0 {
            return HashMap::new();
        }
        let count = (written as usize / elem).min(pids.len());
        let mut out = HashMap::new();
        for &pid in &pids[..count] {
            if pid <= 0 {
                continue;
            }
            if let Some(info) = bsd_info(pid) {
                out.insert(
                    info.pbi_pid,
                    ProcRow {
                        pid: info.pbi_pid,
                        ppid: info.pbi_ppid,
                        pgid: info.pbi_pgid,
                        start: ProcStart {
                            sec: info.pbi_start_tvsec,
                            usec: info.pbi_start_tvusec,
                        },
                    },
                );
            }
        }
        out
    }

    pub(in crate::terminal) fn signal_if_same(
        pid: i32,
        expected: ProcStart,
        signal: rustix::process::Signal,
    ) -> bool {
        if start_time(pid) != Some(expected) {
            return false;
        }
        let Some(rpid) = rustix::process::Pid::from_raw(pid) else {
            return false;
        };
        rustix::process::kill_process(rpid, signal).is_ok()
    }
}

// ---- Windows process handle + creation-time verification + Job Object ----

#[cfg(windows)]
pub(crate) mod win {
    use std::ffi::c_void;
    use std::io;

    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_SET_QUOTA: u32 = 0x0100;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const STILL_ACTIVE: u32 = 259;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::size_of::<JobObjectExtendedLimitInformation>() == 144);

    #[repr(C)]
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
        fn GetProcessTimes(
            process: *mut c_void,
            creation_time: *mut FileTime,
            exit_time: *mut FileTime,
            kernel_time: *mut FileTime,
            user_time: *mut FileTime,
        ) -> i32;
        fn GetExitCodeProcess(process: *mut c_void, exit_code: *mut u32) -> i32;
        fn TerminateProcess(process: *mut c_void, exit_code: u32) -> i32;
        fn CloseHandle(object: *mut c_void) -> i32;
        fn CreateJobObjectW(job_attributes: *const c_void, name: *const u16) -> *mut c_void;
        fn QueryInformationJobObject(
            job: *mut c_void,
            info_class: u32,
            info: *mut c_void,
            info_length: u32,
            return_length: *mut u32,
        ) -> i32;
        fn SetInformationJobObject(
            job: *mut c_void,
            info_class: u32,
            info: *const c_void,
            info_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
    }

    struct OwnedHandle(*mut c_void);

    // Win32 kernel object HANDLEs are process-wide and safe to send/share across threads.
    unsafe impl Send for OwnedHandle {}
    unsafe impl Sync for OwnedHandle {}

    impl OwnedHandle {
        fn from_raw(raw: *mut c_void) -> io::Result<Self> {
            if raw.is_null() || raw == (-1isize as *mut c_void) {
                Err(io::Error::last_os_error())
            } else {
                Ok(Self(raw))
            }
        }
        fn as_raw(&self) -> *mut c_void {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn creation_time_of(handle: *mut c_void) -> Option<(u32, u32)> {
        let mut creation = FileTime::default();
        let mut exit = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        let ok = unsafe {
            GetProcessTimes(
                handle,
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        if ok != 0 {
            Some((creation.low, creation.high))
        } else {
            None
        }
    }

    pub(crate) struct PinnedProcess {
        handle: OwnedHandle,
        creation_time: Option<(u32, u32)>,
    }

    impl PinnedProcess {
        pub(crate) fn open(pid: u32, for_job: bool) -> io::Result<Self> {
            let mut access =
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE;
            if for_job {
                access |= PROCESS_SET_QUOTA;
            }
            let handle = OwnedHandle::from_raw(unsafe { OpenProcess(access, 0, pid) })?;
            let creation_time = creation_time_of(handle.as_raw());
            Ok(Self {
                handle,
                creation_time,
            })
        }

        /// Opens `pid` and terminates it only if it is still live and its `FILETIME` creation
        /// ticks exactly match `expected_ticks` (non-zero), preventing a reused PID from ever
        /// being terminated without verified creation-time identity.
        pub(crate) fn terminate_if_matches(pid: u32, expected_ticks: u64) -> bool {
            if expected_ticks == 0 {
                return false;
            }
            let Ok(proc) = Self::open(pid, false) else {
                return false;
            };
            if proc.creation_time_100ns() != Some(expected_ticks) {
                return false;
            }
            proc.terminate()
        }

        pub(crate) fn creation_time_100ns(&self) -> Option<u64> {
            self.creation_time
                .map(|(low, high)| (u64::from(high) << 32) | u64::from(low))
        }

        fn is_same_live(&self) -> bool {
            let mut exit_code: u32 = 0;
            let ok = unsafe { GetExitCodeProcess(self.handle.as_raw(), &mut exit_code) };
            if ok == 0 || exit_code != STILL_ACTIVE {
                return false;
            }
            match self.creation_time {
                Some(expected) => creation_time_of(self.handle.as_raw()) == Some(expected),
                None => true,
            }
        }

        pub(crate) fn terminate(&self) -> bool {
            if !self.is_same_live() {
                return false;
            }
            unsafe { TerminateProcess(self.handle.as_raw(), 1) != 0 }
        }

        /// Terminates the pinned process strictly through its owned handle, distinguishing
        /// "already exited" (`Ok(false)`) from a live termination failure (`Err(os_error)`).
        pub(crate) fn terminate_checked(&self) -> io::Result<bool> {
            if !self.is_same_live() {
                return Ok(false);
            }
            if unsafe { TerminateProcess(self.handle.as_raw(), 1) } != 0 {
                return Ok(true);
            }
            let err = io::Error::last_os_error();
            let mut exit_code: u32 = 0;
            if unsafe { GetExitCodeProcess(self.handle.as_raw(), &mut exit_code) } != 0
                && exit_code != STILL_ACTIVE
            {
                return Ok(false);
            }
            Err(err)
        }
    }

    pub(crate) struct JobObject(OwnedHandle);

    impl JobObject {
        pub(crate) fn create_and_assign(process: &PinnedProcess) -> Option<Self> {
            let handle =
                OwnedHandle::from_raw(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })
                    .ok()?;
            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let _ = unsafe {
                SetInformationJobObject(
                    handle.as_raw(),
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    (&info as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                )
            };
            let ok = unsafe { AssignProcessToJobObject(handle.as_raw(), process.handle.as_raw()) };
            if ok != 0 {
                Some(Self(handle))
            } else {
                None
            }
        }

        /// Clears `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` via read-modify-write so closing this
        /// handle after a graceful CLI exit does not kill background shell-tool processes or
        /// cut short the leftover reaper's grace window.
        pub(crate) fn disarm_kill_on_close(&self) -> bool {
            let mut info = JobObjectExtendedLimitInformation::default();
            let size = std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32;
            let ok_q = unsafe {
                QueryInformationJobObject(
                    self.0.as_raw(),
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    (&mut info as *mut JobObjectExtendedLimitInformation).cast::<c_void>(),
                    size,
                    std::ptr::null_mut(),
                )
            };
            if ok_q == 0 {
                return false;
            }
            info.basic_limit_information.limit_flags &= !JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok_s = unsafe {
                SetInformationJobObject(
                    self.0.as_raw(),
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    (&info as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
                    size,
                )
            };
            ok_s != 0
        }

        pub(crate) fn terminate(&self) {
            unsafe {
                let _ = TerminateJobObject(self.0.as_raw(), 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_tree_members_includes_session_and_descendants_skipping_older_reused_pids() {
        let t0 = ProcStart { sec: 100, usec: 0 };
        let t1 = ProcStart { sec: 101, usec: 0 };
        let t2 = ProcStart { sec: 102, usec: 0 };
        let older = ProcStart { sec: 50, usec: 0 };

        let mut snap = HashMap::new();
        snap.insert(10, ProcRow { pid: 10, ppid: 1, pgid: 10, start: t0 });
        snap.insert(20, ProcRow { pid: 20, ppid: 10, pgid: 10, start: t1 });
        // Grandchild in a different pgrp, still descended from pid 20
        snap.insert(30, ProcRow { pid: 30, ppid: 20, pgid: 30, start: t2 });
        // Stale unrelated process with earlier start time claiming ppid 10
        snap.insert(40, ProcRow { pid: 40, ppid: 10, pgid: 40, start: older });
        // Completely unrelated process
        snap.insert(99, ProcRow { pid: 99, ppid: 1, pgid: 99, start: t2 });

        let members = collect_tree_members(10, t0, &snap);
        let pids: Vec<u32> = members.iter().map(|(p, _)| *p).collect();
        assert_eq!(pids, vec![10, 20, 30]);
    }

    #[test]
    fn collect_tree_members_handles_exited_leader_with_surviving_pgrp_child() {
        let t0 = ProcStart { sec: 200, usec: 0 };
        let t1 = ProcStart { sec: 201, usec: 0 };
        let t2 = ProcStart { sec: 202, usec: 0 };

        let mut snap = HashMap::new();
        // Leader 50 already exited and was reparented/removed; background child 51 kept pgid 50
        snap.insert(51, ProcRow { pid: 51, ppid: 1, pgid: 50, start: t1 });
        snap.insert(52, ProcRow { pid: 52, ppid: 51, pgid: 50, start: t2 });

        let members = collect_tree_members(50, t0, &snap);
        let pids: Vec<u32> = members.iter().map(|(p, _)| *p).collect();
        assert_eq!(pids, vec![51, 52]);
    }
}
