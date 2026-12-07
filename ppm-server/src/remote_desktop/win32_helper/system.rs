//! The one door between the helper's logic and the machine (`helper-system.ts`): spawning Windows
//! tools, reading the helper's state files, staging payloads. Tests swap in a fake, so nothing in the
//! helper's logic touches the real Task Scheduler, UAC or `tscon`.
//!
//! Spawns are asynchronous with a kill timer of their own.

use futures_util::future::BoxFuture;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub(crate) struct CommandResult {
    /// None when the process was killed by the timeout or could not start.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

pub(crate) trait HelperSystem: Send + Sync {
    /// `process.platform` as TS names it.
    fn platform(&self) -> &str;
    fn run(&self, cmd: Vec<String>, timeout: Duration) -> BoxFuture<'static, CommandResult>;
    fn read_text(&self, path: &str) -> Option<String>;
    /// Staging only: PPM's own folder. The admin side never reads anything it did not hash.
    fn write_text(&self, path: &str, text: &str) -> Result<(), String>;
    fn exists(&self, path: &str) -> bool;
    /// Fetch `url` to `dest`, refusing (and deleting) anything whose SHA-256 is not `sha256`.
    fn download(&self, url: &str, dest: &str, sha256: &str) -> BoxFuture<'static, Result<(), String>>;
    /// Epoch milliseconds.
    fn now(&self) -> i64;
    fn sleep(&self, ms: u64) -> BoxFuture<'static, ()>;
}

pub(crate) struct RealHelperSystem;

async fn run_command(cmd: Vec<String>, timeout: Duration) -> CommandResult {
    let Some((prog, args)) = cmd.split_first() else {
        return CommandResult { code: None, stdout: String::new(), stderr: "empty command".into() };
    };
    let mut command = tokio::process::Command::new(prog);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let child = match command.spawn() {
        Ok(c) => c,
        Err(e) => return CommandResult { code: None, stdout: String::new(), stderr: e.to_string() },
    };
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => CommandResult {
            // Killed by a signal: no code, as TS reports a `signalCode` exit.
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
        Ok(Err(e)) => CommandResult { code: None, stdout: String::new(), stderr: e.to_string() },
        // The future owned the child; dropping it kills the process (`kill_on_drop`).
        Err(_) => CommandResult { code: None, stdout: String::new(), stderr: String::new() },
    }
}

impl HelperSystem for RealHelperSystem {
    fn platform(&self) -> &str {
        super::super::host::node_platform()
    }
    fn run(&self, cmd: Vec<String>, timeout: Duration) -> BoxFuture<'static, CommandResult> {
        Box::pin(run_command(cmd, timeout))
    }
    fn read_text(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }
    fn write_text(&self, path: &str, text: &str) -> Result<(), String> {
        if let Some(parent) = Path::new(path).parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, text).map_err(|e| e.to_string())
    }
    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }
    fn download(&self, url: &str, dest: &str, sha256: &str) -> BoxFuture<'static, Result<(), String>> {
        let (url, dest, sha256) = (url.to_string(), dest.to_string(), sha256.to_string());
        Box::pin(async move { crate::speech::install::download_verified(&url, Path::new(&dest), &sha256, |_, _| {}).await })
    }
    fn now(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }
    fn sleep(&self, ms: u64) -> BoxFuture<'static, ()> {
        Box::pin(tokio::time::sleep(Duration::from_millis(ms)))
    }
}

