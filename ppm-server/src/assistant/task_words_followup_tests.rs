//! What a chat is counted as waiting on when an approval card is shown in it.
use super::*;
use serde_json::json;

const DEFERRED_ID: &str = "deferred-0123abcd-4567-89ef-0123-456789abcdef";

#[test]
fn a_deferred_script_schedule_card_holds_nothing() {
    assert!(crate::collab::deferred::is_deferred_id(DEFERRED_ID), "the fixture must be a real deferred id");
    assert_eq!(shown_card_waits_on(DEFERRED_ID, &json!({})), None);
    assert_eq!(shown_card_waits_on(DEFERRED_ID, &json!({ "isQuestion": true })), None);
}

#[test]
fn an_ordinary_card_still_counts_as_waiting() {
    assert_eq!(shown_card_waits_on("req-1", &json!({})), Some(TaskWaitingFor::Approval));
    assert_eq!(shown_card_waits_on("req-1", &json!({ "isQuestion": false })), Some(TaskWaitingFor::Approval));
    assert_eq!(shown_card_waits_on("req-2", &json!({ "isQuestion": true })), Some(TaskWaitingFor::Question));
}

#[test]
fn an_id_that_only_starts_like_a_deferred_one_is_ordinary() {
    // Only `deferred-` and a whole lower-case UUID name a deferred card; anything else is an ordinary request.
    for id in ["deferred-", "deferred-123", "deferred-0123ABCD-4567-89EF-0123-456789ABCDEF", "xdeferred-0123abcd-4567-89ef-0123-456789abcdef"] {
        assert_eq!(shown_card_waits_on(id, &json!({})), Some(TaskWaitingFor::Approval), "{id}");
    }
}
