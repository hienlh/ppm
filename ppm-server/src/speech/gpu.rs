//! Whisper GPU detection, backend probing, and `gpu.json` state (`whisper-gpu-detect.ts`, `whisper-gpu-state.ts`).
use super::catalog::{
    current_arch, current_platform, find_whisper_binary, whisper_dir, whisper_gpu_asset_for,
    whisper_tmp_dir, WhisperBinary, MIN_CUDA_VERSION,
};
use super::SpeechState;
use crate::assistant::telegram::voice_live::WHISPER_LOCK;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const FOUND_TTL: Duration = Duration::from_secs(10 * 60);
const MISSING_TTL: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NvidiaGpu {
    pub name: String,
    pub driver: String,
    pub cuda: Option<String>,
    pub supports_cuda_build: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WhisperProbe {
    pub binary: String,
    #[serde(default)]
    pub build: Option<String>,
    pub backend: String,
    pub device: Option<String>,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LastFailure {
    pub at: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_gpu: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe: Option<WhisperProbe>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<LastFailure>,
}

static CUDA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"CUDA(?: UMD)? Version:\s*(\d+)\.(\d+)").unwrap());
static BACKEND_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"whisper_backend_init_gpu: using (\S+) backend").unwrap());
static DEVICE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Device \d+: ([^,\r\n]+),").unwrap());
static GPU_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"GPU name:\s*([^\r\n]+)").unwrap());

pub fn parse_cuda_version(banner: &str) -> Option<(u32, u32)> {
    let caps = CUDA_RE.captures(banner)?;
    Some((caps[1].parse().ok()?, caps[2].parse().ok()?))
}

pub fn cuda_at_least(v: (u32, u32), min: (u32, u32)) -> bool {
    v.0 > min.0 || (v.0 == min.0 && v.1 >= min.1)
}

pub fn parse_gpu_query(csv: &str) -> Option<(String, String)> {
    let line = csv.lines().map(str::trim).find(|l| !l.is_empty())?;
    let cut = line.rfind(',')?;
    if cut == 0 {
        return None;
    }
    let name = line[..cut].trim();
    let driver = line[cut + 1..].trim();
    if name.is_empty() || driver.is_empty() {
        return None;
    }
    Some((name.to_string(), driver.to_string()))
}

pub fn parse_whisper_backend(stderr: &str) -> Option<(String, Option<String>)> {
    if let Some(caps) = BACKEND_RE.captures(stderr) {
        let name = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let lower = name.to_ascii_lowercase();
        let backend = if lower.starts_with("cuda") {
            "cuda"
        } else if lower.starts_with("mtl") || lower.starts_with("metal") {
            "metal"
        } else {
            "gpu"
        };
        let device = DEVICE_RE
            .captures(stderr)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim().to_string())
            .or_else(|| {
                GPU_NAME_RE
                    .captures(stderr)
                    .and_then(|c| c.get(1))
                    .map(|m| m.as_str().trim().to_string())
            })
            .filter(|s| !s.is_empty());
        return Some((backend.to_string(), device));
    }
    if stderr.contains("whisper_backend_init_gpu: no GPU found") {
        return Some(("none".to_string(), None));
    }
    None
}

async fn run_quick(args: &[&str], timeout: Duration) -> Option<(i32, String)> {
    let mut child = Command::new(args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let res = tokio::time::timeout(timeout, async {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s).await;
        let code = child.wait().await.ok()?.code()?;
        Some((code, s))
    })
    .await;
    res.ok().flatten()
}

pub async fn query_nvidia_gpu() -> Option<NvidiaGpu> {
    let (code, stdout) = run_quick(
        &[
            "nvidia-smi",
            "--query-gpu=name,driver_version",
            "--format=csv,noheader",
        ],
        Duration::from_secs(5),
    )
    .await?;
    if code != 0 {
        return None;
    }
    let (name, driver) = parse_gpu_query(&stdout)?;
    let cuda = match run_quick(&["nvidia-smi"], Duration::from_secs(5)).await {
        Some((0, banner)) => parse_cuda_version(&banner),
        _ => None,
    };
    Some(NvidiaGpu {
        name,
        driver,
        cuda: cuda.map(|(maj, min)| format!("{maj}.{min}")),
        supports_cuda_build: cuda.is_some_and(|v| cuda_at_least(v, MIN_CUDA_VERSION)),
    })
}

pub async fn detect_nvidia_gpu(state: &SpeechState) -> Option<NvidiaGpu> {
    let mut cache = state.nvidia_cache.lock().await;
    if let Some((at, ref value)) = *cache {
        let ttl = if value.is_some() { FOUND_TTL } else { MISSING_TTL };
        if at.elapsed() < ttl {
            return value.clone();
        }
    }
    let value = query_nvidia_gpu().await;
    *cache = Some((Instant::now(), value.clone()));
    value
}

