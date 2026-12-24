//! Whisper install, uninstall, and status (`whisper-install.service.ts`).
use super::catalog::{
    current_arch, current_platform, find_bundled_binary, find_whisper_binary, installed_model,
    model_by_id, vad_model_path, vad_model_url, whisper_asset_for, whisper_bin_dir,
    whisper_build_asset, whisper_dir, whisper_model_dir, whisper_tmp_dir, WhisperAsset,
    DEFAULT_MODEL_ID, MACOS_INSTALL_HINT, VAD_BYTES, VAD_SHA256, WHISPER_MODELS, WHISPER_VERSION,
};
use super::gpu::{forget_probe, installed_build, probe_whisper_backend_blocking};
use super::SpeechState;
use crate::assistant::telegram::voice_live::WHISPER_LOCK;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;

/// Idle stall limit matching TS `whisper-download.ts` (`STALL_TIMEOUT_MS = 60_000`).
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_STDERR_BYTES: usize = 8 * 1024;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallJobState {
    pub model_id: String,
    pub build: String,
    pub phase: String,
    pub received_bytes: u64,
    pub total_bytes: u64,
    pub done: bool,
    pub error: Option<String>,
}

pub fn is_busy(state: &SpeechState) -> bool {
    let slot = state.install.lock().unwrap();
    slot.uninstalling || slot.job.as_ref().is_some_and(|j| !j.done)
}

pub fn get_whisper_status(state: &SpeechState, home: &Path) -> Value {
    let platform = current_platform();
    let arch = current_arch();
    let binary = find_whisper_binary(home, platform);
    let model = installed_model(home);
    let asset = whisper_asset_for(platform, arch);
    let has_asset = asset.is_some();
    let install = state.install.lock().unwrap().job.clone();
    let models: Vec<_> = WHISPER_MODELS.iter().map(|m| m.to_public()).collect();

    json!({
        "installable": has_asset || binary.is_some(),
        "installHint": if !has_asset && platform == "darwin" { Some(MACOS_INSTALL_HINT) } else { None },
        "binary": binary,
        "version": WHISPER_VERSION,
        "model": model.map(|m| m.to_public()),
        "ready": binary.is_some() && model.is_some() && vad_model_path(home).exists(),
        "models": models,
        "install": install,
        "cpuBuildBytes": asset.map(|a| a.bytes),
    })
}

pub fn resolve_install_build(requested: Option<&str>, current: Option<&str>) -> String {
    if current == Some("system") {
        return "system".into();
    }
    requested.or(current).unwrap_or("cpu").into()
}

pub fn start_whisper_install(
    state: &SpeechState,
    home: &Path,
    model_id: Option<&str>,
    requested_build: Option<&str>,
) -> Result<InstallJobState, String> {
    let platform = current_platform();
    let arch = current_arch();
    let model_id = model_id.unwrap_or(DEFAULT_MODEL_ID);

    // Single atomic critical section: check busy/uninstalling, validate, claim slot, publish job.
    let (job, build, generation) = {
        let mut slot = state.install.lock().unwrap();
        if slot.uninstalling || slot.job.as_ref().is_some_and(|j| !j.done) {
            return Err("An install is already running".into());
        }
        let model = model_by_id(model_id).ok_or_else(|| format!("unknown model: {model_id}"))?;
        let existing = find_whisper_binary(home, platform);
        let build = resolve_install_build(requested_build, installed_build(existing.as_ref()));
        if build != "system" && whisper_build_asset(&build, platform, arch).is_none() {
            return Err(format!(
                "whisper.cpp publishes no {build} build for {platform}/{arch}"
            ));
        }

        let needs_binary = build != "system"
            && existing.as_ref().and_then(|b| installed_build(Some(b))) != Some(build.as_str());
        let model_path = whisper_model_dir(home).join(model.file);
        let initial_phase = if needs_binary {
            "binary"
        } else if !already_on_disk(&model_path, model.bytes) {
            "model"
        } else if !already_on_disk(&vad_model_path(home), VAD_BYTES) {
            "vad"
        } else {
            "verify"
        };
        let initial_total = match initial_phase {
            "model" => model.bytes,
            "vad" => VAD_BYTES,
            _ => 0,
        };

        let job = InstallJobState {
            model_id: model_id.to_string(),
            build: build.clone(),
            phase: initial_phase.into(),
            received_bytes: 0,
            total_bytes: initial_total,
            done: false,
            error: None,
        };
        slot.generation = slot.generation.wrapping_add(1);
        let gen = slot.generation;
        slot.job = Some(job.clone());
        (job, build, gen)
    };

    let state_bg = state.clone();
    let home_bg = home.to_path_buf();
    let model_bg = model_id.to_string();
    tokio::spawn(async move {
        let res = run_install(&state_bg, generation, &home_bg, &model_bg, &build, platform, arch).await;
        let mut slot = state_bg.install.lock().unwrap();
        if slot.generation == generation {
            if let Some(ref mut j) = slot.job {
                if let Err(e) = res {
                    j.error = Some(e);
                }
                j.done = true;
            }
        }
    });

    Ok(job)
}

