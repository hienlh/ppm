//! The Apps page on macOS (`apps-darwin.ts`): which applications run and which pids are theirs. An app is an
//! application bundle, and a process belongs to the bundle its executable runs from, so nothing is matched by name: an
//! Electron app's renderers run from inside the app's own bundle and fold into it. Five rules decide which bundle is the
//! app and whether it lists (see `bundles_of`, `app_of`, `is_listable` and `collect_apps`).
//!
//! Info.plists are read in-process in either format (`plist-binary.ts` for `bplist00`) and cached against their mtime
//! and size. Icons are the bundle's `.icns` converted by `sips` to a 64 px PNG under `<home>/app-icons/`
//! (`app-icons-darwin.ts`), once per icon file.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::darwin_plist::Plist;

/// An Info.plist is a few KB; one this size is not worth parsing every tick.
pub(crate) const MAX_INFO_PLIST_BYTES: u64 = 1024 * 1024;
pub(crate) const ICON_PX: u32 = 64;

// ---- binary plists (`plist-binary.ts`)

const MAGIC: &[u8; 8] = b"bplist00";
const TRAILER_BYTES: usize = 32;
use crate::darwin_plist::MAX_PLIST_DEPTH as MAX_DEPTH;
/// Values the parsed tree may hold. An object is read once, but every reference to it is a copy of its tree, so
/// arrays naming the next one twice would unfold to 2^depth values from a few hundred bytes; an Info.plist holds a
/// few thousand.
const MAX_NODES: usize = 100_000;
const CF_EPOCH_SECONDS: f64 = 978_307_200.0;

/// A plist file in either format: binary by its magic, XML otherwise.
pub(crate) fn parse_plist_bytes(bytes: &[u8]) -> Option<Plist> {
    if bytes.starts_with(MAGIC) {
        parse_plist_binary(bytes)
    } else {
        crate::darwin_plist::parse_plist_xml(&String::from_utf8_lossy(bytes))
    }
}

/// A valid object with no value of its own (null, fill) is `None` inside `Some`; a malformed file is `Err`.
type Parsed = Option<Plist>;

struct Reader<'a> {
    b: &'a [u8],
    limit: usize,
    offset_size: usize,
    ref_size: usize,
    count: usize,
    table_at: usize,
    /// Each object read, with the number of values its tree holds.
    done: HashMap<usize, (Parsed, usize)>,
    reading: HashSet<usize>,
}

struct Malformed;

/// None of the file is trusted: every offset and count is checked, a reference back to an object still being read is
/// a cycle, each object is read once, and a tree that would hold more than `MAX_NODES` values is refused.
pub(crate) fn parse_plist_binary(b: &[u8]) -> Option<Plist> {
    if b.len() < MAGIC.len() + TRAILER_BYTES || !b.starts_with(MAGIC) {
        return None;
    }
    let t = b.len() - TRAILER_BYTES;
    let be = |at: usize, w: usize| b[at..at + w].iter().fold(0u128, |n, x| n * 256 + *x as u128);
    let (offset_size, ref_size) = (b[t + 6] as usize, b[t + 7] as usize);
    let (count, top, table_at) = (be(t + 8, 8), be(t + 16, 8), be(t + 24, 8));
    let widths = [1, 2, 4, 8];
    if !widths.contains(&offset_size) || !widths.contains(&ref_size) || count < 1 || top >= count {
        return None;
    }
    let (count, top, table_at) = (usize::try_from(count).ok()?, usize::try_from(top).ok()?, usize::try_from(table_at).ok()?);
    if table_at < MAGIC.len() || table_at.checked_add(count.checked_mul(offset_size)?)? > t {
        return None;
    }
    let mut r = Reader { b, limit: t, offset_size, ref_size, count, table_at, done: HashMap::new(), reading: HashSet::new() };
    r.object(top, 0).ok().and_then(|(v, _)| v)
}

