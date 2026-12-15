//! Static hardware facts on macOS for `GET /api/system/hardware` (`hardware-inventory.ts` → `readDarwinInventory`):
//! the drives with their partitions and mounts (`disk-inventory-darwin.ts`), the interfaces the tick lists
//! (`net-inventory-darwin.ts`), the GPUs (`gpu-darwin.ts`), the CPU (`cpu-details-darwin.ts`) and the memory
//! modules (`memory-darwin.ts`).
//!
//! APFS adds a layer Linux does not have between a partition and a mount: the partition is the physical store of a
//! container, and the container's volumes are what is mounted. Every volume shares the container's free space, so the
//! partition gets one bar, as a btrfs partition with subvolumes does on Linux.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

use super::{json_num, Accelerator, BlockDevice, Interface, NETWORK_SHARING};
use crate::darwin_plist::Plist;

pub(crate) const DISKUTIL_ARGV: [&str; 3] = ["diskutil", "list", "-plist"];
pub(crate) const MOUNT_ARGV: [&str; 1] = ["mount"];
pub(crate) const SP_DISPLAYS_ARGV: [&str; 3] = ["system_profiler", "SPDisplaysDataType", "-json"];
pub(crate) const SP_MEMORY_ARGV: [&str; 3] = ["system_profiler", "SPMemoryDataType", "-json"];

// ---- drives

const MAX_DEPTH: usize = 8;
const GENERIC_VENDORS: [&str; 5] = ["ATA", "SATA", "NVME", "USB", "SCSI"];

/// Partition types that name exactly one filesystem, for a partition nothing has mounted. "Microsoft Basic Data" is
/// deliberately absent: only a mount says whether it is exFAT, FAT32 or NTFS.
fn content_filesystem(content: &str) -> Option<&'static str> {
    match content {
        "Apple_APFS" | "Apple_APFS_ISC" | "Apple_APFS_Recovery" => Some("apfs"),
        "Apple_HFS" | "Apple_HFSX" => Some("hfs"),
        "EFI" => Some("msdos"),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DiskutilPartition {
    pub id: String,
    pub content: Option<String>,
    pub size_bytes: f64,
}

/// What sits on what, from `diskutil list -plist`. Orders are kept as diskutil gives them.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct DiskutilLayout {
    /// Whole disk → its partitions, in table order. A container is listed too, with none.
    pub partitions: Vec<(String, Vec<DiskutilPartition>)>,
    /// APFS container → the partitions it lives on.
    pub container_stores: Vec<(String, Vec<String>)>,
    /// APFS volume, or a snapshot mounted in its place, → its container.
    pub volume_container: Vec<(String, String)>,
}

fn dicts(v: Option<&Plist>) -> Vec<&Plist> {
    v.and_then(Plist::array).map(|a| a.iter().filter(|d| d.dict().is_some()).collect()).unwrap_or_default()
}

fn plist_text(v: Option<&Plist>) -> Option<String> {
    v.and_then(Plist::str).filter(|s| !s.is_empty()).map(str::to_string)
}

fn ids(v: Option<&Plist>, key: &str) -> Vec<String> {
    dicts(v).into_iter().filter_map(|d| plist_text(d.get(key))).collect()
}

pub(crate) fn parse_diskutil_list(root: Option<&Plist>) -> DiskutilLayout {
    let mut layout = DiskutilLayout::default();
    for entry in dicts(root.and_then(|r| r.get("AllDisksAndPartitions"))) {
        let Some(id) = plist_text(entry.get("DeviceIdentifier")) else { continue };
        let stores = ids(entry.get("APFSPhysicalStores"), "DeviceIdentifier");
        if !stores.is_empty() {
            layout.container_stores.push((id.clone(), stores));
            for volume in dicts(entry.get("APFSVolumes")) {
                if let Some(v) = plist_text(volume.get("DeviceIdentifier")) {
                    layout.volume_container.push((v, id.clone()));
                }
                for snap in ids(volume.get("MountedSnapshots"), "SnapshotBSD") {
                    layout.volume_container.push((snap, id.clone()));
                }
            }
        }
        let parts = dicts(entry.get("Partitions"))
            .into_iter()
            .filter_map(|p| {
                Some(DiskutilPartition {
                    id: plist_text(p.get("DeviceIdentifier"))?,
                    content: plist_text(p.get("Content")),
                    size_bytes: p.get("Size").and_then(Plist::num).unwrap_or(0.0),
                })
            })
            .collect();
        layout.partitions.retain(|(d, _)| *d != id);
        layout.partitions.push((id, parts));
    }
    layout
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DarwinMount {
    pub id: String,
    pub mount_point: String,
    pub filesystem: String,
}

/// `mount` prints `<source> on <point> (<fstype>, <options…>)` with the path unescaped, so the point is everything up
/// to the LAST parenthesised group. Anything not backed by a `/dev` node is not a partition.
pub(crate) fn parse_mount_table(text: &str) -> Vec<DarwinMount> {
    let mut out = Vec::new();
    for line in text.split('\n') {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("/dev/") else { continue };
        let Some((id, rest)) = rest.split_once(" on ") else { continue };
        if id.is_empty() || id.contains(char::is_whitespace) || !rest.ends_with(')') {
            continue;
        }
        let Some(open) = rest.rfind(" (") else { continue };
        let group = &rest[open + 2..rest.len() - 1];
        if group.contains('(') || group.contains(')') {
            continue;
        }
        let fs = group.split(',').next().unwrap_or("").trim();
        if fs.is_empty() {
            continue;
        }
        out.push(DarwinMount { id: id.to_string(), mount_point: rest[..open].to_string(), filesystem: fs.to_string() });
    }
    out
}

/// "vendor product", with a generic or repeated vendor dropped (Linux's rule).
pub(crate) fn disk_model(vendor: Option<&str>, product: Option<&str>) -> Option<String> {
    let Some(vendor) = vendor.filter(|v| !GENERIC_VENDORS.contains(&v.to_uppercase().as_str())) else {
        return product.map(str::to_string);
    };
    let Some(product) = product else { return Some(vendor.to_string()) };
    Some(if product.to_lowercase().starts_with(&vendor.to_lowercase()) { product.to_string() } else { format!("{vendor} {product}") })
}

pub(crate) fn disk_kind(d: &BlockDevice) -> &'static str {
    let class = d.io_class.as_deref().unwrap_or("");
    if d.interconnect.as_deref() == Some("Secure Digital") {
        return "sd";
    }
    if ["CDBlockStorageDevice", "DVDBlockStorageDevice", "BDBlockStorageDevice"].iter().any(|c| class.contains(c)) {
        return "optical";
    }
    if class.to_lowercase().contains("nvme") {
        return "nvme";
    }
    if d.interconnect.as_deref() == Some("USB") && d.removable {
        return "thumb";
    }
    match d.medium.as_deref() {
        Some("Solid State") => "ssd",
        Some("Rotational") => "hdd",
        _ => "unknown",
    }
}