struct UninstallGuard<'a> {
    state: &'a SpeechState,
    active: bool,
}

impl Drop for UninstallGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            if let Ok(mut slot) = self.state.install.lock() {
                slot.uninstalling = false;
            }
        }
    }
}

/// Remove everything PPM downloaded. When `expected_model` is `Some(id)`, verifies under the
/// install/transcription mutation guard that `id` is still the sole installed catalog model before
/// removing `whisper/`, so an approval card naming an earlier model cannot delete a replacement.
pub fn uninstall_whisper_expected(
    state: &SpeechState,
    home: &Path,
    expected_model: Option<&str>,
) -> Result<(), String> {
    let _held = {
        let mut slot = state.install.lock().unwrap();
        if slot.uninstalling || slot.job.as_ref().is_some_and(|j| !j.done) {
            return Err("An install is running".into());
        }
        let Ok(held) = WHISPER_LOCK.try_lock() else {
            return Err("Whisper is running; try again in a moment".into());
        };
        slot.uninstalling = true;
        held
    };
    let mut guard = UninstallGuard {
        state,
        active: true,
    };

    if let Some(expected) = expected_model {
        let model_dir = whisper_model_dir(home);
        let present: Vec<&str> = WHISPER_MODELS
            .iter()
            .filter(|m| model_dir.join(m.file).exists())
            .map(|m| m.id)
            .collect();
        if present.as_slice() != [expected] {
            let found = if present.is_empty() {
                "none".to_owned()
            } else {
                present.join(", ")
            };
            return Err(format!(
                "The installed Whisper model changed while approval was pending (expected {expected}, found {found}); nothing was removed."
            ));
        }
    }

    let dir = whisper_dir(home);
    if let Err(e) = std::fs::remove_dir_all(&dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(format!("Failed to remove {}: {e}", dir.display()));
        }
    }

    {
        let mut slot = state.install.lock().unwrap();
        slot.job = None;
        slot.generation = slot.generation.wrapping_add(1);
        slot.uninstalling = false;
        guard.active = false;
    }
    Ok(())
}

fn update_job(state: &SpeechState, generation: u64, f: impl FnOnce(&mut InstallJobState)) {
    let mut slot = state.install.lock().unwrap();
    if slot.generation == generation {
        if let Some(ref mut j) = slot.job {
            f(j);
        }
    }
}

fn already_on_disk(path: &Path, expected_bytes: u64) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.len() == expected_bytes)
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    for i in 0..buf.len() {
        if i + 4 <= buf.len() && &buf[i..i + 4] == b"\r\n\r\n" {
            return Some((i, i + 4));
        }
        if i + 2 <= buf.len() && &buf[i..i + 2] == b"\n\n" {
            return Some((i, i + 2));
        }
    }
    None
}

struct ParsedHeaders {
    status: u16,
    content_length: u64,
    has_location: bool,
}

