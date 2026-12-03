//! Linux full-tier device, GPU, fan, CPU live, NVIDIA, and desktop Apps collectors.
//!
//! Direct port of TS `src/services/system-metrics/`:
//! `disk-devices-linux.ts`, `net-devices-linux.ts`, `fans-linux.ts`,
//! `cpu-details-linux.ts` (live), `gpu-devices-linux.ts` (live),
//! `gpu-collector-nvidia.ts`, `gpu-process-memory-nvidia.ts`,
//! `device-collector-linux.ts`, and `src/services/system-services/`:
//! `apps-linux.ts`, `app-cgroup-linux.ts`, `desktop-entry.ts`.

use crate::basic::appearance::js_trim;
use crate::basic::system_info::hardware_linux::{
    gpu_name, json_num, js_round, list_disk_devices, list_gpu_cards, list_net_interfaces,
    read_attr, read_number, round1, round2, GpuCard, LinuxFs, DRM_DIR, SYS_BLOCK, SYS_NET,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;

const SECTOR_BYTES: f64 = 512.0;
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const HWMON_DIR: &str = "/sys/class/hwmon";
const SYS_CPU: &str = "/sys/devices/system/cpu";
const RAPL_DIR: &str = "/sys/class/powercap";
const PWM_MAX: f64 = 255.0;
const IFF_UP: u64 = 0x1;
const PACKAGE_SENSORS: [&str; 3] = ["coretemp", "k10temp", "zenpower"];
const DESKTOP_SUFFIX: &str = ".desktop";
const PERCENT_SENTINEL: &str = " PPM_PCT ";

pub(crate) const NVIDIA_SMI_ARGV: [&str; 3] = [
    "nvidia-smi",
    "--query-gpu=name,utilization.gpu,memory.used,memory.total",
    "--format=csv,noheader,nounits",
];
pub(crate) const NVIDIA_COMPUTE_APPS_ARGV: [&str; 3] = [
    "nvidia-smi",
    "--query-compute-apps=pid,used_memory",
    "--format=csv,noheader,nounits",
];
const NVIDIA_TIMEOUT_MS: u64 = 3000;
const NVIDIA_MAX_FAILURES: u32 = 3;

fn saturating_delta(next: f64, prev: f64) -> f64 {
    if next > prev {
        next - prev
    } else {
        0.0
    }
}

fn clamp_percent(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    round1(v.clamp(0.0, 100.0))
}

fn bytes_to_mb(bytes: Option<f64>) -> Option<f64> {
    let b = bytes?;
    (b.is_finite() && b >= 0.0).then(|| js_round(b / BYTES_PER_MIB))
}

fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| b.cmp(a))
}

// ---- per-disk live metrics (`disk-devices-linux.ts`)

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DiskSample {
    pub at_sec: f64,
    pub read_ios: f64,
    pub read_sectors: f64,
    pub read_ticks: f64,
    pub write_ios: f64,
    pub write_sectors: f64,
    pub write_ticks: f64,
    pub io_ticks: f64,
    pub discard_ios: f64,
    pub discard_ticks: f64,
    pub flush_ios: f64,
    pub flush_ticks: f64,
}

pub(crate) fn parse_disk_stat(text: &str, at_sec: f64) -> Option<DiskSample> {
    let f: Vec<f64> = js_trim(text)
        .split_whitespace()
        .map(|s| s.parse::<f64>())
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if f.len() < 11 || f.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let at = |i: usize| f.get(i).copied().unwrap_or(0.0);
    Some(DiskSample {
        at_sec,
        read_ios: at(0),
        read_sectors: at(2),
        read_ticks: at(3),
        write_ios: at(4),
        write_sectors: at(6),
        write_ticks: at(7),
        io_ticks: at(9),
        discard_ios: at(11),
        discard_ticks: at(14),
        flush_ios: at(15),
        flush_ticks: at(16),
    })
}

pub(crate) fn read_disk_temp_c(id: &str, fs: &dyn LinuxFs) -> Option<f64> {
    let dir = format!("{SYS_BLOCK}/{id}/device");
    let mut entries = fs.list(&dir)?;
    entries.sort();
    let hwmon = entries.into_iter().find(|n| n.starts_with("hwmon"))?;
    let milli = read_number(fs, &format!("{dir}/{hwmon}/temp1_input"))?;
    Some(js_round(milli / 100.0) / 10.0)
}

pub(crate) fn to_disk_metrics(
    id: &str,
    prev: Option<&DiskSample>,
    next: &DiskSample,
    temp_c: Option<f64>,
) -> Value {
    let mut o = Map::new();
    o.insert("id".into(), json!(id));
    let dt = prev.map_or(0.0, |p| next.at_sec - p.at_sec);
    let usable = prev.is_some_and(|p| dt.is_finite() && dt > 0.0 && next.io_ticks >= p.io_ticks);
    if usable {
        let p = prev.unwrap();
        let ticks = saturating_delta(next.read_ticks, p.read_ticks)
            + saturating_delta(next.write_ticks, p.write_ticks)
            + saturating_delta(next.discard_ticks, p.discard_ticks)
            + saturating_delta(next.flush_ticks, p.flush_ticks);
        let ios = saturating_delta(next.read_ios, p.read_ios)
            + saturating_delta(next.write_ios, p.write_ios)
            + saturating_delta(next.discard_ios, p.discard_ios)
            + saturating_delta(next.flush_ios, p.flush_ios);
        let busy = round1((saturating_delta(next.io_ticks, p.io_ticks) / (dt * 10.0)).min(100.0));
        let response_ms = if ios > 0.0 { round2(ticks / ios) } else { 0.0 };
        let read_bps = js_round(saturating_delta(next.read_sectors, p.read_sectors) * SECTOR_BYTES / dt);
        let write_bps =
            js_round(saturating_delta(next.write_sectors, p.write_sectors) * SECTOR_BYTES / dt);
        o.insert("available".into(), json!(true));
        o.insert("busyPercent".into(), json_num(busy));
        o.insert("responseMs".into(), json_num(response_ms));
        o.insert("readBps".into(), json_num(read_bps));
        o.insert("writeBps".into(), json_num(write_bps));
    } else {
        o.insert("available".into(), json!(false));
        o.insert("busyPercent".into(), json!(0));
        o.insert("responseMs".into(), json!(0));
        o.insert("readBps".into(), json!(0));
        o.insert("writeBps".into(), json!(0));
    }
    o.insert("readTotal".into(), json_num(next.read_sectors * SECTOR_BYTES));
    o.insert("writeTotal".into(), json_num(next.write_sectors * SECTOR_BYTES));
    if let Some(t) = temp_c {
        o.insert("tempC".into(), json_num(t));
    }
    Value::Object(o)
}

pub(crate) fn collect_linux_disk_devices(
    prev: &HashMap<String, DiskSample>,
    fs: &dyn LinuxFs,
    now_ms: i64,
) -> (Vec<Value>, HashMap<String, DiskSample>) {
    let at_sec = now_ms as f64 / 1000.0;
    let mut next = HashMap::new();
    let mut disks = Vec::new();
    for id in list_disk_devices(fs) {
        let Some(text) = fs.read(&format!("{SYS_BLOCK}/{id}/stat")) else {
            continue;
        };
        let Some(sample) = parse_disk_stat(&text, at_sec) else {
            continue;
        };
        let metric = to_disk_metrics(&id, prev.get(&id), &sample, read_disk_temp_c(&id, fs));
        next.insert(id, sample);
        disks.push(metric);
    }
    (disks, next)
}

// ---- per-NIC live metrics (`net-devices-linux.ts`)

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NicSample {
    pub at_sec: f64,
    pub rx: f64,
    pub tx: f64,
}

pub(crate) fn nic_state(
    operstate: Option<&str>,
    carrier: Option<&str>,
    flags: Option<&str>,
) -> &'static str {
    match operstate {
        Some("up") => "connected",
        Some("dormant" | "testing") => "connecting",
        Some("down") => "disconnected",
        Some("notpresent" | "lowerlayerdown") => "unavailable",
        Some("unknown") => {
            let raw = flags.unwrap_or("0");
            let hex = raw
                .strip_prefix("0x")
                .or_else(|| raw.strip_prefix("0X"))
                .unwrap_or(raw);
            let up = u64::from_str_radix(hex, 16).is_ok_and(|f| (f & IFF_UP) != 0);
            if carrier == Some("1") && up {
                "connected"
            } else {
                "unknown"
            }
        }
        _ => "unknown",
    }
}

