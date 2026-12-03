//! Upgrade routes (`src/server/routes/upgrade.ts`, `upgrade.service.ts`, `binary-upgrade-*.ts`):
//! `GET /api/upgrade` (`?refresh=1`) and `POST /api/upgrade/apply`.
use crate::{api::ok, notifications::http, Server};
use axum::{
    extract::{Query, State},
    http::StatusCode,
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
const ZIP_MAX_ENTRIES: usize = 10_000;
const ZIP_MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
const OLD_SUFFIX: &str = ".old";

struct CacheEntry {
    at: Instant,
    version: Option<String>,
}

static VERSION_CACHE: OnceLock<Mutex<Option<CacheEntry>>> = OnceLock::new();
static FETCH_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static EXEC_PATH: OnceLock<PathBuf> = OnceLock::new();
static UPGRADE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

pub fn routes() -> Router<Server> {
    if let Ok(exe) = std::env::current_exe() {
        let _ = EXEC_PATH.set(exe.clone());
        cleanup_stale_binary_upgrade_artifacts(&exe, cfg!(windows));
    }
    let upgrade = Router::new()
        .route("/", get(status))
        .route("/apply", post(apply))
        .fallback(crate::static_files::unmatched_req)
        .method_not_allowed_fallback(crate::static_files::unmatched_req);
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

fn remove_path_any_checked(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.is_dir() {
                fs::remove_dir_all(path)
                    .map_err(|e| format!("failed to remove {}: {e}", path.display()))
            } else {
                fs::remove_file(path)
                    .map_err(|e| format!("failed to remove {}: {e}", path.display()))
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("failed to inspect {}: {e}", path.display())),
    }
}

fn remove_path_any(path: &Path) {
    let _ = remove_path_any_checked(path);
}

fn cleanup_stale_stage_dirs(dir: &Path, keep: Option<&Path>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if keep.is_some_and(|k| k == path) {
                continue;
            }
            if entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(".ppm-upgrade-stage-"))
            {
                remove_path_any(&path);
            }
        }
    }
}

/// Create a same-volume backup of `live` at `backup` WITHOUT moving or removing `live`.
/// Uses a hardlink so the existing executable remains live at `live` until a single atomic
/// rename-over; falls back to copying bytes + permissions if hardlinks are unsupported.
fn backup_live_file(live: &Path, backup: &Path) -> Result<bool, String> {
    let meta = match fs::symlink_metadata(live) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("failed to inspect {}: {e}", live.display())),
    };
    if !meta.is_file() {
        return Err(format!(
            "live target is not a regular file: {}",
            live.display()
        ));
    }
    if fs::hard_link(live, backup).is_ok() {
        return Ok(true);
    }
    fs::copy(live, backup).map_err(|e| format!("failed to back up {}: {e}", live.display()))?;
    fs::set_permissions(backup, meta.permissions()).map_err(|e| {
        format!(
            "failed to preserve backup permissions for {}: {e}",
            live.display()
        )
    })?;
    Ok(true)
}

fn stage_executable(src: &Path, dst: &Path, label: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(src)
        .map_err(|e| format!("payload {label} unavailable: {e}"))?;
    if !meta.is_file() {
        return Err(format!("payload {label} must be a regular file"));
    }
    if meta.len() == 0 {
        return Err(format!("payload {label} is empty"));
    }
    fs::copy(src, dst).map_err(|e| format!("failed to stage {label}: {e}"))?;
    crate::platform::set_path_mode_unix_or_writable(dst, 0o755)
        .map_err(|e| format!("failed to stage {label} permissions: {e}"))?;
    Ok(())
}

fn copy_dir_staged(src: &Path, dst: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(src)
        .map_err(|e| format!("payload web directory unavailable: {e}"))?;
    if !meta.is_dir() {
        return Err("payload web entry must be a directory".into());
    }
    fs::create_dir_all(dst)
        .map_err(|e| format!("failed to create staged web dir {}: {e}", dst.display()))?;
    for entry in fs::read_dir(src)
        .map_err(|e| format!("failed to read payload web dir {}: {e}", src.display()))?
    {
        let entry = entry.map_err(|e| format!("failed to list payload web dir: {e}"))?;
        let child_src = entry.path();
        let child_dst = dst.join(entry.file_name());
        let child_meta = fs::symlink_metadata(&child_src)
            .map_err(|e| format!("failed to inspect {}: {e}", child_src.display()))?;
        let ft = child_meta.file_type();
        if ft.is_symlink() {
            return Err(format!(
                "payload web entry must not contain symlinks: {}",
                child_src.display()
            ));
        } else if ft.is_dir() {
            copy_dir_staged(&child_src, &child_dst)?;
        } else if ft.is_file() {
            fs::copy(&child_src, &child_dst)
                .map_err(|e| format!("failed to stage web file {}: {e}", child_src.display()))?;
            crate::platform::stage_path_mode_with_min(&child_meta, &child_dst, 0o600).map_err(
                |e| {
                    format!(
                        "failed to stage web file permissions {}: {e}",
                        child_dst.display()
                    )
                },
            )?;
        } else {
            return Err(format!(
                "payload web entry has unsupported file type: {}",
                child_src.display()
            ));
        }
    }
    crate::platform::stage_path_mode_with_min(&meta, dst, 0o700)
        .map_err(|e| format!("failed to stage web dir permissions {}: {e}", dst.display()))?;
    Ok(())
}

fn payload_bin_name(is_windows: bool) -> &'static str {
    if is_windows {
        "ppm.exe"
    } else {
        "ppm"
    }
}

fn payload_walk_name(is_windows: bool) -> &'static str {
    if is_windows {
        "ppm-walk.exe"
    } else {
        "ppm-walk"
    }
}

/// Best-effort recovery and removal of `*.old` artifacts a prior Windows upgrade left beside the
/// binary. Runs at startup; locked or missing files never block boot. No-op off Windows.
///
/// If a prior upgrade died mid-swap after renaming `web/` or `ppm-walk.exe` to `*.old` (before
/// moving the staged replacement into place), the missing live path is restored from its `*.old`
/// backup before removing leftover backups or pruning stale stage directories. Any non-`NotFound`
/// inspection error on either backup or live path (or a failed restore) leaves backups and stage
/// directories intact.
fn cleanup_stale_binary_upgrade_artifacts_with<MetaFn, RenameFn, RemoveFn>(
    exec_path: &Path,
    is_windows: bool,
    mut inspect: MetaFn,
    mut rename_path: RenameFn,
    mut remove_path: RemoveFn,
) where
    MetaFn: FnMut(&Path) -> std::io::Result<()>,
    RenameFn: FnMut(&Path, &Path) -> std::io::Result<()>,
    RemoveFn: FnMut(&Path),
{
    if !is_windows {
        return;
    }
    let mut recover_or_remove = |live: &Path, backup: &Path| -> bool {
        match inspect(backup) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
        match inspect(live) {
            Ok(()) => {
                remove_path(backup);
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => rename_path(backup, live).is_ok(),
            Err(_) => false,
        }
    };

    let old_exec = PathBuf::from(format!("{}{OLD_SUFFIX}", exec_path.display()));
    let mut recovered_all = recover_or_remove(exec_path, &old_exec);
    if let Some(bin_dir) = exec_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        recovered_all &= recover_or_remove(
            &bin_dir.join("ppm.exe"),
            &bin_dir.join(format!("ppm.exe{OLD_SUFFIX}")),
        );
        recovered_all &= recover_or_remove(
            &bin_dir.join("ppm-walk.exe"),
            &bin_dir.join(format!("ppm-walk.exe{OLD_SUFFIX}")),
        );
        recovered_all &= recover_or_remove(
            &bin_dir.join("web"),
            &bin_dir.join(format!("web{OLD_SUFFIX}")),
        );
        if recovered_all {
            cleanup_stale_stage_dirs(bin_dir, None);
        }
    }
}

