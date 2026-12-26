//! A question typed on a decision card keeps the card waiting, and its answer comes back under it.
//!
//! A typed reply used to take its card out of "Waiting on you", and the manager answered in a new card
//! (`card_owed_answer`). When the reply was a question, that made a chain: in the two weeks to 24/12/2026, 795 cards (26%)
//! were answers to a question on another card, and 31 in 100 of those were asked about again (ppm/478). Now a reply that
//! is a question, on a needs_decision or urgent card still waiting, leaves the card open: the question and the manager's
//! answer sit under it in its reply requests (`card_reply_requests`, shown by the web's follow-up thread and sent to
//! Telegram under the card by the reply outbox, as `card_followup` does), PPM files no answer card for it, and the buttons
//! stay. The card's own answer and rounds stay empty while it waits, so nothing reads it as answered. The manager can
//! rewrite the card's head with what became clear (`report_update`, or a report that `supersedes` it). Any other reply, a
//! card the user already answered or one that was withdrawn, keeps the old way.
//!
//! The card carries `payload.askOnCard` from the first such question on: that is what tells `card_owed_answer` the
//! answer belongs on it.
use rusqlite::{params, Connection};
use serde_json::Value;

/// The payload key a card asked about while open carries.
pub(crate) const ASK_FLAG: &str = "askOnCard";
/// Kinds a question keeps waiting: the manager's decision cards.
const KINDS: [&str; 2] = ["needs_decision", "urgent"];

/// Question words at the start of a reply (English, Vietnamese). Not "do", "will", "can", "could", "should" or
/// "would": "Can you go with A" is an answer.
const STARTS: [&str; 19] = [
    "why ", "what ", "how ", "when ", "where ", "which ", "who ", "is it ", "is that ", "does ", "did ", "sao ", "tại sao", "vì sao",
    "có phải", "bao giờ", "khi nào", "ở đâu", "cái gì",
];
/// Question phrases anywhere in a reply (Vietnamese).
const ANYWHERE: [&str; 8] = ["là gì", "thế nào", "như nào", "ra sao", "bao nhiêu", "nghĩa là sao", "để làm gì", "khác gì"];
/// The particles a Vietnamese question ends on ("xong chưa", "được không", "vậy à").
const ENDS: [&str; 7] = ["không", "ko", "chưa", "à", "hả", "nhỉ", "sao"];

/// Whether a reply reads as a question: a question mark, a question word at its start or a question phrase in it, or a
/// Vietnamese question particle at its end. "OK", "làm đi", "chọn A" are not.
pub fn is_question(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    if t.contains(['?', '？']) {
        return true;
    }
    let lower = t.to_lowercase();
    if STARTS.iter().any(|s| lower.starts_with(s)) || ANYWHERE.iter().any(|p| lower.contains(p)) {
        return true;
    }
    let last = lower.split_whitespace().last().unwrap_or("").trim_matches(|c: char| !c.is_alphanumeric());
    ENDS.contains(&last)
}

/// Whether `text` typed on `card` keeps the card waiting: a question on a manager's decision card still open, not one the
/// user must answer in PPM itself.
pub fn keeps_card_open(card: &Value, text: &str) -> bool {
    card["status"] == "open"
        && KINDS.contains(&card["kind"].as_str().unwrap_or(""))
        && card["payload"]["answerInPpm"] != "review_in_ppm"
        && is_question(text)
}

/// Whether a card was asked about while it waited and still waits: its answer goes under the question, not into a new card.
pub fn asked_and_waiting(card: &Value) -> bool {
    card["status"] == "open" && card["payload"][ASK_FLAG] == true
}

/// Marks the card as asked about while it waits; false when it no longer waits.
pub fn mark_asked(db: &Connection, id: &str, now: i64) -> rusqlite::Result<bool> {
    let changed = db.execute(
        "UPDATE assistant_cards SET payload_json=json_set(COALESCE(payload_json,'{}'),'$.askOnCard',json('true')),updated_at=?2 WHERE id=?1 AND status='open'",
        params![id, now],
    )?;
    Ok(changed > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn questions_are_told_from_answers() {
        for q in [
            "Why not Fly?",
            "Cách A là gì",
            "sao lại chọn Render",
            "Deploy xong chưa",
            "làm vậy được không",
            "được ko",
            "chi phí bao nhiêu",
            "How long does it take",
            "khác gì bản trước",
            "OK, nhưng nếu lỗi thì sao?",
        ] {
            assert!(is_question(q), "{q}");
        }
        for a in ["OK", "ok làm đi", "Chọn A", "duyệt", "Go ahead.", "Do it now", "Can you go with A", "Không cần, giữ nguyên", "làm luôn nhé", "", "  "] {
            assert!(!is_question(a), "{a}");
        }
    }

    #[test]
    fn only_a_question_on_a_waiting_decision_card_keeps_it_open() {
        let card = |status: &str, kind: &str| json!({"status": status, "kind": kind, "payload": {}});
        assert!(keeps_card_open(&card("open", "needs_decision"), "Cách A là gì?"));
        assert!(keeps_card_open(&card("open", "urgent"), "Why?"));
        assert!(!keeps_card_open(&card("open", "needs_decision"), "OK"), "an answer closes it as before");
        assert!(!keeps_card_open(&card("answered", "needs_decision"), "Why?"));
        assert!(!keeps_card_open(&card("dismissed", "needs_decision"), "Why?"), "a withdrawn card");
        assert!(!keeps_card_open(&card("open", "done"), "Why?"), "a report waits on nothing");
        assert!(!keeps_card_open(&card("open", "approval"), "Why?"), "a chat's own approval card");
        assert!(!keeps_card_open(&json!({"status":"open","kind":"needs_decision","payload":{"answerInPpm":"review_in_ppm"}}), "Why?"));
    }

    #[test]
    fn a_card_is_marked_asked_only_while_it_waits() {
        let db = super::super::card_store::memory_db();
        db.execute_batch(
            "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,status,payload_json,created_at,updated_at)
               VALUES('open-1','needs_decision','/p','mgr','Pick?','open','{\"rev\":2}',1,1);
             INSERT INTO assistant_cards(id,kind,project_key,session_id,title,status,payload_json,created_at,updated_at)
               VALUES('done-1','needs_decision','/p','mgr','Pick?','answered','{}',1,1);",
        )
        .unwrap();
        assert!(mark_asked(&db, "open-1", 5).unwrap());
        assert!(!mark_asked(&db, "done-1", 5).unwrap());
        let card = super::super::card_store::read(&db, "open-1").unwrap().unwrap();
        assert!(asked_and_waiting(&card));
        assert_eq!(card["payload"]["rev"], 2, "the card's version is not touched: its buttons still work");
    }
}
