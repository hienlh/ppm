use super::*;

#[tokio::test]
async fn successful_codex_turn_clears_persisted_stop_and_replay_state() {
    let temp=tempfile::tempdir().unwrap();
    let server=crate::test_server(temp.path().to_path_buf());
    let sid="00000000-0000-4000-8000-000000000322";
    server._db_anchor.lock().unwrap().execute("INSERT INTO chat_sessions(id,title,created) VALUES(?1,'fixture','now')",[sid]).unwrap();
    let state=Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"idle","turnStop":null})));
    let (events,mut received)=broadcast::channel(32);
    let turn=Turn {
        provider:Provider::Codex,acp:None,claude_warm:None,cancel_origin:None,last_error:None,
        cards:Default::default(),acks:Default::default(),preview:Default::default(),project:"__assistant__".into(),
        server:server.clone(),id:sid.into(),cwd:temp.path().to_path_buf(),events,state:state.clone(),
        deleted:Default::default(),delete_scope:server.chats.begin_scope(),started:true,queue:Default::default(),held_cards:Vec::new(),
        trace:Arc::new(Mutex::new(crate::session_trace::Recorder::new((*server.home).clone(),sid.into(),"codex",server.vault.scrubber.clone(),Box::new(Vec::new)))),
        bash_spy_tasks:Default::default(),
    };
    let fixture:Value=serde_json::from_str(include_str!("../accounts/codex_credit_fixtures.json")).unwrap();
    turn.record_provider_stop(fixture["error"]["error"]["message"].as_str().unwrap(),Some("success")).await.unwrap();
    assert!(state.lock().unwrap()["turnStop"].is_object());
    turn.clear_provider_stop().await.unwrap();
    assert!(state.lock().unwrap()["turnStop"].is_null());
    assert_eq!(server._db_anchor.lock().unwrap().query_row("SELECT count(*) FROM chat_turn_stops WHERE id=?1",[sid],|r|r.get::<_,i64>(0)).unwrap(),0);
    let mut cleared=false;
    while let Ok(event)=received.try_recv() { if event["type"]=="turn_stop" && event["stop"].is_null() {cleared=true;} }
    assert!(cleared,"connected clients receive an explicit clear before done");
    // A later failure is not erased by the old successful turn.
    turn.record_provider_stop("A new failure",Some("error_during_execution")).await.unwrap();
    assert_eq!(state.lock().unwrap()["turnStop"]["message"],"A new failure");
}
