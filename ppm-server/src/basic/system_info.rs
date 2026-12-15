//! What this machine looks like: the event-loop report, the static hardware facts, the host (drives and folders), an app's icon,
//! the Services page (systemd), and the latest resource snapshot.
//!
//! Everything reads `/proc`, `/sys`, desktop entries or `systemctl`/`findmnt` as the reference does. Nothing here changes the machine
//! except the service action, which runs `systemctl` after the same refusals the reference applies.
#[path = "system_hardware_linux.rs"]
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) mod hardware_linux;

use super::appearance::js_trim;
use crate::api::{ok, Failure};
use crate::Server;
use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn routes() -> Router<Server> {
    event_loop::ensure_started();
    Router::new()
        .route("/api/system/event-loop", get(event_loop_report))
        .route("/api/system/resources", get(resources))
        .route("/api/system/hardware", get(hardware))
        .route("/api/system/host", get(host))
        .route("/api/system/app-icon/{id}", get(app_icon))
        .route("/api/system/services", get(services))
        .route("/api/system/services/{scope}/{unit}", get(service_details))
        .route("/api/system/services/{scope}/{unit}/{action}", post(service_action))
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

/// A number as JavaScript would print it: whole values without a fraction.
fn num(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

fn read(path: &str) -> Option<String> {
    std::fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// A sysfs attribute, trimmed; None when absent or blank.
fn attr(path: &str) -> Option<String> {
    read(path).map(|v| js_trim(&v).to_string()).filter(|v| !v.is_empty())
}

fn number(path: &str) -> Option<f64> {
    attr(path)?.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn list(path: &str) -> Option<Vec<String>> {
    Some(std::fs::read_dir(path).ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
}

fn failure(status: StatusCode, message: impl Into<String>) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"ok": false, "error": message.into()})))
}

// ---- running a program

pub(crate) struct Run {
    pub(crate) stdout: String,
    stderr: String,
    pub(crate) code: Option<i32>,
    pub(crate) timed_out: bool,
}

/// `defaultRunner` for the Console Host's clipboard read and restart (`ops::console_host_service`).
#[cfg(windows)]
pub(crate) async fn run_program(argv: &[&str], timeout_ms: u64) -> Run {
    run(argv, timeout_ms).await
}

/// The reference's `defaultRunner`: a missing program is a failed run, never an exception.
async fn run(argv: &[&str], timeout_ms: u64) -> Run {
    let mut command = tokio::process::Command::new(argv[0]);
    command.args(&argv[1..]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let child = match command.spawn() {
        Ok(child) => child,
        Err(_) => return Run { stdout: String::new(), stderr: format!("Executable not found in $PATH: \"{}\"", argv[0]), code: None, timed_out: false },
    };
    match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output()).await {
        Ok(Ok(out)) => Run { stdout: String::from_utf8_lossy(&out.stdout).into_owned(), stderr: String::from_utf8_lossy(&out.stderr).into_owned(), code: out.status.code(), timed_out: false },
        Ok(Err(e)) => Run { stdout: String::new(), stderr: e.to_string(), code: None, timed_out: false },
        Err(_) => Run { stdout: String::new(), stderr: String::new(), code: None, timed_out: true },
    }
}

// ---- event loop

mod event_loop {
    use super::*;

    const TICK_MS: u64 = 250;
    const MAX_SAMPLES: usize = 240;

    #[derive(Default)]
    struct State {
        started: Option<Instant>,
        ticks: u64,
        stalls: u64,
        blocked_ms: u64,
        worst_ms: u64,
        samples: VecDeque<Value>,
    }

    fn state() -> &'static Mutex<State> {
        static STATE: OnceLock<Mutex<State>> = OnceLock::new();
        STATE.get_or_init(Default::default)
    }

    /// user + nice + system + idle + irq over every core, and what of that was not idle (the reference's `os.cpus()` sums).
    fn machine() -> Option<(f64, f64)> {
        let text = read("/proc/stat")?;
        let line = text.lines().find(|l| l.starts_with("cpu "))?;
        let v: Vec<f64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
        let (user, nice, sys, idle, irq) = (*v.first()?, *v.get(1)?, *v.get(2)?, *v.get(3)?, v.get(5).copied().unwrap_or(0.0));
        let total = (user + nice + sys + idle + irq) * 10.0;
        (total > 0.0).then_some((total - idle * 10.0, total))
    }

    fn own_cpu_ms() -> f64 {
        let Some(text) = read("/proc/self/stat") else { return 0.0 };
        let Some(close) = text.rfind(')') else { return 0.0 };
        let f: Vec<&str> = text[close + 1..].split_whitespace().collect();
        let tick = |i: usize| f.get(i).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
        (tick(11) + tick(12)) * 10.0
    }

    fn rss_mb() -> f64 {
        let pages = read("/proc/self/statm").and_then(|t| t.split_whitespace().nth(1).and_then(|x| x.parse::<f64>().ok())).unwrap_or(0.0);
        (pages * 4096.0 / 1_048_576.0).round()
    }

    /// `classifyLag`: whose time the late tick was.
    fn cause(lag: f64, cpu: f64, busy: Option<f64>) -> &'static str {
        if lag <= 0.0 {
            return "self";
        }
        let ratio = cpu / lag;
        if ratio >= 0.7 {
            "self"
        } else if ratio <= 0.25 {
            if busy.is_some_and(|b| b < 0.8) { "blocked" } else { "starved" }
        } else {
            "mixed"
        }
    }

    pub fn ensure_started() {
        static STARTED: OnceLock<()> = OnceLock::new();
        if tokio::runtime::Handle::try_current().is_err() || STARTED.set(()).is_err() {
            return;
        }
        state().lock().unwrap().started = Some(Instant::now());
        tokio::spawn(async {
            let mut last = Instant::now();
            let mut last_cpu = own_cpu_ms();
            let mut last_machine = machine();
            let mut ticker = tokio::time::interval(Duration::from_millis(TICK_MS));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let now = Instant::now();
                let elapsed = now.duration_since(last).as_secs_f64() * 1000.0;
                let cpu = own_cpu_ms();
                let current = machine();
                let busy = match (last_machine, current) {
                    (Some(a), Some(b)) if b.1 - a.1 > 0.0 => Some(((b.0 - a.0) / (b.1 - a.1)).clamp(0.0, 1.0)),
                    _ => None,
                };
                let cpu_ms = cpu - last_cpu;
                last = now;
                last_cpu = cpu;
                last_machine = current;
                let mut s = state().lock().unwrap();
                s.ticks += 1;
                let lag = elapsed - TICK_MS as f64;
                if lag < 250.0 {
                    continue;
                }
                let mut sample = json!({"at": now_ms(), "lagMs": lag.round(), "cpuMs": cpu_ms.round(), "rssMb": rss_mb(), "cause": cause(lag, cpu_ms, busy)});
                if let Some(b) = busy {
                    sample["machineCpuPct"] = json!((b * 100.0).round());
                }
                s.stalls += 1;
                s.blocked_ms += lag.round() as u64;
                s.worst_ms = s.worst_ms.max(lag.round() as u64);
                s.samples.push_back(sample);
                if s.samples.len() > MAX_SAMPLES {
                    s.samples.pop_front();
                }
            }
        });
    }

    pub fn report() -> Value {
        let s = state().lock().unwrap();
        let uptime = s.started.map_or(0, |t| t.elapsed().as_millis() as u64);
        let mut by = Map::from_iter(["self", "starved", "blocked", "mixed"].map(|k| (k.to_string(), json!(0))));
        for sample in &s.samples {
            let key = sample["cause"].as_str().unwrap_or("self").to_string();
            by[&key] = json!(by[&key].as_u64().unwrap_or(0) + 1);
        }
        json!({
            "running": s.started.is_some(), "ticks": s.ticks, "stalls": s.stalls, "blockedMs": s.blocked_ms, "worstMs": s.worst_ms,
            "uptimeMs": uptime, "blockedFraction": if uptime > 0 { s.blocked_ms as f64 / uptime as f64 } else { 0.0 },
            "byCause": by, "samples": s.samples.iter().collect::<Vec<_>>(),
        })
    }
}

async fn event_loop_report() -> Json<Value> {
    event_loop::ensure_started();
    ok(event_loop::report())
}

// ---- resources

/// The latest snapshot for a tier, or null: the reference measures only while somebody is subscribed.
async fn resources(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    // The full tier answers the last snapshot a full stream produced, however long ago, or null before the first.
    if matches!(q.get("processes").map(String::as_str), Some("1" | "true")) {
        return ok(crate::metrics_full::latest());
    }
    let live = {
        let mut leases = s.leases.lock().unwrap();
        leases.retain(|_, at| at.elapsed() < Duration::from_secs(30));
        !leases.is_empty()
    };
    if !live {
        return ok(Value::Null);
    }
    let model = cpu_info().map(|c| c["name"].as_str().unwrap_or("").to_string()).unwrap_or_default();
    match crate::metrics::sample(&[], &model) {
        Ok((snapshot, _)) => ok(snapshot),
        Err(_) => ok(Value::Null),
    }
}

// ---- hardware

