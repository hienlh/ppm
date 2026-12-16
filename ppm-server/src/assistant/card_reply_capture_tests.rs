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
async fn ambiguous_manager_turn_keeps_text_as_progress_without_claiming_completion() {
    let (_temp, s) = setup();
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    store::create(&db, "c", "r2", "manager", &json!({}), "Another request", 1).unwrap();
    capture(
        &s,
        &result("Specific unrelated customer result that must not be copied across requests."),
    );
    let request = read(&s);
    assert_eq!(request["state"], "pending");
    assert!(request["result"].as_str().unwrap().contains("customer"));
}

#[tokio::test]
async fn legacy_blocked_and_failed_rounds_do_not_poison_new_reply_capture() {
    let (_temp, s) = setup();
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    for (id, state, delivery) in [
        ("legacy", "blocked", "unknown"),
        ("stopped", "blocked", "sent"),
        ("failed", "pending", "failed"),
    ] {
        store::create(&db, "c", id, "manager", &json!({"channel":"ppm"}), "Old", 0).unwrap();
        db.execute(
            "UPDATE assistant_card_replies SET state=?2,delivery=?3 WHERE id=?1",
            rusqlite::params![id, state, delivery],
        )
        .unwrap();
    }
    capture(&s, &result("Done, merged."));
    assert_eq!(read(&s)["state"], "result");
    assert_eq!(read(&s)["result"], "Done, merged.");
}

#[tokio::test]
async fn short_acknowledgements_keep_reminders_without_result_notifications() {
    for text in [
        "Ok anh, em làm ngay",
        "On it",
        "LET ME check",
        "EM ĐANG kiểm tra",
        "ĐANG LÀM",
        "ok.",
        "ok, let me check",
    ] {
        let (_temp, s) = setup();
        assert!(capture(&s, &result(text)));
        assert_eq!(read(&s)["state"], "pending");
        assert_eq!(read(&s)["result"], text);
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        assert!(!super::super::card_reply_reminders::due(&db, i64::MAX / 2).unwrap().is_empty());
        assert_eq!(
            db.query_row("SELECT count(*) FROM assistant_reply_outbox", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
#[tokio::test]
async fn short_real_answers_complete_without_reminders() {
    for text in [
        "Done, merged.",
        "Xong rồi anh, đã merge.",
        "Được anh.",
        "OK, merged and deployed.",
        "OK, merged and deployed to HIEN-PC.",
        "Ok anh, đã merge xong.",
        "Let me know if anything needs changing.",
    ] {
        let (_temp, s) = setup();
        capture(&s, &result(text));
        assert_eq!(read(&s)["state"], "result");
        assert_eq!(read(&s)["result"], text);
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        assert!(super::super::card_reply_reminders::due(&db, i64::MAX / 2).unwrap().is_empty());
    }
}

#[tokio::test]
async fn sole_new_card_is_linked_as_result_even_without_chat_text() {
    let (_temp, s) = setup();
    let mut reply = result("");
    reply.new_cards.push(super::super::card_followup_tracker::NewCard {
        id: "new-card".into(),
        title: "Revised draft".into(),
    });
    capture(&s, &reply);
    assert_eq!(read(&s)["state"], "result");
    assert_eq!(read(&s)["resultCard"], "new-card");
}

#[tokio::test]
async fn stopped_ppm_reply_stays_on_card_but_telegram_reply_has_one_notice() {
    for phone in [false, true] {
        let (_temp, s) = setup();
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        if phone {
            db.execute(
                "UPDATE assistant_card_replies SET origin_json=? WHERE id='r'",
                [json!({"channel":"telegram","chatId":"phone"}).to_string()],
            )
            .unwrap();
        }
        let mut reply = result("");
        reply.stopped = true;
        capture(&s, &reply);
        assert_eq!(read(&s)["state"], "blocked");
        assert_eq!(read(&s)["outcome"], "stopped");
        let count: i64 = db
            .query_row("SELECT count(*) FROM assistant_reply_outbox", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, i64::from(phone));
        assert!(super::super::card_reply_reminders::due(&db, i64::MAX / 2).unwrap().is_empty());
    }
}
#[tokio::test]
async fn explicit_result_is_not_overwritten_by_final_chat_acknowledgement() {
    let (_temp, s) = setup();
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    store::answer(&db, "c", "r", "Explicit checked result", "result", None, 1).unwrap();
    capture(&s, &result("Done."));
    assert_eq!(read(&s)["result"], "Explicit checked result");
}
