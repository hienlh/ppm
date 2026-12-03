//! Linux static hardware inventory (`GET /api/system/hardware`) and shared sysfs/udev helpers.
//!
//! Direct port of TS `src/services/system-metrics/`:
//! `linux-fs.ts`, `udev-db.ts`, `disk-inventory-linux.ts`, `partitions-linux.ts`,
//! `net-inventory-linux.ts`, `gpu-devices-linux.ts` (static), and `gpu-api-versions.ts`.
//!
//! Pure parsers and injectable `LinuxFs` live on all platforms so unit tests and Windows
//! cross-checks stay clean; live OS probes (`statvfs`, `getifaddrs`, `eglinfo`/`vulkaninfo`)
//! run read-only on Linux.

use crate::basic::appearance::js_trim;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::future::Future;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(test)]
use std::pin::Pin;
use std::sync::OnceLock;
#[cfg(target_os = "linux")]
use std::time::Duration;

pub(crate) const SYS_BLOCK: &str = "/sys/block";
pub(crate) const SYS_NET: &str = "/sys/class/net";
pub(crate) const DRM_DIR: &str = "/sys/class/drm";
pub(crate) const UDEV_DATA_DIR: &str = "/run/udev/data";
const MOUNTINFO: &str = "/proc/self/mountinfo";
const SECTOR_BYTES: f64 = 512.0;
const MAX_SLAVE_DEPTH: usize = 8;
const ARPHRD_INFINIBAND: f64 = 32.0;
pub(crate) const ARPHRD_LOOPBACK: f64 = 772.0;
const IFF_TUN: u64 = 0x1;

const IGNORED_DISK_PREFIXES: [&str; 7] = ["loop", "ram", "zram", "fd", "md", "dm", "zd"];
const GENERIC_VENDORS: [&str; 5] = ["ATA", "SATA", "NVME", "USB", "SCSI"];

// ---- injectable filesystem (`linux-fs.ts`)

pub(crate) trait LinuxFs: Sync {
    fn read(&self, path: &str) -> Option<String>;
    fn list(&self, path: &str) -> Option<Vec<String>>;
    fn readlink(&self, path: &str) -> Option<String>;
    fn realpath(&self, path: &str) -> Option<String>;
    fn exists(&self, path: &str) -> bool;
}

#[cfg(target_os = "linux")]
pub(crate) struct RealLinuxFs;

#[cfg(target_os = "linux")]
impl LinuxFs for RealLinuxFs {
    fn read(&self, path: &str) -> Option<String> {
        std::fs::read(path)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    fn list(&self, path: &str) -> Option<Vec<String>> {
        Some(
            std::fs::read_dir(path)
                .ok()?
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect(),
        )
    }

    fn readlink(&self, path: &str) -> Option<String> {
        std::fs::read_link(path)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }

    fn realpath(&self, path: &str) -> Option<String> {
        std::fs::canonicalize(path)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }
}

pub(crate) fn read_attr(fs: &dyn LinuxFs, path: &str) -> Option<String> {
    let raw = fs.read(path)?;
    let trimmed = js_trim(&raw);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub(crate) fn read_number(fs: &dyn LinuxFs, path: &str) -> Option<f64> {
    read_attr(fs, path)?
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
}

pub(crate) fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

pub(crate) fn round1(n: f64) -> f64 {
    js_round(n * 10.0) / 10.0
}

pub(crate) fn round2(n: f64) -> f64 {
    js_round(n * 100.0) / 100.0
}

pub(crate) fn json_num(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

fn basename(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, tail)| tail)
}

fn dirname(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(head, _)| head)
}

/// Natural numeric sort matching JS `a.localeCompare(b, undefined, { numeric: true })` for partition names.
pub(crate) fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let i0 = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let j0 = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let na = &a[i0..i];
            let nb = &b[j0..j];
            let sa = na.trim_start_matches('0');
            let sb = nb.trim_start_matches('0');
            let ord = sa.len().cmp(&sb.len()).then_with(|| sa.cmp(sb));
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
            continue;
        }
        let ca = ab[i].to_ascii_lowercase();
        let cb = bb[j].to_ascii_lowercase();
        let ord = ca.cmp(&cb).then_with(|| bb[j].cmp(&ab[i]));
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
        i += 1;
        j += 1;
    }
    ab.len().cmp(&bb.len())
}

// ---- udev db (`udev-db.ts`)

pub(crate) fn parse_udev_properties(text: &str) -> HashMap<String, String> {
    let mut props = HashMap::new();
    for line in text.split('\n') {
        let Some(rest) = line.strip_prefix("E:") else {
            continue;
        };
        let Some((k, v)) = rest.split_once('=') else {
            continue;
        };
        props.insert(k.to_string(), v.to_string());
    }
    props
}

pub(crate) fn read_udev_properties(device: &str, fs: &dyn LinuxFs) -> HashMap<String, String> {
    let Some(text) = fs.read(&format!("{UDEV_DATA_DIR}/{device}")) else {
        return HashMap::new();
    };
    parse_udev_properties(&text)
}

pub(crate) fn udev_value(props: &HashMap<String, String>, key: &str) -> Option<String> {
    let v = js_trim(props.get(key)?);
    (!v.is_empty()).then(|| v.to_string())
}

// ---- disks & partitions (`disk-devices-linux.ts`, `disk-inventory-linux.ts`, `partitions-linux.ts`)

pub(crate) fn is_ignored_disk(id: &str) -> bool {
    IGNORED_DISK_PREFIXES.iter().any(|p| id.starts_with(p))
}

pub(crate) fn list_disk_devices(fs: &dyn LinuxFs) -> Vec<String> {
    let Some(names) = fs.list(SYS_BLOCK) else {
        return Vec::new();
    };
    let mut out: Vec<String> = names
        .into_iter()
        .filter(|n| !is_ignored_disk(n))
        .filter(|n| read_number(fs, &format!("{SYS_BLOCK}/{n}/size")).unwrap_or(0.0) > 0.0)
        .collect();
    out.sort();
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MountEntry {
    pub device_id: String,
    pub source: String,
    pub root: String,
    pub mount_point: String,
    pub filesystem: String,
}

pub(crate) fn unescape_mount_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = String::with_capacity(path.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            match &path[i + 1..i + 4] {
                "040" => {
                    out.push(' ');
                    i += 4;
                    continue;
                }
                "011" => {
                    out.push('\t');
                    i += 4;
                    continue;
                }
                "012" => {
                    out.push('\n');
                    i += 4;
                    continue;
                }
                "134" => {
                    out.push('\\');
                    i += 4;
                    continue;
                }
                _ => {}
            }
        }
        let ch = path[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn parse_mount_info(text: &str) -> Vec<MountEntry> {
    let mut out = Vec::new();
    for line in text.split('\n') {
        let Some((head_raw, tail_raw)) = line.split_once(" - ") else {
            continue;
        };
        let head: Vec<&str> = head_raw.split(' ').collect();
        let tail: Vec<&str> = tail_raw.split(' ').collect();
        let (Some(device_id), Some(root), Some(mount_point), Some(filesystem)) = (
            head.get(2).copied().filter(|s| !s.is_empty()),
            head.get(3).copied().filter(|s| !s.is_empty()),
            head.get(4).copied().filter(|s| !s.is_empty()),
            tail.first().copied().filter(|s| !s.is_empty()),
        ) else {
            continue;
        };
        out.push(MountEntry {
            device_id: device_id.to_string(),
            source: unescape_mount_path(tail.get(1).copied().unwrap_or("")),
            root: unescape_mount_path(root),
            mount_point: unescape_mount_path(mount_point),
            filesystem: filesystem.to_string(),
        });
    }
    out
}

pub(crate) fn root_mount_source(mountinfo: &str) -> Option<String> {
    for line in mountinfo.split('\n') {
        let fields: Vec<&str> = line.split(' ').collect();
        if fields.get(4).copied() != Some("/") {
            continue;
        }
        let sep = fields.iter().skip(6).position(|f| *f == "-").map(|i| i + 6);
        let source = sep.and_then(|s| fields.get(s + 2).copied());
        if let Some(src) = source.filter(|s| s.starts_with("/dev/")) {
            return Some(src.to_string());
        }
    }
    None
}

fn whole_disk_of(name: &str, fs: &dyn LinuxFs, depth: usize) -> Option<String> {
    if name.is_empty() || depth > MAX_SLAVE_DEPTH {
        return None;
    }
    let real = fs.realpath(&format!("/sys/class/block/{name}"))?;
    if fs.exists(&format!("{real}/partition")) {
        return whole_disk_of(basename(dirname(&real)), fs, depth + 1);
    }
    for slave in fs.list(&format!("{real}/slaves")).unwrap_or_default() {
        if let Some(disk) = whole_disk_of(&slave, fs, depth + 1) {
            return Some(disk);
        }
    }
    fs.exists(&format!("{SYS_BLOCK}/{name}"))
        .then(|| name.to_string())
}

pub(crate) fn find_system_disk(fs: &dyn LinuxFs) -> Option<String> {
    let source = root_mount_source(&fs.read(MOUNTINFO).unwrap_or_default())?;
    let node = fs.realpath(&source).unwrap_or(source);
    whole_disk_of(basename(&node), fs, 0)
}

pub(crate) fn list_partitions(disk_id: &str, fs: &dyn LinuxFs) -> Vec<String> {
    let mut parts: Vec<String> = fs
        .list(&format!("{SYS_BLOCK}/{disk_id}"))
        .unwrap_or_default()
        .into_iter()
        .filter(|name| fs.exists(&format!("{SYS_BLOCK}/{disk_id}/{name}/partition")))
        .collect();
    parts.sort_by(|a, b| natural_cmp(a, b));
    parts
}

pub(crate) fn read_partitions(disk_id: &str, fs: &dyn LinuxFs, mounts: &[MountEntry]) -> Vec<Value> {
    list_partitions(disk_id, fs)
        .into_iter()
        .map(|id| {
            let base = format!("{SYS_BLOCK}/{disk_id}/{id}");
            let device_id = read_attr(fs, &format!("{base}/dev"));
            let udev_key = device_id.as_deref().map(|d| format!("b{d}")).unwrap_or_default();
            let udev = read_udev_properties(&udev_key, fs);
            let sectors = read_number(fs, &format!("{base}/size")).unwrap_or(0.0);
            let device_path = format!("/dev/{id}");
            let mine: Vec<&MountEntry> = mounts
                .iter()
                .filter(|m| {
                    device_id.as_deref().is_some_and(|d| m.device_id == d)
                        || m.source == device_path
                })
                .collect();
            let filesystem = udev_value(&udev, "ID_FS_TYPE")
                .or_else(|| mine.first().map(|m| m.filesystem.clone()));
            let mut o = Map::new();
            o.insert("id".into(), json!(id));
            o.insert("devicePath".into(), json!(device_path));
            o.insert("sizeBytes".into(), json_num(sectors * SECTOR_BYTES));
            if let Some(fs_type) = filesystem {
                o.insert("filesystem".into(), json!(fs_type));
            }
            let mount_vals: Vec<Value> = mine
                .into_iter()
                .map(|m| json!({"mountPoint": m.mount_point, "filesystem": m.filesystem}))
                .collect();
            o.insert("mounts".into(), Value::Array(mount_vals));
            Value::Object(o)
        })
        .collect()
}

fn disk_model(id: &str, fs: &dyn LinuxFs, udev: &HashMap<String, String>) -> Option<String> {
    let model = read_attr(fs, &format!("{SYS_BLOCK}/{id}/device/model"))
        .or_else(|| udev_value(udev, "ID_MODEL").map(|m| m.replace('_', " ")));
    let vendor = read_attr(fs, &format!("{SYS_BLOCK}/{id}/device/vendor"));
    match (vendor, model) {
        (Some(v), m) if GENERIC_VENDORS.contains(&v.to_ascii_uppercase().as_str()) => m,
        (None, m) => m,
        (Some(v), None) => Some(v),
        (Some(v), Some(m)) => {
            if m.starts_with(&v) {
                Some(m)
            } else {
                Some(format!("{v} {m}"))
            }
        }
    }
}

fn mmc_kind(id: &str, fs: &dyn LinuxFs) -> &'static str {
    let index = id.strip_prefix("mmcblk").unwrap_or("");
    let host = format!("/sys/class/mmc_host/mmc{index}");
    let prefix = format!("mmc{index}");
    for entry in fs.list(&host).unwrap_or_default() {
        if !entry.starts_with(&prefix) {
            continue;
        }
        match read_attr(fs, &format!("{host}/{entry}/type")).as_deref() {
            Some("SD") => return "sd",
            Some("MMC") => return "emmc",
            _ => {}
        }
    }
    "unknown"
}

fn disk_kind(id: &str, fs: &dyn LinuxFs, udev: &HashMap<String, String>) -> &'static str {
    if id.starts_with("nvme") {
        return "nvme";
    }
    if id.starts_with("mmcblk") {
        return mmc_kind(id, fs);
    }
    if id.starts_with("sr") {
        return "optical";
    }
    let removable = read_attr(fs, &format!("{SYS_BLOCK}/{id}/removable")).as_deref() == Some("1");
    if removable && udev_value(udev, "ID_BUS").as_deref() == Some("usb") {
        return "thumb";
    }
    match read_attr(fs, &format!("{SYS_BLOCK}/{id}/queue/rotational")).as_deref() {
        Some("0") => "ssd",
        Some("1") => "hdd",
        _ => "unknown",
    }
}

