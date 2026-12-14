//! ONE long-lived PowerShell process that parses scripts for the read-only judge.
//! Port of `powershell-ast-helper.ts` and `powershell-ast-helper-process.ts`.
//!
//! A `powershell.exe` start costs ~0.3 s, so the helper starts on first use and then stays for the
//! server's life. Only a failure (a crash, a hung request, garbage on stdout) ends the child; it is
//! restarted after a growing back-off and only a fixed number of times for the server's life — a
//! refilling budget would keep respawning against a host where PowerShell is broken.
//!
//! Requests are served one at a time (a mutex). Every failure (no PowerShell, a crash, a timeout, a
//! malformed reply) is a failed parse, which the judge turns into `ask`; `parse` never panics and
//! never waits past its deadline. The child exits by itself when its stdin closes, so a PPM that
//! dies without stopping it leaves no PowerShell behind.

use super::{ast::PsParseReply, helper_script::POWERSHELL_AST_HELPER_SCRIPT, PsParser};
use base64::Engine as _;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc, LazyLock, Mutex, MutexGuard, TryLockError,
    },
    time::{Duration, Instant},
};

const LOG_TAG: &str = "[AssistantPowerShellParser]";
const MAX_BACKOFF: Duration = Duration::from_secs(5 * 60);
/// A reply line longer than this is not one the helper would write for a script PPM sends.
const MAX_LINE_BYTES: u64 = 16 * 1024 * 1024;

/// Which PowerShell parses a script. It must be the one that will run the command, or the tree it
/// judges can differ from the one executed (`&&` is a parse error in 5.1 and a chain in 7). Claude
/// Code's PowerShell tool picks, in order, PowerShell 7, PowerShell 7 preview, then Windows
/// PowerShell 5.1 at their install locations; so does this. Elsewhere it is `pwsh` on PATH.
pub(crate) fn find_powershell_executable(
    env: &dyn Fn(&str) -> Option<String>,
    platform: &str,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if platform != "win32" {
        return crate::media_h264::which_in_path("pwsh", None).map(PathBuf::from);
    }
    let non_empty = |key: &str| env(key).filter(|v| !v.is_empty());
    let program_files = non_empty("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into());
    let system_root = non_empty("SystemRoot").or_else(|| non_empty("windir")).unwrap_or_else(|| r"C:\Windows".into());
    let program_files = PathBuf::from(program_files);
    [
        program_files.join("PowerShell").join("7").join("pwsh.exe"),
        program_files.join("PowerShell").join("7-preview").join("pwsh.exe"),
        PathBuf::from(system_root).join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"),
    ]
    .into_iter()
    .find(|path| exists(path))
}

fn host_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

fn find_host_powershell() -> Option<PathBuf> {
    find_powershell_executable(&|key| std::env::var(key).ok(), host_platform(), &|p| p.is_file())
}

/// One request line: a counter id, then the script as base64 of its UTF-16 code units, which
/// carries every character exactly and can hold no newline.
pub(crate) fn encode_ast_request(id: u64, script: &str) -> String {
    format!("{id} {}\n", base64::engine::general_purpose::STANDARD.encode(utf16le(script)))
}

fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// One line of the helper's output as a JSON object, or `None` when it is not one.
pub(crate) fn parse_reply_line(line: &str) -> Option<Value> {
    serde_json::from_str::<Value>(line).ok().filter(Value::is_object)
}

enum LineEvent {
    Line(String),
    Closed(&'static str),
}

/// Reads `stdout` line by line onto the channel; ends with why reading stopped.
fn spawn_reader(stdout: impl Read + Send + 'static, tx: mpsc::Sender<LineEvent>) {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut buf = Vec::new();
            match reader.by_ref().take(MAX_LINE_BYTES + 1).read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(LineEvent::Closed("PowerShell's output closed"));
                    return;
                }
                Ok(_) if buf.len() as u64 > MAX_LINE_BYTES && !buf.ends_with(b"\n") => {
                    let _ = tx.send(LineEvent::Closed("PowerShell wrote an oversized reply"));
                    return;
                }
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    let line = line.trim_end_matches('\n').trim_end_matches('\r');
                    if !line.trim().is_empty() && tx.send(LineEvent::Line(line.to_owned())).is_err() {
                        return;
                    }
                }
            }
        }
    });
}