fn state_file(home: &Path) -> std::path::PathBuf {
    whisper_dir(home).join("gpu.json")
}

pub fn read_gpu_file(home: &Path) -> GpuFile {
    std::fs::read_to_string(state_file(home))
        .ok()
        .and_then(|s| serde_json::from_str::<GpuFile>(&s).ok())
        .unwrap_or_default()
}

fn write_gpu_file(home: &Path, f: &GpuFile) {
    let dir = whisper_dir(home);
    if std::fs::create_dir_all(&dir).is_ok() {
        if let Ok(s) = serde_json::to_string_pretty(f) {
            let _ = std::fs::write(state_file(home), s);
        }
    }
}

pub fn gpu_preference(home: &Path) -> bool {
    read_gpu_file(home).use_gpu != Some(false)
}

pub fn set_gpu_preference(home: &Path, on: bool) {
    let mut f = read_gpu_file(home);
    f.use_gpu = Some(on);
    write_gpu_file(home, &f);
}

pub fn record_gpu_failure(home: &Path, message: &str) {
    let mut f = read_gpu_file(home);
    f.last_failure = Some(LastFailure {
        at: now_iso(),
        message: message.chars().take(300).collect(),
    });
    write_gpu_file(home, &f);
}

pub fn forget_probe(home: &Path) {
    if state_file(home).exists() {
        let mut f = read_gpu_file(home);
        f.probe = None;
        f.last_failure = None;
        write_gpu_file(home, &f);
    }
}

pub fn installed_build(binary: Option<&WhisperBinary>) -> Option<&'static str> {
    let bin = binary?;
    if bin.source == "system" {
        return Some("system");
    }
    let dir = Path::new(&bin.path).parent()?;
    if dir.join("ggml-cuda.dll").exists() || dir.join("libggml-cuda.so").exists() {
        Some("cuda")
    } else {
        Some("cpu")
    }
}

pub fn probe_for(home: &Path, binary: &WhisperBinary) -> Option<WhisperProbe> {
    let probe = read_gpu_file(home).probe?;
    let expected_build = installed_build(Some(binary)).map(str::to_string);
    if probe.binary == binary.path && probe.build == expected_build {
        Some(probe)
    } else {
        None
    }
}

pub fn silent_wav(seconds: usize, rate: usize) -> Vec<u8> {
    let samples = seconds * rate;
    let data_bytes = (samples * 2) as u32;
    let mut buf = vec![0u8; 44 + data_bytes as usize];
    buf[0..4].copy_from_slice(b"RIFF");
    buf[4..8].copy_from_slice(&(36 + data_bytes).to_le_bytes());
    buf[8..12].copy_from_slice(b"WAVE");
    buf[12..16].copy_from_slice(b"fmt ");
    buf[16..20].copy_from_slice(&16u32.to_le_bytes());
    buf[20..22].copy_from_slice(&1u16.to_le_bytes());
    buf[22..24].copy_from_slice(&1u16.to_le_bytes());
    buf[24..28].copy_from_slice(&(rate as u32).to_le_bytes());
    buf[28..32].copy_from_slice(&((rate * 2) as u32).to_le_bytes());
    buf[32..34].copy_from_slice(&2u16.to_le_bytes());
    buf[34..36].copy_from_slice(&16u16.to_le_bytes());
    buf[36..40].copy_from_slice(b"data");
    buf[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    buf
}

pub fn now_iso() -> String {
    format!("{:.3}", jiff::Timestamp::now())
}

pub fn spawn_probe_whisper_backend(
    state: SpeechState,
    home: std::path::PathBuf,
    installed: WhisperBinary,
    model_path: std::path::PathBuf,
) {
    if state
        .probing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    tokio::spawn(async move {
        let _ = run_probe_inner(&home, &installed, &model_path).await;
        state.probing.store(false, Ordering::SeqCst);
    });
}

pub async fn probe_whisper_backend_blocking(
    state: &SpeechState,
    home: &Path,
    installed: &WhisperBinary,
    model_path: &Path,
) -> Option<WhisperProbe> {
    if state
        .probing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return None;
    }
    let out = run_probe_inner(home, installed, model_path).await;
    state.probing.store(false, Ordering::SeqCst);
    Some(out)
}

