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
async fn grant(body: Value) -> Result<http::Reply, api::Failure> {
    #[cfg(test)]
    let endpoint = TEST_GRANT_URL.try_with(Clone::clone).unwrap_or_else(|_| "https://api.anthropic.com/v1/oauth/token".into());
    #[cfg(not(test))]
    let endpoint = "https://api.anthropic.com/v1/oauth/token";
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
    let r =
        grant(json!({"grant_type":"refresh_token","client_id":CLIENT,"refresh_token":old})).await?;
    if !(200..300).contains(&r.status) {
        return Err(api::bad(format!(
            "Token refresh failed for account {id}: {} {}",
            r.status,
            String::from_utf8_lossy(&r.body)
        )));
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