pub(crate) fn to_nic_metrics(
    id: &str,
    prev: Option<&NicSample>,
    next: &NicSample,
    state: &str,
    link_mbps: Option<f64>,
) -> Value {
    let mut o = Map::new();
    o.insert("id".into(), json!(id));
    let dt = prev.map_or(0.0, |p| next.at_sec - p.at_sec);
    let usable = prev
        .is_some_and(|p| dt.is_finite() && dt > 0.0 && next.rx >= p.rx && next.tx >= p.tx);
    if usable {
        let p = prev.unwrap();
        o.insert("available".into(), json!(true));
        o.insert("rxBps".into(), json_num(js_round((next.rx - p.rx) / dt)));
        o.insert("txBps".into(), json_num(js_round((next.tx - p.tx) / dt)));
    } else {
        o.insert("available".into(), json!(false));
        o.insert("rxBps".into(), json!(0));
        o.insert("txBps".into(), json!(0));
    }
    o.insert("rxTotal".into(), json_num(next.rx));
    o.insert("txTotal".into(), json_num(next.tx));
    o.insert("state".into(), json!(state));
    if let Some(speed) = link_mbps.filter(|s| *s > 0.0 && s.is_finite()) {
        o.insert("linkMbps".into(), json_num(speed));
    }
    Value::Object(o)
}

pub(crate) fn collect_linux_nic_devices(
    prev: &HashMap<String, NicSample>,
    fs: &dyn LinuxFs,
    now_ms: i64,
) -> (Vec<Value>, HashMap<String, NicSample>) {
    let at_sec = now_ms as f64 / 1000.0;
    let mut next = HashMap::new();
    let mut nics = Vec::new();
    for id in list_net_interfaces(fs) {
        let (Some(rx), Some(tx)) = (
            read_number(fs, &format!("{SYS_NET}/{id}/statistics/rx_bytes")),
            read_number(fs, &format!("{SYS_NET}/{id}/statistics/tx_bytes")),
        ) else {
            continue;
        };
        let sample = NicSample { at_sec, rx, tx };
        let state = nic_state(
            read_attr(fs, &format!("{SYS_NET}/{id}/operstate")).as_deref(),
            read_attr(fs, &format!("{SYS_NET}/{id}/carrier")).as_deref(),
            read_attr(fs, &format!("{SYS_NET}/{id}/flags")).as_deref(),
        );
        let speed = read_number(fs, &format!("{SYS_NET}/{id}/speed"));
        nics.push(to_nic_metrics(&id, prev.get(&id), &sample, state, speed));
        next.insert(id, sample);
    }
    (nics, next)
}

// ---- fans (`fans-linux.ts`)

pub(crate) fn fan_indices(fs: &dyn LinuxFs, dir: &str) -> Vec<u64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^fan(\d+)_input$").expect("fan regex"));
    let mut indices = Vec::new();
    for entry in fs.list(dir).unwrap_or_default() {
        if let Some(cap) = re.captures(&entry) {
            if let Ok(idx) = cap[1].parse::<u64>() {
                indices.push(idx);
            }
        }
    }
    indices.sort_unstable();
    indices
}

pub(crate) fn collect_linux_fans(fs: &dyn LinuxFs) -> Vec<Value> {
    let mut chips = fs.list(HWMON_DIR).unwrap_or_default();
    chips.sort();
    let mut fans = Vec::new();
    for chip in chips {
        let dir = format!("{HWMON_DIR}/{chip}");
        let name = read_attr(fs, &format!("{dir}/name")).unwrap_or_else(|| chip.clone());
        for index in fan_indices(fs, &dir) {
            let Some(rpm) = read_number(fs, &format!("{dir}/fan{index}_input")) else {
                continue;
            };
            let pwm = read_number(fs, &format!("{dir}/pwm{index}"));
            let milli_c = read_number(fs, &format!("{dir}/temp{index}_input"));
            let mut o = Map::new();
            o.insert("id".into(), json!(format!("{name}/fan{index}")));
            o.insert(
                "label".into(),
                json!(
                    read_attr(fs, &format!("{dir}/fan{index}_label"))
                        .unwrap_or_else(|| format!("Fan {index}"))
                ),
            );
            o.insert("rpm".into(), json_num(js_round(rpm).max(0.0)));
            if let Some(p) = pwm {
                o.insert(
                    "pwmPercent".into(),
                    json_num(js_round(p / PWM_MAX * 1000.0) / 10.0),
                );
            }
            if let Some(m) = milli_c {
                o.insert("tempC".into(), json_num(js_round(m / 100.0) / 10.0));
            }
            if let Some(tn) = read_attr(fs, &format!("{dir}/temp{index}_label")) {
                o.insert("tempName".into(), json!(tn));
            }
            fans.push(Value::Object(o));
        }
    }
    fans
}

// ---- CPU live extras (`cpu-details-linux.ts`)

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RaplSample {
    pub microjoules: f64,
    pub at_sec: f64,
}

pub(crate) fn mean_current_mhz(fs: &dyn LinuxFs) -> Option<f64> {
    static CPU_RE: OnceLock<Regex> = OnceLock::new();
    let re = CPU_RE.get_or_init(|| Regex::new(r"^cpu\d+$").expect("cpu regex"));
    let mut sum = 0.0;
    let mut count = 0u64;
    for cpu in fs.list(SYS_CPU).unwrap_or_default() {
        if !re.is_match(&cpu) {
            continue;
        }
        if let Some(khz) = read_number(fs, &format!("{SYS_CPU}/{cpu}/cpufreq/scaling_cur_freq")) {
            sum += khz;
            count += 1;
        }
    }
    (count > 0).then(|| js_round(sum / count as f64 / 1000.0))
}

pub(crate) fn read_package_temp_c(fs: &dyn LinuxFs) -> Option<f64> {
    let mut chips = fs.list(HWMON_DIR).unwrap_or_default();
    chips.sort();
    for wanted in PACKAGE_SENSORS {
        for chip in &chips {
            if read_attr(fs, &format!("{HWMON_DIR}/{chip}/name")).as_deref() != Some(wanted) {
                continue;
            }
            if let Some(milli) = read_number(fs, &format!("{HWMON_DIR}/{chip}/temp1_input")) {
                return Some(js_round(milli / 100.0) / 10.0);
            }
        }
    }
    None
}

pub(crate) fn read_rapl_energy(fs: &dyn LinuxFs, at_sec: f64) -> Option<RaplSample> {
    static PKG_RE: OnceLock<Regex> = OnceLock::new();
    let re = PKG_RE.get_or_init(|| Regex::new(r"^intel-rapl:\d+$").expect("rapl regex"));
    let mut microjoules = 0.0;
    let mut found = false;
    for entry in fs.list(RAPL_DIR).unwrap_or_default() {
        if !re.is_match(&entry) {
            continue;
        }
        let name = read_attr(fs, &format!("{RAPL_DIR}/{entry}/name")).unwrap_or_default();
        if !name.starts_with("package") {
            continue;
        }
        if let Some(uj) = read_number(fs, &format!("{RAPL_DIR}/{entry}/energy_uj")) {
            microjoules += uj;
            found = true;
        }
    }
    found.then_some(RaplSample {
        microjoules,
        at_sec,
    })
}

pub(crate) fn rapl_watts(prev: Option<&RaplSample>, next: Option<&RaplSample>) -> Option<f64> {
    let (p, n) = (prev?, next?);
    let dt = n.at_sec - p.at_sec;
    let dj = n.microjoules - p.microjoules;
    if !(dt > 0.0) || dj < 0.0 {
        return None;
    }
    Some(js_round(dj / dt / 1000.0) / 1000.0)
}

pub(crate) fn parse_thread_count(loadavg: &str) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\s(\d+)/(\d+)\s").expect("loadavg regex"));
    let padded = format!(" {} ", js_trim(loadavg));
    let cap = re.captures(&padded)?;
    cap[2].parse::<f64>().ok().filter(|n| n.is_finite())
}

pub(crate) fn parse_handle_count(file_nr: Option<&str>) -> Option<f64> {
    js_trim(file_nr?)
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
}

