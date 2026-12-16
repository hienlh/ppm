//! `delegated-chat-context-entry.test.ts`: a chat another chat handed work to ended its turns with "Tell me when to
//! continue" (08/12/2026, chat trading 2a0c9d21) and left a background `wait` running past the CLI's 2-hour limit
//! (09/12/2026, chat 97762c36): nobody read the question, and the kill opened nothing that answered. Such a chat is told,
//! in PPM's own context entry, how to stop without leaving anyone waiting.
use super::entries::{delegated_chat_entry, DelegatedChatTools, BACKGROUND_WAIT_MAX_MIN, CLI_BACKGROUND_LIMIT_MIN, DELEGATED_CHAT_HEADING};
use super::*;

#[test]
fn says_how_to_stop_without_leaving_anyone_waiting_naming_only_the_tools_the_chat_has() {
    let all = delegated_chat_entry(DelegatedChatTools { send_to_session: true, memory_wait: true, schedule: true, claude_cli: true });
    assert!(all.contains("it does not read your replies"));
    assert!(!all.contains("nobody watches"));
    assert!(all.starts_with(DELEGATED_CHAT_HEADING));
    assert!(all.contains("Never end a turn waiting to be told to go on"));
    assert!(all.contains("`send_to_session`"));
    assert!(all.contains("`memory_wait`"));
    assert!(all.contains("session schedule"));
    assert!(all.contains(&format!("after {} hours", CLI_BACKGROUND_LIMIT_MIN / 60)));
    assert!(all.contains(&format!("at most {BACKGROUND_WAIT_MAX_MIN} minutes")));
    // The 2-hour kill is the Claude CLI's: a Codex chat is not told about it.
    assert!(!delegated_chat_entry(DelegatedChatTools { send_to_session: true, memory_wait: true, schedule: true, claude_cli: false }).contains("hours"));
    let none = delegated_chat_entry(DelegatedChatTools { send_to_session: false, memory_wait: false, schedule: false, claude_cli: true });
    assert!(!none.contains("`send_to_session`"));
    assert!(!none.contains("`memory_wait`"));
    assert!(!none.contains("session schedule"));
    assert!(none.contains("a question card"));
}

/// The exact text, so a change of wording is a deliberate one (the reference's lines, all tools on).
#[test]
fn the_entry_reads_as_the_reference_writes_it() {
    let all = delegated_chat_entry(DelegatedChatTools { send_to_session: true, memory_wait: true, schedule: true, claude_cli: true });
    assert_eq!(
        all,
        "Working for another chat (PPM):\n\
Another chat handed you this work, and it does not read your replies: when your turn ends, nothing starts you again unless you arranged it or the user writes to you.\n\
- Never end a turn waiting to be told to go on (\"tell me when…\", \"let me know when…\", \"should I continue?\") unless in that same turn you show a question card (ask the user), or message the chat that gave you the work with `send_to_session`, or call `memory_wait`. A question left only in your reply reaches no one.\n\
- Need a decision: ask with a question card, or ask the chat that gave you the work through `send_to_session`. Need free memory: call `memory_wait`, then end your turn; PPM wakes you. Need to come back later: create a session schedule for this chat.\n\
- A background command (`wait`, `sleep`, a polling loop) is killed by the CLI after 2 hours: keep each one to at most 90 minutes, and wait longer with the tools above instead. When one ends, answer its notification."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn goes_to_a_chat_another_chat_opened_never_to_one_nobody_delegated_to_a_manager_or_a_slash_command() {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("delegated-demo");
    std::fs::create_dir_all(&proj).unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let path = proj.to_string_lossy().into_owned();
    let seed = path.clone();
    api::db(server.clone(), move |db| {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('delegated-demo',?1,0)", [&seed])?;
        for (n, id) in ["parent-chat-01", "child-chat-01", "plain-chat-01", "manager-chat-01"].iter().enumerate() {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'delegated-demo','New Chat',?2)",
                rusqlite::params![id, format!("2026-12-09T00:00:0{n}.000Z")],
            )?;
        }
        db.execute("INSERT INTO chat_spawns(child,parent) VALUES('child-chat-01','parent-chat-01'),('manager-chat-01','parent-chat-01')", [])?;
        let key = crate::chat::remembered_approvals::project_key(&seed);
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?2,'manager-chat-01','claude','user',1)",
            rusqlite::params![key, seed],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let context = |id: &'static str, message: &'static str| {
        let server = server.clone();
        let proj = proj.clone();
        async move {
            let turn = prepare_for_turn(
                &server,
                TurnInput {
                    provider_id: "claude",
                    session_id: id,
                    project: "delegated-demo",
                    project_path: &proj,
                    message,
                    is_design: false,
                    is_extension_bound: false,
                    from_telegram: false,
                    wake_context: None,
                    ui_summary: None,
                    origin: "ws",
                },
            )
            .await;
            turn.shared_context.unwrap_or_default()
        }
    };
    assert!(context("child-chat-01", "go on").await.contains(DELEGATED_CHAT_HEADING));
    assert!(!context("plain-chat-01", "go on").await.contains(DELEGATED_CHAT_HEADING));
    assert!(!context("manager-chat-01", "go on").await.contains(DELEGATED_CHAT_HEADING));
    assert!(!context("child-chat-01", "/compact").await.contains(DELEGATED_CHAT_HEADING));
}
