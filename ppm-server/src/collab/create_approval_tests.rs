//! The card `create_session` asks with, through the real create path: what it says it is asking for (its own `kind`,
//! which every reader and remembered rule keys on), and who is asked at all once a project's manager chat may create
//! chats without asking.
use super::kind_tests::{create, world, CALLER};
use super::*;
use crate::chat::remembered_approvals::{approval_pattern_for, matches_rule, ApprovalRequestShape};

const TOOL: &str = "ppm:session_collab";
const ASSISTANT_CHAT: &str = "44444444-4444-4444-8444-444444444444";

/// What of `ai.session_collab` is stored; every key left out keeps its default.
fn collab_settings(server: &Server, settings: Value) {
    let db = server._db_anchor.lock().unwrap();
    db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)", [json!({"session_collab": settings}).to_string()]).unwrap();
}

fn make_manager(server: &Server) {
    let db = server._db_anchor.lock().unwrap();
    db.execute(
        "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) SELECT path,path,?1,'claude','user',1 FROM projects WHERE name='demo'",
        [CALLER],
    )
    .unwrap();
}

/// The mode the caller runs in, and the mode the project starts its new chats in.
fn modes(server: &Server, caller: &str, project: &str) {
    let db = server._db_anchor.lock().unwrap();
    db.execute("UPDATE chat_permission_modes SET mode=?1 WHERE id=?2", [caller, CALLER]).unwrap();
    db.execute("INSERT OR REPLACE INTO project_settings(name,extra) VALUES('demo',?1)", [json!({"defaultPermissionMode": project}).to_string()]).unwrap();
}

/// Runs a create that must ask: answers the card with `allow_once` and returns it with what the create answered.
async fn asked(server: &Server, args: Value) -> (Value, Value) {
    let _chat = server.chats.insert_test_handle(server, "demo", std::path::PathBuf::from("/proj"), CALLER, "thinking");
    let running = tokio::spawn({
        let server = server.clone();
        async move { create(&server, args).await }
    });
    let card = answer_card(server, CALLER, &running).await;
    (card, running.await.unwrap().unwrap())
}

async fn answer_card<T>(server: &Server, session: &str, running: &tokio::task::JoinHandle<T>) -> Value {
    for _ in 0..1000 {
        if let Some(id) = server.collab_approvals.pending_id_for(session) {
            let card = server.collab_approvals.pending_input(&id).unwrap();
            assert!(server.collab_approvals.settle_test(&id, "allow_once"));
            return card;
        }
        assert!(!running.is_finished(), "the chat was created without asking");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("no card appeared for {session}");
}

/// Runs a create that must not ask: a card would hold it until the wait runs out.
async fn unasked(server: &Server, args: Value) {
    let created = tokio::time::timeout(std::time::Duration::from_secs(20), create(server, args)).await;
    assert!(server.collab_approvals.pending_id_for(CALLER).is_none(), "a card was shown");
    created.expect("the create waited for an answer").expect("created without a card");
}

fn shape(card: &Value) -> ApprovalRequestShape<'_> {
    ApprovalRequestShape { tool: TOOL, input: card, project_path: "/proj", hard_limits: &[] }
}

fn remembered(card: &Value) -> bool {
    let rule = matches_rule("collab:create", "create", &shape(card));
    assert_eq!(rule, approval_pattern_for(&shape(card)).is_some_and(|p| p.kind == "collab:create"), "{card}");
    rule
}

fn plain() -> Value {
    json!({"title":"Fix it","task":"fix the bug","provider":"claude"})
}

fn on_codex(kind: &str) -> Value {
    json!({"title":"Fix it","task":"fix the bug","provider":"codex","kind":kind})
}

#[tokio::test]
async fn a_codex_create_is_still_a_create_card_and_the_remembered_rule_covers_it() {
    for (kind, reason) in [("code", None), ("media", None), ("codex-only", Some("needs native video input"))] {
        let dir = tempfile::tempdir().unwrap();
        let server = world(dir.path(), "claude", 0.5);
        collab_settings(&server, json!({}));
        let mut args = on_codex(kind);
        if let Some(reason) = reason {
            args["kindReason"] = json!(reason);
        }
        let (card, created) = asked(&server, args).await;
        assert_eq!(card["kind"], "create", "{card}");
        assert_eq!(card["workKind"], kind, "{card}");
        assert_eq!(card["kindReason"].as_str(), reason, "{card}");
        assert_eq!(card["providerId"], "codex", "{card}");
        assert!(remembered(&card), "{card}");
        assert_eq!((&created["providerId"], &created["kind"]), (&json!("codex"), &json!(kind)), "{created}");
    }
}