fn disk_wwn(id: &str, fs: &dyn LinuxFs, udev: &HashMap<String, String>) -> Option<String> {
    let raw = udev_value(udev, "ID_WWN")
        .or_else(|| read_attr(fs, &format!("{SYS_BLOCK}/{id}/wwid")))
        .or_else(|| read_attr(fs, &format!("{SYS_BLOCK}/{id}/device/wwid")))?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

pub(crate) fn read_disk_info(
    id: &str,
    fs: &dyn LinuxFs,
    system_disk: bool,
    mounts: &[MountEntry],
) -> Value {
    let dev_key = format!("b{}", read_attr(fs, &format!("{SYS_BLOCK}/{id}/dev")).unwrap_or_default());
    let udev = read_udev_properties(&dev_key, fs);
    let sectors = read_number(fs, &format!("{SYS_BLOCK}/{id}/size")).unwrap_or(0.0);
    let rpm = udev_value(&udev, "ID_ATA_ROTATION_RATE_RPM")
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n > 0.0);
    let mut o = Map::new();
    o.insert("id".into(), json!(id));
    if let Some(model) = disk_model(id, fs, &udev) {
        o.insert("model".into(), json!(model));
    }
    o.insert("kind".into(), json!(disk_kind(id, fs, &udev)));
    o.insert("capacityBytes".into(), json_num(sectors * SECTOR_BYTES));
    o.insert("systemDisk".into(), json!(system_disk));
    o.insert(
        "removable".into(),
        json!(read_attr(fs, &format!("{SYS_BLOCK}/{id}/removable")).as_deref() == Some("1")),
    );
    if let Some(serial) = read_attr(fs, &format!("{SYS_BLOCK}/{id}/device/serial"))
        .or_else(|| udev_value(&udev, "ID_SERIAL_SHORT"))
    {
        o.insert("serial".into(), json!(serial));
    }
    if let Some(wwn) = disk_wwn(id, fs, &udev) {
        o.insert("wwn".into(), json!(wwn));
    }
    if let Some(r) = rpm {
        o.insert("rotationRpm".into(), json_num(r));
    }
    o.insert("partitions".into(), Value::Array(read_partitions(id, fs, mounts)));
    Value::Object(o)
}

pub(crate) fn read_disk_inventory(fs: &dyn LinuxFs) -> Vec<Value> {
    let system_disk = find_system_disk(fs);
    let mounts = parse_mount_info(&fs.read(MOUNTINFO).unwrap_or_default());
    list_disk_devices(fs)
        .into_iter()
        .map(|id| read_disk_info(&id, fs, system_disk.as_deref() == Some(id.as_str()), &mounts))
        .collect()
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct StatfsStats {
    pub blocks: u64,
    pub bavail: u64,
    pub bfree: u64,
    pub bsize: u64,
}

pub(crate) fn usage_from_statfs(s: StatfsStats) -> (f64, f64) {
    let used = s.blocks.saturating_sub(s.bfree) as f64 * s.bsize as f64;
    let total = used + s.bavail as f64 * s.bsize as f64;
    (used, total)
}

#[cfg(target_os = "linux")]
async fn real_statfs(path: String) -> Option<StatfsStats> {
    tokio::task::spawn_blocking(move || {
        let s = rustix::fs::statvfs(&path).ok()?;
        let bsize = if s.f_frsize > 0 { s.f_frsize } else { s.f_bsize };
        Some(StatfsStats {
            blocks: s.f_blocks,
            bavail: s.f_bavail,
            bfree: s.f_bfree,
            bsize,
        })
    })
    .await
    .ok()
    .flatten()
}

pub(crate) async fn attach_partition_usage<F, Fut>(disks: &mut [Value], statfs: F)
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Option<StatfsStats>>,
{
    let mut coords: Vec<(usize, usize, usize, String)> = Vec::new();
    for (di, disk) in disks.iter().enumerate() {
        if let Some(parts) = disk.get("partitions").and_then(Value::as_array) {
            for (pi, part) in parts.iter().enumerate() {
                if let Some(mounts) = part.get("mounts").and_then(Value::as_array) {
                    for (mi, mount) in mounts.iter().enumerate() {
                        if let Some(mp) = mount.get("mountPoint").and_then(Value::as_str) {
                            coords.push((di, pi, mi, mp.to_string()));
                        }
                    }
                }
            }
        }
    }
    let results = futures_util::future::join_all(
        coords.iter().map(|(_, _, _, mp)| statfs(mp.clone())),
    )
    .await;
    for ((di, pi, mi, _), stats) in coords.into_iter().zip(results) {
        if let Some(s) = stats {
            let (used, total) = usage_from_statfs(s);
            if let Some(mount) = disks
                .get_mut(di)
                .and_then(|d| d.get_mut("partitions"))
                .and_then(Value::as_array_mut)
                .and_then(|ps| ps.get_mut(pi))
                .and_then(|p| p.get_mut("mounts"))
                .and_then(Value::as_array_mut)
                .and_then(|ms| ms.get_mut(mi))
                .and_then(Value::as_object_mut)
            {
                mount.insert("usedBytes".into(), json_num(used));
                mount.insert("totalBytes".into(), json_num(total));
            }
        }
    }
}

// ---- NIC inventory (`net-devices-linux.ts`, `net-inventory-linux.ts`)

pub(crate) fn list_net_interfaces(fs: &dyn LinuxFs) -> Vec<String> {
    let Some(names) = fs.list(SYS_NET) else {
        return Vec::new();
    };
    let mut out: Vec<String> = names
        .into_iter()
        .filter(|n| read_number(fs, &format!("{SYS_NET}/{n}/type")) != Some(ARPHRD_LOOPBACK))
        .collect();
    out.sort();
    out
}

pub(crate) fn kind_from_name(id: &str) -> &'static str {
    if id.starts_with("bn") {
        "bluetooth"
    } else if id.starts_with("br") || id.starts_with("virbr") {
        "bridge"
    } else if id.starts_with("docker") {
        "docker"
    } else if id.starts_with("eth") || id.starts_with("en") {
        "wired"
    } else if id.starts_with("ib") {
        "infiniband"
    } else if id.starts_with("mp") {
        "multipass"
    } else if id.starts_with("veth") {
        "virtual"
    } else if id.starts_with("vpn") || id.starts_with("wg") {
        "vpn"
    } else if id.starts_with("wl") || id.starts_with("ww") {
        "wireless"
    } else {
        "other"
    }
}

fn read_uevent(fs: &dyn LinuxFs, id: &str) -> HashMap<String, String> {
    let mut props = HashMap::new();
    for line in fs
        .read(&format!("{SYS_NET}/{id}/uevent"))
        .unwrap_or_default()
        .split('\n')
    {
        if let Some((k, v)) = line.split_once('=') {
            if !k.is_empty() {
                props.insert(k.to_string(), js_trim(v).to_string());
            }
        }
    }
    props
}

pub(crate) fn nic_kind(id: &str, fs: &dyn LinuxFs) -> &'static str {
    let uev = read_uevent(fs, id);
    let devtype = uev.get("DEVTYPE").map(String::as_str);
    if devtype == Some("wireguard") {
        return "vpn";
    }
    if devtype == Some("wlan") || fs.exists(&format!("{SYS_NET}/{id}/wireless")) {
        return "wireless";
    }
    if read_number(fs, &format!("{SYS_NET}/{id}/type")) == Some(ARPHRD_INFINIBAND) {
        return "infiniband";
    }
    if devtype == Some("bridge") {
        return if id.starts_with("docker") {
            "docker"
        } else {
            "bridge"
        };
    }
    if let Some(raw_flags) = read_attr(fs, &format!("{SYS_NET}/{id}/tun_flags")) {
        let hex = raw_flags
            .strip_prefix("0x")
            .or_else(|| raw_flags.strip_prefix("0X"))
            .unwrap_or(&raw_flags);
        if u64::from_str_radix(hex, 16).is_ok_and(|f| (f & IFF_TUN) != 0) {
            return "vpn";
        }
    }
    kind_from_name(id)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NicAddresses {
    pub ipv4: Vec<String>,
    pub ipv6: Vec<String>,
}

