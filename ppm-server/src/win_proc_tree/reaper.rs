//! Windows CLI leftover reaper (`b22b8718:src/services/cli-leftover-reaper.ts` and Windows
//! `SYSTEM_PROCESS_INFORMATION` parsing from `b22b8718:src/services/process-tree-memory.ts`).
//!
//! Snapshots non-shell descendants (MCP servers like `cmd /c npx @playwright/mcp` + `node`)
//! below a chat CLI before or around release, then after a grace window ends only those still
//! matching `(pid, started_at)` (and `FILETIME` creation ticks on Windows) so a reused PID is
//! never touched. Shell tool branches (`bash`, `sh`, `zsh`, `powershell`, `pwsh`, `conhost`,
//! `git`) are excluded just as TS excludes them.

use std::collections::{HashMap, HashSet, VecDeque};

// 64-bit Windows `SYSTEM_PROCESS_INFORMATION` offsets (verified against `process-tree-memory.ts`).
const P_NEXT: usize = 0x00;
const P_CREATE_TIME: usize = 0x20;
const P_IMAGE_NAME_LENGTH: usize = 0x38;
const P_IMAGE_NAME_BUFFER: usize = 0x40;
const P_PID: usize = 0x50;
const P_PARENT_PID: usize = 0x58;
pub(crate) const SYSTEM_PROCESS_INFO_MIN_SIZE: usize = 0x100;
/// 100 ns ticks between 1601-01-01 (`FILETIME` epoch) and 1970-01-01 (Unix epoch).
pub(crate) const EPOCH_TICKS: i64 = 116_444_736_000_000_000;

