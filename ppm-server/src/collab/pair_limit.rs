//! The limit on automatic messages between two chats (`send_to_session` between chats of a project): a switch, the
//! number every pair gets, and numbers set for one project or one pair of chats, all under `ai.session_collab`.
//!
//! - `pairLimitOn` (absent = on): off means no pair of chats is ever stopped.
//! - `maxAutoMessagesPerPair`: the number every pair gets (1..200, default 20).
//! - `projectPairLimits`: `{ "<project name>": n }`, the number for every pair of chats in that project.
//! - `pairLimits`: `{ "<id>|<id>": n }` (ids sorted), the number for one pair, ahead of its project's.
//!
//! In the two maps `n` is 0..200 and 0 means no limit for that project or pair. The PPM Assistant's own messages to
//! manager chats have a budget of their own (`assistant_guards`) and are not counted here.
use serde_json::{json, Map, Value};

pub(crate) const MAX: i64 = 200;
/// How many numbers each map holds at most: a project or pair past this is refused rather than stored.
const MAX_OVERRIDES: usize = 500;
const MAX_KEY_CHARS: usize = 300;

/// The map key of a pair: both ids, sorted, joined by `|` (the order `collab_budget` keeps them in).
pub(crate) fn pair_key(a: &str, b: &str) -> String {
    if a < b { format!("{a}|{b}") } else { format!("{b}|{a}") }
}

/// Whether pairs of chats are limited at all.
pub(crate) fn limit_on(ai: &Value) -> bool {
    ai["session_collab"]["pairLimitOn"] != false
}

/// A stored per-project or per-pair number as it applies: a finite number rounded and held to 0..200.
fn stored_override(v: &Value) -> Option<i64> {
    v.as_f64().filter(|n| n.is_finite()).map(|n| ((n + 0.5).floor() as i64).clamp(0, MAX))
}

/// The number set for `project`, if any (0 = no limit).
pub(crate) fn project_override(ai: &Value, project: &str) -> Option<i64> {
    stored_override(&ai["session_collab"]["projectPairLimits"][project])
}

/// The number set for the pair `key` (`pair_key`), if any (0 = no limit).
pub(crate) fn pair_override(ai: &Value, key: &str) -> Option<i64> {
    stored_override(&ai["session_collab"]["pairLimits"][key])
}

/// How many automatic messages the pair `a`, `b` of `project` may send before the user is asked; `None` = no limit.
pub(crate) fn resolve(ai: &Value, project: &str, a: &str, b: &str) -> Option<i64> {
    if !limit_on(ai) {
        return None;
    }
    let n = pair_override(ai, &pair_key(a, b))
        .or_else(|| project_override(ai, project))
        .unwrap_or_else(|| super::collab_setting(ai, "maxAutoMessagesPerPair"));
    (n > 0).then_some(n)
}

/// A limit as a comparable size: `None` (no limit) is the largest.
pub(crate) fn rank(limit: Option<i64>) -> i64 {
    limit.unwrap_or(i64::MAX)
}

/// `PUT /api/settings/ai`'s check of one of the two maps: `patch` names projects or pairs with a number (0..200) or
/// `null` to drop it. Answers the whole map as it is to be stored.
pub(crate) fn patch_overrides(name: &str, current: &Value, patch: &Value) -> Result<Value, String> {
    let Some(patch) = patch.as_object() else { return Err(format!("session_collab.{name} must be an object")) };
    let mut out: Map<String, Value> = current.as_object().cloned().unwrap_or_default();
    for (key, value) in patch {
        let bad_key = key.trim().is_empty()
            || key.chars().count() > MAX_KEY_CHARS
            || (name == "pairLimits" && key.split('|').filter(|id| !id.is_empty()).count() != 2);
        if bad_key {
            let what = if name == "pairLimits" { "two session ids joined by |" } else { "a project name" };
            return Err(format!("session_collab.{name} keys must be {what}"));
        }
        if value.is_null() {
            out.remove(key);
            continue;
        }
        let n = value
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| format!("session_collab.{name}.{key} must be a number from 0 to {MAX}, or null"))?;
        let key = if name == "pairLimits" {
            let mut ids = key.split('|');
            pair_key(ids.next().unwrap_or(""), ids.next().unwrap_or(""))
        } else {
            key.clone()
        };
        out.insert(key, json!((n.round() as i64).clamp(0, MAX)));
    }
    if out.len() > MAX_OVERRIDES {
        return Err(format!("session_collab.{name} holds at most {MAX_OVERRIDES} entries"));
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_takes_its_own_number_then_its_projects_then_the_global_one() {
        let ai = json!({"session_collab":{"maxAutoMessagesPerPair":20,"projectPairLimits":{"web":5,"open":0},"pairLimits":{"a|b":50,"c|d":0}}});
        assert_eq!(resolve(&ai, "ppm", "x", "y"), Some(20), "nothing set: the global number");
        assert_eq!(resolve(&ai, "web", "x", "y"), Some(5), "the project's number");
        assert_eq!(resolve(&ai, "web", "b", "a"), Some(50), "the pair's number wins, whichever way round");
        assert_eq!(resolve(&ai, "open", "x", "y"), None, "0 for a project is no limit");
        assert_eq!(resolve(&ai, "web", "c", "d"), None, "0 for a pair is no limit");
        assert_eq!(resolve(&json!({}), "ppm", "x", "y"), Some(20), "the default");
        let off = json!({"session_collab":{"pairLimitOn":false,"pairLimits":{"a|b":3}}});
        assert_eq!(resolve(&off, "ppm", "a", "b"), None, "switched off, nothing is limited");
        let odd = json!({"session_collab":{"projectPairLimits":{"web":"5","big":900}}});
        assert_eq!(resolve(&odd, "web", "x", "y"), Some(20), "a stored string is ignored");
        assert_eq!(resolve(&odd, "big", "x", "y"), Some(200), "a stored number is held to 200");
        assert!(rank(None) > rank(Some(200)));
    }

    #[test]
    fn a_patch_adds_changes_and_drops_numbers_and_refuses_bad_ones() {
        let now = json!({"web":5,"api":7});
        let out = patch_overrides("projectPairLimits", &now, &json!({"web":null,"api":250,"new":2.6})).unwrap();
        assert_eq!(out, json!({"api":200,"new":3}));
        let pairs = patch_overrides("pairLimits", &Value::Null, &json!({"z|a":4})).unwrap();
        assert_eq!(pairs, json!({"a|z":4}), "a pair is stored in sorted order");
        assert!(patch_overrides("pairLimits", &Value::Null, &json!({"lonely":4})).is_err());
        assert!(patch_overrides("pairLimits", &Value::Null, &json!({"a|b|c":4})).is_err());
        assert!(patch_overrides("projectPairLimits", &Value::Null, &json!({" ":4})).is_err());
        assert!(patch_overrides("projectPairLimits", &Value::Null, &json!({"web":"4"})).is_err());
        assert!(patch_overrides("projectPairLimits", &Value::Null, &json!(["web"])).is_err());
        let many: Map<String, Value> = (0..=MAX_OVERRIDES).map(|i| (format!("p{i}"), json!(1))).collect();
        assert!(patch_overrides("projectPairLimits", &Value::Null, &Value::Object(many)).is_err());
    }
}
