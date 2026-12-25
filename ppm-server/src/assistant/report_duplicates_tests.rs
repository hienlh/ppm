use super::*;

/// The clock the guard is given: the real one, because the refusal counts are shared with the button check's, which
/// forgets entries by their age against its own clock.
fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

fn card(id: &str, kind: &str, title: &str, payload: Value) -> Value {
    json!({"id": id, "kind": kind, "title": title, "status": "open", "answer": null, "createdAt": 1_000, "sessionId": "mgr", "payload": payload})
}

fn new<'a>(class: &'static str, title: &'a str) -> NewCard<'a> {
    NewCard { class, title, task: None, chat: None }
}

fn db() -> (tempfile::TempDir, crate::storage::Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::storage::open(dir.path()).unwrap();
    (dir, db)
}

fn caller(session: &str) -> ManagerRow {
    ManagerRow { session_id: session.into(), project_key: "/p".into(), project_path: "/p".into(), project_name: "demo".into() }
}

/// Files a card straight into the table, as a manager's earlier report (or something else's) left it.
fn put(db: &Connection, id: &str, kind: &str, title: &str, payload: Value, status: &str, answer: Option<&str>, project: &str, created: i64) {
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,answer_json,wake,created_at,updated_at)
         VALUES(?1,?2,?3,'mgr',?4,'body',?5,?6,?7,'none',?8,?8)",
        rusqlite::params![id, kind, project, title, payload.to_string(), status, answer, created],
    )
    .unwrap();
}

fn open_card(db: &Connection, id: &str, kind: &str, title: &str, payload: Value) {
    put(db, id, kind, title, payload, "open", None, "/p", 1_000);
}

fn request<'a>(kind: &'a str, title: &'a str) -> Request<'a> {
    Request { except: None, kind, title, task: None, chat: None, supersedes: &[], distinct_reason: None, now: now_ms() }
}

