//! Whisper WAV transcription with shared run lock, GPU preference, and CPU fallback retry (`whisper-transcribe.service.ts`).
use super::catalog::{
    current_platform, find_whisper_binary, installed_model, vad_model_path, whisper_model_dir,
    whisper_tmp_dir,
};
use super::gpu::{gpu_preference, installed_build, probe_for, record_gpu_failure};
use crate::assistant::telegram::voice_live::{
    parse_whisper_text, thread_count, WHISPER_LOCK,
};
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const WHISPER_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_PROMPT_CHARS: usize = 1_000;
const CARRY_FLAG: &str = "--carry-initial-prompt";

static CARRY_SUPPORT: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscribeResult {
    pub text: String,
    pub ms: u64,
    pub ran_on: &'static str,
    pub backend: Option<String>,
    pub fell_back: bool,
    /// With `language` "auto": the two-letter code Whisper said it heard.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// `result.language` of whisper-cli's `-oj` output, when it is a two-letter code (TS `readDetectedLanguage`).
pub fn read_detected_language(json_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(json_path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v["result"]["language"].as_str().filter(|l| l.len() == 2 && l.bytes().all(|b| b.is_ascii_lowercase())).map(str::to_owned)
}

async fn supports_carry_prompt(binary: &str) -> bool {
    if CARRY_SUPPORT.lock().unwrap().contains(binary) {
        return true;
    }
    let out = match Command::new(binary)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(mut child) => {
            let mut o = child.stdout.take().unwrap();
            let mut e = child.stderr.take().unwrap();
            let res = tokio::time::timeout(Duration::from_secs(3), async {
                let (mut so, mut se) = (String::new(), String::new());
                let _ = tokio::join!(o.read_to_string(&mut so), e.read_to_string(&mut se));
                let _ = child.wait().await;
                so.contains(CARRY_FLAG) || se.contains(CARRY_FLAG)
            })
            .await;
            res.unwrap_or(false)
        }
        Err(_) => false,
    };
    if out {
        CARRY_SUPPORT.lock().unwrap().insert(binary.to_string());
    }
    out
}

pub fn should_retry_on_cpu(use_gpu: bool, timed_out: bool, backend: Option<&str>) -> bool {
    use_gpu && !timed_out && backend != Some("none")
}

fn build_args(
    wav_path: &Path,
    model_path: &Path,
    vad_path: &Path,
    language: &str,
    prompt: Option<&str>,
    carry_prompt: bool,
    no_gpu: bool,
    json_base: Option<&Path>,
) -> Vec<String> {
    let hint: String = prompt
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_PROMPT_CHARS)
        .collect();
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut args = vec![
        "-m".to_string(),
        model_path.to_string_lossy().into_owned(),
        "-f".to_string(),
        wav_path.to_string_lossy().into_owned(),
        "-l".to_string(),
        language.to_string(),
        "-t".to_string(),
        thread_count(cpus).to_string(),
        "-nt".to_string(),
        "-np".to_string(),
        "--vad".to_string(),
        "--vad-model".to_string(),
        vad_path.to_string_lossy().into_owned(),
    ];
    if !hint.is_empty() {
        args.push("--prompt".to_string());
        args.push(hint);
        if carry_prompt {
            args.push(CARRY_FLAG.to_string());
        }
    }
    if no_gpu {
        args.push("-ng".to_string());
    }
    // Also writes `<json_base>.json`, whose `result.language` says which language Whisper heard; the text on stdout
    // is unchanged.
    if let Some(base) = json_base {
        args.push("-oj".to_string());
        args.push("-of".to_string());
        args.push(base.to_string_lossy().into_owned());
    }
    args
}

struct RunOut {
    stdout: String,
    stderr: String,
    code: Option<i32>,
    timed_out: bool,
}

async fn run_whisper(binary: &str, args: &[String]) -> Result<RunOut, String> {
    let mut child = Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("whisper-cli failed: {e}"))?;
    let mut o = child.stdout.take().unwrap();
    let mut e = child.stderr.take().unwrap();
    let res = tokio::time::timeout(WHISPER_TIMEOUT, async {
        let (mut so, mut se) = (String::new(), String::new());
        let _ = tokio::join!(o.read_to_string(&mut so), e.read_to_string(&mut se));
        let status = child.wait().await.ok();
        (so, se, status.and_then(|s| s.code()))
    })
    .await;
    match res {
        Ok((stdout, stderr, code)) => Ok(RunOut {
            stdout,
            stderr,
            code,
            timed_out: false,
        }),
        Err(_) => Ok(RunOut {
            stdout: String::new(),
            stderr: String::new(),
            code: None,
            timed_out: true,
        }),
    }
}

fn last_line(stderr: &str, code: Option<i32>) -> String {
    stderr
        .trim()
        .lines()
        .last()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("exit {}", code.map_or("null".into(), |c| c.to_string())))
}

