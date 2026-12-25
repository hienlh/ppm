//! The series queue on an in-memory database: one card of a matter waits at a time, the next goes the moment the one
//! ahead leaves Waiting on you, the most pressing matter goes first, and urgent cards or a switched-off queue go
//! straight through.
use super::*;
use crate::assistant::card_store::memory_db;

const NOW: i64 = 1_800_000_000_000;
const TODAY: &str = "2027-01-15";
const PROJECT: &str = "/nxsys";
const MANAGER: &str = "mgr-1";

fn db() -> Connection {
    let db = memory_db();
    db.execute_batch(
        "CREATE TABLE tasks(id TEXT PRIMARY KEY, project_key TEXT, number INTEGER, urgency TEXT, importance TEXT, due_date TEXT, closed_at INTEGER, deleted_at INTEGER);
         INSERT INTO tasks VALUES('t-508','/nxsys',508,'later','nice',NULL,NULL,NULL),('t-621','/nxsys',621,'now','must',NULL,NULL,NULL),
                                 ('t-700','/nxsys',700,'week','should',NULL,NULL,NULL);",
    )
    .unwrap();
    db
}

fn report(title: &str) -> Map<String, Value> {
    json!({"kind": "needs_decision", "title": title, "body": "b", "options": [{"id": "a", "label": "A"}, {"id": "b", "label": "B"}]})
        .as_object()
        .unwrap()
        .clone()
}

/// What filing does to the database, as far as the queue reads it: an open decision card.
fn file(db: &Connection, id: &str, title: &str, task: Option<&str>, at: i64) {
    let payload = match task {
        Some(t) => json!({"aboutTask": {"taskId": t, "ref": "#0", "title": "t"}}),
        None => json!({}),
    };
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at)
         VALUES(?1,'needs_decision',?2,?3,?4,'',?5,'open',?6,?6)",
        params![id, PROJECT, MANAGER, title, payload.to_string(), at],
    )
    .unwrap();
}

fn close(db: &Connection, id: &str, status: &str) {
    db.execute("UPDATE assistant_cards SET status=?2 WHERE id=?1", params![id, status]).unwrap();
}

/// Sends a report the way filing does once its checks pass: held (`hold_in_tx`), or filed.
fn send(db: &Connection, settings: &Value, card_id: &str, title: &str, task: Option<&str>, at: i64) -> Decision {
    let decision = decide(db, settings, PROJECT, MANAGER, &report(title), task).unwrap();
    match hold_in_tx(db, settings, PROJECT, MANAGER, &report(title), task, at).unwrap() {
        None => file(db, card_id, title, task, at),
        Some(answer) => assert_eq!(serde_json::from_str::<Value>(&answer).unwrap()["queued"], true),
    }
    decision
}

/// Files a released report the way `file_queued` does: the card, and its row marked filed in the same step.
fn file_released(db: &Connection, item: &Released, card_id: &str, at: i64) {
    let title = item.args["title"].as_str().unwrap();
    let task = db
        .query_row("SELECT task_id FROM assistant_card_queue WHERE id=?1", params![item.id], |r| r.get::<_, Option<String>>(0))
        .unwrap();
    file(db, card_id, title, task.as_deref(), at);
    mark_filed(db, &item.id, card_id).unwrap();
}

