//! Sends a notification to every browser that turned push on, and to the PPM Android app through Firebase.
//! Standard Web Push, not the Firebase SDK: the browser picks the push service, PPM signs each request with its
//! own VAPID key, and nobody needs a Firebase project. The Android app registers an FCM token in the same list.
use super::super::http;
use super::{crypto, fcm, store};
use crate::{api, storage, Server};
use serde_json::{json, Value};
use std::path::Path;

/// Who push services may contact about this sender. RFC 8292 asks for a mailto: or https: URL.
const VAPID_SUBJECT: &str = "https://github.com/hienlh/ppm";
/// How long a push service keeps trying a phone that is offline. Older than this, the news is stale.
const TTL_SECONDS: u32 = 12 * 3600;
const SEND_TIMEOUT_S: u64 = 10;
const MAX_ENDPOINT_LENGTH: usize = 2048;

/// What the service worker gets.
pub struct Message {
    pub title: String,
    pub body: String,
    /// Path inside PPM to open on click, e.g. `/project/ppm?openChat=<id>`.
    pub path: String,
    pub tag: String,
    pub project: String,
    pub session_id: String,
    /// "" when unknown.
    pub provider_id: String,
    pub kind: Option<String>,
    pub urgent: bool,
}

#[derive(Default, Clone, Copy, Debug)]
pub struct SendResult {
    pub sent: u32,
    pub failed: u32,
    pub removed: u32,
}
impl SendResult {
    pub fn to_value(self) -> Value {
        json!({"sent":self.sent,"failed":self.failed,"removed":self.removed})
    }
}

pub struct WebInput {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// Check what a browser posted before anything is stored or ever fetched.
pub fn parse_subscription(body: &Value) -> Result<WebInput, &'static str> {
    let endpoint = body["endpoint"].as_str().filter(|e| e.encode_utf16().count() <= MAX_ENDPOINT_LENGTH).ok_or("Missing push endpoint")?;
    let url = url::Url::parse(endpoint).map_err(|_| "Push endpoint is not a URL")?;
    // Every push service is HTTPS. Anything else is not a push service, and the server would be POSTing wherever a client told it to.
    if url.scheme() != "https" {
        return Err("Push endpoint must be https");
    }
    let (p256dh, auth) = parse_keys(&body["keys"])?;
    Ok(WebInput { endpoint: endpoint.to_owned(), p256dh, auth })
}

pub struct FcmInput {
    pub token: String,
    /// The app's Web Push keys (`p256dh`, `auth`), as sent: `data.ppm` is encrypted for them. None: a generic push.
    pub keys: Option<(String, String)>,
    /// The device's saved subscription id, replaced by this one.
    pub device_id: Option<String>,
}

/// A browser's `keys` as Web Push checks them: `p256dh` an uncompressed P-256 point, `auth` 16 bytes.
fn parse_keys(keys: &Value) -> Result<(String, String), &'static str> {
    let p256dh = keys["p256dh"].as_str().filter(|k| {
        let d = crypto::b64_decode(k);
        d.len() == 65 && d[0] == 0x04
    });
    let auth = keys["auth"].as_str().filter(|k| crypto::b64_decode(k).len() == 16);
    match (p256dh, auth) {
        (Some(p), Some(a)) => Ok((p.to_owned(), a.to_owned())),
        (None, _) => Err("Invalid p256dh key"),
        _ => Err("Invalid auth secret"),
    }
}

/// Check what the Android app posted as `{ kind: "fcm", token, deviceId?, keys?: { p256dh, auth } }`.
pub fn parse_fcm(body: &Value) -> Result<FcmInput, &'static str> {
    // An FCM registration token is ~160 printable ASCII characters; anything else is not one.
    let token = body["token"].as_str().filter(|t| (20..=4096).contains(&t.len()) && t.bytes().all(|b| (0x21..=0x7e).contains(&b)));
    let Some(token) = token else { return Err("Missing or invalid FCM token") };
    match &body["deviceId"] {
        Value::Null => {}
        Value::String(_) => {}
        _ => return Err("deviceId must be a string"),
    }
    // `keys` is optional (an app older than the encryption sends none); once there, it has to be good.
    let keys = match &body["keys"] {
        Value::Null => None,
        keys => Some(parse_keys(keys)?),
    };
    Ok(FcmInput { token: token.to_owned(), keys, device_id: body["deviceId"].as_str().filter(|d| !d.is_empty()).map(str::to_owned) })
}