/// The whole disk a device lives on: a partition's owner, or for an APFS volume the owner of its container's store.
pub(crate) fn whole_disk_of(id: &str, layout: &DiskutilLayout, depth: usize) -> Option<String> {
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some((disk, _)) = layout.partitions.iter().find(|(_, parts)| parts.iter().any(|p| p.id == id)) {
        return Some(disk.clone());
    }
    if let Some((_, container)) = layout.volume_container.iter().find(|(v, _)| v == id) {
        let stores = layout.container_stores.iter().find(|(c, _)| c == container).map(|(_, s)| s.as_slice()).unwrap_or(&[]);
        return stores.iter().find_map(|store| whole_disk_of(store, layout, depth + 1));
    }
    // A filesystem written straight onto a disk with no partition table.
    let whole = layout.partitions.iter().any(|(d, _)| d == id) && !layout.container_stores.iter().any(|(c, _)| c == id);
    whole.then(|| id.to_string())
}

pub(crate) fn read_partitions(disk_id: &str, layout: &DiskutilLayout, mounts: &[DarwinMount]) -> Vec<Value> {
    let parts = layout.partitions.iter().find(|(d, _)| d == disk_id).map(|(_, p)| p.as_slice()).unwrap_or(&[]);
    parts
        .iter()
        .map(|part| {
            let container = layout.container_stores.iter().find(|(_, stores)| stores.contains(&part.id)).map(|(c, _)| c);
            let devices: Vec<&str> = match container {
                None => vec![part.id.as_str()],
                Some(c) => layout.volume_container.iter().filter(|(_, vc)| vc == c).map(|(v, _)| v.as_str()).collect(),
            };
            let mut mine: Vec<&DarwinMount> = mounts.iter().filter(|m| devices.contains(&m.id.as_str())).collect();
            mine.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
            let filesystem = if container.is_some() {
                Some("apfs".to_string())
            } else {
                mine.first()
                    .map(|m| m.filesystem.clone())
                    .or_else(|| part.content.as_deref().and_then(content_filesystem).map(str::to_string))
            };
            let mut o = Map::new();
            o.insert("id".into(), json!(part.id));
            o.insert("devicePath".into(), json!(format!("/dev/{}", part.id)));
            o.insert("sizeBytes".into(), json_num(part.size_bytes));
            if let Some(f) = filesystem {
                o.insert("filesystem".into(), json!(f));
            }
            o.insert(
                "mounts".into(),
                Value::Array(mine.iter().map(|m| json!({"mountPoint": m.mount_point, "filesystem": m.filesystem})).collect()),
            );
            Value::Object(o)
        })
        .collect()
}

/// The inventory's drives, in the tick's order. Without a layout (diskutil failed) partitions are left out rather than
/// reported as none, and no drive is called the system disk.
pub(crate) fn build_disk_inventory(devices: &[BlockDevice], layout: Option<&DiskutilLayout>, mounts: &[DarwinMount]) -> Vec<Value> {
    let root = mounts.iter().find(|m| m.mount_point == "/").map(|m| m.id.as_str());
    let system_disk = layout.zip(root).and_then(|(l, r)| whole_disk_of(r, l, 0));
    devices
        .iter()
        .map(|d| {
            let mut o = Map::new();
            o.insert("id".into(), json!(d.id));
            if let Some(m) = disk_model(d.vendor.as_deref(), d.product.as_deref()) {
                o.insert("model".into(), json!(m));
            }
            o.insert("kind".into(), json!(disk_kind(d)));
            o.insert("capacityBytes".into(), json_num(d.capacity_bytes));
            o.insert("systemDisk".into(), json!(system_disk.as_deref() == Some(d.id.as_str())));
            // A card leaving its reader, or a USB or Thunderbolt drive leaving the Mac.
            o.insert("removable".into(), json!(d.removable || d.ejectable));
            if let Some(s) = &d.serial {
                o.insert("serial".into(), json!(s));
            }
            if let Some(l) = layout {
                o.insert("partitions".into(), Value::Array(read_partitions(&d.id, l, mounts)));
            }
            Value::Object(o)
        })
        .collect()
}

// ---- interfaces

