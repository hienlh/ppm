use crate::{
    api,
    basic::{settings_config::js_string, settings_store},
    network::supervisor_state::read_status,
    notifications::http,
    storage::platform_win,
    Server,
};
use axum::{
    body::Bytes,
    extract::State,
    http::StatusCode,
    routing::{get, post},
    Router,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use uuid::Uuid;

pub const DEFAULT_CLOUD_URL: &str = "https://cloud.ppm.sh";
const HEARTBEAT_INTERVAL_SECS: u64 = 5 * 60;
const PPM_VERSION: &str = crate::ops::upgrade::VERSION;

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static MACHINE_ID_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CloudAuth {
    pub access_token: String,
    pub refresh_token: String,
    pub email: String,
    pub cloud_url: String,
    pub saved_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CloudDevice {
    pub device_id: String,
    pub secret_key: String,
    pub name: String,
    pub machine_id: String,
    pub cloud_url: String,
    pub linked_at: String,
}

#[derive(Clone, Default)]
pub struct CloudState {
    heartbeat: Arc<Mutex<Option<tokio::task::AbortHandle>>>,
}

impl CloudState {
    pub fn start_heartbeat(&self, home: PathBuf, tunnel_url: String) {
        let handle = tokio::spawn(async move {
            let _ = send_heartbeat(&home, &tunnel_url).await;
            let mut interval = tokio::time::interval(Duration::from_secs(HEARTBEAT_INTERVAL_SECS));
            interval.tick().await; // skip immediate first tick
            loop {
                interval.tick().await;
                let _ = send_heartbeat(&home, &tunnel_url).await;
            }
        });
        let mut g = self.heartbeat.lock().unwrap();
        if let Some(prev) = g.replace(handle.abort_handle()) {
            prev.abort();
        }
    }

    pub fn sync_if_linked(&self, home: &Path, tunnel_url: &str) {
        if get_cloud_device(home).is_some() {
            self.start_heartbeat(home.to_path_buf(), tunnel_url.to_owned());
        }
    }

    pub fn stop_heartbeat(&self) {
        let mut g = self.heartbeat.lock().unwrap();
        if let Some(prev) = g.take() {
            prev.abort();
        }
    }
}

pub(crate) fn auth_file(home: &Path) -> PathBuf {
    home.join("cloud-auth.json")
}

fn device_file(home: &Path) -> PathBuf {
    home.join("cloud-device.json")
}

fn machine_id_file(home: &Path) -> PathBuf {
    home.join("machine-id")
}

fn atomic_write_private(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        "{}.tmp.{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id(),
        seq,
    ));
    let mut f = platform_win::open_private_create_new(&tmp)?;
    if let Err(e) = f.write_all(content) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

pub fn get_machine_id(home: &Path) -> Result<String, String> {
    let _guard = MACHINE_ID_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let p = machine_id_file(home);
    if let Ok(raw) = fs::read_to_string(&p) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let id = Uuid::new_v4().simple().to_string();
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = p.with_file_name(format!("machine-id.tmp.{}.{seq}", std::process::id()));

    // Stage the complete private file before publishing so no concurrent process
    // or crash before publication can ever observe an empty or partial machine-id.
    {
        let mut f = platform_win::open_private_create_new(&tmp).map_err(|e| e.to_string())?;
        if let Err(e) = f.write_all(id.as_bytes()).and_then(|_| f.sync_data()) {
            drop(f);
            let _ = fs::remove_file(&tmp);
            return Err(e.to_string());
        }
    }

    // Publish atomically without overwriting a winner via same-volume hard_link.
    let link_res = fs::hard_link(&tmp, &p);
    let _ = fs::remove_file(&tmp);

    match link_res {
        Ok(()) => Ok(id),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let raw = fs::read_to_string(&p).map_err(|e| e.to_string())?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Err("machine-id file is empty".to_owned())
            } else {
                Ok(trimmed.to_owned())
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

pub fn get_cloud_auth(home: &Path) -> Option<CloudAuth> {
    let raw = fs::read_to_string(auth_file(home)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_cloud_auth(home: &Path, auth: &CloudAuth) -> Result<(), String> {
    let body = serde_json::to_string_pretty(auth).map_err(|e| e.to_string())?;
    let path = auth_file(home);
    atomic_write_private(&path, body.as_bytes()).map_err(|e| node_write_error(&e, &path))
}

/// `fs.writeFileSync`'s error text for the failures a write of the auth file can meet.
fn node_write_error(e: &std::io::Error, path: &Path) -> String {
    let path = path.display();
    match e.raw_os_error() {
        Some(2) => format!("ENOENT: no such file or directory, open '{path}'"),
        Some(13) => format!("EACCES: permission denied, open '{path}'"),
        Some(20) => format!("ENOTDIR: not a directory, open '{path}'"),
        Some(21) => format!("EISDIR: illegal operation on a directory, open '{path}'"),
        _ => e.to_string(),
    }
}

pub fn remove_cloud_auth(home: &Path) {
    let _ = fs::remove_file(auth_file(home));
}

pub fn get_cloud_device(home: &Path) -> Option<CloudDevice> {
    let raw = fs::read_to_string(device_file(home)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_cloud_device(home: &Path, device: &CloudDevice) -> Result<(), String> {
    let body = serde_json::to_string_pretty(device).map_err(|e| e.to_string())?;
    atomic_write_private(&device_file(home), body.as_bytes()).map_err(|e| e.to_string())
}

pub fn remove_cloud_device(home: &Path) {
    let _ = fs::remove_file(device_file(home));
}

pub(crate) fn os_hostname() -> String {
    if let Ok(s) = fs::read_to_string("/proc/sys/kernel/hostname") {
        let t = s.trim();
        if !t.is_empty() {
            return t.to_owned();
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown Machine".to_owned())
}

async fn config_cloud_url(s: &Server) -> String {
    api::db(s.clone(), |c| {
        Ok(settings_store::get(c, "cloud_url")
            .ok()
            .flatten()
            .and_then(|v| v.as_str().map(ToOwned::to_owned))
            .filter(|u| !u.is_empty()))
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| DEFAULT_CLOUD_URL.to_owned())
}

async fn config_device_name(s: &Server) -> Option<String> {
    api::db(s.clone(), |c| {
        Ok(settings_store::get(c, "device_name")
            .ok()
            .flatten()
            .and_then(|v| v.as_str().map(ToOwned::to_owned))
            .filter(|n| !n.is_empty()))
    })
    .await
    .ok()
    .flatten()
}

async fn refresh_access_token(home: &Path, auth: &CloudAuth) -> Option<CloudAuth> {
    if auth.refresh_token.is_empty() {
        return None;
    }
    let url = format!("{}/auth/refresh", auth.cloud_url);
    let body = json!({ "refresh_token": auth.refresh_token }).to_string();
    let reply = http::request(
        "POST",
        &url,
        &[("Content-Type", "application/json")],
        Some(&body),
        15,
    )
    .await
    .ok()?;
    if !(200..300).contains(&reply.status) {
        return None;
    }
    let data: Value = serde_json::from_slice(&reply.body).ok()?;
    if data.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        return None;
    }
    let access_token = data
        .get("access_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())?
        .to_owned();
    let refreshed = CloudAuth {
        access_token,
        refresh_token: data
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| auth.refresh_token.clone()),
        email: data
            .get("email")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| auth.email.clone()),
        cloud_url: auth.cloud_url.clone(),
        saved_at: Utc::now().to_rfc3339(),
    };
    let _ = save_cloud_auth(home, &refreshed);
    Some(refreshed)
}

pub(crate) async fn cloud_fetch(
    home: &Path,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<http::Reply, String> {
    let creds = get_cloud_auth(home)
        .ok_or_else(|| "Not logged in. Run 'ppm cloud login' first.".to_owned())?;
    let url = format!("{}{path}", creds.cloud_url);
    let auth_header = format!("Bearer {}", creds.access_token);
    let reply = http::request(
        method,
        &url,
        &[
            ("Authorization", &auth_header),
            ("Content-Type", "application/json"),
        ],
        body,
        20,
    )
    .await?;

    if reply.status == 401 && !creds.refresh_token.is_empty() {
        if let Some(refreshed) = refresh_access_token(home, &creds).await {
            let new_auth = format!("Bearer {}", refreshed.access_token);
            return http::request(
                method,
                &url,
                &[
                    ("Authorization", &new_auth),
                    ("Content-Type", "application/json"),
                ],
                body,
                20,
            )
            .await;
        }
    }
    Ok(reply)
}

fn describe_tunnel_health(home: &Path) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    let s = read_status(home);
    let warning = s
        .get("tunnelWarning")
        .and_then(|v| v.as_str())
        .filter(|w| !w.is_empty());
    let mode = s
        .get("tunnelMode")
        .and_then(|v| v.as_str())
        .filter(|m| *m == "named" || *m == "quick");
    map.insert(
        "status".into(),
        json!(if warning.is_some() { "degraded" } else { "online" }),
    );
    if let Some(m) = mode {
        map.insert("tunnel_mode".into(), json!(m));
    }
    if let Some(w) = warning {
        map.insert("tunnel_warning".into(), json!(w));
    }
    map
}

pub async fn send_heartbeat(home: &Path, tunnel_url: &str) -> bool {
    let Some(device) = get_cloud_device(home) else {
        return false;
    };
    let mut payload = describe_tunnel_health(home);
    payload.insert("secret_key".into(), json!(device.secret_key));
    payload.insert("tunnel_url".into(), json!(tunnel_url));
    payload.insert("name".into(), json!(device.name));
    let url = format!("{}/api/devices/{}/heartbeat", device.cloud_url, device.device_id);
    let body = Value::Object(payload).to_string();
    match http::request(
        "POST",
        &url,
        &[("Content-Type", "application/json")],
        Some(&body),
        15,
    )
    .await
    {
        Ok(r) => (200..300).contains(&r.status),
        Err(_) => false,
    }
}

// --- Route Handlers ---

async fn status(State(s): State<Server>) -> api::Reply {
    let auth = get_cloud_auth(&s.home);
    let device = get_cloud_device(&s.home);
    let tunnel_url = s.network.tunnel_service.get_tunnel_url(&s.home);
    let cloud_url = match auth.as_ref().map(|a| a.cloud_url.clone()) {
        Some(u) => u,
        None => config_cloud_url(&s).await,
    };
    Ok(api::ok(json!({
        "logged_in": auth.is_some(),
        "email": auth.as_ref().map(|a| a.email.as_str()),
        "cloud_url": cloud_url,
        "linked": device.is_some(),
        "device_name": device.as_ref().map(|d| d.name.as_str()),
        "device_id": device.as_ref().map(|d| d.device_id.as_str()),
        "tunnel_active": tunnel_url.is_some(),
        "tunnel_url": tunnel_url,
    })))
}

async fn login(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let body: Value = serde_json::from_slice(&raw)
        .map_err(|_| api::bad("access_token and email required"))?;
    let access_token = body
        .get("access_token")
        .and_then(|v| v.as_str())
        .filter(|t| !t.is_empty());
    let email = body
        .get("email")
        .and_then(|v| v.as_str())
        .filter(|e| !e.is_empty());
    let (Some(access_token), Some(email)) = (access_token, email) else {
        return Err(api::bad("access_token and email required"));
    };
    let cloud_url = match body.get("cloud_url").and_then(|v| v.as_str()) {
        Some(u) => u.to_owned(),
        None => config_cloud_url(&s).await,
    };
    let auth = CloudAuth {
        access_token: access_token.to_owned(),
        refresh_token: String::new(),
        email: email.to_owned(),
        cloud_url,
        saved_at: Utc::now().to_rfc3339(),
    };
    save_cloud_auth(&s.home, &auth).map_err(|e| api::Failure(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(api::ok(json!({ "email": email })))
}

async fn logout(State(s): State<Server>) -> api::Reply {
    remove_cloud_auth(&s.home);
    Ok(api::ok(json!(true)))
}

/// `linkDevice`: registers (or re-registers) this machine with PPM Cloud and saves the device file.
/// The name is the one asked for, else the configured device name, else the host name.
pub(crate) async fn link_device(
    home: &Path,
    name: Option<String>,
    configured_name: Option<String>,
) -> Result<CloudDevice, String> {
    let auth = get_cloud_auth(home).ok_or_else(|| "Not logged in. Run 'ppm cloud login' first.".to_owned())?;
    let machine_id = get_machine_id(home)?;
    let device_name = name
        .filter(|n| !n.is_empty())
        .or_else(|| configured_name.filter(|n| !n.is_empty()))
        .unwrap_or_else(os_hostname);

    let payload = json!({
        "machine_id": machine_id,
        "name": device_name,
        "version": PPM_VERSION,
    })
    .to_string();

    let reply = cloud_fetch(home, "POST", "/api/devices", Some(&payload)).await?;

    if !(200..300).contains(&reply.status) {
        let text = String::from_utf8_lossy(&reply.body).into_owned();
        return Err(format!("Failed to register device: {text}"));
    }

    let data = bun_json(&reply.body)?;
    js_prop(&data, "id", "data.id")?;
    let device = CloudDevice {
        device_id: data.get("id").and_then(|v| v.as_str()).unwrap_or("").to_owned(),
        secret_key: data.get("secret_key").and_then(|v| v.as_str()).unwrap_or("").to_owned(),
        name: device_name,
        machine_id,
        cloud_url: auth.cloud_url,
        linked_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    };
    save_cloud_device(home, &device)?;
    Ok(device)
}

async fn link(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({}));
    let req_name = body
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|n| !n.is_empty())
        .map(ToOwned::to_owned);
    let configured = config_device_name(&s).await;
    let device = link_device(&s.home, req_name, configured)
        .await
        .map_err(|e| api::Failure(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let tunnel_url = s.network.tunnel_service.get_tunnel_url(&s.home);
    let synced = if let Some(url) = tunnel_url {
        s.network.cloud.start_heartbeat((*s.home).clone(), url);
        true
    } else {
        false
    };

    Ok(api::ok(json!({
        "device_id": device.device_id,
        "name": device.name,
        "synced": synced,
    })))
}

/// Updates the linked device's display name in PPM Cloud and persists it locally (`renameCloudDevice`).
/// Returns `Ok(None)` when this machine is not linked to PPM Cloud.
pub async fn rename_cloud_device(home: &Path, name: &str) -> Result<Option<CloudDevice>, String> {
    let Some(device) = get_cloud_device(home) else {
        return Ok(None);
    };
    let body = json!({ "name": name }).to_string();
    let reply = cloud_fetch(
        home,
        "PUT",
        &format!("/api/devices/{}", device.device_id),
        Some(&body),
    )
    .await?;
    if !(200..300).contains(&reply.status) {
        return Err(format!(
            "Failed to rename device in PPM Cloud (HTTP {})",
            reply.status
        ));
    }
    let renamed = CloudDevice {
        name: name.to_owned(),
        ..device
    };
    save_cloud_device(home, &renamed)?;
    Ok(Some(renamed))
}

/// `unlinkDevice`: removes this machine from PPM Cloud, and the device file whatever Cloud answers.
pub(crate) async fn unlink_device(home: &Path) {
    if let Some(device) = get_cloud_device(home) {
        let _ = cloud_fetch(home, "DELETE", &format!("/api/devices/{}", device.device_id), None).await;
    }
    remove_cloud_device(home);
}

async fn unlink(State(s): State<Server>) -> api::Reply {
    unlink_device(&s.home).await;
    s.network.cloud.stop_heartbeat();
    Ok(api::ok(json!(true)))
}

/// `listDevices`: every device of the signed-in account, as Cloud sends them (`devices`, absent
/// when Cloud sent none).
pub(crate) async fn list_devices(home: &Path) -> Result<Option<Value>, String> {
    let reply = cloud_fetch(home, "GET", "/api/devices", None).await?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("Failed to list devices: {}", reply.status));
    }
    let data = bun_json(&reply.body)?;
    Ok(js_prop(&data, "devices", "(await res.json()).devices")?.cloned())
}

/// `getAlias`: this machine's permanent-link slug as Cloud sends it, `null` when it has none.
pub(crate) async fn get_alias_slug(home: &Path) -> Result<Value, String> {
    let device = get_cloud_device(home).ok_or_else(|| "Not linked to PPM Cloud. Run: ppm cloud link".to_owned())?;
    let auth = get_cloud_auth(home).ok_or_else(|| "Not logged in. Run: ppm cloud login".to_owned())?;
    let url = format!("{}/api/devices/{}/slug", device.cloud_url, device.device_id);
    let auth_header = format!("Bearer {}", auth.access_token);
    let reply = http::request("GET", &url, &[("Authorization", &auth_header)], None, 20).await?;
    if !(200..300).contains(&reply.status) {
        if reply.status == 401 {
            return Err("Session expired. Run: ppm cloud login".to_owned());
        }
        return Err(format!("HTTP {}", reply.status));
    }
    let data = bun_json(&reply.body)?;
    Ok(js_prop(&data, "slug", "(await res.json()).slug")?.filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null))
}

/// `await res.json()` on a `fetch` answer as Bun 1.3 gives it: `null` for an empty body, the parsed
/// body, or the `SyntaxError` message it throws for anything else that is not JSON.
pub(crate) fn bun_json(body: &[u8]) -> Result<Value, String> {
    if body.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(body).map_err(|_| "Failed to parse JSON".to_owned())
}

/// A property read on what `res.json()` gave: the `TypeError` JavaScriptCore throws on `null`
/// (naming the expression as Bun compiled it), `undefined` on any other value that is no object.
pub(crate) fn js_prop<'a>(data: &'a Value, key: &str, expr: &str) -> Result<Option<&'a Value>, String> {
    match data {
        Value::Null => Err(format!("null is not an object (evaluating '{expr}')")),
        Value::Object(map) => Ok(map.get(key)),
        _ => Ok(None),
    }
}

/// `new Error(data.error ?? "HTTP <status>")` for a slug PATCH Cloud refused.
fn slug_error(status: u16, error: Option<&Value>) -> String {
    match error {
        None | Some(Value::Null) => format!("HTTP {status}"),
        Some(e) => js_string(e),
    }
}

/// `setAlias`: claims `slug` with the device key. The slug Cloud answered, absent when it sent none.
pub(crate) async fn set_alias(home: &Path, slug: &str) -> Result<Option<Value>, String> {
    let device = get_cloud_device(home).ok_or_else(|| "Not linked to PPM Cloud. Run: ppm cloud link".to_owned())?;
    let url = format!("{}/api/devices/{}/slug", device.cloud_url, device.device_id);
    let payload = json!({ "slug": slug, "secret_key": device.secret_key }).to_string();
    let reply = http::request("PATCH", &url, &[("Content-Type", "application/json")], Some(&payload), 20).await?;
    // The body is read before the status, as `setAlias` does.
    let data = bun_json(&reply.body)?;
    if !(200..300).contains(&reply.status) {
        return Err(slug_error(reply.status, js_prop(&data, "error", "data.error")?));
    }
    Ok(js_prop(&data, "slug", "data.slug")?.cloned())
}

/// `removeAlias`: clears the slug with the device key.
pub(crate) async fn remove_alias(home: &Path) -> Result<(), String> {
    let device = get_cloud_device(home).ok_or_else(|| "Not linked to PPM Cloud. Run: ppm cloud link".to_owned())?;
    let url = format!("{}/api/devices/{}/slug", device.cloud_url, device.device_id);
    let payload = json!({ "slug": null, "secret_key": device.secret_key }).to_string();
    let reply = http::request("PATCH", &url, &[("Content-Type", "application/json")], Some(&payload), 20).await?;
    if !(200..300).contains(&reply.status) {
        let data = bun_json(&reply.body)?;
        return Err(slug_error(reply.status, js_prop(&data, "error", "data.error")?));
    }
    Ok(())
}

async fn get_alias(State(s): State<Server>) -> api::Reply {
    let slug = get_alias_slug(&s.home).await.map_err(api::bad)?;
    Ok(api::ok(json!({ "slug": slug })))
}

async fn patch_alias(State(s): State<Server>, raw: Bytes) -> api::Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({}));
    let Some(slug_val) = body.get("slug") else {
        return Err(api::bad("slug required — send null to remove the alias"));
    };
    if slug_val.as_str() == Some("") {
        return Err(api::bad("slug required — send null to remove the alias"));
    }
    if slug_val.is_null() {
        remove_alias(&s.home).await.map_err(api::bad)?;
        return Ok(api::ok(json!({ "slug": null })));
    }
    let slug_str = slug_val
        .as_str()
        .ok_or_else(|| api::bad("slug required — send null to remove the alias"))?;
    // `ok(await setAlias(slug))`: a slug Cloud did not send is absent from the answer.
    let mut out = serde_json::Map::new();
    if let Some(slug) = set_alias(&s.home, slug_str).await.map_err(api::bad)? {
        out.insert("slug".into(), slug);
    }
    Ok(api::ok(Value::Object(out)))
}

async fn login_url(State(s): State<Server>) -> api::Reply {
    let cloud_url = config_cloud_url(&s).await;
    let url = format!("{cloud_url}/auth/google/login");
    Ok(api::ok(json!({
        "url": url,
        "cloud_url": cloud_url,
    })))
}

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/status", get(status))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/link", post(link))
        .route("/unlink", post(unlink))
        .route("/alias", get(get_alias).patch(patch_alias))
        .route("/login-url", get(login_url))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn an_unwritable_auth_file_fails_with_node_write_text() {
        let dir = std::env::temp_dir().join(format!("ppm-cloud-unwritable-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(auth_file(&dir)).unwrap();
        let auth = CloudAuth {
            access_token: "t".into(),
            refresh_token: String::new(),
            email: "e@x".into(),
            cloud_url: "http://c".into(),
            saved_at: "2026-12-04T00:00:00.000Z".into(),
        };
        let path = auth_file(&dir);
        assert_eq!(
            save_cloud_auth(&dir, &auth),
            Err(format!("EISDIR: illegal operation on a directory, open '{}'", path.display()))
        );
        assert!(get_cloud_auth(&dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cloud_answers_read_as_bun_reads_them() {
        assert_eq!(bun_json(b""), Ok(Value::Null));
        assert_eq!(bun_json(b"teapot"), Err("Failed to parse JSON".to_owned()));
        assert_eq!(bun_json(br#"{"slug":"a"}"#), Ok(json!({"slug": "a"})));
        let null = Value::Null;
        assert_eq!(js_prop(&null, "error", "data.error"), Err("null is not an object (evaluating 'data.error')".to_owned()));
        assert_eq!(js_prop(&json!([1]), "slug", "x"), Ok(None));
        assert_eq!(js_prop(&json!({"slug": 1}), "slug", "x"), Ok(Some(&json!(1))));
        assert_eq!(slug_error(409, Some(&json!("Slug already taken"))), "Slug already taken");
        assert_eq!(slug_error(400, Some(&json!(5))), "5");
        assert_eq!(slug_error(418, Some(&Value::Null)), "HTTP 418");
        assert_eq!(slug_error(418, None), "HTTP 418");
    }

    #[test]
    fn saves_auth_and_device_with_0600_and_persists_machine_id() {
        let dir = std::env::temp_dir().join(format!("ppm-cloud-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let id1 = get_machine_id(&dir).unwrap();
        let id2 = get_machine_id(&dir).unwrap();
        assert_eq!(id1.len(), 32);
        assert_eq!(id1, id2);

        let auth = CloudAuth {
            access_token: "tok".into(),
            refresh_token: "ref".into(),
            email: "a@b.test".into(),
            cloud_url: "http://127.0.0.1:9999".into(),
            saved_at: "2026-12-01T00:00:00Z".into(),
        };
        save_cloud_auth(&dir, &auth).unwrap();
        #[cfg(unix)]
        {
            let mode = fs::metadata(auth_file(&dir)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert_eq!(get_cloud_auth(&dir).unwrap().email, "a@b.test");

        let dev = CloudDevice {
            device_id: "dev-1".into(),
            secret_key: "sec-1".into(),
            name: "box".into(),
            machine_id: id1,
            cloud_url: "http://127.0.0.1:9999".into(),
            linked_at: "2026-12-01T00:00:00Z".into(),
        };
        save_cloud_device(&dir, &dev).unwrap();
        #[cfg(unix)]
        {
            let dmode = fs::metadata(device_file(&dir)).unwrap().permissions().mode() & 0o777;
            assert_eq!(dmode, 0o600);
        }
        assert_eq!(get_cloud_device(&dir).unwrap().device_id, "dev-1");

        remove_cloud_auth(&dir);
        remove_cloud_device(&dir);
        assert!(get_cloud_auth(&dir).is_none());
        assert!(get_cloud_device(&dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn machine_id_child_worker() {
        let Ok(dir) = std::env::var("PPM_TEST_MACHINE_ID_DIR") else {
            return;
        };
        let id = get_machine_id(Path::new(&dir)).unwrap();
        println!("MACHINE_ID={id}");
    }

    #[test]
    fn independent_processes_and_interrupted_staging_publish_single_machine_id() {
        let dir = std::env::temp_dir().join(format!(
            "ppm-machine-id-procs-{}-{}",
            std::process::id(),
            NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Simulate an interrupted process that staged a temp file before publication:
        // machine-id itself was never created, so future calls must succeed cleanly.
        let orphan_tmp = dir.join("machine-id.tmp.999999.1");
        fs::write(&orphan_tmp, "interrupted-partial").unwrap();
        assert!(!machine_id_file(&dir).exists());

        // Spawn 8 independent OS processes (no shared mutex) racing on get_machine_id(&dir).
        let exe = std::env::current_exe().unwrap();
        let mut children = Vec::new();
        for _ in 0..8 {
            children.push(
                std::process::Command::new(&exe)
                    .args([
                        "--exact",
                        "network::cloud::tests::machine_id_child_worker",
                        "--nocapture",
                    ])
                    .env("PPM_TEST_MACHINE_ID_DIR", &dir)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
        }
        let mut observed = Vec::new();
        for child in children {
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "child failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let stdout = String::from_utf8_lossy(&out.stdout);
            let id = stdout
                .lines()
                .find_map(|l| l.strip_prefix("MACHINE_ID="))
                .expect("missing MACHINE_ID line")
                .trim()
                .to_owned();
            observed.push(id);
        }
        let persisted = fs::read_to_string(machine_id_file(&dir)).unwrap();
        assert_eq!(persisted.len(), 32);
        assert_ne!(persisted, "interrupted-partial");
        for id in &observed {
            assert_eq!(id, &persisted);
        }
        #[cfg(unix)]
        {
            let mode = fs::metadata(machine_id_file(&dir)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_get_machine_id_returns_single_persisted_id() {
        let dir = std::env::temp_dir().join(format!("ppm-machine-id-race-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let dir = Arc::new(dir);
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let mut handles = Vec::new();
        for _ in 0..16 {
            let d = dir.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                get_machine_id(&d).unwrap()
            }));
        }
        let ids: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let persisted = fs::read_to_string(machine_id_file(&dir)).unwrap();
        assert_eq!(persisted.len(), 32);
        for id in &ids {
            assert_eq!(id, &persisted);
        }
        let _ = fs::remove_dir_all(&*dir);
    }

    #[test]
    fn describes_tunnel_health_online_and_degraded() {
        let dir = std::env::temp_dir().join(format!("ppm-cloud-health-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let h1 = describe_tunnel_health(&dir);
        assert_eq!(h1.get("status"), Some(&json!("online")));
        assert!(h1.get("tunnel_mode").is_none());

        fs::write(
            dir.join("status.json"),
            r#"{"tunnelMode":"named","tunnelWarning":"DNS failed"}"#,
        )
        .unwrap();
        let h2 = describe_tunnel_health(&dir);
        assert_eq!(h2.get("status"), Some(&json!("degraded")));
        assert_eq!(h2.get("tunnel_mode"), Some(&json!("named")));
        assert_eq!(h2.get("tunnel_warning"), Some(&json!("DNS failed")));

        let _ = fs::remove_dir_all(&dir);
    }
}
