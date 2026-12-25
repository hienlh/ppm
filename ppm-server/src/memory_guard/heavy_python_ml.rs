//! Python commands that run a model (Whisper, torch, transformers…) or pytest: heavy jobs the words of
//! a command show by its module (`python -m whisper`), the model tool it runs (`whisper`, `torchrun`),
//! its script's name (`transcribe.py`), or, when the folder is known, the libraries the script imports.
//!
//! A Whisper transcription held 6.9 GB on HIEN-PC (24/12/2026) while no gate saw it.

use super::heavy_gate::{hit, Hit, Probe};
use super::heavy_kind::HeavyKind;
use regex::Regex;
use std::{io::Read, sync::OnceLock};

/// Model libraries: a `-m` module or an import of one of these starts a model.
const ML_MODULES: &[&str] = &[
    "whisper", "faster_whisper", "whisperx", "stable_whisper", "insanely_fast_whisper", "transformers", "diffusers",
    "demucs", "spleeter", "tts", "torch", "torchaudio", "accelerate", "deepspeed", "vllm", "llama_cpp",
    "sentence_transformers", "ultralytics", "nemo", "tensorflow", "keras", "jax", "onnxruntime",
];

/// Model tools installed as commands of their own.
const ML_CLIS: &[&str] = &[
    "whisper", "whisperx", "faster-whisper", "faster_whisper", "insanely-fast-whisper", "whisper-ctranslate2",
    "stable-ts", "demucs", "spleeter", "torchrun", "deepspeed",
];

/// Words of a script's file name (split at `_`, `-`, `.` and case changes are not split) that say it runs a model.
/// Whole words only: `constraint_check.py` holds "train" and `parse_transcript.py` "transcri" without running one.
const ML_SCRIPT_WORDS: &[&str] = &[
    "whisper", "transcribe", "transcription", "train", "training", "finetune", "fine", "infer", "inference", "diffusion",
    "demucs", "stt",
];

/// How much of a script is read for its imports.
const SCRIPT_PEEK_BYTES: u64 = 64 * 1024;

pub(crate) fn is_python(prog: &str) -> bool {
    matches!(prog, "python" | "python3" | "py" | "pythonw")
        || prog.strip_prefix("python3.").is_some_and(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))
}

/// The words after a Python project runner's `run` and its options (`uv run --with x python …`, `poetry run`,
/// `conda run -n env …`), for the job they run. None for any other program.
pub(crate) fn python_runner_rest<'a>(prog: &str, rest: &'a [String]) -> Option<&'a [String]> {
    let with_value: &[&str] = match prog {
        "uv" => &["--with", "--python", "-p", "--project", "--directory", "--package", "--env-file", "--extra", "--group"],
        "poetry" | "pdm" | "hatch" | "rye" | "pipenv" => &["-C", "--directory", "--project", "-e", "--env"],
        "pipx" => &["--spec", "--python"],
        "conda" | "mamba" | "micromamba" => &["-n", "--name", "-p", "--prefix", "--cwd"],
        _ => return None,
    };
    if rest.first().map(String::as_str) != Some("run") {
        return None;
    }
    let mut args = &rest[1..];
    while let Some(a) = args.first() {
        if a == "--" {
            args = &args[1..];
            break;
        }
        if !a.starts_with('-') {
            break;
        }
        let takes_value = with_value.contains(&a.as_str());
        args = &args[(if takes_value { 2 } else { 1 }).min(args.len())..];
    }
    Some(args)
}

fn is_ml_module(module: &str) -> bool {
    let top = module.split('.').next().unwrap_or("").to_ascii_lowercase();
    ML_MODULES.contains(&top.as_str())
}

fn ml_import_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let names = ML_MODULES.join("|");
        // Anywhere on a line, so `import os, torch` misses but `x = 1; import torch` and `-c "import whisper"` match.
        Regex::new(&format!(r"(?i)\b(?:import|from)\s+({names})\b")).expect("ml_import_re")
    })
}

/// Whether Python source imports a model library.
pub(crate) fn imports_ml(source: &str) -> bool {
    ml_import_re().is_match(source)
}

/// Whether a script's file name says it runs a model.
fn script_name_is_ml(script: &str) -> bool {
    let name = script.rsplit(['/', '\\']).next().unwrap_or(script).to_ascii_lowercase();
    let Some(stem) = name.strip_suffix(".py") else {
        return false;
    };
    let words: Vec<&str> = stem.split(['_', '-', '.', ' ']).filter(|w| !w.is_empty()).collect();
    // "fine" counts only as "fine-tune" / "fine_tune".
    words.iter().enumerate().any(|(i, w)| {
        if *w == "fine" {
            return words.get(i + 1) == Some(&"tune");
        }
        ML_SCRIPT_WORDS.contains(w) || w.starts_with("whisper")
    })
}

