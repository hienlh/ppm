//! Locking a door after repeated failed sign-ins, one door at a time: probing the relay through PPM
//! never locks the direct port, and the reverse.
//!
//! - After [`FAILURES_PER_BLOCK`] failures in a row the path closes for 15 minutes; each further
//!   block within a day lasts twice as long as the one before (capped at a day).
//! - [`DAY_FAILURE_LIMIT`] failures within 24 hours turn the path off until an administrator resets
//!   it. A success clears the run of failures, not the daily count.
//! - The state is saved after every change (`state\lockout.json`, SYSTEM and Administrators only),
//!   so stopping and starting the service does not wipe it.
//!
//! Times are Unix seconds passed in by the caller, so tests drive the clock.

use crate::handshake::Path;
use serde::{Deserialize, Serialize};

pub const FAILURES_PER_BLOCK: u32 = 5;
pub const FIRST_BLOCK_SECS: u64 = 15 * 60;
pub const MAX_BLOCK_SECS: u64 = 24 * 60 * 60;
pub const DAY_FAILURE_LIMIT: usize = 20;
const DAY_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Open,
    Blocked { until: u64 },
    /// Off until an administrator resets it.
    Disabled,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathLockout {
    consecutive: u32,
    blocked_until: u64,
    /// Start times of blocks within the last day; their number sets the next block's length.
    block_starts: Vec<u64>,
    /// Failure times within the last day.
    failures: Vec<u64>,
    disabled: bool,
}

impl PathLockout {
    fn forget_old(&mut self, now: u64) {
        let keep = |t: &u64| now.saturating_sub(*t) < DAY_SECS;
        self.block_starts.retain(keep);
        self.failures.retain(keep);
    }

    pub fn gate(&self, now: u64) -> Gate {
        if self.disabled {
            Gate::Disabled
        } else if now < self.blocked_until {
            Gate::Blocked { until: self.blocked_until }
        } else {
            Gate::Open
        }
    }

    /// Record one failed sign-in and return the gate it leaves behind.
    pub fn record_failure(&mut self, now: u64) -> Gate {
        self.strike(now, true)
    }

    /// A failure that may block the path for a while but never turns it off for the day: an old
    /// viewer left running after a protocol change knocks on the door forever, and turning the
    /// direct path off for that would leave only RDP or TeamViewer.
    pub fn record_short_failure(&mut self, now: u64) -> Gate {
        self.strike(now, false)
    }

    fn strike(&mut self, now: u64, daily: bool) -> Gate {
        self.forget_old(now);
        if daily {
            self.failures.push(now);
            if self.failures.len() >= DAY_FAILURE_LIMIT {
                self.disabled = true;
                return Gate::Disabled;
            }
        }
        self.consecutive += 1;
        if self.consecutive >= FAILURES_PER_BLOCK {
            self.consecutive = 0;
            let doublings = self.block_starts.len().min(16) as u32;
            let secs = (FIRST_BLOCK_SECS << doublings).min(MAX_BLOCK_SECS);
            self.block_starts.push(now);
            self.blocked_until = now + secs;
        }
        self.gate(now)
    }

    pub fn record_success(&mut self) {
        self.consecutive = 0;
    }
}

/// Every door's state, as saved on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lockouts {
    pub direct: PathLockout,
    pub relay: PathLockout,
    /// Missing from files written before the tunnel door existed: a clean slate.
    #[serde(default)]
    pub tunnel: PathLockout,
}

impl Lockouts {
    pub fn path(&mut self, path: Path) -> &mut PathLockout {
        match path {
            Path::Direct => &mut self.direct,
            Path::Relay => &mut self.relay,
            Path::Tunnel => &mut self.tunnel,
        }
    }

