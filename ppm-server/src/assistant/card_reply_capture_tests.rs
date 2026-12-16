use super::super::card_followup_tracker::Origin;
use super::*;
fn setup() -> (tempfile::TempDir, Server) {
    let temp = tempfile::tempdir().unwrap();
    let s = crate::test_server(temp.path());
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    db.execute("INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,created_at,updated_at) VALUES('c','needs_decision','Draft','','{}','answered',0,0)",[]).unwrap();
    store::create(&db, "c", "r", "manager", &json!({"channel":"ppm"}), "Check", 0).unwrap();
    (temp, s)
}
fn result(text: &str) -> FollowupResult {
    FollowupResult {
        card_id: "c".into(),
        client_message_id: Some("r".into()),
        origin: Origin::Ppm,
        session_id: "manager".into(),
        text: text.into(),
        stopped: false,
        error: None,
        overflow: false,
        new_cards: Vec::new(),
        replied_at: 0,
        reply: None,
    }
}
fn read(s: &Server) -> Value {
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    store::get(&db, "c", "r").unwrap().unwrap()
}
#[tokio::test]
async fn clear_answer_attaches_but_acknowledgement_remains_pending() {
    let (_temp, s) = setup();
    assert!(capture(&s, &result("I'll check the revised draft and report back shortly.")));
    assert_eq!(read(&s)["state"], "pending");
    assert!(capture(
        &s,
        &result("The revised draft is ready. I corrected the dates and verified all three totals.")
    ));
    assert_eq!(read(&s)["state"], "result");
}
#[tokio::test]
async fn ambiguous_manager_turn_does_not_attach_other_requests_answer() {
    let (_temp, s) = setup();
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    store::create(&db, "c", "r2", "manager", &json!({}), "Another request", 1).unwrap();
    capture(
        &s,
        &result("Specific unrelated customer result that must not be copied across requests."),
    );
    let request = read(&s);
    assert_eq!(request["state"], "pending");
    assert!(!request["result"].as_str().unwrap().contains("customer"));
}
#[tokio::test]
async fn explicit_result_is_not_overwritten_by_final_chat_acknowledgement() {
    let (_temp, s) = setup();
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    store::answer(&db, "c", "r", "Explicit checked result", "result", None, 1).unwrap();
    capture(&s, &result("Done."));
    assert_eq!(read(&s)["result"], "Explicit checked result");
}
