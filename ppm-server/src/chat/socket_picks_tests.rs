//! A chat's model and effort picks made by another chat (`Chats::apply_picks`, behind `session_set_model`): kept for the
//! chat, the footer chip's own follow-up for an open chat (`take_pick`), a running turn left alone, and every tab told.

use super::*;
use crate::chat::session_picks::Pick;

fn setup() -> (tempfile::TempDir, Server, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let home = tmp.path().join("ppm-home");
    std::fs::create_dir_all(&home).unwrap();
    let server = crate::test_server(home);
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
    (tmp, server, proj)
}

fn handle_for(server: &Server, proj: &std::path::Path, provider: Provider, sid: &str, phase: &str) -> Handle {
    Handle {
        server: server.weak.clone(),
        project: "demo".into(),
        project_path: proj.to_path_buf(),
        provider,
        wakes: mpsc::channel(1).0,
        cards: Arc::default(),
        tab_results: broadcast::channel(4).0,
        preview: Arc::default(),
        commands: mpsc::channel(8).0,
        events: broadcast::channel(16).0,
        state: Arc::new(Mutex::new(json!({"sessionId": sid, "phase": phase, "pendingApproval": null, "permissionMode": "default"}))),
        deleted: Arc::default(),
        delete_scope: server.chats.begin_scope(),
        deleted_signal: tokio::sync::watch::channel(false).0,
        acks: Default::default(),
        ack_timeout: std::time::Duration::from_secs(10),
    }
}

async fn add_chat(server: &Server, sid: &str) {
    let id = sid.to_owned();
    api::db(server.clone(), move |db| {
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Chat','2026-12-10T00:00:00.000Z')", [&id])?;
        Ok(())
    })
    .await
    .unwrap();
}

fn picks(server: &Server, sid: &str) -> (Option<String>, Option<String>) {
    super::super::session_picks::stored(&crate::storage::open_known(&server.home, Some(server.db_id)).unwrap(), sid).unwrap()
}

/// An open, warm Claude chat in `phase`, registered with the server.
async fn open_claude_chat(server: &Server, proj: &std::path::Path, phase: &str) -> (String, Handle) {
    let sid = uuid::Uuid::new_v4().to_string();
    add_chat(server, &sid).await;
    let handle = handle_for(server, proj, Provider::Claude, &sid, phase);
    // A tab has attached to it: every greeting after the first carries the effort.
    handle.state.lock().unwrap()["mcpNeedsAuth"] = json!([]);
    {
        let mut p = handle.preview.lock().unwrap();
        p.warm = true;
        p.effort_status = Some(json!({"requested": "high"}));
    }
    server.chats.0.lock().unwrap().insert(format!("demo/{sid}"), handle.clone());
    (sid, handle)
}

#[tokio::test]
async fn an_idle_chat_keeps_its_picks_drops_its_warm_cli_and_its_tabs_are_told() {
    let (_tmp, server, proj) = setup();
    let (sid, handle) = open_claude_chat(&server, &proj, "idle").await;
    let mut tab = handle.events.subscribe();
    let applied = server.chats.apply_picks(&server, &sid, &Pick::Set("claude-sonnet-5-5".into()), &Pick::Set("low".into())).await.unwrap();
    assert!(!applied.running);
    assert_eq!(picks(&server, &sid), (Some("claude-sonnet-5-5".into()), Some("low".into())), "kept for the chat, where its next turn reads them");
    let preview = handle.preview.lock().unwrap();
    assert!(!preview.warm, "the Claude CLI kept for the chat is released, as the footer chip does, so the next turn starts a new one");
    assert_eq!(preview.teardown_reason.as_deref(), Some("set_model"));
    assert!(preview.effort_status.is_none(), "a new model's effort levels are asked again");
    assert!(!preview.picks_stale, "an idle chat needs no stale mark: its CLI is gone");
    drop(preview);
    let frame = tab.try_recv().expect("every tab is sent the chat's state");
    assert_eq!((frame["type"].as_str(), frame["model"].as_str(), frame["effort"].as_str()), (Some("session_state"), Some("claude-sonnet-5-5"), Some("low")));
    assert!(frame.get("streamSeq").is_none(), "a sequence number would make a tab that holds it drop the frame");
}

#[tokio::test]
async fn a_running_turn_finishes_on_the_old_picks_and_its_cli_is_not_reused_as_it_is() {
    let (_tmp, server, proj) = setup();
    let (sid, handle) = open_claude_chat(&server, &proj, "streaming").await;
    let applied = server.chats.apply_picks(&server, &sid, &Pick::Set("claude-haiku-5-5".into()), &Pick::Keep).await.unwrap();
    assert!(applied.running);
    assert_eq!(picks(&server, &sid), (Some("claude-haiku-5-5".into()), None));
    let preview = handle.preview.lock().unwrap();
    assert!(preview.warm, "a running turn's process is not cut off");
    assert!(preview.picks_stale, "the turn after it starts a new process on the new picks");
}

#[tokio::test]
async fn a_codex_chat_and_a_closed_chat_just_keep_the_picks_for_their_next_turn() {
    let (_tmp, server, proj) = setup();
    let sid = uuid::Uuid::new_v4().to_string();
    add_chat(&server, &sid).await;
    let handle = handle_for(&server, &proj, Provider::Codex, &sid, "streaming");
    server.chats.0.lock().unwrap().insert(format!("demo/{sid}"), handle.clone());
    let applied = server.chats.apply_picks(&server, &sid, &Pick::Set("gpt-6.1-sol".into()), &Pick::Set("high".into())).await.unwrap();
    assert!(applied.running);
    assert_eq!(picks(&server, &sid), (Some("gpt-6.1-sol".into()), Some("high".into())));
    assert!(!handle.preview.lock().unwrap().picks_stale, "a Codex turn reads the picks at its own start");

    let closed = uuid::Uuid::new_v4().to_string();
    add_chat(&server, &closed).await;
    let applied = server.chats.apply_picks(&server, &closed, &Pick::Keep, &Pick::Set("max".into())).await.unwrap();
    assert!(!applied.running, "no open chat, nothing running");
    assert_eq!(picks(&server, &closed), (None, Some("max".into())), "an effort alone leaves the model as it was");
    server.chats.apply_picks(&server, &closed, &Pick::Set("gpt-6.1-sol".into()), &Pick::Clear).await.unwrap();
    assert_eq!(picks(&server, &closed), (Some("gpt-6.1-sol".into()), None), "Clear drops the chat's own pick, the other stays");
}