#[tokio::test]
async fn a_create_routed_from_codex_to_claude_is_still_a_create_card_and_the_remembered_rule_covers_it() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.75);
    collab_settings(&server, json!({}));
    let (card, _) = asked(&server, on_codex("review")).await;
    assert_eq!((&card["kind"], &card["workKind"], &card["providerId"]), (&json!("create"), &json!("review"), &json!("claude")), "{card}");
    assert_eq!((&card["routed"]["from"], &card["routed"]["to"]), (&json!("codex"), &json!("claude")), "{card}");
    assert!(remembered(&card), "{card}");
}

/// A Claude chat asked for on Claude has no work kind to show: the reserve does not look at it.
#[tokio::test]
async fn a_claude_create_card_names_no_work_kind() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.5);
    collab_settings(&server, json!({}));
    let (card, _) = asked(&server, plain()).await;
    assert_eq!(card["kind"], "create");
    assert!(card.get("workKind").is_none(), "{card}");
}

#[tokio::test]
async fn a_manager_chat_is_asked_by_default_and_not_once_the_setting_is_off() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.5);
    make_manager(&server);
    for settings in [json!({}), json!({"askBeforeManagerCreate": true})] {
        collab_settings(&server, settings);
        asked(&server, plain()).await;
    }
    collab_settings(&server, json!({"askBeforeManagerCreate": false}));
    unasked(&server, plain()).await;
    unasked(&server, on_codex("code")).await;
}

#[tokio::test]
async fn an_ordinary_or_child_chat_is_still_asked_with_the_manager_setting_off() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.5);
    collab_settings(&server, json!({"askBeforeManagerCreate": false}));
    asked(&server, plain()).await;
    // The same chat as the child of the project's manager: being created by the manager gives it nothing.
    {
        let db = server._db_anchor.lock().unwrap();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('mgr','demo','Manager','2026-12-01T00:00:00.000Z')", []).unwrap();
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) SELECT path,path,'mgr','claude','user',1 FROM projects WHERE name='demo'",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO chat_spawns(child,parent) VALUES(?1,'mgr')", [CALLER]).unwrap();
    }
    asked(&server, plain()).await;
}

/// A new chat that gets more rights than the manager asking for it is the user's decision, whatever the setting says.
#[tokio::test]
async fn a_manager_create_that_gives_more_rights_is_still_asked_with_the_setting_off() {
    // (the manager's mode, the project's mode for new chats): one step up, and into a Bypass nobody allowed.
    for (caller, project) in [("default", "acceptEdits"), ("acceptEdits", "bypassPermissions")] {
        let dir = tempfile::tempdir().unwrap();
        let server = world(dir.path(), "claude", 0.5);
        make_manager(&server);
        collab_settings(&server, json!({"askBeforeManagerCreate": false}));
        modes(&server, caller, project);
        let (card, _) = asked(&server, on_codex("code")).await;
        assert_eq!((&card["kind"], &card["permissionMode"]), (&json!("create"), &json!(project)), "{card}");
        assert_eq!(card["moreRightsThanCreator"]["creatorMode"], caller, "{card}");
        assert!(!remembered(&card), "{card}");
    }
}

/// Bypass nobody allowed asks even when nothing else does.
#[tokio::test]
async fn a_create_into_a_bypass_nobody_allowed_is_asked_with_every_question_off() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.5);
    make_manager(&server);
    collab_settings(&server, json!({"askBeforeCreate": false, "askBeforeManagerCreate": false}));
    modes(&server, "acceptEdits", "bypassPermissions");
    asked(&server, plain()).await;
}

#[tokio::test]
async fn the_assistants_codex_create_is_asked_and_never_matches_a_remembered_rule() {
    let dir = tempfile::tempdir().unwrap();
    let server = world(dir.path(), "claude", 0.5);
    collab_settings(&server, json!({"askBeforeCreate": false, "askBeforeManagerCreate": false}));
    {
        let db = server._db_anchor.lock().unwrap();
        db.execute("INSERT INTO assistant_sessions VALUES(?,'claude','PPM Assistant','2026-12-01T00:00:00.000Z')", [ASSISTANT_CHAT]).unwrap();
    }
    let _chat = server.chats.insert_test_handle(&server, "__assistant__", std::path::PathBuf::from("/assistant"), ASSISTANT_CHAT, "thinking");
    let running = tokio::spawn(call_with_deliver(
        server.clone(),
        "__assistant__".into(),
        ASSISTANT_CHAT.into(),
        json!({"title":"Fix it","task":"fix the bug","project":"demo","provider":"codex","kind":"code"}),
        |p: &str| matches!(p, "claude" | "codex"),
        |_, _, _, _, _, _, _, _| async { Ok(()) },
    ));
    let card = answer_card(&server, ASSISTANT_CHAT, &running).await;
    assert_eq!((&card["kind"], &card["workKind"], &card["askedBy"]), (&json!("create"), &json!("code"), &json!("assistant")), "{card}");
    assert!(!remembered(&card), "{card}");
    let out = running.await.unwrap().unwrap();
    assert_ne!(out["isError"], true, "{out}");
}
