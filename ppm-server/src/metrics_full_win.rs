//! Windows full-tier process, command-line, disk, network, and GPU collection for `metrics_full.rs`
//! and live process-table snapshots for `basic/system_procs.rs`.
//!
//! Uses native Win32 kernel & PDH APIs (`NtQuerySystemInformation(5)`,
//! `NtQueryInformationProcess(60)`, and `PdhAddEnglishCounterW` / `PdhCollectQueryData`) instead of
//! spawning a persistent PowerShell child — zero child-process commit overhead, ~1–3 ms process
//! snapshots, exact 100 ns `FILETIME` creation ticks for PID-reuse defense, and culture-invariant
//! English counter paths across all localized Windows installs.

use std::collections::{HashMap, HashSet};

// 64-bit Windows `SYSTEM_PROCESS_INFORMATION` byte offsets (verified against MinGW `<winternl.h>`).
pub(crate) const SPI_NEXT: usize = 0x00;
pub(crate) const SPI_CREATE_TIME: usize = 0x20;
pub(crate) const SPI_USER_TIME: usize = 0x28;
pub(crate) const SPI_KERNEL_TIME: usize = 0x30;
pub(crate) const SPI_IMAGE_NAME_LENGTH: usize = 0x38;
pub(crate) const SPI_IMAGE_NAME_BUFFER: usize = 0x40;
pub(crate) const SPI_PID: usize = 0x50;
pub(crate) const SPI_PARENT_PID: usize = 0x58;
pub(crate) const SPI_WORKING_SET: usize = 0x90;
pub(crate) const SPI_PRIVATE_BYTES: usize = 0xc8;
pub(crate) const SPI_READ_TRANSFER: usize = 0xe8;
pub(crate) const SPI_WRITE_TRANSFER: usize = 0xf0;
pub(crate) const SPI_MIN_SIZE: usize = 0x100;

/// 100 ns ticks between 1601-01-01 (`FILETIME` epoch) and 1970-01-01 (Unix epoch).
pub(crate) const WIN_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
const HUNDRED_NS_PER_MS: f64 = 10_000.0;
const HUNDRED_NS_PER_SEC: f64 = 1e7;
const BPS_PER_PERCENT: f64 = HUNDRED_NS_PER_SEC / 100.0;
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const MAX_PLAUSIBLE_BPS: f64 = 100.0 * 1024.0 * 1024.0 * 1024.0;

/// Command-line cache full-refresh cadence, matching TS `COMMANDLINE_REFRESH_MS`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) const COMMANDLINE_REFRESH_MS: i64 = 30_000;

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) struct WinRawProcess {
    pub pid: i64,
    pub ppid: i64,
    /// Executable basename without Windows extension, preserving original case.
    pub name: String,
    pub cpu_ms: f64,
    pub ram_mb: f64,
    pub private_mb: f64,
    /// Exact 100 ns Windows `FILETIME` creation ticks; 0 when unknown.
    pub create_time_100ns: u64,
    /// Unix epoch ms UTC; 0 when unknown.
    pub started_at: i64,
    pub disk_read: f64,
    pub disk_write: f64,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) struct GpuEngineSample {
    pub pid: i64,
    pub engine: String,
    pub busy_100ns: f64,
    pub at_sec: f64,
}

#[derive(Default)]
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) struct GpuUsageState {
    by_key: HashMap<String, (f64, f64)>,
}

