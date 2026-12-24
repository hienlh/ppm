//! The settings catalog: every setting the PPM Assistant may read and change, and how. Data plus small functions.
//!
//! Reads happen in-process from the same rows the panes' routes read; a write is always the route call the Settings
//! pane itself makes (`write` returns it), so the route's own checks, side effects and `/ws/global` events stay the
//! route's. An entry exists only while its pane's route is part of this build; the gaps are listed in
//! `docs/p8-assistant-settings.md`.
use rusqlite::Connection;
use serde_json::{json, Value};

use super::settings_read::len16;

/// `Direct`: Full mode changes it with no card (Ask mode still asks). `Card`: a card every time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tier {
    Direct,
    Card,
}

pub enum Spec {
    Boolean,
    Enum { values: Vec<String>, labels: &'static [(&'static str, &'static str)] },
    Int { min: i64, max: i64, unit: Option<&'static str> },
    /// A whole number, or `null` for "not set here": `unset` says what then applies ("Same as the global limit").
    OptionalInt { min: i64, max: i64, unit: Option<&'static str>, unset: &'static str },
    /// A number with up to two decimals (an amount in US dollars). With `unset`, `null` is also a value.
    Decimal { min: f64, max: f64, unit: Option<&'static str>, unset: Option<&'static str> },
    /// A 24-hour "HH:MM".
    Time,
    Text { max_length: usize, multiline: bool },
    StringList { max_items: usize, max_length: usize },
    IdList { max_items: usize },
    /// An object of item id → one of `places` (where the user moved each left-rail item).
    PlaceMap { max_items: usize, places: &'static [&'static str] },
}

/// The route call that stores a value.
#[derive(Clone, Debug, PartialEq)]
pub struct WriteCall {
    pub method: &'static str,
    pub path: String,
    pub body: Value,
}

pub type Read = Box<dyn Fn(&Connection) -> Value + Send + Sync>;
pub type Write = Box<dyn Fn(&Connection, &Value) -> WriteCall + Send + Sync>;
pub type Validate = Box<dyn Fn(&Connection, &Value, &Value) -> Option<String> + Send + Sync>;
/// Whether going from `before` to `after` needs a card. A closure, so a row built per call can hold what it inherits.
pub type CardWhen = std::sync::Arc<dyn Fn(&Value, &Value) -> bool + Send + Sync>;

pub struct Entry {
    /// Stable id the agent names: `notifications.telegram`.
    pub key: String,
    /// The Settings category the pane lives in.
    pub category: &'static str,
    /// "Notifications → Send to Telegram".
    pub label: String,
    pub tier: Tier,
    /// Why it asks even in Full mode (for `Card`, or a change `card_when` picks).
    pub card_reason: Option<&'static str>,
    /// For a `Direct` setting that asks in one direction only: whether going from `before` to `after` needs a card.
    pub card_when: Option<CardWhen>,
    pub card_when_text: Option<&'static str>,
    pub spec: Spec,
    /// The value now, as the pane would show it.
    pub read: Read,
    /// The route call that stores a value (already checked against `spec`).
    pub write: Write,
    /// A summary switch expanded into the concrete entries it stands for.
    pub expand: Option<fn(&Value) -> Vec<(String, Value)>>,
    /// Extra domain check beyond `spec` (e.g. voice learned/learning lists).
    pub validate: Option<Validate>,
    /// A warning line for the card when the new value deserves one.
    pub warn: Option<fn(&Value) -> Option<String>>,
    /// Said with the value: when it takes effect, what else it touches.
    pub note: Option<&'static str>,
    /// A value the Assistant may never set, with why: refused by settings_set and by settings_undo alike.
    pub never: Option<fn(&Value) -> Option<&'static str>>,
    /// How a `never` value is reached when the link to the field is not the whole answer: said instead of it.
    pub never_way: Option<String>,
}

/// A setting the Assistant may name but never change (or read, for a secret).
pub struct Refused {
    pub key: &'static str,
    pub category: &'static str,
    pub label: &'static str,
    pub reason: &'static str,
    /// A secret: `settings_get` answers only whether one is stored.
    pub is_set: Option<fn(&Connection) -> bool>,
    /// A tool that does this job instead.
    pub use_instead: Option<&'static str>,
}

pub struct Uncovered {
    pub category: &'static str,
    pub reason: &'static str,
}

pub enum Lookup {
    Setting(Box<Entry>),
    Refused(&'static Refused),
    Unknown,
}

/// The tier of this change: the setting's own, or `Card` when `card_when` says this direction asks.
pub fn change_tier(entry: &Entry, before: &Value, after: &Value) -> Tier {
    if entry.tier == Tier::Card {
        return Tier::Card;
    }
    if entry.card_when.as_ref().is_some_and(|f| f(before, after)) {
        Tier::Card
    } else {
        Tier::Direct
    }
}

/// JavaScript's `Number.isInteger` on a JSON number.
fn integer(v: &Value) -> Option<i64> {
    let f = v.as_f64()?;
    (f.is_finite() && f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15).then_some(f as i64)
}

/// `raw` as the entry stores it, or the reason it is refused. Never trusts the agent's types.
pub fn check_value(entry: &Entry, raw: &Value) -> Result<Value, String> {
    let bad = |what: String| -> Result<Value, String> { Err(format!("{} must be {what}", entry.key)) };
    match &entry.spec {
        Spec::Boolean => match raw {
            Value::Bool(_) => Ok(raw.clone()),
            _ => bad("true or false".into()),
        },
        Spec::Enum { values, .. } => match raw.as_str() {
            Some(s) if values.iter().any(|v| v == s) => Ok(raw.clone()),
            _ => bad(format!("one of: {}", values.join(", "))),
        },
        Spec::Int { min, max, .. } => match integer(raw).filter(|n| n >= min && n <= max) {
            Some(n) => Ok(json!(n)),
            None => bad(format!("a whole number from {min} to {max}")),
        },
        Spec::Decimal { min, max, unset, .. } => match raw {
            Value::Null if unset.is_some() => Ok(Value::Null),
            _ => match raw.as_f64().filter(|n| n.is_finite() && n >= min && n <= max && ((n * 100.0).round() - n * 100.0).abs() < 1e-6) {
                Some(n) => Ok(json!(n)),
                None => bad(format!("a number from {min} to {max} with at most two decimals{}", if unset.is_some() { ", or null" } else { "" })),
            },
        },
        Spec::OptionalInt { min, max, .. } => match raw {
            Value::Null => Ok(Value::Null),
            _ => match integer(raw).filter(|n| n >= min && n <= max) {
                Some(n) => Ok(json!(n)),
                None => bad(format!("a whole number from {min} to {max}, or null")),
            },
        },
        Spec::Time => match raw.as_str().filter(|s| is_clock_time(s)) {
            Some(_) => Ok(raw.clone()),
            None => bad("a 24-hour time \"HH:MM\"".into()),
        },
        Spec::Text { max_length, multiline } => {
            let Some(s) = raw.as_str().filter(|s| len16(s) <= *max_length) else {
                return bad(format!("text of at most {max_length} characters"));
            };
            if !multiline && s.contains(['\r', '\n']) {
                return bad("one line of text".into());
            }
            Ok(raw.clone())
        }
        Spec::StringList { max_items, max_length } => {
            let list = raw.as_array().filter(|a| a.len() <= *max_items).and_then(|a| a.iter().map(|v| v.as_str().filter(|s| len16(s) <= *max_length)).collect::<Option<Vec<_>>>());
            match list {
                Some(items) => {
                    let mut out: Vec<&str> = vec![];
                    for s in items.into_iter().map(super::settings_read::js_trim).filter(|s| !s.is_empty()) {
                        if !out.contains(&s) {
                            out.push(s);
                        }
                    }
                    Ok(json!(out))
                }
                None => bad(format!("a list of at most {max_items} strings")),
            }
        }
        Spec::IdList { max_items } => {
            let ids = raw.as_array().filter(|a| a.len() <= *max_items).and_then(|a| a.iter().map(|v| integer(v).filter(|n| *n > 0)).collect::<Option<Vec<_>>>());
            match ids {
                Some(mut ids) => {
                    ids.sort_unstable();
                    ids.dedup();
                    Ok(json!(ids))
                }
                None => bad(format!("a list of at most {max_items} positive ids")),
            }
        }
        Spec::PlaceMap { max_items, places } => {
            let ok = raw.as_object().is_some_and(|m| {
                m.len() <= *max_items && m.iter().all(|(id, at)| !id.is_empty() && len16(id) <= 200 && at.as_str().is_some_and(|p| places.contains(&p)))
            });
            if ok {
                Ok(raw.clone())
            } else {
                bad(format!("an object of at most {max_items} item ids, each set to one of: {}", places.join(", ")))
            }
        }
    }
}

fn is_clock_time(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5 && b[2] == b':' && matches!((b[0], b[1]), (b'0' | b'1', b'0'..=b'9') | (b'2', b'0'..=b'3')) && matches!(b[3], b'0'..=b'5') && b[4].is_ascii_digit()
}

/// A JSON scalar the way JavaScript's `String(value)` prints it.
fn js_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15).map(|f| (f as i64).to_string()).unwrap_or_else(|| n.to_string()),
        other => other.to_string(),
    }
}

