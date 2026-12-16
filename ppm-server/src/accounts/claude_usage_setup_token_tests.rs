//! A `claude setup-token` token (valid a year, scope `user:inference` only) against a fake Anthropic API: the usage
//! endpoint refuses it with 403 "scope requirement", and the reading comes from a one-token message's
//! `anthropic-ratelimit-unified-*` headers instead (TS `fetchUsageFromRateLimitHeaders`).
use super::*;
use axum::{
    body::Bytes,
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Router,
};
use std::sync::{Arc, Mutex};

/// One request the fake saw: method, path, `Authorization`, body.
type Seen = Arc<Mutex<Vec<(String, String, String, String)>>>;

/// How the fake answers each route: status, extra headers, body.
#[derive(Clone)]
struct Answers {
    usage: (u16, Vec<(&'static str, String)>, String),
    message: (u16, Vec<(&'static str, String)>, String),
    profile: (u16, String),
    count_tokens: u16,
}

const SCOPE_403: &str = r#"{"type":"error","error":{"type":"permission_error","message":"OAuth token does not meet scope requirement user:profile"}}"#;

fn reply(status: u16, headers: &[(&'static str, String)], body: String) -> Response {
    let mut r = (StatusCode::from_u16(status).unwrap(), body).into_response();
    for (k, v) in headers {
        r.headers_mut().insert(*k, HeaderValue::from_str(v).unwrap());
    }
    r
}

async fn fake(answers: Answers) -> (String, Seen, tokio::task::JoinHandle<()>) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let app = Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
        let (log, a) = (log.clone(), answers.clone());
        async move {
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
            log.lock().unwrap().push((method.to_string(), uri.path().to_owned(), auth, String::from_utf8_lossy(&body).into_owned()));
            match uri.path() {
                "/api/oauth/usage" => reply(a.usage.0, &a.usage.1, a.usage.2),
                "/v1/messages" => reply(a.message.0, &a.message.1, a.message.2),
                "/api/oauth/profile" => reply(a.profile.0, &[], a.profile.1),
                "/v1/messages/count_tokens" => reply(a.count_tokens, &[], "{}".into()),
                _ => reply(404, &[], String::new()),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base, seen, handle)
}

fn limit_headers(five: &str, seven: &str, five_reset: i64, seven_reset: i64) -> Vec<(&'static str, String)> {
    vec![
        ("anthropic-ratelimit-unified-5h-utilization", five.into()),
        ("anthropic-ratelimit-unified-5h-reset", five_reset.to_string()),
        ("anthropic-ratelimit-unified-7d-utilization", seven.into()),
        ("anthropic-ratelimit-unified-7d-reset", seven_reset.to_string()),
    ]
}

fn scope_refused(message: (u16, Vec<(&'static str, String)>, String)) -> Answers {
    Answers { usage: (403, vec![], SCOPE_403.into()), message, profile: (403, SCOPE_403.into()), count_tokens: 200 }
}

#[tokio::test]
async fn a_setup_token_reads_its_5_hour_and_weekly_windows_from_a_message_s_headers() {
    let now = chrono::Utc::now().timestamp();
    let (five_reset, seven_reset) = (now + 2 * 3600, now + 3 * 86_400);
    let (base, seen, server) = fake(scope_refused((200, limit_headers("0.42", "0.1", five_reset, seven_reset), r#"{"type":"message"}"#.into()))).await;
    let token = "sk-ant-oat01-setup-token-fake-a";
    let (usage, _) = fetch_at(&base, token).await.unwrap();
    assert_eq!(usage["source"], SOURCE_RATE_LIMIT_HEADERS);
    assert_eq!(usage["session"]["utilization"], 0.42);
    assert_eq!(usage["session"]["windowHours"], 5);
    assert_eq!(usage["weekly"]["utilization"], 0.1);
    assert_eq!(usage["weekly"]["windowHours"], 168);
    let reset = chrono::DateTime::parse_from_rfc3339(usage["session"]["resetsAt"].as_str().unwrap()).unwrap();
    assert_eq!(reset.timestamp(), five_reset);
    assert!(usage["session"]["resetsInMinutes"].as_i64().is_some_and(|m| (119..=120).contains(&m)));
    assert!(usage.get("weeklyScoped").is_none() && usage.get("limitResets").is_none(), "headers carry neither");
    // What the caps read back out of the stored reading: both windows, no Fable.
    let sample = crate::accounts::usage_caps::sample_of(&usage, 0);
    assert_eq!(sample.session.unwrap().util, 0.42);
    assert!(sample.weekly.is_some() && sample.fable.is_none());

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "the usage endpoint, then one message: {seen:?}");
    assert_eq!((seen[0].0.as_str(), seen[0].1.as_str()), ("GET", "/api/oauth/usage"));
    assert_eq!((seen[1].0.as_str(), seen[1].1.as_str()), ("POST", "/v1/messages"));
    assert_eq!(seen[1].2, format!("Bearer {token}"));
    let body: Value = serde_json::from_str(&seen[1].3).unwrap();
    assert_eq!(body["model"], "claude-haiku-4-5");
    assert_eq!(body["max_tokens"], 1, "one output token: the read spends as little of the account as it can");
    server.abort();
}

/// A refused message still says which windows it was refused for: the reading an exhausted account most needs.
#[tokio::test]
async fn an_exhausted_setup_token_is_still_read_from_the_refusal_s_headers() {
    let now = chrono::Utc::now().timestamp();
    let (base, _, server) = fake(scope_refused((429, limit_headers("1.0", "0.97", now + 600, now + 86_400), "{}".into()))).await;
    let token = "sk-ant-oat01-setup-token-fake-b";
    let (usage, _) = fetch_at(&base, token).await.unwrap();
    assert_eq!(usage["session"]["utilization"], 1.0);
    assert_eq!(usage["weekly"]["utilization"], 0.97);
    assert!(cooling_down(token).is_none(), "a reading is not a 429 to back off from");
    server.abort();
}

#[tokio::test]
async fn a_429_with_no_headers_cools_the_token_down_and_any_other_answer_is_an_error() {
    let (base, _, server) = fake(scope_refused((429, vec![("retry-after", "120".into())], "{}".into()))).await;
    let token = "sk-ant-oat01-setup-token-fake-c";
    let e = fetch_account_at(&base, token, token).await.unwrap_err();
    assert_eq!(e.1, "Usage via message 429 — cooldown 120s");
    assert!(cooling_down(token).is_some());
    assert_eq!(cooldown_source(token), Some("message_probe"));
    cooldowns().remove(token);
    server.abort();

    let (base, _, server) = fake(scope_refused((401, vec![], "{}".into()))).await;
    let e = fetch_at(&base, "sk-ant-oat01-setup-token-fake-d").await.unwrap_err();
    assert_eq!(e.1, "Usage via message returned 401 with no rate-limit headers");
    server.abort();
}

/// Only a refusal for a missing scope sends a message: any other 403 (a revoked organisation, say) is an error, and
/// spends nothing.
#[tokio::test]
async fn another_403_sends_no_message() {
    let answers = Answers {
        usage: (403, vec![], r#"{"error":{"type":"permission_error","message":"Organization disabled"}}"#.into()),
        message: (200, limit_headers("0.5", "0.5", 0, 0), "{}".into()),
        profile: (403, String::new()),
        count_tokens: 200,
    };
    let (base, seen, server) = fake(answers).await;
    let e = fetch_at(&base, "sk-ant-oat01-setup-token-fake-e").await.unwrap_err();
    assert_eq!(e.1, "Usage API returned 403");
    assert_eq!(seen.lock().unwrap().len(), 1, "no message was sent");
    server.abort();
}

/// A normal sign-in still reads the usage endpoint, its Fable limit included, and never sends a message.
#[tokio::test]
async fn a_full_sign_in_reads_the_usage_endpoint_and_sends_no_message() {
    let body = json!({"five_hour":{"utilization":12.0,"resets_at":"2099-01-01T00:00:00Z"},"seven_day":{"utilization":30.0,"resets_at":"2099-01-05T00:00:00Z"}}).to_string();
    let answers = Answers { usage: (200, vec![], body), message: (500, vec![], String::new()), profile: (200, "{}".into()), count_tokens: 200 };
    let (base, seen, server) = fake(answers).await;
    let (usage, _) = fetch_at(&base, "sk-ant-oat01-full-sign-in").await.unwrap();
    assert!(usage.get("source").is_none());
    assert_eq!(usage["session"]["utilization"], 0.12);
    assert_eq!(usage["weekly"]["utilization"], 0.3);
    assert_eq!(seen.lock().unwrap().len(), 1);
    server.abort();
}

/// Adding the token: the profile read is refused for the scope, a free `count_tokens` proves it runs chats (TS
/// `verifyToken`'s `inferenceOnly`). A token `count_tokens` refuses is invalid.
#[tokio::test]
async fn a_setup_token_is_accepted_when_it_can_run_a_chat() {
    let (base, seen, server) = fake(scope_refused((200, vec![], "{}".into()))).await;
    let info = super::super::claude_accounts::verify_at(&base, "sk-ant-oat01-setup-token-fake-f").await;
    assert_eq!(info, json!({"valid":true,"authMethod":"oauth_token","inferenceOnly":true}));
    let paths: Vec<String> = seen.lock().unwrap().iter().map(|r| r.1.clone()).collect();
    assert_eq!(paths, ["/api/oauth/profile", "/v1/messages/count_tokens"]);
    server.abort();

    let mut refused = scope_refused((200, vec![], "{}".into()));
    refused.count_tokens = 401;
    let (base, _, server) = fake(refused).await;
    assert_eq!(super::super::claude_accounts::verify_at(&base, "sk-ant-oat01-setup-token-fake-g").await, json!({"valid":false}));
    server.abort();
}

#[test]
fn headers_with_one_window_or_none_read_as_expected() {
    let now = chrono::Utc::now();
    let v = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let only_week = usage_from_rate_limit_headers(&v(&["", "", "0.25", "0", ""]), now).unwrap();
    assert!(only_week.get("session").is_none());
    assert_eq!(only_week["weekly"]["utilization"], 0.25);
    assert_eq!(only_week["weekly"]["resetsAt"], "", "no reset given: none is made up");
    assert!(usage_from_rate_limit_headers(&v(&["", "", "", "", ""]), now).is_none());
    assert!(usage_from_rate_limit_headers(&v(&["NaN", "1", "abc", "1", ""]), now).is_none());
    assert!(is_missing_scope(403, SCOPE_403.as_bytes()));
    assert!(!is_missing_scope(401, SCOPE_403.as_bytes()) && !is_missing_scope(403, b"forbidden"));
}

#[tokio::test]
async fn usage_refresh_temporary_token_and_same_name_accounts_are_independent() {
    let mut answers = scope_refused((200, vec![], "{}".into()));
    answers.usage = (200, vec![], r#"{"five_hour":{"utilization":42,"resets_at":"2027-01-01T00:00:00Z"}}"#.into());
    let (base, seen, server) = fake(answers).await;
    let temp = tempfile::tempdir().unwrap();
    let s = crate::test_server(temp.path().to_path_buf());
    {
        let db = s._db_anchor.lock().unwrap();
        for id in ["usage-old-alex", "usage-new-alex"] {
            store::save(&db, &s.home, "claude", &json!({"id":id,"label":"Alex","status":"active","expiresAt":chrono::Utc::now().timestamp()+28800}), &json!({"accessToken":"sk-ant-oat01-shared-prefix-fake","refreshToken":""})).unwrap();
        }
    }
    cool_down("usage-old-alex", "3600", "Usage API");
    assert!(cooling_down("usage-new-alex").is_none());
    TEST_BASE.scope(base, async {
        let result = refresh_usage(State(s.clone()), Path("usage-new-alex".into())).await.unwrap();
        assert_eq!(result.0["data"]["session"]["utilization"], 0.42);
    }).await;
    assert_eq!(seen.lock().unwrap().len(), 1, "profile-scoped temporary token uses only the usage read");
    assert!(cooling_down("usage-old-alex").is_some());
    let db = s._db_anchor.lock().unwrap();
    assert_eq!(latest(&db,"usage-new-alex").unwrap()["session"]["utilization"],0.42);
    server.abort();
}

#[test]
fn usage_identity_requires_provider_uuid_not_name_email_or_org() {
    let a=json!({"id":"one","label":"Alex","email":"alex@example.test","profileData":{"account":{"uuid":"provider-one"},"organization":{"uuid":"org"}}});
    let mut b=a.clone(); b["id"]=json!("two");
    assert!(same_identity(&a,&b));
    b["profileData"]["account"]["uuid"]=json!("provider-two");
    assert!(!same_identity(&a,&b));
    b["profileData"]["account"]=json!({});
    assert!(!same_identity(&a,&b));
}

#[tokio::test]
async fn usage_duplicate_uuid_shares_cooldown_and_manual_refresh_honors_it() {
    let mut answers=scope_refused((200,vec![],"{}".into()));
    answers.usage=(429,vec![("retry-after","120".into())],"{}".into());
    let (base,seen,server)=fake(answers).await;
    let temp=tempfile::tempdir().unwrap();let s=crate::test_server(temp.path().to_path_buf());
    {
        let db=s._db_anchor.lock().unwrap();
        for (id,uuid) in [("uuid-one","same"),("uuid-two","same"),("uuid-other","other")] {
            store::save(&db,&s.home,"claude",&json!({"id":id,"label":"Alex","status":"active","profileData":{"account":{"uuid":uuid}}}),&json!({"accessToken":"sk-ant-oat01-test-duplicate"})).unwrap();
        }
    }
    TEST_BASE.scope(base,async {
        assert!(sample(s.clone(),"uuid-one".into()).await.is_err());
        assert!(refresh_usage(State(s.clone()),Path("uuid-two".into())).await.is_err());
    }).await;
    assert_eq!(seen.lock().unwrap().len(),1,"manual refresh must respect the provider deadline");
    let one=cooldowns().get("uuid-one").copied();
    let two=cooldowns().get("uuid-two").copied();
    assert_eq!(one,two);
    assert!(cooling_down("uuid-other").is_none());
    server.abort();
}

#[tokio::test]
async fn usage_stale_reset_allows_one_manual_retry_not_background_polling() {
    let mut answers = scope_refused((200, vec![], "{}".into()));
    answers.usage = (429, vec![("retry-after", "3600".into())], "{}".into());
    let (base, seen, server) = fake(answers).await;
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let id = "stale-reset-manual";
    {
        let db = s._db_anchor.lock().unwrap();
        store::save(&db,&s.home,"claude",&json!({"id":id,"status":"active"}),&json!({"accessToken":"sk-ant-oat-test-reset"})).unwrap();
        let now = chrono::Utc::now();
        let usage = json!({"lastFetchedAt":(now-chrono::Duration::hours(2)).to_rfc3339(),"weekly":{"resetsAt":(now-chrono::Duration::minutes(1)).to_rfc3339(),"utilization":1}});
        db.execute("INSERT INTO managed_usage(account_id,usage) VALUES (?,?)", [id,&usage.to_string()]).unwrap();
    }
    cool_down(id,"3600","Usage API");
    TEST_BASE.scope(base, async {
        assert!(sample(s.clone(),id.into()).await.is_err());
        assert_eq!(seen.lock().unwrap().len(),0);
        let error = refresh_usage(State(s.clone()),Path(id.into())).await.unwrap_err();
        assert!(error.1.contains("usage reads are rate-limited"));
        assert!(error.1.contains("not evidence that chat quota is exhausted"));
        assert_eq!(seen.lock().unwrap().len(),1);
        assert!(refresh_usage(State(s.clone()),Path(id.into())).await.is_err());
        assert!(sample(s.clone(),id.into()).await.is_err());
        assert_eq!(seen.lock().unwrap().len(),1);
    }).await;
    assert!(read_error(id).unwrap()["message"].as_str().unwrap().contains("Last shown usage may be stale"));
    assert_eq!(cooldown_source(id), Some("usage_endpoint"));
    cooldowns().remove(id);
    server.abort();
}
