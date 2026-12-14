use super::*;
use crate::assistant::full_mode::TurnOrigin;
use crate::assistant::managers::rules_decision_tests::{card_status, open, proposed_hash, rig, stored, Rig, IN_FORCE, PROPOSED};
use rusqlite::params;

/// A call's outcome as text, for an assertion message (`Refusal` has no `Debug`).
fn describe(out: &Result<Value, Refusal>) -> String {
    match out {
        Ok(v) => format!("Ok({v})"),
        Err(Refusal::Text(t)) => format!("Err(Text({t}))"),
        Err(Refusal::NotApproved(v)) => format!("Err(NotApproved({v}))"),
    }
}

fn card(status: &str) -> Value {
    json!({"id": "c1234567", "kind": "rules_change", "status": status, "title": "Rules change waiting",
           "projectName": "bots-company", "payload": {"rulesHash": format!("b:{}", "a".repeat(64))}})
}

fn live(changes: Value) -> Value {
    json!({"waiting": true, "changes": changes, "proposed": null, "hiddenCharacters": false, "baseChanged": false})
}

fn lines() -> Value {
    json!([{"op": "add", "line": "- Open a child chat for every fix"}, {"op": "remove", "line": "- Old"}])
}

#[test]
fn approve_shows_the_whole_change_and_warns_it_applies_at_once() {
    let plan = prepare(&json!({"card": "c123", "decision": "approve"}), &[card("open")], Some(&live(lines()))).unwrap();
    assert_eq!(plan.action, "approve");
    assert_eq!(plan.card_id, "c1234567");
    assert_eq!(plan.project.as_deref(), Some("bots-company"));
    assert!(plan.scope.is_none());
    assert_eq!(plan.summary["headline"], "Approve a change to the manager's rules of \"bots-company\"");
    assert_eq!(plan.summary["body"]["text"], "+ - Open a child chat for every fix\n- - Old");
    assert_eq!(plan.summary["body"]["format"], "code");
    assert_eq!(plan.summary["warning"], "These rules apply as soon as you approve.");
}

#[test]
fn revert_keeps_the_rules_and_needs_no_whole_change() {
    let plan = prepare(&json!({"card": "c123", "decision": "revert"}), &[card("open")], Some(&live(Value::Null))).unwrap();
    assert!(plan.summary["headline"].as_str().unwrap().starts_with("Revert a change to the manager's rules"));
    assert!(plan.summary.get("body").is_none());
    assert!(plan.summary.get("warning").is_none());
}

#[test]
fn approve_is_refused_when_the_change_cannot_be_shown_or_its_base_moved() {
    let args = json!({"card": "c123", "decision": "approve"});
    assert_eq!(prepare(&args, &[card("open")], Some(&live(Value::Null))).unwrap_err(), NOT_WHOLE);
    let mut moved = live(lines());
    moved["baseChanged"] = json!(true);
    assert_eq!(prepare(&args, &[card("open")], Some(&moved)).unwrap_err(), BASE_CHANGED);
    // Revert stays possible on both.
    assert!(prepare(&json!({"card": "c123", "decision": "revert"}), &[card("open")], Some(&moved)).is_ok());
}

#[test]
fn only_one_open_waiting_rules_change_is_put_to_the_user() {
    let args = json!({"card": "c123", "decision": "approve"});
    assert!(prepare(&json!({"card": "c123", "decision": "keep"}), &[card("open")], Some(&live(lines()))).unwrap_err().contains("`decision`"));
    assert!(prepare(&args, &[], None).unwrap_err().starts_with("No card"));
    assert!(prepare(&args, &[card("open"), card("open")], None).unwrap_err().starts_with("Several"));
    let mut other = card("open");
    other["kind"] = json!("needs_decision");
    assert!(prepare(&args, &[other], None).unwrap_err().contains("not a held rules change"));
    assert_eq!(prepare(&args, &[card("answered")], Some(&live(lines()))).unwrap_err(), NOT_WAITING);
    let mut gone = live(lines());
    gone["waiting"] = json!(false);
    assert_eq!(prepare(&args, &[card("open")], Some(&gone)).unwrap_err(), NOT_WAITING);
}

#[test]
fn a_held_file_or_org_layer_is_named_by_its_scope() {
    let mut c = card("open");
    c["payload"]["rulesScope"] = json!({"kind": "child_rules", "id": "/p/a"});
    let plan = prepare(&json!({"card": "c123", "decision": "revert"}), &[c.clone()], Some(&live(lines()))).unwrap();
    assert_eq!(plan.scope, Some(("child_rules".into(), "/p/a".into())));
    assert!(plan.summary["headline"].as_str().unwrap().contains("rules for child chats"), "{}", plan.summary["headline"]);
    c["payload"]["rulesScope"] = json!({"kind": "dept", "id": "d1"});
    c["projectName"] = Value::Null;
    let plan = prepare(&json!({"card": "c123", "decision": "revert"}), &[c], Some(&live(lines()))).unwrap();
    assert_eq!(plan.scope, Some(("dept".into(), "d1".into())));
    assert_eq!(plan.summary["headline"], "Revert a change to org rules (dept): keep the rules in force");
}

