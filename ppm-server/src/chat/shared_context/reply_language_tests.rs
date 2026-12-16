//! `manager-reply-language.test.ts` (994bc0213, ppm/260): a manager chat learns the user's language from their own words
//! and is reminded of it on the turns another chat, a schedule or PPM starts, in the PPM block of that very message.
//! After a compaction a manager answered such turns in English: its rules named no language and sat hundreds of
//! thousands of tokens behind the turn.
use super::*;
use crate::assistant::reply_language::{language_reminder_entry, ReplyLanguage};

const NAMED_RULE: &str = "The user writes in Vietnamese. Write every reply, card and end-of-turn summary in Vietnamese,";

fn from_session(body: &str, project: &str, assistant: bool) -> String {
    let mut meta = serde_json::json!({"version":1,"sessionId":"6e714757-eefd-4f45-bcc8-d60682159cc8","providerId":"claude","projectName":project,"title":"Setup UK server","sentAt":"2026-12-11T14:35:00.000Z"});
    if assistant {
        meta["kind"] = "assistant".into();
        meta["title"] = "PPM Assistant".into();
    }
    format!("{body}\n\n<ppm-from-session-v1>\nMessage from another AI.\n{meta}\n</ppm-from-session-v1>")
}

#[tokio::test(flavor = "multi_thread")]
async fn is_learned_from_the_user_s_words_and_reminded_only_on_turns_the_user_did_not_start() {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("lang-demo");
    std::fs::create_dir_all(&proj).unwrap();
    let home = tmp.path().join("home");
    let server = crate::test_server(home.clone());
    let path = proj.to_string_lossy().into_owned();
    let seed = path.clone();
    api::db(server.clone(), move |db| {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('lang-demo',?1,0)", [&seed])?;
        for (n, id) in ["manager-chat-02", "plain-chat-02"].iter().enumerate() {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'lang-demo','New Chat',?2)",
                rusqlite::params![id, format!("2026-12-11T00:00:0{n}.000Z")],
            )?;
        }
        let key = crate::chat::remembered_approvals::project_key(&seed);
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?2,'manager-chat-02','claude','user',1)",
            rusqlite::params![key, seed],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let send = |id: &'static str, origin: &'static str, message: String| {
        let server = server.clone();
        let proj = proj.clone();
        async move {
            let turn = prepare_for_turn(
                &server,
                TurnInput {
                    provider_id: "claude",
                    session_id: id,
                    project: "lang-demo",
                    project_path: &proj,
                    message: &message,
                    is_design: false,
                    is_extension_bound: false,
                    from_telegram: origin == "telegram",
                    wake_context: None,
                    ui_summary: None,
                    origin,
                },
            )
            .await;
            commit_turn(&server, &turn).await;
            turn.shared_context.unwrap_or_default()
        }
    };
    let reminder = language_reminder_entry(ReplyLanguage::Vietnamese);
    let from_child = || from_session("The audit chat finished: 3 checks passed.", "lang-demo", false);

    // Nothing learned yet: no reminder, and the rule names no language.
    let ctx = send("manager-chat-02", "session", from_child()).await;
    assert!(!ctx.contains(&reminder) && !ctx.contains(NAMED_RULE), "{ctx}");

    // A bare OK says nothing.
    assert!(!send("manager-chat-02", "ws", "OK".into()).await.contains(NAMED_RULE));

    // The user writes in Vietnamese: this very turn's rules name it, and the user's turn gets no reminder.
    let ctx = send("manager-chat-02", "ws", "Chưa gửi tin cho Andy nhé, em kiểm lại thread trước đã".into()).await;
    assert!(ctx.contains(NAMED_RULE), "{ctx}");
    assert!(!ctx.contains(&reminder));

    // Another chat's report: reminded, last in PPM's block, with the rules unchanged and not sent again.
    let ctx = send("manager-chat-02", "session", from_child()).await;
    assert!(ctx.ends_with(&reminder), "{ctx}");
    assert!(!ctx.contains(NAMED_RULE));

    // A schedule's prompt and PPM's own notice: reminded too.
    for origin in ["schedule", "ppm_ui"] {
        let ctx = send("manager-chat-02", origin, "PPM Tasks — handed-off work needs you".into()).await;
        assert!(ctx.contains(&reminder), "{origin}: {ctx}");
    }

    // A compaction: the next report carries the rules again, naming the language, and the reminder after them. The
    // learned language outlives the process, on disk.
    server.shared_context.forget(&Snapshots::key("claude", "manager-chat-02"), None);
    let ctx = send("manager-chat-02", "session", from_child()).await;
    assert!(ctx.contains(NAMED_RULE));
    assert!(ctx.ends_with(&reminder));
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(home.join("user-reply-language.json")).unwrap()).unwrap();
    assert_eq!(saved["language"], "Vietnamese");

    // The Assistant's message: no reminder (it passes the answer on itself).
    let ctx = send("manager-chat-02", "session", from_session("Miu hỏi tiến độ release", "lang-demo", true)).await;
    assert!(!ctx.contains(&reminder));

    // A chat that is not a manager never gets one.
    assert!(!send("plain-chat-02", "session", from_child()).await.contains(&reminder));
}
