//! When a needs-decision card may take the user's OK, or a press on one of its choices (TS `card-ok-rule.ts`).
//!
//! An OK is an approval: it tells the manager to send exactly the draft the user saw; a choice tells it which of the
//! actions the card offered to take. So it meets the same bar as Allow on an approval card: the title, body and draft
//! fit a phone message whole, and nothing in them — the choices included — was hidden as a secret. "Fits" is measured
//! on the Telegram message as it would be sent (hidden characters revealed, the label, provenance and hint around it),
//! so a card offering OK is never one Telegram refuses as too long. The same rule holds in PPM and on Telegram.
use super::telegram::card_format::{format_manager_card, units, CardView, Detail, Op, REVIEW_FIT_MAX};
use super::telegram::redact::redact_secrets;
use serde_json::Value;

/// Kinds that may take the user's OK (`POST /cards/:id/ok`).
pub const OK_CARD_KINDS: [&str; 2] = ["needs_decision", "urgent"];

/// Whether the card's whole decision fits and shows nothing hidden. A choice's `does` (its description) says what
/// pressing it does: it is part of the decision and is never cut. On a card with choices the decision is the title, each
/// label and its `does`; the body is context, which Telegram cuts first when the card would not fit one message. On a
/// card with OK the body, the draft and what OK `does` are all part of what OK approves.
pub fn card_ok_offered(card: &Value) -> bool {
    let kind = card["kind"].as_str().unwrap_or("");
    if !OK_CARD_KINDS.contains(&kind) {
        return false;
    }
    let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
    let draft = &card["payload"]["draft"];
    let options = card["payload"]["options"].as_array().cloned().unwrap_or_default();
    let mut parts = vec![text(&card["title"])];
    if options.is_empty() {
        parts.push(text(&card["body"]));
        parts.push(text(&card["payload"]["does"]));
        parts.push(text(&card["payload"]["effectsText"]));
    }
    if draft.is_object() {
        parts.push(text(&draft["to"]));
        parts.push(text(&draft["text"]));
    }
    for o in &options {
        parts.push(text(&o["label"]));
        parts.push(text(&o["description"]));
        parts.push(text(&o["effectsText"]));
    }
    let mut hidden = 0;
    let mut shown_length = 0;
    for part in &parts {
        let (shown, n) = redact_secrets(part);
        hidden += n;
        shown_length += units(&shown);
    }
    if !options.is_empty() {
        // Cut on Telegram, never hidden: a secret in the body still keeps the buttons off the phone.
        hidden += redact_secrets(&text(&card["body"])).1;
    }
    let length: usize = parts.iter().map(|p| units(p)).sum();
    if hidden != 0 || length > REVIEW_FIT_MAX || shown_length > REVIEW_FIT_MAX {
        return false;
    }
    // The whole card as Telegram would get it, OK offered: the formatter sends the preview instead, without the OK or
    // the choices, when that would not fit one message.
    let whole = format_manager_card(CardView { card, ok_offered: true, file_link_base: None, no_manager: false }, Detail::Full);
    whole.buttons.iter().any(|b| matches!(b.op, Op::Ok | Op::Choose | Op::Toggle | Op::SendChoices))
}

