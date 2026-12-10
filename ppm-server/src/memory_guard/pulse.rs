//! Memory pulse file (`<ppm_home>/memory-pulse/<pid>.json`), process tree descendant summary,
//! and fastest-growth diagnosis (`src/services/memory-pulse.ts`, `process-tree-memory.ts`,
//! `memory-watchdog.ts`).

use crate::metrics::SystemCommit;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::UNIX_EPOCH,
};

pub const MAX_SAMPLES: usize = 4;
const DIR: &str = "memory-pulse";
const STALE_MS: i64 = 24 * 60 * 60_000;

/// Programs a CLI starts for its own shell tools, not MCP servers.
const CLI_SHELLS: &[&str] = &["bash", "sh", "zsh", "powershell", "pwsh", "conhost", "git"];
const AI_CLIS: &[&str] = &["claude", "codex"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseCommit {
    #[serde(rename = "freeMB")]
    pub free_mb: i64,
    #[serde(rename = "limitMB")]
    pub limit_mb: i64,
}

impl From<SystemCommit> for PulseCommit {
    fn from(c: SystemCommit) -> Self {
        Self {
            free_mb: c.free_mb,
            limit_mb: c.limit_mb,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseBranch {
    pub pid: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(rename = "treeMB")]
    pub tree_mb: i64,
}

/// One chat's commands as their cgroup counts them (`chat_session_processes::memory`, ppm/107): its slice and the
/// unit in it holding the most.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseChat {
    pub session: String,
    #[serde(rename = "MB")]
    pub mb: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// `describe_scope` of that unit: the command and its largest process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
    #[serde(rename = "unitMB", default, skip_serializing_if = "Option::is_none")]
    pub unit_mb: Option<i64>,
}

impl PulseChat {
    pub fn from_usage(s: &crate::chat_session_processes::memory::SliceUsage) -> Self {
        let top = s.top_scope();
        Self {
            session: s.session_id.clone(),
            mb: s.mb,
            unit: top.map(|t| t.unit.clone()),
            what: top.map(crate::chat_session_processes::memory::describe_scope),
            unit_mb: top.map(|t| t.mb),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseSample {
    pub t: i64,
    pub commit: Option<PulseCommit>,
    pub branches: Vec<PulseBranch>,
    #[serde(rename = "childrenMB", default, skip_serializing_if = "Option::is_none")]
    pub children_mb: Option<i64>,
    #[serde(rename = "mcpServers", default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<usize>,
    /// The chats' commands, which `branches` leave out (they are counted by cgroup, not by process tree).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chats: Vec<PulseChat>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryPulse {
    pub pid: u32,
    pub samples: Vec<PulseSample>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Growth {
    pub pid: u32,
    pub name: String,
    pub session: Option<String>,
    pub label: Option<String>,
    pub from_mb: i64,
    pub to_mb: i64,
    pub seconds: i64,
    /// Set when the growth is a chat's commands, counted by its slice: the unit holding the most and what runs in it.
    pub chat_unit: Option<ChatUnit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatUnit {
    pub unit: String,
    pub what: String,
    pub mb: i64,
}

#[derive(Debug, Clone)]
pub struct TrackedSpawn {
    pub label: String,
    pub session: Option<String>,
}

/// Lightweight registry of direct child PIDs spawned for chat sessions so pulse branches can name
/// the growing chat.
#[derive(Clone, Default)]
pub struct SpawnTracker(Arc<Mutex<HashMap<u32, TrackedSpawn>>>);

impl SpawnTracker {
    pub fn track(&self, pid: Option<u32>, label: impl Into<String>, session: Option<String>) -> SpawnGuard {
        let label = label.into();
        if let Some(p) = pid {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(p, TrackedSpawn { label, session });
        }
        SpawnGuard {
            tracker: self.clone(),
            pid,
        }
    }

    pub fn describe(&self, pid: u32) -> Option<TrackedSpawn> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid)
            .cloned()
    }
}

pub struct SpawnGuard {
    tracker: SpawnTracker,
    pid: Option<u32>,
}

impl Drop for SpawnGuard {
    fn drop(&mut self) {
        if let Some(p) = self.pid {
            self.tracker
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&p);
        }
    }
}

fn pulse_path(ppm_dir: &Path, pid: u32) -> PathBuf {
    ppm_dir.join(DIR).join(format!("{pid}.json"))
}

pub fn read_pulse(ppm_dir: &Path, pid: u32) -> Option<MemoryPulse> {
    let raw = fs::read_to_string(pulse_path(ppm_dir, pid)).ok()?;
    let data: MemoryPulse = serde_json::from_str(&raw).ok()?;
    (data.pid == pid).then_some(data)
}

/// Append one sample, keeping the last `MAX_SAMPLES`. Never panics.
pub fn write_pulse(ppm_dir: &Path, pid: u32, sample: PulseSample) {
    let dir = ppm_dir.join(DIR);
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let mut samples = read_pulse(ppm_dir, pid)
        .map(|p| p.samples)
        .unwrap_or_default();
    samples.push(sample);
    if samples.len() > MAX_SAMPLES {
        let drop_n = samples.len() - MAX_SAMPLES;
        samples.drain(0..drop_n);
    }
    let next = MemoryPulse { pid, samples };
    let Ok(body) = serde_json::to_vec(&next) else {
        return;
    };
    let file = pulse_path(ppm_dir, pid);
    let tmp = dir.join(format!("{pid}.json.tmp"));
    if fs::write(&tmp, body).is_ok() {
        let _ = fs::rename(&tmp, &file);
    }
}

/// Delete pulse files older than 24 h, except `keep`. Never panics.
pub fn prune_pulses(ppm_dir: &Path, keep: &HashSet<u32>, now_ms: i64) {
    let dir = ppm_dir.join(DIR);
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let stem = name
            .strip_suffix(".json.tmp")
            .or_else(|| name.strip_suffix(".json"))
            .unwrap_or(&name);
        if let Ok(pid) = stem.parse::<u32>() {
            if keep.contains(&pid) {
                continue;
            }
        }
        let path = entry.path();
        if let Ok(meta) = fs::metadata(&path) {
            if let Ok(modified) = meta.modified() {
                if let Ok(dur) = modified.duration_since(UNIX_EPOCH) {
                    let mtime_ms = dur.as_millis() as i64;
                    if now_ms.saturating_sub(mtime_ms) > STALE_MS {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        }
    }
}

/// Child tree or chat that grew the most between the oldest and newest sample, or the biggest one when
/// nothing grew (`fastestGrowth`). Chats are their slices (`PulseSample::chats`); a process tree leaves their
/// commands out, so neither is counted twice and the SDK host is never charged for what its CLIs ran.
pub fn fastest_growth(samples: &[PulseSample]) -> Option<Growth> {
    let last = samples.last()?;
    if last.branches.is_empty() && last.chats.is_empty() {
        return None;
    }
    let first = (samples.len() > 1).then(|| &samples[0]);
    let seconds = first
        .map(|f| ((last.t - f.t) as f64 / 1000.0).round().max(0.0) as i64)
        .unwrap_or(0);
    let mut candidates: Vec<Growth> = Vec::new();
    for b in &last.branches {
        let before = match first {
            Some(f) => f
                .branches
                .iter()
                .find(|x| x.pid == b.pid)
                .map(|x| x.tree_mb)
                .unwrap_or(0),
            None => b.tree_mb,
        };
        candidates.push(Growth {
            pid: b.pid,
            name: b.name.clone(),
            session: b.session.clone(),
            label: b.label.clone(),
            from_mb: before,
            to_mb: b.tree_mb,
            seconds,
            chat_unit: None,
        });
    }
    for c in &last.chats {
        let before = match first {
            Some(f) => f.chats.iter().find(|x| x.session == c.session).map(|x| x.mb).unwrap_or(0),
            None => c.mb,
        };
        candidates.push(Growth {
            pid: 0,
            name: "chat".into(),
            session: Some(c.session.clone()),
            label: None,
            from_mb: before,
            to_mb: c.mb,
            seconds,
            chat_unit: match (&c.unit, &c.what) {
                (Some(unit), Some(what)) => Some(ChatUnit {
                    unit: unit.clone(),
                    what: what.clone(),
                    mb: c.unit_mb.unwrap_or(0),
                }),
                _ => None,
            },
        });
    }
    let mut best: Option<Growth> = None;
    for g in candidates {
        match &best {
            None => best = Some(g),
            Some(cur) => {
                let delta = g.to_mb - g.from_mb;
                let cur_delta = cur.to_mb - cur.from_mb;
                if delta > cur_delta || (delta == cur_delta && g.to_mb > cur.to_mb) {
                    best = Some(g);
                }
            }
        }
    }
    best
}

/// Exact match with `describeGrowth` in `memory-pulse.ts`.
pub fn describe_growth(g: &Growth) -> String {
    let who = match g.session.as_deref() {
        Some(s) => format!("chat session {s}"),
        None => format!("{} (pid {})", g.label.as_deref().unwrap_or(&g.name), g.pid),
    };
    let most = g
        .chat_unit
        .as_ref()
        .map(|u| format!(", most of it {} MB in {} [{}]", u.mb, u.what, u.unit))
        .unwrap_or_default();
    if g.to_mb > g.from_mb && g.seconds > 0 {
        format!(
            "{who} grew from {} MB to {} MB in {} s{most}",
            g.from_mb, g.to_mb, g.seconds
        )
    } else {
        format!("{who} held {} MB{most}", g.to_mb)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessMemoryEntry {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub private_mb: i64,
    pub started_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descendant {
    pub entry: ProcessMemoryEntry,
    pub depth: usize,
    pub branch_pid: u32,
}

#[derive(Debug, Clone)]
pub struct TreeSummary {
    pub private_mb: i64,
    pub branches: Vec<PulseBranch>,
    pub mcp_servers: usize,
}

pub fn process_name(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let stripped = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .or_else(|| lower.strip_suffix(".bat"))
        .or_else(|| lower.strip_suffix(".com"))
        .unwrap_or(&lower);
    let truncated: String = stripped.chars().take(40).collect();
    if truncated.is_empty() {
        "unknown".into()
    } else {
        truncated
    }
}

/// Every descendant of `root_pid`, rejecting reused PIDs whose child started before its parent.
pub fn descendants_of(root_pid: u32, list: &[ProcessMemoryEntry]) -> Vec<Descendant> {
    let mut by_parent: HashMap<u32, Vec<&ProcessMemoryEntry>> = HashMap::new();
    let mut by_pid: HashMap<u32, &ProcessMemoryEntry> = HashMap::new();
    for p in list {
        by_pid.insert(p.pid, p);
        if p.pid == p.ppid {
            continue;
        }
        by_parent.entry(p.ppid).or_default().push(p);
    }
    let mut out = Vec::new();
    let mut queue: VecDeque<(&ProcessMemoryEntry, usize, u32)> = VecDeque::new();
    let root = by_pid.get(&root_pid).copied();
    if let Some(children) = by_parent.get(&root_pid) {
        for &c in children {
            if root.is_none_or(|r| c.started_at >= r.started_at) {
                queue.push_back((c, 1, c.pid));
            }
        }
    }
    let mut seen: HashSet<u32> = HashSet::from([root_pid]);
    while let Some((p, depth, branch_pid)) = queue.pop_front() {
        if !seen.insert(p.pid) {
            continue;
        }
        out.push(Descendant {
            entry: p.clone(),
            depth,
            branch_pid,
        });
        if let Some(children) = by_parent.get(&p.pid) {
            for &c in children {
                if c.started_at >= p.started_at {
                    queue.push_back((c, depth + 1, branch_pid));
                }
            }
        }
    }
    out
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub fn parse_linux_stat_line(text: &str) -> Option<(u32, String, i64)> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close < open {
        return None;
    }
    let rest = text.get(close + 2..)?.trim();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let ppid = fields.get(1)?.parse::<u32>().ok()?;
    let started_at = fields
        .get(19)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    Some((ppid, process_name(&text[open + 1..close]), started_at))
}

#[cfg(target_os = "linux")]
fn linux_private_mb(pid: u32) -> i64 {
    let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else {
        return 0;
    };
    let kb = |prefix: &str| -> u64 {
        status
            .lines()
            .find_map(|line| {
                let rest = line.strip_prefix(prefix)?;
                rest.split_whitespace().next()?.parse::<u64>().ok()
            })
            .unwrap_or(0)
    };
    let total_kb = kb("RssAnon:").saturating_add(kb("VmSwap:"));
    ((total_kb as f64) / 1024.0 + 0.5).floor() as i64
}

/// A chat's command or MCP server: charged to that chat's slice, not to the process that started it (ppm/107).
#[cfg(target_os = "linux")]
fn in_chat_slice(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("0::").map(str::to_owned)))
        .is_some_and(|cg| crate::chat_session_processes::is_chat_command_cgroup(&cg))
}

#[cfg(target_os = "linux")]
fn read_linux_list(root_pid: u32) -> Option<Vec<ProcessMemoryEntry>> {
    let dir = fs::read_dir("/proc").ok()?;
    let mut all = Vec::new();
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Ok(raw) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        if let Some((ppid, comm, started_at)) = parse_linux_stat_line(&raw) {
            all.push(ProcessMemoryEntry {
                pid,
                ppid,
                name: comm,
                private_mb: 0,
                started_at,
            });
        }
    }
    let tree: HashSet<u32> = descendants_of(root_pid, &all)
        .into_iter()
        .map(|d| d.entry.pid)
        .collect();
    for p in &mut all {
        if (tree.contains(&p.pid) || p.pid == root_pid) && !in_chat_slice(p.pid) {
            p.private_mb = linux_private_mb(p.pid);
        }
    }
    Some(all)
}

#[cfg(windows)]
fn read_windows_list() -> Option<Vec<ProcessMemoryEntry>> {
    let list = crate::metrics_full::win_collect::read_windows_full_process_list()?;
    Some(
        list.into_iter()
            .filter_map(|p| {
                let pid = u32::try_from(p.pid).ok()?;
                let ppid = u32::try_from(p.ppid.max(0)).ok()?;
                Some(ProcessMemoryEntry {
                    pid,
                    ppid,
                    name: process_name(&p.name),
                    private_mb: (p.private_mb + 0.5).floor().max(0.0) as i64,
                    started_at: p.started_at,
                })
            })
            .collect(),
    )
}

pub fn read_process_list(root_pid: u32) -> Option<Vec<ProcessMemoryEntry>> {
    #[cfg(target_os = "linux")]
    {
        read_linux_list(root_pid)
    }
    #[cfg(windows)]
    {
        let _ = root_pid;
        read_windows_list()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = root_pid;
        None
    }
}

pub fn summarize_descendants_from_list(
    root_pid: u32,
    list: &[ProcessMemoryEntry],
    tracker: &SpawnTracker,
    limit: usize,
) -> TreeSummary {
    let all = descendants_of(root_pid, list);
    let mut branches: HashMap<u32, PulseBranch> = HashMap::new();
    let mut private_mb: i64 = 0;
    let cli_pids: HashSet<u32> = all
        .iter()
        .filter(|d| d.depth == 1 && AI_CLIS.contains(&d.entry.name.as_str()))
        .map(|d| d.entry.pid)
        .collect();
    let mut mcp_servers: usize = 0;

    for d in &all {
        if d.depth == 2
            && cli_pids.contains(&d.entry.ppid)
            && !CLI_SHELLS.contains(&d.entry.name.as_str())
        {
            mcp_servers += 1;
        }
        private_mb += d.entry.private_mb;
        if d.depth == 1 {
            let tracked = tracker.describe(d.entry.pid);
            branches.insert(
                d.entry.pid,
                PulseBranch {
                    pid: d.entry.pid,
                    name: d.entry.name.clone(),
                    session: tracked.as_ref().and_then(|t| t.session.clone()),
                    label: tracked.map(|t| t.label),
                    tree_mb: 0,
                },
            );
        }
    }
    for d in &all {
        if let Some(b) = branches.get_mut(&d.branch_pid) {
            b.tree_mb += d.entry.private_mb;
        }
    }
    let mut sorted: Vec<PulseBranch> = branches.into_values().collect();
    sorted.sort_by(|a, b| b.tree_mb.cmp(&a.tree_mb).then_with(|| a.pid.cmp(&b.pid)));
    sorted.truncate(limit);
    TreeSummary {
        private_mb,
        branches: sorted,
        mcp_servers,
    }
}

pub fn summarize_descendants(
    root_pid: u32,
    tracker: &SpawnTracker,
    limit: usize,
) -> Option<TreeSummary> {
    let list = read_process_list(root_pid)?;
    Some(summarize_descendants_from_list(root_pid, &list, tracker, limit))
}

pub fn build_pulse_sample(
    now_ms: i64,
    commit: Option<SystemCommit>,
    tree: Option<TreeSummary>,
    chats: Vec<PulseChat>,
) -> PulseSample {
    let (branches, children_mb, mcp_servers) = match tree {
        Some(t) => (t.branches, Some(t.private_mb), Some(t.mcp_servers)),
        None => (Vec::new(), None, None),
    };
    PulseSample {
        t: now_ms,
        commit: commit.map(Into::into),
        branches,
        children_mb,
        mcp_servers,
        chats,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_pulse_caps_at_max_samples_and_prunes_stale() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..6 {
            let sample = PulseSample {
                t: 1_000 + i * 1_000,
                commit: Some(PulseCommit { free_mb: 16_000 - i * 500, limit_mb: 32_000 }),
                branches: vec![PulseBranch {
                    pid: 200,
                    name: "claude".into(),
                    session: Some("sess-1".into()),
                    label: Some("claude".into()),
                    tree_mb: 500 + i * 100,
                }],
                children_mb: Some(500 + i * 100),
                mcp_servers: Some(2),
                chats: Vec::new(),
            };
            write_pulse(dir.path(), 100, sample);
        }
        let pulse = read_pulse(dir.path(), 100).unwrap();
        assert_eq!(pulse.pid, 100);
        assert_eq!(pulse.samples.len(), MAX_SAMPLES);
        assert_eq!(pulse.samples[0].t, 3_000);
        assert_eq!(pulse.samples[3].t, 6_000);

        let g = fastest_growth(&pulse.samples).unwrap();
        assert_eq!(g.from_mb, 700);
        assert_eq!(g.to_mb, 1000);
        assert_eq!(g.seconds, 3);
        assert_eq!(
            describe_growth(&g),
            "chat session sess-1 grew from 700 MB to 1000 MB in 3 s"
        );

        // Prune: keep active pid, remove stale other file
        let stale = dir.path().join("memory-pulse/999.json");
        fs::write(&stale, b"{}").unwrap();
        let keep = HashSet::from([100]);
        prune_pulses(dir.path(), &keep, i64::MAX / 2);
        assert!(dir.path().join("memory-pulse/100.json").exists());
        assert!(!stale.exists());
    }

    #[test]
    fn descendants_and_mcp_server_counting_guard_reused_pids() {
        let tracker = SpawnTracker::default();
        let _guard = tracker.track(Some(20), "claude", Some("sess-a".into()));
        let procs = vec![
            ProcessMemoryEntry { pid: 10, ppid: 1, name: "ppm".into(), private_mb: 50, started_at: 100 },
            ProcessMemoryEntry { pid: 20, ppid: 10, name: "claude".into(), private_mb: 600, started_at: 200 },
            ProcessMemoryEntry { pid: 21, ppid: 20, name: "node".into(), private_mb: 250, started_at: 250 },
            ProcessMemoryEntry { pid: 22, ppid: 20, name: "bash".into(), private_mb: 10, started_at: 260 },
            // Reused PID: claims ppid=10 but started BEFORE root (started_at 50 < 100)
            ProcessMemoryEntry { pid: 99, ppid: 10, name: "unrelated".into(), private_mb: 9000, started_at: 50 },
        ];
        let summary = summarize_descendants_from_list(10, &procs, &tracker, 8);
        assert_eq!(summary.private_mb, 860);
        assert_eq!(summary.mcp_servers, 1);
        assert_eq!(summary.branches.len(), 1);
        assert_eq!(summary.branches[0].pid, 20);
        assert_eq!(summary.branches[0].tree_mb, 860);
        assert_eq!(summary.branches[0].session.as_deref(), Some("sess-a"));
    }

    /// ppm/107: the SDK host's tree no longer carries its CLIs' commands, and the chat whose slice grew is the
    /// one named, with the unit and command holding the most.
    #[test]
    fn fastest_growth_names_the_chat_whose_slice_grew() {
        let host = |mb: i64| PulseBranch { pid: 77, name: "bun".into(), session: None, label: None, tree_mb: mb };
        let chat = |session: &str, mb: i64, unit_mb: i64| PulseChat {
            session: session.into(),
            mb,
            unit: Some("ppmcmd-b7ee5e0c.scope".into()),
            what: Some("`npx jest` (node 30000 MB)".into()),
            unit_mb: Some(unit_mb),
        };
        let sample = |t: i64, host_mb: i64, a_mb: i64, b_mb: i64| PulseSample {
            t,
            commit: None,
            branches: vec![host(host_mb)],
            children_mb: None,
            mcp_servers: None,
            chats: vec![chat("bf0f588d-c19e-42df-b2ff-de96dad6083c", a_mb, a_mb - 200), chat("f380a091-0000-4000-8000-000000000000", b_mb, 100)],
        };
        let g = fastest_growth(&[sample(0, 1_500, 2_000, 900), sample(45_000, 1_600, 31_000, 1_200)]).unwrap();
        assert_eq!(g.session.as_deref(), Some("bf0f588d-c19e-42df-b2ff-de96dad6083c"));
        assert_eq!((g.pid, g.name.as_str(), g.from_mb, g.to_mb, g.seconds), (0, "chat", 2_000, 31_000, 45));
        let unit = g.chat_unit.as_ref().unwrap();
        assert_eq!((unit.unit.as_str(), unit.mb), ("ppmcmd-b7ee5e0c.scope", 30_800));
        assert_eq!(
            describe_growth(&g),
            "chat session bf0f588d-c19e-42df-b2ff-de96dad6083c grew from 2000 MB to 31000 MB in 45 s, most of it 30800 MB in `npx jest` (node 30000 MB) [ppmcmd-b7ee5e0c.scope]"
        );
        // An older pulse file with no `chats` still reads, and the host is then the only candidate.
        let old: PulseSample = serde_json::from_str(r#"{"t":1,"commit":null,"branches":[{"pid":77,"name":"bun","treeMB":10}]}"#).unwrap();
        assert!(old.chats.is_empty());
        assert_eq!(fastest_growth(&[old]).unwrap().pid, 77);
    }

    /// A chat's command is charged to its slice, so the process tree must not count it under the CLI or host.
    #[test]
    fn chat_command_cgroups_are_recognised() {
        use crate::chat_session_processes::is_chat_command_cgroup;
        assert!(is_chat_command_cgroup("/user.slice/user-1000.slice/user@1000.service/app.slice/app-ppmchat.slice/app-ppmchat-df4260d5.slice/app-ppmchat-df4260d5-bf0f588dc19e42dfb2ffde96dad6083c.slice/ppmcmd-b7ee.scope"));
        assert!(!is_chat_command_cgroup("/user.slice/user-1000.slice/user@1000.service/app.slice/ppm-rs.service"));
        assert!(!is_chat_command_cgroup("/user.slice/user-1000.slice/user@1000.service/app.slice/run-p1.scope"));
    }

    #[test]
    fn parse_linux_stat_line_handles_parens_in_comm() {
        let line = "1234 (my (app)) S 42 1234 1234 0 -1 4194304 10 0 0 0 1 2 0 0 20 0 4 0 98765 100 10";
        let (ppid, name, start) = parse_linux_stat_line(line).unwrap();
        assert_eq!(ppid, 42);
        assert_eq!(name, "my (app)");
        assert_eq!(start, 98765);
    }
}