pub(crate) fn nic_kind(i: &Interface, port: Option<&str>) -> &'static str {
    if i.xflags.iter().any(|f| f == "IS_VPN") {
        return "vpn";
    }
    if port.is_some_and(|p| p.to_lowercase().contains("bluetooth")) {
        return "bluetooth";
    }
    if i.iface_type.as_deref() == Some("Wi-Fi") {
        return "wireless";
    }
    if !i.members.is_empty() || i.description.as_deref() == Some(NETWORK_SHARING) {
        return "bridge";
    }
    if i.iface_type.as_deref().is_some_and(|t| {
        let t = t.to_lowercase();
        t.contains("ethernet") || t.contains("thunderbolt")
    }) {
        return "wired";
    }
    crate::basic::system_info::hardware_linux::kind_from_name(&i.id)
}

/// The port's name from System Settings, the VPN's own, or what the bridge is for.
pub(crate) fn nic_device_name(i: &Interface, port: Option<&str>) -> Option<String> {
    port.map(str::to_string)
        .or_else(|| i.vpn_name.clone())
        .or_else(|| (i.description.as_deref() == Some(NETWORK_SHARING)).then(|| "Network Sharing".to_string()))
}

pub(crate) type Addresses = HashMap<String, (Vec<String>, Vec<String>)>;

pub(crate) fn build_nic_inventory(
    ifaces: &HashMap<String, Interface>,
    services: Option<&[(String, String)]>,
    addresses: &Addresses,
) -> Vec<Value> {
    super::list_interfaces(ifaces, services)
        .into_iter()
        .filter_map(|id| {
            let iface = ifaces.get(&id)?;
            let port = services.and_then(|s| s.iter().find(|(d, _)| *d == id)).map(|(_, p)| p.as_str());
            let mut o = Map::new();
            o.insert("id".into(), json!(id));
            o.insert("kind".into(), json!(nic_kind(iface, port)));
            if let Some(n) = nic_device_name(iface, port) {
                o.insert("deviceName".into(), json!(n));
            }
            if let Some(m) = &iface.mac {
                o.insert("mac".into(), json!(m));
            }
            let (v4, v6) = addresses.get(&id).cloned().unwrap_or_default();
            o.insert("ipv4".into(), json!(v4));
            o.insert("ipv6".into(), json!(v6));
            Some(Value::Object(o))
        })
        .collect()
}

// ---- GPUs

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SpDisplaysGpu {
    pub name: String,
    pub metal_version: Option<String>,
    pub core_count: Option<f64>,
}

fn json_text(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// What `system_profiler SPDisplaysDataType` adds: the Metal version, which nothing in the registry states.
pub(crate) fn parse_sp_displays(text: &str) -> Vec<SpDisplaysGpu> {
    let Ok(doc) = serde_json::from_str::<Value>(text) else { return Vec::new() };
    let Some(list) = doc.get("SPDisplaysDataType").and_then(Value::as_array) else { return Vec::new() };
    list.iter()
        .filter_map(|g| {
            let name = json_text(g.get("sppci_model")).or_else(|| json_text(g.get("_name")))?;
            let metal = json_text(g.get("spdisplays_mtlgpufamilysupport"))
                .and_then(|m| m.strip_prefix("spdisplays_metal").filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())).map(|d| format!("Metal {d}")));
            // `Number("32")` in the reference: a numeric string counts, anything fractional or non-positive does not.
            let cores = g.get("sppci_cores").and_then(|c| c.as_f64().or_else(|| c.as_str().and_then(|s| s.trim().parse().ok())));
            Some(SpDisplaysGpu { name, metal_version: metal, core_count: cores.filter(|c| c.fract() == 0.0 && *c > 0.0) })
        })
        .collect()
}

pub(crate) fn to_gpu_info(a: &Accelerator, count: usize, displays: &[SpDisplaysGpu]) -> Value {
    let sp = displays.iter().find(|d| d.name == a.name).or_else(|| (count == 1 && displays.len() == 1).then(|| &displays[0]));
    let mut o = Map::new();
    o.insert("id".into(), json!(a.id));
    o.insert("name".into(), json!(a.name));
    for (k, v) in [("vendor", &a.vendor), ("driver", &a.driver), ("driverVersion", &a.driver_version)] {
        if let Some(v) = v {
            o.insert(k.into(), json!(v));
        }
    }
    if let Some(c) = a.core_count.or(sp.and_then(|s| s.core_count)) {
        o.insert("coreCount".into(), json_num(c));
    }
    if let Some(m) = sp.and_then(|s| s.metal_version.as_ref()) {
        o.insert("metalVersion".into(), json!(m));
    }
    Value::Object(o)
}

// ---- memory modules

/// `system_profiler` sizes are binary: "32 GB" is `hw.memsize` exactly.
fn parse_size(v: Option<&Value>) -> Option<f64> {
    let t = v?.as_str()?.trim();
    let (num, unit) = t.split_once(char::is_whitespace)?;
    let scale = match unit.trim().to_uppercase().as_str() {
        "KB" => 1024f64,
        "MB" => 1024f64.powi(2),
        "GB" => 1024f64.powi(3),
        "TB" => 1024f64.powi(4),
        _ => return None,
    };
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let n = num.parse::<f64>().ok()? * scale;
    (n.is_finite() && n > 0.0).then(|| n.round())
}

fn jedec(maker: &str) -> String {
    match maker.to_uppercase().as_str() {
        "0X80AD" => "SK Hynix".into(),
        "0X80CE" => "Samsung".into(),
        "0X802C" => "Micron".into(),
        _ => maker.to_string(),
    }
}