pub(crate) fn read_nic_info(id: &str, fs: &dyn LinuxFs, addr: Option<&NicAddresses>) -> Value {
    let udev_key = format!(
        "n{}",
        read_attr(fs, &format!("{SYS_NET}/{id}/ifindex")).unwrap_or_default()
    );
    let udev = read_udev_properties(&udev_key, fs);
    let driver = udev_value(&udev, "ID_NET_DRIVER").or_else(|| {
        fs.readlink(&format!("{SYS_NET}/{id}/device/driver"))
            .map(|p| basename(&p).to_string())
            .filter(|s| !s.is_empty())
    });
    let mut o = Map::new();
    o.insert("id".into(), json!(id));
    o.insert("kind".into(), json!(nic_kind(id, fs)));
    if let Some(name) = udev_value(&udev, "ID_MODEL_FROM_DATABASE") {
        o.insert("deviceName".into(), json!(name));
    }
    if let Some(d) = driver {
        o.insert("driver".into(), json!(d));
    }
    if let Some(mac) = read_attr(fs, &format!("{SYS_NET}/{id}/address")) {
        o.insert("mac".into(), json!(mac));
    }
    o.insert(
        "ipv4".into(),
        json!(addr.map_or(&[][..], |a| a.ipv4.as_slice())),
    );
    o.insert(
        "ipv6".into(),
        json!(addr.map_or(&[][..], |a| a.ipv6.as_slice())),
    );
    Value::Object(o)
}

pub(crate) fn read_nic_inventory(
    fs: &dyn LinuxFs,
    addresses: &HashMap<String, NicAddresses>,
) -> Vec<Value> {
    list_net_interfaces(fs)
        .into_iter()
        .map(|id| read_nic_info(&id, fs, addresses.get(&id)))
        .collect()
}

/// Active IPv4/IPv6 addresses per interface via POSIX `getifaddrs` (matching `os.networkInterfaces()`).
#[cfg(target_os = "linux")]
pub(crate) fn read_linux_addresses() -> HashMap<String, NicAddresses> {
    use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
    use std::net::{Ipv4Addr, Ipv6Addr};

    const AF_INET: u16 = 2;
    const AF_INET6: u16 = 10;
    const IFF_UP: c_uint = 0x1;
    const IFF_RUNNING: c_uint = 0x40;

    #[repr(C)]
    struct SockAddr {
        sa_family: u16,
        sa_data: [u8; 14],
    }

    #[repr(C)]
    struct SockAddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: [u8; 4],
        sin_zero: [u8; 8],
    }

    #[repr(C)]
    struct SockAddrIn6 {
        sin6_family: u16,
        sin6_port: u16,
        sin6_flowinfo: u32,
        sin6_addr: [u8; 16],
        sin6_scope_id: u32,
    }

    #[repr(C)]
    struct IfAddrs {
        ifa_next: *mut IfAddrs,
        ifa_name: *mut c_char,
        ifa_flags: c_uint,
        ifa_addr: *mut SockAddr,
        ifa_netmask: *mut SockAddr,
        ifa_ifu: *mut SockAddr,
        ifa_data: *mut c_void,
    }

    extern "C" {
        fn getifaddrs(ifap: *mut *mut IfAddrs) -> c_int;
        fn freeifaddrs(ifa: *mut IfAddrs);
    }

    let mut head: *mut IfAddrs = std::ptr::null_mut();
    if unsafe { getifaddrs(&mut head) } != 0 || head.is_null() {
        return HashMap::new();
    }
    let mut map: HashMap<String, NicAddresses> = HashMap::new();
    let mut cur = head;
    while !cur.is_null() {
        let ent = unsafe { &*cur };
        cur = ent.ifa_next;
        if ent.ifa_name.is_null() || ent.ifa_addr.is_null() {
            continue;
        }
        if (ent.ifa_flags & IFF_UP) == 0 || (ent.ifa_flags & IFF_RUNNING) == 0 {
            continue;
        }
        let Ok(name) = unsafe { CStr::from_ptr(ent.ifa_name) }.to_str() else {
            continue;
        };
        let family = unsafe { (*ent.ifa_addr).sa_family };
        match family {
            AF_INET => {
                let sin = unsafe { &*(ent.ifa_addr as *const SockAddrIn) };
                let ip = Ipv4Addr::from(sin.sin_addr).to_string();
                map.entry(name.to_string()).or_default().ipv4.push(ip);
            }
            AF_INET6 => {
                let sin6 = unsafe { &*(ent.ifa_addr as *const SockAddrIn6) };
                let ip = Ipv6Addr::from(sin6.sin6_addr).to_string();
                map.entry(name.to_string()).or_default().ipv6.push(ip);
            }
            _ => {}
        }
    }
    unsafe { freeifaddrs(head) };
    map
}

// ---- GPU static inventory & OpenGL/Vulkan API versions (`gpu-devices-linux.ts`, `gpu-api-versions.ts`)

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GpuCard {
    pub card: String,
    pub pdev: String,
    pub driver: String,
    pub vendor: Option<&'static str>,
}

fn vendor_name(vendor_id: &str) -> Option<&'static str> {
    match vendor_id {
        "0x8086" => Some("Intel"),
        "0x1002" | "0x1022" => Some("AMD"),
        "0x10de" => Some("NVIDIA"),
        _ => None,
    }
}

pub(crate) fn list_gpu_cards(fs: &dyn LinuxFs) -> Vec<GpuCard> {
    static CARD_RE: OnceLock<Regex> = OnceLock::new();
    static PDEV_RE: OnceLock<Regex> = OnceLock::new();
    let card_re = CARD_RE.get_or_init(|| Regex::new(r"^card\d+$").expect("card regex"));
    let pdev_re = PDEV_RE.get_or_init(|| Regex::new(r"^(?i)[0-9a-f]{4}:").expect("pdev regex"));

    let mut entries = fs.list(DRM_DIR).unwrap_or_default();
    entries.sort();
    let mut cards = Vec::new();
    for entry in entries {
        if !card_re.is_match(&entry) {
            continue;
        }
        let Some(real) = fs.realpath(&format!("{DRM_DIR}/{entry}/device")) else {
            continue;
        };
        let pdev = basename(&real);
        if !pdev_re.is_match(pdev) {
            continue;
        }
        let driver = fs
            .readlink(&format!("{DRM_DIR}/{entry}/device/driver"))
            .map(|p| basename(&p).to_string())
            .unwrap_or_default();
        let vendor = read_attr(fs, &format!("{DRM_DIR}/{entry}/device/vendor"))
            .as_deref()
            .and_then(vendor_name);
        cards.push(GpuCard {
            card: entry,
            pdev: pdev.to_string(),
            driver,
            vendor,
        });
    }
    cards
}

pub(crate) fn gpu_name(card: &GpuCard, fs: &dyn LinuxFs) -> String {
    let props = read_udev_properties(&format!("+pci:{}", card.pdev), fs);
    if let Some(name) = udev_value(&props, "ID_MODEL_FROM_DATABASE") {
        return name;
    }
    let mut parts = Vec::new();
    if let Some(v) = card.vendor {
        parts.push(v);
    }
    if !card.driver.is_empty() {
        parts.push(card.driver.as_str());
    }
    if parts.is_empty() {
        card.pdev.clone()
    } else {
        parts.join(" ")
    }
}

pub(crate) fn pcie_gen(speed: Option<&str>) -> Option<u64> {
    static SPEED_RE: OnceLock<Regex> = OnceLock::new();
    let re = SPEED_RE.get_or_init(|| Regex::new(r"(?i)^([\d.]+)\s*GT/s").expect("pcie regex"));
    let cap = re.captures(js_trim(speed?))?;
    match cap.get(1)?.as_str() {
        "2.5" => Some(1),
        "5.0" => Some(2),
        "8.0" => Some(3),
        "16.0" => Some(4),
        "32.0" => Some(5),
        "64.0" => Some(6),
        _ => None,
    }
}

