use super::*;
use crate::assistant::card_followup_tracker::{is_answer_card, CardCandidate, FollowupResult, Origin};

fn scrub(text: &str) -> String {
    text.to_owned()
}

fn card(db: &Connection, id: &str, kind: &str, title: &str, payload: Value) {
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at)
         VALUES(?1,?2,'/p','mgr-1',?3,'body',?4,'open',1,1)",
        params![id, kind, title, payload.to_string()],
    )
    .unwrap();
}

/// A reply typed on `old`, as the ledger holds it.
fn reply(db: &Connection, old: &str, id: &str, origin: Value) -> Value {
    requests::create(db, old, id, "mgr-1", &origin, "Why this one?", 10).unwrap();
    requests::get(db, old, id).unwrap().unwrap()
}

fn setup() -> (Connection, Value) {
    let db = card_store::memory_db();
    card(&db, "old", "needs_decision", "Ship 1.5 today?", json!({"projectName":"ppm","options":[{"id":"a","label":"Yes","description":"Ships it"},{"id":"b","label":"No"}],"rev":7}));
    let request = reply(&db, "old", "r1", json!({"channel":"ppm"}));
    (db, request)
}

fn text(t: &str) -> Why {
    Why::Text { text: t.into(), cut: false }
}

fn filed_cards(db: &Connection) -> i64 {
    db.query_row("SELECT count(*) FROM assistant_cards WHERE json_extract(payload_json,'$.filedByPpm')=1", [], |r| r.get(0)).unwrap()
}

#[test]
fn a_card_the_manager_made_is_linked_to_the_reply_and_nothing_is_filed() {
    let (db, request) = setup();
    card(&db, "mgr", "done", "Shipping notes", json!({}));
    let settled = settle_in(&db, &request, &["mgr".to_owned()], Some(&text("See the card.")), "turn", &scrub, 100).unwrap();
    assert!(settled.filed.is_none());
    assert_eq!(settled.tagged.len(), 1);
    let linked = card_store::read(&db, "mgr").unwrap().unwrap();
    assert_eq!(linked["payload"]["replyTo"]["cardId"], "old");
    assert_eq!(linked["payload"]["replyTo"]["replyId"], "r1");
    assert_eq!(linked["payload"]["replyTo"]["title"], "Ship 1.5 today?");
    assert_eq!(filed_cards(&db), 0);
    // And again: the same turn delivered twice links nothing new and files nothing.
    let again = settle_in(&db, &request, &["mgr".to_owned()], Some(&text("See the card.")), "turn", &scrub, 101).unwrap();
    assert!((again.filed.is_none(), again.tagged.len()) == (true, 0));
}

#[test]
fn a_card_linked_earlier_by_report_reply_counts_as_the_answer() {
    let (db, _) = setup();
    card(&db, "mgr", "done", "Result", json!({}));
    requests::answer(&db, "old", "r1", "Result: shipped", "result", Some("mgr"), 50).unwrap();
    let request = requests::get(&db, "old", "r1").unwrap().unwrap();
    let settled = settle_in(&db, &request, &[], Some(&text("Shipped.")), "turn", &scrub, 100).unwrap();
    assert!(settled.filed.is_none(), "the turn's own text adds no second card");
    assert_eq!(settled.tagged.len(), 1);
    assert_eq!(card_store::read(&db, "mgr").unwrap().unwrap()["payload"]["replyTo"]["replyId"], "r1");
}

/// A blocked answer is news for the Assistant (someone else may lift it); a plain answer only answers the user.
#[test]
fn a_blocked_answer_wakes_the_assistant_and_says_it_is_blocked() {
    let db = card_store::memory_db();
    card(&db, "old", "done", "Open the design", json!({"projectName":"ppm"}));
    let request = reply(&db, "old", "r1", json!({"channel":"ppm"}));
    let blocked = Why::Blocked { text: "Nxsys's design chat is not ours to open.".into() };
    let filed = settle_in(&db, &request, &[], Some(&blocked), "revision:1", &scrub, 100).unwrap().filed.expect("filed");
    assert_eq!(filed["payload"]["blocked"], true);
    let wake: String = db.query_row("SELECT wake FROM assistant_cards WHERE id=?", [filed["id"].as_str().unwrap()], |r| r.get(0)).unwrap();
    assert_eq!(wake, "pending", "the Assistant hears of a blocker");
}