/// Writes requests to the child's stdin on a thread of its own, so a child that stops reading
/// (paged out, suspended) blocks this thread and never a request waiting on its deadline. The
/// thread ends when the child is torn down (its sender dropped) or a write fails.
fn spawn_writer(mut stdin: ChildStdin) -> Sender<String> {
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for request in rx {
            if stdin.write_all(request.as_bytes()).and_then(|()| stdin.flush()).is_err() {
                return;
            }
        }
    });
    tx
}

/// Whether `line` is the helper's reply to request `id` even though it is not JSON PPM can read:
/// serde_json refuses nesting deeper than 128 levels and a lone surrogate escape, both of which
/// the helper can legitimately write. Such a reply fails that one request (the script asks); it
/// is not garbage, so the helper is not killed for it.
fn is_unreadable_reply_to(line: &str, id: u64) -> bool {
    line.starts_with(&format!("{{\"id\":\"{id}\","))
}

/// A full stderr pipe would block the child; read it, keeping the last 300 characters for logs.
fn spawn_stderr_drain(stderr: impl Read + Send + 'static, tail: Arc<Mutex<String>>) {
    std::thread::spawn(move || {
        let mut stderr = stderr;
        let mut chunk = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut chunk) {
            if n == 0 {
                return;
            }
            let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
            tail.push_str(&String::from_utf8_lossy(&chunk[..n]));
            let excess = tail.chars().count().saturating_sub(300);
            if excess > 0 {
                *tail = tail.chars().skip(excess).collect();
            }
        }
    });
}

struct Running {
    child: Child,
    requests: Sender<String>,
    lines: Receiver<LineEvent>,
    started_at: Instant,
    ready: bool,
    ps_version: String,
    stderr_tail: Arc<Mutex<String>>,
}

#[derive(Default)]
struct State {
    running: Option<Running>,
    restarts: u32,
    disabled: bool,
    next_start_at: Option<Instant>,
    next_id: u64,
}

/// How a helper finds and starts PowerShell; the defaults are the production ones.
pub(crate) struct HelperOptions {
    pub executable: Box<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    /// Extra arguments placed before the helper's own (a test fake's script path).
    pub leading_args: Vec<String>,
    /// How long one script may wait for its tree, queueing and a cold start included.
    pub request_timeout: Duration,
    /// How long a starting helper may take to say it is ready before it is killed.
    pub start_timeout: Duration,
    /// Abnormal exits tolerated for the server's whole life before the helper is given up on.
    pub max_restarts: u32,
    pub backoff_base: Duration,
}

impl Default for HelperOptions {
    fn default() -> Self {
        Self {
            executable: Box::new(find_host_powershell),
            leading_args: Vec::new(),
            request_timeout: Duration::from_millis(1500),
            start_timeout: Duration::from_secs(15),
            max_restarts: 5,
            backoff_base: Duration::from_secs(2),
        }
    }
}

pub(crate) struct PowerShellAstHelper {
    opts: HelperOptions,
    state: Mutex<State>,
}

impl PowerShellAstHelper {
    pub(crate) fn new(opts: HelperOptions) -> Self {
        Self { opts, state: Mutex::new(State { next_id: 1, ..State::default() }) }
    }