fn parse_header_block(raw: &[u8]) -> Option<ParsedHeaders> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut lines = text.lines();
    let status_line = lines.next()?.trim();
    let mut parts = status_line.split_whitespace();
    let proto = parts.next()?;
    if !proto.starts_with("HTTP/") {
        return None;
    }
    let status: u16 = parts.next()?.parse().ok()?;
    let mut content_length = 0u64;
    let mut has_location = false;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let key = name.trim();
            if key.eq_ignore_ascii_case("content-length") {
                if let Ok(n) = val.trim().parse::<u64>() {
                    content_length = n;
                }
            } else if key.eq_ignore_ascii_case("location") && !val.trim().is_empty() {
                has_location = true;
            }
        }
    }
    Some(ParsedHeaders {
        status,
        content_length,
        has_location,
    })
}

async fn drain_bounded(mut pipe: tokio::process::ChildStderr) -> String {
    let mut kept = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let avail = MAX_STDERR_BYTES.saturating_sub(kept.len());
                if avail > 0 {
                    kept.extend_from_slice(&buf[..n.min(avail)]);
                }
            }
        }
    }
    String::from_utf8_lossy(&kept).trim().to_string()
}

/// What a download must hash to: a SHA-256 in hex (a pinned release asset), or npm's `dist.integrity`
/// (`sha512-<base64>`, possibly one of several space-separated hashes, of which the sha512 one is the one checked).
enum Expected {
    Sha256Hex(String),
    Sha512Base64(String),
}

impl Expected {
    fn parse(expected: &str) -> Result<Self, String> {
        if let Some(sri) = expected.split_whitespace().find_map(|h| h.strip_prefix("sha512-")) {
            return Ok(Self::Sha512Base64(sri.to_owned()));
        }
        if expected.starts_with("sha") && expected.contains('-') {
            return Err(format!("no sha512 hash in the integrity {expected:?}"));
        }
        Ok(Self::Sha256Hex(expected.to_owned()))
    }
}

/// One of the two hashers, chosen by what the download is checked against.
enum Hasher {
    Sha256(Sha256),
    Sha512(sha2::Sha512),
}

impl Hasher {
    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha256(h) => h.update(bytes),
            Self::Sha512(h) => h.update(bytes),
        }
    }

    /// `Ok` when the bytes hashed match `expected`, else the mismatch, worded with both values.
    fn check(self, expected: &Expected) -> Result<(), (String, String)> {
        use base64::Engine;
        let (want, got) = match (self, expected) {
            (Self::Sha256(h), Expected::Sha256Hex(want)) => (want.to_ascii_lowercase(), format!("{:x}", h.finalize())),
            (Self::Sha512(h), Expected::Sha512Base64(want)) => (
                format!("sha512-{want}"),
                format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode(h.finalize())),
            ),
            _ => unreachable!("the hasher is built from the expected value"),
        };
        if want == got { Ok(()) } else { Err((want, got)) }
    }
}

