//! PPM's memory guard thresholds and Settings -> Tools helpers (`src/shared/memory-guard.ts`).

use serde_json::Value;
use std::sync::atomic::{AtomicI64, Ordering};

/// The most free memory the warning asks for, on a machine big enough to keep that much free.
pub const DEFAULT_MEMORY_WARN_FREE_GB: f64 = 15.0;
/// The most free memory heavy commands are held for, on a machine big enough to keep that much free.
pub const DEFAULT_MEMORY_BLOCK_FREE_GB: f64 = 10.0;
/// Share of the machine's commit limit the unset warn and hold floors may be, so a small machine is not always under them.
const WARN_SHARE_OF_LIMIT: f64 = 0.30;
const BLOCK_SHARE_OF_LIMIT: f64 = 0.20;
/// The smallest floor a scaled default gets, so a tiny machine still has one.
const MIN_SCALED_FLOOR_GB: f64 = 0.5;

/// The machine's commit limit in MB as the memory watcher last read it; `0` until it has (and in tests).
static MACHINE_LIMIT_MB: AtomicI64 = AtomicI64::new(0);

/// Records the machine's commit limit, from which the unset floors scale (`scaled_floors_gb`).
/// Tests share one process and many feed the watcher a made-up commit, so there it records nothing: a test that wants
/// a machine's size says so with `memory_guard_settings_for`.
pub fn note_machine_limit_mb(limit_mb: i64) {
    if !cfg!(test) {
        MACHINE_LIMIT_MB.store(limit_mb, Ordering::Relaxed);
    }
}

fn machine_limit_mb() -> Option<i64> {
    Some(MACHINE_LIMIT_MB.load(Ordering::Relaxed)).filter(|v| *v > 0)
}

/// The warn and hold floors (GB) a machine with `limit_mb` of commit gets when the user has not set them: the fixed
/// 15 and 10 GB, but at most 30% and 20% of the limit, in halves of a GB (never below half a GB, hold never above warn).
/// A machine whose limit is unknown, or big enough, gets the fixed figures.
pub fn scaled_floors_gb(limit_mb: Option<i64>) -> (f64, f64) {
    let Some(limit_gb) = limit_mb.filter(|v| *v > 0).map(|v| v as f64 / 1024.0) else {
        return (DEFAULT_MEMORY_WARN_FREE_GB, DEFAULT_MEMORY_BLOCK_FREE_GB);
    };
    let scale = |share: f64, fixed: f64| ((limit_gb * share).min(fixed) * 2.0).floor() / 2.0;
    let block = scale(BLOCK_SHARE_OF_LIMIT, DEFAULT_MEMORY_BLOCK_FREE_GB).max(MIN_SCALED_FLOOR_GB);
    let warn = scale(WARN_SHARE_OF_LIMIT, DEFAULT_MEMORY_WARN_FREE_GB).max(block);
    (warn, block)
}
pub const DEFAULT_IDLE_CLI_RELEASE_MINUTES: u64 = 10;
pub const MAX_MEMORY_FREE_GB: f64 = 512.0;
pub const MAX_IDLE_CLI_RELEASE_MINUTES: u64 = 7 * 24 * 60;

pub const MEMORY_WAIT_TOOL: &str = "memory_wait";
pub const MIN_MEMORY_WAIT_FREE_GB: f64 = 1.0;
pub const MAX_MEMORY_WAIT_FREE_GB: f64 = 512.0;
pub const DEFAULT_MEMORY_WAIT_HOURS: f64 = 6.0;
pub const MAX_MEMORY_WAIT_HOURS: f64 = 24.0;
pub const MAX_MEMORY_WAIT_NOTE_CHARS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemoryGuardSettings {
    pub warn_free_gb: f64,
    pub block_free_gb: f64,
    pub idle_cli_release_minutes: u64,
}

impl Default for MemoryGuardSettings {
    fn default() -> Self {
        Self {
            warn_free_gb: DEFAULT_MEMORY_WARN_FREE_GB,
            block_free_gb: DEFAULT_MEMORY_BLOCK_FREE_GB,
            idle_cli_release_minutes: DEFAULT_IDLE_CLI_RELEASE_MINUTES,
        }
    }
}

/// A free-commit threshold: a finite number of GB from 0 (off) to `MAX_MEMORY_FREE_GB`, halves allowed.
pub fn is_valid_free_gb(v: &Value) -> bool {
    v.as_f64().is_some_and(|n| {
        n.is_finite()
            && (0.0..=MAX_MEMORY_FREE_GB).contains(&n)
            && (n * 2.0).round() == n * 2.0
    })
}

/// Whole number of minutes from 0 (off) to `MAX_IDLE_CLI_RELEASE_MINUTES`.
pub fn is_valid_idle_cli_release_minutes(v: &Value) -> bool {
    v.as_f64().is_some_and(|n| {
        n.is_finite()
            && n.fract() == 0.0
            && (0.0..=MAX_IDLE_CLI_RELEASE_MINUTES as f64).contains(&n)
    })
}

