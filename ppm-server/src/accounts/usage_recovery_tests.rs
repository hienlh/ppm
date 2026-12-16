use super::*;
use axum::{http::StatusCode, response::IntoResponse, routing::{get, post}, Router};
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

fn seed(s: &Server, id: &str, status: &str, reauth: bool, expiry: Value, oauth: bool, refresh: bool) {
    let db = s._db_anchor.lock().unwrap();
    let a = json!({"id":id,"label":id,"status":status,"reauthRequired":reauth,"expiresAt":expiry});
    let t = json!({"accessToken":if oauth {"sk-ant-oat-test-old"} else {"api-key-test"},"refreshToken":if refresh {"test-refresh"} else {""}});
    store::save(&db, &s.home, "claude", &a, &t).unwrap();
}

async fn fake(retry_status: u16, refresh_status: u16) -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    fake_with_gate(retry_status, refresh_status, None).await
}

async fn fake_with_gate(retry_status: u16, refresh_status: u16, gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>) -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let reads = Arc::new(AtomicUsize::new(0));
    let grants = Arc::new(AtomicUsize::new(0));
    let read_count = reads.clone();
    let grant_count = grants.clone();
    let app = Router::new()
        .route("/api/oauth/usage", get(move || {
            let count = read_count.fetch_add(1, Ordering::SeqCst);
            let gate = gate.clone();
            async move {
                if count == 0 {
                    if let Some((started, release)) = gate {
                        started.notify_one();
                        release.notified().await;
                    }
                }
                let status = if count == 0 {401} else {retry_status};
                (StatusCode::from_u16(status).unwrap(), axum::Json(json!({"five_hour":{"utilization":42}}))).into_response()
            }
        }))
        .route("/v1/oauth/token", post(move || {
            grant_count.fetch_add(1, Ordering::SeqCst);
            async move {
                (StatusCode::from_u16(refresh_status).unwrap(), axum::Json(json!({"access_token":"sk-ant-oat-test-new","expires_in":3600}))).into_response()
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    (base, reads, grants, task)
}

#[tokio::test]
async fn usage_recovery_reports_every_silent_skip_and_never_calls_provider() {
    for (reason, status, reauth, expiry, oauth) in [
        ("disabled", "disabled", false, Value::Null, true),
        ("reauth", "active", true, Value::Null, true),
        ("refresh_failed", "active", false, json!(1), true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let id = format!("skip-{reason}");
        seed(&s, &id, status, reauth, expiry, oauth, false);
        let (base, reads, grants, task) = fake(200, 200).await;
        claude_usage::TEST_BASE.scope(base, sweep_claude_accounts(&s)).await;
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert_eq!(grants.load(Ordering::SeqCst), 0);
        let error = claude_usage::read_error(&id).unwrap();
        assert_eq!(error["reason"], reason);
        assert!(!error["message"].as_str().unwrap().is_empty());
        assert!(!error.to_string().contains("sk-ant"));
        task.abort();
    }
}

#[tokio::test]
async fn usage_recovery_401_refreshes_once_then_saves_success() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let id = "recover-success";
    seed(&s, id, "active", false, Value::Null, true, true);
    claude_usage::record_skip(id, "refresh_failed", "Previous failure");
    let (base, reads, grants, task) = fake(200, 200).await;
    let result = oauth::TEST_GRANT_URL.scope(format!("{base}/v1/oauth/token"),
        claude_usage::TEST_BASE.scope(base, claude_usage::sample(s.clone(), id.into()))).await.unwrap();
    assert_eq!(result["session"]["utilization"], 0.42);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert_eq!(grants.load(Ordering::SeqCst), 1);
    assert!(claude_usage::read_error(id).is_none());
    assert_eq!(claude_usage::latest(&s._db_anchor.lock().unwrap(), id).unwrap()["session"]["utilization"], 0.42);
    task.abort();
}

#[tokio::test]
async fn usage_recovery_refresh_failure_requests_sign_in_without_retry() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let id = "recover-failed";
    seed(&s, id, "active", false, Value::Null, true, true);
    let (base, reads, grants, task) = fake(200, 400).await;
    let result = oauth::TEST_GRANT_URL.scope(format!("{base}/v1/oauth/token"),
        claude_usage::TEST_BASE.scope(base, claude_usage::sample(s, id.into()))).await;
    assert!(result.is_err());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(grants.load(Ordering::SeqCst), 1);
    let error = claude_usage::read_error(id).unwrap();
    assert_eq!(error["reason"], "refresh_failed");
    assert!(error["message"].as_str().unwrap().contains("sign in again"));
    assert!(!error.to_string().contains("sk-ant"));
    task.abort();
}

#[tokio::test]
async fn usage_recovery_second_401_does_not_loop_or_request_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let id = "recover-still-unauthorized";
    seed(&s, id, "active", false, Value::Null, true, true);
    let (base, reads, grants, task) = fake(401, 200).await;
    let result = oauth::TEST_GRANT_URL.scope(format!("{base}/v1/oauth/token"),
        claude_usage::TEST_BASE.scope(base, claude_usage::sample(s, id.into()))).await;
    assert!(result.is_err());
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert_eq!(grants.load(Ordering::SeqCst), 1);
    let error = claude_usage::read_error(id).unwrap();
    assert_eq!(error["message"], "Usage API returned 401");
    task.abort();
}

#[tokio::test]
async fn usage_recovery_401_without_refresh_token_requests_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let id = "recover-no-refresh";
    seed(&s, id, "active", false, Value::Null, true, false);
    let (base, reads, grants, task) = fake(200, 200).await;
    let result = claude_usage::TEST_BASE.scope(base, claude_usage::sample(s, id.into())).await;
    assert!(result.is_err());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(grants.load(Ordering::SeqCst), 0);
    assert_eq!(claude_usage::read_error(id).unwrap()["reason"], "refresh_failed");
    task.abort();
}