#[test]
fn with_no_card_exactly_one_is_filed_and_a_second_delivery_files_none() {
    let db = card_store::memory_db();
    card(&db, "old", "done", "Build report", json!({"projectName":"ppm"}));
    let request = reply(&db, "old", "r1", json!({"channel":"ppm"}));
    let first = settle_in(&db, &request, &[], Some(&text("The build failed on the second job; I re-ran it.")), "turn", &scrub, 100).unwrap();
    let filed = first.filed.expect("PPM files the answer");
    assert_eq!((filed["kind"].as_str(), filed["status"].as_str()), (Some("done"), Some("open")));
    assert_eq!(filed["title"], "The build failed on the second job; I re-ran it");
    assert_eq!(filed["body"], "The build failed on the second job; I re-ran it.");
    assert_eq!(filed["provenance"], "Filed by PPM for the manager");
    assert_eq!(filed["payload"]["filedByPpm"], true);
    assert_eq!(filed["payload"]["replyTo"], json!({"cardId":"old","replyId":"r1","title":"Build report","at":10}));
    assert_eq!(filed["projectKey"], "/p");
    assert_eq!(filed["sessionId"], "mgr-1");
    let wake: String = db.query_row("SELECT wake FROM assistant_cards WHERE id=?", [filed["id"].as_str().unwrap()], |r| r.get(0)).unwrap();
    assert_eq!(wake, "none", "PPM's card does not wake the Assistant");
    // A reply still pending (a plain answer the ledger took as progress) keeps no link, so a later result is not taken as answered.
    assert!(requests::get(&db, "old", "r1").unwrap().unwrap()["resultCard"].is_null());
    // Delivered again (a replay, a restart): the request is read again and still files nothing.
    let request = requests::get(&db, "old", "r1").unwrap().unwrap();
    let second = settle_in(&db, &request, &[], Some(&text("The build failed on the second job; I re-ran it.")), "turn", &scrub, 101).unwrap();
    assert!(second.filed.is_none());
    let stale = settle_in(&db, &reply_snapshot_without_result_card(&request), &[], Some(&text("again")), "turn", &scrub, 102).unwrap();
    assert!(stale.filed.is_none(), "found from the cards themselves, not from the request alone");
    assert_eq!(filed_cards(&db), 1);
}

fn reply_snapshot_without_result_card(request: &Value) -> Value {
    let mut stale = request.clone();
    stale["resultCard"] = Value::Null;
    stale
}

#[test]
fn a_stopped_failed_or_silent_turn_files_a_short_failed_card_and_says_why() {
    for (why, needs) in [
        (Why::Stopped { error: Some("API Error: 529 overloaded".into()) }, ["stopped before it answered", "529 overloaded"]),
        (Why::Stopped { error: None }, ["stopped before it answered", "answered your reply"]),
        (Why::NoAnswer, ["ended without writing an answer", "manager chat"]),
        (Why::Expired, ["did not answer your reply within 12 hours", "manager chat"]),
        (text("   "), ["ended without writing an answer", "manager chat"]),
    ] {
        let db = card_store::memory_db();
        card(&db, "old", "done", "Build report", json!({}));
        let request = reply(&db, "old", "r1", json!({"channel":"ppm"}));
        let filed = settle_in(&db, &request, &[], Some(&why), "turn", &scrub, 100).unwrap().filed.expect("a card is owed");
        assert_eq!(filed["kind"], "failed", "{why:?}");
        assert_eq!(filed["title"], "No answer: Build report");
        let body = filed["body"].as_str().unwrap();
        for part in needs {
            assert!(body.contains(part), "{why:?}: {body}");
        }
    }
}