/// The URL a click opens, for a browser that subscribed from `origin`.
/// A quick tunnel (`*.trycloudflare.com`) gets a new hostname on every start, so subscriptions
/// made through one are rewritten to today's active tunnel URL when it differs.
pub fn target_url(origin: &str, path: &str, current_tunnel_url: Option<&str>) -> String {
    let Ok(from) = url::Url::parse(origin) else {
        return path.to_owned();
    };
    if from.host_str().is_some_and(|h| h.ends_with(".trycloudflare.com")) {
        if let Some(current_str) = current_tunnel_url {
            if let Ok(current) = url::Url::parse(current_str) {
                if current.origin() != from.origin() {
                    if let Ok(u) = current.join(path) {
                        return u.to_string();
                    }
                }
            }
        }
    }
    from.join(path).map_or_else(|_| path.to_owned(), |u| u.to_string())
}

/// A device as the Settings pane sees it.
pub fn device_info(sub: &store::Sub) -> Value {
    match sub {
        // The registration token stays here: it is what a sender needs, and the app keeps its id instead.
        store::Sub::Fcm(f) => json!({"id":f.id,"kind":"fcm","label":f.label,"endpoint":"","origin":f.origin,"createdAt":f.created_at,"lastSuccessAt":f.last_success_at,"lastError":f.last_error}),
        store::Sub::Web(w) => json!({"id":w.id,"kind":"webpush","label":w.label,"endpoint":w.endpoint,"origin":w.origin,"createdAt":w.created_at,"lastSuccessAt":w.last_success_at,"lastError":w.last_error}),
    }
}

pub fn clip(text: &str, units: usize) -> String {
    let mut out = String::new();
    let mut n = 0;
    for c in text.chars() {
        n += c.len_utf16();
        if n > units {
            break;
        }
        out.push(c);
    }
    out
}

/// What the device gets, whichever way it is reached.
fn payload_for(m: &Message, url: &str) -> Value {
    let mut v = json!({"title":m.title,"body":m.body,"url":url,"tag":m.tag,"project":m.project,"sessionId":m.session_id,"providerId":m.provider_id});
    if let Some(kind) = &m.kind {
        v["kind"] = kind.clone().into();
    }
    v
}

#[derive(Clone, Copy)]
enum StoreTarget<'a> {
    Server(&'a Server),
    Standalone(&'a Path),
}

async fn run_store<T, F>(target: StoreTarget<'_>, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&mut rusqlite::Connection) -> Result<T, String> + Send + 'static,
{
    match target {
        StoreTarget::Server(s) => api::db(s.clone(), move |db| {
            f(db).map_err(|e| api::Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e))
        })
        .await
        .map_err(|e| e.1),
        StoreTarget::Standalone(home) => {
            let home = home.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let mut db = storage::open(&home).map_err(|e| e.to_string())?;
                f(&mut db)
            })
            .await
            .map_err(|e| e.to_string())?
        }
    }
}

/// Send to every subscribed device, or only `only`. Never fails: what went wrong is in each device's `lastError`.
pub async fn send(s: &Server, message: &Message, only: Option<&str>) -> SendResult {
    let tunnel_url = s.network.tunnel_service.get_tunnel_url(&s.home);
    send_with_target(StoreTarget::Server(s), message, only, tunnel_url.as_deref()).await
}

/// Standalone variant for CLI paths (e.g. watchdog `GiveUp`) when no `Server` is running.
pub async fn send_standalone(home: &Path, message: &Message, tunnel_url: Option<&str>) -> SendResult {
    send_with_target(StoreTarget::Standalone(home), message, None, tunnel_url).await
}

