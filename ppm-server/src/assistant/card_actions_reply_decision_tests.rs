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
/// The user's typed reply on the card: it answers the card, whatever its kind, and the manager owes a card back.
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
        "Why this option?",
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
        let sent = reply_to_card("c", &json!({"text":"Why?"}), Actor::ppm(), &rig, &rig, &rig).await.unwrap();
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

/// A question typed on a card is a reply like any other: the card leaves Waiting on you at once and the answer comes as a
/// new card that links back to it. The user chose this over keeping the card open with the answer under the question:
/// each card stays one thing to decide, and the conversation is read back through the new card's link to the old one.
#[tokio::test]
async fn a_question_typed_on_a_card_answers_it_and_the_answer_comes_as_a_new_linked_card() {
    for text in ["Ủa đợt này ko có new feature gì à?", "Sao lại chọn cái này nhỉ", "Deploy now, right?", "Còn cái nào khác không"] {
        for kind in ["needs_decision", "urgent"] {
            let rig = decision();
            rig.db.lock().unwrap().execute("UPDATE assistant_cards SET kind=?1 WHERE id='c'", [kind]).unwrap();
            let actor = actor_of(&json!({"channel":"ppm"}));
            let sent = reply_to_card("c", &json!({"text": text}), actor, &rig, &rig, &rig).await.unwrap();
            assert_eq!(sent.card["status"], "answered", "{kind} {text:?}: the card leaves Waiting on you");
            assert!(sent.card["payload"]["askOnCard"].is_null(), "{kind} {text:?}: nothing keeps it open");
            requests::create(&rig.db.lock().unwrap(), "c", "r", "mgr-1", &json!({"channel":"ppm"}), text, 1000).unwrap();
            let filed = filed_for_reply(&rig, "Two new features this round.");
            let card = rig.get(&filed).await.unwrap();
            assert_eq!(card["status"], "open", "{kind} {text:?}: the answer is a new card");
            assert_eq!(card["payload"]["replyTo"]["cardId"], "c", "{kind} {text:?}: linked to the card the question was typed on");
            assert_eq!(card["payload"]["replyTo"]["replyId"], "r");
        }
    }
}

/// A press is judged where it was made: PPM shows a card whole however long it is, so a long draft is approved there;
/// Telegram shows one message, so a press there on a draft too long for it is refused with where to press instead. A
/// value hidden as a secret refuses the press everywhere, and each refusal names its own reason.
#[tokio::test]
async fn a_long_draft_is_approved_in_ppm_refused_on_telegram_and_a_hidden_value_refused_everywhere() {
    let err = |r: Result<Sent, Fail>| match r { Err(f) => f.error, Ok(_) => panic!("the press went through") };
    let long = json!({"draft": {"to": "#releases", "text": "Line of the release notes.\n".repeat(140), "sha256": SHA}, "does": "Posts the notes."});
    let rig = decision_with(long.clone());
    assert_eq!(rig.get("c").await.unwrap()["okOffered"], true, "PPM offers the OK");
    let phone = actor_of(&json!({"channel":"telegram","telegramChatId":"42"}));
    let press = json!({"draftSha256": SHA});
    assert_eq!(err(ok_card("c", &press, phone, &rig, &rig, &rig).await), PRESS_TOO_LONG_FOR_TELEGRAM);
    let sent = ok_card("c", &press, actor_of(&json!({"channel":"ppm"})), &rig, &rig, &rig).await;
    assert!(matches!(&sent, Ok(s) if s.card["status"] == "answered"), "approved in PPM");

    let rig = decision_with(json!({"draft": {"to": "#releases", "text": "Deploy with token=abcdefghijklmnop please.", "sha256": SHA}, "does": "Posts it."}));
    let card = rig.get("c").await.unwrap();
    assert!(card["okOffered"].is_null() && card["okWithheld"] == "hidden", "the card says why: {card}");
    for channel in ["ppm", "telegram"] {
        assert_eq!(err(ok_card("c", &json!({"draftSha256": SHA}), actor_of(&json!({"channel":channel,"telegramChatId":"42"})), &rig, &rig, &rig).await), PRESS_HIDDEN, "{channel}");
    }
}

/// A bare "ok" typed on a card that shows no OK where the user is answers nothing: PPM says how to approve it and the card
/// keeps waiting (passing the word on would answer the card and bring the same draft back as a new card). On Telegram a
/// draft too long for one message points to PPM; a hidden value is refused everywhere; anything more than "ok", and
/// "Send anyway", still go to the manager.
#[tokio::test]
async fn a_bare_ok_on_a_card_without_its_ok_button_says_how_to_approve_and_leaves_it_waiting() {
    let err = |r: Result<Sent, Fail>| match r { Err(f) => f.error, Ok(_) => panic!("the words went on") };
    let reply_as = |channel: &str, text: &str, force: bool| {
        (actor_of(&json!({"channel":channel,"telegramChatId":"42"})), json!({"text": text, "force": force}))
    };
    let long = json!({"draft": {"to": "#releases", "text": "Line of the release notes.\n".repeat(140)}, "does": "Posts the notes."});
    for text in ["ok", "OK!", "oke", "duyệt"] {
        let rig = decision_with(long.clone());
        let (phone, body) = reply_as("telegram", text, false);
        assert_eq!(err(reply_to_card("c", &body, phone, &rig, &rig, &rig).await), PRESS_TOO_LONG_FOR_TELEGRAM, "{text:?}");
        assert_eq!(rig.get("c").await.unwrap()["status"], "open", "{text:?}: the card keeps waiting");
        assert!(rig.forwards.lock().unwrap().calls.is_empty(), "{text:?}: nothing went to the manager");
    }
    let hidden = json!({"draft": {"to": "#releases", "text": "Deploy with token=abcdefghijklmnop please."}, "does": "Posts it."});
    for channel in ["ppm", "telegram"] {
        let rig = decision_with(hidden.clone());
        let (actor, body) = reply_as(channel, "ok", false);
        assert_eq!(err(reply_to_card("c", &body, actor, &rig, &rig, &rig).await), OK_WORD_HIDDEN, "{channel}");
        assert_eq!(rig.get("c").await.unwrap()["status"], "open");
    }
    // More than a bare yes is a reply like any other; so is "Send anyway"; and in PPM the long draft has its OK button,
    // so a typed "ok" there goes on as before.
    for (channel, text, force, card) in [("telegram", "ok but fix the date first", false, &long), ("telegram", "ok", true, &long), ("ppm", "ok", false, &long)] {
        let rig = decision_with(card.clone());
        let (actor, body) = reply_as(channel, text, force);
        let sent = reply_to_card("c", &body, actor, &rig, &rig, &rig).await;
        assert!(matches!(&sent, Ok(s) if s.card["status"] == "answered"), "{channel} {text:?} force={force}");
    }
}