fn titles(released: &[Released]) -> Vec<String> {
    released.iter().map(|r| r.args["title"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn three_cards_of_a_task_show_one_at_a_time() {
    let db = db();
    let on = json!({"card_queue": true});
    assert_eq!(send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW), Decision::File);
    assert!(matches!(send(&db, &on, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1),
        Decision::Hold { position: 1, ref behind, .. } if behind == "HAL: máy pilot đặt ở đâu?"));
    assert!(matches!(send(&db, &on, "c3", "HAL: code để repo nào?", Some("t-508"), NOW + 2), Decision::Hold { position: 2, .. }));

    // Card 1 still waits: nothing goes.
    assert!(claim_due(&db, true, NOW + 10, TODAY).unwrap().is_empty());

    // The user answers card 1: card 2 goes at once, card 3 still waits behind it.
    close(&db, "c1", "answered");
    let released = claim_due(&db, true, NOW + 20, TODAY).unwrap();
    assert_eq!(titles(&released), ["HAL: ai dựng máy pilot?"]);
    assert_eq!(released[0].session_id, MANAGER);
    file_released(&db, &released[0], "c2", NOW + 21);
    assert!(claim_due(&db, true, NOW + 30, TODAY).unwrap().is_empty(), "card 3 waits for card 2");

    close(&db, "c2", "answered");
    let third = claim_due(&db, true, NOW + 40, TODAY).unwrap();
    assert_eq!(titles(&third), ["HAL: code để repo nào?"]);
    file_released(&db, &third[0], "c3", NOW + 41);
    // A report is let through once only.
    assert!(claim_due(&db, true, NOW + 50, TODAY).unwrap().is_empty());
}

#[test]
fn a_withdrawn_replaced_or_expired_card_lets_the_next_go() {
    for status in ["dismissed", "gone", "resolved"] {
        let db = db();
        let on = json!({"card_queue": true});
        send(&db, &on, "c1", "Yoti: tạo key mới?", Some("t-621"), NOW);
        send(&db, &on, "c2", "Yoti: tách sandbox?", Some("t-621"), NOW + 1);
        close(&db, "c1", status);
        assert_eq!(titles(&claim_due(&db, true, NOW + 10, TODAY).unwrap()), ["Yoti: tách sandbox?"], "{status}");
    }
}

#[test]
fn urgent_cards_and_cards_that_replace_one_go_straight() {
    let db = db();
    let on = json!({"card_queue": true});
    send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
    let mut urgent = report("HAL đang ghi nhầm vào prod: tắt ngay?");
    urgent["kind"] = json!("urgent");
    assert_eq!(decide(&db, &on, PROJECT, MANAGER, &urgent, Some("t-508")).unwrap(), Decision::File);
    let mut replacing = report("HAL: máy pilot đặt trên DR?");
    replacing.insert("supersedes".into(), json!("c1"));
    assert_eq!(decide(&db, &on, PROJECT, MANAGER, &replacing, Some("t-508")).unwrap(), Decision::File);
}

#[test]
fn turned_off_it_files_everything_at_once() {
    let db = db();
    let off = json!({"card_queue": false});
    assert!(!enabled(&off) && !enabled(&json!({})), "off by default");
    assert!(enabled(&json!({"card_queue": true})));
    assert_eq!(send(&db, &off, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW), Decision::File);
    assert_eq!(send(&db, &off, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1), Decision::File);

    // Cards held while it was on all go when it is turned off, though the card ahead still waits.
    let db = self::db();
    let on = json!({"card_queue": true});
    send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
    send(&db, &on, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1);
    send(&db, &on, "c3", "HAL: code để repo nào?", Some("t-508"), NOW + 2);
    assert_eq!(titles(&claim_due(&db, false, NOW + 10, TODAY).unwrap()), ["HAL: ai dựng máy pilot?", "HAL: code để repo nào?"]);
}

#[test]
fn the_most_pressing_matter_goes_first_and_a_series_keeps_its_order() {
    let db = db();
    let on = json!({"card_queue": true});
    // A later/nice task's card has waited longest; a now/must and a week/should task's cards came after.
    send(&db, &on, "a1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
    send(&db, &on, "a2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1);
    send(&db, &on, "b1", "Yoti: tạo key mới?", Some("t-621"), NOW + 2);
    send(&db, &on, "b2", "Yoti: tách sandbox?", Some("t-621"), NOW + 3);
    send(&db, &on, "c1", "Pentest: retest ngày nào?", Some("t-700"), NOW + 4);
    send(&db, &on, "c2", "Pentest: ai làm báo cáo?", Some("t-700"), NOW + 5);
    send(&db, &on, "n1", "Mua thêm RAM cho Mac?", None, NOW + 6);
    for id in ["a1", "b1", "c1"] {
        close(&db, id, "answered");
    }
    // One per series, now/must first, then week/should, then later/nice despite being the oldest.
    assert_eq!(titles(&claim_due(&db, true, NOW + 10, TODAY).unwrap()), ["Yoti: tách sandbox?", "Pentest: ai làm báo cáo?", "HAL: ai dựng máy pilot?"]);
}

#[test]
fn a_card_with_no_task_ranks_as_today_and_should() {
    assert!(rank(&Value::Null) < rank(&json!({"urgency": "week", "importance": "must"})));
    assert!(rank(&Value::Null) > rank(&json!({"urgency": "today", "importance": "must"})));
    assert!(rank(&Value::Null) < rank(&json!({"urgency": "today", "importance": "nice"})));
}

#[test]
fn a_numbered_run_is_a_series_and_a_date_is_not() {
    let a = series_key(PROJECT, MANAGER, "#508 mục 1/8: máy pilot đặt ở đâu", None);
    let b = series_key(PROJECT, MANAGER, "#508 mục 2/8: tách máy đọc ticket", None);
    assert!(a.is_some());
    assert_eq!(a, b);
    assert_ne!(a, series_key(PROJECT, "mgr-2", "#508 mục 2/8: tách máy đọc ticket", None), "per manager chat");
    assert_ne!(a, series_key(PROJECT, MANAGER, "#508 mục 2/5: khác", None), "another run");
    assert_eq!(series_key(PROJECT, MANAGER, "EPS tháng 8: hạn HMRC 19/12, nháp nhắc", None), None);
    assert_eq!(series_key(PROJECT, MANAGER, "Mua thêm RAM cho Mac?", None), None);

    let db = db();
    let on = json!({"card_queue": true});
    assert_eq!(send(&db, &on, "s1", "HAL (1/3): người duyệt plan T2/T3 bằng cách nào?", None, NOW), Decision::File);
    assert!(matches!(send(&db, &on, "s2", "HAL (2/3): kết quả cuối mỗi ticket dùng mấy loại?", None, NOW + 1), Decision::Hold { .. }));
    assert_eq!(send(&db, &on, "x1", "Mua thêm RAM cho Mac?", None, NOW + 2), Decision::File, "a card on its own is never held");
}

#[test]
fn a_card_held_six_hours_goes_to_the_user_and_its_manager_is_told() {
    let db = db();
    let on = json!({"card_queue": true});
    send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
    send(&db, &on, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1);
    send(&db, &on, "c3", "HAL: code để repo nào?", Some("t-508"), NOW + 2);
    assert!(claim_due(&db, true, NOW + HOLD_MAX_MS - 10, TODAY).unwrap().is_empty(), "not yet");
    // Six hours on, card 1 still unanswered: the oldest held card goes, the next keeps its turn behind it.
    let released = claim_due(&db, true, NOW + 1 + HOLD_MAX_MS, TODAY).unwrap();
    assert_eq!(titles(&released), ["HAL: ai dựng máy pilot?"]);
    assert!(released[0].overdue);
    let notice = overdue_notice(&released[0].session_id, &released[0].id, released[0].args["title"].as_str().unwrap());
    assert_eq!(notice.session_id, MANAGER);
    assert!(notice.text.contains("\"HAL: ai dựng máy pilot?\"") && notice.text.contains("waited 6 hours"), "{}", notice.text);
    // A card let through because the one ahead left is not overdue.
    let db = self::db();
    send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
    send(&db, &on, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1);
    close(&db, "c1", "answered");
    let released = claim_due(&db, true, NOW + 1 + HOLD_MAX_MS, TODAY).unwrap();
    assert_eq!(released.len(), 1);
    assert!(!released[0].overdue);
}

#[test]
fn a_snoozed_card_or_one_asked_about_holds_nothing() {
    for put_aside in ["UPDATE assistant_cards SET snoozed_until=?2 WHERE id=?1", "UPDATE assistant_cards SET payload_json=json_set(payload_json,'$.askOnCard',json('true')) WHERE id=?1 AND ?2 IS NOT NULL"] {
        let db = db();
        let on = json!({"card_queue": true});
        send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
        db.execute(put_aside, params!["c1", NOW + 86_400_000]).unwrap();
        // A new card of the matter is not held behind a card the user put aside...
        assert_eq!(send(&db, &on, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1), Decision::File, "{put_aside}");
        // ...and one already held goes as soon as the card ahead is put aside.
        let db = self::db();
        send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
        send(&db, &on, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1);
        db.execute(put_aside, params!["c1", NOW + 86_400_000]).unwrap();
        assert_eq!(titles(&claim_due(&db, true, NOW + 10, TODAY).unwrap()), ["HAL: ai dựng máy pilot?"], "{put_aside}");
    }
}

#[test]
fn the_open_card_says_how_many_wait_behind_it() {
    let db = db();
    let on = json!({"card_queue": true});
    send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
    send(&db, &on, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1);
    send(&db, &on, "c3", "HAL: code để repo nào?", Some("t-508"), NOW + 2);
    send(&db, &on, "x1", "Mua thêm RAM cho Mac?", None, NOW + 3);
    let mut cards: Vec<Value> = ["c1", "x1"].iter().map(|id| crate::assistant::card_store::read(&db, id).unwrap().unwrap()).collect();
    attach_held_counts(&db, &mut cards).unwrap();
    assert_eq!(cards[0]["heldBehind"], 2);
    assert!(cards[1].get("heldBehind").is_none(), "a card on its own holds nothing");
}

#[test]
fn a_held_card_is_kept_without_the_users_words_filing_added() {
    let db = db();
    let mut args = report("HAL: ai dựng máy pilot?");
    args.insert(crate::assistant::card_user_said::PAYLOAD_KEY.into(), json!([{"at": 1, "text": "OK"}]));
    let id = enqueue(&db, "task\n/nxsys\nt-508", PROJECT, MANAGER, Some("t-508"), &args, NOW).unwrap();
    let kept: String = db.query_row("SELECT args_json FROM assistant_card_queue WHERE id=?1", params![id], |r| r.get(0)).unwrap();
    let kept: Value = serde_json::from_str(&kept).unwrap();
    assert!(kept.get(crate::assistant::card_user_said::PAYLOAD_KEY).is_none(), "{kept}");
    assert_eq!(kept["title"], "HAL: ai dựng máy pilot?");
}

#[test]
fn a_refusal_when_its_turn_comes_reaches_the_manager() {
    let notice = refused_notice(MANAGER, "q-1", "HAL: ai dựng máy pilot?", "refused: No task demo/76 in this project.");
    assert_eq!(notice.session_id, MANAGER);
    assert!(notice.text.starts_with("PPM: your held decision card \"HAL: ai dựng máy pilot?\" (q-1) could not be filed when its turn came"), "{}", notice.text);
    assert!(notice.text.contains("No task demo/76 in this project."), "{}", notice.text);
}

#[test]
fn a_card_joining_a_series_skips_the_duplicate_question_unless_it_repeats_one() {
    let db = db();
    let on = json!({"card_queue": true});
    send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu trên DR?", Some("t-508"), NOW);
    // Another question about the same task goes straight into line.
    assert!(skips_duplicate_guard(&db, &on, PROJECT, MANAGER, &report("Ai dựng máy pilot cho HAL?"), Some("t-508")).unwrap());
    // The guard leaves out only that card: it still compares the report with every other open card.
    assert_eq!(series_card_to_skip(&db, &on, PROJECT, MANAGER, &report("Ai dựng máy pilot cho HAL?"), Some("t-508")).unwrap().as_deref(), Some("c1"));
    assert_eq!(series_card_to_skip(&db, &on, PROJECT, MANAGER, &report("HAL: máy pilot đặt ở đâu trên DR"), Some("t-508")).unwrap(), None);
    // Nearly the same title as the waiting card: the same question again, the guard asks.
    assert!(!skips_duplicate_guard(&db, &on, PROJECT, MANAGER, &report("HAL: máy pilot đặt ở đâu trên DR"), Some("t-508")).unwrap());
    // Nearly the same as a held one, too.
    send(&db, &on, "c2", "Code pipeline của HAL để repo nào?", Some("t-508"), NOW + 1);
    assert!(!skips_duplicate_guard(&db, &on, PROJECT, MANAGER, &report("Code pipeline của HAL để ở repo nào?"), Some("t-508")).unwrap());
    // A card on its own, or with the queue off, takes the guard as before.
    assert!(!skips_duplicate_guard(&db, &on, PROJECT, MANAGER, &report("Mua thêm RAM cho Mac?"), None).unwrap());
    assert!(!skips_duplicate_guard(&db, &json!({"card_queue": false}), PROJECT, MANAGER, &report("Ai dựng máy pilot cho HAL?"), Some("t-508")).unwrap());
}

#[test]
fn the_manager_hears_where_its_card_waits_and_to_act_on_answers_at_once() {
    let answer: Value = serde_json::from_str(&held_answer("q-1", 2, "HAL: máy pilot đặt ở đâu?")).unwrap();
    assert_eq!(answer["queued"], true);
    assert_eq!(answer["position"], 2);
    let note = answer["note"].as_str().unwrap();
    assert!(note.contains("number 2 in line behind \"HAL: máy pilot đặt ở đâu?\""), "{note}");
    assert!(note.contains("act on it at once"), "{note}");
    assert!(serde_json::from_str::<Value>(&held_answer("q-1", 1, "x")).unwrap()["note"].as_str().unwrap().contains("next in line"));
}

#[test]
fn a_card_in_flight_holds_its_series_and_comes_back_after_a_restart() {
    let db = db();
    let on = json!({"card_queue": true});
    send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
    send(&db, &on, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1);
    close(&db, "c1", "answered");
    let released = claim_due(&db, true, NOW + 10, TODAY).unwrap();
    assert_eq!(released.len(), 1);
    // Let through, not filed yet: a card the manager sends now is held behind it, and nothing else goes.
    assert!(matches!(send(&db, &on, "c9", "HAL: code để repo nào?", Some("t-508"), NOW + 11), Decision::Hold { position: 1, .. }));
    assert!(claim_due(&db, true, NOW + 12, TODAY).unwrap().is_empty());
    // PPM stopped before filing it: after the restart it waits again and goes once more.
    assert_eq!(recover(&db).unwrap(), 1);
    assert_eq!(titles(&claim_due(&db, true, NOW + 20, TODAY).unwrap()), ["HAL: ai dựng máy pilot?"]);
    // A row marked filed is never put back.
    let again = db.query_row("SELECT id FROM assistant_card_queue WHERE title='HAL: ai dựng máy pilot?'", [], |r| r.get::<_, String>(0)).unwrap();
    mark_filed(&db, &again, "c2").unwrap();
    assert_eq!(recover(&db).unwrap(), 0);
}

#[test]
fn a_held_card_whose_task_closed_is_dropped() {
    let db = db();
    let on = json!({"card_queue": true});
    send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
    send(&db, &on, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1);
    db.execute("UPDATE tasks SET closed_at=1 WHERE id='t-508'", []).unwrap();
    close(&db, "c1", "answered");
    let told = drop_closed(&db, NOW + 5).unwrap();
    assert_eq!(told.len(), 1);
    assert!(told[0].text.contains("because its task was closed"), "{}", told[0].text);
    assert!(drop_closed(&db, NOW + 6).unwrap().is_empty(), "told once");
    assert!(claim_due(&db, true, NOW + 10, TODAY).unwrap().is_empty());
    let outcome: String = db.query_row("SELECT outcome FROM assistant_card_queue", [], |r| r.get(0)).unwrap();
    assert_eq!(outcome, "dropped: task closed");
}

#[test]
fn the_manager_drops_a_held_card_with_report_withdraw() {
    let db = db();
    let on = json!({"card_queue": true});
    send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
    send(&db, &on, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1);
    let held: String = db.query_row("SELECT id FROM assistant_card_queue", [], |r| r.get(0)).unwrap();
    assert!(held.starts_with(ID_PREFIX));

    // Another manager chat cannot drop it.
    let other = json!({"cards": [held.clone()]}).as_object().unwrap().clone();
    let (left, note, none_dropped) = withdraw_held(&db, "mgr-2", &other, NOW + 5).unwrap();
    assert!(left.is_none() && none_dropped);
    assert!(note.unwrap().starts_with("0 of the 1 held card(s)"));

    // Its own manager drops it; a card id in the same call is left to the ordinary withdrawal.
    let mixed = json!({"cards": format!("{held}; aaaaaaaa-1111, both moot"), "reason": "moot"}).as_object().unwrap().clone();
    let (left, note, none_dropped) = withdraw_held(&db, MANAGER, &mixed, NOW + 6).unwrap();
    assert!(!none_dropped);
    assert_eq!(left.unwrap()["cards"], json!(["aaaaaaaa-1111"]), "the prose around the ids is dropped");
    assert!(note.unwrap().starts_with("1 of the 1 held card(s) named were dropped"));
    close(&db, "c1", "answered");
    assert!(claim_due(&db, true, NOW + 10, TODAY).unwrap().is_empty(), "the dropped card never shows");

    // A call with no held card passes through untouched.
    let plain = json!({"cards": "c1"}).as_object().unwrap().clone();
    assert_eq!(withdraw_held(&db, MANAGER, &plain, NOW).unwrap(), (Some(plain.clone()), None, false));
    let listed_as_text = json!({"cards": format!("[\"{held}\"]")}).as_object().unwrap().clone();
    let (left, note, _) = withdraw_held(&db, MANAGER, &listed_as_text, NOW).unwrap();
    assert!(left.is_none());
    assert!(note.unwrap().starts_with("0 of the 1"), "already dropped above");
}

#[test]
fn a_row_an_existing_card_answered_for_is_settled_so_its_series_moves_on() {
    let db = db();
    let on = json!({"card_queue": true});
    send(&db, &on, "c1", "HAL: máy pilot đặt ở đâu?", Some("t-508"), NOW);
    send(&db, &on, "c2", "HAL: ai dựng máy pilot?", Some("t-508"), NOW + 1);
    send(&db, &on, "c3", "HAL: code để repo nào?", Some("t-508"), NOW + 2);
    close(&db, "c1", "answered");
    let released = claim_due(&db, true, NOW + 10, TODAY).unwrap();
    // Filing answered with a chat's approval card instead of a new one: the row was not marked.
    settle_unmarked(&db, &released[0].id, Some("mirror-card")).unwrap();
    assert_eq!(titles(&claim_due(&db, true, NOW + 20, TODAY).unwrap()), ["HAL: code để repo nào?"]);
    // A row filing already marked keeps its outcome.
    mark_filed(&db, &released[0].id, "c2").unwrap();
    settle_unmarked(&db, &released[0].id, Some("other")).unwrap();
    let card: String = db.query_row("SELECT released_card FROM assistant_card_queue WHERE id=?1", params![released[0].id], |r| r.get(0)).unwrap();
    assert_eq!(card, "c2");
}

#[test]
fn the_card_id_is_read_from_a_report_answer() {
    let filed = crate::mcp_http::text_result(&json!({"cardId": "abc", "kind": "needs_decision"}).to_string(), false);
    assert_eq!(text_card_id(&filed).as_deref(), Some("abc"));
    assert_eq!(text_card_id(&crate::mcp_http::text_result("Not filed: …", true)), None);
}