/// Resolved settings with defaults for anything missing or invalid; the floors default to the machine's own
/// (`scaled_floors_gb`, from the commit limit the memory watcher noted).
pub fn memory_guard_settings(ai: &Value) -> MemoryGuardSettings {
    memory_guard_settings_for(ai, machine_limit_mb())
}

/// `memory_guard_settings` for a machine with `limit_mb` of commit (`None`: unknown).
pub fn memory_guard_settings_for(ai: &Value, limit_mb: Option<i64>) -> MemoryGuardSettings {
    let (default_warn, default_block) = scaled_floors_gb(limit_mb);
    let warn_free_gb = ai
        .get("memory_warn_free_gb")
        .filter(|v| is_valid_free_gb(v))
        .and_then(Value::as_f64)
        .unwrap_or(default_warn);
    let block_free_gb = ai
        .get("memory_block_free_gb")
        .filter(|v| is_valid_free_gb(v))
        .and_then(Value::as_f64)
        .unwrap_or(default_block);
    let idle_cli_release_minutes = ai
        .get("idle_cli_release_minutes")
        .filter(|v| is_valid_idle_cli_release_minutes(v))
        .and_then(Value::as_f64)
        .map(|n| n as u64)
        .unwrap_or(DEFAULT_IDLE_CLI_RELEASE_MINUTES);
    MemoryGuardSettings {
        warn_free_gb,
        block_free_gb,
        idle_cli_release_minutes,
    }
}

/// Memory guard settings from a raw `ai` config value (JSON string, object, or missing).
#[cfg_attr(not(test), allow(dead_code))]
pub fn memory_guard_from_raw(raw: Option<&Value>) -> MemoryGuardSettings {
    match raw {
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(v) if v.is_object() => memory_guard_settings(&v),
            _ => MemoryGuardSettings::default(),
        },
        Some(v) if v.is_object() => memory_guard_settings(v),
        _ => MemoryGuardSettings::default(),
    }
}

/// Why an AI chat may not set the heavy-job floor `ai.memory_block_free_gb` to `new_gb` from a command line
/// (`ppm ai set`, `ppm config set`): it may raise the floor, never lower it (0 included), because a chat must not get
/// past PPM's memory guard. `ai` is the stored `ai` settings, from which the floor in force is read.
pub fn lowered_floor_refusal(ai: &Value, new_gb: f64) -> Option<String> {
    let current = memory_guard_settings(ai).block_free_gb;
    (new_gb < current).then(|| {
        format!(
            "\"ai.memory_block_free_gb\" is the free memory under which PPM holds heavy jobs: an AI chat may raise it but \
             not lower it ({} GB now, {} GB asked). Lowering it is the user's, in PPM's Settings → AI Provider or through \
             the PPM Assistant, which asks the user on a card. When a heavy job is held, call memory_wait with the free GB \
             it needs and end your turn.",
            fmt_gb_number(current),
            fmt_gb_number(new_gb)
        )
    })
}

/// Whether `free_mb` is below a threshold in GB; a threshold of 0 is off.
pub fn below_free_gb(free_mb: i64, threshold_gb: f64) -> bool {
    threshold_gb > 0.0 && (free_mb as f64) < threshold_gb * 1024.0
}

/// Whether `memory_wait` is enabled in Settings -> Tools (default: on).
pub fn memory_wait_tool_on(ai: &Value) -> bool {
    ai["ppm_tools"][MEMORY_WAIT_TOOL].as_bool().unwrap_or(true)
}

