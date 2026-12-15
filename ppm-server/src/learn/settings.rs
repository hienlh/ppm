//! Settings → Learning: the `learn` settings row (`GET`/`PUT /api/settings/learn`).
//!
//! | key | default | spends tokens |
//! |---|---|---|
//! | `scorecard` | on | no |
//! | `reflector` (Learn from rough runs) | off | yes, unattended |
//! | `daily_usd` | 0.50 | — |
//! | `model` | `claude-haiku-5-5` | — |
//! | `effects` | follows `reflector` until set | no |
//! | `auto_save` (save a sure, add-only lesson to a private place without a card, Undo in the ledger) | off | no |
//! | `daily_card` (one "Lessons today" card a day instead of a card per lesson) | on | no |
//! | `archive_offers` (offer lessons unused 30 days for archive) | on | no |
//! | `auto_archive` (archive them without asking, Undo in the ledger) | off | no |
//!
//! A key a later phase adds is refused until that phase exists, so a switch cannot be set before it does anything.

use rusqlite::Connection;
use serde_json::{json, Map, Value};

pub(crate) const DEFAULT_DAILY_USD: f64 = 0.50;
/// Above this a day's spend is not "a small model now and then" any more; Settings refuses it.
const MAX_DAILY_USD: f64 = 20.0;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Settings {
    pub scorecard: bool,
    pub reflector: bool,
    pub daily_usd: f64,
    pub model: String,
    pub effects: bool,
    pub daily_card: bool,
    pub auto_save: bool,
    pub archive_offers: bool,
    pub auto_archive: bool,
}

pub(crate) fn read(db: &Connection) -> Settings {
    let row = crate::basic::settings_store::get(db, "learn").ok().flatten().filter(Value::is_object).unwrap_or_else(|| json!({}));
    from_row(&row)
}

fn from_row(row: &Value) -> Settings {
    let reflector = row["reflector"] == true;
    Settings {
        scorecard: row["scorecard"] != false,
        reflector,
        daily_usd: row["daily_usd"].as_f64().filter(|v| (0.0..=MAX_DAILY_USD).contains(v)).unwrap_or(DEFAULT_DAILY_USD),
        model: row["model"].as_str().filter(|m| valid_model(m)).unwrap_or(crate::suggestions::settings::DEFAULT_SUGGESTION_MODEL).to_owned(),
        effects: row["effects"].as_bool().unwrap_or(reflector),
        daily_card: row["daily_card"] != false,
        auto_save: row["auto_save"] == true,
        archive_offers: row["archive_offers"] != false,
        auto_archive: row["auto_archive"] == true,
    }
}

impl Settings {
    pub(crate) fn to_json(&self) -> Value {
        json!({"scorecard": self.scorecard, "reflector": self.reflector, "daily_usd": self.daily_usd,
               "model": self.model, "effects": self.effects, "daily_card": self.daily_card, "auto_save": self.auto_save, "archive_offers": self.archive_offers, "auto_archive": self.auto_archive})
    }
}

fn valid_model(m: &str) -> bool {
    m.starts_with("claude-") && m.len() <= 64 && m.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
}

/// Applies a `PUT` body to the stored row: every key checked first, nothing written when one is wrong.
pub(crate) fn patch(stored: &mut Map<String, Value>, body: &Value) -> Result<(), String> {
    let Some(map) = body.as_object() else { return Err("expected an object".into()) };
    for (key, value) in map {
        match key.as_str() {
            "scorecard" | "reflector" | "effects" | "daily_card" | "auto_save" | "archive_offers" | "auto_archive" => {
                if !value.is_boolean() {
                    return Err(format!("{key} must be true or false"));
                }
            }
            "daily_usd" => {
                if !value.as_f64().is_some_and(|v| (0.0..=MAX_DAILY_USD).contains(&v)) {
                    return Err(format!("daily_usd must be a number from 0 to {MAX_DAILY_USD}"));
                }
            }
            "model" => {
                if !value.as_str().is_some_and(valid_model) {
                    return Err("model must be a Claude model id".into());
                }
            }
            other => return Err(format!("unknown setting: {other}")),
        }
    }
    for (key, value) in map {
        stored.insert(key.clone(), value.clone());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_effects_following_the_reflector() {
        let s = from_row(&json!({}));
        assert_eq!(s, Settings {
            scorecard: true, reflector: false, daily_usd: 0.5, model: "claude-haiku-5-5".into(), effects: false,
            daily_card: true, auto_save: false, archive_offers: true, auto_archive: false,
        });
        assert!(from_row(&json!({"reflector": true})).effects, "effects follow the reflector until set");
        assert!(!from_row(&json!({"reflector": true, "effects": false})).effects);
        assert_eq!(from_row(&json!({"daily_usd": 99, "model": "gpt-5"})).daily_usd, 0.5, "a bad stored value falls back");
        assert_eq!(from_row(&json!({"model": "gpt-5"})).model, "claude-haiku-5-5");
    }

    #[test]
    fn a_patch_is_checked_whole_before_anything_is_written() {
        let mut stored = Map::new();
        assert!(patch(&mut stored, &json!({"reflector": true, "daily_usd": 1.25, "model": "claude-sonnet-5-5"})).is_ok());
        assert_eq!(from_row(&Value::Object(stored.clone())).daily_usd, 1.25);
        for bad in [json!({"reflector": "yes"}), json!({"daily_usd": -1}), json!({"daily_usd": 21}), json!({"model": "x; rm"}),
                    json!({"probes": true}), json!({"reflector": false, "nope": 1}), json!([1])] {
            let before = stored.clone();
            assert!(patch(&mut stored, &bad).is_err(), "{bad}");
            assert_eq!(stored, before, "nothing written for {bad}");
        }
    }
}
