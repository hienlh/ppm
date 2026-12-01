//! Replays tests/contracts/wake-context-traces against the Rust renderer: every case's entry (watch report, manager news and
//! restart news) must equal, character for character, what the pinned TypeScript printed (`wake-context-trace.ts`).
#![cfg(test)]
use super::wake_context::render;
use serde_json::{json, Value};

/// `{"$repeat": ["ab ", 3]}` is `"ab ab ab "`; `{"$each": [3, tpl]}` is three copies of `tpl`, `"{i}"` in a string replaced by the
/// copy's number and the string `"$i"` alone by the number itself. Children first, as `JSON.parse`'s reviver does.
fn resolve(v: Value) -> Value {
    match v {
        Value::Object(o) => {
            let o: serde_json::Map<String, Value> = o.into_iter().map(|(k, v)| (k, resolve(v))).collect();
            if let Some(Value::Array(r)) = o.get("$repeat") {
                return Value::String(r[0].as_str().unwrap().repeat(r[1].as_u64().unwrap() as usize));
            }
            if let Some(Value::Array(e)) = o.get("$each") {
                return Value::Array((0..e[0].as_u64().unwrap()).map(|i| fill(&e[1], i)).collect());
            }
            Value::Object(o)
        }
        Value::Array(a) => Value::Array(a.into_iter().map(resolve).collect()),
        other => other,
    }
}

fn fill(template: &Value, i: u64) -> Value {
    match template {
        Value::String(s) if s == "$i" => json!(i),
        Value::String(s) => Value::String(s.replace("{i}", &i.to_string())),
        Value::Array(a) => Value::Array(a.iter().map(|t| fill(t, i)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), fill(v, i))).collect()),
        other => other.clone(),
    }
}

fn replay(corpus: &str) -> Value {
    let scenario = resolve(serde_json::from_str(corpus).unwrap());
    let list = |c: &Value, key: &str| c[key].as_array().cloned().unwrap_or_default();
    let cases: Vec<Value> = scenario["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| json!({"name": c["name"], "entry": render(&list(c, "watch"), &list(c, "news"))}))
        .collect();
    json!({ "cases": cases })
}

fn check(corpus: &str, golden: &str) {
    let got = replay(corpus);
    let want: Value = serde_json::from_str(golden).unwrap();
    let (got, want) = (got["cases"].as_array().unwrap(), want["cases"].as_array().unwrap());
    assert_eq!(got.len(), want.len(), "every case is replayed");
    for (g, w) in got.iter().zip(want) {
        assert_eq!(g["name"], w["name"]);
        if g["entry"] != w["entry"] {
            let (a, b) = (g["entry"].as_str().unwrap_or("<none>"), w["entry"].as_str().unwrap_or("<none>"));
            let at = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
            let around = |s: &str| s.chars().skip(at.saturating_sub(40)).take(120).collect::<String>();
            panic!("case {}: first difference at character {at}\n  rust: {:?}\n  ts:   {:?}", w["name"], around(a), around(b));
        }
    }
}

#[test]
fn watch_reports_match_the_pinned_typescript() {
    check(include_str!("../../../tests/contracts/wake-context-traces/watch.json"), include_str!("../../../tests/contracts/wake-context-traces/watch.golden.json"));
}

#[test]
fn manager_news_matches_the_pinned_typescript() {
    check(include_str!("../../../tests/contracts/wake-context-traces/news.json"), include_str!("../../../tests/contracts/wake-context-traces/news.golden.json"));
}

#[test]
fn restart_news_matches_the_pinned_typescript() {
    check(include_str!("../../../tests/contracts/wake-context-traces/restart.json"), include_str!("../../../tests/contracts/wake-context-traces/restart.golden.json"));
}

#[test]
fn a_turn_with_everything_matches_the_pinned_typescript() {
    check(include_str!("../../../tests/contracts/wake-context-traces/combined.json"), include_str!("../../../tests/contracts/wake-context-traces/combined.golden.json"));
}