/// JavaScript truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// A value as a person reads it on a card, in history and on Telegram.
pub fn format_value(entry: &Entry, value: &Value) -> String {
    if value.is_null() {
        return match &entry.spec {
            Spec::OptionalInt { unset, .. } => (*unset).into(),
            Spec::Decimal { unset: Some(unset), .. } => (*unset).into(),
            _ => "Not set".into(),
        };
    }
    match &entry.spec {
        Spec::OptionalInt { unit, .. } | Spec::Decimal { unit, .. } => format!("{}{}", js_text(value), unit.map(|u| format!(" {u}")).unwrap_or_default()),
        Spec::Boolean => if truthy(value) { "On" } else { "Off" }.into(),
        Spec::Enum { labels, .. } => {
            let s = js_text(value);
            labels.iter().find(|(k, _)| *k == s).map(|(_, l)| (*l).to_owned()).unwrap_or(s)
        }
        Spec::Int { unit, .. } => format!("{}{}", js_text(value), unit.map(|u| format!(" {u}")).unwrap_or_default()),
        Spec::Time => js_text(value),
        Spec::Text { .. } => if value == &json!("") { "(empty)".into() } else { js_text(value) },
        Spec::StringList { .. } | Spec::IdList { .. } => match value.as_array() {
            Some(items) if !items.is_empty() => items.iter().map(js_text).collect::<Vec<_>>().join(", "),
            _ => "(none)".into(),
        },
        Spec::PlaceMap { .. } => match value.as_object() {
            Some(m) if !m.is_empty() => m.iter().map(|(id, at)| format!("{id} → {}", js_text(at))).collect::<Vec<_>>().join(", "),
            _ => "(none)".into(),
        },
    }
}