pub(crate) fn parse_uptime_sec(uptime: Option<&str>) -> Option<f64> {
    let n = js_trim(uptime?)
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())?;
    Some(js_round(n))
}

pub(crate) fn collect_cpu_live(
    prev_rapl: Option<&RaplSample>,
    fs: &dyn LinuxFs,
    now_ms: i64,
) -> (Map<String, Value>, Option<RaplSample>) {
    let at_sec = now_ms as f64 / 1000.0;
    let rapl = read_rapl_energy(fs, at_sec);
    let loadavg = fs.read("/proc/loadavg").unwrap_or_default();
    let mut extras = Map::new();
    if let Some(v) = mean_current_mhz(fs) {
        extras.insert("currentMHz".into(), json_num(v));
    }
    if let Some(v) = read_package_temp_c(fs) {
        extras.insert("tempC".into(), json_num(v));
    }
    if let Some(v) = rapl_watts(prev_rapl, rapl.as_ref()) {
        extras.insert("powerW".into(), json_num(v));
    }
    if let Some(v) = parse_thread_count(&loadavg) {
        extras.insert("threadCount".into(), json_num(v));
    }
    if let Some(v) = parse_handle_count(fs.read("/proc/sys/fs/file-nr").as_deref()) {
        extras.insert("handleCount".into(), json_num(v));
    }
    if let Some(v) = parse_uptime_sec(fs.read("/proc/uptime").as_deref()) {
        extras.insert("uptimeSec".into(), json_num(v));
    }
    (extras, rapl)
}

// ---- DRM whole-GPU live metrics (`gpu-devices-linux.ts`, `gpu-fdinfo-linux.ts`)

#[cfg(not(windows))]
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DrmProcRow {
    pub gpu_pct: f64,
    pub vram_mb: f64,
    pub shared_mb: f64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DrmUsage {
    pub per_device: HashMap<String, HashMap<String, f64>>,
    #[cfg(not(windows))]
    pub per_process: HashMap<i64, DrmProcRow>,
    pub shared_by_device: HashMap<String, f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GpuSample {
    pub at_sec: f64,
    pub rc6_ms: Option<f64>,
    pub uncore_uj: Option<f64>,
}

pub(crate) fn rc6_busy_percent(prev: Option<&GpuSample>, next: &GpuSample) -> Option<f64> {
    let p = prev?;
    let (p_rc6, n_rc6) = (p.rc6_ms?, next.rc6_ms?);
    let dt_ms = (next.at_sec - p.at_sec) * 1000.0;
    let idle = n_rc6 - p_rc6;
    if !(dt_ms > 0.0) || idle < 0.0 {
        return None;
    }
    Some(round1((100.0 - idle / dt_ms * 100.0).clamp(0.0, 100.0)))
}

pub(crate) fn pick_dpm_current(table: Option<&str>) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)(\d+)\s*Mhz").expect("dpm regex"));
    for line in table?.split('\n') {
        if !line.contains('*') {
            continue;
        }
        if let Some(cap) = re.captures(line) {
            if let Ok(n) = cap[1].parse::<f64>() {
                return Some(n);
            }
        }
    }
    None
}

pub(crate) fn pick_dpm_max(table: Option<&str>) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)(\d+)\s*Mhz").expect("dpm regex"));
    let mut max: Option<f64> = None;
    for line in table?.split('\n') {
        if let Some(cap) = re.captures(line) {
            if let Ok(n) = cap[1].parse::<f64>() {
                max = Some(max.map_or(n, |cur| cur.max(n)));
            }
        }
    }
    max
}

pub(crate) fn read_uncore_energy(fs: &dyn LinuxFs) -> Option<f64> {
    static PKG_RE: OnceLock<Regex> = OnceLock::new();
    let re = PKG_RE.get_or_init(|| Regex::new(r"^intel-rapl:\d+$").expect("rapl pkg regex"));
    let mut pkgs = fs.list(RAPL_DIR).unwrap_or_default();
    pkgs.sort();
    for pkg in pkgs {
        if !re.is_match(&pkg) {
            continue;
        }
        let mut subs = fs.list(&format!("{RAPL_DIR}/{pkg}")).unwrap_or_default();
        subs.sort();
        for sub in subs {
            if !sub.starts_with("intel-rapl:") {
                continue;
            }
            if read_attr(fs, &format!("{RAPL_DIR}/{pkg}/{sub}/name")).as_deref() != Some("uncore") {
                continue;
            }
            if let Some(uj) = read_number(fs, &format!("{RAPL_DIR}/{pkg}/{sub}/energy_uj")) {
                return Some(uj);
            }
        }
    }
    None
}

fn uncore_watts(prev: Option<&GpuSample>, next: &GpuSample) -> Option<f64> {
    let p = prev?;
    let (p_uj, n_uj) = (p.uncore_uj?, next.uncore_uj?);
    let dt = next.at_sec - p.at_sec;
    let dj = n_uj - p_uj;
    if !(dt > 0.0) || dj < 0.0 {
        return None;
    }
    Some(js_round(dj / dt / 1000.0) / 1000.0)
}

fn find_gpu_hwmon(dir: &str, fs: &dyn LinuxFs) -> Option<String> {
    let base = format!("{dir}/device/hwmon");
    let mut entries = fs.list(&base)?;
    entries.sort();
    let entry = entries.into_iter().find(|n| n.starts_with("hwmon"))?;
    Some(format!("{base}/{entry}"))
}

fn gpu_utilisation(
    dir: &str,
    engines: Option<&HashMap<String, f64>>,
    prev: Option<&GpuSample>,
    next: &GpuSample,
    fs: &dyn LinuxFs,
) -> f64 {
    let render = engines.map_or(0.0, |m| {
        m.get("render").copied().unwrap_or(0.0) + m.get("compute").copied().unwrap_or(0.0)
    });
    if render > 0.0 {
        return round1(render.min(100.0));
    }
    if let Some(amd_busy) = read_number(fs, &format!("{dir}/device/gpu_busy_percent")) {
        return round1(amd_busy.clamp(0.0, 100.0));
    }
    rc6_busy_percent(prev, next).unwrap_or(0.0)
}

fn read_total_ram_bytes(fs: &dyn LinuxFs) -> f64 {
    let Some(raw) = fs.read("/proc/meminfo") else {
        return 0.0;
    };
    raw.lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.0)
        .map_or(0.0, |kb| kb * 1024.0)
}