async fn send_with_target(
    target: StoreTarget<'_>,
    message: &Message,
    only: Option<&str>,
    tunnel_url: Option<&str>,
) -> SendResult {
    let only = only.filter(|i| !i.is_empty()).map(str::to_owned);
    let loaded = run_store(target, move |db| {
        let targets: Vec<store::Sub> = store::list(db)
            .into_iter()
            .filter(|d| only.as_deref().is_none_or(|i| d.id() == i))
            .collect();
        if targets.is_empty() {
            return Ok(None);
        }
        let keys = store::vapid(db)?;
        Ok(Some((targets, keys, fcm::load(db))))
    })
    .await;
    let (targets, keys, fcm_config) = match loaded {
        Ok(Some(v)) => v,
        Ok(None) => return SendResult::default(),
        Err(err) => {
            log_warn!("web-push", "push not sent: {err}");
            return SendResult::default();
        }
    };
    let outcomes = futures_util::future::join_all(targets.iter().map(|sub| async {
        match sub {
            store::Sub::Fcm(f) => deliver_fcm(target, f, message, fcm_config.as_ref(), tunnel_url).await,
            store::Sub::Web(w) => deliver_web(target, w, message, &keys, tunnel_url).await,
        }
    }))
    .await;
    let mut result = SendResult::default();
    for o in outcomes {
        match o {
            Outcome::Sent => result.sent += 1,
            Outcome::Failed => result.failed += 1,
            Outcome::Removed => result.removed += 1,
        }
    }
    result
}

enum Outcome {
    Sent,
    Failed,
    Removed,
}

async fn record(target: StoreTarget<'_>, id: &str, outcome: store::Outcome) {
    let id = id.to_owned();
    if let Err(err) = run_store(target, move |db| {
        store::record_outcome(db, &id, outcome).map_err(|e| e.to_string())
    })
    .await
    {
        log_warn!("web-push", "could not record a delivery: {err}");
    }
}

async fn forget(target: StoreTarget<'_>, id: &str) {
    let id = id.to_owned();
    if let Err(err) = run_store(target, move |db| {
        store::remove(
            db,
            store::Match {
                id: Some(&id),
                ..Default::default()
            },
        )
        .map_err(|e| e.to_string())
    })
    .await
    {
        log_warn!("web-push", "could not remove a device: {err}");
    }
}

/// Logged when the error changes: the one stored last time says whether it did.
fn warn_changed(label: &str, id: &str, before: Option<&str>, now: &str, what: &str) {
    if before != Some(now) {
        log_warn!("web-push", "Device \"{label}\" id={id}: {what}");
    }
}

async fn deliver_fcm(target: StoreTarget<'_>, sub: &store::Fcm, message: &Message, config: Option<&fcm::Config>, tunnel_url: Option<&str>) -> Outcome {
    let url = if sub.origin.is_empty() { message.path.clone() } else { target_url(&sub.origin, &message.path, tunnel_url) };
    let keys = match (&sub.p256dh, &sub.auth) {
        (Some(p), Some(a)) => Some((crypto::b64_decode(p), crypto::b64_decode(a))),
        _ => None,
    };
    match fcm::send(config, &sub.token, &payload_for(message, &url), keys.as_ref().map(|(p, a)| (p.as_slice(), a.as_slice()))).await {
        fcm::Sent::Removed(status) => {
            forget(target, &sub.id).await;
            log_info!("web-push", "Firebase device removed (HTTP {status}): \"{}\" id={}", sub.label, sub.id);
            Outcome::Removed
        }
        fcm::Sent::Failed(error) => {
            record(target, &sub.id, store::Outcome::Error(error.clone())).await;
            warn_changed(&sub.label, &sub.id, sub.last_error.as_deref(), &error, &error);
            Outcome::Failed
        }
        fcm::Sent::Sent => {
            record(target, &sub.id, store::Outcome::Success).await;
            Outcome::Sent
        }
    }
}

