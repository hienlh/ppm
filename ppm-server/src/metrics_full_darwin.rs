#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
//! macOS full-tier collectors, ported from `src/services/system-metrics/*-darwin.ts`:
//! `process-collector-darwin.ts` (`ps`), `process-io-darwin.ts` (`proc_pid_rusage`), `process-path-darwin.ts`
//! (`proc_pidpath`), `process-net-collector-darwin.ts` (`nettop -n`), `gpu-darwin.ts` (one `ioreg IOAccelerator`
//! for the GPU page and the process column), `disk-devices-darwin.ts` (`ioreg IOBlockStorageDevice`),
//! `net-devices-darwin.ts` (`netstat -ib`, `ifconfig -a -v`, `networksetup -listnetworkserviceorder`) and
//! `disk-net-collector-darwin.ts` (the Overview cards are the sum of the drive and interface pages).
//!
//! Each tool runs at most once a tick and every collector reads that one answer (`darwin-tool-reads.ts`), so the
//! process column and the GPU page, or the Disk card and the drive pages, can never disagree. Parsers are pure and
//! tested on every OS; only `collect` spawns or calls the kernel.

use super::linux_collect::{to_disk_metrics, to_nic_metrics, DiskSample, NicSample};
use crate::basic::system_info::hardware_linux::{json_num, js_round};
use crate::darwin_plist::Plist;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

#[path = "metrics_full_darwin_sensors.rs"]
pub(crate) mod sensors;
#[path = "metrics_full_darwin_wifi.rs"]
pub(crate) mod wifi;
#[path = "metrics_full_darwin_inventory.rs"]
pub(crate) mod inventory;
#[path = "metrics_full_darwin_apps.rs"]
pub(crate) mod apps;

/// The internal SSD (`disk-devices-darwin.ts`): the NAND temperature names no disk, only that it is the internal
/// flash, so it goes to the one drive of this class; with none, or with more than one, no drive gets it.
const EMBEDDED_NVME_CLASS: &str = "IOEmbeddedNVMeBlockDevice";

pub(crate) const TICK_ARGV: [&str; 3] = ["ps", "-Ao", "pid=,ppid=,etime=,time=,rss=,comm="];
pub(crate) const ARGS_ARGV: [&str; 3] = ["ps", "-Ao", "pid=,args="];
pub(crate) const ARGS_REFRESH_MS: i64 = 30_000;
/// `-n`: no name lookups. Without it every sample resolves each connection's remote address, telling the resolver
/// what this machine talks to. `-P` per process, `-x` raw bytes, `-L 1` one CSV sample, `-J` only these columns.
pub(crate) const NETTOP_ARGV: [&str; 8] = ["nettop", "-n", "-P", "-x", "-L", "1", "-J", "bytes_in,bytes_out"];
pub(crate) const BLOCK_ARGV: [&str; 8] = ["ioreg", "-a", "-r", "-l", "-d", "3", "-c", "IOBlockStorageDevice"];
pub(crate) const ACCEL_ARGV: [&str; 8] = ["ioreg", "-a", "-r", "-l", "-d", "2", "-c", "IOAccelerator"];
pub(crate) const NETSTAT_ARGV: [&str; 2] = ["netstat", "-ib"];
pub(crate) const IFCONFIG_ARGV: [&str; 3] = ["ifconfig", "-a", "-v"];
pub(crate) const SERVICE_ORDER_ARGV: [&str; 2] = ["networksetup", "-listnetworkserviceorder"];
/// The service list changes when someone edits System Settings → Network.
pub(crate) const SERVICE_ORDER_TTL_MS: i64 = 60_000;
const NETTOP_MAX_FAILURES: u32 = 3;
const MB: f64 = 1024.0 * 1024.0;
const SECTOR_BYTES: f64 = 512.0;

fn locale_numeric_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    // `localeCompare(…, { numeric: true })` on BSD names and interface ids: digit runs compare by value.
    let split = |s: &str| {
        let mut parts: Vec<(String, Option<u128>)> = Vec::new();
        let mut cur = String::new();
        let mut digits = false;
        for c in s.chars() {
            let d = c.is_ascii_digit();
            if !cur.is_empty() && d != digits {
                parts.push((cur.to_lowercase(), digits.then(|| cur.parse().unwrap_or(u128::MAX))));
                cur.clear();
            }
            digits = d;
            cur.push(c);
        }
        if !cur.is_empty() {
            parts.push((cur.to_lowercase(), digits.then(|| cur.parse().unwrap_or(u128::MAX))));
        }
        parts
    };
    let (pa, pb) = (split(a), split(b));
    for (x, y) in pa.iter().zip(pb.iter()) {
        let ord = match (x.1, y.1) {
            (Some(m), Some(n)) => m.cmp(&n),
            _ => x.0.cmp(&y.0),
        };
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    pa.len().cmp(&pb.len()).then_with(|| a.cmp(b))
}

// ---- the process table (`process-collector-darwin.ts`)