/// Two stored values are the same setting state (a whole number is the same however it was written).
pub fn same_value(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) if a.is_number() && b.is_number() => x == y,
        _ => a == b,
    }
}

/// The field a key stands for on its pane (`data-settings-field`): the key with any `*` segment dropped, lower-cased.
pub fn settings_field(key: &str) -> String {
    key.split('.').filter(|s| *s != "*").collect::<Vec<_>>().join(".").to_ascii_lowercase()
}

/// The address that opens a pane at one field (`/?openSettings=<pane>&settingsField=<field>`). The MCP endpoint
/// puts PPM's public address in front of it (`absolute_settings_links`) so it also opens from Telegram.
pub fn settings_field_link(category: &str, key: &str) -> String {
    format!("/?openSettings={category}&settingsField={}", settings_field(key))
}

/// What a refusal tells the agent to do instead: hand the user the exact spot, never look for another way.
pub fn offer_user(category: &str, key: &str) -> String {
    format!(
        "This is the user's to do, not yours: do not try another way. Hand the user this link to the exact field: {}. If they are at PPM, you may instead open it on their screen with ui_open_tab {{\"kind\":\"settings\",\"section\":\"{category}\",\"field\":\"{}\"}}.",
        settings_field_link(category, key),
        settings_field(key)
    )
}

impl Entry {
    /// What follows the reason when `never` refuses a value.
    pub fn after_never(&self) -> String {
        self.never_way.clone().unwrap_or_else(|| offer_user(self.category, &self.key))
    }
}

/// Where in PPM a category's pane opens: the link a refusal and a card point at.
pub fn settings_link_path(category: &str) -> String {
    format!("/?openSettings={category}")
}