    #[cfg(test)]
    pub(crate) fn child_pid(&self) -> Option<u32> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).running.as_ref().map(|r| r.child.id())
    }

    #[cfg(test)]
    pub(crate) fn is_disabled(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).disabled
    }

    /// Stops the child (tests, shutdown). The next parse restarts it.
    pub(crate) fn stop(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = st.running.as_ref() {
            eprintln!("{LOG_TAG} PowerShell parser stopped pid={}", r.child.id());
        }
        teardown(&mut st);
    }

    fn timeout_ms(&self) -> u128 {
        self.opts.request_timeout.as_millis()
    }

    /// The state lock, waited for no later than `deadline`: requests are served one at a time,
    /// and one queued behind others gives up when its own time is spent.
    fn lock_until(&self, deadline: Instant) -> Option<MutexGuard<'_, State>> {
        loop {
            match self.state.try_lock() {
                Ok(guard) => return Some(guard),
                Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
                Err(TryLockError::WouldBlock) if Instant::now() >= deadline => return None,
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    fn parse_blocking(&self, script: &str) -> PsParseReply {
        let deadline = Instant::now() + self.opts.request_timeout;
        let late = || PsParseReply::err(format!("the PowerShell parser did not answer within {} ms", self.timeout_ms()));
        let Some(mut st) = self.lock_until(deadline) else {
            return late();
        };
        if Instant::now() >= deadline {
            return late();
        }
        if st.disabled {
            return PsParseReply::err("the PowerShell parser was given up on after repeated failures");
        }
        if st.running.is_none() {
            if st.next_start_at.is_some_and(|at| Instant::now() < at) {
                return PsParseReply::err("the PowerShell parser is waiting to restart after a failure");
            }
            if let Err(why) = self.start(&mut st) {
                return PsParseReply::err(why);
            }
        }
        if let Err(reply) = self.await_ready(&mut st, deadline) {
            return reply;
        }
        let id = st.next_id;
        st.next_id += 1;
        let running = st.running.as_mut().expect("a ready helper is running");
        if running.requests.send(encode_ast_request(id, script)).is_err() {
            return self.on_failure(&mut st, "writing to PowerShell failed".into());
        }
        loop {
            let running = st.running.as_mut().expect("a request in flight has a helper");
            let remaining = deadline.saturating_duration_since(Instant::now());
            match running.lines.recv_timeout(remaining) {
                Ok(LineEvent::Line(line)) => {
                    let Some(msg) = parse_reply_line(&line) else {
                        if is_unreadable_reply_to(&line, id) {
                            return PsParseReply::err("PowerShell's tree for the script could not be read");
                        }
                        return self.on_failure(&mut st, "PowerShell wrote a line that is not a reply".into());
                    };
                    // A reply to an earlier request that already gave up.
                    if msg.get("id").and_then(Value::as_str) != Some(id.to_string().as_str()) {
                        continue;
                    }
                    return PsParseReply::from_message(&msg, &running.ps_version);
                }
                Ok(LineEvent::Closed(why)) => return self.on_failure(&mut st, why.into()),
                Err(RecvTimeoutError::Disconnected) => return self.on_failure(&mut st, "PowerShell exited".into()),
                Err(RecvTimeoutError::Timeout) => {
                    return self.on_failure(&mut st, format!("a parse took longer than {} ms", self.timeout_ms()));
                }
            }
        }
    }

    /// Waits for a starting child's greeting until `deadline`. A child still starting when this
    /// request's time runs out is left to finish for the next request, unless it has used up its
    /// whole start budget, which counts as a failure.
    fn await_ready(&self, st: &mut State, deadline: Instant) -> Result<(), PsParseReply> {
        loop {
            let running = st.running.as_mut().expect("await_ready runs with a helper");
            if running.ready {
                return Ok(());
            }
            let start_deadline = running.started_at + self.opts.start_timeout;
            let until = deadline.min(start_deadline);
            match running.lines.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(LineEvent::Line(line)) => {
                    let Some(msg) = parse_reply_line(&line) else {
                        return Err(self.on_failure(st, "PowerShell wrote a line that is not a reply".into()));
                    };
                    if msg.get("ready") != Some(&Value::Bool(true)) {
                        return Err(self.on_failure(st, "PowerShell did not greet as the parser".into()));
                    }
                    running.ready = true;
                    running.ps_version = msg.get("ps").and_then(Value::as_str).unwrap_or("").to_owned();
                }
                Ok(LineEvent::Closed(why)) => return Err(self.on_failure(st, why.into())),
                Err(RecvTimeoutError::Disconnected) => return Err(self.on_failure(st, "PowerShell exited".into())),
                Err(RecvTimeoutError::Timeout) => {
                    if Instant::now() >= start_deadline {
                        let why = format!("PowerShell did not start within {} ms", self.opts.start_timeout.as_millis());
                        return Err(self.on_failure(st, why));
                    }
                    return Err(PsParseReply::err(format!(
                        "the PowerShell parser did not answer within {} ms",
                        self.timeout_ms()
                    )));
                }
            }
        }
    }

    /// Starts a child; answers why it could not, after counting a failed spawn as a failure.
    fn start(&self, st: &mut State) -> Result<(), String> {
        let Some(exe) = (self.opts.executable)() else {
            return Err("no PowerShell is installed".into());
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(utf16le(POWERSHELL_AST_HELPER_SCRIPT));
        let mut cmd = Command::new(&exe);
        cmd.args(&self.opts.leading_args)
            .args(["-NoProfile", "-NonInteractive", "-NoLogo", "-EncodedCommand", &encoded])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                self.on_failure(st, format!("PowerShell could not be started: {e}"));
                return Err("PowerShell could not be started".into());
            }
        };
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            self.on_failure(st, "PowerShell's pipes could not be opened".into());
            return Err("PowerShell could not be started".into());
        };
        let (tx, rx) = mpsc::channel();
        spawn_reader(stdout, tx);
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        spawn_stderr_drain(stderr, stderr_tail.clone());
        eprintln!("{LOG_TAG} PowerShell parser started pid={} exe={}", child.id(), exe.display());
        st.running = Some(Running {
            child,
            requests: spawn_writer(stdin),
            lines: rx,
            started_at: Instant::now(),
            ready: false,
            ps_version: String::new(),
            stderr_tail,
        });
        Ok(())
    }

    /// A crash, hang or garbage: kill, and hold off the next start. Answers the failed parse.
    fn on_failure(&self, st: &mut State, reason: String) -> PsParseReply {
        st.restarts += 1;
        let (pid, stderr) = match st.running.as_ref() {
            Some(r) => {
                let tail = r.stderr_tail.lock().unwrap_or_else(|e| e.into_inner()).split_whitespace().collect::<Vec<_>>().join(" ");
                (r.child.id().to_string(), tail)
            }
            None => ("?".into(), String::new()),
        };
        let suffix = if stderr.is_empty() { String::new() } else { format!(": {stderr}") };
        eprintln!(
            "{LOG_TAG} PowerShell parser failed: {reason} pid={pid} failures={}/{}{suffix}",
            st.restarts, self.opts.max_restarts
        );
        teardown(st);
        if st.restarts >= self.opts.max_restarts {
            st.disabled = true;
            eprintln!("{LOG_TAG} PowerShell parser given up after {} failures; PowerShell commands will ask", st.restarts);
        } else {
            let backoff = self.opts.backoff_base.saturating_mul(1u32 << (st.restarts - 1).min(20)).min(MAX_BACKOFF);
            st.next_start_at = Some(Instant::now() + backoff);
        }
        PsParseReply::Err(reason)
    }
}

fn teardown(st: &mut State) {
    if let Some(mut running) = st.running.take() {
        let _ = running.child.kill();
        // Reaped off the request path: a killed process is gone at once, but `wait` still blocks
        // until the OS has finished with it.
        std::thread::spawn(move || {
            let _ = running.child.wait();
        });
    }
}

impl PsParser for PowerShellAstHelper {
    fn parse(&self, script: &str) -> PsParseReply {
        self.parse_blocking(script)
    }
}

static SHARED: LazyLock<PowerShellAstHelper> = LazyLock::new(|| PowerShellAstHelper::new(HelperOptions::default()));

/// The process-wide helper every live classification shares.
pub(crate) fn shared_powershell_helper() -> &'static PowerShellAstHelper {
    &SHARED
}