fn refused(v: Verdict) -> String {
    match v {
        Verdict::Refuse(text) => text,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

// ----- the match rules -------------------------------------------------------------------------------------------

#[test]
fn the_same_task_matches_whatever_the_words_say() {
    let task = json!({"taskId": "t1", "ref": "ppm/76"});
    let n = NewCard { class: "decision", title: "Completely different words", task: Some(&task), chat: None };
    let other = card("c1", "needs_decision", "Nothing alike here", json!({"aboutTask": {"taskId": "t1"}}));
    assert_eq!(related(&n, &other, 0.25), Some(Why::Task("ppm/76".into())));
    let elsewhere = card("c2", "needs_decision", "Nothing alike here", json!({"aboutTask": {"taskId": "t2"}}));
    assert_eq!(related(&n, &elsewhere, 0.25), None, "another task is not a match");
    assert_eq!(related(&new("decision", "Completely different words"), &other, 0.25), None, "a card naming no task matches no task");
}

#[test]
fn the_same_chat_matches_and_another_chat_does_not() {
    let n = NewCard { class: "decision", title: "Unrelated words", task: None, chat: Some("sess-1") };
    assert_eq!(related(&n, &card("c1", "urgent", "Other title", json!({"aboutChat": {"sessionId": "sess-1"}})), 0.25), Some(Why::Chat));
    assert_eq!(related(&n, &card("c2", "urgent", "Other title", json!({"aboutChat": {"sessionId": "sess-2"}})), 0.25), None);
}

#[test]
fn a_ticket_or_pr_both_titles_name_is_a_match() {
    for (a, b, token) in [
        ("NX-6607: case ready", "Next step for NX-6607", "nx-6607"),
        ("Merge owner/repo#12 now", "owner/repo#12 is green", "owner/repo#12"),
        ("ppm/165: decide the scope", "Scope of ppm/165", "ppm/165"),
        ("Sentry #206: token still live", "Draft for #206", "#206"),
    ] {
        let other = card("c1", "needs_decision", b, json!({}));
        assert_eq!(related(&new("decision", a), &other, 0.25), Some(Why::Ticket(token.into())), "{a} / {b}");
    }
    assert_eq!(tickets("Meeting 6/7 and 12/16 notes (6/7)"), BTreeSet::new(), "dates and fractions are not tickets");
}

#[test]
fn titles_naming_different_tickets_never_match_on_words() {
    // Seven shared words, but two matters: the veto is what stops a copy-pasted layout from reading as a duplicate.
    let a = "NX-6607 case review needed from payroll";
    let b = "Yoti (NX-6821): case review needed from payroll";
    let other = card("c1", "needs_decision", b, json!({}));
    assert_eq!(related(&new("decision", a), &other, 0.15), None);
    // The same words with the ticket on one side only still match.
    let bare = card("c2", "needs_decision", "Case review needed from payroll", json!({}));
    assert!(matches!(related(&new("decision", a), &bare, 0.25), Some(Why::Title(_))));
}

#[test]
fn titles_match_on_two_shared_words_and_the_threshold() {
    let other = card("c1", "needs_decision", "Merge the two PRs for the release", json!({}));
    let n = new("decision", "Merge both PRs for the release today");
    // {merge, prs, release} of {merge, two, prs, release, both, today}: half.
    assert_eq!(related(&n, &other, 0.25), Some(Why::Title(50)));
    assert_eq!(related(&n, &other, 0.50), Some(Why::Title(50)));
    assert_eq!(related(&n, &other, 0.60), None, "above the share, no match");
    // Vietnamese titles compare the same way.
    let vi = card("c2", "needs_decision", "Duyệt PR bảo mật Sentry giúp", json!({}));
    assert!(matches!(related(&new("decision", "Cần anh duyệt PR bảo mật Sentry"), &vi, 0.25), Some(Why::Title(p)) if p >= 80));
}

#[test]
fn one_shared_word_is_never_enough_even_at_the_lowest_threshold() {
    // Two reminder cards that start with the same label are two matters.
    let a = card("c1", "needs_decision", "NHẮC: thẻ bảo mật quá hạn", json!({}));
    assert_eq!(related(&new("decision", "NHẮC: Tuyết hỏi về billing"), &a, 0.15), None);
    // Two shared words among many do not reach the share either.
    let b = card("c2", "needs_decision", "alpha beta gamma delta epsilon zeta eta theta", json!({}));
    assert_eq!(related(&new("decision", "alpha beta iota kappa lambda mu nu xi"), &b, 0.25), None);
}

#[test]
fn only_cards_of_the_same_class_are_compared() {
    let task = json!({"taskId": "t1", "ref": "ppm/76"});
    let decision = card("c1", "needs_decision", "Merge #12?", json!({"aboutTask": {"taskId": "t1"}}));
    let urgent = card("c2", "urgent", "Merge #12 now", json!({"aboutTask": {"taskId": "t1"}}));
    let report = card("c3", "done", "Merged #12", json!({"aboutTask": {"taskId": "t1"}}));
    let cards = [decision, urgent, report];
    let as_decision = NewCard { class: "decision", title: "x", task: Some(&task), chat: None };
    let found = find_related(&cards, &as_decision, 0.25);
    let ids: Vec<&str> = found.iter().map(|r| r.card["id"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&"c1") && ids.contains(&"c2"), "needs_decision and urgent are one class: {ids:?}");
    let as_report = NewCard { class: "report", title: "x", task: Some(&task), chat: None };
    let found = find_related(&cards, &as_report, 0.25);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].card["id"], "c3", "a done report is not a copy of a pending decision");
    assert_eq!(class_of("digest"), None);
    assert_eq!(class_of("approval"), None);
}

#[test]
fn the_strongest_reason_comes_first_and_the_newest_among_equals() {
    let task = json!({"taskId": "t1", "ref": "ppm/76"});
    let mut older = card("older", "needs_decision", "Merge the release PRs", json!({}));
    older["createdAt"] = json!(100);
    let mut newer = card("newer", "needs_decision", "Merge the release PRs", json!({}));
    newer["createdAt"] = json!(200);
    let by_task = card("by-task", "needs_decision", "Zzz", json!({"aboutTask": {"taskId": "t1"}}));
    let cards = [older, newer, by_task];
    let n = NewCard { class: "decision", title: "Merge the release PRs today", task: Some(&task), chat: None };
    let ids: Vec<String> = find_related(&cards, &n, 0.25).iter().map(|r| r.card["id"].as_str().unwrap().to_owned()).collect();
    assert_eq!(ids, ["by-task", "newer", "older"]);
}