fn cpu_info() -> Option<Value> {
    let text = read("/proc/cpuinfo")?;
    let mut model = String::new();
    let mut flags: HashSet<String> = HashSet::new();
    let mut flags_seen = false;
    let mut per_socket: Vec<(String, f64)> = Vec::new();
    let mut logical = 0u64;
    let mut socket = "0".to_string();
    for line in text.split('\n') {
        let Some(sep) = line.find(':') else { continue };
        let key = js_trim(&line[..sep]);
        let value = js_trim(&line[sep + 1..]);
        match key {
            "processor" => {
                logical += 1;
                socket = "0".into();
            }
            "model name" if model.is_empty() => model = value.to_string(),
            "physical id" => socket = value.to_string(),
            "cpu cores" => {
                let n = value.parse::<f64>().ok().filter(|n| *n != 0.0).unwrap_or(0.0);
                match per_socket.iter_mut().find(|(k, _)| *k == socket) {
                    Some(entry) => entry.1 = n,
                    None => per_socket.push((socket.clone(), n)),
                }
            }
            "flags" if !flags_seen => {
                flags_seen = !value.is_empty() || flags_seen;
                flags.extend(value.split_whitespace().map(str::to_string));
            }
            _ => {}
        }
    }
    let sockets = per_socket.len().max(1);
    let physical: f64 = per_socket.iter().map(|(_, n)| n).sum();
    let physical = if physical == 0.0 { logical as f64 } else { physical };
    let sys = "/sys/devices/system/cpu";
    let mut out = Map::new();
    out.insert("name".into(), json!(model));
    out.insert("sockets".into(), json!(sockets));
    out.insert("physicalCores".into(), num(physical));
    out.insert("logicalCores".into(), json!(logical));
    let mhz = |file: &str| number(&format!("{sys}/cpu0/cpufreq/{file}")).map(|k| num((k / 1000.0).round()));
    for (key, value) in [("baseMHz", mhz("base_frequency")), ("maxMHz", mhz("cpuinfo_max_freq"))] {
        if let Some(v) = value {
            out.insert(key.into(), v);
        }
    }
    if flags.contains("vmx") {
        out.insert("virtualization".into(), json!("Intel VT-x"));
    } else if flags.contains("svm") {
        out.insert("virtualization".into(), json!("AMD-V"));
    }
    out.insert("isVirtualMachine".into(), json!(flags.contains("hypervisor")));
    let caches = cache_sizes(sys);
    for (key, level) in [("l1CacheBytes", 1), ("l2CacheBytes", 2), ("l3CacheBytes", 3)] {
        if let Some(total) = caches.get(&level) {
            out.insert(key.into(), num(*total));
        }
    }
    for (key, file) in [("freqDriver", "scaling_driver"), ("freqGovernor", "scaling_governor"), ("powerPreference", "energy_performance_preference")] {
        if let Some(v) = attr(&format!("{sys}/cpu0/cpufreq/{file}")) {
            out.insert(key.into(), json!(v));
        }
    }
    Some(Value::Object(out))
}

/// Cache sizes summed over distinct caches: the cores sharing one report the same `shared_cpu_list`.
fn cache_sizes(sys: &str) -> HashMap<u32, f64> {
    static CPU: OnceLock<Regex> = OnceLock::new();
    let cpu = CPU.get_or_init(|| Regex::new(r"^cpu\d+$").expect("pattern"));
    let mut seen: HashSet<String> = HashSet::new();
    let mut totals: HashMap<u32, f64> = HashMap::new();
    for entry in list(sys).unwrap_or_default() {
        if !cpu.is_match(&entry) {
            continue;
        }
        let dir = format!("{sys}/{entry}/cache");
        for index in list(&dir).unwrap_or_default() {
            if !index.starts_with("index") {
                continue;
            }
            let base = format!("{dir}/{index}");
            let (Some(level), Some(size)) = (number(&format!("{base}/level")), cache_size(attr(&format!("{base}/size")))) else { continue };
            let shared = attr(&format!("{base}/shared_cpu_list")).unwrap_or_else(|| format!("{entry}/{index}"));
            let key = format!("{level}:{}:{shared}", attr(&format!("{base}/type")).unwrap_or_default());
            if seen.insert(key) {
                *totals.entry(level as u32).or_default() += size;
            }
        }
    }
    totals
}

/// sysfs writes cache sizes as "48K", "30720K" or "16M".
fn cache_size(raw: Option<String>) -> Option<f64> {
    let raw = raw?;
    let raw = js_trim(&raw);
    let digits = raw.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = &raw[digits.len()..];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || unit.len() > 1 {
        return None;
    }
    let scale = match unit.to_ascii_uppercase().as_str() {
        "" => 1.0,
        "K" => 1024.0,
        "M" => 1024.0 * 1024.0,
        "G" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    digits.parse::<f64>().ok().map(|n| n * scale)
}

/// The populated memory slots from the SMBIOS record udev already decoded, and the board's maximum capacity.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn memory_info() -> Value {
    let props: HashMap<String, String> = read("/run/udev/data/+dmi:id")
        .map(|t| t.split('\n').filter_map(|l| l.strip_prefix("E:")).filter_map(|l| l.find('=').map(|i| (l[..i].to_string(), l[i + 1..].to_string()))).collect())
        .unwrap_or_default();
    let value = |key: &str| props.get(key).map(|v| js_trim(v).to_string()).filter(|v| !v.is_empty());
    let positive = |raw: Option<String>| raw.and_then(|r| r.parse::<f64>().ok()).filter(|n| n.is_finite() && *n > 0.0);
    let mut devices = Vec::new();
    for i in 0..=64 {
        let prefix = format!("MEMORY_DEVICE_{i}_");
        let locator = value(&format!("{prefix}LOCATOR"));
        let size = value(&format!("{prefix}SIZE")).and_then(|s| s.parse::<f64>().ok()).filter(|n| n.is_finite());
        if locator.is_none() && size.is_none() {
            break;
        }
        if i > 64 {
            break;
        }
        let (Some(locator), Some(size)) = (locator, size) else { continue };
        if size <= 0.0 {
            continue;
        }
        let mut d = Map::new();
        d.insert("locator".into(), json!(locator));
        d.insert("sizeBytes".into(), num(size));
        for (key, name) in [("bankLocator", "BANK_LOCATOR"), ("formFactor", "FORM_FACTOR"), ("ramType", "TYPE"), ("manufacturer", "MANUFACTURER")] {
            if let Some(v) = value(&format!("{prefix}{name}")) {
                d.insert(key.into(), json!(v));
            }
        }
        for (key, name) in [("speedMts", "SPEED_MTS"), ("rank", "RANK")] {
            if let Some(v) = positive(value(&format!("{prefix}{name}"))) {
                d.insert(key.into(), num(v));
            }
        }
        devices.push(Value::Object(d));
    }
    let mut out = json!({"devices": devices});
    if let Some(v) = positive(value("MEMORY_ARRAY_MAX_CAPACITY")) {
        out["maxCapacityBytes"] = num(v);
    }
    out
}

/// Static hardware inventory (`GET /api/system/hardware`).
/// On Linux reads disks/partitions/mounts/statvfs, NICs/addresses, GPUs/OpenGL/Vulkan, CPU and DMI memory.
async fn hardware() -> Json<Value> {
    #[cfg(target_os = "linux")]
    {
        ok(hardware_linux::read_linux_hardware(now_ms(), cpu_info(), memory_info()).await)
    }
    #[cfg(target_os = "macos")]
    {
        use crate::metrics_full::darwin_collect::inventory::native;
        let (mut disks, nics, gpus, cpu, memory) = tokio::task::spawn_blocking(native::read).await.unwrap_or_default();
        hardware_linux::attach_partition_usage(&mut disks, native::statfs).await;
        let mut out = json!({"platform": "darwin", "ts": now_ms(), "disks": disks, "nics": nics, "gpus": gpus});
        if let Some(c) = cpu {
            out["cpu"] = c;
        }
        if let Some(m) = memory {
            out["memory"] = m;
        }
        ok(out)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        ok(json!({
            "platform": crate::metrics_full::current_platform(),
            "ts": now_ms(),
            "disks": [],
            "nics": [],
            "gpus": [],
        }))
    }
}

// ---- host

struct HostCache {
    info: Value,
    expires: Instant,
    built: Instant,
}

fn host_cache() -> &'static tokio::sync::Mutex<Option<HostCache>> {
    static CACHE: OnceLock<tokio::sync::Mutex<Option<HostCache>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