/// A manager's rules holding a change an AI proposed (named `b:…`), its card open, and the Assistant session in Full mode.
async fn proposed(session: &str) -> (Rig, String) {
    let r = rig("pending");
    let hash = proposed_hash(&r.key);
    open(&r.server).execute("UPDATE manager_chats SET rules_pending_hash=? WHERE project_key=?", params![hash, r.key]).unwrap();
    open(&r.server)
        .execute("INSERT INTO settings(key,value) VALUES('assistant',?1)", [json!({"permission_mode": "full"}).to_string()])
        .unwrap();
    r.server.chats.set_test_origin(crate::assistant::ASSISTANT_PROJECT, session, Some(TurnOrigin::Ws));
    (r, hash)
}

/// Answers the first approval card shown in `session`; the number of cards that were waiting when it did.
fn answer(s: &Server, session: &'static str, approved: bool) -> tokio::task::JoinHandle<usize> {
    let s = s.clone();
    tokio::spawn(async move {
        for _ in 0..400 {
            let ids = s.assistant_approvals.pending_ids(session);
            if let Some(id) = ids.first() {
                assert!(s.assistant_approvals.settle(session, id, approved));
                return ids.len();
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        0
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approve_asks_even_in_full_mode_and_puts_the_change_in_force_once_allowed() {
    const SESSION: &str = "asst-approve";
    let (r, _) = proposed(SESSION).await;
    let shown = answer(&r.server, SESSION, true);
    let out = call(&r.server, SESSION, &json!({"card": "c0ffee00", "decision": "approve"})).await;
    assert_eq!(shown.await.unwrap(), 1, "the approval card is shown in Full mode");
    let out = out.unwrap_or_else(|e| panic!("{}", describe(&Err(e))));
    assert_eq!(out["decided"], true);
    assert_eq!(stored(&r), (Some(PROPOSED.into()), None, None));
    assert_eq!(card_status(&r), "answered");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_once_allowed_keeps_the_rules_in_force() {
    const SESSION: &str = "asst-revert";
    let (r, _) = proposed(SESSION).await;
    let shown = answer(&r.server, SESSION, true);
    let out = call(&r.server, SESSION, &json!({"card": "c0ffee00-0000", "decision": "revert"})).await;
    assert_eq!(shown.await.unwrap(), 1);
    assert!(out.is_ok(), "{}", describe(&out));
    assert_eq!(stored(&r), (Some(IN_FORCE.into()), None, None));
    assert_eq!(card_status(&r), "answered");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_declined_card_changes_nothing() {
    const SESSION: &str = "asst-deny";
    let (r, hash) = proposed(SESSION).await;
    let shown = answer(&r.server, SESSION, false);
    let out = call(&r.server, SESSION, &json!({"card": "c0ffee00", "decision": "approve"})).await;
    assert_eq!(shown.await.unwrap(), 1);
    match out {
        Err(Refusal::NotApproved(v)) => assert_eq!(v["outcome"], "declined"),
        other => panic!("{}", describe(&other)),
    }
    assert_eq!(stored(&r), (Some(IN_FORCE.into()), Some(PROPOSED.into()), Some(hash)));
    assert_eq!(card_status(&r), "open");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_replaced_while_the_user_answered_is_not_decided() {
    const SESSION: &str = "asst-moved";
    let (r, hash) = proposed(SESSION).await;
    let s = r.server.clone();
    let key = r.key.clone();
    let mover = tokio::spawn(async move {
        for _ in 0..400 {
            if let Some(id) = s.assistant_approvals.pending_ids(SESSION).first() {
                // Another change replaces the one shown before the user's answer lands.
                crate::assistant::managers::rules_decision_tests::open(&s)
                    .execute("UPDATE manager_chats SET rules_proposed='- Something else\n' WHERE project_key=?", [&key])
                    .unwrap();
                assert!(s.assistant_approvals.settle(SESSION, id, true));
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        false
    });
    let out = call(&r.server, SESSION, &json!({"card": "c0ffee00", "decision": "approve"})).await;
    assert!(mover.await.unwrap());
    assert!(matches!(&out, Err(Refusal::Text(m)) if m.starts_with("Not decided")), "{}", describe(&out));
    let (accepted, _, pending) = stored(&r);
    assert_eq!((accepted.as_deref(), pending.as_deref()), (Some(IN_FORCE), Some(hash.as_str())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_that_is_no_rules_change_asks_nothing() {
    const SESSION: &str = "asst-none";
    let (r, _) = proposed(SESSION).await;
    let out = call(&r.server, SESSION, &json!({"card": "ffff0000", "decision": "approve"})).await;
    assert!(matches!(&out, Err(Refusal::Text(m)) if m.starts_with("No card")), "{}", describe(&out));
    assert_eq!(r.server.assistant_approvals.pending_for(SESSION), 0);
}
