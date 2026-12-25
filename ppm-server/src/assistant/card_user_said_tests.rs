use super::*;
use crate::assistant::card_store::memory_db;

const DAY: i64 = 24 * 60 * 60_000;
const NOW: i64 = 1_800_000_000_000;

fn db() -> Connection {
    let db = memory_db();
    db.execute_batch("CREATE TABLE tasks(id TEXT PRIMARY KEY, project_key TEXT, number INTEGER, deleted_at INTEGER);").unwrap();
    db.execute("INSERT INTO tasks VALUES('t-508','/nxsys',508,NULL),('t-621','/nxsys',621,NULL),('t-9','/other',508,NULL)", []).unwrap();
    db
}

fn card(db: &Connection, id: &str, project: &str, task: &str, title: &str, status: &str, answer: Option<Value>, at: i64) {
    let payload = json!({"aboutTask": {"taskId": task, "ref": "#0", "title": "t"}});
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,answer_json,created_at,updated_at)
         VALUES(?1,'needs_decision',?2,'mgr',?3,'',?4,?5,?6,?7,?7)",
        params![id, project, title, payload.to_string(), status, answer.map(|a| a.to_string()), at],
    )
    .unwrap();
}

fn reply(db: &Connection, id: &str, card_id: &str, text: &str, at: i64) {
    db.execute(
        "INSERT INTO assistant_card_replies(id,card_id,session_id,origin_json,reply,created_at,updated_at,due_at)
         VALUES(?1,?2,'mgr','{\"channel\":\"ppm\"}',?3,?4,?4,?4)",
        params![id, card_id, text, at],
    )
    .unwrap();
}

#[test]
fn a_task_brings_back_typed_replies_and_presses_newest_first() {
    let db = db();
    card(&db, "c1", "/nxsys", "t-508", "HAL dùng tài khoản nào?", "answered", Some(json!({"by": "user", "at": NOW - 3 * DAY, "choice": {"id": "sub", "label": "Dùng subscription"}})), NOW - 3 * DAY);
    card(&db, "c2", "/nxsys", "t-508", "Thử HAL ghi Zoho: anh gửi email test?", "answered", Some(json!({"by": "user", "at": NOW - DAY})), NOW - DAY - 1);
    reply(&db, "r1", "c2", "E gửi đi, e có cầm outlook của anh rồi mà", NOW - DAY);
    card(&db, "c3", "/nxsys", "t-508", "Merge PR HAL?", "answered", Some(json!({"by": "user", "at": NOW - 2 * 60_000, "ok": true})), NOW - 5 * 60_000);

    let said = lookup(&db, "/nxsys", "t-508", NOW, MANAGER_MAX).unwrap();
    let texts: Vec<&str> = said.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts, ["OK", "E gửi đi, e có cầm outlook của anh rồi mà", "Chose \"Dùng subscription\""]);
    assert!(said[1].correction, "\"rồi mà\" corrects the manager");
    assert!(!said[0].correction && !said[2].correction);

    let note = manager_note(&said, "nxsys/508", NOW).unwrap();
    assert!(note.starts_with("What the user said on earlier cards about nxsys/508 (newest first):"), "{note}");
    assert!(note.contains("- 2 min ago on \"Merge PR HAL?\": \"OK\""), "{note}");
    assert!(note.contains("(a correction): \"E gửi đi"), "{note}");
    assert!(note.contains("save it with memory_write"), "{note}");
    assert!(note.contains("`report_update`"));

    let shown = card_payload(&said).unwrap();
    assert_eq!(shown.as_array().unwrap().len(), 3);
    assert_eq!(shown[0]["text"], "OK");
}

#[test]
fn the_card_shows_at_most_three_and_the_manager_gets_five() {
    let db = db();
    card(&db, "c1", "/nxsys", "t-621", "Yoti: tạo key mới?", "answered", Some(json!({"by": "user", "at": NOW - DAY})), NOW - 2 * DAY);
    for i in 0..7 {
        reply(&db, &format!("r{i}"), "c1", &format!("câu số {i}"), NOW - DAY + i * 60_000);
    }
    let said = lookup(&db, "/nxsys", "t-621", NOW, MANAGER_MAX).unwrap();
    assert_eq!(said.len(), MANAGER_MAX);
    assert_eq!(said[0].text, "câu số 6");
    assert_eq!(card_payload(&said).unwrap().as_array().unwrap().len(), CARD_MAX);
    assert!(!manager_note(&said, "#621", NOW).unwrap().contains("memory_write"), "no correction, no memory nudge");
}

#[test]
fn old_words_other_tasks_and_other_projects_stay_out() {
    let db = db();
    card(&db, "old", "/nxsys", "t-508", "Cũ", "answered", Some(json!({"by": "user", "at": NOW - 15 * DAY, "ok": true})), NOW - 15 * DAY);
    reply(&db, "r-old", "old", "đã quá 14 ngày", NOW - 15 * DAY);
    card(&db, "other-task", "/nxsys", "t-621", "Việc khác", "answered", Some(json!({"by": "user", "at": NOW - DAY, "ok": true})), NOW - DAY);
    card(&db, "other-project", "/other", "t-508", "Project khác", "answered", Some(json!({"by": "user", "at": NOW - DAY, "ok": true})), NOW - DAY);
    card(&db, "open", "/nxsys", "t-508", "Còn chờ", "open", None, NOW - DAY);
    card(&db, "by-ai", "/nxsys", "t-508", "Assistant trả lời", "answered", Some(json!({"by": "assistant", "at": NOW - DAY, "ok": true})), NOW - DAY);
    assert_eq!(lookup(&db, "/nxsys", "t-508", NOW, MANAGER_MAX).unwrap(), Vec::<Said>::new());
}

#[test]
fn a_task_the_user_never_spoke_about_adds_nothing() {
    let db = db();
    let said = lookup(&db, "/nxsys", "t-508", NOW, MANAGER_MAX).unwrap();
    assert!(said.is_empty());
    assert_eq!(manager_note(&said, "#508", NOW), None);
    assert_eq!(card_payload(&said), None);
}

#[test]
fn task_references_resolve_within_the_project_only() {
    let db = db();
    assert_eq!(task_id(&db, "/nxsys", "nxsys/508").unwrap().as_deref(), Some("t-508"));
    assert_eq!(task_id(&db, "/nxsys", "#621").unwrap().as_deref(), Some("t-621"));
    assert_eq!(task_id(&db, "/other", "#508").unwrap().as_deref(), Some("t-9"));
    assert_eq!(task_id(&db, "/nxsys", "#999").unwrap(), None);
    assert_eq!(task_id(&db, "/nxsys", "no task").unwrap(), None);
}

#[test]
fn corrections_are_told_apart_from_plain_answers() {
    for text in ["ticket này của alden mà? không phải của anh", "anh nói rồi, dùng SSH", "Sandbox anh tạo rồi", "I already said no"] {
        assert!(is_correction(text), "{text}");
    }
    for text in ["OK", "Cho planner xếp cái này trước đi", "Merge vào develop"] {
        assert!(!is_correction(text), "{text}");
    }
}

#[test]
fn long_quotes_are_cut() {
    let long = "a ".repeat(400);
    let cut = cut(&long);
    assert_eq!(cut.chars().count(), QUOTE_MAX);
    assert!(cut.ends_with('…'));
}
