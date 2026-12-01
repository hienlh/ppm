//! Whether the service may start at all, and when this run must end.
//!
//! A test install has two limits, both enforced by the service itself:
//! - every run stops after at most 15 minutes ([`MAX_RUN_SECS`]);
//! - after `expiresAt` (written by `install.ps1`, 2 hours after install by default) the service
//!   refuses to start and a running one stops.
//!
//! A real install (`mode: real`, written only by the installer's `-Real`) has neither: it runs until
//! it is stopped. The mode is read from a file in the admin-only install folder; nothing is written back.

use crate::config::{Mode, SpikeConfig};

/// One run of the service never lasts longer than this.
pub const MAX_RUN_SECS: u64 = 15 * 60;
/// An install may not be valid for longer than this, whatever `config.json` says.
pub const MAX_LIFETIME_SECS: u64 = 4 * 60 * 60;
/// Tolerated clock difference between the installer's clock reading and the service's.
const CLOCK_SLACK_SECS: u64 = 5 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Expired { expired_secs_ago: u64 },
    LifetimeTooLong { secs: u64 },
    InstalledInFuture,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Expired { expired_secs_ago } => write!(f, "expired {expired_secs_ago} s ago; reinstall to use again"),
            Refusal::LifetimeTooLong { secs } => {
                write!(f, "config allows {secs} s of use, more than the {MAX_LIFETIME_SECS} s cap")
            }
            Refusal::InstalledInFuture => write!(f, "installedAt is in the future; clock or config is wrong"),
        }
    }
}

/// Unix time (seconds) at which this run must stop (`None`: a real install, no deadline), or why
/// it may not start.
pub fn run_deadline(now: u64, cfg: &SpikeConfig) -> Result<Option<u64>, Refusal> {
    if cfg.installed_at > now + CLOCK_SLACK_SECS {
        return Err(Refusal::InstalledInFuture);
    }
    if cfg.mode == Mode::Real {
        return Ok(None);
    }
    let lifetime = cfg.expires_at.saturating_sub(cfg.installed_at);
    if lifetime > MAX_LIFETIME_SECS {
        return Err(Refusal::LifetimeTooLong { secs: lifetime });
    }
    if cfg.expires_at <= now {
        return Err(Refusal::Expired { expired_secs_ago: now - cfg.expires_at });
    }
    let run = cfg.max_run_secs.unwrap_or(MAX_RUN_SECS).clamp(1, MAX_RUN_SECS);
    Ok(Some((now + run).min(cfg.expires_at)))
}

/// Wall-clock milliseconds, for session and code lifetimes.
pub fn unix_now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(installed_at: u64, expires_at: u64, max_run_secs: Option<u64>) -> SpikeConfig {
        SpikeConfig {
            version: 1,
            code_sha256: None,
            relay: true,
            port: 8444,
            installed_at,
            expires_at,
            max_run_secs,
            capture: "gdi".into(),
            mode: Mode::Test,
            codec: Default::default(),
        }
    }

    #[test]
    fn a_run_lasts_at_most_fifteen_minutes() {
        let c = cfg(1_000, 1_000 + 7_200, None);
        assert_eq!(run_deadline(1_100, &c), Ok(Some(1_100 + 900)));
    }

    #[test]
    fn a_run_never_outlives_the_install() {
        let c = cfg(1_000, 8_200, None);
        assert_eq!(run_deadline(8_000, &c), Ok(Some(8_200)));
    }

    #[test]
    fn config_can_shorten_but_not_lengthen_a_run() {
        assert_eq!(run_deadline(1_100, &cfg(1_000, 8_200, Some(2))), Ok(Some(1_102)));
        assert_eq!(run_deadline(1_100, &cfg(1_000, 8_200, Some(99_999))), Ok(Some(2_000)));
        assert_eq!(run_deadline(1_100, &cfg(1_000, 8_200, Some(0))), Ok(Some(1_101)));
    }

    #[test]
    fn refuses_once_expired() {
        let c = cfg(1_000, 8_200, None);
        assert_eq!(run_deadline(8_200, &c), Err(Refusal::Expired { expired_secs_ago: 0 }));
        assert_eq!(run_deadline(9_000, &c), Err(Refusal::Expired { expired_secs_ago: 800 }));
    }

    #[test]
    fn refuses_a_hand_lengthened_lifetime() {
        let c = cfg(1_000, 1_000 + MAX_LIFETIME_SECS + 1, None);
        assert!(matches!(run_deadline(1_100, &c), Err(Refusal::LifetimeTooLong { .. })));
    }

    #[test]
    fn a_real_install_has_no_deadline_and_no_expiry() {
        let mut c = cfg(1_000, 0, Some(2));
        c.mode = Mode::Real;
        assert_eq!(run_deadline(1_100, &c), Ok(None));
        assert_eq!(run_deadline(1_000 + 10 * 365 * 86_400, &c), Ok(None), "years later it still starts");
        c.installed_at = 1_000_000;
        assert_eq!(run_deadline(1_000, &c), Err(Refusal::InstalledInFuture));
    }

    #[test]
    fn refuses_an_install_time_in_the_future() {
        let c = cfg(10_000, 12_000, None);
        assert_eq!(run_deadline(1_000, &c), Err(Refusal::InstalledInFuture));
        assert!(run_deadline(10_000 - 60, &c).is_ok());
    }
}