#[tokio::test]
async fn usage_recovery_api_key_has_no_usage_error_or_provider_call() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let id = "recover-api-key";
    seed(&s, id, "active", false, Value::Null, false, false);
    claude_usage::record_skip(id, "no_oauth_access", "Previous skip");
    let (base, reads, grants, task) = fake(200, 200).await;
    claude_usage::TEST_BASE.scope(base, sweep_claude_accounts(&s)).await;
    assert!(claude_usage::read_error(id).is_none());
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert_eq!(grants.load(Ordering::SeqCst), 0);
    task.abort();
}

#[tokio::test]
async fn usage_recovery_chat_and_poller_401_rotate_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let id = "recover-concurrent-chat";
    seed(&s, id, "active", false, Value::Null, true, true);
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (base, reads, grants, task) = fake_with_gate(200, 200, Some((started.clone(), release.clone()))).await;
    let chat = async {
        // Both requests used the old token. The chat handles its 401 first.
        started.notified().await;
        oauth::refresh_if_current(s.clone(), id.into(), true, Some("sk-ant-oat-test-old")).await.unwrap();
        release.notify_one();
    };
    let (result, ()) = oauth::TEST_GRANT_URL.scope(format!("{base}/v1/oauth/token"),
        claude_usage::TEST_BASE.scope(base, async {
            tokio::join!(claude_usage::sample(s.clone(), id.into()), chat)
        })).await;
    assert_eq!(result.unwrap()["session"]["utilization"], 0.42);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert_eq!(grants.load(Ordering::SeqCst), 1);
    assert!(claude_usage::read_error(id).is_none());
    task.abort();
}

#[tokio::test]
async fn usage_recovery_parked_during_401_is_skip_not_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let id = "recover-parked";
    seed(&s, id, "active", false, Value::Null, true, true);
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (base, reads, grants, task) = fake_with_gate(200, 200, Some((started.clone(), release.clone()))).await;
    let park = async {
        started.notified().await;
        seed(&s, id, "cooldown", false, Value::Null, true, true);
        release.notify_one();
    };
    let (result, ()) = oauth::TEST_GRANT_URL.scope(format!("{base}/v1/oauth/token"),
        claude_usage::TEST_BASE.scope(base, async {
            tokio::join!(claude_usage::sample(s.clone(), id.into()), park)
        })).await;
    assert_eq!(result.unwrap(), json!({}));
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(grants.load(Ordering::SeqCst), 0);
    let error = claude_usage::read_error(id).unwrap();
    assert_eq!(error["reason"], "account_unavailable");
    assert!(!error["message"].as_str().unwrap().contains("sign in"));
    task.abort();
}