#[test]
fn a_reply_to_a_decision_is_answered_by_a_report_with_no_choices_draft_or_ok() {
    let draft = json!({"to":"#devs","text":"Fixed, deploying now.","sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"});
    let decisions = [
        json!({"projectName":"ppm","options":[{"id":"a","label":"Yes","description":"Ships it"},{"id":"b","label":"No"}],"rev":7}),
        json!({"draft":draft,"does":"Posts in the thread.","irreversible":true,"files":[{"id":"x"}],"images":[1],"detected":true}),
        json!({"does":"Deletes the old bucket now.","irreversible":true}),
    ];
    for (n, payload) in decisions.into_iter().enumerate() {
        for kind in ["needs_decision", "urgent"] {
            for (why, want) in [(text("Run it by hand. The job is idle."), "done"), (Why::Stopped { error: None }, "failed"), (Why::NoAnswer, "failed")] {
                let db = card_store::memory_db();
                card(&db, "old", kind, "Ship 1.5 today?", payload.clone());
                let request = reply(&db, "old", "r1", json!({"channel":"ppm"}));
                let filed = settle_in(&db, &request, &[], Some(&why), "turn", &scrub, 100).unwrap().filed.unwrap();
                let at = format!("decision {n} {kind} {why:?}");
                assert_eq!(filed["kind"], want, "{at}");
                for key in ["options", "draft", "does", "irreversible", "multiple", "min", "max", "answersCard", "rev"] {
                    assert!(filed["payload"][key].is_null(), "{at}: {key} is never carried over");
                }
                assert_ne!(filed["okOffered"], true, "{at}: nothing on it can be pressed");
                assert!(!filed["body"].as_str().unwrap().contains("still yours") && !filed["body"].as_str().unwrap().contains("did not decide"), "{at}");
                assert_eq!(filed["payload"]["replyTo"]["cardId"], "old", "{at}: still linked to the card it answers");
            }
        }
    }
}

#[test]
fn an_answer_is_titled_by_its_first_sentence_and_a_prefix_is_never_stacked() {
    let title_of = |original: &str, why: Why| {
        let db = card_store::memory_db();
        card(&db, "old", "done", original, json!({}));
        let request = reply(&db, "old", "r1", json!({"channel":"ppm"}));
        settle_in(&db, &request, &[], Some(&why), "turn", &scrub, 100).unwrap().filed.unwrap()["title"].as_str().unwrap().to_owned()
    };
    assert_eq!(title_of("Merge?", text("Chạy ngay bằng tay. Job đang rảnh, không có gì chặn.")), "Chạy ngay bằng tay");
    assert_eq!(title_of("Merge?", text("## **Done**: the job ran.\nMore detail below.")), "Done: the job ran");
    assert_eq!(title_of("Merge?", text(&"x".repeat(300))).chars().count(), ANSWER_TITLE_MAX + 1, "cut, with an ellipsis");
    // No usable words: the old title, with the prefix once.
    assert_eq!(title_of("Merge?", text("...")), "Answer: Merge?");
    // Three rounds on the cards PPM filed: the prefix never stacks.
    let mut title = "693 CI coverage: run it now?".to_owned();
    for _ in 0..3 {
        title = title_of(&title, Why::NoAnswer);
        assert_eq!(title, "No answer: 693 CI coverage: run it now?");
    }
    assert_eq!(title_of("Answer: Answer: No answer: Blocked: Merge?", Why::Blocked { text: "x".into() }), "Blocked: Merge?");
    assert_eq!(title_of("answer:No answer:", Why::NoAnswer), "No answer: a card");
    assert_eq!(strip_filed_prefixes("  Answer:  Answer: x"), "x");
    assert_eq!(strip_filed_prefixes("Answers are in"), "Answers are in");
}

