//! The full tier of the resources stream (`?processes=1`): the process table with its per-process rates, the app
//! grouping, the guard's `protected` flag, whole-machine disk and network rates, and on Linux per-drive/per-NIC
//! device metrics, GPU device/process metrics (DRM fdinfo + NVIDIA `nvidia-smi`), hwmon fans, CPU live extras, and
//! desktop Apps.
//!
//! Every rule here matches the reference (`system-metrics-tick.ts`, `process-collector-linux.ts`,
//! `process-collector-windows.ts`, `device-collector-linux.ts`, `apps-linux.ts`, `process-rows-builder.ts`,
//! `process-grouping.ts`, `process-cpu-delta.ts`, `process-io-delta.ts`, `rate-delta.ts`).
#[path = "metrics_full_win.rs"]
pub(crate) mod win_collect;
#[path = "metrics_full_darwin.rs"]
#[cfg(any(target_os = "macos", test))]
pub(crate) mod darwin_collect;
#[path = "metrics_full_linux.rs"]
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) mod linux_collect;

use crate::basic::appearance::js_trim;
use crate::basic::system_procs::{allowed_for_platform, descendants, protected_pids, redact_secrets, Maps, Row};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
#[cfg(any(not(windows), test))]
use std::fs;

pub(crate) const INTERVAL_MS: u64 = 2000;
const COMMAND_MAX_UNITS: usize = 160;
const MAX_PLAUSIBLE_BPS: f64 = 100.0 * 1024.0 * 1024.0 * 1024.0;
const POSIX_SIGNALS: [&str; 8] = ["TERM", "KILL", "STOP", "CONT", "HUP", "INT", "USR1", "USR2"];
const WIN32_SIGNALS: [&str; 2] = ["TERM", "KILL"];
#[cfg_attr(windows, allow(dead_code))]
const UNIT_SUFFIXES: [&str; 5] = [".service", ".scope", ".socket", ".mount", ".swap"];

pub(crate) fn current_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

pub(crate) fn supported_signals(platform: &str) -> &'static [&'static str] {
    if platform == "win32" {
        &WIN32_SIGNALS
    } else {
        &POSIX_SIGNALS
    }
}

/// The last full snapshot any stream produced, which `GET /api/system/resources?processes=1` answers.
static LATEST: Mutex<Option<Value>> = Mutex::new(None);

pub(crate) fn latest() -> Value {
    LATEST.lock().unwrap().clone().unwrap_or(Value::Null)
}

// ---- JavaScript's numbers

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}
fn round1(n: f64) -> f64 {
    js_round(n * 10.0) / 10.0
}
/// A whole number prints as an integer, like `JSON.stringify`.
fn num(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 9.0e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}
fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

// ---- the process table, from /proc

pub(crate) struct Raw {
    pid: i64,
    ppid: i64,
    name: String,
    command: Option<String>,
    cpu_ms: f64,
    ram_mb: f64,
    swap_mb: Option<f64>,
    unit_key: Option<String>,
    create_time_100ns: u64,
    started_at: i64,
    disk_read: Option<f64>,
    disk_write: Option<f64>,
    gpu_pct: Option<f64>,
    gpu_mem_mb: Option<f64>,
    /// Cumulative per-process network bytes: only macOS has an unprivileged source (`nettop`).
    net_in: Option<f64>,
    net_out: Option<f64>,
}

#[cfg(any(not(windows), test))]
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn read(path: &str) -> Option<String> {
    fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// JS `parseInt(x, 10)`: the digits at the front, or `None` for NaN.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn parse_int(text: &str) -> Option<i64> {
    let t = js_trim(text);
    let (negative, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let n: i64 = digits.parse().ok()?;
    Some(if negative { -n } else { n })
}

#[cfg(not(any(windows, target_os = "macos")))]
struct Stat {
    comm: String,
    ppid: i64,
    utime: f64,
    stime: f64,
    start_ticks: f64,
    rss_pages: f64,
}

/// `/proc/<pid>/stat`, split on the LAST `)`: a name may hold spaces and parentheses.
#[cfg(not(any(windows, target_os = "macos")))]
fn stat_of(pid: i64) -> Option<Stat> {
    let text = read(&format!("/proc/{pid}/stat"))?;
    let (open, close) = (text.find('(')?, text.rfind(')')?);
    if close < open {
        return None;
    }
    let f: Vec<&str> = text[close + 1..].split_whitespace().collect();
    let num = |i: usize| f.get(i).and_then(|v| parse_int(v)).unwrap_or(0) as f64;
    Some(Stat { comm: text[open + 1..close].to_string(), ppid: parse_int(f.get(1).copied().unwrap_or(""))?, utime: num(11), stime: num(12), start_ticks: num(19), rss_pages: num(21) })
}

/// `read_bytes` / `write_bytes` from `/proc/<pid>/io`: `None` when neither is there (another user's process refuses).
#[cfg(not(any(windows, target_os = "macos")))]
fn io_of(pid: i64) -> Option<(f64, f64)> {
    let text = read(&format!("/proc/{pid}/io"))?;
    let (mut r, mut w): (Option<f64>, Option<f64>) = (None, None);
    for line in text.split('\n') {
        let line = js_trim(line);
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim_start();
        if key != "read_bytes" && key != "write_bytes" || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(n) = value.parse::<f64>() else { continue };
        if key == "read_bytes" {
            r = Some(n);
        } else {
            w = Some(n);
        }
    }
    if r.is_none() && w.is_none() {
        None
    } else {
        Some((r.unwrap_or(0.0), w.unwrap_or(0.0)))
    }
}

/// `VmSwap` in MB: a kernel thread has no such line, which is 0 swapped, not unknown; an unreadable process is `None`.
#[cfg(not(any(windows, target_os = "macos")))]
fn swap_of(pid: i64) -> Option<f64> {
    let status = read(&format!("/proc/{pid}/status"))?;
    let kb = status
        .lines()
        .find_map(|l| l.strip_prefix("VmSwap:"))
        .and_then(|rest| {
            let rest = rest.trim_start();
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            (!digits.is_empty() && rest[digits.len()..].trim_start().starts_with("kB")).then(|| digits.parse::<f64>().ok()).flatten()
        })
        .unwrap_or(0.0);
    Some(kb / 1024.0)
}

// ---- which Services row owns a pid (`app-cgroup-linux.ts`)

#[cfg_attr(windows, allow(dead_code))]
fn systemd_hierarchy(cgroup: &str) -> Option<String> {
    for line in cgroup.split('\n') {
        let Some(first) = line.find(':') else { continue };
        let Some(second) = line[first + 1..].find(':').map(|i| i + first + 1) else { continue };
        let controllers = &line[first + 1..second];
        if controllers.is_empty() || controllers == "name=systemd" {
            let path = js_trim(&line[second + 1..]);
            return (!path.is_empty()).then(|| path.to_string());
        }
    }
    None
}

#[cfg_attr(windows, allow(dead_code))]
fn unit_from_cgroup(cgroup: &str) -> Option<String> {
    let path = systemd_hierarchy(cgroup)?;
    path.split('/').filter(|s| !s.is_empty()).rev().find(|s| UNIT_SUFFIXES.iter().any(|suffix| s.ends_with(suffix))).map(str::to_string)
}

/// `<scope>:<unit>`, or `None` for a pid in no unit or in another user's manager.
#[cfg_attr(windows, allow(dead_code))]
fn service_key(cgroup: &str, self_uid: u64) -> Option<String> {
    let unit = unit_from_cgroup(cgroup)?;
    let path = systemd_hierarchy(cgroup).unwrap_or_default();
    let Some(at) = path.find("/user@") else { return Some(format!("system:{unit}")) };
    let rest = &path[at + "/user@".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || !rest[digits.len()..].starts_with(".service/") {
        return Some(format!("system:{unit}"));
    }
    (digits.parse::<u64>().ok() == Some(self_uid)).then(|| format!("user:{unit}"))
}

/// The whole table, or `None` when `/proc` cannot be read.
#[cfg(not(any(windows, target_os = "macos")))]
fn read_table() -> Option<Vec<Raw>> {
    let names: Vec<String> = fs::read_dir("/proc").ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let uptime: f64 = read("/proc/uptime")?.split_whitespace().next()?.parse().ok()?;
    let boot_ms = read("/proc/stat")
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("btime").and_then(|r| r.trim().parse::<f64>().ok())))
        .map(|s| s * 1000.0)
        .unwrap_or_else(|| now_ms() as f64 - uptime * 1000.0);
    let uid = crate::platform::current_uid().unwrap_or(0) as u64;
    let mut out = Vec::new();
    for name in names {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<i64>() else { continue };
        if pid <= 0 {
            continue;
        }
        let Some(stat) = stat_of(pid) else { continue };
        let args = read(&format!("/proc/{pid}/cmdline")).map(|c| c.split('\0').filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")).unwrap_or_default();
        let started = boot_ms + stat.start_ticks / 100.0 * 1000.0;
        let io = io_of(pid);
        out.push(Raw {
            pid,
            ppid: if stat.ppid >= 0 { stat.ppid } else { -1 },
            name: stat.comm,
            command: (!args.is_empty()).then_some(args),
            cpu_ms: (stat.utime + stat.stime) / 100.0 * 1000.0,
            ram_mb: stat.rss_pages * 4.0 / 1024.0,
            swap_mb: swap_of(pid),
            unit_key: service_key(&read(&format!("/proc/{pid}/cgroup")).unwrap_or_default(), uid),
            create_time_100ns: 0,
            started_at: if started.is_finite() && started > 0.0 { js_round(started) as i64 } else { 0 },
            disk_read: io.map(|i| i.0),
            disk_write: io.map(|i| i.1),
            gpu_pct: None,
            gpu_mem_mb: None,
            net_in: None,
            net_out: None,
        });
    }
    (!out.is_empty()).then_some(out)
}

// ---- per-process GPU, from DRM fdinfo (`gpu-fdinfo-linux.ts`)

/// How far apart the full `/proc` rescans are; in between only the pids already known to hold a DRM fd are re-read.
#[cfg(not(any(windows, target_os = "macos")))]
const DRM_RESCAN_MS: i64 = 10_000;

#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
struct DrmClient {
    pdev: String,
    client_id: String,
    pid: i64,
    engines: Vec<(String, f64)>,
    vram_bytes: f64,
    shared_bytes: f64,
}

/// "74920 KiB" (i915) or a bare byte count (amdgpu).
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn memory_value(value: &str) -> f64 {
    let mut parts = value.split_whitespace();
    let Some(n) = parts.next().and_then(|n| n.parse::<f64>().ok()).filter(|n| n.is_finite()) else { return 0.0 };
    match parts.next() {
        Some("KiB") => n * 1024.0,
        Some("MiB") => n * 1024.0 * 1024.0,
        Some("GiB") => n * 1024.0 * 1024.0 * 1024.0,
        _ => n,
    }
}

/// One fdinfo file: `None` when it is not a DRM fd, which is nearly all of them.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn parse_drm_fdinfo(text: &str, pid: i64) -> Option<DrmClient> {
    let (mut pdev, mut client_id) = (String::new(), String::new());
    let (mut vram, mut shared) = (0.0, 0.0);
    let mut engines: Vec<(String, f64)> = Vec::new();
    for line in text.split('\n') {
        if !line.starts_with("drm-") {
            continue;
        }
        let Some(sep) = line.find(':') else { continue };
        let (key, value) = (&line[..sep], js_trim(&line[sep + 1..]));
        if key == "drm-pdev" {
            pdev = value.to_string();
        } else if key == "drm-client-id" {
            client_id = value.to_string();
        } else if let Some(engine) = key.strip_prefix("drm-engine-") {
            if let Some(ns) = value.split_whitespace().next().and_then(|n| n.parse::<f64>().ok()).filter(|n| n.is_finite()) {
                match engines.iter_mut().find(|(e, _)| e == engine) {
                    Some(slot) => slot.1 = ns,
                    None => engines.push((engine.to_string(), ns)),
                }
            }
        } else if let Some(region) = key.strip_prefix("drm-total-") {
            let bytes = memory_value(value);
            if region.starts_with("vram") {
                vram += bytes;
            } else if region.starts_with("system") || region.starts_with("gtt") {
                shared += bytes;
            }
        }
    }
    (!pdev.is_empty() && !client_id.is_empty()).then_some(DrmClient { pdev, client_id, pid, engines, vram_bytes: vram, shared_bytes: shared })
}