/// `[[dd-]hh:]mm:ss[.cs]` → milliseconds; garbage → 0.
pub(crate) fn parse_ps_cpu_time(text: &str) -> f64 {
    let t = text.trim();
    let (days, rest) = match t.split_once('-') {
        Some((d, r)) if !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()) => (d.parse::<f64>().unwrap_or(0.0), r),
        Some(_) => return 0.0,
        None => (0.0, t),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let int = |s: &str| (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<f64>().ok()).flatten();
    let secs = |s: &str| {
        let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
        if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if s.contains('.') && (frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit())) {
            return None;
        }
        s.parse::<f64>().ok()
    };
    let (hours, minutes, seconds) = match parts.as_slice() {
        [m, s] => (Some(0.0), int(m), secs(s)),
        [h, m, s] => (int(h), int(m), secs(s)),
        _ => return 0.0,
    };
    let (Some(hours), Some(minutes), Some(seconds)) = (hours, minutes, seconds) else { return 0.0 };
    let total = ((days * 24.0 + hours) * 60.0 + minutes) * 60.0 + seconds;
    if total.is_finite() {
        js_round(total * 1000.0)
    } else {
        0.0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PsRow {
    pub pid: i64,
    pub ppid: i64,
    pub name: String,
    /// What `ps` printed when it was an absolute path; a process that retitled itself prints its title instead.
    pub exe_path: Option<String>,
    pub cpu_ms: f64,
    pub ram_mb: f64,
    pub started_at: i64,
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `comm` is LAST: on macOS it is the full executable path and may hold spaces ("Google Chrome").
pub(crate) fn parse_ps_tick(text: &str, now: i64) -> Vec<PsRow> {
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let mut rest = line.trim_start();
        let mut fields: Vec<&str> = Vec::with_capacity(5);
        for _ in 0..5 {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            if end == 0 {
                break;
            }
            fields.push(&rest[..end]);
            rest = rest[end..].trim_start();
        }
        if fields.len() < 5 || line.trim_end().len() == line.trim().len() && rest.is_empty() && fields.len() < 5 {
            continue;
        }
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !digits(fields[0]) || !digits(fields[1]) || !digits(fields[4]) {
            continue;
        }
        let Ok(pid) = fields[0].parse::<i64>() else { continue };
        if pid <= 0 {
            continue;
        }
        let elapsed = parse_ps_cpu_time(fields[2]);
        let comm = rest.trim();
        let base = file_name(comm);
        rows.push(PsRow {
            pid,
            ppid: fields[1].parse().unwrap_or(0),
            name: if !base.is_empty() { base.to_string() } else if !comm.is_empty() { comm.to_string() } else { pid.to_string() },
            exe_path: comm.starts_with('/').then(|| comm.to_string()),
            cpu_ms: parse_ps_cpu_time(fields[3]),
            ram_mb: fields[4].parse::<f64>().unwrap_or(0.0) / 1024.0,
            // etime has 1 s resolution: coarse, but enough as an identity guard.
            started_at: if elapsed > 0.0 { (js_round((now as f64 - elapsed) / 1000.0) * 1000.0) as i64 } else { 0 },
        });
    }
    rows
}

pub(crate) fn parse_ps_args(text: &str) -> HashMap<i64, String> {
    let mut out = HashMap::new();
    for line in text.split('\n') {
        let t = line.trim_start();
        let end = t.find(char::is_whitespace).unwrap_or(t.len());
        let (pid, rest) = t.split_at(end);
        if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let args = rest.trim();
        if args.is_empty() {
            continue;
        }
        if let Ok(pid) = pid.parse() {
            out.insert(pid, args.to_string());
        }
    }
    out
}

/// `etime` ticks in whole seconds while `now` has ms, so `now - etime` jitters by up to a second: each pid keeps the
/// first value seen while later ones stay within 2 s, so the CPU delta key `pid:startedAt` is stable.
pub(crate) fn stabilize_started_at(rows: &mut [PsRow], memo: &mut HashMap<i64, i64>) {
    let mut seen = std::collections::HashSet::new();
    for r in rows.iter_mut() {
        seen.insert(r.pid);
        match memo.get(&r.pid) {
            Some(&cached) if (cached - r.started_at).abs() <= 2000 => r.started_at = cached,
            _ => {
                memo.insert(r.pid, r.started_at);
            }
        }
    }
    memo.retain(|pid, _| seen.contains(pid));
}

/// The kernel's path, unless it names the same file `ps` did (`executablePath`): argv[0] can be relative or
/// rewritten, and the kernel's path for Chrome is its code-sign clone under /private/var/folders.
pub(crate) fn executable_path(ps_path: Option<&str>, kernel_path: Option<&str>) -> Option<String> {
    let Some(kernel) = kernel_path else { return ps_path.map(str::to_string) };
    match ps_path {
        Some(ps) if file_name(ps) == file_name(kernel) => Some(ps.to_string()),
        _ => Some(kernel.to_string()),
    }
}

// ---- per-process network (`process-net-collector-darwin.ts`)

/// `<process name>.<pid>` (the name may hold dots, so the pid is the LAST segment, and must hold a letter: some
/// releases lead with a `14:33:05.976` timestamp cell), then the next two numeric cells. A pid listed twice is summed.
pub(crate) fn parse_nettop_csv(text: &str) -> HashMap<i64, (f64, f64)> {
    let pid_cell = |cell: &str| -> Option<i64> {
        let (name, pid) = cell.rsplit_once('.')?;
        if name.is_empty() || pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if !name.chars().any(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        pid.parse::<i64>().ok().filter(|p| *p > 0)
    };
    let mut by_pid: HashMap<i64, (f64, f64)> = HashMap::new();
    for line in text.split('\n') {
        let cells: Vec<&str> = line.split(',').map(str::trim).collect();
        let Some(at) = cells.iter().position(|c| pid_cell(c).is_some()) else { continue };
        let pid = pid_cell(cells[at]).unwrap_or(0);
        let numbers: Vec<f64> = cells[at + 1..]
            .iter()
            .filter(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit()))
            .filter_map(|c| c.parse().ok())
            .collect();
        if numbers.len() < 2 {
            continue;
        }
        let e = by_pid.entry(pid).or_insert((0.0, 0.0));
        e.0 += numbers[0];
        e.1 += numbers[1];
    }
    by_pid
}

// ---- per-process disk (`process-io-darwin.ts`)

/// `sizeof(struct rusage_info_v2)`; `ri_diskio_bytesread` / `ri_diskio_byteswritten` are its last two u64s.
pub(crate) const RUSAGE_INFO_V2_BYTES: usize = 160;

pub(crate) fn parse_rusage_disk_io(bytes: &[u8]) -> Option<(f64, f64)> {
    if bytes.len() < RUSAGE_INFO_V2_BYTES {
        return None;
    }
    let u64_at = |o: usize| u64::from_le_bytes(bytes[o..o + 8].try_into().unwrap()) as f64;
    Some((u64_at(144), u64_at(152)))
}

// ---- the GPU (`gpu-darwin.ts`)

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GpuClient {
    pub key: String,
    pub pid: i64,
    pub gpu_time_ns: f64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Accelerator {
    pub id: String,
    pub name: String,
    pub util_percent: Option<f64>,
    pub in_use_bytes: Option<f64>,
    pub vram_used_bytes: Option<f64>,
    pub vram_total_bytes: Option<f64>,
    pub clients: Vec<GpuClient>,
    pub vendor: Option<String>,
    /// The driver's bundle, short: "AGXG13X".
    pub driver: Option<String>,
    pub driver_version: Option<String>,
    pub core_count: Option<f64>,
}

fn children(node: &Plist) -> Vec<&Plist> {
    node.get("IORegistryEntryChildren")
        .and_then(Plist::array)
        .map(|a| a.iter().filter(|c| c.dict().is_some()).collect())
        .unwrap_or_default()
}

pub(crate) fn parse_accelerators(root: Option<&Plist>) -> Vec<Accelerator> {
    let Some(list) = root.and_then(Plist::array) else { return Vec::new() };
    let mut out = Vec::new();
    for (index, node) in list.iter().enumerate() {
        if node.dict().is_none() {
            continue;
        }
        let stats = node.get("PerformanceStatistics");
        let stat = |k: &str| stats.and_then(|s| s.get(k)).and_then(Plist::num);
        let io_class = node.get("IOClass").and_then(Plist::str).unwrap_or("gpu");
        let driver = node
            .get("CFBundleIdentifier")
            .and_then(Plist::str)
            .and_then(|b| b.rsplit('.').next())
            .filter(|s| !s.is_empty());
        let (vram_used, vram_free) = (stat("vramUsedBytes"), stat("vramFreeBytes"));
        let mut clients = Vec::new();
        for c in children(node) {
            let creator = c.get("IOUserClientCreator").and_then(Plist::str).unwrap_or("");
            let pid = creator
                .strip_prefix("pid ")
                .and_then(|r| r.split_once(','))
                .and_then(|(p, _)| p.parse::<i64>().ok())
                .filter(|p| *p > 0);
            let id = c.get("IORegistryEntryID").and_then(Plist::num);
            let (Some(pid), Some(id)) = (pid, id) else { continue };
            let gpu_time_ns = c
                .get("AppUsage")
                .and_then(Plist::array)
                .map(|uses| uses.iter().filter_map(|u| u.get("accumulatedGPUTime").and_then(Plist::num)).sum())
                .unwrap_or(0.0);
            clients.push(GpuClient { key: format!("{id}"), pid, gpu_time_ns });
        }
        let name = node.get("model").and_then(Plist::str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(io_class);
        out.push(Accelerator {
            id: format!("{}-{index}", driver.unwrap_or(io_class).to_lowercase()),
            name: name.to_string(),
            util_percent: stat("Device Utilization %").map(|u| u.clamp(0.0, 100.0)),
            in_use_bytes: stat("In use system memory"),
            vram_used_bytes: vram_used.filter(|_| vram_free.is_some()),
            vram_total_bytes: vram_used.zip(vram_free).map(|(u, f)| u + f),
            clients,
            // PCI vendor ids, as the accelerator's 4-byte little-endian `vendor-id`.
            vendor: node.get("vendor-id").and_then(Plist::data).filter(|b| b.len() >= 2).and_then(|b| {
                match u16::from_le_bytes([b[0], b[1]]) {
                    0x106b => Some("Apple"),
                    0x8086 => Some("Intel"),
                    0x1002 => Some("AMD"),
                    0x10de => Some("NVIDIA"),
                    _ => None,
                }
                .map(str::to_string)
            }),
            driver: driver.map(str::to_string),
            driver_version: node.get("IOSourceVersion").and_then(Plist::str).filter(|s| !s.is_empty()).map(str::to_string),
            core_count: node.get("gpu-core-count").and_then(Plist::num),
        });
    }
    out
}

/// Each client's GPU time at one read.
#[derive(Debug, Clone, Default)]
pub(crate) struct GpuClientState {
    pub at_sec: f64,
    pub by_client: HashMap<String, f64>,
}

pub(crate) fn to_client_state(accelerators: &[Accelerator], at_sec: f64) -> GpuClientState {
    let mut by_client = HashMap::new();
    for a in accelerators {
        for c in &a.clients {
            by_client.insert(c.key.clone(), c.gpu_time_ns);
        }
    }
    GpuClientState { at_sec, by_client }
}

/// pid → GPU %, one decimal. A client absent from the previous read contributes nothing (a window opened a moment ago
/// would otherwise read as thousands of percent), and so does one whose total went down.
pub(crate) fn compute_gpu_usage(prev: Option<&GpuClientState>, accelerators: &[Accelerator], at_sec: f64) -> HashMap<i64, f64> {
    let mut per = HashMap::new();
    let Some(prev) = prev else { return per };
    let dt_ns = (at_sec - prev.at_sec) * 1e9;
    if dt_ns.is_nan() || dt_ns <= 0.0 {
        return per;
    }
    for a in accelerators {
        for c in &a.clients {
            let delta = prev.by_client.get(&c.key).map_or(0.0, |before| c.gpu_time_ns - before);
            if delta > 0.0 {
                *per.entry(c.pid).or_insert(0.0) += delta / dt_ns * 100.0;
            }
        }
    }
    for v in per.values_mut() {
        *v = js_round(v.min(100.0) * 10.0) / 10.0;
    }
    per
}

/// One tick's figures for an accelerator, or `None` for one that reports no utilisation. An Apple GPU's memory is
/// system memory, drawn against the machine's RAM.
pub(crate) fn to_gpu_metrics(a: &Accelerator, total_ram_bytes: f64) -> Option<Value> {
    let util = a.util_percent?;
    let vram = a.vram_total_bytes.is_some_and(|t| t > 0.0);
    let mut o = Map::new();
    o.insert("id".into(), json!(a.id));
    o.insert("name".into(), json!(a.name));
    o.insert("utilPercent".into(), json_num(util));
    o.insert("vramUsedMB".into(), json_num(if vram { js_round(a.vram_used_bytes.unwrap_or(0.0) / MB) } else { 0.0 }));
    o.insert("vramTotalMB".into(), json_num(if vram { js_round(a.vram_total_bytes.unwrap_or(0.0) / MB) } else { 0.0 }));
    if let (false, Some(in_use)) = (vram, a.in_use_bytes) {
        if total_ram_bytes > 0.0 {
            o.insert("sharedUsedMB".into(), json_num(js_round(in_use / MB)));
            o.insert("sharedTotalMB".into(), json_num(js_round(total_ram_bytes / MB)));
        }
    }
    Some(Value::Object(o))
}

// ---- drives (`disk-devices-darwin.ts`)

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct DiskStats {
    pub read_bytes: f64,
    pub write_bytes: f64,
    pub read_ops: f64,
    pub write_ops: f64,
    pub read_time_ns: f64,
    pub write_time_ns: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BlockDevice {
    pub id: String,
    pub io_class: Option<String>,
    pub stats: DiskStats,
    /// `Device Characteristics`, as the drive reports them.
    pub vendor: Option<String>,
    pub product: Option<String>,
    pub serial: Option<String>,
    /// "Solid State" or "Rotational".
    pub medium: Option<String>,
    /// "Apple Fabric", "PCI-Express", "USB", "Secure Digital", …
    pub interconnect: Option<String>,
    pub capacity_bytes: f64,
    pub removable: bool,
    pub ejectable: bool,
}

fn text(v: Option<&Plist>) -> Option<String> {
    v.and_then(Plist::str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Every physical drive, sorted by BSD unit. Disk images (`Virtual Interface` / `File`) are skipped like Linux skips
/// loop devices, and so is a device with no whole-disk media.
pub(crate) fn parse_block_devices(root: Option<&Plist>) -> Vec<BlockDevice> {
    let mut out = Vec::new();
    for device in root.and_then(Plist::array).unwrap_or(&[]) {
        if device.dict().is_none() {
            continue;
        }
        let protocol = device.get("Protocol Characteristics");
        let interconnect = text(protocol.and_then(|p| p.get("Physical Interconnect")));
        let location = text(protocol.and_then(|p| p.get("Physical Interconnect Location")));
        if interconnect.as_deref() == Some("Virtual Interface") || location.as_deref() == Some("File") {
            continue;
        }
        for driver in children(device) {
            let Some(stats) = driver.get("Statistics").filter(|s| s.dict().is_some()) else { continue };
            let media = children(driver)
                .into_iter()
                .find(|m| m.get("Whole").and_then(Plist::bool) == Some(true) && text(m.get("BSD Name")).is_some());
            let Some(media) = media else { continue };
            let counter = |k: &str| stats.get(k).and_then(Plist::num).filter(|n| *n >= 0.0).unwrap_or(0.0);
            let characteristics = device.get("Device Characteristics");
            let ch = |k: &str| text(characteristics.and_then(|c| c.get(k)));
            out.push(BlockDevice {
                id: text(media.get("BSD Name")).unwrap_or_default(),
                io_class: text(device.get("IOObjectClass")),
                vendor: ch("Vendor Name"),
                product: ch("Product Name"),
                serial: ch("Serial Number"),
                medium: ch("Medium Type"),
                interconnect: interconnect.clone(),
                capacity_bytes: media.get("Size").and_then(Plist::num).unwrap_or(0.0),
                removable: media.get("Removable").and_then(Plist::bool) == Some(true),
                ejectable: media.get("Ejectable").and_then(Plist::bool) == Some(true),
                stats: DiskStats {
                    read_bytes: counter("Bytes (Read)"),
                    write_bytes: counter("Bytes (Write)"),
                    read_ops: counter("Operations (Read)"),
                    write_ops: counter("Operations (Write)"),
                    read_time_ns: counter("Total Time (Read)"),
                    write_time_ns: counter("Total Time (Write)"),
                },
            });
        }
    }
    out.sort_by(|a, b| locale_numeric_cmp(&a.id, &b.id));
    out
}

/// The Linux sample shape, so the arithmetic is one function on both platforms. macOS keeps no `io_ticks`, only the
/// time spent per request, so busy % is an estimate that reaches 100 early once requests overlap.
pub(crate) fn to_disk_sample(s: &DiskStats, at_sec: f64) -> DiskSample {
    let read_ticks = s.read_time_ns / 1e6;
    let write_ticks = s.write_time_ns / 1e6;
    DiskSample {
        at_sec,
        read_ios: s.read_ops,
        read_sectors: s.read_bytes / SECTOR_BYTES,
        read_ticks,
        write_ios: s.write_ops,
        write_sectors: s.write_bytes / SECTOR_BYTES,
        write_ticks,
        io_ticks: read_ticks + write_ticks,
        discard_ios: 0.0,
        discard_ticks: 0.0,
        flush_ios: 0.0,
        flush_ticks: 0.0,
    }
}

pub(crate) fn sum_disk_counters(devices: &[BlockDevice]) -> Option<(f64, f64)> {
    if devices.is_empty() {
        return None;
    }
    Some(devices.iter().fold((0.0, 0.0), |(i, o), d| (i + d.stats.read_bytes, o + d.stats.write_bytes)))
}

// ---- interfaces (`net-devices-darwin.ts`)

/// Marks the bridge a VM's shared network sits on, in the bridge's own `desc:` line.
const NETWORK_SHARING: &str = "com.apple.NetworkSharing";

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Interface {
    pub id: String,
    pub flags: Vec<String>,
    pub xflags: Vec<String>,
    pub status: Option<String>,
    pub iface_type: Option<String>,
    pub link_mbps: Option<f64>,
    pub description: Option<String>,
    pub mac: Option<String>,
    /// A VPN's own name, from its NetworkExtension agent: `desc:"VPN: <name>"`.
    pub vpn_name: Option<String>,
    /// A bridge's `member:` interfaces.
    pub members: Vec<String>,
}

fn rate_mbps(value: &str, unit: &str) -> Option<f64> {
    let scale = match unit {
        "" => 1e-6,
        "K" => 1e-3,
        "M" => 1.0,
        "G" => 1e3,
        "T" => 1e6,
        _ => return None,
    };
    let n = value.parse::<f64>().ok()? * scale;
    (n.is_finite() && n > 0.0).then(|| js_round(n * 100.0) / 100.0)
}

fn flag_list(s: &str) -> Vec<String> {
    s.split(',').map(str::trim).filter(|f| !f.is_empty()).map(str::to_string).collect()
}

/// `<value> <unit>bps` at the start of `s`.
fn rate_at(s: &str) -> Option<f64> {
    let (value, rest) = s.split_once(' ')?;
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let unit = rest.strip_suffix("bps").or_else(|| rest.split_once("bps").map(|(u, _)| u))?;
    rate_mbps(value, unit)
}

pub(crate) fn parse_ifconfig(text: &str) -> HashMap<String, Interface> {
    let mut out: HashMap<String, Interface> = HashMap::new();
    let mut current: Option<String> = None;
    for raw in text.split('\n') {
        if !raw.starts_with(|c: char| c.is_whitespace()) {
            current = None;
            if let Some((id, rest)) = raw.split_once(": flags=") {
                if !id.is_empty() && !id.contains(char::is_whitespace) {
                    if let Some(inner) = rest.split_once('<').and_then(|(hex, r)| {
                        (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| r.split_once('>')).flatten()
                    }) {
                        out.insert(id.to_string(), Interface { id: id.to_string(), flags: flag_list(inner.0), ..Interface::default() });
                        current = Some(id.to_string());
                    }
                }
            }
            continue;
        }
        let Some(cur) = current.as_ref().and_then(|id| out.get_mut(id)) else { continue };
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("xflags=") {
            if let Some((_, r)) = rest.split_once('<') {
                if let Some((inner, _)) = r.split_once('>') {
                    cur.xflags = flag_list(inner);
                }
            }
        } else if let Some(s) = line.strip_prefix("status: ") {
            if s == "active" || s == "inactive" {
                cur.status = Some(s.to_string());
            }
        } else if let Some(t) = line.strip_prefix("type: ") {
            cur.iface_type = Some(t.trim().to_string());
        } else if let Some(r) = line.strip_prefix("link rate: ") {
            cur.link_mbps = rate_at(r);
        } else if let Some(r) = line.strip_prefix("downlink rate: ") {
            // Asymmetric links (Wi-Fi) print "eff / max" for each direction.
            if cur.link_mbps.is_none() {
                cur.link_mbps = r.split_once(" / ").and_then(|(_, max)| rate_at(max));
            }
        } else if let Some(m) = line.strip_prefix("member: ") {
            if let Some(id) = m.split_whitespace().next() {
                cur.members.push(id.to_string());
            }
        } else if let Some(d) = line.strip_prefix("desc: ") {
            cur.description = Some(d.trim().to_string());
        } else if let Some(mac) = line.strip_prefix("ether ") {
            if (11..=17).contains(&mac.len()) && mac.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
                cur.mac = Some(mac.to_lowercase());
            }
        }
        if let Some((_, rest)) = line.split_once("desc:\"VPN: ") {
            if let Some((name, _)) = rest.split_once('"').filter(|(n, _)| !n.is_empty()) {
                cur.vpn_name = Some(name.trim().to_string());
            }
        }
    }
    out
}

/// device → hardware port, in System Settings' order. A service with no device (a VPN, a proxy) is skipped.
pub(crate) fn parse_service_order(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("(Hardware Port: ") {
        let after = &rest[at + "(Hardware Port: ".len()..];
        let Some(close) = after.find(')') else { break };
        let inner = &after[..close];
        rest = &after[close..];
        let Some((port, device)) = inner.split_once(", Device: ") else { continue };
        let (port, device) = (port.trim(), device.trim());
        if !device.is_empty() && !out.iter().any(|(d, _)| d == device) {
            out.push((device.to_string(), port.to_string()));
        }
    }
    out
}

/// Every `<Link#N>` row of `netstat -ib`, by interface (a trailing `*` marks a down one). The Address column is blank
/// on a tunnel, so the byte columns are counted from the right.
pub(crate) fn parse_netstat_links(text: &str) -> Vec<(String, f64, f64)> {
    let mut out: Vec<(String, f64, f64)> = Vec::new();
    for line in text.split('\n') {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 10 || !f[2].starts_with("<Link#") {
            continue;
        }
        let id = f[0].strip_suffix('*').unwrap_or(f[0]);
        let (Ok(rx), Ok(tx)) = (f[f.len() - 5].parse::<f64>(), f[f.len() - 2].parse::<f64>()) else { continue };
        if !out.iter().any(|(i, _, _)| i == id) {
            out.push((id.to_string(), rx, tx));
        }
    }
    out
}

fn is_loopback_id(id: &str) -> bool {
    id.strip_prefix("lo").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
}

/// The Overview's Network card: every interface but loopback.
pub(crate) fn sum_net_counters(links: &[(String, f64, f64)]) -> Option<(f64, f64)> {
    let mut matched = false;
    let mut sum = (0.0, 0.0);
    for (id, rx, tx) in links {
        if is_loopback_id(id) {
            continue;
        }
        matched = true;
        sum.0 += rx;
        sum.1 += tx;
    }
    matched.then_some(sum)
}

fn is_companion(id: &str) -> bool {
    ["awdl", "llw", "ap", "anpi", "vmenet"]
        .iter()
        .any(|p| id.strip_prefix(p).is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit())))
}

fn is_listed(i: &Interface, services: Option<&[(String, String)]>) -> bool {
    if i.flags.iter().any(|f| f == "LOOPBACK") {
        return false;
    }
    if i.xflags.iter().any(|f| f == "IS_VPN") || i.description.as_deref() == Some(NETWORK_SHARING) {
        return true;
    }
    match services {
        Some(s) => s.iter().any(|(d, _)| *d == i.id),
        // networksetup never answered: a real interface has a hardware type and a link.
        None => i.status.as_deref() == Some("active") && i.iface_type.is_some() && !is_companion(&i.id),
    }
}

/// What a Mac user recognises, in System Settings' order, then VPNs and VM bridges by name.
pub(crate) fn list_interfaces(ifaces: &HashMap<String, Interface>, services: Option<&[(String, String)]>) -> Vec<String> {
    let order: Vec<&str> = services.unwrap_or(&[]).iter().map(|(d, _)| d.as_str()).collect();
    let rank = |id: &str| order.iter().position(|d| *d == id).unwrap_or(order.len());
    let mut ids: Vec<String> = ifaces.values().filter(|i| is_listed(i, services)).map(|i| i.id.clone()).collect();
    ids.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| locale_numeric_cmp(a, b)));
    ids
}

/// A tunnel prints no `status:`, so there UP + RUNNING is the link.
pub(crate) fn nic_state(i: &Interface) -> &'static str {
    match i.status.as_deref() {
        Some("active") => "connected",
        Some("inactive") => "disconnected",
        _ if !i.flags.iter().any(|f| f == "UP") => "disconnected",
        _ if i.flags.iter().any(|f| f == "RUNNING") => "connected",
        _ => "unknown",
    }
}