#[test]
fn what_a_new_card_is_never_compared_with() {
    let base = card("c1", "needs_decision", "Merge the release PRs", json!({}));
    assert!(is_candidate(&base));
    let mut answered = base.clone();
    answered["answer"] = json!({"by": "user", "at": 1});
    assert!(!is_candidate(&answered), "a card the user answered is not waiting");
    let mut closed = base.clone();
    closed["status"] = json!("answered");
    assert!(!is_candidate(&closed), "ppm/364: the card a reply answered is closed, so its answer card is not held against it");
    assert!(!is_candidate(&card("c2", "needs_decision", "Merge the release PRs", json!({"byAssistant": true}))), "the Assistant's own card");
    assert!(!is_candidate(&card("c3", "needs_decision", "Merge the release PRs", json!({"filedByPpm": true, "replyTo": {"cardId": "x", "replyId": "r"}}))), "an answer card PPM filed");
    for answer_card in [json!({"replyTo": {"cardId": "x", "replyId": "r"}}), json!({"answersCard": "x"})] {
        assert!(!is_candidate(&card("c4", "needs_decision", "Merge the release PRs", answer_card.clone())), "the manager's answer to a reply: {answer_card}");
    }
}

#[test]
fn the_settings_read_as_a_switch_and_a_bounded_percent() {
    assert!(enabled(&json!({})));
    assert!(enabled(&Value::Null));
    assert!(!enabled(&json!({"duplicate_card_guard": false})));
    assert_eq!(title_threshold(&json!({})), 0.25);
    assert_eq!(title_threshold(&json!({"duplicate_title_percent": 40})), 0.40);
    assert_eq!(title_threshold(&json!({"duplicate_title_percent": 15})), 0.15);
    assert_eq!(title_threshold(&json!({"duplicate_title_percent": 60})), 0.60);
    for out_of_range in [json!(14), json!(61), json!(100), json!(0), json!("40"), json!(25.5)] {
        assert_eq!(title_threshold(&json!({"duplicate_title_percent": out_of_range})), 0.25, "{out_of_range}");
    }
}

// ----- evaluate: the verdict against a real table ----------------------------------------------------------------

const OLD: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const OLD_TITLE: &str = "Merge the two PRs for the release";
const NEW_TITLE: &str = "Merge both PRs for the release today";

#[test]
fn a_card_that_looks_like_an_open_one_is_refused_until_it_says_what_it_is_to_it() {
    let (_dir, db) = db();
    open_card(&db, OLD, "needs_decision", OLD_TITLE, json!({}));
    let me = caller("mgr-says");

    let text = refused(evaluate(&db, &me, &json!({}), &request("needs_decision", NEW_TITLE)).unwrap());
    assert!(text.starts_with("Not filed: this card looks like another of your cards"), "{text}");
    assert!(text.contains("- aaaaaaaa [needs_decision] \"Merge the two PRs for the release\""), "{text}");
    assert!(text.contains("titles 50% alike"), "{text}");
    for fix in ["`supersedes: \"aaaaaaaa\"`", "`update: \"aaaaaaaa\"`", "`distinct: true`", "`distinct_reason` (12 to 200 characters)"] {
        assert!(text.contains(fix), "{fix} in {text}");
    }

    // supersedes the card: filed, nothing stored on it.
    let mut r = request("needs_decision", NEW_TITLE);
    let sup = ["aaaaaaaa".to_owned()];
    r.supersedes = &sup;
    assert_eq!(evaluate(&db, &me, &json!({}), &r).unwrap(), Verdict::Pass { note: None, check: None });

    // distinct with a reason: filed, and what was said is kept for the Assistant.
    let mut r = request("needs_decision", NEW_TITLE);
    r.distinct_reason = Some("The docs PRs, not the release ones");
    let Verdict::Pass { note: None, check: Some(check) } = evaluate(&db, &me, &json!({}), &r).unwrap() else { panic!("distinct files it") };
    assert_eq!(check["distinctReason"], "The docs PRs, not the release ones");
    assert_eq!(check["matches"][0]["id"], OLD);
    assert_eq!(check["matches"][0]["why"], "titles 50% alike");
}