/// Every distinct DRM client, by (pdev, client id); the lowest pid holding one is its owner.
#[cfg(not(any(windows, target_os = "macos")))]
fn collect_drm_clients(only: Option<&[i64]>) -> Vec<DrmClient> {
    let candidates: Vec<i64> = match only {
        Some(pids) => pids.to_vec(),
        None => fs::read_dir("/proc").map(|d| d.flatten().filter_map(|e| e.file_name().to_string_lossy().parse::<i64>().ok()).collect()).unwrap_or_default(),
    };
    let mut order: Vec<String> = Vec::new();
    let mut by_key: HashMap<String, DrmClient> = HashMap::new();
    for pid in candidates.into_iter().filter(|p| *p > 0) {
        let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
        for fd in fds.flatten() {
            let fd = fd.file_name().to_string_lossy().into_owned();
            let Ok(link) = fs::read_link(format!("/proc/{pid}/fd/{fd}")) else { continue };
            if !link.to_string_lossy().starts_with("/dev/dri/") {
                continue;
            }
            let Some(text) = read(&format!("/proc/{pid}/fdinfo/{fd}")).filter(|t| !t.is_empty()) else { continue };
            let Some(client) = parse_drm_fdinfo(&text, pid) else { continue };
            let key = format!("{}/{}", client.pdev, client.client_id);
            match by_key.get(&key) {
                Some(existing) if client.pid >= existing.pid => {}
                Some(_) => {
                    by_key.insert(key, client);
                }
                None => {
                    order.push(key.clone());
                    by_key.insert(key, client);
                }
            }
        }
    }
    order.into_iter().filter_map(|k| by_key.remove(&k)).collect()
}

/// Per-process GPU use: engine busy over the wall interval and the memory each process holds.
#[cfg(not(any(windows, target_os = "macos")))]
#[derive(Default)]
pub(crate) struct Drm {
    /// "<pdev>/<client id>" → engine → cumulative ns, and the clock they were read at.
    state: Option<(f64, HashMap<String, Vec<(String, f64)>>)>,
    known: Vec<i64>,
    last_full: i64,
}

#[cfg(not(any(windows, target_os = "macos")))]
impl Drm {
    /// Whole-device and per-process DRM usage in one `/proc` walk (`gpu-fdinfo-linux.ts:computeDrmUsage`).
    /// A client absent from the previous read adds no busy time, or a window opened a moment ago would read
    /// as thousands of percent.
    fn usage(&mut self, now: i64) -> linux_collect::DrmUsage {
        let full = self.known.is_empty() || now - self.last_full >= DRM_RESCAN_MS;
        let clients = collect_drm_clients(if full { None } else { Some(&self.known) });
        if full {
            self.last_full = now;
            let mut known: Vec<i64> = Vec::new();
            for c in &clients {
                if !known.contains(&c.pid) {
                    known.push(c.pid);
                }
            }
            self.known = known;
        }
        let at_sec = now as f64 / 1000.0;
        let dt_ns = self.state.as_ref().map_or(0.0, |(at, _)| (at_sec - at) * 1e9);
        const MB: f64 = 1024.0 * 1024.0;
        let mut per_device: HashMap<String, HashMap<String, f64>> = HashMap::new();
        let mut per_process: HashMap<i64, linux_collect::DrmProcRow> = HashMap::new();
        let mut shared_by_device: HashMap<String, f64> = HashMap::new();
        for c in &clients {
            let row = per_process.entry(c.pid).or_default();
            row.vram_mb += c.vram_bytes / MB;
            row.shared_mb += c.shared_bytes / MB;
            *shared_by_device.entry(c.pdev.clone()).or_insert(0.0) += c.shared_bytes / MB;
            if dt_ns > 0.0 {
                if let Some(before) = self
                    .state
                    .as_ref()
                    .and_then(|(_, m)| m.get(&format!("{}/{}", c.pdev, c.client_id)))
                {
                    let engines = per_device.entry(c.pdev.clone()).or_default();
                    for (engine, ns) in &c.engines {
                        let delta = ns - before.iter().find(|(e, _)| e == engine).map_or(0.0, |(_, v)| *v);
                        if delta > 0.0 {
                            let pct = (delta / dt_ns * 100.0).min(100.0);
                            *engines.entry(engine.clone()).or_insert(0.0) += pct;
                            row.gpu_pct += pct;
                        }
                    }
                }
            }
            row.gpu_pct = row.gpu_pct.min(100.0);
        }
        for engines in per_device.values_mut() {
            for pct in engines.values_mut() {
                *pct = round1(*pct).min(100.0);
            }
        }
        for row in per_process.values_mut() {
            row.gpu_pct = round1(row.gpu_pct);
            row.vram_mb = round1(row.vram_mb);
            row.shared_mb = round1(row.shared_mb);
        }
        for mb in shared_by_device.values_mut() {
            *mb = round1(*mb);
        }
        self.state = Some((
            at_sec,
            clients
                .iter()
                .map(|c| (format!("{}/{}", c.pdev, c.client_id), c.engines.clone()))
                .collect(),
        ));
        linux_collect::DrmUsage {
            per_device,
            per_process,
            shared_by_device,
        }
    }
}

// ---- rows

struct Proc {
    pid: i64,
    ppid: i64,
    name: String,
    command: String,
    cpu: f64,
    ram_mb: f64,
    swap_mb: Option<f64>,
    unit_key: Option<String>,
    started_at: i64,
    ppm: bool,
    protected: bool,
    disk_read_bps: Option<f64>,
    disk_write_bps: Option<f64>,
    gpu_pct: Option<f64>,
    gpu_mem_mb: Option<f64>,
    net_in_bps: Option<f64>,
    net_out_bps: Option<f64>,
}

