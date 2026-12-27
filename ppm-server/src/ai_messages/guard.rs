//! The checks every AI-to-AI message passes before it is stored: the user's level switch, the secret check, the duplicate
//! drop and the sender's hourly cap. Read from the Assistant's settings row (`ai_messaging_level`,
//! `ai_messaging_per_hour`) and from `ai_messages` itself, so the counts survive a restart.
use super::store::{self, NewMessage};
use rusqlite::Connection;
use serde_json::Value;

pub(crate) const LEVEL_KEY: &str = "ai_messaging_level";
pub(crate) const PER_HOUR_KEY: &str = "ai_messaging_per_hour";
pub(crate) const LEVELS: [&str; 3] = ["off", "assistant", "managers"];
/// What a fresh install ships: managers may write to the Assistant, not yet to each other.
pub(crate) const DEFAULT_LEVEL: &str = "assistant";
pub(crate) const PER_HOUR_DEFAULT: i64 = 8;
pub(crate) const PER_HOUR_MIN: i64 = 1;
pub(crate) const PER_HOUR_MAX: i64 = 30;
pub(crate) const DUPLICATE_WINDOW_MS: i64 = 60 * 60_000;
const HOUR_MS: i64 = 60 * 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Level {
    Off,
    Assistant,
    Managers,
}

impl Level {
    pub(crate) fn parse(v: &Value) -> Option<Self> {
        match v.as_str()? {
            "off" => Some(Self::Off),
            "assistant" => Some(Self::Assistant),
            "managers" => Some(Self::Managers),
            _ => None,
        }
    }
    /// The rank a change is judged by: up (more AI talk) asks the user, down does not.
    pub(crate) fn rank_of(v: &Value) -> usize {
        Self::parse(v).unwrap_or(Self::Assistant) as usize
    }
}

/// The level in the Assistant's settings (`settings::stored`), the default when absent or unknown.
pub(crate) fn level(assistant: &Value) -> Level {
    Level::parse(&assistant[LEVEL_KEY]).unwrap_or(Level::Assistant)
}

pub(crate) fn level_name(assistant: &Value) -> &'static str {
    LEVELS[level(assistant) as usize]
}

pub(crate) fn per_hour(assistant: &Value) -> i64 {
    assistant[PER_HOUR_KEY]
        .as_f64()
        .filter(|n| n.is_finite() && n.fract() == 0.0)
        .map(|n| (n as i64).clamp(PER_HOUR_MIN, PER_HOUR_MAX))
        .unwrap_or(PER_HOUR_DEFAULT)
}

/// The level and hourly cap for a connection: settings that cannot be read count as the defaults.
pub(crate) fn settings(db: &Connection) -> (Level, i64) {
    let a = crate::assistant::settings::stored(db).unwrap_or(Value::Null);
    (level(&a), per_hour(&a))
}

/// The other side of `m` in its pair (`pairs`): the Assistant, or the manager chat it goes to.
pub(crate) fn pair_member(m: &NewMessage) -> String {
    match (m.to_kind, &m.to_session) {
        ("manager", Some(s)) => s.clone(),
        _ => super::pairs::ASSISTANT.to_owned(),
    }
}

/// Why a message is not stored as new.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Verdict {
    Pass,
    /// The same text went to the same place within the hour: the earlier message's id.
    Duplicate(String),
    /// Refused, with the reason the sender reads.
    Refused(String),
    /// Refused because it looked like it held a secret: the text must not be kept.
    Secret(String),
}

pub(crate) const OFF_REFUSAL: &str = "Refused: the user's settings do not let managers send AI messages (the PPM Assistant setting ai_messaging_level is off). Tell the user in this chat, or report with report_to_assistant.";
pub(crate) const NOT_BETWEEN_MANAGERS: &str = "Refused: the user's settings let managers message only the PPM Assistant, not each other (ai_messaging_level). Ask the Assistant with message_assistant; it can message that project's manager.";