async fn run_probe_inner(
    home: &Path,
    installed: &WhisperBinary,
    model_path: &Path,
) -> WhisperProbe {
    let _held = WHISPER_LOCK.lock().await;
    let build = installed_build(Some(installed)).map(str::to_string);
    let tmp = whisper_tmp_dir(home);
    let _ = std::fs::create_dir_all(&tmp);
    let wav = tmp.join(format!("probe-{}.wav", uuid::Uuid::new_v4()));
    let _ = std::fs::write(&wav, silent_wav(1, 16_000));

    let probe = match Command::new(&installed.path)
        .args([
            "-m",
            &model_path.to_string_lossy(),
            "-f",
            &wav.to_string_lossy(),
            "-l",
            "en",
            "-nt",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(mut child) => {
            let mut err_pipe = child.stderr.take().unwrap();
            let res = tokio::time::timeout(PROBE_TIMEOUT, async {
                let mut stderr = String::new();
                let _ = err_pipe.read_to_string(&mut stderr).await;
                let code = child.wait().await.ok().and_then(|s| s.code());
                (stderr, code)
            })
            .await;
            match res {
                Ok((stderr, code)) => {
                    let at = now_iso();
                    if let Some((backend, device)) = parse_whisper_backend(&stderr) {
                        WhisperProbe {
                            binary: installed.path.clone(),
                            build,
                            backend,
                            device,
                            at,
                            error: if code == Some(0) {
                                None
                            } else {
                                Some(format!(
                                    "exit {}",
                                    code.map_or("?".into(), |c| c.to_string())
                                ))
                            },
                        }
                    } else {
                        let last = stderr
                            .trim()
                            .lines()
                            .last()
                            .map(|l| l.chars().take(200).collect::<String>())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| {
                                format!("exit {}", code.map_or("?".into(), |c| c.to_string()))
                            });
                        WhisperProbe {
                            binary: installed.path.clone(),
                            build,
                            backend: "none".into(),
                            device: None,
                            at,
                            error: Some(last),
                        }
                    }
                }
                Err(_) => WhisperProbe {
                    binary: installed.path.clone(),
                    build,
                    backend: "none".into(),
                    device: None,
                    at: now_iso(),
                    error: Some("probe timed out".into()),
                },
            }
        }
        Err(e) => WhisperProbe {
            binary: installed.path.clone(),
            build,
            backend: "none".into(),
            device: None,
            at: now_iso(),
            error: Some(e.to_string()),
        },
    };
    let _ = std::fs::remove_file(&wav);

    if whisper_dir(home).exists() {
        let mut f = read_gpu_file(home);
        f.probe = Some(probe.clone());
        f.last_failure = None;
        write_gpu_file(home, &f);
    }
    probe
}

pub async fn whisper_gpu_status(
    state: &SpeechState,
    home: &Path,
    model_path: Option<&Path>,
) -> Value {
    let platform = current_platform();
    let arch = current_arch();
    let asset = whisper_gpu_asset_for(platform, arch);
    let nvidia = if asset.is_some() {
        detect_nvidia_gpu(state).await
    } else {
        None
    };
    let binary = find_whisper_binary(home, platform);
    let build = installed_build(binary.as_ref());
    let mut probe = binary.as_ref().and_then(|b| probe_for(home, b));

    if let (Some(bin), None, Some(mp)) = (&binary, &probe, model_path) {
        if !state.probing.load(Ordering::SeqCst) {
            if build == Some("cpu") {
                let p = WhisperProbe {
                    binary: bin.path.clone(),
                    build: build.map(str::to_string),
                    backend: "none".into(),
                    device: None,
                    at: now_iso(),
                    error: None,
                };
                let mut f = read_gpu_file(home);
                f.probe = Some(p.clone());
                write_gpu_file(home, &f);
                probe = Some(p);
            } else {
                spawn_probe_whisper_backend(
                    state.clone(),
                    home.to_path_buf(),
                    bin.clone(),
                    mp.to_path_buf(),
                );
            }
        }
    }

    let file = read_gpu_file(home);
    let cuda_build = match (asset, &nvidia) {
        (Some(a), Some(nv)) if nv.supports_cuda_build => Some(json!({
            "bytes": a.bytes,
            "unpackedBytes": a.unpacked_bytes.unwrap_or(a.bytes),
        })),
        _ => None,
    };

    json!({
        "cudaBuild": cuda_build,
        "nvidia": nvidia,
        "installedBuild": build,
        "backend": probe.as_ref().map(|p| p.backend.as_str()),
        "device": probe.as_ref().and_then(|p| p.device.as_deref()),
        "checkedAt": probe.as_ref().map(|p| p.at.as_str()),
        "probeError": probe.as_ref().and_then(|p| p.error.as_deref()),
        "probing": state.probing.load(Ordering::SeqCst),
        "useGpu": file.use_gpu != Some(false),
        "lastFailure": file.last_failure,
    })
}
