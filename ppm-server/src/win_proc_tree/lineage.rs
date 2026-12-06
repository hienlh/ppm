//! Windows creation-time lineage process-tree walking and tracked-descendant reaping
//! (`b22b8718:src/services/windows-process-tree.ts`).
//!
//! Windows never rewrites a process's parent PID after its parent dies, so walking by PPID alone
//! follows reused PIDs into unrelated long-lived processes (such as a running supervisor, edge
//! forwarder, or tunnel). Every parent->child link is accepted only when `child.ticks >= parent.ticks`.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcInfo {
    pub ppid: u32,
    /// Monotonic decimal creation ticks (Windows `FILETIME` 100 ns or WMI `CreationDate.Ticks`);
    /// empty/non-numeric means unknown.
    pub ticks: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TrackedProc {
    pub pid: u32,
    pub ticks: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct TrackedReapPlan {
    /// Each `(tracked_root_pid, subtree_pids_parents_first)` to terminate.
    pub trees: Vec<(u32, Vec<u32>)>,
    /// Warnings for tracked entries skipped because they match the caller or a protected PID.
    pub skipped_messages: Vec<String>,
}

/// Parses `"pid|ppid|creationTicks"` lines (`parseProcessList` in `windows-process-tree.ts`).
#[cfg(test)]
pub(crate) fn parse_process_list(out: &str) -> HashMap<u32, ProcInfo> {
    let mut map = HashMap::new();
    for line in out.lines() {
        let mut parts = line.trim().split('|');
        let (Some(pid_s), Some(ppid_s)) = (parts.next(), parts.next()) else {
            continue;
        };
        let ticks = parts.next().unwrap_or("").trim().to_string();
        if let (Ok(pid), Ok(ppid)) = (pid_s.trim().parse::<u32>(), ppid_s.trim().parse::<u32>()) {
            map.insert(pid, ProcInfo { ppid, ticks });
        }
    }
    map
}

/// Could `child` be a child of `parent`? Only if it started no earlier.
/// Unknown (empty or non-digit) times are not proof either way and keep the link.
pub(crate) fn started_no_earlier_than(child: &ProcInfo, parent: &ProcInfo) -> bool {
    if child.ticks.is_empty()
        || parent.ticks.is_empty()
        || !child.ticks.bytes().all(|b| b.is_ascii_digit())
        || !parent.ticks.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    match (child.ticks.parse::<u128>(), parent.ticks.parse::<u128>()) {
        (Ok(c), Ok(p)) => c >= p,
        _ => true,
    }
}

/// Every descendant of `root_pid` whose parent links hold by creation time, parents first.
/// Without `root_pid` in `procs`, returns empty because no creation time can be checked against.
pub(crate) fn descendants_by_lineage(root_pid: u32, procs: &HashMap<u32, ProcInfo>) -> Vec<u32> {
    if !procs.contains_key(&root_pid) {
        return Vec::new();
    }
    let mut children_of: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, info) in procs {
        if pid == info.ppid {
            continue;
        }
        children_of.entry(info.ppid).or_default().push(pid);
    }
    for kids in children_of.values_mut() {
        kids.sort_unstable();
    }

    let mut out = Vec::new();
    let mut visited = HashSet::new();
    visited.insert(root_pid);
    let mut queue = VecDeque::new();
    queue.push_back(root_pid);

    while let Some(cur) = queue.pop_front() {
        let parent = procs.get(&cur);
        if let Some(kids) = children_of.get(&cur) {
            for &child in kids {
                if visited.contains(&child) {
                    continue;
                }
                let Some(info) = procs.get(&child) else {
                    continue;
                };
                if parent.is_some_and(|p| !started_no_earlier_than(info, p)) {
                    continue;
                }
                visited.insert(child);
                out.push(child);
                queue.push_back(child);
            }
        }
    }
    out
}

/// `pid` and the chain of live processes that really started it, nearest first.
/// Stops where a parent PID has been reused by a younger process.
pub(crate) fn self_and_ancestors(pid: u32, procs: &HashMap<u32, ProcInfo>) -> Vec<u32> {
    let mut out = vec![pid];
    let mut cur = procs.get(&pid);
    while let Some(info) = cur {
        let Some(parent) = procs.get(&info.ppid) else {
            break;
        };
        if out.contains(&info.ppid) || !started_no_earlier_than(info, parent) {
            break;
        }
        out.push(info.ppid);
        cur = Some(parent);
    }
    out
}

