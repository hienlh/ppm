use super::store;
use crate::{api, notifications::http, Server};
use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use url::Url;

const CLIENT: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const PLATFORM: &str = "https://platform.claude.com/oauth/code/callback";
const EXPIRED:&str="This sign-in link has expired — links last 10 minutes and end when PPM restarts. Click Login with Claude to get a new one.";
#[derive(Clone, Default)]
pub(crate) struct Pending(Arc<Mutex<HashMap<String, (Instant, String)>>>,Arc<Mutex<HashMap<String,std::sync::Weak<tokio::sync::Mutex<()>>>>>);

impl Pending{
    pub(super) fn operation(&self,operation:&str,id:&str)->Arc<tokio::sync::Mutex<()>>{
        let mut locks=self.1.lock().unwrap();
        locks.retain(|_,lock|lock.strong_count()>0);
        let slot=locks.entry(format!("{operation}/{id}")).or_default();
        if let Some(lock)=slot.upgrade(){return lock}
        let lock=Arc::new(tokio::sync::Mutex::new(()));
        *slot=Arc::downgrade(&lock);
        lock
    }
}
fn base(h: &HeaderMap) -> String {
    let header = |k: &str| h.get(k).and_then(|v| v.to_str().ok());
    if let Some(host) = header("x-forwarded-host") {
        return format!(
            "{}://{}",
            header("x-forwarded-proto").unwrap_or("http"),
            host
        );
    }
    header("origin")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("http://{}", header("host").unwrap_or("localhost")))
}
fn redirect(location: String) -> Response {
    (StatusCode::FOUND, [(header::LOCATION, location)]).into_response()
}
fn issue(s: &Server, redirect: &str, manual: bool) -> Result<(String, String), api::Failure> {
    use ring::rand::{SecureRandom, SystemRandom};
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 96];
    rng.fill(&mut bytes)
        .map_err(|_| api::bad("Random generation failed"))?;
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut nonce = [0; 16];
    rng.fill(&mut nonce)
        .map_err(|_| api::bad("Random generation failed"))?;
    let state = nonce.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut url = Url::parse("https://claude.ai/oauth/authorize").unwrap();
    url.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("client_id", CLIENT),
        ("redirect_uri", redirect),
        ("scope", "org:create_api_key user:profile user:inference"),
        ("state", &state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]);
    if manual {
        url.query_pairs_mut().append_pair("code", "true");
    }
    let mut pending = s.account_oauth.0.lock().unwrap();
    pending.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(600));
    pending.insert(state.clone(), (Instant::now(), verifier));
    Ok((url.into(), state))
}
pub(super) async fn url(State(s): State<Server>) -> api::Reply {
    let (url, state) = issue(&s, PLATFORM, true)?;
    Ok(api::ok(json!({"url":url,"state":state})))
}
pub(super) async fn start(State(s): State<Server>, h: HeaderMap) -> Result<Response, api::Failure> {
    let host = h
        .get("referer")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Url::parse(v).ok())
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|| base(&h));
    Ok(redirect(
        issue(&s, &format!("{host}/api/accounts/oauth/callback"), false)?.0,
    ))
}
fn refresh_expiry(data: &Value, now: i64) -> Option<i64> {
    for k in ["refresh_token_expires_in", "refresh_expires_in"] {
        if let Some(n) = data[k].as_f64().filter(|n| *n > 0.) {
            return Some(now + n as i64);
        }
    }
    for k in ["refresh_token_expires_at", "refresh_expires_at"] {
        if let Some(n) = data[k].as_f64().filter(|n| *n > 0.) {
            return Some(if n > 1e11 {
                (n / 1000.) as i64
            } else {
                n as i64
            });
        }
    }
    None
}
pub(super) async fn profile(token: &str) -> Result<http::Reply, String> {
    let bearer = format!("Bearer {token}");
    http::send(
        "GET",
        "https://api.anthropic.com/api/oauth/profile",
        &[
            ("Authorization", &bearer),
            ("anthropic-beta", "oauth-2025-04-20"),
            ("Accept", "application/json"),
            ("User-Agent", "ppm/1.0"),
        ],
        None,
        10,
        false,
    )
    .await
}
const TOKEN_URL: &str = "https://api.anthropic.com/v1/oauth/token";
/// A test points the token endpoint at a local stub; production always asks Anthropic.
#[cfg(test)]
static TEST_TOKEN_URL: Mutex<Option<String>> = Mutex::new(None);
#[cfg(test)]
fn token_url() -> String {
    TEST_TOKEN_URL.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| TOKEN_URL.into())
}
#[cfg(not(test))]
fn token_url() -> String {
    TOKEN_URL.into()
}
async fn grant(body: Value) -> Result<http::Reply, api::Failure> {
    // A test points the endpoint at a stub for one task (`TEST_GRANT_URL`) or for the process (`TEST_TOKEN_URL`).
    #[cfg(test)]
    let endpoint = TEST_GRANT_URL.try_with(Clone::clone).unwrap_or_else(|_| token_url());
    #[cfg(not(test))]
    let endpoint = token_url();
    http::send(
        "POST",
        &endpoint,
        &[("Content-Type", "application/json")],
        Some(http::Body::Text(&body.to_string())),
        15,
        false,
    )
    .await
    .map_err(api::bad)
}

