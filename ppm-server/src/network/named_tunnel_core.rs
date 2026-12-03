use crate::{
    api,
    basic::settings_store,
    network::{
        cloudflared,
        tunnel_registry::kill_process_tree,
        tunnel_service::resolve_tunnel_config,
    },
    notifications::http,
    Server,
};
use axum::http::{HeaderMap, StatusCode};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use chrono::Utc;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use regex::Regex;
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::OnceLock,
    time::Duration,
};
use tokio::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgoCert {
    pub zone_id: String,
    pub account_id: String,
    pub api_token: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OriginCertState {
    Absent,
    Unparseable(String),
    Parsed(ArgoCert),
}

#[derive(Debug)]
pub struct SetupError {
    pub status: StatusCode,
    pub message: String,
}

impl SetupError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn into_failure(self) -> api::Failure {
        api::Failure(self.status, self.message)
    }
}

fn user_home_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        env::var_os("HOME").map(PathBuf::from)
    }
    #[cfg(windows)]
    {
        if let Some(p) = env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(p));
        }
        if let (Some(drive), Some(path)) = (
            env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return Some(PathBuf::from(combined));
        }
        env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

pub fn get_origin_cert_path() -> PathBuf {
    if let Some(p) = env::var_os("TUNNEL_ORIGIN_CERT").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    let home = user_home_dir().unwrap_or_else(|| PathBuf::from("/"));
    home.join(".cloudflared").join("cert.pem")
}

fn extract_pem_payload(pem: &str) -> Option<String> {
    static STRICT: OnceLock<Regex> = OnceLock::new();
    let strict = STRICT.get_or_init(|| {
        Regex::new(r"(?s)-----BEGIN ARGO TUNNEL TOKEN-----(.*?)-----END ARGO TUNNEL TOKEN-----")
            .unwrap()
    });
    if let Some(cap) = strict.captures(pem) {
        return Some(cap.get(1)?.as_str().to_owned());
    }
    // Generic fallback: match `-----BEGIN <LABEL>----- ... -----END <LABEL>-----` where <LABEL> contains TOKEN.
    static BEGIN: OnceLock<Regex> = OnceLock::new();
    let begin =
        BEGIN.get_or_init(|| Regex::new(r"-----BEGIN ([A-Z0-9 ]*TOKEN[A-Z0-9 ]*)-----").unwrap());
    for cap in begin.captures_iter(pem) {
        let label = cap.get(1)?.as_str();
        let start = cap.get(0)?.end();
        let end_marker = format!("-----END {label}-----");
        if let Some(rel_end) = pem[start..].find(&end_marker) {
            return Some(pem[start..start + rel_end].to_owned());
        }
    }
    None
}

fn is_hex32(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn read_origin_cert_state(path: Option<&Path>) -> OriginCertState {
    let cert_path = path
        .map(Path::to_path_buf)
        .unwrap_or_else(get_origin_cert_path);
    if !cert_path.exists() {
        return OriginCertState::Absent;
    }
    let Ok(raw) = fs::read_to_string(&cert_path) else {
        return OriginCertState::Unparseable("cert.pem could not be read".into());
    };
    let Some(payload) = extract_pem_payload(&raw) else {
        return OriginCertState::Unparseable("no TOKEN PEM block found".into());
    };
    let compact: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    let Ok(bytes) = BASE64.decode(compact.as_bytes()) else {
        return OriginCertState::Unparseable("PEM block is not valid base64".into());
    };
    let Ok(decoded) = String::from_utf8(bytes) else {
        return OriginCertState::Unparseable("PEM payload is not valid JSON".into());
    };
    let Ok(json) = serde_json::from_str::<Value>(&decoded) else {
        return OriginCertState::Unparseable("PEM payload is not valid JSON".into());
    };
    let Some(obj) = json.as_object() else {
        return OriginCertState::Unparseable("PEM payload is not a JSON object".into());
    };
    let zone_id = obj.get("zoneID").and_then(|v| v.as_str()).unwrap_or("");
    let account_id = obj.get("accountID").and_then(|v| v.as_str()).unwrap_or("");
    let api_token = obj.get("apiToken").and_then(|v| v.as_str()).unwrap_or("");
    if zone_id.is_empty() || account_id.is_empty() || api_token.is_empty() {
        return OriginCertState::Unparseable(
            "cert is missing zoneID/accountID/apiToken".into(),
        );
    }
    if !is_hex32(zone_id) || !is_hex32(account_id) {
        return OriginCertState::Unparseable("zoneID/accountID are not 32-char hex ids".into());
    }
    OriginCertState::Parsed(ArgoCert {
        zone_id: zone_id.to_owned(),
        account_id: account_id.to_owned(),
        api_token: api_token.to_owned(),
    })
}

pub fn pins_match(cert: &ArgoCert, tunnel_raw: Option<&Value>) -> bool {
    let resolved = resolve_tunnel_config(tunnel_raw);
    if resolved.mode != "named" {
        return true;
    }
    resolved.zone_id.as_deref() == Some(cert.zone_id.as_str())
        && resolved.account_id.as_deref() == Some(cert.account_id.as_str())
}

pub fn current_cert_state(tunnel_raw: Option<&Value>) -> &'static str {
    match read_origin_cert_state(None) {
        OriginCertState::Absent => "none",
        OriginCertState::Unparseable(_) => "invalid",
        OriginCertState::Parsed(cert) => {
            if pins_match(&cert, tunnel_raw) {
                "ok"
            } else {
                "mismatch"
            }
        }
    }
}

