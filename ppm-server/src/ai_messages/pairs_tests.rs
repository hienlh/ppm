//! The loop guard's rules (`pairs.rs`): only answers back and forth on the same thing count; reports one way, messages on
//! another task, PPM's own passes and late answers do not; a real loop is still paused; the user, the card's button or
//! the time the user set reopens it; a held message lands on the card.
use super::super::pair_pause::{pause_text, reopen_card, resumed_note};
use super::*;
use serde_json::json;

fn db() -> Connection {
    let db = crate::assistant::card_store::memory_db();
    db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT);").unwrap();
    db
}

const L: Limits = Limits { cap: 8, cap_assistant: 16, reopen_minutes: 60 };
const MIN: i64 = 60_000;

/// `n` messages alternating between m1 and m2, one minute apart from `start`; true when one of them paused the pair.
fn ping_pong(db: &Connection, n: i64, start: i64, subject: Option<&str>) -> bool {
    let mut paused = false;
    for i in 0..n {
        let (from, to) = if i % 2 == 0 { ("m1", "m2") } else { ("m2", "m1") };
        paused |= count_with(db, from, to, subject, start + i * MIN, L).unwrap();
    }
    paused
}

#[test]
fn a_real_loop_is_still_paused_after_eight_answers() {
    let db = db();
    assert!(!ping_pong(&db, 8, 0, None), "the first message and seven answers are under the cap");
    assert!(!is_paused(&db, "m1", "m2", 8 * MIN).unwrap());
    assert!(count_with(&db, "m1", "m2", None, 8 * MIN, L).unwrap(), "the eighth answer pauses the pair");
    assert!(is_paused(&db, "m2", "m1", 9 * MIN).unwrap());
    assert!(!count_with(&db, "m2", "m1", None, 9 * MIN, L).unwrap(), "already paused: no second card");
}

