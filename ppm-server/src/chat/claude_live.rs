//! What a chat's live Claude CLI answers without a turn: Claude Code's `/context` (`readContextUsage`) and `/btw`
//! (`askSideQuestion`) in TS `src/providers/claude-agent-sdk.ts`, sent as control requests through `claude::Controller`.

use crate::claude::Controller;
use serde_json::{json, Map, Value};
use std::time::Duration;

/// `detail: "full"` asks the token-count API for every category, which can take a few seconds.
const CONTEXT_USAGE_TIMEOUT: Duration = Duration::from_secs(20);
/// A side question is one model call with no tools; this only bounds one that never answers.
const SIDE_QUESTION_TIMEOUT: Duration = Duration::from_secs(120);

/// What fills the session's context window, or null when the CLI does not answer in time (`readContextUsage`).
pub(crate) async fn read_context_usage(control: &Controller, detail: &str) -> Value {
    let ask = control.request(json!({"subtype":"get_context_usage","detail":detail}), false);
    match tokio::time::timeout(CONTEXT_USAGE_TIMEOUT, ask).await {
        Ok(Ok(answer)) => context_usage_view(&answer).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// `/btw`: the CLI's answer (null when it gave none), or the message the route reports as 502 (`askSideQuestion`).
pub(crate) async fn ask_side_question(control: &Controller, question: &str) -> Result<Value, String> {
    let ask = control.request(json!({"subtype":"side_question","question":question}), true);
    match tokio::time::timeout(SIDE_QUESTION_TIMEOUT, ask).await {
        // Dropping the request sends `control_cancel_request`, as the SDK does when its signal aborts.
        Err(_) => Err("The operation was aborted.".into()),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(answer)) if answer.is_object() => Ok(answer.get("response").cloned().unwrap_or(Value::Null)),
        Ok(Ok(_)) => Err("Claude did not answer".into()),
    }
}

/// The CLI's `get_context_usage` answer reduced to the rows a person reads (`toContextUsageView`,
/// TS `src/shared/context-usage.ts`). None where the TS function would throw.
pub(crate) fn context_usage_view(answer: &Value) -> Option<Value> {
    let answer = answer.as_object()?;
    let categories: &[Value] = match answer.get("categories") {
        None | Some(Value::Null) => &[],
        Some(Value::Array(list)) => list,
        // A string iterates as characters, none of which has tokens.
        Some(Value::String(_)) => &[],
        Some(_) => return None,
    };
    let mut rows: Vec<(u8, f64, Value)> = Vec::new();
    for c in categories {
        if truthy(&c["isDeferred"]) || c["kind"] == "deferred" {
            continue;
        }
        let kind = match c["kind"].as_str() {
            Some(k @ ("used" | "free" | "buffer")) => k,
            _ if c["id"] == "free_space" => "free",
            _ => "used",
        };
        let tokens = member(c.get("tokens"));
        if !(tokens > 0.0) {
            continue;
        }
        let tokens = js_round(tokens);
        let id = match c.get("id") {
            None | Some(Value::Null) => c.get("name").cloned(),
            id => id.cloned(),
        };
        let order = match kind { "used" => 0, "buffer" => 1, _ => 2 };
        let mut row = Map::new();
        put(&mut row, "id", id);
        put(&mut row, "name", c.get("name").cloned());
        row.insert("tokens".into(), js_number(tokens));
        row.insert("kind".into(), json!(kind));
        rows.push((order, tokens, Value::Object(row)));
    }
    // Used rows first, largest first; the buffer and the free space close the list (a stable sort, as JS's).
    rows.sort_by(|x, y| x.0.cmp(&y.0).then(y.1.partial_cmp(&x.1).unwrap_or(std::cmp::Ordering::Equal)));
    let mut view = Map::new();
    put(&mut view, "model", answer.get("model").cloned());
    let pct = js_round(member(answer.get("percentage")));
    view.insert("percentage".into(), js_number(if pct.is_nan() { pct } else { pct.clamp(0.0, 100.0) }));
    view.insert("totalTokens".into(), js_number(js_round(member(answer.get("totalTokens")))));
    view.insert("maxTokens".into(), js_number(js_round(member(answer.get("maxTokens")))));
    view.insert("rows".into(), Value::Array(rows.into_iter().map(|r| r.2).collect()));
    Some(Value::Object(view))
}

/// JSON.stringify leaves an `undefined` member out; a null stays.
fn put(map: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        map.insert(key.into(), value);
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// JS `Number(v)` for a member that may be missing: `undefined` is NaN, `null` is 0.
fn member(v: Option<&Value>) -> f64 {
    v.map_or(f64::NAN, number)
}

/// JS `Number(v)` for what a JSON value can be (an array goes through its `join(",")`, as ToPrimitive does).
fn number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Null => 0.0,
        Value::String(s) => string_number(s),
        Value::Array(_) => string_number(&crate::basic::settings_config::js_string(v)),
        Value::Object(_) => f64::NAN,
    }
}