pub fn rename_cert_aside() -> bool {
    let path = get_origin_cert_path();
    if !path.exists() {
        return false;
    }
    let stamp = Utc::now()
        .format("%Y-%m-%dT%H-%M-%S-%3fZ")
        .to_string();
    let dest = PathBuf::from(format!("{}.bak-{stamp}", path.display()));
    fs::rename(&path, &dest).is_ok()
}

pub fn propose_hostname(zone: &str) -> String {
    format!("ppm.{}", zone.trim().to_ascii_lowercase())
}

pub fn validate_hostname(hostname: &str, zone: &str) -> Result<(), String> {
    let host = hostname.trim().to_ascii_lowercase();
    let z = zone.trim().to_ascii_lowercase();
    if host.is_empty() || z.is_empty() {
        return Err("hostname and zone are required".into());
    }
    if host.len() > 253 {
        return Err("hostname exceeds 253 characters".into());
    }
    if host == z {
        return Err(
            "hostname cannot be the zone apex — a PPM token must never rewrite the zone's own record"
                .into(),
        );
    }
    if host == format!("www.{z}") {
        return Err("www is reserved".into());
    }
    let suffix = format!(".{z}");
    if !host.ends_with(&suffix) {
        return Err(format!(
            "hostname must be a subdomain of {z} — cloudflared silently mis-routes anything else"
        ));
    }
    let prefix = &host[..host.len() - suffix.len()];
    if prefix.contains('.') {
        return Err("hostname must be exactly one label above the zone".into());
    }
    static LABEL: OnceLock<Regex> = OnceLock::new();
    let label_re = LABEL.get_or_init(|| Regex::new(r"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$").unwrap());
    for label in host.split('.') {
        if !label_re.is_match(label) {
            return Err(format!("invalid DNS label: \"{label}\""));
        }
    }
    Ok(())
}

pub fn ensure_named_tunnel_config(home: &Path) -> Result<PathBuf, String> {
    let path = home.join("cloudflared-named.yml");
    if !path.exists() {
        fs::create_dir_all(home).map_err(|e| e.to_string())?;
        fs::write(&path, "no-autoupdate: true\n").map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = fs::metadata(&path) {
            let mut perms = m.permissions();
            perms.set_mode(0o600);
            let _ = fs::set_permissions(&path, perms);
        }
    }
    Ok(path)
}

