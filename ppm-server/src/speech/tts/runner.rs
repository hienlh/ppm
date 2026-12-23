//! Runs one speech job in its own process (TS `text-to-speech/tts-synth-runner.ts`): `bun <app>/scripts/tts-synth/
//! main.js __tts_synth__` loads the library, reads the text, writes a WAV and exits, one job at a time across the
//! server. A process per job is faster than one kept warm (see `scripts/tts-synth/main.ts`) and hands back the ~450 MB
//! the model holds.
//!
//! The library's own dependencies (ONNX Runtime) sit beside it, and an OS looks for them in its search path rather
//! than next to the library, so the child gets the library folder at the front of `PATH` (Windows), `LD_LIBRARY_PATH`
//! (Linux) or `DYLD_LIBRARY_PATH` (macOS), and as its working directory.
use base64::Engine as _;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

pub const SENTINEL: &str = "__tts_synth__";
/// Longest a job may take: 60 s of speech at steps 8 is ~15 s on a desktop CPU; a slow laptop gets room.
pub const SYNTH_TIMEOUT: Duration = Duration::from_secs(90);

/// One job's request, as the speech process reads it (`TtsSynthRequest`).
pub struct SynthRequest {
    pub lib_dir: PathBuf,
    pub model_dir: PathBuf,
    pub text: String,
    pub lang: String,
    pub sid: i64,
    pub speed: f64,
    pub steps: u32,
    pub num_threads: u32,
    pub out_path: PathBuf,
    /// Also print each piece as soon as it is read, so the first sentence can play while the rest is being made.
    pub stream: bool,
}

impl SynthRequest {
    fn to_json(&self) -> Value {
        let mut v = json!({
            "libDir": self.lib_dir, "modelDir": self.model_dir, "text": self.text, "lang": self.lang, "sid": self.sid,
            "speed": self.speed, "steps": self.steps, "numThreads": self.num_threads, "outPath": self.out_path,
        });
        if self.stream {
            v["stream"] = json!(true);
        }
        v
    }
}

/// A finished job (`TtsSynthResponse` with `ok: true`).
#[derive(Debug, Clone)]
pub struct SynthDone {
    pub duration_sec: f64,
    pub sample_rate: u32,
    pub synth_ms: u64,
    pub first_chunk_ms: Option<u64>,
}

/// A streamed piece: 16-bit little-endian mono PCM at its sample rate.
pub type OnChunk = Box<dyn FnMut(Vec<u8>, u32) + Send>;

static QUEUE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// Whether a speech job is running or waiting (Remove must not delete files under one).
pub fn busy() -> bool {
    RUNNING.load(Ordering::SeqCst) > 0
}

/// The variable a platform finds shared libraries through.
pub fn library_path_key() -> &'static str {
    if cfg!(windows) {
        "PATH"
    } else if cfg!(target_os = "macos") {
        "DYLD_LIBRARY_PATH"
    } else {
        "LD_LIBRARY_PATH"
    }
}

/// The child's library search path: `lib_dir` in front of `current`.
pub fn library_path_var(current: Option<&std::ffi::OsStr>, lib_dir: &Path) -> (&'static str, std::ffi::OsString) {
    let key = library_path_key();
    let mut parts = vec![lib_dir.to_path_buf()];
    if let Some(c) = current.filter(|c| !c.is_empty()) {
        parts.extend(std::env::split_paths(c));
    }
    (key, std::env::join_paths(parts).unwrap_or_else(|_| lib_dir.as_os_str().to_owned()))
}

/// Runs `req` after every job queued before it. `Err` carries the reason, as TS's `{ ok: false, error }`.
pub async fn run(req: SynthRequest, on_chunk: Option<OnChunk>) -> Result<SynthDone, String> {
    RUNNING.fetch_add(1, Ordering::SeqCst);
    let _running = scopeguard_like(|| {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    });
    let _turn = QUEUE.lock().await;
    run_once(&req, on_chunk, SYNTH_TIMEOUT).await
}

struct Guard<F: FnMut()>(F);
impl<F: FnMut()> Drop for Guard<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}
fn scopeguard_like<F: FnMut()>(f: F) -> Guard<F> {
    Guard(f)
}