fn string_number(s: &str) -> f64 {
    if crate::basic::appearance::js_trim(s).is_empty() {
        return 0.0;
    }
    crate::basic::settings_config::js_number(s).unwrap_or(f64::NAN)
}


/// `Math.round`: halves go up.
fn js_round(x: f64) -> f64 {
    if !x.is_finite() { return x; }
    let r = x.floor();
    if x - r >= 0.5 { r + 1.0 } else { r }
}

/// A number as JSON.stringify writes it: NaN and infinities become null, whole numbers have no fraction.
fn js_number(x: f64) -> Value {
    if !x.is_finite() {
        Value::Null
    } else if x.fract() == 0.0 && x.abs() < 9.007_199_254_740_992e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_usage_view_keeps_in_window_rows_used_first_largest_first() {
        let answer = json!({
            "model": "claude-opus-5-5", "percentage": 41.6, "totalTokens": 83211.4, "maxTokens": 200000,
            "categories": [
                {"id":"free_space","name":"Free space","tokens":100000.2},
                {"id":"system_tools","name":"System tools","tokens":12000.5,"kind":"used"},
                {"name":"MCP tools","tokens":9000,"isDeferred":true},
                {"id":"autocompact","name":"Autocompact buffer","tokens":5000,"kind":"buffer"},
                {"id":"messages","name":"Messages","tokens":60000},
                {"id":"memory","name":"Memory files","tokens":0},
                {"id":"agents","name":"Agents","tokens":12000.5,"kind":"deferred"},
                {"id":"skills","name":"Skills","tokens":12000.4}
            ]
        });
        assert_eq!(
            context_usage_view(&answer).unwrap(),
            json!({"model":"claude-opus-5-5","percentage":42,"totalTokens":83211,"maxTokens":200000,"rows":[
                {"id":"messages","name":"Messages","tokens":60000,"kind":"used"},
                {"id":"system_tools","name":"System tools","tokens":12001,"kind":"used"},
                {"id":"skills","name":"Skills","tokens":12000,"kind":"used"},
                {"id":"autocompact","name":"Autocompact buffer","tokens":5000,"kind":"buffer"},
                {"id":"free_space","name":"Free space","tokens":100000,"kind":"free"}
            ]})
        );
    }

    #[test]
    fn context_usage_view_clamps_and_drops_what_js_would_not_write() {
        let view = context_usage_view(&json!({"percentage": 140, "categories": null})).unwrap();
        assert_eq!(view, json!({"percentage":100,"totalTokens":null,"maxTokens":null,"rows":[]}));
        assert_eq!(context_usage_view(&json!({"categories": {"a": 1}})), None);
        // Math.round(null) is 0 while a missing member is NaN, which JSON writes as null.
        let nulls = context_usage_view(&json!({"percentage": null, "totalTokens": null, "maxTokens": "  ", "categories": []})).unwrap();
        assert_eq!(nulls, json!({"percentage":0,"totalTokens":0,"maxTokens":0,"rows":[]}));
        let coerced = context_usage_view(&json!({"percentage": "12.5", "totalTokens": [7], "maxTokens": [1, 2],
            "categories": [{"name":"s","tokens":"40"},{"name":"t","tokens":[3]},{"name":"u","tokens":null},{"name":"v","tokens":{}}]})).unwrap();
        assert_eq!(coerced, json!({"percentage":13,"totalTokens":7,"maxTokens":null,"rows":[
            {"id":"s","name":"s","tokens":40,"kind":"used"},{"id":"t","name":"t","tokens":3,"kind":"used"}]}));
        assert_eq!(context_usage_view(&Value::Null), None);
        let ties = context_usage_view(&json!({"categories":[{"name":"b","tokens":5},{"name":"a","tokens":5}]})).unwrap();
        assert_eq!(ties["rows"][0]["name"], "b", "equal sizes keep the CLI's order");
    }
}