/// What `kill_tree_by_lineage` kills: `[root_pid, ...descendants]`, sparing `protect` and the
/// caller's own chain. When `procs` is `None`, empty, or missing `root_pid`, still yields
/// `[root_pid]` (unless `root_pid` is in `own`) so an unreadable process table never leaves
/// the target running. `root_pid` is refused only when it is in `own`, never via `protect`.
#[cfg(test)]
pub(crate) fn lineage_kill_targets(
    root_pid: u32,
    procs: Option<&HashMap<u32, ProcInfo>>,
    protect: &[u32],
    self_pid: u32,
) -> Vec<u32> {
    let own: HashSet<u32> = match procs {
        Some(p) => self_and_ancestors(self_pid, p).into_iter().collect(),
        None => std::iter::once(self_pid).collect(),
    };
    if own.contains(&root_pid) {
        return Vec::new();
    }
    let mut guarded = own;
    for &p in protect {
        if p > 0 {
            guarded.insert(p);
        }
    }
    let below: Vec<u32> = match procs {
        Some(p) => descendants_by_lineage(root_pid, p)
            .into_iter()
            .filter(|pid| !guarded.contains(pid))
            .collect(),
        None => Vec::new(),
    };
    let mut targets = Vec::with_capacity(1 + below.len());
    targets.push(root_pid);
    targets.extend(below);
    targets
}

/// Verified `(pid, creation_ticks)` descendants to terminate after ending a pinned root via its
/// owned kernel handle.
///
/// Never returns `root_pid` itself (the root is ended exclusively through its owned handle).
/// Returns empty when initial pinning failed (`pinned_root_ticks` is `None` or `0`), when the
/// process snapshot is unavailable (`procs` is `None`), when `root_pid` is missing or its live
/// creation ticks no longer match `pinned_root_ticks` (reused PID), or when `root_pid` is the
/// caller or an ancestor of the caller. Any descendant without valid non-zero creation ticks is
/// skipped so PID-based termination never runs unverified.
pub(crate) fn verified_descendant_targets(
    root_pid: u32,
    pinned_root_ticks: Option<u64>,
    procs: Option<&HashMap<u32, ProcInfo>>,
    protect: &[u32],
    self_pid: u32,
) -> Vec<(u32, u64)> {
    let Some(expected_root_ticks) = pinned_root_ticks.filter(|&t| t > 0) else {
        return Vec::new();
    };
    let Some(procs) = procs else {
        return Vec::new();
    };
    let Some(root_info) = procs.get(&root_pid) else {
        return Vec::new();
    };
    let live_root_ticks = root_info.ticks.parse::<u64>().ok().filter(|&t| t > 0);
    if live_root_ticks != Some(expected_root_ticks) {
        return Vec::new();
    }
    let own: HashSet<u32> = self_and_ancestors(self_pid, procs).into_iter().collect();
    if own.contains(&root_pid) {
        return Vec::new();
    }
    let mut guarded = own;
    for &p in protect {
        if p > 0 {
            guarded.insert(p);
        }
    }
    descendants_by_lineage(root_pid, procs)
        .into_iter()
        .filter(|pid| *pid != root_pid && !guarded.contains(pid))
        .filter_map(|pid| {
            let ticks = procs
                .get(&pid)?
                .ticks
                .parse::<u64>()
                .ok()
                .filter(|&t| t >= expected_root_ticks)?;
            Some((pid, ticks))
        })
        .collect()
}