#[test]
fn a_report_reply_with_a_body_files_one_card_per_change_and_a_linked_card_or_progress_files_none() {
    let db = card_store::memory_db();
    card(&db, "old", "done", "Build report", json!({}));
    reply(&db, "old", "r1", json!({"channel":"ppm"}));
    // As `report_reply` calls it: a call that names no card keeps the card an earlier one linked.
    let run = |outcome: &str, body: &str, result_card: Option<&str>| {
        let kept = requests::get(&db, "old", "r1").unwrap().unwrap()["resultCard"].as_str().map(str::to_owned);
        requests::answer(&db, "old", "r1", body, outcome, result_card.or(kept.as_deref()), 20).unwrap();
        let request = requests::get(&db, "old", "r1").unwrap().unwrap();
        let why = match outcome {
            "progress" => None,
            "blocked" => Some(Why::Blocked { text: body.into() }),
            _ => Some(text(body)),
        };
        let event = format!("revision:{}", request["revision"].as_i64().unwrap());
        settle_in(&db, &request, &[], why.as_ref(), &event, &scrub, 100).unwrap()
    };
    assert!(run("progress", "On it", None).filed.is_none(), "progress files nothing");
    let first = run("result", "Re-ran it: green.", None).filed.expect("a result with no card is filed");
    assert_eq!(first["title"], "Re-ran it: green");
    // The same call again is the same revision: no second card.
    let request = requests::get(&db, "old", "r1").unwrap().unwrap();
    let event = format!("revision:{}", request["revision"].as_i64().unwrap());
    assert!(settle_in(&db, &request, &[], Some(&text("Re-ran it: green.")), &event, &scrub, 101).unwrap().filed.is_none());
    // A blocker after the result: the reply already has its card, so none is filed.
    let blocked = run("blocked", "Waiting for the token.", None).filed;
    assert!(blocked.is_none(), "the reply already has the card PPM filed for its result");
    assert_eq!(filed_cards(&db), 1);
}

#[test]
fn a_report_reply_that_names_its_card_files_none_and_tags_it() {
    let db = card_store::memory_db();
    card(&db, "old", "done", "Build report", json!({}));
    card(&db, "mgr", "done", "Green again", json!({}));
    reply(&db, "old", "r1", json!({"channel":"ppm"}));
    requests::answer(&db, "old", "r1", "Result: Green again", "result", Some("mgr"), 20).unwrap();
    let request = requests::get(&db, "old", "r1").unwrap().unwrap();
    let settled = settle_in(&db, &request, &[], Some(&text("Result: Green again")), "revision:1", &scrub, 100).unwrap();
    assert!(settled.filed.is_none());
    assert_eq!(card_store::read(&db, "mgr").unwrap().unwrap()["payload"]["replyTo"]["replyId"], "r1");
    assert_eq!(filed_cards(&db), 0);
}

#[test]
fn a_request_the_user_closed_is_not_answered_with_a_card() {
    let (db, _) = setup();
    requests::control(&db, "old", "r1", "close", 20).unwrap();
    let request = requests::get(&db, "old", "r1").unwrap().unwrap();
    let settled = settle_in(&db, &request, &[], Some(&text("Late answer.")), "turn", &scrub, 100).unwrap();
    assert!(settled.filed.is_none());
    assert_eq!(filed_cards(&db), 0);
}

#[test]
fn links_form_a_chain_and_the_first_link_is_kept() {
    let db = card_store::memory_db();
    card(&db, "a", "needs_decision", "First question", json!({"options":[{"id":"x","label":"X"}]}));
    card(&db, "b", "done", "Answer from the manager", json!({}));
    card(&db, "c", "done", "Second answer", json!({}));
    let r1 = reply(&db, "a", "r1", json!({"channel":"ppm"}));
    let r2 = reply(&db, "b", "r2", json!({"channel":"ppm"}));
    settle_in(&db, &r1, &["b".to_owned()], None, "turn", &scrub, 100).unwrap();
    settle_in(&db, &r2, &["c".to_owned()], None, "turn", &scrub, 101).unwrap();
    let get = |id: &str| card_store::read(&db, id).unwrap().unwrap();
    assert_eq!(get("c")["payload"]["replyTo"]["cardId"], "b");
    assert_eq!(get("b")["payload"]["replyTo"]["cardId"], "a");
    assert!(get("a")["payload"]["replyTo"].is_null());
    // A second, different link never replaces the first.
    let other = json!({"cardId":"zzz","replyId":"r9","title":"Other"});
    assert!(link(&db, "b", &other, 200).unwrap().is_none());
    assert_eq!(get("b")["payload"]["replyTo"]["cardId"], "a");
    // Linking a card that is gone is nothing, not an error.
    assert!(link(&db, "missing", &other, 200).unwrap().is_none());
}

