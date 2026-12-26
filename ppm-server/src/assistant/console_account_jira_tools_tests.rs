//! The Assistant's tools for what its shell's `ppm` can no longer do through the server: the service's emergency stop
//! and the account changes wait for the user's press, the Jira test only reads, and no token ever comes back.
use super::*;
use crate::assistant::full_mode::{FullMode, FullModeAction, TurnOrigin, Verdict as FullVerdict};

const SESS: &str = "asst-cli-gap-1";

fn server() -> (tempfile::TempDir, Server) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    s.chats.set_test_origin(super::super::ASSISTANT_PROJECT, SESS, Some(TurnOrigin::Ws));
    (dir, s)
}

/// Two Claude accounts with sealed sign-ins, as PPM stores them; `same label` gives both the label "Work".
fn seed_accounts(s: &Server, same_label: bool) {
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    let sealed = crate::schedules::secrets::encrypt(&s.home, r#"{"accessToken":"secret-access","refreshToken":"secret-refresh"}"#).unwrap();
    for (id, label) in [("acc-1", "Work"), ("acc-2", if same_label { "Work" } else { "Home" })] {
        let meta = json!({"id": id, "label": label, "status": "active", "email": "me@example.com"});
        db.execute("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('claude',?1,?2,?3)", rusqlite::params![id, meta.to_string(), sealed]).unwrap();
    }
}

/// Runs `tool` in the background and answers its card with `yes`.
async fn answered(s: &Server, tool: &'static str, args: Value, yes: bool) -> Result<Value, Refusal> {
    let (s2, task_args) = (s.clone(), args);
    let task = tokio::spawn(async move { call(&s2, SESS, tool, task_args).await });
    for _ in 0..400 {
        if let Some(id) = s.assistant_approvals.pending_ids(SESS).first().cloned() {
            assert!(s.assistant_approvals.settle(SESS, &id, yes));
            return task.await.unwrap();
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("no card for {tool}");
}

fn text_of(r: Result<Value, Refusal>) -> String {
    match r {
        Ok(v) => v.to_string(),
        Err(Refusal::Text(t)) => t,
        Err(Refusal::NotApproved(v)) => v.to_string(),
    }
}

fn status_of(s: &Server, id: &str) -> String {
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    let meta: String = db.query_row("SELECT metadata FROM managed_accounts WHERE provider='claude' AND id=?1", [id], |r| r.get(0)).unwrap();
    serde_json::from_str::<Value>(&meta).unwrap()["status"].as_str().unwrap_or_default().to_owned()
}

#[test]
fn console_host_off_always_asks_and_full_mode_cannot_skip_it() {
    let ask = console_off_ask();
    assert_eq!(ask.always_ask.as_deref(), Some(CONSOLE_ALWAYS));
    let action = FullModeAction { tool: ask.tool, input: &ask.input, connection_id: None, touches_private: false, always_ask: ask.always_ask.as_deref() };
    let verdict = FullMode::default().verdict("owner", true, Some(TurnOrigin::Ws), &action, &Default::default(), 0);
    assert!(matches!(verdict, FullVerdict::Ask(_)), "Full mode cannot switch the service off without a press");
    assert!(ask.summary["warning"].as_str().unwrap().contains("administrator"));
}

#[tokio::test]
async fn console_host_off_does_nothing_on_a_no_and_reaches_the_service_on_a_yes() {
    let (_dir, s) = server();
    let no = text_of(answered(&s, "console_host_off", json!({}), false).await);
    assert!(no.contains("declined"), "{no}");
    // A yes reaches the service's control call; a test machine has no service to switch off.
    let yes = text_of(answered(&s, "console_host_off", json!({"odd": 1}), true).await);
    assert!(yes.contains("\"outcome\":\"off\"") || yes.starts_with("Could not switch the service off"), "{yes}");
}

#[tokio::test]
async fn account_set_enabled_turns_an_account_off_after_the_card_and_never_shows_a_token() {
    let (_dir, s) = server();
    seed_accounts(&s, false);
    let out = text_of(answered(&s, "account_set_enabled", json!({"account": "home", "enabled": false}), true).await);
    assert!(out.contains("\"outcome\":\"disabled\"") && out.contains("acc-2"), "{out}");
    assert!(!out.contains("secret-") && !out.contains("me@example.com"), "no sign-in or email: {out}");
    assert_eq!(status_of(&s, "acc-2"), "disabled");
    // Already off: nothing to ask.
    let again = call(&s, SESS, "account_set_enabled", json!({"account": "acc-2", "enabled": false})).await;
    assert!(text_of(again).contains("unchanged"));
    assert!(s.assistant_approvals.pending_ids(SESS).is_empty());
}

#[tokio::test]
async fn account_set_enabled_declined_or_odd_changes_nothing() {
    let (_dir, s) = server();
    seed_accounts(&s, false);
    let no = text_of(answered(&s, "account_set_enabled", json!({"account": "acc-1", "enabled": false}), false).await);
    assert!(no.contains("declined"), "{no}");
    assert_eq!(status_of(&s, "acc-1"), "active");
    for (args, says) in [
        (json!({"enabled": false}), "`account` must be"),
        (json!({"account": "acc-1", "enabled": "no"}), "`enabled` must be"),
        (json!({"account": "nobody", "enabled": false}), "No Claude account"),
    ] {
        let out = text_of(call(&s, SESS, "account_set_enabled", args.clone()).await);
        assert!(out.contains(says), "{args}: {out}");
    }
    assert!(s.assistant_approvals.pending_ids(SESS).is_empty(), "odd input asks nothing");
}

#[test]
fn an_account_is_named_by_id_or_by_a_label_only_one_has() {
    let rows = vec![json!({"id": "a", "label": "Work"}), json!({"id": "b", "label": "work"}), json!({"id": "c", "label": "Home"})];
    assert_eq!(find_account(&rows, "b").unwrap()["id"], "b");
    assert_eq!(find_account(&rows, "home").unwrap()["id"], "c");
    assert!(find_account(&rows, "WORK").unwrap_err().contains("2 Claude accounts"));
    assert!(find_account(&rows, "nope").is_err());
    assert_eq!(shown(&json!({"id": "a", "label": "W", "status": "active", "accessToken": "t"})), json!({"id": "a", "label": "W", "status": "active"}));
}

#[tokio::test]
async fn account_pick_waits_for_the_card() {
    let (_dir, s) = server();
    seed_accounts(&s, false);
    let no = text_of(answered(&s, "account_pick", json!({}), false).await);
    assert!(no.contains("declined"), "{no}");
}

#[test]
fn a_pick_reads_as_the_cli_prints_it_without_tokens() {
    let picked = pick_answer(Some(&json!({"id": "acc-1", "label": "Work", "status": "active", "accessToken": "secret"})));
    assert_eq!(picked, json!({"outcome": "picked", "account": {"id": "acc-1", "label": "Work", "status": "active"}}));
    assert_eq!(pick_answer(Some(&json!("timeout")))["outcome"], "timeout");
    assert_eq!(pick_answer(Some(&Value::Null))["outcome"], "none");
    assert_eq!(pick_answer(None)["outcome"], "none");
}

#[tokio::test]
async fn jira_config_test_reads_without_a_card_and_refuses_odd_input() {
    let (dir, s) = server();
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [dir.path().to_string_lossy()]).unwrap();
    for (args, says) in [
        (json!({}), "`project` is required"),
        (json!({"project": 7}), "`project` is required"),
        (json!({"project": "nope"}), "No registered project"),
        // No connection saved: the route's own answer, and no card.
        (json!({"project": "demo"}), "No Jira config for this project"),
    ] {
        let out = text_of(call(&s, SESS, "jira_config_test", args.clone()).await);
        assert!(out.contains(says), "{args}: {out}");
    }
    assert!(s.assistant_approvals.pending_ids(SESS).is_empty(), "the test only reads");
}

#[test]
fn a_working_jira_connection_says_so() {
    let ok = RouteResult { status: 200, ok: true, data: Some(json!({"connected": true})), error: None, code: None };
    assert_eq!(jira_answer("demo", &ok).unwrap(), json!({"connected": true, "project": "demo"}));
    let failed = RouteResult { status: 502, ok: false, data: None, error: Some("Connection failed: 401 Unauthorized".into()), code: None };
    assert!(jira_answer("demo", &failed).unwrap_err().contains("401 Unauthorized"));
}

#[test]
fn every_tool_is_advertised_and_allowed_without_the_generic_card() {
    let served: Vec<Value> = serde_json::from_str(include_str!("console-account-jira-tools.json")).unwrap();
    let names: Vec<&str> = served.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(names, TOOLS);
    for name in TOOLS {
        assert!(super::super::tool_policy::OWN_MCP_TOOLS.contains(format!("mcp__ppm-assistant__{name}").as_str()), "{name}");
    }
}