// ---- one tick

/// What the darwin collectors keep between ticks.
#[derive(Default)]
pub(crate) struct DarwinState {
    started_memo: HashMap<i64, i64>,
    args: HashMap<i64, String>,
    args_at: Option<i64>,
    nettop_failures: u32,
    nettop_disabled: bool,
    gpu: Option<GpuClientState>,
    disks: HashMap<String, DiskSample>,
    nics: HashMap<String, NicSample>,
    service_order: Option<(i64, Option<Vec<(String, String)>>)>,
}

/// One row for the shared table, with the darwin-only figures beside it.
pub(crate) struct DarwinRow {
    pub ps: PsRow,
    pub command: Option<String>,
    pub disk: Option<(f64, f64)>,
    pub net: Option<(f64, f64)>,
    pub gpu_pct: Option<f64>,
}

pub(crate) struct DarwinTick {
    pub rows: Option<Vec<DarwinRow>>,
    pub any_disk: bool,
    pub net_measured: bool,
    pub gpu_measured: bool,
    /// Whole-machine counters (in, out) and when the tool ran, seconds.
    pub disk: Option<(f64, f64, f64)>,
    pub net: Option<(f64, f64, f64)>,
    pub disks: Vec<Value>,
    pub nics: Vec<Value>,
    pub gpus: Vec<Value>,
    pub fans: Vec<Value>,
    /// The Apps page, when the process list was read.
    pub apps: Option<Vec<Value>>,
    /// The CPU page's live extras (`collectDarwinCpuLive`): thread and open-file totals, then the sensors' figures.
    pub cpu_extras: Map<String, Value>,
    pub warnings: Vec<String>,
}