/// Whether the script at `script` (relative to the probe's folder) imports a model library. False when the folder is
/// unknown or the file cannot be read.
fn script_imports_ml(script: &str, probe: &Probe) -> bool {
    let Some(cwd) = probe.cwd.as_ref() else {
        return false;
    };
    let path = cwd.join(script);
    let Ok(file) = std::fs::File::open(&path) else {
        return false;
    };
    let mut text = String::new();
    if file.take(SCRIPT_PEEK_BYTES).read_to_string(&mut text).is_err() {
        // Not UTF-8 throughout (or cut inside a character): read what is.
        let Ok(bytes) = std::fs::read(&path) else {
            return false;
        };
        let end = bytes.len().min(SCRIPT_PEEK_BYTES as usize);
        text = String::from_utf8_lossy(&bytes[..end]).into_owned();
    }
    imports_ml(&text)
}

/// Python's own options that take the next word as their value.
fn python_flag_with_value(a: &str) -> bool {
    matches!(a, "-W" | "-X" | "--check-hash-based-pycs")
}

/// The job a `python …` command starts: pytest, a model module, a model script, or inline code importing a model.
pub(crate) fn python_hit(rest: &[String], probe: &Probe) -> Option<Hit> {
    let mut i = 0;
    while let Some(a) = rest.get(i) {
        if a == "-m" {
            let module = rest.get(i + 1)?;
            if module == "pytest" {
                return hit(HeavyKind::Pytest);
            }
            return is_ml_module(module).then(|| Hit { kind: HeavyKind::PythonMl, label: format!("python -m {module}") });
        }
        if let Some(module) = a.strip_prefix("-m").filter(|m| !m.is_empty() && !a.starts_with("--")) {
            return is_ml_module(module).then(|| Hit { kind: HeavyKind::PythonMl, label: format!("python -m {module}") });
        }
        if a == "-c" {
            return rest.get(i + 1).filter(|code| imports_ml(code)).and_then(|_| hit(HeavyKind::PythonMl));
        }
        if a == "-" || !a.starts_with('-') {
            break;
        }
        if matches!(a.as_str(), "-V" | "--version" | "-h" | "--help") {
            return None;
        }
        i += if python_flag_with_value(a) { 2 } else { 1 };
    }
    let script = rest.get(i).map(|s| s.trim_end_matches(')'))?;
    if script == "-" {
        return None;
    }
    if script_name_is_ml(script) || script_imports_ml(script, probe) {
        let name = script.rsplit(['/', '\\']).next().unwrap_or(script);
        return Some(Hit { kind: HeavyKind::PythonMl, label: format!("python {name}") });
    }
    None
}

/// A model tool run as a command of its own (`whisper audio.mp3`, `torchrun train.py`, `accelerate launch …`).
pub(crate) fn model_cli_hit(prog: &str, rest: &[String]) -> Option<Hit> {
    let asks_only = rest.first().is_some_and(|a| matches!(a.as_str(), "--help" | "-h" | "--version" | "-V"));
    if asks_only {
        return None;
    }
    if ML_CLIS.contains(&prog) || (prog == "accelerate" && rest.first().map(String::as_str) == Some("launch")) {
        return Some(Hit { kind: HeavyKind::PythonMl, label: prog.to_owned() });
    }
    None
}