pub async fn transcribe_wav(
    home: &Path,
    wav: &[u8],
    language: &str,
    prompt: Option<&str>,
) -> Result<TranscribeResult, String> {
    run_locked(home, wav, language, prompt, false).await
}

pub async fn transcribe_test(
    home: &Path,
    wav: &[u8],
    language: &str,
    force_cpu: bool,
) -> Result<TranscribeResult, String> {
    run_locked(home, wav, language, None, force_cpu).await
}

async fn run_locked(
    home: &Path,
    wav: &[u8],
    language: &str,
    prompt: Option<&str>,
    force_cpu: bool,
) -> Result<TranscribeResult, String> {
    let _held = WHISPER_LOCK.lock().await;
    let platform = current_platform();
    let binary = find_whisper_binary(home, platform);
    let model = installed_model(home);
    let (Some(binary), Some(model)) = (binary, model) else {
        return Err("Whisper is not installed on this host".into());
    };

    let tmp = whisper_tmp_dir(home);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let wav_path = tmp.join(format!("{}.wav", uuid::Uuid::new_v4()));
    std::fs::write(&wav_path, wav).map_err(|e| e.to_string())?;

    let carry_prompt =
        prompt.is_some_and(|p| !p.trim().is_empty()) && supports_carry_prompt(&binary.path).await;
    let use_gpu = !force_cpu && gpu_preference(home);
    let model_path = whisper_model_dir(home).join(model.file);
    let vad_path = vad_model_path(home);

    let json_base = (language == "auto").then(|| wav_path.with_extension(""));
    let mut fell_back = false;
    let started = Instant::now();
    let run_res = async {
        let mut run = run_whisper(
            &binary.path,
            &build_args(
                &wav_path,
                &model_path,
                &vad_path,
                language,
                prompt,
                carry_prompt,
                !use_gpu,
                json_base.as_deref(),
            ),
        )
        .await?;
        let backend: Option<String> = probe_for(home, &binary).map(|p| p.backend).or_else(|| {
            if installed_build(Some(&binary)) == Some("cpu") {
                Some("none".to_string())
            } else {
                None
            }
        });
        if run.code != Some(0) && should_retry_on_cpu(use_gpu, run.timed_out, backend.as_deref()) {
            let detail = last_line(&run.stderr, run.code);
            run = run_whisper(
                &binary.path,
                &build_args(
                    &wav_path,
                    &model_path,
                    &vad_path,
                    language,
                    prompt,
                    carry_prompt,
                    true,
                    json_base.as_deref(),
                ),
            )
            .await?;
            fell_back = true;
            if run.code == Some(0) {
                record_gpu_failure(home, &detail);
            }
        }
        if run.code != Some(0) {
            return Err(format!(
                "whisper-cli failed: {}",
                last_line(&run.stderr, run.code)
            ));
        }
        let ran_on = if use_gpu
            && !fell_back
            && backend.as_deref().is_some_and(|b| b != "none")
        {
            "gpu"
        } else {
            "cpu"
        };
        Ok(TranscribeResult {
            text: parse_whisper_text(&run.stdout),
            ms: started.elapsed().as_millis() as u64,
            ran_on,
            backend,
            fell_back,
            language: json_base.as_ref().and_then(|b| read_detected_language(&b.with_extension("json"))),
        })
    }
    .await;

    let _ = std::fs::remove_file(&wav_path);
    let _ = std::fs::remove_file(wav_path.with_extension("json"));
    run_res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_also_asks_whisper_for_the_language_it_heard() {
        let args = build_args(Path::new("/t/a.wav"), Path::new("/m/model.bin"), Path::new("/m/vad.bin"), "auto", None, false, true, Some(Path::new("/t/a")));
        assert_eq!(args[4..6], ["-l".to_string(), "auto".to_string()]);
        assert_eq!(args[args.len() - 4..], ["-ng", "-oj", "-of", "/t/a"].map(String::from));
        let plain = build_args(Path::new("/t/a.wav"), Path::new("/m/model.bin"), Path::new("/m/vad.bin"), "vi", None, false, false, None);
        assert!(!plain.iter().any(|a| a == "-oj"));
    }

    #[test]
    fn only_a_two_letter_code_counts_as_the_heard_language() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.json");
        for (body, want) in [
            (r#"{"result":{"language":"en"}}"#, Some("en")),
            (r#"{"result":{"language":"english"}}"#, None),
            (r#"{"result":{}}"#, None),
            ("not json", None),
        ] {
            std::fs::write(&file, body).unwrap();
            assert_eq!(read_detected_language(&file).as_deref(), want, "{body}");
        }
        assert_eq!(read_detected_language(&dir.path().join("missing.json")), None);
    }
}