#[test]
fn reports_one_way_never_count() {
    let db = db();
    for i in 0..50 {
        assert!(!count_with(&db, "nx", "ppm", None, i * MIN, L).unwrap(), "report {i}");
    }
    let n: i64 = db.query_row("SELECT consecutive FROM ai_message_pairs", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "fifty reports in a row are no back-and-forth");
    // A report between answers neither adds nor resets.
    ping_pong(&db, 3, 100 * MIN, None);
    count_with(&db, "m1", "m2", None, 103 * MIN, L).unwrap();
    count_with(&db, "m1", "m2", None, 104 * MIN, L).unwrap();
    let n: i64 = db.query_row("SELECT consecutive FROM ai_message_pairs WHERE pair_key='m1|m2'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 2, "two answers counted, the extra messages one way left it there");
}

#[test]
fn another_task_or_a_late_answer_starts_again() {
    let db = db();
    ping_pong(&db, 6, 0, Some("task:ppm/504"));
    count_with(&db, "m1", "m2", Some("task:ppm/507"), 6 * MIN, L).unwrap();
    let n: i64 = db.query_row("SELECT consecutive FROM ai_message_pairs", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "a message on another task is not an answer");
    ping_pong(&db, 5, 10 * MIN, None);
    count_with(&db, "m2", "m1", None, 14 * MIN + REPLY_WINDOW_MS + 1, L).unwrap();
    let n: i64 = db.query_row("SELECT consecutive FROM ai_message_pairs", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "an answer after the reply window starts a new conversation");
    // One side naming a task and the other naming nothing is still the same conversation.
    count_with(&db, "m1", "m2", Some("task:ppm/504"), 100 * MIN, L).unwrap();
    count_with(&db, "m2", "m1", None, 101 * MIN, L).unwrap();
    let n: i64 = db.query_row("SELECT consecutive FROM ai_message_pairs", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}

#[test]
fn a_pair_with_the_assistant_has_its_own_cap() {
    let db = db();
    let mut paused_at = None;
    for i in 0..20 {
        let (from, to) = if i % 2 == 0 { ("m1", ASSISTANT) } else { (ASSISTANT, "m1") };
        if count_with(&db, from, to, None, i * MIN, L).unwrap() {
            paused_at.get_or_insert(i);
        }
    }
    assert_eq!(paused_at, Some(16), "the sixteenth answer, not the eighth");
}

#[test]
fn ppm_own_passes_do_not_count_and_subjects_read_task_then_card() {
    assert!(!counts_via("route_failed") && !counts_via("auto") && !counts_via("blocked_card"));
    assert!(counts_via("tool") && counts_via("forward") && counts_via("route"));
    assert_eq!(subject(Some(&json!({"task": " PPM/504 ", "card": "c1"}))).as_deref(), Some("task:ppm/504"));
    assert_eq!(subject(Some(&json!({"card": "c1"}))).as_deref(), Some("card:c1"));
    assert_eq!(subject(Some(&json!({"chat": "x"}))), None);
    assert_eq!(subject(None), None);
}

#[test]
fn the_pause_lifts_by_itself_after_the_time_set_and_never_with_zero() {
    let db = db();
    ping_pong(&db, 9, 0, None);
    assert!(is_paused(&db, "m1", "m2", 9 * MIN).unwrap());
    assert!(!is_paused(&db, "m1", "m2", 8 * MIN + 60 * MIN).unwrap(), "60 minutes (the default) after it paused");
    db.execute("INSERT INTO settings(key,value) VALUES('assistant',?1)", [json!({REOPEN_KEY: 0}).to_string()]).unwrap();
    assert!(is_paused(&db, "m1", "m2", 8 * MIN + 600 * MIN).unwrap(), "0: only the user reopens it");
}

#[test]
fn settings_read_clamped_and_loosening_is_judged() {
    assert_eq!(limits(&json!({})), Limits { cap: 8, cap_assistant: 16, reopen_minutes: 60 });
    assert_eq!(limits(&json!({CAP_KEY: 2, CAP_ASSISTANT_KEY: 99, REOPEN_KEY: 5000})), Limits { cap: CAP_MIN, cap_assistant: CAP_MAX, reopen_minutes: REOPEN_MAX });
    assert_eq!(cap(&json!({CAP_KEY: 9.5})), CAP_DEFAULT);
    assert!(cap_raised(&json!(8), &json!(12)) && !cap_raised(&json!(8), &json!(6)));
    assert!(reopen_loosened(&json!(0), &json!(30)), "from only-the-user to a time");
    assert!(reopen_loosened(&json!(60), &json!(30)), "a shorter time");
    assert!(!reopen_loosened(&json!(60), &json!(120)) && !reopen_loosened(&json!(60), &json!(0)), "longer, or only the user, is tighter");
}

#[test]
fn a_user_message_resets_every_pair_of_that_chat() {
    let db = db();
    ping_pong(&db, 9, 0, None);
    db.execute("UPDATE ai_message_pairs SET card_id='c1'", []).unwrap();
    assert_eq!(user_wrote(&db, &["m2"]).unwrap(), vec!["c1".to_owned()]);
    assert!(!is_paused(&db, "m1", "m2", 10 * MIN).unwrap());
    assert!(!ping_pong(&db, 8, 20 * MIN, None), "counting starts again from 0");
}

fn pause_card(db: &Connection) -> String {
    let id = "11111111-2222-4333-8444-555555555555";
    let payload = json!({"aiPair": {"key": "m1|m2", "a": "m1", "b": "m2", "aTitle": "QL PPM", "bTitle": "QL Pex", "held": []}});
    db.execute(
        "INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,outbound,created_at,updated_at) VALUES(?1,'budget','t','b',?2,'open','pending',1,1)",
        params![id, payload.to_string()],
    )
    .unwrap();
    db.execute("UPDATE ai_message_pairs SET card_id=?1", [id]).unwrap();
    id.to_owned()
}

#[test]
fn a_held_message_lands_on_the_card_cut_and_capped() {
    let db = db();
    ping_pong(&db, 9, 0, None);
    let id = pause_card(&db);
    let long = "x".repeat(HELD_CHARS + 50);
    assert_eq!(hold(&db, "m2", "m1", "s-pex", "Pex", "QL Pex", &long, 5).unwrap().as_deref(), Some(id.as_str()));
    assert_eq!(hold(&db, "m2", "m1", "s-pex", "Pex", "QL Pex", &long, 6).unwrap(), None, "a retry of the same words is held once");
    for i in 0..HELD_MAX + 2 {
        hold(&db, "m1", "m2", "s-ppm", "ppm", "QL PPM", &format!("msg {i}"), 6).unwrap();
    }
    let payload: String = db.query_row("SELECT payload_json FROM assistant_cards", [], |r| r.get(0)).unwrap();
    let p: Value = serde_json::from_str(&payload).unwrap();
    let held = p["aiPair"]["held"].as_array().unwrap();
    assert_eq!(held.len(), HELD_MAX);
    assert_eq!(held[0]["from"], "s-pex");
    assert_eq!(held[0]["text"].as_str().unwrap().chars().count(), HELD_CHARS + 1, "cut, with an ellipsis");
    assert_eq!(p["aiPair"]["heldMore"], 3);
    assert_eq!(hold(&db, "a", "b", "s", "p", "t", "x", 1).unwrap(), None, "a pair with no card holds nothing");
}

#[test]
fn the_button_reopens_the_pair_and_resolves_the_card_once() {
    let mut db = db();
    ping_pong(&db, 9, 0, None);
    let id = pause_card(&db);
    hold(&db, "m2", "m1", "s-pex", "Pex", "QL Pex", "done with S59", 5).unwrap();
    let answer = json!({"by": "user", "channel": "telegram", "at": 7, "note": RESUME_LABEL});
    let (card, _, held) = reopen_card(&mut db, &id, &answer, 7).unwrap().expect("an open pause card");
    assert_eq!(card["status"], "resolved");
    assert_eq!(held.len(), 1);
    assert!(!is_paused(&db, "m1", "m2", 8).unwrap());
    let n: i64 = db.query_row("SELECT consecutive FROM ai_message_pairs", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
    assert!(reopen_card(&mut db, &id, &answer, 8).unwrap().is_none(), "a second press finds no open card");
}

#[test]
fn the_card_and_the_note_say_it_plainly() {
    let (title, body) = pause_text("QL PPM", "PPM Assistant", 16, 60);
    assert_eq!(title, "PPM paused QL PPM and PPM Assistant: they kept answering each other");
    assert!(body.contains("16 times in a row") && body.contains(RESUME_LABEL) && body.contains("after 60 minutes"), "{body}");
    assert!(!pause_text("a", "b", 8, 0).1.contains("by itself"), "no time set: no promise");
    assert!(!RESUME_LABEL.to_lowercase().contains("continue"));
    let h = json!({"text": "release S59 done"});
    let note = resumed_note("QL PPM", true, &[&h]);
    assert!(note.starts_with("[PPM] The user let you keep talking with \"QL PPM\"") && note.contains("\"release S59 done\""), "{note}");
}
