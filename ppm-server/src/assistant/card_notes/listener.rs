//! The answers that never go through the word-forwarding path, noted for the main Assistant session's "Cards the user
//! answered" entry like an OK or a choice is (`card-answer-notes-listener.ts`):
//! - Allow or Deny pressed on a card asking to run a tool, in PPM or on Telegram (the relay's buttons, which end the card
//!   through `approval_resolved`);
//! - a card the user dismissed themselves.
//!
//! Read from the card store's own change events, so every surface is covered by one rule and each answer is noted once: a
//! card leaves `open` exactly once. Answers in the originating chat count too; automatic resolutions and author
//! withdrawals are not user decisions.
//!
//! Only what the card already said is kept: its title (the tool's name, or PPM's own one-line summary for its own tools)
//! and the chat it came from. The command, file, URL or arguments in the card's facts and text are never noted: they can
//! hold secrets.
use super::{CardAnswerNote, NoteChannel, NotedCardAnswer};
use crate::assistant::card_store::truthy;
use serde_json::Value;

/// A bounded outcome from server-owned decision fields, never arbitrary card text.
pub(crate) fn outcome(card: &Value) -> &'static str {
    let answer = &card["answer"];
    if card["status"] == "dismissed" { return "dismissed"; }
    if card["kind"] == "rules_change" {
        return match answer["outcome"].as_str().or(answer["note"].as_str()) {
            Some("approved" | "Change approved") => "approved",
            Some("reverted" | "Change reverted") => "reverted",
            _ => "answered",
        };
    }
    if let Some(approved) = answer["approved"].as_bool() {
        return match (card["kind"] == "question", approved) {
            (true, true) => "answered", (true, false) => "skipped",
            (false, true) => "allowed", (false, false) => "denied",
        };
    }
    if answer["ok"] == true { return "ok"; }
    if answer["choice"].is_object() { return "choice"; }
    "answered"
}

/// The note an Assistant card's change makes, or `None` when the change is not the user's own press.
pub(crate) fn note_from_card_change(card: &Value, change: &str) -> Option<CardAnswerNote> {
    if change != "changed" {
        return None;
    }
    let a = &card["answer"];
    if !truthy(a) || a["by"] != "user" {
        return None;
    }
    let card_id = card["id"].as_str().unwrap_or("").to_owned();
    let at = a["at"].as_i64().or_else(|| a["at"].as_f64().map(|f| f as i64))?;
    let project_name = card["projectName"].as_str().unwrap_or(if card["projectName"].is_null() { "project" } else { "" }).to_owned();
    let to_chat = truthy(&card["payload"]["chat"]);
    let status = card["status"].as_str().unwrap_or("");
    if card["kind"] == "approval" && a["approved"].is_boolean() && (status == "answered" || status == "resolved") {
        let channel = NoteChannel::of(a["channel"].as_str().unwrap_or("ppm"));
        let approved = a["approved"].as_bool().unwrap_or(false);
        return Some(CardAnswerNote::Card { card_id, at, channel, answer: NotedCardAnswer::Decision { approved }, project_name, to_chat });
    }
    if status == "dismissed" && !truthy(&a["withdrawn"]) {
        let channel = if a["channel"] == "telegram" { NoteChannel::Telegram } else { NoteChannel::Ppm };
        return Some(CardAnswerNote::Card { card_id, at, channel, answer: NotedCardAnswer::Dismissed, project_name, to_chat });
    }
    // Forwarded replies already keep their exact OK/choice/words in card_forward.
    if matches!(status, "answered" | "resolved") && !truthy(&a["withdrawn"])
        && !truthy(&a["ok"]) && !a["choice"].is_object() && a["delivery"].is_null() {
        return Some(CardAnswerNote::Card { card_id, at,
            channel: NoteChannel::of(a["channel"].as_str().unwrap_or("ppm")),
            answer: NotedCardAnswer::Outcome { outcome: outcome(card).into() }, project_name, to_chat });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_direct_decision_kind_and_channel_is_noted() {
        for channel in ["ppm", "telegram", "chat", "ws"] {
            for kind in ["rules_change", "question", "approval", "budget"] {
                for allowed in [true, false] {
                    let mut c = json!({"id":"c", "kind":kind, "status":"answered", "projectName":"p", "payload":{},
                        "answer":{"by":"user","channel":channel,"at":123,"approved":allowed}});
                    if kind == "rules_change" {
                        c["answer"] = json!({"by":"user","channel":channel,"at":123,
                            "note": if allowed {"Change approved"} else {"Change reverted"}});
                        assert_eq!(outcome(&c), if allowed {"approved"} else {"reverted"});
                    }
                    assert!(note_from_card_change(&c, "changed").is_some(), "{kind}/{channel}");
                    c["answer"]["by"] = json!("ppm");
                    assert!(note_from_card_change(&c, "changed").is_none());
                }
            }
        }
    }

    fn approval(status: &str, answer: Value) -> Value {
        json!({"id": "c1", "kind": "approval", "status": status, "projectName": "ppm", "title": "Bash", "payload": {"chat": {"title": "Fix it"}}, "answer": answer})
    }

    #[test]
    fn a_press_on_an_approval_card_is_a_decision() {
        let card = approval("answered", json!({"by": "user", "at": 7, "approved": true, "channel": "telegram"}));
        let note = note_from_card_change(&card, "changed").unwrap();
        assert_eq!(
            note,
            CardAnswerNote::Card {
                card_id: "c1".into(),
                at: 7,
                channel: NoteChannel::Telegram,
                answer: NotedCardAnswer::Decision { approved: true },
                project_name: "ppm".into(),
                to_chat: true,
            }
        );
        let denied = approval("resolved", json!({"by": "user", "at": 8, "approved": false, "channel": "ppm"}));
        assert!(matches!(
            note_from_card_change(&denied, "changed"),
            Some(CardAnswerNote::Card { answer: NotedCardAnswer::Decision { approved: false }, channel: NoteChannel::Ppm, .. })
        ));
    }

    #[test]
    fn an_answer_typed_in_the_chat_or_by_someone_else_is_no_press() {
        let typed = approval("answered", json!({"by": "user", "at": 7, "approved": true, "channel": "chat"}));
        assert!(note_from_card_change(&typed, "changed").is_some());
        let ai = approval("answered", json!({"by": "ppm", "at": 7, "approved": true, "channel": "ppm"}));
        assert!(note_from_card_change(&ai, "changed").is_none());
        let press = approval("answered", json!({"by": "user", "at": 7, "approved": true, "channel": "ppm"}));
        assert!(note_from_card_change(&press, "created").is_none());
    }

    #[test]
    fn a_dismissed_card_is_noted_unless_it_was_withdrawn() {
        let mut card = json!({"id": "c2", "kind": "done", "status": "dismissed", "projectName": null, "payload": {}, "answer": {"by": "user", "at": 9}});
        let note = note_from_card_change(&card, "changed").unwrap();
        assert!(matches!(&note, CardAnswerNote::Card { project_name, to_chat: false, channel: NoteChannel::Ppm, answer: NotedCardAnswer::Dismissed, .. } if project_name == "project"));
        card["answer"]["withdrawn"] = json!(true);
        assert!(note_from_card_change(&card, "changed").is_none());
    }
}