impl Reader<'_> {
    fn span(&self, at: usize, w: usize) -> Result<(), Malformed> {
        if at.checked_add(w).is_some_and(|e| e <= self.b.len()) { Ok(()) } else { Err(Malformed) }
    }
    fn end(&self, start: usize, n: usize) -> Result<usize, Malformed> {
        start.checked_add(n).filter(|e| *e <= self.limit).ok_or(Malformed)
    }
    fn uint(&self, at: usize, w: usize) -> Result<u64, Malformed> {
        self.span(at, w)?;
        if w > 8 {
            return Err(Malformed);
        }
        Ok(self.b[at..at + w].iter().fold(0u64, |n, x| n << 8 | *x as u64))
    }
    /// 1, 2 and 4 bytes are unsigned and 8 signed; 16 carry an unsigned 64-bit value in their low half.
    fn int(&self, at: usize, info: u8) -> Result<f64, Malformed> {
        match info {
            0..=2 => Ok(self.uint(at, 1 << info)? as f64),
            3 => Ok(self.uint(at, 8)? as i64 as f64),
            4 => {
                self.span(at, 16)?;
                Ok(self.uint(at + 8, 8)? as f64)
            }
            _ => Err(Malformed),
        }
    }
    fn float(&self, at: usize, w: usize) -> Result<f64, Malformed> {
        self.span(at, w)?;
        let v = if w == 4 {
            f32::from_be_bytes(self.b[at..at + 4].try_into().unwrap()) as f64
        } else {
            f64::from_be_bytes(self.b[at..at + 8].try_into().unwrap())
        };
        if v.is_finite() { Ok(v) } else { Err(Malformed) }
    }
    /// A count in the marker, or in the integer object after it when the marker says 0xF.
    fn length(&self, at: usize, info: u8) -> Result<(usize, usize), Malformed> {
        if info != 0x0f {
            return Ok((info as usize, at + 1));
        }
        let m = *self.b.get(at + 1).ok_or(Malformed)?;
        if m >> 4 != 0x1 {
            return Err(Malformed);
        }
        let n = self.int(at + 2, m & 0x0f)?;
        if !(n >= 0.0 && n <= 9_007_199_254_740_991.0) {
            return Err(Malformed);
        }
        Ok((n as usize, at + 2 + (1usize << (m & 0x0f))))
    }

    /// The object and the number of values its tree holds.
    fn object(&mut self, index: usize, depth: usize) -> Result<(Parsed, usize), Malformed> {
        if index >= self.count || depth > MAX_DEPTH {
            return Err(Malformed);
        }
        if let Some(v) = self.done.get(&index) {
            return Ok(v.clone());
        }
        if !self.reading.insert(index) {
            return Err(Malformed);
        }
        let at = self.uint(self.table_at + index * self.offset_size, self.offset_size)? as usize;
        let v = self.read(at, depth)?;
        self.reading.remove(&index);
        self.done.insert(index, v.clone());
        Ok(v)
    }

    /// `n` references, stopping before a copy would take the values past `MAX_NODES`.
    fn refs(&mut self, start: usize, n: usize, depth: usize, nodes: &mut usize) -> Result<Vec<Parsed>, Malformed> {
        let mut out = Vec::with_capacity(n.min(1024));
        for i in 0..n {
            let r = self.uint(start + i * self.ref_size, self.ref_size)? as usize;
            if let Some((_, size)) = self.done.get(&r) {
                if *nodes + size > MAX_NODES {
                    return Err(Malformed);
                }
            }
            let (v, size) = self.object(r, depth + 1)?;
            *nodes += size;
            if *nodes > MAX_NODES {
                return Err(Malformed);
            }
            out.push(v);
        }
        Ok(out)
    }

    fn read(&mut self, at: usize, depth: usize) -> Result<(Parsed, usize), Malformed> {
        if at < MAGIC.len() || at >= self.limit {
            return Err(Malformed);
        }
        let marker = self.b[at];
        let info = marker & 0x0f;
        let mut nodes = 1;
        let v = match marker >> 4 {
            0x0 => match marker {
                0x08 => Some(Plist::Bool(false)),
                0x09 => Some(Plist::Bool(true)),
                0x00 | 0x0f => None,
                _ => return Err(Malformed),
            },
            0x1 => Some(Plist::Num(self.int(at + 1, info)?)),
            0x2 => match info {
                2 => Some(Plist::Num(self.float(at + 1, 4)?)),
                3 => Some(Plist::Num(self.float(at + 1, 8)?)),
                _ => return Err(Malformed),
            },
            0x3 if marker == 0x33 => Some(Plist::Str(iso_date(self.float(at + 1, 8)?))),
            0x4 => {
                let (n, start) = self.length(at, info)?;
                Some(Plist::Data(self.b[start..self.end(start, n)?].to_vec()))
            }
            0x5 => {
                let (n, start) = self.length(at, info)?;
                // Latin-1, as the reference decodes it.
                Some(Plist::Str(self.b[start..self.end(start, n)?].iter().map(|c| *c as char).collect()))
            }
            0x6 => {
                let (n, start) = self.length(at, info)?;
                let end = self.end(start, n.checked_mul(2).ok_or(Malformed)?)?;
                let units: Vec<u16> = self.b[start..end].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                Some(Plist::Str(String::from_utf16_lossy(&units)))
            }
            0x8 => {
                self.end(at + 1, info as usize + 1)?;
                Some(Plist::Num(self.uint(at + 1, info as usize + 1)? as f64))
            }
            0xa | 0xc => {
                let (n, start) = self.length(at, info)?;
                self.end(start, n.checked_mul(self.ref_size).ok_or(Malformed)?)?;
                Some(Plist::Array(self.refs(start, n, depth, &mut nodes)?.into_iter().flatten().collect()))
            }
            0xd => {
                let (n, start) = self.length(at, info)?;
                self.end(start, n.checked_mul(2 * self.ref_size).ok_or(Malformed)?)?;
                let keys = self.refs(start, n, depth, &mut nodes)?;
                let values = self.refs(start + n * self.ref_size, n, depth, &mut nodes)?;
                let mut d = HashMap::new();
                for (k, v) in keys.into_iter().zip(values) {
                    let Some(Plist::Str(k)) = k else { return Err(Malformed) };
                    if let Some(v) = v {
                        d.insert(k, v);
                    }
                }
                Some(Plist::Dict(d))
            }
            _ => return Err(Malformed),
        };
        Ok((v, nodes))
    }
}