/// Pure merge for `snapshotServerDescendants`: retains previously tracked processes that still
/// match `(pid, ticks)` (including orphans) and adds current lineage descendants of `root_pid`.
pub(crate) fn merge_tracked_descendants(
    prior: &[TrackedProc],
    root_pid: u32,
    procs: &HashMap<u32, ProcInfo>,
) -> Vec<TrackedProc> {
    let mut tracked: HashMap<u32, TrackedProc> = HashMap::new();
    for entry in prior {
        if procs
            .get(&entry.pid)
            .is_some_and(|info| info.ticks == entry.ticks)
        {
            tracked.insert(entry.pid, entry.clone());
        }
    }
    for child in descendants_by_lineage(root_pid, procs) {
        if let Some(info) = procs.get(&child) {
            tracked.insert(
                child,
                TrackedProc {
                    pid: child,
                    ticks: info.ticks.clone(),
                },
            );
        }
    }
    let mut out: Vec<TrackedProc> = tracked.into_values().collect();
    out.sort_by_key(|t| t.pid);
    out
}

/// Pure update of the SDK host's leftover list: keeps prior entries still running as the same process (same ticks), or
/// every prior entry when the process table could not be read (`procs` is `None`: the reap checks pid and ticks again,
/// and dropping them would lose what it should end), and adds `extra` (`(pid, creation ticks)` as
/// `ppm_sdk_host::proc::Leftover` gives them), one entry per PID, the newest winning. A CLI's MCP server outlives the query it served by the host's 3 s grace, and the server can be stopped in
/// that grace, or already have no descendant left to snapshot (its CLI is gone): this list is what the next reap of
/// tracked descendants finds them by.
pub(crate) fn add_tracked(prior: &[TrackedProc], extra: &[(u32, u64)], procs: Option<&HashMap<u32, ProcInfo>>) -> Vec<TrackedProc> {
    let mut tracked: HashMap<u32, TrackedProc> = HashMap::new();
    for entry in prior {
        if procs.is_none_or(|procs| procs.get(&entry.pid).is_some_and(|info| info.ticks == entry.ticks)) {
            tracked.insert(entry.pid, entry.clone());
        }
    }
    for &(pid, ticks) in extra {
        if pid > 0 && ticks > 0 {
            tracked.insert(pid, TrackedProc { pid, ticks: ticks.to_string() });
        }
    }
    let mut out: Vec<TrackedProc> = tracked.into_values().collect();
    out.sort_by_key(|t| t.pid);
    out
}

/// Pure decision for `reapTrackedDescendants`: verifies `(pid, ticks)`, skips the caller's own
/// chain and `protect`, and walks each surviving tracked orphan's subtree by lineage.
pub(crate) fn plan_tracked_reap(
    tracked: &[TrackedProc],
    procs: &HashMap<u32, ProcInfo>,
    protect: &[u32],
    self_pid: u32,
) -> TrackedReapPlan {
    let mut guarded: HashSet<u32> = self_and_ancestors(self_pid, procs).into_iter().collect();
    for &p in protect {
        if p > 0 {
            guarded.insert(p);
        }
    }
    let mut plan = TrackedReapPlan::default();
    for t in tracked {
        if t.ticks.is_empty() {
            continue;
        }
        let Some(info) = procs.get(&t.pid) else {
            continue;
        };
        if info.ticks != t.ticks {
            continue; // PID was reused
        }
        if guarded.contains(&t.pid) {
            let label = if t.pid == self_pid {
                "this process"
            } else {
                "protected"
            };
            plan.skipped_messages.push(format!(
                "Not reaping PID {}: it is {label}, not a server descendant",
                t.pid
            ));
            continue;
        }
        let mut tree = vec![t.pid];
        for child in descendants_by_lineage(t.pid, procs) {
            if !guarded.contains(&child) {
                tree.push(child);
            }
        }
        plan.trees.push((t.pid, tree));
    }
    plan
}

