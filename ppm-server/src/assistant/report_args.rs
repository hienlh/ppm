//! Reads `report_to_assistant`'s fields into the one shape `field_error` checks (`manager-report-args.ts` and
//! `cardRefList` in `card-withdraw.ts`, TS abf544a78).
//!
//! A Claude tool call writes a string-typed field verbatim and the CLI quotes it, but any other field is spliced into
//! the call's JSON exactly as the model wrote it. When the schema said `draft` was an object and `supersedes` an
//! array, a model that wrote the message itself or one bare card id produced input the CLI could not parse, and
//! refused it before PPM saw anything — with an error quoting only the first 200 bytes, so the model sent the same
//! call again. So both are strings now: `draft` is the message, `draft_to` who it goes to, and `supersedes` one id or
//! several separated by commas.
//!
//! The old forms are still read — `draft: { to, text }` and `supersedes: [ids]` — because a chat keeps the schema it
//! started with, Codex calls tools with real JSON, and a model used to the old shape may put it inside the new string.
use super::telegram::card_format::js_space;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{collections::HashSet, sync::LazyLock};

fn all_strings(arr: &[Value]) -> Option<Vec<String>> {
    arr.iter().map(|v| v.as_str().map(str::to_owned)).collect()
}

fn dedup(list: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    list.into_iter().filter(|s| seen.insert(s.clone())).collect()
}

/// The card ids a tool field names, as a list, or `None` when it names none in a shape we read: a real array of
/// strings, or a string — one id, several separated by commas or spaces, or the text of a JSON array.
pub(crate) fn card_ref_list(raw: &Value) -> Option<Vec<String>> {
    if let Some(arr) = raw.as_array() {
        return all_strings(arr);
    }
    let text = raw.as_str()?.trim_matches(js_space);
    if text.starts_with('[') {
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(text) {
            return all_strings(&arr);
        }
        // Not JSON: read it as a list of ids below.
    }
    let inner = text.strip_prefix('[').unwrap_or(text);
    let inner = inner.strip_suffix(']').unwrap_or(inner);
    let quotes: &[char] = &['"', '\'', '`'];
    let tokens: Vec<String> = inner
        .split(|c: char| js_space(c) || c == ',' || c == ';')
        .map(|t| t.trim_matches(quotes).to_owned())
        .filter(|t| !t.is_empty())
        .collect();
    // A card is named by its id or an 8+ character prefix of it: when some words look like that, the rest are prose
    // around them ("916285e9 — the question changed"), not more cards.
    static CARD_REF_SHAPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[0-9a-f][0-9a-f-]{7,35}$").unwrap());
    let ids: Vec<String> = tokens.iter().filter(|t| CARD_REF_SHAPE.is_match(t)).cloned().collect();
    Some(dedup(if ids.is_empty() { tokens } else { ids }))
}

/// A `{ to, text }` object written inside the `draft` string, or `None` when the string is the message.
fn draft_object_in(text: &str) -> Option<Map<String, Value>> {
    let t = text.trim_matches(js_space);
    if !t.starts_with('{') {
        return None;
    }
    // Only the old shape exactly: a message that merely starts with "{" stays the message.
    match serde_json::from_str::<Value>(t) {
        Ok(Value::Object(o)) if o.get("text").is_some_and(Value::is_string) && o.keys().all(|k| k == "to" || k == "text") => {
            Some(o)
        }
        _ => None,
    }
}

fn is_blank(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| s.trim_matches(js_space).is_empty())
}