/// The form plutil writes in XML: `2026-09-30T12:00:00Z`, milliseconds only when present.
fn iso_date(cf_seconds: f64) -> String {
    let ms = ((cf_seconds + CF_EPOCH_SECONDS) * 1000.0).round() as i64;
    match chrono::DateTime::from_timestamp_millis(ms) {
        Some(t) if ms % 1000 == 0 => t.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        Some(t) => t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        None => String::new(),
    }
}

// ---- bundles

const SYSTEM_APP_DIRS: [&str; 4] = [
    "/System/Applications/",
    // Safari ships in a cryptex since macOS 13; it runs from the first path and its agents through the symlink.
    "/System/Volumes/Preboot/Cryptexes/App/System/Applications/",
    "/System/Cryptexes/App/System/Applications/",
    "/System/Library/CoreServices/Applications/",
];
const FINDER: &str = "/System/Library/CoreServices/Finder.app";

/// `/Applications/…` or `/Users/<name>/Applications/…` (and the same for `Library`).
fn under_home_or_root(path: &str, folder: &str) -> bool {
    if path.strip_prefix('/').is_some_and(|r| r.starts_with(&format!("{folder}/"))) {
        return true;
    }
    let Some(rest) = path.strip_prefix("/Users/") else { return false };
    let Some((user, rest)) = rest.split_once('/') else { return false };
    !user.is_empty() && rest.starts_with(&format!("{folder}/"))
}

