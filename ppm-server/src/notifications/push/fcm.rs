//! Firebase Cloud Messaging for the PPM Android app: the install's own Firebase project (one settings row, `fcm`,
//! holding `google-services.json` and a service-account key), the service account's RS256 assertion, the access
//! token it buys, and one data-only FCM HTTP v1 message per device.
//!
//! Nothing secret is logged or returned: a failure is described by its HTTP status and Google's error code, never
//! by the device token, the access token or anything from the service account.
use super::super::{format, http, read, telegram, write};
use super::crypto::b64_encode;
use base64::Engine;
use ring::{rand::SystemRandom, signature};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::sync::{LazyLock, Mutex};

pub const ANDROID_PACKAGE: &str = "dev.ohmyoops.ppm";
const ROW: &str = "fcm";
/// A pasted file bigger than this is not one of the two files asked for.
const MAX_FILE_CHARS: usize = 256 * 1024;
pub const MAX_FCM_DATA_BYTES: usize = 3500;
const ANDROID_TTL: &str = "86400s";
const TIMEOUT_S: u64 = 10;
/// A cached access token is renewed this long before Google says it expires.
const RENEW_BEFORE_MS: i64 = 5 * 60_000;
const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
/// The assertion's audience: Google's token endpoint, whatever address a test posts it to.
const TOKEN_AUDIENCE: &str = "https://oauth2.googleapis.com/token";
const LIFETIME_SECONDS: i64 = 3600;

type Checked<T> = Result<T, String>;

fn text(v: &Value) -> String {
    v.as_str().map(str::trim).unwrap_or("").to_owned()
}

// ---------------------------------------------------------------------------
// Where Google is, and the service account's assertion
// ---------------------------------------------------------------------------

fn base(env: &str, fallback: &str) -> String {
    static WARNED: LazyLock<Mutex<Vec<String>>> = LazyLock::new(Default::default);
    let Ok(raw) = std::env::var(env) else { return fallback.into() };
    if raw.is_empty() {
        return fallback.into();
    }
    telegram::loopback_base(&raw).unwrap_or_else(|| {
        let mut warned = WARNED.lock().unwrap();
        if !warned.iter().any(|w| w == env) {
            warned.push(env.to_owned());
            log_warn!("fcm", "{env} ignored: only http(s)://127.0.0.1, localhost or [::1] with a port is accepted");
        }
        fallback.into()
    })
}

fn token_url() -> String {
    format!("{}/token", base("PPM_FCM_OAUTH_BASE", "https://oauth2.googleapis.com"))
}

fn send_url(project_id: &str) -> String {
    format!("{}/v1/projects/{}/messages:send", base("PPM_FCM_API_BASE", "https://fcm.googleapis.com"), format::encode_component(project_id))
}

/// The DER bytes inside a PKCS#8 PEM (`-----BEGIN PRIVATE KEY-----`), the form Google issues.
fn pem_to_pkcs8(pem: &str) -> Checked<Vec<u8>> {
    let pem = pem.replace("\\n", "\n");
    let (_, rest) = pem.split_once("-----BEGIN PRIVATE KEY-----").ok_or("Not a PKCS#8 private key")?;
    let (body, _) = rest.split_once("-----END PRIVATE KEY-----").ok_or("Not a PKCS#8 private key")?;
    let clean: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(clean).map_err(|e| e.to_string())?;
    if der.is_empty() {
        return Err("Empty private key".into());
    }
    Ok(der)
}

fn import_key(pem: &str) -> Checked<signature::RsaKeyPair> {
    signature::RsaKeyPair::from_pkcs8(&pem_to_pkcs8(pem)?).map_err(|e| e.to_string())
}