/// Redact first, truncate second: secrets live at the front of argv. The limit counts UTF-16 units, as `String.length`
/// does; a cut through a surrogate pair drops the half (JSON cannot carry a lone one here).
fn sanitize(command: Option<&str>, fallback: &str) -> String {
    let Some(command) = command else { return fallback.to_string() };
    let redacted = redact_secrets(command);
    let mut units = 0;
    let mut out = String::new();
    for ch in redacted.chars() {
        units += ch.len_utf16();
        if units > COMMAND_MAX_UNITS {
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg_attr(windows, allow(dead_code))]
#[derive(Default)]
pub(crate) struct Counter {
    in_bytes: f64,
    out_bytes: f64,
    at_sec: f64,
}

/// What a stream keeps from one tick to the next.
#[derive(Default)]
pub(crate) struct State {
    cpu: Option<(i64, HashMap<String, f64>)>,
    io: Option<(i64, HashMap<String, [Option<f64>; 4]>)>,
    #[cfg(not(windows))]
    disk: Option<Counter>,
    #[cfg(not(windows))]
    net: Option<Counter>,
    /// disk, gpu, net, swap: advertised once measured and never withdrawn.
    columns: [bool; 4],
    #[cfg(not(any(windows, target_os = "macos")))]
    drm: Drm,
    #[cfg(target_os = "macos")]
    darwin: darwin_collect::DarwinState,
    #[cfg(target_os = "linux")]
    linux_devices: linux_collect::LinuxDeviceState,
    #[cfg(target_os = "linux")]
    linux_apps: linux_collect::LinuxAppCollector,
    #[cfg(windows)]
    win_cmds: win_collect::WinCmdCache,
    #[cfg(windows)]
    win_gpu: win_collect::GpuUsageState,
    #[cfg(windows)]
    win_pdh: Option<win_collect::WinPdhState>,
    #[cfg(windows)]
    win_pdh_init: bool,
}

fn bps(before: Option<f64>, current: Option<f64>, wall_sec: f64) -> Option<f64> {
    let current = current.filter(|c| c.is_finite())?;
    let Some(before) = before.filter(|_| wall_sec > 0.0) else { return Some(0.0) };
    let delta = current - before;
    if !delta.is_finite() || delta <= 0.0 {
        return Some(0.0);
    }
    let rate = js_round(delta / wall_sec);
    Some(if rate > MAX_PLAUSIBLE_BPS { 0.0 } else { rate })
}

struct Built {
    processes: Vec<Proc>,
    warnings: Vec<String>,
    roots: HashSet<i64>,
}

fn build_rows(rows: Vec<Raw>, now: i64, cores: usize, state: &mut State) -> Built {
    let mut warnings = Vec::new();
    // A pid is in a real table once; the first row wins, so a forged duplicate cannot replace what the guard trusts.
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    for row in rows {
        if !seen.insert(row.pid) {
            warnings.push(format!("Duplicate row for PID {} ignored (name \"{}\")", row.pid, row.name));
            continue;
        }
        kept.push(row);
    }
    let maps = Maps::of(kept.iter().map(|r| Row { pid: r.pid, ppid: r.ppid, name: r.name.clone(), command: r.command.clone(), create_time_100ns: r.create_time_100ns, started_at: r.started_at }).collect());
    let guard = protected_pids(&maps);
    // The kill guard also protects a boundary parent (`systemd --user` under a unit), but that is no PPM root: every
    // process of the session hangs below it, so rooting the ownership walk there flags all of them `ppm`.
    let me = i64::from(std::process::id());
    let roots = ownership_roots(&guard.roots, me, |pid| maps.by_pid.get(&pid).map(|r| r.name.as_str()), current_platform());
    let mut ppm: HashSet<i64> = HashSet::new();
    for root in &roots {
        if maps.by_pid.contains_key(root) {
            ppm.insert(*root);
            ppm.extend(descendants(*root, &maps));
        }
    }
    ppm.extend(roots.iter().filter(|p| maps.by_pid.contains_key(p)));
    // Owned outright, with no walk below them: the edge, the share host, the tunnels (`extraPids`).
    ppm.extend(guard.pids.iter().filter(|p| !guard.roots.contains(p) && maps.by_pid.contains_key(p)));

    let key = |r: &Raw| format!("{}:{}", r.pid, r.started_at);
    let wall_ms = state.cpu.as_ref().map_or(0, |(at, _)| now - at);
    let usable_cpu = state.cpu.is_some() && wall_ms > 0;
    let cores = cores.max(1) as f64;
    let wall_sec = state.io.as_ref().map_or(0.0, |(at, _)| (now - at) as f64 / 1000.0);
    let usable_io = state.io.is_some() && wall_sec > 0.0;

    let mut next_cpu = HashMap::new();
    let mut next_io = HashMap::new();
    let mut processes = Vec::with_capacity(kept.len());
    for r in &kept {
        let k = key(r);
        let mut cpu = 0.0;
        if usable_cpu {
            if let Some(before) = state.cpu.as_ref().and_then(|(_, m)| m.get(&k)) {
                let delta = r.cpu_ms - before;
                if delta >= 0.0 {
                    cpu = round1((delta / (wall_ms as f64 * cores) * 100.0).min(100.0));
                }
            }
        }
        next_cpu.insert(k.clone(), r.cpu_ms);
        let before = if usable_io { state.io.as_ref().and_then(|(_, m)| m.get(&k)).copied() } else { None };
        next_io.insert(k, [r.disk_read, r.disk_write, r.net_in, r.net_out]);
        processes.push(Proc {
            pid: r.pid,
            ppid: r.ppid,
            name: r.name.clone(),
            command: sanitize(r.command.as_deref(), &r.name),
            cpu,
            ram_mb: round1(r.ram_mb),
            swap_mb: r.swap_mb.map(round1),
            unit_key: r.unit_key.clone(),
            started_at: r.started_at,
            ppm: ppm.contains(&r.pid),
            protected: allowed_for_platform(r.pid, &r.name, false, &maps, current_platform(), &guard.pids).is_err(),
            disk_read_bps: bps(before.and_then(|b| b[0]), r.disk_read, wall_sec),
            disk_write_bps: bps(before.and_then(|b| b[1]), r.disk_write, wall_sec),
            net_in_bps: bps(before.and_then(|b| b[2]), r.net_in, wall_sec),
            net_out_bps: bps(before.and_then(|b| b[3]), r.net_out, wall_sec),
            gpu_pct: r.gpu_pct,
            gpu_mem_mb: r.gpu_mem_mb,
        });
    }
    state.cpu = Some((now, next_cpu));
    state.io = Some((now, next_io));
    Built { processes, warnings, roots }
}

/// PPM's roots among the guard's protected pids: this server, and its parent unless the parent is a grouping boundary.
fn ownership_roots<'a>(
    pids: &HashSet<i64>,
    me: i64,
    name_of: impl Fn(i64) -> Option<&'a str>,
    platform: &str,
) -> HashSet<i64> {
    pids.iter()
        .copied()
        .filter(|pid| *pid == me || !name_of(*pid).is_some_and(|name| is_boundary_named(*pid, name, platform)))
        .collect()
}

// ---- grouping

fn is_boundary(p: &Proc, platform: &str) -> bool {
    is_boundary_named(p.pid, &p.name, platform)
}

fn is_boundary_named(pid: i64, name: &str, platform: &str) -> bool {
    let lower = name.to_lowercase();
    if platform == "win32" {
        pid == 0
            || pid == 4
            || matches!(
                lower.as_str(),
                "services" | "svchost" | "explorer" | "wininit" | "winlogon" | "csrss" | "userinit" | "smss"
            )
    } else {
        pid <= 1 || matches!(lower.as_str(), "launchd" | "systemd" | "init")
    }
}

/// Climbs `ppid` until the parent is absent, a boundary, or started after the child; the chain runs from `p` upward.
fn chain<'a>(p: &'a Proc, by_pid: &HashMap<i64, &'a Proc>, platform: &str) -> Vec<&'a Proc> {
    let mut out = vec![p];
    let mut visited = HashSet::from([p.pid]);
    let mut cur = p;
    loop {
        let Some(parent) = by_pid.get(&cur.ppid).copied() else { break };
        if visited.contains(&parent.pid) || is_boundary(parent, platform) {
            break;
        }
        if parent.started_at != 0 && cur.started_at != 0 && parent.started_at > cur.started_at {
            break;
        }
        visited.insert(parent.pid);
        out.push(parent);
        cur = parent;
    }
    out
}

/// Sum over the members that have a value; `None` when none does.
fn sum_optional(procs: &[&Proc], field: impl Fn(&Proc) -> Option<f64>) -> Option<f64> {
    let mut total = 0.0;
    let mut measured = false;
    for p in procs {
        if let Some(v) = field(p).filter(|v| v.is_finite()) {
            total += v;
            measured = true;
        }
    }
    measured.then(|| round1(total))
}

/// ICU's collation puts a lowercase letter before its capital and ignores nothing a process name holds: compared by
/// lowercase first, then lowercase before uppercase. It only breaks ties between groups that agree on CPU and memory.
fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| b.cmp(a))
}

struct Group<'a> {
    key: String,
    label: String,
    root_pid: Option<i64>,
    procs: Vec<&'a Proc>,
}

#[cfg(test)]
fn group(procs: &[Proc], roots: &HashSet<i64>, self_pid: i64) -> Vec<Value> {
    group_for_platform(procs, "linux", roots, self_pid)
}

