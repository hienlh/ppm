use super::*;
use crate::assistant::telegram::card_replies::{Actions, CardPress, CardReplies};
use crate::assistant::{
    card_reply_requests as requests,
    telegram::card_format::{format_manager_card, CardView, Detail, Op},
};

struct Phone(Rig);
impl Actions for Phone {
    fn find(&self, _: &str, _: i64) -> BoxFut<Option<Value>> {
        self.0.get("c")
    }
    fn get(&self, id: &str) -> BoxFut<Option<Value>> {
        self.0.get(id)
    }
    fn ok(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
        let (r, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move { ok_card(&id, &body, actor, &r, &r, &r).await })
    }
    fn choose(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
        let (r, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move { choose_card_option(&id, &body, actor, &r, &r, &r).await })
    }
    fn reply(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<Sent, Fail>> {
        let (r, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move { reply_to_card(&id, &body, actor, &r, &r, &r).await })
    }
    fn dismiss(&self, id: &str, body: Value, actor: Actor) -> BoxFut<Result<(), Fail>> {
        let (r, id) = (self.0.clone(), id.to_owned());
        Box::pin(async move { dismiss_card_as(&id, &body, actor, &r, &r).await.map(|_| ()) })
    }
}
async fn phone_press(rig: &Rig, op: &str) -> String {
    CardReplies::new(Box::new(Phone(rig.clone())))
        .press(
            "42",
            &CardPress {
                card_id: "c".into(),
                op: op.into(),
                option_id: Some("a".into()),
                ..CardPress::default()
            },
            &|| {},
            &|_, _| String::new(),
            &|_| String::new(),
            &|_| {},
        )
        .await
}

fn decision() -> Rig {
    let db = memory_db();
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,status,payload_json,created_at,updated_at)
        VALUES('c','needs_decision','/p','mgr-1','Choose','open',?1,100,100)",
        [json!({"options":[{"id":"a","label":"First"},{"id":"b","label":"Second"}]}).to_string()],
    )
    .unwrap();
    Rig {
        db: Arc::new(Mutex::new(db)),
        now: Arc::new(AtomicI64::new(1000)),
        zone: None,
        chats: Arc::new(Mutex::new(ChatsState {
            available: true,
            outcomes: VecDeque::new(),
            calls: vec![],
        })),
        forwards: Arc::new(Mutex::new(ForwardState::default())),
    }
}
async fn reply(rig: &Rig, channel: &str) {
    let actor = actor_of(&json!({"channel":channel,"telegramChatId":"42"}));
    let sent = reply_to_card(
        "c",
        &json!({"text":"Why this option?"}),
        actor,
        rig,
        rig,
        rig,
    )
    .await
    .unwrap();
    assert_eq!(sent.card["status"], "open");
    assert!(sent.card["answer"]["approved"].is_null());
    // The production Forward registers this before delivery; Rig only records delivery calls.
    requests::create(
        &rig.db.lock().unwrap(),
        "c",
        "r",
        "mgr-1",
        &json!({"channel":channel}),
        "Why this option?",
        1000,
    )
    .unwrap();
}
fn assert_closed(rig: &Rig) {
    let db = rig.db.lock().unwrap();
    assert_eq!(
        requests::get(&db, "c", "r").unwrap().unwrap()["state"],
        "closed"
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM assistant_reply_outbox WHERE dispatched=0",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[tokio::test]
async fn decision_reply_then_result_or_pending_then_choice_on_both_surfaces() {
    for channel in ["ppm", "telegram"] {
        for result in [false, true] {
            let rig = decision();
            reply(&rig, channel).await;
            if result {
                requests::answer(
                    &rig.db.lock().unwrap(),
                    "c",
                    "r",
                    "Pick First",
                    "result",
                    None,
                    1001,
                )
                .unwrap();
            }
            let card = rig.get("c").await.unwrap();
            let phone = format_manager_card(
                CardView {
                    card: &card,
                    ok_offered: true,
                    file_link_base: None,
                },
                Detail::Full,
            );
            assert_eq!(
                phone
                    .buttons
                    .iter()
                    .filter(|b| matches!(b.op, Op::Choose))
                    .count(),
                2
            );
            if channel == "telegram" {
                assert!(phone_press(&rig, "choose").await.contains("First"));
            } else {
                choose_card_option(
                    "c",
                    &json!({"optionId":"a"}),
                    Actor::default(),
                    &rig,
                    &rig,
                    &rig,
                )
                .await
                .unwrap();
            }
            assert_eq!(rig.get("c").await.unwrap()["answer"]["choice"]["id"], "a");
            assert_closed(&rig);
            assert_eq!(
                rig.forwards.lock().unwrap().calls.last().unwrap()["text"],
                "I choose: First"
            );
            assert!(choose_card_option(
                "c",
                &json!({"optionId":"b"}),
                Actor::default(),
                &rig,
                &rig,
                &rig
            )
            .await
            .is_err());
            assert_eq!(rig.get("c").await.unwrap()["status"], "answered");
            assert!(!phone_press(&rig, "choose").await.contains("Sent to"));
            requests::answer(
                &rig.db.lock().unwrap(),
                "c",
                "r",
                "Late result",
                "result",
                None,
                1002,
            )
            .unwrap();
            assert_closed(&rig);
        }
    }
}
#[tokio::test]
async fn decision_reply_close_or_dismiss_ends_request_and_options() {
    for close in [false, true] {
        for channel in ["ppm", "telegram"] {
            for outcome in ["pending", "progress", "result"] {
                let rig = decision();
                reply(&rig, channel).await;
                if outcome != "pending" {
                    requests::answer(
                        &rig.db.lock().unwrap(),
                        "c",
                        "r",
                        "Looking into this",
                        outcome,
                        None,
                        1001,
                    )
                    .unwrap();
                }
                if close {
                    requests::control(&rig.db.lock().unwrap(), "c", "r", "close", 1001).unwrap();
                } else if channel == "telegram" {
                    assert_eq!(phone_press(&rig, "dismiss").await, "Dismissed.");
                } else {
                    dismiss_card("c", &rig, &rig).await.unwrap();
                }
                assert_eq!(rig.get("c").await.unwrap()["status"], "dismissed");
                assert_closed(&rig);
                assert!(choose_card_option(
                    "c",
                    &json!({"optionId":"a"}),
                    Actor::default(),
                    &rig,
                    &rig,
                    &rig
                )
                .await
                .is_err());
                assert_eq!(rig.forwards.lock().unwrap().calls.len(), 1);
                assert!(dismiss_card("c", &rig, &rig).await.is_ok());
            }
        }
    }
}
#[tokio::test]
async fn decision_reply_failed_choice_keeps_request_and_ok_remains_available() {
    let rig = decision();
    reply(&rig, "ppm").await;
    rig.forwards
        .lock()
        .unwrap()
        .results
        .push_back(json!({"ok":false,"error":"offline"}));
    assert!(choose_card_option(
        "c",
        &json!({"optionId":"a"}),
        Actor::default(),
        &rig,
        &rig,
        &rig
    )
    .await
    .is_err());
    assert_eq!(rig.get("c").await.unwrap()["status"], "open");
    assert_eq!(
        requests::get(&rig.db.lock().unwrap(), "c", "r")
            .unwrap()
            .unwrap()["state"],
        "pending"
    );
    rig.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE assistant_cards SET payload_json='{}' WHERE id='c'",
            [],
        )
        .unwrap();
    assert!(ok_card("c", &json!({}), Actor::default(), &rig, &rig, &rig)
        .await
        .is_ok());
    assert_closed(&rig);
    assert!(ok_card("c", &json!({}), Actor::default(), &rig, &rig, &rig)
        .await
        .is_err());
}

#[tokio::test]
async fn queued_choice_closes_reply_only_after_delivery() {
    let rig = decision();
    reply(&rig, "ppm").await;
    rig.forwards.lock().unwrap().results.push_back(json!({"ok":true,"to":"manager","projectName":"p","sessionId":"mgr-1","delivered":"queued","clientMessageId":"queued-choice"}));
    choose_card_option(
        "c",
        &json!({"optionId":"a"}),
        Actor::default(),
        &rig,
        &rig,
        &rig,
    )
    .await
    .unwrap();
    assert_eq!(rig.get("c").await.unwrap()["answer"]["delivery"], "pending");
    assert_eq!(
        requests::get(&rig.db.lock().unwrap(), "c", "r")
            .unwrap()
            .unwrap()["state"],
        "pending"
    );
    rig.amend_answer("c", json!({"delivery":"delivered"})).await;
    assert_closed(&rig);
}

#[tokio::test]
async fn withdrawal_bulk_dismiss_and_restore_preserve_open_reply() {
    for answer in [
        json!({"by":"manager","channel":"ppm","withdrawn":{"reason":"replace"}}),
        json!({"by":"user","channel":"ppm","bulk":{"batch":"b","olderThanDays":1}}),
    ] {
        let rig = decision();
        reply(&rig, "ppm").await;
        let mut db = rig.db.lock().unwrap();
        assert!(
            crate::assistant::card_store::cas(
                &mut db,
                "c",
                "open",
                "dismissed",
                Some(&answer),
                1001
            )
            .unwrap()
            .ok
        );
        assert_eq!(
            requests::get(&db, "c", "r").unwrap().unwrap()["state"],
            "pending"
        );
        assert!(
            crate::assistant::card_store::restore(&mut db, "c", 1002)
                .unwrap()
                .ok
        );
        assert_eq!(
            requests::get(&db, "c", "r").unwrap().unwrap()["state"],
            "pending"
        );
    }
}

#[tokio::test]
async fn withdrawn_reply_matrix_leaves_waiting_and_dismiss_clears_history_requests() {
    for outcome in ["pending", "progress", "result", "blocked", "closed"] {
        let rig=decision();
        reply(&rig,"ppm").await;
        if outcome=="closed" { requests::close_all(&rig.db.lock().unwrap(),"c",1001).unwrap(); }
        else if outcome!="pending" { requests::answer(&rig.db.lock().unwrap(),"c","r","Manager update",outcome,None,1001).unwrap(); }
        let withdrawal=json!({"by":"manager","channel":"chat","at":1002,"withdrawn":{"reason":"Finished"}});
        assert!(rig.transition("c","dismissed",Some(withdrawal.clone())).await.ok);
        {
            let db=rig.db.lock().unwrap();
            assert!(crate::assistant::report_cleanup::list_waiting(&db,1003,false).unwrap().is_empty());
            let c=crate::assistant::card_store::read(&db,"c").unwrap().unwrap();
            let summary=crate::assistant::waiting_summary::summarize(&[c]);
            assert_eq!(summary["total"],0);
        }
        let failure=choose_card_option("c",&json!({"optionId":"a"}),Actor::default(),&rig,&rig,&rig).await.err().unwrap();
        assert!(failure.question.unwrap().contains("withdrawn"));
        assert_eq!(phone_press(&rig,"dismiss").await,"Withdrawn; follow-ups cleared.");
        assert_closed(&rig);
        assert_eq!(rig.get("c").await.unwrap()["answer"]["withdrawn"],withdrawal["withdrawn"]);
        assert!(dismiss_card("c",&rig,&rig).await.is_ok());
    }
}

#[tokio::test]
async fn closed_decisions_and_reports_can_be_cleared_without_overwriting_answers() {
    for (status,kind,answer) in [
        ("answered","needs_decision",json!({"by":"user","channel":"telegram","choice":{"id":"a"}})),
        ("dismissed","needs_decision",json!({"by":"user","channel":"ppm"})),
        ("answered","done",json!({"by":"user","channel":"telegram","ok":true})),
    ] {
        let rig=decision();reply(&rig,"ppm").await;
        requests::answer(&rig.db.lock().unwrap(),"c","r","Done","result",None,1001).unwrap();
        rig.db.lock().unwrap().execute("UPDATE assistant_cards SET status=?1,kind=?2,answer_json=?3 WHERE id='c'",rusqlite::params![status,kind,answer.to_string()]).unwrap();
        assert!(crate::assistant::report_cleanup::list_waiting(&rig.db.lock().unwrap(),1002,false).unwrap().is_empty());
        if status=="answered" { assert_eq!(phone_press(&rig,"dismiss").await,"Already answered; follow-ups cleared."); }
        let cleared=dismiss_card("c",&rig,&rig).await.unwrap().card;
        assert_closed(&rig);assert_eq!(cleared["status"],status);assert_eq!(cleared["answer"],answer);
    }
    let rig=decision();reply(&rig,"ppm").await;
    requests::answer(&rig.db.lock().unwrap(),"c","r","Read this","result",None,1001).unwrap();
    rig.db.lock().unwrap().execute("UPDATE assistant_cards SET kind='done' WHERE id='c'",[]).unwrap();
    let cards=crate::assistant::report_cleanup::list_waiting(&rig.db.lock().unwrap(),1002,false).unwrap();
    assert_eq!(cards.len(),1);assert_eq!(crate::assistant::waiting_summary::summarize(&cards)["reports"],1);
    dismiss_card("c",&rig,&rig).await.unwrap();assert_closed(&rig);
}