/// `system_profiler SPMemoryDataType -json` in its two shapes: Apple Silicon's one unified entry with no slots, and an
/// Intel Mac's "Memory Slots" whose `_items` are the slots, empty ones included.
pub(crate) fn parse_sp_memory(text: &str) -> Option<Value> {
    let doc: Value = serde_json::from_str(text).ok()?;
    let entries = doc.get("SPMemoryDataType")?.as_array().filter(|a| !a.is_empty())?;
    if let Some(slots) = entries.iter().find_map(|e| e.get("_items").and_then(Value::as_array)) {
        let mut devices = Vec::new();
        for slot in slots {
            let (Some(size), Some(locator)) = (parse_size(slot.get("dimm_size")), json_text(slot.get("_name"))) else { continue };
            let mut d = Map::new();
            d.insert("locator".into(), json!(locator));
            d.insert("sizeBytes".into(), json_num(size));
            if let Some(t) = json_text(slot.get("dimm_type")) {
                d.insert("ramType".into(), json!(t));
            }
            // Printed as MHz; what it is is the transfer rate, as on the Linux page.
            let speed = json_text(slot.get("dimm_speed")).and_then(|s| {
                let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
                let rest = s[digits.len()..].trim_start();
                (!digits.is_empty() && rest.starts_with(['M', 'm'])).then(|| digits.parse::<f64>().ok()).flatten()
            });
            if let Some(sp) = speed {
                d.insert("speedMts".into(), json_num(sp));
            }
            if let Some(m) = json_text(slot.get("dimm_manufacturer")) {
                d.insert("manufacturer".into(), json!(jedec(&m)));
            }
            devices.push(Value::Object(d));
        }
        return Some(json!({"devices": devices, "slotsTotal": slots.len()}));
    }
    let unified = &entries[0];
    let size = parse_size(unified.get("SPMemoryDataType")).or_else(|| parse_size(unified.get("dimm_size")))?;
    let mut d = Map::new();
    d.insert("locator".into(), json!("Unified memory"));
    d.insert("sizeBytes".into(), json_num(size));
    if let Some(t) = json_text(unified.get("dimm_type")) {
        d.insert("ramType".into(), json!(t));
    }
    if let Some(m) = json_text(unified.get("dimm_manufacturer")) {
        d.insert("manufacturer".into(), json!(m));
    }
    Some(json!({"unified": true, "devices": [Value::Object(d)]}))
}

// ---- CPU

/// The sysctls the CPU page reads; the real one is `native`, tests use a table.
pub(crate) trait Kernel {
    fn number(&self, name: &str) -> Option<f64>;
    fn string(&self, name: &str) -> Option<String>;
    fn bytes(&self, name: &str) -> Option<Vec<u8>>;
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PerfLevel {
    pub name: String,
    pub physical: f64,
    pub l1i: Option<f64>,
    pub l1d: Option<f64>,
    pub l2: Option<f64>,
    pub cpus_per_l2: Option<f64>,
}

fn positive(v: Option<f64>) -> Option<f64> {
    v.filter(|n| *n > 0.0)
}

pub(crate) fn read_perf_levels(k: &dyn Kernel) -> Vec<PerfLevel> {
    let count = k.number("hw.nperflevels").unwrap_or(0.0) as usize;
    (0..count)
        .filter_map(|i| {
            let at = |f: &str| k.number(&format!("hw.perflevel{i}.{f}"));
            let name = k.string(&format!("hw.perflevel{i}.name"))?;
            let physical = positive(at("physicalcpu"))?;
            positive(at("logicalcpu"))?;
            Some(PerfLevel { name, physical, l1i: at("l1icachesize"), l1d: at("l1dcachesize"), l2: at("l2cachesize"), cpus_per_l2: at("cpusperl2") })
        })
        .collect()
}

/// Summed over distinct caches: L1 per core (data + instruction), L2 per cluster. Apple Silicon publishes no L3.
pub(crate) fn caches_from_perf_levels(levels: &[PerfLevel]) -> (Option<f64>, Option<f64>) {
    let (mut l1, mut l2, mut saw1, mut saw2) = (0.0, 0.0, false, false);
    for l in levels {
        if l.l1i.is_some() || l.l1d.is_some() {
            l1 += (l.l1i.unwrap_or(0.0) + l.l1d.unwrap_or(0.0)) * l.physical;
            saw1 = true;
        }
        if let Some(size) = l.l2 {
            l2 += size * (l.physical / l.cpus_per_l2.unwrap_or(l.physical).max(1.0)).ceil();
            saw2 = true;
        }
    }
    (saw1.then_some(l1), saw2.then_some(l2))
}

fn u64s(b: Option<Vec<u8>>) -> Option<Vec<f64>> {
    let b = b.filter(|b| !b.is_empty() && b.len() % 8 == 0)?;
    Some(b.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap()) as f64).collect())
}

/// An Intel Mac: `hw.cacheconfig[n]` logical CPUs share one level-n cache of `hw.cachesize[n]` bytes; `cachesize[1]`
/// is the data cache only, so L1's instruction half comes from `hw.l1icachesize`.
pub(crate) fn caches_from_cache_config(k: &dyn Kernel) -> (Option<f64>, Option<f64>, Option<f64>) {
    let (Some(config), Some(sizes), Some(logical)) = (u64s(k.bytes("hw.cacheconfig")), u64s(k.bytes("hw.cachesize")), positive(k.number("hw.logicalcpu"))) else {
        return (None, None, None);
    };
    let total = |level: usize, extra: f64| {
        let sharing = config.get(level).copied().unwrap_or(0.0);
        let n = if sharing > 0.0 { (logical / sharing).round().max(1.0) } else { 0.0 };
        let size = sizes.get(level).copied().unwrap_or(0.0);
        (n > 0.0 && size > 0.0).then(|| (size + extra) * n)
    };
    (total(1, k.number("hw.l1icachesize").unwrap_or(0.0)), total(2, 0.0), total(3, 0.0))
}

