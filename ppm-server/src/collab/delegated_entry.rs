//! What a chat another chat handed work to is told, as PPM's own shared-context entry (re-sent when it changes, after a
//! compaction and after an error, like the manager's): how to stop a turn without leaving anyone waiting. The chat
//! that handed the work over does not read its replies, so a turn that ends asking to be told when to go on may reach
//! no one, and a long background `wait` is cut off by the Claude CLI and may never be answered. Both happened: a chat
//! ended its turn with "Tell me when to continue" and no card, and another's background `wait` was killed at the CLI's
//! two-hour mark, then sat silent for nineteen hours. The entry names only the tools the chat has (Settings → Tools).
use crate::assistant::settings_entries::ppm_tool_on;
use rusqlite::Connection;
use serde_json::Value;

/// The Claude CLI kills a background command after this long.
pub(crate) const CLI_BACKGROUND_LIMIT_MIN: u32 = 120;
/// The longest a chat should let one background wait or poll run, well inside that limit.
pub(crate) const BACKGROUND_WAIT_MAX_MIN: u32 = 90;

pub(crate) const DELEGATED_CHAT_HEADING: &str = "Working for another chat (PPM):";

#[derive(Clone, Copy, Debug)]
pub(crate) struct DelegatedChatTools {
    pub send_to_session: bool,
    pub memory_wait: bool,
    pub schedule: bool,
    /// The chat runs on the Claude CLI, whose two-hour kill of background commands it is told about.
    pub claude_cli: bool,
}

pub(crate) fn delegated_chat_entry(tools: DelegatedChatTools) -> String {
    let mut ways = vec!["show a question card (ask the user)"];
    if tools.send_to_session {
        ways.push("message the chat that gave you the work with `send_to_session`");
    }
    if tools.memory_wait {
        ways.push("call `memory_wait`");
    }
    let mut decide = format!(
        "- Need a decision: ask with a question card{}.",
        if tools.send_to_session { ", or ask the chat that gave you the work through `send_to_session`" } else { "" }
    );
    if tools.memory_wait {
        decide.push_str(" Need free memory: call `memory_wait`, then end your turn; PPM wakes you.");
    }
    if tools.schedule {
        decide.push_str(" Need to come back later: create a session schedule for this chat.");
    }
    let mut lines = vec![
        DELEGATED_CHAT_HEADING.to_owned(),
        "Another chat handed you this work, and it does not read your replies: when your turn ends, nothing starts you again unless you arranged it or the user writes to you.".to_owned(),
        format!(
            "- Never end a turn waiting to be told to go on (\"tell me when…\", \"let me know when…\", \"should I continue?\") unless in that same turn you {}. A question left only in your reply reaches no one.",
            ways.join(", or ")
        ),
        decide,
    ];
    if tools.claude_cli {
        lines.push(format!(
            "- A background command (`wait`, `sleep`, a polling loop) is killed by the CLI after {} hours: keep each one to at most {BACKGROUND_WAIT_MAX_MIN} minutes{}. When one ends, answer its notification.",
            CLI_BACKGROUND_LIMIT_MIN / 60,
            if tools.memory_wait || tools.schedule { ", and wait longer with the tools above instead" } else { "" }
        ));
    }
    lines.join("\n")
}

