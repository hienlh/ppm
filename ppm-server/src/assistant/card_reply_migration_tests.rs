use super::*;
use serde_json::json;

#[test]
fn repair_only_recent_text_answers_with_existing_manager_and_is_idempotent() {
    let db = super::super::card_store::memory_db();
    db.execute_batch(
        "CREATE TABLE manager_chats(project_key TEXT,session_id TEXT);
        CREATE TABLE chat_sessions(id TEXT,project TEXT);
        INSERT INTO projects VALUES('p','/p');
        INSERT INTO manager_chats VALUES('/p','manager');
        INSERT INTO chat_sessions VALUES('manager','p'),('ordinary-chat','p');",
    )
    .unwrap();
    let now = 200_000_000i64;
    let text = json!({"by":"user","channel":"ppm","at":now-100,"note":"You replied in PPM"});
    for (id, status, age, session, extra, closed) in [
        ("text", "answered", 100, "manager", json!({}), false),
        (
            "telegram",
            "answered",
            100,
            "manager",
            json!({"note":"You replied on Telegram","channel":"telegram"}),
            false,
        ),
        (
            "choice",
            "answered",
            100,
            "manager",
            json!({"choice":{"id":"a"}}),
            false,
        ),
        ("ok", "answered", 100, "manager", json!({"ok":true}), false),
        (
            "deny",
            "answered",
            100,
            "manager",
            json!({"approved":false}),
            false,
        ),
        ("dismissed", "dismissed", 100, "manager", json!({}), false),
        (
            "old",
            "answered",
            super::super::card_actions::STALE_REPLY_MS + 1,
            "manager",
            json!({}),
            false,
        ),
        (
            "missing",
            "answered",
            100,
            "deleted-manager",
            json!({}),
            false,
        ),
        ("closed", "answered", 100, "manager", json!({}), true),
        (
            "non-manager",
            "answered",
            100,
            "ordinary-chat",
            json!({}),
            false,
        ),
        (
            "other-note",
            "answered",
            100,
            "manager",
            json!({"note":"The user accepted this"}),
            false,
        ),
        (
            "unknown",
            "answered",
            100,
            "manager",
            json!({"decision":"accepted"}),
            false,
        ),
    ] {
        let mut a = text.clone();
        a.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        db.execute(
            "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,status,answer_json,created_at,updated_at)
            VALUES(?1,'needs_decision','/p',?2,'Choose',?3,?4,?5,?5)",
            params![id, session, status, a.to_string(), now - age],
        )
        .unwrap();
        super::super::card_reply_requests::create(
            &db,
            id,
            id,
            session,
            &json!({"channel":"ppm"}),
            "Question",
            now - 50,
        )
        .unwrap();
        if id == "text" || id == "telegram" {
            let state = if id == "text" { "result" } else { "blocked" };
            db.execute(
                "UPDATE assistant_card_replies SET state=?1 WHERE card_id=?2",
                params![state, id],
            )
            .unwrap();
        }
        if closed {
            super::super::card_reply_requests::close_all(&db, id, now).unwrap();
        }
    }
    db.execute("UPDATE assistant_cards SET outbound='sent'", [])
        .unwrap();
    assert_eq!(repair_text_answers(&db, now).unwrap(), 2);
    assert_eq!(repair_text_answers(&db, now).unwrap(), 0);
    for id in ["text", "telegram"] {
        let c = super::super::card_store::read(&db, id).unwrap().unwrap();
        assert_eq!(c["status"], "open");
        assert_eq!(
            c["outbound"], "sent",
            "repair must not resend phone buttons"
        );
        assert!(c["answer"]["note"].is_null());
    }
    for id in [
        "choice",
        "ok",
        "deny",
        "old",
        "missing",
        "closed",
        "unknown",
        "non-manager",
        "other-note",
    ] {
        assert_eq!(
            super::super::card_store::read(&db, id).unwrap().unwrap()["status"],
            "answered",
            "{id}"
        );
        let card = super::super::card_store::read(&db, id).unwrap().unwrap();
        assert_eq!(card["outbound"], "sent", "{id}: no notification queued");
        assert!(!card["answer"].is_null(), "{id}: history retained");
    }
    assert_eq!(
        super::super::card_store::read(&db, "dismissed")
            .unwrap()
            .unwrap()["status"],
        "dismissed"
    );
}
