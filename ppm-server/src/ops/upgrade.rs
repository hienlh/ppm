//! Upgrade routes (`src/server/routes/upgrade.ts`, `upgrade.service.ts`, `binary-upgrade-*.ts`):
//! `GET /api/upgrade` (`?refresh=1`) and `POST /api/upgrade/apply`.
use crate::{api::ok, notifications::http, Server};
use axum::{
    extract::{OriginalUri, Query, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

pub const VERSION: &str = "0.26.48";
const NPM_REGISTRY_URL: &str = "https://registry.npmjs.org/@hienlh/ppm/latest";
const GH_RELEASE_BASE: &str = "https://github.com/hienlh/ppm/releases/download";
const LATEST_VERSION_CACHE_TTL: Duration = Duration::from_secs(300);
const FETCH_TIMEOUT_SECS: u64 = 10;
const ARCHIVE_TIMEOUT_SECS: u64 = 120;
const ARCHIVE_MAX_BYTES: u64 = 256 * 1024 * 1024;
const OLD_SUFFIX: &str = ".old";

struct CacheEntry {
    at: Instant,
    version: Option<String>,
}

static VERSION_CACHE: OnceLock<Mutex<Option<CacheEntry>>> = OnceLock::new();
static FETCH_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static EXEC_PATH: OnceLock<PathBuf> = OnceLock::new();
static UPGRADE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

async fn unmatched(
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if method == Method::GET {
        return crate::app_shell(uri, headers).await;
    }
    (StatusCode::NOT_FOUND, "404 Not Found").into_response()
}

pub fn routes() -> Router<Server> {
    if let Ok(exe) = std::env::current_exe() {
        let _ = EXEC_PATH.set(exe);
    }
    let upgrade = Router::new()
        .route("/", get(status))
        .route("/apply", post(apply))
        .fallback(unmatched)
        .method_not_allowed_fallback(unmatched);
    Router::new().nest("/api/upgrade", upgrade)
}

/// Compare two semver strings ignoring pre-release suffixes. Returns -1 (a < b), 0 (equal), 1 (a > b).
pub fn compare_semver(a: &str, b: &str) -> i8 {
    let parse = |s: &str| -> [i64; 3] {
        let core = s.split('-').next().unwrap_or("0");
        let mut parts = core.split('.');
        let mut out = [0i64; 3];
        for slot in &mut out {
            *slot = parts
                .next()
                .and_then(|p| p.trim().parse::<i64>().ok())
                .unwrap_or(0);
        }
        out
    };
    let pa = parse(a);
    let pb = parse(b);
    for i in 0..3 {
        if pa[i] < pb[i] {
            return -1;
        }
        if pa[i] > pb[i] {
            return 1;
        }
    }
    0
}

fn newer_of(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (None, b) => b,
        (a, None) => a,
        (Some(a), Some(b)) => {
            if compare_semver(&a, &b) < 0 {
                Some(b)
            } else {
                Some(a)
            }
        }
    }
}

fn read_recorded_version(home: &Path) -> Option<String> {
    let raw = fs::read_to_string(home.join("status.json")).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val["availableVersion"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

async fn check_for_update() -> (bool, Option<String>) {
    let reply = match http::send("GET", NPM_REGISTRY_URL, &[], None, FETCH_TIMEOUT_SECS, true).await {
        Ok(r) if (200..300).contains(&r.status) => r,
        _ => return (false, None),
    };
    let Ok(val) = serde_json::from_slice::<Value>(&reply.body) else {
        return (false, None);
    };
    let Some(latest) = val["version"].as_str().filter(|s| !s.is_empty()).map(str::to_owned) else {
        return (false, None);
    };
    let available = compare_semver(VERSION, &latest) < 0;
    (available, Some(latest))
}

async fn get_latest_published_version(force: bool) -> Option<String> {
    let cache = VERSION_CACHE.get_or_init(|| Mutex::new(None));
    if !force {
        let guard = cache.lock().unwrap();
        if let Some(entry) = guard.as_ref() {
            if entry.at.elapsed() < LATEST_VERSION_CACHE_TTL {
                return entry.version.clone();
            }
        }
    }
    let lock = FETCH_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _inflight = lock.lock().await;
    if !force {
        let guard = cache.lock().unwrap();
        if let Some(entry) = guard.as_ref() {
            if entry.at.elapsed() < LATEST_VERSION_CACHE_TTL {
                return entry.version.clone();
            }
        }
    }
    let (_, fetched) = check_for_update().await;
    let mut guard = cache.lock().unwrap();
    let prev = guard.as_ref().and_then(|e| e.version.clone());
    let remembered = fetched.or(prev);
    *guard = Some(CacheEntry {
        at: Instant::now(),
        version: remembered.clone(),
    });
    remembered
}

async fn status(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let force = q.get("refresh").is_some_and(|v| v == "1");
    let latest = get_latest_published_version(force).await;
    let recorded = read_recorded_version(&s.home);
    let candidate = newer_of(latest, recorded);
    let available = candidate.filter(|c| compare_semver(VERSION, c) < 0);
    ok(json!({
        "currentVersion": VERSION,
        "availableVersion": available,
        "installMethod": "binary",
    }))
}

pub(crate) fn binary_artifact() -> Result<(&'static str, &'static str), String> {
    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "darwin",
        "windows" => "windows",
        other => return Err(format!("Unsupported platform for binary upgrade: {other}")),
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => return Err(format!("Unsupported arch for binary upgrade: {os}/{other}")),
    };
    let name = match (os, arch) {
        ("linux", "x64") => "ppm-linux-x64",
        ("linux", "arm64") => "ppm-linux-arm64",
        ("darwin", "arm64") => "ppm-darwin-arm64",
        ("darwin", "x64") => "ppm-darwin-x64",
        ("windows", "x64") => "ppm-windows-x64",
        _ => return Err(format!("Unsupported arch for binary upgrade: {os}/{arch}")),
    };
    let ext = if os == "windows" { "zip" } else { "tar.gz" };
    Ok((name, ext))
}

pub(crate) fn parse_sha256_sums(text: &str, filename: &str) -> Option<String> {
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let hash = parts.next()?;
        let rest = parts.next()?.trim_start();
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let name = rest.strip_prefix('*').unwrap_or(rest).trim();
        if name == filename {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub(crate) fn verify_checksum(file_path: &Path, expected: Option<&str>) -> Result<(), String> {
    let Some(expected) = expected.filter(|s| !s.is_empty()) else {
        return Err("SHA256SUMS missing entry for artifact — refusing to upgrade".into());
    };
    let bytes = fs::read(file_path).map_err(|e| e.to_string())?;
    let digest = Sha256::digest(&bytes);
    let actual: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    if actual != expected.to_ascii_lowercase() {
        return Err(format!("checksum mismatch: expected {expected}, got {actual}"));
    }
    Ok(())
}

pub(crate) fn locate_payload_root(extract_root: &Path, bin_name: &str) -> Result<PathBuf, String> {
    if extract_root.join(bin_name).exists() {
        return Ok(extract_root.to_path_buf());
    }
    if let Ok(entries) = fs::read_dir(extract_root) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) && entry.path().join(bin_name).exists() {
                return Ok(entry.path());
            }
        }
    }
    Err(format!(
        "incomplete extract: {bin_name} not found under {}",
        extract_root.display()
    ))
}

pub(crate) fn swap_binary_and_web(
    payload_root: &Path,
    exec_path: &Path,
    web_dir: &Path,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let new_binary = payload_root.join("ppm");
    let new_web = payload_root.join("web");
    let old_web = PathBuf::from(format!("{}{OLD_SUFFIX}", web_dir.display()));
    let _ = fs::remove_dir_all(&old_web);
    if web_dir.exists() {
        fs::rename(web_dir, &old_web).map_err(|e| e.to_string())?;
    }
    if let Err(e) = fs::rename(&new_web, web_dir) {
        return Err(e.to_string());
    }
    let _ = fs::remove_dir_all(&old_web);

    let new_walk = payload_root.join("ppm-walk");
    if new_walk.exists() {
        if let Some(bin_dir) = exec_path.parent() {
            let walk_path = bin_dir.join("ppm-walk");
            if fs::rename(&new_walk, &walk_path).is_ok() {
                let _ = fs::set_permissions(&walk_path, fs::Permissions::from_mode(0o755));
            }
        }
    }

    fs::rename(&new_binary, exec_path).map_err(|e| e.to_string())?;
    fs::set_permissions(exec_path, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    Ok(())
}

struct ResetFlag;
impl Drop for ResetFlag {
    fn drop(&mut self) {
        UPGRADE_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

struct RemoveDir(PathBuf);
impl Drop for RemoveDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn apply_binary_upgrade(home: &Path) -> Result<String, String> {
    let (available, latest) = check_for_update().await;
    let Some(new_version) = latest.filter(|_| available) else {
        return Err("Already on latest version".into());
    };
    let (artifact, ext) = binary_artifact()?;
    let artifact_filename = format!("{artifact}.{ext}");
    let asset_url = format!("{GH_RELEASE_BASE}/v{new_version}/{artifact_filename}");
    let sums_url = format!("{GH_RELEASE_BASE}/v{new_version}/SHA256SUMS");

    let head_ok = http::send("HEAD", &asset_url, &[], None, FETCH_TIMEOUT_SECS, true)
        .await
        .is_ok_and(|r| (200..300).contains(&r.status));
    if !head_ok {
        return Err("Release asset not yet available on GitHub — try again shortly".into());
    }

    let tmp_dir = home.join(format!(".upgrade-tmp-{}", &uuid::Uuid::new_v4().to_string()[..8]));
    fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    let _cleanup = RemoveDir(tmp_dir.clone());

    let archive_path = tmp_dir.join(format!("archive.{ext}"));
    let archive_reply = http::send_capped(
        "GET",
        &asset_url,
        &[],
        None,
        ARCHIVE_TIMEOUT_SECS,
        true,
        ARCHIVE_MAX_BYTES,
    )
    .await?;
    if !(200..300).contains(&archive_reply.status) {
        return Err(format!("download failed: HTTP {}", archive_reply.status));
    }
    fs::write(&archive_path, &archive_reply.body).map_err(|e| e.to_string())?;

    let sums_reply = http::send("GET", &sums_url, &[], None, FETCH_TIMEOUT_SECS, true).await?;
    if !(200..300).contains(&sums_reply.status) {
        return Err(format!("SHA256SUMS download failed: HTTP {}", sums_reply.status));
    }
    let sums_text = String::from_utf8_lossy(&sums_reply.body);
    let expected = parse_sha256_sums(&sums_text, &artifact_filename);
    verify_checksum(&archive_path, expected.as_deref())?;

    let extract_root = tmp_dir.join("x");
    fs::create_dir_all(&extract_root).map_err(|e| e.to_string())?;
    let out = tokio::process::Command::new("tar")
        .args(["-xzf"])
        .arg(&archive_path)
        .args(["-C"])
        .arg(&extract_root)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("extract failed (tar): {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let snippet: String = stderr.chars().take(200).collect();
        return Err(format!(
            "extract failed (tar exit {}): {snippet}",
            out.status.code().unwrap_or(-1)
        ));
    }

    let payload_root = locate_payload_root(&extract_root, "ppm")?;
    if !payload_root.join("web").exists() {
        return Err("incomplete extract: web/ missing from payload".into());
    }

    let exec_path = match EXEC_PATH.get() {
        Some(p) => p.clone(),
        None => std::env::current_exe().map_err(|e| e.to_string())?,
    };
    let web_dir = exec_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("web");
    swap_binary_and_web(&payload_root, &exec_path, &web_dir)?;
    Ok(new_version)
}

pub(crate) fn signal_supervisor_upgrade(home: &Path) -> Result<(), String> {
    let raw = fs::read_to_string(home.join("status.json")).map_err(|e| e.to_string())?;
    let data: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let pid_raw = data["supervisorPid"]
        .as_i64()
        .filter(|&p| p > 0)
        .ok_or_else(|| "No supervisor PID".to_string())?;
    let pid = rustix::process::Pid::from_raw(pid_raw as i32)
        .ok_or_else(|| "No supervisor PID".to_string())?;
    rustix::process::test_kill_process(pid).map_err(|e| e.to_string())?;
    rustix::process::kill_process(pid, rustix::process::Signal::USR1).map_err(|e| e.to_string())?;
    Ok(())
}

async fn apply(State(s): State<Server>) -> Response {
    if UPGRADE_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": "Upgrade already in progress"})),
        )
            .into_response();
    }
    let _reset = ResetFlag;
    let new_version = match apply_binary_upgrade(&s.home).await {
        Ok(v) => v,
        Err(msg) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": msg})),
            )
                .into_response();
        }
    };
    match signal_supervisor_upgrade(&s.home) {
        Ok(()) => ok(json!({
            "success": true,
            "newVersion": new_version,
            "restart": true,
        }))
        .into_response(),
        Err(err) => ok(json!({
            "success": true,
            "newVersion": new_version,
            "restart": false,
            "message": format!("Upgraded to v{new_version}. Restart manually: ppm restart (signal failed: {err})"),
        }))
        .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_ignores_prerelease() {
        assert_eq!(compare_semver("0.26.48", "0.26.48"), 0);
        assert_eq!(compare_semver("0.26.48", "0.26.48-beta.1"), 0);
        assert_eq!(compare_semver("0.26.48", "0.26.49"), -1);
        assert_eq!(compare_semver("0.26.48", "0.27.0-beta.1"), -1);
        assert_eq!(compare_semver("0.26.48", "0.26.47"), 1);
        assert_eq!(compare_semver("1.0.0", "0.99.99"), 1);
    }

    #[test]
    fn sha256_manifest_parsing_and_verification() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("ppm-linux-x64.tar.gz");
        fs::write(&f, b"hello archive").unwrap();
        let digest = Sha256::digest(b"hello archive");
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let sums = format!(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  other.tar.gz\n{hex} *ppm-linux-x64.tar.gz\n"
        );
        assert_eq!(
            parse_sha256_sums(&sums, "ppm-linux-x64.tar.gz").as_deref(),
            Some(hex.as_str())
        );
        assert_eq!(parse_sha256_sums(&sums, "missing.tar.gz"), None);
        assert!(verify_checksum(&f, Some(&hex)).is_ok());
        assert!(verify_checksum(&f, None)
            .unwrap_err()
            .contains("SHA256SUMS missing entry"));
        assert!(verify_checksum(&f, Some(&"0".repeat(64)))
            .unwrap_err()
            .contains("checksum mismatch"));
    }

    #[test]
    fn atomic_swap_replaces_binary_web_and_optional_walk() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm-server");
        let live_web = dir.path().join("web");
        fs::write(&live_bin, b"old-bin").unwrap();
        fs::create_dir_all(&live_web).unwrap();
        fs::write(live_web.join("index.html"), b"old-web").unwrap();

        let payload = dir.path().join("payload");
        fs::create_dir_all(payload.join("web")).unwrap();
        fs::write(payload.join("ppm"), b"new-bin").unwrap();
        fs::write(payload.join("web/index.html"), b"new-web").unwrap();
        fs::write(payload.join("ppm-walk"), b"new-walk").unwrap();

        swap_binary_and_web(&payload, &live_bin, &live_web).unwrap();
        assert_eq!(fs::read(&live_bin).unwrap(), b"new-bin");
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"new-web");
        assert_eq!(fs::read(dir.path().join("ppm-walk")).unwrap(), b"new-walk");
        assert!(!dir.path().join("web.old").exists());
    }

    #[test]
    fn signal_supervisor_handles_missing_status_and_pid() {
        let dir = tempfile::tempdir().unwrap();
        assert!(signal_supervisor_upgrade(dir.path()).is_err());
        fs::write(dir.path().join("status.json"), r#"{"availableVersion":"1.0.0"}"#).unwrap();
        assert_eq!(
            signal_supervisor_upgrade(dir.path()).unwrap_err(),
            "No supervisor PID"
        );
    }
}
