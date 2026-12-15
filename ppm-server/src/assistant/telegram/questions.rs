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

pub(crate) fn normalize_options(raw: &Value) -> Vec<Value> {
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

/// Strings only, blank ones dropped; anything else is not an answer (`answerList`).
fn answer_list(v: Option<&Value>) -> Vec<Value> {
    let list: Vec<&Value> = match v {
        Some(Value::Array(a)) => a.iter().collect(),
        None | Some(Value::Null) => vec![],
        Some(other) => vec![other],
    };
    list.into_iter()
        .filter(|a| a.as_str().is_some_and(|s| !s.trim_matches(super::card_format::js_space).is_empty()))
        .cloned()
        .collect()
}

/// Answers to questions on the card only, as lists of non-blank strings, one for a single choice (`coerceAnswersById`).
pub fn coerce_answers_by_id(qs: &[Value], raw: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(raw) = raw.as_object() else { return out };
    for q in qs {
        let mut list = answer_list(raw.get(id(q)));
        if !multi_select(q) {
            list.truncate(1);
        }
        if !list.is_empty() {
            out.insert(id(q).to_owned(), Value::Array(list));
        }
    }
    out
}

/// An older tab's answer (Claude's shape keyed by question text, or by id; an array by position) read back by id
/// (`legacyAnswersToById`).
pub fn legacy_answers_to_by_id(qs: &[Value], data: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    for (i, q) in qs.iter().enumerate() {
        let raw = match data {
            Value::Array(a) => a.get(i),
            Value::Object(m) => m.get(question(q)).or_else(|| m.get(id(q))),
            _ => None,
        };
        let list = answer_list(raw);
        if !list.is_empty() {
            out.insert(id(q).to_owned(), Value::Array(list));
        }
    }
    out
}

/// Keyed by question text, choices joined with ", ": Claude's AskUserQuestion answer, and with `hide_secret` what every
/// device is shown (`toProviderAnswers` for Claude, `answersForDisplay`).
pub fn answers_by_text(qs: &[Value], by_id: &Map<String, Value>, hide_secret: bool) -> Value {
    let mut out = Map::new();
    for q in qs {
        let Some(list) = by_id.get(id(q)).and_then(Value::as_array).filter(|a| !a.is_empty()) else { continue };
        let joined = if hide_secret && secret(q) {
            "(hidden)".to_owned()
        } else {
            list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
        };
        out.insert(question(q).to_owned(), json!(joined));
    }
    Value::Object(out)
}

#[cfg(test)]
mod answer_tests {
    use super::*;

    fn qs() -> Vec<Value> {
        normalize_claude(&json!({"questions": [
            {"question": "Port?", "options": [{"label": "8080"}]},
            {"question": "Tools?", "multiSelect": true, "options": [{"label": "a"}, {"label": "b"}]},
        ]}))
    }

    #[test]
    fn a_string_is_one_answer_unknown_ids_go_and_a_single_choice_keeps_its_first() {
        let by_id = coerce_answers_by_id(&qs(), &json!({"q1": "9090", "q9": ["x"], "q2": ["a", " ", "b", 3]}));
        assert_eq!(Value::Object(by_id.clone()), json!({"q1": ["9090"], "q2": ["a", "b"]}));
        assert_eq!(Value::Object(coerce_answers_by_id(&qs(), &json!({"q1": ["x", "y"]}))), json!({"q1": ["x"]}));
        assert_eq!(answers_by_text(&qs(), &by_id, true), json!({"Port?": "9090", "Tools?": "a, b"}));
        assert!(coerce_answers_by_id(&qs(), &json!(["9090"])).is_empty());
    }

    #[test]
    fn an_older_tab_answers_by_text_by_id_or_by_position() {
        assert_eq!(Value::Object(legacy_answers_to_by_id(&qs(), &json!({"Port?": "80", "q2": ["a"]}))), json!({"q1": ["80"], "q2": ["a"]}));
        assert_eq!(Value::Object(legacy_answers_to_by_id(&qs(), &json!(["80"]))), json!({"q1": ["80"]}));
        assert!(legacy_answers_to_by_id(&qs(), &Value::Null).is_empty());
    }
}