/// The report's fields with `draft`/`draft_to` folded into `draft: { to, text }` and `supersedes` into a list.
/// Anything it cannot read is left as it was, for the field check to name. Idempotent.
pub(crate) fn normalize_report_args(raw: &Map<String, Value>) -> Map<String, Value> {
    let mut args = raw.clone();
    // A blank string in an optional string field means "none": refusing a whole urgent report for
    // `"supersedes": ""` would lose it over nothing.
    if is_blank(args.get("supersedes")) {
        args.remove("supersedes");
    }
    if is_blank(args.get("draft_to")) && !args.contains_key("draft") {
        args.remove("draft_to");
    }
    if is_blank(args.get("draft_link")) || args.get("draft_link").is_some_and(Value::is_null) {
        args.remove("draft_link");
    }
    if let Some(s) = args.get("supersedes").filter(|v| v.is_string()) {
        if let Some(list) = card_ref_list(s) {
            args.insert("supersedes".into(), json!(list));
        }
    }
    let to = args.get("draft_to").and_then(Value::as_str).map(str::to_owned);
    let mut draft = args.get("draft").cloned();
    if let Some(Value::String(text)) = &draft {
        if let Some(o) = draft_object_in(text) {
            draft = Some(Value::Object(o));
        } else if let Some(to) = &to {
            draft = Some(json!({ "to": to, "text": text }));
        }
    }
    if let (Some(Value::Object(o)), Some(to)) = (&mut draft, &to) {
        if !o.contains_key("to") {
            o.insert("to".into(), json!(to));
        }
    }
    if let Some(d) = &draft {
        args.insert("draft".into(), d.clone());
    }
    // `draft_to` stays only when nothing took it (the check then says it needs a `draft`) or when it names someone
    // else than the draft itself does: the card must never show one recipient while the manager was told another,
    // so the check refuses rather than picking one.
    if let Some(Value::Object(o)) = &draft {
        let same = match (&to, o.get("to")) {
            (None, _) => true,
            (Some(t), Some(Value::String(dt))) => dt == t,
            _ => false,
        };
        if same {
            args.remove("draft_to");
        }
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(v: Value) -> Value {
        Value::Object(normalize_report_args(v.as_object().unwrap()))
    }

    #[test]
    fn a_card_ref_list_reads_one_id_several_a_json_array_and_ids_inside_prose() {
        assert_eq!(card_ref_list(&json!("916285e9")), Some(vec!["916285e9".into()]));
        assert_eq!(card_ref_list(&json!(" a1b2c3d4, e5f6a7b8 ")), Some(vec!["a1b2c3d4".into(), "e5f6a7b8".into()]));
        // The text of a JSON array is read as written; `withdraw_refs` drops the duplicates.
        assert_eq!(card_ref_list(&json!("[\"a1b2c3d4\",\"a1b2c3d4\"]")), Some(vec!["a1b2c3d4".into(), "a1b2c3d4".into()]));
        assert_eq!(card_ref_list(&json!("a1b2c3d4 a1b2c3d4")), Some(vec!["a1b2c3d4".into()]));
        assert_eq!(card_ref_list(&json!("[a1b2c3d4; 'e5f6a7b8']")), Some(vec!["a1b2c3d4".into(), "e5f6a7b8".into()]));
        assert_eq!(card_ref_list(&json!("916285e9 — the question changed")), Some(vec!["916285e9".into()]));
        assert_eq!(card_ref_list(&json!(["x", "y"])), Some(vec!["x".into(), "y".into()]));
        assert_eq!(card_ref_list(&json!(["x", 1])), None);
        assert_eq!(card_ref_list(&json!(5)), None);
    }

    #[test]
    fn draft_and_draft_to_fold_into_the_old_shape_and_old_forms_still_read() {
        assert_eq!(
            norm(json!({"draft":"Hi","draft_to":"Lan","supersedes":"a1b2c3d4"})),
            json!({"draft":{"to":"Lan","text":"Hi"},"supersedes":["a1b2c3d4"]})
        );
        assert_eq!(norm(json!({"draft":{"to":"Lan","text":"Hi"}})), json!({"draft":{"to":"Lan","text":"Hi"}}));
        assert_eq!(norm(json!({"draft":"{\"to\":\"Lan\",\"text\":\"Hi\"}"})), json!({"draft":{"to":"Lan","text":"Hi"}}));
        assert_eq!(norm(json!({"draft":{"text":"Hi"},"draft_to":"Lan"})), json!({"draft":{"to":"Lan","text":"Hi"}}));
        // A message that only starts with "{" stays the message.
        assert_eq!(norm(json!({"draft":"{x} done","draft_to":"Lan"})), json!({"draft":{"to":"Lan","text":"{x} done"}}));
        // Two recipients: draft_to is kept for the check to refuse.
        assert_eq!(
            norm(json!({"draft":{"to":"Lan","text":"Hi"},"draft_to":"Bob"})),
            json!({"draft":{"to":"Lan","text":"Hi"},"draft_to":"Bob"})
        );
        // A draft with no recipient stays a string; a recipient with no draft stays for the check to name.
        assert_eq!(norm(json!({"draft":"Hi"})), json!({"draft":"Hi"}));
        assert_eq!(norm(json!({"draft_to":"Lan"})), json!({"draft_to":"Lan"}));
        // Blank optional strings count as left out.
        assert_eq!(norm(json!({"supersedes":"  ","draft_to":""})), json!({}));
        assert_eq!(norm(json!({"draft_link":"  "})), json!({}));
        assert_eq!(norm(json!({"draft_link":null})), json!({}));
        // Anything else stays, for the report to keep or leave off with a note (never a refusal).
        assert_eq!(norm(json!({"draft_link":7})), json!({"draft_link":7}));
        let once = norm(json!({"draft":"Hi","draft_to":"Lan","supersedes":"a1b2c3d4"}));
        assert_eq!(norm(once.clone()), once, "idempotent");
    }

    #[test]
    fn a_refusal_names_the_field_to_fix() {
        use super::super::report_tools::field_error;
        let msg = |extra: Value| {
            let mut v = json!({"kind":"needs_decision","title":"x"});
            v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            field_error(&normalize_report_args(v.as_object().unwrap())).unwrap_or_else(|| "filed".into())
        };
        assert!(msg(json!({"draft":"Hello"})).contains("`draft_to`"));
        assert!(msg(json!({"draft_to":"Jim"})).contains("`draft_to` goes with `draft`"));
        assert!(msg(json!({"draft":"Hello","draft_to":"  "})).contains("`draft_to` must name"));
        assert!(msg(json!({"draft":"  ","draft_to":"Jim"})).contains("`draft` must hold"));
        assert!(msg(json!({"draft":"x".repeat(5000),"draft_to":"Jim"})).contains("`draft` is at most"));
        assert!(msg(json!({"draft":{"to":"a","text":"b","cc":"c"}})).contains("`draft_to`"));
        assert!(msg(json!({"draft":"{\"to\":\"A\",\"text\":\"Hi\"}","draft_to":"B"})).contains("different recipients"));
        assert!(msg(json!({"draft":"Hi","draft_to":7})).contains("`draft_to` is text"));
        assert_eq!(msg(json!({"draft":"Hi","draft_to":"Jim"})), "filed");
        assert_eq!(msg(json!({"supersedes":" "})), "filed");
        assert_eq!(msg(json!({"supersedes":"a1b2c3d4, e5f6a7b8"})), "filed");
        assert!(msg(json!({"supersedes":"a, b, c, d, e, f"})).contains("as one string"));
    }
}