/// Never signal PID 0/1 or ourselves, whatever the caller passes in (`killable` in TS).
pub(crate) fn killable_pids(pids: &[u32], self_pid: u32) -> Vec<u32> {
    pids.iter()
        .copied()
        .filter(|&p| p > 1 && p != self_pid)
        .collect()
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::terminal::proc_id::win::PinnedProcess;
    use crate::win_proc_tree::reaper::read_windows_process_list;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};

    const TRACKED_FILE_NAME: &str = "tracked-descendants.json";
    /// Written by the server alone (`track_sdk_host_leftovers`), never by the supervisor, so the supervisor's own
    /// snapshot of `tracked-descendants.json` cannot overwrite an entry the server added between its read and write.
    const LEFTOVERS_FILE_NAME: &str = "sdk-host-leftovers.json";
    /// Within one process, every read-modify-write of these files.
    static FILES: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn tracked_file(home: &Path) -> PathBuf {
        home.join(TRACKED_FILE_NAME)
    }

    fn read_tracked(home: &Path) -> Vec<TrackedProc> {
        read_list(&tracked_file(home))
    }

    fn read_list(file: &Path) -> Vec<TrackedProc> {
        let Ok(raw) = std::fs::read_to_string(file) else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<TrackedProc>>(&raw).unwrap_or_default()
    }

    fn write_tracked_atomic(home: &Path, items: &[TrackedProc]) {
        write_list_atomic(home, TRACKED_FILE_NAME, items)
    }

    fn write_list_atomic(home: &Path, name: &str, items: &[TrackedProc]) {
        let Ok(body) = serde_json::to_string(items) else {
            return;
        };
        let target = home.join(name);
        let tmp = home.join(format!(
            ".{name}.tmp.{}",
            uuid::Uuid::new_v4().simple()
        ));
        if std::fs::write(&tmp, &body).is_ok() {
            if std::fs::rename(&tmp, &target).is_err() {
                let _ = std::fs::remove_file(&tmp);
                let _ = std::fs::write(&target, &body);
            }
        }
    }

    /// Reads the live Windows process table via `NtQuerySystemInformation`, returning `ProcInfo`
    /// keyed by PID with exact 100 ns `FILETIME` ticks.
    pub(crate) fn list_processes_win() -> Option<HashMap<u32, ProcInfo>> {
        let entries = read_windows_process_list()?;
        let mut map = HashMap::with_capacity(entries.len());
        for e in entries {
            map.insert(
                e.pid,
                ProcInfo {
                    ppid: e.ppid,
                    ticks: if e.create_time_100ns > 0 {
                        e.create_time_100ns.to_string()
                    } else {
                        String::new()
                    },
                },
            );
        }
        Some(map)
    }

    /// Collect verified `(pid, creation_ticks)` descendants in parents-first order for a pinned
    /// root, sparing `protect` and the calling process's ancestor chain. Never includes `root_pid`
    /// itself and returns empty when pinning or snapshot failed or `root_pid` was reused.
    pub(crate) fn collect_live_verified_descendants(
        root_pid: u32,
        pinned_root_ticks: Option<u64>,
        protect: &[u32],
    ) -> Vec<(u32, u64)> {
        if pinned_root_ticks.is_none_or(|t| t == 0) {
            return Vec::new();
        }
        let procs = list_processes_win();
        verified_descendant_targets(
            root_pid,
            pinned_root_ticks,
            procs.as_ref(),
            protect,
            std::process::id(),
        )
    }

    /// Terminate `targets` deepest-first (leaves before parents), verifying each PID's non-zero
    /// creation time immediately before calling `TerminateProcess`.
    pub(crate) fn kill_verified_targets(targets: &[(u32, u64)]) {
        let self_pid = std::process::id();
        let pids_only: Vec<u32> = targets.iter().map(|&(p, _)| p).collect();
        let allowed: HashSet<u32> = killable_pids(&pids_only, self_pid).into_iter().collect();
        for &(pid, expected_ticks) in targets.iter().rev() {
            if !allowed.contains(&pid) {
                continue;
            }
            let _ = PinnedProcess::terminate_if_matches(pid, expected_ticks);
        }
    }

    /// Snapshot live lineage descendants of `root_pid` into `<home>/tracked-descendants.json`,
    /// preserving still-live orphaned entries from prior snapshots. Non-overlapping.
    pub(crate) fn snapshot_server_descendants(home: &Path, root_pid: u32) {
        static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        if IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                IN_FLIGHT.store(false, Ordering::Release);
            }
        }
        let _reset = Reset;

        let Some(procs) = list_processes_win() else {
            return;
        };
        let _files = FILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let prior = read_tracked(home);
        let merged = merge_tracked_descendants(&prior, root_pid, &procs);
        write_tracked_atomic(home, &merged);
    }

    /// Records MCP servers and other processes a Claude CLI of the SDK host left (`ppm_sdk_host::clis::reap_later`) in
    /// `<home>/sdk-host-leftovers.json`, before its grace runs: a server stopped or upgraded within that grace (the
    /// supervisor always hard-kills on Windows) would otherwise leave them running for good, since their CLI, the
    /// ancestor every lineage walk goes through, is already gone. `reap_tracked_descendants` ends them.
    pub(crate) fn track_sdk_host_leftovers(home: &Path, extra: &[(u32, u64)]) {
        let procs = list_processes_win();
        let _files = FILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let prior = read_list(&home.join(LEFTOVERS_FILE_NAME));
        write_list_atomic(home, LEFTOVERS_FILE_NAME, &add_tracked(&prior, extra, procs.as_ref()));
    }

    /// Reap previously snapshotted server descendants still matching `(pid, ticks)` together
    /// with their lineage subtrees, then remove `tracked-descendants.json`.
    pub(crate) fn reap_tracked_descendants(home: &Path, protect: &[u32]) -> usize {
        let _files = FILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let leftovers = home.join(LEFTOVERS_FILE_NAME);
        let mut tracked = read_tracked(home);
        tracked.extend(read_list(&leftovers));
        tracked.sort_by_key(|t| t.pid);
        tracked.dedup_by_key(|t| t.pid);
        if tracked.is_empty() {
            return 0;
        }
        let mut killed = 0usize;
        if let Some(procs) = list_processes_win() {
            let plan = plan_tracked_reap(&tracked, &procs, protect, std::process::id());
            for msg in plan.skipped_messages {
                eprintln!("[win-proc-tree] {msg}");
            }
            for (root_pid, tree) in plan.trees {
                let verified: Vec<(u32, u64)> = tree
                    .iter()
                    .filter_map(|&pid| {
                        let ticks = procs
                            .get(&pid)?
                            .ticks
                            .parse::<u64>()
                            .ok()
                            .filter(|&t| t > 0)?;
                        Some((pid, ticks))
                    })
                    .collect();
                if verified.is_empty() {
                    continue;
                }
                kill_verified_targets(&verified);
                killed += 1;
                if tree.len() > 1 {
                    eprintln!(
                        "[win-proc-tree] Reaped orphaned server descendant (PID: {root_pid} and {} below it)",
                        tree.len() - 1
                    );
                } else {
                    eprintln!("[win-proc-tree] Reaped orphaned server descendant (PID: {root_pid})");
                }
            }
        }
        let _ = std::fs::remove_file(tracked_file(home));
        let _ = std::fs::remove_file(&leftovers);
        killed
    }
}