/// The entry for this chat's turn, or `None` when no other chat handed it work. `session_tools`: the turn carries PPM's
/// session tools server.
pub(crate) fn delegated_chat_entry_for(db: &Connection, session_id: &str, provider_id: &str, ai: &Value, session_tools: bool) -> Option<String> {
    if !crate::tasks::child_alerts::target::works_for_another_chat(db, session_id) {
        return None;
    }
    Some(delegated_chat_entry(DelegatedChatTools {
        send_to_session: session_tools && ppm_tool_on(ai, "send_to_session"),
        memory_wait: session_tools && ppm_tool_on(ai, "memory_wait"),
        schedule: session_tools && ppm_tool_on(ai, "session_schedule_create"),
        claude_cli: provider_id == "claude", // provider-lint: allow(the turn's own provider; only the Claude CLI kills long background commands)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        chat::shared_context,
        tasks::child_alerts::{
            target::works_for_another_chat,
            target_tests::{rig, Rig, CHILD, MANAGER},
        },
    };

    fn turn<'a>(r: &'a Rig, session: &'a str, message: &'a str) -> shared_context::TurnInput<'a> {
        shared_context::TurnInput {
            provider_id: "claude",
            session_id: session,
            project: "demo",
            project_path: std::path::Path::new(&r.path),
            message,
            message_id: None,
            origin: Some("ws"),
            is_design: false,
            is_extension_bound: false,
            from_telegram: false,
            telegram_recent: None,
            wake_context: None,
            ui_summary: None,
            attached: None,
        }
    }

    async fn context(r: &Rig, session: &str, message: &str) -> String {
        shared_context::prepare_for_turn(&r.server, turn(r, session, message)).await.shared_context.unwrap_or_default()
    }

    #[tokio::test]
    async fn goes_to_a_chat_another_chat_opened_and_never_to_one_nobody_delegated_to_a_manager_or_a_slash_command() {
        let r = rig();
        {
            let db = crate::tasks::store::open_db(&r.server).unwrap();
            assert!(works_for_another_chat(&db, CHILD));
            assert!(!works_for_another_chat(&db, "user-chat-1"));
            // The manager was itself opened by another chat, and is still never told.
            db.execute("INSERT INTO chat_spawns(child,parent) VALUES(?1,'user-chat-1')", [MANAGER]).unwrap();
            assert!(!works_for_another_chat(&db, MANAGER));
        }
        let child = context(&r, CHILD, "go on").await;
        assert!(child.contains(DELEGATED_CHAT_HEADING), "{child}");
        // Re-sent only when it changes: once a turn carried it, the next one does not.
        let prepared = shared_context::prepare_for_turn(&r.server, turn(&r, CHILD, "again")).await;
        assert!(prepared.shared_context.as_deref().unwrap_or("").contains(DELEGATED_CHAT_HEADING));
        shared_context::commit_turn(&r.server, &prepared).await;
        assert!(r.server.shared_context.has(&shared_context::Snapshots::key("claude", CHILD), shared_context::Part::Delegated));
        assert!(!context(&r, CHILD, "and again").await.contains(DELEGATED_CHAT_HEADING));
        assert!(!context(&r, "user-chat-1", "go on").await.contains(DELEGATED_CHAT_HEADING));
        assert!(!context(&r, MANAGER, "go on").await.contains(DELEGATED_CHAT_HEADING));
        assert!(!context(&r, "middle-chat-1", "/compact").await.contains(DELEGATED_CHAT_HEADING));
        assert!(context(&r, "middle-chat-1", "go on").await.contains(DELEGATED_CHAT_HEADING));
    }

    #[test]
    fn says_how_to_stop_without_leaving_anyone_waiting_naming_only_the_tools_the_chat_has() {
        let all = delegated_chat_entry(DelegatedChatTools { send_to_session: true, memory_wait: true, schedule: true, claude_cli: true });
        assert!(all.contains("it does not read your replies"), "{all}");
        assert!(!all.contains("nobody watches"));
        assert!(all.starts_with(DELEGATED_CHAT_HEADING));
        assert!(all.contains("Never end a turn waiting to be told to go on"));
        assert!(all.contains("`send_to_session`"));
        assert!(all.contains("`memory_wait`"));
        assert!(all.contains("session schedule"));
        assert!(all.contains(&format!("after {} hours", CLI_BACKGROUND_LIMIT_MIN / 60)));
        assert!(all.contains(&format!("at most {BACKGROUND_WAIT_MAX_MIN} minutes")));
        // The two-hour kill is the Claude CLI's: a Codex chat is not told about it.
        assert!(!delegated_chat_entry(DelegatedChatTools { send_to_session: true, memory_wait: true, schedule: true, claude_cli: false }).contains("hours"));
        let none = delegated_chat_entry(DelegatedChatTools { send_to_session: false, memory_wait: false, schedule: false, claude_cli: true });
        assert!(!none.contains("`send_to_session`"));
        assert!(!none.contains("`memory_wait`"));
        assert!(!none.contains("session schedule"));
        assert!(none.contains("a question card"));
    }

    #[test]
    fn reads_word_for_word_like_the_reference() {
        let all = delegated_chat_entry(DelegatedChatTools { send_to_session: true, memory_wait: true, schedule: true, claude_cli: true });
        assert_eq!(
            all,
            [
                "Working for another chat (PPM):",
                "Another chat handed you this work, and it does not read your replies: when your turn ends, nothing starts you again unless you arranged it or the user writes to you.",
                "- Never end a turn waiting to be told to go on (\"tell me when…\", \"let me know when…\", \"should I continue?\") unless in that same turn you show a question card (ask the user), or message the chat that gave you the work with `send_to_session`, or call `memory_wait`. A question left only in your reply reaches no one.",
                "- Need a decision: ask with a question card, or ask the chat that gave you the work through `send_to_session`. Need free memory: call `memory_wait`, then end your turn; PPM wakes you. Need to come back later: create a session schedule for this chat.",
                "- A background command (`wait`, `sleep`, a polling loop) is killed by the CLI after 2 hours: keep each one to at most 90 minutes, and wait longer with the tools above instead. When one ends, answer its notification.",
            ]
            .join("\n")
        );
    }
}
