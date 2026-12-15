//! Codex asking the user questions (`codex-user-input.ts`, `normalizeCodexQuestions` in `approval-questions.ts`).
//!
//! Codex has two ways to ask:
//!  - `request_user_input`, a blocking `item/tool/requestUserInput` server request. It becomes PPM's question card (tool
//!    `AskUserQuestion`), the one the chat, the Assistant and Telegram already answer, and the answers go back keyed by
//!    Codex's own question ids. Codex offers this tool only in Plan mode unless the thread turns on
//!    [`DEFAULT_MODE_FLAG`], which every chat thread does, so a chat in any permission mode can ask.
//!  - `request_user_input_async`, which Codex answers `{"accepted":true}` at once and then completes an `agentMessage`
//!    item carrying `questions`. It is shown inline as a `RequestUserInput` card (see `codex_history::async_question`),
//!    live as well as from the rollout, and answered with an ordinary follow-up message.
use serde_json::{json, Map, Value};

use crate::assistant::telegram::questions as q;

/// The thread config key that lets Codex ask with `request_user_input` outside Plan mode.
pub(crate) const DEFAULT_MODE_FLAG: &str = "features.default_mode_request_user_input";

/// What Codex is told when its request holds no question PPM can show: nothing reached the user.
pub(crate) const UNREADABLE_REQUEST: &str =
    "PPM could not show this question to the user: the request held no question with text. Nothing was shown and nobody answered. Ask again with at least one question.";

fn text<'a>(q: &'a Value, key: &str) -> Option<&'a str> {
    q.get(key).and_then(Value::as_str)
}

/// The questions of an `item/tool/requestUserInput` request in the shape every card is read in. Codex's ids are kept
/// (answers go back under them); a missing id is the question's position, and a repeated one is dropped.
pub(crate) fn normalize_request(params: &Value) -> Vec<Value> {
    let Some(raw) = params.get("questions").and_then(Value::as_array) else { return vec![] };
    let mut seen = std::collections::HashSet::new();
    let mut out = vec![];
    for (i, item) in raw.iter().enumerate() {
        if !item.is_object() {
            continue;
        }
        // Some Codex builds name the question `title`.
        let Some(question) = text(item, "question").or_else(|| text(item, "title")).filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let id = text(item, "id")
            .filter(|s| !s.is_empty())
            .or_else(|| text(item, "questionId").filter(|s| !s.is_empty()))
            .map(str::to_owned)
            .unwrap_or_else(|| i.to_string());
        if !seen.insert(id.clone()) {
            continue;
        }
        let options = q::normalize_options(&item["options"]);
        let mut one = Map::new();
        one.insert("id".into(), json!(id));
        one.insert("question".into(), json!(question));
        if let Some(h) = text(item, "header").filter(|h| !h.is_empty()) {
            one.insert("header".into(), json!(h));
        }
        one.insert("multiSelect".into(), json!(false));
        one.insert("allowsFreeText".into(), json!(item["isOther"] == true || options.is_empty()));
        one.insert("options".into(), Value::Array(options));
        if item["isSecret"] == true {
            one.insert("secret".into(), json!(true));
        }
        out.push(Value::Object(one));
    }
    out
}

/// The answers a card response carries, by question id: `answersById` from a current tab, the Assistant or Telegram,
/// else an older tab's `answers`/`data` (keyed by question text or id, or a list by position).
pub(crate) fn answers_by_id(questions: &[Value], cmd: &Value) -> Map<String, Value> {
    match cmd.get("answersById").filter(|a| a.is_object() || a.is_array()) {
        Some(raw) => q::coerce_answers_by_id(questions, raw),
        None => q::legacy_answers_to_by_id(questions, cmd.get("answers").filter(|a| !a.is_null()).unwrap_or(&cmd["data"])),
    }
}