pub(crate) fn cleanup_stale_binary_upgrade_artifacts(exec_path: &Path, is_windows: bool) {
    cleanup_stale_binary_upgrade_artifacts_with(
        exec_path,
        is_windows,
        |p| fs::symlink_metadata(p).map(|_| ()),
        |from, to| fs::rename(from, to),
        remove_path_any,
    );
}

pub(crate) fn extract_zip_archive(archive_path: &Path, extract_root: &Path) -> Result<(), String> {
    use std::io::Read;
    use std::path::Component;

    let file =
        fs::File::open(archive_path).map_err(|e| format!("extract failed (zip): {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("extract failed (zip): {e}"))?;
    if archive.len() > ZIP_MAX_ENTRIES {
        return Err(format!(
            "extract failed (zip): too many entries ({} > {ZIP_MAX_ENTRIES})",
            archive.len()
        ));
    }

    let mut total_written: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("extract failed (zip): {e}"))?;
        if entry.is_symlink()
            || entry
                .unix_mode()
                .is_some_and(|m| (m & 0o170000) == 0o120000)
        {
            return Err("extract failed (zip): archive must not contain symlinks".into());
        }
        let Some(rel) = entry.enclosed_name() else {
            return Err("extract failed (zip): unsafe path in archive".into());
        };
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) => {
                    if crate::platform::is_windows_reserved_device_name(&seg.to_string_lossy()) {
                        return Err(format!(
                            "extract failed (zip): reserved device name in path {}",
                            rel.display()
                        ));
                    }
                }
                _ => {
                    return Err("extract failed (zip): unsafe path component in archive".into());
                }
            }
        }
        let out_path = extract_root.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("extract failed (zip): {e}"))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("extract failed (zip): {e}"))?;
            }
            let mut out_file = fs::File::create(&out_path)
                .map_err(|e| format!("extract failed (zip): {e}"))?;
            let remaining = ZIP_MAX_TOTAL_BYTES.saturating_sub(total_written);
            let mut limited = (&mut entry).take(remaining.saturating_add(1));
            let copied = std::io::copy(&mut limited, &mut out_file)
                .map_err(|e| format!("extract failed (zip): {e}"))?;
            if copied > remaining {
                return Err(
                    "extract failed (zip): uncompressed payload exceeds size limit".into(),
                );
            }
            total_written = total_written.saturating_add(copied);
        }
    }
    Ok(())
}

async fn extract_archive(
    archive_path: &Path,
    ext: &str,
    extract_root: &Path,
) -> Result<(), String> {
    if ext == "zip" {
        let archive = archive_path.to_path_buf();
        let dest = extract_root.to_path_buf();
        return tokio::task::spawn_blocking(move || extract_zip_archive(&archive, &dest))
            .await
            .map_err(|e| format!("extract failed (zip task): {e}"))?;
    }
    let mut cmd = tokio::process::Command::new("tar");
    cmd.args(["-xzf"])
        .arg(archive_path)
        .args(["-C"])
        .arg(extract_root)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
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
    Ok(())
}

pub(crate) fn swap_binary_and_web(
    payload_root: &Path,
    exec_path: &Path,
    web_dir: &Path,
) -> Result<(), String> {
    swap_binary_and_web_with(payload_root, exec_path, web_dir, |_| Ok(()))
}

/// Stage and validate every payload file and its permissions on the target volume before touching
/// live files, retain `.old` backups until all replacements succeed, and roll back every step on
/// failure.
pub(crate) fn swap_binary_and_web_with<F>(
    payload_root: &Path,
    exec_path: &Path,
    web_dir: &Path,
    on_step: F,
) -> Result<(), String>
where
    F: FnMut(&str) -> Result<(), String>,
{
    swap_binary_and_web_for(payload_root, exec_path, web_dir, cfg!(windows), on_step)
}