pub fn enum_values(spec: &Spec) -> &[String] {
    match spec {
        Spec::Enum { values, .. } => values,
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(spec: Spec) -> Entry {
        Entry {
            key: "k".into(), category: "c", label: "L".into(), tier: Tier::Direct, card_reason: None, card_when: None, card_when_text: None, spec,
            read: Box::new(|_| Value::Null), write: Box::new(|_, _| WriteCall { method: "PUT", path: String::new(), body: Value::Null }), expand: None, validate: None, warn: None, note: None, never: None, never_way: None,
        }
    }

    #[test]
    fn values_are_checked_and_normalised_like_the_reference() {
        let int = entry(Spec::Int { min: 0, max: 10, unit: Some("minutes") });
        assert_eq!(check_value(&int, &json!(3.0)), Ok(json!(3)));
        assert_eq!(check_value(&int, &json!(3.5)).unwrap_err(), "k must be a whole number from 0 to 10");
        assert!(check_value(&int, &json!("3")).is_err());
        assert!(check_value(&int, &json!(11)).is_err());

        let list = entry(Spec::StringList { max_items: 3, max_length: 5 });
        assert_eq!(check_value(&list, &json!([" a ", "a", "b"])), Ok(json!(["a", "b"])));
        assert!(check_value(&list, &json!(["a", "b", "c", "d"])).is_err());
        assert_eq!(check_value(&list, &json!(["toolong"])).unwrap_err(), "k must be a list of at most 3 strings");

        let ids = entry(Spec::IdList { max_items: 3 });
        assert_eq!(check_value(&ids, &json!([3, 1, 3])), Ok(json!([1, 3])));
        assert!(check_value(&ids, &json!([0])).is_err());

        let text = entry(Spec::Text { max_length: 4, multiline: false });
        assert!(check_value(&text, &json!("a\nb")).unwrap_err().ends_with("one line of text"));
        assert!(check_value(&text, &json!("😀😀😀")).is_err(), "UTF-16 length: three emoji are six units");

        let time = entry(Spec::Time);
        for ok in ["00:00", "07:30", "23:59"] {
            assert!(check_value(&time, &json!(ok)).is_ok(), "{ok}");
        }
        for bad in ["24:00", "7:30", "07:60", "07-30", "0730"] {
            assert!(check_value(&time, &json!(bad)).is_err(), "{bad}");
        }
        let flag = entry(Spec::Boolean);
        assert!(check_value(&flag, &json!(1)).is_err());
        let choice = entry(Spec::Enum { values: vec!["a".into(), "b".into()], labels: &[("a", "Aaa")] });
        assert_eq!(check_value(&choice, &json!("c")).unwrap_err(), "k must be one of: a, b");
    }

    #[test]
    fn values_read_the_way_a_person_would() {
        let int = entry(Spec::Int { min: 0, max: 10, unit: Some("minutes") });
        assert_eq!(format_value(&int, &json!(5)), "5 minutes");
        assert_eq!(format_value(&int, &Value::Null), "Not set");
        assert_eq!(format_value(&entry(Spec::Boolean), &json!(true)), "On");
        assert_eq!(format_value(&entry(Spec::Boolean), &json!(false)), "Off");
        let choice = entry(Spec::Enum { values: vec!["a".into()], labels: &[("a", "Aaa")] });
        assert_eq!(format_value(&choice, &json!("a")), "Aaa");
        assert_eq!(format_value(&entry(Spec::Text { max_length: 9, multiline: false }), &json!("")), "(empty)");
        assert_eq!(format_value(&entry(Spec::IdList { max_items: 3 }), &json!([])), "(none)");
        assert_eq!(format_value(&entry(Spec::IdList { max_items: 3 }), &json!([1, 2])), "1, 2");
        let places = entry(Spec::PlaceMap { max_items: 2, places: &["rail", "hidden"] });
        assert_eq!(format_value(&places, &json!({})), "(none)");
        assert_eq!(format_value(&places, &json!({"git": "hidden"})), "git → hidden");
        assert!(check_value(&places, &json!({"a": "rail", "b": "rail", "c": "rail"})).is_err(), "too many");
        assert!(check_value(&places, &json!(["git"])).is_err(), "not an object");
        assert!(same_value(&json!(3), &json!(3.0)));
        assert!(!same_value(&json!([1, 2]), &json!([2, 1])));
    }

    #[test]
    fn a_direction_can_ask_for_a_card() {
        let mut e = entry(Spec::Boolean);
        e.card_when = Some(std::sync::Arc::new(|_: &Value, after: &Value| after == &json!(false)));
        assert_eq!(change_tier(&e, &json!(true), &json!(false)), Tier::Card);
        assert_eq!(change_tier(&e, &json!(false), &json!(true)), Tier::Direct);
        e.tier = Tier::Card;
        assert_eq!(change_tier(&e, &json!(false), &json!(true)), Tier::Card);
    }

    #[test]
    fn a_decimal_keeps_two_places_and_takes_null_only_when_it_may_be_unset() {
        let budget = entry(Spec::Decimal { min: 0.0, max: 50.0, unit: Some("USD"), unset: Some("No budget") });
        assert_eq!(check_value(&budget, &json!(0.25)), Ok(json!(0.25)));
        assert_eq!(check_value(&budget, &Value::Null), Ok(Value::Null));
        assert!(check_value(&budget, &json!(0.125)).is_err());
        assert!(check_value(&budget, &json!(51)).is_err());
        assert_eq!(format_value(&budget, &Value::Null), "No budget");
        assert_eq!(format_value(&budget, &json!(1.5)), "1.5 USD");
        let strict = entry(Spec::Decimal { min: 0.0, max: 5.0, unit: None, unset: None });
        assert!(check_value(&strict, &Value::Null).is_err());
    }

    #[test]
    fn an_optional_number_takes_null_and_names_what_then_applies() {
        let e = entry(Spec::OptionalInt { min: 0, max: 200, unit: Some("messages"), unset: "Same as the global limit" });
        assert_eq!(check_value(&e, &Value::Null), Ok(Value::Null));
        assert_eq!(check_value(&e, &json!(5.0)), Ok(json!(5)));
        assert_eq!(check_value(&e, &json!(201)).unwrap_err(), "k must be a whole number from 0 to 200, or null");
        assert!(check_value(&e, &json!("5")).is_err());
        assert_eq!(format_value(&e, &Value::Null), "Same as the global limit");
        assert_eq!(format_value(&e, &json!(0)), "0 messages");
    }
}
