//! The questions an AI asks the user, in the one shape every provider's card is read in (`shared/approval-questions.ts`):
//! `{id, question, header?, options: [{label, description?, preview?}], multiSelect, allowsFreeText, secret?}`. Kept as JSON
//! values: they arrive off the wire in that shape and `card_actions::answers_by_id_error` reads them the same way.
use serde_json::{json, Map, Value};

pub fn id(q: &Value) -> &str {
    q["id"].as_str().unwrap_or("")
}
pub fn question(q: &Value) -> &str {
    q["question"].as_str().unwrap_or("")
}
pub fn header(q: &Value) -> Option<&str> {
    q["header"].as_str()
}
pub fn options(q: &Value) -> &[Value] {
    q["options"].as_array().map_or(&[], |a| a.as_slice())
}
pub fn label(o: &Value) -> &str {
    o["label"].as_str().unwrap_or("")
}
pub fn multi_select(q: &Value) -> bool {
    q["multiSelect"] == true
}
pub fn allows_free_text(q: &Value) -> bool {
    q["allowsFreeText"] == true
}
pub fn secret(q: &Value) -> bool {
    q["secret"] == true
}

fn normalize_options(raw: &Value) -> Vec<Value> {
    let Some(raw) = raw.as_array() else { return vec![] };
    let mut out = vec![];
    for o in raw {
        // Codex may send a bare label.
        if let Some(s) = o.as_str() {
            if !s.is_empty() {
                out.push(json!({"label": s}));
            }
            continue;
        }
        let Some(label) = o["label"].as_str().filter(|l| !l.is_empty()) else { continue };
        let mut one = Map::new();
        one.insert("label".into(), json!(label));
        for key in ["description", "preview"] {
            if let Some(v) = o[key].as_str().filter(|v| !v.is_empty()) {
                one.insert(key.into(), json!(v));
            }
        }
        out.push(Value::Object(one));
    }
    out
}

/// Claude's AskUserQuestion input (`{ questions: [{ question, header, options, multiSelect }] }`).
pub fn normalize_claude(input: &Value) -> Vec<Value> {
    let Some(raw) = input["questions"].as_array() else { return vec![] };
    raw.iter()
        .enumerate()
        .filter(|(_, q)| q["question"].is_string())
        .map(|(i, q)| {
            let mut one = Map::new();
            // Index-based so the id survives a question text that repeats another's.
            one.insert("id".into(), json!(format!("q{}", i + 1)));
            one.insert("question".into(), q["question"].clone());
            if let Some(h) = q["header"].as_str().filter(|h| !h.is_empty()) {
                one.insert("header".into(), json!(h));
            }
            one.insert("options".into(), Value::Array(normalize_options(&q["options"])));
            one.insert("multiSelect".into(), json!(q["multiSelect"] == true));
            // Claude's tool always takes a typed answer beside its choices.
            one.insert("allowsFreeText".into(), json!(true));
            Value::Object(one)
        })
        .collect()
}

/// Normalized questions off the wire (an event, a greeting), or `None` when not that shape.
pub fn from_wire(raw: &Value) -> Option<Vec<Value>> {
    let raw = raw.as_array()?;
    let mut out = vec![];
    for q in raw {
        if !q["id"].is_string() || !q["question"].is_string() {
            return None;
        }
        let mut one = Map::new();
        one.insert("id".into(), q["id"].clone());
        one.insert("question".into(), q["question"].clone());
        if let Some(h) = q["header"].as_str().filter(|h| !h.is_empty()) {
            one.insert("header".into(), json!(h));
        }
        one.insert("options".into(), Value::Array(normalize_options(&q["options"])));
        one.insert("multiSelect".into(), json!(q["multiSelect"] == true));
        one.insert("allowsFreeText".into(), json!(q["allowsFreeText"] == true));
        if q["secret"] == true {
            one.insert("secret".into(), json!(true));
        }
        out.push(Value::Object(one));
    }
    Some(out)
}
