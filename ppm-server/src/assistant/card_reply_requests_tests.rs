use super::*;
fn db() -> Connection {
    let db = super::super::card_store::memory_db();
    db.execute(
        "INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,created_at,updated_at,answer_json)
        VALUES('c','needs_decision','Review','Body','{}','answered',0,0,'{\"approved\":false}')",
        [],
    )
    .unwrap();
    create(&db, "c", "r", "manager", &json!({"channel":"ppm"}), "Please check", 0).unwrap();
    db
}
#[test]
fn result_stays_on_same_card_without_changing_approval() {
    let db = db();
    answer(&db, "c", "r", "Checked; use the revised draft.", "result", None, 5).unwrap();
    let card = super::super::card_store::read(&db, "c").unwrap().unwrap();
    assert_eq!(card["status"], "answered");
    assert_eq!(
        db.query_row("SELECT answer_json FROM assistant_cards WHERE id='c'", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "{\"approved\":false}"
    );
    assert_eq!(card["replyRequests"][0]["state"], "result");
    assert_eq!(card["replyRequests"][0]["unread"], true);
    assert!(super::super::report_cleanup::list_waiting(&db, 10, false).unwrap().is_empty());
    control(&db, "c", "r", "close", 10).unwrap();
    assert!(super::super::report_cleanup::list_waiting(&db, 10, false).unwrap().is_empty());
}
#[test]
fn repeated_result_is_one_outbox_event_and_read_is_not_close() {
    let db = db();
    assert!(answer(&db, "c", "r", "Result", "result", None, 1).unwrap());
    assert!(!answer(&db, "c", "r", "Result", "result", None, 2).unwrap());
    assert_eq!(
        db.query_row("SELECT count(*) FROM assistant_reply_outbox", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    control(&db, "c", "r", "read", 3).unwrap();
    let r = get(&db, "c", "r").unwrap().unwrap();
    assert_eq!(r["state"], "result");
    assert_eq!(r["unread"], false);
}
#[test]
fn manager_never_answers_has_two_steps_not_an_infinite_loop() {
    let db = db();
    use super::super::card_reply_reminders::{claim, due};
    assert!(due(&db, 599_999).unwrap().is_empty());
    assert!(claim(&db, "r", false, 600_000).unwrap());
    assert!(!claim(&db, "r", false, 600_001).unwrap());
    assert!(!claim(&db, "r", true, 1_799_999).unwrap());
    assert!(claim(&db, "r", true, 1_800_000).unwrap());
    assert!(!claim(&db, "r", true, 10_000_000).unwrap());
    assert!(due(&db, 100_000_000).unwrap().is_empty());
    assert_eq!(get(&db, "c", "r").unwrap().unwrap()["state"], "pending");
}
#[test]
fn late_result_does_not_reopen_closed_round_or_close_a_newer_reply() {
    let db = db();
    control(&db, "c", "r", "close", 1).unwrap();
    create(&db, "c", "r2", "manager", &json!({}), "Again", 2).unwrap();
    answer(&db, "c", "r", "Late result", "result", None, 3).unwrap();
    assert_eq!(get(&db, "c", "r").unwrap().unwrap()["state"], "closed");
    assert_eq!(get(&db, "c", "r2").unwrap().unwrap()["state"], "pending");
    assert_eq!(
        db.query_row("SELECT count(*) FROM assistant_reply_outbox", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}
#[test]
fn pending_round_survives_reopen_of_the_database() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("scratch.db");
    {
        let db = Connection::open(&file).unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute("INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,created_at,updated_at) VALUES('c','needs_decision','Review','','{}','answered',0,0)",[]).unwrap();
        create(&db, "c", "r", "m", &json!({}), "", 0).unwrap();
    }
    let db = Connection::open(&file).unwrap();
    assert_eq!(get(&db, "c", "r").unwrap().unwrap()["state"], "pending");
}

#[test]
fn retry_is_one_new_budget_and_same_result_can_finish_it() {
    let db = db();
    answer(&db, "c", "r", "Need more information", "blocked", None, 1).unwrap();
    assert!(control(&db, "c", "r", "retry", 2).unwrap());
    assert!(!control(&db, "c", "r", "retry", 3).unwrap());
    assert!(super::super::card_reply_reminders::claim(&db, "r", false, 4).unwrap());
    assert!(!super::super::card_reply_reminders::claim(&db, "r", false, 5).unwrap());
    assert!(answer(&db, "c", "r", "Need more information", "blocked", None, 6).unwrap());
    assert_eq!(get(&db, "c", "r").unwrap().unwrap()["state"], "blocked");
    assert!(super::super::card_reply_reminders::due(&db, 10_000_000).unwrap().is_empty());
}

#[test]
fn legacy_unanswered_round_migrates_once_without_reminders() {
    let db = db();
    db.execute(
        "UPDATE assistant_cards SET project_key='/project',session_id='manager',answer_json=? WHERE id='c'",
        [r#"{"followUps":[{"id":"legacy","state":"unanswered","reply":"Look again"}]}"#],
    )
    .unwrap();
    db.execute_batch(include_str!("schema.sql")).unwrap();
    db.execute_batch(include_str!("schema.sql")).unwrap();
    assert_eq!(list(&db, "c").unwrap().len(), 2);
    let r = get(&db, "c", "legacy").unwrap().unwrap();
    assert_eq!(r["state"], "closed");
    assert_eq!(r["managerReminded"], true);
    assert_eq!(r["userNotified"], true);
    control(&db, "c", "r", "close", 1).unwrap();
    assert!(super::super::report_cleanup::list_waiting(&db, 2, false).unwrap().is_empty());
    assert!(manager_context(&db, "/project").unwrap().is_empty());
}

#[test]
fn failed_delivery_has_no_automatic_reminders_or_escalations() {
    let db = db();
    delivery(&db, "r", false, 1).unwrap();
    let row = get(&db, "c", "r").unwrap().unwrap();
    assert_eq!(row["state"], "blocked");
    assert_eq!(row["managerReminded"], true);
    assert_eq!(row["userNotified"], true);
    assert!(super::super::card_reply_reminders::due(&db, 10_000_000).unwrap().is_empty());
}

#[test]
fn manager_context_matches_each_reply_id_to_escaped_words() {
    let db = db();
    db.execute("UPDATE assistant_cards SET project_key='/project' WHERE id='c'", [])
        .unwrap();
    create(&db, "c", "r2", "manager", &json!({}), "Second\nrequest", 1).unwrap();
    let context = manager_context(&db, "/project").unwrap();
    assert!(context.lines().any(|s| s.contains("reply_id=r ") && s.contains("Please check")));
    assert!(context
        .lines()
        .any(|s| s.contains("reply_id=r2 ") && s.contains("Second\\nrequest")));
}

#[test]
fn retry_cannot_reopen_result_or_invalidate_its_unsent_event() {
    let db = db();
    assert!(super::super::card_reply_reminders::claim(&db, "r", false, 600_000).unwrap());
    answer(&db, "c", "r", "Done", "result", None, 600_001).unwrap();
    assert!(!control(&db, "c", "r", "retry", 600_002).unwrap());
    assert_eq!(get(&db, "c", "r").unwrap().unwrap()["state"], "result");
    assert!(super::super::card_reply_outbox::current(&db, "r:result:1").unwrap());
}

#[test]
fn progress_preserves_queued_escalation_but_result_supersedes_it() {
    let db = db();
    assert!(super::super::card_reply_reminders::claim(&db, "r", true, 1_800_000).unwrap());
    answer(&db, "c", "r", "Still checking", "progress", None, 1_800_001).unwrap();
    assert!(super::super::card_reply_outbox::current(&db, "r:overdue:0").unwrap());
    answer(&db, "c", "r", "Checked", "result", None, 1_800_002).unwrap();
    assert!(!super::super::card_reply_outbox::current(&db, "r:overdue:0").unwrap());
}

#[test]
fn withdrawal_suspends_escalation_and_restore_rearms_it() {
    let mut db=db();
    db.execute("UPDATE assistant_cards SET status='dismissed',answer_json='{\"by\":\"manager\",\"withdrawn\":true}' WHERE id='c'",[]).unwrap();
    let now=3_000_000;
    assert!(super::super::card_reply_reminders::due(&db,now).unwrap().is_empty());
    assert!(!super::super::card_reply_reminders::claim(&db,"r",false,now).unwrap());
    assert!(!super::super::card_reply_reminders::claim(&db,"r",true,now).unwrap());
    let revision:i64=db.query_row("SELECT revision FROM assistant_card_replies WHERE id='r'",[],|r|r.get(0)).unwrap();
    enqueue(&db,"r","overdue",revision,now).unwrap();
    let event:String=db.query_row("SELECT id FROM assistant_reply_outbox WHERE kind='overdue'",[],|r|r.get(0)).unwrap();
    assert!(!super::super::card_reply_outbox::current(&db,&event).unwrap());
    assert!(super::super::card_store::restore(&mut db,"c",now).unwrap().ok);
    assert!(super::super::card_reply_reminders::due(&db,now).unwrap().is_empty());
    assert_eq!(super::super::card_reply_reminders::due(&db,now+1_800_001).unwrap().len(),1);
    assert!(super::super::card_reply_reminders::claim(&db,"r",true,now+1_800_001).unwrap());
}

#[test]
fn clearing_closed_requests_reports_only_actual_changes() {
    let mut db=db();
    let (_,changed)=super::super::card_store::dismiss_closed(&mut db,"c",1).unwrap();
    assert!(changed);
    let (moved,changed)=super::super::card_store::dismiss_closed(&mut db,"c",2).unwrap();
    assert!(moved.ok);assert!(!changed);
}
