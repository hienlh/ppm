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
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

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

pub fn get_whisper_status(state: &SpeechState, home: &Path) -> Value {
    let platform = current_platform();
    let arch = current_arch();
    let binary = find_whisper_binary(home, platform);
    let model = installed_model(home);
    let asset = whisper_asset_for(platform, arch);
    let has_asset = asset.is_some();
    let install = state.install.lock().unwrap().clone();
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
    {
        let guard = state.install.lock().unwrap();
        if let Some(ref job) = *guard {
            if !job.done {
                return Err("An install is already running".into());
            }
        }
    }
    let model_id = model_id.unwrap_or(DEFAULT_MODEL_ID);
    if model_by_id(model_id).is_none() {
        return Err(format!("unknown model: {model_id}"));
    }

    let model = model_by_id(model_id).ok_or_else(|| format!("unknown model: {model_id}"))?;
    let platform = current_platform();
    let arch = current_arch();
    let existing = find_whisper_binary(home, platform);
    let build = resolve_install_build(requested_build, installed_build(existing.as_ref()));
    if build != "system" && whisper_build_asset(&build, platform, arch).is_none() {
        return Err(format!(
            "whisper.cpp publishes no {build} build for {platform}/{arch}"
        ));
    }

    let needs_binary =
        build != "system" && existing.as_ref().and_then(|b| installed_build(Some(b))) != Some(build.as_str());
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
    *state.install.lock().unwrap() = Some(job.clone());

    let state_bg = state.clone();
    let home_bg = home.to_path_buf();
    let model_bg = model_id.to_string();
    tokio::spawn(async move {
        let res = run_install(&state_bg, &home_bg, &model_bg, &build, platform, arch).await;
        let mut guard = state_bg.install.lock().unwrap();
        if let Some(ref mut j) = *guard {
            if let Err(e) = res {
                j.error = Some(e);
            }
            j.done = true;
        }
    });

    Ok(job)
}

pub fn uninstall_whisper(state: &SpeechState, home: &Path) -> Result<(), String> {
    {
        let guard = state.install.lock().unwrap();
        if let Some(ref job) = *guard {
            if !job.done {
                return Err("An install is running".into());
            }
        }
    }
    let Ok(_held) = WHISPER_LOCK.try_lock() else {
        return Err("Whisper is running; try again in a moment".into());
    };
    let dir = whisper_dir(home);
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    *state.install.lock().unwrap() = None;
    Ok(())
}

fn update_job(state: &SpeechState, f: impl FnOnce(&mut InstallJobState)) {
    let mut guard = state.install.lock().unwrap();
    if let Some(ref mut j) = *guard {
        f(j);
    }
}

fn already_on_disk(path: &Path, expected_bytes: u64) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.len() == expected_bytes)
}

async fn download_verified(url: &str, dest: &Path, expected_sha256: &str) -> Result<(), String> {
    let tmp = dest.with_extension("part");
    let _ = std::fs::remove_file(&tmp);
    let status = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "600",
            "-o",
            &tmp.to_string_lossy(),
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("download failed: {e}"))?;
    if !status.status.success() {
        let _ = std::fs::remove_file(&tmp);
        let detail = String::from_utf8_lossy(&status.stderr);
        return Err(format!(
            "download failed (exit {}): {}",
            status.status.code().unwrap_or(-1),
            detail.trim().chars().take(200).collect::<String>()
        ));
    }
    let tmp_hash = tmp.clone();
    let digest = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let mut f = std::fs::File::open(&tmp_hash).map_err(|e| e.to_string())?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 65536];
        loop {
            let n = f.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(format!("{:x}", hasher.finalize()))
    })
    .await
    .map_err(|e| e.to_string())??;

    if !digest.eq_ignore_ascii_case(expected_sha256) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "SHA-256 mismatch for {}: expected {expected_sha256}, got {digest}",
            dest.file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        ));
    }
    std::fs::rename(&tmp, dest).map_err(|e| e.to_string())
}

async fn extract_archive(archive: &Path, asset: WhisperAsset, dest_dir: &Path) -> Result<(), String> {
    let (program, args): (&str, Vec<String>) = if asset.ext == "tar.gz" {
        (
            "tar",
            vec![
                "-xzf".into(),
                archive.to_string_lossy().into_owned(),
                "-C".into(),
                dest_dir.to_string_lossy().into_owned(),
            ],
        )
    } else {
        (
            "unzip",
            vec![
                "-o".into(),
                "-q".into(),
                archive.to_string_lossy().into_owned(),
                "-d".into(),
                dest_dir.to_string_lossy().into_owned(),
            ],
        )
    };
    let out = Command::new(program)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("extract failed: {e}"))?;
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
    let mut child = Command::new(path)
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
        update_job(state, |j| {
            j.phase = "binary".into();
            j.received_bytes = 0;
            j.total_bytes = asset.bytes;
        });
        let tmp = whisper_tmp_dir(home);
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        let archive = tmp.join(asset.file);
        download_verified(&asset.url(), &archive, asset.sha256).await?;
        let staging = PathBuf::from(format!("{}.new", whisper_bin_dir(home).to_string_lossy()));
        let res = async {
            let _ = std::fs::remove_dir_all(&staging);
            std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
            extract_archive(&archive, asset, &staging).await?;
            let staged = find_bundled_binary(platform, &staging)
                .ok_or_else(|| "whisper-cli missing from the downloaded build".to_string())?;
            update_job(state, |j| j.phase = "verify".into());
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
        update_job(state, |j| {
            j.phase = "model".into();
            j.received_bytes = 0;
            j.total_bytes = model.bytes;
        });
        download_verified(&model.url(), &model_path, model.sha256).await?;
    }

    let vad_path = vad_model_path(home);
    if !already_on_disk(&vad_path, VAD_BYTES) {
        update_job(state, |j| {
            j.phase = "vad".into();
            j.received_bytes = 0;
            j.total_bytes = VAD_BYTES;
        });
        download_verified(&vad_model_url(), &vad_path, VAD_SHA256).await?;
    }

    update_job(state, |j| j.phase = "verify".into());
    let binary = find_whisper_binary(home, platform)
        .ok_or_else(|| "whisper-cli missing after install".to_string())?;
    verify_binary_runs(Path::new(&binary.path)).await?;

    prune_other_models(home, model.file);

    if installed_build(Some(&binary)) != Some("cpu") {
        update_job(state, |j| j.phase = "gpu".into());
        let _ = probe_whisper_backend_blocking(state, home, &binary, &model_path).await;
    }

    Ok(())
}
