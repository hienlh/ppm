use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{sse::Event, Sse},
    routing::{delete, get, post},
    Router,
};
use futures_util::stream::{self, Stream};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    convert::Infallible,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub type Leases = Arc<Mutex<HashMap<String, Instant>>>;
pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/system/resources/stream", get(open))
        .route("/api/system/resources/stream/{sid}/ping", post(ping))
        .route("/api/system/resources/stream/{sid}", delete(close))
}
struct Subscription {
    leases: Leases,
    sid: String,
}
impl Drop for Subscription {
    fn drop(&mut self) {
        self.leases.lock().unwrap().remove(&self.sid);
    }
}
async fn ping(State(s): State<Server>, Path(sid): Path<String>) -> Reply {
    let mut leases = s.leases.lock().unwrap();
    if let Some(at) = leases
        .get_mut(&sid)
        .filter(|at| at.elapsed() < Duration::from_secs(30))
    {
        *at = Instant::now();
        return Ok(api::ok(json!({"alive":true})));
    }
    Err(Failure(
        StatusCode::NOT_FOUND,
        "Unknown or expired stream session".into(),
    ))
}
async fn close(State(s): State<Server>, Path(sid): Path<String>) -> Reply {
    Ok(api::ok(
        json!({"stopped":s.leases.lock().unwrap().remove(&sid).is_some()}),
    ))
}
const PLATFORM: &str = if cfg!(target_os = "macos") {
    "darwin"
} else if cfg!(windows) {
    "win32"
} else {
    "linux"
};

#[cfg(target_os = "linux")]
pub(crate) fn cpus() -> io::Result<Vec<(u64, u64)>> {
    Ok(std::fs::read_to_string("/proc/stat")?
        .lines()
        .take_while(|l| l.starts_with("cpu"))
        .map(|line| {
            let values: Vec<u64> = line
                .split_whitespace()
                .skip(1)
                .take(8)
                .filter_map(|v| v.parse().ok())
                .collect();
            (
                values.iter().sum(),
                values.get(3).unwrap_or(&0) + values.get(4).unwrap_or(&0),
            )
        })
        .collect())
}

#[cfg(target_os = "macos")]
mod darwin_host {
    use std::ffi::{c_char, c_int, c_void, CStr};
    use std::io;

    const KERN_SUCCESS: c_int = 0;
    const PROCESSOR_CPU_LOAD_INFO: c_int = 2;
    const CPU_STATE_MAX: usize = 4;
    const HOST_VM_INFO64: c_int = 4;
    const HOST_VM_INFO64_COUNT: u32 = 38; // 152 bytes / 4, matching TS darwin-ffi.ts