/// Write the named-tunnel run token to `<home>/named-tunnel.token` (mode 0600 on Unix).
/// Overwritten on every call so rotated tokens take effect immediately; token never appears in argv.
pub fn write_named_tunnel_token(home: &Path, token: &str) -> Result<PathBuf, String> {
    if !home.exists() {
        fs::create_dir_all(home).map_err(|e| e.to_string())?;
    }
    let path = home.join("named-tunnel.token");
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| e.to_string())?;
        f.write_all(token.as_bytes()).map_err(|e| e.to_string())?;
        if let Ok(m) = fs::metadata(&path) {
            let mut perms = m.permissions();
            perms.set_mode(0o600);
            let _ = fs::set_permissions(&path, perms);
        }
    }
    #[cfg(not(unix))]
    {
        fs::write(&path, token.as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(path)
}

/// Argv for the long-running named-tunnel connector. The run token is written to a 0600 file and
/// passed via `--token-file` — never as a literal argument.
pub fn named_run_args(home: &Path, token: &str, port: u16) -> Result<Vec<String>, String> {
    let cfg = ensure_named_tunnel_config(home)?;
    let token_path = write_named_tunnel_token(home, token)?;
    Ok(vec![
        "--config".into(),
        cfg.to_string_lossy().into_owned(),
        "tunnel".into(),
        "run".into(),
        "--token-file".into(),
        token_path.to_string_lossy().into_owned(),
        "--url".into(),
        format!("http://127.0.0.1:{port}"),
    ])
}

pub fn management_prefix(home: &Path) -> Result<Vec<String>, String> {
    let cert = get_origin_cert_path();
    let cfg = ensure_named_tunnel_config(home)?;
    Ok(vec![
        "--origincert".into(),
        cert.to_string_lossy().into_owned(),
        "--config".into(),
        cfg.to_string_lossy().into_owned(),
    ])
}

pub fn create_tunnel_args(home: &Path, name: &str) -> Result<Vec<String>, String> {
    let mut a = management_prefix(home)?;
    a.extend(["tunnel".into(), "create".into(), name.into()]);
    Ok(a)
}

pub fn tunnel_token_args(home: &Path, name: &str) -> Result<Vec<String>, String> {
    let mut a = management_prefix(home)?;
    a.extend(["tunnel".into(), "token".into(), name.into()]);
    Ok(a)
}

pub fn route_dns_args(
    home: &Path,
    name: &str,
    hostname: &str,
    overwrite: bool,
) -> Result<Vec<String>, String> {
    let mut a = management_prefix(home)?;
    a.extend(["tunnel".into(), "route".into(), "dns".into()]);
    if overwrite {
        a.push("--overwrite-dns".into());
    }
    a.push(name.into());
    a.push(hostname.into());
    Ok(a)
}

fn os_hostname() -> String {
    if let Ok(s) = fs::read_to_string("/proc/sys/kernel/hostname") {
        let t = s.trim();
        if !t.is_empty() {
            return t.to_owned();
        }
    }
    #[cfg(windows)]
    if let Ok(s) = env::var("COMPUTERNAME") {
        let t = s.trim();
        if !t.is_empty() {
            return t.to_owned();
        }
    }
    env::var("HOSTNAME").unwrap_or_else(|_| "localhost".into())
}

fn sanitize_slug(s: &str) -> String {
    s.to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

pub fn ppm_home_suffix(home: &Path) -> String {
    let user_home = user_home_dir();
    let is_default = user_home.as_ref().is_some_and(|h| {
        #[cfg(unix)]
        {
            home == h.join(".ppm") || home == h.join(".ppm-rs")
        }
        #[cfg(windows)]
        {
            use crate::storage::platform_win::path_strip_prefix_components;
            path_strip_prefix_components(home, &h.join(".ppm")).is_some_and(|c| c.is_empty())
                || path_strip_prefix_components(home, &h.join(".ppm-rs"))
                    .is_some_and(|c| c.is_empty())
        }
    });
    if is_default {
        return String::new();
    }
    let dir = home
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let trimmed = dir.trim_start_matches('.');
    let clean = sanitize_slug(trimmed);
    if clean.is_empty() {
        "-alt".into()
    } else {
        format!("-{clean}")
    }
}

pub fn tunnel_name_for_host(home: &Path) -> String {
    let sanitized = sanitize_slug(&os_hostname());
    let suffix = ppm_home_suffix(home);
    let full = format!("ppm-{sanitized}{suffix}");
    full.chars().take(32).collect()
}

pub fn share_tunnel_name_for_host(home: &Path) -> String {
    let sanitized = sanitize_slug(&os_hostname());
    let suffix = ppm_home_suffix(home);
    let full = format!("ppm-share-{sanitized}{suffix}");
    full.chars().take(32).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertLiveCheck {
    Valid,
    Invalid,
    Unreachable,
}

pub async fn verify_cert_live(api_token: &str) -> CertLiveCheck {
    let auth = format!("Bearer {api_token}");
    let reply = match http::request(
        "GET",
        "https://api.cloudflare.com/client/v4/user/tokens/verify",
        &[("Authorization", auth.as_str())],
        None,
        8,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return CertLiveCheck::Unreachable,
    };
    if reply.status == 401 || reply.status == 403 {
        return CertLiveCheck::Invalid;
    }
    if reply.status == 429 || reply.status >= 500 {
        return CertLiveCheck::Unreachable;
    }
    let Ok(json) = serde_json::from_slice::<Value>(&reply.body) else {
        return CertLiveCheck::Unreachable;
    };
    match json.get("success").and_then(|v| v.as_bool()) {
        Some(true) => CertLiveCheck::Valid,
        Some(false) => CertLiveCheck::Invalid,
        None => CertLiveCheck::Unreachable,
    }
}

pub async fn fetch_zone_name(zone_id: &str, api_token: &str) -> Result<String, String> {
    let enc_zone = utf8_percent_encode(zone_id, NON_ALPHANUMERIC).to_string();
    let url = format!("https://api.cloudflare.com/client/v4/zones/{enc_zone}");
    let auth = format!("Bearer {api_token}");
    let reply = http::request("GET", &url, &[("Authorization", auth.as_str())], None, 10).await?;
    let json = serde_json::from_slice::<Value>(&reply.body).ok();
    let name = json
        .as_ref()
        .filter(|j| j.get("success").and_then(|v| v.as_bool()) == Some(true))
        .and_then(|j| j.get("result"))
        .and_then(|r| r.get("name"))
        .and_then(|n| n.as_str())
        .filter(|s| !s.is_empty());
    if !(200..300).contains(&reply.status) || name.is_none() {
        return Err(format!(
            "Cloudflare rejected the certificate token (HTTP {}) — log in again",
            reply.status
        ));
    }
    Ok(name.unwrap().to_owned())
}

async fn cf_get(url: &str, api_token: &str) -> Result<Value, String> {
    let auth = format!("Bearer {api_token}");
    let reply = http::request("GET", url, &[("Authorization", auth.as_str())], None, 10).await?;
    let json = serde_json::from_slice::<Value>(&reply.body).ok();
    if !(200..300).contains(&reply.status)
        || json
            .as_ref()
            .and_then(|j| j.get("success"))
            .and_then(|v| v.as_bool())
            != Some(true)
    {
        return Err(format!("Cloudflare API call failed (HTTP {})", reply.status));
    }
    Ok(json.unwrap())
}

pub async fn fetch_dns_records(
    zone_id: &str,
    api_token: &str,
    name: &str,
) -> Result<Vec<String>, String> {
    let enc_zone = utf8_percent_encode(zone_id, NON_ALPHANUMERIC).to_string();
    let enc_name = utf8_percent_encode(name, NON_ALPHANUMERIC).to_string();
    let url = format!(
        "https://api.cloudflare.com/client/v4/zones/{enc_zone}/dns_records?name={enc_name}"
    );
    let json = cf_get(&url, api_token).await?;
    let records = json
        .get("result")
        .and_then(|r| r.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("content").and_then(|c| c.as_str()).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Ok(records)
}

#[derive(Clone, Debug)]
pub struct ExistingTunnel {
    pub id: String,
    pub active_connections: usize,
}

pub async fn fetch_tunnel_by_name(
    account_id: &str,
    api_token: &str,
    name: &str,
) -> Result<Option<ExistingTunnel>, String> {
    let enc_acct = utf8_percent_encode(account_id, NON_ALPHANUMERIC).to_string();
    let enc_name = utf8_percent_encode(name, NON_ALPHANUMERIC).to_string();
    let url = format!(
        "https://api.cloudflare.com/client/v4/accounts/{enc_acct}/cfd_tunnel?name={enc_name}&is_deleted=false"
    );
    let json = cf_get(&url, api_token).await?;
    let Some(arr) = json.get("result").and_then(|r| r.as_array()) else {
        return Ok(None);
    };
    for item in arr {
        if let Some(id) = item
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            let active = item
                .get("connections")
                .and_then(|c| c.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            return Ok(Some(ExistingTunnel {
                id: id.to_owned(),
                active_connections: active,
            }));
        }
    }
    Ok(None)
}

pub struct RunCloudflaredResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub async fn run_cloudflared(
    home: &Path,
    args: &[String],
    timeout_ms: u64,
) -> Result<RunCloudflaredResult, String> {
    let bin = cloudflared::ensure_cloudflared(home).await?;
    let child = Command::new(&bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| e.to_string())?;
    let pid = child.id().unwrap_or(0);
    match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output()).await {
        Ok(Ok(out)) => Ok(RunCloudflaredResult {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => {
            if pid > 0 {
                kill_process_tree(pid);
            }
            Err(format!("cloudflared timed out after {timeout_ms}ms"))
        }
    }
}

pub fn extract_login_url(text: &str) -> Option<String> {
    static PRIMARY: OnceLock<Regex> = OnceLock::new();
    let primary = PRIMARY
        .get_or_init(|| Regex::new(r"https://dash\.cloudflare\.com/argotunnel\?[^\s]+").unwrap());
    if let Some(m) = primary.find(text) {
        return Some(m.as_str().to_owned());
    }
    static FALLBACK: OnceLock<Regex> = OnceLock::new();
    let fallback = FALLBACK.get_or_init(|| Regex::new(r"https://[^\s]+").unwrap());
    for line in text.lines() {
        if line.to_ascii_lowercase().contains("argotunnel") {
            if let Some(m) = fallback.find(line) {
                return Some(m.as_str().to_owned());
            }
        }
    }
    None
}

pub fn is_login_success(text: &str) -> bool {
    text.contains("You have successfully logged in.")
}

pub fn token_shape_valid(token: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9+/=._-]{100,}$").unwrap())
        .is_match(token)
}

pub async fn auth_enabled(s: &Server) -> bool {
    api::db(s.clone(), |c| {
        let auth = settings_store::get(c, "auth")?;
        let enabled = auth
            .as_ref()
            .and_then(|v| v.get("enabled"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        Ok(enabled)
    })
    .await
    .unwrap_or(true)
}

pub fn host_from_headers(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("host")?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    // Parse host[:port] via Url so IPv6 `[::1]:8080` and domain `127.0.0.1:8355` both extract hostname cleanly.
    url::Url::parse(&format!("http://{raw}"))
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
}

pub async fn assert_mutation_allowed(
    s: &Server,
    headers: &HeaderMap,
    what: &str,
) -> Result<(), api::Failure> {
    if !auth_enabled(s).await {
        return Err(api::Failure(
            StatusCode::FORBIDDEN,
            format!("{what} requires PPM authentication to be enabled"),
        ));
    }
    if let Some(origin_raw) = headers.get("origin").and_then(|v| v.to_str().ok()) {
        let origin_host = url::Url::parse(origin_raw)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()));
        let req_host = host_from_headers(headers);
        if origin_host.is_none() || origin_host != req_host {
            return Err(api::Failure(
                StatusCode::FORBIDDEN,
                "cross-origin request rejected".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_origin_cert_pem_and_hostname_rules() {
        let payload = BASE64.encode(
            json!({
                "zoneID": "a".repeat(32),
                "accountID": "b".repeat(32),
                "apiToken": "tok-123"
            })
            .to_string(),
        );
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("cert.pem");
        fs::write(
            &p,
            format!("-----BEGIN ARGO TUNNEL TOKEN-----\n{payload}\n-----END ARGO TUNNEL TOKEN-----\n"),
        )
        .unwrap();
        match read_origin_cert_state(Some(&p)) {
            OriginCertState::Parsed(c) => {
                assert_eq!(c.api_token, "tok-123");
            }
            other => panic!("expected Parsed, got {other:?}"),
        }

        assert!(validate_hostname("ppm.example.com", "example.com").is_ok());
        assert!(validate_hostname("example.com", "example.com").is_err());
        assert!(validate_hostname("www.example.com", "example.com").is_err());
        assert!(validate_hostname("a.b.example.com", "example.com").is_err());
        assert!(validate_hostname("ppm.other.com", "example.com").is_err());
    }

    #[test]
    fn named_run_args_writes_private_token_file_and_keeps_token_off_argv() {
        let dir = tempfile::tempdir().unwrap();
        let secret = "super-secret-named-tunnel-token-xyz";
        let args = named_run_args(dir.path(), secret, 3210).unwrap();
        assert_eq!(args[0], "--config");
        assert!(Path::new(&args[1]).exists());
        assert_eq!(args[2], "tunnel");
        assert_eq!(args[3], "run");
        assert_eq!(args[4], "--token-file");
        let token_path = PathBuf::from(&args[5]);
        assert_eq!(token_path, dir.path().join("named-tunnel.token"));
        assert_eq!(fs::read_to_string(&token_path).unwrap(), secret);
        assert_eq!(args[6], "--url");
        assert_eq!(args[7], "http://127.0.0.1:3210");
        assert!(!args.iter().any(|a| a.contains(secret)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
