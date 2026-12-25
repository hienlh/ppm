use super::*;
use crate::assistant::card_owed_answer::{settle_in, Why};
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
async fn phone_press_on(rig: &Rig, card: &str, op: &str) -> String {
    CardReplies::new(Box::new(Phone(rig.clone())))
        .press(
            "42",
            &CardPress {
                card_id: card.into(),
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
async fn phone_press(rig: &Rig, op: &str) -> String {
    phone_press_on(rig, "c", op).await
}

const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn decision_with(payload: Value) -> Rig {
    let db = memory_db();
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,status,payload_json,created_at,updated_at)
        VALUES('c','needs_decision','/p','mgr-1','Choose','open',?1,100,100)",
        [payload.to_string()],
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
fn decision() -> Rig {
    decision_with(json!({"options":[{"id":"a","label":"First"},{"id":"b","label":"Second"}]}))
}
/// The user's typed reply on the card: it answers the card, whatever its kind, and the manager owes a card back. (Words
/// that answer it; a question keeps a decision card waiting, `a_question_on_a_waiting_decision_card_*` below.)
async fn reply(rig: &Rig, channel: &str) {
    let actor = actor_of(&json!({"channel":channel,"telegramChatId":"42"}));
    let sent = reply_to_card(
        "c",
        &json!({"text":"Take the first one, it is cheaper."}),
        actor,
        rig,
        rig,
        rig,
    )
    .await
    .unwrap();
    assert_eq!(sent.card["status"], "answered", "a reply takes the card out of Waiting on you");
    assert!(sent.card["answer"]["note"].as_str().unwrap().starts_with("You replied"));
    assert!(sent.card["answer"]["approved"].is_null());
    // The production Forward registers this before delivery; Rig only records delivery calls.
    requests::create(
        &rig.db.lock().unwrap(),
        "c",
        "r",
        "mgr-1",
        &json!({"channel":channel}),
        "Take the first one, it is cheaper.",
        1000,
    )
    .unwrap();
}
/// What PPM files for the reply when the manager's turn ended with no card of its own: the card the user decides on now.
fn filed_for_reply(rig: &Rig, text: &str) -> String {
    let db = rig.db.lock().unwrap();
    let request = requests::get(&db, "c", "r").unwrap().unwrap();
    let why = Why::Text { text: text.into(), cut: false };
    let settled = settle_in(&db, &request, &[], Some(&why), "turn", &|t: &str| t.to_owned(), 1001).unwrap();
    settled.filed.expect("PPM files the owed card")["id"].as_str().unwrap().to_owned()
}
/// A decision card the manager itself files in answer to the reply (`report_to_assistant` with choices): PPM links it to the
/// reply and files nothing of its own.
fn manager_card_for_reply(rig: &Rig) -> String {
    let db = rig.db.lock().unwrap();
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,status,payload_json,created_at,updated_at)
        VALUES('m','needs_decision','/p','mgr-1','Which one now?','open',?1,100,100)",
        [json!({"options":[{"id":"a","label":"First"},{"id":"b","label":"Second"}],"rev":1}).to_string()],
    )
    .unwrap();
    let request = requests::get(&db, "c", "r").unwrap().unwrap();
    let why = Why::Text { text: "Which one now?".into(), cut: false };
    let settled = settle_in(&db, &request, &["m".to_owned()], Some(&why), "turn", &|t: &str| t.to_owned(), 1001).unwrap();
    assert!(settled.filed.is_none() && settled.tagged.len() == 1, "the manager's card is the answer: nothing is filed");
    "m".to_owned()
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
async fn a_reply_answers_the_decision_for_good_and_the_card_filed_for_it_is_a_report_with_no_choices() {
    for channel in ["ppm", "telegram"] {
        for result in [false, true] {
            let rig = decision();
            reply(&rig, channel).await;
            if result {
                requests::answer(&rig.db.lock().unwrap(), "c", "r", "Pick First", "result", None, 1001).unwrap();
            }
            let filed = filed_for_reply(&rig, "Pick First, it is cheaper.");
            let card = rig.get(&filed).await.unwrap();
            assert_eq!((card["kind"].as_str(), card["status"].as_str()), (Some("done"), Some("open")), "a report, never a decision");
            assert_eq!(card["payload"]["replyTo"]["replyId"], "r");
            for key in ["options", "draft", "does", "irreversible", "answersCard", "rev"] {
                assert!(card["payload"][key].is_null(), "{key} is not carried over");
            }
            let phone = format_manager_card(CardView { card: &card, ok_offered: true, file_link_base: None, no_manager: false }, Detail::Full);
            assert_eq!(phone.buttons.iter().filter(|b| matches!(b.op, Op::Choose | Op::Ok)).count(), 0, "nothing to press on it");
            // Nothing can be chosen on either card: the reply was the answer.
            assert!(choose_card_option(&filed, &json!({"optionId":"a"}), Actor::default(), &rig, &rig, &rig).await.is_err());
            assert!(choose_card_option("c", &json!({"optionId":"a"}), Actor::default(), &rig, &rig, &rig).await.is_err());
            assert_eq!(rig.get("c").await.unwrap()["status"], "answered", "the card the reply was typed on stays answered");
            assert_eq!(rig.forwards.lock().unwrap().calls.len(), 1, "only the reply itself went to the manager");
        }
    }
}

#[tokio::test]
async fn a_decision_the_manager_files_itself_keeps_its_choices_and_a_press_on_it_decides() {
    for channel in ["ppm", "telegram"] {
        let rig = decision();
        reply(&rig, channel).await;
        let filed = manager_card_for_reply(&rig);
        let card = rig.get(&filed).await.unwrap();
        assert_eq!((card["kind"].as_str(), card["status"].as_str()), (Some("needs_decision"), Some("open")));
        assert_eq!(card["payload"]["replyTo"]["replyId"], "r");
        let phone = format_manager_card(CardView { card: &card, ok_offered: true, file_link_base: None, no_manager: false }, Detail::Full);
        assert_eq!(phone.buttons.iter().filter(|b| matches!(b.op, Op::Choose)).count(), 2);
        if channel == "telegram" {
            assert!(phone_press_on(&rig, &filed, "choose").await.contains("First"));
        } else {
            choose_card_option(&filed, &json!({"optionId":"a"}), Actor::default(), &rig, &rig, &rig).await.unwrap();
        }
        assert_eq!(rig.get(&filed).await.unwrap()["answer"]["choice"]["id"], "a");
        // Deciding ends what the reply was owed.
        assert_closed(&rig);
        let call = rig.forwards.lock().unwrap().calls.last().unwrap().clone();
        assert_eq!(call["text"], "I choose: First");
        assert!(call["how"]["followUp"].is_null(), "a press is the user's decision, not a question: it owes no answer");
        assert!(choose_card_option(&filed, &json!({"optionId":"b"}), Actor::default(), &rig, &rig, &rig).await.is_err());
        assert_eq!(rig.get("c").await.unwrap()["status"], "answered", "the card the reply was typed on stays answered");
        requests::answer(&rig.db.lock().unwrap(), "c", "r", "Late result", "result", None, 1002).unwrap();
        assert_closed(&rig);
    }
}
#[tokio::test]
async fn a_reply_answers_every_kind_of_card_and_only_a_reply_owes_an_answer() {
    for kind in ["needs_decision", "urgent", "done", "failed"] {
        let rig = decision_with(json!({}));
        rig.db.lock().unwrap().execute("UPDATE assistant_cards SET kind=?1 WHERE id='c'", [kind]).unwrap();
        let sent = reply_to_card("c", &json!({"text":"Go with the cheaper one."}), Actor::ppm(), &rig, &rig, &rig).await.unwrap();
        assert_eq!(sent.card["status"], "answered", "{kind}");
        let call = rig.forwards.lock().unwrap().calls.last().unwrap().clone();
        assert_eq!(call["how"]["followUp"]["channel"], "ppm", "{kind}: the words are followed until the manager answers");
    }
    // A choice or an OK is not a question: nothing is owed for it.
    let rig = decision();
    choose_card_option("c", &json!({"optionId":"a"}), Actor::default(), &rig, &rig, &rig).await.unwrap();
    assert!(rig.forwards.lock().unwrap().calls.last().unwrap()["how"]["followUp"].is_null());
    let rig = decision_with(json!({}));
    ok_card("c", &json!({}), Actor::default(), &rig, &rig, &rig).await.unwrap();
    assert!(rig.forwards.lock().unwrap().calls.last().unwrap()["how"]["followUp"].is_null());
}

#[tokio::test]
async fn decision_reply_close_or_dismiss_ends_request_and_the_card_stays_answered() {
    for close in [false, true] {
        for channel in ["ppm", "telegram"] {
            for outcome in ["pending", "progress", "result"] {
                let rig = decision();
                reply(&rig, channel).await;
                if outcome != "pending" {
                    requests::answer(&rig.db.lock().unwrap(), "c", "r", "Looking into this", outcome, None, 1001).unwrap();
                }
                if close {
                    requests::control(&rig.db.lock().unwrap(), "c", "r", "close", 1001).unwrap();
                } else if channel == "telegram" {
                    assert!(phone_press(&rig, "dismiss").await.contains("follow-ups cleared"));
                } else {
                    dismiss_card("c", &rig, &rig).await.unwrap();
                }
                // The reply already answered the card: closing or dismissing only ends what was owed for it.
                assert_eq!(rig.get("c").await.unwrap()["status"], "answered");
                assert_closed(&rig);
                assert!(choose_card_option("c", &json!({"optionId":"a"}), Actor::default(), &rig, &rig, &rig).await.is_err());
                assert_eq!(rig.forwards.lock().unwrap().calls.len(), 1);
                assert!(dismiss_card("c", &rig, &rig).await.is_ok());
            }
        }
    }
}

async fn queued_choice_closes_reply_only_after_delivery() {
    let rig = decision();
    reply(&rig, "ppm").await;
    let filed = manager_card_for_reply(&rig);
    rig.forwards.lock().unwrap().results.push_back(json!({"ok":true,"to":"manager","projectName":"p","sessionId":"mgr-1","delivered":"queued","clientMessageId":"queued-choice"}));
    choose_card_option(&filed, &json!({"optionId":"a"}), Actor::default(), &rig, &rig, &rig).await.unwrap();
    assert_eq!(rig.get(&filed).await.unwrap()["answer"]["delivery"], "pending");
    assert_eq!(requests::get(&rig.db.lock().unwrap(), "c", "r").unwrap().unwrap()["state"], "pending");
    rig.amend_answer(&filed, json!({"delivery":"delivered"})).await;
    assert_closed(&rig);
}

#[tokio::test]
async fn withdrawal_bulk_dismiss_and_restore_preserve_the_open_reply() {
    for answer in [
        json!({"by":"manager","channel":"ppm","withdrawn":{"reason":"replace"}}),
        json!({"by":"user","channel":"ppm","bulk":{"batch":"b","olderThanDays":1}}),
    ] {
        let rig = decision();
        reply(&rig, "ppm").await;
        let filed = manager_card_for_reply(&rig);
        let mut db = rig.db.lock().unwrap();
        assert!(crate::assistant::card_store::cas(&mut db, &filed, "open", "dismissed", Some(&answer), 1001).unwrap().ok);
        assert_eq!(requests::get(&db, "c", "r").unwrap().unwrap()["state"], "pending");
        assert!(crate::assistant::card_store::restore(&mut db, &filed, 1002).unwrap().ok);
        assert_eq!(requests::get(&db, "c", "r").unwrap().unwrap()["state"], "pending");
    }
}

#[tokio::test]
async fn withdrawn_reply_matrix_leaves_waiting_and_dismiss_clears_history_requests() {
    for outcome in ["pending", "progress", "result", "blocked", "closed"] {
        let rig = decision();
        reply(&rig, "ppm").await;
        let filed = manager_card_for_reply(&rig);
        if outcome == "closed" {
            requests::close_all(&rig.db.lock().unwrap(), "c", 1001).unwrap();
        } else if outcome != "pending" {
            requests::answer(&rig.db.lock().unwrap(), "c", "r", "Manager update", outcome, None, 1001).unwrap();
        }
        let withdrawal = json!({"by":"manager","channel":"chat","at":1002,"withdrawn":{"reason":"Finished"}});
        assert!(rig.transition(&filed, "dismissed", Some(withdrawal.clone())).await.ok);
        {
            let db = rig.db.lock().unwrap();
            assert!(crate::assistant::report_cleanup::list_waiting(&db, 1003, false).unwrap().is_empty());
            let c = crate::assistant::card_store::read(&db, &filed).unwrap().unwrap();
            let summary = crate::assistant::waiting_summary::summarize(&[c]);
            assert_eq!(summary["total"], 0);
        }
        let failure = choose_card_option(&filed, &json!({"optionId":"a"}), Actor::default(), &rig, &rig, &rig).await.err().unwrap();
        assert!(failure.question.unwrap().contains("withdrawn"));
        assert_eq!(phone_press_on(&rig, &filed, "dismiss").await, "Withdrawn; follow-ups cleared.");
        assert_closed(&rig);
        assert_eq!(rig.get(&filed).await.unwrap()["answer"]["withdrawn"], withdrawal["withdrawn"]);
        assert!(dismiss_card(&filed, &rig, &rig).await.is_ok());
    }
}

#[tokio::test]
async fn closed_decisions_and_reports_can_be_cleared_without_overwriting_answers() {
    for (status, kind, answer) in [
        ("answered", "needs_decision", json!({"by":"user","channel":"telegram","choice":{"id":"a"}})),
        ("dismissed", "needs_decision", json!({"by":"user","channel":"ppm"})),
        ("answered", "done", json!({"by":"user","channel":"telegram","ok":true})),
    ] {
        let rig = decision();
        reply(&rig, "ppm").await;
        requests::answer(&rig.db.lock().unwrap(), "c", "r", "Done", "result", None, 1001).unwrap();
        rig.db.lock().unwrap().execute("UPDATE assistant_cards SET status=?1,kind=?2,answer_json=?3 WHERE id='c'", rusqlite::params![status, kind, answer.to_string()]).unwrap();
        assert!(crate::assistant::report_cleanup::list_waiting(&rig.db.lock().unwrap(), 1002, false).unwrap().is_empty());
        if status == "answered" {
            assert_eq!(phone_press(&rig, "dismiss").await, "Already answered; follow-ups cleared.");
        }
        let cleared = dismiss_card("c", &rig, &rig).await.unwrap().card;
        assert_closed(&rig);
        assert_eq!(cleared["status"], status);
        assert_eq!(cleared["answer"], answer);
    }
    let rig = decision();
    reply(&rig, "ppm").await;
    requests::answer(&rig.db.lock().unwrap(), "c", "r", "Read this", "result", None, 1001).unwrap();
    rig.db.lock().unwrap().execute("UPDATE assistant_cards SET kind='done',status='open',answer_json=NULL WHERE id='c'", []).unwrap();
    let cards = crate::assistant::report_cleanup::list_waiting(&rig.db.lock().unwrap(), 1002, false).unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(crate::assistant::waiting_summary::summarize(&cards)["reports"], 1);
    dismiss_card("c", &rig, &rig).await.unwrap();
    assert_closed(&rig);
}

/// A question typed on a decision card still waiting (ppm/343, ppm/478 §5.2): the card stays in "Waiting on you" with its
/// buttons, the words go to the manager followed like any reply, and the manager's answer is kept under the question on
/// this card. PPM files no answer card, and a press still decides.
#[tokio::test]
async fn a_question_on_a_waiting_decision_card_is_answered_on_that_card() {
    for channel in ["ppm", "telegram"] {
        let rig = decision();
        let actor = actor_of(&json!({"channel":channel,"telegramChatId":"42"}));
        let sent = reply_to_card("c", &json!({"text":"Cách A là gì?"}), actor, &rig, &rig, &rig).await.unwrap();
        assert_eq!(sent.card["status"], "open", "{channel}: the card still waits");
        assert_eq!(sent.card["payload"]["askOnCard"], true);
        assert!(sent.card["answer"].is_null(), "nothing answered it");
        let call = rig.forwards.lock().unwrap().calls.last().unwrap().clone();
        assert_eq!((call["text"].as_str(), call["how"]["followUp"]["channel"].as_str()), (Some("Cách A là gì?"), Some(channel)));
        assert_eq!(call["how"]["supersede"], false);
        // The manager's answer: kept under the question on this card, no card filed for it.
        requests::create(&rig.db.lock().unwrap(), "c", "r", "mgr-1", &json!({"channel":channel}), "Cách A là gì?", 1000).unwrap();
        requests::answer(&rig.db.lock().unwrap(), "c", "r", "A là bản 1.4, chạy ổn từ tháng 11.", "result", None, 1001).unwrap();
        let filed = {
            let db = rig.db.lock().unwrap();
            let request = requests::get(&db, "c", "r").unwrap().unwrap();
            let why = Why::Text { text: "A là bản 1.4, chạy ổn từ tháng 11.".into(), cut: false };
            settle_in(&db, &request, &[], Some(&why), "turn", &|t: &str| t.to_owned(), 1002).unwrap().filed
        };
        assert!(filed.is_none(), "{channel}: no answer card: the answer is on the card");
        let round = json!({"id":"r","reply":"Cách A là gì?","repliedAt":1000,"text":"A là bản 1.4, chạy ổn từ tháng 11.","truncated":false,"at":1002});
        assert!(crate::assistant::card_store::set_follow_up(&rig.db.lock().unwrap(), "c", &round, 1002).unwrap(), "a waiting card asked about keeps its rounds");
        let card = rig.get("c").await.unwrap();
        assert_eq!(card["status"], "open");
        assert_eq!(card["followUps"][0]["reply"], "Cách A là gì?");
        assert_eq!(card["followUps"][0]["text"], "A là bản 1.4, chạy ổn từ tháng 11.");
        assert_eq!(card["payload"]["options"].as_array().unwrap().len(), 2, "the buttons stay");
        // Still decided by a press, as any waiting card.
        choose_card_option("c", &json!({"optionId":"a"}), Actor::default(), &rig, &rig, &rig).await.unwrap();
        assert_eq!(rig.get("c").await.unwrap()["status"], "answered");
    }
}

/// Words that answer the card ("OK") close it as before, and the manager's answer still comes back as a card.
#[tokio::test]
async fn an_answer_on_a_waiting_decision_card_closes_it_as_before() {
    let rig = decision();
    let sent = reply_to_card("c", &json!({"text":"OK"}), Actor::ppm(), &rig, &rig, &rig).await.unwrap();
    assert_eq!(sent.card["status"], "answered");
    assert!(sent.card["payload"]["askOnCard"].is_null());
    requests::create(&rig.db.lock().unwrap(), "c", "r", "mgr-1", &json!({"channel":"ppm"}), "OK", 1000).unwrap();
    let filed = filed_for_reply(&rig, "Done, merged.");
    assert_ne!(filed, "c", "an answer card, as before");
    // A card no one asked about while it waited keeps no rounds while it waits.
    let open = decision();
    let round = json!({"id":"x","text":"t","truncated":false,"at":1});
    assert!(!crate::assistant::card_store::set_follow_up(&open.db.lock().unwrap(), "c", &round, 2).unwrap());
}

/// A question on a card its manager withdrew is not kept waiting: it asks to confirm as any reply to a closed card, and
/// sent anyway it leaves the card withdrawn and the answer comes back as a card, as before.
#[tokio::test]
async fn a_question_on_a_withdrawn_card_keeps_the_old_way() {
    let rig = decision();
    let withdrawal = json!({"by":"manager","channel":"chat","at":1001,"withdrawn":{"reason":"Replaced"}});
    assert!(rig.transition("c", "dismissed", Some(withdrawal)).await.ok);
    let refused = reply_to_card("c", &json!({"text":"Why was it withdrawn?"}), Actor::ppm(), &rig, &rig, &rig).await.err().unwrap();
    assert_eq!((refused.status, refused.error.as_str()), (409, "confirm"));
    let sent = reply_to_card("c", &json!({"text":"Why was it withdrawn?","force":true}), Actor::ppm(), &rig, &rig, &rig).await.unwrap();
    assert_eq!(sent.card["status"], "dismissed");
    assert!(sent.card["payload"]["askOnCard"].is_null());
    requests::create(&rig.db.lock().unwrap(), "c", "r", "mgr-1", &json!({"channel":"ppm"}), "Why was it withdrawn?", 1002).unwrap();
    assert_ne!(filed_for_reply(&rig, "A newer card replaced it."), "c");
}