/// `header.claims.signature`, valid for an hour from `now`.
fn sign_assertion(client_email: &str, private_key: &str, key_id: Option<&str>, now: i64) -> Checked<String> {
    let mut header = Map::new();
    header.insert("alg".into(), "RS256".into());
    header.insert("typ".into(), "JWT".into());
    if let Some(kid) = key_id.filter(|k| !k.is_empty()) {
        header.insert("kid".into(), kid.into());
    }
    let claims = json!({"iss":client_email,"scope":SCOPE,"aud":TOKEN_AUDIENCE,"iat":now,"exp":now + LIFETIME_SECONDS});
    let input = format!("{}.{}", b64_encode(Value::Object(header).to_string().as_bytes()), b64_encode(claims.to_string().as_bytes()));
    let key = import_key(private_key)?;
    let mut sig = vec![0u8; key.public().modulus_len()];
    key.sign(&signature::RSA_PKCS1_SHA256, &SystemRandom::new(), input.as_bytes(), &mut sig).map_err(|_| "signing failed".to_owned())?;
    Ok(format!("{input}.{}", b64_encode(&sig)))
}

// ---------------------------------------------------------------------------
// The saved project
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Config {
    pub google_services: Value,
    pub service_account: Value,
}

/// Never prints the service account: a `Debug` of this struct must not leak its private key.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("fcm::Config(..)")
    }
}

fn read_file(value: &Value, name: &str) -> Checked<Value> {
    match value {
        Value::Object(_) => Ok(value.clone()),
        Value::String(raw) => {
            if raw.encode_utf16().count() > MAX_FILE_CHARS {
                return Err(format!("{name} is too large to be that file"));
            }
            match serde_json::from_str::<Value>(raw) {
                Ok(v @ Value::Object(_)) => Ok(v),
                _ => Err(format!("{name} is not valid JSON")),
            }
        }
        _ => Err(format!("{name} must be the file's JSON")),
    }
}

/// The Android client of `google-services.json` for PPM's package, or why there is none.
pub fn android_client_config(gs: &Value) -> Checked<Value> {
    let project = gs.get("project_info").filter(|p| p.is_object());
    let project_id = project.map_or(String::new(), |p| text(&p["project_id"]));
    let sender_id = project.map_or(String::new(), |p| text(&p["project_number"]));
    let Some(project) = project.filter(|_| !project_id.is_empty() && !sender_id.is_empty()) else {
        return Err("google-services.json has no project_info: download it from the Firebase console's Android app".into());
    };
    let clients: Vec<&Value> = gs["client"].as_array().map_or(vec![], |a| a.iter().filter(|c| c.is_object()).collect());
    let client = clients.into_iter().find(|c| text(&c["client_info"]["android_client_info"]["package_name"]) == ANDROID_PACKAGE);
    let Some(client) = client else {
        return Err(format!("google-services.json has no Android app with package name {ANDROID_PACKAGE}: add one in the Firebase console and download the file again"));
    };
    let app_id = text(&client["client_info"]["mobilesdk_app_id"]);
    let api_key = client["api_key"].as_array().and_then(|k| k.iter().find(|k| k.is_object())).map_or(String::new(), |k| text(&k["current_key"]));
    if app_id.is_empty() || api_key.is_empty() {
        return Err(format!("The {ANDROID_PACKAGE} app in google-services.json has no app id or API key"));
    }
    let bucket = text(&project["storage_bucket"]);
    let mut out = json!({"apiKey":api_key,"appId":app_id,"senderId":sender_id,"projectId":project_id});
    if !bucket.is_empty() {
        out["storageBucket"] = bucket.into();
    }
    Ok(out)
}

/// A service-account key file, with a private key that can sign.
fn parse_service_account(value: &Value) -> Checked<Value> {
    let sa = read_file(value, "The service account key")?;
    if sa["type"] != "service_account" {
        return Err("That is not a service account key: generate one under Project settings → Service accounts".into());
    }
    for field in ["project_id", "client_email", "private_key"] {
        if text(&sa[field]).is_empty() {
            return Err(format!("The service account key has no {field}"));
        }
    }
    import_key(sa["private_key"].as_str().unwrap_or("")).map_err(|_| "The service account's private_key cannot be read")?;
    Ok(sa)
}