#[cfg(test)]
tokio::task_local! { pub(crate) static TEST_GRANT_URL: String; }
/// Waits before the second and third try of a refresh (TS `postRefreshGrant`: `[2_000, 6_000]`, three 15 s attempts).
const REFRESH_BACKOFF: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(6)];
fn refresh_backoff() -> [Duration; 2] {
    // A test must not sleep 8 s per case; the real schedule is pinned by its own test.
    if cfg!(test) { [Duration::from_millis(1); 2] } else { REFRESH_BACKOFF }
}
/// POSTs the refresh grant, retrying 429, 5xx and a failure to get any answer after `backoff` (TS
/// `postRefreshGrant`, ppm/125). A refresh runs at the point of use, inside the window before the token is needed, so
/// one network blip or rate limit that spends the only attempt costs the turn: the 5-minute sweep is too late. These
/// leave the refresh token intact, so asking again is safe. The last answer is returned whatever it is.
async fn post_refresh_grant(body: &Value, label: &str, secrets: &[&str], backoff: &[Duration]) -> Result<http::Reply, api::Failure> {
    let mut attempt = 0;
    loop {
        let retry_in = backoff.get(attempt).copied();
        attempt += 1;
        match grant(body.clone()).await {
            Ok(r) if retry_in.is_some() && (r.status == 429 || r.status >= 500) => {
                log_warn!("accounts", "Transient {} refreshing {label} — retrying in {}ms", r.status, retry_in.unwrap().as_millis());
            }
            Ok(r) => return Ok(r),
            Err(e) => {
                let Some(wait) = retry_in else { return Err(e) };
                log_warn!("accounts", "Network error refreshing {label} ({}) — retrying in {}ms", scrub(&e.1, secrets), wait.as_millis());
            }
        }
        tokio::time::sleep(retry_in.unwrap()).await;
    }
}
async fn complete(
    s: Server,
    code: &str,
    state: &str,
    uri: &str,
    manual: bool,
) -> Result<Value, api::Failure> {
    let saved = s
        .account_oauth
        .0
        .lock()
        .unwrap()
        .remove(state)
        .filter(|(t, _)| t.elapsed() < Duration::from_secs(600))
        .ok_or_else(|| {
            if manual {
                api::Failure(StatusCode::GONE, EXPIRED.into())
            } else {
                api::bad("Invalid or expired OAuth state")
            }
        })?;
    let result=async {
        let mut body=json!({"grant_type":"authorization_code","client_id":CLIENT,"code":code,"redirect_uri":uri,"code_verifier":saved.1});
        if manual{body["state"]=json!(state)}
        let r=grant(body).await?;
        let data:Value=serde_json::from_slice(&r.body).unwrap_or_default();
        if !(200..300).contains(&r.status){
            let reason=data["error_description"].as_str().or_else(||data["error"].as_str()).map(|s|s.trim_end_matches('.').to_owned()).unwrap_or_else(||format!("HTTP {}",r.status));
            return Err(api::bad(format!("Claude did not accept this code: {reason}. Paste the whole code again, or click Cancel and Login with Claude to start over.")))
        }
        let token=data["access_token"].as_str().ok_or_else(||api::bad("Missing access token"))?;
        let p=match profile(token).await{Ok(r) if r.status==200=>serde_json::from_slice::<Value>(&r.body).unwrap_or_default(),_=>Value::Null};
        let email=p.pointer("/account/email").or_else(||data.pointer("/account/email_address")).and_then(Value::as_str).unwrap_or_default().to_owned();
        let display=p.pointer("/account/display_name").or_else(||p.pointer("/account/full_name")).and_then(Value::as_str);
        let label=if manual{display.map(|n|p.pointer("/organization/name").and_then(Value::as_str).map_or_else(||n.to_owned(),|o|format!("{n} ({o})")))}else{None};
        let home=s.home.clone();
        api::db(s.clone(),move|db|{
            let now=chrono::Utc::now().timestamp();
            let mut a=store::all(db,"claude")?.into_iter().find(|a|(!email.is_empty() && a["email"]==email) || p.pointer("/account/uuid").is_some_and(|id|a.pointer("/profileData/account/uuid")==Some(id))).unwrap_or_else(||json!({"id":uuid::Uuid::new_v4().to_string(),"label":null,"priority":0,"totalRequests":0,"lastUsedAt":null,"createdAt":now,"status":"active"}));
            if label.is_some(){a["label"]=json!(label)}
            a["email"]=json!(email);if !p.is_null()||a.get("profileData").is_none(){a["profileData"]=p}
            a["grantedAt"]=json!(now);a["expiresAt"]=json!(data["expires_in"].as_i64().map(|n|n+now));a["refreshExpiresAt"]=json!(refresh_expiry(&data,now));a["reauthRequired"]=json!(false);a["cooldownUntil"]=Value::Null;
            if a["status"]!="disabled"{a["status"]=json!("active")}
            store::save(db,&home,"claude",&a,&json!({"accessToken":data["access_token"],"refreshToken":data["refresh_token"]}))?;
            Ok(a)
        }).await
    }.await;
    if let Ok(a) = &result {
        if let Some(id) = a["id"].as_str() {
            let _ = super::claude_usage::sample(s.clone(), id.into()).await;
        }
    }
    if manual && result.is_err() {
        s.account_oauth
            .0
            .lock()
            .unwrap()
            .insert(state.to_owned(), saved);
    }
    result
}
pub(super) async fn exchange(State(s): State<Server>, crate::body::Body(body, _): crate::body::Body<Value, crate::body::Uncaught500>) -> api::Reply {
    let missing = || api::bad("code and state are required");
    let pasted = body["code"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(missing)?
        .trim();
    let dialog = body["state"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(missing)?;
    let mut parts = pasted.split('#');
    let code = parts.next().unwrap_or_default();
    if code.is_empty() {
        return Err(api::bad("The pasted text has no code before the #. Copy the whole code Claude shows and paste it again."));
    }
    Ok(api::ok(
        complete(
            s,
            code,
            parts.next().filter(|v| !v.is_empty()).unwrap_or(dialog),
            PLATFORM,
            true,
        )
        .await?,
    ))
}
pub(super) async fn callback(
    State(s): State<Server>,
    h: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let host = base(&h);
    let result = match (q.get("code"), q.get("state"), q.get("error")) {
        (Some(code), Some(state), None) if !code.is_empty() && !state.is_empty() => complete(
            s,
            code,
            state,
            &format!("{host}/api/accounts/oauth/callback"),
            false,
        )
        .await
        .map(|_| ())
        .map_err(|e| e.1),
        (_, _, err) => Err(err.cloned().unwrap_or_else(|| "missing_params".into())),
    };
    let query = match result {
        Ok(()) => "success=1".to_string(),
        Err(e) => format!(
            "error={}",
            url::form_urlencoded::byte_serialize(e.as_bytes())
                .collect::<String>()
                .replace('+', "%20")
        ),
    };
    redirect(format!("{host}/#/settings/accounts?{query}"))
}
/// TS `rejected`: the OAuth server turned the refresh token itself down, which only a new sign-in repairs.
fn is_rejection(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body);
    text.contains("invalid_grant") || text.contains("invalid_request")
}
/// `text` with every given secret and every `sk-ant-…` run blotted out. The OAuth error body names no token, but a log
/// line is the wrong place to find out it sometimes does.
fn scrub(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_owned();
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        out = out.replace(secret, "[redacted]");
    }
    static KEY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    KEY.get_or_init(|| regex::Regex::new(r"sk-ant-[A-Za-z0-9_-]*").unwrap())
        .replace_all(&out, "[redacted]")
        .into_owned()
}
/// `<status> <first 300 characters of the body>`, as the TS log line has it. Scrubbed before it is cut, so a secret
/// straddling the cut cannot slip past the pattern.
fn failure_detail(status: u16, body: &[u8], secrets: &[&str]) -> String {
    let body = scrub(&String::from_utf8_lossy(body), secrets);
    format!("{status} {}", body.chars().take(300).collect::<String>())
}
pub(crate) async fn refresh(s: Server, id: String, force: bool) -> Result<(), api::Failure> {
    refresh_if_current(s, id, force, None).await
}

