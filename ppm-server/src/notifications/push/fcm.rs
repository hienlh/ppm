//! Firebase Cloud Messaging for the PPM Android app: the install's own Firebase project (one settings row, `fcm`,
//! holding `google-services.json` and a service-account key), the service account's RS256 assertion, the access
//! token it buys, and one data-only FCM HTTP v1 message per device.
//!
//! Nothing secret is logged or returned: a failure is described by its HTTP status and Google's error code, never
//! by the device token, the access token or anything from the service account.
use super::super::{format, http, read, telegram, write};
use super::crypto::{self, b64_encode};
use base64::Engine;
use ring::{rand::SystemRandom, signature};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::sync::{LazyLock, Mutex};

pub const ANDROID_PACKAGE: &str = "dev.ohmyoops.ppm";
const ROW: &str = "fcm";
/// A pasted file bigger than this is not one of the two files asked for.
const MAX_FILE_CHARS: usize = 256 * 1024;
/// What `data.ppm` may hold. FCM takes 4096 bytes of data in all; 3500 leaves room for the key and the rest.
pub const MAX_FCM_DATA_BYTES: usize = 3500;
/// The `aes128gcm` body is the 86-byte header, the plaintext, the delimiter and the 16-byte tag; `data.ppm` is
/// that in base64url, a third longer. This is the most plaintext whose base64url still fits [`MAX_FCM_DATA_BYTES`].
pub const MAX_ENCRYPTED_PLAINTEXT_BYTES: usize = MAX_FCM_DATA_BYTES / 4 * 3 - (86 + 1 + 16);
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