fn positive_u64(n: Option<f64>) -> Option<u64> {
    let v = n?;
    (v > 0.0 && v.is_finite()).then_some(v as u64)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GpuApiVersions {
    pub opengl: Option<String>,
    pub vulkan: Option<String>,
    pub mesa: Option<String>,
}

fn is_js_ws_char(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{000b}'
            | '\u{000c}'
            | '\r'
            | ' '
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_mesa_ver_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-')
}

/// Zero-allocation streaming UTF-8 decoder that yields decoded `char`s across arbitrary
/// chunk splits (including 1-byte chunks), emitting U+FFFD on invalid sequences to match
/// `TextDecoder` / `String::from_utf8_lossy`.
#[derive(Default)]
struct Utf8StreamDecoder {
    pending: [u8; 4],
    len: usize,
}

impl Utf8StreamDecoder {
    fn feed(&mut self, mut input: &[u8], mut on_char: impl FnMut(char)) {
        while !input.is_empty() {
            if self.len == 0 {
                match std::str::from_utf8(input) {
                    Ok(s) => {
                        for c in s.chars() {
                            on_char(c);
                        }
                        return;
                    }
                    Err(e) => {
                        let valid = e.valid_up_to();
                        if valid > 0 {
                            for c in std::str::from_utf8(&input[..valid]).unwrap().chars() {
                                on_char(c);
                            }
                            input = &input[valid..];
                        }
                        if let Some(err_len) = e.error_len() {
                            on_char('\u{FFFD}');
                            input = &input[err_len..];
                        } else {
                            let rem = input.len();
                            self.pending[..rem].copy_from_slice(input);
                            self.len = rem;
                            return;
                        }
                    }
                }
            } else {
                let take = (4 - self.len).min(input.len());
                self.pending[self.len..self.len + take].copy_from_slice(&input[..take]);
                let total = self.len + take;
                match std::str::from_utf8(&self.pending[..total]) {
                    Ok(s) => {
                        if let Some(c) = s.chars().next() {
                            let used = c.len_utf8();
                            on_char(c);
                            let consumed = used - self.len;
                            self.len = 0;
                            input = &input[consumed..];
                        }
                    }
                    Err(e) => {
                        let valid = e.valid_up_to();
                        if valid > 0 {
                            for c in std::str::from_utf8(&self.pending[..valid]).unwrap().chars() {
                                on_char(c);
                            }
                            let consumed = valid - self.len;
                            self.len = 0;
                            input = &input[consumed..];
                        } else if let Some(err_len) = e.error_len() {
                            on_char('\u{FFFD}');
                            if err_len >= self.len {
                                let consumed = err_len - self.len;
                                self.len = 0;
                                input = &input[consumed..];
                            } else {
                                let remaining = self.len - err_len;
                                self.pending.copy_within(err_len..self.len, 0);
                                self.len = remaining;
                            }
                        } else {
                            self.len = total;
                            return;
                        }
                    }
                }
            }
        }
    }

    fn finish(&mut self, mut on_char: impl FnMut(char)) {
        if self.len > 0 {
            let rem = self.len;
            self.len = 0;
            for c in String::from_utf8_lossy(&self.pending[..rem]).chars() {
                on_char(c);
            }
        }
    }
}

/// Streaming O(1)-memory matcher for `eglinfo` OpenGL & Mesa versions.
/// Never truncates long lines and handles arbitrary UTF-8 chunk boundaries and full ECMAScript `\s`
/// without emitting partial versions.
#[derive(Default)]
pub(crate) struct EglStreamFold {
    utf8: Utf8StreamDecoder,
    core: Option<String>,
    compat: Option<String>,
    es: Option<String>,
    mesa: Option<String>,
    line_state: EglLineState,
    ver_state: EglVerState,
    mesa_stage: EglMesaStage,
    prev_word: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EglVerKind {
    Core,
    Compat,
    Es,
}

#[derive(Default)]
enum EglLineState {
    #[default]
    Start,
    /// Matching the leading `"OpenGL "` prefix at line start (`^` in JS `/m`).
    Prefix(u8),
    /// Inside an `"OpenGL "` line, buffering the ASCII header before `:` (bounded to 64 bytes) to
    /// identify core/compat/es profile lines.
    Header { buf: [u8; 64], len: usize },
    /// Done with the header on this `"OpenGL "` line.
    RestOfOpenGlLine,
    /// Not an `"OpenGL "` line — wait for next JS LineTerminator.
    IgnoreLine,
}

/// Tracks `:\s*(?:OpenGL ES )?(\d+\.\d+)` independently from `line_state` so ECMAScript `\s*`
/// (including NBSP and even line terminators) matches identically to JS `/m`.
#[derive(Default)]
enum EglVerState {
    #[default]
    Idle,
    /// Skipping ECMAScript `\s*` after `:` on a core/compat/es line.
    Ws(EglVerKind),
    /// Matching `"OpenGL ES "` right after `:\s*` on an ES profile line.
    EsLiteral(u8),
    /// Reading major digits of `(\d+\.\d+)`.
    Major { kind: EglVerKind, major: String },
    /// Reading minor digits of `(\d+\.\d+)`.
    Minor {
        kind: EglVerKind,
        major: String,
        minor: String,
    },
}

#[derive(Default)]
enum EglMesaStage {
    #[default]
    Inactive,
    /// Waiting for `version:` or `version string:` anywhere on an `"OpenGL [^\n]*"` line.
    SeekVersion { matched: u8 },
    /// Saw `version`, checking for `:` or ` string:`.
    AfterVersion { matched_str: u8 },
    /// Waiting for `\bMesa ` anywhere after `version(?: string)?:` before `\n`.
    SeekMesa { matched: u8 },
    /// Reading `([\w.+-]+)` after `\bMesa `.
    ReadMesa(String),
    /// Already captured the first Mesa version.
    Done,
}

impl EglStreamFold {
    pub(crate) fn feed_bytes(&mut self, bytes: &[u8]) {
        let mut decoder = std::mem::take(&mut self.utf8);
        decoder.feed(bytes, |c| self.step_char(c));
        self.utf8 = decoder;
    }

    pub(crate) fn finish(&mut self) {
        let mut decoder = std::mem::take(&mut self.utf8);
        decoder.finish(|c| self.step_char(c));
        self.utf8 = decoder;
        self.finish_open_ver();
        self.finish_open_mesa();
        self.line_state = EglLineState::Start;
        self.ver_state = EglVerState::Idle;
        self.mesa_stage = EglMesaStage::Inactive;
        self.prev_word = false;
    }

    fn finish_open_ver(&mut self) {
        let state = std::mem::replace(&mut self.ver_state, EglVerState::Idle);
        if let EglVerState::Minor { kind, major, minor } = state {
            if !minor.is_empty() {
                self.record_ver(kind, &major, &minor);
            }
        }
    }

    fn finish_open_mesa(&mut self) {
        if let EglMesaStage::ReadMesa(ver) = &mut self.mesa_stage {
            if !ver.is_empty() {
                if self.mesa.is_none() {
                    self.mesa = Some(format!("Mesa {ver}"));
                }
                self.mesa_stage = EglMesaStage::Done;
            } else {
                self.mesa_stage = EglMesaStage::SeekMesa { matched: 0 };
            }
        }
    }

    fn record_ver(&mut self, kind: EglVerKind, major: &str, minor: &str) {
        match kind {
            EglVerKind::Core if self.core.is_none() => {
                self.core = Some(format!("{major}.{minor}"));
            }
            EglVerKind::Compat if self.compat.is_none() => {
                self.compat = Some(format!("{major}.{minor}"));
            }
            EglVerKind::Es if self.es.is_none() => {
                self.es = Some(format!("ES {major}.{minor}"));
            }
            _ => {}
        }
    }

    fn step_char(&mut self, c: char) {
        // 1. Advance active OpenGL version matcher across this char (including ECMAScript `\s*`).
        self.step_ver_char(c);

        // 2. Advance Mesa matcher (bounded by `\n`, matching `[^\n]*` in JS `parseMesaVersion`).
        if c == '\n' {
            self.finish_open_mesa();
            if !matches!(self.mesa_stage, EglMesaStage::Done) {
                self.mesa_stage = EglMesaStage::Inactive;
            }
        } else if !matches!(self.mesa_stage, EglMesaStage::Inactive | EglMesaStage::Done) {
            self.step_mesa_char(c);
        }

        // 3. Advance line-start header matcher (`^OpenGL ...:` under JS `/m`).
        if is_js_line_terminator(c) {
            self.line_state = EglLineState::Start;
            self.prev_word = false;
            return;
        }
        const PREFIX: &[u8; 7] = b"OpenGL ";
        let state = std::mem::replace(&mut self.line_state, EglLineState::IgnoreLine);
        match state {
            EglLineState::Start => {
                if c == PREFIX[0] as char {
                    self.line_state = EglLineState::Prefix(1);
                } else {
                    self.line_state = EglLineState::IgnoreLine;
                }
            }
            EglLineState::Prefix(n) => {
                if c == PREFIX[n as usize] as char {
                    if n + 1 == 7 {
                        self.line_state = EglLineState::Header {
                            buf: [0u8; 64],
                            len: 0,
                        };
                        if matches!(self.mesa_stage, EglMesaStage::Inactive) {
                            self.mesa_stage = if self.mesa.is_some() {
                                EglMesaStage::Done
                            } else {
                                EglMesaStage::SeekVersion { matched: 0 }
                            };
                        }
                    } else {
                        self.line_state = EglLineState::Prefix(n + 1);
                    }
                } else {
                    self.line_state = EglLineState::IgnoreLine;
                }
            }
            EglLineState::IgnoreLine => {
                self.line_state = EglLineState::IgnoreLine;
            }
            EglLineState::Header { mut buf, mut len } => {
                if c == ':' {
                    let header = &buf[..len];
                    let kind = match header {
                        b"core profile version" | b"core profile version string" => {
                            Some(EglVerKind::Core)
                        }
                        b"version" | b"version string" => Some(EglVerKind::Compat),
                        b"ES profile version" | b"ES profile version string" => {
                            Some(EglVerKind::Es)
                        }
                        _ => None,
                    };
                    if let Some(k) = kind {
                        self.finish_open_ver();
                        self.ver_state = EglVerState::Ws(k);
                    }
                    self.line_state = EglLineState::RestOfOpenGlLine;
                } else if c.is_ascii() && len < buf.len() {
                    buf[len] = c as u8;
                    len += 1;
                    self.line_state = EglLineState::Header { buf, len };
                } else {
                    self.line_state = EglLineState::RestOfOpenGlLine;
                }
            }
            EglLineState::RestOfOpenGlLine => {
                self.line_state = EglLineState::RestOfOpenGlLine;
            }
        }
        self.prev_word = is_ascii_word_char(c);
    }

    fn step_ver_char(&mut self, c: char) {
        const ES_LIT: &[u8; 10] = b"OpenGL ES ";
        let state = std::mem::replace(&mut self.ver_state, EglVerState::Idle);
        self.ver_state = match state {
            EglVerState::Idle => EglVerState::Idle,
            EglVerState::Ws(kind) => {
                if is_js_ws_char(c) {
                    EglVerState::Ws(kind)
                } else if kind == EglVerKind::Es {
                    if c == 'O' {
                        EglVerState::EsLiteral(1)
                    } else {
                        EglVerState::Idle
                    }
                } else if c.is_ascii_digit() {
                    let mut major = String::new();
                    major.push(c);
                    EglVerState::Major { kind, major }
                } else {
                    EglVerState::Idle
                }
            }
            EglVerState::EsLiteral(n) => {
                if c == ES_LIT[n as usize] as char {
                    if n + 1 == 10 {
                        EglVerState::Major {
                            kind: EglVerKind::Es,
                            major: String::new(),
                        }
                    } else {
                        EglVerState::EsLiteral(n + 1)
                    }
                } else {
                    EglVerState::Idle
                }
            }
            EglVerState::Major { kind, mut major } => {
                if c.is_ascii_digit() {
                    if major.len() < 32 {
                        major.push(c);
                    }
                    EglVerState::Major { kind, major }
                } else if c == '.' && !major.is_empty() {
                    EglVerState::Minor {
                        kind,
                        major,
                        minor: String::new(),
                    }
                } else {
                    EglVerState::Idle
                }
            }
            EglVerState::Minor {
                kind,
                major,
                mut minor,
            } => {
                if c.is_ascii_digit() {
                    if minor.len() < 32 {
                        minor.push(c);
                    }
                    EglVerState::Minor { kind, major, minor }
                } else {
                    if !minor.is_empty() {
                        self.record_ver(kind, &major, &minor);
                    }
                    EglVerState::Idle
                }
            }
        };
    }

    fn step_mesa_char(&mut self, c: char) {
        const VER_LIT: &[u8; 7] = b"version";
        const STR_SUFFIX: &[u8; 8] = b" string:";
        const MESA_LIT: &[u8; 5] = b"Mesa ";
        let stage = std::mem::replace(&mut self.mesa_stage, EglMesaStage::Done);
        self.mesa_stage = match stage {
            EglMesaStage::Inactive | EglMesaStage::Done => stage,
            EglMesaStage::SeekVersion { matched } => {
                if c == VER_LIT[matched as usize] as char {
                    if matched + 1 == 7 {
                        EglMesaStage::AfterVersion { matched_str: 0 }
                    } else {
                        EglMesaStage::SeekVersion {
                            matched: matched + 1,
                        }
                    }
                } else {
                    EglMesaStage::SeekVersion {
                        matched: u8::from(c == VER_LIT[0] as char),
                    }
                }
            }
            EglMesaStage::AfterVersion { matched_str } => {
                if matched_str == 0 && c == ':' {
                    EglMesaStage::SeekMesa { matched: 0 }
                } else if c == STR_SUFFIX[matched_str as usize] as char {
                    if matched_str + 1 == 8 {
                        EglMesaStage::SeekMesa { matched: 0 }
                    } else {
                        EglMesaStage::AfterVersion {
                            matched_str: matched_str + 1,
                        }
                    }
                } else {
                    EglMesaStage::SeekVersion {
                        matched: u8::from(c == VER_LIT[0] as char),
                    }
                }
            }
            EglMesaStage::SeekMesa { matched } => {
                if matched == 0 {
                    if c == MESA_LIT[0] as char && !self.prev_word {
                        EglMesaStage::SeekMesa { matched: 1 }
                    } else {
                        EglMesaStage::SeekMesa { matched: 0 }
                    }
                } else if c == MESA_LIT[matched as usize] as char {
                    if matched + 1 == 5 {
                        EglMesaStage::ReadMesa(String::new())
                    } else {
                        EglMesaStage::SeekMesa {
                            matched: matched + 1,
                        }
                    }
                } else if c == MESA_LIT[0] as char && !self.prev_word {
                    EglMesaStage::SeekMesa { matched: 1 }
                } else {
                    EglMesaStage::SeekMesa { matched: 0 }
                }
            }
            EglMesaStage::ReadMesa(mut ver) => {
                if is_mesa_ver_char(c) {
                    if ver.len() < 128 {
                        ver.push(c);
                    }
                    EglMesaStage::ReadMesa(ver)
                } else if !ver.is_empty() {
                    if self.mesa.is_none() {
                        self.mesa = Some(format!("Mesa {ver}"));
                    }
                    EglMesaStage::Done
                } else if c == MESA_LIT[0] as char && !self.prev_word {
                    EglMesaStage::SeekMesa { matched: 1 }
                } else {
                    EglMesaStage::SeekMesa { matched: 0 }
                }
            }
        };
    }

    pub(crate) fn opengl(&self) -> Option<String> {
        self.core
            .clone()
            .or_else(|| self.compat.clone())
            .or_else(|| self.es.clone())
    }

    pub(crate) fn mesa(&self) -> Option<String> {
        self.mesa.clone()
    }
}

/// Streaming O(1)-memory matcher for `(?i)apiVersion\s*[=:]\s*(?:0x[0-9a-f]+\s*\()?([0-9]+\.[0-9]+\.[0-9]+)`.
/// Scans across arbitrary line lengths, UTF-8 chunk splits, and full ECMAScript `\s` without truncating
/// or emitting partial numbers.
#[derive(Default)]
pub(crate) struct VulkanStreamFold {
    utf8: Utf8StreamDecoder,
    best: Option<((u64, u64, u64), String)>,
    state: VkState,
}

#[derive(Default)]
enum VkState {
    #[default]
    Seek0,
    Seek(u8),
    AfterKey,
    AfterSep,
    HexOrMajorZero,
    HexDigits { count: usize, last_was_a: bool },
    HexWs,
    AfterParen,
    VerMajor(String),
    VerMinor { major: String, minor: String },
    VerPatch {
        major: String,
        minor: String,
        patch: String,
    },
}

impl VulkanStreamFold {
    pub(crate) fn feed_bytes(&mut self, bytes: &[u8]) {
        let mut decoder = std::mem::take(&mut self.utf8);
        decoder.feed(bytes, |c| self.step_char(c));
        self.utf8 = decoder;
    }

    pub(crate) fn finish(&mut self) {
        let mut decoder = std::mem::take(&mut self.utf8);
        decoder.finish(|c| self.step_char(c));
        self.utf8 = decoder;
        let state = std::mem::replace(&mut self.state, VkState::Seek0);
        if let VkState::VerPatch {
            major,
            minor,
            patch,
        } = state
        {
            if !patch.is_empty() {
                self.record(&major, &minor, &patch);
            }
        }
    }

    fn record(&mut self, major: &str, minor: &str, patch: &str) {
        let tuple = (
            major.parse::<u64>().unwrap_or(0),
            minor.parse::<u64>().unwrap_or(0),
            patch.parse::<u64>().unwrap_or(0),
        );
        if self.best.as_ref().is_none_or(|(b, _)| tuple >= *b) {
            self.best = Some((tuple, format!("{major}.{minor}.{patch}")));
        }
    }

    fn seek_restart(c: char) -> VkState {
        if c == 'a' || c == 'A' {
            VkState::Seek(1)
        } else {
            VkState::Seek0
        }
    }

    fn step_char(&mut self, c: char) {
        const KEY: &[u8; 10] = b"apiversion";
        let state = std::mem::replace(&mut self.state, VkState::Seek0);
        self.state = match state {
            VkState::Seek0 => Self::seek_restart(c),
            VkState::Seek(n) => {
                if c.is_ascii() && c.to_ascii_lowercase() as u8 == KEY[n as usize] {
                    if n + 1 == 10 {
                        VkState::AfterKey
                    } else {
                        VkState::Seek(n + 1)
                    }
                } else {
                    Self::seek_restart(c)
                }
            }
            VkState::AfterKey => {
                if is_js_ws_char(c) {
                    VkState::AfterKey
                } else if c == '=' || c == ':' {
                    VkState::AfterSep
                } else {
                    Self::seek_restart(c)
                }
            }
            VkState::AfterSep => {
                if is_js_ws_char(c) {
                    VkState::AfterSep
                } else if c == '0' {
                    VkState::HexOrMajorZero
                } else if c.is_ascii_digit() {
                    VkState::VerMajor(c.to_string())
                } else {
                    Self::seek_restart(c)
                }
            }
            VkState::HexOrMajorZero => {
                if c == 'x' || c == 'X' {
                    VkState::HexDigits {
                        count: 0,
                        last_was_a: false,
                    }
                } else if c.is_ascii_digit() {
                    let mut major = String::from("0");
                    major.push(c);
                    VkState::VerMajor(major)
                } else if c == '.' {
                    VkState::VerMinor {
                        major: String::from("0"),
                        minor: String::new(),
                    }
                } else {
                    Self::seek_restart(c)
                }
            }
            VkState::HexDigits { count, last_was_a } => {
                if c.is_ascii_hexdigit() {
                    VkState::HexDigits {
                        count: count.saturating_add(1),
                        last_was_a: c == 'a' || c == 'A',
                    }
                } else if count > 0 && is_js_ws_char(c) {
                    VkState::HexWs
                } else if count > 0 && c == '(' {
                    VkState::AfterParen
                } else if last_was_a && (c == 'p' || c == 'P') {
                    VkState::Seek(2)
                } else {
                    Self::seek_restart(c)
                }
            }
            VkState::HexWs => {
                if is_js_ws_char(c) {
                    VkState::HexWs
                } else if c == '(' {
                    VkState::AfterParen
                } else {
                    Self::seek_restart(c)
                }
            }
            VkState::AfterParen => {
                if c.is_ascii_digit() {
                    VkState::VerMajor(c.to_string())
                } else {
                    Self::seek_restart(c)
                }
            }
            VkState::VerMajor(mut major) => {
                if c.is_ascii_digit() {
                    if major.len() < 32 {
                        major.push(c);
                    }
                    VkState::VerMajor(major)
                } else if c == '.' {
                    VkState::VerMinor {
                        major,
                        minor: String::new(),
                    }
                } else {
                    Self::seek_restart(c)
                }
            }
            VkState::VerMinor { major, mut minor } => {
                if c.is_ascii_digit() {
                    if minor.len() < 32 {
                        minor.push(c);
                    }
                    VkState::VerMinor { major, minor }
                } else if c == '.' && !minor.is_empty() {
                    VkState::VerPatch {
                        major,
                        minor,
                        patch: String::new(),
                    }
                } else {
                    Self::seek_restart(c)
                }
            }
            VkState::VerPatch {
                major,
                minor,
                mut patch,
            } => {
                if c.is_ascii_digit() {
                    if patch.len() < 32 {
                        patch.push(c);
                    }
                    VkState::VerPatch {
                        major,
                        minor,
                        patch,
                    }
                } else {
                    if !patch.is_empty() {
                        self.record(&major, &minor, &patch);
                    }
                    Self::seek_restart(c)
                }
            }
        };
    }

    pub(crate) fn version(self) -> Option<String> {
        self.best.map(|(_, s)| s)
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_opengl_version(text: &str) -> Option<String> {
    let mut fold = EglStreamFold::default();
    fold.feed_bytes(text.as_bytes());
    fold.finish();
    fold.opengl()
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_mesa_version(text: &str) -> Option<String> {
    let mut fold = EglStreamFold::default();
    fold.feed_bytes(text.as_bytes());
    fold.finish();
    fold.mesa()
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_vulkan_version(text: &str) -> Option<String> {
    let mut fold = VulkanStreamFold::default();
    fold.feed_bytes(text.as_bytes());
    fold.finish();
    fold.version()
}

pub(crate) fn read_gpu_info(card: &GpuCard, api: &GpuApiVersions, fs: &dyn LinuxFs) -> Value {
    let dir = format!("{DRM_DIR}/{}", card.card);
    let mut o = Map::new();
    o.insert("id".into(), json!(card.pdev));
    o.insert("name".into(), json!(gpu_name(card, fs)));
    if let Some(vendor) = card.vendor {
        o.insert("vendor".into(), json!(vendor));
    }
    if !card.driver.is_empty() {
        o.insert("driver".into(), json!(card.driver));
    }
    let driver_version = (!card.driver.is_empty())
        .then(|| read_attr(fs, &format!("/sys/module/{}/version", card.driver)))
        .flatten()
        .or_else(|| api.mesa.clone());
    if let Some(dv) = driver_version {
        o.insert("driverVersion".into(), json!(dv));
    }
    if let Some(gl) = &api.opengl {
        o.insert("openglVersion".into(), json!(gl));
    }
    if let Some(vk) = &api.vulkan {
        o.insert("vulkanVersion".into(), json!(vk));
    }
    let gen = pcie_gen(read_attr(fs, &format!("{dir}/device/current_link_speed")).as_deref());
    let lanes = positive_u64(read_number(fs, &format!("{dir}/device/current_link_width")));
    let max_gen = pcie_gen(read_attr(fs, &format!("{dir}/device/max_link_speed")).as_deref());
    let max_lanes = positive_u64(read_number(fs, &format!("{dir}/device/max_link_width")));
    if gen.is_some() || lanes.is_some() {
        if let Some(g) = gen {
            o.insert("pcieGen".into(), json!(g));
        }
        if let Some(l) = lanes {
            o.insert("pcieLanes".into(), json!(l));
        }
        if max_gen.is_some() && max_gen != gen {
            o.insert("pcieMaxGen".into(), json!(max_gen.unwrap()));
        }
        if max_lanes.is_some() && max_lanes != lanes {
            o.insert("pcieMaxLanes".into(), json!(max_lanes.unwrap()));
        }
    }
    if card.driver == "i915" || card.driver == "xe" {
        o.insert("encodeDecodeShared".into(), json!(true));
    }
    Value::Object(o)
}

#[cfg(test)]
pub(crate) async fn probe_gpu_api_versions_with<F>(run: F) -> GpuApiVersions
where
    F: Fn(&[&str], u64) -> Pin<Box<dyn Future<Output = Option<String>> + Send>>,
{
    const SPAWN_TIMEOUT_MS: u64 = 8000;
    let (gl, vk) = tokio::join!(
        run(&["env", "EGL_PLATFORM=surfaceless", "eglinfo"], SPAWN_TIMEOUT_MS),
        run(&["vulkaninfo", "--summary"], SPAWN_TIMEOUT_MS),
    );
    GpuApiVersions {
        opengl: gl.as_deref().and_then(parse_opengl_version),
        mesa: gl.as_deref().and_then(parse_mesa_version),
        vulkan: vk.as_deref().and_then(parse_vulkan_version),
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone)]
pub(crate) struct BoundedCmdResult {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

#[cfg(target_os = "linux")]
struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

#[cfg(target_os = "linux")]
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            h.abort();
        }
    }
}

/// Captures at most `max_bytes` while still draining the pipe to EOF so the child never hits SIGPIPE.
#[cfg(target_os = "linux")]
async fn read_bounded_drain_eof<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut out = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let take = (max_bytes - out.len()).min(n);
                    out.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    out
}

/// Streams stdout raw byte chunks to EOF with O(1) memory while enforcing `timeout_ms` across exit and drain.
#[cfg(target_os = "linux")]
pub(crate) async fn stream_stdout_bytes_bounded<S, F, G>(
    argv: &[&str],
    timeout_ms: u64,
    init: S,
    mut feed: F,
    mut finish: G,
) -> std::io::Result<(Option<i32>, S, bool)>
where
    S: Send + 'static,
    F: FnMut(&mut S, &[u8]) + Send + 'static,
    G: FnMut(&mut S) + Send + 'static,
{
    use tokio::io::AsyncReadExt;
    let Some((prog, args)) = argv.split_first() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty argv",
        ));
    };
    let mut cmd = tokio::process::Command::new(prog);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut out_guard = AbortOnDrop(Some(tokio::spawn(async move {
        let mut state = init;
        if let Some(mut s) = stdout {
            let mut chunk = [0u8; 16 * 1024];
            loop {
                match s.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => feed(&mut state, &chunk[..n]),
                }
            }
        }
        finish(&mut state);
        state
    })));
    let mut err_guard = AbortOnDrop(Some(tokio::spawn(async move {
        if let Some(mut s) = stderr {
            let _ = tokio::io::copy(&mut s, &mut tokio::io::sink()).await;
        }
    })));
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    match tokio::time::timeout_at(deadline, child.wait()).await {
        Ok(Ok(status)) => {
            let out_h = out_guard.0.take().unwrap();
            let err_h = err_guard.0.take().unwrap();
            let out_abort = out_h.abort_handle();
            let err_abort = err_h.abort_handle();
            match tokio::time::timeout_at(deadline, async { tokio::join!(out_h, err_h) }).await {
                Ok((Ok(state), _)) => Ok((status.code(), state, false)),
                Ok((Err(e), _)) => Err(std::io::Error::other(e.to_string())),
                Err(_) => {
                    out_abort.abort();
                    err_abort.abort();
                    Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "pipe drain timed out",
                    ))
                }
            }
        }
        Ok(Err(e)) => {
            let _ = child.kill().await;
            drop(out_guard);
            drop(err_guard);
            Err(e)
        }
        Err(_) => {
            let _ = child.kill().await;
            drop(out_guard);
            drop(err_guard);
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "command timed out",
            ))
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) async fn run_command_bounded(
    argv: &[&str],
    timeout_ms: u64,
) -> std::io::Result<BoundedCmdResult> {
    const MAX_CAPTURE_BYTES: usize = 4 * 1024 * 1024;
    let Some((prog, args)) = argv.split_first() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty argv",
        ));
    };
    let mut cmd = tokio::process::Command::new(prog);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut out_guard = AbortOnDrop(Some(tokio::spawn(async move {
        match stdout {
            Some(s) => read_bounded_drain_eof(s, MAX_CAPTURE_BYTES).await,
            None => Vec::new(),
        }
    })));
    let mut err_guard = AbortOnDrop(Some(tokio::spawn(async move {
        match stderr {
            Some(s) => read_bounded_drain_eof(s, MAX_CAPTURE_BYTES).await,
            None => Vec::new(),
        }
    })));
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    match tokio::time::timeout_at(deadline, child.wait()).await {
        Ok(Ok(status)) => {
            let out_h = out_guard.0.take().unwrap();
            let err_h = err_guard.0.take().unwrap();
            let out_abort = out_h.abort_handle();
            let err_abort = err_h.abort_handle();
            match tokio::time::timeout_at(deadline, async { tokio::join!(out_h, err_h) }).await {
                Ok((out, err)) => Ok(BoundedCmdResult {
                    code: status.code(),
                    stdout: String::from_utf8_lossy(&out.unwrap_or_default()).into_owned(),
                    stderr: String::from_utf8_lossy(&err.unwrap_or_default()).into_owned(),
                    timed_out: false,
                }),
                Err(_) => {
                    out_abort.abort();
                    err_abort.abort();
                    Ok(BoundedCmdResult {
                        code: status.code(),
                        stdout: String::new(),
                        stderr: String::new(),
                        timed_out: true,
                    })
                }
            }
        }
        Ok(Err(e)) => {
            let _ = child.kill().await;
            drop(out_guard);
            drop(err_guard);
            Err(e)
        }
        Err(_) => {
            // Kill and reap before returning on timeout.
            let _ = child.kill().await;
            drop(out_guard);
            drop(err_guard);
            Ok(BoundedCmdResult {
                code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: true,
            })
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) async fn probe_gpu_api_versions_streaming(
    egl_argv: &[&str],
    vk_argv: &[&str],
    timeout_ms: u64,
) -> GpuApiVersions {
    // Deliberately ignore exit code (matching TS `gpu-api-versions.ts`): eglinfo exits 1 on
    // headless hosts while printing a complete surfaceless report to stdout.
    // Timeout returns Err(TimedOut), discarding partial results.
    let (egl_res, vk_res) = tokio::join!(
        stream_stdout_bytes_bounded(
            egl_argv,
            timeout_ms,
            EglStreamFold::default(),
            |st, chunk| st.feed_bytes(chunk),
            EglStreamFold::finish,
        ),
        stream_stdout_bytes_bounded(
            vk_argv,
            timeout_ms,
            VulkanStreamFold::default(),
            |st, chunk| st.feed_bytes(chunk),
            VulkanStreamFold::finish,
        ),
    );
    let egl = egl_res.ok().filter(|(_, _, to)| !*to).map(|(_, st, _)| st);
    let vk = vk_res.ok().filter(|(_, _, to)| !*to).map(|(_, st, _)| st);
    GpuApiVersions {
        opengl: egl.as_ref().and_then(EglStreamFold::opengl),
        mesa: egl.as_ref().and_then(EglStreamFold::mesa),
        vulkan: vk.and_then(VulkanStreamFold::version),
    }
}

#[cfg(target_os = "linux")]
async fn cached_gpu_api_versions() -> &'static GpuApiVersions {
    const SPAWN_TIMEOUT_MS: u64 = 8000;
    static CACHE: tokio::sync::OnceCell<GpuApiVersions> = tokio::sync::OnceCell::const_new();
    CACHE
        .get_or_init(|| async {
            probe_gpu_api_versions_streaming(
                &["env", "EGL_PLATFORM=surfaceless", "eglinfo"],
                &["vulkaninfo", "--summary"],
                SPAWN_TIMEOUT_MS,
            )
            .await
        })
        .await
}

