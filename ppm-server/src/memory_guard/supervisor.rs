//! Supervisor half of the memory guard (`src/services/supervisor-memory-guard.ts`).

use super::pulse::{describe_growth, fastest_growth, MemoryPulse};
use crate::{
    assistant::restart_news::StartReason,
    metrics::{commit_exhausted, read_system_commit, SystemCommit},
    supervisor::MemoryGuardHook,
};
use std::sync::Mutex;

pub const OOM_BACKOFF_BASE_MS: u64 = 15_000;
pub const OOM_BACKOFF_MAX_MS: u64 = 120_000;
/// Longest wait for memory before starting the server anyway (10 minutes).
pub const MAX_MEMORY_WAIT_MS: u64 = 10 * 60_000;
/// How long health misses under low memory are forgiven before they count again (10 minutes).
pub const LOW_MEMORY_HEALTH_GRACE_MS: i64 = 10 * 60_000;
/// How often the supervisor reads free commit while it waits (15 seconds).
pub const MEMORY_POLL_MS: u64 = 15_000;

/// Wait before the `n`th memory restart in a row (1-based).
pub fn oom_backoff_ms(n: u32) -> u64 {
    let shift = n.saturating_sub(1).min(16);
    OOM_BACKOFF_BASE_MS
        .saturating_mul(1u64 << shift)
        .min(OOM_BACKOFF_MAX_MS)
}

fn fmt_gb1(mb: i64) -> String {
    format!("{:.1}", mb as f64 / 1024.0)
}

/// Start reason for a server restarted after an out-of-memory exit (`oomExitReason`).
pub fn oom_exit_reason(
    exit_code: Option<i32>,
    signal: &str,
    up_for_s: u64,
    commit: &SystemCommit,
    pulse: Option<&MemoryPulse>,
) -> StartReason {
    let code_str = exit_code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "null".into());
    let mut parts = vec![format!(
        "the server exited (exit {code_str}, signal {signal}, after {up_for_s}s) with {} of {} GB of commit free",
        fmt_gb1(commit.free_mb),
        fmt_gb1(commit.limit_mb)
    )];
    if let Some(growth) = pulse.and_then(|p| fastest_growth(&p.samples)) {
        parts.push(format!("{} before it", describe_growth(&growth)));
    }
    StartReason {
        kind: "oom".into(),
        detail: Some(parts.join("; ")),
        requested_by: None,
    }
}

/// Whether a missed health probe counts toward killing the server (`healthMissCounts`).
pub fn health_miss_counts(
    exhausted: bool,
    low_since: Option<i64>,
    now_ms: i64,
) -> (bool, Option<i64>) {
    if !exhausted {
        return (true, None);
    }
    let since = low_since.unwrap_or(now_ms);
    (now_ms.saturating_sub(since) >= LOW_MEMORY_HEALTH_GRACE_MS, Some(since))
}

/// Live OS-backed `MemoryGuardHook` installed by the supervisor.
#[derive(Default)]
pub struct LiveMemoryGuardHook {
    health_low_since: Mutex<Option<i64>>,
}

impl LiveMemoryGuardHook {
    pub fn new() -> Self {
        Self::default()
    }
}

impl MemoryGuardHook for LiveMemoryGuardHook {
    fn read_commit(&self) -> Option<SystemCommit> {
        read_system_commit()
    }

    fn memory_exhausted(&self) -> bool {
        commit_exhausted(read_system_commit().as_ref())
    }

    fn health_miss_counts(&self, now_ms: i64) -> bool {
        let exhausted = self.memory_exhausted();
        let mut guard = self
            .health_low_since
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (counts, next_since) = health_miss_counts(exhausted, *guard, now_ms);
        *guard = next_since;
        counts
    }

    fn reset_health_grace(&self) {
        *self
            .health_low_since
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn oom_backoff_ms(&self, n: u32) -> u64 {
        oom_backoff_ms(n)
    }

    fn max_memory_wait_ms(&self) -> u64 {
        MAX_MEMORY_WAIT_MS
    }

    fn memory_poll_ms(&self) -> u64 {
        MEMORY_POLL_MS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_guard::pulse::{PulseBranch, PulseCommit, PulseSample};

    #[test]
    fn oom_backoff_doubles_up_to_cap() {
        assert_eq!(oom_backoff_ms(1), 15_000);
        assert_eq!(oom_backoff_ms(2), 30_000);
        assert_eq!(oom_backoff_ms(3), 60_000);
        assert_eq!(oom_backoff_ms(4), 120_000);
        assert_eq!(oom_backoff_ms(5), 120_000);
    }

    #[test]
    fn health_miss_grace_forgives_for_ten_minutes_then_counts() {
        let t0 = 1_000_000;
        let (counts, since) = health_miss_counts(true, None, t0);
        assert!(!counts);
        assert_eq!(since, Some(t0));

        let (counts2, since2) = health_miss_counts(true, since, t0 + LOW_MEMORY_HEALTH_GRACE_MS - 1);
        assert!(!counts2);
        assert_eq!(since2, Some(t0));

        let (counts3, since3) = health_miss_counts(true, since2, t0 + LOW_MEMORY_HEALTH_GRACE_MS);
        assert!(counts3);
        assert_eq!(since3, Some(t0));

        let (counts4, since4) = health_miss_counts(false, since3, t0 + LOW_MEMORY_HEALTH_GRACE_MS + 100);
        assert!(counts4);
        assert_eq!(since4, None);
    }

    #[test]
    fn oom_exit_reason_includes_pulse_growth_when_present() {
        let commit = SystemCommit { free_mb: 1024, limit_mb: 32 * 1024 };
        let no_pulse = oom_exit_reason(Some(137), "SIGKILL", 45, &commit, None);
        assert_eq!(no_pulse.kind, "oom");
        assert_eq!(
            no_pulse.detail.as_deref(),
            Some("the server exited (exit 137, signal SIGKILL, after 45s) with 1.0 of 32.0 GB of commit free")
        );

        let pulse = MemoryPulse {
            pid: 99,
            samples: vec![
                PulseSample {
                    t: 10_000,
                    commit: Some(PulseCommit { free_mb: 4096, limit_mb: 32 * 1024 }),
                    branches: vec![PulseBranch {
                        pid: 500,
                        name: "claude".into(),
                        session: Some("abc".into()),
                        label: None,
                        tree_mb: 1200,
                    }],
                    children_mb: Some(1200),
                    mcp_servers: Some(1),
                    chats: Vec::new(),
                },
                PulseSample {
                    t: 40_000,
                    commit: Some(PulseCommit { free_mb: 1024, limit_mb: 32 * 1024 }),
                    branches: vec![PulseBranch {
                        pid: 500,
                        name: "claude".into(),
                        session: Some("abc".into()),
                        label: None,
                        tree_mb: 3700,
                    }],
                    children_mb: Some(3700),
                    mcp_servers: Some(1),
                    chats: Vec::new(),
                },
            ],
        };
        let with_pulse = oom_exit_reason(None, "none", 45, &commit, Some(&pulse));
        assert_eq!(
            with_pulse.detail.as_deref(),
            Some("the server exited (exit null, signal none, after 45s) with 1.0 of 32.0 GB of commit free; chat session abc grew from 1200 MB to 3700 MB in 30 s before it")
        );
    }
}