/// Programs a CLI runs its own shell tools in: what runs below them (e.g. a background dev
/// server) is left alone by the leftover reaper, matching TS `cli-leftover-reaper.ts`.
const SHELLS: &[&str] = &["bash", "sh", "zsh", "powershell", "pwsh", "conhost", "git"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessEntry {
    pub pid: u32,
    pub ppid: u32,
    /// Image name, lowercased with `.exe`/`.cmd`/`.bat`/`.com` dropped and capped at 40 chars.
    pub name: String,
    /// Raw Windows `FILETIME` creation ticks (100 ns since 1601-01-01); 0 when unknown.
    pub create_time_100ns: u64,
    /// Milliseconds since Unix epoch (matches TS `ProcessMemoryEntry.startedAt`).
    pub started_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Descendant {
    pub entry: ProcessEntry,
    pub depth: usize,
    /// Direct child of `root_pid` this process descends from (itself when `depth == 1`).
    pub branch_pid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CliLeftover {
    pub pid: u32,
    pub started_at: u64,
    /// Exact 100 ns `FILETIME` creation ticks when read from `NtQuerySystemInformation`.
    pub create_time_100ns: Option<u64>,
}

/// Normalize a Windows image name (`processName` in `process-tree-memory.ts`).
pub(crate) fn process_name(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let stripped = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .or_else(|| lower.strip_suffix(".bat"))
        .or_else(|| lower.strip_suffix(".com"))
        .unwrap_or(&lower);
    let capped: String = stripped.chars().take(40).collect();
    if capped.is_empty() {
        "unknown".into()
    } else {
        capped
    }
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

fn read_i64_le(buf: &[u8], off: usize) -> i64 {
    i64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

/// Parse a 64-bit Windows `SystemProcessInformation` buffer into `ProcessEntry` rows
/// (`parseWindowsProcessList` in `process-tree-memory.ts`).
pub(crate) fn parse_windows_process_list(buf: &[u8], base_addr: u64) -> Vec<ProcessEntry> {
    let mut out = Vec::new();
    let mut at: usize = 0;
    loop {
        if at.saturating_add(SYSTEM_PROCESS_INFO_MIN_SIZE) > buf.len() {
            break;
        }
        let pid_u64 = read_u64_le(buf, at + P_PID);
        let ppid_u64 = read_u64_le(buf, at + P_PARENT_PID);
        let pid = u32::try_from(pid_u64).unwrap_or(0);
        let ppid = u32::try_from(ppid_u64).unwrap_or(0);
        let mut raw_name = if pid == 0 {
            "idle".to_string()
        } else {
            "system".to_string()
        };
        let name_bytes = usize::from(read_u16_le(buf, at + P_IMAGE_NAME_LENGTH));
        let name_ptr = read_u64_le(buf, at + P_IMAGE_NAME_BUFFER);
        if name_bytes >= 2 && name_ptr >= base_addr {
            if let Ok(offset) = usize::try_from(name_ptr - base_addr) {
                if let Some(end) = offset.checked_add(name_bytes) {
                    if end <= buf.len() {
                        let units: Vec<u16> = buf[offset..end]
                            .chunks_exact(2)
                            .map(|c| u16::from_le_bytes([c[0], c[1]]))
                            .collect();
                        let decoded = String::from_utf16_lossy(&units);
                        if !decoded.is_empty() {
                            raw_name = decoded;
                        }
                    }
                }
            }
        }
        let created = read_i64_le(buf, at + P_CREATE_TIME);
        let create_time_100ns = if created > 0 { created as u64 } else { 0 };
        let started_at = if created > EPOCH_TICKS {
            ((created - EPOCH_TICKS) / 10_000) as u64
        } else {
            0
        };
        out.push(ProcessEntry {
            pid,
            ppid,
            name: process_name(&raw_name),
            create_time_100ns,
            started_at,
        });
        let next = read_u32_le(buf, at + P_NEXT) as usize;
        if next == 0 {
            break;
        }
        let Some(next_at) = at.checked_add(next) else {
            break;
        };
        if next_at <= at {
            break;
        }
        at = next_at;
    }
    out
}

/// Every process below `root_pid` whose start time is no earlier than its parent's
/// (`descendantsOf` in `process-tree-memory.ts`). If `root_pid` itself has already exited,
/// direct children naming `ppid == root_pid` are still discovered; when
/// `root_min_create_time_100ns` is provided (from `PinnedProcess::creation_time_100ns`),
/// older unrelated processes whose dead parent happened to share `root_pid` (and their
/// subtrees) are still rejected.
pub(crate) fn descendants_of_since(
    root_pid: u32,
    root_min_create_time_100ns: Option<u64>,
    list: &[ProcessEntry],
) -> Vec<Descendant> {
    let mut by_parent: HashMap<u32, Vec<&ProcessEntry>> = HashMap::new();
    let mut by_pid: HashMap<u32, &ProcessEntry> = HashMap::with_capacity(list.len());
    for p in list {
        by_pid.insert(p.pid, p);
        if p.pid == p.ppid {
            continue;
        }
        by_parent.entry(p.ppid).or_default().push(p);
    }

    let mut queue: VecDeque<(&ProcessEntry, usize, u32)> = VecDeque::new();
    let root = by_pid.get(&root_pid).copied();
    if let (Some(r), Some(expected_ticks)) = (root, root_min_create_time_100ns) {
        // Root PID is live with a different creation time: PID was reused by an unrelated process.
        if r.create_time_100ns > 0 && r.create_time_100ns != expected_ticks {
            return Vec::new();
        }
    }
    if let Some(children) = by_parent.get(&root_pid) {
        for &c in children {
            let allowed = match root {
                Some(r) => started_no_earlier(c, r),
                None => match root_min_create_time_100ns {
                    Some(min_ticks) if c.create_time_100ns > 0 => c.create_time_100ns >= min_ticks,
                    _ => true,
                },
            };
            if allowed {
                queue.push_back((c, 1, c.pid));
            }
        }
    }

    let mut out = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    seen.insert(root_pid);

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
                if started_no_earlier(c, p) {
                    queue.push_back((c, depth + 1, branch_pid));
                }
            }
        }
    }
    out
}

fn started_no_earlier(child: &ProcessEntry, parent: &ProcessEntry) -> bool {
    if child.create_time_100ns > 0 && parent.create_time_100ns > 0 {
        child.create_time_100ns >= parent.create_time_100ns
    } else {
        child.started_at >= parent.started_at
    }
}

/// Non-shell MCP subtrees below `cli_roots` (`(pid, optional_root_creation_ticks)`), matching
/// `cliDescendants` in `cli-leftover-reaper.ts`. Direct children whose normalized name is in
/// `SHELLS` (and everything below them) are excluded.
pub(crate) fn cli_descendants_for_roots(
    list: &[ProcessEntry],
    cli_roots: &[(u32, Option<u64>)],
) -> Vec<CliLeftover> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for &(pid, min_ticks) in cli_roots {
        let tree = descendants_of_since(pid, min_ticks, list);
        let shell_branches: HashSet<u32> = tree
            .iter()
            .filter(|d| d.depth == 1 && SHELLS.contains(&d.entry.name.as_str()))
            .map(|d| d.branch_pid)
            .collect();
        for d in tree {
            if !shell_branches.contains(&d.branch_pid) && seen.insert(d.entry.pid) {
                out.push(CliLeftover {
                    pid: d.entry.pid,
                    started_at: d.entry.started_at,
                    create_time_100ns: (d.entry.create_time_100ns > 0)
                        .then_some(d.entry.create_time_100ns),
                });
            }
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn cli_descendants(list: &[ProcessEntry], cli_pids: &[u32]) -> Vec<CliLeftover> {
    let roots: Vec<(u32, Option<u64>)> = cli_pids.iter().map(|&pid| (pid, None)).collect();
    cli_descendants_for_roots(list, &roots)
}

/// Which entries in `snapshot` are still the exact same live processes in `list`
/// (`stillRunning` in `cli-leftover-reaper.ts`).
pub(crate) fn still_running(snapshot: &[CliLeftover], list: &[ProcessEntry]) -> Vec<CliLeftover> {
    let by_pid: HashMap<u32, &ProcessEntry> = list.iter().map(|p| (p.pid, p)).collect();
    snapshot
        .iter()
        .copied()
        .filter(|s| {
            let Some(&live) = by_pid.get(&s.pid) else {
                return false;
            };
            if live.started_at != s.started_at {
                return false;
            }
            if let Some(expected_ticks) = s.create_time_100ns {
                if live.create_time_100ns > 0 && live.create_time_100ns != expected_ticks {
                    return false;
                }
            }
            true
        })
        .collect()
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::terminal::proc_id::win::PinnedProcess;
    use crate::win_proc_tree::lineage::{self_and_ancestors, ProcInfo};
    use std::ffi::c_void;
    use std::time::Duration;

    const SYSTEM_PROCESS_INFORMATION: u32 = 5;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
    const MAX_PROCESS_INFO_BYTES: usize = 64 * 1024 * 1024;

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQuerySystemInformation(
            system_information_class: u32,
            system_information: *mut c_void,
            system_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    /// Reads the entire Windows process list in one `NtQuerySystemInformation` call.
    pub(crate) fn read_windows_process_list() -> Option<Vec<ProcessEntry>> {
        let mut size: usize = 256 * 1024;
        for _ in 0..8 {
            // 8-byte aligned buffer (`Vec<u64>`) matching `SYSTEM_PROCESS_INFORMATION` alignment.
            let words = size.div_ceil(8);
            let mut storage = vec![0u64; words];
            let byte_len = u32::try_from(words.checked_mul(8)?).ok()?;
            let mut ret_len: u32 = 0;
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_PROCESS_INFORMATION,
                    storage.as_mut_ptr().cast::<c_void>(),
                    byte_len,
                    &mut ret_len,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                let needed = (ret_len as usize).saturating_add(64 * 1024);
                size = needed.max(size.saturating_mul(2)).min(MAX_PROCESS_INFO_BYTES);
                continue;
            }
            if status < 0 {
                return None;
            }
            let used = (ret_len as usize).min(words * 8);
            let base_addr = storage.as_ptr() as u64;
            let bytes =
                unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), used) };
            return Some(parse_windows_process_list(bytes, base_addr));
        }
        None
    }

    /// Snapshot non-shell MCP descendants of `cli_roots` right now. Never panics.
    pub(crate) fn snapshot_cli_leftovers(cli_roots: &[(u32, Option<u64>)]) -> Vec<CliLeftover> {
        if cli_roots.is_empty() {
            return Vec::new();
        }
        let Some(list) = read_windows_process_list() else {
            return Vec::new();
        };
        cli_descendants_for_roots(&list, cli_roots)
    }

    /// After `grace`, end whatever of `snapshot` is still the exact same live process (verifying
    /// `(pid, started_at, creation_ticks)` and sparing the server and its ancestors).
    pub(crate) async fn reap_cli_leftovers(
        session_label: String,
        snapshot: Vec<CliLeftover>,
        grace: Duration,
    ) -> usize {
        if snapshot.is_empty() {
            return 0;
        }
        tokio::time::sleep(grace).await;
        tokio::task::spawn_blocking(move || {
            let Some(list) = read_windows_process_list() else {
                return 0;
            };
            let self_pid = std::process::id();
            let proc_map: HashMap<u32, ProcInfo> = list
                .iter()
                .map(|p| {
                    (
                        p.pid,
                        ProcInfo {
                            ppid: p.ppid,
                            ticks: if p.create_time_100ns > 0 {
                                p.create_time_100ns.to_string()
                            } else {
                                String::new()
                            },
                        },
                    )
                })
                .collect();
            let own: HashSet<u32> = self_and_ancestors(self_pid, &proc_map).into_iter().collect();

            let survivors = still_running(&snapshot, &list);
            let mut ended = 0usize;
            for target in survivors.into_iter().rev() {
                if target.pid <= 1 || own.contains(&target.pid) {
                    continue;
                }
                let Some(expected_ticks) = target.create_time_100ns.filter(|&t| t > 0) else {
                    continue;
                };
                if PinnedProcess::terminate_if_matches(target.pid, expected_ticks) {
                    ended += 1;
                }
            }
            if ended > 0 {
                eprintln!(
                    "[cli-reaper] session={session_label} ended {ended} process(es) its released CLI left running"
                );
            }
            ended
        })
        .await
        .unwrap_or(0)
    }
}

#[cfg(windows)]
pub(crate) use imp::{read_windows_process_list, reap_cli_leftovers, snapshot_cli_leftovers};

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(pid: u32, ppid: u32, name: &str, started_at: u64) -> ProcessEntry {
        ProcessEntry {
            pid,
            ppid,
            name: name.into(),
            create_time_100ns: 0,
            started_at,
        }
    }

    #[test]
    fn cli_descendants_captures_mcp_subtrees_and_excludes_shell_branches() {
        let list = vec![
            entry(1, 0, "ppm-server", 1),
            entry(10, 1, "claude", 2),
            entry(11, 10, "cmd", 3),
            entry(12, 11, "node", 4),
            entry(20, 1, "claude", 5),
        ];

        assert_eq!(
            cli_descendants(&list, &[10]),
            vec![
                CliLeftover { pid: 11, started_at: 3, create_time_100ns: None },
                CliLeftover { pid: 12, started_at: 4, create_time_100ns: None },
            ]
        );

        // Shell tool branches (bash -> node dev server) are left alone, matching TS.
        let mut with_shell = list.clone();
        with_shell.push(entry(13, 10, "bash", 6));
        with_shell.push(entry(14, 13, "node", 7));
        with_shell.push(entry(15, 10, "pwsh", 8));
        with_shell.push(entry(16, 15, "python", 9));
        assert_eq!(
            cli_descendants(&with_shell, &[10]),
            vec![
                CliLeftover { pid: 11, started_at: 3, create_time_100ns: None },
                CliLeftover { pid: 12, started_at: 4, create_time_100ns: None },
            ]
        );

        // CLI already exited: children are still found via their retained ppid.
        let cli_gone: Vec<ProcessEntry> = list.into_iter().filter(|p| p.pid != 10).collect();
        assert_eq!(
            cli_descendants(&cli_gone, &[10]),
            vec![
                CliLeftover { pid: 11, started_at: 3, create_time_100ns: None },
                CliLeftover { pid: 12, started_at: 4, create_time_100ns: None },
            ]
        );
    }

    #[test]
    fn descendants_of_rejects_older_reused_ppid_links() {
        let list = vec![
            entry(10, 1, "claude", 100),
            entry(11, 10, "node", 105),
            // Unrelated older process whose dead parent happened to have PID 10.
            entry(99, 10, "unrelated", 50),
            entry(100, 99, "unrelated-child", 60),
        ];
        let found: Vec<u32> = cli_descendants(&list, &[10])
            .into_iter()
            .map(|c| c.pid)
            .collect();
        assert_eq!(found, vec![11]);
    }

    #[test]
    fn descendants_of_since_rejects_older_reused_ppid_subtrees_after_root_exits() {
        // Root PID 10 already exited (absent from list), but we pinned its creation ticks at 5000.
        let list = vec![
            // Real MCP child started after root 10.
            ProcessEntry { pid: 11, ppid: 10, name: "node".into(), create_time_100ns: 5100, started_at: 51 },
            // Unrelated older process whose dead parent happened to have PID 10, plus its younger child.
            ProcessEntry { pid: 99, ppid: 10, name: "unrelated".into(), create_time_100ns: 2000, started_at: 20 },
            ProcessEntry { pid: 100, ppid: 99, name: "unrelated-child".into(), create_time_100ns: 6000, started_at: 60 },
        ];
        let found: Vec<u32> = cli_descendants_for_roots(&list, &[(10, Some(5000))])
            .into_iter()
            .map(|c| c.pid)
            .collect();
        assert_eq!(found, vec![11]);

        // Root PID 10 was reused by a newer unrelated process (ticks 9000 != pinned 5000):
        // must return empty so neither the reused root's children nor older entries are touched.
        let reused_root_list = vec![
            ProcessEntry { pid: 10, ppid: 1, name: "other".into(), create_time_100ns: 9000, started_at: 90 },
            ProcessEntry { pid: 11, ppid: 10, name: "node".into(), create_time_100ns: 9100, started_at: 91 },
        ];
        assert!(cli_descendants_for_roots(&reused_root_list, &[(10, Some(5000))]).is_empty());
    }

    #[test]
    fn still_running_matches_exact_pid_and_start_time_and_skips_reused_pids() {
        let snapshot = vec![
            CliLeftover { pid: 11, started_at: 3, create_time_100ns: Some(1000) },
            CliLeftover { pid: 12, started_at: 4, create_time_100ns: Some(2000) },
            CliLeftover { pid: 13, started_at: 5, create_time_100ns: Some(3000) },
        ];
        let later = vec![
            ProcessEntry { pid: 11, ppid: 0, name: "cmd".into(), create_time_100ns: 1000, started_at: 3 },
            // Reused PID 12 with a different start time.
            ProcessEntry { pid: 12, ppid: 0, name: "other".into(), create_time_100ns: 9999, started_at: 99 },
        ];
        let pids: Vec<u32> = still_running(&snapshot, &later)
            .into_iter()
            .map(|c| c.pid)
            .collect();
        assert_eq!(pids, vec![11]);
    }

    #[test]
    fn parse_windows_process_list_decodes_chained_entries_names_and_timestamps() {
        let base_addr: u64 = 0x1000_0000;
        let name1: Vec<u16> = "Node.EXE".encode_utf16().collect();
        let name1_bytes = name1.len() * 2;
        let stride0 = SYSTEM_PROCESS_INFO_MIN_SIZE + name1_bytes;
        let stride1 = SYSTEM_PROCESS_INFO_MIN_SIZE;
        let mut buf = vec![0u8; stride0 + stride1];

        // Entry 0: PID 42, PPID 10, "Node.EXE", created = Unix 1_700_000_000_000 ms.
        let created0 = EPOCH_TICKS + 1_700_000_000_000i64 * 10_000;
        buf[P_NEXT..P_NEXT + 4].copy_from_slice(&(stride0 as u32).to_le_bytes());
        buf[P_CREATE_TIME..P_CREATE_TIME + 8].copy_from_slice(&created0.to_le_bytes());
        buf[P_IMAGE_NAME_LENGTH..P_IMAGE_NAME_LENGTH + 2]
            .copy_from_slice(&(name1_bytes as u16).to_le_bytes());
        let name1_off = SYSTEM_PROCESS_INFO_MIN_SIZE;
        buf[P_IMAGE_NAME_BUFFER..P_IMAGE_NAME_BUFFER + 8]
            .copy_from_slice(&(base_addr + name1_off as u64).to_le_bytes());
        buf[P_PID..P_PID + 8].copy_from_slice(&42u64.to_le_bytes());
        buf[P_PARENT_PID..P_PARENT_PID + 8].copy_from_slice(&10u64.to_le_bytes());
        for (i, u) in name1.iter().enumerate() {
            buf[name1_off + i * 2..name1_off + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }

        // Entry 1: PID 0 (idle), no image name, next = 0.
        buf[stride0 + P_PID..stride0 + P_PID + 8].copy_from_slice(&0u64.to_le_bytes());

        let parsed = parse_windows_process_list(&buf, base_addr);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].pid, 42);
        assert_eq!(parsed[0].ppid, 10);
        assert_eq!(parsed[0].name, "node");
        assert_eq!(parsed[0].started_at, 1_700_000_000_000);
        assert_eq!(parsed[0].create_time_100ns, created0 as u64);
        assert_eq!(parsed[1].pid, 0);
        assert_eq!(parsed[1].name, "idle");
        assert_eq!(parsed[1].started_at, 0);
    }

    #[test]
    fn process_name_strips_windows_extensions_and_caps_at_40_chars() {
        assert_eq!(process_name("Claude.EXE"), "claude");
        assert_eq!(process_name("npx.CMD"), "npx");
        assert_eq!(process_name("run.bat"), "run");
        assert_eq!(process_name("foo.com"), "foo");
        assert_eq!(process_name(""), "unknown");
        assert_eq!(process_name(&"a".repeat(60)).len(), 40);
    }

    #[cfg(windows)]
    #[test]
    fn windows_read_process_list_matches_self_pinned_creation_time() {
        let self_pid = std::process::id();
        let pinned = crate::terminal::proc_id::win::PinnedProcess::open(self_pid, false)
            .expect("open self process");
        let expected_ticks = pinned.creation_time_100ns().expect("self creation time");
        assert!(expected_ticks > 0);
        let list = imp::read_windows_process_list().expect("NtQuerySystemInformation");
        let me = list
            .iter()
            .find(|e| e.pid == self_pid)
            .expect("self PID present in SYSTEM_PROCESS_INFORMATION");
        assert_eq!(me.create_time_100ns, expected_ticks);
        assert!(me.started_at > 1_500_000_000_000);
    }
}