#[cfg(windows)]
pub(crate) use imp::{
    collect_live_verified_descendants, kill_verified_targets, reap_tracked_descendants,
    snapshot_server_descendants, track_sdk_host_leftovers,
};
#[cfg(all(windows, test))]
pub(crate) use imp::list_processes_win;

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_map(rows: &[(u32, u32, &str)]) -> HashMap<u32, ProcInfo> {
        rows.iter()
            .map(|&(pid, ppid, ticks)| {
                (
                    pid,
                    ProcInfo {
                        ppid,
                        ticks: ticks.to_string(),
                    },
                )
            })
            .collect()
    }

    /// Exact 14/11/2026 PID-reuse incident table from `windows-process-tree-lineage.test.ts`:
    /// old supervisor 51116 exited; edge (50360), tunnel (24628), and running supervisor (50000)
    /// still name 51116 as ppid; later a shell under Claude CLI reused PID 51116.
    fn incident_table() -> HashMap<u32, ProcInfo> {
        proc_map(&[
            (50360, 51116, "100"), // edge
            (24628, 51116, "101"), // tunnel
            (50000, 51116, "200"), // running supervisor
            (47144, 50000, "210"), // share host under supervisor
            (23860, 50000, "220"), // server
            (12001, 23860, "300"), // claude CLI under server
            (51116, 12001, "400"), // shell under CLI that reused dead supervisor's PID
            (12002, 51116, "410"), // git under that shell
        ])
    }

    #[test]
    fn descendants_by_lineage_blocks_reused_pid_leak_into_supervisor_edge_and_tunnel() {
        let incident = incident_table();
        let mut tree = descendants_by_lineage(23860, &incident);
        tree.sort_unstable();
        assert_eq!(tree, vec![12001, 12002, 51116]);
        for spared in [50360, 24628, 50000, 47144] {
            assert!(!tree.contains(&spared), "reused PID must not reach {spared}");
        }

        // Ordinary tree keeps parents before children.
        let ordinary = proc_map(&[(10, 1, "10"), (11, 10, "20"), (12, 11, "30"), (13, 10, "25")]);
        assert_eq!(descendants_by_lineage(10, &ordinary), vec![11, 13, 12]);

        // Unknown ticks keep the link rather than falsely dropping it.
        assert!(started_no_earlier_than(
            &ProcInfo { ppid: 1, ticks: "".into() },
            &ProcInfo { ppid: 0, ticks: "5".into() },
        ));
        assert_eq!(
            descendants_by_lineage(10, &proc_map(&[(10, 1, "10"), (11, 10, "")])),
            vec![11]
        );

        // Survives a parent cycle without looping.
        assert_eq!(
            descendants_by_lineage(10, &proc_map(&[(10, 11, "5"), (11, 10, "5")])),
            vec![11]
        );

        // Missing root lists nothing (no creation time to validate against).
        assert!(descendants_by_lineage(99999, &proc_map(&[(5, 99999, "1")])).is_empty());
    }

    #[test]
    fn lineage_kill_targets_and_self_and_ancestors_match_ts_oracle() {
        let incident = incident_table();

        // Stopping server reaches its own tree and nothing the old supervisor started.
        let mut targets = lineage_kill_targets(23860, Some(&incident), &[50360, 24628], 50000);
        targets.sort_unstable();
        assert_eq!(targets, vec![12001, 12002, 23860, 51116]);

        // Unreadable, empty, or root-missing process list still yields `[root]`.
        assert_eq!(lineage_kill_targets(23860, None, &[], 50000), vec![23860]);
        assert_eq!(
            lineage_kill_targets(23860, Some(&HashMap::new()), &[], 50000),
            vec![23860]
        );
        assert_eq!(
            lineage_kill_targets(23860, Some(&proc_map(&[(1, 0, "1")])), &[], 50000),
            vec![23860]
        );

        // Never kills caller or ancestors, spares protected descendants, still kills root if
        // `protect` carries a stale PID that happens to equal `root_pid`.
        assert!(lineage_kill_targets(50000, Some(&incident), &[], 50000).is_empty());
        let spared = lineage_kill_targets(23860, Some(&incident), &[12001], 50000);
        assert!(spared.contains(&23860));
        assert!(!spared.contains(&12001));
        assert!(lineage_kill_targets(23860, Some(&incident), &[23860], 50000).contains(&23860));

        // Caller sits under root: caller and entire ancestor chain stay untouched.
        let under_root = lineage_kill_targets(23860, Some(&incident), &[], 12002);
        for pid in [12002, 51116, 12001, 23860] {
            assert!(!under_root.contains(&pid));
        }

        // self_and_ancestors stops where parent PID was reused by a younger process.
        assert_eq!(self_and_ancestors(50000, &incident), vec![50000]);
        assert_eq!(
            self_and_ancestors(12002, &incident),
            vec![12002, 51116, 12001, 23860, 50000]
        );
    }

    #[test]
    fn parse_process_list_tracked_merge_and_reap_plan_handle_orphans_and_pid_reuse() {
        let raw = "\
            50360|51116|100\r\n\
            24628|51116|101\r\n\
            50000|51116|200\r\n\
            23860|50000|220\r\n\
            12001|23860|300\r\n\
            51116|12001|400\r\n\
            12002|51116|410\r\n\
            77777|99999|250\r\n\
            bad-line\r\n";
        let procs = parse_process_list(raw);
        assert_eq!(procs.len(), 8);

        // Prior snapshot had live orphan 77777 (still same ticks) and dead/reused 88888.
        let prior = vec![
            TrackedProc { pid: 77777, ticks: "250".into() },
            TrackedProc { pid: 88888, ticks: "123".into() },
            TrackedProc { pid: 50360, ticks: "999".into() }, // stale ticks
        ];
        let merged = merge_tracked_descendants(&prior, 23860, &procs);
        let merged_pids: Vec<u32> = merged.iter().map(|t| t.pid).collect();
        assert_eq!(merged_pids, vec![12001, 12002, 51116, 77777]);

        // Reap plan kills verified orphan 77777, skips protected 50360 and self 50000, skips reused ticks.
        let tracked = vec![
            TrackedProc { pid: 77777, ticks: "250".into() },
            TrackedProc { pid: 50360, ticks: "100".into() },
            TrackedProc { pid: 50000, ticks: "200".into() },
            TrackedProc { pid: 12001, ticks: "999".into() }, // PID reused
            TrackedProc { pid: 12002, ticks: "".into() }, // empty ticks cannot prove identity
        ];
        let plan = plan_tracked_reap(&tracked, &procs, &[50360], 50000);
        assert_eq!(plan.trees, vec![(77777, vec![77777])]);
        assert_eq!(plan.skipped_messages.len(), 2);
        assert!(plan.skipped_messages.iter().any(|m| m.contains("Not reaping PID 50000: it is this process")));
        assert!(plan.skipped_messages.iter().any(|m| m.contains("Not reaping PID 50360: it is protected")));

        assert_eq!(killable_pids(&[0, 1, 50000, 77777], 50000), vec![77777]);
    }

    #[test]
    fn sdk_host_leftovers_are_added_to_what_is_still_running() {
        let procs = parse_process_list("10|1|100\r\n20|1|200\r\n30|1|300\r\n");
        let prior = vec![
            TrackedProc { pid: 10, ticks: "100".into() },
            TrackedProc { pid: 20, ticks: "999".into() }, // PID reused since
            TrackedProc { pid: 40, ticks: "400".into() }, // gone
        ];
        let got = add_tracked(&prior, &[(30, 300), (10, 100), (0, 5), (50, 0)], Some(&procs));
        assert_eq!(
            got,
            vec![TrackedProc { pid: 10, ticks: "100".into() }, TrackedProc { pid: 30, ticks: "300".into() }],
            "a live prior entry kept once, a reused or gone one dropped, the new leftover added, no PID 0 or unknown time"
        );
        // A leftover not in the table (it started after the table was read) is still recorded: the reap verifies it.
        let got = add_tracked(&[], &[(60, 600)], Some(&procs));
        assert_eq!(got, vec![TrackedProc { pid: 60, ticks: "600".into() }]);
        // A process table that could not be read drops nothing recorded before: the reap verifies each entry itself.
        let kept = add_tracked(&prior, &[(60, 600)], None);
        let kept_pids: Vec<u32> = kept.iter().map(|t| t.pid).collect();
        assert_eq!(kept_pids, vec![10, 20, 40, 60], "every prior entry kept as it was, the new one added");
        assert_eq!(kept[1], TrackedProc { pid: 20, ticks: "999".into() });
        // Reaped like any tracked descendant, its subtree included, once the server is stopped.
        let mut live = procs.clone();
        live.insert(60, ProcInfo { ppid: 1, ticks: "600".into() });
        live.insert(61, ProcInfo { ppid: 60, ticks: "610".into() });
        let plan = plan_tracked_reap(&got, &live, &[], 2);
        assert_eq!(plan.trees, vec![(60, vec![60, 61])]);
    }

    #[test]
    fn verified_descendant_targets_handles_missing_snapshot_missing_pin_and_reused_root() {
        let incident = incident_table();

        // Valid pinned root 23860 (ticks 220): returns ONLY verified descendants (parents-first),
        // never root 23860 itself, and never follows reused PID 51116 into older supervisor/edge/tunnel.
        let got = verified_descendant_targets(23860, Some(220), Some(&incident), &[50360, 24628], 50000);
        assert_eq!(got, vec![(12001, 300), (51116, 400), (12002, 410)]);
        assert!(!got.iter().any(|&(pid, _)| pid == 23860));

        // Missing snapshot: returns empty (root is terminated only via its owned handle).
        assert!(verified_descendant_targets(23860, Some(220), None, &[], 50000).is_empty());

        // Missing pin (None or 0): refuses to walk or select any PID from a later snapshot.
        assert!(verified_descendant_targets(23860, None, Some(&incident), &[], 50000).is_empty());
        assert!(verified_descendant_targets(23860, Some(0), Some(&incident), &[], 50000).is_empty());

        // Reused root (live ticks 220 != pinned ticks 150): refuses to touch reused root or its children.
        assert!(verified_descendant_targets(23860, Some(150), Some(&incident), &[], 50000).is_empty());

        // Absent root (not in snapshot): returns empty.
        let without_root: HashMap<u32, ProcInfo> = incident
            .iter()
            .filter(|&(&pid, _)| pid != 23860)
            .map(|(&pid, info)| (pid, info.clone()))
            .collect();
        assert!(verified_descendant_targets(23860, Some(220), Some(&without_root), &[], 50000).is_empty());

        // Descendants without valid non-zero ticks (or older than the pinned root via an
        // unknown-ticks intermediate) are skipped (never killed unverified).
        let unverified_kid = proc_map(&[
            (10, 1, "100"),
            (11, 10, ""),      // unknown ticks -> skipped
            (12, 10, "0"),     // zero ticks -> skipped
            (13, 10, "150"),   // verified -> kept
            (14, 11, "160"),   // child of 11 with verified ticks >= root -> kept
            (15, 11, "50"),    // older than root via unknown-ticks bridge -> skipped
        ]);
        assert_eq!(
            verified_descendant_targets(10, Some(100), Some(&unverified_kid), &[], 999),
            vec![(13, 150), (14, 160)]
        );

        // Caller or ancestor root is refused even with matching ticks.
        assert!(verified_descendant_targets(50000, Some(200), Some(&incident), &[], 50000).is_empty());
        assert!(verified_descendant_targets(23860, Some(220), Some(&incident), &[], 12002).is_empty());

        // Protected descendants are spared.
        assert_eq!(
            verified_descendant_targets(23860, Some(220), Some(&incident), &[51116], 50000),
            vec![(12001, 300), (12002, 410)]
        );
    }
}