/// Cached per-PID command lines keyed by `(pid, started_at)`.
/// Stores `Option<String>` so access-denied PIDs are negatively cached until the 30 s refresh.
#[derive(Default)]
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) struct WinCmdCache {
    by_pid: HashMap<i64, (i64, Option<String>)>,
    last_full_refresh_ms: Option<i64>,
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn round1(n: f64) -> f64 {
    js_round(n * 10.0) / 10.0
}

/// Strips a trailing Windows executable extension (`.exe`, `.com`, `.scr`, `.bat`, `.cmd`)
/// case-insensitively while preserving the stem's original case (`stripExecutableExtension`).
pub(crate) fn strip_executable_extension(name: &str) -> &str {
    for ext in [".exe", ".com", ".scr", ".bat", ".cmd"] {
        if name.len() >= ext.len()
            && name.is_char_boundary(name.len() - ext.len())
            && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext)
        {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

fn read_i64_le(buf: &[u8], off: usize) -> i64 {
    i64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

/// Parses a 64-bit Windows `SystemProcessInformation` buffer for full-tier metrics and kill/signal.
/// Excludes PID 0 (System Idle Process), matching TS `process-collector-windows-parse.ts:69`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn parse_windows_full_process_list(buf: &[u8], base_addr: u64) -> Vec<WinRawProcess> {
    let mut out = Vec::new();
    let mut at: usize = 0;
    loop {
        if at.saturating_add(SPI_MIN_SIZE) > buf.len() {
            break;
        }
        let pid_u64 = read_u64_le(buf, at + SPI_PID);
        let ppid_u64 = read_u64_le(buf, at + SPI_PARENT_PID);
        if pid_u64 > 0 {
            if let Ok(pid) = i64::try_from(pid_u64) {
                let ppid = i64::try_from(ppid_u64).unwrap_or(-1);
                let mut decoded_name = String::new();
                let name_bytes = usize::from(read_u16_le(buf, at + SPI_IMAGE_NAME_LENGTH));
                let name_ptr = read_u64_le(buf, at + SPI_IMAGE_NAME_BUFFER);
                if name_bytes >= 2 && name_ptr >= base_addr {
                    if let Ok(offset) = usize::try_from(name_ptr - base_addr) {
                        if let Some(end) = offset.checked_add(name_bytes) {
                            if end <= buf.len() {
                                let units: Vec<u16> = buf[offset..end]
                                    .chunks_exact(2)
                                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                                    .collect();
                                decoded_name = String::from_utf16_lossy(&units)
                                    .trim_end_matches('\0')
                                    .trim()
                                    .to_owned();
                            }
                        }
                    }
                }
                let stripped = strip_executable_extension(&decoded_name);
                let name = if !stripped.is_empty() {
                    stripped.to_owned()
                } else if pid == 4 {
                    "System".to_owned()
                } else {
                    pid.to_string()
                };

                let created = read_i64_le(buf, at + SPI_CREATE_TIME);
                let create_time_100ns = if created > 0 { created as u64 } else { 0 };
                let started_at = if created > WIN_EPOCH_TICKS {
                    (created - WIN_EPOCH_TICKS) / 10_000
                } else {
                    0
                };
                let user_100ns = read_i64_le(buf, at + SPI_USER_TIME).max(0) as f64;
                let kernel_100ns = read_i64_le(buf, at + SPI_KERNEL_TIME).max(0) as f64;
                let ws_bytes = read_u64_le(buf, at + SPI_WORKING_SET) as f64;
                let private_bytes = read_u64_le(buf, at + SPI_PRIVATE_BYTES) as f64;
                let read_transfer = read_u64_le(buf, at + SPI_READ_TRANSFER) as f64;
                let write_transfer = read_u64_le(buf, at + SPI_WRITE_TRANSFER) as f64;

                out.push(WinRawProcess {
                    pid,
                    ppid: if ppid >= 0 { ppid } else { -1 },
                    name,
                    cpu_ms: (kernel_100ns + user_100ns) / HUNDRED_NS_PER_MS,
                    ram_mb: ws_bytes / BYTES_PER_MIB,
                    private_mb: private_bytes / BYTES_PER_MIB,
                    create_time_100ns,
                    started_at,
                    disk_read: read_transfer,
                    disk_write: write_transfer,
                });
            }
        }
        let next = read_u32_le(buf, at + SPI_NEXT) as usize;
        if next == 0 {
            break;
        }
        let Some(next_at) = at.checked_add(next) else {
            break;
        };
        if next_at <= at {
            break;
        }
        at = next_at;
    }
    out
}

/// Parses a 64-bit `UNICODE_STRING` returned by `NtQueryInformationProcess(ProcessCommandLineInformation)`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn parse_unicode_string_buf(buf: &[u8], base_addr: u64) -> Option<String> {
    if buf.len() < 16 {
        return None;
    }
    let len_bytes = usize::from(read_u16_le(buf, 0));
    let ptr = read_u64_le(buf, 8);
    if len_bytes < 2 || ptr < base_addr {
        return None;
    }
    let offset = usize::try_from(ptr - base_addr).ok()?;
    let end = offset.checked_add(len_bytes)?;
    if end > buf.len() {
        return None;
    }
    let units: Vec<u16> = buf[offset..end]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let text = String::from_utf16_lossy(&units);
    let trimmed = text.trim_end_matches('\0').trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Pseudo-adapters excluded from whole-machine Windows network counters (`EXCLUDED_NIC` in
/// `disk-net-collector-windows.ts`). Virtual NICs (Tailscale, Hyper-V) stay included.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn is_excluded_windows_nic(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("loopback") || lower.starts_with("isatap") || lower.starts_with("teredo")
}

/// Extracts the owning PID from a Windows GPU perf counter instance path
/// (`pid_29876_luid_0x00000000_0x0000A1B2_phys_0...`), matching `pidFromInstanceName`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn pid_from_gpu_instance_name(name: &str) -> Option<i64> {
    let bytes = name.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let boundary = i == 0 || bytes[i - 1] == b'_';
        if boundary && &bytes[i..i + 4] == b"pid_" {
            let start = i + 4;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start && end < bytes.len() && bytes[end] == b'_' {
                if let Ok(pid) = name[start..end].parse::<i64>() {
                    if pid > 0 {
                        return Some(pid);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Decodes a raw PDH GPU Engine counter item into a `GpuEngineSample`, retaining `first_value == 0`
/// baselines (matching TS `gpu-process-usage-windows.ts::parseGpuLines`).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn gpu_engine_sample_from_raw(
    name: String,
    time_stamp_high: u32,
    time_stamp_low: u32,
    first_value: i64,
) -> Option<GpuEngineSample> {
    let pid = pid_from_gpu_instance_name(&name)?;
    let ts_100ns = ((u64::from(time_stamp_high) << 32) | u64::from(time_stamp_low)) as f64;
    let busy = first_value as f64;
    (ts_100ns > 0.0 && busy >= 0.0).then_some(GpuEngineSample {
        pid,
        engine: name,
        busy_100ns: busy,
        at_sec: ts_100ns / HUNDRED_NS_PER_SEC,
    })
}

/// Cumulative GPU engine busy counters -> per-PID busy %, taking the busiest engine per PID
/// clamped to `0.0..=100.0` (`computeGpuPercents` in `gpu-process-usage-windows.ts`).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn compute_gpu_percents(
    prev: &GpuUsageState,
    engines: &[GpuEngineSample],
    started_at_of: impl Fn(i64) -> Option<i64>,
) -> (HashMap<i64, f64>, GpuUsageState) {
    let mut pct_by_pid: HashMap<i64, f64> = HashMap::new();
    let mut next_by_key: HashMap<String, (f64, f64)> = HashMap::new();

    for e in engines {
        let Some(started_at) = started_at_of(e.pid) else {
            continue;
        };
        if !e.busy_100ns.is_finite() || !e.at_sec.is_finite() || e.at_sec <= 0.0 {
            continue;
        }
        let key = format!("{}:{started_at}", e.engine);
        let pct = match prev.by_key.get(&key) {
            Some(&(prev_busy, prev_at)) => {
                let dt = e.at_sec - prev_at;
                let delta = e.busy_100ns - prev_busy;
                if dt > 0.0 && delta >= 0.0 {
                    let rate = js_round(delta / dt);
                    if rate <= MAX_PLAUSIBLE_BPS {
                        rate / BPS_PER_PERCENT
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            }
            None => 0.0,
        };
        next_by_key.insert(key, (e.busy_100ns, e.at_sec));
        let slot = pct_by_pid.entry(e.pid).or_insert(0.0);
        if pct > *slot {
            *slot = pct;
        }
    }

    for pct in pct_by_pid.values_mut() {
        *pct = round1(pct.clamp(0.0, 100.0));
    }
    (pct_by_pid, GpuUsageState { by_key: next_by_key })
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn gpu_mem_bytes_to_mb(bytes: f64) -> f64 {
    if !bytes.is_finite() || bytes < 0.0 {
        return 0.0;
    }
    round1(bytes / BYTES_PER_MIB)
}

/// Resolves command lines for `rows` using a 30 s full-refresh cache keyed by `(pid, started_at)`.
/// Newly seen PIDs (or reused PIDs whose `started_at` changed) are probed immediately; access-denied
/// PIDs are negatively cached until the next 30 s refresh; exited PIDs are pruned every tick.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn resolve_cached_commands(
    rows: &[WinRawProcess],
    now_ms: i64,
    cache: &mut WinCmdCache,
    mut probe: impl FnMut(u32, u64) -> Option<String>,
) -> Vec<Option<String>> {
    let full_refresh = cache
        .last_full_refresh_ms
        .is_none_or(|last| now_ms.saturating_sub(last) >= COMMANDLINE_REFRESH_MS);
    if full_refresh {
        cache.by_pid.clear();
        cache.last_full_refresh_ms = Some(now_ms);
    } else {
        let live: HashSet<i64> = rows.iter().map(|r| r.pid).collect();
        cache.by_pid.retain(|pid, _| live.contains(pid));
    }

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let hit = cache
            .by_pid
            .get(&r.pid)
            .filter(|(cached_started, _)| {
                *cached_started == 0 || r.started_at == 0 || *cached_started == r.started_at
            })
            .map(|(_, cmd)| cmd.clone());
        match hit {
            Some(cmd) => out.push(cmd),
            None => {
                let probed = u32::try_from(r.pid)
                    .ok()
                    .and_then(|pid| probe(pid, r.create_time_100ns));
                cache.by_pid.insert(r.pid, (r.started_at, probed.clone()));
                out.push(probed);
            }
        }
    }
    out
}

#[cfg(windows)]
mod imp {
    use super::*;
    use serde_json::{json, Value};
    use std::ffi::c_void;

    const SYSTEM_PROCESS_INFORMATION: u32 = 5;
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
    const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023u32 as i32;
    const MAX_PROCESS_INFO_BYTES: usize = 64 * 1024 * 1024;
    const MAX_CMDLINE_BYTES: usize = 72 * 1024;
    const MAX_PDH_ARRAY_BYTES: usize = 16 * 1024 * 1024;

    const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
    const PDH_FMT_LARGE: u32 = 0x0000_0400;
    const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
    const PDH_CSTATUS_VALID_DATA: u32 = 0x0000_0000;
    const PDH_CSTATUS_NEW_DATA: u32 = 0x0000_0001;
    const PDH_MORE_DATA: u32 = 0x8000_07D2;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    impl FileTime {
        fn u64(self) -> u64 {
            (u64::from(self.high) << 32) | u64::from(self.low)
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct PdhFmtCounterValue {
        c_status: u32,
        _pad: u32,
        val: u64,
    }
    const _: () = assert!(std::mem::size_of::<PdhFmtCounterValue>() == 16);

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PdhFmtCounterValueItemW {
        sz_name: *const u16,
        fmt_value: PdhFmtCounterValue,
    }
    const _: () = assert!(std::mem::size_of::<PdhFmtCounterValueItemW>() == 24);

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct PdhRawCounter {
        c_status: u32,
        time_stamp_low: u32,
        time_stamp_high: u32,
        _pad: u32,
        first_value: i64,
        second_value: i64,
        multi_count: u32,
        _tail_pad: u32,
    }
    const _: () = assert!(std::mem::size_of::<PdhRawCounter>() == 40);

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PdhRawCounterItemW {
        sz_name: *const u16,
        raw_value: PdhRawCounter,
    }
    const _: () = assert!(std::mem::size_of::<PdhRawCounterItemW>() == 48);

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQuerySystemInformation(
            system_information_class: u32,
            system_information: *mut c_void,
            system_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
        fn NtQueryInformationProcess(
            process_handle: *mut c_void,
            process_information_class: u32,
            process_information: *mut c_void,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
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
        fn CloseHandle(object: *mut c_void) -> i32;
    }

    #[link(name = "pdh")]
    extern "system" {
        fn PdhOpenQueryW(
            sz_data_source: *const u16,
            dw_user_data: usize,
            ph_query: *mut *mut c_void,
        ) -> u32;
        fn PdhAddEnglishCounterW(
            h_query: *mut c_void,
            sz_full_counter_path: *const u16,
            dw_user_data: usize,
            ph_counter: *mut *mut c_void,
        ) -> u32;
        fn PdhCollectQueryData(h_query: *mut c_void) -> u32;
        fn PdhGetFormattedCounterValue(
            h_counter: *mut c_void,
            dw_format: u32,
            lpdw_type: *mut u32,
            p_value: *mut PdhFmtCounterValue,
        ) -> u32;
        fn PdhGetFormattedCounterArrayW(
            h_counter: *mut c_void,
            dw_format: u32,
            lpdw_buffer_size: *mut u32,
            lpdw_item_count: *mut u32,
            item_buffer: *mut PdhFmtCounterValueItemW,
        ) -> u32;
        fn PdhGetRawCounterArrayW(
            h_counter: *mut c_void,
            lpdw_buffer_size: *mut u32,
            lpdw_item_count: *mut u32,
            item_buffer: *mut PdhRawCounterItemW,
        ) -> u32;
        fn PdhCloseQuery(h_query: *mut c_void) -> u32;
    }

    struct HandleGuard(*mut c_void);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Reads the live Windows process table in one `NtQuerySystemInformation(5)` call.
    pub(crate) fn read_windows_full_process_list() -> Option<Vec<WinRawProcess>> {
        let mut size: usize = 256 * 1024;
        for _ in 0..8 {
            let words = size.div_ceil(8);
            let mut storage = vec![0u64; words];
            let byte_len = u32::try_from(words.checked_mul(8)?).ok()?;
            let mut ret_len: u32 = 0;
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_PROCESS_INFORMATION,
                    storage.as_mut_ptr().cast::<c_void>(),
                    byte_len,
                    &mut ret_len,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                let needed = (ret_len as usize).saturating_add(64 * 1024);
                size = needed.max(size.saturating_mul(2)).min(MAX_PROCESS_INFO_BYTES);
                continue;
            }
            if status < 0 {
                return None;
            }
            let used = (ret_len as usize).min(words * 8);
            let base_addr = storage.as_ptr() as u64;
            let bytes =
                unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), used) };
            return Some(parse_windows_full_process_list(bytes, base_addr));
        }
        None
    }

    /// Reads a process's command line via `NtQueryInformationProcess(ProcessCommandLineInformation)`,
    /// verifying `expected_create_time_100ns` (when non-zero) on the opened handle so a reused PID's
    /// argv is never attributed to an earlier snapshot row.
    pub(crate) fn read_process_command_line(
        pid: u32,
        expected_create_time_100ns: u64,
    ) -> Option<String> {
        if pid == 0 || pid == 4 {
            return None;
        }
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if raw.is_null() || raw == (-1isize as *mut c_void) {
            return None;
        }
        let handle = HandleGuard(raw);
        if expected_create_time_100ns > 0 {
            let (mut c, mut e, mut k, mut u) = (
                FileTime::default(),
                FileTime::default(),
                FileTime::default(),
                FileTime::default(),
            );
            if unsafe { GetProcessTimes(handle.0, &mut c, &mut e, &mut k, &mut u) } == 0 {
                return None;
            }
            if c.u64() != expected_create_time_100ns {
                return None;
            }
        }
        let mut size: usize = 1024;
        for _ in 0..2 {
            let words = size.div_ceil(8);
            let mut storage = vec![0u64; words];
            let byte_len = u32::try_from(words * 8).ok()?;
            let mut ret_len: u32 = 0;
            let status = unsafe {
                NtQueryInformationProcess(
                    handle.0,
                    PROCESS_COMMAND_LINE_INFORMATION,
                    storage.as_mut_ptr().cast::<c_void>(),
                    byte_len,
                    &mut ret_len,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH || status == STATUS_BUFFER_TOO_SMALL {
                let needed = (ret_len as usize).saturating_add(64);
                if needed > MAX_CMDLINE_BYTES {
                    return None;
                }
                size = needed.max(size * 2).min(MAX_CMDLINE_BYTES);
                continue;
            }
            if status < 0 {
                return None;
            }
            let used = (ret_len as usize).min(words * 8);
            let base_addr = storage.as_ptr() as u64;
            let bytes =
                unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), used) };
            return parse_unicode_string_buf(bytes, base_addr);
        }
        None
    }

    fn wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn decode_wide_ptr(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while len < 4096 && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        String::from_utf16_lossy(slice)
    }

    fn add_counter(query: *mut c_void, path: &str) -> Option<*mut c_void> {
        let wide = wide_nul(path);
        let mut counter: *mut c_void = std::ptr::null_mut();
        let status = unsafe { PdhAddEnglishCounterW(query, wide.as_ptr(), 0, &mut counter) };
        (status == 0 && !counter.is_null()).then_some(counter)
    }

    fn status_ok(c_status: u32) -> bool {
        c_status == PDH_CSTATUS_VALID_DATA || c_status == PDH_CSTATUS_NEW_DATA
    }

    fn fmt_double(counter: *mut c_void) -> Option<f64> {
        let mut val = PdhFmtCounterValue::default();
        let mut typ: u32 = 0;
        let status = unsafe {
            PdhGetFormattedCounterValue(
                counter,
                PDH_FMT_DOUBLE | PDH_FMT_NOCAP100,
                &mut typ,
                &mut val,
            )
        };
        if status != 0 || !status_ok(val.c_status) {
            return None;
        }
        let v = f64::from_bits(val.val);
        (v.is_finite() && v >= 0.0).then_some(v)
    }

    fn fmt_array(counter: *mut c_void, format: u32) -> Option<Vec<(String, u64)>> {
        let mut buf_size: u32 = 0;
        let mut count: u32 = 0;
        let first = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                format,
                &mut buf_size,
                &mut count,
                std::ptr::null_mut(),
            )
        };
        if first != PDH_MORE_DATA || buf_size == 0 || (buf_size as usize) > MAX_PDH_ARRAY_BYTES {
            return None;
        }
        for _ in 0..2 {
            let words = (buf_size as usize).div_ceil(8);
            let mut storage = vec![0u64; words];
            let mut sz = (words * 8) as u32;
            let mut cnt: u32 = 0;
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    counter,
                    format,
                    &mut sz,
                    &mut cnt,
                    storage.as_mut_ptr().cast::<PdhFmtCounterValueItemW>(),
                )
            };
            if status == PDH_MORE_DATA {
                if (sz as usize) > MAX_PDH_ARRAY_BYTES {
                    return None;
                }
                buf_size = sz.saturating_add(4096);
                continue;
            }
            if status != 0 {
                return None;
            }
            let max_items = (words * 8) / std::mem::size_of::<PdhFmtCounterValueItemW>();
            let items = unsafe {
                std::slice::from_raw_parts(
                    storage.as_ptr().cast::<PdhFmtCounterValueItemW>(),
                    (cnt as usize).min(max_items),
                )
            };
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if !status_ok(item.fmt_value.c_status) {
                    continue;
                }
                let name = unsafe { decode_wide_ptr(item.sz_name) };
                out.push((name, item.fmt_value.val));
            }
            return Some(out);
        }
        None
    }

    fn raw_array(counter: *mut c_void) -> Option<Vec<(String, PdhRawCounter)>> {
        let mut buf_size: u32 = 0;
        let mut count: u32 = 0;
        let first = unsafe {
            PdhGetRawCounterArrayW(counter, &mut buf_size, &mut count, std::ptr::null_mut())
        };
        if first != PDH_MORE_DATA || buf_size == 0 || (buf_size as usize) > MAX_PDH_ARRAY_BYTES {
            return None;
        }
        for _ in 0..2 {
            let words = (buf_size as usize).div_ceil(8);
            let mut storage = vec![0u64; words];
            let mut sz = (words * 8) as u32;
            let mut cnt: u32 = 0;
            let status = unsafe {
                PdhGetRawCounterArrayW(
                    counter,
                    &mut sz,
                    &mut cnt,
                    storage.as_mut_ptr().cast::<PdhRawCounterItemW>(),
                )
            };
            if status == PDH_MORE_DATA {
                if (sz as usize) > MAX_PDH_ARRAY_BYTES {
                    return None;
                }
                buf_size = sz.saturating_add(4096);
                continue;
            }
            if status != 0 {
                return None;
            }
            let max_items = (words * 8) / std::mem::size_of::<PdhRawCounterItemW>();
            let items = unsafe {
                std::slice::from_raw_parts(
                    storage.as_ptr().cast::<PdhRawCounterItemW>(),
                    (cnt as usize).min(max_items),
                )
            };
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if !status_ok(item.raw_value.c_status) {
                    continue;
                }
                let name = unsafe { decode_wide_ptr(item.sz_name) };
                out.push((name, item.raw_value));
            }
            return Some(out);
        }
        None
    }

    /// Per-stream PDH query handle covering disk, network, and optional WDDM GPU counters.
    pub(crate) struct WinPdhState {
        query: *mut c_void,
        disk_read: Option<*mut c_void>,
        disk_write: Option<*mut c_void>,
        net_recv: Option<*mut c_void>,
        net_sent: Option<*mut c_void>,
        gpu_engine: Option<*mut c_void>,
        gpu_mem: Option<*mut c_void>,
        samples: u64,
    }

    // PDH query/counter handles are process-wide Win32 handles owned exclusively by one stream's State.
    unsafe impl Send for WinPdhState {}

    impl Drop for WinPdhState {
        fn drop(&mut self) {
            if !self.query.is_null() {
                unsafe {
                    let _ = PdhCloseQuery(self.query);
                }
            }
        }
    }

    pub(crate) struct WinPdhTick {
        pub disk: Value,
        pub net: Value,
        pub gpu_present: bool,
        pub gpu_pct: HashMap<i64, f64>,
        pub gpu_mem_mb: HashMap<i64, f64>,
        pub warnings: Vec<String>,
    }

    fn json_num(n: f64) -> Value {
        if n.is_finite() && n.fract() == 0.0 && n.abs() < 9.0e15 {
            json!(n as i64)
        } else {
            json!(n)
        }
    }

    impl WinPdhState {
        pub(crate) fn open() -> Option<Self> {
            let mut query: *mut c_void = std::ptr::null_mut();
            if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 || query.is_null() {
                return None;
            }
            let disk_read = add_counter(query, r"\PhysicalDisk(_Total)\Disk Read Bytes/sec");
            let disk_write = add_counter(query, r"\PhysicalDisk(_Total)\Disk Write Bytes/sec");
            let net_recv = add_counter(query, r"\Network Interface(*)\Bytes Received/sec");
            let net_sent = add_counter(query, r"\Network Interface(*)\Bytes Sent/sec");
            let gpu_engine = add_counter(query, r"\GPU Engine(*)\Utilization Percentage");
            let gpu_mem = add_counter(query, r"\GPU Process Memory(*)\Dedicated Usage");
            Some(Self {
                query,
                disk_read,
                disk_write,
                net_recv,
                net_sent,
                gpu_engine,
                gpu_mem,
                samples: 0,
            })
        }

        pub(crate) fn collect(
            &mut self,
            started_at_by_pid: &HashMap<i64, i64>,
            gpu_state: &mut GpuUsageState,
        ) -> WinPdhTick {
            let unavailable = json!({"inBps": 0, "outBps": 0, "available": false});
            let mut warnings = Vec::new();
            if unsafe { PdhCollectQueryData(self.query) } != 0 {
                warnings.push("Windows performance counters unavailable (PdhCollectQueryData failed)".into());
                return WinPdhTick {
                    disk: unavailable.clone(),
                    net: unavailable,
                    gpu_present: false,
                    gpu_pct: HashMap::new(),
                    gpu_mem_mb: HashMap::new(),
                    warnings,
                };
            }
            self.samples = self.samples.saturating_add(1);

            // First sample establishes the PDH baseline, so disk and net rates stay unavailable.
            let disk = if self.samples < 2 {
                unavailable.clone()
            } else {
                match (
                    self.disk_read.and_then(fmt_double),
                    self.disk_write.and_then(fmt_double),
                ) {
                    (Some(r), Some(w)) if r <= MAX_PLAUSIBLE_BPS && w <= MAX_PLAUSIBLE_BPS => {
                        json!({"inBps": json_num(js_round(r)), "outBps": json_num(js_round(w)), "available": true})
                    }
                    _ => {
                        if self.disk_read.is_none() || self.disk_write.is_none() {
                            warnings.push("Disk throughput unavailable: Windows PhysicalDisk counter unavailable".into());
                        }
                        unavailable.clone()
                    }
                }
            };

            let net = if self.samples < 2 {
                unavailable.clone()
            } else {
                let sum_nics = |counter: Option<*mut c_void>| -> Option<(f64, usize)> {
                    let items = fmt_array(counter?, PDH_FMT_DOUBLE | PDH_FMT_NOCAP100)?;
                    let mut total = 0.0;
                    let mut count = 0usize;
                    for (name, bits) in items {
                        if is_excluded_windows_nic(&name) {
                            continue;
                        }
                        let v = f64::from_bits(bits);
                        if v.is_finite() && v >= 0.0 {
                            total += v;
                            count += 1;
                        }
                    }
                    (count > 0).then_some((total, count))
                };
                match (sum_nics(self.net_recv), sum_nics(self.net_sent)) {
                    (Some((rx, _)), Some((tx, _)))
                        if rx <= MAX_PLAUSIBLE_BPS && tx <= MAX_PLAUSIBLE_BPS =>
                    {
                        json!({"inBps": json_num(js_round(rx)), "outBps": json_num(js_round(tx)), "available": true})
                    }
                    _ => {
                        if self.net_recv.is_none() || self.net_sent.is_none() {
                            warnings.push("Network throughput unavailable: Windows Network Interface counter unavailable".into());
                        }
                        unavailable
                    }
                }
            };

            // Per-process GPU: present only when the host actually exposes GPU engine or memory instances.
            let mut gpu_present = false;
            let mut engines = Vec::new();
            if let Some(items) = self.gpu_engine.and_then(raw_array) {
                if !items.is_empty() {
                    gpu_present = true;
                }
                for (name, raw) in items {
                    if let Some(sample) = gpu_engine_sample_from_raw(
                        name,
                        raw.time_stamp_high,
                        raw.time_stamp_low,
                        raw.first_value,
                    ) {
                        engines.push(sample);
                    }
                }
            }
            let mut mem_bytes: HashMap<i64, f64> = HashMap::new();
            if let Some(items) = self
                .gpu_mem
                .and_then(|c| fmt_array(c, PDH_FMT_LARGE | PDH_FMT_NOCAP100))
            {
                if !items.is_empty() {
                    gpu_present = true;
                }
                for (name, bits) in items {
                    let Some(pid) = pid_from_gpu_instance_name(&name) else {
                        continue;
                    };
                    let bytes = (bits as i64).max(0) as f64;
                    *mem_bytes.entry(pid).or_insert(0.0) += bytes;
                }
            }
            let (gpu_pct, next_gpu) =
                compute_gpu_percents(gpu_state, &engines, |pid| started_at_by_pid.get(&pid).copied());
            *gpu_state = next_gpu;
            let gpu_mem_mb = mem_bytes
                .into_iter()
                .map(|(pid, bytes)| (pid, gpu_mem_bytes_to_mb(bytes)))
                .collect();

            WinPdhTick {
                disk,
                net,
                gpu_present,
                gpu_pct,
                gpu_mem_mb,
                warnings,
            }
        }
    }
}

#[cfg(windows)]
pub(crate) use imp::{
    read_process_command_line, read_windows_full_process_list, WinPdhState, WinPdhTick,
};
