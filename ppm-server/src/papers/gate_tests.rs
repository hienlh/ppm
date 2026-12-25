//! A signed paper end to end, through the Assistant's broker as `settings_run` asks it: the night case of ppm/482
//! (a reset in a turn PPM opened on its own), and every way the paper must not open anything else.
use super::{store, tools};
use crate::assistant::approval_broker::{request_with_paper, Ask, Verdict};
use crate::assistant::full_mode::{TurnOrigin, UNATTENDED_REFUSAL};
use crate::assistant::settings_write::Refusal;
use crate::assistant::ASSISTANT_PROJECT;
use crate::Server;
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;
const MIU: &str = "miu-main";

fn now() -> i64 {
    crate::notifications::now_ms()
}

fn rig(origin: TurnOrigin) -> (tempfile::TempDir, Server) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    s.chats.set_test_origin(ASSISTANT_PROJECT, MIU, Some(origin));
    (dir, s)
}

/// A paper the user signed on Telegram for Miu's chat: a reset of account a-1, any grant.
fn sign(s: &Server, uses: i64, from: i64, until: i64, signed_at: i64) -> String {
    let target = super::target::for_paper("settings_run", &json!({"action": "claude_limit_reset", "accountId": "a-1"})).unwrap();
    let db = s._db_anchor.lock().unwrap();
    let p = store::NewPaper {
        target: &target, chat_id: MIU, valid_from: from, valid_until: until, uses, reason: Some("reset at 07:30"), proposed_by: MIU,
        signed_via: "telegram", request_id: None,
    };
    store::sign(&db, &p, signed_at).unwrap().unwrap().id
}

fn uses_left(s: &Server, id: &str) -> i64 {
    store::get(&s._db_anchor.lock().unwrap(), id).unwrap().unwrap().uses_left
}

fn book(s: &Server, id: &str) -> Vec<String> {
    store::uses(&s._db_anchor.lock().unwrap(), id, 50).unwrap().iter().map(|u| u["event"].as_str().unwrap().to_owned()).collect()
}

/// What `settings_run` asks the broker for one action.
fn ask(input: Value) -> Ask {
    Ask { tool: "settings_run", input, summary: json!({}), connection_id: None, touches_private: false, always_ask: Some("It spends a reset".into()) }
}

fn reset(account: &str) -> Value {
    json!({"action": "claude_limit_reset", "accountId": account, "grantId": "g-1"})
}

/// A refusal as text, for an assertion (`Refusal` has no `Debug`).
fn said(out: Result<Value, Refusal>) -> Result<Value, String> {
    out.map_err(|e| match e {
        Refusal::Text(t) => t,
        Refusal::NotApproved(v) => v.to_string(),
    })
}

async fn present(s: &Server, chat: &str, paper: &str) -> Result<Value, String> {
    said(tools::call(s, chat, tools::USE, &json!({"paper": paper, "reason": "07:30, the reset is due"})).await)
}

