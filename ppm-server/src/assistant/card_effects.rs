//! The settings a decision card's choice (or its OK) changes when the user presses it: `effects`.
//!
//! A manager may name, on one option of a single-choice decision card or on a decision card's OK, the settings that
//! answer changes: `effects: [{setting, value}]`. PPM checks each against the settings catalog when the card is filed or
//! rewritten (a key the Assistant may change, a valid value, never a refused or `never` value, and a change that runs
//! without a card), and stores it with the catalog's own label and formatting. The user reads PPM's line about it,
//! "Changes in Settings: …", under that button in PPM and on Telegram: PPM's words, never the manager's.
//!
//! A press copies the pressed answer's stored effects into the card's answer (`pressed`), so the card cannot be
//! rewritten into another effect after the user chose. Those copied effects are the only changes `card_grant` lets a
//! turn PPM started on its own make.
use super::settings_catalog::{change_tier, check_value, format_value, Lookup, Tier};
use super::settings_entries::lookup;
use rusqlite::Connection;
use serde_json::{json, Map, Value};

/// At most this many settings per answer, as `settings_set` takes in one call.
pub const EFFECTS_MAX: usize = 10;
const SETTING_KEY_MAX: usize = 100;
/// How PPM's line under a button starts.
pub const EFFECTS_PREFIX: &str = "Changes in Settings: ";

const SHAPE: &str = "`effects` is a list of 1 to 10 { setting, value }: a key settings_get lists and the value it is to hold.";

/// Whether `raw` is a list of `{setting, value}`; no database. `where_` names the place for the refusal.
fn shape_error(raw: &Value, where_: &str) -> Option<String> {
    let Some(list) = raw.as_array().filter(|l| !l.is_empty() && l.len() <= EFFECTS_MAX) else {
        return Some(format!("{where_}: {SHAPE}"));
    };
    let mut seen: Vec<&str> = vec![];
    for item in list {
        let Some(o) = item.as_object() else { return Some(format!("{where_}: {SHAPE}")) };
        // `label` and `shown` are what PPM stored: an update carries the card's own effects back through here.
        if o.keys().any(|k| !matches!(k.as_str(), "setting" | "value" | "label" | "shown")) || !o.contains_key("value") {
            return Some(format!("{where_}: {SHAPE}"));
        }
        let Some(key) = o.get("setting").and_then(Value::as_str).filter(|k| !k.trim().is_empty() && k.chars().count() <= SETTING_KEY_MAX) else {
            return Some(format!("{where_}: {SHAPE}"));
        };
        if seen.contains(&key) {
            return Some(format!("{where_}: \"{key}\" is named twice."));
        }
        seen.push(key);
    }
    None
}

/// Why the report's `effects` are refused, or `None`; no database (`field_error`). Effects go on a single-choice decision
/// card's options, or on a decision card's OK (no options, no draft: an OK that sends a draft changes nothing else).
pub fn field_error(args: &Map<String, Value>) -> Option<String> {
    let kind = args.get("kind").and_then(Value::as_str).unwrap_or("");
    let decision = kind == "needs_decision" || kind == "urgent";
    let options = args.get("options").and_then(Value::as_array);
    let option_effects = options.is_some_and(|l| l.iter().any(|o| o.get("effects").is_some()));
    if let Some(raw) = args.get("effects") {
        if !decision {
            return Some("`effects` go only with needs_decision or urgent.".into());
        }
        if options.is_some() {
            return Some("With `options`, put `effects` on the option that makes the change, not on the card.".into());
        }
        if args.contains_key("draft") {
            return Some("`effects` do not go with `draft`: an OK that sends a message changes nothing else.".into());
        }
        if let Some(err) = shape_error(raw, "`effects`") {
            return Some(err);
        }
    }
    if option_effects {
        if args.get("multiple") == Some(&json!(true)) {
            return Some("`effects` go only on a card where the user picks one choice, not with `multiple`.".into());
        }
        for o in options.into_iter().flatten() {
            if let Some(raw) = o.get("effects") {
                let id = o.get("id").and_then(Value::as_str).unwrap_or("?");
                if let Some(err) = shape_error(raw, &format!("Option `{id}`'s `effects`")) {
                    return Some(err);
                }
            }
        }
    }
    None
}