/// On the Windows VM: what the SDK host hands the server (`ppm_sdk_host::proc::leftovers` of a CLI) is ended by the reap
/// a stopped server's supervisor (or its next start) runs, once that CLI is gone, and the record is gone afterwards.
#[cfg(all(windows, test))]
mod windows_tests {
    use super::*;
    use ppm_sdk_host::proc;

    #[test]
    fn a_recorded_sdk_host_leftover_is_reaped_with_its_children() {
        let home = tempfile::tempdir().unwrap();
        // The outer cmd stands for the CLI; the inner cmd and its ping for an MCP server run as `cmd /c …`.
        let mut cli = std::process::Command::new("cmd").args(["/c", "cmd /c ping -n 60 127.0.0.1 >NUL"]).spawn().unwrap();
        let start = proc::start_time(cli.id());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let leftovers = loop {
            let found = proc::leftovers(cli.id(), start.as_deref());
            if found.len() >= 2 {
                break found;
            }
            assert!(std::time::Instant::now() < deadline, "the inner cmd and ping never started: {found:?}");
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
        // The host's creation time and the server's process table name the same number for each.
        let procs = list_processes_win().unwrap();
        for l in &leftovers {
            assert_eq!(procs[&l.pid].ticks, l.created.to_string(), "PID {}", l.pid);
            assert_eq!(proc::start_time(l.pid), Some(l.created.to_string()), "PID {}", l.pid);
        }
        let extra: Vec<(u32, u64)> = leftovers.iter().map(|l| (l.pid, l.created)).collect();
        track_sdk_host_leftovers(home.path(), &extra);
        assert!(home.path().join("sdk-host-leftovers.json").exists());

        // The CLI ends; Windows leaves what it started running.
        cli.kill().unwrap();
        cli.wait().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let alive = |pid: u32, ticks: u64| proc::start_time(pid) == Some(ticks.to_string());
        assert!(extra.iter().all(|&(p, t)| alive(p, t)), "still running once the CLI is gone");

        assert!(reap_tracked_descendants(home.path(), &[]) >= 1);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while extra.iter().any(|&(p, t)| alive(p, t)) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(extra.iter().all(|&(p, t)| !alive(p, t)), "reaped: {extra:?}");
        assert!(!home.path().join("sdk-host-leftovers.json").exists(), "the record is removed after the reap");
    }
}