/// Whether PPM and Telegram offer the OK and the choices on this card: [`card_ok_offered`], and a manager chat the press
/// can go to. A press is forwarded to the card's manager chat and refused without one ("This card has no manager
/// chat"), so a card with no `sessionId` (the handed-off work checker's card in a project with no manager chat, ppm/121)
/// offered buttons that could only fail. An Overnight card PPM asks itself (the evening card, a raise) has no manager chat
/// either, but PPM reads its pressed choice from the card (`overnight_pressable`), so its choices stay offered. The fit
/// rule stays apart because the pinned TS corpus records it alone.
pub fn card_ok_shown(card: &Value) -> bool {
    card_ok_offered(card) && (super::card_actions::replies_to_manager(card) || super::card_actions::overnight_pressable(card))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::card_format::{card_end_line_with, escape_hidden_characters, format_file_size, EndLineOptions, Formatted};
    use serde_json::{json, Map};

    /// `{"$repeat": ["ab ", 3]}` stands for `"ab ab ab "`, as the TS runner reads it.
    fn resolve(v: Value) -> Value {
        match v {
            Value::Object(o) if o.get("$repeat").is_some_and(Value::is_array) => {
                let r = o["$repeat"].as_array().unwrap();
                Value::String(r[0].as_str().unwrap().repeat(r[1].as_u64().unwrap() as usize))
            }
            Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, resolve(v))).collect()),
            Value::Array(a) => Value::Array(a.into_iter().map(resolve).collect()),
            other => other,
        }
    }

    fn shown(f: Formatted) -> Value {
        let op = |o: Op| match o {
            Op::Ok => "ok",
            Op::Choose => "choose",
            Op::Toggle => "toggle",
            Op::SendChoices => "send_choices",
            Op::Approve => "approve",
            Op::Revert => "revert",
            Op::LessonSave => "lesson_save",
            Op::LessonReject => "lesson_reject",
            Op::LessonRemove => "lesson_remove",
            Op::LessonKeep => "lesson_keep",
            Op::LessonLock => "lesson_lock",
            Op::LessonsSaveAll => "lessons_save_all",
            Op::LessonsReviewEach => "lessons_review_each",
        };
        let buttons: Vec<Value> = f
            .buttons
            .iter()
            .map(|b| {
                let mut v = json!({"text": b.text, "op": op(b.op)});
                if let Some(id) = &b.option_id {
                    v["optionId"] = json!(id);
                }
                v
            })
            .collect();
        json!({"html": f.html, "buttons": buttons})
    }

    /// The corpus in tests/contracts/card-format-traces, recorded from the pinned TypeScript formatter.
    fn replay(scenario: &str) -> Value {
        let scenario = resolve(serde_json::from_str(scenario).unwrap());
        let list = |key: &str| scenario[key].as_array().cloned().unwrap_or_default();
        let mut cards = Vec::new();
        for (i, input) in list("cards").iter().enumerate() {
            let mut candidate: Map<String, Value> = json!({"projectName": null, "provenance": null, "status": "open", "answer": null}).as_object().unwrap().clone();
            for (k, v) in input.as_object().unwrap() {
                if k != "fileLinkBase" {
                    candidate.insert(k.clone(), v.clone());
                }
            }
            let candidate = Value::Object(candidate);
            let ok_offered = card_ok_offered(&candidate);
            let base = input["fileLinkBase"].as_str();
            let view = CardView { card: &candidate, ok_offered, file_link_base: base, no_manager: false };
            cards.push(json!({"i": i, "name": input.get("name").cloned().unwrap_or(Value::Null), "okOffered": ok_offered,
                "full": shown(format_manager_card(view, Detail::Full)), "title": shown(format_manager_card(view, Detail::Title))}));
        }
        let texts: Vec<Value> = list("texts")
            .iter()
            .map(|t| {
                let text = t.as_str().unwrap();
                let (redacted, hidden) = redact_secrets(text);
                json!({"text": text, "redacted": {"text": redacted, "hidden": hidden}, "revealed": escape_hidden_characters(text)})
            })
            .collect();
        let sizes: Vec<Value> = list("sizes").iter().map(|b| json!({"bytes": b, "text": format_file_size(b.as_u64().unwrap())})).collect();
        let ends: Vec<Value> = list("ends")
            .iter()
            .map(|c| {
                let mut card = json!({"answer": null});
                card.as_object_mut().unwrap().extend(c.as_object().unwrap().clone());
                json!(card_end_line_with(&card, &EndLineOptions::default()))
            })
            .collect();
        json!({"cards": cards, "texts": texts, "sizes": sizes, "ends": ends})
    }

    /// Compares one entry at a time so a failure names the card or text that differs.
    fn same(got: &Value, want: &Value, what: &str) {
        for (i, (g, w)) in got[what].as_array().unwrap().iter().zip(want[what].as_array().unwrap()).enumerate() {
            assert_eq!(g, w, "{what} #{i} {}", w["name"]);
        }
        assert_eq!(got[what].as_array().unwrap().len(), want[what].as_array().unwrap().len(), "{what} count");
    }

    #[test]
    fn decision_cards_match_the_pinned_formatter() {
        let got = replay(include_str!("../../../tests/contracts/card-format-traces/decision-cards.json"));
        let want: Value = serde_json::from_str(include_str!("../../../tests/contracts/card-format-traces/decision-cards.golden.json")).unwrap();
        // The corpus started as the pinned TypeScript formatter's output; a deliberate change to the Telegram copy
        // (what every button does is never cut, 14/12/2026) is written back with this switch and reviewed as a diff.
        if std::env::var_os("PPM_BLESS_CARD_GOLDEN").is_some() {
            let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/contracts/card-format-traces/decision-cards.golden.json");
            // The corpus's own layout (one-space indent), so a blessed change diffs as what changed.
            let mut out = Vec::new();
            let mut ser = serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(b" "));
            serde::Serialize::serialize(&got, &mut ser).unwrap();
            out.extend_from_slice(b"\n\n");
            std::fs::write(path, out).unwrap();
            return;
        }
        for what in ["sizes", "ends", "texts", "cards"] {
            same(&got, &want, what);
        }
    }

    #[test]
    fn a_card_with_no_manager_chat_offers_no_ok() {
        let checker = |session: Value| {
            json!({"id": "c", "kind": "needs_decision", "status": "open", "sessionId": session, "projectName": "nxsys-workspace",
                "provenance": null, "answer": null, "title": "1 handed-off task needs a look", "body": "Task T-1 reports done.",
                "payload": {"detected": true, "tasks": [{"id": "t1"}]}})
        };
        // It fits and hides nothing, so the fit rule alone would offer the OK ...
        assert!(card_ok_offered(&checker(Value::Null)));
        // ... but with no manager chat every press is refused, so none is offered.
        assert!(!card_ok_shown(&checker(Value::Null)));
        assert!(card_ok_shown(&checker(json!("s1"))));
    }

    /// An Overnight card PPM asks itself has no manager chat, but its choices are read from the card: still offered.
    #[test]
    fn an_overnight_card_ppm_asks_itself_keeps_its_choices() {
        let evening = json!({"id": "c", "kind": "needs_decision", "status": "open", "sessionId": null, "projectName": "demo",
            "provenance": null, "answer": null, "title": "Overnight tonight? [Off]", "body": "1. **Bump the app**",
            "payload": {"detected": true, "overnight": {"night": "2030-01-07", "autonomy": "off"},
                "options": [{"id": "start", "label": "Start tonight"}, {"id": "skip", "label": "Not tonight"}]}});
        assert!(card_ok_shown(&evening));
    }
}