pub(super) async fn refresh_if_current(s: Server, id: String, force: bool, rejected: Option<&str>) -> Result<(), api::Failure> {
    let _guard=s.account_oauth.operation("refresh",&id).lock_owned().await;
    let home = s.home.clone();
    let lookup = id.clone();
    let (mut a, mut t) = api::db(s.clone(), move |db| {
        Ok((
            store::account(db, "claude", &lookup)?
                .ok_or_else(|| api::bad(format!("Account {lookup} not found")))?,
            store::tokens(db, &home, "claude", &lookup)?.unwrap_or_default(),
        ))
    })
    .await?;
    if let Some(token) = rejected {
        if a["status"] != "active" {
            return Err(api::bad("Account unavailable"));
        }
        if t["accessToken"].as_str().is_some_and(|current| current != token)
            && a["expiresAt"].as_i64().is_none_or(|end|end-chrono::Utc::now().timestamp()>60) {
            return Ok(());
        }
    }
    let old = t["refreshToken"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            api::bad(format!(
                "Account {id} has no refresh token (temporary account)"
            ))
        })?;
    let now = chrono::Utc::now().timestamp();
    if !force && a["expiresAt"].as_i64().is_some_and(|v| v - now > 60) {
        return Ok(());
    }
    let label = a["label"].as_str().unwrap_or(&id).to_owned();
    let body = json!({"grant_type":"refresh_token","client_id":CLIENT,"refresh_token":old});
    let r = match post_refresh_grant(&body, &label, &[old], &refresh_backoff()).await {
        Ok(r) => r,
        Err(e) => {
            // Not a verdict on the grant (no answer in three tries), so nothing is marked; the sweep tries again.
            log_warn!("accounts", "Refresh failed for {label} ({id}): {}", scrub(&e.1, &[old]));
            return Err(e);
        }
    };
    if !(200..300).contains(&r.status) {
        let detail = failure_detail(r.status, &r.body, &[old]);
        if is_rejection(&r.body) {
            // TS `_doRefreshAccessToken`: another process may have rotated the token between our read and this call,
            // which makes this rejection stale. The expiry we read tells: only a rejection that still stands is final.
            let (before, lookup) = (a["expiresAt"].as_i64(), id.clone());
            let marked = api::db(s.clone(), move |db| {
                let Some(mut current) = store::account(db, "claude", &lookup)? else { return Ok(false) };
                if current["expiresAt"].as_i64().filter(|e| *e != 0).is_some_and(|e| Some(e) != before) {
                    return Ok(false);
                }
                // The refresh token stays: it is usually rotated elsewhere rather than dead, and a re-import can recover it.
                current["reauthRequired"] = json!(true);
                store::update(db, "claude", &current)?;
                Ok(true)
            })
            .await?;
            if marked {
                log_error!("accounts", "account {label} ({id}) refresh token rejected — sign-in required ({detail}; token kept for recovery)");
            } else {
                log_debug!("accounts", "Refresh for {label} ({id}) failed with a rejection but the stored token changed — another session refreshed it");
                return Ok(());
            }
        } else {
            // 429, 5xx or another refusal: the grant itself stands.
            log_warn!("accounts", "Refresh failed for {label} ({id}): {detail}");
        }
        return Err(api::bad(format!("Token refresh failed for account {id}: {detail}")));
    }
    let response: Value = serde_json::from_slice(&r.body)?;
    t["accessToken"] = response
        .get("access_token")
        .filter(|v| v.is_string())
        .cloned()
        .ok_or_else(|| api::bad("Missing access token"))?;
    if let Some(v) = response.get("refresh_token").filter(|v| v.is_string()) {
        t["refreshToken"] = v.clone()
    }
    a["expiresAt"] = json!(response["expires_in"].as_i64().map(|v| now + v));
    if let Some(v) = refresh_expiry(&response, now) {
        a["refreshExpiresAt"] = json!(v)
    }
    let home = s.home.clone();
    api::db(s, move |db| {
        let mut current =
            store::account(db, "claude", &id)?.ok_or_else(|| api::bad("Account not found"))?;
        for k in ["expiresAt", "refreshExpiresAt"] {
            current[k] = a[k].clone()
        }
        current["reauthRequired"] = json!(false);
        store::save(db, &home, "claude", &current, &t)
    })
    .await
}
pub(super) async fn refresh_route(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    refresh(s, id, false).await?;
    Ok(api::ok(json!({"refreshed":true})))
}