    extern "C" {
        static mach_task_self_: u32;
        fn mach_host_self() -> u32;
        fn host_processor_info(
            host: u32,
            flavor: c_int,
            out_processor_count: *mut u32,
            out_processor_info: *mut *mut c_int,
            out_processor_info_cnt: *mut u32,
        ) -> c_int;
        fn host_statistics64(
            host_priv: u32,
            flavor: c_int,
            host_info_out: *mut c_int,
            host_info_out_cnt: *mut u32,
        ) -> c_int;
        fn vm_deallocate(target_task: u32, address: usize, size: usize) -> c_int;
        fn sysctlbyname(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> c_int;
    }

    /// Cache the host name port once per process so sampling never leaks Mach send rights.
    fn host_port() -> u32 {
        static HOST_PORT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        *HOST_PORT.get_or_init(|| unsafe { mach_host_self() })
    }

    pub(super) fn sysctl_u64(name: &CStr) -> Option<u64> {
        let mut buf = [0u8; 8];
        let mut len = buf.len();
        let rc = unsafe {
            sysctlbyname(
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return None;
        }
        match len {
            4 => Some(u32::from_ne_bytes(buf[..4].try_into().ok()?) as u64),
            8 => Some(u64::from_ne_bytes(buf)),
            _ => None,
        }
    }

    pub(super) fn sysctl_string(name: &CStr) -> Option<String> {
        let mut len = 0usize;
        let rc = unsafe {
            sysctlbyname(
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || len == 0 || len > 4096 {
            return None;
        }
        let mut buf = vec![0u8; len];
        let rc = unsafe {
            sysctlbyname(
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return None;
        }
        let s = String::from_utf8_lossy(&buf[..len]);
        let trimmed = s.trim_end_matches('\0').trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    pub(super) fn cpus() -> io::Result<Vec<(u64, u64)>> {
        let mut num_cpus: u32 = 0;
        let mut info_ptr: *mut c_int = std::ptr::null_mut();
        let mut info_cnt: u32 = 0;
        let kr = unsafe {
            host_processor_info(
                host_port(),
                PROCESSOR_CPU_LOAD_INFO,
                &mut num_cpus,
                &mut info_ptr,
                &mut info_cnt,
            )
        };
        if kr != KERN_SUCCESS || info_ptr.is_null() {
            return Err(io::Error::other(format!("host_processor_info failed: {kr}")));
        }
        let count = (num_cpus as usize).min((info_cnt as usize) / CPU_STATE_MAX);
        let raw = unsafe { std::slice::from_raw_parts(info_ptr as *const u32, count * CPU_STATE_MAX) };
        let mut out = Vec::with_capacity(count + 1);
        out.push((0u64, 0u64));
        let (mut sum_total, mut sum_idle) = (0u64, 0u64);
        for chunk in raw.chunks_exact(CPU_STATE_MAX) {
            let user = chunk[0] as u64;
            let sys = chunk[1] as u64;
            let idle = chunk[2] as u64;
            let nice = chunk[3] as u64;
            let total = user + sys + idle + nice;
            sum_total += total;
            sum_idle += idle;
            out.push((total, idle));
        }
        out[0] = (sum_total, sum_idle);
        unsafe {
            let _ = vm_deallocate(
                mach_task_self_,
                info_ptr as usize,
                (info_cnt as usize) * std::mem::size_of::<c_int>(),
            );
        }
        Ok(out)
    }

    pub(super) fn memory_kb() -> io::Result<(u64, u64)> {
        let total_bytes = sysctl_u64(c"hw.memsize")
            .ok_or_else(|| io::Error::other("sysctl hw.memsize failed"))?;
        let page_size = sysctl_u64(c"hw.pagesize").unwrap_or(16_384);
        let mut raw = [0u32; HOST_VM_INFO64_COUNT as usize];
        let mut count = HOST_VM_INFO64_COUNT;
        let kr = unsafe {
            host_statistics64(
                host_port(),
                HOST_VM_INFO64,
                raw.as_mut_ptr().cast(),
                &mut count,
            )
        };
        let avail_bytes = if kr == KERN_SUCCESS && count >= HOST_VM_INFO64_COUNT {
            // Byte offsets matching TS darwin-ffi.ts: wire=12, purgeable=88, compressor=128, internal=140.
            let wire = raw[3] as u64;
            let purgeable = raw[22] as u64;
            let compressor = raw[32] as u64;
            let internal = raw[35] as u64;
            let app = internal.saturating_sub(purgeable);
            let used_bytes = app
                .saturating_add(wire)
                .saturating_add(compressor)
                .saturating_mul(page_size)
                .min(total_bytes);
            total_bytes.saturating_sub(used_bytes)
        } else {
            0
        };
        Ok((total_bytes / 1024, avail_bytes / 1024))
    }

    pub(super) fn uptime_sec() -> Option<u64> {
        #[repr(C)]
        #[derive(Default)]
        struct Timeval {
            tv_sec: i64,
            tv_usec: i32,
            _pad: i32,
        }
        let mut tv = Timeval::default();
        let mut len = std::mem::size_of::<Timeval>();
        let rc = unsafe {
            sysctlbyname(
                c"kern.boottime".as_ptr(),
                (&mut tv as *mut Timeval).cast::<c_void>(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || len < std::mem::size_of::<i64>() {
            return None;
        }
        let now_us = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_micros();
        super::uptime_sec_from_boottime(tv.tv_sec, tv.tv_usec, now_us)
    }
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn uptime_sec_from_boottime(boot_sec: i64, boot_usec: i32, now_us: u128) -> Option<u64> {
    if boot_sec <= 0 {
        return None;
    }
    let boot_us = u128::try_from(boot_sec)
        .ok()?
        .checked_mul(1_000_000)?
        .checked_add(u128::try_from(boot_usec.max(0)).ok()?)?;
    let elapsed_us = now_us.saturating_sub(boot_us);
    let secs = u64::try_from(elapsed_us.saturating_add(500_000) / 1_000_000).ok()?;
    (secs > 0).then_some(secs)
}

#[cfg(target_os = "macos")]
pub(crate) fn cpus() -> io::Result<Vec<(u64, u64)>> {
    darwin_host::cpus()
}

#[cfg(windows)]
mod win_host {
    use std::ffi::c_void;
    use std::io;

    const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: u32 = 8;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;

    #[repr(C)]
    #[derive(Default, Copy, Clone)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    impl FileTime {
        fn u64(self) -> u64 {
            ((self.high as u64) << 32) | (self.low as u64)
        }
    }

    #[repr(C)]
    #[derive(Default, Copy, Clone)]
    struct SystemProcessorPerformanceInformation {
        idle_time: i64,
        kernel_time: i64,
        user_time: i64,
        dpc_time: i64,
        interrupt_time: i64,
        interrupt_count: u32,
        _pad: u32,
    }
    const _: () = assert!(std::mem::size_of::<SystemProcessorPerformanceInformation>() == 48);

    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQuerySystemInformation(
            system_information_class: u32,
            system_information: *mut c_void,
            system_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemTimes(
            idle: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn GlobalMemoryStatusEx(buf: *mut MemoryStatusEx) -> i32;
        fn K32GetPerformanceInfo(info: *mut c_void, cb: u32) -> i32;
        fn GetTickCount64() -> u64;
    }

    fn per_core_cpus() -> Option<Vec<(u64, u64)>> {
        let entry_size = std::mem::size_of::<SystemProcessorPerformanceInformation>();
        let mut slots = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .clamp(1, 1024);
        for _ in 0..3 {
            let mut buf = vec![SystemProcessorPerformanceInformation::default(); slots];
            let buf_bytes = u32::try_from(buf.len().checked_mul(entry_size)?).ok()?;
            let mut ret_len: u32 = 0;
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION,
                    buf.as_mut_ptr().cast(),
                    buf_bytes,
                    &mut ret_len,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                let needed = (ret_len as usize).div_ceil(entry_size);
                slots = needed.max(slots.saturating_mul(2)).min(4096);
                continue;
            }
            if status < 0 {
                return None;
            }
            let count = (ret_len as usize / entry_size).min(buf.len());
            if count == 0 {
                return None;
            }
            let mut out = Vec::with_capacity(count + 1);
            out.push((0u64, 0u64));
            let (mut sum_total, mut sum_idle) = (0u64, 0u64);
            for item in &buf[..count] {
                let idle = item.idle_time.max(0) as u64;
                // On Windows, `kernel_time` already includes `idle_time`.
                let total = (item.kernel_time.max(0) as u64)
                    .saturating_add(item.user_time.max(0) as u64);
                sum_total = sum_total.saturating_add(total);
                sum_idle = sum_idle.saturating_add(idle);
                out.push((total, idle));
            }
            out[0] = (sum_total, sum_idle);
            return Some(out);
        }
        None
    }

    pub(super) fn cpus() -> io::Result<Vec<(u64, u64)>> {
        if let Some(cores) = per_core_cpus() {
            return Ok(cores);
        }
        // Fallback when per-core NT counters are unavailable: report aggregate only (`cores: []`)
        // rather than fabricating duplicate per-core entries.
        let (mut idle, mut kernel, mut user) =
            (FileTime::default(), FileTime::default(), FileTime::default());
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let idle_ticks = idle.u64();
        let total_ticks = kernel.u64().saturating_add(user.u64());
        Ok(vec![(total_ticks, idle_ticks)])
    }

    pub(super) fn memory_kb() -> io::Result<(u64, u64)> {
        let mut status = MemoryStatusEx {
            dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
            dw_memory_load: 0,
            ull_total_phys: 0,
            ull_avail_phys: 0,
            ull_total_page_file: 0,
            ull_avail_page_file: 0,
            ull_total_virtual: 0,
            ull_avail_virtual: 0,
            ull_avail_extended_virtual: 0,
        };
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((status.ull_total_phys / 1024, status.ull_avail_phys / 1024))
    }

    pub(super) fn read_windows_commit() -> Option<super::WindowsCommit> {
        let mut buf = [0u8; super::PERF_INFO_SIZE];
        buf[..4].copy_from_slice(&(super::PERF_INFO_SIZE as u32).to_le_bytes());
        let ok = unsafe {
            K32GetPerformanceInfo(buf.as_mut_ptr().cast::<c_void>(), super::PERF_INFO_SIZE as u32)
        };
        if ok == 0 {
            return None;
        }
        super::parse_performance_information(&buf)
    }

    pub(super) fn uptime_sec() -> Option<u64> {
        let ms = unsafe { GetTickCount64() };
        let secs = (ms.saturating_add(500)) / 1000;
        (secs > 0).then_some(secs)
    }
}

#[cfg(windows)]
pub(crate) fn cpus() -> io::Result<Vec<(u64, u64)>> {
    win_host::cpus()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn cpus() -> io::Result<Vec<(u64, u64)>> {
    let cores = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .max(1);
    Ok(vec![(0, 0); cores + 1])
}

// ---- commit-charge figures (`system-commit.ts`, `assistant-system-windows-memory.ts`)

/// 64-bit Windows `PERFORMANCE_INFORMATION` byte layout (verified against MinGW `<psapi.h>`).
pub(crate) const PERF_INFO_SIZE: usize = 104;
const PERF_COMMIT_TOTAL: usize = 8;
const PERF_COMMIT_LIMIT: usize = 16;
const PERF_COMMIT_PEAK: usize = 24;
const PERF_PAGE_SIZE: usize = 80;
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

/// Free commit at or under this share of the limit is exhausted (`system-commit.ts`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const EXHAUSTED_SHARE: f64 = 0.05;
/// Free commit at or under this many MB is exhausted (`system-commit.ts`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const EXHAUSTED_MB: i64 = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct SystemCommit {
    pub free_mb: i64,
    pub limit_mb: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) struct WindowsCommit {
    pub commit_used_mb: i64,
    pub commit_limit_mb: i64,
    pub commit_peak_mb: i64,
    pub page_size: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct MemoryExtras {
    committed_mb: Option<f64>,
    commit_limit_mb: Option<f64>,
    swap_total_mb: Option<f64>,
    swap_used_mb: Option<f64>,
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn round1(n: f64) -> f64 {
    js_round(n * 10.0) / 10.0
}

fn json_num(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 9.0e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

fn meminfo_kb(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let rest = line.strip_prefix(key)?;
        let mut parts = rest.split_whitespace();
        let val = parts.next()?.parse::<u64>().ok()?;
        (parts.next() == Some("kB")).then_some(val)
    })
}

/// Free commit figures from `/proc/meminfo` (`parseLinuxMeminfo` in `system-commit.ts`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_linux_meminfo_commit(text: &str) -> Option<SystemCommit> {
    let total = meminfo_kb(text, "MemTotal:")?;
    let available = meminfo_kb(text, "MemAvailable:")?;
    let swap_total = meminfo_kb(text, "SwapTotal:").unwrap_or(0);
    let swap_free = meminfo_kb(text, "SwapFree:").unwrap_or(0);
    Some(SystemCommit {
        free_mb: js_round((available.saturating_add(swap_free)) as f64 / 1024.0) as i64,
        limit_mb: js_round((total.saturating_add(swap_total)) as f64 / 1024.0) as i64,
    })
}

/// Commit and swap fields from `/proc/meminfo` (`memory-linux.ts:enrichMemory`).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn parse_linux_meminfo_extras(text: &str) -> MemoryExtras {
    let committed_mb = meminfo_kb(text, "Committed_AS:").map(|kb| round1(kb as f64 / 1024.0));
    let commit_limit_mb = meminfo_kb(text, "CommitLimit:").map(|kb| round1(kb as f64 / 1024.0));
    let swap_total_kb = meminfo_kb(text, "SwapTotal:");
    let swap_free_kb = meminfo_kb(text, "SwapFree:").unwrap_or(0);
    let swap_total_mb = swap_total_kb.map(|kb| round1(kb as f64 / 1024.0));
    let swap_used_mb =
        swap_total_kb.map(|total| round1(total.saturating_sub(swap_free_kb) as f64 / 1024.0));
    MemoryExtras {
        committed_mb,
        commit_limit_mb,
        swap_total_mb,
        swap_used_mb,
    }
}

/// Commit figures from a filled 64-bit `PERFORMANCE_INFORMATION` buffer
/// (`parsePerformanceInformation` in `assistant-system-windows-memory.ts`).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn parse_performance_information(buf: &[u8]) -> Option<WindowsCommit> {
    if buf.len() < PERF_INFO_SIZE {
        return None;
    }
    let read_u64 = |off: usize| -> Option<u64> {
        let bytes: [u8; 8] = buf.get(off..off + 8)?.try_into().ok()?;
        Some(u64::from_le_bytes(bytes))
    };
    let page_size = read_u64(PERF_PAGE_SIZE)?;
    if page_size == 0 {
        return None;
    }
    let mb = |off: usize| -> Option<i64> {
        let pages = read_u64(off)?;
        Some(js_round((pages as f64 * page_size as f64) / BYTES_PER_MIB) as i64)
    };
    Some(WindowsCommit {
        commit_used_mb: mb(PERF_COMMIT_TOTAL)?,
        commit_limit_mb: mb(PERF_COMMIT_LIMIT)?,
        commit_peak_mb: mb(PERF_COMMIT_PEAK)?,
        page_size,
    })
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn windows_commit_to_system_commit(c: &WindowsCommit) -> Option<SystemCommit> {
    if c.commit_limit_mb <= 0 {
        return None;
    }
    Some(SystemCommit {
        free_mb: (c.commit_limit_mb - c.commit_used_mb).max(0),
        limit_mb: c.commit_limit_mb,
    })
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn commit_exhausted(c: Option<&SystemCommit>) -> bool {
    c.is_some_and(|c| {
        c.free_mb <= EXHAUSTED_MB || (c.free_mb as f64) <= (c.limit_mb as f64) * EXHAUSTED_SHARE
    })
}

/// `"4.4 of 51.9 GB free"`, matching `describeCommit` in `system-commit.ts`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn describe_commit(c: &SystemCommit) -> String {
    format!(
        "{:.1} of {:.1} GB free",
        c.free_mb as f64 / 1024.0,
        c.limit_mb as f64 / 1024.0
    )
}

/// Free system commit right now (`readSystemCommit` in `system-commit.ts`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn read_system_commit() -> Option<SystemCommit> {
    #[cfg(windows)]
    {
        win_host::read_windows_commit().and_then(|c| windows_commit_to_system_commit(&c))
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|raw| parse_linux_meminfo_commit(&raw))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

fn host_uptime_sec() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string("/proc/uptime").ok()?;
        let secs = raw.split_whitespace().next()?.parse::<f64>().ok()?;
        (secs.is_finite() && secs > 0.0).then(|| js_round(secs) as u64)
    }
    #[cfg(windows)]
    {
        win_host::uptime_sec()
    }
    #[cfg(target_os = "macos")]
    {
        darwin_host::uptime_sec()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

fn memory_snapshot() -> io::Result<(u64, u64, MemoryExtras)> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string("/proc/meminfo")?;
        let kb = |key: &str| {
            raw.lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|s| s.split_whitespace().next())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0)
        };
        Ok((
            kb("MemTotal:"),
            kb("MemAvailable:"),
            parse_linux_meminfo_extras(&raw),
        ))
    }
    #[cfg(target_os = "macos")]
    {
        let (t, a) = darwin_host::memory_kb()?;
        Ok((t, a, MemoryExtras::default()))
    }
    #[cfg(windows)]
    {
        let (t, a) = win_host::memory_kb()?;
        let extras = match win_host::read_windows_commit() {
            Some(c) if c.commit_limit_mb > 0 => MemoryExtras {
                committed_mb: Some(c.commit_used_mb as f64),
                commit_limit_mb: Some(c.commit_limit_mb as f64),
                swap_total_mb: None,
                swap_used_mb: None,
            },
            _ => MemoryExtras::default(),
        };
        Ok((t, a, extras))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        Ok((0, 0, MemoryExtras::default()))
    }
}

fn cpu_model() -> String {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|r| {
                r.lines()
                    .find(|l| l.starts_with("model name"))
                    .and_then(|l| l.split_once(':'))
                    .map(|(_, v)| v.trim().to_owned())
            })
            .unwrap_or_default()
    }
    #[cfg(target_os = "macos")]
    {
        darwin_host::sysctl_string(c"machdep.cpu.brand_string").unwrap_or_default()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default()
    }
}

pub(crate) fn sample(previous: &[(u64, u64)], model: &str) -> io::Result<(Value, Vec<(u64, u64)>)> {
    let now = cpus()?;
    let busy: Vec<f64> = now
        .iter()
        .enumerate()
        .map(|(i, (total, idle))| {
            let (last, last_idle) = previous.get(i).copied().unwrap_or((*total, *idle));
            let ticks = total.saturating_sub(last);
            if ticks == 0 {
                0.0
            } else {
                (1000.0 * ticks.saturating_sub(idle.saturating_sub(last_idle)) as f64
                    / ticks as f64)
                    .round()
                    / 10.0
            }
        })
        .collect();
    let (total, available, extras) = memory_snapshot()?;
    let used = total.saturating_sub(available);
    let mb = |v: u64| (v as f64 / 1024.0).round();
    let cpu = busy.first().copied().unwrap_or_default();
    let rate = json!({"inBps":0,"outBps":0,"available":false});
    let mut cpu_obj = serde_json::Map::new();
    cpu_obj.insert("total".into(), json!(cpu));
    cpu_obj.insert("cores".into(), json!(busy.get(1..).unwrap_or_default()));
    cpu_obj.insert("model".into(), json!(model));
    if let Some(up) = host_uptime_sec() {
        cpu_obj.insert("uptimeSec".into(), json!(up));
    }
    let mut mem_obj = serde_json::Map::new();
    mem_obj.insert("totalMB".into(), json!(mb(total)));
    mem_obj.insert("usedMB".into(), json!(mb(used)));
    mem_obj.insert("availableMB".into(), json!(mb(available)));
    mem_obj.insert("percent".into(), json!(100.0 * used as f64 / total.max(1) as f64));
    if let Some(v) = extras.committed_mb {
        mem_obj.insert("committedMB".into(), json_num(v));
    }
    if let Some(v) = extras.commit_limit_mb {
        mem_obj.insert("commitLimitMB".into(), json_num(v));
    }
    if let Some(v) = extras.swap_total_mb {
        mem_obj.insert("swapTotalMB".into(), json_num(v));
    }
    if let Some(v) = extras.swap_used_mb {
        mem_obj.insert("swapUsedMB".into(), json_num(v));
    }
    Ok((
        json!({"ts":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
        "platform":PLATFORM,"tier":"light","intervalMs":5000,
        "system":{"cpu":Value::Object(cpu_obj),
          "mem":Value::Object(mem_obj),
          "disk":rate,"net":rate,"gpus":[],"processCount":0},"groups":[],"processes":[],
        "processColumns":{"disk":false,"gpu":false,"net":false,"swap":false},
        "total":{"cpu":cpu,"ramMB":mb(used),"processCount":0},"warnings":[]}),
        now,
    ))
}
type Events = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

/// The full tier as the reference serves it: the `session` frame, one snapshot at once (the first tick runs as the
/// subscriber arrives, so its rates are all zero), then one every two seconds while the lease holds. Each stream keeps
/// its own baselines; the reference shares one set between its subscribers, which only matters to what two windows
/// show a second apart.
fn full_stream(sub: Subscription, model: String) -> Events {
    let baseline = cpus().unwrap_or_default();
    Box::pin(stream::unfold(
        (sub, 0u8, baseline, model, crate::metrics_full::State::default()),
        |(sub, phase, prev, model, mut state)| async move {
            if phase == 0 {
                let event = Event::default().retry(Duration::from_secs(5)).event("session").data(
                    json!({"sid": sub.sid, "tier": "full", "intervalMs": crate::metrics_full::INTERVAL_MS}).to_string(),
                );
                return Some((Ok(event), (sub, 1, prev, model, state)));
            }
            if phase > 1 {
                tokio::time::sleep(Duration::from_millis(crate::metrics_full::INTERVAL_MS)).await;
                let live = sub.leases.lock().unwrap().get(&sub.sid).is_some_and(|at| at.elapsed() < Duration::from_secs(30));
                if !live {
                    return None;
                }
            }
            let (light, cpus) = sample(&prev, &model).ok()?;
            let cores = cpus.len().saturating_sub(1);
            // The collection reads a few hundred small files: off the async threads.
            let (snapshot, state) = tokio::task::spawn_blocking(move || {
                let snapshot = crate::metrics_full::tick(light, cores, &mut state);
                (snapshot, state)
            })
            .await
            .ok()?;
            let event = Event::default().event("snapshot").data(snapshot.to_string());
            Some((Ok(event), (sub, 2, cpus, model, state)))
        },
    ))
}

async fn open(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Sse<Events>, Failure> {
    let full = matches!(q.get("processes").map(String::as_str), Some("1" | "true"));
    let mut id = [0; 4];
    crate::platform::fill_random_bytes(&mut id)
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let sid = format!("{:08x}", u32::from_ne_bytes(id));
    {
        let mut leases = s.leases.lock().unwrap();
        leases.retain(|_, at| at.elapsed() < Duration::from_secs(30));
        if leases.len() >= 8 {
            return Err(Failure(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many metrics subscribers".into(),
            ));
        }
        leases.insert(sid.clone(), Instant::now());
    }
    let sub = Subscription {
        leases: s.leases,
        sid,
    };
    let model = cpu_model();
    if full {
        return Ok(Sse::new(full_stream(sub, model)));
    }
    let baseline = cpus().unwrap_or_default();
    Ok(Sse::new(Box::pin(stream::unfold(
        (sub, true, baseline, model),
        |(sub, first, prev, model)| async move {
            let (event, next) = if first {
                (
                    Event::default()
                        .retry(Duration::from_secs(5))
                        .event("session")
                        .data(json!({"sid":sub.sid,"tier":"light","intervalMs":5000}).to_string()),
                    prev,
                )
            } else {
                tokio::time::sleep(Duration::from_secs(5)).await;
                if !sub
                    .leases
                    .lock()
                    .unwrap()
                    .get(&sub.sid)
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
                {
                    return None;
                }
                let (snapshot, cpus) = sample(&prev, &model).ok()?;
                (
                    Event::default()
                        .event("snapshot")
                        .data(snapshot.to_string()),
                    cpus,
                )
            };
            Some((Ok(event), (sub, false, next, model)))
        },
    ))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_reports_positive_memory_and_cores() {
        let baseline = cpus().expect("cpus() must succeed on Linux, macOS, and Windows");
        let (snap, next) = sample(&baseline, &cpu_model()).expect("sample() must succeed");
        assert!(next.len() >= 2, "expected aggregate + >=1 core, got {}", next.len());
        assert_eq!(snap["platform"], PLATFORM);
        assert!(snap["system"]["mem"]["totalMB"].as_f64().unwrap_or(0.0) > 0.0, "snap={snap}");
        assert!(
            !snap["system"]["cpu"]["cores"].as_array().unwrap().is_empty(),
            "snap={snap}"
        );
        #[cfg(any(target_os = "linux", windows))]
        {
            assert!(snap["system"]["mem"]["committedMB"].as_f64().unwrap_or(0.0) > 0.0, "snap={snap}");
            assert!(snap["system"]["mem"]["commitLimitMB"].as_f64().unwrap_or(0.0) > 0.0, "snap={snap}");
            assert!(snap["system"]["cpu"]["uptimeSec"].as_u64().unwrap_or(0) > 0, "snap={snap}");
            let commit = read_system_commit().expect("read_system_commit on linux/windows");
            assert!(commit.limit_mb > 0);
        }
    }

    #[test]
    fn parse_linux_meminfo_commit_and_extras_match_ts_oracle() {
        let meminfo = "\
MemTotal:       16777216 kB
MemFree:         2097152 kB
MemAvailable:    8388608 kB
SwapTotal:       4194304 kB
SwapFree:        3145728 kB
CommitLimit:    12582912 kB
Committed_AS:    6291456 kB
";
        let commit = parse_linux_meminfo_commit(meminfo).expect("linux commit");
        assert_eq!(commit, SystemCommit { free_mb: 11264, limit_mb: 20480 });
        let extras = parse_linux_meminfo_extras(meminfo);
        assert_eq!(extras.committed_mb, Some(6144.0));
        assert_eq!(extras.commit_limit_mb, Some(12288.0));
        assert_eq!(extras.swap_total_mb, Some(4096.0));
        assert_eq!(extras.swap_used_mb, Some(1024.0));

        assert_eq!(parse_linux_meminfo_commit("MemTotal: 1024 kB\n"), None);
    }

    #[test]
    fn parse_performance_information_and_commit_exhaustion_match_ts_oracle() {
        let mut buf = [0u8; PERF_INFO_SIZE];
        buf[..4].copy_from_slice(&(PERF_INFO_SIZE as u32).to_le_bytes());
        // 4 KiB pages: 1_048_576 pages = 4096 MiB.
        let page_size: u64 = 4096;
        let pages_for_mb = |mb: u64| mb * 256;
        buf[PERF_COMMIT_TOTAL..PERF_COMMIT_TOTAL + 8]
            .copy_from_slice(&pages_for_mb(48_640).to_le_bytes());
        buf[PERF_COMMIT_LIMIT..PERF_COMMIT_LIMIT + 8]
            .copy_from_slice(&pages_for_mb(53_146).to_le_bytes());
        buf[PERF_COMMIT_PEAK..PERF_COMMIT_PEAK + 8]
            .copy_from_slice(&pages_for_mb(50_000).to_le_bytes());
        buf[PERF_PAGE_SIZE..PERF_PAGE_SIZE + 8].copy_from_slice(&page_size.to_le_bytes());

        let parsed = parse_performance_information(&buf).expect("valid perf info");
        assert_eq!(
            parsed,
            WindowsCommit {
                commit_used_mb: 48_640,
                commit_limit_mb: 53_146,
                commit_peak_mb: 50_000,
                page_size: 4096,
            }
        );
        let sc = windows_commit_to_system_commit(&parsed).expect("system commit");
        assert_eq!(sc, SystemCommit { free_mb: 4_506, limit_mb: 53_146 });
        assert!(!commit_exhausted(Some(&sc)));
        assert_eq!(describe_commit(&sc), "4.4 of 51.9 GB free");

        // Exhaustion thresholds: <= 2048 MB or <= 5% of limit.
        assert!(!commit_exhausted(None));
        assert!(commit_exhausted(Some(&SystemCommit { free_mb: 2048, limit_mb: 65_536 })));
        assert!(commit_exhausted(Some(&SystemCommit { free_mb: 3000, limit_mb: 60_000 })));
        assert!(!commit_exhausted(Some(&SystemCommit { free_mb: 3001, limit_mb: 60_000 })));

        // Truncated or zero-page-size buffers return None.
        assert_eq!(parse_performance_information(&buf[..PERF_INFO_SIZE - 1]), None);
        let mut zero_ps = buf;
        zero_ps[PERF_PAGE_SIZE..PERF_PAGE_SIZE + 8].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(parse_performance_information(&zero_ps), None);

        // macOS kern.boottime -> rounded uptime seconds (matches TS Math.round(os.uptime())).
        assert_eq!(uptime_sec_from_boottime(1000, 0, 1_123_400_000), Some(123));
        assert_eq!(uptime_sec_from_boottime(1000, 0, 1_123_600_000), Some(124));
        assert_eq!(uptime_sec_from_boottime(0, 0, 1_123_600_000), None);
        assert_eq!(uptime_sec_from_boottime(1000, 0, 1_000_200_000), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_live_commit_and_uptime_succeed() {
        let win_commit = win_host::read_windows_commit().expect("K32GetPerformanceInfo");
        assert!(win_commit.page_size >= 4096);
        assert!(win_commit.commit_limit_mb > 0);
        assert!(win_commit.commit_used_mb > 0);
        assert!(win_commit.commit_peak_mb >= win_commit.commit_used_mb);
        let sys_commit = read_system_commit().expect("read_system_commit");
        assert_eq!(sys_commit.limit_mb, win_commit.commit_limit_mb);
        assert!(host_uptime_sec().unwrap_or(0) > 0);
    }
}