/// Downloads `url` to `dest` through a `.part` file, refusing it unless its bytes hash to `expected`: a SHA-256 in hex,
/// or an npm `dist.integrity` (`sha512-…`). `on_progress(received, total)` follows the body (total 0 when unknown).
pub(crate) async fn download_verified<F>(
    url: &str,
    dest: &Path,
    expected_sha256: &str,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, u64),
{
    let expected = Expected::parse(expected_sha256)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let part = PathBuf::from(format!("{}.part", dest.to_string_lossy()));
    let _ = std::fs::remove_file(&part);

    let mut child = crate::hidden_spawn::tokio_command("curl")
        .args([
            "-q",
            "--silent",
            "--show-error",
            "--globoff",
            "--proto",
            "=http,https",
            "--location",
            "--max-redirs",
            "5",
            "--suppress-connect-headers",
            "--include",
            "--no-buffer",
            "-o",
            "-",
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("download failed: {e}"))?;

    let mut stdout = child.stdout.take().unwrap();
    let stderr_pipe = child.stderr.take().unwrap();
    let stderr_task = tokio::spawn(drain_bounded(stderr_pipe));

    let res: Result<(), String> = async {
        let mut pending = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        let mut redirects_seen = 0usize;

        let (status, total, initial_body) = loop {
            if let Some((hdr_end, body_start)) = find_header_end(&pending) {
                let parsed = parse_header_block(&pending[..hdr_end]).ok_or_else(|| {
                    format!("download failed: malformed HTTP response headers ({url})")
                })?;
                pending.drain(..body_start);
                if (100..200).contains(&parsed.status) {
                    continue;
                }
                if matches!(parsed.status, 301 | 302 | 303 | 307 | 308)
                    && parsed.has_location
                    && redirects_seen < 5
                {
                    redirects_seen += 1;
                    continue;
                }
                break (parsed.status, parsed.content_length, pending);
            }
            if pending.len() > MAX_HEADER_BYTES {
                return Err(format!("download failed: response headers too large ({url})"));
            }
            let n = tokio::time::timeout(STALL_TIMEOUT, stdout.read(&mut buf))
                .await
                .map_err(|_| {
                    format!(
                        "download stalled: no bytes for {}ms ({url})",
                        STALL_TIMEOUT.as_millis()
                    )
                })?
                .map_err(|e| format!("download failed: {e}"))?;
            if n == 0 {
                let exit = child.wait().await.map_err(|e| e.to_string())?;
                let stderr_text = stderr_task.await.unwrap_or_default();
                let detail = if !stderr_text.is_empty() {
                    stderr_text
                } else {
                    format!("exit {}", exit.code().unwrap_or(-1))
                };
                return Err(format!("download failed ({url}): {detail}"));
            }
            pending.extend_from_slice(&buf[..n]);
        };

        if !(200..300).contains(&status) {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(format!("download failed: HTTP {status} ({url})"));
        }

        let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        let mut hasher = match expected {
            Expected::Sha256Hex(_) => Hasher::Sha256(Sha256::new()),
            Expected::Sha512Base64(_) => Hasher::Sha512(sha2::Sha512::new()),
        };
        let mut received = 0u64;

        if !initial_body.is_empty() {
            hasher.update(&initial_body);
            file.write_all(&initial_body).map_err(|e| e.to_string())?;
            received += initial_body.len() as u64;
            on_progress(received, total);
        }

        loop {
            let n = tokio::time::timeout(STALL_TIMEOUT, stdout.read(&mut buf))
                .await
                .map_err(|_| {
                    format!(
                        "download stalled: no bytes for {}ms ({url})",
                        STALL_TIMEOUT.as_millis()
                    )
                })?
                .map_err(|e| format!("download failed: {e}"))?;
            if n == 0 {
                break;
            }
            let chunk = &buf[..n];
            hasher.update(chunk);
            file.write_all(chunk).map_err(|e| e.to_string())?;
            received += n as u64;
            on_progress(received, total);
        }

        file.flush().map_err(|e| e.to_string())?;
        drop(file);

        let exit = child.wait().await.map_err(|e| e.to_string())?;
        let stderr_text = stderr_task.await.unwrap_or_default();
        if !exit.success() {
            let detail = if !stderr_text.is_empty() {
                stderr_text.chars().take(200).collect::<String>()
            } else {
                format!("exit {}", exit.code().unwrap_or(-1))
            };
            return Err(format!("download failed ({url}): {detail}"));
        }

        if let Err((want, got)) = hasher.check(&expected) {
            return Err(format!("checksum mismatch for {url}: expected {want}, got {got}"));
        }

        let _ = std::fs::remove_file(dest);
        std::fs::rename(&part, dest).map_err(|e| e.to_string())?;
        Ok(())
    }
    .await;

    if res.is_err() {
        let _ = child.start_kill();
        let _ = child.wait().await;
        let _ = std::fs::remove_file(&part);
    }
    res
}

async fn extract_archive(
    archive: &Path,
    asset: &WhisperAsset,
    dest: &Path,
    platform: &str,
) -> Result<(), String> {
    let (program, args): (&str, Vec<String>) = if asset.ext == "tar.gz" {
        (
            "tar",
            vec![
                "-xzf".into(),
                archive.to_string_lossy().into(),
                "-C".into(),
                dest.to_string_lossy().into(),
            ],
        )
    } else if platform == "win32" {
        (
            "tar",
            vec![
                "-xf".into(),
                archive.to_string_lossy().into(),
                "-C".into(),
                dest.to_string_lossy().into(),
            ],
        )
    } else {
        (
            "unzip",
            vec![
                "-qo".into(),
                archive.to_string_lossy().into(),
                "-d".into(),
                dest.to_string_lossy().into(),
            ],
        )
    };
    let out = crate::hidden_spawn::tokio_command(program)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("extract failed ({program}): {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "extract failed ({program} exit {}): {}",
            out.status.code().unwrap_or(-1),
            stderr.chars().take(200).collect::<String>()
        ));
    }
    Ok(())
}