fn hz_to_mhz(hz: Option<f64>) -> Option<f64> {
    positive(hz).map(|h| (h / 1e6).round())
}

/// `maxMHz` on Apple Silicon is the power manager's top clock, not a sysctl. On an Intel Mac `hw.cpufrequency_max` is
/// kept only when it says more than the nominal clock.
pub(crate) fn read_cpu_info(k: &dyn Kernel, max_mhz: Option<f64>) -> Option<Value> {
    let name = k.string("machdep.cpu.brand_string")?;
    let physical = positive(k.number("hw.physicalcpu"))?;
    let logical = positive(k.number("hw.logicalcpu"))?;
    let apple_silicon = k.number("hw.optional.arm64") == Some(1.0);
    let levels = read_perf_levels(k);
    let (l1, l2, l3) = if levels.is_empty() {
        caches_from_cache_config(k)
    } else {
        let (l1, l2) = caches_from_perf_levels(&levels);
        (l1, l2, None)
    };
    let performance = levels.iter().find(|l| l.name == "Performance");
    let efficiency = levels.iter().find(|l| l.name == "Efficiency");
    let base = hz_to_mhz(k.number("hw.cpufrequency"));
    let sys_max = hz_to_mhz(k.number("hw.cpufrequency_max"));
    let top = match sys_max {
        Some(m) if base.is_none_or(|b| m > b) => Some(m),
        _ => max_mhz,
    };
    let mut o = Map::new();
    o.insert("name".into(), json!(name.trim()));
    o.insert("sockets".into(), json_num(k.number("hw.packages").unwrap_or(1.0)));
    o.insert("physicalCores".into(), json_num(physical));
    o.insert("logicalCores".into(), json_num(logical));
    if let (Some(p), Some(e)) = (performance, efficiency) {
        o.insert("performanceCores".into(), json_num(p.physical));
        o.insert("efficiencyCores".into(), json_num(e.physical));
    }
    if let Some(b) = base {
        o.insert("baseMHz".into(), json_num(b));
    }
    if let Some(t) = top {
        o.insert("maxMHz".into(), json_num(t));
    }
    if k.number("kern.hv_support") == Some(1.0) {
        o.insert("virtualization".into(), json!(if apple_silicon { "Apple Hypervisor" } else { "Intel VT-x" }));
    }
    o.insert("isVirtualMachine".into(), json!(k.number("kern.hv_vmm_present") == Some(1.0)));
    for (key, v) in [("l1CacheBytes", l1), ("l2CacheBytes", l2), ("l3CacheBytes", l3)] {
        if let Some(v) = v {
            o.insert(key.into(), json_num(v));
        }
    }
    Some(Value::Object(o))
}

/// The fastest any CPU core runs: the top state of either kind.
pub(crate) fn max_cpu_mhz(t: Option<&super::sensors::DvfsTables>) -> Option<f64> {
    t.and_then(|t| t.ecpu_mhz.iter().chain(&t.pcpu_mhz).copied().reduce(f64::max))
}

#[cfg(target_os = "macos")]
pub(crate) mod native {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    struct SysctlKernel;
    impl Kernel for SysctlKernel {
        fn number(&self, name: &str) -> Option<f64> {
            super::super::native::sysctl_i64(&std::ffi::CString::new(name).ok()?)
        }
        fn string(&self, name: &str) -> Option<String> {
            super::super::native::sysctl_string(&std::ffi::CString::new(name).ok()?)
        }
        fn bytes(&self, name: &str) -> Option<Vec<u8>> {
            super::super::native::sysctl_bytes(&std::ffi::CString::new(name).ok()?)
        }
    }

    fn run(argv: &[&str], secs: u64) -> Option<String> {
        super::super::native::run(argv, Duration::from_secs(secs))
    }

    /// A read that cannot change while the machine is up: kept after its first success, asked again after a failure.
    fn once(cell: &Mutex<Option<String>>, argv: &[&str]) -> Option<String> {
        let mut c = cell.lock().unwrap_or_else(|e| e.into_inner());
        if c.is_none() {
            *c = run(argv, 10);
        }
        c.clone()
    }
    static SP_DISPLAYS: Mutex<Option<String>> = Mutex::new(None);
    static SP_MEMORY: Mutex<Option<String>> = Mutex::new(None);

    /// Up and running interfaces' addresses, as `os.networkInterfaces()` lists them.
    fn addresses() -> Addresses {
        let mut map: Addresses = HashMap::new();
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: getifaddrs fills a list freed below; every pointer is checked before it is read.
        unsafe {
            if libc::getifaddrs(&mut head) != 0 {
                return map;
            }
            let mut cur = head;
            while !cur.is_null() {
                let e = &*cur;
                cur = e.ifa_next;
                let up = libc::IFF_UP as u32 | libc::IFF_RUNNING as u32;
                if e.ifa_name.is_null() || e.ifa_addr.is_null() || e.ifa_flags & up != up {
                    continue;
                }
                let name = std::ffi::CStr::from_ptr(e.ifa_name).to_string_lossy().into_owned();
                match (*e.ifa_addr).sa_family as i32 {
                    libc::AF_INET => {
                        let sin = &*(e.ifa_addr as *const libc::sockaddr_in);
                        let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                        map.entry(name).or_default().0.push(ip.to_string());
                    }
                    libc::AF_INET6 => {
                        let sin6 = &*(e.ifa_addr as *const libc::sockaddr_in6);
                        let mut b = sin6.sin6_addr.s6_addr;
                        // The KAME stack keeps a link-local address's scope in bytes 2-3; it is not part of the address.
                        if b[0] == 0xfe && b[1] & 0xc0 == 0x80 {
                            b[2] = 0;
                            b[3] = 0;
                        }
                        map.entry(name).or_default().1.push(std::net::Ipv6Addr::from(b).to_string());
                    }
                    _ => {}
                }
            }
            libc::freeifaddrs(head);
        }
        map
    }

