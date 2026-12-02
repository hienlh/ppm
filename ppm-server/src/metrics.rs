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
    fs,
    io::{self, Read},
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

fn memory_kb() -> io::Result<(u64, u64)> {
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
        Ok((kb("MemTotal:"), kb("MemAvailable:")))
    }
    #[cfg(target_os = "macos")]
    {
        darwin_host::memory_kb()
    }
    #[cfg(windows)]
    {
        win_host::memory_kb()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        Ok((0, 0))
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
    let (total, available) = memory_kb()?;
    let used = total.saturating_sub(available);
    let mb = |v: u64| (v as f64 / 1024.0).round();
    let cpu = busy.first().copied().unwrap_or_default();
    let rate = json!({"inBps":0,"outBps":0,"available":false});
    Ok((
        json!({"ts":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
        "platform":PLATFORM,"tier":"light","intervalMs":5000,
        "system":{"cpu":{"total":cpu,"cores":busy.get(1..).unwrap_or_default(),"model":model},
          "mem":{"totalMB":mb(total),"usedMB":mb(used),"availableMB":mb(available),"percent":100.0*used as f64/total.max(1) as f64},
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
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut id))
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
    }
}
