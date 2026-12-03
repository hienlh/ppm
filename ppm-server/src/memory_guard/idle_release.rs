//! Pure idle & memory-pressure subprocess release picker
//! (`src/services/memory-guard/idle-subprocess-release.ts`).

use super::config::{below_free_gb, MemoryGuardSettings};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryPressure {
    None,
    Warn,
    Block,
}

#[derive(Debug, Clone)]
pub struct QuietSession {
    pub session_id: String,
    pub quiet_since: i64,
    pub waiting_for_memory: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseWhy {
    Idle,
    Memory,
    MemoryWait,
}

impl ReleaseWhy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Memory => "memory",
            Self::MemoryWait => "memory_wait",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasePick {
    pub session_id: String,
    pub why: ReleaseWhy,
}

/// Released under memory pressure per reading, at most (`memory_wait` releases are not counted).
pub const MAX_MEMORY_RELEASES_PER_TICK: usize = 3;
/// Minimum quiet time before a chat is released under the warn threshold.
pub const MIN_QUIET_UNDER_WARN_MS: i64 = 5 * 60_000;
/// Minimum quiet time before a chat is released under the block threshold.
pub const MIN_QUIET_UNDER_BLOCK_MS: i64 = 2 * 60_000;

/// How short of memory the machine is: under block, under warn, or neither.
pub fn pressure_of(free_mb: Option<i64>, s: &MemoryGuardSettings) -> MemoryPressure {
    let Some(mb) = free_mb else {
        return MemoryPressure::None;
    };
    if below_free_gb(mb, s.block_free_gb) {
        return MemoryPressure::Block;
    }
    if below_free_gb(mb, s.warn_free_gb) {
        MemoryPressure::Warn
    } else {
        MemoryPressure::None
    }
}

/// Which quiet sessions to release on this tick (`selectIdleReleases`).
pub fn select_idle_releases(
    quiet: &[QuietSession],
    now_ms: i64,
    idle_minutes: u64,
    pressure: MemoryPressure,
) -> Vec<ReleasePick> {
    let mut picks = Vec::new();
    let mut left: Vec<&QuietSession> = Vec::new();
    let idle_ms = (idle_minutes as i64).saturating_mul(60_000);
    for q in quiet {
        if q.waiting_for_memory {
            picks.push(ReleasePick {
                session_id: q.session_id.clone(),
                why: ReleaseWhy::MemoryWait,
            });
        } else if idle_minutes > 0 && now_ms.saturating_sub(q.quiet_since) >= idle_ms {
            picks.push(ReleasePick {
                session_id: q.session_id.clone(),
                why: ReleaseWhy::Idle,
            });
        } else {
            left.push(q);
        }
    }
    if pressure != MemoryPressure::None {
        let min_quiet = if pressure == MemoryPressure::Block {
            MIN_QUIET_UNDER_BLOCK_MS
        } else {
            MIN_QUIET_UNDER_WARN_MS
        };
        let mut by_oldest: Vec<&QuietSession> = left
            .into_iter()
            .filter(|q| now_ms.saturating_sub(q.quiet_since) >= min_quiet)
            .collect();
        by_oldest.sort_by_key(|q| q.quiet_since);
        for q in by_oldest.into_iter().take(MAX_MEMORY_RELEASES_PER_TICK) {
            picks.push(ReleasePick {
                session_id: q.session_id.clone(),
                why: ReleaseWhy::Memory,
            });
        }
    }
    picks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(id: &str, age_ms: i64, waiting: bool, now: i64) -> QuietSession {
        QuietSession {
            session_id: id.into(),
            quiet_since: now - age_ms,
            waiting_for_memory: waiting,
        }
    }

    #[test]
    fn memory_wait_idle_and_pressure_selection_matches_ts() {
        let now = 10_000_000;
        let quiet = vec![
            q("w1", 5_000, true, now),
            q("idle1", 11 * 60_000, false, now),
            q("m1", 6 * 60_000, false, now),
            q("m2", 8 * 60_000, false, now),
            q("m3", 7 * 60_000, false, now),
            q("m4", 5 * 60_000, false, now),
            q("fresh", 30_000, false, now),
        ];
        // Under Warn (5 min min quiet, max 3 pressure picks; memory_wait doesn't count against cap)
        let picks = select_idle_releases(&quiet, now, 10, MemoryPressure::Warn);
        assert_eq!(
            picks,
            vec![
                ReleasePick { session_id: "w1".into(), why: ReleaseWhy::MemoryWait },
                ReleasePick { session_id: "idle1".into(), why: ReleaseWhy::Idle },
                ReleasePick { session_id: "m2".into(), why: ReleaseWhy::Memory },
                ReleasePick { session_id: "m3".into(), why: ReleaseWhy::Memory },
                ReleasePick { session_id: "m1".into(), why: ReleaseWhy::Memory },
            ]
        );

        // Idle off (0) + Block pressure (2 min min quiet)
        let block_list = vec![
            q("b1", 3 * 60_000, false, now),
            q("b2", 60_000, false, now),
        ];
        let bpicks = select_idle_releases(&block_list, now, 0, MemoryPressure::Block);
        assert_eq!(bpicks, vec![ReleasePick { session_id: "b1".into(), why: ReleaseWhy::Memory }]);
    }
}