/// `payload` as JSON of at most `limit` bytes, its body (then its title) cut until it fits.
pub fn fit_json(payload: &Value, limit: usize) -> String {
    let mut current = payload.clone();
    let mut json = current.to_string();
    for field in ["body", "title"] {
        if bytes(&json) <= limit {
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
            if bytes(&with(mid).to_string()) <= limit {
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

/// `data.ppm` for a device with keys: the payload cut to fit, then encrypted as Web Push does and written in
/// base64url. The cut comes first, so the encrypted string is within [`MAX_FCM_DATA_BYTES`] whatever the payload.
pub fn encrypted_ppm(payload: &Value, p256dh: &[u8], auth: &[u8]) -> Result<String, String> {
    let plaintext = fit_json(payload, MAX_ENCRYPTED_PLAINTEXT_BYTES);
    // Only the body and the title are cut: a long url, tag or project can leave it over the budget even then. Better no
    // content than a body FCM refuses (HTTP 400) or a cut one, so the caller sends a push with no content.
    if plaintext.len() > MAX_ENCRYPTED_PLAINTEXT_BYTES {
        return Err(format!("payload is {} bytes with its body and title cut away; the budget is {MAX_ENCRYPTED_PLAINTEXT_BYTES}", plaintext.len()));
    }
    crypto::encrypt(plaintext.as_bytes(), p256dh, auth, None, None).map(|body| b64_encode(&body))
}

/// The FCM message for one device. Data only. With the app's keys `data.ppm` is the payload, encrypted for them,
/// so Google reads nothing; without keys (or keys that cannot encrypt) it is a push with no content, which the
/// app shows as "New notification. Open PPM to see it."
fn message_body(token: &str, payload: &Value, keys: Option<(&[u8], &[u8])>) -> Value {
    let data = match keys.map(|(p, a)| encrypted_ppm(payload, p, a)) {
        Some(Ok(ppm)) => json!({"ppm":ppm}),
        failed => {
            if let Some(Err(e)) = failed {
                log_warn!("fcm", "a device's push keys cannot encrypt ({e}): sent a push with no content");
            }
            // FCM needs a data map with something in it; the app reads only `ppm`.
            json!({"generic":"1"})
        }
    };
    json!({"message":{"token":token,"data":data,"android":{"priority":"HIGH","ttl":ANDROID_TTL}}})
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

/// Send `payload` to the device holding `token`, encrypted for `keys` (its `p256dh` and `auth`) when it has them.
/// Never panics.
pub async fn send(config: Option<&Config>, token: &str, payload: &Value, keys: Option<(&[u8], &[u8])>) -> Sent {
    let Some(config) = config else { return Sent::Failed("Firebase is not set up: add it in Settings → Notifications".into()) };
    let sa = &config.service_account;
    let bearer = match access_token(sa).await {
        Ok(b) => b,
        Err(e) => return Sent::Failed(e),
    };
    let body = message_body(token, payload, keys).to_string();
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
    fn json_is_cut_to_fit_body_first_then_title() {
        let small = json!({"title":"t","body":"b"});
        assert_eq!(fit_json(&small, MAX_FCM_DATA_BYTES), small.to_string());
        let big = json!({"title":"t","body":"é".repeat(5000)});
        let cut = fit_json(&big, MAX_FCM_DATA_BYTES);
        assert!(cut.len() <= MAX_FCM_DATA_BYTES);
        assert!(cut.contains("é…"));
        let huge = json!({"title":"x".repeat(5000),"body":"y".repeat(5000)});
        let cut: Value = serde_json::from_str(&fit_json(&huge, MAX_FCM_DATA_BYTES)).unwrap();
        assert_eq!(cut["body"], "");
        assert!(fit_json(&huge, MAX_FCM_DATA_BYTES).len() <= MAX_FCM_DATA_BYTES);
    }

    fn receiver() -> (p256::SecretKey, [u8; 65], [u8; 16]) {
        let secret = p256::SecretKey::from_slice(&crypto::random::<32>().unwrap()).unwrap();
        let public: [u8; 65] = p256::elliptic_curve::sec1::ToEncodedPoint::to_encoded_point(&secret.public_key(), false).as_bytes().try_into().unwrap();
        (secret, public, crypto::random::<16>().unwrap())
    }

    #[test]
    fn the_budget_is_what_base64url_of_the_whole_body_allows() {
        assert_eq!(MAX_ENCRYPTED_PLAINTEXT_BYTES, 2522);
        // A plaintext of exactly the budget is an 86 + 2522 + 1 + 16 = 2625-byte body, 3500 characters.
        assert_eq!((86 + MAX_ENCRYPTED_PLAINTEXT_BYTES + 1 + 16).div_ceil(3) * 4, MAX_FCM_DATA_BYTES);
    }

    #[test]
    fn an_encrypted_ppm_opens_with_the_receivers_key_and_is_the_payload() {
        let (secret, public, auth) = receiver();
        let payload = json!({"title":"Chat completed · Pixel 7","body":"ppm — Cần duyệt 🔐\nAll tests pass.","url":"/project/ppm?openChat=abc","tag":"chat-abc","project":"ppm","sessionId":"abc","providerId":"claude","kind":"done"});
        let ppm = encrypted_ppm(&payload, &public, &auth).unwrap();
        assert!(ppm.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'), "base64url, no padding");
        let plain = crypto::decrypt(&crypto::b64_decode(&ppm), &secret, &auth).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&plain).unwrap(), payload);
        // Another install's keys cannot open it.
        let (other, _, other_auth) = receiver();
        assert!(crypto::decrypt(&crypto::b64_decode(&ppm), &other, &other_auth).is_err());
    }

    #[test]
    fn the_worst_case_stays_within_the_data_limit_and_still_decrypts() {
        let (secret, public, auth) = receiver();
        // Multi-byte text, a title and a body far over any limit, and every other field long.
        let worst = json!({"title":"あ".repeat(5000),"body":"あ".repeat(5000),"url":"/".repeat(600),"tag":"t".repeat(200),"project":"p".repeat(200),"sessionId":"s".repeat(100),"providerId":"claude","kind":"done"});
        for payload in [worst, json!({"title":"t","body":"é".repeat(9000)}), json!({"title":"x","body":"b"})] {
            let message = message_body("tok", &payload, Some((&public, &auth)));
            let ppm = message["message"]["data"]["ppm"].as_str().unwrap();
            assert!(ppm.len() <= MAX_FCM_DATA_BYTES, "data.ppm is {} bytes", ppm.len());
            // FCM counts the data map in all: key and value.
            assert!("ppm".len() + ppm.len() <= 4096);
            let plain = crypto::decrypt(&crypto::b64_decode(ppm), &secret, &auth).unwrap();
            assert!(plain.len() <= MAX_ENCRYPTED_PLAINTEXT_BYTES);
            let back: Value = serde_json::from_slice(&plain).unwrap();
            assert_eq!(back["title"].is_string(), true);
        }
        // The largest one really does fill the budget, so the test is not passing on a short payload.
        let fills = message_body("tok", &json!({"title":"t","body":"b".repeat(9000)}), Some((&public, &auth)));
        assert!(fills["message"]["data"]["ppm"].as_str().unwrap().len() > MAX_FCM_DATA_BYTES - 8);
    }

    #[test]
    fn a_payload_still_too_big_with_its_text_cut_away_is_a_push_with_no_content() {
        let (secret, public, auth) = receiver();
        // A long url or tag is not cut, so no amount of cutting the body and the title makes this fit.
        for long in [json!({"url":"/".repeat(3000)}), json!({"tag":"t".repeat(3000)})] {
            let mut payload = json!({"title":"secret title","body":"secret body"});
            payload.as_object_mut().unwrap().extend(long.as_object().unwrap().clone());
            assert!(fit_json(&payload, MAX_ENCRYPTED_PLAINTEXT_BYTES).len() > MAX_ENCRYPTED_PLAINTEXT_BYTES);
            assert!(encrypted_ppm(&payload, &public, &auth).unwrap_err().contains("budget"));
            let message = message_body("tok", &payload, Some((&public, &auth)));
            assert_eq!(message["message"]["data"], json!({"generic":"1"}));
            assert!(!message.to_string().contains("secret"));
        }
        // Just inside the budget with the text cut away still encrypts, so the check is not a blanket refusal.
        let fits = json!({"title":"t","body":"b".repeat(9000),"url":"/".repeat(2300)});
        let ppm = encrypted_ppm(&fits, &public, &auth).unwrap();
        let plain = crypto::decrypt(&crypto::b64_decode(&ppm), &secret, &auth).unwrap();
        assert!(plain.len() <= MAX_ENCRYPTED_PLAINTEXT_BYTES);
    }

    #[test]
    fn a_device_without_keys_gets_a_push_with_no_content() {
        let payload = json!({"title":"secret title","body":"secret body"});
        let message = message_body("tok", &payload, None);
        assert_eq!(message["message"]["data"], json!({"generic":"1"}));
        assert_eq!(message["message"]["android"]["priority"], "HIGH");
        assert!(message["message"].get("notification").is_none(), "data only");
        assert!(!message.to_string().contains("secret"), "nothing of the payload leaves unencrypted");
        // Keys that cannot encrypt (not a point on the curve) are generic too, never plain.
        let bad = message_body("tok", &payload, Some((&[4u8; 65], &[0u8; 16])));
        assert_eq!(bad["message"]["data"], json!({"generic":"1"}));
        assert!(!bad.to_string().contains("secret"));
    }

    #[test]
    fn an_encrypted_message_is_data_only_and_carries_no_plain_text() {
        let (_, public, auth) = receiver();
        let message = message_body("tok", &json!({"title":"secret title","body":"secret body"}), Some((&public, &auth)));
        assert_eq!(message["message"]["data"].as_object().unwrap().keys().collect::<Vec<_>>(), vec!["ppm"]);
        assert!(message["message"].get("notification").is_none());
        assert!(!message.to_string().contains("secret"));
    }
    const ANDROID_TS_FIXTURES: &str = include_str!("testdata/android-ts-fixtures.json");
    const RS_FIXTURES_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/notifications/push/testdata/rs-fixtures.json");

    /// Every case of a fixture file opens with its receiver key and gives its plaintext back.
    fn open_fixtures(raw: &str) -> usize {
        let f: Value = serde_json::from_str(raw).unwrap();
        let secret = p256::SecretKey::from_slice(&crypto::b64_decode(f["privateKey"].as_str().unwrap())).unwrap();
        let auth = crypto::b64_decode(f["auth"].as_str().unwrap());
        let public: Vec<u8> = p256::elliptic_curve::sec1::ToEncodedPoint::to_encoded_point(&secret.public_key(), false).as_bytes().to_vec();
        assert_eq!(public, crypto::b64_decode(f["p256dh"].as_str().unwrap()), "the fixture's p256dh is its private key's");
        let cases = f["cases"].as_array().unwrap();
        for c in cases {
            let body = crypto::b64_decode(c["body"].as_str().unwrap());
            let plain = crypto::decrypt(&body, &secret, &auth).unwrap_or_else(|e| panic!("{}: {e}", c["name"]));
            assert_eq!(String::from_utf8(plain).unwrap(), c["plaintext"].as_str().unwrap(), "{}", c["name"]);
        }
        cases.len()
    }

    /// What the app's own test checks: the bodies PPM's TypeScript encryptor made for the app's Tink decryptor
    /// (app/src/test/resources/push/ts-web-push-fixtures.json at ppm-android fcm-e2e f09d6c64) open here too.
    #[test]
    fn bodies_the_app_was_tested_with_open_in_rust() {
        assert_eq!(open_fixtures(ANDROID_TS_FIXTURES), 3);
    }

    /// The bodies ppm-rs made (`write_rs_fixtures`, same file shape as the app's) still open, so the checked-in
    /// file stays what `scripts/check-web-push-fixture.mjs` and the app's decryptor were shown.
    #[test]
    fn bodies_ppm_rs_made_for_the_app_open_with_their_key() {
        let raw = std::fs::read_to_string(RS_FIXTURES_PATH).expect("run `cargo test write_rs_fixtures -- --ignored` to make it");
        assert_eq!(open_fixtures(&raw), 3);
    }

    /// Writes the fixture file in the shape of the app's `ts-web-push-fixtures.json`, from the real `encrypted_ppm`.
    /// Run: `cargo test --bin ppm-server write_rs_fixtures -- --ignored`. A fresh receiver key each time.
    #[test]
    #[ignore]
    fn write_rs_fixtures() {
        let (secret, public, auth) = receiver();
        let chat = json!({"title":"Chat completed · Pixel 7","body":"ppm — Fix the FCM keys\nAll tests pass.","url":"https://ppm.example/project/ppm?openChat=abc","tag":"chat-abc","project":"ppm","sessionId":"abc","providerId":"claude","kind":"done"});
        let vi = json!({"title":"Cần duyệt","body":"ppm — Bash cần quyền 🔐 “rm -rf build”","url":"/project/ppm?openChat=x","kind":"question"});
        // Over the budget: what is sent is the cut payload, and the fixture holds that.
        let big = json!({"title":"Big","body":"あ".repeat(4000),"url":"/"});
        let cases: Vec<Value> = [("chat", chat), ("vietnamese", vi), ("cut", big)]
            .into_iter()
            .map(|(name, payload)| {
                let ppm = encrypted_ppm(&payload, &public, &auth).unwrap();
                let plain = crypto::decrypt(&crypto::b64_decode(&ppm), &secret, &auth).unwrap();
                json!({"name":name,"plaintext":String::from_utf8(plain).unwrap(),"body":ppm})
            })
            .collect();
        let out = json!({"privateKey":b64_encode(&secret.to_bytes()),"p256dh":b64_encode(&public),"auth":b64_encode(&auth),"cases":cases});
        std::fs::write(RS_FIXTURES_PATH, serde_json::to_string_pretty(&out).unwrap() + "\n").unwrap();
    }

    #[test]
    fn a_pem_is_read_with_literal_backslash_n() {
        assert!(pem_to_pkcs8("-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----").is_err());
        assert_eq!(pem_to_pkcs8("-----BEGIN PRIVATE KEY-----\\nAAAA\\n-----END PRIVATE KEY-----").unwrap(), vec![0, 0, 0]);
        assert!(pem_to_pkcs8("-----BEGIN PRIVATE KEY-----\n-----END PRIVATE KEY-----").is_err());
    }
}
