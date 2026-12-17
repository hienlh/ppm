//! The `voice_reply` config row (TS `voice-reply-settings.ts`, `src/shared/voice-reply-settings.ts`): whether answers
//! are read aloud, after which messages, in which voice, how fast and at which quality. Everything read from the row goes
//! through [`normalize`], because the row is user data a CLI, an older build or a hand edit may have left in any shape.
//!
//! `model` (ppm/177) names the installed model replies read with; it is left out of the row while it is Supertonic 3,
//! so a row from before it, and what TS answers, stay the same. `sid` is a voice of that model.
//!
//! `engine` is ppm-rs's own (`docs/ts-sync.md` → Deliberate differences): `browser`, the default, has the page read an
//! answer with the browser's own voice, so the host makes a reply only for a turn opened from Telegram (a voice note
//! needs a file); `host` is TS's behaviour, the PPM voice for every reply.
use rusqlite::Connection;
use serde_json::{json, Map, Value};

const KEY: &str = "voice_reply";
pub(crate) const SPEED_MIN: f64 = 0.8;
pub(crate) const SPEED_MAX: f64 = 1.3;

/// Whether the PPM voice on this host reads replies for chats in PPM too, not only for Telegram.
pub(crate) fn host_reads_every_reply(config: &Value) -> bool {
    config["engine"] == "host"
}

/// Flow-matching steps for `model`, the model that actually reads (a fallback reads at its own): `high` = the model's
/// [`super::catalog::ModelSpec::high_steps`] (Supertonic 3: 8, ~7 s per 30 s of speech), `fast` = 5 (~3.6 s).
pub(crate) fn steps(config: &Value, model: &super::catalog::ModelSpec) -> i32 {
    if config["quality"] == "fast" { 5 } else { model.high_steps }
}

/// JS `Math.round` (halves toward +∞).
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// The stored row in a shape every reader can trust; anything missing or out of range takes its default.
pub(crate) fn normalize(raw: &Value) -> Value {
    let empty = Map::new();
    let v = raw.as_object().unwrap_or(&empty);
    let model = v.get("model").and_then(Value::as_str).and_then(super::catalog::model).unwrap_or(super::catalog::MODELS[0]);
    let sid = v
        .get("sid")
        .and_then(Value::as_f64)
        .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n < model.voice_count() as f64)
        .map(|n| n as i64)
        .unwrap_or(i64::from(model.default_voice));
    let speed = v
        .get("speed")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(|n| js_round(n.clamp(SPEED_MIN, SPEED_MAX) * 100.0) / 100.0)
        .unwrap_or(1.0);
    let mut out = json!({
        "when": if v.get("when").and_then(Value::as_str) == Some("always") { "always" } else { "voice" },
        "engine": if v.get("engine").and_then(Value::as_str) == Some("host") { "host" } else { "browser" },
        "sid": sid,
        "speed": speed,
        "quality": if v.get("quality").and_then(Value::as_str) == Some("fast") { "fast" } else { "high" },
    });
    if let Some(enabled) = v.get("enabled").and_then(Value::as_bool) {
        out["enabled"] = json!(enabled);
    }
    if model.id != super::catalog::MODELS[0].id {
        out["model"] = json!(model.id);
    }
    out
}

pub(crate) fn read(db: &Connection) -> Value {
    normalize(&crate::notifications::read(db, KEY).unwrap_or(Value::Null))
}

/// The fields of a `PUT` body that may change the row; anything else in it is ignored.
pub(crate) fn patch_of(body: &Value) -> Map<String, Value> {
    let mut patch = Map::new();
    if let Some(enabled) = body.get("enabled").and_then(Value::as_bool) {
        patch.insert("enabled".into(), json!(enabled));
    }
    for key in ["when", "engine", "model", "sid", "speed", "quality"] {
        if let Some(v) = body.get(key).filter(|v| !v.is_null()) {
            patch.insert(key.into(), v.clone());
        }
    }
    patch
}

/// Merges `patch` over the stored row and saves it; unknown or out-of-range values fall back.
pub(crate) fn update(db: &Connection, patch: &Map<String, Value>) -> rusqlite::Result<Value> {
    let mut merged = read(db);
    for (k, v) in patch {
        merged[k] = v.clone();
    }
    let next = normalize(&merged);
    crate::notifications::write(db, KEY, &next)?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_in_any_shape_reads_back_valid() {
        assert_eq!(normalize(&Value::Null), json!({"when": "voice", "engine": "browser", "sid": 0, "speed": 1.0, "quality": "high"}));
        assert_eq!(
            normalize(&json!({"enabled": true, "when": "always", "engine": "host", "sid": 7, "speed": 1.234, "quality": "fast"})),
            json!({"enabled": true, "when": "always", "engine": "host", "sid": 7, "speed": 1.23, "quality": "fast"})
        );
        assert_eq!(normalize(&json!({"sid": 10, "speed": 9, "engine": "cloud"})), json!({"when": "voice", "engine": "browser", "sid": 0, "speed": 1.3, "quality": "high"}));
        assert!(host_reads_every_reply(&normalize(&json!({"engine": "host"}))));
        assert!(!host_reads_every_reply(&normalize(&json!({}))));
        assert_eq!(normalize(&json!({"sid": 2.5, "speed": 0.1, "enabled": "yes"}))["sid"], 0);
        assert_eq!(normalize(&json!({"speed": 0.1}))["speed"], 0.8);
        assert_eq!(normalize(&json!({"speed": 1.005}))["speed"], 1.0);
        use super::super::catalog::{KORVA, SUPERTONIC, VIENEU_TURBO};
        assert_eq!(steps(&json!({"quality": "fast"}), &SUPERTONIC), 5);
        assert_eq!(steps(&json!({}), &SUPERTONIC), 8);
        assert_eq!((steps(&json!({}), &KORVA), steps(&json!({"quality": "fast"}), &KORVA)), (16, 5), "KorvaTTS: 16/5 (ppm/177)");
        assert_eq!(steps(&json!({}), &VIENEU_TURBO), 8);
        // Supertonic 3 is never written as `model`, and a model the catalog does not know reads as it.
        assert_eq!(normalize(&json!({"model": "supertonic-3", "sid": 9})), json!({"when": "voice", "engine": "browser", "sid": 9, "speed": 1.0, "quality": "high"}));
        assert_eq!(normalize(&json!({"model": "vieneu-v9", "sid": 24})), json!({"when": "voice", "engine": "browser", "sid": 0, "speed": 1.0, "quality": "high"}));
        assert_eq!(patch_of(&json!({"model": "supertonic-3"})).get("model"), Some(&json!("supertonic-3")));
    }

    #[test]
    fn an_update_merges_over_the_row_and_survives_a_reread() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)").unwrap();
        let first = update(&db, &patch_of(&json!({"enabled": true, "sid": 3, "bogus": 1}))).unwrap();
        assert_eq!(first, json!({"enabled": true, "when": "voice", "engine": "browser", "sid": 3, "speed": 1.0, "quality": "high"}));
        let second = update(&db, &patch_of(&json!({"speed": 1.2, "enabled": null, "engine": "host"}))).unwrap();
        assert_eq!(second, json!({"enabled": true, "when": "voice", "engine": "host", "sid": 3, "speed": 1.2, "quality": "high"}));
        assert_eq!(read(&db), second);
    }
}