async fn is_directory_async(path: String) -> bool {
    let task = tokio::task::spawn_blocking(move || std::fs::metadata(&path).is_ok_and(|m| m.is_dir()));
    tokio::time::timeout(Duration::from_millis(2000), task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or(false)
}

fn percent_decode(s: &str) -> String {
    percent_encoding_decode(s)
}

fn percent_encoding_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() + 0 && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit) && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit) {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn fmt_exit_code(code: Option<i32>) -> String {
    code.map_or_else(|| "null".to_string(), |c| c.to_string())
}

// ---- Windows host info (`host-drives.ts`, `host-known-folders.ts`, `pinned-windows-quick-access.ts`)

const WIN_LETTER_TIMEOUT_MS: u64 = 1500;
const WIN_PROBE_CONCURRENCY: usize = 4;
const HOST_PROVIDER_TIMEOUT_MS: u64 = 5000;
const WIN_CIM_SCRIPT: &str =
    "Get-CimInstance Win32_LogicalDisk | Select-Object DeviceID,DriveType,VolumeName | ConvertTo-Json -Compress";
const WIN_KNOWN_FOLDERS_SCRIPT: &str = "\
$r = [ordered]@{}\n\
$r.desktop = [Environment]::GetFolderPath('Desktop')\n\
$r.documents = [Environment]::GetFolderPath('MyDocuments')\n\
$r.pictures = [Environment]::GetFolderPath('MyPictures')\n\
$r.music = [Environment]::GetFolderPath('MyMusic')\n\
$r.videos = [Environment]::GetFolderPath('MyVideos')\n\
$reg = Get-ItemProperty 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders' -ErrorAction SilentlyContinue\n\
$dl = $reg.'{374DE290-123F-4565-9164-39C4925E467B}'\n\
if ($dl) { $r.downloads = [Environment]::ExpandEnvironmentVariables($dl) }\n\
$r | ConvertTo-Json -Compress";
const WIN_QUICK_ACCESS_SCRIPT: &str = "\
$items = (New-Object -ComObject Shell.Application).Namespace('shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}').Items()\n\
$result = foreach ($i in $items) {\n\
  if ($i.IsFolder) {\n\
    [PSCustomObject]@{ Name = $i.Name; Path = $i.Path; Pinned = $i.ExtendedProperty('System.Home.IsPinned') }\n\
  }\n\
}\n\
$arr = @($result)\n\
$json = $arr | ConvertTo-Json -Compress\n\
if ($arr.Count -le 1) { $json = '[' + $json + ']' }\n\
Write-Output $json";

fn drive_kind_from_cim_type(t: i64) -> &'static str {
    match t {
        2 => "removable",
        3 => "fixed",
        4 => "network",
        _ => "unknown",
    }
}

fn parse_windows_cim_drives(res: &Run, warnings: &mut Vec<String>) -> (Vec<Value>, HashSet<String>, bool) {
    if res.timed_out || res.code != Some(0) {
        let why = if res.timed_out {
            "timed out".to_string()
        } else {
            format!("exited {}", fmt_exit_code(res.code))
        };
        warnings.push(format!("drives: Get-CimInstance Win32_LogicalDisk {why}, drive kind unknown"));
        return (Vec::new(), HashSet::new(), false);
    }
    let trimmed = res.stdout.trim().trim_start_matches('\u{feff}');
    let parsed: Value = match serde_json::from_str(if trimmed.is_empty() { "[]" } else { trimmed }) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!("drives: Get-CimInstance Win32_LogicalDisk failed ({e}), drive kind unknown"));
            return (Vec::new(), HashSet::new(), false);
        }
    };
    let rows: Vec<&Value> = match &parsed {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(_) => vec![&parsed],
        Value::Null => Vec::new(),
        _ => {
            warnings.push("drives: Get-CimInstance Win32_LogicalDisk failed (unexpected JSON shape), drive kind unknown".into());
            return (Vec::new(), HashSet::new(), false);
        }
    };

    let mut drives = Vec::new();
    let mut seen_ids = HashSet::new();
    for row in rows {
        let Some(device_id) = row.get("DeviceID").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let drive_type = row.get("DriveType").and_then(Value::as_i64).unwrap_or(0);
        let label = row
            .get("VolumeName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let mut obj = Map::new();
        obj.insert("name".into(), json!(device_id));
        obj.insert("path".into(), json!(format!("{device_id}\\")));
        obj.insert("kind".into(), json!(drive_kind_from_cim_type(drive_type)));
        if let Some(lbl) = label {
            obj.insert("label".into(), json!(lbl));
        }
        seen_ids.insert(device_id.to_ascii_uppercase());
        drives.push(Value::Object(obj));
    }
    (drives, seen_ids, true)
}

async fn windows_drives_with<F, Fut>(
    cim_res: Run,
    warnings: &mut Vec<String>,
    probe_letter: F,
) -> Vec<Value>
where
    F: Fn(char) -> Fut + Sync,
    Fut: std::future::Future<Output = bool> + Send,
{
    let (mut drives, cim_ids, cim_ok) = parse_windows_cim_drives(&cim_res, warnings);
    let letters_to_probe: Vec<char> = ('A'..='Z')
        .filter(|l| !cim_ok || !cim_ids.contains(&format!("{l}:")))
        .collect();

    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(WIN_PROBE_CONCURRENCY));
    let probe_futs = letters_to_probe.into_iter().map(|letter| {
        let sem = std::sync::Arc::clone(&sem);
        let probe = &probe_letter;
        async move {
            let _permit = sem.acquire_owned().await.ok()?;
            let ok = tokio::time::timeout(Duration::from_millis(WIN_LETTER_TIMEOUT_MS), probe(letter))
                .await
                .unwrap_or(false);
            ok.then_some(letter)
        }
    });
    for found in futures_util::future::join_all(probe_futs).await.into_iter().flatten() {
        drives.push(json!({
            "name": format!("{found}:"),
            "path": format!("{found}:\\"),
            "kind": "unknown"
        }));
    }
    drives
}

async fn windows_drives(warnings: &mut Vec<String>) -> Vec<Value> {
    let cim_res = run(
        &[
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            WIN_CIM_SCRIPT,
        ],
        5000,
    )
    .await;
    windows_drives_with(cim_res, warnings, |letter| async move {
        let root = format!("{letter}:\\");
        tokio::task::spawn_blocking(move || std::fs::metadata(&root).is_ok())
            .await
            .unwrap_or(false)
    })
    .await
}

fn parse_windows_known_folders(res: &Run, warnings: &mut Vec<String>) -> Vec<Value> {
    const WIN_FOLDERS: [(&str, &str); 6] = [
        ("desktop", "Desktop"),
        ("documents", "Documents"),
        ("pictures", "Pictures"),
        ("music", "Music"),
        ("videos", "Videos"),
        ("downloads", "Downloads"),
    ];
    if res.timed_out || res.code != Some(0) {
        let why = if res.timed_out {
            "timed out".to_string()
        } else {
            format!("exited {}", fmt_exit_code(res.code))
        };
        warnings.push(format!("knownFolders: PowerShell {why}"));
        return Vec::new();
    }
    let trimmed = res.stdout.trim().trim_start_matches('\u{feff}');
    let parsed: Value = match serde_json::from_str(if trimmed.is_empty() { "{}" } else { trimmed }) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!("knownFolders: PowerShell failed ({e})"));
            return Vec::new();
        }
    };
    let Some(map) = parsed.as_object() else {
        warnings.push("knownFolders: PowerShell failed (unexpected JSON shape)".into());
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, name) in WIN_FOLDERS {
        if let Some(path) = map.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            out.push(json!({"key": key, "name": name, "path": path}));
        }
    }
    out
}

async fn windows_known_folders(warnings: &mut Vec<String>) -> Vec<Value> {
    let res = run(
        &[
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            WIN_KNOWN_FOLDERS_SCRIPT,
        ],
        5000,
    )
    .await;
    parse_windows_known_folders(&res, warnings)
}

fn is_windows_quick_access_pinned(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => s == "True" || s == "true",
        _ => false,
    }
}

fn parse_windows_quick_access_candidates(res: &Run, warnings: &mut Vec<String>) -> Vec<(String, String)> {
    if res.timed_out || res.code != Some(0) {
        let why = if res.timed_out {
            "timed out".to_string()
        } else {
            format!("exited {}", fmt_exit_code(res.code))
        };
        warnings.push(format!("pinned: Quick Access {why}"));
        return Vec::new();
    }
    let trimmed = res.stdout.trim().trim_start_matches('\u{feff}');
    let parsed: Value = match serde_json::from_str(if trimmed.is_empty() { "[]" } else { trimmed }) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!("pinned: Quick Access JSON parse failed ({e})"));
            return Vec::new();
        }
    };
    let items: Vec<&Value> = match &parsed {
        Value::Array(arr) => arr.iter().filter(|x| !x.is_null()).collect(),
        Value::Object(_) => vec![&parsed],
        Value::Null => Vec::new(),
        _ => {
            warnings.push("pinned: Quick Access JSON parse failed (unexpected JSON shape)".into());
            return Vec::new();
        }
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let Some(name) = item.get("Name").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(path) = item.get("Path").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        if !is_windows_quick_access_pinned(item.get("Pinned")) {
            continue;
        }
        if seen.insert(path.to_ascii_lowercase()) {
            out.push((name.to_string(), path.to_string()));
        }
    }
    out
}

async fn windows_quick_access_pinned_with<F, Fut>(
    res: Run,
    warnings: &mut Vec<String>,
    is_dir: F,
) -> Vec<Value>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let candidates = parse_windows_quick_access_candidates(&res, warnings);
    let checks = candidates.into_iter().map(|(name, path)| {
        let is_dir = &is_dir;
        async move {
            if is_dir(path.clone()).await {
                Some(json!({"name": name, "path": path, "source": "quick-access"}))
            } else {
                None
            }
        }
    });
    futures_util::future::join_all(checks)
        .await
        .into_iter()
        .flatten()
        .collect()
}