#[cfg(test)]
mod refresh_failure_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const OLD_REFRESH: &str = "sk-ant-ort01-refresh-old";
    const REJECTED: &str = r#"{"error":"invalid_grant","error_description":"Refresh token not found or invalid"}"#;
    const GRANTED: &str = r#"{"access_token":"sk-ant-oat01-new","refresh_token":"sk-ant-ort01-refresh-new","expires_in":3600}"#;

    static SERIAL: Mutex<()> = Mutex::new(());
    /// Holds the token endpoint for one test (they share one process-wide address) and puts it back.
    struct Endpoint(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);
    impl Endpoint {
        fn hold() -> Self {
            Self(SERIAL.lock().unwrap_or_else(|e| e.into_inner()))
        }
        fn point_at(&self, url: &str) {
            *TEST_TOKEN_URL.lock().unwrap_or_else(|e| e.into_inner()) = Some(url.into());
        }
    }
    impl Drop for Endpoint {
        fn drop(&mut self) {
            *TEST_TOKEN_URL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    /// A token endpoint that answers every request with `status` and `body`, counting them; `before` runs as each arrives.
    async fn stub(status: u16, body: &'static str, before: impl Fn() + Send + 'static) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/oauth/token", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let mut request = [0u8; 4096];
                let _ = sock.read(&mut request).await;
                counted.fetch_add(1, Ordering::SeqCst);
                before();
                let reply = format!(
                    "HTTP/1.1 {status} Stub\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            }
        });
        (url, hits)
    }

    fn seed(s: &Server, id: &str, reauth: bool, expires_at: i64) {
        let record = json!({"id":id,"label":format!("label-{id}"),"email":null,"expiresAt":expires_at,"status":"active","cooldownUntil":null,
            "priority":0,"totalRequests":0,"lastUsedAt":null,"createdAt":0,"reauthRequired":reauth});
        let db = s._db_anchor.lock().unwrap();
        store::save(&db, &s.home, "claude", &record, &json!({"accessToken":"sk-ant-oat01-old","refreshToken":OLD_REFRESH})).unwrap();
    }
    fn read(s: &Server, id: &str) -> (Value, Value) {
        let db = s._db_anchor.lock().unwrap();
        (store::account(&db, "claude", id).unwrap().unwrap(), store::tokens(&db, &s.home, "claude", id).unwrap().unwrap())
    }
    fn lapsed() -> i64 {
        chrono::Utc::now().timestamp() - 100
    }

    /// TS: `invalid_grant` ends the refresh-token family, so the account is marked for a new sign-in, and the token is
    /// kept, because on a multi-device setup it is usually rotated elsewhere rather than dead.
    #[tokio::test]
    async fn a_rejected_refresh_token_marks_the_account_and_keeps_the_token() {
        let endpoint = Endpoint::hold();
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed(&server, "a1", false, lapsed());
        let (url, hits) = stub(400, REJECTED, || {}).await;
        endpoint.point_at(&url);

        let failure = refresh(server.clone(), "a1".into(), false).await.unwrap_err();

        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let (account, tokens) = read(&server, "a1");
        assert_eq!(account["reauthRequired"], true);
        assert_eq!(tokens["refreshToken"], OLD_REFRESH, "the refresh token must stay for recovery");
        assert_eq!(tokens["accessToken"], "sk-ant-oat01-old");
        assert!(failure.1.contains("400") && failure.1.contains("invalid_grant"), "{}", failure.1);
        assert!(!failure.1.contains(OLD_REFRESH));
    }

    /// TS: a rejection another process already recovered from (the stored expiry moved since we read it) is stale.
    #[tokio::test]
    async fn a_rejection_after_another_process_rotated_the_token_is_not_final() {
        let endpoint = Endpoint::hold();
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed(&server, "a1", false, lapsed());
        let elsewhere = server.clone();
        let (url, _) = stub(400, REJECTED, move || {
            let db = elsewhere._db_anchor.lock().unwrap();
            let mut a = store::account(&db, "claude", "a1").unwrap().unwrap();
            a["expiresAt"] = json!(chrono::Utc::now().timestamp() + 3600);
            store::update(&db, "claude", &a).unwrap();
        })
        .await;
        endpoint.point_at(&url);

        assert!(refresh(server.clone(), "a1".into(), false).await.is_ok());

        assert_eq!(read(&server, "a1").0["reauthRequired"], false);
    }

    /// TS: 429, 5xx and any other refusal leave the grant standing, so nothing is marked.
    #[tokio::test]
    async fn a_refusal_that_is_not_a_rejection_marks_nothing() {
        let endpoint = Endpoint::hold();
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed(&server, "a1", false, lapsed());
        for (status, body) in [(429, r#"{"error":{"type":"rate_limit_error"}}"#), (503, "upstream down"), (400, r#"{"error":"invalid_client"}"#)] {
            let (url, hits) = stub(status, body, || {}).await;
            endpoint.point_at(&url);
            let failure = refresh(server.clone(), "a1".into(), false).await.unwrap_err();
            // 429 and 5xx are asked three times (ppm/125); any other refusal once.
            assert_eq!(hits.load(Ordering::SeqCst), if status == 400 { 1 } else { 3 }, "{status}");
            assert!(failure.1.contains(&status.to_string()), "{}", failure.1);
            assert_eq!(read(&server, "a1").0["reauthRequired"], false, "{status} must not mark the account");
        }
    }

    /// ppm/125, TS `postRefreshGrant`: the schedule is 2 s then 6 s, three attempts.
    #[test]
    fn the_refresh_is_asked_three_times_two_seconds_then_six_apart() {
        assert_eq!(REFRESH_BACKOFF, [Duration::from_secs(2), Duration::from_secs(6)]);
    }

    /// A 429 or 5xx that passes on the second try is a refresh that worked, and nothing is marked.
    #[tokio::test]
    async fn a_transient_refusal_that_clears_is_retried_and_succeeds() {
        let endpoint = Endpoint::hold();
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed(&server, "a1", false, lapsed());
        for first in [429u16, 503] {
            // Answers `first` once, then the grant.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            endpoint.point_at(&format!("http://{}/v1/oauth/token", listener.local_addr().unwrap()));
            let hits = Arc::new(AtomicUsize::new(0));
            let counted = hits.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { return };
                    let mut request = [0u8; 4096];
                    let _ = sock.read(&mut request).await;
                    let (status, body) = if counted.fetch_add(1, Ordering::SeqCst) == 0 { (first, "slow down") } else { (200, GRANTED) };
                    let reply = format!(
                        "HTTP/1.1 {status} Stub\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(reply.as_bytes()).await;
                }
            });
            refresh(server.clone(), "a1".into(), true).await.unwrap();
            assert_eq!(hits.load(Ordering::SeqCst), 2, "{first}");
            let (account, tokens) = read(&server, "a1");
            assert_eq!(tokens["accessToken"], "sk-ant-oat01-new");
            assert_eq!(account["reauthRequired"], false);
        }
    }

    /// A rejection is a verdict, not a blip: asked once.
    #[tokio::test]
    async fn a_rejection_is_not_retried() {
        let endpoint = Endpoint::hold();
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed(&server, "a1", false, lapsed());
        let (url, hits) = stub(400, REJECTED, || {}).await;
        endpoint.point_at(&url);
        assert!(refresh(server.clone(), "a1".into(), false).await.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(read(&server, "a1").0["reauthRequired"], true);
    }

    /// No answer at all is no verdict either.
    #[tokio::test]
    async fn no_answer_from_the_token_endpoint_marks_nothing() {
        let endpoint = Endpoint::hold();
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed(&server, "a1", false, lapsed());
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        endpoint.point_at(&format!("http://{}/v1/oauth/token", closed.local_addr().unwrap()));
        drop(closed);

        assert!(refresh(server.clone(), "a1".into(), false).await.is_err());

        assert_eq!(read(&server, "a1").0["reauthRequired"], false);
    }

    /// A new sign-in (or a refresh that works) puts the account back in play.
    #[tokio::test]
    async fn a_successful_refresh_clears_the_mark() {
        let endpoint = Endpoint::hold();
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed(&server, "a1", true, lapsed());
        let (url, _) = stub(200, GRANTED, || {}).await;
        endpoint.point_at(&url);

        refresh(server.clone(), "a1".into(), false).await.unwrap();

        let (account, tokens) = read(&server, "a1");
        assert_eq!(account["reauthRequired"], false);
        assert!(account["expiresAt"].as_i64().unwrap() > chrono::Utc::now().timestamp() + 3000);
        assert_eq!(tokens["accessToken"], "sk-ant-oat01-new");
        assert_eq!(tokens["refreshToken"], "sk-ant-ort01-refresh-new");
    }

    /// The usage sweep skips an account that needs a new sign-in, and an account the OAuth server rejects is asked
    /// once, not every five minutes for days (TS logged 17,510 attempts on one install before it recorded this).
    #[tokio::test]
    async fn the_sweep_asks_a_rejected_account_once_and_skips_one_that_needs_signing_in() {
        let endpoint = Endpoint::hold();
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        seed(&server, "marked", true, lapsed());
        seed(&server, "fresh-rejection", false, lapsed());
        let (url, hits) = stub(400, REJECTED, || {}).await;
        endpoint.point_at(&url);

        super::super::sweep_claude_accounts(&server).await;
        assert_eq!(hits.load(Ordering::SeqCst), 1, "only the account not yet marked is asked");
        assert_eq!(read(&server, "fresh-rejection").0["reauthRequired"], true);
        assert_eq!(read(&server, "marked").0["reauthRequired"], true);

        super::super::sweep_claude_accounts(&server).await;
        assert_eq!(hits.load(Ordering::SeqCst), 1, "a marked account is not asked again");
    }

    #[test]
    fn only_invalid_grant_and_invalid_request_are_rejections() {
        assert!(is_rejection(br#"{"error":"invalid_grant"}"#));
        assert!(is_rejection(br#"{"error":"invalid_request","error_description":"x"}"#));
        assert!(!is_rejection(br#"{"error":"invalid_client"}"#));
        assert!(!is_rejection(b"rate limited"));
        assert!(!is_rejection(b""));
    }

    #[test]
    fn a_failure_line_never_holds_a_token_and_is_cut_to_300_characters() {
        let line = failure_detail(400, br#"{"error":"invalid_grant","hint":"sk-ant-ort01-abc_DEF-123 and mine-secret"}"#, &["mine-secret"]);
        assert_eq!(line, r#"400 {"error":"invalid_grant","hint":"[redacted] and [redacted]"}"#);

        // The secret straddles character 300: redacting after the cut would leave its first half in the log.
        let body = format!("{}{}", "x".repeat(290), "sk-ant-oat01-abcdefghijklmnopqrstuvwxyz");
        let line = failure_detail(500, body.as_bytes(), &[]);
        assert!(!line.contains("sk-ant"), "{line}");
        assert_eq!(line, format!("500 {}[redacted]", "x".repeat(290)));

        let long = "y".repeat(1000);
        assert_eq!(failure_detail(502, long.as_bytes(), &[]).chars().count(), "502 ".len() + 300);
        assert_eq!(failure_detail(204, b"", &[]), "204 ");
    }
}
