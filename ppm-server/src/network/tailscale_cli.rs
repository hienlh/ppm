use regex::Regex;
use serde_json::Value;
use std::{
    path::PathBuf,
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
    if let Some(found) = crate::storage::platform_win::which_in_path("tailscale", None) {
        return Some(found);
    }
    #[cfg(target_os = "macos")]
    {
        for candidate in [
            "/opt/homebrew/bin/tailscale",
            "/usr/local/bin/tailscale",
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        ] {
            let p = PathBuf::from(candidate);
            if crate::storage::platform_win::is_executable(&p) {
                return Some(p);
            }
        }
    }
    #[cfg(windows)]
    {
        for candidate in ["C:\\Program Files\\Tailscale\\tailscale.exe"] {
            let p = PathBuf::from(candidate);
            if crate::storage::platform_win::is_executable(&p) {
                return Some(p);
            }
        }
    }
    None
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
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // `tailscale.exe` and `powershell.exe` are console programs: without this flag each call
    // flashes a black console window on the user's desktop.
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let child = match cmd.spawn() {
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
