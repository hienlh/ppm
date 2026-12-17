//! The two settings of PPM's own wakes (ppm/371), kept in the `ai` settings object like the memory guard's:
//! - `ai.stall_wake_minutes`: how long a chat on duty may stay quiet with nothing to wake it before PPM wakes it
//!   (`stall_wakes`). 10 by default.
//! - `ai.wait_chain_wake_minutes`: how long a chat may leave another chat waiting for its answer before PPM wakes it
//!   (`wait_chains`). 15 by default.
//!
//! A whole number of minutes from 0 (off) to [`MAX_WAKE_MINUTES`]; anything else reads as the default. Both are a fix
//! for a PPM fault, not a personal rule, so they are on for everyone.
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

pub(crate) const STALL_KEY: &str = "stall_wake_minutes";
pub(crate) const WAIT_CHAIN_KEY: &str = "wait_chain_wake_minutes";
pub(crate) const DEFAULT_STALL_WAKE_MINUTES: u64 = 10;
pub(crate) const DEFAULT_WAIT_CHAIN_WAKE_MINUTES: u64 = 15;
/// A day: past it the wake would come too late to matter.
pub(crate) const MAX_WAKE_MINUTES: u64 = 24 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WakeSettings {
    /// 0 = off.
    pub stall_minutes: u64,
    /// 0 = off.
    pub wait_chain_minutes: u64,
}

impl Default for WakeSettings {
    fn default() -> Self {
        Self { stall_minutes: DEFAULT_STALL_WAKE_MINUTES, wait_chain_minutes: DEFAULT_WAIT_CHAIN_WAKE_MINUTES }
    }
}

impl WakeSettings {
    /// Both wakes off: what a test that does not set them gets.
    pub(crate) fn off() -> Self {
        Self { stall_minutes: 0, wait_chain_minutes: 0 }
    }

    pub(crate) fn to_json(self) -> Value {
        json!({
            "stallWakeMinutes": self.stall_minutes,
            "waitChainWakeMinutes": self.wait_chain_minutes,
            "note": "ai.stall_wake_minutes and ai.wait_chain_wake_minutes, whole minutes, 0 = off; change them with settings_set (asks the user on a card) or in Settings → AI.",
        })
    }
}

/// A valid value: a whole number of minutes from 0 to [`MAX_WAKE_MINUTES`].
pub(crate) fn valid_minutes(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0 && *f >= 0.0).map(|f| f as u64)).filter(|m| *m <= MAX_WAKE_MINUTES)
}

/// The settings an `ai` object holds; a missing or invalid value is the default.
pub(crate) fn from_ai(ai: &Value) -> WakeSettings {
    WakeSettings {
        stall_minutes: valid_minutes(&ai[STALL_KEY]).unwrap_or(DEFAULT_STALL_WAKE_MINUTES),
        wait_chain_minutes: valid_minutes(&ai[WAIT_CHAIN_KEY]).unwrap_or(DEFAULT_WAIT_CHAIN_WAKE_MINUTES),
    }
}

/// The settings as stored; the defaults when the `ai` object cannot be read.
pub(crate) fn read(db: &Connection) -> WakeSettings {
    let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional().ok().flatten();
    let ai: Value = raw.as_deref().and_then(|r| serde_json::from_str(r).ok()).unwrap_or(Value::Null);
    from_ai(&ai)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_ten_and_fifteen_minutes_and_zero_turns_a_wake_off() {
        assert_eq!(from_ai(&json!({})), WakeSettings { stall_minutes: 10, wait_chain_minutes: 15 });
        assert_eq!(from_ai(&Value::Null), WakeSettings::default());
        assert_eq!(from_ai(&json!({"stall_wake_minutes": 0, "wait_chain_wake_minutes": 30})), WakeSettings { stall_minutes: 0, wait_chain_minutes: 30 });
    }

    #[test]
    fn an_invalid_value_reads_as_the_default() {
        for bad in [json!(-1), json!(1.5), json!("10"), json!(MAX_WAKE_MINUTES + 1), json!(true)] {
            assert_eq!(valid_minutes(&bad), None, "{bad}");
            assert_eq!(from_ai(&json!({"stall_wake_minutes": bad})).stall_minutes, DEFAULT_STALL_WAKE_MINUTES);
        }
        assert_eq!(valid_minutes(&json!(20.0)), Some(20));
        assert_eq!(valid_minutes(&json!(MAX_WAKE_MINUTES)), Some(MAX_WAKE_MINUTES));
    }
}