fn script_path() -> Result<PathBuf, String> {
    let root = crate::app_files::root().map_err(|e| e.to_string())?;
    let p = root.join(crate::app_files::script("scripts/tts-synth/main.ts"));
    std::path::absolute(&p).map_err(|e| e.to_string())
}

async fn run_once(req: &SynthRequest, mut on_chunk: Option<OnChunk>, limit: Duration) -> Result<SynthDone, String> {
    let script = script_path()?;
    let (key, value) = library_path_var(std::env::var_os(library_path_key()).as_deref(), &req.lib_dir);
    let mut cmd = Command::new(crate::install_parts::bun_program());
    cmd.arg("--no-install").arg(&script).arg(SENTINEL).current_dir(&req.lib_dir).env(key, value)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("the speech process could not start: {e}"))?;
    let pid = child.id();
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    // The process may die before reading its request (the library failed to load): its stderr is then the reason.
    let _ = stdin.write_all(req.to_json().to_string().as_bytes()).await;
    drop(stdin);
    let work = async {
        let mut lines = BufReader::new(stdout).lines();
        let mut last = String::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with("{\"chunk\"") {
                if let (Some(cb), Ok(piece)) = (on_chunk.as_mut(), serde_json::from_str::<Value>(line)) {
                    let pcm = piece["chunk"].as_str().and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok());
                    if let (Some(pcm), Some(sr)) = (pcm, piece["sr"].as_u64()) {
                        cb(pcm, sr as u32);
                    }
                }
                continue;
            }
            last = line.to_owned();
        }
        let mut err = String::new();
        let _ = stderr.read_to_string(&mut err).await;
        let code = child.wait().await.ok().and_then(|s| s.code());
        (last, err, code)
    };
    let (last, err, code) = match tokio::time::timeout(limit, work).await {
        Ok(out) => out,
        Err(_) => {
            // By this PID: a process stuck inside the native library may not act on a polite stop.
            if let Some(pid) = pid {
                crate::supervisor::kill_process_tree_protecting(pid, &[]);
            }
            return Err(format!("reading the reply aloud took longer than {} s", limit.as_secs()));
        }
    };
    parse_response(&last).ok_or_else(|| {
        let detail = err.trim().lines().last().map(str::to_owned).unwrap_or_else(|| format!("exit {}", code.map_or("?".into(), |c| c.to_string())));
        log_warn!("tts", "speech process failed: {detail}");
        format!("the speech process failed: {detail}")
    })?
}

/// The process's last line: `Some(Ok)` for a finished job, `Some(Err)` for one it reported failed, `None` for no answer.
pub fn parse_response(line: &str) -> Option<Result<SynthDone, String>> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v["ok"] == true {
        Some(Ok(SynthDone {
            duration_sec: v["durationSec"].as_f64().unwrap_or(0.0),
            sample_rate: v["sampleRate"].as_u64().unwrap_or(0) as u32,
            synth_ms: v["synthMs"].as_u64().unwrap_or(0),
            first_chunk_ms: v["firstChunkMs"].as_u64(),
        }))
    } else {
        Some(Err(v["error"].as_str().unwrap_or("the speech process failed").to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_library_folder_goes_first_in_the_search_path() {
        let lib = Path::new(if cfg!(windows) { r"C:\t\lib" } else { "/t/lib" });
        let (_, v) = library_path_var(None, lib);
        assert_eq!(v, lib.as_os_str());
        let other = if cfg!(windows) { r"C:\x" } else { "/x" };
        let (_, v) = library_path_var(Some(std::ffi::OsStr::new(other)), lib);
        let parts: Vec<_> = std::env::split_paths(&v).collect();
        assert_eq!(parts, vec![lib.to_path_buf(), PathBuf::from(other)]);
    }

    #[test]
    fn the_last_line_is_the_result() {
        let done = parse_response(r#"{"ok":true,"durationSec":2.5,"sampleRate":44100,"loadMs":5,"synthMs":900,"firstChunkMs":300}"#).unwrap().unwrap();
        assert_eq!((done.sample_rate, done.synth_ms, done.first_chunk_ms), (44100, 900, Some(300)));
        assert_eq!(parse_response(r#"{"ok":false,"error":"no model"}"#).unwrap().unwrap_err(), "no model");
        assert!(parse_response("Segmentation fault").is_none());
    }
}