/// Running processes that are a model job: a model module, a model tool, a script named for one.
/// The model tool is the program itself (or the script Python runs), never a folder or file named in an argument.
pub(crate) const PROCESS_PATTERNS: &[&str] = &[
    r#"python[0-9.]*w?(\.exe)?"?\s+(-\S+\s+)*-m\s*(whisper|faster_whisper|whisperx|stable_whisper|transformers|diffusers|demucs|spleeter|torch\.distributed\.(run|launch)|accelerate|vllm)\b"#,
    r#"^(?:"[^"]*[\\/]|[^"\s]*[\\/])?(whisper|whisperx|faster-whisper|insanely-fast-whisper|whisper-ctranslate2|demucs|torchrun|deepspeed)(\.exe)?"?(\s|$)"#,
    r#"python[0-9.]*w?(\.exe)?"?\s+(-\S+\s+)*"?\S*[\\/](whisper|whisperx|faster-whisper|demucs|torchrun|deepspeed)"?(\s|$)"#,
    r#"python[0-9.]*w?(\.exe)?"?\s+(-\S+\s+)*"?(\S*[\\/])?[^\s\\/"]*(whisper|transcribe|finetune|fine_tune|fine-tune)[^\s\\/"]*\.py\b"#,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_guard::heavy_gate::{heavy_job_for, is_heavy_command, is_heavy_process};

    #[test]
    fn a_python_model_run_is_heavy_by_its_module_tool_or_script_name() {
        for c in [
            "python -m whisper audio.mp3 --model large-v3",
            "python3 -u -m faster_whisper x.wav",
            "py -3.11 -m whisperx clip.mp4",
            "python -mwhisper a.mp3",
            "python3 -m torch.distributed.run --nproc_per_node 2 train.py",
            r"C:\Python311\python.exe transcribe.py --lang vi",
            "python scripts/transcribe_video.py out/clip.mp4",
            "python train_model.py",
            "uv run python -m whisper a.mp3",
            "uv run --with openai-whisper whisper a.mp3",
            "poetry run python finetune.py",
            "conda run -n ml python infer.py",
            "whisper audio.mp3 --model medium",
            "faster-whisper a.wav",
            "torchrun --nproc_per_node 4 main.py",
            "python fine-tune-llm.py",
            "python model_training.py",
            "accelerate launch train.py",
            r#"python -c "import whisper; whisper.load_model('large')""#,
            "cd D:\\Projects\\affiliate-video && python -m whisper a.mp3",
            "python3.11 -m pytest -q",
            "uv run pytest",
        ] {
            assert!(is_heavy_command(c), "expected heavy: {c}");
        }
        for c in [
            "python --version",
            "python -m pip install openai-whisper",
            "python -m http.server 8000",
            "python scripts/hello.py",
            "python -c \"print(1)\"",
            "whisper --help",
            "accelerate config",
            "python constraint_check.py",
            "python tools/parse_transcript.py",
            "python retrain_notes_formatter.py --dry",
            "python fine_print.py",
            "uv sync",
            "uv pip install torch",
            "pip install torch",
            "echo python -m whisper",
            "python",
        ] {
            assert!(!is_heavy_command(c), "expected light: {c}");
        }
    }

    #[test]
    fn a_script_that_imports_a_model_library_is_heavy_once_its_folder_is_known() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tools")).unwrap();
        std::fs::write(dir.path().join("tools/run.py"), "import os\nfrom faster_whisper import WhisperModel\n").unwrap();
        std::fs::write(dir.path().join("tools/plain.py"), "import os\nprint('hi')\n").unwrap();
        std::fs::write(dir.path().join("gpu.py"), "#!/usr/bin/env python\nimport torch\n").unwrap();

        let job = heavy_job_for("python tools/run.py a.wav", Some(dir.path())).expect("heavy");
        assert_eq!(job.kind, HeavyKind::PythonMl);
        assert_eq!(job.estimate_gb, 8.0);
        assert_eq!(job.label, "python run.py");
        assert!(heavy_job_for("cd tools && python run.py", Some(dir.path())).is_some(), "the cd is followed");
        assert!(heavy_job_for("python gpu.py", Some(dir.path())).is_some());
        assert!(heavy_job_for("python tools/plain.py", Some(dir.path())).is_none());
        assert!(heavy_job_for("python tools/missing.py", Some(dir.path())).is_none());
        assert!(!is_heavy_command("python tools/run.py a.wav"), "the words alone do not show it");
    }

    #[test]
    fn running_model_jobs_are_seen_in_the_process_list() {
        assert!(is_heavy_process(r#""C:\Python311\python.exe" -m whisper D:\v\a.mp3 --model large-v3"#));
        assert!(is_heavy_process("/usr/bin/python3 -u -m faster_whisper x.wav"));
        assert!(is_heavy_process(r"C:\Users\PC\AppData\Roaming\Python\Scripts\whisper.exe a.mp3"));
        assert!(is_heavy_process("python transcribe_all.py --dir clips"));
        assert!(is_heavy_process("/opt/venv/bin/torchrun --nproc_per_node 2 train.py"));
        assert!(is_heavy_process("/usr/bin/python3 /home/x/.local/bin/whisper a.mp3 --model large"));
        assert!(is_heavy_process(r#""C:\Program Files\Whisper\whisper.exe" a.mp3"#));
        assert!(!is_heavy_process("python -m http.server"));
        assert!(!is_heavy_process("python scripts/hello.py"));
        assert!(!is_heavy_process("python services/parse_transcript.py --serve-forever"), "a transcript parser is no model");
        assert!(!is_heavy_process(r"code D:\Projects\whisper"), "a folder named whisper in an argument");
        assert!(!is_heavy_process(r"C:\Windows\explorer.exe D:\models\whisper"));
    }
}