#[test]
fn linking_leaves_the_cards_version_alone_so_a_press_drawn_before_it_still_lands() {
    let db = card_store::memory_db();
    card(&db, "a", "done", "Old", json!({}));
    card(&db, "m", "needs_decision", "Question", json!({"rev":3,"options":[{"id":"x","label":"X"}]}));
    let request = reply(&db, "a", "r1", json!({"channel":"ppm"}));
    settle_in(&db, &request, &["m".to_owned()], None, "turn", &scrub, 100).unwrap();
    let m = card_store::read(&db, "m").unwrap().unwrap();
    assert_eq!(m["payload"]["rev"], 3);
    assert_eq!(m["payload"]["options"][0]["id"], "x");
}

#[test]
fn a_card_filed_by_ppm_is_never_another_replys_answer() {
    let filed = json!({"id":"f","kind":"done","title":"Answer: x","sessionId":"mgr-1","payload":{"filedByPpm":true}});
    let manager = json!({"id":"m","kind":"done","title":"Result","sessionId":"mgr-1","payload":{}});
    assert!(!is_answer_card(&CardCandidate::from_card(&filed)));
    assert!(is_answer_card(&CardCandidate::from_card(&manager)));
}

#[test]
fn owed_lists_what_no_manager_has_answered_oldest_first_and_counts_past_the_limit() {
    let db = card_store::memory_db();
    db.execute("INSERT INTO projects(name,path) VALUES('ppm','/p')", []).unwrap();
    for i in 0..3 {
        card(&db, &format!("c{i}"), "done", &format!("Card {i}"), json!({}));
        requests::create(&db, &format!("c{i}"), &format!("r{i}"), "mgr-1", &json!({"channel":"ppm"}), "Why?", 1000 + i).unwrap();
    }
    card(&db, "c9", "done", "Answered", json!({}));
    requests::create(&db, "c9", "r9", "mgr-1", &json!({"channel":"ppm"}), "Why?", 900).unwrap();
    requests::answer(&db, "c9", "r9", "Done", "result", None, 910).unwrap();
    let (items, total) = owed(&db, None, 1000 + 60_000, 2).unwrap();
    assert_eq!(total, 3);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["cardId"], "c0");
    assert_eq!(items[0]["replyId"], "r0");
    assert_eq!(items[0]["title"], "Card 0");
    assert_eq!(items[0]["project"], "ppm");
    assert_eq!(items[0]["repliedAt"], 1000);
    assert_eq!(items[0]["ageMinutes"], 1);
    assert_eq!(owed(&db, Some("other"), 5000, 20).unwrap().1, 0);
}

#[test]
fn the_title_is_cut_and_the_manager_text_is_scrubbed() {
    let original = json!({"id":"old","title":"t".repeat(500),"kind":"done","projectName":"ppm","payload":{}});
    let request = json!({"id":"r1","cardId":"old","createdAt":10,"origin":{"channel":"ppm"}});
    let secret = |t: &str| t.replace("hunter2", "[redacted]");
    let owed = build(&original, &request, &Why::Text { text: "the password is hunter2".into(), cut: true }, "turn", &secret);
    assert_eq!(owed.title, "the password is [redacted]", "the title is the manager's first sentence, scrubbed");
    let silent = build(&original, &request, &Why::NoAnswer, "turn", &secret);
    assert!(silent.title.chars().count() <= TITLE_MAX + "No answer: ".len() + 1);
    assert_eq!(owed.body, "the password is [redacted]\n\nThe rest is in the manager chat.");
    assert_eq!(owed.payload["projectName"], "ppm");
}