/// Platform-parameterized implementation of `swap_binary_and_web_with` so cross-platform tests
/// exercise both the Unix atomic-rename-over path and the Windows `.exe` rename-aside path.
pub(crate) fn swap_binary_and_web_for<F>(
    payload_root: &Path,
    exec_path: &Path,
    web_dir: &Path,
    is_windows: bool,
    mut on_step: F,
) -> Result<(), String>
where
    F: FnMut(&str) -> Result<(), String>,
{
    // 1. Validate target directories and stage all payload files + permissions before touching live files.
    let bin_dir = exec_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "invalid executable path".to_string())?;
    if !bin_dir.is_dir() {
        return Err(format!(
            "target binary directory does not exist: {}",
            bin_dir.display()
        ));
    }
    let web_parent = web_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "invalid web directory path".to_string())?;
    if !web_parent.is_dir() {
        return Err(format!(
            "target web parent directory does not exist: {}",
            web_parent.display()
        ));
    }

    let stage_id = &uuid::Uuid::new_v4().to_string()[..8];
    let bin_stage_dir = bin_dir.join(format!(".ppm-upgrade-stage-{stage_id}"));
    fs::create_dir(&bin_stage_dir)
        .map_err(|e| format!("failed to create binary staging dir: {e}"))?;
    let _bin_stage_cleanup = RemoveDir(bin_stage_dir.clone());

    let (web_stage_root, _web_stage_cleanup) = if web_parent == bin_dir {
        (bin_stage_dir.clone(), None)
    } else {
        let dir = web_parent.join(format!(".ppm-upgrade-stage-{stage_id}"));
        fs::create_dir(&dir).map_err(|e| format!("failed to create web staging dir: {e}"))?;
        (dir.clone(), Some(RemoveDir(dir)))
    };

    let bin_name = payload_bin_name(is_windows);
    let walk_name = payload_walk_name(is_windows);

    let staged_binary = bin_stage_dir.join(bin_name);
    stage_executable(&payload_root.join(bin_name), &staged_binary, "binary")?;

    let staged_web = web_stage_root.join("web");
    copy_dir_staged(&payload_root.join("web"), &staged_web)?;
    let staged_index = staged_web.join("index.html");
    let index_meta = fs::symlink_metadata(&staged_index)
        .map_err(|_| "incomplete extract: web/index.html missing from payload".to_string())?;
    if !index_meta.is_file() {
        return Err("payload web/index.html must be a regular file".into());
    }
    if index_meta.len() == 0 {
        return Err("payload web/index.html is empty".into());
    }

    let src_walk = payload_root.join(walk_name);
    let staged_walk = bin_stage_dir.join(walk_name);
    let has_new_walk = match fs::symlink_metadata(&src_walk) {
        Ok(_) => {
            stage_executable(&src_walk, &staged_walk, walk_name)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("payload {walk_name} check failed: {e}")),
    };

    let walk_path = bin_dir.join(walk_name);
    let old_web = PathBuf::from(format!("{}{OLD_SUFFIX}", web_dir.display()));
    let old_walk = PathBuf::from(format!("{}{OLD_SUFFIX}", walk_path.display()));
    let old_bin = PathBuf::from(format!("{}{OLD_SUFFIX}", exec_path.display()));
    remove_path_any_checked(&old_web)?;
    if has_new_walk {
        remove_path_any_checked(&old_walk)?;
    }
    remove_path_any_checked(&old_bin)?;

    let mut had_web = false;
    let mut web_moved_in = false;
    let mut had_walk = false;
    let mut walk_moved_in = false;
    let mut had_bin = false;
    let mut bin_moved_in = false;

    let rollback = |had_web: bool,
                    web_moved_in: bool,
                    had_walk: bool,
                    walk_moved_in: bool,
                    had_bin: bool,
                    bin_moved_in: bool| {
        if is_windows {
            // Windows renames running `.exe` files aside to `.old` before moving the new file in,
            // so rollback must clear any newly moved-in binary and restore `.old` back to live path.
            if bin_moved_in && fs::rename(exec_path, &staged_binary).is_err() {
                remove_path_any(exec_path);
            }
            if had_bin
                && fs::symlink_metadata(&old_bin).is_ok()
                && fs::symlink_metadata(exec_path).is_err()
            {
                let _ = fs::rename(&old_bin, exec_path);
            }

            if walk_moved_in && fs::rename(&walk_path, &staged_walk).is_err() {
                remove_path_any(&walk_path);
            }
            if had_walk
                && fs::symlink_metadata(&old_walk).is_ok()
                && fs::symlink_metadata(&walk_path).is_err()
            {
                let _ = fs::rename(&old_walk, &walk_path);
            }
        } else {
            if bin_moved_in {
                if had_bin && fs::symlink_metadata(&old_bin).is_ok() {
                    // Single atomic rename-over restores original inode with zero absent window.
                    let _ = fs::rename(&old_bin, exec_path);
                } else {
                    remove_path_any(exec_path);
                }
            } else if had_bin {
                remove_path_any(&old_bin);
            }

            if walk_moved_in {
                if had_walk && fs::symlink_metadata(&old_walk).is_ok() {
                    let _ = fs::rename(&old_walk, &walk_path);
                } else {
                    remove_path_any(&walk_path);
                }
            } else if had_walk {
                remove_path_any(&old_walk);
            }
        }

        if web_moved_in && fs::rename(web_dir, &staged_web).is_err() {
            remove_path_any(web_dir);
        }
        if had_web
            && fs::symlink_metadata(&old_web).is_ok()
            && fs::symlink_metadata(web_dir).is_err()
        {
            let _ = fs::rename(&old_web, web_dir);
        }
    };

    if is_windows {
        // Validate live executables before touching any live path.
        if let Ok(meta) = fs::symlink_metadata(exec_path) {
            if !meta.is_file() {
                return Err(format!(
                    "live target is not a regular file: {}",
                    exec_path.display()
                ));
            }
        }
        if has_new_walk {
            if let Ok(meta) = fs::symlink_metadata(&walk_path) {
                if !meta.is_file() {
                    return Err(format!(
                        "live target is not a regular file: {}",
                        walk_path.display()
                    ));
                }
            }
        }
    } else {
        // Create same-volume hardlink backups of live executables while keeping both at their live
        // paths; process death before atomic rename-over leaves the existing executable intact.
        had_bin = backup_live_file(exec_path, &old_bin)?;
        if has_new_walk {
            match backup_live_file(&walk_path, &old_walk) {
                Ok(existed) => had_walk = existed,
                Err(e) => {
                    rollback(
                        had_web,
                        web_moved_in,
                        had_walk,
                        walk_moved_in,
                        had_bin,
                        bin_moved_in,
                    );
                    return Err(e);
                }
            }
        }
    }

    if let Err(e) = on_step("stage") {
        rollback(
            had_web,
            web_moved_in,
            had_walk,
            walk_moved_in,
            had_bin,
            bin_moved_in,
        );
        return Err(e);
    }

    // 2. Swap web/, keeping old_web backup until commit.
    if fs::symlink_metadata(web_dir).is_ok() {
        if let Err(e) = fs::rename(web_dir, &old_web) {
            rollback(
                had_web,
                web_moved_in,
                had_walk,
                walk_moved_in,
                had_bin,
                bin_moved_in,
            );
            return Err(format!("failed to back up web/: {e}"));
        }
        had_web = true;
    }
    if let Err(e) = on_step("web").and_then(|()| {
        fs::rename(&staged_web, web_dir).map_err(|e| format!("failed to replace web/: {e}"))
    }) {
        rollback(
            had_web,
            web_moved_in,
            had_walk,
            walk_moved_in,
            had_bin,
            bin_moved_in,
        );
        return Err(e);
    }
    web_moved_in = true;

    // 3. Swap optional ppm-walk[.exe]. On Windows a running `.exe` cannot be overwritten in place,
    //    so rename the live helper aside to `.old` first and restore it if move-in fails.
    if has_new_walk {
        if is_windows && fs::symlink_metadata(&walk_path).is_ok() {
            if let Err(e) = fs::rename(&walk_path, &old_walk) {
                rollback(
                    had_web,
                    web_moved_in,
                    had_walk,
                    walk_moved_in,
                    had_bin,
                    bin_moved_in,
                );
                return Err(format!("failed to move aside {walk_name}: {e}"));
            }
            had_walk = true;
        }
        if let Err(e) = on_step("walk").and_then(|()| {
            fs::rename(&staged_walk, &walk_path)
                .map_err(|e| format!("failed to replace {walk_name}: {e}"))
        }) {
            rollback(
                had_web,
                web_moved_in,
                had_walk,
                walk_moved_in,
                had_bin,
                bin_moved_in,
            );
            return Err(e);
        }
        walk_moved_in = true;
    }

    // 4. Swap main binary. On Unix, single atomic rename-over keeps exec_path live throughout.
    //    On Windows, rename the running `.exe` aside to `.old` first, then move the staged `.exe`
    //    into place (restoring `.old` on failure so the install is never left without a binary).
    if is_windows && fs::symlink_metadata(exec_path).is_ok() {
        if let Err(e) = fs::rename(exec_path, &old_bin) {
            rollback(
                had_web,
                web_moved_in,
                had_walk,
                walk_moved_in,
                had_bin,
                bin_moved_in,
            );
            return Err(format!("failed to move aside binary: {e}"));
        }
        had_bin = true;
    }
    if let Err(e) = on_step("binary").and_then(|()| {
        fs::rename(&staged_binary, exec_path)
            .map_err(|e| format!("failed to replace binary: {e}"))
    }) {
        rollback(
            had_web,
            web_moved_in,
            had_walk,
            walk_moved_in,
            had_bin,
            bin_moved_in,
        );
        return Err(e);
    }
    bin_moved_in = true;

    if let Err(e) = on_step("commit") {
        rollback(
            had_web,
            web_moved_in,
            had_walk,
            walk_moved_in,
            had_bin,
            bin_moved_in,
        );
        return Err(e);
    }

    // 5. Commit succeeded: remove retained backups and stale stage dirs.
    //    On Windows, `old_bin` and `old_walk` may still be locked by the running process, so they
    //    stay in place and are cleaned on next boot by `cleanup_stale_binary_upgrade_artifacts`.
    if !is_windows {
        remove_path_any(&old_bin);
        if has_new_walk {
            remove_path_any(&old_walk);
        }
    }
    remove_path_any(&old_web);
    cleanup_stale_stage_dirs(bin_dir, Some(&bin_stage_dir));
    if web_parent != bin_dir {
        cleanup_stale_stage_dirs(web_parent, Some(&web_stage_root));
    }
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

    let head_ok = http::send_capped(
        "HEAD",
        &asset_url,
        &[],
        None,
        FETCH_TIMEOUT_SECS,
        true,
        ARCHIVE_MAX_BYTES,
    )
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
    extract_archive(&archive_path, ext, &extract_root).await?;

    let payload_root = locate_payload_root(&extract_root, payload_bin_name(cfg!(windows)))?;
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