    /// Every source side by side; partitions' usage is the caller's (statfs, async).
    pub(crate) fn read() -> (Vec<Value>, Vec<Value>, Vec<Value>, Option<Value>, Option<Value>) {
        let t = |argv: &[&str]| run(argv, 5);
        let parse = |x: Option<String>| x.and_then(|x| crate::darwin_plist::parse_plist_xml(&x));
        std::thread::scope(|s| {
            let block = s.spawn(|| t(&super::super::BLOCK_ARGV));
            let diskutil = s.spawn(|| t(&DISKUTIL_ARGV));
            let mount = s.spawn(|| t(&MOUNT_ARGV));
            let ifconfig = s.spawn(|| t(&super::super::IFCONFIG_ARGV));
            let services = s.spawn(|| t(&super::super::SERVICE_ORDER_ARGV));
            let accel = s.spawn(|| t(&super::super::ACCEL_ARGV));
            let displays = s.spawn(|| once(&SP_DISPLAYS, &SP_DISPLAYS_ARGV));
            let memory = s.spawn(|| once(&SP_MEMORY, &SP_MEMORY_ARGV));
            let dvfs = s.spawn(super::super::sensors::native::dvfs);
            let addrs = addresses();

            let devices = super::super::parse_block_devices(parse(block.join().ok().flatten()).as_ref());
            let layout = parse(diskutil.join().ok().flatten()).map(|r| parse_diskutil_list(Some(&r)));
            let mounts = parse_mount_table(&mount.join().ok().flatten().unwrap_or_default());
            let disks = build_disk_inventory(&devices, layout.as_ref(), &mounts);

            let services = services.join().ok().flatten().map(|t| super::super::parse_service_order(&t));
            let nics = ifconfig
                .join()
                .ok()
                .flatten()
                .map(|t| build_nic_inventory(&super::super::parse_ifconfig(&t), services.as_deref(), &addrs))
                .unwrap_or_default();

            let accelerators = super::super::parse_accelerators(parse(accel.join().ok().flatten()).as_ref());
            let sp = displays.join().ok().flatten().map(|t| parse_sp_displays(&t)).unwrap_or_default();
            let gpus = accelerators.iter().map(|a| to_gpu_info(a, accelerators.len(), &sp)).collect();

            let dvfs = dvfs.join().ok().flatten();
            let cpu = read_cpu_info(&SysctlKernel, max_cpu_mhz(dvfs.as_ref()));
            let memory = memory.join().ok().flatten().and_then(|t| parse_sp_memory(&t));
            (disks, nics, gpus, cpu, memory)
        })
    }

