use super::labels::{classify, fallback_label};
use super::*;
use crate::assistant::card_store::memory_db;

fn at(iso: &str) -> i64 {
    iso.parse::<jiff::Timestamp>().unwrap().as_millisecond()
}

/// Monday 2026-12-28, 09:00 in Saigon (ISO week 2026-W53).
fn monday() -> i64 {
    at("2026-12-28T02:00:00Z")
}

fn db(on: bool) -> Connection {
    let db = memory_db();
    // `memory_db` declares projects as (name, path).
    db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL); INSERT INTO projects VALUES('alpha','/a'),('beta','/b');").unwrap();
    let settings = json!({"card_weekly_stats": on, "timezone": "Asia/Saigon"}).to_string();
    db.execute("INSERT INTO settings(key,value) VALUES('assistant',?1)", [settings]).unwrap();
    db
}

fn card(db: &Connection, id: &str, project: &str, status: &str, created: i64, payload: Value, answer: Option<Value>) {
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,title,status,payload_json,answer_json,created_at,updated_at)
         VALUES(?1,'needs_decision',?2,?1,?3,?4,?5,?6,?6)",
        params![id, project, status, payload.to_string(), answer.map(|a| a.to_string()), created],
    )
    .unwrap();
}

fn reply(db: &Connection, id: &str, card: &str, text: &str, created: i64) {
    db.execute(
        "INSERT INTO assistant_card_replies(id,card_id,session_id,origin_json,reply,created_at,updated_at,due_at)
         VALUES(?1,?2,'s','{}',?3,?4,?4,?4)",
        params![id, card, text, created],
    )
    .unwrap();
}

/// Six cards: a fast button press, a typed OK, a re-ask, one left unanswered, and two more on that one's task where the
/// newer replaced the older.
fn six_cards(db: &Connection, now: i64) {
    let t = now - 2 * DAY_MS;
    let task = |id: &str| json!({"aboutTask": {"taskId": id}});
    let pressed = json!({"by": "user", "at": t + 5 * 60_000, "choice": {"id": "a", "label": "A"}});
    card(db, "pressed", "/a", "answered", t, task("T2"), Some(pressed));
    card(db, "typed-ok", "/a", "open", t, json!({}), None);
    reply(db, "r1", "typed-ok", "ok", t + 10 * 60_000);
    card(db, "reasked", "/b", "open", t, json!({}), None);
    reply(db, "r2", "reasked", "OMV là gì?", t + 2 * 60 * 60_000);
    card(db, "ignored", "/a", "open", t, task("T1"), None);
    let withdrawn = json!({"by": "ppm", "withdrawn": {"reason": "replaced"}});
    card(db, "replaced", "/a", "dismissed", t, task("T1"), Some(withdrawn));
    let newer = json!({"aboutTask": {"taskId": "T1"}, "supersedes": ["replaced"]});
    card(db, "newer", "/a", "open", now - 60 * 60_000, newer, None);
}

#[test]
fn figures_overall_and_per_project() {
    let db = db(true);
    let now = monday();
    six_cards(&db, now);
    let sample = load(&db, now).unwrap();
    let labels: Vec<Label> = sample.replies.iter().map(|r| if r.text == "ok" { Label::Decide } else { Label::Explain }).collect();
    let entry = measure("2026-W53", &sample, &labels, false, now);
    let all = &entry["overall"];
    assert_eq!(all["cards"], 6);
    assert_eq!(all["answered"], 3);
    assert_eq!(all["reasksPer100"], 33.3);
    assert_eq!(all["fastPct"], 66.7);
    assert_eq!(all["tasks3Pct"], 50.0);
    assert_eq!(all["unansweredPct"], 33.3);
    assert_eq!(all["explainPer100"], 33.3);
    assert_eq!(entry["projects"]["beta"]["reasksPer100"], 100.0);
    assert_eq!(entry["projects"]["alpha"]["reasksPer100"], 0.0);
    assert!(entry["projects"]["beta"]["tasks3Pct"].is_null());
}

#[test]
fn due_once_a_week_from_monday_morning() {
    let db = db(true);
    // Monday 04:00 and 05:30 in Saigon.
    assert_eq!(due_week(&db, at("2026-12-27T21:00:00Z")).unwrap(), None);
    assert_eq!(due_week(&db, at("2026-12-27T22:30:00Z")).unwrap().as_deref(), Some("2026-W53"));
    // A PPM that was off on Monday catches up, even before 05:00 on the next day.
    assert_eq!(due_week(&db, at("2026-12-28T18:00:00Z")).unwrap().as_deref(), Some("2026-W53"));
    save(&db, json!({"week": "2026-W53"})).unwrap();
    assert_eq!(due_week(&db, monday()).unwrap(), None);
    assert_eq!(due_week(&db, at("2027-01-04T02:00:00Z")).unwrap().as_deref(), Some("2027-W01"));
}