pub(crate) fn parse_supervisor_pid(data: &Value) -> Result<crate::platform::ProcessId, String> {
    match data.get("supervisorPid") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Err("No supervisor PID".into()),
        Some(Value::String(s)) if s.is_empty() => Err("No supervisor PID".into()),
        Some(Value::Number(n)) if n.as_i64() == Some(0) || n.as_u64() == Some(0) => {
            Err("No supervisor PID".into())
        }
        Some(Value::Number(n)) => n
            .as_i64()
            .and_then(crate::platform::ProcessId::from_i64)
            .ok_or_else(|| "Invalid supervisor PID".to_string()),
        _ => Err("Invalid supervisor PID".into()),
    }
}

pub(crate) fn signal_supervisor_upgrade(home: &Path) -> Result<(), String> {
    let raw = fs::read_to_string(home.join("status.json")).map_err(|e| e.to_string())?;
    let data: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let pid = parse_supervisor_pid(&data)?;
    if !crate::platform::pid_is_alive(pid) {
        return Err("No such process".into());
    }
    #[cfg(unix)]
    {
        crate::platform::signal_usr1(pid).map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    {
        // Windows supervisor polls `.supervisor-cmd` every 1 s (matching TS `upgrade.service.ts`).
        if !crate::network::supervisor_state::write_cmd(home, "upgrade") {
            return Err("Supervisor is busy with another command".into());
        }
    }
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

    fn set_test_mode(path: &Path, mode: u32) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = (path, mode);
    }

    fn assert_test_mode(path: &Path, expected: u32) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                expected
            );
        }
        #[cfg(not(unix))]
        let _ = (path, expected);
    }

    fn file_id(path: &Path) -> (u64, u64) {
        crate::platform::file_identity_from_path(path).unwrap()
    }

    fn swap_unix(payload: &Path, exec_path: &Path, web_dir: &Path) -> Result<(), String> {
        swap_binary_and_web_for(payload, exec_path, web_dir, false, |_| Ok(()))
    }

    fn swap_unix_with<F>(
        payload: &Path,
        exec_path: &Path,
        web_dir: &Path,
        on_step: F,
    ) -> Result<(), String>
    where
        F: FnMut(&str) -> Result<(), String>,
    {
        swap_binary_and_web_for(payload, exec_path, web_dir, false, on_step)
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

        swap_unix(&payload, &live_bin, &live_web).unwrap();
        assert_eq!(fs::read(&live_bin).unwrap(), b"new-bin");
        assert_test_mode(&live_bin, 0o755);
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"new-web");
        assert_eq!(fs::read(dir.path().join("ppm-walk")).unwrap(), b"new-walk");
        assert_test_mode(&dir.path().join("ppm-walk"), 0o755);
        assert!(!dir.path().join("web.old").exists());
        assert!(!dir.path().join("ppm-server.old").exists());
        assert!(!dir.path().join("ppm-walk.old").exists());
    }

    #[test]
    fn swap_rolls_back_on_injected_late_failures_preserving_bytes_permissions_and_retries() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm-server");
        let live_walk = dir.path().join("ppm-walk");
        let live_web = dir.path().join("web");
        let live_assets = live_web.join("assets");

        fs::write(&live_bin, b"orig-bin-v1").unwrap();
        set_test_mode(&live_bin, 0o750);
        fs::write(&live_walk, b"orig-walk-v1").unwrap();
        set_test_mode(&live_walk, 0o751);
        fs::create_dir_all(&live_assets).unwrap();
        fs::write(live_web.join("index.html"), b"<html>orig-v1</html>").unwrap();
        set_test_mode(&live_web.join("index.html"), 0o640);
        fs::write(live_assets.join("app.js"), b"console.log(1)").unwrap();
        set_test_mode(&live_assets.join("app.js"), 0o644);
        set_test_mode(&live_web, 0o750);

        let payload = dir.path().join("payload");
        fs::create_dir_all(payload.join("web/assets")).unwrap();
        fs::write(payload.join("ppm"), b"new-bin-v2").unwrap();
        set_test_mode(&payload.join("ppm"), 0o644);
        fs::write(payload.join("ppm-walk"), b"new-walk-v2").unwrap();
        set_test_mode(&payload.join("ppm-walk"), 0o600);
        fs::write(payload.join("web/index.html"), b"<html>new-v2</html>").unwrap();
        fs::write(payload.join("web/assets/app.js"), b"console.log(2)").unwrap();

        let assert_no_leftovers = || {
            for entry in fs::read_dir(dir.path()).unwrap().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                assert!(
                    !name.ends_with(OLD_SUFFIX) && !name.starts_with(".ppm-upgrade-stage-"),
                    "unexpected leftover entry: {name}"
                );
            }
        };

        for fail_step in ["stage", "web", "walk", "binary", "commit"] {
            let err = swap_unix_with(&payload, &live_bin, &live_web, |step| {
                if step == fail_step {
                    Err(format!("injected {fail_step} failure"))
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
            assert!(
                err.contains(&format!("injected {fail_step} failure")),
                "unexpected error for {fail_step}: {err}"
            );

            assert_eq!(fs::read(&live_bin).unwrap(), b"orig-bin-v1");
            assert_test_mode(&live_bin, 0o750);
            assert_eq!(fs::read(&live_walk).unwrap(), b"orig-walk-v1");
            assert_test_mode(&live_walk, 0o751);
            assert_test_mode(&live_web, 0o750);
            assert_eq!(
                fs::read(live_web.join("index.html")).unwrap(),
                b"<html>orig-v1</html>"
            );
            assert_test_mode(&live_web.join("index.html"), 0o640);
            assert_eq!(
                fs::read(live_assets.join("app.js")).unwrap(),
                b"console.log(1)"
            );
            assert_test_mode(&live_assets.join("app.js"), 0o644);
            assert_no_leftovers();
        }

        // Retry with the exact same payload succeeds cleanly after rollbacks.
        swap_unix(&payload, &live_bin, &live_web).unwrap();
        assert_eq!(fs::read(&live_bin).unwrap(), b"new-bin-v2");
        assert_test_mode(&live_bin, 0o755);
        assert_eq!(fs::read(&live_walk).unwrap(), b"new-walk-v2");
        assert_test_mode(&live_walk, 0o755);
        assert_eq!(
            fs::read(live_web.join("index.html")).unwrap(),
            b"<html>new-v2</html>"
        );
        assert_eq!(
            fs::read(live_assets.join("app.js")).unwrap(),
            b"console.log(2)"
        );
        assert_no_leftovers();
    }

    #[test]
    fn swap_rolls_back_cleanly_when_live_walk_was_initially_absent() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm-server");
        let live_walk = dir.path().join("ppm-walk");
        let live_web = dir.path().join("web");
        fs::write(&live_bin, b"orig-bin").unwrap();
        set_test_mode(&live_bin, 0o750);
        fs::create_dir_all(&live_web).unwrap();
        fs::write(live_web.join("index.html"), b"orig-web").unwrap();
        set_test_mode(&live_web.join("index.html"), 0o640);

        let payload = dir.path().join("payload");
        fs::create_dir_all(payload.join("web")).unwrap();
        fs::write(payload.join("ppm"), b"new-bin").unwrap();
        fs::write(payload.join("ppm-walk"), b"new-walk").unwrap();
        fs::write(payload.join("web/index.html"), b"new-web").unwrap();

        let err = swap_unix_with(&payload, &live_bin, &live_web, |step| {
            if step == "binary" {
                Err("injected binary failure".into())
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(err.contains("injected binary failure"));
        assert!(!live_walk.exists());
        assert_eq!(fs::read(&live_bin).unwrap(), b"orig-bin");
        assert_test_mode(&live_bin, 0o750);
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"orig-web");
        assert_test_mode(&live_web.join("index.html"), 0o640);

        swap_unix(&payload, &live_bin, &live_web).unwrap();
        assert_eq!(fs::read(&live_bin).unwrap(), b"new-bin");
        assert_eq!(fs::read(&live_walk).unwrap(), b"new-walk");
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"new-web");
    }

    #[test]
    fn swap_preserves_live_executable_across_interruption_at_binary_boundary_and_retries() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm-server");
        let live_walk = dir.path().join("ppm-walk");
        let live_web = dir.path().join("web");
        let old_bin = PathBuf::from(format!("{}{OLD_SUFFIX}", live_bin.display()));

        fs::write(&live_bin, b"#!/bin/sh\necho orig-bin-v1\n").unwrap();
        set_test_mode(&live_bin, 0o750);
        let orig_bin_id = file_id(&live_bin);

        fs::write(&live_walk, b"orig-walk-v1").unwrap();
        set_test_mode(&live_walk, 0o751);

        fs::create_dir_all(&live_web).unwrap();
        fs::write(live_web.join("index.html"), b"<html>orig-v1</html>").unwrap();
        set_test_mode(&live_web.join("index.html"), 0o640);

        let payload = dir.path().join("payload");
        fs::create_dir_all(payload.join("web")).unwrap();
        fs::write(payload.join("ppm"), b"#!/bin/sh\necho new-bin-v2\n").unwrap();
        fs::write(payload.join("ppm-walk"), b"new-walk-v2").unwrap();
        fs::write(payload.join("web/index.html"), b"<html>new-v2</html>").unwrap();

        // 1. Abrupt interruption (simulated process death — rollback never runs) right before
        //    the single atomic rename-over of the main executable.
        let crashed_before = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = swap_unix_with(&payload, &live_bin, &live_web, |step| {
                if step == "binary" {
                    // Existing executable must remain live at its startup path and share identity with backup hardlink.
                    assert!(live_bin.exists());
                    assert_eq!(fs::read(&live_bin).unwrap(), b"#!/bin/sh\necho orig-bin-v1\n");
                    assert_eq!(file_id(&live_bin), orig_bin_id);
                    assert_test_mode(&live_bin, 0o750);
                    assert!(old_bin.exists());
                    assert_eq!(file_id(&old_bin), orig_bin_id);
                    panic!("simulated process death at binary boundary");
                }
                Ok(())
            });
        }));
        assert!(crashed_before.is_err());

        // Even with zero in-process rollback, the live executable is intact at the supervisor path.
        assert_eq!(fs::read(&live_bin).unwrap(), b"#!/bin/sh\necho orig-bin-v1\n");
        assert_eq!(file_id(&live_bin), orig_bin_id);
        assert_test_mode(&live_bin, 0o750);

        // A stale leftover stage dir from a hard crash (SIGKILL) is also cleaned on retry.
        let stale_stage = dir.path().join(".ppm-upgrade-stage-deadbeef");
        fs::create_dir_all(&stale_stage).unwrap();
        fs::write(stale_stage.join("leftover"), b"stale").unwrap();

        // Retry after interruption completes cleanly and cleans all backups + stale stage dirs.
        swap_unix(&payload, &live_bin, &live_web).unwrap();
        assert_eq!(fs::read(&live_bin).unwrap(), b"#!/bin/sh\necho new-bin-v2\n");
        assert_test_mode(&live_bin, 0o755);
        assert_eq!(fs::read(&live_walk).unwrap(), b"new-walk-v2");
        assert_test_mode(&live_walk, 0o755);
        assert_eq!(
            fs::read(live_web.join("index.html")).unwrap(),
            b"<html>new-v2</html>"
        );
        for entry in fs::read_dir(dir.path()).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.ends_with(OLD_SUFFIX) && !name.starts_with(".ppm-upgrade-stage-"),
                "unexpected leftover after retry: {name}"
            );
        }

        // 2. Abrupt interruption right AFTER atomic rename-over (before backup cleanup): live path
        //    already holds the complete new executable, never absent.
        let payload_v3 = dir.path().join("payload-v3");
        fs::create_dir_all(payload_v3.join("web")).unwrap();
        fs::write(payload_v3.join("ppm"), b"#!/bin/sh\necho new-bin-v3\n").unwrap();
        fs::write(payload_v3.join("ppm-walk"), b"new-walk-v3").unwrap();
        fs::write(payload_v3.join("web/index.html"), b"<html>new-v3</html>").unwrap();

        let v2_id = file_id(&live_bin);
        let crashed_after = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = swap_unix_with(&payload_v3, &live_bin, &live_web, |step| {
                if step == "commit" {
                    assert_eq!(fs::read(&live_bin).unwrap(), b"#!/bin/sh\necho new-bin-v3\n");
                    assert_test_mode(&live_bin, 0o755);
                    assert_eq!(file_id(&old_bin), v2_id);
                    panic!("simulated process death after atomic rename");
                }
                Ok(())
            });
        }));
        assert!(crashed_after.is_err());
        assert_eq!(fs::read(&live_bin).unwrap(), b"#!/bin/sh\necho new-bin-v3\n");
        assert_test_mode(&live_bin, 0o755);
        swap_unix(&payload_v3, &live_bin, &live_web).unwrap();
        assert!(!old_bin.exists());
    }

    #[test]
    fn swap_rejects_invalid_payload_before_touching_live_files() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm-server");
        let live_web = dir.path().join("web");
        fs::write(&live_bin, b"orig-bin").unwrap();
        set_test_mode(&live_bin, 0o750);
        let orig_bin_id = file_id(&live_bin);
        fs::create_dir_all(&live_web).unwrap();
        fs::write(live_web.join("index.html"), b"orig-web").unwrap();
        let orig_web_id = file_id(&live_web);

        // 1. ppm-walk is a directory instead of regular file.
        let bad_walk_dir = dir.path().join("p-walk-dir");
        fs::create_dir_all(bad_walk_dir.join("web")).unwrap();
        fs::write(bad_walk_dir.join("web/index.html"), b"<html>ok</html>").unwrap();
        fs::create_dir_all(bad_walk_dir.join("ppm-walk")).unwrap();
        fs::write(bad_walk_dir.join("ppm"), b"new-bin").unwrap();
        assert!(swap_unix(&bad_walk_dir, &live_bin, &live_web)
            .unwrap_err()
            .contains("ppm-walk must be a regular file"));

        // 2. ppm-walk is a symlink.
        #[cfg(unix)]
        {
            let bad_walk_link = dir.path().join("p-walk-link");
            fs::create_dir_all(bad_walk_link.join("web")).unwrap();
            fs::write(bad_walk_link.join("web/index.html"), b"<html>ok</html>").unwrap();
            fs::write(bad_walk_link.join("ppm"), b"new-bin").unwrap();
            std::os::unix::fs::symlink(&live_bin, bad_walk_link.join("ppm-walk")).unwrap();
            assert!(swap_unix(&bad_walk_link, &live_bin, &live_web)
                .unwrap_err()
                .contains("ppm-walk must be a regular file"));
        }

        // 3. web contains a symlink.
        #[cfg(unix)]
        {
            let bad_web_link = dir.path().join("p-web-link");
            fs::create_dir_all(bad_web_link.join("web")).unwrap();
            fs::write(bad_web_link.join("web/index.html"), b"<html>ok</html>").unwrap();
            fs::write(bad_web_link.join("ppm"), b"new-bin").unwrap();
            std::os::unix::fs::symlink(&live_bin, bad_web_link.join("web/leak")).unwrap();
            assert!(swap_unix(&bad_web_link, &live_bin, &live_web)
                .unwrap_err()
                .contains("must not contain symlinks"));
        }

        // 4. empty binary.
        let bad_empty = dir.path().join("p-empty-bin");
        fs::create_dir_all(bad_empty.join("web")).unwrap();
        fs::write(bad_empty.join("web/index.html"), b"<html>ok</html>").unwrap();
        fs::write(bad_empty.join("ppm"), b"").unwrap();
        assert!(swap_unix(&bad_empty, &live_bin, &live_web)
            .unwrap_err()
            .contains("is empty"));

        // 5. empty web directory (missing web/index.html).
        let bad_empty_web = dir.path().join("p-empty-web");
        fs::create_dir_all(bad_empty_web.join("web")).unwrap();
        fs::write(bad_empty_web.join("ppm"), b"new-bin").unwrap();
        assert!(swap_unix(&bad_empty_web, &live_bin, &live_web)
            .unwrap_err()
            .contains("web/index.html missing"));

        // 6. web/index.html is a directory instead of a regular file.
        let bad_index_dir = dir.path().join("p-index-dir");
        fs::create_dir_all(bad_index_dir.join("web/index.html")).unwrap();
        fs::write(bad_index_dir.join("ppm"), b"new-bin").unwrap();
        assert!(swap_unix(&bad_index_dir, &live_bin, &live_web)
            .unwrap_err()
            .contains("web/index.html must be a regular file"));

        // 7. web/index.html is empty (0 bytes).
        let bad_index_empty = dir.path().join("p-index-empty");
        fs::create_dir_all(bad_index_empty.join("web")).unwrap();
        fs::write(bad_index_empty.join("web/index.html"), b"").unwrap();
        fs::write(bad_index_empty.join("ppm"), b"new-bin").unwrap();
        assert!(swap_unix(&bad_index_empty, &live_bin, &live_web)
            .unwrap_err()
            .contains("web/index.html is empty"));

        // 8. web/index.html is a symlink.
        #[cfg(unix)]
        {
            let bad_index_link = dir.path().join("p-index-link");
            fs::create_dir_all(bad_index_link.join("web")).unwrap();
            fs::write(bad_index_link.join("ppm"), b"new-bin").unwrap();
            std::os::unix::fs::symlink(&live_bin, bad_index_link.join("web/index.html")).unwrap();
            assert!(swap_unix(&bad_index_link, &live_bin, &live_web)
                .unwrap_err()
                .contains("must not contain symlinks"));
        }

        assert_eq!(fs::read(&live_bin).unwrap(), b"orig-bin");
        assert_eq!(file_id(&live_bin), orig_bin_id);
        assert_test_mode(&live_bin, 0o750);
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"orig-web");
        assert_eq!(file_id(&live_web), orig_web_id);
    }

    #[test]
    fn windows_swap_renames_running_exes_to_old_first_rolls_back_and_cleans_on_boot() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm.exe");
        let live_walk = dir.path().join("ppm-walk.exe");
        let live_web = dir.path().join("web");
        let old_bin = dir.path().join("ppm.exe.old");
        let old_walk = dir.path().join("ppm-walk.exe.old");
        let old_web = dir.path().join("web.old");

        fs::write(&live_bin, b"orig-win-bin").unwrap();
        fs::write(&live_walk, b"orig-win-walk").unwrap();
        fs::create_dir_all(&live_web).unwrap();
        fs::write(live_web.join("index.html"), b"<html>orig-win-web</html>").unwrap();

        let payload = dir.path().join("payload-win");
        fs::create_dir_all(payload.join("web")).unwrap();
        fs::write(payload.join("ppm.exe"), b"new-win-bin").unwrap();
        fs::write(payload.join("ppm-walk.exe"), b"new-win-walk").unwrap();
        fs::write(payload.join("web/index.html"), b"<html>new-win-web</html>").unwrap();

        // Rollback at every step — including verifying that `live_bin` / `live_walk` were moved aside
        // to `.old` BEFORE move-in, and restored back cleanly when move-in fails.
        for fail_step in ["stage", "web", "walk", "binary", "commit"] {
            let mut saw_aside = false;
            let err = swap_binary_and_web_for(&payload, &live_bin, &live_web, true, |step| {
                if step == "walk" {
                    assert!(!live_walk.exists(), "Windows must rename live ppm-walk.exe aside first");
                    assert_eq!(fs::read(&old_walk).unwrap(), b"orig-win-walk");
                    saw_aside = true;
                }
                if step == "binary" {
                    assert!(!live_bin.exists(), "Windows must rename live ppm.exe aside first");
                    assert_eq!(fs::read(&old_bin).unwrap(), b"orig-win-bin");
                    saw_aside = true;
                }
                if step == fail_step {
                    Err(format!("injected win {fail_step} failure"))
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
            assert!(err.contains(&format!("injected win {fail_step} failure")));
            if matches!(fail_step, "walk" | "binary" | "commit") {
                assert!(saw_aside);
            }
            assert_eq!(fs::read(&live_bin).unwrap(), b"orig-win-bin");
            assert_eq!(fs::read(&live_walk).unwrap(), b"orig-win-walk");
            assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"<html>orig-win-web</html>");
            assert!(!old_bin.exists());
            assert!(!old_walk.exists());
            assert!(!old_web.exists());
        }

        // Successful Windows swap moves new `.exe`s in, removes `web.old`, and leaves `*.exe.old`
        // in place (because Windows locks running `.exe` files until process exit).
        swap_binary_and_web_for(&payload, &live_bin, &live_web, true, |_| Ok(())).unwrap();
        assert_eq!(fs::read(&live_bin).unwrap(), b"new-win-bin");
        assert_eq!(fs::read(&live_walk).unwrap(), b"new-win-walk");
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"<html>new-win-web</html>");
        assert_eq!(fs::read(&old_bin).unwrap(), b"orig-win-bin");
        assert_eq!(fs::read(&old_walk).unwrap(), b"orig-win-walk");
        assert!(!old_web.exists());

        // Startup cleanup is a no-op off Windows, and removes all `.old` artifacts + stale stage dirs on Windows.
        fs::create_dir_all(&old_web).unwrap();
        fs::write(old_web.join("stale.html"), b"stale").unwrap();
        let stale_stage = dir.path().join(".ppm-upgrade-stage-abcdef12");
        fs::create_dir_all(&stale_stage).unwrap();

        cleanup_stale_binary_upgrade_artifacts(&live_bin, false);
        assert!(old_bin.exists());
        assert!(old_walk.exists());
        assert!(old_web.exists());
        assert!(stale_stage.exists());

        cleanup_stale_binary_upgrade_artifacts(&live_bin, true);
        assert!(!old_bin.exists());
        assert!(!old_walk.exists());
        assert!(!old_web.exists());
        assert!(!stale_stage.exists());
        // Live files remain intact.
        assert_eq!(fs::read(&live_bin).unwrap(), b"new-win-bin");
        assert_eq!(fs::read(&live_walk).unwrap(), b"new-win-walk");
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"<html>new-win-web</html>");
    }

    #[test]
    fn windows_startup_recovers_missing_web_and_helper_after_interrupted_swap() {
        // 1. Simulated hard process death (panic unwind skips swap's in-process rollback) right
        //    after `web -> web.old` and before `staged_web -> web`.
        {
            let dir = tempfile::tempdir().unwrap();
            let live_bin = dir.path().join("ppm.exe");
            let live_walk = dir.path().join("ppm-walk.exe");
            let live_web = dir.path().join("web");
            let old_web = dir.path().join("web.old");

            fs::write(&live_bin, b"orig-win-bin").unwrap();
            fs::write(&live_walk, b"orig-win-walk").unwrap();
            fs::create_dir_all(&live_web).unwrap();
            fs::write(live_web.join("index.html"), b"<html>orig-win-web</html>").unwrap();

            let payload = dir.path().join("payload-win");
            fs::create_dir_all(payload.join("web")).unwrap();
            fs::write(payload.join("ppm.exe"), b"new-win-bin").unwrap();
            fs::write(payload.join("ppm-walk.exe"), b"new-win-walk").unwrap();
            fs::write(payload.join("web/index.html"), b"<html>new-win-web</html>").unwrap();

            let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = swap_binary_and_web_for(&payload, &live_bin, &live_web, true, |step| {
                    if step == "web" {
                        panic!("simulated process death after web -> web.old");
                    }
                    Ok(())
                });
            }));
            assert!(crashed.is_err());
            assert!(!live_web.exists(), "live web/ must be absent right after mid-web death");
            assert_eq!(
                fs::read(old_web.join("index.html")).unwrap(),
                b"<html>orig-win-web</html>"
            );

            // Model hard TerminateProcess leaving the staging dir behind too.
            let stale_stage = dir.path().join(".ppm-upgrade-stage-deadbeef");
            fs::create_dir_all(stale_stage.join("web")).unwrap();
            fs::write(stale_stage.join("web/index.html"), b"<html>staged</html>").unwrap();

            // Restarting the untouched previous `ppm.exe` recovers `web/` from `web.old` before pruning stage dirs.
            cleanup_stale_binary_upgrade_artifacts(&live_bin, true);
            assert_eq!(
                fs::read(live_web.join("index.html")).unwrap(),
                b"<html>orig-win-web</html>"
            );
            assert!(!old_web.exists());
            assert!(!stale_stage.exists());
            assert_eq!(fs::read(&live_bin).unwrap(), b"orig-win-bin");
            assert_eq!(fs::read(&live_walk).unwrap(), b"orig-win-walk");
        }

        // 2. Simulated hard process death right after `ppm-walk.exe -> ppm-walk.exe.old` and
        //    before `staged_walk -> ppm-walk.exe` (live web/ already holds new web, helper absent).
        {
            let dir = tempfile::tempdir().unwrap();
            let live_bin = dir.path().join("ppm.exe");
            let live_walk = dir.path().join("ppm-walk.exe");
            let live_web = dir.path().join("web");
            let old_walk = dir.path().join("ppm-walk.exe.old");
            let old_web = dir.path().join("web.old");

            fs::write(&live_bin, b"orig-win-bin").unwrap();
            fs::write(&live_walk, b"orig-win-walk").unwrap();
            fs::create_dir_all(&live_web).unwrap();
            fs::write(live_web.join("index.html"), b"<html>orig-win-web</html>").unwrap();

            let payload = dir.path().join("payload-win");
            fs::create_dir_all(payload.join("web")).unwrap();
            fs::write(payload.join("ppm.exe"), b"new-win-bin").unwrap();
            fs::write(payload.join("ppm-walk.exe"), b"new-win-walk").unwrap();
            fs::write(payload.join("web/index.html"), b"<html>new-win-web</html>").unwrap();

            let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = swap_binary_and_web_for(&payload, &live_bin, &live_web, true, |step| {
                    if step == "walk" {
                        panic!("simulated process death after ppm-walk.exe -> ppm-walk.exe.old");
                    }
                    Ok(())
                });
            }));
            assert!(crashed.is_err());
            assert!(!live_walk.exists(), "live ppm-walk.exe must be absent right after mid-walk death");
            assert_eq!(fs::read(&old_walk).unwrap(), b"orig-win-walk");
            assert!(live_web.exists());
            assert!(old_web.exists());

            let stale_stage = dir.path().join(".ppm-upgrade-stage-cafebabe");
            fs::create_dir_all(&stale_stage).unwrap();
            fs::write(stale_stage.join("ppm-walk.exe"), b"new-win-walk").unwrap();

            // Restart recovers `ppm-walk.exe` from `.old`, cleans now-redundant `web.old` (since
            // live `web/` is present), and prunes the stale stage dir.
            cleanup_stale_binary_upgrade_artifacts(&live_bin, true);
            assert_eq!(fs::read(&live_walk).unwrap(), b"orig-win-walk");
            assert!(!old_walk.exists());
            assert_eq!(
                fs::read(live_web.join("index.html")).unwrap(),
                b"<html>new-win-web</html>"
            );
            assert!(!old_web.exists());
            assert!(!stale_stage.exists());
            assert_eq!(fs::read(&live_bin).unwrap(), b"orig-win-bin");
        }

        // 3. Deterministic inspect-error cases (PermissionDenied on backup, PermissionDenied on
        //    live path, and failed rename restore): staging dir and backup must survive untouched.
        {
            let dir = tempfile::tempdir().unwrap();
            let live_bin = dir.path().join("ppm.exe");
            let live_web = dir.path().join("web");
            let old_web = dir.path().join("web.old");
            let stale_stage = dir.path().join(".ppm-upgrade-stage-keepme01");

            fs::write(&live_bin, b"orig-win-bin").unwrap();
            fs::create_dir_all(&old_web).unwrap();
            fs::write(old_web.join("index.html"), b"<html>backup-web</html>").unwrap();
            fs::create_dir_all(stale_stage.join("web")).unwrap();
            fs::write(stale_stage.join("web/index.html"), b"<html>staged-web</html>").unwrap();

            // 3a. Non-NotFound error inspecting backup (`web.old` -> PermissionDenied) must NOT
            //     count as recovered and must preserve `.ppm-upgrade-stage-*`.
            cleanup_stale_binary_upgrade_artifacts_with(
                &live_bin,
                true,
                |p| {
                    if p == old_web {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "simulated sharing/ACL error on web.old",
                        ))
                    } else {
                        fs::symlink_metadata(p).map(|_| ())
                    }
                },
                |from, to| fs::rename(from, to),
                remove_path_any,
            );
            assert!(stale_stage.exists(), "stage dir must survive backup inspect error");
            assert!(old_web.exists(), "backup must survive inspect error");

            // 3b. Non-NotFound error inspecting live path (`web` -> PermissionDenied) preserves both.
            cleanup_stale_binary_upgrade_artifacts_with(
                &live_bin,
                true,
                |p| {
                    if p == live_web {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "simulated sharing/ACL error on live web",
                        ))
                    } else {
                        fs::symlink_metadata(p).map(|_| ())
                    }
                },
                |from, to| fs::rename(from, to),
                remove_path_any,
            );
            assert!(stale_stage.exists(), "stage dir must survive live inspect error");
            assert!(old_web.exists(), "backup must survive live inspect error");

            // 3c. Failed restore rename (`web.old` -> `web`) preserves both backup and stage dir.
            cleanup_stale_binary_upgrade_artifacts_with(
                &live_bin,
                true,
                |p| fs::symlink_metadata(p).map(|_| ()),
                |_from, _to| {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "simulated sharing error during restore",
                    ))
                },
                remove_path_any,
            );
            assert!(stale_stage.exists(), "stage dir must survive failed restore");
            assert!(old_web.exists(), "backup must survive failed restore");
        }
    }

    #[test]
    fn windows_zip_extract_locates_nested_payload_and_rejects_unsafe_entries() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("ppm-windows-x64.zip");
        {
            let f = fs::File::create(&zip_path).unwrap();
            let mut w = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file("ppm-windows-x64/ppm.exe", opts).unwrap();
            w.write_all(b"MZ-new-ppm").unwrap();
            w.start_file("ppm-windows-x64/ppm-walk.exe", opts).unwrap();
            w.write_all(b"MZ-new-walk").unwrap();
            w.start_file("ppm-windows-x64/web/index.html", opts).unwrap();
            w.write_all(b"<html>win-zip</html>").unwrap();
            w.finish().unwrap();
        }

        let extract_root = dir.path().join("x");
        fs::create_dir_all(&extract_root).unwrap();
        extract_zip_archive(&zip_path, &extract_root).unwrap();
        let payload_root = locate_payload_root(&extract_root, payload_bin_name(true)).unwrap();
        assert_eq!(payload_root, extract_root.join("ppm-windows-x64"));
        assert_eq!(fs::read(payload_root.join("ppm.exe")).unwrap(), b"MZ-new-ppm");
        assert_eq!(fs::read(payload_root.join("ppm-walk.exe")).unwrap(), b"MZ-new-walk");
        assert_eq!(fs::read(payload_root.join("web/index.html")).unwrap(), b"<html>win-zip</html>");

        // Reject zip-slip traversal.
        let bad_zip = dir.path().join("slip.zip");
        {
            let f = fs::File::create(&bad_zip).unwrap();
            let mut w = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            w.start_file("../escape.exe", opts).unwrap();
            w.write_all(b"bad").unwrap();
            w.finish().unwrap();
        }
        let bad_dest = dir.path().join("bad-x");
        fs::create_dir_all(&bad_dest).unwrap();
        assert!(extract_zip_archive(&bad_zip, &bad_dest)
            .unwrap_err()
            .contains("unsafe path"));

        // Reject symlink entry.
        let sym_zip = dir.path().join("sym.zip");
        {
            let f = fs::File::create(&sym_zip).unwrap();
            let mut w = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            w.add_symlink("ppm-windows-x64/link", "/etc/passwd", opts).unwrap();
            w.finish().unwrap();
        }
        assert!(extract_zip_archive(&sym_zip, &bad_dest)
            .unwrap_err()
            .contains("symlinks"));
    }

    #[test]
    fn parse_supervisor_pid_rejects_out_of_range_and_non_integer_without_signaling() {
        for missing in [
            json!({}),
            json!({"supervisorPid": null}),
            json!({"supervisorPid": false}),
            json!({"supervisorPid": ""}),
            json!({"supervisorPid": 0}),
        ] {
            assert_eq!(
                parse_supervisor_pid(&missing).unwrap_err(),
                "No supervisor PID",
                "for {missing}"
            );
        }

        let invalid_cases = [
            json!({"supervisorPid": -1}),
            json!({"supervisorPid": -42}),
            json!({"supervisorPid": i32::MIN}),
            json!({"supervisorPid": i64::MIN}),
            json!({"supervisorPid": i64::from(i32::MAX) + 1}),
            json!({"supervisorPid": 4_294_967_295_u64}),
            json!({"supervisorPid": 4_294_967_296_u64}),
            json!({"supervisorPid": i64::MAX}),
            json!({"supervisorPid": u64::MAX}),
            json!({"supervisorPid": 123.5}),
            json!({"supervisorPid": "123"}),
            json!({"supervisorPid": true}),
            json!({"supervisorPid": []}),
            json!({"supervisorPid": {}}),
        ];
        for case in &invalid_cases {
            assert_eq!(
                parse_supervisor_pid(case).unwrap_err(),
                "Invalid supervisor PID",
                "for {case}"
            );
        }

        // Valid positive i32 values parse cleanly without signaling.
        assert_eq!(
            parse_supervisor_pid(&json!({"supervisorPid": 1}))
                .unwrap()
                .as_raw_nonzero()
                .get(),
            1
        );
        assert_eq!(
            parse_supervisor_pid(&json!({"supervisorPid": 4242}))
                .unwrap()
                .as_raw_nonzero()
                .get(),
            4242
        );
        assert_eq!(
            parse_supervisor_pid(&json!({"supervisorPid": i32::MAX}))
                .unwrap()
                .as_raw_nonzero()
                .get(),
            i32::MAX
        );

        // signal_supervisor_upgrade fails at parse time for out-of-range PIDs before any kill syscall.
        let dir = tempfile::tempdir().unwrap();
        for raw in [
            r#"{"supervisorPid": -1}"#,
            r#"{"supervisorPid": 2147483648}"#,
            r#"{"supervisorPid": 4294967295}"#,
            r#"{"supervisorPid": 4294967296}"#,
            r#"{"supervisorPid": 18446744073709551615}"#,
            r#"{"supervisorPid": 123.5}"#,
        ] {
            fs::write(dir.path().join("status.json"), raw).unwrap();
            assert_eq!(
                signal_supervisor_upgrade(dir.path()).unwrap_err(),
                "Invalid supervisor PID",
                "for {raw}"
            );
        }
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
