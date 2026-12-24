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

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn parse_proc_stat_cpus(text: &str) -> Vec<(u64, u64, u64)> {
    text.lines()
        .take_while(|l| l.starts_with("cpu"))
        .map(|line| {
            let values: Vec<u64> = line
                .split_whitespace()
                .skip(1)
                .take(8)
                .filter_map(|v| v.parse().ok())
                .collect();
            let total: u64 = values.iter().sum();
            let idle = values.get(3).unwrap_or(&0) + values.get(4).unwrap_or(&0);
            let kernel = values.get(2).unwrap_or(&0)
                + values.get(5).unwrap_or(&0)
                + values.get(6).unwrap_or(&0);
            (total, idle, kernel)
        })
        .collect()
}

#[cfg(target_os = "linux")]
pub(crate) fn cpus() -> io::Result<Vec<(u64, u64, u64)>> {
    Ok(parse_proc_stat_cpus(&std::fs::read_to_string("/proc/stat")?))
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

    pub(super) fn cpus() -> io::Result<Vec<(u64, u64, u64)>> {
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
        out.push((0u64, 0u64, 0u64));
        let (mut sum_total, mut sum_idle, mut sum_sys) = (0u64, 0u64, 0u64);
        for chunk in raw.chunks_exact(CPU_STATE_MAX) {
            let user = chunk[0] as u64;
            let sys = chunk[1] as u64;
            let idle = chunk[2] as u64;
            let nice = chunk[3] as u64;
            let total = user + sys + idle + nice;
            sum_total += total;
            sum_idle += idle;
            sum_sys += sys;
            out.push((total, idle, sys));
        }
        out[0] = (sum_total, sum_idle, sum_sys);
        unsafe {
            let _ = vm_deallocate(
                mach_task_self_,
                info_ptr as usize,
                (info_cnt as usize) * std::mem::size_of::<c_int>(),
            );
        }
        Ok(out)
    }

    pub(super) fn memory() -> io::Result<(u64, u64, super::MemoryExtras)> {
        let total_bytes = sysctl_u64(c"hw.memsize")
            .ok_or_else(|| io::Error::other("sysctl hw.memsize failed"))?;
        let page_size = sysctl_u64(c"vm.pagesize").or_else(|| sysctl_u64(c"hw.pagesize")).unwrap_or(16_384);
        let mut raw = [0u32; HOST_VM_INFO64_COUNT as usize];
        let mut count = HOST_VM_INFO64_COUNT;
        let kr = unsafe { host_statistics64(host_port(), HOST_VM_INFO64, raw.as_mut_ptr().cast(), &mut count) };
        if kr != KERN_SUCCESS || count < HOST_VM_INFO64_COUNT {
            let (t, a) = memory_kb()?;
            return Ok((t, a, super::MemoryExtras::default()));
        }
        // `struct xsw_usage`: xsu_total at 0, xsu_used at 16.
        let mut xsw = [0u8; 32];
        let mut len = xsw.len();
        let rc = unsafe {
            sysctlbyname(c"vm.swapusage".as_ptr(), xsw.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0)
        };
        let swap = (rc == 0 && len >= 24).then(|| {
            let at = |o: usize| u64::from_ne_bytes(xsw[o..o + 8].try_into().unwrap()) as f64;
            (at(0), at(16))
        });
        Ok(super::darwin_memory(total_bytes as f64, page_size as f64, &raw, swap))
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
pub(crate) fn cpus() -> io::Result<Vec<(u64, u64, u64)>> {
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
        fn GetTickCount64() -> u64;
    }

    fn per_core_cpus() -> Option<Vec<(u64, u64, u64)>> {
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
            out.push((0u64, 0u64, 0u64));
            let (mut sum_total, mut sum_idle, mut sum_kernel) = (0u64, 0u64, 0u64);
            for item in &buf[..count] {
                let idle = item.idle_time.max(0) as u64;
                // On Windows, `kernel_time` already includes `idle_time`.
                let kernel_raw = item.kernel_time.max(0) as u64;
                let kernel_busy = kernel_raw.saturating_sub(idle);
                let total = kernel_raw.saturating_add(item.user_time.max(0) as u64);
                sum_total = sum_total.saturating_add(total);
                sum_idle = sum_idle.saturating_add(idle);
                sum_kernel = sum_kernel.saturating_add(kernel_busy);
                out.push((total, idle, kernel_busy));
            }
            out[0] = (sum_total, sum_idle, sum_kernel);
            return Some(out);
        }
        None
    }

    pub(super) fn cpus() -> io::Result<Vec<(u64, u64, u64)>> {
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
        let kernel_raw = kernel.u64();
        let total_ticks = kernel_raw.saturating_add(user.u64());
        Ok(vec![(total_ticks, idle_ticks, kernel_raw.saturating_sub(idle_ticks))])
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
            crate::platform::K32GetPerformanceInfo(
                buf.as_mut_ptr().cast::<c_void>(),
                super::PERF_INFO_SIZE as u32,
            )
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
pub(crate) fn cpus() -> io::Result<Vec<(u64, u64, u64)>> {
    win_host::cpus()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn cpus() -> io::Result<Vec<(u64, u64, u64)>> {
    let cores = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .max(1);
    Ok(vec![(0, 0, 0); cores + 1])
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
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) struct ZramTotals {
    pub compressed_bytes: f64,
    pub savings_bytes: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct MemoryExtras {
    in_use_bytes: Option<f64>,
    modified_bytes: Option<f64>,
    standby_bytes: Option<f64>,
    free_bytes: Option<f64>,
    cached_mb: Option<f64>,
    committed_mb: Option<f64>,
    commit_limit_mb: Option<f64>,
    swap_total_mb: Option<f64>,
    swap_used_mb: Option<f64>,
    zram_compressed_mb: Option<f64>,
    zram_savings_mb: Option<f64>,
    /// macOS states its used figure itself: available (cached + free) is not total − used there, because the
    /// firmware holds ~0.9 GiB of `hw.memsize` in no page state.
    used_mb: Option<f64>,
}

/// Activity Monitor's figures from `host_statistics64(HOST_VM_INFO64)` (`toDarwinMemory`): used = (internal −
/// purgeable) + wired + compressor, cached = external + purgeable, available = cached + free. `vm` is the struct as
/// u32 words; `swap` is `vm.swapusage` (total, used) in bytes. Answers (total, available) in KiB and the extras.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn darwin_memory(total_bytes: f64, page: f64, vm: &[u32], swap: Option<(f64, f64)>) -> (u64, u64, MemoryExtras) {
    const MB: f64 = 1024.0 * 1024.0;
    let w = |i: usize| vm.get(i).copied().unwrap_or(0) as f64;
    let (free, wire, purgeable, compressor, external, internal) = (w(0), w(3), w(22), w(32), w(34), w(35));
    let uncompressed = w(36) + w(37) * 4_294_967_296.0;
    let clamp = |v: f64, lo: f64, hi: f64| v.max(lo).min(hi.max(lo));
    let total = total_bytes.max(0.0);
    let used = clamp((internal - purgeable).max(0.0) * page + wire * page + compressor * page, 0.0, total);
    let cached = clamp((external + purgeable) * page, 0.0, total - used);
    let free_b = clamp(free * page, 0.0, total - used - cached);
    let extras = MemoryExtras {
        in_use_bytes: Some(used),
        standby_bytes: Some(cached),
        free_bytes: Some(free_b),
        cached_mb: Some(round1(cached / MB)),
        zram_compressed_mb: Some(round1(compressor * page / MB)),
        zram_savings_mb: Some(round1((uncompressed - compressor).max(0.0) * page / MB)),
        swap_total_mb: swap.map(|(t, _)| round1(t / MB)),
        swap_used_mb: swap.map(|(t, u)| round1(u.min(t) / MB)),
        used_mb: Some(round1(used / MB)),
        ..MemoryExtras::default()
    };
    ((total / 1024.0) as u64, ((cached + free_b) / 1024.0) as u64, extras)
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

/// Every `Key: N kB` line as bytes; unitless values kept verbatim (`memory-linux.ts:parseMeminfo`).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn parse_meminfo_bytes(text: &str) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    for line in text.split('\n') {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let mut parts = rest.trim().split_whitespace();
        let Some(n) = parts
            .next()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
        else {
            continue;
        };
        let bytes = if parts.next() == Some("kB") {
            n * 1024.0
        } else {
            n
        };
        out.insert(key.to_string(), bytes);
    }
    out
}

/// `/sys/block/zram<N>/mm_stat` summed over every zram device (`memory-linux.ts:readZramTotals`).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn read_zram_totals(
    fs: &dyn crate::basic::system_info::hardware_linux::LinuxFs,
) -> Option<ZramTotals> {
    let entries = fs.list("/sys/block")?;
    let mut compressed_bytes = 0.0;
    let mut savings_bytes = 0.0;
    let mut any = false;
    for dev in entries {
        let Some(rest) = dev.strip_prefix("zram") else {
            continue;
        };
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some(raw) = fs.read(&format!("/sys/block/{dev}/mm_stat")) else {
            continue;
        };
        let mut parts = raw.trim().split_whitespace();
        let (Some(orig), Some(compr)) = (
            parts
                .next()
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite()),
            parts
                .next()
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite()),
        ) else {
            continue;
        };
        any = true;
        compressed_bytes += compr;
        savings_bytes += (orig - compr).max(0.0);
    }
    any.then_some(ZramTotals {
        compressed_bytes,
        savings_bytes,
    })
}