/// Raw outputs of one tick's tools, each `None` when it failed.
#[derive(Default)]
pub(crate) struct ToolOutputs {
    pub ps: Option<String>,
    /// `Some(None)`: the args query ran and failed; `None`: not due this tick.
    pub args: Option<Option<String>>,
    pub nettop: Option<Option<String>>,
    pub accel: Option<String>,
    pub block: Option<String>,
    pub netstat: Option<String>,
    pub ifconfig: Option<String>,
    pub service_order: Option<Option<String>>,
    pub sensors: sensors::Sensors,
    pub wifi: Option<wifi::WifiStatus>,
}

/// Assembles a tick from the tools' outputs. Pure apart from `disk_io` and `exe_path`, which the caller supplies.
pub(crate) fn assemble(
    state: &mut DarwinState,
    out: ToolOutputs,
    now: i64,
    total_ram_bytes: f64,
    disk_io: &dyn Fn(i64) -> Option<(f64, f64)>,
) -> DarwinTick {
    let at_sec = now as f64 / 1000.0;
    let mut warnings = Vec::new();

    if let Some(args) = out.args {
        match args {
            Some(text) => {
                state.args = parse_ps_args(&text);
                state.args_at = Some(now);
            }
            None => warnings.push("Command lines unavailable: ps args query failed".to_string()),
        }
    }
    let net_by_pid = match out.nettop {
        Some(Some(text)) => {
            state.nettop_failures = 0;
            Some(parse_nettop_csv(&text))
        }
        Some(None) => {
            state.nettop_failures += 1;
            if state.nettop_failures >= NETTOP_MAX_FAILURES {
                state.nettop_disabled = true;
            }
            None
        }
        None => None,
    };

    let accel_root = out.accel.as_deref().and_then(crate::darwin_plist::parse_plist_xml);
    let (accelerators, gpu_by_pid) = match accel_root {
        Some(root) => {
            let accelerators = parse_accelerators(Some(&root));
            let per = compute_gpu_usage(state.gpu.as_ref(), &accelerators, at_sec);
            state.gpu = Some(to_client_state(&accelerators, at_sec));
            (accelerators, Some(per))
        }
        None => (Vec::new(), None),
    };

    let rows = match out.ps {
        None => {
            warnings.push("Process list unavailable: ps failed".to_string());
            None
        }
        Some(text) => {
            let mut parsed = parse_ps_tick(&text, now);
            stabilize_started_at(&mut parsed, &mut state.started_memo);
            if parsed.is_empty() {
                warnings.push("Process list unavailable: ps output did not parse".to_string());
            }
            Some(
                parsed
                    .into_iter()
                    .map(|ps| DarwinRow {
                        command: state.args.get(&ps.pid).cloned(),
                        disk: disk_io(ps.pid),
                        // nettop lists only processes with sockets and the accelerator only its clients, so a pid
                        // missing from either is measured and holds none.
                        net: net_by_pid.as_ref().map(|m| m.get(&ps.pid).copied().unwrap_or((0.0, 0.0))),
                        gpu_pct: gpu_by_pid.as_ref().map(|m| m.get(&ps.pid).copied().unwrap_or(0.0)),
                        ps,
                    })
                    .collect::<Vec<_>>(),
            )
        }
    };
    let any_disk = rows.as_ref().is_some_and(|r| r.iter().any(|r| r.disk.is_some()));

    let blocks = out.block.as_deref().and_then(crate::darwin_plist::parse_plist_xml).map(|r| parse_block_devices(Some(&r)));
    let disk = blocks.as_deref().and_then(sum_disk_counters).map(|(i, o)| (i, o, at_sec));
    if disk.is_none() {
        warnings.push("Disk throughput unavailable: ioreg block storage statistics not readable".to_string());
    }
    let mut disks = Vec::new();
    let sensors = out.sensors;
    if let Some(blocks) = &blocks {
        let embedded: Vec<&BlockDevice> = blocks.iter().filter(|d| d.io_class.as_deref() == Some(EMBEDDED_NVME_CLASS)).collect();
        let temp_owner = (sensors.drive_c.is_some() && embedded.len() == 1).then(|| embedded[0].id.clone());
        let mut next = HashMap::new();
        for d in blocks {
            let sample = to_disk_sample(&d.stats, at_sec);
            let temp = if temp_owner.as_deref() == Some(d.id.as_str()) { sensors.drive_c } else { None };
            disks.push(to_disk_metrics(&d.id, state.disks.get(&d.id), &sample, temp));
            next.insert(d.id.clone(), sample);
        }
        state.disks = next;
    }

    let links = out.netstat.as_deref().map(parse_netstat_links);
    let net = links.as_deref().and_then(sum_net_counters).map(|(i, o)| (i, o, at_sec));
    if net.is_none() {
        warnings.push("Network throughput unavailable: netstat -ib not readable".to_string());
    }
    if let Some(fresh) = out.service_order {
        // A failed refresh keeps the last good list: it decides which interfaces exist at all.
        let kept = state.service_order.as_ref().and_then(|(_, s)| s.clone());
        let list = fresh.map(|t| parse_service_order(&t)).or(kept);
        state.service_order = Some((now, list));
    }
    let mut nics = Vec::new();
    if let (Some(links), Some(ifaces)) = (&links, out.ifconfig.as_deref().map(parse_ifconfig)) {
        let services = state.service_order.as_ref().and_then(|(_, s)| s.as_deref());
        let mut next = HashMap::new();
        for id in list_interfaces(&ifaces, services) {
            let (Some((_, rx, tx)), Some(iface)) = (links.iter().find(|(i, _, _)| *i == id), ifaces.get(&id)) else { continue };
            let sample = NicSample { at_sec, rx: *rx, tx: *tx };
            // The radio's own transmit rate is the Wi-Fi link speed Linux reports; ifconfig's figure is a fallback.
            let radio = out.wifi.as_ref().filter(|w| w.interface_name == id).map(wifi::wireless_facts).unwrap_or_default();
            let mut row = to_nic_metrics(&id, state.nics.get(&id), &sample, nic_state(iface), radio.link_mbps.or(iface.link_mbps));
            if let Some(o) = row.as_object_mut() {
                wifi::add_wireless_facts(o, &radio);
            }
            nics.push(row);
            next.insert(id, sample);
        }
        state.nics = next;
    }

    // Neither the SMC's GPU sensors nor IOReport's GPU channels say which GPU they measure, so they are only
    // attributed where there is one GPU — every Apple Silicon Mac.
    let one_gpu = accelerators.len() == 1;
    let gpus = accelerators
        .iter()
        .filter_map(|a| to_gpu_metrics(a, total_ram_bytes))
        .map(|mut g| {
            if let (true, Some(o)) = (one_gpu, g.as_object_mut()) {
                for (k, v) in [
                    ("clockMHz", sensors.gpu_mhz),
                    ("clockMaxMHz", sensors.gpu_max_mhz),
                    ("powerW", sensors.gpu_power_w),
                    ("tempC", sensors.gpu_c),
                ] {
                    if let Some(v) = v {
                        o.insert(k.into(), json_num(v));
                    }
                }
            }
            g
        })
        .collect();
    let mut cpu_extras = Map::new();
    for (k, v) in [("tempC", sensors.cpu_c), ("powerW", sensors.cpu_power_w), ("currentMHz", sensors.cpu_mhz)] {
        if let Some(v) = v {
            cpu_extras.insert(k.into(), json_num(v));
        }
    }
    DarwinTick {
        rows,
        any_disk,
        net_measured: net_by_pid.is_some(),
        gpu_measured: gpu_by_pid.is_some(),
        disk,
        net,
        disks,
        nics,
        gpus,
        fans: sensors.fans,
        apps: None,
        cpu_extras,
        warnings,
    }
}

