//! Three Assistant switches that let Full mode ask less, each **off by default** (ppm/343): they suit a user who wants
//! the Assistant to go fast, not every PPM, so turning one on is the user's choice, in Settings → PPM Assistant →
//! Permissions or through the Assistant's settings tools, where each change asks on a card and can be undone.
//!
//! - `full_mode_uncapped`: Full mode answers its own cards past 10 a turn and 30 an hour (`full_mode::PER_TURN`,
//!   `PER_HOUR`). Hard limits, `always_ask` and the user-turn rule stay.
//! - `full_mode_escalation`: Full mode answers the Assistant's message to a chat that runs with more permissions than it
//!   (`collab::send` escalation card), as it already answers `create` and `message`, in turns the user started.
//! - `telegram_script_approval`: a script schedule can be allowed from Telegram, not only in PPM: the Assistant's own
//!   (`approval_broker`, its summary loses `reviewInPpm`) and a chat's deferred one (`collab::deferred_live`, shown with
//!   buttons and its whole summary instead of the "only in PPM" notice). Deny was always possible anywhere.
use serde_json::Value;

pub(crate) const UNCAPPED: &str = "full_mode_uncapped";
pub(crate) const ESCALATION: &str = "full_mode_escalation";
pub(crate) const TELEGRAM_SCRIPTS: &str = "telegram_script_approval";
/// Every switch here, all off unless the stored settings say `true`.
#[cfg(test)]
pub(crate) const KEYS: [&str; 3] = [UNCAPPED, ESCALATION, TELEGRAM_SCRIPTS];

/// Whether the switch `key` is on in the Assistant's settings (only a stored `true` is on).
pub(crate) fn on(settings: &Value, key: &str) -> bool {
    settings[key] == true
}

/// The switch as stored now, for a caller with a server and no transaction (off when unreadable).
pub(crate) async fn on_now(s: &crate::Server, key: &'static str) -> bool {
    crate::api::db(s.clone(), move |db| Ok(on(&super::settings::current(db).unwrap_or(Value::Null), key))).await.unwrap_or(false)
}

/// `on_now` for a caller that cannot wait (a deferred card being shown): read on this thread.
pub(crate) fn on_now_blocking(s: &crate::Server, key: &str) -> bool {
    crate::storage::open_known(&s.home, Some(s.db_id))
        .ok()
        .and_then(|db| super::settings::current(&db).ok())
        .is_some_and(|settings| on(&settings, key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_switch_is_off_unless_stored_true() {
        for key in KEYS {
            let stored = |v: Value| {
                let mut m = serde_json::Map::new();
                m.insert(key.to_owned(), v);
                Value::Object(m)
            };
            assert!(!on(&Value::Null, key), "{key}");
            assert!(!on(&json!({}), key), "{key}");
            assert!(!on(&stored(json!("yes")), key), "{key}");
            assert!(!on(&stored(json!(false)), key), "{key}");
            assert!(on(&stored(json!(true)), key), "{key}");
        }
    }
}
