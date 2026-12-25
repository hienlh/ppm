//! The paper book against the ways a paper could be misused: the right paper passes once; another account, grant or
//! chat, an expired or not-yet-open paper, a revoked or used-up one are refused and spend nothing; a row edited by
//! hand is not honoured; two calls racing for the last use pass once.
use super::*;
use crate::papers::target::{for_paper, of_call};
use serde_json::json;

const NOW: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;

fn db() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    crate::papers::ensure_schema(&db).unwrap();
    db
}

fn reset_target(grant: Option<&str>) -> Target {
    let mut args = json!({"action": "claude_limit_reset", "accountId": "a-1"});
    if let Some(g) = grant {
        args["grantId"] = json!(g);
    }
    for_paper("settings_run", &args).unwrap()
}

fn call(account: &str, grant: &str) -> Target {
    of_call("settings_run", &json!({"action": "claude_limit_reset", "accountId": account, "grantId": grant})).unwrap()
}

fn chats(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|s| (*s).to_owned()).collect()
}

fn sign_with(db: &Connection, target: &Target, uses: i64, from: i64, until: i64) -> Paper {
    let p = NewPaper {
        target, chat_id: "miu", valid_from: from, valid_until: until, uses, reason: Some("reset at 07:30"), proposed_by: "miu",
        signed_via: "telegram", request_id: None,
    };
    sign(db, &p, NOW).unwrap().unwrap()
}

fn signed(db: &Connection, uses: i64) -> Paper {
    sign_with(db, &reset_target(None), uses, NOW, NOW + HOUR)
}

fn uses_left(db: &Connection, id: &str) -> i64 {
    get(db, id).unwrap().unwrap().uses_left
}