/// A pretend Windows (`tests/helpers/fake-windows-helper-system.ts`): an in-memory file system, a
/// clock the test moves, and a `run` that answers like `whoami`, `schtasks` and the elevated
/// PowerShell would.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use base64::Engine;
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex};

    pub(crate) const FAKE_SID: &str = "S-1-5-21-1111111111-2222222222-3333333333-1001";

    type TaskHook = Box<dyn Fn(&FakeWindows, &str) + Send + Sync>;

    pub(crate) struct FakeWindows {
        pub files: Mutex<HashMap<String, String>>,
        pub calls: Mutex<Vec<Vec<String>>>,
        pub tasks: Mutex<HashSet<String>>,
        /// What the next elevated launch exits with.
        pub elevation_exit: Mutex<Option<i32>>,
        pub download_error: Mutex<Option<String>>,
        pub on_task_run: Mutex<Option<TaskHook>>,
        /// The PowerShell text of the last elevated launcher, decoded.
        pub last_launcher: Mutex<Option<String>>,
        pub powershell_answer: Mutex<CommandResult>,
        pub clock: Mutex<i64>,
    }

    pub(crate) fn decode(b64: &str) -> String {
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).unwrap_or_default();
        let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
        String::from_utf16_lossy(&units)
    }

    /// The elevated bootstrap carried inside the launcher, decoded.
    pub(crate) fn bootstrap_of(launcher: &str) -> String {
        let re = regex::Regex::new(r"-EncodedCommand ([A-Za-z0-9+/=]+)").unwrap();
        re.captures(launcher).map(|c| decode(&c[1])).unwrap_or_default()
    }

    impl FakeWindows {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self {
                files: Mutex::default(),
                calls: Mutex::default(),
                tasks: Mutex::default(),
                elevation_exit: Mutex::new(Some(0)),
                download_error: Mutex::default(),
                on_task_run: Mutex::default(),
                last_launcher: Mutex::default(),
                powershell_answer: Mutex::new(CommandResult { code: Some(0), ..Default::default() }),
                clock: Mutex::new(chrono::DateTime::parse_from_rfc3339("2026-11-25T16:00:00Z").unwrap().timestamp_millis()),
            })
        }
        pub(crate) fn set_file(&self, path: &str, text: &str) {
            self.files.lock().unwrap().insert(path.to_string(), text.to_string());
        }
        pub(crate) fn file(&self, path: &str) -> Option<String> {
            self.files.lock().unwrap().get(path).cloned()
        }
        pub(crate) fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
        pub(crate) fn add_task(&self, name: &str) {
            self.tasks.lock().unwrap().insert(name.to_string());
        }
        pub(crate) fn on_task_run(&self, f: impl Fn(&FakeWindows, &str) + Send + Sync + 'static) {
            *self.on_task_run.lock().unwrap() = Some(Box::new(f));
        }
        pub(crate) fn now(&self) -> i64 {
            *self.clock.lock().unwrap()
        }
        pub(crate) fn iso_now(&self) -> String {
            let ms = *self.clock.lock().unwrap();
            chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        }
    }

    impl HelperSystem for Arc<FakeWindows> {
        fn platform(&self) -> &str {
            "win32"
        }
        fn run(&self, cmd: Vec<String>, _timeout: Duration) -> BoxFuture<'static, CommandResult> {
            self.calls.lock().unwrap().push(cmd.clone());
            let exe = cmd.first().map(|s| s.to_lowercase()).unwrap_or_default();
            let result = if exe.ends_with("whoami.exe") {
                CommandResult { code: Some(0), stdout: format!("\"host\\pc\",\"{FAKE_SID}\"\r\n"), stderr: String::new() }
            } else if exe.ends_with("schtasks.exe") && cmd.get(1).map(String::as_str) == Some("/query") {
                let has = self.tasks.lock().unwrap().contains(cmd.get(3).map_or("", String::as_str));
                CommandResult { code: Some(if has { 0 } else { 1 }), ..Default::default() }
            } else if exe.ends_with("schtasks.exe") && cmd.get(1).map(String::as_str) == Some("/run") {
                let name = cmd.get(3).cloned().unwrap_or_default();
                if !self.tasks.lock().unwrap().contains(&name) {
                    CommandResult { code: Some(1), stdout: String::new(), stderr: "ERROR: The system cannot find the file specified.".into() }
                } else {
                    if let Some(hook) = self.on_task_run.lock().unwrap().as_ref() {
                        hook(self, &name);
                    }
                    CommandResult { code: Some(0), stdout: "SUCCESS".into(), stderr: String::new() }
                }
            } else if exe.ends_with("powershell.exe") {
                let text = decode(cmd.last().map_or("", String::as_str));
                if text.contains("Start-Process") {
                    *self.last_launcher.lock().unwrap() = Some(text);
                    CommandResult { code: *self.elevation_exit.lock().unwrap(), ..Default::default() }
                } else {
                    self.powershell_answer.lock().unwrap().clone()
                }
            } else {
                CommandResult { code: Some(1), stdout: String::new(), stderr: format!("unexpected command {}", cmd.join(" ")) }
            };
            Box::pin(async move { result })
        }
        fn read_text(&self, path: &str) -> Option<String> {
            self.file(path)
        }
        fn write_text(&self, path: &str, text: &str) -> Result<(), String> {
            self.set_file(path, text);
            Ok(())
        }
        fn exists(&self, path: &str) -> bool {
            self.files.lock().unwrap().contains_key(path)
        }
        fn download(&self, url: &str, dest: &str, sha256: &str) -> BoxFuture<'static, Result<(), String>> {
            self.calls.lock().unwrap().push(vec!["download".into(), url.into(), dest.into(), sha256.into()]);
            let err = self.download_error.lock().unwrap().clone();
            if err.is_none() {
                self.set_file(dest, "zip bytes");
            }
            Box::pin(async move { err.map_or(Ok(()), Err) })
        }
        fn now(&self) -> i64 {
            *self.clock.lock().unwrap()
        }
        fn sleep(&self, ms: u64) -> BoxFuture<'static, ()> {
            *self.clock.lock().unwrap() += ms as i64;
            Box::pin(tokio::task::yield_now())
        }
    }
}
