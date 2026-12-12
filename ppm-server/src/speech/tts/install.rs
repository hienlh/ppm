//! Installs the voice reply engine (TS `text-to-speech/tts-install.service.ts`): the sherpa-onnx library for this
//! platform, then the model, each downloaded onto a `.part` file and kept only if its SHA-256 matches, unpacked into a
//! staging folder beside its target, and swapped in whole. Nothing replaces a working install until the new files have
//! read one word aloud. The model is under OpenRAIL-M, whose use restrictions must bind the person using it (section
//! 4(a)): an install without `acceptLicense` is refused before anything downloads, and the agreement is written down.
use super::catalog::{self, TtsAsset, MODEL_ID};
use super::{paths, runner};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The running or last install (`TtsInstallJob`); the UI polls the status for it.
static JOB: Mutex<Option<Value>> = Mutex::new(None);

pub fn job() -> Option<Value> {
    JOB.lock().unwrap().clone()
}

fn set_job(f: impl FnOnce(&mut Value)) {
    if let Some(j) = JOB.lock().unwrap().as_mut() {
        f(j);
    }
}

fn running() -> bool {
    JOB.lock().unwrap().as_ref().is_some_and(|j| j["done"] != true)
}

pub fn read_acceptance(home: &Path) -> Value {
    std::fs::read_to_string(paths::license_file(home))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v["license"].is_string())
        .unwrap_or(Value::Null)
}

/// `getTtsStatus`: what Settings → Voice shows.
pub fn status(home: &Path) -> Value {
    let lib = catalog::lib_asset_for(&catalog::this_platform());
    let lib_dir = paths::lib_dir(home);
    let lib_there = paths::library_installed(&lib_dir);
    let model_there = paths::supertonic_installed(&paths::model_dir(home));
    let download = lib.as_ref().filter(|_| !lib_there).map_or(0, |a| a.bytes) + if model_there { 0 } else { catalog::model_asset().bytes };
    json!({
        "supported": lib.is_some(),
        "installed": lib.is_some() && lib_there && model_there,
        "modelId": MODEL_ID,
        "downloadBytes": download,
        "license": catalog::license(),
        "licenseAccepted": read_acceptance(home),
        "job": job(),
        "missingTool": missing_archive_tool(),
    })
}

fn on_path(bin: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else { return false };
    std::env::split_paths(&path).any(|d| d.join(bin).is_file())
}

/// The program the archives cannot be unpacked without: bsdtar (Windows 10+, macOS) reads bzip2 itself, GNU tar runs
/// `bzip2`, which a minimal Linux install often lacks.
pub fn missing_archive_tool() -> Option<&'static str> {
    if cfg!(any(windows, target_os = "macos")) || on_path("bzip2") {
        None
    } else {
        Some("bzip2")
    }
}

/// Windows' own `tar.exe` by full path: a GNU tar earlier on `PATH` (Git for Windows puts one there) reads `C:\…` as a
/// remote host named `C`.
fn tar_command() -> PathBuf {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let own = root.join("System32").join("tar.exe");
        if own.is_file() {
            return own;
        }
    }
    PathBuf::from("tar")
}

async fn extract(archive: &Path, dest: &Path) -> Result<(), String> {
    let out = tokio::process::Command::new(tar_command())
        .arg("-xjf").arg(archive).arg("-C").arg(dest)
        .stdin(std::process::Stdio::null()).output().await
        .map_err(|e| format!("could not unpack {}: {e}", archive.display()))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(format!("could not unpack {} (tar exit {}): {}", archive.file_name().unwrap_or_default().to_string_lossy(), out.status.code().unwrap_or(-1), err.trim().chars().take(200).collect::<String>()))
}