/// The app bundles an executable runs from, outermost first, and whether it runs from an app extension inside one.
/// A bundle counts only where the path goes on into its `Contents`; a bundle inside a `.framework` is the framework's.
pub(crate) fn bundles_of(exe: &str) -> Option<(Vec<String>, bool)> {
    if !exe.starts_with('/') {
        return None;
    }
    let parts: Vec<&str> = exe.split('/').collect();
    let (mut apps, mut extension, mut in_framework) = (Vec::new(), false, false);
    for i in 1..parts.len().saturating_sub(1) {
        let name = parts[i].to_lowercase();
        if name.ends_with(".framework") {
            in_framework = true;
            continue;
        }
        if parts[i + 1] != "Contents" {
            continue;
        }
        if name.ends_with(".app") && !in_framework {
            apps.push(parts[..=i].join("/"));
        } else if name.ends_with(".appex") && !apps.is_empty() {
            extension = true;
        }
    }
    (!apps.is_empty()).then_some((apps, extension))
}

pub(crate) fn is_listable(bundle: &str, regular: bool) -> bool {
    if bundle == FINDER || SYSTEM_APP_DIRS.iter().any(|d| bundle.starts_with(d)) {
        return true;
    }
    if bundle.starts_with("/System/") {
        return false;
    }
    if under_home_or_root(bundle, "Applications") {
        return true;
    }
    if under_home_or_root(bundle, "Library") {
        return false;
    }
    // Downloads, a mounted disk image, an App Translocation copy: listed when it has a window to open.
    regular
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BundleInfo {
    pub id: String,
    pub name: String,
    /// Neither menu-bar-only (LSUIElement) nor faceless (LSBackgroundOnly).
    pub regular: bool,
    pub icon_file: Option<String>,
}

fn plist_text(v: Option<&Plist>) -> Option<String> {
    v.and_then(Plist::str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// `<true/>`, `<integer>1</integer>` or `<string>1</string>`.
fn flag(v: Option<&Plist>) -> bool {
    match v {
        Some(Plist::Str(s)) => matches!(s.trim().to_lowercase().as_str(), "1" | "yes" | "true"),
        Some(Plist::Bool(b)) => *b,
        Some(Plist::Num(n)) => *n == 1.0,
        _ => false,
    }
}

/// An Info.plist's view of its bundle, or `None` when it describes no app. The icon is the name as written, or with
/// `.icns` added when that is how it is stored; a name that would step out of Resources is refused.
pub(crate) fn bundle_info(bundle: &str, plist: Option<&Plist>, exists: &dyn Fn(&str) -> bool) -> Option<BundleInfo> {
    let plist = plist.filter(|p| p.dict().is_some())?;
    let id = plist_text(plist.get("CFBundleIdentifier"))?;
    let folder = bundle.rsplit('/').next().unwrap_or("");
    let folder = if folder.to_lowercase().ends_with(".app") { &folder[..folder.len() - 4] } else { folder };
    let icon_file = plist_text(plist.get("CFBundleIconFile")).filter(|d| !d.contains('/') && !d.contains("..")).and_then(|d| {
        let names = if d.to_lowercase().ends_with(".icns") { vec![d] } else { vec![d.clone(), format!("{d}.icns")] };
        names.into_iter().find(|n| exists(&format!("{bundle}/Contents/Resources/{n}")))
    });
    Some(BundleInfo {
        id,
        name: plist_text(plist.get("CFBundleDisplayName")).or_else(|| plist_text(plist.get("CFBundleName"))).unwrap_or_else(|| folder.to_string()),
        regular: !flag(plist.get("LSUIElement")) && !flag(plist.get("LSBackgroundOnly")),
        icon_file,
    })
}

/// The innermost regular app of the chain, else the outermost that is an app at all.
fn app_of(chain: &[String], lookup: &mut dyn FnMut(&str) -> Option<BundleInfo>) -> Option<(String, BundleInfo)> {
    let mut outermost = None;
    for bundle in chain.iter().rev() {
        let Some(info) = lookup(bundle) else { continue };
        if info.regular {
            return Some((bundle.clone(), info));
        }
        outermost = Some((bundle.clone(), info));
    }
    outermost
}

pub(crate) struct AppProc {
    pub pid: i64,
    pub ppid: i64,
    pub exe_path: Option<String>,
}

/// Apps with at least one live process of their own, name-sorted, and where each listed app's icon is. Two copies of
/// one app are one app: the first copy seen gives the name and icon, and both copies' pids count. An app extension
/// never lists an app by itself.
pub(crate) fn collect_apps(processes: &[AppProc], lookup: &mut dyn FnMut(&str) -> Option<BundleInfo>) -> (Vec<Value>, HashMap<String, (String, String)>) {
    let mut order: Vec<String> = Vec::new();
    let mut found: HashMap<String, (String, BundleInfo, Vec<i64>, bool)> = HashMap::new();
    for p in processes {
        let Some((chain, extension)) = p.exe_path.as_deref().and_then(bundles_of) else { continue };
        let Some((bundle, info)) = app_of(&chain, lookup) else { continue };
        if !is_listable(&bundle, info.regular) {
            continue;
        }
        let entry = found.entry(info.id.clone()).or_insert_with(|| {
            order.push(info.id.clone());
            (bundle, info, Vec::new(), false)
        });
        entry.2.push(p.pid);
        entry.3 |= !extension;
    }
    let ppid_of: HashMap<i64, i64> = processes.iter().map(|p| (p.pid, p.ppid)).collect();
    let mut apps = Vec::new();
    let mut icons = HashMap::new();
    for id in order {
        let (bundle, info, pids, own) = &found[&id];
        if !own {
            continue;
        }
        let roots = crate::metrics_full::linux_collect::primary_pids(pids, &ppid_of);
        apps.push((info.name.clone(), json!({"id": id, "name": info.name, "icon": info.icon_file, "pids": roots})));
        if let Some(icon) = &info.icon_file {
            icons.insert(id.clone(), (bundle.clone(), format!("{bundle}/Contents/Resources/{icon}")));
        }
    }
    // `localeCompare`: case folded first.
    apps.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then_with(|| a.0.cmp(&b.0)));
    (apps.into_iter().map(|(_, v)| v).collect(), icons)
}

/// Every file of one bundle's icon starts with this, which is how its older PNGs are found.
pub(crate) fn bundle_icon_prefix(bundle: &str) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(bundle.as_bytes());
    format!("{}-", digest.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>())
}

pub(crate) fn icon_cache_name(bundle: &str, icon_mtime_ms: i64) -> String {
    format!("{}{icon_mtime_ms}.png", bundle_icon_prefix(bundle))
}

#[cfg(target_os = "macos")]
pub(crate) mod native {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::{Duration, UNIX_EPOCH};

    fn file_stat(path: &str) -> Option<(i64, u64)> {
        let m = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
        let mtime = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as i64;
        Some((mtime, m.len()))
    }

    #[derive(Default)]
    struct State {
        /// Bundle → (mtime, size, info) of its Info.plist as last read; only the bundles the last tick met are kept.
        plists: HashMap<String, (i64, u64, Option<BundleInfo>)>,
        icons: HashMap<String, (String, String)>,
        /// Icons `sips` could not read; an update changes the mtime and so the file asked for.
        unreadable: HashSet<String>,
    }
    static STATE: Mutex<Option<State>> = Mutex::new(None);

    /// One tick's apps from the tick's processes.
    pub(crate) fn collect(processes: &[AppProc]) -> Vec<Value> {
        let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let state = guard.get_or_insert_with(State::default);
        let mut next = HashMap::new();
        let mut seen: HashMap<String, Option<BundleInfo>> = HashMap::new();
        let previous = std::mem::take(&mut state.plists);
        let (apps, icons) = collect_apps(processes, &mut |bundle| {
            if let Some(v) = seen.get(bundle) {
                return v.clone();
            }
            let path = format!("{bundle}/Contents/Info.plist");
            let info = file_stat(&path).and_then(|(mtime, size)| {
                let cached = previous.get(bundle).filter(|(m, s, _)| *m == mtime && *s == size).map(|c| c.2.clone());
                let info = cached.unwrap_or_else(|| {
                    let bytes = (size <= MAX_INFO_PLIST_BYTES).then(|| std::fs::read(&path).ok()).flatten();
                    bytes.and_then(|b| bundle_info(bundle, parse_plist_bytes(&b).as_ref(), &|p| file_stat(p).is_some()))
                });
                next.insert(bundle.to_string(), (mtime, size, info.clone()));
                info
            });
            seen.insert(bundle.to_string(), info.clone());
            info
        });
        state.plists = next;
        state.icons = icons;
        apps
    }

    /// The PNG of an app the last tick listed, converting its icon on first use; nothing else can be asked for.
    pub(crate) fn icon_png(app_id: &str, home: &Path) -> Option<PathBuf> {
        if app_id.is_empty() || app_id.contains('/') || app_id.contains("..") {
            return None;
        }
        let (bundle, icon_path) = {
            let guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref()?.icons.get(app_id)?.clone()
        };
        let (mtime, _) = file_stat(&icon_path)?;
        let dir = home.join("app-icons");
        let target = dir.join(icon_cache_name(&bundle, mtime));
        if target.is_file() {
            return Some(target);
        }
        let key = target.to_string_lossy().into_owned();
        if STATE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.unreadable.contains(&key)) {
            return None;
        }
        let prefix = bundle_icon_prefix(&bundle);
        // Named like the bundle's PNGs, so one a crash left behind is cleaned up with them.
        let temp = dir.join(format!("{prefix}tmp-{}-{}.png", std::process::id(), mtime));
        std::fs::create_dir_all(&dir).ok()?;
        let px = ICON_PX.to_string();
        let ok = super::super::native::run(
            &["sips", "-s", "format", "png", "-Z", &px, &icon_path, "--out", &temp.to_string_lossy()],
            Duration::from_secs(10),
        )
        .is_some()
            && temp.is_file();
        if !ok {
            let _ = std::fs::remove_file(&temp);
            if let Some(s) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                s.unreadable.insert(key);
            }
            return None;
        }
        std::fs::rename(&temp, &target).ok()?;
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                if e.file_name().to_string_lossy().starts_with(&prefix) && e.path() != target {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bplist00 by hand: objects, an offset table and the trailer.
    fn bplist(objects: &[Vec<u8>], top: u64) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        let mut offsets = Vec::new();
        for o in objects {
            offsets.push(out.len() as u8);
            out.extend(o);
        }
        let table_at = out.len() as u64;
        out.extend(&offsets);
        out.extend([0u8; 6]);
        out.push(1); // offset size
        out.push(1); // ref size
        out.extend((objects.len() as u64).to_be_bytes());
        out.extend(top.to_be_bytes());
        out.extend(table_at.to_be_bytes());
        out
    }

    fn ascii(s: &str) -> Vec<u8> {
        // Fifteen bytes and more: the marker says 0xF and an integer object carries the length.
        let mut v = if s.len() < 15 { vec![0x50 | s.len() as u8] } else { vec![0x5f, 0x10, s.len() as u8] };
        v.extend(s.as_bytes());
        v
    }

    #[test]
    fn a_tree_that_unfolds_past_the_budget_is_refused() {
        // Object k is [k+1, k+1]: forty levels in ~200 bytes would unfold to 2^40 values.
        let deep = 40;
        let mut objects: Vec<Vec<u8>> = (0..deep).map(|k| vec![0xa2, k as u8 + 1, k as u8 + 1]).collect();
        objects.push(vec![0x09]);
        let started = std::time::Instant::now();
        assert_eq!(parse_plist_binary(&bplist(&objects, 0)), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "refused at once, not after unfolding");

        // Shared objects within the budget still read: 2^10 copies of `true`.
        let mut small: Vec<Vec<u8>> = (0..10).map(|k| vec![0xa2, k as u8 + 1, k as u8 + 1]).collect();
        small.push(vec![0x09]);
        let mut leaf = parse_plist_binary(&bplist(&small, 0)).unwrap();
        for _ in 0..10 {
            let Plist::Array(items) = leaf else { panic!("an array") };
            assert_eq!(items.len(), 2);
            leaf = items.into_iter().next().unwrap();
        }
        assert_eq!(leaf, Plist::Bool(true));
    }

    #[test]
    fn binary_plists_read_like_xml_ones() {
        let objects = vec![
            vec![0xd4, 1, 2, 3, 4, 5, 6, 7, 8], // dict of 4: keys 1-4, values 5-8
            ascii("CFBundleIdentifier"),
            ascii("CFBundleName"),
            ascii("LSUIElement"),
            ascii("Count"),
            ascii("com.apple.Safari"),
            vec![0x62, 0x00, 0x53, 0x00, 0xe1], // UTF-16BE "Sá"
            vec![0x09],
            vec![0x11, 0x01, 0x00], // 256
        ];
        let p = parse_plist_binary(&bplist(&objects, 0)).unwrap();
        assert_eq!(p.get("CFBundleIdentifier").and_then(Plist::str), Some("com.apple.Safari"));
        assert_eq!(p.get("CFBundleName").and_then(Plist::str), Some("Sá"));
        assert_eq!(p.get("LSUIElement").and_then(Plist::bool), Some(true));
        assert_eq!(p.get("Count").and_then(Plist::num), Some(256.0));
        assert_eq!(parse_plist_bytes(&bplist(&objects, 0)), Some(p));

        let cycle = vec![vec![0xa1, 0]];
        assert_eq!(parse_plist_binary(&bplist(&cycle, 0)), None, "an array holding itself is a cycle");
        let mut truncated = bplist(&objects, 0);
        let n = truncated.len();
        truncated[n - 9] = 200; // the root names an object that does not exist
        assert_eq!(parse_plist_binary(&truncated), None);
        assert_eq!(parse_plist_binary(b"bplist00"), None);
        let date = vec![{
            let mut d = vec![0x33];
            d.extend(0.0f64.to_be_bytes());
            d
        }];
        assert_eq!(parse_plist_binary(&bplist(&date, 0)), Some(Plist::Str("2001-01-01T00:00:00Z".into())));
    }

    #[test]
    fn bundles_follow_the_five_rules() {
        let chrome_helper = "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Versions/1/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper";
        assert_eq!(bundles_of(chrome_helper), Some((vec!["/Applications/Google Chrome.app".to_string()], false)), "inside a framework is the framework's");
        let widget = "/System/Applications/Clock.app/Contents/PlugIns/WorldClockWidget.appex/Contents/MacOS/WorldClockWidget";
        assert_eq!(bundles_of(widget).map(|b| b.1), Some(true));
        assert_eq!(bundles_of("/Users/a/Foo.app/readme"), None, "no Contents, no bundle");
        assert_eq!(bundles_of("relative/Foo.app/Contents/MacOS/x"), None);
        assert!(is_listable("/System/Applications/Mail.app", false));
        assert!(is_listable(FINDER, false));
        assert!(!is_listable("/System/Library/CoreServices/Dock.app", true));
        assert!(is_listable("/Users/a/Applications/X.app", false));
        assert!(!is_listable("/Library/Application Support/X/Updater.app", true));
        assert!(is_listable("/Users/a/Downloads/X.app", true));
        assert!(!is_listable("/Users/a/Downloads/X.app", false));
    }

    fn info(id: &str, name: &str, regular: bool) -> Option<BundleInfo> {
        Some(BundleInfo { id: id.into(), name: name.into(), regular, icon_file: Some("AppIcon.icns".into()) })
    }

    #[test]
    fn processes_fold_into_their_app_and_extensions_need_their_app() {
        let procs = vec![
            AppProc { pid: 10, ppid: 1, exe_path: Some("/Applications/Slack.app/Contents/MacOS/Slack".into()) },
            AppProc { pid: 11, ppid: 10, exe_path: Some("/Applications/Slack.app/Contents/Frameworks/Slack Helper.app/Contents/MacOS/Slack Helper".into()) },
            AppProc { pid: 20, ppid: 1, exe_path: Some("/System/Applications/Clock.app/Contents/PlugIns/W.appex/Contents/MacOS/W".into()) },
            AppProc { pid: 30, ppid: 1, exe_path: Some("/Applications/Xcode.app/Contents/Developer/Applications/Simulator.app/Contents/MacOS/Simulator".into()) },
            AppProc { pid: 40, ppid: 1, exe_path: Some("/usr/bin/zsh".into()) },
        ];
        let mut lookup = |b: &str| match b {
            "/Applications/Slack.app" => info("com.tinyspeck.slackmacgap", "Slack", true),
            "/Applications/Slack.app/Contents/Frameworks/Slack Helper.app" => info("com.tinyspeck.slackmacgap.helper", "Slack Helper", false),
            "/System/Applications/Clock.app" => info("com.apple.clock", "Clock", true),
            "/Applications/Xcode.app" => info("com.apple.dt.Xcode", "Xcode", true),
            "/Applications/Xcode.app/Contents/Developer/Applications/Simulator.app" => info("com.apple.iphonesimulator", "Simulator", true),
            _ => None,
        };
        let (apps, icons) = collect_apps(&procs, &mut lookup);
        assert_eq!(
            apps,
            vec![
                json!({"id": "com.apple.iphonesimulator", "name": "Simulator", "icon": "AppIcon.icns", "pids": [30]}),
                json!({"id": "com.tinyspeck.slackmacgap", "name": "Slack", "icon": "AppIcon.icns", "pids": [10]}),
            ],
            "the helper folds into Slack; the widget alone lists no Clock; the innermost regular app wins"
        );
        assert_eq!(icons["com.tinyspeck.slackmacgap"].1, "/Applications/Slack.app/Contents/Resources/AppIcon.icns");
    }

    #[test]
    fn bundle_info_reads_names_flags_and_the_icon_file() {
        let plist = crate::darwin_plist::parse_plist_xml(
            "<plist><dict><key>CFBundleIdentifier</key><string>a.b</string><key>LSUIElement</key><string>1</string><key>CFBundleIconFile</key><string>AppIcon</string></dict></plist>",
        );
        let exists = |p: &str| p == "/Applications/Foo.app/Contents/Resources/AppIcon.icns";
        let i = bundle_info("/Applications/Foo.app", plist.as_ref(), &exists).unwrap();
        assert_eq!(i, BundleInfo { id: "a.b".into(), name: "Foo".into(), regular: false, icon_file: Some("AppIcon.icns".into()) });
        let evil = crate::darwin_plist::parse_plist_xml("<plist><dict><key>CFBundleIdentifier</key><string>a</string><key>CFBundleIconFile</key><string>../../x</string></dict></plist>");
        assert_eq!(bundle_info("/A.app", evil.as_ref(), &|_| true).unwrap().icon_file, None);
        assert_eq!(bundle_info("/A.app", None, &|_| true), None);
        assert!(icon_cache_name("/A.app", 5).ends_with("-5.png"));
        assert_eq!(bundle_icon_prefix("/A.app").len(), 17);
    }
}