fn group_for_platform(procs: &[Proc], platform: &str, roots: &HashSet<i64>, self_pid: i64) -> Vec<Value> {
    let by_pid: HashMap<i64, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut order: Vec<String> = Vec::new();
    let mut members: HashMap<String, Group> = HashMap::new();
    for p in procs {
        let (key, label, root_pid) = if p.ppid == -1 {
            (format!("exe:{}", p.name.to_lowercase()), p.name.clone(), None)
        } else {
            let chain = chain(p, &by_pid, platform);
            // The topmost PPM root in the chain wins, so the supervisor, the server and its children form one group.
            let root = chain.iter().rev().find(|c| roots.contains(&c.pid)).copied().unwrap_or(chain[chain.len() - 1]);
            let label = if roots.contains(&root.pid) { format!("PPM (pid {})", root.pid) } else { root.name.clone() };
            (format!("root:{}", root.pid), label, Some(root.pid))
        };
        members.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            Group { key: key.clone(), label, root_pid, procs: Vec::new() }
        });
        members.get_mut(&key).expect("just inserted").procs.push(p);
    }
    let mut groups: Vec<(f64, f64, String, Value)> = Vec::new();
    for key in order {
        let mut g = members.remove(&key).expect("listed");
        if g.root_pid.is_some_and(|r| roots.contains(&r)) && g.procs.iter().any(|p| p.pid == self_pid) {
            g.label = "PPM (this server)".into();
        }
        g.procs.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.ram_mb.total_cmp(&a.ram_mb)).then(a.pid.cmp(&b.pid)));
        let cpu = round1(g.procs.iter().map(|p| p.cpu).sum());
        let ram = round1(g.procs.iter().map(|p| p.ram_mb).sum());
        let mut o = Map::new();
        o.insert("key".into(), json!(g.key));
        o.insert("label".into(), json!(g.label));
        o.insert("rootPid".into(), json!(g.root_pid));
        o.insert("cpu".into(), num(cpu));
        o.insert("ramMB".into(), num(ram));
        o.insert("count".into(), json!(g.procs.len()));
        o.insert("ppm".into(), json!(g.procs.iter().any(|p| p.ppm)));
        o.insert("pids".into(), json!(g.procs.iter().map(|p| p.pid).collect::<Vec<_>>()));
        for (name, value) in [
            ("swapMB", sum_optional(&g.procs, |p| p.swap_mb)),
            ("diskReadBps", sum_optional(&g.procs, |p| p.disk_read_bps)),
            ("diskWriteBps", sum_optional(&g.procs, |p| p.disk_write_bps)),
            // A group's engine busy is still a share of one GPU, so it cannot pass 100.
            ("gpuPct", sum_optional(&g.procs, |p| p.gpu_pct).map(|v| v.min(100.0))),
            ("gpuMemMB", sum_optional(&g.procs, |p| p.gpu_mem_mb)),
            ("netInBps", sum_optional(&g.procs, |p| p.net_in_bps)),
            ("netOutBps", sum_optional(&g.procs, |p| p.net_out_bps)),
        ] {
            if let Some(v) = value {
                o.insert(name.into(), num(v));
            }
        }
        groups.push((cpu, ram, g.label, Value::Object(o)));
    }
    groups.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.total_cmp(&a.1)).then_with(|| locale_compare(&a.2, &b.2)));
    groups.into_iter().map(|g| g.3).collect()
}

fn process_json(p: &Proc) -> Value {
    let mut o = Map::new();
    o.insert("pid".into(), json!(p.pid));
    o.insert("ppid".into(), json!(p.ppid));
    o.insert("name".into(), json!(p.name));
    o.insert("command".into(), json!(p.command));
    o.insert("cpu".into(), num(p.cpu));
    o.insert("ramMB".into(), num(p.ram_mb));
    if let Some(v) = p.swap_mb {
        o.insert("swapMB".into(), num(v));
    }
    if let Some(v) = &p.unit_key {
        o.insert("unitKey".into(), json!(v));
    }
    o.insert("startedAt".into(), json!(p.started_at));
    o.insert("ppm".into(), json!(p.ppm));
    o.insert("protected".into(), json!(p.protected));
    if let Some(v) = p.disk_read_bps {
        o.insert("diskReadBps".into(), num(v));
    }
    if let Some(v) = p.disk_write_bps {
        o.insert("diskWriteBps".into(), num(v));
    }
    if let Some(v) = p.net_in_bps {
        o.insert("netInBps".into(), num(v));
    }
    if let Some(v) = p.net_out_bps {
        o.insert("netOutBps".into(), num(v));
    }
    if let Some(v) = p.gpu_pct {
        o.insert("gpuPct".into(), num(v));
    }
    if let Some(v) = p.gpu_mem_mb {
        o.insert("gpuMemMB".into(), num(v));
    }
    Value::Object(o)
}

// ---- whole-machine disk and network counters (`disk-net-collector-linux.ts`, `rate-delta.ts`)

#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn is_whole_device(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let letters = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase());
    name.strip_prefix("sd").is_some_and(letters)
        || name.strip_prefix("vd").is_some_and(letters)
        || name.strip_prefix("xvd").is_some_and(letters)
        || name.strip_prefix("mmcblk").is_some_and(digits)
        || name.strip_prefix("nvme").and_then(|r| r.split_once('n')).is_some_and(|(c, n)| digits(c) && digits(n))
}

#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn parse_diskstats(text: &str) -> Option<(f64, f64)> {
    let (mut read, mut written, mut matched) = (0.0, 0.0, false);
    for line in text.split('\n') {
        let f: Vec<&str> = js_trim(line).split_whitespace().collect();
        if f.len() < 10 || !is_whole_device(f[2]) {
            continue;
        }
        let (Ok(r), Ok(w)) = (f[5].parse::<f64>(), f[9].parse::<f64>()) else { continue };
        matched = true;
        read += r;
        written += w;
    }
    matched.then_some((read * 512.0, written * 512.0))
}

#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn parse_net_dev(text: &str) -> Option<(f64, f64)> {
    let (mut rx, mut tx, mut matched) = (0.0, 0.0, false);
    for line in text.split('\n') {
        let Some(colon) = line.find(':') else { continue };
        let iface = js_trim(&line[..colon]);
        if iface.is_empty() || iface == "lo" {
            continue;
        }
        let f: Vec<&str> = js_trim(&line[colon + 1..]).split_whitespace().collect();
        if f.len() < 9 {
            continue;
        }
        let (Ok(r), Ok(t)) = (f[0].parse::<f64>(), f[8].parse::<f64>()) else { continue };
        matched = true;
        rx += r;
        tx += t;
    }
    matched.then_some((rx, tx))
}

#[cfg_attr(windows, allow(dead_code))]
fn delta_rate(delta: f64, dt: f64) -> Option<f64> {
    if !delta.is_finite() {
        return None;
    }
    // A 32-bit counter that wrapped: retry with 2^32 and accept only a plausible rate.
    let corrected = if delta < 0.0 { delta + 4_294_967_296.0 } else { delta };
    if corrected < 0.0 {
        return None;
    }
    let rate = js_round(corrected / dt);
    (rate <= MAX_PLAUSIBLE_BPS).then_some(rate)
}

#[cfg_attr(windows, allow(dead_code))]
fn rate(prev: &Option<Counter>, next: &Counter) -> Value {
    let unavailable = json!({"inBps": 0, "outBps": 0, "available": false});
    let Some(prev) = prev else { return unavailable };
    let dt = next.at_sec - prev.at_sec;
    if !dt.is_finite() || dt <= 0.0 {
        return unavailable;
    }
    match (delta_rate(next.in_bytes - prev.in_bytes, dt), delta_rate(next.out_bytes - prev.out_bytes, dt)) {
        (Some(i), Some(o)) => json!({"inBps": num(i), "outBps": num(o), "available": true}),
        _ => unavailable,
    }
}

// ---- one tick

/// Async full-tier tick used by the SSE stream: collects optional NVIDIA subprocess stats without blocking
/// Tokio worker threads, then runs the `/proc` + `/sys` assembly inside `spawn_blocking`.
pub(crate) async fn tick_async(
    snapshot: Value,
    cores: usize,
    mut state: State,
) -> Option<(Value, State)> {
    #[cfg(target_os = "linux")]
    let (nvidia_gpus, nvidia_proc_mem) = {
        let gpu_fut = async {
            linux_collect::shared_nvidia_gpu_collector()
                .lock()
                .await
                .collect()
                .await
        };
        let proc_fut = async {
            linux_collect::shared_nvidia_proc_mem_collector()
                .lock()
                .await
                .collect()
                .await
        };
        tokio::join!(gpu_fut, proc_fut)
    };
    #[cfg(not(target_os = "linux"))]
    let (nvidia_gpus, nvidia_proc_mem): (Vec<Value>, Option<HashMap<i64, f64>>) = (Vec::new(), None);

    tokio::task::spawn_blocking(move || {
        let out = tick_inner(snapshot, cores, &mut state, nvidia_gpus, nvidia_proc_mem);
        (out, state)
    })
    .await
    .ok()
}