impl DarwinState {
    pub(crate) fn args_due(&self, now: i64) -> bool {
        self.args_at.is_none_or(|at| now - at >= ARGS_REFRESH_MS)
    }
    pub(crate) fn service_order_due(&self, now: i64) -> bool {
        self.service_order.as_ref().is_none_or(|(at, _)| now - at >= SERVICE_ORDER_TTL_MS)
    }
}

#[cfg(target_os = "macos")]
mod native {
    use std::ffi::{c_int, c_void};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    extern "C" {
        fn mach_host_self() -> u32;
        fn processor_set_default(host: u32, pset: *mut u32) -> c_int;
        fn processor_set_statistics(pset: u32, flavor: c_int, info: *mut c_int, count: *mut u32) -> c_int;
        fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;
        fn proc_pidpath(pid: c_int, buffer: *mut c_void, size: u32) -> c_int;
        fn sysctlbyname(name: *const std::ffi::c_char, oldp: *mut c_void, oldlenp: *mut usize, newp: *mut c_void, newlen: usize) -> c_int;
    }

    /// Cumulative disk bytes; `None` where macOS refuses it (EPERM for another user's process).
    pub(crate) fn disk_io(pid: i64) -> Option<(f64, f64)> {
        let mut buf = [0u8; super::RUSAGE_INFO_V2_BYTES];
        // SAFETY: the buffer is exactly sizeof(rusage_info_v2) for flavor RUSAGE_INFO_V2 (2).
        let rc = unsafe { proc_pid_rusage(pid as c_int, 2, buf.as_mut_ptr().cast()) };
        if rc != 0 {
            return None;
        }
        super::parse_rusage_disk_io(&buf)
    }

    /// The file a process runs, as the kernel knows it; `None` for a zombie or a pid that is gone.
    pub(crate) fn pid_path(pid: i64) -> Option<String> {
        let mut buf = [0u8; 4096];
        // SAFETY: PROC_PIDPATHINFO_MAXSIZE-sized buffer, length passed.
        let n = unsafe { proc_pidpath(pid as c_int, buf.as_mut_ptr().cast(), buf.len() as u32) };
        (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
    }

    /// `processor_set_statistics(PROCESSOR_SET_LOAD_INFO)`'s thread count. Both ports are taken once:
    /// `mach_host_self()` and `processor_set_default` hand out a send right per call.
    pub(crate) fn thread_count() -> Option<f64> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static HOST: AtomicU32 = AtomicU32::new(0);
        static PSET: AtomicU32 = AtomicU32::new(0);
        // SAFETY: plain Mach calls with out-pointers to locals.
        unsafe {
            if HOST.load(Ordering::Relaxed) == 0 {
                HOST.store(mach_host_self(), Ordering::Relaxed);
            }
            if PSET.load(Ordering::Relaxed) == 0 {
                let mut pset = 0u32;
                if processor_set_default(HOST.load(Ordering::Relaxed), &mut pset) != 0 {
                    return None;
                }
                PSET.store(pset, Ordering::Relaxed);
            }
            let mut info = [0 as c_int; 4];
            let mut count = 4u32;
            if processor_set_statistics(PSET.load(Ordering::Relaxed), 4, info.as_mut_ptr(), &mut count) != 0 {
                // Re-ask next time rather than failing forever on a right that went stale.
                PSET.store(0, Ordering::Relaxed);
                return None;
            }
            Some(info[1] as f64)
        }
    }