    pub(crate) async fn statfs(path: String) -> Option<crate::basic::system_info::hardware_linux::StatfsStats> {
        tokio::task::spawn_blocking(move || {
            let s = rustix::fs::statvfs(path.as_str()).ok()?;
            let bsize = if s.f_frsize > 0 { s.f_frsize } else { s.f_bsize };
            Some(crate::basic::system_info::hardware_linux::StatfsStats { blocks: s.f_blocks, bavail: s.f_bavail, bfree: s.f_bfree, bsize })
        })
        .await
        .ok()
        .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISKUTIL: &str = r#"<plist version="1.0"><dict><key>AllDisksAndPartitions</key><array>
      <dict><key>DeviceIdentifier</key><string>disk0</string><key>Partitions</key><array>
        <dict><key>DeviceIdentifier</key><string>disk0s1</string><key>Content</key><string>Apple_APFS_ISC</string><key>Size</key><integer>524288000</integer></dict>
        <dict><key>DeviceIdentifier</key><string>disk0s2</string><key>Content</key><string>Apple_APFS</string><key>Size</key><integer>994662584320</integer></dict>
        <dict><key>DeviceIdentifier</key><string>disk0s3</string><key>Content</key><string>EFI</string><key>Size</key><integer>209715200</integer></dict>
      </array></dict>
      <dict><key>DeviceIdentifier</key><string>disk3</string><key>Partitions</key><array/>
        <key>APFSPhysicalStores</key><array><dict><key>DeviceIdentifier</key><string>disk0s2</string></dict></array>
        <key>APFSVolumes</key><array>
          <dict><key>DeviceIdentifier</key><string>disk3s1</string><key>MountedSnapshots</key><array><dict><key>SnapshotBSD</key><string>disk3s1s1</string></dict></array></dict>
          <dict><key>DeviceIdentifier</key><string>disk3s5</string></dict>
        </array></dict>
      <dict><key>DeviceIdentifier</key><string>disk4</string><key>Partitions</key><array>
        <dict><key>DeviceIdentifier</key><string>disk4s1</string><key>Content</key><string>Microsoft Basic Data</string><key>Size</key><integer>64000000000</integer></dict>
      </array></dict>
    </array></dict></plist>"#;

    const MOUNT: &str = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
devfs on /dev (devfs, local, nobrowse)\n\
/dev/disk3s5 on /System/Volumes/Data (apfs, local, journaled, nobrowse, protect)\n\
/dev/disk4s1 on /Volumes/My Drive (1) (exfat, local, nodev, nosuid, noowners)\n\
map auto_home on /System/Volumes/Data/home (autofs, automounted, nobrowse)\n";

    fn device(id: &str, class: &str) -> BlockDevice {
        BlockDevice {
            id: id.into(),
            io_class: Some(class.into()),
            stats: Default::default(),
            vendor: None,
            product: Some("APPLE SSD AP1024R".into()),
            serial: Some("0ba0".into()),
            medium: Some("Solid State".into()),
            interconnect: Some("Apple Fabric".into()),
            capacity_bytes: 1e12,
            removable: false,
            ejectable: false,
        }
    }

    #[test]
    fn apfs_volumes_lead_back_to_their_disk_and_partition() {
        let root = crate::darwin_plist::parse_plist_xml(DISKUTIL).unwrap();
        let layout = parse_diskutil_list(Some(&root));
        let mounts = parse_mount_table(MOUNT);
        assert_eq!(mounts.len(), 3);
        assert_eq!(mounts[2].mount_point, "/Volumes/My Drive (1)", "the point keeps its own parentheses");
        assert_eq!(whole_disk_of("disk3s1s1", &layout, 0).as_deref(), Some("disk0"), "snapshot → container → store → disk");
        assert_eq!(whole_disk_of("disk4", &layout, 0).as_deref(), Some("disk4"), "a whole disk answers for itself");
        assert_eq!(whole_disk_of("disk3", &layout, 0), None, "a container is no disk");

        let mut usb = device("disk4", "IOBlockStorageDevice");
        (usb.vendor, usb.product, usb.interconnect, usb.removable, usb.medium) =
            (Some("SanDisk".into()), Some("Ultra".into()), Some("USB".into()), true, None);
        let disks = build_disk_inventory(&[device("disk0", "IOEmbeddedNVMeBlockDevice"), usb], Some(&layout), &mounts);
        assert_eq!(disks[0]["kind"], "nvme");
        assert_eq!(disks[0]["model"], "APPLE SSD AP1024R");
        assert_eq!(disks[0]["systemDisk"], true);
        let parts = disks[0]["partitions"].as_array().unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[1]["filesystem"], "apfs");
        assert_eq!(parts[1]["mounts"], json!([{"mountPoint": "/", "filesystem": "apfs"}, {"mountPoint": "/System/Volumes/Data", "filesystem": "apfs"}]));
        assert_eq!(parts[2]["filesystem"], "msdos", "an unmounted EFI partition by its type");
        assert_eq!(parts[2]["mounts"], json!([]));
        assert_eq!(disks[1]["kind"], "thumb");
        assert_eq!(disks[1]["model"], "SanDisk Ultra");
        assert_eq!(disks[1]["removable"], true);
        assert_eq!(disks[1]["partitions"][0]["filesystem"], "exfat", "Basic Data says only what its mount says");

        let no_layout = build_disk_inventory(&[device("disk0", "IOEmbeddedNVMeBlockDevice")], None, &mounts);
        assert_eq!(no_layout[0].get("partitions"), None);
        assert_eq!(no_layout[0]["systemDisk"], false);
    }

    #[test]
    fn disk_model_and_kind_follow_the_linux_rules() {
        assert_eq!(disk_model(Some("ATA"), Some("X")).as_deref(), Some("X"));
        assert_eq!(disk_model(Some("Samsung"), Some("Samsung T7")).as_deref(), Some("Samsung T7"));
        assert_eq!(disk_model(Some("WD"), None).as_deref(), Some("WD"));
        let mut d = device("disk5", "IODVDBlockStorageDevice");
        assert_eq!(disk_kind(&d), "optical");
        d.io_class = Some("IOBlockStorageDevice".into());
        d.medium = Some("Rotational".into());
        assert_eq!(disk_kind(&d), "hdd");
        d.interconnect = Some("Secure Digital".into());
        assert_eq!(disk_kind(&d), "sd");
    }

    #[test]
    fn interfaces_get_their_kind_port_and_addresses() {
        let text = "en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500\n\tether AA:BB:CC:DD:EE:FF\n\tstatus: active\n\ttype: Wi-Fi\n\
bridge100: flags=8863<UP,BROADCAST,RUNNING> mtu 1500\n\tmember: vmenet0 flags=3<LEARNING,DISCOVER>\n\tdesc: com.apple.NetworkSharing\n\tstatus: active\n\
utun4: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1280\n\txflags=10004<NOAUTONX,IS_VPN>\n\tagent domain:NetworkExtension type:VPN flags:0x3 desc:\"VPN: Work VPN\"\n";
        let ifaces = super::super::parse_ifconfig(text);
        assert_eq!(ifaces["en0"].mac.as_deref(), Some("aa:bb:cc:dd:ee:ff"));
        assert_eq!(ifaces["bridge100"].members, ["vmenet0"]);
        assert_eq!(ifaces["utun4"].vpn_name.as_deref(), Some("Work VPN"));
        let services = vec![("en0".to_string(), "Wi-Fi".to_string())];
        let mut addrs = Addresses::new();
        addrs.insert("en0".into(), (vec!["192.168.1.5".into()], vec!["fe80::1".into()]));
        let nics = build_nic_inventory(&ifaces, Some(&services), &addrs);
        assert_eq!(nics[0], json!({"id": "en0", "kind": "wireless", "deviceName": "Wi-Fi", "mac": "aa:bb:cc:dd:ee:ff", "ipv4": ["192.168.1.5"], "ipv6": ["fe80::1"]}));
        let by = |id: &str| nics.iter().find(|n| n["id"] == id).unwrap().clone();
        assert_eq!((by("bridge100")["kind"].clone(), by("bridge100")["deviceName"].clone()), (json!("bridge"), json!("Network Sharing")));
        assert_eq!((by("utun4")["kind"].clone(), by("utun4")["deviceName"].clone()), (json!("vpn"), json!("Work VPN")));
    }

