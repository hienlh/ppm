//! Running emulator discovery and PPM ownership persistence
//! (`emulator-discovery.ts`, `device-registry.ts`).
use super::sdk::{list_avds, parse_ini, parse_positive_pid_str, pid_is_alive, AvdSummary};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
};

const MAX_DISCOVERY_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone)]
pub struct RunningEmulator {
    pub file: PathBuf,
    pub pid: u32,
    pub avd_name: String,
    pub avd_dir: Option<String>,
    pub emulator_version: Option<String>,
    pub grpc_port: u16,
    pub grpc_token: Option<String>,
    pub grpc_jwks: Option<String>,
    pub adb_port: Option<u16>,
    pub adb_serial: Option<String>,
    pub cmdline: Option<String>,
}

pub fn discovery_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(rt) = env::var("XDG_RUNTIME_DIR") {
        if !rt.is_empty() {
            dirs.push(PathBuf::from(rt).join("avd").join("running"));
        }
    }
    if let Ok(home) = env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".android").join("avd").join("running"));
    }
    let tmp = env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
    let user = env::var("USER").unwrap_or_default();
    dirs.push(
        PathBuf::from(tmp)
            .join(format!("android-{user}"))
            .join("avd")
            .join("running"),
    );
    dirs
}

pub fn verify_process_identity(pid: i32, avd_name: Option<&str>) -> bool {
    let Some(avd) = avd_name.filter(|s| !s.is_empty()) else {
        return false;
    };
    let Ok(bytes) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let argv: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    argv.iter().any(|a| a == avd) || argv.iter().any(|a| a.contains("qemu-system"))
}

fn parse_port(v: Option<&String>) -> Option<u16> {
    let n = v?.trim().parse::<u16>().ok()?;
    (n > 0).then_some(n)
}

pub fn find_running_emulators() -> Vec<RunningEmulator> {
    let mut found = Vec::new();
    let mut seen_pids = HashSet::new();

    for dir in discovery_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(name) = fname.to_str() else {
                continue;
            };
            let Some(digits) = name.strip_prefix("pid_").and_then(|s| s.strip_suffix(".ini")) else {
                continue;
            };
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Some(pid_typed) = parse_positive_pid_str(digits) else {
                continue;
            };
            let pid_i32 = pid_typed.as_raw_nonzero().get();
            let pid_u32 = pid_i32 as u32;
            if seen_pids.contains(&pid_u32) {
                continue;
            }
            let file = dir.join(name);
            let Ok(meta) = fs::metadata(&file) else {
                continue;
            };
            if meta.len() > MAX_DISCOVERY_BYTES {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&file) else {
                continue;
            };
            let fields = parse_ini(&raw);
            let Some(grpc_port) = parse_port(fields.get("grpc.port")) else {
                continue;
            };
            if !pid_is_alive(pid_typed) {
                continue;
            }
            let avd_ref = fields
                .get("avd.id")
                .or_else(|| fields.get("avd.name"))
                .map(String::as_str);
            if !verify_process_identity(pid_i32, avd_ref) {
                continue;
            }
            seen_pids.insert(pid_u32);
            let adb_port = parse_port(fields.get("port.adb"));
            let serial_port = parse_port(fields.get("port.serial"));
            found.push(RunningEmulator {
                file,
                pid: pid_u32,
                avd_name: avd_ref.unwrap_or("(unknown)").to_string(),
                avd_dir: fields.get("avd.dir").cloned(),
                emulator_version: fields.get("emulator.version").cloned(),
                grpc_port,
                grpc_token: fields.get("grpc.token").cloned(),
                grpc_jwks: fields.get("grpc.jwks").cloned(),
                adb_port,
                adb_serial: serial_port.map(|p| format!("emulator-{p}")),
                cmdline: fields.get("cmdline").cloned(),
            });
        }
    }
    found
}

pub fn find_running_emulator_by_avd(avd_name: &str) -> Option<RunningEmulator> {
    find_running_emulators()
        .into_iter()
        .find(|e| e.avd_name == avd_name)
}