async fn windows_quick_access_pinned(warnings: &mut Vec<String>) -> Vec<Value> {
    let res = run(
        &[
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            WIN_QUICK_ACCESS_SCRIPT,
        ],
        5000,
    )
    .await;
    windows_quick_access_pinned_with(res, warnings, is_directory_async).await
}

// ---- Linux host info

async fn linux_drives(warnings: &mut Vec<String>) -> Vec<Value> {
    let mut drives = vec![json!({"name": "/", "path": "/", "kind": "fixed"})];
    let mut entries: Vec<(String, String)> = Vec::new();
    let res = run(&["findmnt", "-J", "--real", "-o", "TARGET,SOURCE,FSTYPE"], 5000).await;
    let parsed = if res.timed_out || res.code != Some(0) {
        Err(if res.timed_out { "timed out".to_string() } else { format!("exited {}", fmt_exit_code(res.code)) })
    } else {
        serde_json::from_str::<Value>(&res.stdout).map_err(|e| e.to_string())
    };
    match parsed {
        Ok(v) => {
            for f in v["filesystems"].as_array().into_iter().flatten() {
                let text = |k: &str| match &f[k] {
                    Value::Null => String::new(),
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                entries.push((text("target"), text("source")));
            }
        }
        Err(why) => {
            warnings.push(format!("drives: findmnt failed ({why}), falling back to /proc/mounts"));
            match read("/proc/mounts") {
                Some(raw) => {
                    for line in raw.split('\n').filter(|l| !l.is_empty()) {
                        let parts: Vec<&str> = line.split(' ').collect();
                        entries.push((parts.get(1).unwrap_or(&"").to_string(), parts.first().unwrap_or(&"").to_string()));
                    }
                }
                None => {
                    warnings.push("drives: /proc/mounts read failed".into());
                    return drives;
                }
            }
        }
    }
    for (target, _) in entries {
        if target.is_empty() || target == "/" || !["/media/", "/run/media/", "/mnt/"].iter().any(|p| target.starts_with(p)) {
            continue;
        }
        let name = target.split('/').filter(|p| !p.is_empty()).next_back().unwrap_or(&target).to_string();
        drives.push(json!({"name": name, "path": target, "kind": "unknown"}));
    }
    drives
}

async fn linux_known_folders(home: &str, warnings: &mut Vec<String>) -> Vec<Value> {
    const FOLDERS: [(&str, &str, &str); 6] = [("desktop", "Desktop", "DESKTOP"), ("documents", "Documents", "DOCUMENTS"), ("downloads", "Downloads", "DOWNLOAD"), ("pictures", "Pictures", "PICTURES"), ("music", "Music", "MUSIC"), ("videos", "Videos", "VIDEOS")];
    let mut fallback: Option<HashMap<String, String>> = None;
    let mut out = Vec::new();
    for (key, name, xdg) in FOLDERS {
        let mut path: Option<String> = None;
        let res = run(&["xdg-user-dir", xdg], 3000).await;
        if !res.timed_out && res.code == Some(0) {
            let line = js_trim(&res.stdout);
            if !line.is_empty() && line != home {
                path = Some(line.to_string());
            }
        }
        if path.is_none() {
            if fallback.is_none() {
                let mut map = HashMap::new();
                match read(&format!("{home}/.config/user-dirs.dirs")) {
                    Some(raw) => {
                        static LINE: OnceLock<Regex> = OnceLock::new();
                        let re = LINE.get_or_init(|| Regex::new(r#"^XDG_(\w+)_DIR="(.+)"$"#).expect("pattern"));
                        for line in raw.split('\n') {
                            if let Some(m) = re.captures(line) {
                                map.insert(m[1].to_string(), m[2].replacen("$HOME", home, 1));
                            }
                        }
                    }
                    None => warnings.push(format!("knownFolders: user-dirs.dirs read failed (ENOENT: no such file or directory, open '{home}/.config/user-dirs.dirs')")),
                }
                fallback = Some(map);
            }
            path = fallback.as_ref().and_then(|m| m.get(xdg).cloned());
        }
        if let Some(path) = path {
            out.push(json!({"key": key, "name": name, "path": path}));
        }
    }
    out
}

fn linux_pinned(home: &str, warnings: &mut Vec<String>) -> Vec<Value> {
    let mut gtk: Vec<(String, String, &str)> = Vec::new();
    let mut found = false;
    for file in [format!("{home}/.config/gtk-3.0/bookmarks"), format!("{home}/.config/gtk-4.0/bookmarks")] {
        if let Some(raw) = read(&file) {
            found = true;
            static LINE: OnceLock<Regex> = OnceLock::new();
            let re = LINE.get_or_init(|| Regex::new(r"^file://(\S+)(?: (.*))?$").expect("pattern"));
            for line in raw.split('\n') {
                let line = js_trim(line);
                if line.is_empty() {
                    continue;
                }
                let Some(m) = re.captures(line) else { continue };
                let path = percent_decode(&m[1]);
                let name = m.get(2).filter(|n| !n.as_str().is_empty()).map(|n| percent_decode(n.as_str())).unwrap_or_else(|| path.split('/').filter(|p| !p.is_empty()).next_back().unwrap_or(&path).to_string());
                gtk.push((name, path, "gtk"));
            }
            break;
        }
    }
    if !found {
        warnings.push("pinned: no GTK bookmarks file found (gtk-3.0/gtk-4.0)".into());
    }
    let mut kde: Vec<(String, String, &str)> = Vec::new();
    match read(&format!("{home}/.local/share/user-places.xbel")) {
        Some(raw) => {
            static MARK: OnceLock<Regex> = OnceLock::new();
            let re = MARK.get_or_init(|| Regex::new(r#"<bookmark\s+href="file://(.*?)"[^>]*>[\s\S]*?<title>(.*?)</title>"#).expect("pattern"));
            for m in re.captures_iter(&raw) {
                kde.push((percent_decode(&m[2]), percent_decode(&m[1]), "kde"));
            }
        }
        None => warnings.push(format!("pinned: KDE user-places.xbel not found (ENOENT: no such file or directory, open '{home}/.local/share/user-places.xbel')")),
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (name, path, source) in gtk.into_iter().chain(kde) {
        if seen.insert(path.clone()) {
            out.push(json!({"name": name, "path": path, "source": source}));
        }
    }
    out
}

fn host_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

fn host_homedir() -> String {
    #[cfg(windows)]
    {
        if let Ok(p) = std::env::var("USERPROFILE") {
            if !p.is_empty() {
                return p;
            }
        }
        if let (Ok(drive), Ok(path)) = (std::env::var("HOMEDRIVE"), std::env::var("HOMEPATH")) {
            if !drive.is_empty() && !path.is_empty() {
                return format!("{drive}{path}");
            }
        }
        std::env::var("HOME")
            .ok()
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "C:\\".into())
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME")
            .ok()
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "/root".into())
    }
}

#[cfg(windows)]
fn host_hostname() -> String {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetComputerNameExW(name_type: u32, lp_buffer: *mut u16, n_size: *mut u32) -> i32;
    }
    const COMPUTER_NAME_DNS_HOSTNAME: u32 = 1;
    let mut len: u32 = 0;
    unsafe { GetComputerNameExW(COMPUTER_NAME_DNS_HOSTNAME, std::ptr::null_mut(), &mut len) };
    if len > 0 && len <= 4096 {
        let mut buf = vec![0u16; len as usize];
        let ok = unsafe { GetComputerNameExW(COMPUTER_NAME_DNS_HOSTNAME, buf.as_mut_ptr(), &mut len) };
        if ok != 0 {
            let n = (len as usize).min(buf.len());
            let name = String::from_utf16_lossy(&buf[..n])
                .trim_end_matches('\0')
                .to_string();
            if !name.is_empty() {
                return name;
            }
        }
    }
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

#[cfg(not(windows))]
fn host_hostname() -> String {
    #[cfg(target_os = "linux")]
    {
        read("/proc/sys/kernel/hostname")
            .map(|h| h.trim().to_string())
            .unwrap_or_default()
    }
    #[cfg(not(target_os = "linux"))]
    {
        rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned()
    }
}

async fn filter_existing_dirs<F, Fut>(items: Vec<Value>, is_dir: &F) -> Vec<Value>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let futs = items.into_iter().map(|item| async move {
        let p = item["path"].as_str().unwrap_or("").to_string();
        if !p.is_empty() && is_dir(p).await {
            Some(item)
        } else {
            None
        }
    });
    futures_util::future::join_all(futs).await.into_iter().flatten().collect()
}

async fn assemble_host_info<F, Fut>(
    platform: &'static str,
    home: String,
    hostname: String,
    drives: Vec<Value>,
    raw_known: Vec<Value>,
    raw_pinned: Vec<Value>,
    warnings: Vec<String>,
    is_dir: F,
) -> Value
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let sep = if platform == "win32" { "\\" } else { "/" };
    let known = filter_existing_dirs(raw_known, &is_dir).await;
    let norm = |p: &str| {
        if platform == "win32" {
            p.to_ascii_lowercase()
        } else {
            p.to_string()
        }
    };
    let known_paths: HashSet<String> = known
        .iter()
        .filter_map(|f| f["path"].as_str())
        .map(norm)
        .collect();
    let deduped_pins: Vec<Value> = raw_pinned
        .into_iter()
        .filter(|p| {
            p["path"]
                .as_str()
                .is_some_and(|path| !known_paths.contains(&norm(path)))
        })
        .collect();
    let pins = filter_existing_dirs(deduped_pins, &is_dir).await;
    json!({
        "platform": platform,
        "sep": sep,
        "homedir": home,
        "hostname": hostname,
        "drives": drives,
        "knownFolders": known,
        "pinned": pins,
        "warnings": warnings,
    })
}

async fn with_provider_timeout<F>(
    label: &str,
    timeout_ms: u64,
    fut: F,
) -> (Vec<Value>, Vec<String>)
where
    F: std::future::Future<Output = (Vec<Value>, Vec<String>)>,
{
    match tokio::time::timeout(Duration::from_millis(timeout_ms), fut).await {
        Ok(res) => res,
        Err(_) => (
            Vec::new(),
            vec![format!("{label}: provider timed out after {timeout_ms}ms")],
        ),
    }
}

/// TS `downloadsFolder` (`console-host-files.ts`, 62d8b6e2b): the OS's own answer first (a redirected or localised
/// Downloads), else `~/Downloads` when it is a folder. macOS has no lookup of its own in ppm-rs; TS's darwin list names
/// `~/Downloads` too, which is the fallback here.
pub(crate) async fn downloads_folder() -> Option<String> {
    let home = host_homedir();
    let mut warnings = Vec::new();
    let known = match host_platform() {
        "win32" => windows_known_folders(&mut warnings).await,
        "linux" => linux_known_folders(&home, &mut warnings).await,
        _ => Vec::new(),
    };
    let found = known.iter().find(|f| f["key"] == "downloads").and_then(|f| f["path"].as_str()).filter(|p| !p.is_empty());
    if let Some(path) = found {
        return Some(path.to_string());
    }
    let fallback = std::path::Path::new(&home).join("Downloads");
    tokio::fs::metadata(&fallback).await.ok().filter(|m| m.is_dir()).map(|_| fallback.to_string_lossy().into_owned())
}

async fn build_host() -> Value {
    let platform = host_platform();
    let home = host_homedir();
    let hostname = host_hostname();
    let (drives, raw_known, raw_pinned, warnings) = match platform {
        "win32" => {
            let (d, k, p) = tokio::join!(
                with_provider_timeout("drives", HOST_PROVIDER_TIMEOUT_MS, async {
                    let mut w = Vec::new();
                    let out = windows_drives(&mut w).await;
                    (out, w)
                }),
                with_provider_timeout("knownFolders", HOST_PROVIDER_TIMEOUT_MS, async {
                    let mut w = Vec::new();
                    let out = windows_known_folders(&mut w).await;
                    (out, w)
                }),
                with_provider_timeout("pinned", HOST_PROVIDER_TIMEOUT_MS, async {
                    let mut w = Vec::new();
                    let out = windows_quick_access_pinned(&mut w).await;
                    (out, w)
                }),
            );
            let mut warnings = d.1;
            warnings.extend(k.1);
            warnings.extend(p.1);
            (d.0, k.0, p.0, warnings)
        }
        _ => {
            let mut warnings = Vec::new();
            let drives = linux_drives(&mut warnings).await;
            let known = linux_known_folders(&home, &mut warnings).await;
            let pins = linux_pinned(&home, &mut warnings);
            (drives, known, pins, warnings)
        }
    };
    assemble_host_info(platform, home, hostname, drives, raw_known, raw_pinned, warnings, is_directory_async).await
}

/// Cached for 60 s; `?refresh=true` rebuilds, but at most once in 5 s.
async fn host(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let refresh = q.get("refresh").is_some_and(|v| v == "true");
    ok(cached_host_info(refresh).await)
}

async fn cached_host_info(refresh: bool) -> Value {
    let mut cache = host_cache().lock().await;
    if let Some(c) = cache.as_ref() {
        if (!refresh && c.expires > Instant::now()) || (refresh && c.built.elapsed() < Duration::from_secs(5)) {
            return c.info.clone();
        }
    }
    let info = build_host().await;
    *cache = Some(HostCache { info: info.clone(), expires: Instant::now() + Duration::from_secs(60), built: Instant::now() });
    info
}

/// The host's mounted drives (`name`, `path`, `kind`), sharing the 60 s host-info cache.
pub(crate) async fn host_drives() -> Vec<Value> {
    cached_host_info(false)
        .await
        .get("drives")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

// ---- an app's icon

#[cfg(not(target_os = "macos"))] // macOS reads bundle icons (`darwin_collect::apps`)
struct DesktopEntry {
    icon: Option<String>,
}

#[cfg(not(target_os = "macos"))]
fn parse_desktop_entry(text: &str) -> Option<DesktopEntry> {
    let mut fields: HashMap<String, String> = HashMap::new();
    let mut in_group = false;
    for raw in text.split('\n') {
        let line = js_trim(raw);
        if line.starts_with('[') {
            in_group = line == "[Desktop Entry]";
            continue;
        }
        if !in_group || line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(eq) = line.find('=').filter(|i| *i > 0) else { continue };
        let key = js_trim(&line[..eq]);
        if key.contains('[') {
            continue;
        }
        fields.entry(key.to_string()).or_insert_with(|| js_trim(&line[eq + 1..]).to_string());
    }
    if fields.get("Type").map(String::as_str) != Some("Application") || fields.get("Hidden").map(String::as_str) == Some("true") {
        return None;
    }
    if fields.get("Name").map_or("", |n| js_trim(n)).is_empty() {
        return None;
    }
    Some(DesktopEntry { icon: fields.get("Icon").map(|i| js_trim(i).to_string()).filter(|i| !i.is_empty()) })
}

#[cfg(not(target_os = "macos"))]
fn data_dirs() -> (String, Vec<String>, String) {
    let home = std::env::var("HOME").ok().unwrap_or_else(|| "/root".into());
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let data_home = env("XDG_DATA_HOME").unwrap_or_else(|| format!("{home}/.local/share"));
    let dirs = env("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into()).split(':').filter(|d| !d.is_empty()).map(str::to_string).collect();
    (data_home, dirs, home)
}

#[cfg(not(target_os = "macos"))]
fn desktop_entries() -> &'static HashMap<String, DesktopEntry> {
    static ENTRIES: OnceLock<HashMap<String, DesktopEntry>> = OnceLock::new();
    ENTRIES.get_or_init(|| {
        let (data_home, dirs, _) = data_dirs();
        let mut seen = HashSet::new();
        let mut entries = HashMap::new();
        for base in std::iter::once(data_home).chain(dirs) {
            let dir = format!("{base}/applications");
            if !seen.insert(dir.clone()) {
                continue;
            }
            for file in list(&dir).unwrap_or_default() {
                let Some(id) = file.strip_suffix(".desktop") else { continue };
                if entries.contains_key(id) {
                    continue;
                }
                if let Some(entry) = read(&format!("{dir}/{file}")).and_then(|t| parse_desktop_entry(&t)) {
                    entries.insert(id.to_string(), entry);
                }
            }
        }
        entries
    })
}

#[cfg(not(target_os = "macos"))]
const ICON_EXTENSIONS: [&str; 3] = [".svg", ".png", ".xpm"];

#[cfg(not(target_os = "macos"))]
fn icon_index() -> &'static HashMap<String, String> {
    static INDEX: OnceLock<HashMap<String, String>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let (data_home, dirs, home) = data_dirs();
        let mut roots = vec![format!("{home}/.icons"), format!("{data_home}/icons")];
        roots.extend(dirs.iter().map(|d| format!("{d}/icons")));
        roots.extend(dirs.iter().map(|d| format!("{d}/pixmaps")));
        let mut seen = HashSet::new();
        roots.retain(|r| seen.insert(r.clone()));
        let mut index = HashMap::new();
        let mut rank: HashMap<String, usize> = HashMap::new();
        fn walk(dir: &str, depth: usize, order: usize, index: &mut HashMap<String, String>, rank: &mut HashMap<String, usize>) {
            if depth > 5 {
                return;
            }
            let Some(names) = list(dir) else { return };
            for name in names {
                let path = format!("{dir}/{name}");
                let dot = name.rfind('.');
                let ext = dot.filter(|d| *d > 0).map_or("", |d| &name[d..]);
                let Some(ext_rank) = ICON_EXTENSIONS.iter().position(|e| *e == ext) else {
                    walk(&path, depth + 1, order, index, rank);
                    continue;
                };
                let base = name[..dot.unwrap_or(0)].to_string();
                let score = order * 10 + ext_rank;
                if rank.get(&base).is_none_or(|previous| score < *previous) {
                    rank.insert(base.clone(), score);
                    index.insert(base, path);
                }
            }
        }
        for (order, root) in roots.iter().enumerate() {
            walk(root, 0, order, &mut index, &mut rank);
        }
        index
    })
}