    pub(crate) fn sysctl_i64(name: &std::ffi::CStr) -> Option<f64> {
        let mut buf = [0u8; 8];
        let mut len = buf.len();
        // SAFETY: an 8-byte buffer and its length.
        let rc = unsafe { sysctlbyname(name.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) };
        match (rc, len) {
            (0, 4) => Some(i32::from_ne_bytes(buf[..4].try_into().ok()?) as f64),
            (0, 8) => Some(i64::from_ne_bytes(buf) as f64),
            _ => None,
        }
    }

    /// A sysctl's raw value; `None` when the name is unknown.
    pub(crate) fn sysctl_bytes(name: &std::ffi::CStr) -> Option<Vec<u8>> {
        let mut len = 0usize;
        // SAFETY: a size query (null buffer), then a read into a buffer of that size.
        unsafe {
            if sysctlbyname(name.as_ptr(), std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0) != 0 || len == 0 {
                return None;
            }
            let mut buf = vec![0u8; len];
            if sysctlbyname(name.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) != 0 {
                return None;
            }
            buf.truncate(len);
            Some(buf)
        }
    }

    pub(crate) fn sysctl_string(name: &std::ffi::CStr) -> Option<String> {
        let b = sysctl_bytes(name)?;
        let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
        Some(String::from_utf8_lossy(&b[..end]).trim().to_string()).filter(|s| !s.is_empty())
    }

    pub(crate) fn total_ram_bytes() -> f64 {
        let mut v: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        // SAFETY: hw.memsize is a u64.
        let rc = unsafe { sysctlbyname(c"hw.memsize".as_ptr(), (&mut v as *mut u64).cast(), &mut len, std::ptr::null_mut(), 0) };
        if rc == 0 { v as f64 } else { 0.0 }
    }