/// The checks for `m`, in order: level, secret, duplicate, hourly cap. Nothing is written.
pub(crate) fn check(db: &Connection, m: &NewMessage, now: i64) -> rusqlite::Result<Verdict> {
    let (lvl, cap) = settings(db);
    let needed = if m.to_kind == "assistant" { Level::Assistant } else { Level::Managers };
    if lvl < needed {
        return Ok(Verdict::Refused(if lvl == Level::Off { OFF_REFUSAL } else { NOT_BETWEEN_MANAGERS }.into()));
    }
    let findings = crate::collab::secret_guard::find_secrets(&m.text);
    if !findings.is_empty() {
        return Ok(Verdict::Secret(crate::collab::secret_guard::refusal(&findings)));
    }
    if super::pairs::is_paused(db, &m.from_session, &pair_member(m), now)? {
        return Ok(Verdict::Refused(super::pairs::PAUSED_REFUSAL.into()));
    }
    if let Some(id) = store::duplicate_of(db, m, &store::body_hash(&m.text), now - DUPLICATE_WINDOW_MS)? {
        return Ok(Verdict::Duplicate(id));
    }
    if store::sent_since(db, &m.from_session, now - HOUR_MS)? >= cap {
        return Ok(Verdict::Refused(format!(
            "Refused: this chat already sent {cap} AI messages in the last hour, the limit the user set. Put the rest into one message later, or report to the user with report_to_assistant."
        )));
    }
    Ok(Verdict::Pass)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT);").unwrap();
        db.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
        db
    }
    fn msg(text: &str) -> NewMessage {
        NewMessage {
            from_session: "m1".into(), from_project: "ppm".into(), from_title: "QL PPM".into(), from_kind: "manager",
            to_kind: "assistant", to_project: None, to_session: None, text: text.into(), about: None, urgent: false, via: "tool",
        }
    }
    fn set(db: &Connection, v: Value) {
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('assistant',?1)", [v.to_string()]).unwrap();
    }

    #[test]
    fn levels_default_to_assistant_and_rank_up() {
        assert_eq!(level(&json!({})), Level::Assistant);
        assert_eq!(level(&json!({LEVEL_KEY: "managers"})), Level::Managers);
        assert_eq!(level(&json!({LEVEL_KEY: "nonsense"})), Level::Assistant);
        assert!(Level::rank_of(&json!("managers")) > Level::rank_of(&json!("assistant")));
        assert!(Level::rank_of(&json!("off")) < Level::rank_of(&json!("assistant")));
        assert_eq!(per_hour(&json!({})), 8);
        assert_eq!(per_hour(&json!({PER_HOUR_KEY: 99})), 30);
        assert_eq!(per_hour(&json!({PER_HOUR_KEY: 2.5})), 8);
    }

    #[test]
    fn off_refuses_and_managers_level_is_needed_between_managers() {
        let db = db();
        set(&db, json!({LEVEL_KEY: "off"}));
        assert_eq!(check(&db, &msg("hi"), 0).unwrap(), Verdict::Refused(OFF_REFUSAL.into()));
        set(&db, json!({LEVEL_KEY: "assistant"}));
        assert_eq!(check(&db, &msg("hi"), 0).unwrap(), Verdict::Pass);
        let mut to_manager = msg("hi");
        to_manager.to_kind = "manager";
        to_manager.to_session = Some("m2".into());
        assert_eq!(check(&db, &to_manager, 0).unwrap(), Verdict::Refused(NOT_BETWEEN_MANAGERS.into()));
    }

    #[test]
    fn a_secret_is_refused_without_storing_anything() {
        let db = db();
        let v = check(&db, &msg("token ghp_0123456789abcdefABCDEF0123456789abcd here"), 0).unwrap();
        assert!(matches!(v, Verdict::Secret(_)), "{v:?}");
        assert_eq!(store::sent_since(&db, "m1", 0).unwrap(), 0);
    }

    #[test]
    fn same_words_within_the_hour_are_a_duplicate_then_free_again() {
        let db = db();
        let id = store::insert(&db, &msg("Please  ask\nNxsys"), "queued", None, 1_000).unwrap();
        assert_eq!(check(&db, &msg("Please ask Nxsys"), 2_000).unwrap(), Verdict::Duplicate(id));
        assert_eq!(check(&db, &msg("Please ask Nxsys"), 1_000 + DUPLICATE_WINDOW_MS + 1).unwrap(), Verdict::Pass);
    }

    #[test]
    fn the_hourly_cap_counts_stored_messages_not_refused_ones() {
        let db = db();
        set(&db, json!({PER_HOUR_KEY: 2}));
        store::insert(&db, &msg("a"), "queued", None, 10).unwrap();
        store::insert(&db, &msg("b"), "refused", Some("x"), 20).unwrap();
        assert_eq!(check(&db, &msg("c"), 30).unwrap(), Verdict::Pass);
        store::insert(&db, &msg("c"), "delivered", None, 30).unwrap();
        assert!(matches!(check(&db, &msg("d"), 40).unwrap(), Verdict::Refused(r) if r.contains("2 AI messages")));
        assert_eq!(check(&db, &msg("d"), 10 + HOUR_MS + 1).unwrap(), Verdict::Pass);
    }

    #[test]
    fn failed_attempts_give_up_after_three_and_delivered_leaves_the_queue() {
        let db = db();
        let a = store::insert(&db, &msg("a"), "queued", None, 1).unwrap();
        let b = store::insert(&db, &msg("b"), "queued", None, 2).unwrap();
        assert_eq!(store::pending_for_assistant(&db).unwrap().len(), 2);
        assert!(store::failed_attempt(&db, &a, "busy").unwrap());
        assert!(store::failed_attempt(&db, &a, "busy").unwrap());
        assert!(!store::failed_attempt(&db, &a, "busy").unwrap());
        store::mark_delivered(&db, &b, 5).unwrap();
        assert!(store::pending_for_assistant(&db).unwrap().is_empty());
        assert_eq!(store::get(&db, &a).unwrap().unwrap().state, "failed");
        assert_eq!(store::get(&db, &b).unwrap().unwrap().delivered_at, Some(5));
    }
}