async fn verify_binary_runs(path: &Path) -> Result<(), String> {
    let mut child = crate::hidden_spawn::tokio_command(path)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("whisper-cli could not be started: {e}"))?;
    let mut err_pipe = child.stderr.take().unwrap();
    let mut stderr = String::new();
    let _ = err_pipe.read_to_string(&mut stderr).await;
    let status = child.wait().await.map_err(|e| e.to_string())?;
    if !status.success() {
        let detail = stderr
            .trim()
            .lines()
            .next()
            .map(str::to_string)
            .unwrap_or_else(|| format!("exit {}", status.code().unwrap_or(-1)));
        return Err(format!("whisper-cli does not run on this host: {detail}"));
    }
    Ok(())
}

async fn swap_in_build(home: &Path, staging: &Path) -> Result<(), String> {
    let _held = WHISPER_LOCK.lock().await;
    let bin = whisper_bin_dir(home);
    let old = PathBuf::from(format!("{}.old", bin.to_string_lossy()));
    let _ = std::fs::remove_dir_all(&old);
    if bin.exists() {
        std::fs::rename(&bin, &old).map_err(|e| e.to_string())?;
    }
    if let Err(e) = std::fs::rename(staging, &bin) {
        if old.exists() {
            let _ = std::fs::rename(&old, &bin);
        }
        return Err(e.to_string());
    }
    let _ = std::fs::remove_dir_all(&old);
    forget_probe(home);
    Ok(())
}

fn prune_other_models(home: &Path, keep_file: &str) {
    let dir = whisper_model_dir(home);
    for m in WHISPER_MODELS {
        if m.file != keep_file {
            let _ = std::fs::remove_file(dir.join(m.file));
        }
    }
}