/// The ledger and the card follow-up do not know which provider the manager chat runs on: a turn that ends the same way
/// files the same card whichever one it was (a Claude manager's session id and a Codex thread's alike).
#[tokio::test]
async fn a_claude_and_a_codex_manager_get_the_same_card() {
    let mut filed = Vec::new();
    for (session, provider) in [("claude-session", "claude"), ("019b0c1e-codex-thread", "codex")] {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('ppm','/p',0)", []).unwrap();
        db.execute("INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES('/p','/p',?1,?2,'user',1)", params![session, provider]).unwrap();
        db.execute(
            "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('old','done','/p',?1,'Build report','b','{}','answered',1,1)",
            [session],
        )
        .unwrap();
        requests::create(&db, "old", "r1", session, &json!({"channel":"ppm"}), "Why?", 10).unwrap();
        let result = FollowupResult {
            card_id: "old".into(),
            client_message_id: Some("r1".into()),
            origin: Origin::Ppm,
            session_id: session.into(),
            text: "Re-ran it: green.".into(),
            stopped: false,
            error: None,
            overflow: false,
            new_cards: Vec::new(),
            replied_at: 10,
            reply: None,
        };
        assert!(turn_ended(&s, &result).is_some(), "{provider}");
        assert!(turn_ended(&s, &result).is_none(), "{provider}: a second delivery of the same end files nothing");
        let cards: Vec<(String, String, String)> = db
            .prepare("SELECT kind,title,body FROM assistant_cards WHERE id!='old'")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(cards.len(), 1, "{provider}");
        filed.push(cards.into_iter().next().unwrap());
    }
    assert_eq!(filed[0], filed[1]);
    assert_eq!(filed[0].1, "Re-ran it: green");
}

#[test]
fn an_acknowledgement_gets_its_card_and_the_real_result_later_gets_another() {
    let db = card_store::memory_db();
    card(&db, "old", "done", "Build report", json!({}));
    reply(&db, "old", "r1", json!({"channel":"ppm"}));
    // The turn ended on "on it": the ledger keeps the reply pending, and the user is still told something came back.
    requests::answer(&db, "old", "r1", "On it.", "progress", None, 20).unwrap();
    let request = requests::get(&db, "old", "r1").unwrap().unwrap();
    let first = settle_in(&db, &request, &[], Some(&text("On it.")), "turn", &scrub, 100).unwrap().filed.expect("a card");
    assert_eq!(first["body"], "On it.");
    assert!(requests::get(&db, "old", "r1").unwrap().unwrap()["resultCard"].is_null(), "still waiting for the real result");
    requests::answer(&db, "old", "r1", "Fixed and deployed.", "result", None, 30).unwrap();
    let request = requests::get(&db, "old", "r1").unwrap().unwrap();
    let second = settle_in(&db, &request, &[], Some(&text("Fixed and deployed.")), "revision:1", &scrub, 110).unwrap().filed.expect("the result gets its own card");
    assert_eq!(second["body"], "Fixed and deployed.");
    assert_eq!(filed_cards(&db), 2);
}
#[test]
fn a_reply_that_already_has_its_result_points_at_the_card_filed_for_it() {
    let db = card_store::memory_db();
    card(&db, "old", "done", "Build report", json!({}));
    reply(&db, "old", "r1", json!({"channel":"ppm"}));
    requests::answer(&db, "old", "r1", "Re-ran it: green.", "result", None, 20).unwrap();
    let request = requests::get(&db, "old", "r1").unwrap().unwrap();
    let filed = settle_in(&db, &request, &[], Some(&text("Re-ran it: green.")), "turn", &scrub, 100).unwrap().filed.unwrap();
    // The notice about the result then goes out as that card, not as a second message.
    assert_eq!(requests::get(&db, "old", "r1").unwrap().unwrap()["resultCard"], filed["id"]);
}
