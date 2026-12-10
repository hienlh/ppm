//! Memory monitoring and diagnostics for long-lived PPM processes (`memory-diagnostics*.ts`
//! and `memory-watchdog.ts` in TS `b22b8718`).
//!
//! - **Always on (watchdog):** reads native memory + descendant tree every 60 s, emits a
//!   `[mem]` summary line after the 1-minute baseline and every 30 minutes thereafter (`WARN`
//!   on >= 1024 MB private-memory growth), plus one-shot `WARN` alerts when self or children
//!   private memory crosses configured thresholds.
//! - **Opt-in (`PPM_MEM_DIAG=1`):** appends detailed JSON lines to `<home>/mem-diag.log`
//!   (rotated to `.1` past 50 MiB), matching the exact fields parsed by `assistant/system_tools.rs`.
use crate::Server;
use axum::{extract::Request, middleware::Next, response::Response};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MB: u64 = 1024 * 1024;
const WATCH_INTERVAL_MS: u64 = 60_000;
const SUMMARY_INTERVAL_MS: u64 = 30 * 60_000;
const FAST_GROWTH_MB: i64 = 1024;
const SELF_ALERT_MB: [u64; 5] = [2048, 4096, 8192, 16384, 32768];
const CHILDREN_ALERT_MB: [u64; 4] = [8192, 16384, 24576, 32768];
const PRIVATE_ALERT_THRESHOLDS_MB: [u64; 6] = [2048, 4096, 8192, 16384, 24576, 32768];
const MAX_LOG_BYTES: u64 = 50 * MB;
const MAX_REQUEST_KEYS: usize = 500;
const MAX_ROUTE_SEGMENTS: usize = 4;

const NAME_BEFORE: &[&str] = &[
    "project",
    "projects",
    "session",
    "sessions",
    "content",
    "grid-export",
    "whep",
    "designs",
    "accounts",
    "connections",
    "extensions",
];

#[cfg(target_os = "linux")]
const CLI_SHELLS: &[&str] = &["bash", "sh", "zsh", "powershell", "pwsh", "conhost", "git"];
#[cfg(target_os = "linux")]
const AI_CLIS: &[&str] = &["claude", "codex"];

// ---------------------------------------------------------------------------
// Native process memory (`memory-diagnostics-native.ts`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NativeMemory {
    pub rss_mb: Option<u64>,
    pub private_mb: Option<u64>,
    pub peak_rss_mb: Option<u64>,
    pub virtual_mb: Option<u64>,
    pub threads: Option<u64>,
    pub handles: Option<u64>,
}

/// Parse the `kB` / `Threads` lines of Linux `/proc/<pid>/status`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_proc_status(text: &str) -> NativeMemory {
    let kb = |prefix: &str| -> Option<u64> {
        text.lines().find_map(|line| {
            let rest = line.strip_prefix(prefix)?;
            let mut parts = rest.split_whitespace();
            let val = parts.next()?.parse::<u64>().ok()?;
            (parts.next() == Some("kB")).then_some(val)
        })
    };
    let round_mb = |kib: u64| (kib + 512) / 1024;
    let anon = kb("RssAnon:");
    let swap = kb("VmSwap:");
    let rss = kb("VmRSS:");
    let hwm = kb("VmHWM:");
    let size = kb("VmSize:");
    let threads = text.lines().find_map(|line| {
        line.strip_prefix("Threads:")?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
    });
    NativeMemory {
        rss_mb: rss.map(round_mb),
        private_mb: anon.map(|a| round_mb(a.saturating_add(swap.unwrap_or(0)))),
        peak_rss_mb: hwm.map(round_mb),
        virtual_mb: size.map(round_mb),
        threads,
        handles: None,
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn read_native_memory() -> NativeMemory {
    let mut out = fs::read_to_string("/proc/self/status")
        .map(|s| parse_proc_status(&s))
        .unwrap_or_default();
    if let Ok(rd) = fs::read_dir("/proc/self/fd") {
        out.handles = Some(rd.count() as u64);
    }
    out
}

#[cfg(windows)]
pub(crate) fn read_native_memory() -> NativeMemory {
    #[repr(C)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }
    extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
        fn GetProcessHandleCount(process: *mut core::ffi::c_void, count: *mut u32) -> i32;
    }
    let mut out = NativeMemory::default();
    let round_mb = |bytes: usize| ((bytes as u64).saturating_add(MB / 2)) / MB;
    unsafe {
        let handle = GetCurrentProcess();
        let mut counters: ProcessMemoryCountersEx = core::mem::zeroed();
        counters.cb = core::mem::size_of::<ProcessMemoryCountersEx>() as u32;
        if K32GetProcessMemoryInfo(handle, &mut counters, counters.cb) != 0 {
            out.rss_mb = Some(round_mb(counters.working_set_size));
            out.peak_rss_mb = Some(round_mb(counters.peak_working_set_size));
            out.private_mb = Some(round_mb(counters.private_usage));
        }
        let mut handle_count: u32 = 0;
        if GetProcessHandleCount(handle, &mut handle_count) != 0 {
            out.handles = Some(handle_count as u64);
        }
    }
    out
}

#[cfg(not(any(target_os = "linux", windows)))]
pub(crate) fn read_native_memory() -> NativeMemory {
    NativeMemory::default()
}

// ---------------------------------------------------------------------------
// Descendant process tree summary (`memory-watchdog.ts` + `memory-diagnostics-spawns.ts`)
// ---------------------------------------------------------------------------

