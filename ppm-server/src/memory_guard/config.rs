//! PPM's memory guard thresholds and Settings -> Tools helpers (`src/shared/memory-guard.ts`).

use serde_json::Value;

pub const DEFAULT_MEMORY_WARN_FREE_GB: f64 = 15.0;
pub const DEFAULT_MEMORY_BLOCK_FREE_GB: f64 = 10.0;
pub const DEFAULT_IDLE_CLI_RELEASE_MINUTES: u64 = 10;
/// Whether heavy commands queue behind each other at all (ppm-rs only, `ai.heavy_gate_enabled`). Off by default:
/// with it off a heavy command never waits for another one; only the low-memory hold still applies.
pub const DEFAULT_HEAVY_GATE_ENABLED: bool = false;
/// With the queue on: heavy jobs (test runs, type checks, builds, e2e) that may run at once while memory is
/// plentiful; 1 = one at a time, 0 = no limit (ppm-rs only, `ai.heavy_jobs_max`).
pub const DEFAULT_HEAVY_JOBS_MAX: usize = 3;
pub const MAX_HEAVY_JOBS_MAX: usize = 8;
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
    pub heavy_gate_enabled: bool,
    pub heavy_jobs_max: usize,
}

impl Default for MemoryGuardSettings {
    fn default() -> Self {
        Self {
            warn_free_gb: DEFAULT_MEMORY_WARN_FREE_GB,
            block_free_gb: DEFAULT_MEMORY_BLOCK_FREE_GB,
            idle_cli_release_minutes: DEFAULT_IDLE_CLI_RELEASE_MINUTES,
            heavy_gate_enabled: DEFAULT_HEAVY_GATE_ENABLED,
            heavy_jobs_max: DEFAULT_HEAVY_JOBS_MAX,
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

/// Whole number of heavy jobs from 0 (no limit) to `MAX_HEAVY_JOBS_MAX`.
pub fn valid_heavy_jobs_max(v: &Value) -> Option<usize> {
    let n = v.as_f64()?;
    (n.is_finite()
        && n.fract() == 0.0
        && (0.0..=MAX_HEAVY_JOBS_MAX as f64).contains(&n))
    .then_some(n as usize)
}

/// Resolved settings with defaults for anything missing or invalid.
pub fn memory_guard_settings(ai: &Value) -> MemoryGuardSettings {
    let warn_free_gb = ai
        .get("memory_warn_free_gb")
        .filter(|v| is_valid_free_gb(v))
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_MEMORY_WARN_FREE_GB);
    let block_free_gb = ai
        .get("memory_block_free_gb")
        .filter(|v| is_valid_free_gb(v))
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_MEMORY_BLOCK_FREE_GB);
    let idle_cli_release_minutes = ai
        .get("idle_cli_release_minutes")
        .filter(|v| is_valid_idle_cli_release_minutes(v))
        .and_then(Value::as_f64)
        .map(|n| n as u64)
        .unwrap_or(DEFAULT_IDLE_CLI_RELEASE_MINUTES);
    let heavy_jobs_max = ai
        .get("heavy_jobs_max")
        .and_then(valid_heavy_jobs_max)
        .unwrap_or(DEFAULT_HEAVY_JOBS_MAX);
    let heavy_gate_enabled = ai
        .get("heavy_gate_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(DEFAULT_HEAVY_GATE_ENABLED);
    MemoryGuardSettings {
        warn_free_gb,
        block_free_gb,
        idle_cli_release_minutes,
        heavy_gate_enabled,
        heavy_jobs_max,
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

        assert_eq!(memory_guard_settings(&json!({})).heavy_jobs_max, 3);
        assert_eq!(memory_guard_settings(&json!({"heavy_jobs_max": 1})).heavy_jobs_max, 1);
        assert_eq!(memory_guard_settings(&json!({"heavy_jobs_max": 8})).heavy_jobs_max, 8);
        assert_eq!(memory_guard_settings(&json!({"heavy_jobs_max": 0})).heavy_jobs_max, 0);
        for bad in [json!(9), json!(2.5), json!(-1), json!("3"), json!(null)] {
            assert_eq!(memory_guard_settings(&json!({ "heavy_jobs_max": bad })).heavy_jobs_max, 3);
        }
        // the queue is off unless switched on
        assert!(!memory_guard_settings(&json!({})).heavy_gate_enabled);
        assert!(!memory_guard_settings(&json!({"heavy_gate_enabled": "yes"})).heavy_gate_enabled);
        assert!(memory_guard_settings(&json!({"heavy_gate_enabled": true})).heavy_gate_enabled);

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
}