    /// stdout of a tool that exited 0 with output, within `timeout`; the child is killed past it.
    pub(crate) fn run(argv: &[&str], timeout: Duration) -> Option<String> {
        let mut child = Command::new(argv[0])
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let reader = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = std::io::Read::read_to_end(&mut stdout, &mut s);
            s
        });
        let deadline = std::time::Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let bytes = reader.join().ok()?;
        (status?.success() && !bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// Runs this tick's tools side by side, then assembles.
#[cfg(target_os = "macos")]
pub(crate) fn collect(state: &mut DarwinState, now: i64) -> DarwinTick {
    use std::time::Duration;
    let t = |argv: &[&str], ms: u64| native::run(argv, Duration::from_millis(ms));
    let args_due = state.args_due(now);
    let nettop_on = !state.nettop_disabled;
    let services_due = state.service_order_due(now);
    let out = std::thread::scope(|s| {
        let ps = s.spawn(|| t(&TICK_ARGV, 5000));
        let args = s.spawn(move || args_due.then(|| t(&ARGS_ARGV, 5000)));
        let nettop = s.spawn(move || nettop_on.then(|| t(&NETTOP_ARGV, 5000)));
        let accel = s.spawn(|| t(&ACCEL_ARGV, 3000));
        let block = s.spawn(|| t(&BLOCK_ARGV, 3000));
        let netstat = s.spawn(|| t(&NETSTAT_ARGV, 3000));
        let ifconfig = s.spawn(|| t(&IFCONFIG_ARGV, 3000));
        let services = s.spawn(move || services_due.then(|| t(&SERVICE_ORDER_ARGV, 5000)));
        // The sensors block this thread a few ms on the SMC's firmware and IOReport; they run while the tools do.
        let wifi = s.spawn(wifi::native::read);
        let sensors = sensors::native::read();
        ToolOutputs {
            sensors,
            wifi: wifi.join().ok().flatten(),
            ps: ps.join().ok().flatten(),
            args: args.join().ok().flatten(),
            nettop: nettop.join().ok().flatten(),
            accel: accel.join().ok().flatten(),
            block: block.join().ok().flatten(),
            netstat: netstat.join().ok().flatten(),
            ifconfig: ifconfig.join().ok().flatten(),
            service_order: services.join().ok().flatten(),
        }
    });
    let mut tick = assemble(state, out, now, native::total_ram_bytes(), &native::disk_io);
    if let Some(v) = native::thread_count() {
        tick.cpu_extras.insert("threadCount".into(), json_num(v));
    }
    if let Some(v) = native::sysctl_i64(c"kern.num_files") {
        tick.cpu_extras.insert("handleCount".into(), json_num(v));
    }
    if let Some(rows) = &tick.rows {
        let procs: Vec<apps::AppProc> = rows
            .iter()
            .map(|r| apps::AppProc {
                pid: r.ps.pid,
                ppid: r.ps.ppid,
                exe_path: executable_path(r.ps.exe_path.as_deref(), native::pid_path(r.ps.pid).as_deref()),
            })
            .collect();
        tick.apps = Some(apps::native::collect(&procs));
    }
    tick
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps_cpu_time_parses_every_form_and_garbage_is_zero() {
        assert_eq!(parse_ps_cpu_time("0:01.50"), 1500.0);
        assert_eq!(parse_ps_cpu_time("12:34"), 754_000.0);
        assert_eq!(parse_ps_cpu_time("01:02:03"), 3_723_000.0);
        assert_eq!(parse_ps_cpu_time("2-01:00:00"), 176_400_000.0);
        assert_eq!(parse_ps_cpu_time("  3:00.01 "), 180_010.0);
        for bad in ["", "abc", "1", "1:2:3:4", "x-1:00", "1:.5"] {
            assert_eq!(parse_ps_cpu_time(bad), 0.0, "{bad}");
        }
    }

    #[test]
    fn ps_tick_keeps_spaces_in_comm_and_names_by_file() {
        let text = "    1     0 13-23:58:01  45:12.34  12345 /sbin/launchd\n\
                    \x20 812     1    02:00    0:01.00  20480 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome\n\
                    \x20 900   812    00:05    0:00.10   1024 npm exec @playwright/mcp\n\
                    garbage line\n\
                    \x20   0     0    00:01    0:00.00      0 kernel_task\n";
        let rows = parse_ps_tick(text, 1_000_000_000);
        assert_eq!(rows.len(), 3, "pid 0 and garbage dropped");
        assert_eq!(rows[1].name, "Google Chrome");
        assert_eq!(rows[1].exe_path.as_deref(), Some("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"));
        assert_eq!(rows[1].ram_mb, 20.0);
        assert_eq!(rows[1].cpu_ms, 1000.0);
        assert_eq!(rows[1].started_at, 1_000_000_000 - 120_000);
        assert_eq!(rows[2].name, "mcp", "a retitled process is named by its title's last segment");
        assert_eq!(rows[2].exe_path, None);
        assert_eq!(rows[0].ppid, 0);
    }

    #[test]
    fn started_at_jitter_is_pinned_and_a_recycled_pid_is_not() {
        let mut memo = HashMap::new();
        let row = |pid, started_at| PsRow { pid, ppid: 1, name: "x".into(), exe_path: None, cpu_ms: 0.0, ram_mb: 0.0, started_at };
        let mut a = vec![row(5, 10_000), row(6, 20_000)];
        stabilize_started_at(&mut a, &mut memo);
        let mut b = vec![row(5, 11_000), row(6, 90_000)];
        stabilize_started_at(&mut b, &mut memo);
        assert_eq!((b[0].started_at, b[1].started_at), (10_000, 90_000));
        stabilize_started_at(&mut [], &mut memo);
        assert!(memo.is_empty(), "gone pids are forgotten");
    }

    #[test]
    fn args_and_executable_path_follow_the_reference() {
        let args = parse_ps_args("  12 /usr/bin/foo --bar baz\n 13 \nx 1\n");
        assert_eq!(args.get(&12).map(String::as_str), Some("/usr/bin/foo --bar baz"));
        assert_eq!(args.len(), 1);
        assert_eq!(executable_path(Some("/A/B"), None).as_deref(), Some("/A/B"));
        assert_eq!(executable_path(Some("/Apps/X.app/X"), Some("/private/var/folders/clone/X")).as_deref(), Some("/Apps/X.app/X"));
        assert_eq!(executable_path(Some("/Browser.app/Browser"), Some("/usr/local/bin/node")).as_deref(), Some("/usr/local/bin/node"));
        assert_eq!(executable_path(None, Some("/k")).as_deref(), Some("/k"));
    }

    #[test]
    fn nettop_csv_finds_the_pid_cell_sums_repeats_and_skips_timestamps() {
        let text = ",bytes_in,bytes_out,\n\
                    14:33:05.976,launchd.1,100,200,\n\
                    com.apple.WebKit.Networking.431,5,6,\n\
                    com.apple.WebKit.Networking.431,10,20,\n\
                    12:00:00.5,7,8,\n\
                    onlyone.9,3,\n";
        let m = parse_nettop_csv(text);
        assert_eq!(m.get(&1), Some(&(100.0, 200.0)));
        assert_eq!(m.get(&431), Some(&(15.0, 26.0)));
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn rusage_reads_the_last_two_counters() {
        let mut b = vec![0u8; RUSAGE_INFO_V2_BYTES];
        b[144..152].copy_from_slice(&(32u64 << 20).to_le_bytes());
        b[152..160].copy_from_slice(&7u64.to_le_bytes());
        assert_eq!(parse_rusage_disk_io(&b), Some((33_554_432.0, 7.0)));
        assert_eq!(parse_rusage_disk_io(&b[..100]), None);
    }

    const ACCEL: &str = r#"<plist version="1.0"><array><dict>
        <key>IOClass</key><string>AGXAcceleratorG13X</string>
        <key>CFBundleIdentifier</key><string>com.apple.AGXG13X</string>
        <key>model</key><string>Apple M1 Max</string>
        <key>PerformanceStatistics</key><dict>
          <key>Device Utilization %</key><integer>21</integer>
          <key>In use system memory</key><integer>1073741824</integer>
        </dict>
        <key>IORegistryEntryChildren</key><array>
          <dict><key>IOUserClientCreator</key><string>pid 164, WindowServer</string>
            <key>IORegistryEntryID</key><integer>4294968000</integer>
            <key>AppUsage</key><array>
              <dict><key>accumulatedGPUTime</key><integer>TIME_A</integer></dict>
              <dict><key>accumulatedGPUTime</key><integer>1000000</integer></dict>
            </array></dict>
          <dict><key>IOUserClientCreator</key><string>pid 900, Safari</string>
            <key>IORegistryEntryID</key><integer>NEWID</integer>
            <key>AppUsage</key><array><dict><key>accumulatedGPUTime</key><integer>999999999999</integer></dict></array></dict>
          <dict><key>IOUserClientCreator</key><string>no pid</string><key>IORegistryEntryID</key><integer>1</integer></dict>
        </array>
      </dict></array></plist>"#;

    fn accel(time_a: u64, new_id: u64) -> Vec<Accelerator> {
        let xml = ACCEL.replace("TIME_A", &time_a.to_string()).replace("NEWID", &new_id.to_string());
        parse_accelerators(crate::darwin_plist::parse_plist_xml(&xml).as_ref())
    }

    #[test]
    fn gpu_clients_are_measured_against_their_own_previous_read() {
        let first = accel(0, 5);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].id, "agxg13x-0");
        assert_eq!(first[0].name, "Apple M1 Max");
        assert_eq!(first[0].clients.len(), 2, "a child with no creator pid is no client");
        assert!(compute_gpu_usage(None, &first, 10.0).is_empty(), "the first read has no interval");
        let prev = to_client_state(&first, 10.0);
        // WindowServer: +500 ms of GPU over 2 s = 25%; Safari's client is new this read, so it adds nothing.
        let second = accel(500_000_000, 6);
        let per = compute_gpu_usage(Some(&prev), &second, 12.0);
        assert_eq!(per.get(&164), Some(&25.0));
        assert_eq!(per.get(&900), None);
        let m = to_gpu_metrics(&second[0], 32.0 * 1024.0 * MB).unwrap();
        assert_eq!(m, json!({"id": "agxg13x-0", "name": "Apple M1 Max", "utilPercent": 21, "vramUsedMB": 0, "vramTotalMB": 0, "sharedUsedMB": 1024, "sharedTotalMB": 32768}));
    }

    const BLOCK: &str = r#"<plist version="1.0"><array>
      <dict><key>IOObjectClass</key><string>IOEmbeddedNVMeBlockDevice</string>
        <key>Protocol Characteristics</key><dict><key>Physical Interconnect</key><string>Apple Fabric</string></dict>
        <key>IORegistryEntryChildren</key><array><dict>
          <key>Statistics</key><dict><key>Bytes (Read)</key><integer>1000</integer><key>Bytes (Write)</key><integer>2048</integer>
            <key>Operations (Read)</key><integer>10</integer><key>Operations (Write)</key><integer>4</integer>
            <key>Total Time (Read)</key><integer>5000000</integer><key>Total Time (Write)</key><integer>3000000</integer></dict>
          <key>IORegistryEntryChildren</key><array><dict><key>Whole</key><true/><key>BSD Name</key><string>disk10</string></dict></array>
        </dict></array></dict>
      <dict><key>Protocol Characteristics</key><dict><key>Physical Interconnect</key><string>USB</string></dict>
        <key>IORegistryEntryChildren</key><array><dict>
          <key>Statistics</key><dict><key>Bytes (Read)</key><integer>1</integer></dict>
          <key>IORegistryEntryChildren</key><array><dict><key>Whole</key><true/><key>BSD Name</key><string>disk2</string></dict></array>
        </dict></array></dict>
      <dict><key>Protocol Characteristics</key><dict><key>Physical Interconnect</key><string>Virtual Interface</string></dict>
        <key>IORegistryEntryChildren</key><array><dict>
          <key>Statistics</key><dict><key>Bytes (Read)</key><integer>99</integer></dict>
          <key>IORegistryEntryChildren</key><array><dict><key>Whole</key><true/><key>BSD Name</key><string>disk5</string></dict></array>
        </dict></array></dict>
      <dict><key>IORegistryEntryChildren</key><array><dict><key>Statistics</key><dict/></dict></array></dict>
    </array></plist>"#;

    #[test]
    fn block_devices_skip_disk_images_and_empty_readers_and_sort_by_unit() {
        let root = crate::darwin_plist::parse_plist_xml(BLOCK);
        let devs = parse_block_devices(root.as_ref());
        assert_eq!(devs.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["disk2", "disk10"]);
        assert_eq!(sum_disk_counters(&devs), Some((1001.0, 2048.0)));
        let s = to_disk_sample(&devs[1].stats, 5.0);
        assert_eq!((s.read_sectors * SECTOR_BYTES, s.read_ticks, s.io_ticks), (1000.0, 5.0, 8.0));
        assert_eq!(sum_disk_counters(&[]), None);
    }

    const IFCONFIG: &str = "lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384\n\
\toptions=1203<RXCSUM,TXCSUM>\n\
en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500\n\
\tether aa:bb:cc:dd:ee:ff\n\
\tstatus: active\n\
\ttype: Wi-Fi\n\
\tdownlink rate: 400.00 Mbps / 1.20 Gbps\n\
awdl0: flags=8843<UP,BROADCAST,RUNNING,SIMPLEX,MULTICAST> mtu 1500\n\
\tstatus: active\n\
\ttype: Wi-Fi\n\
en7: flags=8863<UP,BROADCAST,RUNNING> mtu 1500\n\
\tstatus: inactive\n\
\ttype: Ethernet\n\
\tlink rate: 1.00 Gbps\n\
utun4: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1280\n\
\txflags=10004<NOAUTONX,IS_VPN>\n\
bridge100: flags=8863<UP,BROADCAST,RUNNING> mtu 1500\n\
\tdesc: com.apple.NetworkSharing\n";

    const NETSTAT: &str = "Name       Mtu   Network       Address            Ipkts Ierrs     Ibytes    Opkts Oerrs     Obytes  Coll\n\
lo0        16384 <Link#1>                         100     0      5000      100     0      5000     0\n\
en0        1500  <Link#11>   aa:bb:cc:dd:ee:ff   900     0    123456      800     0     65432     0\n\
en0        1500  192.168.1     192.168.1.5        900     -    123456      800     -     65432     -\n\
utun4*     1280  <Link#20>                          10     0      1000       20     0      2000     0\n\
bridge100  1500  <Link#21>   11:22:33:44:55:66     1     0        10        1     0        20     0\n";

    #[test]
    fn interfaces_follow_system_settings_order_then_vpns_and_bridges() {
        let ifaces = parse_ifconfig(IFCONFIG);
        assert_eq!(ifaces["en0"].link_mbps, Some(1200.0));
        assert_eq!(ifaces["en7"].link_mbps, Some(1000.0));
        assert_eq!(ifaces["utun4"].xflags, vec!["NOAUTONX", "IS_VPN"]);
        let services = parse_service_order(
            "An asterisk (*) denotes that a network service is disabled.\n(1) Ethernet\n(Hardware Port: Ethernet, Device: en7)\n\n(2) Wi-Fi\n(Hardware Port: Wi-Fi, Device: en0)\n(3) VPN\n(Hardware Port: VPN, Device: )\n",
        );
        assert_eq!(services, vec![("en7".to_string(), "Ethernet".to_string()), ("en0".to_string(), "Wi-Fi".to_string())]);
        assert_eq!(list_interfaces(&ifaces, Some(&services)), ["en7", "en0", "bridge100", "utun4"]);
        assert_eq!(list_interfaces(&ifaces, None), ["bridge100", "en0", "utun4"], "no service list: active typed, no companions");
        assert_eq!(nic_state(&ifaces["en7"]), "disconnected");
        assert_eq!(nic_state(&ifaces["utun4"]), "connected");
        let links = parse_netstat_links(NETSTAT);
        assert_eq!(links.iter().find(|l| l.0 == "utun4").map(|l| (l.1, l.2)), Some((1000.0, 2000.0)));
        assert_eq!(links.iter().find(|l| l.0 == "en0").map(|l| (l.1, l.2)), Some((123456.0, 65432.0)));
        assert_eq!(sum_net_counters(&links), Some((124466.0, 67452.0)), "loopback left out");
    }

    #[test]
    fn assemble_builds_rows_rates_and_pages_from_one_set_of_reads() {
        let mut st = DarwinState::default();
        let outputs = |t: u64, nettop: Option<Option<String>>| ToolOutputs {
            ps: Some("  164 1 01:00 0:01.00 1024 /System/WindowServer\n  77 1 01:00 0:00.10 2048 /usr/bin/other\n".into()),
            args: Some(Some(" 164 /System/WindowServer -daemon\n".into())),
            nettop,
            accel: Some(ACCEL.replace("TIME_A", &t.to_string()).replace("NEWID", "5")),
            block: Some(BLOCK.into()),
            netstat: Some(NETSTAT.into()),
            ifconfig: Some(IFCONFIG.into()),
            service_order: Some(Some("(Hardware Port: Wi-Fi, Device: en0)".into())),
            sensors: sensors::Sensors {
                cpu_c: Some(48.2),
                gpu_c: Some(40.0),
                fans: sensors::to_fan_metrics(&[(0, 1200.0, None, None)]),
                drive_c: Some(34.1),
                cpu_power_w: Some(2.5),
                cpu_mhz: Some(1800.0),
                gpu_power_w: Some(0.1),
                gpu_mhz: Some(389.0),
                gpu_max_mhz: Some(1296.0),
            },
            wifi: Some(wifi::WifiStatus {
                interface_name: "en0".into(),
                rssi_dbm: Some(-55),
                transmit_rate_mbps: Some(866.7),
                channel: Some(36),
                band: Some(2),
                ssid: None,
            }),
        };
        let io = |pid: i64| (pid == 164).then_some((10.0, 20.0));
        let t1 = assemble(&mut st, outputs(0, Some(Some("WindowServer.164,5,6,\n".into()))), 100_000, 0.0, &io);
        let rows = t1.rows.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].command.as_deref(), Some("/System/WindowServer -daemon"));
        assert_eq!(rows[0].net, Some((5.0, 6.0)));
        assert_eq!(rows[1].net, Some((0.0, 0.0)), "measured, none");
        assert_eq!((rows[0].disk, rows[1].disk), (Some((10.0, 20.0)), None));
        assert!(t1.any_disk && t1.net_measured && t1.gpu_measured);
        assert_eq!(t1.disks.len(), 2);
        assert_eq!(t1.disks[0]["available"], false, "no interval yet");
        assert_eq!(t1.nics.iter().map(|n| n["id"].as_str().unwrap()).collect::<Vec<_>>(), ["en0", "bridge100", "utun4"]);
        assert_eq!(t1.gpus.len(), 1);
        assert_eq!(t1.disks[1]["id"], json!("disk10"));
        assert_eq!(t1.disks[1]["tempC"], json!(34.1), "the one embedded NVMe drive gets the NAND temperature");
        assert_eq!(t1.disks[0].get("tempC"), None);
        for (k, v) in [("clockMHz", json!(389)), ("clockMaxMHz", json!(1296)), ("powerW", json!(0.1)), ("tempC", json!(40))] {
            assert_eq!(t1.gpus[0][k], v, "{k}");
        }
        assert_eq!(Value::Object(t1.cpu_extras.clone()), json!({"tempC": 48.2, "powerW": 2.5, "currentMHz": 1800}));
        assert_eq!(t1.fans.len(), 1);
        assert_eq!((t1.nics[0]["id"].clone(), t1.nics[0]["linkMbps"].clone()), (json!("en0"), json!(867)), "radio rate wins");
        assert_eq!((t1.nics[0]["signalPercent"].clone(), t1.nics[0]["frequencyMHz"].clone()), (json!(75), json!(5180)));
        assert_eq!(t1.nics[0].get("ssid"), None, "withheld without Location Services");
        assert_eq!(t1.nics[1].get("signalPercent"), None);
        assert!(t1.warnings.is_empty(), "{:?}", t1.warnings);

        let t2 = assemble(&mut st, outputs(500_000_000, Some(None)), 102_000, 0.0, &io);
        let rows = t2.rows.unwrap();
        assert_eq!(rows[0].gpu_pct, Some(25.0));
        assert_eq!(rows[0].net, None, "a failed nettop sample carries no figures");
        assert_eq!(t2.disks[0]["available"], true);
        assert!(!st.nettop_disabled);
        assemble(&mut st, outputs(0, Some(None)), 104_000, 0.0, &io);
        assemble(&mut st, outputs(0, Some(None)), 106_000, 0.0, &io);
        assert!(st.nettop_disabled, "given up after three failures");
        assert!(!st.args_due(130_000) && st.args_due(136_000), "30 s after the last args read");
    }

    #[test]
    fn failed_tools_become_warnings_never_figures() {
        let mut st = DarwinState::default();
        let t = assemble(&mut st, ToolOutputs { args: Some(None), ..ToolOutputs::default() }, 1, 0.0, &|_| None);
        assert!(t.rows.is_none() && t.disk.is_none() && t.net.is_none());
        assert_eq!(t.warnings.len(), 4, "{:?}", t.warnings);
    }

    #[test]
    fn numeric_locale_order_puts_disk2_before_disk10() {
        let mut v = vec!["disk10", "disk2", "en10", "en1"];
        v.sort_by(|a, b| locale_numeric_cmp(a, b));
        assert_eq!(v, ["disk2", "disk10", "en1", "en10"]);
    }

    /// One real tick on the Mac the tests run on: every tool, the kernel reads and the sensors.
    #[cfg(target_os = "macos")]
    #[test]
    fn collects_a_real_tick_on_this_mac() {
        let mut st = DarwinState::default();
        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let t1 = collect(&mut st, now());
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let t2 = collect(&mut st, now());
        assert!(t1.warnings.is_empty() && t2.warnings.is_empty(), "{:?} {:?}", t1.warnings, t2.warnings);
        let rows = t2.rows.expect("ps");
        assert!(rows.len() > 20, "{}", rows.len());
        let me = rows.iter().find(|r| r.ps.pid == std::process::id() as i64).expect("this test's own process");
        assert!(me.disk.is_some(), "proc_pid_rusage answers for our own process");
        assert!(!t2.disks.is_empty() && !t2.nics.is_empty(), "{:?} {:?}", t2.disks, t2.nics);
        assert!(t2.disks.iter().any(|d| d["available"] == true));
        assert!(t2.cpu_extras.contains_key("threadCount") && t2.cpu_extras.contains_key("handleCount"));
        assert!(t2.disk.is_some() && t2.net.is_some());
        eprintln!("gpus: {:?}\nfans: {:?}\ncpu: {:?}\ndisks: {:?}", t2.gpus, t2.fans, t2.cpu_extras, t2.disks);
    }
}