/// Formats a GB threshold the way JavaScript interpolates a number (e.g. `10` -> `"10"`, `10.5` -> `"10.5"`).
pub fn fmt_gb_number(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.0e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_and_validation_match_ts() {
        assert_eq!(memory_guard_settings(&json!({})), MemoryGuardSettings::default());
        assert_eq!(memory_guard_settings_for(&json!({}), None), MemoryGuardSettings::default());
        assert!(is_valid_free_gb(&json!(0)));
        assert!(is_valid_free_gb(&json!(15.5)));
        assert!(is_valid_free_gb(&json!(512)));
        assert!(!is_valid_free_gb(&json!(1.3)));
        assert!(!is_valid_free_gb(&json!(-1)));
        assert!(!is_valid_free_gb(&json!(513)));
        assert!(!is_valid_free_gb(&json!("10")));

        assert!(is_valid_idle_cli_release_minutes(&json!(0)));
        assert!(is_valid_idle_cli_release_minutes(&json!(10)));
        assert!(is_valid_idle_cli_release_minutes(&json!(10080)));
        assert!(!is_valid_idle_cli_release_minutes(&json!(10081)));
        assert!(!is_valid_idle_cli_release_minutes(&json!(2.5)));
        assert!(!is_valid_idle_cli_release_minutes(&json!(-1)));

        let parsed = memory_guard_settings(&json!({
            "memory_warn_free_gb": 12.5,
            "memory_block_free_gb": 0,
            "idle_cli_release_minutes": 30,
        }));
        assert_eq!(parsed.warn_free_gb, 12.5);
        assert_eq!(parsed.block_free_gb, 0.0);
        assert_eq!(parsed.idle_cli_release_minutes, 30);

        let from_str = memory_guard_from_raw(Some(&json!(r#"{"memory_warn_free_gb":20}"#)));
        assert_eq!(from_str.warn_free_gb, 20.0);
        assert_eq!(from_str.block_free_gb, DEFAULT_MEMORY_BLOCK_FREE_GB);

        assert!(!below_free_gb(0, 0.0));
        assert!(below_free_gb(10 * 1024 - 1, 10.0));
        assert!(!below_free_gb(10 * 1024, 10.0));

        assert!(memory_wait_tool_on(&json!({})));
        assert!(!memory_wait_tool_on(&json!({"ppm_tools": {"memory_wait": false}})));
        assert!(memory_wait_tool_on(&json!({"ppm_tools": {"memory_wait": true}})));
    }

    #[test]
    fn an_ai_chat_may_raise_the_floor_but_never_lower_it() {
        let set = json!({"memory_block_free_gb": 10});
        let r = lowered_floor_refusal(&set, 6.0).expect("lowering is refused");
        assert!(r.contains("10 GB now, 6 GB asked"), "{r}");
        assert!(r.contains("Settings → AI Provider") && r.contains("PPM Assistant") && r.contains("memory_wait"), "{r}");
        assert!(lowered_floor_refusal(&set, 0.0).is_some(), "0 (off) is the lowest of all");
        assert!(lowered_floor_refusal(&set, 10.0).is_none(), "the same value changes nothing");
        assert!(lowered_floor_refusal(&set, 12.5).is_none(), "raising is fine");
        // Unset: the floor in force is the default.
        assert!(lowered_floor_refusal(&json!({}), 9.5).is_some());
        assert!(lowered_floor_refusal(&json!({"memory_block_free_gb": 0}), 0.0).is_none());
    }

    const GB: i64 = 1024;

    /// The floors nobody set follow the machine: the fixed 15 and 10 GB where the commit limit is big enough, a share
    /// of it where it is not, so a small machine is not always under them.
    #[test]
    fn unset_floors_scale_down_on_a_small_machine_and_stay_fixed_on_a_big_one() {
        assert_eq!(scaled_floors_gb(None), (15.0, 10.0), "an unknown machine gets the fixed floors");
        assert_eq!(scaled_floors_gb(Some(0)), (15.0, 10.0));
        assert_eq!(scaled_floors_gb(Some(64 * GB)), (15.0, 10.0), "20% of 64 GB is more than 10");
        assert_eq!(scaled_floors_gb(Some(50 * GB)), (15.0, 10.0), "20% of 50 GB is exactly 10");
        assert_eq!(scaled_floors_gb(Some(32 * GB)), (9.5, 6.0), "30% of 32 GB is 9.6, 20% is 6.4");
        assert_eq!(scaled_floors_gb(Some(16 * GB)), (4.5, 3.0), "30% of 16 GB is 4.8, 20% is 3.2");
        let tiny = scaled_floors_gb(Some(GB));
        assert_eq!(tiny, (0.5, 0.5), "never below half a GB, and the hold floor never above the warn floor");
        for limit in [GB, 2 * GB, 4 * GB, 8 * GB, 24 * GB, 40 * GB, 80 * GB] {
            let (warn, block) = scaled_floors_gb(Some(limit));
            assert!(block <= warn && block >= 0.5 && warn <= 15.0 && block <= 10.0, "{limit}: {warn}/{block}");
            assert!(is_valid_free_gb(&json!(warn)) && is_valid_free_gb(&json!(block)), "{limit}: halves of a GB");
        }
    }

    /// A value the user set always wins over the machine's, including 0 (off); an unset one is the machine's.
    #[test]
    fn a_value_the_user_set_wins_over_the_machines_floors() {
        let small = Some(16 * GB);
        let unset = memory_guard_settings_for(&json!({}), small);
        assert_eq!((unset.warn_free_gb, unset.block_free_gb), (4.5, 3.0));
        let explicit = memory_guard_settings_for(&json!({"memory_warn_free_gb": 15, "memory_block_free_gb": 10}), small);
        assert_eq!((explicit.warn_free_gb, explicit.block_free_gb), (15.0, 10.0), "his own numbers stay put on any machine");
        let off = memory_guard_settings_for(&json!({"memory_block_free_gb": 0}), small);
        assert_eq!((off.warn_free_gb, off.block_free_gb), (4.5, 0.0), "0 still means never");
        let bad = memory_guard_settings_for(&json!({"memory_block_free_gb": 1.3}), small);
        assert_eq!(bad.block_free_gb, 3.0, "an invalid value is the machine's default");
        assert_eq!(unset.idle_cli_release_minutes, DEFAULT_IDLE_CLI_RELEASE_MINUTES);
    }
}