/// Synchronous full-tier tick (used by Windows live test).
#[cfg(all(windows, test))]
pub(crate) fn tick(snapshot: Value, cores: usize, state: &mut State) -> Value {
    tick_inner(snapshot, cores, state, Vec::new(), None)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn sum_defined(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    if a.is_none() && b.is_none() {
        None
    } else {
        Some(round1(a.unwrap_or(0.0) + b.unwrap_or(0.0)))
    }
}

/// Assembles one full snapshot on top of the light one (`cpu`, `mem` and the clock), advancing `state` once it is whole.
fn tick_inner(
    mut snapshot: Value,
    cores: usize,
    state: &mut State,
    nvidia_gpus: Vec<Value>,
    nvidia_proc_mem: Option<HashMap<i64, f64>>,
) -> Value {
    let now = now_ms();
    let mut warnings: Vec<String> = Vec::new();
    let self_pid = std::process::id() as i64;
    let mut processes: Vec<Proc> = Vec::new();
    let mut groups: Vec<Value> = Vec::new();
    let mut disk = json!({"inBps": 0, "outBps": 0, "available": false});
    let mut net = disk.clone();
    #[cfg(not(target_os = "linux"))]
    let _ = (&nvidia_gpus, &nvidia_proc_mem);

    #[cfg(windows)]
    {
        if !state.win_pdh_init {
            state.win_pdh_init = true;
            state.win_pdh = win_collect::WinPdhState::open();
        }
        match win_collect::read_windows_full_process_list() {
            None => warnings.push("Process list unavailable: Windows NtQuerySystemInformation failed".into()),
            Some(win_rows) => {
                let commands = win_collect::resolve_cached_commands(
                    &win_rows,
                    now,
                    &mut state.win_cmds,
                    win_collect::read_process_command_line,
                );
                let mut started_at_by_pid: HashMap<i64, i64> = HashMap::with_capacity(win_rows.len());
                for w in &win_rows {
                    started_at_by_pid.entry(w.pid).or_insert(w.started_at);
                }
                let pdh = match state.win_pdh.as_mut() {
                    Some(pdh) => pdh.collect(&started_at_by_pid, &mut state.win_gpu),
                    None => win_collect::WinPdhTick {
                        disk: disk.clone(),
                        net: net.clone(),
                        gpu_present: false,
                        gpu_pct: HashMap::new(),
                        gpu_mem_mb: HashMap::new(),
                        warnings: vec!["Windows performance counters unavailable (PdhOpenQueryW failed)".into()],
                    },
                };
                disk = pdh.disk;
                net = pdh.net;
                warnings.extend(pdh.warnings);

                let rows: Vec<Raw> = win_rows
                    .into_iter()
                    .zip(commands)
                    .map(|(w, command)| Raw {
                        pid: w.pid,
                        ppid: w.ppid,
                        name: w.name,
                        command,
                        cpu_ms: w.cpu_ms,
                        ram_mb: w.ram_mb,
                        swap_mb: None,
                        unit_key: None,
                        create_time_100ns: w.create_time_100ns,
                        started_at: w.started_at,
                        disk_read: Some(w.disk_read),
                        disk_write: Some(w.disk_write),
                        gpu_pct: pdh.gpu_present.then(|| pdh.gpu_pct.get(&w.pid).copied().unwrap_or(0.0)),
                        gpu_mem_mb: pdh.gpu_present.then(|| pdh.gpu_mem_mb.get(&w.pid).copied().unwrap_or(0.0)),
                        net_in: None,
                        net_out: None,
                    })
                    .collect();
                let any_io = rows.iter().any(|r| r.disk_read.is_some());
                let built = build_rows(rows, now, cores, state);
                warnings.extend(built.warnings);
                state.columns[0] |= any_io;
                state.columns[1] |= pdh.gpu_present;
                groups = group_for_platform(&built.processes, "win32", &built.roots, self_pid);
                processes = built.processes;
            }
        }
    }

    #[cfg(target_os = "macos")]
    let darwin_gpus: Vec<Value>;
    #[cfg(target_os = "macos")]
    let darwin_devices: (Vec<Value>, Vec<Value>, Vec<Value>, Option<Vec<Value>>);
    #[cfg(target_os = "macos")]
    let darwin_cpu_extras: Map<String, Value>;
    #[cfg(target_os = "macos")]
    {
        let tick = darwin_collect::collect(&mut state.darwin, now);
        warnings.extend(tick.warnings);
        if let Some(rows) = tick.rows {
            let rows: Vec<Raw> = rows
                .into_iter()
                .map(|r| Raw {
                    pid: r.ps.pid,
                    ppid: r.ps.ppid,
                    name: r.ps.name,
                    command: r.command,
                    cpu_ms: r.ps.cpu_ms,
                    ram_mb: r.ps.ram_mb,
                    swap_mb: None,
                    unit_key: None,
                    create_time_100ns: 0,
                    started_at: r.ps.started_at,
                    disk_read: r.disk.map(|d| d.0),
                    disk_write: r.disk.map(|d| d.1),
                    gpu_pct: r.gpu_pct,
                    // The GPU shares RAM, and nothing reports a process's share of it.
                    gpu_mem_mb: None,
                    net_in: r.net.map(|n| n.0),
                    net_out: r.net.map(|n| n.1),
                })
                .collect();
            let built = build_rows(rows, now, cores, state);
            warnings.extend(built.warnings);
            state.columns[0] |= tick.any_disk;
            state.columns[1] |= tick.gpu_measured;
            state.columns[2] |= tick.net_measured;
            groups = group_for_platform(&built.processes, "darwin", &built.roots, self_pid);
            processes = built.processes;
        }
        if let Some((i, o, at_sec)) = tick.disk {
            let counter = Counter { in_bytes: i, out_bytes: o, at_sec };
            disk = rate(&state.disk, &counter);
            state.disk = Some(counter);
        }
        if let Some((i, o, at_sec)) = tick.net {
            let counter = Counter { in_bytes: i, out_bytes: o, at_sec };
            net = rate(&state.net, &counter);
            state.net = Some(counter);
        }
        darwin_gpus = tick.gpus;
        darwin_cpu_extras = tick.cpu_extras;
        darwin_devices = (tick.disks, tick.nics, tick.fans, tick.apps);
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    let mut apps_out: Option<Vec<Value>> = None;
    #[cfg(target_os = "linux")]
    let linux_dev_out: linux_collect::LinuxDeviceTick;

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let drm_usage = state.drm.usage(now);
        match read_table() {
            None => warnings.push("Process list unavailable: /proc is not readable".into()),
            Some(mut rows) => {
                #[cfg(target_os = "linux")]
                let app_procs: Vec<linux_collect::AppProcess> = rows
                    .iter()
                    .map(|r| linux_collect::AppProcess {
                        pid: r.pid,
                        ppid: r.ppid,
                        name: r.name.clone(),
                    })
                    .collect();
                // Both sources list only the processes using the GPU, so a pid they lack is measured and holds none.
                for r in rows.iter_mut() {
                    let drm_row = drm_usage.per_process.get(&r.pid);
                    let nvidia_mem = nvidia_proc_mem
                        .as_ref()
                        .map(|m| m.get(&r.pid).copied().unwrap_or(0.0));
                    let drm_mem = Some(drm_row.map_or(0.0, |d| d.vram_mb + d.shared_mb));
                    r.gpu_pct = Some(drm_row.map_or(0.0, |d| d.gpu_pct));
                    r.gpu_mem_mb = sum_defined(nvidia_mem, drm_mem);
                }
                state.columns[1] = true;
                let any_io = rows.iter().any(|r| r.disk_read.is_some());
                let any_swap = rows.iter().any(|r| r.swap_mb.is_some());
                let built = build_rows(rows, now, cores, state);
                warnings.extend(built.warnings);
                state.columns[0] |= any_io;
                state.columns[3] |= any_swap;
                groups = group_for_platform(&built.processes, current_platform(), &built.roots, self_pid);
                processes = built.processes;
                #[cfg(target_os = "linux")]
                {
                    apps_out = Some(state.linux_apps.collect(
                        &app_procs,
                        &crate::basic::system_info::hardware_linux::RealLinuxFs,
                    ));
                }
            }
        }
        let at_sec = now as f64 / 1000.0;
        match read("/proc/diskstats").and_then(|t| parse_diskstats(&t)) {
            Some((i, o)) => {
                let counter = Counter { in_bytes: i, out_bytes: o, at_sec };
                disk = rate(&state.disk, &counter);
                state.disk = Some(counter);
            }
            None => warnings.push("Disk throughput unavailable: /proc/diskstats has no whole-device rows".into()),
        }
        match read("/proc/net/dev").and_then(|t| parse_net_dev(&t)) {
            Some((i, o)) => {
                let counter = Counter { in_bytes: i, out_bytes: o, at_sec };
                net = rate(&state.net, &counter);
                state.net = Some(counter);
            }
            None => warnings.push("Network throughput unavailable: /proc/net/dev unreadable".into()),
        }
        #[cfg(target_os = "linux")]
        {
            linux_dev_out = linux_collect::collect_linux_devices(
                &mut state.linux_devices,
                &drm_usage,
                &crate::basic::system_info::hardware_linux::RealLinuxFs,
                now,
            );
        }
    }

    let count = processes.len();
    snapshot["tier"] = json!("full");
    snapshot["intervalMs"] = json!(INTERVAL_MS);
    snapshot["system"]["disk"] = disk;
    snapshot["system"]["net"] = net;
    #[cfg(target_os = "linux")]
    {
        let mut all_gpus = nvidia_gpus;
        snapshot["system"]["disks"] = Value::Array(linux_dev_out.disks);
        snapshot["system"]["nics"] = Value::Array(linux_dev_out.nics);
        if !linux_dev_out.fans.is_empty() {
            snapshot["system"]["fans"] = Value::Array(linux_dev_out.fans);
        }
        all_gpus.extend(linux_dev_out.gpus);
        if let Some(cpu_obj) = snapshot["system"]["cpu"].as_object_mut() {
            for (k, v) in linux_dev_out.cpu_extras {
                cpu_obj.insert(k, v);
            }
        }
        snapshot["system"]["gpus"] = Value::Array(all_gpus);
        if let Some(apps) = apps_out {
            snapshot["apps"] = Value::Array(apps);
        }
    }
    #[cfg(target_os = "macos")]
    {
        snapshot["system"]["disks"] = Value::Array(darwin_devices.0);
        snapshot["system"]["nics"] = Value::Array(darwin_devices.1);
        if !darwin_devices.2.is_empty() {
            snapshot["system"]["fans"] = Value::Array(darwin_devices.2);
        }
        if let Some(apps) = darwin_devices.3 {
            snapshot["apps"] = Value::Array(apps);
        }
        snapshot["system"]["gpus"] = Value::Array(darwin_gpus);
        if let Some(cpu_obj) = snapshot["system"]["cpu"].as_object_mut() {
            cpu_obj.extend(darwin_cpu_extras);
        }
    }
    #[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
    let _ = &apps_out;
    snapshot["system"]["processCount"] = json!(count);
    snapshot["groups"] = Value::Array(groups);
    snapshot["processes"] = Value::Array(processes.iter().map(process_json).collect());
    snapshot["processColumns"] = json!({"disk": state.columns[0], "gpu": state.columns[1], "net": state.columns[2], "swap": state.columns[3]});
    snapshot["total"]["processCount"] = json!(count);
    snapshot["warnings"] = json!(warnings);
    snapshot["signals"] = json!(supported_signals(current_platform()));
    *LATEST.lock().unwrap() = Some(snapshot.clone());
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unit_key_names_the_innermost_unit_and_the_manager_it_runs_under() {
        let mine = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-foo.scope/inner.service\n";
        assert_eq!(service_key(mine, 1000).as_deref(), Some("user:inner.service"));
        assert_eq!(service_key(mine, 1001), None);
        assert_eq!(service_key("0::/user.slice/user-1000.slice/session-2.scope\n", 1000).as_deref(), Some("system:session-2.scope"));
        assert_eq!(service_key("0::/system.slice/sshd.service\n", 0).as_deref(), Some("system:sshd.service"));
        assert_eq!(service_key("0::/\n", 0), None);
        assert_eq!(service_key("", 0), None);
        assert_eq!(service_key("1:name=systemd:/system.slice/x.mount\n2:cpu:/other.service\n", 0).as_deref(), Some("system:x.mount"));
    }

    #[test]
    fn whole_devices_only_are_counted() {
        for name in ["sda", "nvme0n1", "vdb", "mmcblk0", "xvdc"] {
            assert!(is_whole_device(name), "{name}");
        }
        for name in ["sda1", "nvme0n1p1", "loop0", "dm-0", "mmcblk0p1", "sd", "nvme0", ""] {
            assert!(!is_whole_device(name), "{name}");
        }
        let text = "   8       0 sda 1 2 100 4 5 6 200 8 9 10 11\n   8       1 sda1 1 2 999 4 5 6 999 8 9 10 11\n";
        assert_eq!(parse_diskstats(text), Some((51200.0, 102400.0)));
        assert_eq!(parse_diskstats("   7 0 loop0 1 2 3 4 5 6 7 8 9 10 11\n"), None);
    }

    #[test]
    fn network_counters_skip_loopback() {
        let text = "Inter-|   Receive\n lo: 100 1 0 0 0 0 0 0 200 1 0 0 0 0 0 0\neth0: 10 1 0 0 0 0 0 0 20 1 0 0 0 0 0 0\n";
        assert_eq!(parse_net_dev(text), Some((10.0, 20.0)));
        assert_eq!(parse_net_dev(" lo: 1 1 0 0 0 0 0 0 1 1 0 0 0 0 0 0\n"), None);
    }

    #[test]
    fn a_rate_needs_a_baseline_and_corrects_one_wrap() {
        let a = Counter { in_bytes: 100.0, out_bytes: 100.0, at_sec: 10.0 };
        let b = Counter { in_bytes: 300.0, out_bytes: 100.0, at_sec: 12.0 };
        assert_eq!(rate(&None, &b), json!({"inBps": 0, "outBps": 0, "available": false}));
        assert_eq!(rate(&Some(a), &b), json!({"inBps": 100, "outBps": 0, "available": true}));
        let c = Counter { in_bytes: 5.0, out_bytes: 0.0, at_sec: 11.0 };
        let wrapped = Counter { in_bytes: 4_294_967_000.0, out_bytes: 0.0, at_sec: 10.0 };
        assert_eq!(rate(&Some(wrapped), &c)["available"], json!(true));
        let same_clock = Counter { in_bytes: 1.0, out_bytes: 1.0, at_sec: 10.0 };
        assert_eq!(rate(&Some(Counter { in_bytes: 0.0, out_bytes: 0.0, at_sec: 10.0 }), &same_clock)["available"], json!(false));
    }

    #[test]
    fn counters_per_process_are_zero_at_first_and_absent_when_unreadable() {
        assert_eq!(bps(None, Some(100.0), 2.0), Some(0.0));
        assert_eq!(bps(Some(100.0), Some(300.0), 2.0), Some(100.0));
        assert_eq!(bps(Some(300.0), Some(100.0), 2.0), Some(0.0));
        assert_eq!(bps(Some(100.0), None, 2.0), None);
        assert_eq!(bps(Some(0.0), Some(1.0e15), 1.0), Some(0.0));
    }

    #[test]
    fn a_command_is_redacted_before_it_is_cut() {
        let long = format!("node --token=abc123 {}", "x".repeat(400));
        let cut = sanitize(Some(&long), "node");
        assert!(cut.starts_with("node --token=[REDACTED] xxx"));
        assert_eq!(cut.chars().count(), 160);
        assert_eq!(sanitize(None, "kthreadd"), "kthreadd");
        let wide = "😀".repeat(100);
        assert_eq!(sanitize(Some(&wide), "x").chars().count(), 80);
    }

    fn proc(pid: i64, ppid: i64, name: &str, cpu: f64, ram: f64, started: i64) -> Proc {
        Proc { pid, ppid, name: name.into(), command: name.into(), cpu, ram_mb: ram, swap_mb: Some(0.0), unit_key: None, started_at: started, ppm: false, protected: false, disk_read_bps: None, disk_write_bps: Some(1.0), gpu_pct: Some(0.0), gpu_mem_mb: Some(0.0), net_in_bps: None, net_out_bps: None }
    }

    #[test]
    fn a_boundary_parent_is_protected_but_is_not_a_ppm_root() {
        // ppm-server run by `systemd --user`: the guard protects both, only the server owns processes.
        let names: HashMap<i64, &str> = HashMap::from([(1151, "systemd"), (12, "ppm-server"), (1, "systemd")]);
        let name_of = |pid: i64| names.get(&pid).copied();
        let roots = ownership_roots(&HashSet::from([12, 1151]), 12, name_of, "linux");
        assert_eq!(roots, HashSet::from([12]));
        // A supervisor that is not a boundary stays a root, and so does the server itself.
        let names: HashMap<i64, &str> = HashMap::from([(11, "bun"), (12, "ppm-server")]);
        let roots = ownership_roots(&HashSet::from([12, 11]), 12, |pid| names.get(&pid).copied(), "linux");
        assert_eq!(roots, HashSet::from([11, 12]));
        // Windows boundaries are judged by the Windows list.
        let names: HashMap<i64, &str> = HashMap::from([(300, "explorer"), (402, "ppm-server")]);
        let roots = ownership_roots(&HashSet::from([402, 300]), 402, |pid| names.get(&pid).copied(), "win32");
        assert_eq!(roots, HashSet::from([402]));
    }

    #[test]
    fn a_process_joins_the_nearest_ancestor_below_a_boundary_and_ppm_splits_out() {
        let procs = vec![
            proc(1, 0, "systemd", 0.0, 10.0, 1),
            proc(10, 1, "konsole", 1.0, 20.0, 2),
            proc(11, 10, "zsh", 0.5, 5.0, 3),
            proc(12, 11, "bun", 4.0, 100.0, 4),
            proc(13, 12, "node", 2.0, 50.0, 5),
            proc(20, 0, "kthreadd", 0.0, 0.0, 1),
        ];
        let roots = HashSet::from([12]);
        let groups = group(&procs, &roots, 12);
        let labels: Vec<&str> = groups.iter().map(|g| g["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["PPM (this server)", "konsole", "systemd", "kthreadd"]);
        assert_eq!(groups[0]["pids"], json!([12, 13]));
        assert_eq!(groups[0]["rootPid"], json!(12));
        assert_eq!(groups[0]["cpu"], json!(6));
        assert_eq!(groups[0]["ppm"], json!(false));
        assert_eq!(groups[1]["pids"], json!([10, 11]));
        assert!(groups[0].get("diskReadBps").is_none());
        assert_eq!(groups[0]["diskWriteBps"], json!(2));
    }

    #[test]
    fn a_parent_that_started_later_is_not_a_parent() {
        let procs = vec![proc(5, 0, "a", 0.0, 1.0, 100), proc(6, 5, "b", 0.0, 1.0, 50)];
        let groups = group(&procs, &HashSet::new(), -1);
        assert_eq!(groups.len(), 2);
    }

    #[test]
    fn a_drm_fdinfo_names_its_client_engines_and_memory() {
        let text = "pos:\t0\ndrm-driver:\ti915\ndrm-pdev:\t0000:00:02.0\ndrm-client-id:\t42\ndrm-engine-render:\t1500 ns\ndrm-engine-copy: 7 ns\ndrm-total-system0:\t2048 KiB\ndrm-total-vram0:\t1 MiB\ndrm-total-other:\t99 MiB\n";
        let c = parse_drm_fdinfo(text, 7).expect("a client");
        assert_eq!((c.pdev.as_str(), c.client_id.as_str(), c.pid), ("0000:00:02.0", "42", 7));
        assert_eq!(c.engines, vec![("render".to_string(), 1500.0), ("copy".to_string(), 7.0)]);
        assert_eq!((c.vram_bytes, c.shared_bytes), (1048576.0, 2097152.0));
        assert!(parse_drm_fdinfo("pos:\t0\nflags:\t02\n", 1).is_none());
        assert!(parse_drm_fdinfo("drm-pdev:\tx\n", 1).is_none());
        assert_eq!((memory_value("5"), memory_value("1 GiB"), memory_value("x")), (5.0, 1073741824.0, 0.0));
    }

    #[test]
    fn an_empty_value_prints_like_json() {
        assert_eq!(num(5.0).to_string(), "5");
        assert_eq!(num(0.1).to_string(), "0.1");
    }

    #[test]
    fn windows_supported_signals_and_grouping_boundaries_match_ts_oracle() {
        assert_eq!(supported_signals("win32"), &["TERM", "KILL"]);
        assert_eq!(supported_signals("linux"), &POSIX_SIGNALS);

        // Explorer, svchost, services, PID 4 are grouping boundaries on Windows;
        // WindowsTerminal is NOT a boundary, and PPM splits out of it.
        let procs = vec![
            proc(4, 0, "System", 0.0, 2.0, 1),
            proc(100, 4, "services", 0.0, 10.0, 2),
            proc(200, 100, "svchost", 0.1, 20.0, 3),
            proc(300, 200, "explorer", 0.5, 40.0, 4),
            proc(400, 300, "WindowsTerminal", 1.0, 50.0, 5),
            proc(401, 400, "pwsh", 0.2, 15.0, 6),
            proc(402, 401, "ppm-server", 3.0, 80.0, 7),
            proc(403, 402, "node", 1.0, 30.0, 8),
            proc(500, 300, "chrome", 2.0, 100.0, 9),
            proc(501, 500, "chrome", 1.5, 60.0, 10),
        ];
        let roots = HashSet::from([402]);
        let groups = group_for_platform(&procs, "win32", &roots, 402);
        let by_label: HashMap<&str, &Value> = groups
            .iter()
            .map(|g| (g["label"].as_str().unwrap(), g))
            .collect();
        assert_eq!(by_label["PPM (this server)"]["pids"], json!([402, 403]));
        assert_eq!(by_label["WindowsTerminal"]["pids"], json!([400, 401]));
        assert_eq!(by_label["chrome"]["pids"], json!([500, 501]));
        assert_eq!(by_label["chrome"]["rootPid"], json!(500));
        assert_eq!(by_label["explorer"]["pids"], json!([300]));
        assert_eq!(by_label["svchost"]["pids"], json!([200]));
    }

    #[test]
    fn windows_full_process_list_parser_decodes_all_fields_and_skips_idle() {
        use win_collect::*;
        let base_addr: u64 = 0x2000_0000;
        let name_node: Vec<u16> = "Node.EXE".encode_utf16().collect();
        let name_node_bytes = name_node.len() * 2;
        let s0 = SPI_MIN_SIZE; // PID 0 Idle (must be skipped)
        let s1 = SPI_MIN_SIZE; // PID 4 System (empty image name -> "System")
        let s2 = SPI_MIN_SIZE + name_node_bytes; // PID 42 Node.EXE
        let mut buf = vec![0u8; s0 + s1 + s2];

        // Entry 0: PID 0 (Idle)
        buf[SPI_NEXT..SPI_NEXT + 4].copy_from_slice(&(s0 as u32).to_le_bytes());
        buf[SPI_PID..SPI_PID + 8].copy_from_slice(&0u64.to_le_bytes());

        // Entry 1: PID 4 (System, empty ImageName)
        buf[s0 + SPI_NEXT..s0 + SPI_NEXT + 4].copy_from_slice(&(s1 as u32).to_le_bytes());
        buf[s0 + SPI_PID..s0 + SPI_PID + 8].copy_from_slice(&4u64.to_le_bytes());
        buf[s0 + SPI_WORKING_SET..s0 + SPI_WORKING_SET + 8]
            .copy_from_slice(&(4 * 1024 * 1024u64).to_le_bytes());

        // Entry 2: PID 42, PPID 10, "Node.EXE"
        let at2 = s0 + s1;
        let created = WIN_EPOCH_TICKS + 1_700_000_000_000i64 * 10_000;
        buf[at2 + SPI_CREATE_TIME..at2 + SPI_CREATE_TIME + 8].copy_from_slice(&created.to_le_bytes());
        buf[at2 + SPI_USER_TIME..at2 + SPI_USER_TIME + 8].copy_from_slice(&(250_000i64).to_le_bytes()); // 25 ms
        buf[at2 + SPI_KERNEL_TIME..at2 + SPI_KERNEL_TIME + 8].copy_from_slice(&(750_000i64).to_le_bytes()); // 75 ms
        buf[at2 + SPI_IMAGE_NAME_LENGTH..at2 + SPI_IMAGE_NAME_LENGTH + 2]
            .copy_from_slice(&(name_node_bytes as u16).to_le_bytes());
        let name_off = at2 + SPI_MIN_SIZE;
        buf[at2 + SPI_IMAGE_NAME_BUFFER..at2 + SPI_IMAGE_NAME_BUFFER + 8]
            .copy_from_slice(&(base_addr + name_off as u64).to_le_bytes());
        buf[at2 + SPI_PID..at2 + SPI_PID + 8].copy_from_slice(&42u64.to_le_bytes());
        buf[at2 + SPI_PARENT_PID..at2 + SPI_PARENT_PID + 8].copy_from_slice(&10u64.to_le_bytes());
        buf[at2 + SPI_WORKING_SET..at2 + SPI_WORKING_SET + 8]
            .copy_from_slice(&(128 * 1024 * 1024u64).to_le_bytes());
        buf[at2 + SPI_PRIVATE_BYTES..at2 + SPI_PRIVATE_BYTES + 8]
            .copy_from_slice(&(64 * 1024 * 1024u64).to_le_bytes());
        buf[at2 + SPI_READ_TRANSFER..at2 + SPI_READ_TRANSFER + 8]
            .copy_from_slice(&123_456u64.to_le_bytes());
        buf[at2 + SPI_WRITE_TRANSFER..at2 + SPI_WRITE_TRANSFER + 8]
            .copy_from_slice(&654_321u64.to_le_bytes());
        for (i, u) in name_node.iter().enumerate() {
            buf[name_off + i * 2..name_off + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }

        let parsed = parse_windows_full_process_list(&buf, base_addr);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].pid, 4);
        assert_eq!(parsed[0].name, "System");
        assert_eq!(parsed[0].ram_mb, 4.0);
        assert_eq!(parsed[1].pid, 42);
        assert_eq!(parsed[1].ppid, 10);
        assert_eq!(parsed[1].name, "Node"); // original case preserved, .EXE stripped
        assert_eq!(parsed[1].cpu_ms, 100.0);
        assert_eq!(parsed[1].ram_mb, 128.0);
        assert_eq!(parsed[1].private_mb, 64.0);
        assert_eq!(parsed[1].started_at, 1_700_000_000_000);
        assert_eq!(parsed[1].create_time_100ns, created as u64);
        assert_eq!(parsed[1].disk_read, 123_456.0);
        assert_eq!(parsed[1].disk_write, 654_321.0);
    }

    #[test]
    fn windows_unicode_string_nic_filter_gpu_percents_and_cmd_cache() {
        use win_collect::*;

        // UNICODE_STRING parser
        let base: u64 = 0x3000_0000;
        let cmd_u16: Vec<u16> = "node --token=secret app.js\0".encode_utf16().collect();
        let byte_len = cmd_u16.len() * 2;
        let mut ubuf = vec![0u8; 16 + byte_len];
        ubuf[0..2].copy_from_slice(&(byte_len as u16).to_le_bytes());
        ubuf[8..16].copy_from_slice(&(base + 16).to_le_bytes());
        for (i, u) in cmd_u16.iter().enumerate() {
            ubuf[16 + i * 2..16 + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        assert_eq!(parse_unicode_string_buf(&ubuf, base).as_deref(), Some("node --token=secret app.js"));
        assert_eq!(parse_unicode_string_buf(&ubuf, base + 4096), None); // out-of-bounds pointer
        assert_eq!(parse_unicode_string_buf(&[0u8; 8], base), None);

        // NIC exclusions
        assert!(is_excluded_windows_nic("Loopback Pseudo-Interface 1"));
        assert!(is_excluded_windows_nic("isatap.{1234}"));
        assert!(is_excluded_windows_nic("Teredo Tunneling Pseudo-Interface"));
        assert!(!is_excluded_windows_nic("Red Hat VirtIO Ethernet Adapter"));
        assert!(!is_excluded_windows_nic("Tailscale Tunnel"));

        // GPU instance PID parsing and max-engine busy % delta
        assert_eq!(
            pid_from_gpu_instance_name("pid_29876_luid_0x00000000_0x0000A1B2_phys_0_eng_3_engtype_3D"),
            Some(29876)
        );
        assert_eq!(pid_from_gpu_instance_name("luid_0x0_pid_42_phys_0"), Some(42));
        assert_eq!(pid_from_gpu_instance_name("pid_0_luid_0x0"), None);
        assert_eq!(pid_from_gpu_instance_name("no_pid_here"), None);

        let e3d = "pid_100_luid_0_phys_0_eng_0_engtype_3D".to_string();
        let ecopy = "pid_100_luid_0_phys_0_eng_1_engtype_Copy".to_string();
        let (p1, s1) = compute_gpu_percents(
            &GpuUsageState::default(),
            &[
                GpuEngineSample { pid: 100, engine: e3d.clone(), busy_100ns: 1_000_000.0, at_sec: 10.0 },
                GpuEngineSample { pid: 100, engine: ecopy.clone(), busy_100ns: 2_000_000.0, at_sec: 10.0 },
            ],
            |pid| (pid == 100).then_some(5000),
        );
        assert_eq!(p1.get(&100), Some(&0.0)); // first observation is 0
        let (p2, s2) = compute_gpu_percents(
            &s1,
            &[
                // +5_000_000 100ns over 2s = 25%
                GpuEngineSample { pid: 100, engine: e3d.clone(), busy_100ns: 6_000_000.0, at_sec: 12.0 },
                // +12_000_000 100ns over 2s = 60% (busiest engine wins)
                GpuEngineSample { pid: 100, engine: ecopy.clone(), busy_100ns: 14_000_000.0, at_sec: 12.0 },
            ],
            |pid| (pid == 100).then_some(5000),
        );
        assert_eq!(p2.get(&100), Some(&60.0));
        // PID reuse (started_at changed) resets baseline to 0.
        let (p3, _) = compute_gpu_percents(
            &s2,
            &[GpuEngineSample { pid: 100, engine: ecopy, busy_100ns: 20_000_000.0, at_sec: 14.0 }],
            |pid| (pid == 100).then_some(9999),
        );
        assert_eq!(p3.get(&100), Some(&0.0));
        // Zero baseline is preserved across the native PDH collector boundary:
        // raw first_value 0 -> 5_000_000 busy ticks over 1 s = 50%.
        let e0 = "pid_200_luid_0_phys_0_eng_0_engtype_3D".to_string();
        let ts1: u64 = 1_000_000_000; // 100.0 s in 100 ns ticks
        let ts2: u64 = 1_010_000_000; // 101.0 s in 100 ns ticks
        let raw0 = win_collect::gpu_engine_sample_from_raw(
            e0.clone(),
            (ts1 >> 32) as u32,
            ts1 as u32,
            0,
        )
        .expect("busy == 0 raw PDH counter must retain baseline");
        let raw1 = win_collect::gpu_engine_sample_from_raw(
            e0.clone(),
            (ts2 >> 32) as u32,
            ts2 as u32,
            5_000_000,
        )
        .expect("busy == 5_000_000 raw PDH counter");
        assert!(win_collect::gpu_engine_sample_from_raw(e0.clone(), 0, 0, 0).is_none());
        assert!(win_collect::gpu_engine_sample_from_raw(e0, (ts1 >> 32) as u32, ts1 as u32, -1).is_none());
        let (z1, zs1) = compute_gpu_percents(
            &GpuUsageState::default(),
            &[raw0],
            |pid| (pid == 200).then_some(7000),
        );
        assert_eq!(z1.get(&200), Some(&0.0));
        let (z2, _) = compute_gpu_percents(
            &zs1,
            &[raw1],
            |pid| (pid == 200).then_some(7000),
        );
        assert_eq!(z2.get(&200), Some(&50.0));

        assert_eq!(gpu_mem_bytes_to_mb(512.0 * 1024.0 * 1024.0), 512.0);

        // Command-line cache: caches hits and negative results, invalidates on reuse and after 30 s.
        let make_row = |pid: i64, started_at: i64| WinRawProcess {
            pid,
            ppid: 1,
            name: "app".into(),
            cpu_ms: 0.0,
            ram_mb: 1.0,
            private_mb: 1.0,
            create_time_100ns: started_at as u64,
            started_at,
            disk_read: 0.0,
            disk_write: 0.0,
        };
        let mut cache = WinCmdCache::default();
        let mut calls = Vec::new();
        let rows1 = vec![make_row(10, 1000), make_row(20, 2000)];
        let c1 = resolve_cached_commands(&rows1, 10_000, &mut cache, |pid, _| {
            calls.push(pid);
            (pid == 10).then(|| "app --flag".into())
        });
        assert_eq!(c1, vec![Some("app --flag".into()), None]);
        assert_eq!(calls, vec![10, 20]);

        // 2 s later: neither PID is re-probed (including access-denied PID 20).
        calls.clear();
        let c2 = resolve_cached_commands(&rows1, 12_000, &mut cache, |pid, _| {
            calls.push(pid);
            None
        });
        assert_eq!(c2, vec![Some("app --flag".into()), None]);
        assert!(calls.is_empty());

        // PID 10 recycled (started_at changed): re-probed immediately.
        let rows_reused = vec![make_row(10, 9999), make_row(20, 2000)];
        let c3 = resolve_cached_commands(&rows_reused, 14_000, &mut cache, |pid, _| {
            calls.push(pid);
            Some("new-app".into())
        });
        assert_eq!(c3, vec![Some("new-app".into()), None]);
        assert_eq!(calls, vec![10]);

        // After 30 s refresh window: all PIDs re-probed.
        calls.clear();
        let _ = resolve_cached_commands(&rows_reused, 45_000, &mut cache, |pid, _| {
            calls.push(pid);
            None
        });
        assert_eq!(calls, vec![10, 20]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_full_tick_collects_live_processes_commands_and_counters() {
        let baseline = crate::metrics::cpus().expect("cpus");
        let (light1, cpus1) = crate::metrics::sample(&baseline, "test-cpu").expect("sample 1");
        let cores = cpus1.len().saturating_sub(1);
        let mut state = State::default();
        let snap1 = tick(light1, cores, &mut state);
        assert_eq!(snap1["tier"], "full");
        assert_eq!(snap1["signals"], json!(["TERM", "KILL"]));
        let procs1 = snap1["processes"].as_array().expect("processes array");
        assert!(procs1.len() > 5, "expected live Windows processes, got {}", procs1.len());
        assert_eq!(snap1["system"]["processCount"], json!(procs1.len()));
        assert_eq!(snap1["system"]["disk"]["available"], json!(false));
        assert_eq!(snap1["system"]["net"]["available"], json!(false));
        assert!(!procs1.iter().any(|p| p["pid"] == json!(0)), "PID 0 idle must be excluded");

        let self_pid = i64::from(std::process::id());
        let me = procs1
            .iter()
            .find(|p| p["pid"] == json!(self_pid))
            .expect("self process in snapshot");
        assert_eq!(me["protected"], json!(true));
        assert_eq!(me["ppm"], json!(true));
        assert!(me["ramMB"].as_f64().unwrap_or(0.0) > 0.0);
        assert!(me["startedAt"].as_i64().unwrap_or(0) > 1_500_000_000_000);
        assert!(!me["command"].as_str().unwrap_or("").is_empty());
        if let Some(sys) = procs1.iter().find(|p| p["pid"] == json!(4)) {
            assert_eq!(sys["protected"], json!(true));
        }
        assert_eq!(snap1["processColumns"]["disk"], json!(true));
        assert_eq!(snap1["processColumns"]["net"], json!(false));
        assert_eq!(snap1["processColumns"]["swap"], json!(false));
        let groups1 = snap1["groups"].as_array().expect("groups");
        assert!(groups1.iter().any(|g| g["label"] == json!("PPM (this server)")));

        std::thread::sleep(std::time::Duration::from_millis(350));
        let (light2, _) = crate::metrics::sample(&cpus1, "test-cpu").expect("sample 2");
        let snap2 = tick(light2, cores, &mut state);
        assert_eq!(snap2["system"]["disk"]["available"], json!(true), "snap2={}", snap2["system"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_full_tick_populates_devices_gpus_apps_and_merges_nvidia() {
        let baseline = crate::metrics::cpus().expect("cpus");
        let (light, cpus1) = crate::metrics::sample(&baseline, "test-cpu").expect("sample");
        let cores = cpus1.len().saturating_sub(1);
        let mut state = State::default();
        let self_pid = i64::from(std::process::id());
        let nvidia_gpu = json!({
            "name": "Synthetic NVIDIA GPU",
            "utilPercent": 15,
            "vramUsedMB": 512,
            "vramTotalMB": 8192
        });
        let nvidia_proc = HashMap::from([(self_pid, 256.5)]);
        let snap = tick_inner(light, cores, &mut state, vec![nvidia_gpu.clone()], Some(nvidia_proc));
        assert_eq!(snap["tier"], "full");
        assert!(snap["system"]["disks"].is_array());
        assert!(snap["system"]["nics"].is_array());
        assert!(snap["apps"].is_array());
        assert!(snap["system"]["cpu"]["kernelPercent"].is_number());
        assert!(snap["system"]["cpu"]["coreKernel"].is_array());
        assert!(snap["system"]["cpu"]["threadCount"].as_u64().unwrap_or(0) > 0);
        assert!(snap["system"]["cpu"]["handleCount"].as_u64().unwrap_or(0) > 0);
        assert!(snap["system"]["mem"]["inUseBytes"].is_number());
        assert!(snap["system"]["mem"]["freeBytes"].is_number());
        let gpus = snap["system"]["gpus"].as_array().expect("gpus array");
        assert_eq!(gpus.first(), Some(&nvidia_gpu));
        let me = snap["processes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["pid"] == json!(self_pid))
            .expect("self pid");
        assert!(me["gpuMemMB"].as_f64().unwrap_or(0.0) >= 256.5);
    }
}