#[test]
fn a_supersedes_that_names_none_of_the_related_cards_is_refused() {
    let (_dir, db) = db();
    open_card(&db, OLD, "needs_decision", OLD_TITLE, json!({}));
    open_card(&db, "bbbbbbbb-0000-4000-8000-000000000002", "needs_decision", "Pay the Hetzner invoice", json!({}));
    let mut r = request("needs_decision", NEW_TITLE);
    let sup = ["bbbbbbbb".to_owned()];
    r.supersedes = &sup;
    let text = refused(evaluate(&db, &caller("mgr-unrelated"), &json!({}), &r).unwrap());
    assert!(text.starts_with("Not filed: `supersedes` names none of the cards this one looks like"), "{text}");
    assert!(text.contains("aaaaaaaa"), "{text}");
    assert!(!text.contains("bbbbbbbb"), "the unrelated card is not offered");
}

#[test]
fn related_cards_the_supersedes_does_not_cover_are_told_not_refused() {
    let (_dir, db) = db();
    open_card(&db, OLD, "needs_decision", OLD_TITLE, json!({}));
    open_card(&db, "cccccccc-0000-4000-8000-000000000003", "urgent", "Merge both PRs for the release now", json!({}));
    let mut r = request("needs_decision", NEW_TITLE);
    let sup = ["aaaaaaaa".to_owned()];
    r.supersedes = &sup;
    let Verdict::Pass { note: Some(note), check: None } = evaluate(&db, &caller("mgr-partial"), &json!({}), &r).unwrap() else { panic!("passes with a note") };
    assert!(note.contains("cccccccc") && note.contains("report_withdraw"), "{note}");
    assert!(!note.contains("aaaaaaaa"), "the covered one is not listed again");
}

#[test]
fn the_third_identical_refusal_is_filed_with_a_note_so_no_decision_is_held_back() {
    let (_dir, db) = db();
    open_card(&db, OLD, "needs_decision", OLD_TITLE, json!({}));
    let me = caller("mgr-stubborn");
    for _ in 0..PASS_AFTER_REFUSALS {
        refused(evaluate(&db, &me, &json!({}), &request("needs_decision", NEW_TITLE)).unwrap());
    }
    let Verdict::Pass { note: Some(note), check: Some(check) } = evaluate(&db, &me, &json!({}), &request("needs_decision", NEW_TITLE)).unwrap() else {
        panic!("the third try is filed")
    };
    assert!(note.contains("already refused it 2 times") && note.contains("aaaaaaaa"), "{note}");
    assert_eq!(check["overridden"], true);
    // The count started again.
    refused(evaluate(&db, &me, &json!({}), &request("needs_decision", NEW_TITLE)).unwrap());
    // Another manager's refusals are its own.
    refused(evaluate(&db, &caller("mgr-other"), &json!({}), &request("needs_decision", NEW_TITLE)).unwrap());
}

#[test]
fn the_guard_off_or_a_higher_threshold_files_the_card() {
    let (_dir, db) = db();
    open_card(&db, OLD, "needs_decision", OLD_TITLE, json!({}));
    let me = caller("mgr-settings");
    let pass = Verdict::Pass { note: None, check: None };
    assert_eq!(evaluate(&db, &me, &json!({"duplicate_card_guard": false}), &request("needs_decision", NEW_TITLE)).unwrap(), pass);
    assert_eq!(evaluate(&db, &me, &json!({"duplicate_title_percent": 60}), &request("needs_decision", NEW_TITLE)).unwrap(), pass, "50% alike is under 60%");
    refused(evaluate(&db, &me, &json!({"duplicate_title_percent": 40}), &request("needs_decision", NEW_TITLE)).unwrap());
}