/// Replace `target` with `staged` whole; the old folder comes back if the rename fails.
fn swap_in(staged: &Path, target: &Path) -> std::io::Result<()> {
    let old = PathBuf::from(format!("{}.old", target.display()));
    let _ = std::fs::remove_dir_all(&old);
    if target.exists() {
        std::fs::rename(target, &old)?;
    }
    if let Err(e) = std::fs::rename(staged, target) {
        if old.exists() {
            let _ = std::fs::rename(&old, target);
        }
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Downloads `asset`, unpacks it into a fresh staging folder and returns the folder its root became. Refuses an
/// archive whose root is not the one pinned.
async fn fetch_and_unpack(home: &Path, asset: &TtsAsset, staging: &Path) -> Result<PathBuf, String> {
    let tmp = paths::tmp_dir(home);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let archive = tmp.join(&asset.file);
    set_job(|j| {
        j["receivedBytes"] = json!(0);
        j["totalBytes"] = json!(asset.bytes);
    });
    let result = async {
        let total = asset.bytes;
        crate::speech::install::download_verified(&asset.url, &archive, asset.sha256, |got, of| {
            set_job(|j| {
                j["receivedBytes"] = json!(got);
                j["totalBytes"] = json!(if of > 0 { of } else { total });
            })
        })
        .await?;
        let _ = std::fs::remove_dir_all(staging);
        std::fs::create_dir_all(staging).map_err(|e| e.to_string())?;
        extract(&archive, staging).await?;
        let entries: Vec<_> = std::fs::read_dir(staging).map_err(|e| e.to_string())?.flatten().map(|e| e.file_name()).collect();
        if entries.len() != 1 || entries[0] != std::ffi::OsStr::new(&asset.root) {
            return Err(format!("unexpected archive layout in {}", asset.file));
        }
        Ok(staging.join(&asset.root))
    }
    .await;
    let _ = std::fs::remove_file(&archive);
    result
}

async fn run_install(home: PathBuf, lib: TtsAsset) -> Result<(), String> {
    std::fs::create_dir_all(paths::models_dir(&home)).map_err(|e| e.to_string())?;
    let (lib_target, model_target) = (paths::lib_dir(&home), paths::model_dir(&home));
    let lib_staging = PathBuf::from(format!("{}.new", lib_target.display()));
    let model_staging = PathBuf::from(format!("{}.new", model_target.display()));
    let unpack = |p: &Path| PathBuf::from(format!("{}-unpack", p.display()));
    let result = async {
        let mut lib_dir = lib_target.clone();
        if !paths::library_installed(&lib_dir) {
            set_job(|j| j["phase"] = json!("library"));
            let root = fetch_and_unpack(&home, &lib, &unpack(&lib_staging)).await?;
            // The archive's `lib/` holds the libraries; nothing else is kept.
            let _ = std::fs::remove_dir_all(&lib_staging);
            std::fs::rename(root.join("lib"), &lib_staging).map_err(|e| e.to_string())?;
            if !paths::library_installed(&lib_staging) {
                return Err("the sherpa-onnx library is missing from the download".into());
            }
            lib_dir = lib_staging.clone();
        }
        let mut model_dir = model_target.clone();
        if !paths::supertonic_installed(&model_dir) {
            set_job(|j| j["phase"] = json!("model"));
            let root = fetch_and_unpack(&home, &catalog::model_asset(), &unpack(&model_staging)).await?;
            let _ = std::fs::remove_dir_all(&model_staging);
            std::fs::rename(&root, &model_staging).map_err(|e| e.to_string())?;
            if !paths::supertonic_installed(&model_staging) {
                return Err("the model files are missing from the download".into());
            }
            model_dir = model_staging.clone();
        }
        // Read one word before anything is swapped in: a library this host cannot load fails here.
        set_job(|j| j["phase"] = json!("verify"));
        let tmp = paths::tmp_dir(&home);
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        let probe = tmp.join(format!("verify-{}.wav", jiff::Timestamp::now().as_millisecond()));
        let res = runner::run(
            runner::SynthRequest { lib_dir: lib_dir.clone(), model_dir: model_dir.clone(), text: "OK.".into(), lang: "en".into(), sid: 0, speed: 1.0, steps: 2, num_threads: 2, out_path: probe.clone(), stream: false },
            None,
        )
        .await;
        let _ = std::fs::remove_file(&probe);
        res.map_err(|e| format!("the downloaded engine does not run on this machine: {e}"))?;
        if lib_dir == lib_staging {
            swap_in(&lib_staging, &lib_target).map_err(|e| e.to_string())?;
        }
        if model_dir == model_staging {
            swap_in(&model_staging, &model_target).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    .await;
    for d in [lib_staging.clone(), unpack(&lib_staging), model_staging.clone(), unpack(&model_staging)] {
        let _ = std::fs::remove_dir_all(d);
    }
    result
}

/// Starts an install in the background and returns at once. `Err` when the license was not accepted, the platform
/// has no library, a tool is missing, or a job runs.
pub fn start(home: &Path, model_id: &str, accept_license: bool) -> Result<(), String> {
    if running() {
        return Err("An install is already running".into());
    }
    if model_id != MODEL_ID {
        return Err(format!("unknown voice model: {model_id}"));
    }
    if !accept_license {
        return Err(format!("The voice model's license ({}) has to be accepted before it is downloaded", catalog::license()["name"].as_str().unwrap_or("")));
    }
    if let Some(tool) = missing_archive_tool() {
        return Err(format!("Installing needs {tool} on this host (for example: sudo apt install {tool})"));
    }
    let platform = catalog::this_platform();
    let lib = catalog::lib_asset_for(&platform).ok_or_else(|| format!("sherpa-onnx publishes no library for {platform}"))?;
    std::fs::create_dir_all(paths::tts_dir(home)).map_err(|e| e.to_string())?;
    let acceptance = json!({"model": MODEL_ID, "license": catalog::license()["id"], "at": jiff::Timestamp::now().to_string()});
    std::fs::write(paths::license_file(home), acceptance.to_string()).map_err(|e| e.to_string())?;
    *JOB.lock().unwrap() = Some(json!({"modelId": model_id, "phase": "library", "receivedBytes": 0, "totalBytes": 0, "done": false, "error": null}));
    log_info!("tts", "voice reply install started: {MODEL_ID} with sherpa-onnx ({})", lib.file);
    let home = home.to_path_buf();
    tokio::spawn(async move {
        let started = std::time::Instant::now();
        match run_install(home, lib).await {
            Ok(()) => {
                set_job(|j| j["done"] = json!(true));
                log_info!("tts", "voice reply engine installed ({MODEL_ID}) in {:.1} s", started.elapsed().as_secs_f64());
            }
            Err(e) => {
                let phase = job().map(|j| j["phase"].clone()).unwrap_or(Value::Null);
                set_job(|j| {
                    j["error"] = json!(e);
                    j["done"] = json!(true);
                });
                log_error!("tts", "voice reply install failed (phase={phase}): {e}");
            }
        }
    });
    Ok(())
}

/// Removes everything voice replies downloaded, the license agreement included.
pub fn uninstall(home: &Path) -> Result<(), String> {
    if running() {
        return Err("An install is running".into());
    }
    if runner::busy() {
        return Err("A reply is being read aloud; try again in a moment".into());
    }
    let dir = paths::tts_dir(home);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    *JOB.lock().unwrap() = None;
    Ok(())
}
