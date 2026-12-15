//! Only quota metadata is retained; authentication and unrelated account data never enter snapshots.
use serde_json::{Map, Value};

fn fields(value: &Value, names: &[&str]) -> Value {
    if value.is_null() { return Value::Null; }
    Value::Object(names.iter().filter_map(|name| value.get(*name).map(|v| ((*name).into(), v.clone()))).collect())
}
fn snapshot(value: &Value) -> Value {
    if value.is_null() { return Value::Null; }
    let mut out = fields(value, &["limitId", "limitName", "normalModelSlug", "planType", "rateLimitReachedType", "spendControlReached"]);
    for name in ["primary", "secondary"] {
        if let Some(v) = value.get(name) { out[name] = fields(v, &["usedPercent", "windowDurationMins", "resetsAt"]); }
    }
    if let Some(v) = value.get("credits") { out["credits"] = fields(v, &["hasCredits", "unlimited", "balance"]); }
    if let Some(v) = value.get("individualLimit") { out["individualLimit"] = fields(v, &["unit", "limit", "used", "remainingPercent", "resetsAt"]); }
    out
}
pub(super) fn read(params: &Value) -> Option<Value> {
    let mut out = Map::new();
    for name in ["ordinaryUsageAllowed", "accountId"] {
        if let Some(v) = params.get(name) { out.insert(name.into(), v.clone()); }
    }
    if let Some(v) = params.get("rateLimits") { out.insert("rateLimits".into(), snapshot(v)); }
    if let Some(v) = params.get("rateLimitsByLimitId") {
        out.insert("rateLimitsByLimitId".into(), v.as_object().map(|m| Value::Object(m.iter().map(|(k,v)| (k.clone(),snapshot(v))).collect())).unwrap_or(Value::Null));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}