#[cfg(not(target_os = "macos"))]
fn image_extension(path: &str) -> Option<String> {
    let dot = path.rfind('.').filter(|d| *d > 0)?;
    let ext = path[dot..].to_lowercase();
    ICON_EXTENSIONS.contains(&ext.as_str()).then_some(ext)
}

#[cfg(not(target_os = "macos"))]
fn resolve_icon(icon: Option<&str>) -> Option<String> {
    let icon = icon?;
    if icon.starts_with('/') {
        return (image_extension(icon).is_some() && std::path::Path::new(icon).exists()).then(|| icon.to_string());
    }
    let stem = match icon.rfind('.') {
        Some(d) if d > 0 && ICON_EXTENSIONS.contains(&&icon[d..]) => &icon[..d],
        _ => icon,
    };
    let index = icon_index();
    index.get(stem).or_else(|| index.get(icon)).cloned()
}

/// macOS: the bundle's icon, converted to PNG once and cached under the PPM home (`app-icons-darwin.ts`).
#[cfg(target_os = "macos")]
async fn app_icon(Path(id): Path<String>) -> Response {
    let found = tokio::task::spawn_blocking(move || {
        let home = crate::storage::resolve_data_home().ok()?.0;
        let png = crate::metrics_full::darwin_collect::apps::native::icon_png(&id, &home)?;
        std::fs::read(png).ok()
    })
    .await
    .ok()
    .flatten();
    let Some(bytes) = found else { return failure(StatusCode::NOT_FOUND, "No icon for that app").into_response() };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, "image/png".parse().expect("type"));
    headers.insert(header::CACHE_CONTROL, "public, max-age=86400".parse().expect("cache"));
    (headers, bytes).into_response()
}

