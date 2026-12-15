use super::*;
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

#[tokio::test]
async fn usage_import_returns_before_probe_skips_disabled_and_survives_failure() {
    let release=Arc::new(tokio::sync::Semaphore::new(0));
    let calls=Arc::new(AtomicUsize::new(0));
    let (r,c)=(release.clone(),calls.clone());
    let app=axum::Router::new().route("/api/oauth/usage",axum::routing::get(move || {
        let (r,c)=(r.clone(),c.clone());
        async move {
            let n=c.fetch_add(1,Ordering::SeqCst);
            if n==0 { r.acquire().await.unwrap().forget(); }
            (if n==0 {StatusCode::OK} else {StatusCode::INTERNAL_SERVER_ERROR}, axum::Json(json!({"five_hour":{"utilization":37,"resets_at":"2027-01-01T00:00:00Z"}})))
        }
    }));
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base=format!("http://{}",listener.local_addr().unwrap());
    let task=tokio::spawn(async move {axum::serve(listener,app).await.unwrap();});
    let home=tempfile::tempdir().unwrap();let server=crate::test_server(home.path().to_path_buf());
    let row=|id,status| json!({"id":id,"label":"Alex","access_token":"sk-ant-oat01-test-only","refresh_token":"","status":status,"expires_at":chrono::Utc::now().timestamp()+28800});
    let backup=seal(&json!([row("temporary-import","active"),row("disabled-import","disabled")]),"test-password").unwrap();
    super::super::claude_usage::TEST_BASE.scope(base.clone(),async {
        let response=tokio::time::timeout(std::time::Duration::from_secs(3),import_with(server.clone(),OriginalUri("/api/accounts/import".parse().unwrap()),json!({"data":backup.to_string(),"password":"test-password"}))).await.expect("import must not wait for the held probe").unwrap();
        assert_eq!(response.0["data"]["imported"],2);
    }).await;
    release.add_permits(1);
    tokio::time::timeout(std::time::Duration::from_secs(3),async {
        loop {
            let usage={let db=server._db_anchor.lock().unwrap();super::super::claude_usage::latest(&db,"temporary-import").unwrap()};
            if usage["session"]["utilization"]==0.37 {break;}
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    tokio::time::sleep(super::super::ACCOUNT_STAGGER + std::time::Duration::from_millis(100)).await;
    assert_eq!(calls.load(Ordering::SeqCst),1,"disabled account was not sampled after the stagger");
    let backup=seal(&json!([row("failed-import","active")]),"test-password").unwrap();
    super::super::claude_usage::TEST_BASE.scope(base,async {
        let response=import_with(server.clone(),OriginalUri("/api/accounts/import".parse().unwrap()),json!({"data":backup.to_string(),"password":"test-password"})).await.unwrap();
        assert_eq!(response.0["data"]["imported"],1);
    }).await;
    tokio::time::timeout(std::time::Duration::from_secs(3),async {
        while super::super::claude_usage::read_error("failed-import").is_none() {tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
    }).await.unwrap();
    let db=server._db_anchor.lock().unwrap();
    assert!(store::account(&db,"claude","failed-import").unwrap().is_some());
    assert_eq!(super::super::claude_usage::latest(&db,"disabled-import").unwrap(),json!({}));
    task.abort();
}
