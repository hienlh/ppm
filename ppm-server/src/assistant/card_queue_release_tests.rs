//! The series queue end to end on a real test server: a card about a task the user already spoke about is held through
//! `report_to_assistant`, then filed through `file_queued` when the card ahead is answered. Filing adds the user's words
//! (`userSaid`) to a report; the held copy must not keep them, or the release would be refused as an unknown field.
use super::*;
use crate::assistant::card_store;
use serde_json::json;

const AHEAD: &str = "00000000-0000-4000-8000-0000000000c1";
const SPOKEN: &str = "00000000-0000-4000-8000-0000000000c0";

fn rig() -> (tempfile::TempDir, crate::Server) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let db = crate::storage::open_db_file(&s.home, &s.db_file, Some(s.db_id)).unwrap();
    db.execute_batch(
        "INSERT INTO projects(path,name,sort_order) VALUES('/p/demo','demo',0);
         INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
             VALUES('/p/demo','/p/demo','mgr-1','claude','user',1);
         INSERT INTO task_statuses(id,project_key,name,base_group,closed_as,position) VALUES('todo','/p/demo','To do','not_started',NULL,0);
         INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at)
             VALUES('t1','/p/demo',76,'Ship it','todo','later','should',0,0);
         INSERT INTO settings(key,value) VALUES('assistant','{\"card_queue\":true}')
             ON CONFLICT(key) DO UPDATE SET value=excluded.value;",
    )
    .unwrap();
    (dir, s)
}

fn db(s: &crate::Server) -> crate::storage::Db {
    crate::storage::open_db_file(&s.home, &s.db_file, Some(s.db_id)).unwrap()
}

/// A card about task 76: the one waiting ahead (open), and an earlier one the user answered in words.
fn seed(s: &crate::Server, now: i64) {
    let db = db(s);
    let about = r#"{"projectName":"demo","aboutTask":{"taskId":"t1","ref":"demo/76","title":"Ship it"}}"#;
    for (id, title, status, at) in [(SPOKEN, "Ship on Friday?", "answered", now - 3_600_000), (AHEAD, "Ship the release tonight?", "open", now - 60_000)] {
        db.execute(
            "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,wake,created_at,updated_at)
             VALUES(?1,'needs_decision','/p/demo','mgr-1',?2,'',?3,?4,'none',?5,?5)",
            params![id, title, about, status, at],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO assistant_card_replies(id,card_id,session_id,origin_json,reply,created_at,updated_at,due_at)
         VALUES('r1',?1,'mgr-1','{\"channel\":\"ppm\"}','Thứ Sáu không được, anh nói rồi mà',?2,?2,?2)",
        params![SPOKEN, now - 3_000_000],
    )
    .unwrap();
}

#[tokio::test]
async fn a_held_card_about_a_task_the_user_spoke_about_is_filed_when_its_turn_comes() {
    let (_dir, s) = rig();
    let now = jiff::Timestamp::now().as_millisecond();
    seed(&s, now);

    let args = json!({"kind": "needs_decision", "title": "Which changelog line goes first?", "body": "Two lines are ready.",
        "does": "Puts the fix line first.", "task": "demo/76"});
    let out = crate::assistant::report_tools::call_report(s.clone(), "mgr-1".into(), args).await.unwrap();
    assert_ne!(out["isError"], true, "{out}");
    let answer: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(answer["queued"], true, "held behind the card about the same task: {answer}");
    // The user's words were looked up for this report, and still not kept with it.
    assert!(answer["note"].as_str().unwrap().contains("What the user said on earlier cards about demo/76"), "{answer}");
    let kept: String = db(&s).query_row("SELECT args_json FROM assistant_card_queue", [], |r| r.get(0)).unwrap();
    assert!(!kept.contains(crate::assistant::card_user_said::PAYLOAD_KEY), "{kept}");

    // The user answers the card ahead: the held card is filed through the ordinary report path.
    db(&s).execute("UPDATE assistant_cards SET status='answered' WHERE id=?1", params![AHEAD]).unwrap();
    release(&s).await;

    let (outcome, card_id): (String, Option<String>) =
        db(&s).query_row("SELECT outcome, released_card FROM assistant_card_queue", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(outcome, "filed", "not refused as an unknown field");
    let card = card_store::read(&db(&s), card_id.as_deref().unwrap()).unwrap().unwrap();
    assert_eq!((card["status"].as_str(), card["title"].as_str()), (Some("open"), Some("Which changelog line goes first?")));
    // Filed with the user's words looked up afresh.
    assert_eq!(card["payload"]["userSaid"][0]["text"], "Thứ Sáu không được, anh nói rồi mà", "{card}");
}