#[cfg(not(target_os = "macos"))]
async fn app_icon(Path(id): Path<String>) -> Response {
    let found = tokio::task::spawn_blocking(move || {
        if id.is_empty() || id.contains('/') || id.contains("..") {
            return None;
        }
        let path = resolve_icon(desktop_entries().get(&id)?.icon.as_deref())?;
        std::fs::read(&path).ok().map(|bytes| (path, bytes))
    })
    .await
    .ok()
    .flatten();
    let Some((path, bytes)) = found else { return failure(StatusCode::NOT_FOUND, "No icon for that app").into_response() };
    let mime = match image_extension(&path).as_deref() {
        Some(".svg") => "image/svg+xml",
        Some(".png") => "image/png",
        Some(".xpm") => "image/x-xpixmap",
        _ => "application/octet-stream",
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, mime.parse().expect("type"));
    headers.insert(header::CACHE_CONTROL, "public, max-age=86400".parse().expect("cache"));
    (headers, bytes).into_response()
}

// ---- services

const ACTIONS: [&str; 5] = ["start", "stop", "restart", "enable", "disable"];
const CRITICAL: [&str; 9] = ["-.mount", "dbus.service", "dbus.socket", "dbus-broker.service", "systemd-journald.service", "systemd-journald.socket", "systemd-logind.service", "systemd-udevd.service", "init.scope"];

fn plausible_unit(unit: &str) -> bool {
    static SUFFIX: OnceLock<Regex> = OnceLock::new();
    let suffix = SUFFIX.get_or_init(|| Regex::new(r"\.[a-z]+$").expect("pattern"));
    !unit.is_empty() && unit.encode_utf16().count() <= 256 && !unit.chars().any(|c| c.is_whitespace() || c == '/') && suffix.is_match(unit)
}

fn failure_text(r: &Run) -> String {
    if r.timed_out {
        return "timed out".into();
    }
    let (err, out) = (js_trim(&r.stderr), js_trim(&r.stdout));
    if !err.is_empty() {
        err.to_string()
    } else if !out.is_empty() {
        out.to_string()
    } else {
        format!("exited {}", r.code.map_or("null".to_string(), |c| c.to_string()))
    }
}

fn systemctl(scope: &str, args: &[&str]) -> Vec<String> {
    let mut argv = vec!["systemctl".to_string()];
    if scope == "user" {
        argv.push("--user".into());
    }
    argv.extend(args.iter().map(|a| a.to_string()));
    argv
}

async fn exec(argv: &[String], timeout_ms: u64) -> Run {
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    run(&refs, timeout_ms).await
}

/// The unit names on this process's own cgroup path (services, scopes and sockets), innermost last.
fn self_chain() -> Vec<String> {
    let Some(cgroup) = read("/proc/self/cgroup") else { return vec![] };
    for line in cgroup.split('\n') {
        let Some(first) = line.find(':') else { continue };
        let Some(second) = line[first + 1..].find(':').map(|i| i + first + 1) else { continue };
        let controllers = &line[first + 1..second];
        if controllers.is_empty() || controllers == "name=systemd" {
            let path = js_trim(&line[second + 1..]);
            if path.is_empty() {
                return vec![];
            }
            return path.split('/').filter(|p| p.ends_with(".service") || p.ends_with(".scope") || p.ends_with(".socket")).map(str::to_string).collect();
        }
    }
    vec![]
}

/// Every action this unit refuses, with the reason shown to the user.
fn refusals(unit: &str) -> Map<String, Value> {
    let mut out = Map::new();
    let chain = self_chain();
    let reason = if chain.iter().any(|c| c == unit) {
        Some(if chain.last().is_some_and(|l| l == unit) { format!("{unit} is PPM itself — stopping it would end this session") } else { format!("{unit} is the manager PPM runs under — stopping it would end this session") })
    } else if CRITICAL.contains(&unit) {
        Some(format!("{unit} is required by the system — PPM will not stop it"))
    } else {
        None
    };
    if let Some(reason) = reason {
        for action in ["stop", "restart", "disable"] {
            out.insert(action.into(), json!(reason));
        }
    }
    out
}

struct Row {
    unit: String,
    load: String,
    active: String,
    sub: String,
    description: String,
}

fn parse_list_units(stdout: &str) -> Vec<Row> {
    static BULLET: OnceLock<Regex> = OnceLock::new();
    let bullet = BULLET.get_or_init(|| Regex::new(r"^[●○×→*]\s+").expect("pattern"));
    let mut rows = Vec::new();
    for line in stdout.split('\n') {
        let trimmed = js_trim(line);
        let cleaned = bullet.replace(trimmed, "");
        if cleaned.is_empty() {
            continue;
        }
        let parts: Vec<&str> = cleaned.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        rows.push(Row { unit: parts[0].into(), load: parts[1].into(), active: parts[2].into(), sub: parts[3].into(), description: parts[4..].join(" ") });
    }
    rows
}

fn parse_block(block: &str) -> HashMap<String, String> {
    let mut record = HashMap::new();
    for line in block.split('\n') {
        if let Some(eq) = line.find('=').filter(|i| *i > 0) {
            record.insert(line[..eq].to_string(), line[eq + 1..].to_string());
        }
    }
    record
}

fn parse_records(stdout: &str) -> HashMap<String, HashMap<String, String>> {
    static GAP: OnceLock<Regex> = OnceLock::new();
    let gap = GAP.get_or_init(|| Regex::new(r"\n[ \t]*\n").expect("pattern"));
    let mut by_id = HashMap::new();
    for block in gap.split(stdout) {
        let record = parse_block(block);
        if let Some(id) = record.get("Id").filter(|i| !i.is_empty()) {
            by_id.insert(id.clone(), record.clone());
        }
    }
    by_id
}

fn service_info(row: &Row, scope: &str, show: Option<&HashMap<String, String>>) -> Map<String, Value> {
    let get = |k: &str| show.and_then(|s| s.get(k)).cloned();
    let active = get("ActiveState").filter(|v| !v.is_empty()).unwrap_or_else(|| row.active.clone());
    let sub = get("SubState").filter(|v| !v.is_empty()).unwrap_or_else(|| row.sub.clone());
    let file_state = get("UnitFileState").unwrap_or_default();
    let pid = get("MainPID").unwrap_or_else(|| "0".into());
    let pid = if js_trim(&pid).is_empty() { Some(0.0) } else { pid.parse::<f64>().ok() };
    let description = if row.description.is_empty() { get("Description").unwrap_or_default() } else { row.description.clone() };
    let mut out = Map::new();
    out.insert("unit".into(), json!(row.unit));
    out.insert("scope".into(), json!(scope));
    out.insert("description".into(), json!(description));
    out.insert("activeState".into(), json!(active));
    out.insert("subState".into(), json!(sub));
    out.insert("unitFileState".into(), if file_state.is_empty() { Value::Null } else { json!(file_state) });
    out.insert("running".into(), json!(active == "active"));
    out.insert("failed".into(), json!(active == "failed"));
    out.insert("enabled".into(), json!(file_state == "enabled"));
    out.insert("mainPid".into(), pid.filter(|p| *p > 0.0).map_or(Value::Null, num));
    let refused = refusals(&row.unit);
    if !refused.is_empty() {
        out.insert("refused".into(), Value::Object(refused));
    }
    out
}

const SHOW_PROPERTIES: &str = "Id,Description,LoadState,ActiveState,SubState,UnitFileState,MainPID";
const SHOW_DETAIL_PROPERTIES: &str = "Id,Description,LoadState,ActiveState,SubState,UnitFileState,MainPID,User,Group,FragmentPath";