    #[test]
    fn gpus_take_metal_and_cores_from_system_profiler() {
        let sp = parse_sp_displays(r#"{"SPDisplaysDataType":[{"_name":"kHW_AppleM1MaxItem","sppci_model":"Apple M1 Max","sppci_cores":"32","spdisplays_mtlgpufamilysupport":"spdisplays_metal3"}]}"#);
        assert_eq!(sp, vec![SpDisplaysGpu { name: "Apple M1 Max".into(), metal_version: Some("Metal 3".into()), core_count: Some(32.0) }]);
        let a = Accelerator { id: "agxg13x-0".into(), name: "Apple M1 Max".into(), vendor: Some("Apple".into()), driver: Some("AGXG13X".into()), ..Default::default() };
        assert_eq!(to_gpu_info(&a, 1, &sp), json!({"id": "agxg13x-0", "name": "Apple M1 Max", "vendor": "Apple", "driver": "AGXG13X", "coreCount": 32, "metalVersion": "Metal 3"}));
        assert!(parse_sp_displays("not json").is_empty());
    }

    #[test]
    fn memory_in_both_shapes() {
        let unified = parse_sp_memory(r#"{"SPMemoryDataType":[{"SPMemoryDataType":"32 GB","dimm_manufacturer":"Micron","dimm_type":"LPDDR5"}]}"#).unwrap();
        assert_eq!(unified, json!({"unified": true, "devices": [{"locator": "Unified memory", "sizeBytes": 34359738368u64, "ramType": "LPDDR5", "manufacturer": "Micron"}]}));
        let slots = parse_sp_memory(r#"{"SPMemoryDataType":[{"_name":"Memory Slots","_items":[
            {"_name":"BANK 0/DIMM0","dimm_size":"8 GB","dimm_speed":"2667 MHz","dimm_type":"DDR4","dimm_manufacturer":"0x80CE"},
            {"_name":"BANK 1/DIMM0","dimm_size":"empty"}]}]}"#).unwrap();
        assert_eq!(slots["slotsTotal"], 2);
        assert_eq!(slots["devices"], json!([{"locator": "BANK 0/DIMM0", "sizeBytes": 8589934592u64, "ramType": "DDR4", "speedMts": 2667, "manufacturer": "Samsung"}]));
        assert_eq!(parse_sp_memory("{}"), None);
    }

    struct Table(HashMap<&'static str, f64>, HashMap<&'static str, &'static str>);
    impl Kernel for Table {
        fn number(&self, n: &str) -> Option<f64> {
            self.0.get(n).copied()
        }
        fn string(&self, n: &str) -> Option<String> {
            self.1.get(n).map(|s| s.to_string())
        }
        fn bytes(&self, _: &str) -> Option<Vec<u8>> {
            None
        }
    }

    #[test]
    fn cpu_info_on_apple_silicon() {
        let numbers = HashMap::from([
            ("hw.physicalcpu", 10.0),
            ("hw.logicalcpu", 10.0),
            ("hw.optional.arm64", 1.0),
            ("hw.nperflevels", 2.0),
            ("hw.perflevel0.physicalcpu", 8.0),
            ("hw.perflevel0.logicalcpu", 8.0),
            ("hw.perflevel0.l1icachesize", 196608.0),
            ("hw.perflevel0.l1dcachesize", 131072.0),
            ("hw.perflevel0.l2cachesize", 12582912.0),
            ("hw.perflevel0.cpusperl2", 4.0),
            ("hw.perflevel1.physicalcpu", 2.0),
            ("hw.perflevel1.logicalcpu", 2.0),
            ("hw.perflevel1.l1icachesize", 131072.0),
            ("hw.perflevel1.l1dcachesize", 65536.0),
            ("hw.perflevel1.l2cachesize", 4194304.0),
            ("hw.perflevel1.cpusperl2", 2.0),
            ("kern.hv_support", 1.0),
            ("kern.hv_vmm_present", 0.0),
        ]);
        let strings = HashMap::from([("machdep.cpu.brand_string", "Apple M1 Max"), ("hw.perflevel0.name", "Performance"), ("hw.perflevel1.name", "Efficiency")]);
        let info = read_cpu_info(&Table(numbers, strings), Some(3228.0)).unwrap();
        assert_eq!(
            info,
            json!({"name": "Apple M1 Max", "sockets": 1, "physicalCores": 10, "logicalCores": 10, "performanceCores": 8, "efficiencyCores": 2,
                   "maxMHz": 3228, "virtualization": "Apple Hypervisor", "isVirtualMachine": false,
                   "l1CacheBytes": 8 * (196608 + 131072) + 2 * (131072 + 65536), "l2CacheBytes": 2 * 12582912 + 4194304})
        );
        let t = super::super::sensors::DvfsTables { ecpu_mhz: vec![600.0, 2064.0], pcpu_mhz: vec![600.0, 3228.0], gpu_mhz: vec![] };
        assert_eq!(max_cpu_mhz(Some(&t)), Some(3228.0));
        assert_eq!(read_cpu_info(&Table(HashMap::new(), HashMap::new()), None), None);
    }
}
