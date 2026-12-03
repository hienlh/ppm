//! Windows process-tree lifecycle management for chat CLIs (Claude, Codex, Cursor, agy):
//! - Reuses `terminal::proc_id::win::{PinnedProcess, JobObject}` (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`)
//!   so CLI trees and their MCP children terminate cleanly on cancel, drop, or server exit.
//! - Falls back to creation-time lineage tree kill (`lineage.rs`) so children spawned before Job
//!   assignment or outside a Job Object are still reaped without following reused PIDs.
//! - Pairs graceful releases with `reaper.rs` (`snapshot_cli_leftovers` + delayed `reap_cli_leftovers`)
//!   verified by `(pid, started_at, creation_ticks)`.
//! - Raises demoted Task Scheduler priorities back to normal at startup (`priority.rs`).

pub(crate) mod lineage;
pub(crate) mod priority;
pub(crate) mod reaper;

#[cfg(windows)]
mod cli_guard {
    use super::{lineage, reaper};
    use crate::terminal::proc_id::win::{JobObject, PinnedProcess};
    use std::time::Duration;

    const LEFTOVER_REAP_GRACE: Duration = Duration::from_secs(3);

    /// Owns the Windows Job Object and creation-time-pinned root handle for one spawned chat CLI.
    /// Dropping without `finish_and_reap` terminates the entire tree (Job Object + verified lineage).
    pub(crate) struct CliProcessTree {
        pid: Option<u32>,
        pinned: Option<PinnedProcess>,
        job: Option<JobObject>,
        terminated: bool,
    }

    impl CliProcessTree {
        pub(crate) fn attach(pid: Option<u32>) -> Self {
            let pinned = pid.and_then(|p| PinnedProcess::open(p, true).ok());
            let job = pinned.as_ref().and_then(JobObject::create_and_assign);
            Self {
                pid,
                pinned,
                job,
                terminated: false,
            }
        }

        /// Snapshot non-shell MCP descendants while the CLI is still alive (or just exited).
        pub(crate) fn snapshot_leftovers(&self) -> Vec<reaper::CliLeftover> {
            match self.pid {
                Some(pid) => {
                    let min_ticks = self.pinned.as_ref().and_then(|p| p.creation_time_100ns());
                    reaper::snapshot_cli_leftovers(&[(pid, min_ticks)])
                }
                None => Vec::new(),
            }
        }

        /// Called after a CLI exited cleanly on stdin EOF: disarms `KILL_ON_JOB_CLOSE` so
        /// background shell-tool processes are spared and MCP children get their grace window,
        /// then schedules the delayed `(pid, started_at, creation_ticks)` leftover reaper.
        pub(crate) fn finish_and_reap(
            &mut self,
            session_label: impl Into<String>,
            leftovers: Vec<reaper::CliLeftover>,
        ) {
            if self.terminated {
                return;
            }
            self.terminated = true;
            drop(self.pinned.take());
            let held_job = if let Some(job) = self.job.take() {
                if job.disarm_kill_on_close() {
                    drop(job);
                    None
                } else {
                    Some(job)
                }
            } else {
                None
            };
            if !leftovers.is_empty() || held_job.is_some() {
                let label = session_label.into();
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    rt.spawn(async move {
                        if !leftovers.is_empty() {
                            let _ = reaper::reap_cli_leftovers(
                                label,
                                leftovers,
                                LEFTOVER_REAP_GRACE,
                            )
                            .await;
                        } else if held_job.is_some() {
                            tokio::time::sleep(LEFTOVER_REAP_GRACE).await;
                        }
                        drop(held_job);
                    });
                } else {
                    drop(held_job);
                }
            }
        }

        /// Immediately terminate the CLI and its entire verified lineage subtree.
        pub(crate) fn terminate(&mut self) {
            if self.terminated {
                return;
            }
            self.terminated = true;
            // Snapshot creation-time lineage BEFORE killing the root so children are captured
            // while their parent link is still live, even if Job assignment failed or raced.
            let targets = self
                .pid
                .map(|p| lineage::collect_live_lineage_targets(p, &[]))
                .unwrap_or_default();
            if let Some(job) = self.job.take() {
                job.terminate();
            }
            if let Some(pinned) = self.pinned.take() {
                let _ = pinned.terminate();
            }
            if !targets.is_empty() {
                lineage::kill_verified_targets(&targets);
            }
        }
    }

    impl Drop for CliProcessTree {
        fn drop(&mut self) {
            self.terminate();
        }
    }
}

#[cfg(windows)]
pub(crate) use cli_guard::CliProcessTree;

#[cfg(all(windows, test))]
mod windows_tests {
    use super::{lineage, CliProcessTree};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    fn windows_cli_process_tree_terminates_parent_and_child_subtree() {
        let mut child = Command::new("cmd.exe")
            .args(["/c", "ping -n 30 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn cmd.exe");
        let root_pid = child.id();
        let mut tree = CliProcessTree::attach(Some(root_pid));

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut tracked_kids: Vec<(u32, String)> = Vec::new();
        let mut root_ticks = String::new();
        while Instant::now() < deadline {
            if let Some(procs) = lineage::list_processes_win() {
                if let Some(root) = procs.get(&root_pid) {
                    root_ticks = root.ticks.clone();
                }
                let kids = lineage::descendants_by_lineage(root_pid, &procs);
                if !kids.is_empty() {
                    tracked_kids = kids
                        .into_iter()
                        .filter_map(|p| procs.get(&p).map(|i| (p, i.ticks.clone())))
                        .collect();
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            !tracked_kids.is_empty(),
            "expected cmd.exe (pid {root_pid}) to spawn ping.exe descendant"
        );

        tree.terminate();
        let _ = child.wait();

        let reap_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let procs = lineage::list_processes_win().unwrap_or_default();
            let root_alive = procs
                .get(&root_pid)
                .is_some_and(|i| root_ticks.is_empty() || i.ticks == root_ticks);
            let kids_alive = tracked_kids.iter().any(|(pid, ticks)| {
                procs
                    .get(pid)
                    .is_some_and(|i| ticks.is_empty() || i.ticks == *ticks)
            });
            if !root_alive && !kids_alive {
                break;
            }
            assert!(
                Instant::now() < reap_deadline,
                "process tree survived terminate(): root_alive={root_alive} kids={tracked_kids:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