fn build_gpu_metrics(
    card: &GpuCard,
    dir: &str,
    prev: Option<&GpuSample>,
    next: &GpuSample,
    usage: &DrmUsage,
    fs: &dyn LinuxFs,
    total_ram_bytes: f64,
) -> Value {
    let engines = usage.per_device.get(&card.pdev);
    let integrated = card.driver == "i915" || card.driver == "xe";
    let vram_used = bytes_to_mb(read_number(fs, &format!("{dir}/device/mem_info_vram_used"))).unwrap_or(0.0);
    let vram_total = bytes_to_mb(read_number(fs, &format!("{dir}/device/mem_info_vram_total"))).unwrap_or(0.0);
    let hwmon = find_gpu_hwmon(dir, fs);

    let mut o = Map::new();
    o.insert("id".into(), json!(card.pdev));
    o.insert("name".into(), json!(gpu_name(card, fs)));
    o.insert(
        "utilPercent".into(),
        json_num(gpu_utilisation(dir, engines, prev, next, fs)),
    );
    o.insert("vramUsedMB".into(), json_num(vram_used));
    o.insert("vramTotalMB".into(), json_num(vram_total));

    // Shared memory: amdgpu GTT aperture wins; else fdinfo client sum against system RAM.
    let gtt_used = bytes_to_mb(read_number(fs, &format!("{dir}/device/mem_info_gtt_used")));
    let gtt_total = bytes_to_mb(read_number(fs, &format!("{dir}/device/mem_info_gtt_total")));
    if let (Some(u), Some(t)) = (gtt_used, gtt_total) {
        o.insert("sharedUsedMB".into(), json_num(u));
        o.insert("sharedTotalMB".into(), json_num(t));
    } else if let (Some(from_clients), Some(ram)) = (
        usage.shared_by_device.get(&card.pdev).copied(),
        bytes_to_mb((total_ram_bytes > 0.0).then_some(total_ram_bytes)),
    ) {
        o.insert("sharedUsedMB".into(), json_num(js_round(from_clients)));
        o.insert("sharedTotalMB".into(), json_num(ram));
    }

    // Video engines
    if let Some(eng) = engines {
        let video = eng.get("video").copied();
        let enhance = eng.get("video-enhance").copied();
        if video.is_some() || enhance.is_some() {
            if integrated {
                o.insert(
                    "encodePercent".into(),
                    json_num(round1((video.unwrap_or(0.0) + enhance.unwrap_or(0.0)).min(100.0))),
                );
            } else {
                if let Some(v) = video {
                    o.insert("encodePercent".into(), json_num(round1(v)));
                }
                if let Some(e) = enhance {
                    o.insert("decodePercent".into(), json_num(round1(e)));
                }
            }
        }
    }

    // Clocks
    let cur_clk = read_number(fs, &format!("{dir}/gt_cur_freq_mhz"))
        .or_else(|| read_number(fs, &format!("{dir}/gt_act_freq_mhz")))
        .or_else(|| pick_dpm_current(read_attr(fs, &format!("{dir}/device/pp_dpm_sclk")).as_deref()));
    if let Some(c) = cur_clk {
        o.insert("clockMHz".into(), json_num(c));
    }
    let max_clk = read_number(fs, &format!("{dir}/gt_RP0_freq_mhz"))
        .or_else(|| read_number(fs, &format!("{dir}/gt_max_freq_mhz")))
        .or_else(|| pick_dpm_max(read_attr(fs, &format!("{dir}/device/pp_dpm_sclk")).as_deref()));
    if let Some(c) = max_clk {
        o.insert("clockMaxMHz".into(), json_num(c));
    }
    if let Some(mc) = pick_dpm_current(read_attr(fs, &format!("{dir}/device/pp_dpm_mclk")).as_deref()) {
        o.insert("memClockMHz".into(), json_num(mc));
    }

    // Power & temp
    let power_w = if integrated {
        uncore_watts(prev, next)
    } else {
        hwmon.as_deref().and_then(|h| {
            let uw = read_number(fs, &format!("{h}/power1_average"))
                .or_else(|| read_number(fs, &format!("{h}/power1_input")))?;
            Some(js_round(uw / 1000.0) / 1000.0)
        })
    };
    if let Some(p) = power_w {
        o.insert("powerW".into(), json_num(p));
    }
    if let Some(t) = hwmon.as_deref().and_then(|h| {
        let milli = read_number(fs, &format!("{h}/temp1_input"))?;
        Some(js_round(milli / 100.0) / 10.0)
    }) {
        o.insert("tempC".into(), json_num(t));
    }

    Value::Object(o)
}

pub(crate) fn collect_linux_gpus(
    prev: &HashMap<String, GpuSample>,
    usage: &DrmUsage,
    fs: &dyn LinuxFs,
    now_ms: i64,
    total_ram_bytes: f64,
) -> (Vec<Value>, HashMap<String, GpuSample>) {
    let at_sec = now_ms as f64 / 1000.0;
    let uncore_uj = read_uncore_energy(fs);
    let mut next = HashMap::new();
    let mut gpus = Vec::new();
    for card in list_gpu_cards(fs) {
        if card.driver == "nvidia" || card.driver == "nouveau" {
            continue;
        }
        let dir = format!("{DRM_DIR}/{}", card.card);
        let sample = GpuSample {
            at_sec,
            rc6_ms: read_number(fs, &format!("{dir}/power/rc6_residency_ms")),
            uncore_uj,
        };
        gpus.push(build_gpu_metrics(
            &card,
            &dir,
            prev.get(&card.card),
            &sample,
            usage,
            fs,
            total_ram_bytes,
        ));
        next.insert(card.card, sample);
    }
    (gpus, next)
}

// ---- composite per-device state (`device-collector-linux.ts`)

#[derive(Default)]
pub(crate) struct LinuxDeviceState {
    pub disks: HashMap<String, DiskSample>,
    pub nics: HashMap<String, NicSample>,
    pub rapl: Option<RaplSample>,
    pub gpus: HashMap<String, GpuSample>,
}

pub(crate) struct LinuxDeviceTick {
    pub disks: Vec<Value>,
    pub nics: Vec<Value>,
    pub fans: Vec<Value>,
    pub cpu_extras: Map<String, Value>,
    pub gpus: Vec<Value>,
}

pub(crate) fn collect_linux_devices(
    state: &mut LinuxDeviceState,
    usage: &DrmUsage,
    fs: &dyn LinuxFs,
    now_ms: i64,
) -> LinuxDeviceTick {
    let (disks, next_disks) = collect_linux_disk_devices(&state.disks, fs, now_ms);
    let (nics, next_nics) = collect_linux_nic_devices(&state.nics, fs, now_ms);
    let (cpu_extras, next_rapl) = collect_cpu_live(state.rapl.as_ref(), fs, now_ms);
    let total_ram = read_total_ram_bytes(fs);
    let (gpus, next_gpus) = collect_linux_gpus(&state.gpus, usage, fs, now_ms, total_ram);
    let fans = collect_linux_fans(fs);
    state.disks = next_disks;
    state.nics = next_nics;
    state.rapl = next_rapl;
    state.gpus = next_gpus;
    LinuxDeviceTick {
        disks,
        nics,
        fans,
        cpu_extras,
        gpus,
    }
}

// ---- NVIDIA collectors (`gpu-collector-nvidia.ts`, `gpu-process-memory-nvidia.ts`)