async fn deliver_web(target: StoreTarget<'_>, sub: &store::Web, message: &Message, keys: &crypto::VapidKeys, tunnel_url: Option<&str>) -> Outcome {
    if sub.vapid_key != keys.public_key {
        // The push service would refuse it (403). Opening PPM on that device subscribes it again.
        let error = "Subscribed with an old key — turn push on again on that device";
        warn_changed(&sub.label, &sub.id, sub.last_error.as_deref(), error, "subscribed with an old VAPID key — skipped until it subscribes again");
        record(target, &sub.id, store::Outcome::Error(error.into())).await;
        return Outcome::Failed;
    }
    let failed = |error: String| async move {
        let error = clip(&error, 200);
        record(target, &sub.id, store::Outcome::Error(error.clone())).await;
        warn_changed(&sub.label, &sub.id, sub.last_error.as_deref(), &error, &error);
        Outcome::Failed
    };
    let plaintext = payload_for(message, &target_url(&sub.origin, &message.path, tunnel_url)).to_string();
    let body = match crypto::encrypt(plaintext.as_bytes(), &crypto::b64_decode(&sub.p256dh), &crypto::b64_decode(&sub.auth), None, None) {
        Ok(b) => b,
        Err(e) => return failed(e).await,
    };
    let now = (super::super::now_ms() / 1000) as u64;
    let authorization = match crypto::vapid_authorization(&sub.endpoint, keys, VAPID_SUBJECT, now) {
        Ok(a) => a,
        Err(e) => return failed(e).await,
    };
    let ttl = TTL_SECONDS.to_string();
    let headers = [
        ("Content-Type", "application/octet-stream"),
        ("Content-Encoding", "aes128gcm"),
        ("TTL", ttl.as_str()),
        ("Urgency", if message.urgent { "high" } else { "normal" }),
        ("Authorization", authorization.as_str()),
    ];
    match http::send("POST", &sub.endpoint, &headers, Some(http::Body::Bytes(&body)), SEND_TIMEOUT_S, false).await {
        Err(e) => failed(e).await,
        // 404/410: the browser unsubscribed or the subscription expired. It will never work again.
        Ok(r) if r.status == 404 || r.status == 410 => {
            forget(target, &sub.id).await;
            log_info!("web-push", "Subscription removed (HTTP {}): device \"{}\" id={}", r.status, sub.label, sub.id);
            Outcome::Removed
        }
        Ok(r) if !(200..300).contains(&r.status) => {
            let said = clip(String::from_utf8_lossy(&r.body).trim(), 200);
            let error = format!("{}{}", r.status, if said.is_empty() { String::new() } else { format!(" {said}") });
            record(target, &sub.id, store::Outcome::Error(error.clone())).await;
            warn_changed(&sub.label, &sub.id, sub.last_error.as_deref(), &error, &format!("push service answered {error}"));
            Outcome::Failed
        }
        Ok(_) => {
            record(target, &sub.id, store::Outcome::Success).await;
            Outcome::Sent
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: usize, first: u8) -> String {
        let mut bytes = vec![7u8; n];
        bytes[0] = first;
        crypto::b64_encode(&bytes)
    }
    fn sub(endpoint: Value, p256dh: String, auth: String) -> Value {
        json!({"endpoint":endpoint,"keys":{"p256dh":p256dh,"auth":auth}})
    }

    #[test]
    fn a_subscription_is_checked_before_it_is_stored() {
        let good = sub("https://push.example/x".into(), key(65, 4), key(16, 1));
        assert!(parse_subscription(&good).is_ok());
        let err = |v: Value| parse_subscription(&v).err().unwrap();
        assert_eq!(err(Value::Null), "Missing push endpoint");
        assert_eq!(err(sub(json!("x".repeat(2049)), key(65, 4), key(16, 1))), "Missing push endpoint");
        assert_eq!(err(sub("nope".into(), key(65, 4), key(16, 1))), "Push endpoint is not a URL");
        assert_eq!(err(sub("http://push.example/x".into(), key(65, 4), key(16, 1))), "Push endpoint must be https");
        assert_eq!(err(sub("https://p/x".into(), key(65, 3), key(16, 1))), "Invalid p256dh key");
        assert_eq!(err(sub("https://p/x".into(), key(64, 4), key(16, 1))), "Invalid p256dh key");
        assert_eq!(err(sub("https://p/x".into(), key(65, 4), key(15, 1))), "Invalid auth secret");
    }
    #[test]
    fn an_fcm_registration_is_a_printable_token() {
        assert!(parse_fcm(&json!({"token":"t".repeat(20)})).is_ok());
        assert_eq!(parse_fcm(&json!({"token":"t".repeat(19)})).err().unwrap(), "Missing or invalid FCM token");
        assert_eq!(parse_fcm(&json!({"token":"has space inside it.."})).err().unwrap(), "Missing or invalid FCM token");
        assert_eq!(parse_fcm(&json!({"token":"t".repeat(20),"deviceId":3})).err().unwrap(), "deviceId must be a string");
        assert_eq!(parse_fcm(&json!({"token":"t".repeat(20),"deviceId":""})).ok().unwrap().device_id, None);
    }
    #[test]
    fn an_fcm_registration_may_carry_the_apps_keys_and_they_are_checked_like_a_browsers() {
        let token = "t".repeat(20);
        let with = |keys: Value| json!({"token":token,"keys":keys});
        let err = |v: Value| parse_fcm(&v).err().unwrap();
        // None, or null: the old app, which gets a generic push.
        assert!(parse_fcm(&json!({"token":token})).unwrap().keys.is_none());
        assert!(parse_fcm(&json!({"token":token,"keys":null})).unwrap().keys.is_none());
        let (p, a) = (key(65, 4), key(16, 1));
        let kept = parse_fcm(&with(json!({"p256dh":p,"auth":a}))).unwrap();
        assert_eq!(kept.keys, Some((p.clone(), a.clone())));
        assert_eq!(err(with(json!({"p256dh":key(65, 3),"auth":a}))), "Invalid p256dh key");
        assert_eq!(err(with(json!({"p256dh":key(64, 4),"auth":a}))), "Invalid p256dh key");
        assert_eq!(err(with(json!({"auth":a}))), "Invalid p256dh key");
        assert_eq!(err(with(json!({"p256dh":p,"auth":key(15, 1)}))), "Invalid auth secret");
        assert_eq!(err(with(json!({"p256dh":p}))), "Invalid auth secret");
        assert_eq!(err(with(json!("keys"))), "Invalid p256dh key");
        assert_eq!(err(with(json!([]))), "Invalid p256dh key");
    }
    #[test]
    fn a_click_opens_the_path_on_the_origin_the_device_subscribed_from() {
        assert_eq!(target_url("https://ppm.example", "/project/a?openChat=b", None), "https://ppm.example/project/a?openChat=b");
        assert_eq!(target_url("not a url", "/p", None), "/p");
        // Quick tunnel origin rewrites to current active tunnel; stable origins never rewrite.
        assert_eq!(
            target_url("https://old-host.trycloudflare.com", "/project/a", Some("https://new-host.trycloudflare.com")),
            "https://new-host.trycloudflare.com/project/a"
        );
        assert_eq!(
            target_url("https://ppm.example", "/project/a", Some("https://new-host.trycloudflare.com")),
            "https://ppm.example/project/a"
        );
        assert_eq!(
            target_url("https://old-host.trycloudflare.com", "/project/a", None),
            "https://old-host.trycloudflare.com/project/a"
        );
    }
    #[test]
    fn clip_counts_utf16_units_without_splitting_a_character() {
        assert_eq!(clip("ab😀cd", 3), "ab");
        assert_eq!(clip("ab😀cd", 4), "ab😀");
    }
}