/// Check a `PUT /fcm` body against what is saved: a file left out keeps the saved one. Both must be there
/// afterwards, and both must name the same Firebase project.
pub fn validate_update(body: &Value, current: Option<&Config>) -> Checked<Config> {
    if !body.is_object() || (body.get("googleServices").is_none() && body.get("serviceAccount").is_none()) {
        return Err("Add google-services.json and the service account key".into());
    }
    let mut google_services = current.map(|c| c.google_services.clone());
    if let Some(v) = body.get("googleServices") {
        google_services = Some(read_file(v, "google-services.json")?);
    }
    let mut service_account = current.map(|c| c.service_account.clone());
    if let Some(v) = body.get("serviceAccount") {
        service_account = Some(parse_service_account(v)?);
    }
    let google_services = google_services.ok_or("Add google-services.json too")?;
    let service_account = service_account.ok_or("Add the service account key too")?;
    let android = android_client_config(&google_services)?;
    let (a, b) = (android["projectId"].as_str().unwrap_or(""), service_account["project_id"].as_str().unwrap_or("").trim());
    if a != b {
        return Err(format!("The two files are for different Firebase projects: google-services.json is for {a}, the service account for {}", service_account["project_id"].as_str().unwrap_or("")));
    }
    Ok(Config { google_services, service_account })
}

/// The saved config, or `None` when there is none or it no longer reads as one.
pub fn load(db: &Connection) -> Option<Config> {
    let v = read(db, ROW)?;
    let (gs, sa) = (v.get("googleServices").filter(|x| x.is_object())?, v.get("serviceAccount").filter(|x| x.is_object())?);
    if sa["type"] != "service_account" || ["project_id", "client_email", "private_key"].iter().any(|f| text(&sa[*f]).is_empty()) {
        return None;
    }
    Some(Config { google_services: gs.clone(), service_account: sa.clone() })
}

pub fn save(db: &Connection, config: &Config) -> rusqlite::Result<()> {
    write(db, ROW, &json!({"googleServices":config.google_services,"serviceAccount":config.service_account}))
}

pub fn clear(db: &Connection) -> rusqlite::Result<()> {
    db.execute("DELETE FROM settings WHERE key=?1", [ROW]).map(|_| ())
}

/// What any client may see: the public Android client config, never the service account.
pub fn status(config: Option<&Config>) -> Value {
    let android = config.and_then(|c| android_client_config(&c.google_services).ok());
    match android {
        Some(a) => json!({"configured":true,"projectId":a["projectId"],"android":a}),
        None => json!({"configured":false,"android":null}),
    }
}

// ---------------------------------------------------------------------------
// Sending
// ---------------------------------------------------------------------------

pub enum Sent {
    Sent,
    /// The token will never work again: the caller forgets the device.
    Removed(u16),
    Failed(String),
}

fn bytes(s: &str) -> usize {
    s.len()
}

