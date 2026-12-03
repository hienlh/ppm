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
                Some(pid) => reaper::snapshot_cli_leftovers(&[pid]),
                None => Vec::new(),
            }
        }

        /// Called after a CLI exited cleanly on stdin EOF: drops the Job Object (reaping any
        /// lingering in-job processes) and schedules the delayed `(pid, started_at)` leftover
        /// reaper for any non-shell MCP children that escaped or pre-dated Job assignment.
        pub(crate) fn finish_and_reap(
            &mut self,
            session_label: impl Into<String>,
            leftovers: Vec<reaper::CliLeftover>,
        ) {
            self.terminated = true;
            // Closing a KILL_ON_JOB_CLOSE handle reaps any lingering in-job MCP children.
            drop(self.job.take());
            drop(self.pinned.take());
            if !leftovers.is_empty() {
                let label = session_label.into();
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    rt.spawn(async move {
                        let _ = reaper::reap_cli_leftovers(label, leftovers, LEFTOVER_REAP_GRACE)
                            .await;
                    });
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