#[cfg(target_os = "linux")]
pub(crate) async fn read_linux_hardware(ts: u64, cpu: Option<Value>, memory: Value) -> Value {
    let versions = cached_gpu_api_versions().await;
    let (mut disks, nics, gpus) = tokio::task::spawn_blocking(move || {
        let fs = RealLinuxFs;
        let disks = read_disk_inventory(&fs);
        let addrs = read_linux_addresses();
        let nics = read_nic_inventory(&fs, &addrs);
        let gpus: Vec<Value> = list_gpu_cards(&fs)
            .iter()
            .map(|card| read_gpu_info(card, versions, &fs))
            .collect();
        (disks, nics, gpus)
    })
    .await
    .unwrap_or_default();

    attach_partition_usage(&mut disks, real_statfs).await;

    let mut out = json!({
        "platform": "linux",
        "ts": ts,
        "disks": disks,
        "nics": nics,
        "gpus": gpus,
        "memory": memory,
    });
    if let Some(c) = cpu {
        out["cpu"] = c;
    }
    out
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::LinuxFs;
    use std::collections::{HashMap, HashSet};

    #[derive(Default)]
    pub(crate) struct MemFs {
        pub files: HashMap<String, String>,
        pub dirs: HashMap<String, Vec<String>>,
        pub links: HashMap<String, String>,
        pub reals: HashMap<String, String>,
        pub existing: HashSet<String>,
    }

    impl MemFs {
        pub fn file(&mut self, path: &str, content: &str) {
            self.files.insert(path.to_string(), content.to_string());
            self.existing.insert(path.to_string());
        }
        pub fn dir(&mut self, path: &str, entries: &[&str]) {
            self.dirs.insert(
                path.to_string(),
                entries.iter().map(|s| (*s).to_string()).collect(),
            );
            self.existing.insert(path.to_string());
        }
        pub fn link(&mut self, path: &str, target: &str) {
            self.links.insert(path.to_string(), target.to_string());
            self.existing.insert(path.to_string());
        }
        pub fn real(&mut self, path: &str, target: &str) {
            self.reals.insert(path.to_string(), target.to_string());
            self.existing.insert(path.to_string());
        }
    }

    impl LinuxFs for MemFs {
        fn read(&self, path: &str) -> Option<String> {
            self.files.get(path).cloned()
        }
        fn list(&self, path: &str) -> Option<Vec<String>> {
            self.dirs.get(path).cloned()
        }
        fn readlink(&self, path: &str) -> Option<String> {
            self.links.get(path).cloned()
        }
        fn realpath(&self, path: &str) -> Option<String> {
            self.reals.get(path).cloned()
        }
        fn exists(&self, path: &str) -> bool {
            self.existing.contains(path) || self.files.contains_key(path) || self.dirs.contains_key(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::MemFs;
    use super::*;

    #[tokio::test]
    async fn disk_inventory_partitions_mounts_and_statfs_match_ts() {
        let mut fs = MemFs::default();
        fs.dir("/sys/block", &["loop0", "zram0", "nvme0n1", "sda", "sr0", "empty0"]);
        fs.file("/sys/block/loop0/size", "100");
        fs.file("/sys/block/zram0/size", "100");
        fs.file("/sys/block/empty0/size", "0");

        // Root NVMe disk behind LUKS/LVM mapper
        fs.file("/sys/block/nvme0n1/size", "500118192");
        fs.file("/sys/block/nvme0n1/dev", "259:0");
        fs.file("/sys/block/nvme0n1/removable", "0");
        fs.file("/sys/block/nvme0n1/device/model", "TOSHIBA NVMe\n");
        fs.file("/sys/block/nvme0n1/device/serial", "SER-NVME\n");
        fs.file("/sys/block/nvme0n1/wwid", "eui.00080d020028e499\n");
        fs.dir("/sys/block/nvme0n1", &["nvme0n1p10", "nvme0n1p2", "queue"]);
        fs.file("/sys/block/nvme0n1/nvme0n1p2/partition", "2");
        fs.file("/sys/block/nvme0n1/nvme0n1p2/dev", "259:2");
        fs.file("/sys/block/nvme0n1/nvme0n1p2/size", "2000");
        fs.file("/sys/block/nvme0n1/nvme0n1p10/partition", "10");
        fs.file("/sys/block/nvme0n1/nvme0n1p10/dev", "259:10");
        fs.file("/sys/block/nvme0n1/nvme0n1p10/size", "4000");
        fs.file("/run/udev/data/b259:2", "E:ID_FS_TYPE=btrfs\n");
        fs.file("/run/udev/data/b259:10", "E:ID_FS_TYPE=ext4\n");
        fs.real("/dev/mapper/cryptroot", "/dev/dm-0");
        fs.real("/sys/class/block/dm-0", "/sys/devices/virtual/block/dm-0");
        fs.dir("/sys/devices/virtual/block/dm-0/slaves", &["nvme0n1p2"]);
        fs.real("/sys/class/block/nvme0n1p2", "/sys/devices/pci/nvme0n1/nvme0n1p2");
        fs.file("/sys/devices/pci/nvme0n1/nvme0n1p2/partition", "2");
        fs.real("/sys/class/block/nvme0n1", "/sys/devices/pci/nvme0n1");

        // SATA SSD with generic "ATA" vendor dropped + padded T10 WWN collapsed
        fs.file("/sys/block/sda/size", "100000");
        fs.file("/sys/block/sda/dev", "8:0");
        fs.file("/sys/block/sda/removable", "0");
        fs.file("/sys/block/sda/queue/rotational", "0");
        fs.file("/sys/block/sda/device/vendor", "ATA     \n");
        fs.file("/sys/block/sda/device/model", "TEAM SSD\n");
        fs.file("/sys/block/sda/device/wwid", "t10.ATA     TEAM   SSD\n");
        fs.file("/run/udev/data/b8:0", "E:ID_SERIAL_SHORT=SER-SDA\n");
        fs.dir("/sys/block/sda", &["sda1"]);
        fs.file("/sys/block/sda/sda1/partition", "1");
        fs.file("/sys/block/sda/sda1/dev", "8:1");
        fs.file("/sys/block/sda/sda1/size", "90000");

        // Optical drive
        fs.file("/sys/block/sr0/size", "2048");
        fs.file("/sys/block/sr0/removable", "1");

        fs.file(
            MOUNTINFO,
            "20 1 0:35 /@ / rw,relatime shared:1 - btrfs /dev/mapper/cryptroot rw\n\
             21 20 0:35 /@home /home rw,relatime shared:2 - btrfs /dev/nvme0n1p2 rw\n\
             22 20 8:1 / /mnt/my\\040drive rw - ext4 /dev/sda1 rw\n",
        );

        let mut disks = read_disk_inventory(&fs);
        attach_partition_usage(&mut disks, |mp| async move {
            if mp == "/home" {
                Some(StatfsStats { blocks: 1000, bfree: 400, bavail: 300, bsize: 4096 })
            } else {
                None
            }
        })
        .await;

        assert_eq!(disks.len(), 3);
        assert_eq!(disks[0]["id"], "nvme0n1");
        assert_eq!(disks[0]["kind"], "nvme");
        assert_eq!(disks[0]["systemDisk"], true);
        assert_eq!(disks[0]["model"], "TOSHIBA NVMe");
        assert_eq!(disks[0]["serial"], "SER-NVME");
        let parts = disks[0]["partitions"].as_array().unwrap();
        // Numeric sort puts p2 before p10
        assert_eq!(parts[0]["id"], "nvme0n1p2");
        assert_eq!(parts[1]["id"], "nvme0n1p10");
        assert_eq!(parts[0]["filesystem"], "btrfs");
        let home_mount = &parts[0]["mounts"][0];
        assert_eq!(home_mount["mountPoint"], "/home");
        // used = (1000-400)*4096 = 2457600, total = 2457600 + 300*4096 = 3686400
        assert_eq!(home_mount["usedBytes"], json!(2_457_600));
        assert_eq!(home_mount["totalBytes"], json!(3_686_400));

        assert_eq!(disks[1]["id"], "sda");
        assert_eq!(disks[1]["kind"], "ssd");
        assert_eq!(disks[1]["model"], "TEAM SSD");
        assert_eq!(disks[1]["wwn"], "t10.ATA TEAM SSD");
        assert_eq!(disks[1]["serial"], "SER-SDA");
        let sda_mount = &disks[1]["partitions"][0]["mounts"][0];
        assert_eq!(sda_mount["mountPoint"], "/mnt/my drive");
        assert!(sda_mount.get("usedBytes").is_none());

        assert_eq!(disks[2]["id"], "sr0");
        assert_eq!(disks[2]["kind"], "optical");
        assert_eq!(disks[2]["removable"], true);
    }

    #[test]
    fn nic_inventory_classifies_sysfs_udev_and_prefixes() {
        let mut fs = MemFs::default();
        fs.dir("/sys/class/net", &["lo", "enp14s0", "tailscale0", "wg0", "docker0", "wlan0"]);
        fs.file("/sys/class/net/lo/type", "772");
        fs.file("/sys/class/net/enp14s0/type", "1");
        fs.file("/sys/class/net/enp14s0/ifindex", "2");
        fs.file("/sys/class/net/enp14s0/address", "d8:43:ae:96:70:f1\n");
        fs.link("/sys/class/net/enp14s0/device/driver", "../../../../bus/pci/drivers/r8169");
        fs.file(
            "/run/udev/data/n2",
            "E:ID_MODEL_FROM_DATABASE=RTL8125 2.5GbE Controller\nE:ID_NET_DRIVER=r8169\n",
        );

        fs.file("/sys/class/net/tailscale0/type", "65534");
        fs.file("/sys/class/net/tailscale0/tun_flags", "0x1001\n");
        fs.file("/sys/class/net/wg0/uevent", "DEVTYPE=wireguard\nINTERFACE=wg0\n");
        fs.file("/sys/class/net/docker0/uevent", "DEVTYPE=bridge\n");
        fs.file("/sys/class/net/wlan0/uevent", "DEVTYPE=wlan\n");

        let mut addrs = HashMap::new();
        addrs.insert(
            "enp14s0".to_string(),
            NicAddresses {
                ipv4: vec!["192.168.1.10".into()],
                ipv6: vec!["fe80::1".into()],
            },
        );
        let nics = read_nic_inventory(&fs, &addrs);
        let ids: Vec<&str> = nics.iter().map(|n| n["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["docker0", "enp14s0", "tailscale0", "wg0", "wlan0"]);
        assert_eq!(nics[0]["kind"], "docker");
        assert_eq!(nics[1]["kind"], "wired");
        assert_eq!(nics[1]["deviceName"], "RTL8125 2.5GbE Controller");
        assert_eq!(nics[1]["driver"], "r8169");
        assert_eq!(nics[1]["mac"], "d8:43:ae:96:70:f1");
        assert_eq!(nics[1]["ipv4"], json!(["192.168.1.10"]));
        assert_eq!(nics[1]["ipv6"], json!(["fe80::1"]));
        assert_eq!(nics[2]["kind"], "vpn");
        assert_eq!(nics[3]["kind"], "vpn");
        assert_eq!(nics[4]["kind"], "wireless");
    }

    #[tokio::test]
    async fn gpu_inventory_and_api_version_parsers_match_ts() {
        let mut fs = MemFs::default();
        fs.dir("/sys/class/drm", &["card0", "card0-DP-1", "card1", "renderD128"]);
        fs.real("/sys/class/drm/card0/device", "/sys/devices/pci0000:00/0000:16:00.0");
        fs.link("/sys/class/drm/card0/device/driver", "../../../../bus/pci/drivers/amdgpu");
        fs.file("/sys/class/drm/card0/device/vendor", "0x1002\n");
        fs.file("/sys/class/drm/card0/device/current_link_speed", "8.0 GT/s PCIe\n");
        fs.file("/sys/class/drm/card0/device/current_link_width", "8\n");
        fs.file("/sys/class/drm/card0/device/max_link_speed", "16.0 GT/s PCIe\n");
        fs.file("/sys/class/drm/card0/device/max_link_width", "16\n");
        fs.file("/run/udev/data/+pci:0000:16:00.0", "E:ID_MODEL_FROM_DATABASE=Radeon 610M\n");

        // Intel iGPU with Unknown link speed -> no PCIe fields, encodeDecodeShared = true
        fs.real("/sys/class/drm/card1/device", "/sys/devices/pci0000:00/0000:00:02.0");
        fs.link("/sys/class/drm/card1/device/driver", "../../../../bus/pci/drivers/i915");
        fs.file("/sys/class/drm/card1/device/vendor", "0x8086\n");
        fs.file("/sys/class/drm/card1/device/current_link_speed", "Unknown\n");
        fs.file("/sys/class/drm/card1/device/current_link_width", "0\n");

        let api = probe_gpu_api_versions_with(|argv, _| {
            let tool = argv[0].to_string();
            Box::pin(async move {
                if tool == "env" {
                    Some(
                        "EGL vendor string: Mesa Project\n\
                         OpenGL core profile version string: 4.6 (Core Profile) Mesa 26.3.1-arch3.5\n"
                            .to_string(),
                    )
                } else {
                    Some(
                        "GPU0:\n  apiVersion = 1.3.290\nGPU1:\n  apiVersion = 0x40416b (1.4.363)\n"
                            .to_string(),
                    )
                }
            })
        })
        .await;
        assert_eq!(api.opengl.as_deref(), Some("4.6"));
        assert_eq!(api.mesa.as_deref(), Some("Mesa 26.3.1-arch3.5"));
        assert_eq!(api.vulkan.as_deref(), Some("1.4.363"));
        assert_eq!(
            parse_opengl_version("OpenGL ES profile version: OpenGL ES 3.2 Mesa 25.0"),
            Some("ES 3.2".into())
        );

        let cards = list_gpu_cards(&fs);
        assert_eq!(cards.len(), 2);
        let amd = read_gpu_info(&cards[0], &api, &fs);
        assert_eq!(amd["id"], "0000:16:00.0");
        assert_eq!(amd["name"], "Radeon 610M");
        assert_eq!(amd["vendor"], "AMD");
        assert_eq!(amd["driver"], "amdgpu");
        assert_eq!(amd["driverVersion"], "Mesa 26.3.1-arch3.5");
        assert_eq!(amd["openglVersion"], "4.6");
        assert_eq!(amd["vulkanVersion"], "1.4.363");
        assert_eq!(amd["pcieGen"], 3);
        assert_eq!(amd["pcieLanes"], 8);
        assert_eq!(amd["pcieMaxGen"], 4);
        assert_eq!(amd["pcieMaxLanes"], 16);
        assert!(amd.get("encodeDecodeShared").is_none());

        let intel = read_gpu_info(&cards[1], &api, &fs);
        assert_eq!(intel["id"], "0000:00:02.0");
        assert_eq!(intel["name"], "Intel i915");
        assert_eq!(intel["encodeDecodeShared"], true);
        assert!(intel.get("pcieGen").is_none());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn run_command_bounded_kills_reaps_on_timeout_and_captures_nonzero_stdout() {
        // Non-zero exit still returns stdout (needed for headless `eglinfo`).
        let ok = run_command_bounded(&["/bin/sh", "-c", "printf 'hello'; exit 1"], 2000)
            .await
            .expect("spawn sh");
        assert_eq!(ok.code, Some(1));
        assert!(!ok.timed_out);
        assert_eq!(ok.stdout, "hello");

        // Hanging child is killed and reaped on timeout.
        let pid_file = std::env::temp_dir().join(format!(
            "ppm-bounded-test-{}.pid",
            std::process::id()
        ));
        let cmd = format!("echo $$ > {}; exec /usr/bin/sleep 30", pid_file.display());
        let res = run_command_bounded(&["/bin/sh", "-c", &cmd], 150)
            .await
            .expect("spawn timeout sh");
        assert!(res.timed_out);
        if let Ok(raw) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = raw.trim().parse::<i32>() {
                assert!(
                    !std::path::Path::new(&format!("/proc/{pid}")).exists(),
                    "timed-out child pid {pid} must be reaped"
                );
            }
        }
        let _ = std::fs::remove_file(&pid_file);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn streaming_gpu_api_probes_find_higher_version_and_opengl_past_4mib() {
        // Emit an early lower Vulkan apiVersion (1.3.296), > 4.5 MiB of filler lines,
        // and a later higher Vulkan apiVersion (1.4.363) — streaming must drain to EOF
        // and return 1.4.363 rather than truncating at 4 MiB.
        let vk_script = concat!(
            "printf 'GPU0:\\n    apiVersion = 0x00403000 (1.3.296)\\n'; ",
            "dd if=/dev/zero bs=65536 count=72 2>/dev/null | tr '\\0' 'x' | fold -w 80; ",
            "printf '\\nGPU1:\\n    apiVersion = 0x0040416b (1.4.363)\\n'"
        );
        // Same for eglinfo: > 4.5 MiB before the OpenGL/Mesa version line, exiting 1.
        let egl_script = concat!(
            "printf 'EGL vendor string: Mesa Project\\n'; ",
            "dd if=/dev/zero bs=65536 count=72 2>/dev/null | tr '\\0' 'y' | fold -w 80; ",
            "printf '\\nOpenGL core profile version string: 4.6 (Core Profile) Mesa 26.3.1-late\\n'; ",
            "exit 1"
        );
        let versions = probe_gpu_api_versions_streaming(
            &["/bin/sh", "-c", egl_script],
            &["/bin/sh", "-c", vk_script],
            8000,
        )
        .await;
        assert_eq!(versions.vulkan.as_deref(), Some("1.4.363"));
        assert_eq!(versions.opengl.as_deref(), Some("4.6"));
        assert_eq!(versions.mesa.as_deref(), Some("Mesa 26.3.1-late"));

        // Timeout discards partial versions and kills/reaps the child.
        let timed = probe_gpu_api_versions_streaming(
            &["/bin/sh", "-c", "printf 'OpenGL version: 4.5\\n'; exec /usr/bin/sleep 30"],
            &["/bin/sh", "-c", "printf 'apiVersion = 1.3.296\\n'; exec /usr/bin/sleep 30"],
            150,
        )
        .await;
        assert_eq!(timed, GpuApiVersions::default());

        // Same-line regression: 65,536+ spaces on ONE line between early 1.3.296 and late 1.4.363,
        // and > 65,536 spaces on ONE OpenGL line before version & Mesa.
        let same_line_vk = concat!(
            "printf 'apiVersion = 1.3.296'; ",
            "dd if=/dev/zero bs=65536 count=2 2>/dev/null | tr '\\0' ' '; ",
            "printf 'apiVersion = 1.4.363\\n'"
        );
        let same_line_egl = concat!(
            "printf 'OpenGL core profile version string:'; ",
            "dd if=/dev/zero bs=65536 count=2 2>/dev/null | tr '\\0' ' '; ",
            "printf '4.60'; ",
            "dd if=/dev/zero bs=65536 count=2 2>/dev/null | tr '\\0' ' '; ",
            "printf 'Mesa 26.3.1-same-line\\n'; exit 1"
        );
        let same_line = probe_gpu_api_versions_streaming(
            &["/bin/sh", "-c", same_line_egl],
            &["/bin/sh", "-c", same_line_vk],
            8000,
        )
        .await;
        assert_eq!(same_line.vulkan.as_deref(), Some("1.4.363"));
        assert_eq!(same_line.opengl.as_deref(), Some("4.60"));
        assert_eq!(same_line.mesa.as_deref(), Some("Mesa 26.3.1-same-line"));
    }

    #[test]
    fn stream_folds_handle_same_line_65536_spaces_and_mid_version_chunk_boundaries() {
        // 65,536 spaces on the same line after an earlier lower version, split mid-patch across chunks.
        let same_line = format!(
            "apiVersion = 1.3.296{}apiVersion = 1.4.363",
            " ".repeat(65_536)
        );
        // Split right inside "1.4.363" ("1.4.3" | "63") at an arbitrary boundary.
        let split_at = same_line.len() - 2;
        let mut vk = VulkanStreamFold::default();
        vk.feed_bytes(&same_line.as_bytes()[..split_at]);
        vk.feed_bytes(&same_line.as_bytes()[split_at..]);
        vk.finish();
        assert_eq!(vk.version().as_deref(), Some("1.4.363"));

        // Feed byte-by-byte across every possible chunk boundary, plus overlapping prefixes.
        let tricky = "apiVersion = 0x1234 apiVersion = 1.4.apiVersion = 1.4.363apiVersion = 1.5.12";
        let mut vk_bytes = VulkanStreamFold::default();
        for &b in tricky.as_bytes() {
            vk_bytes.feed_bytes(&[b]);
        }
        vk_bytes.finish();
        assert_eq!(vk_bytes.version().as_deref(), Some("1.5.12"));

        // EglStreamFold byte-by-byte across >64 KiB spaces on a single line + word-boundary check.
        let egl_line = format!(
            "EGL vendor string: Mesa Project\nOpenGL core profile version string:{}4.65{}FooMesa 9.9 Mesa 26.3.1-arch3.5\n",
            " ".repeat(70_000),
            " ".repeat(70_000)
        );
        let mut egl = EglStreamFold::default();
        for &b in egl_line.as_bytes() {
            egl.feed_bytes(&[b]);
        }
        egl.finish();
        assert_eq!(egl.opengl().as_deref(), Some("4.65"));
        assert_eq!(egl.mesa().as_deref(), Some("Mesa 26.3.1-arch3.5"));

        // ECMAScript whitespace (NBSP U+00A0, ideographic space U+3000, BOM U+FEFF, line separator
        // U+2028) split byte-by-byte across UTF-8 multi-byte boundaries in both Vulkan and EGL folds.
        let vk_nbsp = "apiVersion\u{00a0}=\u{3000}0x0040416b\u{00a0}(1.4.363)\napiVersion = 0x1apiVersion\u{feff}:\u{00a0}1.4.364";
        let mut vk_utf8 = VulkanStreamFold::default();
        for &b in vk_nbsp.as_bytes() {
            vk_utf8.feed_bytes(&[b]);
        }
        vk_utf8.finish();
        assert_eq!(vk_utf8.version().as_deref(), Some("1.4.364"));

        let vk_single_nbsp = "apiVersion\u{00a0}= 1.4.363";
        let mut vk_one = VulkanStreamFold::default();
        for &b in vk_single_nbsp.as_bytes() {
            vk_one.feed_bytes(&[b]);
        }
        vk_one.finish();
        assert_eq!(vk_one.version().as_deref(), Some("1.4.363"));

        let egl_nbsp = "prefix\u{2028}OpenGL core profile version string:\u{00a0}\u{3000}4.6 (Core Profile) Mesa 26.2.2\n";
        let mut egl_utf8 = EglStreamFold::default();
        for &b in egl_nbsp.as_bytes() {
            egl_utf8.feed_bytes(&[b]);
        }
        egl_utf8.finish();
        assert_eq!(egl_utf8.opengl().as_deref(), Some("4.6"));
        assert_eq!(egl_utf8.mesa().as_deref(), Some("Mesa 26.2.2"));

        let egl_es_nbsp = "OpenGL ES profile version:\u{00a0}\u{feff}OpenGL ES 3.2\n";
        let mut egl_es = EglStreamFold::default();
        for &b in egl_es_nbsp.as_bytes() {
            egl_es.feed_bytes(&[b]);
        }
        egl_es.finish();
        assert_eq!(egl_es.opengl().as_deref(), Some("ES 3.2"));

        // Invalid UTF-8 bytes before/between valid ASCII must not corrupt streaming state.
        let mut vk_invalid = VulkanStreamFold::default();
        let mut raw = Vec::new();
        raw.extend_from_slice(b"apiVersion = 0xff \xff\xfe apiVersion\xc2\xa0= 1.4.365");
        for &b in &raw {
            vk_invalid.feed_bytes(&[b]);
        }
        vk_invalid.finish();
        assert_eq!(vk_invalid.version().as_deref(), Some("1.4.365"));
    }
}