    /// A missing or unreadable file counts as a clean slate only when it is missing: an unreadable
    /// one keeps every door shut, so corrupting it never reopens a disabled path.
    pub fn load(file: &std::path::Path) -> Self {
        match std::fs::read_to_string(file) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| Self::both_disabled()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(_) => Self::both_disabled(),
        }
    }

    fn both_disabled() -> Self {
        let off = PathLockout { disabled: true, ..PathLockout::default() };
        Self { direct: off.clone(), relay: off.clone(), tunnel: off }
    }

    /// Write a temporary file next to it, then rename over: a crash never leaves half a file.
    pub fn save(&self, file: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fail(l: &mut PathLockout, now: u64, times: u32) -> Gate {
        let mut g = Gate::Open;
        for _ in 0..times {
            g = l.record_failure(now);
        }
        g
    }

    #[test]
    fn five_failures_close_the_path_for_fifteen_minutes() {
        let mut l = PathLockout::default();
        assert_eq!(fail(&mut l, 1_000, 4), Gate::Open);
        assert_eq!(l.record_failure(1_000), Gate::Blocked { until: 1_000 + FIRST_BLOCK_SECS });
        assert_eq!(l.gate(1_000 + FIRST_BLOCK_SECS - 1), Gate::Blocked { until: 1_000 + FIRST_BLOCK_SECS });
        assert_eq!(l.gate(1_000 + FIRST_BLOCK_SECS), Gate::Open);
    }

    #[test]
    fn each_block_in_a_day_is_twice_as_long_and_a_quiet_day_resets_it() {
        let mut l = PathLockout::default();
        let t1 = 0;
        assert_eq!(fail(&mut l, t1, 5), Gate::Blocked { until: t1 + 900 });
        let t2 = t1 + 900;
        assert_eq!(fail(&mut l, t2, 5), Gate::Blocked { until: t2 + 1_800 });
        let t3 = t2 + 1_800;
        assert_eq!(fail(&mut l, t3, 5), Gate::Blocked { until: t3 + 3_600 });
        // A day after the last block, the next one is back to 15 minutes.
        let later = t3 + DAY_SECS + 1;
        assert_eq!(fail(&mut l, later, 5), Gate::Blocked { until: later + 900 });
    }

    #[test]
    fn twenty_failures_in_a_day_turn_the_path_off_for_good() {
        let mut l = PathLockout::default();
        let mut now = 0;
        for round in 0..3 {
            assert!(matches!(fail(&mut l, now, 5), Gate::Blocked { .. }), "round {round}");
            now = match l.gate(now) {
                Gate::Blocked { until } => until,
                other => panic!("{other:?}"),
            };
        }
        assert_eq!(fail(&mut l, now, 4), Gate::Open, "19 failures so far");
        assert_eq!(l.record_failure(now), Gate::Disabled);
        assert_eq!(l.gate(now + 30 * DAY_SECS), Gate::Disabled, "only an administrator reopens it");
    }

    #[test]
    fn a_success_clears_the_run_but_not_the_daily_count() {
        let mut l = PathLockout::default();
        fail(&mut l, 0, 4);
        l.record_success();
        assert_eq!(fail(&mut l, 0, 4), Gate::Open, "the run of failures started over");
        assert_eq!(l.failures.len(), 8);
    }

    #[test]
    fn short_failures_block_for_a_while_but_never_turn_the_path_off() {
        let mut l = PathLockout::default();
        let mut now = 0;
        for _ in 0..10 {
            assert!(matches!(l.record_short_failure(now), Gate::Open | Gate::Blocked { .. }));
            now += 3_600;
        }
        for _ in 0..40 {
            l.record_short_failure(now);
        }
        assert_ne!(l.gate(now + 30 * DAY_SECS), Gate::Disabled, "never disabled by short failures");
        assert!(matches!(l.gate(now), Gate::Blocked { .. }), "but still blocked for a while");
    }

    #[test]
    fn the_two_paths_lock_independently() {
        let mut both = Lockouts::default();
        fail(both.path(Path::Relay), 0, 5);
        assert!(matches!(both.relay.gate(1), Gate::Blocked { .. }));
        assert_eq!(both.direct.gate(1), Gate::Open);
    }

    #[test]
    fn state_survives_a_restart_and_a_corrupt_file_keeps_doors_shut() {
        let dir = std::env::temp_dir().join(format!("ppm-ch-lockout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("state").join("lockout.json");
        assert_eq!(Lockouts::load(&file), Lockouts::default(), "no file yet: clean slate");
        let mut both = Lockouts::default();
        fail(both.path(Path::Direct), 50, 5);
        both.save(&file).unwrap();
        assert_eq!(Lockouts::load(&file), both);
        std::fs::write(&file, b"{ not json").unwrap();
        let loaded = Lockouts::load(&file);
        assert_eq!(loaded.direct.gate(0), Gate::Disabled);
        assert_eq!(loaded.relay.gate(0), Gate::Disabled);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
