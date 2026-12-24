//! A Mac's sensors, one tick at a time (`sensors-darwin.ts`): the SMC's temperatures and fans (`smc-darwin.ts`),
//! IOReport's CPU/GPU power and clocks (`ioreport-darwin.ts`), the internal SSD's NAND temperature from the HID event
//! system (`hid-temperature-darwin.ts`) and the power manager's clock tables (`cpu-details-darwin.ts`). Each source is
//! best-effort: one that is missing costs its own figures only.
//!
//! The arithmetic is pure and tested on any OS; only `native` touches IOKit, IOReport and CoreFoundation.

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::darwin_plist::Plist;

// ---- SMC (`smc-darwin.ts`)

/// "TC0P" → 0x54433050: the SMC packs a key big-endian into a u32.
pub(crate) fn four_cc(key: &str) -> u32 {
    let b = key.as_bytes();
    debug_assert_eq!(b.len(), 4);
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

pub(crate) fn four_cc_string(code: u32) -> String {
    code.to_be_bytes().iter().map(|b| *b as char).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SmcKeyInfo {
    pub size: u32,
    pub kind: String,
}

/// A value by its declared type. `flt ` is little-endian (Apple Silicon); fixed-point and integers are big-endian.
/// Unknown types are not guessed at.
pub(crate) fn decode_smc_value(kind: &str, b: &[u8]) -> Option<f64> {
    let need = |n: usize| b.len() >= n;
    match kind {
        "flt " if need(4) => Some(f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64),
        "ui8 " | "flag" if need(1) => Some(b[0] as f64),
        "si8 " if need(1) => Some(b[0] as i8 as f64),
        "ui16" if need(2) => Some(u16::from_be_bytes([b[0], b[1]]) as f64),
        "si16" if need(2) => Some(i16::from_be_bytes([b[0], b[1]]) as f64),
        "ui32" if need(4) => Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64),
        "sp78" if need(2) => Some(i16::from_be_bytes([b[0], b[1]]) as f64 / 256.0),
        "fpe2" if need(2) => Some(u16::from_be_bytes([b[0], b[1]]) as f64 / 4.0),
        _ => None,
    }
}

/// What the sensor code asks of the controller; the real one is `native::Smc`, tests use a key table.
pub(crate) trait SmcReader {
    fn keys_with_prefix(&mut self, prefix: &str) -> Vec<String>;
    fn info(&mut self, key: &str) -> Option<SmcKeyInfo>;
    fn read(&mut self, key: &str, info: &SmcKeyInfo) -> Option<Vec<u8>>;
}

fn read_smc_number(r: &mut dyn SmcReader, key: &str) -> Option<f64> {
    let info = r.info(key)?;
    let bytes = r.read(key, &info)?;
    decode_smc_value(&info.kind, &bytes).filter(|v| v.is_finite())
}

/// Binary search over the controller's sorted index for the first key at or after `prefix`, then read forward while
/// keys carry it. Stops at the first refused index: a skipped key could not be told from the end of the range.
pub(crate) fn keys_in_range(prefix: &str, count: u32, key_at: &mut dyn FnMut(u32) -> Option<u32>) -> Vec<String> {
    if prefix.is_empty() || prefix.len() > 3 {
        return Vec::new();
    }
    let mut padded = prefix.as_bytes().to_vec();
    padded.resize(4, 0);
    let lowest = u32::from_be_bytes([padded[0], padded[1], padded[2], padded[3]]);
    let (mut lo, mut hi) = (0u32, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let Some(code) = key_at(mid) else { return Vec::new() };
        if code < lowest {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let mut found = Vec::new();
    for i in lo..count {
        let Some(code) = key_at(i) else { break };
        let key = four_cc_string(code);
        if !key.starts_with(prefix) {
            break;
        }
        found.push(key);
    }
    found
}

const MIN_PLAUSIBLE_C: f64 = 1.0;
const MAX_PLAUSIBLE_C: f64 = 130.0;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SmcSensor {
    pub key: String,
    pub info: SmcKeyInfo,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct SmcFanPlan {
    pub index: u32,
    pub actual: Option<SmcSensor>,
    pub min: Option<SmcSensor>,
    pub max: Option<SmcSensor>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct SmcPlan {
    pub cpu: Vec<SmcSensor>,
    pub gpu: Vec<SmcSensor>,
    pub fans: Vec<SmcFanPlan>,
}

fn is_alnum(c: u8) -> bool {
    c.is_ascii_alphanumeric()
}

/// Tiers per CPU family; the first tier with any sensor wins, so a mean never mixes a die reading with a proximity one.
/// Apple Silicon: `Tp..`/`Te..` cores, `Tg..` GPU. Intel: `TC<n>C`, else `TC<n>D/E/F` or `TCXC`, else `TC<n>P`; GPU
/// `TG<n>D`, else `TG<n>P`.
type Tier = (&'static [&'static str], fn(&[u8]) -> bool);

fn apple_core(k: &[u8]) -> bool {
    k[0] == b'T' && (k[1] == b'p' || k[1] == b'e') && is_alnum(k[2]) && is_alnum(k[3])
}
fn apple_gpu(k: &[u8]) -> bool {
    k.starts_with(b"Tg") && is_alnum(k[2]) && is_alnum(k[3])
}
fn intel_n(k: &[u8], head: &[u8], tails: &[u8]) -> bool {
    k.starts_with(head) && k[2].is_ascii_digit() && tails.contains(&k[3])
}
fn intel_core(k: &[u8]) -> bool {
    intel_n(k, b"TC", b"C")
}
fn intel_die(k: &[u8]) -> bool {
    k == b"TCXC" || intel_n(k, b"TC", b"DEF")
}
fn intel_proximity(k: &[u8]) -> bool {
    intel_n(k, b"TC", b"P")
}
fn intel_gpu_die(k: &[u8]) -> bool {
    intel_n(k, b"TG", b"D")
}
fn intel_gpu_proximity(k: &[u8]) -> bool {
    intel_n(k, b"TG", b"P")
}

const APPLE_CPU: &[Tier] = &[(&["Te", "Tp"], apple_core)];
const APPLE_GPU: &[Tier] = &[(&["Tg"], apple_gpu)];
const INTEL_CPU: &[Tier] = &[(&["TC"], intel_core), (&["TC"], intel_die), (&["TC"], intel_proximity)];
const INTEL_GPU: &[Tier] = &[(&["TG"], intel_gpu_die), (&["TG"], intel_gpu_proximity)];

/// Kept by name and type, not by today's reading: a core powered down while the plan is built reads 0.
fn first_tier(r: &mut dyn SmcReader, tiers: &[Tier]) -> Vec<SmcSensor> {
    for (prefixes, name_ok) in tiers {
        let mut sensors = Vec::new();
        for prefix in prefixes.iter() {
            for key in r.keys_with_prefix(prefix) {
                if key.len() != 4 || !name_ok(key.as_bytes()) {
                    continue;
                }
                if let Some(info) = r.info(&key).filter(|i| i.kind == "flt " || i.kind == "sp78") {
                    sensors.push(SmcSensor { key, info });
                }
            }
        }
        if !sensors.is_empty() {
            return sensors;
        }
    }
    Vec::new()
}

const MAX_FANS: u32 = 10;

fn fan_sensor(r: &mut dyn SmcReader, key: &str) -> Option<SmcSensor> {
    let info = r.info(key).filter(|i| i.kind == "flt " || i.kind == "fpe2")?;
    Some(SmcSensor { key: key.to_string(), info })
}

/// Every fan `FNum` counts; a fanless Mac gets none.
pub(crate) fn plan_fans(r: &mut dyn SmcReader) -> Vec<SmcFanPlan> {
    let Some(count) = read_smc_number(r, "FNum").filter(|c| c.fract() == 0.0 && *c > 0.0) else { return Vec::new() };
    let mut fans = Vec::new();
    for n in 0..(count as u32).min(MAX_FANS) {
        let Some(actual) = fan_sensor(r, &format!("F{n}Ac")) else { continue };
        let min = fan_sensor(r, &format!("F{n}Mn"));
        let max = fan_sensor(r, &format!("F{n}Mx"));
        fans.push(SmcFanPlan { index: n, actual: Some(actual), min, max });
    }
    fans
}

pub(crate) fn plan_smc(r: &mut dyn SmcReader, apple_silicon: bool) -> SmcPlan {
    SmcPlan {
        cpu: first_tier(r, if apple_silicon { APPLE_CPU } else { INTEL_CPU }),
        gpu: first_tier(r, if apple_silicon { APPLE_GPU } else { INTEL_GPU }),
        fans: plan_fans(r),
    }
}

fn read_value(r: &mut dyn SmcReader, s: &SmcSensor) -> Option<f64> {
    let bytes = r.read(&s.key, &s.info)?;
    decode_smc_value(&s.info.kind, &bytes).filter(|v| v.is_finite())
}

fn read_celsius(r: &mut dyn SmcReader, s: &SmcSensor) -> Option<f64> {
    read_value(r, s).filter(|c| (MIN_PLAUSIBLE_C..=MAX_PLAUSIBLE_C).contains(c))
}

fn read_fan_limit(r: &mut dyn SmcReader, s: &SmcSensor) -> Option<f64> {
    read_value(r, s).filter(|v| *v > 0.0).map(f64::round)
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// What one tick may spend on the controller (ms); readings older than `SMC_FULL_READ_AFTER_MS` are all retaken.
pub(crate) const SMC_TICK_BUDGET_MS: f64 = 4.0;
pub(crate) const SMC_FULL_READ_AFTER_MS: f64 = 10_000.0;

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct SmcReadings {
    pub cpu_c: Option<f64>,
    pub gpu_c: Option<f64>,
    /// (index, rpm, min, max)
    pub fans: Vec<(u32, f64, Option<f64>, Option<f64>)>,
}

/// Fans' speeds every tick; every temperature and fan limit keeps its latest reading and is refreshed round-robin
/// within the budget. A temperature is the mean of every sensor's latest reading, so it does not jump with which
/// sensors happened to be read this tick.
pub(crate) struct SmcSampler {
    plan: SmcPlan,
    /// (sensor, is a temperature)
    slow: Vec<(SmcSensor, bool)>,
    latest: HashMap<String, f64>,
    cursor: usize,
    last_at: Option<f64>,
}

impl SmcSampler {
    pub(crate) fn new(plan: SmcPlan) -> Self {
        let mut slow: Vec<(SmcSensor, bool)> = plan.cpu.iter().chain(&plan.gpu).map(|s| (s.clone(), true)).collect();
        for fan in &plan.fans {
            for s in [&fan.min, &fan.max].into_iter().flatten() {
                slow.push((s.clone(), false));
            }
        }
        SmcSampler { plan, slow, latest: HashMap::new(), cursor: 0, last_at: None }
    }

    fn refresh(&mut self, r: &mut dyn SmcReader, i: usize) {
        let (sensor, temp) = &self.slow[i];
        let v = if *temp { read_celsius(r, sensor) } else { read_fan_limit(r, sensor) };
        match v {
            Some(v) => self.latest.insert(sensor.key.clone(), v),
            None => self.latest.remove(&sensor.key),
        };
    }

    fn mean(&self, sensors: &[SmcSensor]) -> Option<f64> {
        let vals: Vec<f64> = sensors.iter().filter_map(|s| self.latest.get(&s.key).copied()).collect();
        (!vals.is_empty()).then(|| round1(vals.iter().sum::<f64>() / vals.len() as f64))
    }

    pub(crate) fn read(&mut self, r: &mut dyn SmcReader, clock: &mut dyn FnMut() -> f64) -> SmcReadings {
        let start = clock();
        let speeds: Vec<Option<f64>> = self
            .plan
            .fans
            .iter()
            .map(|f| f.actual.as_ref().and_then(|s| read_value(r, s)).filter(|v| *v >= 0.0).map(f64::round))
            .collect();
        if self.last_at.is_none_or(|last| start - last > SMC_FULL_READ_AFTER_MS) {
            for i in 0..self.slow.len() {
                self.refresh(r, i);
            }
            self.cursor = 0;
        } else {
            // At least one a tick, so a slow controller still gets round to every sensor.
            let mut done = 0;
            while done < self.slow.len() && (done == 0 || clock() - start < SMC_TICK_BUDGET_MS) {
                self.refresh(r, self.cursor);
                self.cursor = (self.cursor + 1) % self.slow.len();
                done += 1;
            }
        }
        self.last_at = Some(start);

        let mut fans = Vec::new();
        for (fan, rpm) in self.plan.fans.iter().zip(speeds) {
            let Some(rpm) = rpm else { continue };
            let min = fan.min.as_ref().and_then(|s| self.latest.get(&s.key).copied());
            let max = fan.max.as_ref().and_then(|s| self.latest.get(&s.key).copied());
            // A floor above the ceiling is a misread, and neither half can be trusted.
            let (min, max) = match (min, max) {
                (Some(a), Some(b)) if a > b => (None, None),
                other => other,
            };
            fans.push((fan.index, rpm, min, max));
        }
        SmcReadings { cpu_c: self.mean(&self.plan.cpu), gpu_c: self.mean(&self.plan.gpu), fans }
    }
}

/// Mission Center's Fan page: a Mac names none of its fans, so they are "Fan 1", "Fan 2".
pub(crate) fn to_fan_metrics(fans: &[(u32, f64, Option<f64>, Option<f64>)]) -> Vec<Value> {
    fans.iter()
        .map(|(index, rpm, min, max)| {
            let mut o = serde_json::Map::new();
            o.insert("id".into(), json!(format!("smc/fan{index}")));
            o.insert("label".into(), json!(format!("Fan {}", index + 1)));
            o.insert("rpm".into(), super::json_num(*rpm));
            if let Some(v) = min {
                o.insert("minRpm".into(), super::json_num(*v));
            }
            if let Some(v) = max {
                o.insert("maxRpm".into(), super::json_num(*v));
            }
            Value::Object(o)
        })
        .collect()
}

// ---- clock tables (`cpu-details-darwin.ts`)

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct DvfsTables {
    pub ecpu_mhz: Vec<f64>,
    pub pcpu_mhz: Vec<f64>,
    pub gpu_mhz: Vec<f64>,
}

pub(crate) const PMGR_ARGV: [&str; 7] = ["ioreg", "-a", "-r", "-d", "1", "-n", "pmgr"];

/// Little-endian u32 (frequency, voltage) pairs. Hz on an M1; a table topping out below 10^8 is kHz (a core above
/// 4.29 GHz cannot be written in Hz in a u32). A table with no plausible clock yields nothing.
pub(crate) fn parse_dvfs_table(bytes: Option<&[u8]>) -> Vec<f64> {
    let Some(b) = bytes.filter(|b| b.len() >= 8) else { return Vec::new() };
    let raw: Vec<f64> = b.chunks_exact(8).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64).collect();
    let top = raw.iter().copied().fold(f64::MIN, f64::max);
    let divisor = if top >= 1e8 {
        1e6
    } else if top >= 1e5 {
        1e3
    } else {
        return Vec::new();
    };
    raw.iter().map(|f| (f / divisor).round()).collect()
}

/// `voltage-states1-sram` efficiency cores, `voltage-states5-sram` performance cores, `voltage-states9` GPU.
pub(crate) fn parse_pmgr_dvfs(root: Option<&Plist>) -> Option<DvfsTables> {
    let entry = root?.array()?.first()?;
    entry.dict()?;
    let table = |k: &str| parse_dvfs_table(entry.get(k).and_then(Plist::data));
    let t = DvfsTables {
        ecpu_mhz: table("voltage-states1-sram"),
        pcpu_mhz: table("voltage-states5-sram"),
        gpu_mhz: table("voltage-states9"),
    };
    (!t.ecpu_mhz.is_empty() || !t.pcpu_mhz.is_empty() || !t.gpu_mhz.is_empty()).then_some(t)
}

// ---- IOReport (`ioreport-darwin.ts`)

pub(crate) const ENERGY_GROUP: &str = "Energy Model";
pub(crate) const CPU_STATS_GROUP: &str = "CPU Stats";
pub(crate) const CPU_CORE_STATES: &str = "CPU Core Performance States";
pub(crate) const GPU_STATS_GROUP: &str = "GPU Stats";
pub(crate) const GPU_STATES: &str = "GPU Performance States";
const GPU_CHANNEL: &str = "GPUPH";

fn is_cpu_energy(name: &str) -> bool {
    name.ends_with("CPU Energy")
}
fn is_gpu_energy(name: &str) -> bool {
    name == "GPU Energy"
}

pub(crate) fn is_wanted_channel(group: &str, subgroup: &str, name: &str) -> bool {
    match group {
        ENERGY_GROUP => is_cpu_energy(name) || is_gpu_energy(name),
        CPU_STATS_GROUP => subgroup == CPU_CORE_STATES,
        GPU_STATS_GROUP => subgroup == GPU_STATES && name == GPU_CHANNEL,
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct IoReportChannel {
    pub group: String,
    pub subgroup: String,
    pub name: String,
    pub unit: String,
    pub value: Option<f64>,
    /// (state name, residency)
    pub states: Option<Vec<(String, f64)>>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct IoReportFigures {
    pub cpu_power_w: Option<f64>,
    pub gpu_power_w: Option<f64>,
    pub cpu_mhz: Option<f64>,
    pub gpu_mhz: Option<f64>,
}

pub(crate) fn joules(value: f64, unit: &str) -> Option<f64> {
    match unit.trim() {
        "mJ" => Some(value / 1e3),
        "uJ" => Some(value / 1e6),
        "nJ" => Some(value / 1e9),
        _ => None,
    }
}

fn is_idle_state(name: &str) -> bool {
    matches!(name, "IDLE" | "DOWN" | "OFF")
}

/// (cycles, active time) of one channel against its clock table; `None` when it ran in a state the table has no
/// clock for (the table describes another chip).
pub(crate) fn active_cycles(states: &[(String, f64)], clocks: &[f64]) -> Option<(f64, f64)> {
    let Some(first) = states.iter().position(|(n, _)| !is_idle_state(n)) else { return Some((0.0, 0.0)) };
    let (mut cycles, mut time) = (0.0, 0.0);
    for (i, (_, residency)) in states.iter().enumerate().skip(first) {
        if !(*residency > 0.0) {
            continue;
        }
        let mhz = clocks.get(i - first)?;
        cycles += residency * mhz;
        time += residency;
    }
    Some((cycles, time))
}

fn watts(channels: &[IoReportChannel], elapsed_sec: f64, matches: fn(&str) -> bool) -> Option<f64> {
    let mut total = 0.0;
    let mut found = false;
    for c in channels {
        if c.group != ENERGY_GROUP || !matches(&c.name) {
            continue;
        }
        let Some(v) = c.value else { continue };
        let j = joules(v, &c.unit).filter(|j| *j >= 0.0)?;
        total += j;
        found = true;
    }
    (found && elapsed_sec > 0.0).then(|| (total / elapsed_sec * 1000.0).round() / 1000.0)
}

/// Every channel must map: a core of a kind the tables do not describe would drop out of the mean silently.
fn weighted_clock<'a>(channels: impl Iterator<Item = &'a IoReportChannel>, table: impl Fn(&IoReportChannel) -> Option<&'a [f64]>) -> Option<f64> {
    let (mut cycles, mut time) = (0.0, 0.0);
    for c in channels {
        let clocks = table(c).filter(|t| !t.is_empty())?;
        let (cy, t) = active_cycles(c.states.as_deref()?, clocks)?;
        cycles += cy;
        time += t;
    }
    (time > 0.0).then(|| (cycles / time).round())
}

pub(crate) fn summarize_io_report(channels: &[IoReportChannel], elapsed_sec: f64, tables: Option<&DvfsTables>) -> IoReportFigures {
    let mut out = IoReportFigures {
        cpu_power_w: watts(channels, elapsed_sec, is_cpu_energy),
        gpu_power_w: watts(channels, elapsed_sec, is_gpu_energy),
        ..Default::default()
    };
    let Some(t) = tables else { return out };
    let cores = channels.iter().filter(|c| c.group == CPU_STATS_GROUP && c.subgroup == CPU_CORE_STATES);
    out.cpu_mhz = weighted_clock(cores, |c| {
        if c.name.starts_with("ECPU") {
            Some(&t.ecpu_mhz[..])
        } else if c.name.starts_with("PCPU") {
            Some(&t.pcpu_mhz[..])
        } else {
            None
        }
    });
    // The GPU table opens with a 0 MHz off state, which the residencies list separately as "OFF".
    let gpu_clocks: Vec<f64> = t.gpu_mhz.iter().copied().filter(|m| *m > 0.0).collect();
    let gpu = channels.iter().filter(|c| c.group == GPU_STATS_GROUP && c.subgroup == GPU_STATES && c.name == GPU_CHANNEL);
    out.gpu_mhz = weighted_clock(gpu, |_| Some(&gpu_clocks[..]));
    out
}

/// A sample older than this is not diffed against: an average over a gap is not the current figure.
pub(crate) const MAX_SAMPLE_GAP_SEC: f64 = 10.0;

// ---- the drive (`hid-temperature-darwin.ts`)

pub(crate) const NAND_REFRESH_MS: f64 = 10_000.0;

/// "NAND CH0 temp".
pub(crate) fn is_nand_sensor(name: &str) -> bool {
    name.strip_prefix("NAND CH")
        .and_then(|r| r.strip_suffix(" temp"))
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// The hottest plausible channel, which is the one the drive throttles on.
pub(crate) fn drive_temperature(readings: &[Option<f64>]) -> Option<f64> {
    readings
        .iter()
        .flatten()
        .copied()
        .filter(|c| (MIN_PLAUSIBLE_C..=MAX_PLAUSIBLE_C).contains(c))
        .fold(None, |a: Option<f64>, c| Some(a.map_or(c, |a| a.max(c))))
        .map(round1)
}

// ---- one tick

/// One tick of every sensor (`DarwinSensorReadings`).
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Sensors {
    pub cpu_c: Option<f64>,
    pub gpu_c: Option<f64>,
    pub fans: Vec<Value>,
    pub drive_c: Option<f64>,
    pub cpu_power_w: Option<f64>,
    pub cpu_mhz: Option<f64>,
    pub gpu_power_w: Option<f64>,
    pub gpu_mhz: Option<f64>,
    pub gpu_max_mhz: Option<f64>,
}

pub(crate) fn combine(smc: Option<SmcReadings>, io: Option<IoReportFigures>, drive_c: Option<f64>, tables: Option<&DvfsTables>) -> Sensors {
    let smc = smc.unwrap_or_default();
    let io = io.unwrap_or_default();
    let gpu_max_mhz = tables.and_then(|t| t.gpu_mhz.iter().copied().filter(|m| *m > 0.0).reduce(f64::max));
    Sensors {
        cpu_c: smc.cpu_c,
        gpu_c: smc.gpu_c,
        fans: to_fan_metrics(&smc.fans),
        drive_c,
        cpu_power_w: io.cpu_power_w,
        cpu_mhz: io.cpu_mhz,
        gpu_power_w: io.gpu_power_w,
        gpu_mhz: io.gpu_mhz,
        gpu_max_mhz,
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod native {
    //! IOKit's AppleSMC user client, IOReport and the HID event system. Every object here lives for the process: the
    //! SMC connection is a Mach port, the IOReport subscription and the HID services are CF objects that later calls
    //! read through. All of it sits behind one mutex, so no two threads touch them at once.
    #![allow(non_upper_case_globals, non_snake_case)]

    use super::*;
    use std::ffi::{c_char, c_void, CStr};
    use std::sync::Mutex;
    use std::time::Instant;

    type CFRef = *const c_void;
    const UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(alloc: CFRef, s: *const c_char, enc: u32) -> CFRef;
        fn CFStringGetCString(s: CFRef, buf: *mut c_char, size: isize, enc: u32) -> u8;
        fn CFStringGetTypeID() -> usize;
        fn CFGetTypeID(r: CFRef) -> usize;
        fn CFRelease(r: CFRef);
        fn CFDictionaryGetValue(d: CFRef, k: CFRef) -> CFRef;
        fn CFDictionaryCreateMutableCopy(alloc: CFRef, cap: isize, d: CFRef) -> CFRef;
        fn CFDictionarySetValue(d: CFRef, k: CFRef, v: CFRef);
        fn CFArrayGetCount(a: CFRef) -> isize;
        fn CFArrayGetValueAtIndex(a: CFRef, i: isize) -> CFRef;
        fn CFArrayCreateMutableCopy(alloc: CFRef, cap: isize, a: CFRef) -> CFRef;
        fn CFArrayRemoveValueAtIndex(a: CFRef, i: isize);
    }

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOServiceMatching(name: *const c_char) -> CFRef;
        fn IOServiceGetMatchingService(main_port: u32, matching: CFRef) -> u32;
        fn IOServiceOpen(service: u32, task: u32, kind: u32, connect: *mut u32) -> i32;
        fn IOObjectRelease(o: u32) -> i32;
        fn IOConnectCallStructMethod(conn: u32, selector: u32, input: *const c_void, in_size: usize, output: *mut c_void, out_size: *mut usize) -> i32;
        fn IOHIDEventSystemClientCreate(alloc: CFRef) -> CFRef;
        fn IOHIDEventSystemClientCopyServices(client: CFRef) -> CFRef;
        fn IOHIDServiceClientCopyProperty(service: CFRef, key: CFRef) -> CFRef;
        fn IOHIDServiceClientCopyEvent(service: CFRef, kind: i64, options: i32, timestamp: i64) -> CFRef;
        fn IOHIDEventGetFloatValue(event: CFRef, field: i32) -> f64;
    }

    #[link(name = "IOReport", kind = "dylib")]
    extern "C" {
        fn IOReportCopyAllChannels(a: u64, b: u64) -> CFRef;
        fn IOReportCreateSubscription(alloc: CFRef, desired: CFRef, subscribed: *mut CFRef, id: u64, b: CFRef) -> CFRef;
        fn IOReportCreateSamples(sub: CFRef, channels: CFRef, b: CFRef) -> CFRef;
        fn IOReportCreateSamplesDelta(a: CFRef, b: CFRef, c: CFRef) -> CFRef;
        fn IOReportChannelGetGroup(item: CFRef) -> CFRef;
        fn IOReportChannelGetSubGroup(item: CFRef) -> CFRef;
        fn IOReportChannelGetChannelName(item: CFRef) -> CFRef;
        fn IOReportChannelGetUnitLabel(item: CFRef) -> CFRef;
        fn IOReportSimpleGetIntegerValue(item: CFRef, index: i32) -> i64;
        fn IOReportStateGetCount(item: CFRef) -> i32;
        fn IOReportStateGetNameForIndex(item: CFRef, index: i32) -> CFRef;
        fn IOReportStateGetResidency(item: CFRef, index: i32) -> i64;
    }

    extern "C" {
        static mach_task_self_: u32;
    }

    fn cfstr(s: &CStr) -> CFRef {
        // SAFETY: a NUL-terminated C string; the caller owns the result.
        unsafe { CFStringCreateWithCString(std::ptr::null(), s.as_ptr(), UTF8) }
    }

    fn text(r: CFRef) -> Option<String> {
        if r.is_null() {
            return None;
        }
        let mut buf = [0 as c_char; 1024];
        // SAFETY: `r` is a live CF object; the buffer and its length are passed.
        unsafe {
            if CFGetTypeID(r) != CFStringGetTypeID() || CFStringGetCString(r, buf.as_mut_ptr(), buf.len() as isize, UTF8) == 0 {
                return None;
            }
            Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
        }
    }

    fn release(r: CFRef) {
        if !r.is_null() {
            // SAFETY: an object this code owns, released once.
            unsafe { CFRelease(r) }
        }
    }

    // ---- SMC

    const SMC_KEY_DATA_BYTES: usize = 80;
    const OFF_KEY: usize = 0;
    const OFF_DATA_SIZE: usize = 28;
    const OFF_DATA_TYPE: usize = 32;
    const OFF_RESULT: usize = 40;
    const OFF_DATA8: usize = 42;
    const OFF_DATA32: usize = 44;
    const OFF_BYTES: usize = 48;
    const MAX_VALUE_BYTES: u32 = 32;
    const CMD_READ_BYTES: u8 = 5;
    const CMD_READ_INDEX: u8 = 8;
    const CMD_READ_KEYINFO: u8 = 9;

    pub(crate) struct Smc {
        conn: u32,
        input: [u8; SMC_KEY_DATA_BYTES],
        output: [u8; SMC_KEY_DATA_BYTES],
        info_cache: HashMap<String, Option<SmcKeyInfo>>,
        prefix_cache: HashMap<String, Vec<String>>,
        key_count: Option<u32>,
    }

    fn u32_at(b: &[u8], off: usize) -> u32 {
        u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
    }

    impl Smc {
        fn open() -> Option<Smc> {
            // SAFETY: IOKit calls with a NUL-terminated class name and out-pointers to locals; the matching dictionary
            // is consumed by IOServiceGetMatchingService.
            unsafe {
                let matching = IOServiceMatching(c"AppleSMC".as_ptr());
                if matching.is_null() {
                    return None;
                }
                let service = IOServiceGetMatchingService(0, matching);
                if service == 0 {
                    return None;
                }
                let mut conn = 0u32;
                let kr = IOServiceOpen(service, mach_task_self_, 0, &mut conn);
                IOObjectRelease(service);
                (kr == 0 && conn != 0).then(|| Smc {
                    conn,
                    input: [0; SMC_KEY_DATA_BYTES],
                    output: [0; SMC_KEY_DATA_BYTES],
                    info_cache: HashMap::new(),
                    prefix_cache: HashMap::new(),
                    key_count: None,
                })
            }
        }

        fn request(&mut self, cmd: u8, key: u32, data_size: u32, data32: u32) {
            self.input = [0; SMC_KEY_DATA_BYTES];
            self.input[OFF_KEY..OFF_KEY + 4].copy_from_slice(&key.to_le_bytes());
            self.input[OFF_DATA_SIZE..OFF_DATA_SIZE + 4].copy_from_slice(&data_size.to_le_bytes());
            self.input[OFF_DATA8] = cmd;
            self.input[OFF_DATA32..OFF_DATA32 + 4].copy_from_slice(&data32.to_le_bytes());
        }

        fn call(&mut self) -> bool {
            self.output = [0; SMC_KEY_DATA_BYTES];
            let mut out_size = SMC_KEY_DATA_BYTES;
            // SAFETY: both buffers are sizeof(SMCKeyData_t) and live for the call.
            let kr = unsafe {
                IOConnectCallStructMethod(
                    self.conn,
                    2,
                    self.input.as_ptr().cast(),
                    SMC_KEY_DATA_BYTES,
                    self.output.as_mut_ptr().cast(),
                    &mut out_size,
                )
            };
            kr == 0 && self.output[OFF_RESULT] == 0
        }

        fn key_at(&mut self, index: u32) -> Option<u32> {
            self.request(CMD_READ_INDEX, 0, 0, index);
            self.call().then(|| u32_at(&self.output, OFF_KEY))
        }
    }

    impl SmcReader for Smc {
        fn info(&mut self, key: &str) -> Option<SmcKeyInfo> {
            if let Some(cached) = self.info_cache.get(key) {
                return cached.clone();
            }
            self.request(CMD_READ_KEYINFO, four_cc(key), 0, 0);
            let info = self
                .call()
                .then(|| SmcKeyInfo {
                    size: u32_at(&self.output, OFF_DATA_SIZE),
                    kind: four_cc_string(u32_at(&self.output, OFF_DATA_TYPE)),
                })
                .filter(|i| i.size > 0 && i.size <= MAX_VALUE_BYTES);
            self.info_cache.insert(key.to_string(), info.clone());
            info
        }

        fn read(&mut self, key: &str, info: &SmcKeyInfo) -> Option<Vec<u8>> {
            self.request(CMD_READ_BYTES, four_cc(key), info.size, 0);
            self.call().then(|| self.output[OFF_BYTES..OFF_BYTES + info.size as usize].to_vec())
        }

        fn keys_with_prefix(&mut self, prefix: &str) -> Vec<String> {
            if let Some(found) = self.prefix_cache.get(prefix) {
                return found.clone();
            }
            let count = match self.key_count {
                Some(c) => c,
                None => {
                    let c = read_smc_number(self, "#KEY").map_or(0, |n| n as u32);
                    self.key_count = Some(c);
                    c
                }
            };
            let found = keys_in_range(prefix, count, &mut |i| self.key_at(i));
            self.prefix_cache.insert(prefix.to_string(), found.clone());
            found
        }
    }

    // ---- IOReport

    struct IoReport {
        subscription: CFRef,
        channels: CFRef,
        channels_key: CFRef,
        labels: HashMap<String, (String, Vec<String>)>,
        previous: Option<(CFRef, Instant)>,
    }

    impl IoReport {
        fn open() -> Option<IoReport> {
            let channels_key = cfstr(c"IOReportChannels");
            // SAFETY: IOReport/CF calls on objects this function owns or borrows from `all` while it lives.
            unsafe {
                let all = IOReportCopyAllChannels(0, 0);
                if all.is_null() {
                    release(channels_key);
                    return None;
                }
                let list = CFDictionaryGetValue(all, channels_key);
                if list.is_null() {
                    release(all);
                    release(channels_key);
                    return None;
                }
                let count = CFArrayGetCount(list);
                let mut keep = Vec::with_capacity(count as usize);
                for i in 0..count {
                    let ch = CFArrayGetValueAtIndex(list, i);
                    let group = text(IOReportChannelGetGroup(ch)).unwrap_or_default();
                    keep.push(
                        matches!(group.as_str(), ENERGY_GROUP | CPU_STATS_GROUP | GPU_STATS_GROUP)
                            && is_wanted_channel(
                                &group,
                                &text(IOReportChannelGetSubGroup(ch)).unwrap_or_default(),
                                &text(IOReportChannelGetChannelName(ch)).unwrap_or_default(),
                            ),
                    );
                }
                if !keep.contains(&true) {
                    release(all);
                    release(channels_key);
                    return None;
                }
                let filtered = CFArrayCreateMutableCopy(std::ptr::null(), 0, list);
                for i in (0..count).rev() {
                    if !keep[i as usize] {
                        CFArrayRemoveValueAtIndex(filtered, i);
                    }
                }
                let desired = CFDictionaryCreateMutableCopy(std::ptr::null(), 0, all);
                CFDictionarySetValue(desired, channels_key, filtered);
                release(filtered);
                release(all);
                let mut subscribed: CFRef = std::ptr::null();
                let subscription = IOReportCreateSubscription(std::ptr::null(), desired, &mut subscribed, 0, std::ptr::null());
                if subscription.is_null() {
                    release(desired);
                    release(channels_key);
                    return None;
                }
                let channels = if subscribed.is_null() {
                    desired
                } else {
                    release(desired);
                    subscribed
                };
                Some(IoReport { subscription, channels, channels_key, labels: HashMap::new(), previous: None })
            }
        }

        fn diff(&mut self, older: CFRef, newer: CFRef) -> Option<Vec<IoReportChannel>> {
            // SAFETY: both samples are live; the delta is released before returning.
            unsafe {
                let delta = IOReportCreateSamplesDelta(older, newer, std::ptr::null());
                if delta.is_null() {
                    return None;
                }
                let items = CFDictionaryGetValue(delta, self.channels_key);
                let mut out = Vec::new();
                if !items.is_null() {
                    for i in 0..CFArrayGetCount(items) {
                        let item = CFArrayGetValueAtIndex(items, i);
                        let group = text(IOReportChannelGetGroup(item)).unwrap_or_default();
                        let subgroup = text(IOReportChannelGetSubGroup(item)).unwrap_or_default();
                        let name = text(IOReportChannelGetChannelName(item)).unwrap_or_default();
                        let energy = group == ENERGY_GROUP;
                        let state_count = if energy { 0 } else { IOReportStateGetCount(item).max(0) };
                        let id = format!("{group}\0{subgroup}\0{name}");
                        let stale = self.labels.get(&id).is_none_or(|(_, s)| s.len() != state_count as usize);
                        if stale {
                            let states = (0..state_count).map(|s| text(IOReportStateGetNameForIndex(item, s)).unwrap_or_default()).collect();
                            let unit = text(IOReportChannelGetUnitLabel(item)).unwrap_or_default().trim().to_string();
                            self.labels.insert(id.clone(), (unit, states));
                        }
                        let (unit, states) = &self.labels[&id];
                        out.push(IoReportChannel {
                            unit: unit.clone(),
                            value: energy.then(|| IOReportSimpleGetIntegerValue(item, 0) as f64),
                            states: (!energy).then(|| {
                                states.iter().enumerate().map(|(s, n)| (n.clone(), IOReportStateGetResidency(item, s as i32) as f64)).collect()
                            }),
                            group,
                            subgroup,
                            name,
                        });
                    }
                }
                release(delta);
                (!items.is_null()).then_some(out)
            }
        }

        /// The change since the previous call; `None` on the first call, after a gap, or when a sample failed (a
        /// failed sample keeps the previous baseline).
        fn delta(&mut self, tables: Option<&DvfsTables>) -> Option<IoReportFigures> {
            // SAFETY: the subscription and channel list live for the process.
            let sample = unsafe { IOReportCreateSamples(self.subscription, self.channels, std::ptr::null()) };
            let at = Instant::now();
            if sample.is_null() {
                return None;
            }
            let older = self.previous.replace((sample, at))?;
            let elapsed = at.duration_since(older.1).as_secs_f64();
            let figures = (elapsed > 0.0 && elapsed <= MAX_SAMPLE_GAP_SEC)
                .then(|| self.diff(older.0, sample))
                .flatten()
                .map(|ch| summarize_io_report(&ch, elapsed, tables));
            release(older.0);
            figures
        }
    }

    // ---- HID NAND sensors

    const TEMPERATURE_EVENT: i64 = 15;
    const TEMPERATURE_FIELD: i32 = 15 << 16;

    struct Nand {
        nand: Vec<CFRef>,
        last: Option<(Instant, Option<f64>)>,
    }

    impl Nand {
        fn open() -> Option<Nand> {
            // SAFETY: the client and its services array stay alive for the process — a service reference is valid only
            // while the array that handed it out is.
            unsafe {
                let client = IOHIDEventSystemClientCreate(std::ptr::null());
                if client.is_null() {
                    return None;
                }
                let services = IOHIDEventSystemClientCopyServices(client);
                if services.is_null() {
                    release(client);
                    return None;
                }
                let product = cfstr(c"Product");
                let mut nand = Vec::new();
                for i in 0..CFArrayGetCount(services) {
                    let service = CFArrayGetValueAtIndex(services, i);
                    let name = IOHIDServiceClientCopyProperty(service, product);
                    if text(name).is_some_and(|n| is_nand_sensor(&n)) {
                        nand.push(service);
                    }
                    release(name);
                }
                release(product);
                if nand.is_empty() {
                    release(services);
                    release(client);
                    return None;
                }
                Some(Nand { nand, last: None })
            }
        }

        /// At most one reading per `NAND_REFRESH_MS` (one costs 1.7 ms); the last one stands in between.
        fn read(&mut self) -> Option<f64> {
            let now = Instant::now();
            if let Some((at, v)) = self.last {
                if now.duration_since(at).as_secs_f64() * 1000.0 < NAND_REFRESH_MS {
                    return v;
                }
            }
            let readings: Vec<Option<f64>> = self
                .nand
                .iter()
                .map(|s| {
                    // SAFETY: a service from the array kept alive in `open`; the event is released after reading.
                    unsafe {
                        let event = IOHIDServiceClientCopyEvent(*s, TEMPERATURE_EVENT, 0, 0);
                        if event.is_null() {
                            return None;
                        }
                        let c = IOHIDEventGetFloatValue(event, TEMPERATURE_FIELD);
                        release(event);
                        c.is_finite().then_some(c)
                    }
                })
                .collect();
            let v = drive_temperature(&readings);
            self.last = Some((now, v));
            v
        }
    }

    // ---- together

    struct All {
        smc: Option<(Smc, SmcSampler)>,
        io: Option<IoReport>,
        nand: Option<Nand>,
        epoch: Instant,
    }

    struct Shared(Option<All>);
    // SAFETY: the CF references are only ever used under the mutex below.
    unsafe impl Send for Shared {}

    static SENSORS: Mutex<Shared> = Mutex::new(Shared(None));

    fn apple_silicon() -> bool {
        super::super::native::sysctl_i64(c"hw.optional.arm64") == Some(1.0)
    }

    /// The power manager's clock tables, and when they were last asked for.
    static DVFS: Mutex<(Option<DvfsTables>, Option<Instant>)> = Mutex::new((None, None));

    /// The clock tables, read from `ioreg` on first use and retried a minute after a failure. `ioreg` runs outside
    /// both locks (it may take its whole 5 s), so a tick meanwhile goes on without clocks rather than waiting.
    fn dvfs_tables() -> Option<DvfsTables> {
        {
            let mut g = DVFS.lock().unwrap_or_else(|e| e.into_inner());
            if g.0.is_some() || g.1.is_some_and(|t| t.elapsed().as_secs() < 60) {
                return g.0.clone();
            }
            g.1 = Some(Instant::now());
        }
        let read = super::super::native::run(&PMGR_ARGV, std::time::Duration::from_secs(5))
            .and_then(|xml| parse_pmgr_dvfs(crate::darwin_plist::parse_plist_xml(&xml).as_ref()));
        let mut g = DVFS.lock().unwrap_or_else(|e| e.into_inner());
        if g.0.is_none() {
            g.0 = read;
        }
        g.0.clone()
    }

    /// Everything opened on first use (~70 ms: the SMC plan, IOReport's channel walk and the HID services).
    fn with_all<T>(f: impl FnOnce(&mut All) -> T) -> T {
        let mut guard = SENSORS.lock().unwrap_or_else(|e| e.into_inner());
        let all = guard.0.get_or_insert_with(|| {
            let silicon = apple_silicon();
            let smc = Smc::open().map(|mut smc| {
                let plan = plan_smc(&mut smc, silicon);
                (smc, SmcSampler::new(plan))
            });
            All {
                smc,
                io: if silicon { IoReport::open() } else { None },
                nand: if silicon { Nand::open() } else { None },
                epoch: Instant::now(),
            }
        });
        f(all)
    }

    /// One tick of every sensor.
    pub(crate) fn read() -> Sensors {
        let dvfs = dvfs_tables();
        with_all(|all| {
            let epoch = all.epoch;
            let smc = all.smc.as_mut().map(|(smc, sampler)| sampler.read(smc, &mut || epoch.elapsed().as_secs_f64() * 1000.0));
            let io = all.io.as_mut().and_then(|io| io.delta(dvfs.as_ref()));
            let drive = all.nand.as_mut().and_then(Nand::read);
            combine(smc, io, drive, dvfs.as_ref())
        })
    }

    /// The power manager's clock tables, for the CPU inventory's top clock.
    pub(crate) fn dvfs() -> Option<DvfsTables> {
        dvfs_tables()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Table {
        keys: Vec<(String, SmcKeyInfo, Vec<u8>)>,
        reads: usize,
    }

    impl Table {
        fn new(mut keys: Vec<(&str, &str, Vec<u8>)>) -> Self {
            keys.sort_by_key(|(k, _, _)| four_cc(k));
            Table {
                keys: keys
                    .into_iter()
                    .map(|(k, t, b)| (k.to_string(), SmcKeyInfo { size: b.len() as u32, kind: t.to_string() }, b))
                    .collect(),
                reads: 0,
            }
        }
        fn set(&mut self, key: &str, b: Vec<u8>) {
            self.keys.iter_mut().find(|(k, _, _)| k == key).unwrap().2 = b;
        }
    }

    impl SmcReader for Table {
        fn keys_with_prefix(&mut self, prefix: &str) -> Vec<String> {
            let codes: Vec<u32> = self.keys.iter().map(|(k, _, _)| four_cc(k)).collect();
            keys_in_range(prefix, codes.len() as u32, &mut |i| codes.get(i as usize).copied())
        }
        fn info(&mut self, key: &str) -> Option<SmcKeyInfo> {
            self.keys.iter().find(|(k, _, _)| k == key).map(|(_, i, _)| i.clone())
        }
        fn read(&mut self, key: &str, _: &SmcKeyInfo) -> Option<Vec<u8>> {
            self.reads += 1;
            self.keys.iter().find(|(k, _, _)| k == key).map(|(_, _, b)| b.clone())
        }
    }

    fn flt(v: f32) -> Vec<u8> {
        v.to_le_bytes().to_vec()
    }

    #[test]
    fn four_cc_round_trips_and_values_decode_by_type() {
        assert_eq!(four_cc("TC0P"), 0x5443_3050);
        assert_eq!(four_cc_string(0x5443_3050), "TC0P");
        assert_eq!(decode_smc_value("flt ", &flt(42.5)), Some(42.5));
        assert_eq!(decode_smc_value("sp78", &[0x2a, 0x80]), Some(42.5));
        assert_eq!(decode_smc_value("fpe2", &[0x1f, 0x40]), Some(2000.0));
        assert_eq!(decode_smc_value("ui16", &[0x01, 0x00]), Some(256.0));
        assert_eq!(decode_smc_value("si8 ", &[0xff]), Some(-1.0));
        assert_eq!(decode_smc_value("ioft", &[0; 8]), None, "unknown types are not guessed at");
        assert_eq!(decode_smc_value("flt ", &[0; 2]), None, "too short");
    }

    #[test]
    fn keys_in_range_finds_one_prefix_and_stops_at_a_refusal() {
        let keys = ["#KEY", "F0Ac", "TC0P", "Te05", "Tg0f", "Tp01", "Tp09", "Tz00"];
        let codes: Vec<u32> = keys.iter().map(|k| four_cc(k)).collect();
        let mut at = |i: u32| codes.get(i as usize).copied();
        assert_eq!(keys_in_range("Tp", codes.len() as u32, &mut at), vec!["Tp01", "Tp09"]);
        assert_eq!(keys_in_range("T", codes.len() as u32, &mut at).len(), 6);
        assert!(keys_in_range("Q", codes.len() as u32, &mut at).is_empty());
        // The search asks indices 4, 6 and 5; the read forward then gets index 5 and is refused at 6.
        let mut calls = 0;
        let mut refuses = |i: u32| {
            calls += 1;
            (calls < 5).then(|| codes[i as usize])
        };
        assert_eq!(keys_in_range("Tp", codes.len() as u32, &mut refuses), vec!["Tp01"]);
        let mut refuses_at_once = |_: u32| None;
        assert!(keys_in_range("Tp", codes.len() as u32, &mut refuses_at_once).is_empty());
    }

    fn apple_table() -> Table {
        Table::new(vec![
            ("FNum", "ui8 ", vec![2]),
            ("F0Ac", "flt ", flt(1200.4)),
            ("F0Mn", "flt ", flt(1000.0)),
            ("F0Mx", "flt ", flt(5000.0)),
            ("F1Ac", "flt ", flt(0.0)),
            ("F1Mn", "flt ", flt(6000.0)),
            ("F1Mx", "flt ", flt(5000.0)),
            ("TC0P", "flt ", flt(99.0)),
            ("Tp01", "flt ", flt(40.0)),
            ("Tp05", "flt ", flt(50.0)),
            ("Tp09", "flt ", flt(0.0)),
            ("Te05", "flt ", flt(45.0)),
            ("TpXL", "ioft", vec![0; 8]),
            ("Tg0f", "flt ", flt(38.0)),
            ("TG0P", "ioft", vec![0; 8]),
        ])
    }

    #[test]
    fn apple_silicon_plan_reads_core_and_gpu_sensors_and_fans() {
        let mut t = apple_table();
        let plan = plan_smc(&mut t, true);
        let cpu: Vec<&str> = plan.cpu.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(cpu, vec!["Te05", "Tp01", "Tp05", "Tp09"], "TC.. is not the CPU on Apple Silicon; ioft is skipped");
        assert_eq!(plan.gpu.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), vec!["Tg0f"]);
        assert_eq!(plan.fans.len(), 2);

        let mut sampler = SmcSampler::new(plan);
        let r = sampler.read(&mut t, &mut || 0.0);
        assert_eq!(r.cpu_c, Some(45.0), "a powered-down core reading 0 is left out of the mean");
        assert_eq!(r.gpu_c, Some(38.0));
        assert_eq!(r.fans, vec![(0, 1200.0, Some(1000.0), Some(5000.0)), (1, 0.0, None, None)], "a floor above the ceiling is dropped");
        let json = to_fan_metrics(&r.fans);
        assert_eq!(json[0], json!({"id": "smc/fan0", "label": "Fan 1", "rpm": 1200, "minRpm": 1000, "maxRpm": 5000}));
        assert_eq!(json[1], json!({"id": "smc/fan1", "label": "Fan 2", "rpm": 0}));
    }

    #[test]
    fn intel_plan_takes_the_first_tier_with_a_sensor() {
        let mut t = Table::new(vec![
            ("TC0P", "sp78", vec![50, 0]),
            ("TC0D", "sp78", vec![60, 0]),
            ("TG0P", "sp78", vec![40, 0]),
            ("Tp0P", "sp78", vec![30, 0]),
        ]);
        let plan = plan_smc(&mut t, false);
        assert_eq!(plan.cpu.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), vec!["TC0D"], "die before proximity");
        assert_eq!(plan.gpu.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), vec!["TG0P"]);
        assert!(plan.fans.is_empty(), "no FNum, no fans");
    }

    #[test]
    fn sampler_refreshes_slow_sensors_within_the_budget_and_rereads_all_after_a_gap() {
        let mut t = apple_table();
        let mut sampler = SmcSampler::new(plan_smc(&mut t, true));
        sampler.read(&mut t, &mut || 0.0);
        t.set("Tp01", flt(60.0));
        t.reads = 0;
        // Each clock call advances 5 ms, so the budget is spent after the one slow read every tick gets.
        let mut now = 1000.0;
        let mut clock = || {
            now += 5.0;
            now
        };
        let r = sampler.read(&mut t, &mut clock);
        assert_eq!(t.reads, 2 + 1, "both fans' speeds every tick, then one slow sensor");
        assert_eq!(r.cpu_c, Some(45.0), "Te05 was refreshed; Tp01 still holds its 40 until its turn");
        let r = sampler.read(&mut t, &mut || 20_000.0);
        assert_eq!(r.cpu_c, Some(51.7), "after a gap every sensor is read again");
    }

    #[test]
    fn dvfs_tables_read_hz_or_khz_and_skip_garbage() {
        let pairs = |fs: &[u32]| fs.iter().flat_map(|f| f.to_le_bytes().into_iter().chain(800u32.to_le_bytes())).collect::<Vec<u8>>();
        assert_eq!(parse_dvfs_table(Some(&pairs(&[600_000_000, 3_228_000_000]))), vec![600.0, 3228.0]);
        assert_eq!(parse_dvfs_table(Some(&pairs(&[4_512_000, 1_000_000]))), vec![4512.0, 1000.0]);
        assert!(parse_dvfs_table(Some(&pairs(&[3, 7]))).is_empty());
        assert!(parse_dvfs_table(Some(&[1, 2, 3])).is_empty());

        use base64::Engine as _;
        let b64 = |fs: &[u32]| base64::engine::general_purpose::STANDARD.encode(pairs(fs));
        let xml = format!(
            "<plist><array><dict><key>voltage-states1-sram</key><data>{}</data><key>voltage-states5-sram</key><data>{}</data><key>voltage-states9</key><data>{}</data></dict></array></plist>",
            b64(&[600_000_000, 2_064_000_000]),
            b64(&[600_000_000, 3_228_000_000]),
            b64(&[0, 389_000_000, 1_296_000_000]),
        );
        let t = parse_pmgr_dvfs(crate::darwin_plist::parse_plist_xml(&xml).as_ref()).unwrap();
        assert_eq!(t.gpu_mhz, vec![0.0, 389.0, 1296.0]);
        assert_eq!(combine(None, None, None, Some(&t)).gpu_max_mhz, Some(1296.0));
        assert_eq!(parse_pmgr_dvfs(crate::darwin_plist::parse_plist_xml("<plist><array/></plist>").as_ref()), None);
    }

    fn st(states: &[(&str, f64)]) -> Option<Vec<(String, f64)>> {
        Some(states.iter().map(|(n, r)| (n.to_string(), *r)).collect())
    }

    #[test]
    fn io_report_power_and_residency_weighted_clocks() {
        let tables = DvfsTables { ecpu_mhz: vec![600.0, 2064.0], pcpu_mhz: vec![600.0, 3228.0], gpu_mhz: vec![0.0, 389.0, 1296.0] };
        let ch = |group: &str, subgroup: &str, name: &str, unit: &str, value: Option<f64>, states| IoReportChannel {
            group: group.into(),
            subgroup: subgroup.into(),
            name: name.into(),
            unit: unit.into(),
            value,
            states,
        };
        let channels = vec![
            ch(ENERGY_GROUP, "", "CPU Energy", "mJ", Some(5000.0), None),
            ch(ENERGY_GROUP, "", "GPU Energy", "nJ", Some(2e9), None),
            ch(CPU_STATS_GROUP, CPU_CORE_STATES, "ECPU000", "", None, st(&[("IDLE", 100.0), ("V0P5", 1.0), ("V1P4", 1.0)])),
            ch(CPU_STATS_GROUP, CPU_CORE_STATES, "PCPU000", "", None, st(&[("IDLE", 100.0), ("DOWN", 3.0), ("V0P5", 0.0), ("V1P4", 2.0)])),
            ch(GPU_STATS_GROUP, GPU_STATES, "GPUPH", "", None, st(&[("OFF", 9.0), ("P1", 1.0), ("P2", 3.0)])),
        ];
        let f = summarize_io_report(&channels, 2.0, Some(&tables));
        assert_eq!(f.cpu_power_w, Some(2.5));
        assert_eq!(f.gpu_power_w, Some(1.0));
        // ECPU: (600 + 2064) over 2; PCPU: DOWN is idle, then 3228 × 2. All over 4.
        assert_eq!(f.cpu_mhz, Some(((600.0 + 2064.0 + 3228.0 * 2.0) / 4.0_f64).round()));
        assert_eq!(f.gpu_mhz, Some(((389.0 + 1296.0 * 3.0) / 4.0_f64).round()));

        assert_eq!(summarize_io_report(&channels, 2.0, None).cpu_mhz, None, "no tables, no clock");
        let unknown = vec![ch(CPU_STATS_GROUP, CPU_CORE_STATES, "MCPU0", "", None, st(&[("V0", 1.0)]))];
        assert_eq!(summarize_io_report(&unknown, 1.0, Some(&tables)).cpu_mhz, None, "an unmapped core voids the mean");
        let too_many = vec![ch(GPU_STATS_GROUP, GPU_STATES, "GPUPH", "", None, st(&[("OFF", 1.0), ("P1", 1.0), ("P2", 1.0), ("P3", 1.0)]))];
        assert_eq!(summarize_io_report(&too_many, 1.0, Some(&tables)).gpu_mhz, None, "a state with no clock voids it");
        let bad_unit = vec![ch(ENERGY_GROUP, "", "CPU Energy", "kWh", Some(1.0), None)];
        assert_eq!(summarize_io_report(&bad_unit, 1.0, None).cpu_power_w, None);
        assert!(is_wanted_channel(ENERGY_GROUP, "", "DIE_0_CPU Energy"));
        assert!(!is_wanted_channel(GPU_STATS_GROUP, GPU_STATES, "GPU_SRAM"));
    }

    #[test]
    fn drive_temperature_is_the_hottest_plausible_nand_channel() {
        assert!(is_nand_sensor("NAND CH0 temp"));
        assert!(is_nand_sensor("NAND CH12 temp"));
        assert!(!is_nand_sensor("NAND CH temp"));
        assert!(!is_nand_sensor("PMU tdie1"));
        assert_eq!(drive_temperature(&[Some(33.04), None, Some(34.06), Some(200.0)]), Some(34.1));
        assert_eq!(drive_temperature(&[Some(0.0), None]), None);
    }

    /// The real controller, IOReport and HID sensors of the Mac the tests run on (no permission needed to read).
    #[cfg(target_os = "macos")]
    #[test]
    fn reads_this_macs_sensors() {
        let first = native::read();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let second = native::read();
        eprintln!("sensors: {second:?}");
        if super::super::native::sysctl_i64(c"hw.optional.arm64") == Some(1.0) {
            assert!(second.cpu_c.is_some_and(|c| (1.0..=130.0).contains(&c)), "{second:?}");
            assert!(second.gpu_max_mhz.is_some(), "{second:?}");
            assert!(second.cpu_power_w.is_some() && second.cpu_mhz.is_some(), "IOReport diffs the second read: {second:?}");
        }
        assert_eq!(first.fans.len(), second.fans.len(), "the fans are planned once");
    }
}