#[test]
fn run_time_is_ahead_of_an_early_digest() {
    assert_eq!(monday_run_time(&json!({})), "05:00");
    assert_eq!(monday_run_time(&json!({"digest": {"time": "05:30"}})), "04:30");
    assert_eq!(monday_run_time(&json!({"digest": {"time": "00:15"}})), "00:00");
}

#[test]
fn history_keeps_the_last_twenty_six_weeks() {
    let db = db(true);
    for n in 1..=30 {
        save(&db, json!({"week": format!("2026-W{n:02}")})).unwrap();
    }
    save(&db, json!({"week": "2026-W30", "estimated": true})).unwrap();
    let history = state(&db).unwrap()["history"].as_array().unwrap().clone();
    assert_eq!(history.len(), HISTORY_MAX);
    assert_eq!(history[0]["week"], "2026-W05");
    assert_eq!(latest(&db).unwrap()["estimated"], true);
}

#[test]
fn nothing_runs_while_the_setting_is_off() {
    let db = db(false);
    six_cards(&db, monday());
    assert!(prepare(&db, monday()).unwrap().is_none());
    save(&db, json!({"week": "2026-W53", "overall": {"reasksPer100": 19.0}})).unwrap();
    assert_eq!(digest_line(&db, "2026-12-28"), None);
}

#[tokio::test]
async fn labels_come_from_haiku_and_guesses_mark_the_week_estimated() {
    let db = db(true);
    six_cards(&db, monday());
    let replies = load(&db, monday()).unwrap().replies;
    let answer = r#"{"labels":[{"n":1,"label":"decide"},{"n":2,"label":"missing"}]}"#;
    let (labels, estimated) = classify(&replies, |_| async move { Ok(answer.to_owned()) }).await;
    assert_eq!(labels, vec![Label::Decide, Label::Missing]);
    assert!(!estimated);
    let (labels, estimated) = classify(&replies, |_| async { Err("no account".to_owned()) }).await;
    assert_eq!(labels, vec![Label::Decide, Label::Explain]);
    assert!(estimated);
    let partial = r#"{"labels":[{"n":1,"label":"decide"},{"n":2,"label":"nonsense"},{"n":9,"label":"other"}]}"#;
    let (_, estimated) = classify(&replies, |_| async move { Ok(partial.to_owned()) }).await;
    assert!(estimated);
}

#[test]
fn phrases_stand_in_for_haiku() {
    assert_eq!(fallback_label("cái này nghĩa là gì"), Label::Explain);
    assert_eq!(fallback_label("Không phải, anh nói rồi"), Label::Correct);
    assert_eq!(fallback_label("tốn bao nhiêu?"), Label::Missing);
    assert_eq!(fallback_label("OK làm đi"), Label::Decide);
    assert_eq!(fallback_label("tuần sau anh xem lại cái giao diện nhé"), Label::Other);
}

#[test]
fn mondays_digest_carries_one_line() {
    let db = db(true);
    save(&db, json!({"week": "2026-W52", "overall": {"reasksPer100": 24.0}})).unwrap();
    save(&db, json!({"week": "2026-W53", "estimated": false,
        "overall": {"reasksPer100": 19.2, "fastPct": 51.6},
        "projects": {"nxsys": {"answered": 20, "reasksPer100": 25.0}, "ppm": {"answered": 30, "reasksPer100": 10.0},
                     "tiny": {"answered": 1, "reasksPer100": 100.0}}}))
    .unwrap();
    let mut digest = json!({"payload": {"date": "2026-12-28", "projects": []}});
    add_to_digest(&db, &mut digest);
    assert_eq!(
        digest["payload"]["cardStats"]["line"],
        "Cards last week: re-asks 19/100 (was 24), decided within 15 min 52%, worst project: nxsys 25."
    );
    assert_eq!(digest["payload"]["projects"], json!([]), "not counted as a project");
    assert_eq!(digest_line(&db, "2026-12-29"), None, "only Monday's digest");
    assert_eq!(digest_line(&db, "2027-01-04"), None, "a week not measured yet says nothing");
}