async fn run_install(
    state: &SpeechState,
    generation: u64,
    home: &Path,
    model_id: &str,
    build: &str,
    platform: &str,
    arch: &str,
) -> Result<(), String> {
    let model = model_by_id(model_id).ok_or_else(|| format!("unknown model: {model_id}"))?;
    std::fs::create_dir_all(whisper_model_dir(home)).map_err(|e| e.to_string())?;

    let existing = find_whisper_binary(home, platform);
    if build != "system" && existing.as_ref().and_then(|b| installed_build(Some(b))) != Some(build) {
        let asset = whisper_build_asset(build, platform, arch).ok_or_else(|| {
            format!("no whisper.cpp {build} build for {platform}/{arch} — install it manually")
        })?;
        update_job(state, generation, |j| {
            j.phase = "binary".into();
        });
        let tmp = whisper_tmp_dir(home);
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        let archive = tmp.join(asset.file);
        download_verified(&asset.url(), &archive, asset.sha256, |received, total| {
            update_job(state, generation, |j| {
                j.received_bytes = received;
                j.total_bytes = total;
            });
        })
        .await?;
        let staging = PathBuf::from(format!("{}.new", whisper_bin_dir(home).to_string_lossy()));
        let res = async {
            let _ = std::fs::remove_dir_all(&staging);
            std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
            extract_archive(&archive, &asset, &staging, platform).await?;
            let staged = find_bundled_binary(platform, &staging)
                .ok_or_else(|| "whisper-cli missing from the downloaded build".to_string())?;
            update_job(state, generation, |j| j.phase = "verify".into());
            verify_binary_runs(&staged).await?;
            swap_in_build(home, &staging).await
        }
        .await;
        let _ = std::fs::remove_file(&archive);
        let _ = std::fs::remove_dir_all(&staging);
        res?;
    }

    let model_path = whisper_model_dir(home).join(model.file);
    if !already_on_disk(&model_path, model.bytes) {
        update_job(state, generation, |j| {
            j.phase = "model".into();
            j.received_bytes = 0;
            j.total_bytes = model.bytes;
        });
        download_verified(&model.url(), &model_path, model.sha256, |received, total| {
            update_job(state, generation, |j| {
                j.received_bytes = received;
                j.total_bytes = total;
            });
        })
        .await?;
    }

    let vad_path = vad_model_path(home);
    if !already_on_disk(&vad_path, VAD_BYTES) {
        update_job(state, generation, |j| {
            j.phase = "vad".into();
            j.received_bytes = 0;
            j.total_bytes = VAD_BYTES;
        });
        download_verified(&vad_model_url(), &vad_path, VAD_SHA256, |received, total| {
            update_job(state, generation, |j| {
                j.received_bytes = received;
                j.total_bytes = total;
            });
        })
        .await?;
    }

    update_job(state, generation, |j| j.phase = "verify".into());
    let binary = find_whisper_binary(home, platform)
        .ok_or_else(|| "whisper-cli missing after install".to_string())?;
    verify_binary_runs(Path::new(&binary.path)).await?;

    prune_other_models(home, model.file);

    if installed_build(Some(&binary)) != Some("cpu") {
        update_job(state, generation, |j| j.phase = "gpu".into());
        let _ = probe_whisper_backend_blocking(state, home, &binary, &model_path).await;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_npm_integrity_is_checked_as_sha512_and_a_hex_digest_as_sha256() {
        use base64::Engine;
        let body = b"tarball bytes";
        let sri = format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode(sha2::Sha512::digest(body)));
        let check = |expected: &str| {
            let e = Expected::parse(expected).unwrap();
            let mut h = match e {
                Expected::Sha256Hex(_) => Hasher::Sha256(Sha256::new()),
                Expected::Sha512Base64(_) => Hasher::Sha512(sha2::Sha512::new()),
            };
            h.update(body);
            h.check(&e).is_ok()
        };
        assert!(check(&sri));
        assert!(check(&format!("sha1-ignored {sri}")), "the sha512 one of several");
        assert!(check(&format!("{:X}", Sha256::digest(body))), "hex in either case");
        assert!(!check(&format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode([0u8; 64]))));
        assert!(Expected::parse("sha1-abc").is_err(), "an integrity with no sha512 is refused, not read as hex");
    }

    /// Uninstalls, waiting while another test's transcription holds the process-wide Whisper lock: tests run in
    /// parallel and share that lock, and refusing while it is held is the behaviour under test elsewhere.
    async fn uninstall_when_whisper_free(state: &SpeechState, home: &Path) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            match uninstall_whisper_expected(state, home, None) {
                Err(e) if e.starts_with("Whisper is running") && tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                other => return other,
            }
        }
    }
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn download_verified_streams_progress_across_redirect_success_and_checksum_failure() {
        let payload = vec![0x5Au8; 49_152];
        let expected_sha = format!("{:x}", Sha256::digest(&payload));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let payload_srv = payload.clone();
        let (chunk1_tx, chunk1_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let release_rx = Arc::new(tokio::sync::Mutex::new(Some(release_rx)));
        let chunk1_tx = Arc::new(tokio::sync::Mutex::new(Some(chunk1_tx)));

        let srv = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if path == "/redirect" {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{addr}/gated\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if path == "/gated" {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload_srv.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&payload_srv[..16_384]).await;
                    let _ = sock.flush().await;
                    if let Some(tx) = chunk1_tx.lock().await.take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release_rx.lock().await.take() {
                        let _ = rx.await;
                    }
                    let _ = sock.write_all(&payload_srv[16_384..32_768]).await;
                    let _ = sock.flush().await;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    let _ = sock.write_all(&payload_srv[32_768..]).await;
                    let _ = sock.flush().await;
                } else if path == "/badhash" {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload_srv.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&payload_srv).await;
                    let _ = sock.flush().await;
                } else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope")
                        .await;
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("model.bin");
        let progress = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
        let prog_clone = progress.clone();
        let dest_dl = dest.clone();
        let url = format!("http://{addr}/redirect");
        let expected_c = expected_sha.clone();

        let dl = tokio::spawn(async move {
            download_verified(&url, &dest_dl, &expected_c, |r, t| {
                prog_clone.lock().unwrap().push((r, t));
            })
            .await
        });

        // Wait until first chunk is sent and reported BEFORE releasing the rest. Windows hands a socket's bytes over in
        // smaller reads, so progress may first report part of the chunk: wait for all of it to be reported.
        chunk1_rx.await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mid_seen = loop {
            let snap = progress.lock().unwrap().clone();
            if let Some(&(r, t)) = snap.last() {
                if r >= 16_384 && r < payload.len() as u64 && t == payload.len() as u64 {
                    break (r, t);
                }
            }
            assert!(tokio::time::Instant::now() < deadline, "progress stayed zero mid-download: {snap:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(mid_seen.1, payload.len() as u64);
        assert!(mid_seen.0 >= 16_384 && mid_seen.0 < payload.len() as u64);

        let _ = release_tx.send(());
        dl.await.unwrap().expect("verified download should succeed");

        let all = progress.lock().unwrap().clone();
        assert!(all.windows(2).all(|w| w[1].0 >= w[0].0 && w[1].1 == payload.len() as u64));
        assert_eq!(all.last().copied(), Some((payload.len() as u64, payload.len() as u64)));
        assert_eq!(std::fs::read(&dest).unwrap(), payload);
        assert!(!PathBuf::from(format!("{}.part", dest.to_string_lossy())).exists());

        // Checksum mismatch removes .part and leaves dest absent while still reporting progress
        let bad_dest = dir.path().join("bad.bin");
        let mut bad_prog = Vec::new();
        let err = download_verified(
            &format!("http://{addr}/badhash"),
            &bad_dest,
            &"0".repeat(64),
            |r, t| bad_prog.push((r, t)),
        )
        .await
        .unwrap_err();
        assert!(err.contains("checksum mismatch"), "unexpected err: {err}");
        assert!(bad_prog.last().is_some_and(|&(r, t)| r == payload.len() as u64 && t == payload.len() as u64));
        assert!(!bad_dest.exists());
        assert!(!PathBuf::from(format!("{}.part", bad_dest.to_string_lossy())).exists());

        // HTTP 404 returns HTTP status error and cleans .part
        let miss_dest = dir.path().join("miss.bin");
        let err404 = download_verified(&format!("http://{addr}/missing"), &miss_dest, &expected_sha, |_, _| {})
            .await
            .unwrap_err();
        assert!(err404.contains("HTTP 404"), "unexpected 404 err: {err404}");
        assert!(!miss_dest.exists());

        let _ = srv.await;
    }

    #[cfg(unix)]
    fn test_install_build() -> &'static str {
        if whisper_build_asset("cpu", current_platform(), current_arch()).is_some() {
            "cpu"
        } else {
            "system"
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn concurrent_start_whisper_install_claims_atomically_and_blocks_uninstall() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let bin_dir = whisper_bin_dir(home);
        let model_dir = whisper_model_dir(home);
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&model_dir).unwrap();

        let gate = home.join("hold-help");
        let counter = home.join("help-count");
        std::fs::write(&gate, "1").unwrap();
        let cli = bin_dir.join("whisper-cli");
        crate::test_fakes::write_fake(&cli, &format!(
                "#!/bin/sh\necho x >> '{}'\nwhile [ -f '{}' ]; do sleep 0.02; done\nexit 0\n",
                counter.display(),
                gate.display()
            ));
        let base_model = model_by_id(DEFAULT_MODEL_ID).unwrap();
        std::fs::File::create(model_dir.join(base_model.file))
            .unwrap()
            .set_len(base_model.bytes)
            .unwrap();
        std::fs::File::create(vad_model_path(home))
            .unwrap()
            .set_len(VAD_BYTES)
            .unwrap();

        let state = SpeechState::default();
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut threads = Vec::new();
        for _ in 0..8 {
            let st = state.clone();
            let h = home.to_path_buf();
            let b = barrier.clone();
            let rt = tokio::runtime::Handle::current();
            threads.push(std::thread::spawn(move || {
                b.wait();
                let _guard = rt.enter();
                start_whisper_install(&st, &h, Some(DEFAULT_MODEL_ID), Some(test_install_build()))
            }));
        }
        let mut ok_count = 0usize;
        let mut conflict_count = 0usize;
        for th in threads {
            match th.join().unwrap() {
                Ok(_) => ok_count += 1,
                Err(e) if e == "An install is already running" => conflict_count += 1,
                Err(e) => panic!("unexpected error: {e}"),
            }
        }
        assert_eq!(ok_count, 1, "exactly one simultaneous start must succeed");
        assert_eq!(conflict_count, 7, "all other simultaneous starts must be rejected");

        // Wait until the single background job reaches --help verify, then prove uninstall is refused.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while !counter.exists() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(uninstall_whisper_expected(&state, home, None).unwrap_err(), "An install is running");
        let st_mid = get_whisper_status(&state, home);
        assert_eq!(st_mid["install"]["done"], false);

        // Release gate and wait for completion
        let _ = std::fs::remove_file(&gate);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let st = get_whisper_status(&state, home);
            if st["install"]["done"] == true {
                assert!(st["install"]["error"].is_null(), "install error: {st}");
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "install did not settle: {st}");
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let invocations = std::fs::read_to_string(&counter).unwrap().lines().count();
        assert_eq!(invocations, 1, "only one background installer must have run");

        // Uninstall succeeds once install is done and resets install status
        uninstall_when_whisper_free(&state, home).await.expect("uninstall after completion");
        assert!(get_whisper_status(&state, home)["install"].is_null());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uninstall_propagates_fs_failure_keeps_status_and_retries_cleanly() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let bin_dir = whisper_bin_dir(home);
        let model_dir = whisper_model_dir(home);
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&model_dir).unwrap();

        let cli = bin_dir.join("whisper-cli");
        crate::test_fakes::write_fake(&cli, "#!/bin/sh\nexit 0\n");
        let base_model = model_by_id(DEFAULT_MODEL_ID).unwrap();
        std::fs::File::create(model_dir.join(base_model.file))
            .unwrap()
            .set_len(base_model.bytes)
            .unwrap();
        std::fs::File::create(vad_model_path(home))
            .unwrap()
            .set_len(VAD_BYTES)
            .unwrap();

        let state = SpeechState::default();
        start_whisper_install(&state, home, Some(DEFAULT_MODEL_ID), Some(test_install_build())).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let st = get_whisper_status(&state, home);
            if st["install"]["done"] == true {
                assert!(st["install"]["error"].is_null(), "install error: {st}");
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "install did not finish");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Create a non-writable subdir inside whisper/ so remove_dir_all fails with EACCES.
        let locked_dir = whisper_dir(home).join("locked");
        let locked_file = locked_dir.join("pinned.txt");
        std::fs::create_dir_all(&locked_dir).unwrap();
        std::fs::write(&locked_file, "keep").unwrap();
        std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        struct RestorePerm(PathBuf);
        impl Drop for RestorePerm {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        let restore = RestorePerm(locked_dir.clone());

        let err = uninstall_when_whisper_free(&state, home).await.expect_err("uninstall must fail on EACCES");
        assert!(err.contains("Failed to remove"), "unexpected err: {err}");
        assert!(!is_busy(&state), "busy flag must be released on failure");
        let st_after_fail = get_whisper_status(&state, home);
        assert_eq!(st_after_fail["install"]["done"], true, "prior install status must be retained");
        assert!(st_after_fail["install"]["error"].is_null());
        assert!(locked_file.exists(), "locked file should remain");

        // Restoring permissions lets the retry succeed and clear install status.
        drop(restore);
        uninstall_when_whisper_free(&state, home).await.expect("retry uninstall must succeed");
        assert!(!whisper_dir(home).exists(), "whisper dir should be removed");
        assert!(get_whisper_status(&state, home)["install"].is_null());
    }
}