/// Extracts a chat session UUID after `--resume` or `--session-id` (both `=` and two-token forms).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn session_of(argv: &[String]) -> Option<String> {
    static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap()
    });
    for (i, a) in argv.iter().enumerate() {
        for flag in ["--resume", "--session-id"] {
            let val = if a == flag {
                argv.get(i + 1).map(String::as_str)
            } else {
                a.strip_prefix(&format!("{flag}="))
            };
            if let Some(v) = val.filter(|v| UUID_RE.is_match(v)) {
                return Some(v.to_owned());
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub(crate) struct ChildBranch {
    pub pid: u32,
    pub name: String,
    pub session: Option<String>,
    pub own_mb: u64,
    pub tree_mb: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct TreeSummary {
    pub count: usize,
    pub private_mb: u64,
    pub by_name: HashMap<String, (usize, u64)>,
    pub branches: Vec<ChildBranch>,
    pub mcp_servers: usize,
    /// The chats' commands by their slices, already described (`describe_chats`); they are not in the counts
    /// above, which follow the process tree minus every process inside a chat's slice (ppm/107).
    pub chats: Option<String>,
}

impl TreeSummary {
    fn to_json(&self) -> Value {
        let mut by_name = Map::new();
        for (k, (n, mb)) in &self.by_name {
            by_name.insert(k.clone(), json!({ "n": n, "mb": mb }));
        }
        let branches: Vec<Value> = self
            .branches
            .iter()
            .map(|b| {
                let mut m = Map::new();
                m.insert("pid".into(), json!(b.pid));
                m.insert("name".into(), json!(b.name));
                if let Some(ref s) = b.session {
                    m.insert("session".into(), json!(s));
                }
                m.insert("ownMB".into(), json!(b.own_mb));
                m.insert("treeMB".into(), json!(b.tree_mb));
                Value::Object(m)
            })
            .collect();
        json!({
            "count": self.count,
            "privateMB": self.private_mb,
            "byName": by_name,
            "branches": branches,
            "mcpServers": self.mcp_servers,
        })
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn summarize_descendants(root_pid: u32, limit: usize) -> Option<TreeSummary> {
    struct ProcRow {
        pid: u32,
        ppid: u32,
        name: String,
        private_mb: u64,
        session: Option<String>,
    }
    let rd = fs::read_dir("/proc").ok()?;
    let mut by_ppid: HashMap<u32, Vec<ProcRow>> = HashMap::new();
    for entry in rd.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        let comm = stat[open + 1..close].to_owned();
        let after = stat.get(close + 2..)?;
        let Some(ppid) = after
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let private_mb = fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|s| parse_proc_status(&s).private_mb)
            .unwrap_or(0);
        let session = if ppid == root_pid {
            fs::read(format!("/proc/{pid}/cmdline"))
                .ok()
                .and_then(|raw| {
                    let argv: Vec<String> = raw
                        .split(|&b| b == 0)
                        .filter(|s| !s.is_empty())
                        .map(|s| String::from_utf8_lossy(s).into_owned())
                        .collect();
                    session_of(&argv)
                })
        } else {
            None
        };
        by_ppid.entry(ppid).or_default().push(ProcRow {
            pid,
            ppid,
            name: comm,
            private_mb,
            session,
        });
    }

    // BFS from root_pid recording (depth, branch_pid).
    struct Desc {
        pid: u32,
        ppid: u32,
        depth: usize,
        branch_pid: u32,
        name: String,
        private_mb: u64,
        session: Option<String>,
    }
    let mut all = Vec::new();
    let mut queue = std::collections::VecDeque::new();
    let mut visited = HashSet::new();
    visited.insert(root_pid);
    if let Some(children) = by_ppid.remove(&root_pid) {
        for c in children {
            if visited.insert(c.pid) {
                let bp = c.pid;
                queue.push_back((c, 1usize, bp));
            }
        }
    }
    while let Some((row, depth, branch_pid)) = queue.pop_front() {
        let pid = row.pid;
        // A chat's command or MCP server is charged to its chat's slice (`chats`), not to the SDK host or CLI
        // that started it: summing it here once named "bun" as the process behind 57 GB of a chat's jest.
        let in_chat = fs::read_to_string(format!("/proc/{pid}/cgroup"))
            .ok()
            .and_then(|t| t.lines().find_map(|l| l.strip_prefix("0::").map(str::to_owned)))
            .is_some_and(|cg| crate::chat_session_processes::is_chat_command_cgroup(&cg));
        all.push(Desc {
            pid,
            ppid: row.ppid,
            depth,
            branch_pid,
            name: row.name,
            private_mb: if in_chat { 0 } else { row.private_mb },
            session: row.session,
        });
        if let Some(children) = by_ppid.remove(&pid) {
            for c in children {
                if visited.insert(c.pid) {
                    queue.push_back((c, depth + 1, branch_pid));
                }
            }
        }
    }

    let cli_pids: HashSet<u32> = all
        .iter()
        .filter(|d| d.depth == 1 && AI_CLIS.contains(&d.name.as_str()))
        .map(|d| d.pid)
        .collect();
    let mut by_name: HashMap<String, (usize, u64)> = HashMap::new();
    let mut branches: HashMap<u32, ChildBranch> = HashMap::new();
    let mut private_mb = 0u64;
    let mut mcp_servers = 0usize;

    for d in &all {
        if d.depth == 2 && cli_pids.contains(&d.ppid) && !CLI_SHELLS.contains(&d.name.as_str()) {
            mcp_servers += 1;
        }
        private_mb = private_mb.saturating_add(d.private_mb);
        let e = by_name.entry(d.name.clone()).or_insert((0, 0));
        e.0 += 1;
        e.1 = e.1.saturating_add(d.private_mb);
        if d.depth == 1 {
            branches.insert(
                d.pid,
                ChildBranch {
                    pid: d.pid,
                    name: d.name.clone(),
                    session: d.session.clone(),
                    own_mb: d.private_mb,
                    tree_mb: 0,
                },
            );
        }
    }
    for d in &all {
        if let Some(b) = branches.get_mut(&d.branch_pid) {
            b.tree_mb = b.tree_mb.saturating_add(d.private_mb);
        }
    }
    let mut branch_list: Vec<ChildBranch> = branches.into_values().collect();
    branch_list.sort_by(|a, b| b.tree_mb.cmp(&a.tree_mb).then_with(|| a.pid.cmp(&b.pid)));
    branch_list.truncate(limit);

    Some(TreeSummary {
        count: all.len(),
        private_mb,
        by_name,
        branches: branch_list,
        mcp_servers,
        chats: None,
    })
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn summarize_descendants(_root_pid: u32, _limit: usize) -> Option<TreeSummary> {
    None
}

pub(crate) fn describe_tree(tree: Option<&TreeSummary>) -> String {
    let Some(t) = tree else {
        return "children unreadable".into();
    };
    if t.count == 0 {
        return "no children".into();
    }
    let mut names: Vec<(&String, &(usize, u64))> = t.by_name.iter().collect();
    names.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then_with(|| a.0.cmp(b.0)));
    let names_str = names
        .into_iter()
        .take(6)
        .map(|(name, (n, mb))| {
            if *n > 1 {
                format!("{name} x{n} {mb}MB")
            } else {
                format!("{name} {mb}MB")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let biggest = t
        .branches
        .iter()
        .take(5)
        .map(|b| {
            let who = match b.session.as_deref() {
                Some(s) => format!("session={}", &s[..s.len().min(8)]),
                None => b.name.clone(),
            };
            let own = if b.tree_mb != b.own_mb {
                format!(" (own {}MB)", b.own_mb)
            } else {
                String::new()
            };
            format!("{} pid={} {} {}MB{own}", b.name, b.pid, who, b.tree_mb)
        })
        .collect::<Vec<_>>()
        .join("; ");
    let chats = t.chats.as_deref().map(|c| format!(" | {c}")).unwrap_or_default();
    format!(
        "children {} = {}MB [{names_str}] biggest: {biggest}{chats}",
        t.count, t.private_mb
    )
}

/// `chats 3 = 31234MB biggest: "Fix the API" (nxsys, bf0f588d) 29000MB in `npx jest` (node 28000 MB) [ppmcmd-…]; …`
/// for the populated chat slices, largest first. `labels` names a session as `chat_label` does.
pub(crate) fn describe_chats(
    usage: &[crate::chat_session_processes::memory::SliceUsage],
    labels: &HashMap<String, String>,
) -> Option<String> {
    let live: Vec<_> = usage.iter().filter(|s| s.populated).collect();
    if live.is_empty() {
        return None;
    }
    let total: i64 = live.iter().map(|s| s.mb).sum();
    let biggest = live
        .iter()
        .take(3)
        .map(|s| {
            let who = labels
                .get(&s.session_id)
                .cloned()
                .unwrap_or_else(|| s.session_id.chars().take(8).collect());
            let what = s
                .top_scope()
                .map(|u| format!(" in {} [{}]", crate::chat_session_processes::memory::describe_scope(u), u.unit))
                .unwrap_or_default();
            format!("{who} {}MB{what}", s.mb)
        })
        .collect::<Vec<_>>()
        .join("; ");
    Some(format!("chats {} = {total}MB biggest: {biggest}", live.len()))
}

// ---------------------------------------------------------------------------
// HTTP Request Tracker (`memory-diagnostics-requests.ts`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RouteCount {
    pub count: u64,
    pub bytes: u64,
    pub streamed: u64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RequestSnapshot {
    pub total: u64,
    pub order: Vec<String>,
    pub routes: HashMap<String, RouteCount>,
}

/// Normalizes `GET /api/project/ppm/files/raw` -> `GET /api/project/:name/files`.
pub(crate) fn request_route_key(method: &str, pathname: &str) -> String {
    static ROUTE_WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]{0,30}$").unwrap());
    static EXT_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\.([a-z0-9]{1,8})$").unwrap());
    let segs: Vec<&str> = pathname.split('/').filter(|s| !s.is_empty()).collect();
    if segs.first().copied() != Some("api") && segs.first().copied() != Some("ws") {
        let ext = EXT_RE
            .captures(pathname)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_ascii_lowercase());
        return match ext {
            Some(e) => format!("{method} static .{e}"),
            None => format!("{method} static"),
        };
    }
    let mut out = Vec::with_capacity(MAX_ROUTE_SEGMENTS);
    for (i, &seg) in segs.iter().enumerate() {
        if out.len() >= MAX_ROUTE_SEGMENTS {
            break;
        }
        let prev = i.checked_sub(1).and_then(|idx| segs.get(idx).copied());
        if prev.is_some_and(|p| NAME_BEFORE.contains(&p)) {
            out.push(":name");
        } else if ROUTE_WORD.is_match(seg) {
            out.push(seg);
        } else {
            out.push(":x");
        }
    }
    format!("{method} /{}", out.join("/"))
}

#[derive(Default)]
pub(crate) struct RequestTracker {
    inner: Mutex<RequestSnapshot>,
}

impl RequestTracker {
    pub fn record(&self, method: &str, pathname: &str, content_length: Option<&str>) {
        let key = request_route_key(method, pathname);
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        guard.total = guard.total.saturating_add(1);
        if !guard.routes.contains_key(&key) {
            if guard.routes.len() >= MAX_REQUEST_KEYS {
                return;
            }
            guard.order.push(key.clone());
        }
        let entry = guard.routes.entry(key).or_default();
        entry.count = entry.count.saturating_add(1);
        if let Some(n) = content_length.and_then(|v| v.trim().parse::<u64>().ok()) {
            entry.bytes = entry.bytes.saturating_add(n);
        } else {
            entry.streamed = entry.streamed.saturating_add(1);
        }
    }

    pub fn read(&self) -> RequestSnapshot {
        self.inner.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

pub(crate) fn diff_request_counts(
    prev: Option<&RequestSnapshot>,
    now: &RequestSnapshot,
    limit: usize,
) -> (u64, Vec<(String, u64, f64, u64)>) {
    let mut rows: Vec<(String, u64, u64, u64)> = Vec::new();
    for key in &now.order {
        let Some(v) = now.routes.get(key) else {
            continue;
        };
        let p = prev.and_then(|s| s.routes.get(key));
        let n = v.count.saturating_sub(p.map_or(0, |r| r.count));
        if n == 0 {
            continue;
        }
        let bytes = v.bytes.saturating_sub(p.map_or(0, |r| r.bytes));
        let streamed = v.streamed.saturating_sub(p.map_or(0, |r| r.streamed));
        rows.push((key.clone(), n, bytes, streamed));
    }
    // Stable sort preserves first-seen Map insertion order on equal counts (matches TS diffRequestCounts).
    rows.sort_by(|a, b| b.1.cmp(&a.1));
    rows.truncate(limit);
    let top = rows
        .into_iter()
        .map(|(k, n, bytes, streamed)| {
            let mb = ((bytes as f64 / MB as f64) * 10.0).round() / 10.0;
            (k, n, mb, streamed)
        })
        .collect();
    let total = now.total.saturating_sub(prev.map_or(0, |s| s.total));
    (total, top)
}

fn describe_requests(total: u64, top: &[(String, u64, f64, u64)]) -> String {
    if top.is_empty() {
        return format!("requests {total}");
    }
    let rows: Vec<String> = top
        .iter()
        .map(|(k, n, mb, streamed)| {
            let mb_part = if *mb > 0.0 {
                format!(" {mb}MB")
            } else {
                String::new()
            };
            let st_part = if *streamed > 0 {
                format!(" ({streamed} streamed)")
            } else {
                String::new()
            };
            format!("{k} x{n}{mb_part}{st_part}")
        })
        .collect();
    format!("requests {total}: {}", rows.join(", "))
}

fn requests_to_json(total: u64, top: &[(String, u64, f64, u64)]) -> Value {
    let mut map = Map::new();
    for (k, n, mb, streamed) in top {
        map.insert(k.clone(), json!({ "n": n, "mb": mb, "streamed": streamed }));
    }
    json!({ "total": total, "top": map })
}

static REQUEST_TRACKER: LazyLock<RequestTracker> = LazyLock::new(RequestTracker::default);

/// Axum middleware recording cumulative route traffic for the memory watchdog and diagnostics log.
pub(crate) async fn track_requests(req: Request, next: Next) -> Response {
    let method = req.method().as_str().to_owned();
    let path = req.uri().path().to_owned();
    let res = next.run(req).await;
    let cl = res
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok());
    REQUEST_TRACKER.record(&method, &path, cl);
    res
}

// ---------------------------------------------------------------------------
// Gauges (`registerMemoryGauge`)
// ---------------------------------------------------------------------------

type GaugeFn = Arc<dyn Fn() -> u64 + Send + Sync>;

static GAUGES: LazyLock<Mutex<Vec<(String, GaugeFn)>>> = LazyLock::new(|| Mutex::new(Vec::new()));

pub(crate) fn register_gauge(name: impl Into<String>, read: impl Fn() -> u64 + Send + Sync + 'static) {
    let name = name.into();
    if let Ok(mut list) = GAUGES.lock() {
        if let Some(slot) = list.iter_mut().find(|(n, _)| *n == name) {
            slot.1 = Arc::new(read);
        } else {
            list.push((name, Arc::new(read)));
        }
    }
}

pub(crate) fn read_gauges() -> Map<String, Value> {
    let fns: Vec<(String, GaugeFn)> = GAUGES.lock().map(|g| g.clone()).unwrap_or_default();
    let mut out = Map::new();
    for (name, f) in fns {
        out.insert(name, json!(f()));
    }
    out
}

fn describe_gauges(gauges: &Map<String, Value>) -> String {
    if gauges.is_empty() {
        return String::new();
    }
    let rows: Vec<String> = gauges.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("gauges {}", rows.join(" "))
}

// ---------------------------------------------------------------------------
// Watchdog + Opt-in JSONL sampler
// ---------------------------------------------------------------------------

fn iso_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn append_diag_line(log_path: &Path, obj: &Value, max_bytes: u64) -> std::io::Result<()> {
    if fs::metadata(log_path).is_ok_and(|m| m.len() > max_bytes) {
        let rotated = PathBuf::from(format!("{}.1", log_path.display()));
        let _ = fs::rename(log_path, rotated);
    }
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(log_path)?;
    writeln!(f, "{}", obj)?;
    Ok(())
}

struct WatchdogState {
    started_at: Instant,
    last_summary_ms: u64,
    last_summary_private_mb: Option<u64>,
    self_alerted: HashSet<u64>,
    child_alerted: HashSet<u64>,
    last_requests: RequestSnapshot,
}

impl WatchdogState {
    fn new(now_ms: u64, initial_requests: RequestSnapshot) -> Self {
        Self {
            started_at: Instant::now(),
            // First summary comes 1 minute after start as the baseline.
            last_summary_ms: now_ms
                .saturating_sub(SUMMARY_INTERVAL_MS)
                .saturating_add(WATCH_INTERVAL_MS),
            last_summary_private_mb: None,
            self_alerted: HashSet::new(),
            child_alerted: HashSet::new(),
            last_requests: initial_requests,
        }
    }

    fn evaluate(
        &mut self,
        role: &str,
        pid: u32,
        now_ms: u64,
        native: &NativeMemory,
        tree: Option<&TreeSummary>,
        requests_now: &RequestSnapshot,
        gauges: &Map<String, Value>,
    ) -> Vec<(&'static str, String)> {
        let mut lines = Vec::new();
        let up_min = self.started_at.elapsed().as_secs() / 60;
        let self_desc = format!(
            "{role} pid={pid} up={up_min}m private={}MB rss={}MB{}",
            native
                .private_mb
                .map_or_else(|| "?".into(), |v| v.to_string()),
            native.rss_mb.map_or_else(|| "?".into(), |v| v.to_string()),
            native
                .handles
                .map_or_else(String::new, |h| format!(" handles={h}")),
        );
        let tree_desc = describe_tree(tree);
        let gauge_desc = describe_gauges(gauges);

        if let Some(priv_mb) = native.private_mb {
            let crossed_self: Vec<u64> = SELF_ALERT_MB
                .iter()
                .copied()
                .filter(|&t| priv_mb >= t && !self.self_alerted.contains(&t))
                .collect();
            if let Some(&highest) = crossed_self.iter().max() {
                for t in crossed_self {
                    self.self_alerted.insert(t);
                }
                let (req_total, req_top) =
                    diff_request_counts(Some(&self.last_requests), requests_now, 6);
                let req_desc = describe_requests(req_total, &req_top);
                lines.push((
                    "WARN",
                    format!(
                        "self private memory crossed {highest}MB: {self_desc} | {tree_desc} | {req_desc}{}",
                        if gauge_desc.is_empty() { String::new() } else { format!(" | {gauge_desc}") }
                    ),
                ));
            }
        }

        if let Some(tr) = tree {
            let crossed_children: Vec<u64> = CHILDREN_ALERT_MB
                .iter()
                .copied()
                .filter(|&t| tr.private_mb >= t && !self.child_alerted.contains(&t))
                .collect();
            if let Some(&highest) = crossed_children.iter().max() {
                for t in crossed_children {
                    self.child_alerted.insert(t);
                }
                lines.push((
                    "WARN",
                    format!(
                        "children private memory crossed {highest}MB: {self_desc} | {tree_desc}{}",
                        if gauge_desc.is_empty() { String::new() } else { format!(" | {gauge_desc}") }
                    ),
                ));
            }
        }

        if now_ms.saturating_sub(self.last_summary_ms) >= SUMMARY_INTERVAL_MS {
            let growth = match (native.private_mb, self.last_summary_private_mb) {
                (Some(cur), Some(prev)) => Some(cur as i64 - prev as i64),
                _ => None,
            };
            let level = if growth.is_some_and(|g| g >= FAST_GROWTH_MB) {
                "WARN"
            } else {
                "INFO"
            };
            let (req_total, req_top) =
                diff_request_counts(Some(&self.last_requests), requests_now, 6);
            let req_desc = describe_requests(req_total, &req_top);
            let delta_str = growth
                .map(|g| format!(" ({:+}MB)", g))
                .unwrap_or_default();
            lines.push((
                level,
                format!(
                    "{self_desc}{delta_str} | {tree_desc} | {req_desc}{}",
                    if gauge_desc.is_empty() { String::new() } else { format!(" | {gauge_desc}") }
                ),
            ));
            self.last_summary_ms = now_ms;
            if native.private_mb.is_some() {
                self.last_summary_private_mb = native.private_mb;
            }
            self.last_requests = requests_now.clone();
        }
        lines
    }
}

struct DiagSamplerState {
    started_at: Instant,
    last_private_mb: Option<u64>,
    alerted: HashSet<u64>,
    last_requests: RequestSnapshot,
}

impl DiagSamplerState {
    fn new(initial_requests: RequestSnapshot) -> Self {
        Self {
            started_at: Instant::now(),
            last_private_mb: None,
            alerted: HashSet::new(),
            last_requests: initial_requests,
        }
    }

    fn build_records(
        &mut self,
        role: &str,
        pid: u32,
        native: &NativeMemory,
        tree: Option<&TreeSummary>,
        requests_now: &RequestSnapshot,
        gauges: &Map<String, Value>,
    ) -> Vec<Value> {
        let up_min = self.started_at.elapsed().as_secs() / 60;
        let (req_total, req_top) =
            diff_request_counts(Some(&self.last_requests), requests_now, 10);
        self.last_requests = requests_now.clone();
        let private_delta = match (native.private_mb, self.last_private_mb) {
            (Some(cur), Some(prev)) => Some(cur as i64 - prev as i64),
            _ => None,
        };
        if native.private_mb.is_some() {
            self.last_private_mb = native.private_mb;
        }
        let now_iso = iso_now();
        let mut rec = Map::new();
        rec.insert("t".into(), json!(now_iso));
        rec.insert("role".into(), json!(role));
        rec.insert("pid".into(), json!(pid));
        rec.insert("upMin".into(), json!(up_min));
        if let Some(v) = native.rss_mb {
            rec.insert("rssMB".into(), json!(v));
        }
        if let Some(v) = native.private_mb {
            rec.insert("privateMB".into(), json!(v));
        }
        if let Some(v) = native.peak_rss_mb {
            rec.insert("peakRssMB".into(), json!(v));
        }
        if let Some(v) = native.virtual_mb {
            rec.insert("virtualMB".into(), json!(v));
        }
        if let Some(v) = native.threads {
            rec.insert("threads".into(), json!(v));
        }
        if let Some(v) = native.handles {
            rec.insert("handles".into(), json!(v));
        }
        if let Some(d) = private_delta {
            rec.insert("privateDeltaMB".into(), json!(d));
        }
        if let Some(tr) = tree {
            rec.insert("children".into(), tr.to_json());
        }
        rec.insert("requests".into(), requests_to_json(req_total, &req_top));
        rec.insert("gauges".into(), Value::Object(gauges.clone()));

        let mut out = vec![Value::Object(rec)];
        if let Some(priv_mb) = native.private_mb {
            for &threshold in &PRIVATE_ALERT_THRESHOLDS_MB {
                if priv_mb >= threshold && self.alerted.insert(threshold) {
                    let mut alert = Map::new();
                    alert.insert("t".into(), json!(now_iso));
                    alert.insert("role".into(), json!(role));
                    alert.insert("pid".into(), json!(pid));
                    alert.insert("alert".into(), json!("private-bytes"));
                    alert.insert("thresholdMB".into(), json!(threshold));
                    alert.insert("privateMB".into(), json!(priv_mb));
                    if let Some(v) = native.rss_mb {
                        alert.insert("rssMB".into(), json!(v));
                    }
                    if let Some(v) = native.handles {
                        alert.insert("handles".into(), json!(v));
                    }
                    if let Some(tr) = tree {
                        alert.insert("children".into(), tr.to_json());
                    }
                    alert.insert("gauges".into(), Value::Object(gauges.clone()));
                    out.push(Value::Object(alert));
                }
            }
        }
        out
    }
}

pub(crate) fn start(s: Server) {
    let terms = s.terminals.clone();
    register_gauge("terminal.sessions", move || terms.len() as u64);
    let lsps = s.languages.clone();
    register_gauge("lsp.servers", move || lsps.len() as u64);

    let role = "server";
    let watch_interval_ms = std::env::var("PPM_MEM_WATCH_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(WATCH_INTERVAL_MS)
        .max(1_000);
    let srv = s.clone();
    tokio::spawn(async move {
        let mut state = WatchdogState::new(now_epoch_ms(), REQUEST_TRACKER.read());
        let pid = std::process::id();
        loop {
            tokio::time::sleep(Duration::from_millis(watch_interval_ms)).await;
            let scrubber = srv.vault.scrubber.clone();
            let (native, mut tree, chats) = tokio::task::spawn_blocking(move || {
                (
                    read_native_memory(),
                    summarize_descendants(pid, 8),
                    crate::chat_session_processes::chat_memory_usage(&scrubber),
                )
            })
            .await
            .unwrap_or_else(|_| (NativeMemory::default(), None, Vec::new()));
            if let Some(t) = tree.as_mut() {
                let mut labels = HashMap::new();
                for c in chats.iter().filter(|c| c.populated).take(3) {
                    let info = crate::memory_guard::chat_info(&srv, c.session_id.clone()).await;
                    labels.insert(
                        c.session_id.clone(),
                        crate::chat_session_processes::memory::chat_label(
                            &c.session_id,
                            info.as_ref().and_then(|i| i.title.as_deref()),
                            info.as_ref().and_then(|i| i.project.as_deref()),
                        ),
                    );
                }
                t.chats = describe_chats(&chats, &labels);
            }
            let reqs = REQUEST_TRACKER.read();
            let gauges = read_gauges();
            for (level, msg) in
                state.evaluate(role, pid, now_epoch_ms(), &native, tree.as_ref(), &reqs, &gauges)
            {
                // The process tree can name command lines: secrets are masked as in every other record.
                eprintln!("[{}] [{level}] [mem] {}", iso_now(), crate::basic::system_procs::redact_secrets(&msg));
            }
        }
    });

    if std::env::var("PPM_MEM_DIAG").ok().as_deref() != Some("1") {
        return;
    }
    let interval_ms = std::env::var("PPM_MEM_DIAG_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(30_000)
        .max(5_000);
    let log_path = s.home.join("mem-diag.log");
    eprintln!(
        "[{}] [INFO] [mem-diag] sampling every {interval_ms}ms -> {}",
        iso_now(),
        log_path.display()
    );
    tokio::spawn(async move {
        let mut sampler = DiagSamplerState::new(REQUEST_TRACKER.read());
        let pid = std::process::id();
        loop {
            let (native, tree) = tokio::task::spawn_blocking(move || {
                (read_native_memory(), summarize_descendants(pid, 10))
            })
            .await
            .unwrap_or_else(|_| (NativeMemory::default(), None));
            let reqs = REQUEST_TRACKER.read();
            let gauges = read_gauges();
            let records =
                sampler.build_records(role, pid, &native, tree.as_ref(), &reqs, &gauges);
            let lp = log_path.clone();
            let _ = tokio::task::spawn_blocking(move || {
                for rec in records {
                    if let Err(e) = append_diag_line(&lp, &rec, MAX_LOG_BYTES) {
                        log_warn!("mem-diag", "sample write failed: {e}");
                        break;
                    }
                }
            })
            .await;
            tokio::time::sleep(Duration::from_millis(interval_ms)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proc_status_matches_ts() {
        let sample = "\
Name:\tppm-server
VmSize:\t  2048000 kB
VmHWM:\t   512000 kB
VmRSS:\t   409600 kB
RssAnon:\t  307200 kB
VmSwap:\t    10240 kB
Threads:\t12
";
        let m = parse_proc_status(sample);
        assert_eq!(m.virtual_mb, Some(2000));
        assert_eq!(m.peak_rss_mb, Some(500));
        assert_eq!(m.rss_mb, Some(400));
        assert_eq!(m.private_mb, Some(310));
        assert_eq!(m.threads, Some(12));
    }

    #[test]
    fn request_route_key_and_diff_match_ts() {
        assert_eq!(
            request_route_key("GET", "/api/project/ppm/files/raw"),
            "GET /api/project/:name/files"
        );
        assert_eq!(
            request_route_key("POST", "/api/sessions/12345678-1234-1234-1234-1234567890ab/send"),
            "POST /api/sessions/:name/send"
        );
        assert_eq!(request_route_key("GET", "/assets/index.js"), "GET static .js");
        assert_eq!(request_route_key("GET", "/"), "GET static");

        let tracker = RequestTracker::default();
        let before = tracker.read();
        tracker.record("GET", "/api/project/ppm/files/raw", Some("1048576"));
        tracker.record("GET", "/api/project/ppm/files/raw", None);
        tracker.record("GET", "/api/health", Some("64"));
        let after = tracker.read();
        let (total, top) = diff_request_counts(Some(&before), &after, 5);
        assert_eq!(total, 3);
        assert_eq!(top[0].0, "GET /api/project/:name/files");
        assert_eq!(top[0].1, 2);
        assert_eq!(top[0].2, 1.0);
        assert_eq!(top[0].3, 1);
    }

    #[test]
    fn session_of_extracts_uuid_from_both_flag_forms() {
        let id = "11111111-2222-3333-4444-555555555555";
        assert_eq!(
            session_of(&["claude".into(), "--resume".into(), id.into()]).as_deref(),
            Some(id)
        );
        assert_eq!(
            session_of(&["claude".into(), format!("--session-id={id}")]).as_deref(),
            Some(id)
        );
        assert_eq!(
            session_of(&["claude".into(), "--resume".into(), "not-a-uuid".into()]),
            None
        );
    }

    #[test]
    fn describe_tree_formats_programs_and_branches() {
        assert_eq!(describe_tree(None), "children unreadable");
        let empty = TreeSummary {
            count: 0,
            private_mb: 0,
            by_name: HashMap::new(),
            branches: vec![],
            mcp_servers: 0,
            chats: None,
        };
        assert_eq!(describe_tree(Some(&empty)), "no children");

        let mut by_name = HashMap::new();
        by_name.insert("claude".into(), (2, 1200));
        let tree = TreeSummary {
            count: 2,
            private_mb: 1200,
            by_name,
            branches: vec![ChildBranch {
                pid: 4242,
                name: "claude".into(),
                session: Some("11111111-2222-3333-4444-555555555555".into()),
                own_mb: 500,
                tree_mb: 650,
            }],
            mcp_servers: 1,
            chats: None,
        };
        let desc = describe_tree(Some(&tree));
        assert!(desc.contains("children 2 = 1200MB"), "{desc}");
        assert!(desc.contains("claude x2 1200MB"), "{desc}");
        assert!(desc.contains("session=11111111"), "{desc}");
        assert!(desc.contains("650MB (own 500MB)"), "{desc}");
    }

    #[test]
    fn describe_chats_names_the_chat_and_its_command() {
        use crate::chat_session_processes::memory::{ScopeUsage, SliceUsage};
        let slice = |sid: &str, mb, populated, scopes| SliceUsage {
            session_id: sid.into(),
            slice: format!("s-{sid}"),
            mb,
            populated,
            cap_hits: 0,
            oom_kills: 0,
            scopes,
        };
        let jest = ScopeUsage {
            unit: "ppmcmd-b7ee.scope".into(),
            mb: 29_000,
            oom_kills: 0,
            command: Some("npx jest".into()),
            biggest: Some(("node".into(), 28_000)),
        };
        let usage = vec![
            slice("bf0f588d-c19e-42df-b2ff-de96dad6083c", 29_500, true, vec![jest]),
            slice("306b886c-8021-4c89-9c25-898c64123810", 600, true, vec![]),
            slice("117bc490-0000-4000-8000-000000000000", 3, false, vec![]),
        ];
        let labels = HashMap::from([(
            "bf0f588d-c19e-42df-b2ff-de96dad6083c".to_owned(),
            "\"Fix the API\" (nxsys, bf0f588d)".to_owned(),
        )]);
        assert_eq!(
            describe_chats(&usage, &labels).as_deref(),
            Some("chats 2 = 30100MB biggest: \"Fix the API\" (nxsys, bf0f588d) 29500MB in `npx jest` (node 28000 MB) [ppmcmd-b7ee.scope]; 306b886c 600MB")
        );
        assert_eq!(describe_chats(&usage[2..], &labels), None);
        let mut tree = TreeSummary {
            count: 1,
            private_mb: 150,
            by_name: HashMap::from([("bun".to_owned(), (1, 150))]),
            branches: vec![],
            mcp_servers: 0,
            chats: describe_chats(&usage, &labels),
        };
        assert!(describe_tree(Some(&tree)).ends_with("| chats 2 = 30100MB biggest: \"Fix the API\" (nxsys, bf0f588d) 29500MB in `npx jest` (node 28000 MB) [ppmcmd-b7ee.scope]; 306b886c 600MB"));
        tree.chats = None;
        assert!(!describe_tree(Some(&tree)).contains("chats"));
    }

    #[test]
    fn diag_sample_writes_parseable_jsonl_and_rotates_past_limit() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("mem-diag.log");
        let mut sampler = DiagSamplerState::new(RequestSnapshot::default());
        let native = NativeMemory {
            rss_mb: Some(2500),
            private_mb: Some(2100),
            peak_rss_mb: Some(2600),
            virtual_mb: Some(4000),
            threads: Some(8),
            handles: Some(42),
        };
        let mut gauges = Map::new();
        gauges.insert("terminal.sessions".into(), json!(2));
        let recs = sampler.build_records(
            "server",
            1234,
            &native,
            None,
            &RequestSnapshot::default(),
            &gauges,
        );
        // Sample line + one private-bytes alert crossing 2048 MB.
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0]["privateMB"], json!(2100));
        assert_eq!(recs[0]["handles"], json!(42));
        assert_eq!(recs[1]["alert"], json!("private-bytes"));
        assert_eq!(recs[1]["thresholdMB"], json!(2048));

        for r in &recs {
            append_diag_line(&log_path, r, 100).unwrap();
        }
        // Second line exceeded 100-byte limit and rotated the first line to `.1`.
        let rotated = dir.path().join("mem-diag.log.1");
        assert!(rotated.exists());
        assert!(log_path.exists());
        let first_line: Value =
            serde_json::from_str(fs::read_to_string(&rotated).unwrap().trim()).unwrap();
        assert_eq!(first_line["role"], json!("server"));
    }

    #[test]
    fn watchdog_fires_threshold_alerts_once_and_fast_growth_warn() {
        let t0 = 10_000_000u64;
        let mut wd = WatchdogState::new(t0, RequestSnapshot::default());
        let reqs = RequestSnapshot::default();
        let gauges = Map::new();
        let base_native = NativeMemory {
            rss_mb: Some(200),
            private_mb: Some(150),
            ..Default::default()
        };
        // After 1 minute: baseline INFO summary.
        let lines = wd.evaluate("server", 1, t0 + WATCH_INTERVAL_MS, &base_native, None, &reqs, &gauges);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].0, "INFO");

        // Crossing 2048 MB fires WARN threshold once; repeated reading does not refire.
        let big_native = NativeMemory {
            rss_mb: Some(2300),
            private_mb: Some(2200),
            ..Default::default()
        };
        let warn1 = wd.evaluate(
            "server",
            1,
            t0 + WATCH_INTERVAL_MS + 60_000,
            &big_native,
            None,
            &reqs,
            &gauges,
        );
        assert_eq!(warn1.len(), 1);
        assert_eq!(warn1[0].0, "WARN");
        assert!(warn1[0].1.contains("crossed 2048MB"));
        let warn2 = wd.evaluate(
            "server",
            1,
            t0 + WATCH_INTERVAL_MS + 120_000,
            &big_native,
            None,
            &reqs,
            &gauges,
        );
        assert!(warn2.is_empty());

        // 30 minutes later: +2050 MB growth since baseline turns summary into WARN.
        let summary = wd.evaluate(
            "server",
            1,
            t0 + WATCH_INTERVAL_MS + SUMMARY_INTERVAL_MS,
            &big_native,
            None,
            &reqs,
            &gauges,
        );
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0].0, "WARN");
        assert!(summary[0].1.contains("+2050MB"));
    }

    #[test]
    fn watchdog_marks_all_crossed_thresholds_but_emits_only_highest_per_category() {
        let t0 = 10_000_000u64;
        let mut wd = WatchdogState::new(t0, RequestSnapshot::default());
        let reqs = RequestSnapshot::default();
        let gauges = Map::new();
        // Cross multiple self thresholds (2048, 4096) and multiple child thresholds (8192, 16384)
        // in one sample before the first summary is due.
        let native = NativeMemory {
            rss_mb: Some(5200),
            private_mb: Some(5000),
            ..Default::default()
        };
        let tree = TreeSummary {
            count: 3,
            private_mb: 17_000,
            by_name: HashMap::new(),
            branches: vec![],
            mcp_servers: 0,
            chats: None,
        };
        let first = wd.evaluate("server", 1, t0 + 1_000, &native, Some(&tree), &reqs, &gauges);
        assert_eq!(first.len(), 2, "expected 1 self + 1 child warning, got {first:?}");
        assert_eq!(first[0].0, "WARN");
        assert!(first[0].1.contains("crossed 4096MB"), "{}", first[0].1);
        assert_eq!(first[1].0, "WARN");
        assert!(first[1].1.contains("crossed 16384MB"), "{}", first[1].1);

        // Unchanged sample emits no warnings (lower crossed thresholds were marked too).
        let second = wd.evaluate("server", 1, t0 + 2_000, &native, Some(&tree), &reqs, &gauges);
        assert!(second.is_empty(), "expected no repeat warnings, got {second:?}");

        // Dropping back to the lower crossed threshold does not refire either.
        let lower_native = NativeMemory {
            rss_mb: Some(2500),
            private_mb: Some(2500),
            ..Default::default()
        };
        let lower_tree = TreeSummary {
            count: 2,
            private_mb: 9_000,
            by_name: HashMap::new(),
            branches: vec![],
            mcp_servers: 0,
            chats: None,
        };
        let third = wd.evaluate(
            "server",
            1,
            t0 + 3_000,
            &lower_native,
            Some(&lower_tree),
            &reqs,
            &gauges,
        );
        assert!(third.is_empty(), "lower crossed thresholds must stay marked: {third:?}");
    }

    #[test]
    fn diff_request_counts_preserves_first_seen_order_for_ties_at_limit() {
        let tracker = RequestTracker::default();
        let before = tracker.read();
        // Record 5 distinct routes with identical counts in reverse lexical order.
        for path in [
            "/api/zulu",
            "/api/yankee",
            "/api/xray",
            "/api/whiskey",
            "/api/victor",
        ] {
            tracker.record("GET", path, Some("128"));
        }
        let after = tracker.read();
        let (total, top) = diff_request_counts(Some(&before), &after, 3);
        assert_eq!(total, 5);
        let keys: Vec<&str> = top.iter().map(|(k, _, _, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            vec!["GET /api/zulu", "GET /api/yankee", "GET /api/xray"],
            "tied counts must keep first-seen insertion order rather than lexical order"
        );
    }
}