fn parse_nvidia_num(s: &str) -> f64 {
    let trimmed = js_trim(s);
    if trimmed.eq_ignore_ascii_case("N/A") || trimmed.eq_ignore_ascii_case("[N/A]") {
        return 0.0;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
}

pub(crate) fn parse_nvidia_smi_csv(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for raw in text.split('\n') {
        let line = js_trim(raw);
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split(',').map(js_trim).collect();
        let name = f.first().copied().unwrap_or("");
        if name.is_empty() || f.len() < 4 {
            continue;
        }
        out.push(json!({
            "name": name,
            "utilPercent": json_num(clamp_percent(parse_nvidia_num(f[1]))),
            "vramUsedMB": json_num(js_round(parse_nvidia_num(f[2])).max(0.0)),
            "vramTotalMB": json_num(js_round(parse_nvidia_num(f[3])).max(0.0)),
        }));
    }
    out
}

pub(crate) fn parse_compute_apps_csv(text: &str) -> HashMap<i64, f64> {
    static NUM_RE: OnceLock<Regex> = OnceLock::new();
    let num_re = NUM_RE.get_or_init(|| Regex::new(r"^\d+(\.\d+)?$").expect("num regex"));
    let mut by_pid: HashMap<i64, f64> = HashMap::new();
    for raw in text.split('\n') {
        let line = js_trim(raw);
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split(',').map(js_trim).collect();
        let Ok(pid) = f.first().copied().unwrap_or("").parse::<i64>() else {
            continue;
        };
        if pid <= 0 {
            continue;
        }
        let raw_mb = f.get(1).copied().unwrap_or("");
        let mb = if num_re.is_match(raw_mb) {
            raw_mb.parse::<f64>().ok().filter(|n| n.is_finite()).unwrap_or(0.0)
        } else {
            0.0
        };
        let entry = by_pid.entry(pid).or_insert(0.0);
        *entry += round1(mb).max(0.0);
    }
    by_pid
}

#[derive(Debug, Clone)]
pub(crate) struct NvidiaRunOutcome {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub not_found: bool,
}

#[derive(Default)]
pub(crate) struct NvidiaGpuCollector {
    failures: u32,
    disabled: bool,
}

impl NvidiaGpuCollector {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_disabled(&self) -> bool {
        self.disabled
    }

    pub(crate) async fn collect_with<F>(&mut self, run: F) -> Vec<Value>
    where
        F: Fn(&[&str], u64) -> Pin<Box<dyn Future<Output = Result<NvidiaRunOutcome, String>> + Send>>,
    {
        if self.disabled {
            return Vec::new();
        }
        match run(&NVIDIA_SMI_ARGV, NVIDIA_TIMEOUT_MS).await {
            Ok(r) if r.code == Some(0) && !r.timed_out => {
                self.failures = 0;
                parse_nvidia_smi_csv(&r.stdout)
            }
            Ok(r) => {
                self.failures += 1;
                if self.failures >= NVIDIA_MAX_FAILURES {
                    self.disabled = true;
                    if !r.not_found {
                        let reason = if r.timed_out {
                            "timed out".to_string()
                        } else if !js_trim(&r.stderr).is_empty() {
                            r.stderr.split_whitespace().collect::<Vec<_>>().join(" ")
                        } else {
                            format!("exit {}", r.code.map_or_else(|| "null".into(), |c| c.to_string()))
                        };
                        let clipped: String = reason.chars().take(300).collect();
                        eprintln!(
                            "[SystemMetrics] nvidia-smi disabled after {} failures: {}",
                            self.failures,
                            clipped
                        );
                    }
                }
                Vec::new()
            }
            Err(reason) => {
                self.failures += 1;
                if self.failures >= NVIDIA_MAX_FAILURES {
                    self.disabled = true;
                    if !reason.contains("ENOENT") && !reason.contains("No such file") {
                        let clipped: String = reason
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(300)
                            .collect();
                        eprintln!(
                            "[SystemMetrics] nvidia-smi disabled after {} failures: {}",
                            self.failures,
                            clipped
                        );
                    }
                }
                Vec::new()
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn collect(&mut self) -> Vec<Value> {
        self.collect_with(run_nvidia_cmd).await
    }
}

#[derive(Default)]
pub(crate) struct NvidiaProcessMemoryCollector {
    failures: u32,
    disabled: bool,
}

impl NvidiaProcessMemoryCollector {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_disabled(&self) -> bool {
        self.disabled
    }

    pub(crate) async fn collect_with<F>(&mut self, run: F) -> Option<HashMap<i64, f64>>
    where
        F: Fn(&[&str], u64) -> Pin<Box<dyn Future<Output = Result<NvidiaRunOutcome, String>> + Send>>,
    {
        if self.disabled {
            return None;
        }
        match run(&NVIDIA_COMPUTE_APPS_ARGV, NVIDIA_TIMEOUT_MS).await {
            Ok(r) if r.code == Some(0) && !r.timed_out => {
                self.failures = 0;
                Some(parse_compute_apps_csv(&r.stdout))
            }
            _ => {
                self.failures += 1;
                if self.failures >= NVIDIA_MAX_FAILURES {
                    self.disabled = true;
                }
                None
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn collect(&mut self) -> Option<HashMap<i64, f64>> {
        self.collect_with(run_nvidia_cmd).await
    }
}

#[cfg(target_os = "linux")]
fn run_nvidia_cmd(
    argv: &[&str],
    timeout_ms: u64,
) -> Pin<Box<dyn Future<Output = Result<NvidiaRunOutcome, String>> + Send>> {
    let owned: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
    Box::pin(async move {
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        match crate::basic::system_info::hardware_linux::run_command_bounded(&refs, timeout_ms).await
        {
            Ok(r) => Ok(NvidiaRunOutcome {
                code: r.code,
                stdout: r.stdout,
                stderr: r.stderr,
                timed_out: r.timed_out,
                not_found: false,
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(NvidiaRunOutcome {
                code: None,
                stdout: String::new(),
                stderr: e.to_string(),
                timed_out: false,
                not_found: true,
            }),
            Err(e) => Err(e.to_string()),
        }
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn shared_nvidia_gpu_collector() -> &'static tokio::sync::Mutex<NvidiaGpuCollector> {
    static COLLECTOR: OnceLock<tokio::sync::Mutex<NvidiaGpuCollector>> = OnceLock::new();
    COLLECTOR.get_or_init(Default::default)
}

#[cfg(target_os = "linux")]
pub(crate) fn shared_nvidia_proc_mem_collector(
) -> &'static tokio::sync::Mutex<NvidiaProcessMemoryCollector> {
    static COLLECTOR: OnceLock<tokio::sync::Mutex<NvidiaProcessMemoryCollector>> = OnceLock::new();
    COLLECTOR.get_or_init(Default::default)
}

// ---- Linux desktop Apps (`app-cgroup-linux.ts`, `desktop-entry.ts`, `apps-linux.ts`)

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DesktopEntry {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub exec: Option<String>,
    pub no_display: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct AppProcess {
    pub pid: i64,
    pub ppid: i64,
    pub name: String,
}

pub(crate) fn unescape_systemd(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() && bytes[i + 1] == b'x' {
            if let Ok(hex) = u8::from_str_radix(&value[i + 2..i + 4], 16) {
                out.push(char::from(hex));
                i += 4;
                continue;
            }
        }
        let ch = value[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn app_id_from_cgroup(cgroup: &str) -> Option<String> {
    static UNIT_RE: OnceLock<Regex> = OnceLock::new();
    static PID_SUFFIX_RE: OnceLock<Regex> = OnceLock::new();
    let unit_re = UNIT_RE.get_or_init(|| {
        Regex::new(r"(?m)(?:^|/)app-([^/]+?)\.(?:scope|service)(?:/|$)").expect("app unit regex")
    });
    let pid_re = PID_SUFFIX_RE.get_or_init(|| Regex::new(r"-\d+$").expect("pid suffix regex"));
    let raw = unit_re.captures(cgroup)?.get(1)?.as_str();
    if raw.is_empty() {
        return None;
    }
    let base = match raw.find('@') {
        Some(at) => raw[..at].to_string(),
        None => pid_re.replace(raw, "").into_owned(),
    };
    let id = js_trim(&unescape_systemd(&base)).to_string();
    (!id.is_empty()).then_some(id)
}

pub(crate) fn strip_field_codes(exec: &str) -> String {
    static CODE_RE: OnceLock<Regex> = OnceLock::new();
    let re = CODE_RE.get_or_init(|| Regex::new(r"%[fFuUdDnNickvm]").expect("field codes regex"));
    let parked = exec.replace("%%", PERCENT_SENTINEL);
    let stripped = re.replace_all(&parked, " ");
    let restored = stripped.replace(PERCENT_SENTINEL, "%");
    restored.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn parse_desktop_entry(id: &str, text: &str) -> Option<DesktopEntry> {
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
        let Some(eq) = line.find('=') else {
            continue;
        };
        if eq == 0 {
            continue;
        }
        let key = js_trim(&line[..eq]);
        if key.contains('[') {
            continue;
        }
        fields
            .entry(key.to_string())
            .or_insert_with(|| js_trim(&line[eq + 1..]).to_string());
    }
    if fields.get("Type").map(String::as_str) != Some("Application") {
        return None;
    }
    if fields.get("Hidden").map(String::as_str) == Some("true") {
        return None;
    }
    let name = fields
        .get("Name")
        .map(|s| js_trim(s).to_string())
        .filter(|s| !s.is_empty())?;
    let icon = fields
        .get("Icon")
        .map(|s| js_trim(s).to_string())
        .filter(|s| !s.is_empty());
    let exec = fields
        .get("Exec")
        .map(|s| strip_field_codes(s))
        .filter(|s| !s.is_empty());
    let no_display = fields.get("NoDisplay").map(String::as_str) == Some("true");
    Some(DesktopEntry {
        id: id.to_string(),
        name,
        icon,
        exec,
        no_display,
    })
}

pub(crate) fn exec_binary(exec: Option<&str>) -> Option<String> {
    static TOK_RE: OnceLock<Regex> = OnceLock::new();
    let re = TOK_RE.get_or_init(|| Regex::new(r#""[^"]*"|\S+"#).expect("exec tok regex"));
    let exec = exec?;
    for m in re.find_iter(exec) {
        let raw = m.as_str();
        let t = raw.strip_prefix('"').unwrap_or(raw);
        let t = t.strip_suffix('"').unwrap_or(t);
        if t.is_empty() || t == "env" || t.contains('=') {
            continue;
        }
        let base = t.rsplit_once('/').map_or(t, |(_, tail)| tail);
        return (!base.is_empty()).then(|| base.to_string());
    }
    None
}

pub(crate) fn desktop_dirs(
    xdg_data_home: Option<&str>,
    xdg_data_dirs: Option<&str>,
    home: &str,
) -> Vec<String> {
    let data_home = xdg_data_home
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{home}/.local/share"));
    let data_dirs_raw = xdg_data_dirs
        .filter(|s| !s.is_empty())
        .unwrap_or("/usr/local/share:/usr/share");
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    for base in std::iter::once(data_home.as_str())
        .chain(data_dirs_raw.split(':').filter(|s| !s.is_empty()))
    {
        let dir = format!("{base}/applications");
        if seen.insert(dir.clone()) {
            dirs.push(dir);
        }
    }
    dirs
}

pub(crate) fn load_desktop_entries(
    dirs: &[String],
    fs: &dyn LinuxFs,
) -> HashMap<String, DesktopEntry> {
    let mut entries = HashMap::new();
    for dir in dirs {
        for file in fs.list(dir).unwrap_or_default() {
            let Some(id) = file.strip_suffix(DESKTOP_SUFFIX) else {
                continue;
            };
            if entries.contains_key(id) {
                continue;
            }
            if let Some(text) = fs.read(&format!("{dir}/{file}")) {
                if let Some(entry) = parse_desktop_entry(id, &text) {
                    entries.insert(id.to_string(), entry);
                }
            }
        }
    }
    entries
}

pub(crate) fn exec_binary_index(entries: &HashMap<String, DesktopEntry>) -> HashMap<String, String> {
    let mut index: HashMap<String, String> = HashMap::new();
    let mut ambiguous: HashSet<String> = HashSet::new();
    for entry in entries.values() {
        if entry.no_display {
            continue;
        }
        let Some(binary) = exec_binary(entry.exec.as_deref()) else {
            continue;
        };
        if index.contains_key(&binary) {
            ambiguous.insert(binary);
        } else {
            index.insert(binary, entry.id.clone());
        }
    }
    for binary in ambiguous {
        index.remove(&binary);
    }
    index
}

pub(crate) fn primary_pids(pids: &[i64], ppid_of: &HashMap<i64, i64>) -> Vec<i64> {
    let own: HashSet<i64> = pids.iter().copied().collect();
    let mut roots: Vec<i64> = pids
        .iter()
        .copied()
        .filter(|pid| !own.contains(ppid_of.get(pid).unwrap_or(&-1)))
        .collect();
    roots.sort_unstable();
    roots
}

pub(crate) fn collect_apps(
    processes: &[AppProcess],
    entries: &HashMap<String, DesktopEntry>,
    read_cgroup: &dyn Fn(i64) -> Option<String>,
) -> Vec<Value> {
    let by_binary = exec_binary_index(entries);
    let mut pids_by_app: HashMap<String, Vec<i64>> = HashMap::new();
    for proc_item in processes {
        let matched = if let Some(scoped) = read_cgroup(proc_item.pid)
            .as_deref()
            .and_then(app_id_from_cgroup)
        {
            entries
                .get(&scoped)
                .filter(|e| !e.no_display)
                .map(|_| scoped)
        } else {
            by_binary
                .get(&proc_item.name)
                .filter(|id| entries.get(*id).is_some_and(|e| !e.no_display))
                .cloned()
        };
        if let Some(id) = matched {
            pids_by_app.entry(id).or_default().push(proc_item.pid);
        }
    }
    let ppid_of: HashMap<i64, i64> = processes.iter().map(|p| (p.pid, p.ppid)).collect();
    let mut apps: Vec<(String, Value)> = Vec::new();
    for (id, pids) in pids_by_app {
        let Some(entry) = entries.get(&id) else {
            continue;
        };
        let roots = primary_pids(&pids, &ppid_of);
        apps.push((
            entry.name.clone(),
            json!({
                "id": id,
                "name": entry.name,
                "icon": entry.icon,
                "pids": roots,
            }),
        ));
    }
    apps.sort_by(|a, b| locale_compare(&a.0, &b.0));
    apps.into_iter().map(|(_, v)| v).collect()
}

#[cfg(target_os = "linux")]
#[derive(Default)]
pub(crate) struct LinuxAppCollector {
    entries: Option<HashMap<String, DesktopEntry>>,
}

#[cfg(target_os = "linux")]
impl LinuxAppCollector {
    pub(crate) fn collect(&mut self, processes: &[AppProcess], fs: &dyn LinuxFs) -> Vec<Value> {
        let entries = self.entries.get_or_insert_with(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/root".to_string());
            let xdg_home = std::env::var("XDG_DATA_HOME").ok();
            let xdg_dirs = std::env::var("XDG_DATA_DIRS").ok();
            let dirs = desktop_dirs(xdg_home.as_deref(), xdg_dirs.as_deref(), &home);
            load_desktop_entries(&dirs, fs)
        });
        collect_apps(processes, entries, &|pid| {
            fs.read(&format!("/proc/{pid}/cgroup"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::basic::system_info::hardware_linux::test_support::MemFs;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[test]
    fn disk_nic_fan_and_cpu_live_collectors_match_ts_rules() {
        let mut fs = MemFs::default();
        // Disks
        fs.dir("/sys/block", &["nvme0n1", "loop0"]);
        fs.file("/sys/block/loop0/size", "100");
        fs.file("/sys/block/nvme0n1/size", "1000");
        fs.file(
            "/sys/block/nvme0n1/stat",
            "10 0 100 50 5 0 200 25 0 100 75 0 0 0 0 0 0\n",
        );
        fs.dir("/sys/block/nvme0n1/device", &["hwmon2"]);
        fs.file("/sys/block/nvme0n1/device/hwmon2/temp1_input", "38500\n");

        // NICs
        fs.dir("/sys/class/net", &["lo", "enp1s0", "wg0"]);
        fs.file("/sys/class/net/lo/type", "772\n");
        fs.file("/sys/class/net/enp1s0/type", "1\n");
        fs.file("/sys/class/net/enp1s0/statistics/rx_bytes", "1000\n");
        fs.file("/sys/class/net/enp1s0/statistics/tx_bytes", "2000\n");
        fs.file("/sys/class/net/enp1s0/operstate", "up\n");
        fs.file("/sys/class/net/enp1s0/speed", "1000\n");
        fs.file("/sys/class/net/wg0/type", "65534\n");
        fs.file("/sys/class/net/wg0/statistics/rx_bytes", "500\n");
        fs.file("/sys/class/net/wg0/statistics/tx_bytes", "500\n");
        fs.file("/sys/class/net/wg0/operstate", "unknown\n");
        fs.file("/sys/class/net/wg0/carrier", "1\n");
        fs.file("/sys/class/net/wg0/flags", "0x10d1\n");
        fs.file("/sys/class/net/wg0/speed", "-1\n");

        // Fans & CPU sensors
        fs.dir("/sys/class/hwmon", &["hwmon0", "hwmon1"]);
        fs.file("/sys/class/hwmon/hwmon0/name", "nct6798\n");
        fs.dir(
            "/sys/class/hwmon/hwmon0",
            &["fan2_input", "fan1_input", "fan1_label", "pwm1", "temp1_input", "temp1_label"],
        );
        fs.file("/sys/class/hwmon/hwmon0/fan1_input", "1200\n");
        fs.file("/sys/class/hwmon/hwmon0/fan1_label", "CPU Fan\n");
        fs.file("/sys/class/hwmon/hwmon0/pwm1", "128\n");
        fs.file("/sys/class/hwmon/hwmon0/temp1_input", "42300\n");
        fs.file("/sys/class/hwmon/hwmon0/temp1_label", "SYSTIN\n");
        fs.file("/sys/class/hwmon/hwmon0/fan2_input", "0\n");

        fs.file("/sys/class/hwmon/hwmon1/name", "k10temp\n");
        fs.file("/sys/class/hwmon/hwmon1/temp1_input", "51250\n");

        // CPU live
        fs.dir("/sys/devices/system/cpu", &["cpu0", "cpu1", "cpufreq"]);
        fs.file("/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq", "3600000\n");
        fs.file("/sys/devices/system/cpu/cpu1/cpufreq/scaling_cur_freq", "4400000\n");
        fs.dir("/sys/class/powercap", &["intel-rapl:0", "intel-rapl:0:0"]);
        fs.file("/sys/class/powercap/intel-rapl:0/name", "package-0\n");
        fs.file("/sys/class/powercap/intel-rapl:0/energy_uj", "100000000\n");
        fs.file("/proc/loadavg", "0.50 0.40 0.30 2/412 9999\n");
        fs.file("/proc/sys/fs/file-nr", "5432\t0\t1000000\n");
        fs.file("/proc/uptime", "12345.67 99999.00\n");

        let mut dev_state = LinuxDeviceState::default();
        let empty_drm = DrmUsage::default();

        // Tick 1: no baseline -> available=false for disks/nics, no powerW yet
        let t1 = collect_linux_devices(&mut dev_state, &empty_drm, &fs, 10_000);
        assert_eq!(t1.disks.len(), 1);
        assert_eq!(t1.disks[0]["available"], json!(false));
        assert_eq!(t1.disks[0]["readTotal"], json!(51200));
        assert_eq!(t1.disks[0]["tempC"], json!(38.5));
        assert_eq!(t1.nics.len(), 2);
        assert_eq!(t1.nics[0]["id"], json!("enp1s0"));
        assert_eq!(t1.nics[0]["state"], json!("connected"));
        assert_eq!(t1.nics[0]["linkMbps"], json!(1000));
        assert_eq!(t1.nics[0]["available"], json!(false));
        assert_eq!(t1.nics[1]["id"], json!("wg0"));
        assert_eq!(t1.nics[1]["state"], json!("connected"));
        assert!(t1.nics[1].get("linkMbps").is_none());
        assert_eq!(t1.fans.len(), 2);
        assert_eq!(t1.fans[0]["id"], json!("nct6798/fan1"));
        assert_eq!(t1.fans[0]["label"], json!("CPU Fan"));
        assert_eq!(t1.fans[0]["rpm"], json!(1200));
        assert_eq!(t1.fans[0]["pwmPercent"], json!(50.2));
        assert_eq!(t1.fans[0]["tempC"], json!(42.3));
        assert_eq!(t1.fans[0]["tempName"], json!("SYSTIN"));
        assert_eq!(t1.fans[1]["id"], json!("nct6798/fan2"));
        assert_eq!(t1.fans[1]["rpm"], json!(0));
        assert_eq!(t1.cpu_extras.get("currentMHz"), Some(&json!(4000)));
        assert_eq!(t1.cpu_extras.get("tempC"), Some(&json!(51.3)));
        assert!(t1.cpu_extras.get("powerW").is_none());
        assert_eq!(t1.cpu_extras.get("threadCount"), Some(&json!(412)));
        assert_eq!(t1.cpu_extras.get("handleCount"), Some(&json!(5432)));
        assert_eq!(t1.cpu_extras.get("uptimeSec"), Some(&json!(12346)));

        // Tick 2 (+2s): rates + powerW computed
        fs.file(
            "/sys/block/nvme0n1/stat",
            "30 0 1100 150 15 0 600 125 0 1100 275 0 0 0 0 0 0\n",
        );
        fs.file("/sys/class/net/enp1s0/statistics/rx_bytes", "5000\n");
        fs.file("/sys/class/net/enp1s0/statistics/tx_bytes", "10000\n");
        // Simulate counter reset on wg0 -> available=false
        fs.file("/sys/class/net/wg0/statistics/rx_bytes", "100\n");
        fs.file("/sys/class/powercap/intel-rapl:0/energy_uj", "190000000\n");

        let t2 = collect_linux_devices(&mut dev_state, &empty_drm, &fs, 12_000);
        assert_eq!(t2.disks[0]["available"], json!(true));
        // io_ticks delta = 1000 ms over 2s => 50% busy
        assert_eq!(t2.disks[0]["busyPercent"], json!(50));
        // ticks = (150-50)+(125-25) = 200; ios = 20+10 = 30 => 6.67 ms
        assert_eq!(t2.disks[0]["responseMs"], json!(6.67));
        // read = 1000*512 / 2 = 256000; write = 400*512 / 2 = 102400
        assert_eq!(t2.disks[0]["readBps"], json!(256000));
        assert_eq!(t2.disks[0]["writeBps"], json!(102400));
        assert_eq!(t2.nics[0]["available"], json!(true));
        assert_eq!(t2.nics[0]["rxBps"], json!(2000));
        assert_eq!(t2.nics[0]["txBps"], json!(4000));
        assert_eq!(t2.nics[1]["available"], json!(false));
        // RAPL delta = 90e6 uJ / 2s = 45 W
        assert_eq!(t2.cpu_extras.get("powerW"), Some(&json!(45)));
    }

    #[test]
    fn drm_gpu_metrics_skip_nvidia_and_compute_amd_and_intel() {
        let mut fs = MemFs::default();
        fs.dir("/sys/class/drm", &["card0", "card1", "card2", "card0-DP-1"]);
        // card0: NVIDIA -> skipped by DRM collector (covered by nvidia-smi)
        fs.real("/sys/class/drm/card0/device", "/sys/devices/pci/0000:01:00.0");
        fs.link("/sys/class/drm/card0/device/driver", "../../../drivers/nvidia");
        fs.file("/sys/class/drm/card0/device/vendor", "0x10de\n");

        // card1: AMD discrete/APU with VRAM, GTT, DPM, hwmon
        fs.real("/sys/class/drm/card1/device", "/sys/devices/pci/0000:0c:00.0");
        fs.link("/sys/class/drm/card1/device/driver", "../../../drivers/amdgpu");
        fs.file("/sys/class/drm/card1/device/vendor", "0x1002\n");
        fs.file(
            "/run/udev/data/+pci:0000:0c:00.0",
            "E:ID_MODEL_FROM_DATABASE=Radeon 610M\n",
        );
        fs.file("/sys/class/drm/card1/device/gpu_busy_percent", "23\n");
        fs.file("/sys/class/drm/card1/device/mem_info_vram_used", "536870912\n");
        fs.file("/sys/class/drm/card1/device/mem_info_vram_total", "2147483648\n");
        fs.file("/sys/class/drm/card1/device/mem_info_gtt_used", "268435456\n");
        fs.file("/sys/class/drm/card1/device/mem_info_gtt_total", "34359738368\n");
        fs.file("/sys/class/drm/card1/device/pp_dpm_sclk", "0: 400Mhz\n1: 1800Mhz *\n2: 2200Mhz\n");
        fs.file("/sys/class/drm/card1/device/pp_dpm_mclk", "0: 1000Mhz *\n");
        fs.dir("/sys/class/drm/card1/device/hwmon", &["hwmon5"]);
        fs.file("/sys/class/drm/card1/device/hwmon/hwmon5/power1_average", "12500000\n");
        fs.file("/sys/class/drm/card1/device/hwmon/hwmon5/temp1_input", "47800\n");

        // card2: Intel i915 with rc6, uncore RAPL, fdinfo shared memory & combined video engine
        fs.real("/sys/class/drm/card2/device", "/sys/devices/pci/0000:00:02.0");
        fs.link("/sys/class/drm/card2/device/driver", "../../../drivers/i915");
        fs.file("/sys/class/drm/card2/device/vendor", "0x8086\n");
        fs.file("/sys/class/drm/card2/power/rc6_residency_ms", "1000\n");
        fs.file("/sys/class/drm/card2/gt_cur_freq_mhz", "950\n");
        fs.file("/sys/class/drm/card2/gt_RP0_freq_mhz", "1500\n");
        fs.dir("/sys/class/powercap", &["intel-rapl:0"]);
        fs.dir("/sys/class/powercap/intel-rapl:0", &["intel-rapl:0:1"]);
        fs.file("/sys/class/powercap/intel-rapl:0/intel-rapl:0:1/name", "uncore\n");
        fs.file("/sys/class/powercap/intel-rapl:0/intel-rapl:0:1/energy_uj", "10000000\n");
        fs.file("/proc/meminfo", "MemTotal:       16777216 kB\n");

        let mut usage = DrmUsage::default();
        usage.shared_by_device.insert("0000:00:02.0".into(), 512.4);
        usage.per_device.insert(
            "0000:00:02.0".into(),
            HashMap::from([("video".into(), 12.3), ("video-enhance".into(), 4.2)]),
        );

        let mut state = LinuxDeviceState::default();
        let t1 = collect_linux_devices(&mut state, &usage, &fs, 10_000);
        assert_eq!(t1.gpus.len(), 2);
        let amd = &t1.gpus[0];
        assert_eq!(amd["id"], json!("0000:0c:00.0"));
        assert_eq!(amd["name"], json!("Radeon 610M"));
        assert_eq!(amd["utilPercent"], json!(23));
        assert_eq!(amd["vramUsedMB"], json!(512));
        assert_eq!(amd["vramTotalMB"], json!(2048));
        assert_eq!(amd["sharedUsedMB"], json!(256));
        assert_eq!(amd["sharedTotalMB"], json!(32768));
        assert_eq!(amd["clockMHz"], json!(1800));
        assert_eq!(amd["clockMaxMHz"], json!(2200));
        assert_eq!(amd["memClockMHz"], json!(1000));
        assert_eq!(amd["powerW"], json!(12.5));
        assert_eq!(amd["tempC"], json!(47.8));

        // Tick 2: i915 rc6 idle=1500ms over 2000ms => 25% busy; uncore delta = 6e6 uJ / 2s = 3W
        fs.file("/sys/class/drm/card2/power/rc6_residency_ms", "2500\n");
        fs.file("/sys/class/powercap/intel-rapl:0/intel-rapl:0:1/energy_uj", "16000000\n");
        let t2 = collect_linux_devices(&mut state, &usage, &fs, 12_000);
        let intel = &t2.gpus[1];
        assert_eq!(intel["id"], json!("0000:00:02.0"));
        assert_eq!(intel["utilPercent"], json!(25));
        assert_eq!(intel["sharedUsedMB"], json!(512));
        assert_eq!(intel["sharedTotalMB"], json!(16384));
        assert_eq!(intel["encodePercent"], json!(16.5));
        assert!(intel.get("decodePercent").is_none());
        assert_eq!(intel["clockMHz"], json!(950));
        assert_eq!(intel["clockMaxMHz"], json!(1500));
        assert_eq!(intel["powerW"], json!(3));
    }

    #[tokio::test]
    async fn nvidia_collectors_parse_csv_and_disable_after_three_failures() {
        let gpus = parse_nvidia_smi_csv(
            "NVIDIA RTX 4090, 42.6, 8192, 24564\nNVIDIA T4, [N/A], [N/A], 15360\n, 1, 2, 3\n",
        );
        assert_eq!(gpus.len(), 2);
        assert_eq!(
            gpus[0],
            json!({"name": "NVIDIA RTX 4090", "utilPercent": 42.6, "vramUsedMB": 8192, "vramTotalMB": 24564})
        );
        assert_eq!(
            gpus[1],
            json!({"name": "NVIDIA T4", "utilPercent": 0, "vramUsedMB": 0, "vramTotalMB": 15360})
        );

        let procs = parse_compute_apps_csv("100, 512.4\n100, 128.1\n200, [Not Supported]\n0, 10\n");
        assert_eq!(procs.get(&100), Some(&640.5));
        assert_eq!(procs.get(&200), Some(&0.0));
        assert!(!procs.contains_key(&0));

        let calls = Arc::new(AtomicUsize::new(0));
        let mut gpu_col = NvidiaGpuCollector::default();
        for _ in 0..5 {
            let c = calls.clone();
            let res = gpu_col
                .collect_with(move |_argv, _ms| {
                    let c = c.clone();
                    Box::pin(async move {
                        c.fetch_add(1, Ordering::SeqCst);
                        Ok(NvidiaRunOutcome {
                            code: Some(1),
                            stdout: String::new(),
                            stderr: "failed".into(),
                            timed_out: false,
                            not_found: false,
                        })
                    })
                })
                .await;
            assert!(res.is_empty());
        }
        assert!(gpu_col.is_disabled());
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        let pcalls = Arc::new(AtomicUsize::new(0));
        let mut proc_col = NvidiaProcessMemoryCollector::default();
        for _ in 0..5 {
            let c = pcalls.clone();
            let res = proc_col
                .collect_with(move |_argv, _ms| {
                    let c = c.clone();
                    Box::pin(async move {
                        c.fetch_add(1, Ordering::SeqCst);
                        Ok(NvidiaRunOutcome {
                            code: None,
                            stdout: String::new(),
                            stderr: String::new(),
                            timed_out: true,
                            not_found: false,
                        })
                    })
                })
                .await;
            assert!(res.is_none());
        }
        assert!(proc_col.is_disabled());
        assert_eq!(pcalls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn linux_apps_cgroup_desktop_entries_and_exec_fallback_match_ts() {
        assert_eq!(
            app_id_from_cgroup(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.kde.konsole-12345.scope\n"
            )
            .as_deref(),
            Some("org.kde.konsole")
        );
        assert_eq!(
            app_id_from_cgroup(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-firefox@abc123.service/sub.scope\n"
            )
            .as_deref(),
            Some("firefox")
        );
        assert_eq!(
            app_id_from_cgroup(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-foo\\x2dbar@autostart.service\n"
            )
            .as_deref(),
            Some("foo-bar")
        );
        assert_eq!(app_id_from_cgroup("0::/system.slice/sshd.service\n"), None);

        assert_eq!(
            strip_field_codes("env GDK_BACKEND=x11 /usr/bin/code --arg=%% %F"),
            "env GDK_BACKEND=x11 /usr/bin/code --arg=%"
        );
        assert_eq!(
            exec_binary(Some("env GDK_BACKEND=x11 \"/opt/my app/mybin\" --flag")).as_deref(),
            Some("mybin")
        );

        let mut fs = MemFs::default();
        fs.dir("/home/u/.local/share/applications", &["firefox.desktop", "hidden.desktop"]);
        fs.dir(
            "/usr/share/applications",
            &["firefox.desktop", "term.desktop", "amb1.desktop", "amb2.desktop", "nodisp.desktop"],
        );
        fs.file(
            "/home/u/.local/share/applications/firefox.desktop",
            "[Desktop Entry]\nType=Application\nName=Firefox User\nIcon=firefox\nExec=/usr/bin/firefox %u\n[Desktop Action new]\nName=New Window\n",
        );
        fs.file(
            "/usr/share/applications/firefox.desktop",
            "[Desktop Entry]\nType=Application\nName=Firefox System\nIcon=sys\nExec=/usr/bin/firefox\n",
        );
        fs.file(
            "/home/u/.local/share/applications/hidden.desktop",
            "[Desktop Entry]\nType=Application\nName=Hidden\nHidden=true\nExec=hidden\n",
        );
        fs.file(
            "/usr/share/applications/term.desktop",
            "[Desktop Entry]\nType=Application\nName=Alacritty\nExec=env WAYLAND=1 /usr/bin/alacritty\n",
        );
        fs.file(
            "/usr/share/applications/amb1.desktop",
            "[Desktop Entry]\nType=Application\nName=Amb1\nExec=/usr/bin/sharedbin\n",
        );
        fs.file(
            "/usr/share/applications/amb2.desktop",
            "[Desktop Entry]\nType=Application\nName=Amb2\nExec=/usr/bin/sharedbin\n",
        );
        fs.file(
            "/usr/share/applications/nodisp.desktop",
            "[Desktop Entry]\nType=Application\nName=Helper\nNoDisplay=true\nExec=/usr/bin/helper\n",
        );

        let dirs = desktop_dirs(None, Some("/usr/share"), "/home/u");
        let entries = load_desktop_entries(&dirs, &fs);
        assert_eq!(entries.get("firefox").unwrap().name, "Firefox User");
        assert!(!entries.contains_key("hidden"));

        let procs = vec![
            AppProcess { pid: 10, ppid: 1, name: "firefox-bin".into() },
            AppProcess { pid: 11, ppid: 10, name: "Web Content".into() },
            AppProcess { pid: 20, ppid: 1, name: "alacritty".into() },
            AppProcess { pid: 30, ppid: 1, name: "sharedbin".into() },
            AppProcess { pid: 40, ppid: 1, name: "helper".into() },
        ];
        let apps = collect_apps(&procs, &entries, &|pid| match pid {
            10 | 11 => Some("0::/user.slice/app.slice/app-firefox-10.scope\n".into()),
            _ => Some("0::/user.slice/session-1.scope\n".into()),
        });
        // Sorted alphabetically: Alacritty, Firefox User
        assert_eq!(apps.len(), 2);
        assert_eq!(
            apps[0],
            json!({"id": "term", "name": "Alacritty", "icon": null, "pids": [20]})
        );
        assert_eq!(
            apps[1],
            json!({"id": "firefox", "name": "Firefox User", "icon": "firefox", "pids": [10]})
        );
    }
}