async fn list_scope(scope: &'static str) -> (Vec<Value>, Vec<String>, bool) {
    let list = exec(&systemctl(scope, &["list-units", "--type=service,socket,mount", "--all", "--no-legend", "--plain", "--no-pager"]), 10_000).await;
    if list.timed_out || list.code != Some(0) {
        return (vec![], vec![format!("{scope} services unavailable: {}", failure_text(&list))], false);
    }
    let rows: Vec<Row> = parse_list_units(&list.stdout).into_iter().filter(|r| [".service", ".socket", ".mount"].iter().any(|s| r.unit.ends_with(s)) && r.load != "not-found").collect();
    if rows.is_empty() {
        return (vec![], vec![], true);
    }
    let property = format!("--property={SHOW_PROPERTIES}");
    let mut args: Vec<&str> = vec!["show", &property, "--no-pager", "--"];
    args.extend(rows.iter().map(|r| r.unit.as_str()));
    let show = exec(&systemctl(scope, &args), 10_000).await;
    let mut warnings = Vec::new();
    let mut by_id = HashMap::new();
    if show.timed_out || show.code != Some(0) {
        warnings.push(format!("{scope} service details unavailable: {}", failure_text(&show)));
    } else {
        by_id = parse_records(&show.stdout);
    }
    (rows.iter().map(|r| Value::Object(service_info(r, scope, by_id.get(&r.unit)))).collect(), warnings, true)
}

async fn services() -> Json<Value> {
    let ((a, wa, oa), (b, wb, ob)) = tokio::join!(list_scope("system"), list_scope("user"));
    ok(json!({"supported": oa || ob, "manager": "systemd", "services": a.into_iter().chain(b).collect::<Vec<_>>(), "warnings": wa.into_iter().chain(wb).collect::<Vec<_>>()}))
}

fn journal_lines(stdout: &str) -> Vec<Value> {
    let mut lines = Vec::new();
    for raw in stdout.split('\n') {
        if js_trim(raw).is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(raw) else { continue };
        let message = match &record["MESSAGE"] {
            Value::String(s) => s.clone(),
            Value::Array(items) => String::from_utf8_lossy(&items.iter().filter_map(|n| n.as_f64().filter(|n| (0.0..=255.0).contains(n)).map(|n| n as u8)).collect::<Vec<u8>>()).into_owned(),
            _ => continue,
        };
        let micros = match &record["__REALTIME_TIMESTAMP"] {
            Value::String(s) if js_trim(s).is_empty() => Some(0.0),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            Value::Number(n) => n.as_f64(),
            _ => None,
        };
        lines.push(json!({"ts": micros.filter(|m| m.is_finite()).map_or(0.0, |m| (m / 1000.0).round()), "message": message}));
    }
    lines
}

fn bad_scope(scope: &str) -> Option<(StatusCode, Json<Value>)> {
    (scope != "system" && scope != "user").then(|| failure(StatusCode::BAD_REQUEST, "Scope must be system or user"))
}

async fn service_details(Path((scope, unit)): Path<(String, String)>) -> (StatusCode, Json<Value>) {
    if let Some(refused) = bad_scope(&scope) {
        return refused;
    }
    if !plausible_unit(&unit) {
        return failure(StatusCode::BAD_REQUEST, "Not a unit name");
    }
    let property = format!("--property={SHOW_DETAIL_PROPERTIES}");
    let show = exec(&systemctl(&scope, &["show", &property, "--no-pager", "--", &unit]), 10_000).await;
    let missing = || failure(StatusCode::NOT_FOUND, format!("No unit named {unit}"));
    if show.timed_out || show.code != Some(0) {
        return missing();
    }
    let record = parse_block(&show.stdout);
    let id = record.get("Id").cloned().unwrap_or_default();
    if id.is_empty() || record.get("LoadState").is_some_and(|l| l == "not-found") {
        return missing();
    }
    let get = |k: &str| record.get(k).cloned().unwrap_or_default();
    let row = Row { unit: id.clone(), load: get("LoadState"), active: get("ActiveState"), sub: get("SubState"), description: get("Description") };
    let mut info = service_info(&row, &scope, Some(&record));
    let or_null = |v: String| if v.is_empty() { Value::Null } else { json!(v) };
    info.insert("user".into(), or_null(get("User")));
    info.insert("group".into(), or_null(get("Group")));
    info.insert("fragmentPath".into(), or_null(get("FragmentPath")));
    let mut argv = vec!["journalctl".to_string()];
    if scope == "user" {
        argv.push("--user".into());
    }
    argv.extend([format!("--unit={id}"), "--boot".into(), "--lines=200".into(), "--no-pager".into(), "--output=json".into(), "--output-fields=MESSAGE".into()]);
    let log = exec(&argv, 10_000).await;
    let logs = if log.timed_out || js_trim(&log.stdout).is_empty() { vec![] } else { journal_lines(&log.stdout) };
    info.insert("logs".into(), json!(logs));
    (StatusCode::OK, ok(Value::Object(info)))
}

async fn service_action(headers: HeaderMap, Path((scope, unit, action)): Path<(String, String, String)>) -> (StatusCode, Json<Value>) {
    let content_type = headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !content_type.to_lowercase().starts_with("application/json") {
        return failure(StatusCode::BAD_REQUEST, "Content-Type must be application/json");
    }
    if headers.get("x-ppm-request").and_then(|v| v.to_str().ok()) != Some("1") {
        return failure(StatusCode::BAD_REQUEST, "Missing X-PPM-Request header");
    }
    if let Some(refused) = bad_scope(&scope) {
        return refused;
    }
    if !plausible_unit(&unit) {
        return failure(StatusCode::BAD_REQUEST, "Not a unit name");
    }
    if !ACTIONS.contains(&action.as_str()) {
        return failure(StatusCode::BAD_REQUEST, format!("Action must be one of {}", ACTIONS.join("|")));
    }
    if let Some(reason) = refusals(&unit).get(&action).and_then(Value::as_str) {
        return failure(StatusCode::FORBIDDEN, reason);
    }
    let result = exec(&systemctl(&scope, &["--no-ask-password", &action, "--no-pager", "--", &unit]), 20_000).await;
    if result.timed_out || result.code != Some(0) {
        let text = failure_text(&result);
        let message = if text.to_lowercase().contains("interactive authentication required") {
            if scope == "system" { "systemd refused: PPM does not run as root, so system units cannot be changed from here".to_string() } else { "systemd refused: this action needs an authentication PPM cannot provide".to_string() }
        } else {
            text
        };
        return failure(StatusCode::INTERNAL_SERVER_ERROR, message);
    }
    (StatusCode::OK, ok(json!({"unit": unit, "scope": scope, "action": action})))
}