#[test]
fn digest_and_unknown_kinds_are_never_looked_at() {
    let (_dir, db) = db();
    open_card(&db, OLD, "needs_decision", OLD_TITLE, json!({}));
    let pass = Verdict::Pass { note: None, check: None };
    for kind in ["digest", "approval", "question", "rules_change"] {
        assert_eq!(evaluate(&db, &caller("mgr-kinds"), &json!({}), &request(kind, NEW_TITLE)).unwrap(), pass, "{kind}");
    }
}

#[test]
fn what_is_not_waiting_or_not_the_managers_is_never_a_match() {
    let (_dir, db) = db();
    let me = caller("mgr-exempt");
    let pass = Verdict::Pass { note: None, check: None };
    // ppm/364: the card a reply answered is closed; the manager's answer card carries the same words and still files.
    put(&db, "d1111111-0000-4000-8000-000000000001", "needs_decision", OLD_TITLE, json!({}), "answered", Some(r#"{"by":"user","at":1}"#), "/p", 1_000);
    // Withdrawn and dismissed cards are gone from the user's list.
    put(&db, "d2222222-0000-4000-8000-000000000002", "needs_decision", OLD_TITLE, json!({}), "dismissed", Some(r#"{"by":"manager","at":1,"withdrawn":{"reason":"x"}}"#), "/p", 1_000);
    // The PPM Assistant's own card, and the answer card PPM filed itself for a reply.
    open_card(&db, "d3333333-0000-4000-8000-000000000003", "needs_decision", OLD_TITLE, json!({"byAssistant": true}));
    open_card(&db, "d4444444-0000-4000-8000-000000000004", "needs_decision", OLD_TITLE, json!({"filedByPpm": true, "replyTo": {"cardId": "d1111111", "replyId": "r1"}}));
    // Another project's card.
    put(&db, "d5555555-0000-4000-8000-000000000005", "needs_decision", OLD_TITLE, json!({}), "open", None, "/elsewhere", 1_000);
    // A card with the user's answer already in.
    put(&db, "d6666666-0000-4000-8000-000000000006", "needs_decision", OLD_TITLE, json!({}), "open", Some(r#"{"by":"user","at":1}"#), "/p", 1_000);
    assert_eq!(evaluate(&db, &me, &json!({}), &request("needs_decision", NEW_TITLE)).unwrap(), pass);
}

#[test]
fn a_digest_is_not_a_card_to_compare_and_a_report_is_not_a_decision() {
    let (_dir, db) = db();
    open_card(&db, OLD, "needs_decision", OLD_TITLE, json!({"aboutTask": {"taskId": "t1", "ref": "ppm/76"}}));
    let task = json!({"taskId": "t1", "ref": "ppm/76"});
    let mut done = request("done", OLD_TITLE);
    done.task = Some(&task);
    assert_eq!(evaluate(&db, &caller("mgr-done"), &json!({}), &done).unwrap(), Verdict::Pass { note: None, check: None });
    let mut decision = request("needs_decision", "Entirely different words");
    decision.task = Some(&task);
    let text = refused(evaluate(&db, &caller("mgr-task"), &json!({}), &decision).unwrap());
    assert!(text.contains("same task ppm/76"), "{text}");
}

#[test]
fn the_same_chat_is_refused_through_the_request() {
    let (_dir, db) = db();
    open_card(&db, OLD, "needs_decision", "Unrelated heading", json!({"aboutChat": {"sessionId": "sess-9"}}));
    let mut r = request("urgent", "Something else entirely");
    r.chat = Some("sess-9");
    let text = refused(evaluate(&db, &caller("mgr-chat"), &json!({}), &r).unwrap());
    assert!(text.contains("same chat"), "{text}");
}

#[test]
fn a_refusal_lists_five_cards_and_counts_the_rest() {
    let (_dir, db) = db();
    for n in 1..=7 {
        open_card(&db, &format!("e{n:07}-0000-4000-8000-00000000000{n}"), "needs_decision", &format!("{OLD_TITLE} part {n}"), json!({}));
    }
    let text = refused(evaluate(&db, &caller("mgr-many"), &json!({}), &request("needs_decision", NEW_TITLE)).unwrap());
    assert_eq!(text.lines().filter(|l| l.starts_with("- e")).count(), MATCHES_SHOWN, "{text}");
    assert!(text.contains("…and 2 more."), "{text}");
}