/// `payload` as the `data.ppm` string, its body (then its title) cut until it fits.
pub fn data_json(payload: &Value) -> String {
    let mut current = payload.clone();
    let mut json = current.to_string();
    for field in ["body", "title"] {
        if bytes(&json) <= MAX_FCM_DATA_BYTES {
            return json;
        }
        let chars: Vec<char> = current[field].as_str().unwrap_or("").chars().collect();
        let with = |n: usize| {
            let mut v = current.clone();
            v[field] = if n == 0 { "".into() } else { format!("{}…", chars[..n].iter().collect::<String>()).into() };
            v
        };
        let (mut lo, mut hi) = (0, chars.len());
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if bytes(&with(mid).to_string()) <= MAX_FCM_DATA_BYTES {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        current = with(lo);
        json = current.to_string();
    }
    json
}

struct Cached {
    key: String,
    token: String,
    renew_at: i64,
}

type SignIn = futures_util::future::Shared<futures_util::future::BoxFuture<'static, Result<String, String>>>;

#[derive(Default)]
struct Auth {
    cached: Option<Cached>,
    /// The sign-in in flight: concurrent sends share one request, and share its failure.
    pending: Option<(String, SignIn)>,
}

static AUTH: LazyLock<Mutex<Auth>> = LazyLock::new(Default::default);

async fn fetch_access_token(email: String, pem: String, kid: Option<String>) -> Result<(String, i64), String> {
    let now = super::super::now_ms();
    let assertion = sign_assertion(&email, &pem, kid.as_deref(), now / 1000).map_err(|_| "Firebase sign-in failed (HTTP 0)".to_owned())?;
    let form = format!("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={}", format::encode_component(&assertion));
    let reply = http::send("POST", &token_url(), &[("Content-Type", "application/x-www-form-urlencoded")], Some(http::Body::Text(&form)), TIMEOUT_S, false)
        .await
        .map_err(|e| format!("Could not reach Firebase: {}", e.chars().take(160).collect::<String>()))?;
    let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    let token = body["access_token"].as_str().filter(|_| (200..300).contains(&reply.status));
    let Some(token) = token else {
        // `error` is a short code such as `invalid_grant`; the description is left out.
        let code = body["error"].as_str().filter(|e| !e.is_empty() && e.len() <= 40 && e.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')).map(|e| format!(" {e}")).unwrap_or_default();
        return Err(format!("Firebase sign-in failed (HTTP {}{code})", reply.status));
    };
    let seconds = body["expires_in"].as_f64().filter(|s| *s > 0.0).unwrap_or(3600.0);
    Ok((token.to_owned(), now + (seconds * 1000.0) as i64 - RENEW_BEFORE_MS))
}

/// Cached until five minutes before it expires; concurrent sends share one request.
async fn access_token(sa: &Value) -> Result<String, String> {
    use futures_util::FutureExt;
    let (email, pem) = (sa["client_email"].as_str().unwrap_or("").to_owned(), sa["private_key"].as_str().unwrap_or("").to_owned());
    let kid = sa["private_key_id"].as_str().map(str::to_owned);
    // A different account or key must never reuse another's token.
    let key = format!("{email}\n{}\n{pem}", kid.as_deref().unwrap_or(""));
    let signing_in = {
        let mut auth = AUTH.lock().unwrap();
        if let Some(c) = auth.cached.as_ref().filter(|c| c.key == key && super::super::now_ms() < c.renew_at) {
            return Ok(c.token.clone());
        }
        match auth.pending.as_ref().filter(|(k, _)| *k == key) {
            Some((_, shared)) => shared.clone(),
            None => {
                let own = key.clone();
                let shared = async move {
                    let got = fetch_access_token(email, pem, kid).await;
                    let mut auth = AUTH.lock().unwrap();
                    if auth.pending.as_ref().is_some_and(|(k, _)| *k == own) {
                        auth.pending = None;
                    }
                    match got {
                        Ok((token, renew_at)) => {
                            auth.cached = Some(Cached { key: own, token: token.clone(), renew_at });
                            Ok(token)
                        }
                        Err(e) => Err(e),
                    }
                }
                .boxed()
                .shared();
                auth.pending = Some((key, shared.clone()));
                shared
            }
        }
    };
    signing_in.await
}

fn safe_code(s: &str) -> &str {
    if !s.is_empty() && s.len() <= 40 && s.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
        s
    } else {
        ""
    }
}

/// Send `payload` to the device holding `token`. Never panics.
pub async fn send(config: Option<&Config>, token: &str, payload: &Value) -> Sent {
    let Some(config) = config else { return Sent::Failed("Firebase is not set up: add it in Settings → Notifications".into()) };
    let sa = &config.service_account;
    let bearer = match access_token(sa).await {
        Ok(b) => b,
        Err(e) => return Sent::Failed(e),
    };
    let body = json!({"message":{"token":token,"data":{"ppm":data_json(payload)},"android":{"priority":"HIGH","ttl":ANDROID_TTL}}}).to_string();
    let url = send_url(sa["project_id"].as_str().unwrap_or("").trim());
    let auth = format!("Bearer {bearer}");
    let reply = http::send("POST", &url, &[("Content-Type", "application/json"), ("Authorization", &auth)], Some(http::Body::Text(&body)), TIMEOUT_S, false).await;
    let reply = match reply {
        Ok(r) => r,
        Err(e) => return Sent::Failed(format!("Could not reach Firebase: {}", e.replace(token, "[token]").chars().take(160).collect::<String>())),
    };
    if (200..300).contains(&reply.status) {
        return Sent::Sent;
    }
    let parsed: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    let error = &parsed["error"];
    let details: Vec<&Value> = error["details"].as_array().map_or(vec![], |d| d.iter().collect());
    let error_code = details.iter().find_map(|d| d["errorCode"].as_str()).unwrap_or("");
    let about_token = details.iter().any(|d| d["fieldViolations"].as_array().is_some_and(|v| v.iter().any(|x| x["field"] == "message.token")))
        || error["message"].as_str().is_some_and(|m| m.to_ascii_lowercase().contains("registration token"));
    let status = error["status"].as_str().unwrap_or("");
    // The app was uninstalled, its data cleared or the token rotated; or the token was never one. An
    // INVALID_ARGUMENT about something else is PPM's message, not the device, so it is kept.
    if reply.status == 404 || error_code == "UNREGISTERED" || ((error_code == "INVALID_ARGUMENT" || status == "INVALID_ARGUMENT") && about_token) {
        return Sent::Removed(reply.status);
    }
    // A rejected access token (revoked key, clock skew): sign in again next time.
    if reply.status == 401 {
        AUTH.lock().unwrap().cached = None;
    }
    let code = match safe_code(error_code) {
        "" => safe_code(status),
        c => c,
    };
    Sent::Failed(format!("Firebase answered {}{}", reply.status, if code.is_empty() { String::new() } else { format!(" {code}") }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn google_services() -> Value {
        json!({"project_info":{"project_id":"proj","project_number":"42","storage_bucket":"b"},"client":[
            {"client_info":{"mobilesdk_app_id":"1:42:android:x","android_client_info":{"package_name":"other"}},"api_key":[{"current_key":"no"}]},
            {"client_info":{"mobilesdk_app_id":"1:42:android:y","android_client_info":{"package_name":ANDROID_PACKAGE}},"api_key":[{"current_key":"key"}]}]})
    }
    #[test]
    fn the_android_client_is_the_one_for_ppms_package() {
        let a = android_client_config(&google_services()).unwrap();
        assert_eq!(a, json!({"apiKey":"key","appId":"1:42:android:y","senderId":"42","projectId":"proj","storageBucket":"b"}));
        assert!(android_client_config(&json!({})).unwrap_err().contains("no project_info"));
        let mut other = google_services();
        other["client"].as_array_mut().unwrap().pop();
        assert!(android_client_config(&other).unwrap_err().contains(ANDROID_PACKAGE));
    }
    #[test]
    fn an_update_needs_both_files_for_one_project() {
        let key = json!({"type":"service_account","project_id":"proj","client_email":"e","private_key":"nope"});
        assert!(validate_update(&json!({}), None).unwrap_err().starts_with("Add google-services.json and"));
        assert!(validate_update(&json!({"googleServices":google_services()}), None).unwrap_err().contains("service account key too"));
        assert!(validate_update(&json!({"serviceAccount":key}), None).unwrap_err().contains("cannot be read"));
        assert!(validate_update(&json!({"googleServices":"{"}), None).unwrap_err().contains("not valid JSON"));
        assert!(validate_update(&json!({"googleServices":3}), None).unwrap_err().contains("must be the file's JSON"));
    }
    #[test]
    fn data_is_cut_to_fit_body_first_then_title() {
        let small = json!({"title":"t","body":"b"});
        assert_eq!(data_json(&small), small.to_string());
        let big = json!({"title":"t","body":"é".repeat(5000)});
        let cut = data_json(&big);
        assert!(cut.len() <= MAX_FCM_DATA_BYTES);
        assert!(cut.contains("é…"));
        let huge = json!({"title":"x".repeat(5000),"body":"y".repeat(5000)});
        let cut: Value = serde_json::from_str(&data_json(&huge)).unwrap();
        assert_eq!(cut["body"], "");
        assert!(data_json(&huge).len() <= MAX_FCM_DATA_BYTES);
    }
    #[test]
    fn a_pem_is_read_with_literal_backslash_n() {
        assert!(pem_to_pkcs8("-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----").is_err());
        assert_eq!(pem_to_pkcs8("-----BEGIN PRIVATE KEY-----\\nAAAA\\n-----END PRIVATE KEY-----").unwrap(), vec![0, 0, 0]);
        assert!(pem_to_pkcs8("-----BEGIN PRIVATE KEY-----\n-----END PRIVATE KEY-----").is_err());
    }
}