fn events(db: &Connection, id: &str) -> Vec<String> {
    uses(db, id, 50).unwrap().iter().map(|u| u["event"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn a_signed_paper_records_who_signed_and_when_and_passes_its_own_call_once() {
    let mut db = db();
    let p = signed(&db, 1);
    assert_eq!((p.signed_by.as_str(), p.signed_via.as_str(), p.signed_at, p.uses_left, p.chat_id.as_str()), ("user", "telegram", NOW, 1, "miu"));
    assert_eq!(normalize_id(&p.id), Some(p.id.clone()));
    assert_eq!(state(&p, NOW + 1), "active");
    let (left, allows) = spend(&mut db, &p.id, &chats(&["miu"]), &call("a-1", "g-1"), NOW + 1).unwrap().unwrap();
    assert_eq!(left, 0);
    assert_eq!(allows, p.label);
    assert_eq!(state(&get(&db, &p.id).unwrap().unwrap(), NOW + 2), "used_up");
    let again = spend(&mut db, &p.id, &chats(&["miu"]), &call("a-1", "g-1"), NOW + 2).unwrap();
    assert_eq!(again, Err("the paper has no uses left".into()), "used once, never twice");
    assert_eq!(events(&db, &p.id), vec!["refused", "spent"]);
}

#[test]
fn wrong_scope_is_refused_and_spends_nothing() {
    let mut db = db();
    let p = signed(&db, 2);
    let miu = chats(&["miu"]);
    let other_account = spend(&mut db, &p.id, &miu, &call("a-2", "g-1"), NOW + 1).unwrap();
    assert!(other_account.unwrap_err().contains("allows only"), "another account");
    let other_chat = spend(&mut db, &p.id, &chats(&["ql-ppm", "thread-9"]), &call("a-1", "g-1"), NOW + 1).unwrap();
    assert!(other_chat.unwrap_err().contains("another chat"), "a chat that only knows the number");
    let codex = of_call("settings_run", &json!({"action": "codex_reset_credit", "accountId": "a-1"})).unwrap();
    assert!(spend(&mut db, &p.id, &miu, &codex, NOW + 1).unwrap().is_err(), "another action on the same account");
    assert_eq!(uses_left(&db, &p.id), 2, "nothing spent");

    let one_grant = sign_with(&db, &reset_target(Some("g-1")), 1, NOW, NOW + HOUR);
    assert!(spend(&mut db, &one_grant.id, &miu, &call("a-1", "g-2"), NOW + 1).unwrap().is_err(), "another grant");
    assert!(spend(&mut db, &one_grant.id, &miu, &call("a-1", "g-1"), NOW + 1).unwrap().is_ok(), "its own grant");
    assert!(spend(&mut db, "P-0000000000", &miu, &call("a-1", "g-1"), NOW + 1).unwrap().is_err(), "a made-up number");
}

#[test]
fn a_paper_is_usable_only_inside_its_window() {
    let mut db = db();
    let p = sign_with(&db, &reset_target(None), 1, NOW + HOUR, NOW + 2 * HOUR);
    let miu = chats(&["miu"]);
    assert!(spend(&mut db, &p.id, &miu, &call("a-1", "g"), NOW).unwrap().unwrap_err().contains("not opened"));
    assert!(spend(&mut db, &p.id, &miu, &call("a-1", "g"), NOW + 2 * HOUR).unwrap().unwrap_err().contains("expired"));
    assert_eq!(uses_left(&db, &p.id), 1);
    assert!(spend(&mut db, &p.id, &miu, &call("a-1", "g"), NOW + HOUR + 1).unwrap().is_ok(), "inside the window");
}

#[test]
fn a_revoked_paper_is_refused() {
    let mut db = db();
    let p = signed(&db, 3);
    assert!(revoke(&db, &p.id, "assistant:miu", NOW + 1).unwrap());
    assert!(!revoke(&db, &p.id, "assistant:miu", NOW + 2).unwrap(), "only an active paper is revoked");
    let after = get(&db, &p.id).unwrap().unwrap();
    assert_eq!((state(&after, NOW + 3), after.revoked_by.as_deref(), after.revoked_at), ("revoked", Some("assistant:miu"), Some(NOW + 1)));
    assert!(spend(&mut db, &p.id, &chats(&["miu"]), &call("a-1", "g"), NOW + 3).unwrap().unwrap_err().contains("revoked"));
    assert_eq!(uses_left(&db, &p.id), 3);
    assert!(list(&db, false, NOW + 3).unwrap().is_empty(), "the usable list leaves it out");
    assert_eq!(list(&db, true, NOW + 3).unwrap()[0]["state"], "revoked");
}

#[test]
fn signing_terms_are_bounded_and_only_the_users_channels_sign() {
    let db = db();
    let t = reset_target(None);
    let try_sign = |uses: i64, from: i64, until: i64, via: &str| {
        let p = NewPaper { target: &t, chat_id: "miu", valid_from: from, valid_until: until, uses, reason: None, proposed_by: "miu", signed_via: via, request_id: None };
        sign(&db, &p, NOW).unwrap()
    };
    assert!(try_sign(0, NOW, NOW + HOUR, "ws").is_err(), "no uses");
    assert!(try_sign(6, NOW, NOW + HOUR, "ws").is_err(), "more than five");
    assert!(try_sign(1, NOW, NOW - 1, "ws").is_err(), "already over");
    assert!(try_sign(1, NOW + HOUR, NOW + HOUR, "ws").is_err(), "empty window");
    assert!(try_sign(1, NOW, NOW + MAX_SPAN_MS + 1, "ws").is_err(), "longer than seven days");
    assert!(try_sign(1, NOW, NOW + HOUR, "assistant").is_err(), "an AI's answer never signs");
    assert!(try_sign(1, NOW, NOW + HOUR, "assistant_card").is_err(), "nor the card-answer route any token holder can call");
    assert!(try_sign(1, NOW, NOW + HOUR, "extension").is_err());
    let count: i64 = db.query_row("SELECT COUNT(*) FROM approval_papers", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 0, "nothing written");
    for via in SIGNING_CHANNELS {
        assert!(try_sign(5, NOW, NOW + MAX_SPAN_MS, via).is_ok(), "{via}");
    }
}

#[test]
fn a_row_edited_by_hand_is_not_honoured() {
    let mut db = db();
    let miu = chats(&["miu"]);
    // Signs a fresh paper, then edits its row by hand: `set` is the SET clause, its value (if any) is ?1.
    fn edit(db: &Connection, set: &str, value: Option<rusqlite::types::Value>) -> String {
        let id = signed(db, 1).id;
        match value {
            Some(v) => db.execute(&format!("UPDATE approval_papers SET {set} WHERE id=?2"), params![v, id]).unwrap(),
            None => db.execute(&format!("UPDATE approval_papers SET {set} WHERE id=?1"), params![id]).unwrap(),
        };
        id
    }
    let text = |s: &str| Some(rusqlite::types::Value::Text(s.to_owned()));
    // The target changed but not its hash.
    let other = json!({"tool": "settings_run", "action": "claude_limit_reset", "accountId": "a-2", "grantId": null}).to_string();
    let id = edit(&db, "target_json=?1", text(&other));
    assert!(spend(&mut db, &id, &miu, &call("a-2", "g"), NOW + 1).unwrap().unwrap_err().contains("does not match"));
    // The target and its hash changed together, into an on-the-spot action.
    let clear = json!({"tool": "settings_run", "action": "query_log_clear", "accountId": "a-1", "grantId": null}).to_string();
    let id = edit(&db, &format!("target_json=?1,target_sha256='{}'", sha256_hex(&clear)), text(&clear));
    assert!(presentable(&get(&db, &id).unwrap().unwrap(), &miu, NOW + 1).unwrap_err().contains("no paper may allow"));
    // Signed by an AI, or lasting past seven days from its signing.
    let id = edit(&db, "signed_via='assistant'", None);
    assert!(presentable(&get(&db, &id).unwrap().unwrap(), &miu, NOW + 1).is_err());
    let id = edit(&db, "valid_until=?1", Some(rusqlite::types::Value::Integer(NOW + MAX_SPAN_MS + HOUR)));
    assert!(presentable(&get(&db, &id).unwrap().unwrap(), &miu, NOW + 1).is_err());
    // Moved to another chat: that chat holds it now, not the one the user named.
    let id = edit(&db, "chat_id='ql-ppm'", None);
    assert!(presentable(&get(&db, &id).unwrap().unwrap(), &miu, NOW + 1).is_err());
    // More uses than signed is refused by the table itself.
    let p = signed(&db, 1);
    assert!(db.execute("UPDATE approval_papers SET uses_left=9 WHERE id=?1", [&p.id]).is_err());
}

#[test]
fn two_calls_racing_for_the_last_use_pass_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("papers.db");
    let id = {
        let db = Connection::open(&path).unwrap();
        crate::papers::ensure_schema(&db).unwrap();
        signed(&db, 1).id
    };
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let (path, id) = (path.clone(), id.clone());
            std::thread::spawn(move || {
                let mut db = Connection::open(&path).unwrap();
                db.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
                spend(&mut db, &id, &chats(&["miu"]), &call("a-1", "g-1"), NOW + 1).unwrap().is_ok()
            })
        })
        .collect();
    let passed = threads.into_iter().map(|t| t.join().unwrap()).filter(|ok| *ok).count();
    assert_eq!(passed, 1, "one use, one call");
    assert_eq!(uses_left(&Connection::open(&path).unwrap(), &id), 0);
}

#[test]
fn paper_numbers_are_random_and_read_in_any_case() {
    let ids: std::collections::HashSet<String> = (0..200).map(|_| new_id()).collect();
    assert_eq!(ids.len(), 200);
    for id in &ids {
        assert_eq!(normalize_id(id).as_deref(), Some(id.as_str()));
        assert_eq!(normalize_id(&id.to_ascii_lowercase()).as_deref(), Some(id.as_str()));
    }
    for bad in ["", "P-", "P-123", "X-7F3K2M9QXA", "P-7F3K2M9QXI", "P-7F3K2M9QXA1", "' OR 1=1 --"] {
        assert_eq!(normalize_id(bad), None, "{bad}");
    }
}
