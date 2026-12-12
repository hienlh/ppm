//! The `voice_reply` config row (TS `shared/voice-reply-settings.ts`, `voice-reply/voice-reply-settings.ts`): whether
//! answers are read aloud, after which messages, in which voice, how fast and at which quality. Every reader takes it
//! through [`normalize`], so anything missing or out of range falls back to its default.
use serde_json::{json, Map, Value};

pub const SPEED_MIN: f64 = 0.8;
pub const SPEED_MAX: f64 = 1.3;
/// Supertonic 3's preset voices (`sid` 0-9).
pub const VOICES: i64 = 10;

/// The 31 language codes Supertonic 3 reads (sherpa-onnx's `--lang` list); it has no Chinese.
pub const SUPERTONIC_LANGS: [&str; 31] = [
    "en", "ko", "ja", "ar", "bg", "cs", "da", "de", "el", "es", "et", "fi", "fr", "hi", "hr", "hu", "id", "it", "lt", "lv",
    "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv", "tr", "uk", "vi",
];

pub fn is_spoken_language(lang: &str) -> bool {
    SUPERTONIC_LANGS.contains(&lang)
}

/// The row in a shape every reader can trust (`normalizeVoiceReplyConfig`). `enabled` stays absent until someone chose.
pub fn normalize(raw: &Value) -> Value {
    let empty = Map::new();
    let v = raw.as_object().unwrap_or(&empty);
    let sid = v.get("sid").and_then(Value::as_f64).filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n < VOICES as f64).map_or(0, |n| n as i64);
    let speed = match v.get("speed").and_then(Value::as_f64).filter(|n| n.is_finite()) {
        Some(s) => (s.clamp(SPEED_MIN, SPEED_MAX) * 100.0).round() / 100.0,
        None => 1.0,
    };
    let mut out = json!({
        "when": if v.get("when").and_then(Value::as_str) == Some("always") { "always" } else { "voice" },
        "sid": sid,
        "speed": speed,
        "quality": if v.get("quality").and_then(Value::as_str) == Some("fast") { "fast" } else { "high" },
    });
    if let Some(enabled) = v.get("enabled").and_then(Value::as_bool) {
        out["enabled"] = json!(enabled);
    }
    out
}

/// `VOICE_REPLY_STEPS`: `high` = 8 flow-matching steps (the default), `fast` = 5.
pub fn steps(config: &Value) -> u32 {
    if config["quality"] == "fast" {
        5
    } else {
        8
    }
}

/// On only once somebody turned it on; not chosen yet counts as off.
pub fn enabled(config: &Value) -> bool {
    config["enabled"] == true
}

/// The patch `PUT /api/speech/voice-reply-settings` takes: only the known fields of the body, merged over the stored row.
pub fn merge_patch(stored: &Value, body: &Value) -> Value {
    let mut next = normalize(stored);
    if let Some(enabled) = body.get("enabled").and_then(Value::as_bool) {
        next["enabled"] = json!(enabled);
    }
    for key in ["when", "sid", "speed", "quality"] {
        if let Some(v) = body.get(key).filter(|v| !v.is_null()) {
            next[key] = v.clone();
        }
    }
    normalize(&next)
}

/// The small note on a Telegram voice reply (HTML): the model's license asks that machine-made speech say so.
pub fn caption(lang: &str) -> &'static str {
    if lang == "vi" {
        "🔊 <i>Giọng đọc AI</i>"
    } else {
        "🔊 <i>AI voice</i>"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anything_missing_or_out_of_range_takes_its_default_and_enabled_stays_unset() {
        assert_eq!(normalize(&Value::Null), json!({"when":"voice","sid":0,"speed":1.0,"quality":"high"}));
        assert_eq!(
            normalize(&json!({"when":"always","sid":7,"speed":1.234,"quality":"fast","enabled":true})),
            json!({"when":"always","sid":7,"speed":1.23,"quality":"fast","enabled":true})
        );
        assert_eq!(normalize(&json!({"sid":10,"speed":3,"when":"x"})), json!({"when":"voice","sid":0,"speed":1.3,"quality":"high"}));
        assert_eq!(normalize(&json!({"sid":2.5,"speed":0.1}))["sid"], 0);
        assert_eq!(normalize(&json!({"speed":0.1}))["speed"], 0.8);
        assert_eq!(steps(&normalize(&json!({"quality":"fast"}))), 5);
        assert!(!enabled(&normalize(&json!({}))));
    }

    #[test]
    fn a_patch_changes_only_what_it_names() {
        let stored = json!({"enabled":true,"when":"always","sid":3,"speed":1.1,"quality":"fast"});
        assert_eq!(merge_patch(&stored, &json!({"sid":5,"other":1})), json!({"enabled":true,"when":"always","sid":5,"speed":1.1,"quality":"fast"}));
        assert_eq!(merge_patch(&stored, &json!({"enabled":false}))["enabled"], false);
    }
}