/// Composition, commit, swap and zram fields from `/proc/meminfo` (`memory-linux.ts:enrichMemory`).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn parse_linux_meminfo_extras(text: &str, zram: Option<ZramTotals>) -> MemoryExtras {
    let m = parse_meminfo_bytes(text);
    let Some(total) = m.get("MemTotal").copied().filter(|t| *t > 0.0) else {
        return MemoryExtras::default();
    };
    let get = |k: &str| m.get(k).copied().unwrap_or(0.0);
    let free = get("MemFree").clamp(0.0, total);
    let available = m.get("MemAvailable").copied().unwrap_or(free).clamp(free, total);
    let reclaimable = available - free;
    let modified = (get("Dirty") + get("Writeback")).clamp(0.0, reclaimable);
    let swap_total = get("SwapTotal");
    let swap_free = get("SwapFree");
    MemoryExtras {
        in_use_bytes: Some(total - available),
        modified_bytes: Some(modified),
        standby_bytes: Some(reclaimable - modified),
        free_bytes: Some(free),
        cached_mb: Some(round1(get("Cached") / BYTES_PER_MIB)),
        committed_mb: Some(round1(get("Committed_AS") / BYTES_PER_MIB)),
        commit_limit_mb: Some(round1(get("CommitLimit") / BYTES_PER_MIB)),
        swap_total_mb: Some(round1(swap_total / BYTES_PER_MIB)),
        swap_used_mb: Some(round1((swap_total - swap_free).max(0.0) / BYTES_PER_MIB)),
        zram_compressed_mb: zram.map(|z| round1(z.compressed_bytes / BYTES_PER_MIB)),
        zram_savings_mb: zram.map(|z| round1(z.savings_bytes / BYTES_PER_MIB)),
        used_mb: None,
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

/// The host's physical memory in KiB (`os.totalmem`), None where the platform does not say.
pub(crate) fn total_memory_kb() -> Option<u64> {
    memory_snapshot().ok().map(|(total, _, _)| total).filter(|kb| *kb > 0)
}

/// Physical memory the host can still hand out, in KiB, swap left out; None where the platform does not say.
pub(crate) fn available_memory_kb() -> Option<u64> {
    memory_snapshot().ok().map(|(_, available, _)| available).filter(|kb| *kb > 0)
}

fn memory_snapshot() -> io::Result<(u64, u64, MemoryExtras)> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string("/proc/meminfo")?;
        let kb_opt = |key: &str| {
            raw.lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|s| s.split_whitespace().next())
                .and_then(|s| s.parse::<u64>().ok())
        };
        let total = kb_opt("MemTotal:").unwrap_or(0);
        let available = kb_opt("MemAvailable:")
            .or_else(|| kb_opt("MemFree:"))
            .unwrap_or(0);
        let zram = read_zram_totals(&crate::basic::system_info::hardware_linux::RealLinuxFs);
        Ok((total, available, parse_linux_meminfo_extras(&raw, zram)))
    }
    #[cfg(target_os = "macos")]
    {
        darwin_host::memory()
    }
    #[cfg(windows)]
    {
        let (t, a) = win_host::memory_kb()?;
        let extras = match win_host::read_windows_commit() {
            Some(c) if c.commit_limit_mb > 0 => MemoryExtras {
                committed_mb: Some(c.commit_used_mb as f64),
                commit_limit_mb: Some(c.commit_limit_mb as f64),
                ..MemoryExtras::default()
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

fn clamp_percent(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    round1(v.clamp(0.0, 100.0))
}

/// Busy % and kernel % for aggregate (`[0]`) and per-core (`[1..]`) samples (`cpu-memory-collector.ts`).
pub(crate) fn compute_cpu_percents(
    previous: &[(u64, u64, u64)],
    now: &[(u64, u64, u64)],
) -> (Vec<f64>, Vec<f64>) {
    if previous.len() != now.len() {
        return (vec![0.0; now.len()], vec![0.0; now.len()]);
    }
    let mut busy = Vec::with_capacity(now.len());
    let mut kernel = Vec::with_capacity(now.len());
    for (i, (total, idle, kern)) in now.iter().enumerate() {
        let (last_total, last_idle, last_kern) = previous[i];
        let ticks = total.saturating_sub(last_total);
        if ticks == 0 {
            busy.push(0.0);
            kernel.push(0.0);
        } else {
            let idle_delta = idle.saturating_sub(last_idle);
            let kern_delta = kern.saturating_sub(last_kern);
            busy.push(clamp_percent(
                ticks.saturating_sub(idle_delta) as f64 / ticks as f64 * 100.0,
            ));
            kernel.push(clamp_percent(kern_delta as f64 / ticks as f64 * 100.0));
        }
    }
    (busy, kernel)
}

pub(crate) fn sample(
    previous: &[(u64, u64, u64)],
    model: &str,
) -> io::Result<(Value, Vec<(u64, u64, u64)>)> {
    let now = cpus()?;
    let (busy, kernel) = compute_cpu_percents(previous, &now);
    let (total, available, extras) = memory_snapshot()?;
    let available = available.min(total);
    let total_mb = round1(total as f64 / 1024.0);
    let available_mb = round1(available as f64 / 1024.0);
    let used_mb = extras.used_mb.unwrap_or_else(|| round1((total_mb - available_mb).max(0.0)));
    let percent = if total_mb > 0.0 {
        round1(used_mb / total_mb * 100.0)
    } else {
        0.0
    };
    let cpu = busy.first().copied().unwrap_or_default();
    let kernel_pct = kernel.first().copied().unwrap_or_default();
    let rate = json!({"inBps":0,"outBps":0,"available":false});
    let mut cpu_obj = serde_json::Map::new();
    cpu_obj.insert("total".into(), json_num(cpu));
    cpu_obj.insert(
        "cores".into(),
        Value::Array(
            busy.get(1..)
                .unwrap_or_default()
                .iter()
                .map(|v| json_num(*v))
                .collect(),
        ),
    );
    cpu_obj.insert("model".into(), json!(model));
    cpu_obj.insert("kernelPercent".into(), json_num(kernel_pct));
    cpu_obj.insert(
        "coreKernel".into(),
        Value::Array(
            kernel
                .get(1..)
                .unwrap_or_default()
                .iter()
                .map(|v| json_num(*v))
                .collect(),
        ),
    );
    if let Some(up) = host_uptime_sec() {
        cpu_obj.insert("uptimeSec".into(), json!(up));
    }
    let mut mem_obj = serde_json::Map::new();
    mem_obj.insert("totalMB".into(), json_num(total_mb));
    mem_obj.insert("usedMB".into(), json_num(used_mb));
    mem_obj.insert("availableMB".into(), json_num(available_mb));
    mem_obj.insert("percent".into(), json_num(percent));
    for (key, value) in [
        ("inUseBytes", extras.in_use_bytes),
        ("modifiedBytes", extras.modified_bytes),
        ("standbyBytes", extras.standby_bytes),
        ("freeBytes", extras.free_bytes),
        ("cachedMB", extras.cached_mb),
        ("committedMB", extras.committed_mb),
        ("commitLimitMB", extras.commit_limit_mb),
        ("swapTotalMB", extras.swap_total_mb),
        ("swapUsedMB", extras.swap_used_mb),
        ("zramCompressedMB", extras.zram_compressed_mb),
        ("zramSavingsMB", extras.zram_savings_mb),
    ] {
        if let Some(v) = value {
            mem_obj.insert(key.into(), json_num(v));
        }
    }
    Ok((
        json!({"ts":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
        "platform":PLATFORM,"tier":"light","intervalMs":5000,
        "system":{"cpu":Value::Object(cpu_obj),
          "mem":Value::Object(mem_obj),
          "disk":rate,"net":rate,"gpus":[],"processCount":0},"groups":[],"processes":[],
        "processColumns":{"disk":false,"gpu":false,"net":false,"swap":false},
        "total":{"cpu":json_num(cpu),"ramMB":json_num(used_mb),"processCount":0},"warnings":[]}),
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
        |(sub, phase, prev, model, state)| async move {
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
            // Collect optional NVIDIA stats async, then read `/proc` + `/sys` off the async threads.
            let (snapshot, state) = crate::metrics_full::tick_async(light, cores, state).await?;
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
    fn darwin_memory_is_activity_monitors_figures() {
        const MB: f64 = 1024.0 * 1024.0;
        let page = 16384.0;
        let mut vm = [0u32; 38];
        vm[0] = 640; // free: 10 MiB
        vm[3] = 64_000; // wired
        vm[22] = 640; // purgeable
        vm[32] = 6_400; // compressor
        vm[34] = 12_800; // external
        vm[35] = 64_640; // internal
        vm[36] = 12_800; // uncompressed in compressor (low word)
        let total = 32.0 * 1024.0 * MB;
        let (t, a, x) = darwin_memory(total, page, &vm, Some((2048.0 * MB, 4096.0 * MB)));
        // used = (64640 − 640 + 64000 + 6400) pages = 2100 MiB; cached = 13440 pages = 210 MiB; free 10 MiB.
        assert_eq!(x.used_mb, Some(2100.0));
        assert_eq!(x.cached_mb, Some(210.0));
        assert_eq!(x.free_bytes, Some(10.0 * MB));
        assert_eq!((t, a), (32 * 1024 * 1024, 220 * 1024), "available is cached + free, not total − used");
        assert_eq!((x.zram_compressed_mb, x.zram_savings_mb), (Some(100.0), Some(100.0)));
        assert_eq!((x.swap_total_mb, x.swap_used_mb), (Some(2048.0), Some(2048.0)), "used clamped to total");
        let (_, _, none) = darwin_memory(total, page, &vm, None);
        assert_eq!(none.swap_total_mb, None);
    }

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
        let extras = parse_linux_meminfo_extras(meminfo, None);
        assert_eq!(extras.in_use_bytes, Some(8_388_608.0 * 1024.0));
        assert_eq!(extras.modified_bytes, Some(0.0));
        assert_eq!(extras.standby_bytes, Some(6_291_456.0 * 1024.0));
        assert_eq!(extras.free_bytes, Some(2_097_152.0 * 1024.0));
        assert_eq!(extras.cached_mb, Some(0.0));
        assert_eq!(extras.committed_mb, Some(6144.0));
        assert_eq!(extras.commit_limit_mb, Some(12288.0));
        assert_eq!(extras.swap_total_mb, Some(4096.0));
        assert_eq!(extras.swap_used_mb, Some(1024.0));
        assert_eq!(extras.zram_compressed_mb, None);
        assert_eq!(extras.zram_savings_mb, None);

        assert_eq!(parse_linux_meminfo_commit("MemTotal: 1024 kB\n"), None);
    }

    #[test]
    fn linux_cpu_kernel_and_memory_composition_and_zram_match_ts() {
        let stat1 = "cpu  100 0 50 800 50 0 0 0\ncpu0 50 0 30 400 20 0 0 0\ncpu1 50 0 20 400 30 0 0 0\n";
        let stat2 = "cpu  140 0 80 900 70 5 5 0\ncpu0 70 0 50 450 20 5 5 0\ncpu1 70 0 30 450 50 0 0 0\n";
        let p = parse_proc_stat_cpus(stat1);
        let n = parse_proc_stat_cpus(stat2);
        let (busy, kern) = compute_cpu_percents(&p, &n);
        // Aggregate delta: total=200, idle+iowait=120 => busy=80/200=40%; kernel=30+5+5=40 => 20%.
        assert_eq!(busy, vec![40.0, 50.0, 30.0]);
        assert_eq!(kern, vec![20.0, 30.0, 10.0]);
        // First sample (empty prev) => all zeros.
        let (b0, k0) = compute_cpu_percents(&[], &n);
        assert_eq!(b0, vec![0.0, 0.0, 0.0]);
        assert_eq!(k0, vec![0.0, 0.0, 0.0]);

        // Composition bar sums to MemTotal exactly; Dirty+Writeback carved out of reclaimable.
        let mem = "\
MemTotal:       10000 kB
MemFree:         2000 kB
MemAvailable:    6000 kB
Cached:          3072 kB
Dirty:            500 kB
Writeback:        100 kB
SwapTotal:          0 kB
SwapFree:           0 kB
Committed_AS:    4096 kB
CommitLimit:     8192 kB
";
        let mut fs = crate::basic::system_info::hardware_linux::test_support::MemFs::default();
        fs.dir("/sys/block", &["sda", "zram0", "zram1"]);
        fs.file("/sys/block/zram0/mm_stat", "10485760 2621440 3000000 0 0 0 0 0\n");
        fs.file("/sys/block/zram1/mm_stat", "5242880 1048576 1500000 0 0 0 0 0\n");
        let zram = read_zram_totals(&fs).expect("zram totals");
        let extras = parse_linux_meminfo_extras(mem, Some(zram));
        let sum = extras.in_use_bytes.unwrap()
            + extras.modified_bytes.unwrap()
            + extras.standby_bytes.unwrap()
            + extras.free_bytes.unwrap();
        assert_eq!(sum, 10_000.0 * 1024.0);
        assert_eq!(extras.in_use_bytes, Some(4000.0 * 1024.0));
        assert_eq!(extras.modified_bytes, Some(600.0 * 1024.0));
        assert_eq!(extras.standby_bytes, Some(3400.0 * 1024.0));
        assert_eq!(extras.free_bytes, Some(2000.0 * 1024.0));
        assert_eq!(extras.cached_mb, Some(3.0));
        assert_eq!(extras.zram_compressed_mb, Some(3.5));
        assert_eq!(extras.zram_savings_mb, Some(11.5));

        // No zram devices => None.
        let mut no_zram = crate::basic::system_info::hardware_linux::test_support::MemFs::default();
        no_zram.dir("/sys/block", &["nvme0n1"]);
        assert_eq!(read_zram_totals(&no_zram), None);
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