/// The effects as the card stores them, each checked against the catalog and the value it holds now:
/// `[{setting, value, label, shown}]`. `Err` is the refusal the manager reads.
pub fn checked(db: &Connection, raw: &Value) -> Result<Vec<Value>, String> {
    let mut out = vec![];
    for item in raw.as_array().into_iter().flatten() {
        let key = item["setting"].as_str().unwrap_or("");
        let entry = match lookup(db, key) {
            Lookup::Setting(entry) => entry,
            Lookup::Refused(r) => return Err(format!("`effects`: \"{key}\" is not changed by the Assistant ({}), so no button may change it.", r.reason)),
            Lookup::Unknown => return Err(format!("`effects`: \"{}\" is not a setting the Assistant changes; settings_get lists the keys.", key.chars().take(60).collect::<String>())),
        };
        if entry.expand.is_some() {
            return Err(format!("`effects`: \"{key}\" stands for several settings at once; name each of them."));
        }
        let value = check_value(&entry, &item["value"]).map_err(|e| format!("`effects`: {}: {e}.", entry.label))?;
        if let Some(why) = entry.never.and_then(|never| never(&value)) {
            return Err(format!("`effects`: {}: {why}", entry.label));
        }
        let before = (entry.read)(db);
        if let Some(validate) = &entry.validate {
            if let Some(refused) = validate(db, &value, &before) {
                return Err(format!("`effects`: {}: {refused}", entry.label));
            }
        }
        if change_tier(&entry, &before, &value) == Tier::Card {
            return Err(format!(
                "`effects`: changing {} to {} asks the user on a card of its own even after a choice, so a button cannot carry it. Leave it off `effects` and let the user change it.",
                entry.label,
                format_value(&entry, &value)
            ));
        }
        out.push(json!({"setting": key, "value": value, "label": entry.label, "shown": format_value(&entry, &value)}));
    }
    Ok(out)
}

/// PPM's line under the button: "Changes in Settings: Time zone → Europe/London; …".
pub fn text(effects: &[Value]) -> String {
    let parts: Vec<String> = effects
        .iter()
        .map(|e| format!("{} → {}", e["label"].as_str().unwrap_or(""), e["shown"].as_str().unwrap_or("")))
        .collect();
    format!("{EFFECTS_PREFIX}{}.", parts.join("; "))
}

/// Checks the report's effects and writes them, with PPM's line, into the payload about to be stored: on each option that
/// names some (matched by id), or on the card for its OK. A payload whose report names none is left as it is.
pub fn attach(db: &Connection, args: &Map<String, Value>, payload: &mut Map<String, Value>) -> Result<(), String> {
    payload.remove("effects");
    payload.remove("effectsText");
    if let Some(raw) = args.get("effects") {
        let stored = checked(db, raw)?;
        payload.insert("effectsText".into(), json!(text(&stored)));
        payload.insert("effects".into(), Value::Array(stored));
    }
    let asked: Vec<(String, Value)> = args
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|o| Some((o.get("id")?.as_str()?.to_owned(), o.get("effects")?.clone())))
        .collect();
    let Some(options) = payload.get_mut("options").and_then(Value::as_array_mut) else { return Ok(()) };
    for option in options.iter_mut() {
        let Some(o) = option.as_object_mut() else { continue };
        o.remove("effects");
        o.remove("effectsText");
        let id = o.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
        if let Some((_, raw)) = asked.iter().find(|(i, _)| *i == id) {
            let stored = checked(db, raw)?;
            o.insert("effectsText".into(), json!(text(&stored)));
            o.insert("effects".into(), Value::Array(stored));
        }
    }
    Ok(())
}

/// The effects a stored card's option or OK carries, as an update hands them back to `field_error`: `[{setting, value}]`.
pub fn as_args(stored: &Value) -> Option<Value> {
    let list = stored.as_array().filter(|l| !l.is_empty())?;
    Some(Value::Array(list.iter().map(|e| json!({"setting": e["setting"], "value": e["value"]})).collect()))
}

/// What a press copies into the answer: the stored effects of the option pressed (`option_id`), or of the card's OK.
pub fn pressed(card: &Value, option_id: Option<&str>) -> Option<Value> {
    let effects = match option_id {
        Some(id) => card["payload"]["options"].as_array()?.iter().find(|o| o["id"] == id)?.get("effects")?.clone(),
        None => card["payload"]["effects"].clone(),
    };
    let pressed = effects.as_array().is_some_and(|l| !l.is_empty());
    pressed.then_some(effects)
}

/// The line under a button, as each surface shows it: an option's, or the OK's.
pub fn line_of(option_or_payload: &Value) -> Option<&str> {
    option_or_payload["effectsText"].as_str().filter(|t| !t.is_empty())
}

#[cfg(test)]
#[path = "card_effects_tests.rs"]
mod tests;
