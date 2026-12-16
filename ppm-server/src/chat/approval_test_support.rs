use super::*;

pub(super) async fn run_probe(
    server: &Server,
    proj_dir: &std::path::Path,
    cli_path: &std::path::Path,
    sid: &str,
    mode: &str,
    prompt: &str,
) -> (Vec<Value>, Vec<Value>) {
    let (events_tx, mut events_rx) = broadcast::channel(64);
    let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"idle","pendingApproval":null})));
    let cards: Arc<Mutex<Cards>> = Default::default();
    let preview: Arc<Mutex<Preview>> = Default::default();
    let (cmd_tx, cmd_rx) = mpsc::channel(16);
    let (wakes_tx, wakes_rx) = mpsc::channel(4);
    let (deleted_tx, deleted_rx) = tokio::sync::watch::channel(false);
    let delete_scope = server.chats.begin_scope();
    let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cards_watch = cards.clone();
    let state_watch = state.clone();
    let mut turn = Turn {
        provider: Provider::Claude,
        acp: None,
        claude_warm: None,
        cancel_origin: None,
        last_error: None,
        cards: cards.clone(),
        acks: Default::default(),
        preview: preview.clone(),
        project: "demo".into(),
        server: server.clone(),
        id: sid.to_owned(),
        cwd: proj_dir.to_path_buf(),
        events: events_tx.clone(),
        state: state.clone(),
        deleted: deleted.clone(),
        delete_scope: delete_scope.clone(),
        started: false,
        queue: Default::default(),
        held_cards: Vec::new(),
        trace: Arc::new(Mutex::new(crate::session_trace::Recorder::new(
            (*server.home).clone(),
            sid.to_owned(),
            "claude",
            server.vault.scrubber.clone(),
            Box::new(Vec::new),
        ))),
        bash_spy_tasks: Default::default(),
    };
    server.chats.0.lock().unwrap().insert(
        format!("demo/{sid}"),
        Handle {
            server: server.weak.clone(),
            project_path: proj_dir.to_path_buf(),
            project: "demo".into(),
            provider: Provider::Claude,
            wakes: wakes_tx,
            deleted_signal: deleted_tx,
            acks: turn.acks.clone(),
            ack_timeout: std::time::Duration::from_secs(10),
            cards,
            tab_results: broadcast::channel(1).0,
            preview,
            commands: cmd_tx.clone(),
            events: events_tx,
            state,
            deleted,
            delete_scope,
        },
    );
    let mut inbox = CommandInbox::new(cmd_rx, wakes_rx, deleted_rx, turn.acks.clone());
    let cli = cli_path.as_os_str().to_os_string();
    let mode_s = mode.to_owned();
    let prompt = prompt.to_owned();
    let exec = tokio::spawn(async move {
        turn.execute_with_cli(
            json!({
                "type": "message",
                "content": prompt,
                "permissionMode": mode_s,
                "clientMessageId": uuid::Uuid::new_v4().to_string(),
                "_fromUserSocket": true,
            }),
            false,
            &mut inbox,
            cli,
        )
        .await
    });

    let mut approval_cards = Vec::new();
    let mut auto_approved = Vec::new();
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), events_rx.recv())
            .await
            .expect("event timeout")
            .expect("event recv");
        match ev["type"].as_str() {
            Some("approval_request") => {
                let req_id = ev["requestId"].as_str().unwrap().to_owned();
                let question = ev["tool"] == "AskUserQuestion";
                approval_cards.push(ev);
                let ClaimOutcome::Claimed { token, .. } =
                    cards_watch.lock().unwrap().claim(&state_watch.lock().unwrap(), &req_id)
                else {
                    panic!("expected claimable card for {req_id}");
                };
                cmd_tx
                    .send(json!({
                        "type": "approval_response",
                        "requestId": req_id,
                        "_claimToken": token,
                        "approved": !req_id.starts_with("hard-limit"),
                        "_fromUserSocket": true,
                        "_answerBy": "ws",
                        "data": if question { json!({"Continue?":"Yes"}) } else { json!({"scope": if req_id.starts_with("chat-") { Some("chat") } else if req_id.starts_with("project-") { Some("project") } else { None }}) },
                        "_allowRemember": !req_id.starts_with("chat-") && !req_id.starts_with("project-"),
                        "_recordRemember": true,
                    }))
                    .await
                    .unwrap();
            }
            Some("auto_approved") => auto_approved.push(ev),
            Some("done") => break,
            _ => {}
        }
    }
    exec.await.unwrap().expect("execute_with_cli");
    (approval_cards, auto_approved)
}