pub fn find_running_by_device_id(device_id: &str) -> Option<RunningEmulator> {
    find_running_emulators()
        .into_iter()
        .find(|e| format!("{}:{}", e.pid, e.grpc_port) == device_id)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnershipRecord {
    avd_name: String,
    pid: u32,
    start_identity: Option<String>,
    generation: u64,
    started_at: i64,
}

fn ownership_file(home: &Path) -> PathBuf {
    home.join("android-ownership.json")
}

pub fn process_start_identity(pid: u32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.rsplit_once(')')?.1.trim_start();
    let fields: Vec<&str> = after.split(' ').collect();
    // Fields after ') ' start at field 3; starttime is field 22 => index 19.
    fields.get(19).map(|s| (*s).to_string())
}

fn read_ownership(home: &Path) -> Vec<OwnershipRecord> {
    let Ok(raw) = fs::read_to_string(ownership_file(home)) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn write_ownership(home: &Path, records: &[OwnershipRecord]) {
    let _ = fs::create_dir_all(home);
    let target = ownership_file(home);
    let tmp = home.join(format!("android-ownership.{}.tmp", uuid::Uuid::new_v4()));
    if let Ok(json) = serde_json::to_string_pretty(records) {
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &target);
        } else {
            let _ = fs::remove_file(&tmp);
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn claim_ownership(home: &Path, avd_name: &str, pid: u32) -> u64 {
    let existing = read_ownership(home);
    let prev_gen = existing
        .iter()
        .find(|r| r.avd_name == avd_name)
        .map(|r| r.generation)
        .unwrap_or(0);
    let generation = prev_gen + 1;
    let mut records: Vec<OwnershipRecord> = existing
        .into_iter()
        .filter(|r| r.avd_name != avd_name)
        .collect();
    records.push(OwnershipRecord {
        avd_name: avd_name.to_string(),
        pid,
        start_identity: process_start_identity(pid),
        generation,
        started_at: now_ms(),
    });
    write_ownership(home, &records);
    generation
}

pub fn release_ownership(home: &Path, avd_name: &str) {
    let records: Vec<OwnershipRecord> = read_ownership(home)
        .into_iter()
        .filter(|r| r.avd_name != avd_name)
        .collect();
    write_ownership(home, &records);
}

fn ownership_matches(rec: Option<&OwnershipRecord>, emu: &RunningEmulator) -> bool {
    let Some(r) = rec else {
        return false;
    };
    if r.pid != emu.pid {
        return false;
    }
    let live = process_start_identity(emu.pid);
    if let (Some(a), Some(b)) = (&r.start_identity, &live) {
        return a == b;
    }
    r.avd_name == emu.avd_name
}

#[derive(Debug, Clone)]
pub struct RuntimeDevice {
    pub device_id: String,
    pub generation: u64,
    pub pid: u32,
    pub grpc_port: u16,
    pub adb_serial: Option<String>,
    pub owned_by_ppm: bool,
}

#[derive(Debug, Clone)]
pub struct DeviceEntry {
    pub avd_id: String,
    pub name: String,
    pub api_level: Option<i64>,
    pub abi: Option<String>,
    pub device_profile: Option<String>,
    pub display_width: Option<i64>,
    pub display_height: Option<i64>,
    pub hardware_keyboard: bool,
    pub locked_by_another_process: bool,
    pub state: &'static str,
    pub runtime: Option<RuntimeDevice>,
}

impl DeviceEntry {
    pub fn to_public_json(&self) -> serde_json::Value {
        serde_json::json!({
            "avdId": self.avd_id,
            "name": self.name,
            "apiLevel": self.api_level,
            "abi": self.abi,
            "deviceProfile": self.device_profile,
            "displayWidth": self.display_width,
            "displayHeight": self.display_height,
            "hardwareKeyboard": self.hardware_keyboard,
            "lockedByAnotherProcess": self.locked_by_another_process,
            "state": self.state,
            "runtime": self.runtime.as_ref().map(|r| serde_json::json!({
                "deviceId": r.device_id,
                "generation": r.generation,
                "adbSerial": r.adb_serial,
                "ownedByPpm": r.owned_by_ppm,
            })),
        })
    }
}

fn runtime_of(e: &RunningEmulator, ownership: &[OwnershipRecord]) -> RuntimeDevice {
    let rec = ownership.iter().find(|r| r.avd_name == e.avd_name);
    let owned = ownership_matches(rec, e);
    RuntimeDevice {
        device_id: format!("{}:{}", e.pid, e.grpc_port),
        generation: if owned { rec.map(|r| r.generation).unwrap_or(0) } else { 0 },
        pid: e.pid,
        grpc_port: e.grpc_port,
        adb_serial: e.adb_serial.clone(),
        owned_by_ppm: owned,
    }
}

fn to_entry(avd: AvdSummary, emu: Option<&RunningEmulator>, ownership: &[OwnershipRecord]) -> DeviceEntry {
    DeviceEntry {
        avd_id: avd.avd_id,
        name: avd.name,
        api_level: avd.api_level,
        abi: avd.abi,
        device_profile: avd.device_profile,
        display_width: avd.display_width,
        display_height: avd.display_height,
        hardware_keyboard: avd.hardware_keyboard,
        locked_by_another_process: avd.locked_by_another_process && emu.is_none(),
        state: if emu.is_some() { "ready" } else { "stopped" },
        runtime: emu.map(|e| runtime_of(e, ownership)),
    }
}

pub fn list_devices(home: &Path, avd_home: &Path) -> Vec<DeviceEntry> {
    let avds = list_avds(avd_home);
    let running = find_running_emulators();
    let ownership = read_ownership(home);

    let mut by_name = HashMap::new();
    for e in &running {
        by_name.insert(e.avd_name.as_str(), e);
    }

    let mut entries: Vec<DeviceEntry> = avds
        .into_iter()
        .map(|avd| {
            let emu = by_name.get(avd.name.as_str()).copied();
            to_entry(avd, emu, &ownership)
        })
        .collect();

    for e in &running {
        if entries.iter().any(|x| x.name == e.avd_name) {
            continue;
        }
        entries.push(DeviceEntry {
            avd_id: format!("external:{}", e.avd_name),
            name: e.avd_name.clone(),
            api_level: None,
            abi: None,
            device_profile: None,
            display_width: None,
            display_height: None,
            hardware_keyboard: true,
            locked_by_another_process: false,
            state: "ready",
            runtime: Some(runtime_of(e, &ownership)),
        });
    }
    entries
}