#[allow(dead_code)]
fn unused(_: Failure) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn ok_run(stdout: &str) -> Run {
        Run {
            stdout: stdout.to_string(),
            stderr: String::new(),
            code: Some(0),
            timed_out: false,
        }
    }

    #[tokio::test]
    async fn windows_drives_merges_cim_kinds_labels_and_skips_confirmed_letters() {
        let cim = ok_run(
            "\u{feff}[\
                {\"DeviceID\":\"C:\",\"DriveType\":3,\"VolumeName\":\"System\"},\
                {\"DeviceID\":\"D:\",\"DriveType\":2,\"VolumeName\":\"\"},\
                {\"DeviceID\":\"Z:\",\"DriveType\":4,\"VolumeName\":\"Share\"},\
                {\"DeviceID\":\"E:\",\"DriveType\":5,\"VolumeName\":null}\
            ]",
        );
        let mut warnings = Vec::new();
        let probed = Arc::new(Mutex::new(Vec::<char>::new()));
        let probed_clone = Arc::clone(&probed);
        let drives = windows_drives_with(cim, &mut warnings, move |letter| {
            let probed = Arc::clone(&probed_clone);
            async move {
                probed.lock().unwrap().push(letter);
                letter == 'M'
            }
        })
        .await;

        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        let probed_letters = probed.lock().unwrap();
        assert!(!probed_letters.contains(&'C'));
        assert!(!probed_letters.contains(&'D'));
        assert!(!probed_letters.contains(&'E'));
        assert!(!probed_letters.contains(&'Z'));
        assert!(probed_letters.contains(&'M'));

        assert_eq!(drives.len(), 5);
        assert_eq!(drives[0], json!({"name": "C:", "path": "C:\\", "kind": "fixed", "label": "System"}));
        assert_eq!(drives[1], json!({"name": "D:", "path": "D:\\", "kind": "removable"}));
        assert_eq!(drives[2], json!({"name": "Z:", "path": "Z:\\", "kind": "network", "label": "Share"}));
        assert_eq!(drives[3], json!({"name": "E:", "path": "E:\\", "kind": "unknown"}));
        assert_eq!(drives[4], json!({"name": "M:", "path": "M:\\", "kind": "unknown"}));
    }

    #[tokio::test]
    async fn windows_drives_handles_single_cim_object_and_falls_back_when_cim_fails() {
        // Single-object JSON from ConvertTo-Json when only one logical disk exists.
        let single = ok_run("{\"DeviceID\":\"C:\",\"DriveType\":3,\"VolumeName\":\"OS\"}");
        let mut warnings = Vec::new();
        let drives = windows_drives_with(single, &mut warnings, |_| async { false }).await;
        assert!(warnings.is_empty());
        assert_eq!(drives, vec![json!({"name": "C:", "path": "C:\\", "kind": "fixed", "label": "OS"})]);

        // CIM timeout falls back to probing all 26 letters and records warning.
        let timed_out = Run {
            stdout: String::new(),
            stderr: String::new(),
            code: None,
            timed_out: true,
        };
        let mut warnings = Vec::new();
        let probe_count = Arc::new(AtomicUsize::new(0));
        let count_ref = Arc::clone(&probe_count);
        let drives = windows_drives_with(timed_out, &mut warnings, move |letter| {
            let c = Arc::clone(&count_ref);
            async move {
                c.fetch_add(1, Ordering::Relaxed);
                letter == 'C' || letter == 'F'
            }
        })
        .await;
        assert_eq!(probe_count.load(Ordering::Relaxed), 26);
        assert_eq!(
            warnings,
            vec!["drives: Get-CimInstance Win32_LogicalDisk timed out, drive kind unknown"]
        );
        assert_eq!(
            drives,
            vec![
                json!({"name": "C:", "path": "C:\\", "kind": "unknown"}),
                json!({"name": "F:", "path": "F:\\", "kind": "unknown"}),
            ]
        );

        // Bad JSON warning + exit code warning.
        let mut w_bad = Vec::new();
        let (_, _, ok_bad) = parse_windows_cim_drives(&ok_run("{not-json"), &mut w_bad);
        assert!(!ok_bad);
        assert!(w_bad[0].starts_with("drives: Get-CimInstance Win32_LogicalDisk failed ("));

        let mut w_exit = Vec::new();
        let failed = Run {
            stdout: String::new(),
            stderr: "denied".into(),
            code: Some(1),
            timed_out: false,
        };
        let (_, _, ok_exit) = parse_windows_cim_drives(&failed, &mut w_exit);
        assert!(!ok_exit);
        assert_eq!(
            w_exit,
            vec!["drives: Get-CimInstance Win32_LogicalDisk exited 1, drive kind unknown"]
        );
    }

    #[test]
    fn windows_known_folders_parses_ordered_entries_and_warnings() {
        let ps = ok_run(
            "\u{feff}{\
                \"downloads\":\"C:\\\\Users\\\\alice\\\\Downloads\",\
                \"desktop\":\"C:\\\\Users\\\\alice\\\\OneDrive\\\\Desktop\",\
                \"documents\":\"C:\\\\Users\\\\alice\\\\Documents\",\
                \"pictures\":\"\",\
                \"music\":null,\
                \"videos\":\"D:\\\\Videos\"\
            }",
        );
        let mut warnings = Vec::new();
        let folders = parse_windows_known_folders(&ps, &mut warnings);
        assert!(warnings.is_empty());
        assert_eq!(
            folders,
            vec![
                json!({"key": "desktop", "name": "Desktop", "path": "C:\\Users\\alice\\OneDrive\\Desktop"}),
                json!({"key": "documents", "name": "Documents", "path": "C:\\Users\\alice\\Documents"}),
                json!({"key": "videos", "name": "Videos", "path": "D:\\Videos"}),
                json!({"key": "downloads", "name": "Downloads", "path": "C:\\Users\\alice\\Downloads"}),
            ]
        );

        let mut w_to = Vec::new();
        assert!(parse_windows_known_folders(
            &Run { stdout: String::new(), stderr: String::new(), code: None, timed_out: true },
            &mut w_to,
        )
        .is_empty());
        assert_eq!(w_to, vec!["knownFolders: PowerShell timed out"]);

        let mut w_code = Vec::new();
        assert!(parse_windows_known_folders(
            &Run { stdout: String::new(), stderr: String::new(), code: Some(2), timed_out: false },
            &mut w_code,
        )
        .is_empty());
        assert_eq!(w_code, vec!["knownFolders: PowerShell exited 2"]);

        let mut w_json = Vec::new();
        assert!(parse_windows_known_folders(&ok_run("not json"), &mut w_json).is_empty());
        assert!(w_json[0].starts_with("knownFolders: PowerShell failed ("));
    }

    #[tokio::test]
    async fn windows_quick_access_filters_unpinned_archives_and_stale_entries() {
        let ps = ok_run(
            "[\
                null,\
                {\"Name\":\"Projects\",\"Path\":\"C:\\\\Users\\\\alice\\\\Projects\",\"Pinned\":true},\
                {\"Name\":\"FrequentOnly\",\"Path\":\"C:\\\\Temp\",\"Pinned\":false},\
                {\"Name\":\"StringTrue\",\"Path\":\"D:\\\\Work\",\"Pinned\":\"True\"},\
                {\"Name\":\"ZipArchive\",\"Path\":\"C:\\\\Users\\\\alice\\\\bundle.zip\",\"Pinned\":true},\
                {\"Name\":\"StaleDir\",\"Path\":\"C:\\\\Users\\\\alice\\\\Deleted\",\"Pinned\":\"true\"},\
                {\"Name\":\"DupCase\",\"Path\":\"c:\\\\users\\\\alice\\\\projects\",\"Pinned\":true}\
            ]",
        );
        let mut warnings = Vec::new();
        let existing: HashSet<&str> = HashSet::from([
            "C:\\Users\\alice\\Projects",
            "D:\\Work",
        ]);
        let pinned = windows_quick_access_pinned_with(ps, &mut warnings, |p| {
            let ok = existing.contains(p.as_str());
            async move { ok }
        })
        .await;
        assert!(warnings.is_empty());
        assert_eq!(
            pinned,
            vec![
                json!({"name": "Projects", "path": "C:\\Users\\alice\\Projects", "source": "quick-access"}),
                json!({"name": "StringTrue", "path": "D:\\Work", "source": "quick-access"}),
            ]
        );

        // Single object unwrap + failure warnings.
        let mut w_single = Vec::new();
        let single = windows_quick_access_pinned_with(
            ok_run("{\"Name\":\"Solo\",\"Path\":\"E:\\\\Solo\",\"Pinned\":true}"),
            &mut w_single,
            |_| async { true },
        )
        .await;
        assert!(w_single.is_empty());
        assert_eq!(
            single,
            vec![json!({"name": "Solo", "path": "E:\\Solo", "source": "quick-access"})]
        );

        let mut w_err = Vec::new();
        assert!(parse_windows_quick_access_candidates(&ok_run("{"), &mut w_err).is_empty());
        assert!(w_err[0].starts_with("pinned: Quick Access JSON parse failed ("));

        let mut w_to = Vec::new();
        assert!(parse_windows_quick_access_candidates(
            &Run { stdout: String::new(), stderr: String::new(), code: None, timed_out: true },
            &mut w_to,
        )
        .is_empty());
        assert_eq!(w_to, vec!["pinned: Quick Access timed out"]);
    }

    #[tokio::test]
    async fn assemble_host_info_win32_sets_sep_dedups_case_insensitively_and_filters_missing() {
        let drives = vec![json!({"name": "C:", "path": "C:\\", "kind": "fixed", "label": "OS"})];
        let known = vec![
            json!({"key": "desktop", "name": "Desktop", "path": "C:\\Users\\Alice\\Desktop"}),
            json!({"key": "music", "name": "Music", "path": "C:\\Users\\Alice\\MissingMusic"}),
        ];
        let pinned = vec![
            // Matches known folder with different casing -> deduplicated on win32.
            json!({"name": "Desktop", "path": "c:\\users\\alice\\desktop", "source": "quick-access"}),
            json!({"name": "Projects", "path": "D:\\Projects", "source": "quick-access"}),
            json!({"name": "Gone", "path": "D:\\Gone", "source": "quick-access"}),
        ];
        let existing: HashSet<&str> = HashSet::from([
            "C:\\Users\\Alice\\Desktop",
            "D:\\Projects",
        ]);
        let info = assemble_host_info(
            "win32",
            "C:\\Users\\Alice".into(),
            "WORKSTATION".into(),
            drives,
            known,
            pinned,
            vec!["w1".into()],
            |p| {
                let ok = existing.contains(p.as_str());
                async move { ok }
            },
        )
        .await;

        assert_eq!(info["platform"], "win32");
        assert_eq!(info["sep"], "\\");
        assert_eq!(info["homedir"], "C:\\Users\\Alice");
        assert_eq!(info["hostname"], "WORKSTATION");
        assert_eq!(info["drives"].as_array().unwrap().len(), 1);
        assert_eq!(
            info["knownFolders"],
            json!([{"key": "desktop", "name": "Desktop", "path": "C:\\Users\\Alice\\Desktop"}])
        );
        assert_eq!(
            info["pinned"],
            json!([{"name": "Projects", "path": "D:\\Projects", "source": "quick-access"}])
        );
        assert_eq!(info["warnings"], json!(["w1"]));
    }

    #[tokio::test]
    async fn with_provider_timeout_bounds_hung_provider_and_records_warning() {
        let (out, warnings) = with_provider_timeout("drives", 20, async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            (vec![json!({"name": "C:"})], Vec::new())
        })
        .await;
        assert!(out.is_empty());
        assert_eq!(warnings, vec!["drives: provider timed out after 20ms"]);
    }
}