async fn refused_unattended(s: &Server, session: &str, input: Value) {
    let (verdict, paper) = request_with_paper(s, ASSISTANT_PROJECT, session, ask(input)).await;
    assert_eq!(verdict, Verdict::Unavailable(UNATTENDED_REFUSAL.into()));
    assert!(paper.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_ppm_opened_runs_the_reset_with_the_right_paper_and_is_refused_without_it() {
    let (_dir, s) = rig(TurnOrigin::Watch);
    let id = sign(&s, 1, now(), now() + HOUR, now());
    refused_unattended(&s, MIU, reset("a-1")).await;
    assert_eq!(uses_left(&s, &id), 1, "signed but not presented: nothing spent");

    let held = present(&s, MIU, &id.to_ascii_lowercase()).await.unwrap();
    assert_eq!((held["outcome"].as_str(), held["paper"].as_str(), held["usesLeft"].as_i64()), (Some("held"), Some(id.as_str()), Some(1)));
    let (verdict, spent) = request_with_paper(&s, ASSISTANT_PROJECT, MIU, ask(reset("a-1"))).await;
    assert_eq!(verdict, Verdict::Approved { auto: true });
    let spent = spent.expect("the paper answered");
    assert_eq!((spent.paper.as_str(), spent.uses_left, spent.chat.as_str()), (id.as_str(), 0, MIU));
    assert_eq!(uses_left(&s, &id), 0);

    refused_unattended(&s, MIU, reset("a-1")).await;
    assert_eq!(book(&s, &id), vec!["spent", "presented"]);
    let again = present(&s, MIU, &id).await.unwrap_err();
    assert!(again.contains("no uses left"), "{again}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_paper_never_opens_another_call_and_ends_with_the_turn() {
    let (_dir, s) = rig(TurnOrigin::Watch);
    let id = sign(&s, 2, now(), now() + HOUR, now());
    present(&s, MIU, &id).await.unwrap();
    for other in [
        json!({"action": "query_log_clear"}),
        json!({"action": "design_app_remove", "project": "web", "appId": "a", "deleteFiles": true}),
        reset("a-2"),
        json!({"action": "codex_reset_credit", "accountId": "a-1"}),
        json!({"action": "claude_limit_reset", "accountId": "a-1"}),
    ] {
        refused_unattended(&s, MIU, other).await;
    }
    for tool in ["settings_set", "db_execute", "rules_change", "vault_read", "paper_propose"] {
        let (verdict, paper) = request_with_paper(&s, ASSISTANT_PROJECT, MIU, Ask { tool, ..ask(reset("a-1")) }).await;
        assert!(paper.is_none() && verdict != Verdict::Approved { auto: true }, "{tool}");
    }
    assert_eq!(uses_left(&s, &id), 2, "nothing else spent it");

    s.paper_holds.turn_ended(MIU);
    refused_unattended(&s, MIU, reset("a-1")).await;
    assert_eq!(uses_left(&s, &id), 2, "the hold ended with the turn");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_chat_that_knows_the_number_gets_nothing() {
    let (_dir, s) = rig(TurnOrigin::Watch);
    s.chats.set_test_origin(ASSISTANT_PROJECT, "other-chat", Some(TurnOrigin::Watch));
    let id = sign(&s, 1, now(), now() + HOUR, now());
    let refused = present(&s, "other-chat", &id).await.unwrap_err();
    assert!(refused.contains("another chat"), "{refused}");
    // Even holding it by some other road, the spend checks the chat again.
    s.paper_holds.hold("other-chat", &id, now());
    refused_unattended(&s, "other-chat", reset("a-1")).await;
    assert_eq!(uses_left(&s, &id), 1);
    assert!(book(&s, &id).contains(&"refused".to_owned()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoked_expired_and_made_up_papers_cannot_be_presented() {
    let (_dir, s) = rig(TurnOrigin::Watch);
    let id = sign(&s, 1, now(), now() + HOUR, now());
    let revoked = said(tools::call(&s, MIU, tools::REVOKE, &json!({"paper": id})).await).unwrap();
    assert_eq!((revoked["outcome"].as_str(), revoked["state"].as_str()), (Some("revoked"), Some("revoked")));
    assert!(said(tools::call(&s, MIU, tools::REVOKE, &json!({"paper": id})).await).unwrap_err().contains("not active"));
    assert!(present(&s, MIU, &id).await.unwrap_err().contains("revoked"));

    let long_ago = now() - 3 * HOUR;
    let expired = sign(&s, 1, long_ago, long_ago + HOUR, long_ago);
    assert!(present(&s, MIU, &expired).await.unwrap_err().contains("expired"));
    assert!(present(&s, MIU, "P-0000000000").await.unwrap_err().contains("no paper has that number"));
    assert!(present(&s, MIU, "rm -rf /").await.unwrap_err().contains("paper number"));
    refused_unattended(&s, MIU, reset("a-1")).await;

    let book = said(tools::call(&s, MIU, tools::LIST, &json!({"all": true})).await).unwrap();
    assert_eq!(book["papers"].as_array().unwrap().len(), 2);
    assert!(said(tools::call(&s, MIU, tools::LIST, &json!({})).await).unwrap()["papers"].as_array().unwrap().is_empty(), "nothing usable");
    let one = said(tools::call(&s, MIU, tools::LIST, &json!({"paper": id})).await).unwrap();
    assert_eq!(one["book"][0]["event"], "refused", "the refused presentation is in its book");
}

/// Answers the first card shown in Miu's chat.
fn answer(s: &Server, approved: bool) -> tokio::task::JoinHandle<bool> {
    let s = s.clone();
    tokio::spawn(async move {
        for _ in 0..400 {
            if let Some(id) = s.assistant_approvals.pending_ids(MIU).first() {
                return s.assistant_approvals.settle(MIU, id, approved);
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        false
    })
}

fn proposal(uses: i64) -> Value {
    let until = crate::papers::store::iso(now() + 2 * HOUR);
    json!({"tool": "settings_run", "call": {"action": "claude_limit_reset", "accountId": "a-1"}, "validUntil": until, "uses": uses, "reason": "reset at 07:30 while you sleep"})
}

fn papers(s: &Server) -> i64 {
    s._db_anchor.lock().unwrap().query_row("SELECT COUNT(*) FROM approval_papers", [], |r| r.get(0)).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proposing_asks_even_in_full_mode_and_only_the_users_press_signs() {
    let (_dir, s) = rig(TurnOrigin::Ws);
    s._db_anchor
        .lock()
        .unwrap()
        .execute("INSERT INTO settings(key,value) VALUES('assistant',?1)", [json!({"permission_mode": "full"}).to_string()])
        .unwrap();
    let direct = Ask { tool: "settings_run", input: json!({"action": "memory_sync"}), summary: json!({}), connection_id: None, touches_private: false, always_ask: None };
    assert_eq!(request_with_paper(&s, ASSISTANT_PROJECT, MIU, direct).await, (Verdict::Approved { auto: true }, None), "Full mode is on: a direct action runs without a card");

    let pressed = answer(&s, true);
    let signed = said(tools::call(&s, MIU, tools::PROPOSE, &proposal(2)).await).unwrap();
    assert!(pressed.await.unwrap(), "a card was shown in Full mode and the user allowed it");
    assert_eq!((signed["outcome"].as_str(), signed["signedBy"].as_str(), signed["signedVia"].as_str()), (Some("signed"), Some("user"), Some("ws")));
    assert_eq!((signed["usesLeft"].as_i64(), signed["chat"].as_str(), signed["state"].as_str()), (Some(2), Some(MIU), Some("active")));
    assert!(store::normalize_id(signed["paper"].as_str().unwrap()).is_some());

    let declined = answer(&s, false);
    let out = said(tools::call(&s, MIU, tools::PROPOSE, &proposal(1)).await).unwrap_err();
    assert!(declined.await.unwrap());
    assert!(out.contains("declined"), "{out}");
    assert_eq!(papers(&s), 1, "a declined card signs nothing");

    for bad in [
        json!({"tool": "settings_run", "call": {"action": "query_log_clear"}, "validUntil": crate::papers::store::iso(now() + HOUR), "reason": "x"}),
        json!({"tool": "Bash", "call": {"command": "npm publish"}, "validUntil": crate::papers::store::iso(now() + HOUR), "reason": "x"}),
        proposal(6),
        json!({"tool": "settings_run", "call": {"action": "claude_limit_reset", "accountId": "a-1"}, "validUntil": crate::papers::store::iso(now() + 8 * 24 * HOUR), "reason": "x"}),
        json!({"tool": "settings_run", "call": {"action": "claude_limit_reset", "accountId": "a-1"}, "validUntil": crate::papers::store::iso(now() + HOUR)}),
    ] {
        let out = said(tools::call(&s, MIU, tools::PROPOSE, &bad).await).unwrap_err();
        assert!(out.contains("Nothing was signed"), "{bad}: {out}");
    }
    assert_eq!(s.assistant_approvals.pending_for(MIU), 0, "refused before any card");
    assert_eq!(papers(&s), 1);

    // A turn PPM opened on its own cannot propose one.
    s.chats.set_test_origin(ASSISTANT_PROJECT, MIU, Some(TurnOrigin::Watch));
    let out = said(tools::call(&s, MIU, tools::PROPOSE, &proposal(1)).await).unwrap_err();
    assert!(out.contains("unavailable") || out.contains("Refused without asking"), "{out}");
    assert_eq!(papers(&s), 1);
}
