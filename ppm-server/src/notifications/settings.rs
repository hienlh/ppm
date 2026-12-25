use serde_json::{json, Map, Value};

pub const EVENTS: [&str; 11] = [
    "done",
    "approval_request",
    "question",
    "collab_approval",
    "schedule",
    "schedule_created",
    "jira",
    "design_review",
    "spec_review",
    "extension",
    "memory",
];
const MAX_DELAY: f64 = 3600.0;

/// Events off until the user turns them on (ppm/343): a chat setting up its own schedule and each low-memory warning
/// were the two most frequent notifications (566 and 214 in two weeks) and asked nothing of the user.
pub const OFF_BY_DEFAULT: [&str; 2] = ["schedule_created", "memory"];

/// An event's setting when the user has not set it.
pub fn default_on(event: &str) -> bool {
    !OFF_BY_DEFAULT.contains(&event)
}

/// Whether the user switched `event` off themselves (the stored row says `false`), not just left it at its default.
pub fn switched_off(raw: Option<&Value>, event: &str) -> bool {
    raw.and_then(|r| r["events"].get(event)).and_then(Value::as_bool) == Some(false)
}

fn valid_delay(v: &Value) -> bool {
    v.as_f64()
        .is_some_and(|n| n.fract() == 0.0 && (0.0..=MAX_DELAY).contains(&n))
}

/// Anything missing or malformed takes its default, as rows written by older builds have no row at all.
pub fn resolve(raw: Option<&Value>) -> Value {
    let src = raw.filter(|v| v.is_object()).unwrap_or(&Value::Null);
    let mut events = Map::new();
    for key in EVENTS {
        let on = src["events"].get(key).and_then(Value::as_bool).unwrap_or_else(|| default_on(key));
        events.insert(key.into(), json!(on));
    }
    json!({
        "events": events,
        "delay_seconds": if valid_delay(&src["delay_seconds"]) { src["delay_seconds"].as_f64().unwrap() as i64 } else { 60 },
        "telegram": src["telegram"].as_bool().unwrap_or(true),
        "ntfy": src["ntfy"].as_bool().unwrap_or(true),
    })
}

/// Unknown keys are refused rather than ignored, so a typo in a client does not look like a save.
pub fn parse_patch(body: &Value) -> Result<Value, String> {
    let object = body.as_object().ok_or("Expected an object")?;
    let mut patch = Map::new();
    for (key, value) in object {
        match key.as_str() {
            "delay_seconds" => {
                if !valid_delay(value) {
                    return Err("delay_seconds must be a whole number from 0 to 3600".into());
                }
                patch.insert(key.clone(), json!(value.as_f64().unwrap() as i64));
            }
            "telegram" | "ntfy" => {
                if !value.is_boolean() {
                    return Err(format!("{key} must be true or false"));
                }
                patch.insert(key.clone(), value.clone());
            }
            "events" => {
                let events = value.as_object().ok_or("events must be an object")?;
                for (event, on) in events {
                    if !EVENTS.contains(&event.as_str()) {
                        return Err(format!("Unknown event: {event}"));
                    }
                    if !on.is_boolean() {
                        return Err(format!("events.{event} must be true or false"));
                    }
                }
                patch.insert(key.clone(), value.clone());
            }
            _ => return Err(format!("Unknown setting: {key}")),
        }
    }
    Ok(Value::Object(patch))
}

pub fn apply(current: &Value, patch: &Value) -> Value {
    let mut next = current.clone();
    if let Some(events) = patch["events"].as_object() {
        for (k, v) in events {
            next["events"][k] = v.clone();
        }
    }
    for key in ["delay_seconds", "telegram", "ntfy"] {
        if let Some(v) = patch.get(key) {
            next[key] = v.clone();
        }
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_fill_what_is_missing_or_malformed() {
        let v = resolve(Some(&json!({"events":{"done":false,"jira":"no"},"delay_seconds":1.5,"telegram":"x"})));
        assert_eq!(v["events"]["done"], false);
        assert_eq!(v["events"]["jira"], true);
        assert_eq!(v["delay_seconds"], 60);
        assert_eq!(v["telegram"], true);
        assert_eq!(resolve(None)["events"].as_object().unwrap().len(), 11);
    }

    #[test]
    fn a_schedule_set_up_by_a_chat_and_low_memory_are_off_until_turned_on() {
        let v = resolve(None);
        assert_eq!((v["events"]["schedule_created"].as_bool(), v["events"]["memory"].as_bool()), (Some(false), Some(false)));
        for on in ["done", "approval_request", "question", "collab_approval", "schedule", "jira", "design_review", "spec_review", "extension"] {
            assert_eq!(v["events"][on], true, "{on} stays on");
        }
        let chosen = resolve(Some(&json!({"events": {"memory": true, "schedule_created": true}})));
        assert_eq!((chosen["events"]["schedule_created"].as_bool(), chosen["events"]["memory"].as_bool()), (Some(true), Some(true)));
        assert!(!switched_off(None, "memory"), "left at its default is not switched off");
        assert!(switched_off(Some(&json!({"events": {"memory": false}})), "memory"));
        assert!(!switched_off(Some(&json!({"events": {"memory": true}})), "memory"));
    }
    #[test]
    fn a_patch_is_strict_and_partial() {
        assert!(parse_patch(&json!([])).is_err());
        assert!(parse_patch(&json!({"delay_seconds":3601})).is_err());
        assert!(parse_patch(&json!({"typo":1})).is_err());
        assert!(parse_patch(&json!({"events":{"nope":true}})).is_err());
        let patch = parse_patch(&json!({"events":{"done":false},"delay_seconds":0.0})).unwrap();
        let next = apply(&resolve(None), &patch);
        assert_eq!(next["events"]["done"], false);
        assert_eq!(next["events"]["question"], true);
        assert_eq!(next["delay_seconds"], 0);
    }
}