/// Codex's `ToolRequestUserInputResponse`: `{answers: {<question id>: {answers: [..]}}}`. A skip, a decline or a card
/// withdrawn unanswered is an empty map, which Codex reports to the model as no answer.
pub(crate) fn response(questions: &[Value], by_id: Option<&Map<String, Value>>) -> Value {
    let mut answers = Map::new();
    if let Some(by_id) = by_id {
        for question in questions {
            let id = q::id(question);
            if let Some(list) = by_id.get(id).and_then(Value::as_array).filter(|l| !l.is_empty()) {
                answers.insert(id.to_owned(), json!({"answers": list}));
            }
        }
    }
    json!({"answers": answers})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Value {
        json!({"threadId":"t","turnId":"u","itemId":"i","questions":[
            {"id":"db_auth","header":"Auth","question":"Which auth?","isOther":true,"isSecret":false,
             "options":[{"label":"IAM (Recommended)","description":"Short-lived tokens"},{"label":"Password"}]},
            {"id":"region","question":"Region?","options":null},
            {"title":"Old builds call it title","options":["a","b"]},
            {"id":"db_auth","question":"Repeated id is dropped","options":[]},
            {"id":"blank","question":"   "},
            "not an object"
        ]})
    }

    #[test]
    fn a_request_keeps_codex_ids_and_reads_every_shape_codex_sends() {
        let qs = normalize_request(&request());
        assert_eq!(qs.len(), 3, "{qs:?}");
        assert_eq!(qs[0], json!({"id":"db_auth","question":"Which auth?","header":"Auth","multiSelect":false,"allowsFreeText":true,
            "options":[{"label":"IAM (Recommended)","description":"Short-lived tokens"},{"label":"Password"}]}));
        // No options means only a typed answer is possible.
        assert_eq!(qs[1], json!({"id":"region","question":"Region?","multiSelect":false,"allowsFreeText":true,"options":[]}));
        // A question with no id is keyed by its position, as Codex keys it.
        assert_eq!(qs[2]["id"], "2");
        assert_eq!(qs[2]["question"], "Old builds call it title");
        assert_eq!(qs[2]["allowsFreeText"], false);
        assert_eq!(qs[2]["options"], json!([{"label":"a"},{"label":"b"}]));
        // Every question shown is one Telegram and the Assistant can read off the wire.
        assert_eq!(q::from_wire(&Value::Array(qs.clone())).map(|v| v.len()), Some(3));
    }

    #[test]
    fn a_secret_question_stays_secret_and_an_empty_request_is_unreadable() {
        let qs = normalize_request(&json!({"questions":[{"id":"pw","question":"Token?","isSecret":true}]}));
        assert_eq!(qs[0]["secret"], true);
        assert!(normalize_request(&json!({"questions":[]})).is_empty());
        assert!(normalize_request(&json!({"questions":[{"id":"x","question":""}]})).is_empty());
        assert!(normalize_request(&json!({})).is_empty());
        assert!(UNREADABLE_REQUEST.contains("Nothing was shown"));
    }

    #[test]
    fn answers_go_back_under_codex_ids_from_every_card_shape() {
        let qs = normalize_request(&request());
        // A current tab, the Assistant and Telegram answer by id.
        let by_id = answers_by_id(&qs, &json!({"approved":true,"answersById":{"db_auth":["IAM (Recommended)"],"region":["eu-west-2"],"unknown":["x"]}}));
        assert_eq!(response(&qs, Some(&by_id)), json!({"answers":{"db_auth":{"answers":["IAM (Recommended)"]},"region":{"answers":["eu-west-2"]}}}));
        // An older tab answers by question text.
        let by_text = answers_by_id(&qs, &json!({"approved":true,"data":{"Which auth?":"Password"}}));
        assert_eq!(response(&qs, Some(&by_text)), json!({"answers":{"db_auth":{"answers":["Password"]}}}));
        // A single-choice question keeps one answer; blank answers are no answer.
        let many = answers_by_id(&qs, &json!({"answersById":{"db_auth":["IAM (Recommended)","Password"],"region":["  "]}}));
        assert_eq!(response(&qs, Some(&many)), json!({"answers":{"db_auth":{"answers":["IAM (Recommended)"]}}}));
    }

    #[test]
    fn a_skip_or_a_withdrawn_card_answers_nothing() {
        let qs = normalize_request(&request());
        assert_eq!(response(&qs, None), json!({"answers":{}}));
        assert_eq!(response(&qs, Some(&Map::new())), json!({"answers":{}}));
    }
}
