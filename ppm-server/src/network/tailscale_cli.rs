use regex::Regex;
use serde_json::Value;
use std::{
    env,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::OnceLock,
    time::Duration,
};
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct RunResult {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

pub fn tailscale_binary() -> Option<PathBuf> {
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("tailscale");
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

pub async fn run_command_timeout(argv: &[String], timeout_ms: u64) -> RunResult {
    let Some((prog, args)) = argv.split_first() else {
        return RunResult {
            code: None,
            stdout: String::new(),
            stderr: "empty command".into(),
            timed_out: false,
        };
    };
    let child = match Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return RunResult {
                code: None,
                stdout: String::new(),
                stderr: e.to_string(),
                timed_out: false,
            };
        }
    };

    match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output()).await {
        Ok(Ok(out)) => RunResult {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            timed_out: false,
        },
        Ok(Err(e)) => RunResult {
            code: None,
            stdout: String::new(),
            stderr: e.to_string(),
            timed_out: false,
        },
        Err(_) => RunResult {
            code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
        },
    }
}

pub async fn run_json(argv: &[String], timeout_ms: u64) -> Result<Value, String> {
    let r = run_command_timeout(argv, timeout_ms).await;
    if r.code != Some(0) {
        let msg = r.stderr.trim();
        if !msg.is_empty() {
            return Err(msg.to_owned());
        }
        return Err(format!("{} failed", argv[1..].join(" ")));
    }
    serde_json::from_str(&r.stdout).map_err(|e| e.to_string())
}

pub fn is_access_denied(output: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)access denied|permission denied|not allowed").unwrap())
        .is_match(output)
}
