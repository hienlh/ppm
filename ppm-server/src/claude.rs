use crate::accounts::CliLogin;
use serde_json::{json, Value};
use std::{collections::{HashMap, HashSet, VecDeque}, io, path::Path, process::Stdio, sync::{Arc, Mutex}};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader},
    process::{Child, Command},
    sync::{oneshot, watch},
};
use crate::provider_input::ProviderInput;
use std::time::Duration;

/// How long a handshake may take: the SDK's default `initializeTimeoutMs`, 60000 ms
/// (`var dS=60000` in @anthropic-ai/claude-agent-sdk 0.3.322 `sdk.mjs`; `sdk.d.ts` 2944-2947 and 10131-10139).
/// Time in which the CLI reports a startup hook running is not counted, up to [`STARTUP_HOOKS_ALLOWANCE`].
pub(crate) const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(60);
/// The most time, in all, that a running startup hook keeps off the handshake's clock: the SDK's `PJ=600000`
/// (`IJ=PJ`, class `xk` in `sdk.mjs`). Once it is used up, time counts again against what is left of the 60 s.
pub(crate) const STARTUP_HOOKS_ALLOWANCE: Duration = Duration::from_secs(600);
/// The hooks whose running time is not counted (`uS=["SessionStart","Setup"]`); the CLI always reports them,
/// `--include-hook-events` or not (`sdk.d.ts` `includeHookEvents`).
const STARTUP_HOOK_EVENTS: [&str; 2] = ["SessionStart", "Setup"];
/// How many hook ids are followed by id (`t8e=64`); more are counted without one.
const STARTUP_HOOKS_FOLLOWED_MAX: usize = 64;
/// The most frames the CLI may write before it answers a handshake, kept for the turn loop.
const EARLY_FRAMES_MAX: usize = 1000;
/// The most bytes those frames may hold, counted as the CLI wrote them.
const EARLY_BYTES_MAX: usize = 8 * 1024 * 1024;
/// How much of the CLI's own refusal text is passed on (characters), after its secrets are taken out.
const REFUSAL_MAX_CHARS: usize = 300;

/// How much of the end of a CLI's stderr is kept for the reason it gives when it goes.
const STDERR_TAIL_BYTES: usize = 4096;
/// How long the last of a gone CLI's stderr is waited for: a process it started may hold the pipe open for good.
const STDERR_END_WAIT: Duration = Duration::from_secs(1);
/// How long a CLI that would not take a write is given to show that it has gone.
const EXIT_WAIT: Duration = Duration::from_secs(2);
/// The oldest Claude Code that ran with every flag PPM passes: `--thinking-display` decides (2.1.92 refuses it, 2.1.94
/// runs; npm builds on Linux, 2026-12-23).
const MIN_CLI_VERSION: &str = "2.1.94";
/// How long a CLI is given to say its version after it has refused a flag.
const VERSION_WAIT: Duration = Duration::from_secs(3);

/// The CLI's line for a flag it does not know.
pub(crate) fn refused_an_option(line: &str) -> bool {
    line.starts_with("error: unknown option")
}

/// The second line a CLI adds under that one when it knows a flag like it, which is no reason by itself.
pub(crate) fn is_suggestion(line: &str) -> bool {
    line.starts_with("(Did you mean")
}

/// What to add to the reason of a CLI that refused one of PPM's flags. Its version is asked once, by a task of its
/// own, so a wait that is dropped neither loses the question nor asks it again.
#[derive(Default)]
struct UpdateHint {
    asking: Option<tokio::task::JoinHandle<Option<String>>>,
    said: Option<Option<String>>,
}

impl UpdateHint {
    async fn add(&mut self, reason: String, cli: &Path) -> String {
        if self.said.is_none() {
            let asking = self.asking.get_or_insert_with(|| tokio::spawn(cli_version(cli.to_path_buf())));
            let version = asking.await.ok().flatten();
            log_warn!("claude", "{} refused one of PPM's flags (version {})", cli.display(), version.as_deref().unwrap_or("unknown"));
            self.said = Some(update_hint(version.as_deref()));
        }
        match self.said.iter().flatten().next() {
            Some(hint) => format!("{reason}. {hint}"),
            None => reason,
        }
    }
}

/// The number `<cli> --version` starts with, or `None` when it gives none within [`VERSION_WAIT`].
async fn cli_version(cli: std::path::PathBuf) -> Option<String> {
    let asked = tokio::task::spawn_blocking(move || crate::codex::cli::version(&cli));
    let said = tokio::time::timeout(VERSION_WAIT, asked).await.ok()?.ok()?;
    let first = said.split_whitespace().next()?;
    let parts: Vec<_> = first.split('.').collect();
    (parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))).then(|| first.to_owned())
}

/// Nothing for a CLI that is new enough: it refused the flag for another reason.
fn update_hint(version: Option<&str>) -> Option<String> {
    match version {
        Some(v) if crate::ops::upgrade::compare_semver(v, MIN_CLI_VERSION) >= 0 => None,
        Some(v) => Some(format!("Claude Code on this machine is version {v}, PPM needs at least {MIN_CLI_VERSION}: run `claude update`.")),
        None => Some(format!("Claude Code on this machine is too old for PPM (needs {MIN_CLI_VERSION} or newer): run `claude update`.")),
    }
}

/// The last [`STDERR_TAIL_BYTES`] of a CLI's stderr, as bytes so that a chunk's edge never breaks a character.
#[derive(Default)]
struct Tail {
    bytes: Vec<u8>,
    /// Something before `bytes` was dropped.
    cut: bool,
}

impl Tail {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if let Some(over) = self.bytes.len().checked_sub(STDERR_TAIL_BYTES).filter(|over| *over > 0) {
            self.bytes.drain(..over);
            self.cut = true;
        }
    }

    /// The tail as text without colour codes. A cut tail also loses the half line it starts in (half word, when it is
    /// all one line): a secret cut in two no longer has what redaction knows it by.
    fn text(&self) -> String {
        let after = |at: Option<usize>| at.map_or(&[][..], |at| &self.bytes[at + 1..]);
        let mut kept = &self.bytes[..];
        if self.cut {
            kept = after(self.bytes.iter().position(|b| *b == b'\n'));
            if kept.iter().all(u8::is_ascii_whitespace) {
                let start = self.bytes.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(self.bytes.len());
                kept = after(self.bytes[start..].iter().position(u8::is_ascii_whitespace).map(|at| start + at));
            }
        }
        crate::chat::background_wake::strip_ansi(&String::from_utf8_lossy(kept))
    }
}

/// A CLI's stderr, read all the time so that writing to it never blocks the CLI, and to its end even after the
/// connection has gone, so that a process still holding it is not broken by a closed pipe.
struct StderrTail {
    tail: Arc<Mutex<Tail>>,
    /// Closed by the reading task when the pipe ends.
    ended: watch::Receiver<()>,
    /// PPM ended this CLI itself, so what it wrote is no reason for anything.
    stopped: bool,
    warned: bool,
    /// The CLI that was started, and whether it went refusing one of the flags.
    cli: std::path::PathBuf,
    refused: bool,
}

impl StderrTail {
    fn follow(mut stderr: impl AsyncRead + Unpin + Send + 'static, cli: &Path) -> Self {
        let tail: Arc<Mutex<Tail>> = Default::default();
        let (open, ended) = watch::channel(());
        let kept = tail.clone();
        tokio::spawn(async move {
            let _open = open;
            let mut chunk = [0; 4096];
            while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
                kept.lock().unwrap().push(&chunk[..read]);
            }
        });
        Self { tail, ended, stopped: false, warned: false, cli: cli.to_path_buf(), refused: false }
    }

    /// `said` (how the CLI went) with its last stderr line after it, the secrets taken out; the whole tail goes to
    /// ppm.log, once. May be dropped midway and called again.
    async fn explain(&mut self, said: String, pid: Option<u32>, failed: bool) -> String {
        if self.stopped {
            return said;
        }
        let _ = tokio::time::timeout(STDERR_END_WAIT, self.ended.changed()).await;
        let clean = crate::logs::redact::redact_secrets_only(&self.tail.lock().unwrap().text());
        let line = clean.split(['\n', '\r']).map(str::trim).rfind(|line| !line.is_empty() && !is_suggestion(line)).map(refusal_text);
        self.refused = failed && line.as_deref().is_some_and(refused_an_option);
        if !self.warned && (failed || line.is_some()) {
            self.warned = true;
            let whole = clean.split_whitespace().collect::<Vec<_>>().join(" ");
            log_warn!("claude", "{said} (pid {}); stderr: {whole}", pid.unwrap_or(0));
        }
        crate::claude_host::with_last_stderr(said, line.as_deref())
    }
}

/// The CLI's refusal as PPM passes it on to a chat, a schedule's log, a notification or the database:
/// on one line, its secrets taken out (TS `log-redact.ts` rules) and then capped, so a cut never leaves half a secret.
pub(crate) fn refusal_text(raw: &str) -> String {
    let one_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean = crate::logs::redact::redact_secrets_only(&one_line);
    match clean.char_indices().nth(REFUSAL_MAX_CHARS) {
        Some((at, _)) => format!("{}…", &clean[..at]),
        None => clean,
    }
}

/// The handshake's clock, as the SDK keeps it (class `xk` in `sdk.mjs`): a `system`/`hook_started` frame for a
/// SessionStart or Setup hook stops it, while the allowance lasts, until the matching `system`/`hook_response`
/// (same `hook_id`) has arrived for every hook it stopped for. A silent CLI, or one writing anything else, runs it.
struct InitClock {
    limit: Duration,
    counted_left: Duration,
    uncounted_left: Duration,
    uncounted: Duration,
    counting: bool,
    since: tokio::time::Instant,
    followed: HashSet<String>,
    unfollowed_open: usize,
}

impl InitClock {
    fn new(limit: Duration, hooks_allowance: Duration) -> Self {
        Self {
            limit,
            counted_left: limit,
            uncounted_left: hooks_allowance,
            uncounted: Duration::ZERO,
            counting: true,
            since: tokio::time::Instant::now(),
            followed: HashSet::new(),
            unfollowed_open: 0,
        }
    }

    /// Books the time since the last frame: uncounted while a hook runs and the allowance lasts, counted otherwise.
    fn settle(&mut self) {
        let now = tokio::time::Instant::now();
        let mut elapsed = now.saturating_duration_since(self.since);
        self.since = now;
        if !self.counting {
            let free = elapsed.min(self.uncounted_left);
            self.uncounted_left -= free;
            self.uncounted += free;
            elapsed -= free;
            self.counting = self.uncounted_left.is_zero();
        }
        self.counted_left = self.counted_left.saturating_sub(elapsed);
    }

    /// When the handshake runs out of time if no other frame arrives first.
    fn expires_at(&self) -> tokio::time::Instant {
        let paused = if self.counting { Duration::ZERO } else { self.uncounted_left };
        self.since + paused + self.counted_left
    }

    /// Whether the handshake is out of time, checked on every frame after [`Self::settle`]: a frame already waiting
    /// in the pipe is handed over by `timeout_at` past its deadline, so the deadline alone never ends a CLI that
    /// keeps writing.
    fn spent(&self) -> bool {
        self.counting && self.counted_left.is_zero()
    }

    /// Follows the startup hooks a frame reports; call [`Self::settle`] first.
    fn note(&mut self, frame: &Value) {
        if frame["type"] != "system" {
            return;
        }
        let startup = frame["hook_event"].as_str().is_some_and(|event| STARTUP_HOOK_EVENTS.contains(&event));
        let id = match &frame["hook_id"] {
            Value::String(id) => id.clone(),
            other => other.to_string(),
        };
        match frame["subtype"].as_str() {
            Some("hook_started") => {
                if !startup || self.followed.contains(&id) {
                    return;
                }
                if self.followed.len() < STARTUP_HOOKS_FOLLOWED_MAX {
                    self.followed.insert(id);
                } else {
                    self.unfollowed_open += 1;
                }
                if !self.uncounted_left.is_zero() {
                    self.counting = false;
                }
            }
            Some("hook_response") => {
                if !self.followed.remove(&id) {
                    if self.unfollowed_open == 0 || !startup {
                        return;
                    }
                    self.unfollowed_open -= 1;
                }
                self.counting = (self.followed.is_empty() && self.unfollowed_open == 0) || self.uncounted_left.is_zero();
            }
            _ => {}
        }
    }

    fn expired(&mut self) -> io::Error {
        self.settle();
        let mut message = format!("Claude did not answer the initialization handshake within {:?}", self.limit);
        if !self.uncounted.is_zero() {
            message.push_str(&format!(
                "; not counted: {:?} in which Claude reported a SessionStart or Setup hook running",
                self.uncounted
            ));
        }
        io::Error::new(io::ErrorKind::TimedOut, message)
    }
}

/// What runs behind a connection: the CLI as a child of ours, or a query on the SDK host (`ai.claude_sdk_host`).
enum Proc {
    Cli {
        child: Child,
        stderr: StderrTail,
        /// Kept from the spawn: a child that has been waited for no longer says its own.
        pid: Option<u32>,
        #[cfg(windows)]
        tree: crate::win_proc_tree::CliProcessTree,
    },
    Host(crate::claude_host::HostLink),
}

/// `--system-prompt <text>` and `--append-system-prompt <text>` as `--…-file <path>`, the text written to a file of its
/// own in `dir` (the user's temporary folder, private to the account on Windows). The files must outlive the CLI's
/// start; the caller keeps them. Every other argument is passed as it is.
fn prompts_as_files(args: &[&str], dir: &Path) -> io::Result<(Vec<String>, Vec<tempfile::NamedTempFile>)> {
    use std::io::Write as _;
    let mut out = Vec::with_capacity(args.len());
    let mut files = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if matches!(*arg, "--system-prompt" | "--append-system-prompt") {
            if let Some(text) = it.next() {
                let mut file = tempfile::Builder::new().prefix("ppm-prompt-").suffix(".txt").tempfile_in(dir)?;
                file.write_all(text.as_bytes())?;
                file.flush()?;
                out.push(format!("{arg}-file"));
                out.push(file.path().to_string_lossy().into_owned());
                files.push(file);
                continue;
            }
        }
        out.push((*arg).to_owned());
    }
    Ok((out, files))
}

/// Newline-delimited JSON on the pinned Claude CLI's stdio transport. Through the SDK host the same frames are
/// carried by `claude_host`, which turns them into host ops and the host's events back into the CLI's frames.
pub struct Connection {
    proc: Proc,
    input: ProviderInput,
    output: BufReader<Box<dyn AsyncRead + Send + Sync + Unpin>>,
    partial_frame: Vec<u8>,
    /// Frames the CLI wrote before it answered a handshake, handed to the next `receive` calls in order.
    early: VecDeque<Value>,
    /// The ids of the messages PPM wrote to this CLI. It announces each of them, and any other session's, by id.
    sent: std::sync::Mutex<std::collections::HashSet<String>>,
    /// The size of the frame `receive_frame` last parsed, as the CLI wrote it.
    last_frame_len: usize,
    /// Control requests PPM itself sent outside the turn (`/btw`, `/context-usage`), answered by id as frames are read.
    /// Closed, failing every waiter, when the output ends or the connection is dropped.
    router: RouterCloser,
    /// A chat's shell-change tracker (`file_changes/shell.rs`): sees each shell call's PreToolUse request as it is read
    /// and takes the call's snapshot just before the answer that lets it run is written.
    shell: Option<std::sync::Arc<crate::basic::file_changes::shell::ShellCapture>>,
    /// The system prompts handed to the CLI as files (`prompts_as_files`), removed when the connection goes.
    prompt_files: Vec<tempfile::NamedTempFile>,
    update: UpdateHint,
}

#[derive(Default)]
struct Waiters {
    pending: HashMap<String, oneshot::Sender<Value>>,
    /// The CLI's output ended or its connection went: no answer can come any more.
    closed: bool,
}

/// Who is waiting for which `control_response`. Whoever reads the CLI's output hands each answer over (`receive`).
#[derive(Clone, Default)]
pub(crate) struct ControlRouter(Arc<Mutex<Waiters>>);

impl ControlRouter {
    /// Registers a waiter, unless nothing can answer it any more.
    fn wait(&self, id: &str) -> Option<oneshot::Receiver<Value>> {
        let mut waiters = self.0.lock().unwrap();
        if waiters.closed {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        waiters.pending.insert(id.to_owned(), tx);
        Some(rx)
    }
    fn forget(&self, id: &str) {
        self.0.lock().unwrap().pending.remove(id);
    }
    fn take(&self, id: &str) -> Option<oneshot::Sender<Value>> {
        self.0.lock().unwrap().pending.remove(id)
    }
    /// Fails every waiter (their senders are dropped) and refuses new ones.
    fn close(&self) {
        let mut waiters = self.0.lock().unwrap();
        waiters.closed = true;
        waiters.pending.clear();
    }
}

/// Closes the router when its connection goes, however it goes.
#[derive(Default)]
struct RouterCloser(ControlRouter);

impl Drop for RouterCloser {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Sends control requests to a live CLI from outside the loop that reads its output: the SDK's `query.request`.
#[derive(Clone)]
pub(crate) struct Controller {
    input: ProviderInput,
    router: ControlRouter,
}

impl Controller {
    /// One control request, answered with its `response` or the CLI's `error`. `cancel_on_drop` sends
    /// `control_cancel_request` when the caller gives up first (the SDK does so for an aborted request).
    pub(crate) async fn request(&self, request: Value, cancel_on_drop: bool) -> io::Result<Value> {
        let closed = || io::Error::new(io::ErrorKind::UnexpectedEof, "Claude closed its output");
        let id = uuid::Uuid::new_v4().to_string();
        let rx = self.router.wait(&id).ok_or_else(closed)?;
        /// Forgets the waiter if the caller gives up, and then tells the CLI, once the request itself is written.
        struct Waiting<'a> {
            owner: &'a Controller,
            id: String,
            cancel: bool,
            /// The request's write, owned by a task so a caller giving up never cuts a frame in half.
            write: Option<tokio::task::JoinHandle<io::Result<()>>>,
            sent: bool,
            done: bool,
        }
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                if self.done {
                    return;
                }
                self.owner.router.forget(&self.id);
                if !self.cancel {
                    return;
                }
                let (write, sent) = (self.write.take(), self.sent);
                let cancel = self.owner.input.send_owned(&json!({"type":"control_cancel_request","request_id":self.id}));
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    rt.spawn(async move {
                        let written = match write {
                            Some(write) => matches!(write.await, Ok(Ok(()))),
                            None => sent,
                        };
                        if written {
                            let _ = cancel.await;
                        }
                    });
                }
            }
        }
        let write = tokio::spawn(self.input.send_owned(&json!({"type":"control_request","request_id":id,"request":request})));
        let mut waiting = Waiting { owner: self, id, cancel: cancel_on_drop, write: Some(write), sent: false, done: false };
        let mut rx = rx;
        // The answer is watched while the request is still being written: a CLI whose output ended fails the request at
        // once, even when its input is stuck full, and the write task goes on owning the frame.
        let answer = loop {
            tokio::select! {
                written = async { waiting.write.as_mut().expect("polled only while writing").await }, if waiting.write.is_some() => {
                    waiting.write = None;
                    let failed = match written {
                        Ok(Ok(())) => {
                            waiting.sent = true;
                            continue;
                        }
                        Ok(Err(e)) => e,
                        Err(e) => io::Error::other(e),
                    };
                    waiting.done = true;
                    waiting.owner.router.forget(&waiting.id);
                    return Err(failed);
                }
                answer = &mut rx => break answer,
            }
        };
        waiting.done = true;
        let response = answer.map_err(|_| closed())?;
        if response["subtype"] == "error" {
            return Err(io::Error::other(response["error"].as_str().unwrap_or("Claude refused the request").to_owned()));
        }
        Ok(response["response"].clone())
    }
}

/// Lets `claude -p` continue a session another account started (see `strip_claude_child_env`).
pub(crate) const ACCOUNT_SWITCH_ENV: (&str, &str) = ("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG", "1");

/// Strip host environment variables that alter the Claude CLI's built-in tool set or ripgrep search
/// scope (`claudeChildBaseEnv` in TS `src/providers/claude-agent-sdk.ts`, commit `c56cd8679`).
///
/// - `EMBEDDED_SEARCH_TOOLS`: Claude CLI 2.1.322 removes native `Grep`/`Glob` when set unless
///   listed in `--allowedTools`, which Assistant and design chats never list. Strip for every chat.
/// - `RIPGREP_CONFIG_PATH`: stripped for Assistant sessions so a user's ripgrep config cannot
///   enable `--follow` inside Assistant `Glob`/`Grep` (when PATH ripgrep or another CLI runs).
///
/// And one entry is set: `CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1` (`ACCOUNT_SWITCH_ENV`). From 2.1.341 `claude -p`
/// stops before continuing a session another account or API key started; PPM resumes a chat on whichever account
/// has room, so that stop would end the turn whenever the account changed.
pub(crate) fn strip_claude_child_env(command: &mut Command, assistant_isolated: bool) {
    command.env_remove("EMBEDDED_SEARCH_TOOLS");
    // A chat token in the server's own environment is never handed on; a chat's CLI is given its own after this.
    command.env_remove(crate::chat_cli_token::ENV);
    command.env(ACCOUNT_SWITCH_ENV.0, ACCOUNT_SWITCH_ENV.1);
    if assistant_isolated {
        command.env_remove("RIPGREP_CONFIG_PATH");
    }
}

impl Connection {
    pub fn spawn(cli: &Path, cwd: &Path, login: &CliLogin, args: &[&str]) -> io::Result<Self> {
        Self::spawn_with_options(cli, cwd, login, args, false)
    }

    pub fn spawn_with_options(
        cli: &Path,
        cwd: &Path,
        login: &CliLogin,
        args: &[&str],
        assistant_isolated: bool,
    ) -> io::Result<Self> {
        Self::spawn_with_env(cli, cwd, login, args, assistant_isolated, &[])
    }

    pub fn spawn_with_env(
        cli: &Path,
        cwd: &Path,
        login: &CliLogin,
        args: &[&str],
        assistant_isolated: bool,
        extra_env: &[(&str, String)],
    ) -> io::Result<Self> {
        let mut command = Command::new(cli);
        strip_claude_child_env(&mut command, assistant_isolated);
        if let Some(token)=&login.token{
            command.env_remove("ANTHROPIC_AUTH_TOKEN").env_remove("ANTHROPIC_API_KEY").env_remove("CLAUDE_CODE_OAUTH_TOKEN");
            command.env(if token.starts_with("sk-ant-oat"){"CLAUDE_CODE_OAUTH_TOKEN"}else{"ANTHROPIC_API_KEY"},token);
        }
        if let Some(dir) = &login.config_dir {
            command.env("CLAUDE_CONFIG_DIR", dir);
        }
        let session_id = crate::chat_session_processes::chat_session_id_from_args(args);
        crate::chat_session_processes::apply_cli_env(&mut command, session_id);
        for (k, v) in extra_env {
            command.env(k, v);
        }
        // Windows refuses a command line over 32,767 characters ("The filename or extension is too long", os error
        // 206), and the PPM Assistant's instructions alone pass that: every Assistant turn, Telegram's included, failed
        // at spawn. The prompts go to the CLI as files there instead.
        let (args, prompt_files) = if cfg!(windows) {
            prompts_as_files(args, &std::env::temp_dir())?
        } else {
            (args.iter().map(|a| (*a).to_owned()).collect(), Vec::new())
        };
        let mut child = command
            .args([
                "-p",
                "--verbose",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--permission-prompt-tool",
                "stdio",
            ])
            .args(&args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        #[cfg(windows)]
        let tree = crate::win_proc_tree::CliProcessTree::attach(child.id());
        let input = ProviderInput::new(child.stdin.take().expect("piped stdin"));
        let output: Box<dyn AsyncRead + Send + Sync + Unpin> = Box::new(child.stdout.take().expect("piped stdout"));
        let stderr = StderrTail::follow(child.stderr.take().expect("piped stderr"), cli);
        let pid = child.id();
        let mut conn = Self::with(Proc::Cli { child, stderr, pid, #[cfg(windows)] tree }, input, output);
        conn.prompt_files = prompt_files;
        Ok(conn)
    }

    fn with(proc: Proc, input: ProviderInput, output: Box<dyn AsyncRead + Send + Sync + Unpin>) -> Self {
        Self {
            proc,
            input,
            output: BufReader::new(output),
            partial_frame: Vec::new(),
            early: VecDeque::new(),
            sent: Default::default(),
            last_frame_len: 0,
            router: RouterCloser::default(),
            shell: None,
            prompt_files: Vec::new(),
            update: UpdateHint::default(),
        }
    }

    /// Brackets this chat's shell calls for its review from now on (`shell-change-tracker.ts`).
    pub(crate) fn track_shell(&mut self, capture: crate::basic::file_changes::shell::ShellCapture) {
        self.shell = Some(std::sync::Arc::new(capture));
    }

    /// A chat's CLI as a query on the SDK host (`query.open` with TS's options), its frames carried as the CLI's.
    /// Boxed, so the turn's own (very large) future does not carry this one's state.
    pub(crate) fn open_host(open: crate::claude_host::Open) -> std::pin::Pin<Box<dyn std::future::Future<Output = io::Result<Self>> + Send>> {
        Box::pin(async move {
            let (link, input, output) = crate::claude_host::open(open).await?;
            Ok(Self::from_host(link, input, output))
        })
    }

    pub(crate) fn from_host(link: crate::claude_host::HostLink, input: tokio::io::DuplexStream, output: tokio::io::DuplexStream) -> Self {
        Self::with(Proc::Host(link), ProviderInput::new(input), Box::new(output))
    }

    pub fn pid(&self) -> Option<u32> {
        match &self.proc {
            Proc::Cli { child, .. } => child.id(),
            Proc::Host(link) => link.pid(),
        }
    }

    /// The CLI runs through the SDK host (`ai.claude_sdk_host` on): its turns are named by the `UserPromptSubmit`
    /// hook, as TS names them (`chat/prompt_turn_binder.rs`).
    pub fn through_host(&self) -> bool {
        matches!(self.proc, Proc::Host(_))
    }

    /// Whether PPM wrote the message the CLI calls `uuid`. One it did not write came from another Claude Code session on
    /// this machine (`SendMessage`), over the CLI's own socket. The CLI announces no id for a message sent without one
    /// (measured on 2.1.354), so a retry (`retry_frame`) never looks like somebody else's.
    pub(crate) fn wrote(&self, uuid: &str) -> bool {
        self.sent.lock().unwrap().contains(uuid)
    }

    fn note_sent(&self, frame: &Value) {
        if let Some(uuid) = frame["uuid"].as_str().filter(|_| frame["type"] == "user") {
            self.sent.lock().unwrap().insert(uuid.to_owned());
        }
    }

    /// Hands `frame` to the next `receive` again: read by a caller that is not the one to act on it.
    pub(crate) fn unread(&mut self, frame: Value) {
        self.early.push_front(frame);
    }

    pub async fn send(&mut self, frame: &Value) -> io::Result<()> {
        self.note_sent(frame);
        if let Some(snapshot) = self.shell.as_ref().and_then(|s| s.before_send(frame)) {
            snapshot.await;
        }
        match self.input.send(frame).await {
            Ok(()) => Ok(()),
            Err(e) => Err(self.write_failed(e).await),
        }
    }

    /// A write the CLI would not take. One that has gone, or is going, says why, as the end of its output would;
    /// one still running keeps the write's own error.
    async fn write_failed(&mut self, error: io::Error) -> io::Error {
        if error.kind() != io::ErrorKind::NotConnected {
            if let Proc::Cli { child, .. } = &mut self.proc {
                if tokio::time::timeout(EXIT_WAIT, child.wait()).await.is_ok() {
                    return self.output_ended().await;
                }
            }
        }
        error
    }

    /// Ends the input and keeps reading: a warm one-shot's prompt is its only message (`claude-one-shot-spare.ts`,
    /// whose generator returns after it).
    pub(crate) async fn end_input(&mut self) {
        self.input.close().await;
    }

    /// The CLI behind this connection is known to have ended. Only a query on the host reports it before a read.
    pub(crate) fn has_ended(&self) -> bool {
        match &self.proc {
            Proc::Host(link) => link.has_ended(),
            Proc::Cli { .. } => false,
        }
    }

    /// `send` as an owned future: a task that runs it finishes the write and the flush whoever started it.
    pub(crate) fn send_owned(&self, frame: &Value) -> impl std::future::Future<Output = io::Result<()>> + Send + 'static {
        self.note_sent(frame);
        let snapshot = self.shell.as_ref().and_then(|s| s.before_send(frame));
        let write = self.input.send_owned(frame);
        async move {
            if let Some(snapshot) = snapshot {
                snapshot.await;
            }
            write.await
        }
    }

    /// A handle that sends control requests to this CLI while its output is read elsewhere.
    pub(crate) fn controller(&self) -> Controller {
        Controller { input: self.input.clone(), router: self.router.0.clone() }
    }

    /// The next frame, after handing any answer to a `Controller` request to its waiter.
    pub async fn receive(&mut self) -> io::Result<Value> {
        let frame = match self.early.pop_front() {
            Some(frame) => frame,
            None => self.receive_routed().await?,
        };
        if let Some(shell) = &self.shell {
            shell.saw(&frame);
        }
        Ok(frame)
    }

    /// The next frame read from the CLI, after handing any answer to a `Controller` request to its waiter.
    async fn receive_routed(&mut self) -> io::Result<Value> {
        loop {
            let frame = match self.receive_frame().await {
                Ok(frame) => frame,
                Err(e) => {
                    // The output ended or broke: nothing will answer a waiter any more. A line that is not JSON is
                    // not the end, and the next read goes on after it.
                    if e.kind() != io::ErrorKind::InvalidData || !e.get_ref().is_some_and(|inner| inner.is::<serde_json::Error>()) {
                        self.router.0.close();
                    }
                    return Err(e);
                }
            };
            if frame["type"] == "control_response" {
                let waiter = frame["response"]["request_id"].as_str().and_then(|id| self.router.0.take(id));
                if let Some(waiter) = waiter {
                    let _ = waiter.send(frame["response"].clone());
                    continue;
                }
            }
            return Ok(frame);
        }
    }

    /// The error for the end of the output, saying how the CLI went when that is known: its exit code or signal and
    /// last stderr line, or why the SDK host stopped. Whether PPM itself ended it is `ended_on_purpose`.
    async fn output_ended(&mut self) -> io::Error {
        // With it, the CLI that refused one of PPM's flags, when that is why it went.
        let mut refused = None;
        let mut said = match &mut self.proc {
            Proc::Host(link) => match link.end_reason().await {
                Some(Err(message)) => {
                    refused = link.refused.load(std::sync::atomic::Ordering::SeqCst).then(|| link.cli.clone());
                    Some(message)
                }
                Some(Ok(())) => Some("Claude exited (exit 0) while its output was still being read".to_owned()),
                None => None,
            },
            Proc::Cli { child, stderr, pid, .. } => {
                let status = tokio::time::timeout(EXIT_WAIT, child.wait()).await.ok().and_then(Result::ok);
                let said = status.map_or_else(|| "Claude closed its output".to_owned(), describe_exit);
                let said = stderr.explain(said, *pid, !status.is_some_and(|status| status.success())).await;
                refused = stderr.refused.then(|| stderr.cli.clone());
                Some(said)
            }
        };
        if let Some(cli) = refused {
            if let Some(reason) = said.take() {
                said = Some(self.update.add(reason, &cli).await);
            }
        }
        io::Error::new(io::ErrorKind::UnexpectedEof, said.unwrap_or_else(|| "Claude closed its output".to_owned()))
    }

    /// The CLI's output ended because PPM ended the SDK host on purpose (an idle recycle, the server's shutdown), not
    /// because anything failed. Only meaningful after `receive` returned the end of the output.
    pub fn ended_on_purpose(&self) -> bool {
        matches!(&self.proc, Proc::Host(link) if link.ended_on_purpose())
    }

    async fn receive_frame(&mut self) -> io::Result<Value> {
        let bytes = &mut self.partial_frame;
        loop {
            let chunk = self.output.fill_buf().await?;
            if chunk.is_empty() {
                return Err(self.output_ended().await);
            }
            let newline = chunk.iter().position(|b| *b == b'\n');
            let count = newline.unwrap_or(chunk.len());
            if bytes.len() + count > 50 * 1024 * 1024 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Claude frame exceeded 50 MiB",
                ));
            }
            bytes.extend_from_slice(&chunk[..count]);
            self.output.consume(count + usize::from(newline.is_some()));
            if newline.is_some() {
                let result = serde_json::from_slice(bytes);
                self.last_frame_len = bytes.len();
                bytes.clear();
                return Ok(result?);
            }
        }
    }

    pub async fn initialize(&mut self) -> io::Result<Value> {
        self.initialize_with(json!({"subtype":"initialize"})).await
    }

    pub async fn initialize_with(&mut self, request:Value) -> io::Result<Value> {
        self.initialize_within(request, INITIALIZE_TIMEOUT, STARTUP_HOOKS_ALLOWANCE).await
    }

    /// The handshake, all of it (the write and every frame read until the answer) within `limit`, not counting
    /// up to `hooks_allowance` of time in which the CLI reports a startup hook running ([`InitClock`]).
    pub(crate) async fn initialize_within(
        &mut self,
        request: Value,
        limit: Duration,
        hooks_allowance: Duration,
    ) -> io::Result<Value> {
        let mut clock = InitClock::new(limit, hooks_allowance);
        let id = uuid::Uuid::new_v4().to_string();
        let hello = json!({"type":"control_request","request_id":id,"request":request});
        match tokio::time::timeout_at(clock.expires_at(), self.send(&hello)).await {
            Ok(sent) => sent?,
            Err(_) => return Err(clock.expired()),
        }
        // The answer is matched by its request id, as the SDK does (`pendingControlResponses`): a CLI resuming a chat
        // may first write a title change or orphaned tasks' notices, which the turn loop still gets, in order.
        // The wire length of each frame this handshake kept, in the order they sit at the end of `early`.
        let (mut lens, mut bytes) = (VecDeque::<usize>::new(), 0usize);
        loop {
            let frame = match tokio::time::timeout_at(clock.expires_at(), self.receive_routed()).await {
                Ok(frame) => frame?,
                Err(_) => return Err(clock.expired()),
            };
            clock.settle();
            if clock.spent() {
                return Err(clock.expired());
            }
            clock.note(&frame);
            let response = &frame["response"];
            if frame["type"] != "control_response" {
                if frame["type"] == "system" && frame["subtype"] == "hook_progress" {
                    // Only the newest unread progress of a hook is kept, as the SDK does (`dropUnreadHookProgress`),
                    // so a long startup hook's output does not fill the cap below.
                    let held = self.early.len() - lens.len();
                    let same = |kept: &Value| {
                        kept["type"] == "system" && kept["subtype"] == "hook_progress" && kept["hook_id"] == frame["hook_id"]
                    };
                    if let Some(at) = self.early.iter().skip(held).rposition(same) {
                        self.early.remove(held + at);
                        bytes -= lens.remove(at).expect("one length per kept frame");
                    }
                }
                lens.push_back(self.last_frame_len);
                bytes += self.last_frame_len;
                if lens.len() > EARLY_FRAMES_MAX || bytes > EARLY_BYTES_MAX {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "Claude wrote more than {EARLY_FRAMES_MAX} messages or {} MiB before answering the initialization handshake",
                            EARLY_BYTES_MAX >> 20
                        ),
                    ));
                }
                self.early.push_back(frame);
                continue;
            }
            if response["request_id"] != id {
                // An answer nobody waits for never reaches the turn loop (the SDK keeps it aside).
                continue;
            }
            if response["subtype"] == "success" {
                return Ok(response["response"].clone());
            }
            let reason = response["error"].as_str().map(refusal_text).filter(|s| !s.is_empty());
            return Err(io::Error::other(match reason {
                Some(reason) => format!("Claude rejected the initialization handshake: {reason}"),
                None => "Claude rejected the initialization handshake".to_owned(),
            }));
        }
    }

    /// Has the CLI go now, while the caller still holds the connection; `cancel` then waits for it.
    pub(crate) fn stop(&mut self) {
        match &mut self.proc {
            Proc::Host(link) => link.close(),
            #[cfg(windows)]
            Proc::Cli { tree, stderr, .. } => {
                stderr.stopped = true;
                tree.terminate();
            }
            #[cfg(not(windows))]
            Proc::Cli { child, stderr, .. } => {
                stderr.stopped = true;
                if let Some(pid) = child.id().and_then(crate::platform::ProcessId::from_u32) {
                    let _ = crate::platform::terminate_pid(pid);
                }
            }
        }
    }

    pub async fn cancel(self) -> io::Result<()> {
        match self.proc {
            // `abortQuery`: sends `query.close` and returns without waiting for the CLI to exit; a caller that needs
            // it gone waits with `claude_host::wait_for_close` (the session's next open does).
            Proc::Host(mut link) => {
                link.close();
                Ok(())
            }
            #[cfg(windows)]
            Proc::Cli { mut child, mut tree, .. } => {
                tree.terminate();
                if tokio::time::timeout(std::time::Duration::from_secs(3), child.wait())
                    .await
                    .is_err()
                {
                    let _ = child.kill().await;
                }
                Ok(())
            }
            #[cfg(not(windows))]
            Proc::Cli { mut child, .. } => {
                if let Some(pid) = child.id().and_then(crate::platform::ProcessId::from_u32) {
                    crate::platform::terminate_pid(pid)?;
                }
                if tokio::time::timeout(std::time::Duration::from_secs(3),child.wait()).await.is_err(){
                    child.kill().await?;
                }
                Ok(())
            }
        }
    }

    /// `cancel`, answering whether the CLI was seen to exit: before its transcript is rewritten, it must be. A CLI of our
    /// own counts once `wait` or `kill` (which waits) returned. Through the SDK host the exit is the host's to report,
    /// so the session's close is asked (`claude_host::wait_for_confirmed_close`).
    pub(crate) async fn cancel_confirmed(self, session: &str) -> bool {
        match self.proc {
            Proc::Host(mut link) => {
                // `close` sends the Stop and does not wait; the host says when the CLI has gone.
                link.close();
                crate::claude_host::wait_for_confirmed_close(session).await
            }
            #[cfg(windows)]
            Proc::Cli { mut child, mut tree, .. } => {
                tree.terminate();
                match tokio::time::timeout(std::time::Duration::from_secs(3), child.wait()).await {
                    Ok(Ok(_)) => true,
                    _ => child.kill().await.is_ok(),
                }
            }
            #[cfg(not(windows))]
            Proc::Cli { mut child, .. } => {
                if let Some(pid) = child.id().and_then(crate::platform::ProcessId::from_u32) {
                    let _ = crate::platform::terminate_pid(pid);
                }
                match tokio::time::timeout(std::time::Duration::from_secs(3), child.wait()).await {
                    Ok(Ok(_)) => true,
                    _ => child.kill().await.is_ok(),
                }
            }
        }
    }

    pub async fn finish(mut self) -> io::Result<()> {
        match self.proc {
            Proc::Host(link) => {
                // `closeStreamingSession`: the input ends, then the CLI's exit is waited for.
                self.input.close().await;
                let (refused, cli) = (link.refused.clone(), link.cli.clone());
                match link.finish().await {
                    Err(e) if refused.load(std::sync::atomic::Ordering::SeqCst) => Err(io::Error::other(self.update.add(e.to_string(), &cli).await)),
                    other => other,
                }
            }
            Proc::Cli { mut child, mut stderr, pid, #[cfg(windows)] mut tree } => {
                #[cfg(windows)]
                let leftovers = tree.snapshot_leftovers();
                self.input.close().await;
                let status = child.wait().await?;
                #[cfg(windows)]
                tree.finish_and_reap("claude", leftovers);
                if status.success() {
                    Ok(())
                } else {
                    let mut said = stderr.explain("Claude exited unsuccessfully".to_owned(), pid, true).await;
                    if stderr.refused {
                        said = self.update.add(said, &stderr.cli).await;
                    }
                    Err(io::Error::other(said))
                }
            }
        }
    }
}

/// A CLI that went on its own, as its status says: the exit code, or the signal that ended it.
fn describe_exit(status: std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return format!("Claude was ended by signal {signal}");
        }
    }
    match status.code() {
        Some(code) => format!("Claude exited unexpectedly (exit {code})"),
        None => "Claude exited unexpectedly".to_owned(),
    }
}

pub async fn check(cli: &Path, cwd: &Path) -> io::Result<()> {
    let login = CliLogin {
        config_dir: std::env::var_os("CLAUDE_CONFIG_DIR").map(Into::into),
        token: None,
    };
    // No TS counterpart (`docs/deviations.md`). With the switch on it starts the CLI the way the host starts any:
    // a prompt-less query with the server's environment, `initializationResult`, then the input ends.
    let mut connection = if crate::chat::sdk_host::enabled() {
        crate::chat::sdk_host::open_prompt_less(crate::chat::sdk_host::supported_commands_options(cli.as_os_str(), cwd)).await?
    } else {
        Connection::spawn(cli, cwd, &login, &[])?
    };
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        connection.initialize().await?;
        connection.finish().await
    })
    .await??;
    Ok(())
}

/// TS `completeOnce` for PPM's own small jobs (git message, journal summary) on `account`, the one the caller picked
/// as TS does (the journal through the router, the git message through `pickOneShotAccount`), the text trimmed.
pub(crate) async fn complete_once(
    s: &crate::Server,
    cli: &Path,
    cwd: &Path,
    account: Option<(String, String)>,
    request: &Value,
) -> io::Result<String> {
    let result = one_shot_on_account(s, cli, cwd, account, request).await?;
    result["text"].as_str().map(str::trim).filter(|s| !s.is_empty())
        .map(str::to_owned).ok_or_else(||io::Error::other("The AI returned an empty commit message"))
}

/// A one-shot on `account` (`None`: the environment's credentials), recording the outcome against it as TS
/// `readOneShotRun` does.
pub(crate) async fn one_shot_on_account(
    s: &crate::Server,
    cli: &Path,
    cwd: &Path,
    account: Option<(String, String)>,
    request: &Value,
) -> io::Result<Value> {
    let login = CliLogin { token: account.as_ref().map(|(_, token)| token.clone()), ..Default::default() };
    match one_shot_completion(cli, cwd, &login, request).await {
        Ok(result) => {
            if let Some((id, _)) = account {
                crate::accounts::record_claude_success(s.clone(), id).await;
            }
            Ok(result)
        }
        Err((msg, problem)) => {
            if let (Some((id, _)), Some(failure)) = (account, problem) {
                crate::accounts::record_claude_problem(s.clone(), id, failure).await;
            }
            Err(one_shot_io_error((msg, None)))
        }
    }
}

pub async fn extension_completion(
    cli: &Path, cwd: &Path, login: &CliLogin, request: &Value,
) -> io::Result<Value> {
    one_shot_completion(cli, cwd, login, request).await.map_err(one_shot_io_error)
}

pub(crate) async fn one_shot_completion(
    cli: &Path,
    cwd: &Path,
    login: &CliLogin,
    request: &Value,
) -> Result<Value, (String, Option<crate::accounts::retry::Failure>)> {
    one_shot_completion_on(cli, cwd, login, request, true).await
}

/// TS `readOneShotRun`'s `BAD_JSON`: the CLI gave up on a structured answer (`error_max_structured_output_retries`).
pub(crate) const ONE_SHOT_BAD_JSON: &str = "Claude gave no answer that fits the schema";

fn one_shot_io_error((msg, _): (String, Option<crate::accounts::retry::Failure>)) -> io::Error {
    if msg == "Claude took too long to answer" {
        io::Error::new(io::ErrorKind::TimedOut, msg)
    } else if msg == ONE_SHOT_BAD_JSON {
        io::Error::new(io::ErrorKind::InvalidData, msg)
    } else {
        io::Error::other(msg)
    }
}

async fn one_shot_completion_on(
    cli: &Path,
    cwd: &Path,
    login: &CliLogin,
    request: &Value,
    allow_host: bool,
) -> Result<Value, (String, Option<crate::accounts::retry::Failure>)> {
    let required = |key: &str| {
        request[key]
            .as_str()
            .ok_or_else(|| (format!("Missing {key}"), None))
    };
    let model = required("model")?;
    let prompt = required("prompt")?;
    // No `system` is TS's `systemPrompt` left out, which the SDK sends the CLI as an empty system prompt.
    let system = request["system"].as_str().unwrap_or("");
    let web = request["webSearch"] == true;
    let effort = request["effort"].as_str().filter(|e| !e.is_empty());
    let schema = request.get("jsonSchema").map(ToString::to_string);
    let tools = if web { "WebSearch" } else { "" };
    let turns = if web { "12" } else if schema.is_some() { "3" } else { "1" };
    let mut args = vec!["--model",model,"--tools",tools,"--strict-mcp-config","--setting-sources","","--no-session-persistence","--max-turns",turns,"--system-prompt",system];
    // `noThinking` is the SDK's `thinking: { type: "disabled" }` (`claude-complete-once.ts`).
    if request["noThinking"] == true { args.push("--thinking=disabled"); }
    if let Some(effort) = effort { args.extend(["--effort",effort]); }
    if web { args.extend(["--allowedTools","WebSearch"]); }
    if let Some(schema) = &schema { args.extend(["--json-schema",schema]); }
    let deadline = std::time::Duration::from_millis(
        request["timeoutMs"]
            .as_u64()
            .ok_or_else(|| ("Missing timeout".to_string(), None))?,
    );
    // `ai.claude_sdk_host` on: TS `claudeCompleteOnce`, `query({prompt, options})` on the host, which writes the
    // prompt and answers the CLI's requests itself.
    let host = crate::chat::sdk_host::one_shot_server().filter(|_| allow_host);
    tokio::time::timeout(deadline, async {
        let conn = match host {
            Some(server) => crate::chat::sdk_host::open_one_shot(server, cli.as_os_str(), login, request, Some(prompt))
                .await
                .map_err(|e| (e.to_string(), None))?,
            None => {
                let mut conn = Connection::spawn(cli, cwd, login, &args).map_err(|e| (e.to_string(), None))?;
                conn.initialize().await.map_err(|e| (e.to_string(), None))?;
                conn.send(&json!({"type":"user","session_id":"","parent_tool_use_id":null,"message":{"role":"user","content":prompt}}))
                    .await
                    .map_err(|e| (e.to_string(), None))?;
                conn
            }
        };
        read_one_shot(conn, model).await
    })
    .await
    .map_err(|_| ("Claude took too long to answer".to_string(), None))?
}

/// Reads a one-shot to its answer (TS `readOneShotRun`): the result, or the account problem a failed one carries.
pub(crate) async fn read_one_shot(
    mut conn: Connection,
    model: &str,
) -> Result<Value, (String, Option<crate::accounts::retry::Failure>)> {
    let mut problem: Option<crate::accounts::retry::Failure> = None;
    loop {
        let frame = conn.receive().await.map_err(|e| (e.to_string(), problem.take()))?;
        match frame["type"].as_str() {
            Some("assistant") => {
                if problem.is_none() {
                    problem = crate::accounts::retry::classify(&frame);
                }
            }
            Some("control_request") => {
                conn.send(&json!({"type":"control_response","response":{"request_id":frame["request_id"],"subtype":"error","error":"Tools are disabled for this request"}}))
                    .await
                    .map_err(|e| (e.to_string(), None))?;
            }
            Some("result") => {
                // TS throws `BAD_JSON` here before recording anything against the account.
                if frame["subtype"] == "error_max_structured_output_retries" {
                    return Err((ONE_SHOT_BAD_JSON.to_string(), None));
                }
                if frame["subtype"] != "success" || frame["is_error"] == true {
                    let problem = problem.or_else(|| crate::accounts::retry::classify(&frame));
                    return Err(("Claude did not complete the request".to_string(), problem));
                }
                let usage = &frame["usage"];
                let input: u64 = ["input_tokens","cache_creation_input_tokens","cache_read_input_tokens"]
                    .iter().filter_map(|key| usage[*key].as_u64()).sum();
                let cost_usd = frame["total_cost_usd"].as_f64().unwrap_or(0.0);
                let mut result = json!({"text":frame["result"].as_str().unwrap_or(""),"model":model,
                    "provider":"claude","inputTokens":input,"outputTokens":usage["output_tokens"].as_u64().unwrap_or(0),"costUsd":cost_usd});
                if let Some(value) = frame.get("structured_output") { result["json"] = value.clone(); }
                conn.finish().await.map_err(|e| (e.to_string(), None))?;
                return Ok(result);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn long_system_prompts_go_to_the_cli_as_files_and_nothing_else_moves() {
        let dir = tempfile::tempdir().unwrap();
        // Over Windows' 32,767-character command line on its own.
        let long = "x".repeat(40_000);
        let args = ["--resume", "s1", "--append-system-prompt", long.as_str(), "--system-prompt", "short", "--max-turns", "3"];
        let (out, files) = prompts_as_files(&args, dir.path()).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(&out[..2], ["--resume", "s1"]);
        assert_eq!(out[2], "--append-system-prompt-file");
        assert_eq!(std::fs::read_to_string(&out[3]).unwrap(), long);
        assert_eq!(out[4], "--system-prompt-file");
        assert_eq!(std::fs::read_to_string(&out[5]).unwrap(), "short");
        assert_eq!(&out[6..], ["--max-turns", "3"]);
        assert!(out.iter().map(String::len).sum::<usize>() < 2_000);
        // A flag with no value after it is left alone rather than invented.
        let (out, files) = prompts_as_files(&["--append-system-prompt"], dir.path()).unwrap();
        assert_eq!((out, files.len()), (vec!["--append-system-prompt".to_owned()], 0));
    }

    #[test]
    fn strip_claude_child_env_removes_embedded_search_tools_for_all_chats_and_ripgrep_for_assistant() {
        let mut ordinary = Command::new("claude");
        ordinary.env("PPM_TEST_NEIGHBOUR_VAR", "kept");
        strip_claude_child_env(&mut ordinary, false);
        let ord_envs: Vec<(&OsStr, Option<&OsStr>)> = ordinary.as_std().get_envs().collect();
        assert!(
            ord_envs.contains(&(OsStr::new("EMBEDDED_SEARCH_TOOLS"), None)),
            "ordinary/design chats must strip EMBEDDED_SEARCH_TOOLS: {ord_envs:?}"
        );
        assert!(
            !ord_envs.iter().any(|(k, _)| *k == OsStr::new("RIPGREP_CONFIG_PATH")),
            "ordinary chats must leave RIPGREP_CONFIG_PATH untouched: {ord_envs:?}"
        );
        assert!(
            ord_envs.contains(&(OsStr::new("PPM_TEST_NEIGHBOUR_VAR"), Some(OsStr::new("kept")))),
            "unrelated env vars must be preserved: {ord_envs:?}"
        );
        assert!(
            ord_envs.contains(&(OsStr::new("CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG"), Some(OsStr::new("1")))),
            "a chat resumed on another account must not stop at the CLI's account check: {ord_envs:?}"
        );
        assert!(
            ord_envs.contains(&(OsStr::new("PPM_CHAT_TOKEN"), None)),
            "a chat token the server inherited is never handed on: {ord_envs:?}"
        );

        let mut assistant = Command::new("claude");
        assistant.env("PPM_TEST_NEIGHBOUR_VAR", "kept");
        strip_claude_child_env(&mut assistant, true);
        let ast_envs: Vec<(&OsStr, Option<&OsStr>)> = assistant.as_std().get_envs().collect();
        assert!(
            ast_envs.contains(&(OsStr::new("EMBEDDED_SEARCH_TOOLS"), None)),
            "assistant chats must strip EMBEDDED_SEARCH_TOOLS: {ast_envs:?}"
        );
        assert!(
            ast_envs.contains(&(OsStr::new("RIPGREP_CONFIG_PATH"), None)),
            "assistant chats must strip RIPGREP_CONFIG_PATH: {ast_envs:?}"
        );
        assert!(
            ast_envs.contains(&(OsStr::new("PPM_TEST_NEIGHBOUR_VAR"), Some(OsStr::new("kept")))),
            "unrelated env vars must be preserved: {ast_envs:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn strip_claude_child_env_prevents_child_process_from_inheriting_embedded_search_tools() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "printf '%s|%s|%s' \"${EMBEDDED_SEARCH_TOOLS:-<unset>}\" \"${RIPGREP_CONFIG_PATH:-<unset>}\" \"${PPM_TEST_NEIGHBOUR_VAR:-<unset>}\"",
        ]);
        cmd.env("EMBEDDED_SEARCH_TOOLS", "1");
        cmd.env("RIPGREP_CONFIG_PATH", "/tmp/rg.conf");
        cmd.env("PPM_TEST_NEIGHBOUR_VAR", "kept");
        strip_claude_child_env(&mut cmd, true);
        let out = cmd.output().await.expect("spawn /bin/sh");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "<unset>|<unset>|kept");

        let mut cmd2 = Command::new("/bin/sh");
        cmd2.args([
            "-c",
            "printf '%s|%s|%s' \"${EMBEDDED_SEARCH_TOOLS:-<unset>}\" \"${RIPGREP_CONFIG_PATH:-<unset>}\" \"${PPM_TEST_NEIGHBOUR_VAR:-<unset>}\"",
        ]);
        cmd2.env("EMBEDDED_SEARCH_TOOLS", "1");
        cmd2.env("RIPGREP_CONFIG_PATH", "/tmp/rg.conf");
        cmd2.env("PPM_TEST_NEIGHBOUR_VAR", "kept");
        strip_claude_child_env(&mut cmd2, false);
        let out2 = cmd2.output().await.expect("spawn /bin/sh");
        assert!(out2.status.success());
        assert_eq!(String::from_utf8_lossy(&out2.stdout), "<unset>|/tmp/rg.conf|kept");
    }

    /// CLI 2.1.332 resuming a chat writes `session_title_changed` (a renamed chat) or `task_notification`s
    /// (background tasks orphaned by the last exit) before it answers `initialize`. The SDK matches the answer by
    /// request id and streams the rest; so does the handshake here, and a refusal carries the CLI's own words.
    #[cfg(unix)]
    #[tokio::test]
    async fn initialize_hands_on_frames_written_before_its_answer_and_reports_the_clis_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli.py");
        crate::test_fakes::write_fake_mode(&cli, r#"#!/usr/bin/env python3
import json, sys
def send(obj):
    print(json.dumps(obj), flush=True)
for line in sys.stdin:
    f = json.loads(line)
    r = f.get("request", {})
    if f.get("type") != "control_request":
        continue
    if r.get("subtype") == "initialize" and r.get("refuse"):
        send({"type": "control_response", "response": {"subtype": "error", "request_id": f["request_id"], "error": "Unknown hook callback: capture-write"}})
    elif r.get("subtype") == "initialize":
        send({"type": "system", "subtype": "session_title_changed", "title": "PPM web", "session_id": "s"})
        send({"type": "control_response", "response": {"subtype": "success", "request_id": "nobody-asked", "response": {}}})
        send({"type": "system", "subtype": "task_notification", "task_id": "t1", "status": "stopped", "session_id": "s"})
        send({"type": "system", "subtype": "task_notification", "task_id": "t2", "status": "stopped", "session_id": "s"})
        send({"type": "control_response", "response": {"subtype": "success", "request_id": f["request_id"], "response": {"commands": []}}})
    else:
        send({"type": "system", "subtype": "after", "seen": r.get("subtype")})
"#, 0o700);
        let quick = std::time::Duration::from_secs(10);

        let mut conn = Connection::spawn(&cli, dir.path(), &CliLogin::default(), &[]).unwrap();
        let answer = tokio::time::timeout(quick, conn.initialize()).await.unwrap().expect("the answer follows the early frames");
        assert_eq!(answer, json!({"commands": []}));
        // The frames written before the answer reach the turn loop in order; an answer nobody waits for does not.
        let early: Vec<Value> = vec![conn.receive().await.unwrap(), conn.receive().await.unwrap(), conn.receive().await.unwrap()];
        assert_eq!(early[0]["subtype"], "session_title_changed");
        assert_eq!((early[1]["task_id"].clone(), early[2]["task_id"].clone()), (json!("t1"), json!("t2")));
        conn.send(&json!({"type":"control_request","request_id":"r2","request":{"subtype":"ping"}})).await.unwrap();
        let next = tokio::time::timeout(quick, conn.receive()).await.unwrap().unwrap();
        assert_eq!((next["subtype"].clone(), next["seen"].clone()), (json!("after"), json!("ping")));
        conn.cancel().await.unwrap();

        let mut conn = Connection::spawn(&cli, dir.path(), &CliLogin::default(), &[]).unwrap();
        let err = tokio::time::timeout(quick, conn.initialize_with(json!({"subtype":"initialize","refuse":true}))).await.unwrap().unwrap_err();
        assert_eq!(err.to_string(), "Claude rejected the initialization handshake: Unknown hook callback: capture-write");
        conn.cancel().await.unwrap();
    }

    /// A CLI that writes a notice (or an answer to someone else) and then goes quiet with its output open fails the
    /// handshake within its deadline; one that keeps writing fails once the frames kept for the turn loop pass their cap;
    /// a refusal is passed on with its secrets out, on one line, capped.
    #[cfg(unix)]
    #[tokio::test]
    async fn initialize_gives_up_on_a_cli_that_never_answers_or_floods_and_scrubs_its_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli.py");
        crate::test_fakes::write_fake(&cli, r#"#!/usr/bin/env python3
import json, sys
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    f = json.loads(line)
    mode = f.get("request", {}).get("mode")
    rid = f.get("request_id")
    if mode == "silent":
        send({"type": "system", "subtype": "session_title_changed", "title": "t"})
    elif mode == "wrong-id":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": "someone-else", "response": {}}})
    elif mode == "flood-frames":
        for i in range(1001):
            send({"type": "system", "subtype": "task_notification", "task_id": "t%d" % i, "status": "stopped"})
    elif mode == "flood-bytes":
        for i in range(9):
            send({"type": "system", "subtype": "status", "pad": "x" * (1024 * 1024)})
    elif mode == "secret":
        error = "Invalid key sk-ant-api03-" + "A" * 40 + "\nAuthorization: Bearer abcdefghijklmnopqrstu\n" + "y" * 1000
        send({"type": "control_response", "response": {"subtype": "error", "request_id": rid, "error": error}})
"#);
        let start = |mode: &str| (Connection::spawn(&cli, dir.path(), &CliLogin::default(), &[]).unwrap(), json!({"subtype":"initialize","mode":mode}));

        for mode in ["silent", "wrong-id"] {
            let (mut conn, request) = start(mode);
            let began = std::time::Instant::now();
            let err = conn.initialize_within(request, Duration::from_millis(500), STARTUP_HOOKS_ALLOWANCE).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{mode}: {err}");
            assert_eq!(err.to_string(), "Claude did not answer the initialization handshake within 500ms");
            assert!(began.elapsed() < Duration::from_secs(5), "{mode}: gave up after {:?}", began.elapsed());
            conn.cancel().await.unwrap();
        }
        assert_eq!(INITIALIZE_TIMEOUT, Duration::from_secs(60), "the SDK's default initializeTimeoutMs");

        for mode in ["flood-frames", "flood-bytes"] {
            let (mut conn, request) = start(mode);
            let began = std::time::Instant::now();
            let err = conn.initialize_within(request, Duration::from_secs(30), STARTUP_HOOKS_ALLOWANCE).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{mode}: {err}");
            assert_eq!(err.to_string(), "Claude wrote more than 1000 messages or 8 MiB before answering the initialization handshake");
            assert!(began.elapsed() < Duration::from_secs(20), "{mode}: the cap, not the deadline, ended it");
            assert!(conn.early.len() <= EARLY_FRAMES_MAX, "{mode}: kept {}", conn.early.len());
            conn.cancel().await.unwrap();
        }

        let (mut conn, request) = start("secret");
        let err = conn.initialize_within(request, Duration::from_secs(10), STARTUP_HOOKS_ALLOWANCE).await.unwrap_err().to_string();
        let reason = err.strip_prefix("Claude rejected the initialization handshake: ").expect(&err);
        assert!(reason.starts_with("Invalid key [REDACTED] Authorization: [REDACTED]"), "{reason}");
        assert!(!err.contains("sk-ant-api03") && !err.contains("abcdefghijklmnop") && !err.contains('\n'), "{err}");
        assert_eq!(reason.chars().count(), REFUSAL_MAX_CHARS + 1, "capped, with an ellipsis: {reason}");
        assert!(reason.ends_with("y…"));
        conn.cancel().await.unwrap();
    }

    /// Time in which the CLI reports a SessionStart or Setup hook running is off the handshake's clock, as in the SDK:
    /// a hook longer than the limit that then succeeds is fine, a long hook's progress does not fill the cap, and once
    /// the allowance is used up the clock runs again. Any other hook, or none, leaves the clock running.
    #[cfg(unix)]
    #[tokio::test]
    async fn initialize_does_not_count_a_running_startup_hook_until_its_allowance_is_used_up() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli.py");
        crate::test_fakes::write_fake(&cli, r#"#!/usr/bin/env python3
import json, sys, time
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
def hook(subtype, event, hid, **extra):
    send(dict({"type": "system", "subtype": subtype, "hook_id": hid, "hook_name": event + ":startup", "hook_event": event}, **extra))
for line in sys.stdin:
    f = json.loads(line)
    mode = f.get("request", {}).get("mode")
    rid = f.get("request_id")
    ok = {"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {"mode": mode}}}
    if mode == "hook-long":
        hook("hook_started", "SessionStart", "h1")
        send({"type": "system", "subtype": "session_title_changed", "title": "t"})
        time.sleep(1.5)
        hook("hook_response", "SessionStart", "h1", outcome="success")
        send(ok)
    elif mode == "hook-chatty":
        hook("hook_started", "Setup", "h1")
        for i in range(1500):
            hook("hook_progress", "Setup", "h1", stdout="line %d" % i)
        hook("hook_response", "Setup", "h1", outcome="success")
        send(ok)
    elif mode == "hook-roomy":
        hook("hook_started", "Setup", "h1")
        for i in range(9):
            sys.stdout.write('{"type": "system", "subtype": "hook_progress", "hook_id": "h1", "hook_event": "Setup", "n": %d' % i + " " * (1024 * 1024) + "}\n")
        sys.stdout.flush()
        hook("hook_response", "Setup", "h1", outcome="success")
        send(ok)
    elif mode == "hook-forever":
        hook("hook_started", "SessionStart", "h1")
    elif mode == "other-hook":
        hook("hook_started", "PreToolUse", "h2")
"#);
        let start = |mode: &str| (Connection::spawn(&cli, dir.path(), &CliLogin::default(), &[]).unwrap(), json!({"subtype":"initialize","mode":mode}));
        let limit = Duration::from_millis(700);

        let (mut conn, request) = start("hook-long");
        let began = std::time::Instant::now();
        let answer = conn.initialize_within(request, limit, Duration::from_secs(10)).await.expect("the hook's time is not counted");
        assert_eq!(answer, json!({"mode": "hook-long"}));
        assert!(began.elapsed() >= Duration::from_millis(1500), "answered after {:?}", began.elapsed());
        let kept: Vec<Value> = (0..3).map(|_| conn.early.pop_front().unwrap()).collect();
        let subtypes: Vec<&str> = kept.iter().map(|f| f["subtype"].as_str().unwrap()).collect();
        assert_eq!(subtypes, ["hook_started", "session_title_changed", "hook_response"]);
        assert!(conn.early.is_empty());
        conn.cancel().await.unwrap();

        let (mut conn, request) = start("hook-chatty");
        let answer = conn.initialize_within(request, Duration::from_secs(20), STARTUP_HOOKS_ALLOWANCE).await.expect("progress does not fill the cap");
        assert_eq!(answer, json!({"mode": "hook-chatty"}));
        let kept: Vec<Value> = conn.early.drain(..).collect();
        assert_eq!(kept.len(), 3, "started, the newest progress, response");
        assert_eq!((kept[1]["subtype"].clone(), kept[1]["stdout"].clone()), (json!("hook_progress"), json!("line 1499")));
        conn.cancel().await.unwrap();

        // Each progress frame is 1 MiB of valid whitespace on the wire, nine in all: only the newest is kept, and the
        // cap counts what the CLI wrote for the frames kept, not their length once parsed.
        let (mut conn, request) = start("hook-roomy");
        let answer = conn.initialize_within(request, Duration::from_secs(20), STARTUP_HOOKS_ALLOWANCE).await.expect("one 1 MiB frame kept");
        assert_eq!(answer, json!({"mode": "hook-roomy"}));
        let kept: Vec<Value> = conn.early.drain(..).collect();
        assert_eq!((kept.len(), kept[1]["n"].clone()), (3, json!(8)));
        conn.cancel().await.unwrap();

        let (mut conn, request) = start("hook-forever");
        let began = std::time::Instant::now();
        let err = conn.initialize_within(request, limit, Duration::from_millis(800)).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");
        assert_eq!(
            err.to_string(),
            "Claude did not answer the initialization handshake within 700ms; not counted: 800ms in which Claude reported a SessionStart or Setup hook running"
        );
        let took = began.elapsed();
        assert!(took >= Duration::from_millis(800) && took < Duration::from_secs(5), "gave up after {took:?}");
        conn.cancel().await.unwrap();

        let (mut conn, request) = start("other-hook");
        let began = std::time::Instant::now();
        let err = conn.initialize_within(request, limit, Duration::from_secs(10)).await.unwrap_err();
        assert_eq!(err.to_string(), "Claude did not answer the initialization handshake within 700ms");
        assert!(began.elapsed() < Duration::from_secs(5), "a PreToolUse hook stopped the clock: {:?}", began.elapsed());
        conn.cancel().await.unwrap();
        assert_eq!(STARTUP_HOOKS_ALLOWANCE, Duration::from_secs(600), "the SDK's PJ=600000");
    }

    /// A handshake out of time ends at the next frame even when frames are already waiting in the pipe, which
    /// `timeout_at` hands over past its deadline: here 1001 notices sit there before the handshake starts, with no
    /// time left, and the first one read ends it (without the check, the cap would end it instead).
    #[cfg(unix)]
    #[tokio::test]
    async fn initialize_out_of_time_stops_at_the_next_frame_even_with_frames_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli.py");
        crate::test_fakes::write_fake(&cli, r#"#!/usr/bin/env python3
import sys
sys.stdout.write('{"type":"system","subtype":"x"}\n' * 1001)
sys.stdout.flush()
for line in sys.stdin:
    pass
"#);
        let mut conn = Connection::spawn(&cli, dir.path(), &CliLogin::default(), &[]).unwrap();
        // 1001 × 32 bytes fits in the pipe, so every read below is ready at once.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let err = conn.initialize_within(json!({"subtype":"initialize"}), Duration::ZERO, STARTUP_HOOKS_ALLOWANCE).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");
        assert_eq!(err.to_string(), "Claude did not answer the initialization handshake within 0ns");
        assert!(conn.early.is_empty(), "kept {} frames past the deadline", conn.early.len());
        conn.cancel().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn controller_answers_reach_their_waiter_and_never_the_turn_loop() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli.py");
        crate::test_fakes::write_fake_mode(&cli, r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    f = json.loads(line)
    r = f.get("request", {})
    if f.get("type") == "control_request" and r.get("subtype") == "side_question":
        print(json.dumps({"type": "system", "subtype": "status", "seen": r["question"]}), flush=True)
        print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": f["request_id"], "response": {"response": "because"}}}), flush=True)
    elif f.get("type") == "control_request" and r.get("subtype") == "get_context_usage":
        print(json.dumps({"type": "control_response", "response": {"subtype": "error", "request_id": f["request_id"], "error": "no usage yet"}}), flush=True)
    elif f.get("type") == "control_request" and r.get("subtype") == "hang":
        pass
    elif f.get("type") == "control_request" and r.get("subtype") == "die":
        sys.exit(0)
    elif f.get("type") == "control_request":
        print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": f["request_id"], "response": {}}}), flush=True)
    elif f.get("type") == "control_cancel_request":
        print(json.dumps({"type": "system", "subtype": "cancelled", "id": f["request_id"]}), flush=True)
"#, 0o700);
        let mut conn = Connection::spawn(&cli, dir.path(), &CliLogin::default(), &[]).unwrap();
        conn.initialize().await.unwrap();
        let control = conn.controller();
        let asking = tokio::spawn({
            let control = control.clone();
            async move { control.request(json!({"subtype": "side_question", "question": "why"}), true).await }
        });
        // The turn loop reads on; the answer goes to the waiter, the frame before it to the loop.
        let frame = conn.receive().await.unwrap();
        assert_eq!(frame["seen"], "why");
        // The answer is handed over only while someone reads the CLI's output.
        let mut reading = Box::pin(conn.receive());
        let answer = tokio::select! {
            r = asking => r.unwrap().unwrap(),
            f = &mut reading => panic!("an answer leaked into the turn loop: {f:?}"),
        };
        drop(reading);
        assert_eq!(answer, json!({"response": "because"}));
        let refused = tokio::spawn({
            let control = control.clone();
            async move { control.request(json!({"subtype": "get_context_usage"}), false).await }
        });
        let mut reading = Box::pin(conn.receive());
        let err = tokio::select! {
            r = refused => r.unwrap().unwrap_err(),
            f = &mut reading => panic!("an answer leaked into the turn loop: {f:?}"),
        };
        assert_eq!(err.to_string(), "no usage yet");
        drop(reading);
        // Giving up on a request tells the CLI so.
        let gave_up = tokio::time::timeout(
            std::time::Duration::from_millis(300),
            control.request(json!({"subtype": "hang"}), true),
        );
        assert!(gave_up.await.is_err());
        let f = conn.receive().await.unwrap();
        assert_eq!(f["subtype"], "cancelled");
        assert!(control.router.0.lock().unwrap().pending.is_empty(), "a waiter that gave up is forgotten");
        conn.cancel().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn waiters_fail_when_the_cli_exits_or_its_connection_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli.py");
        crate::test_fakes::write_fake_mode(&cli, r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    f = json.loads(line)
    sub = f.get("request", {}).get("subtype")
    if sub == "die":
        sys.exit(0)
    if sub == "initialize":
        print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": f["request_id"], "response": {}}}), flush=True)
"#, 0o700);
        let quick = std::time::Duration::from_secs(5);

        // The CLI takes a request and exits: the reader sees the end and the waiter fails at once.
        let mut conn = Connection::spawn(&cli, dir.path(), &CliLogin::default(), &[]).unwrap();
        conn.initialize().await.unwrap();
        let control = conn.controller();
        let asking = tokio::spawn({
            let control = control.clone();
            async move { control.request(json!({"subtype": "die"}), true).await }
        });
        assert_eq!(conn.receive().await.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        let err = tokio::time::timeout(quick, asking).await.expect("no hang until a route timeout").unwrap().unwrap_err();
        assert_eq!(err.to_string(), "Claude closed its output");
        // And nothing new is let in after the end.
        let late = tokio::time::timeout(quick, control.request(json!({"subtype": "anything"}), false)).await.unwrap();
        assert_eq!(late.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);

        // The connection is dropped while a request waits (nobody reads any more): the waiter fails too.
        let mut conn = Connection::spawn(&cli, dir.path(), &CliLogin::default(), &[]).unwrap();
        conn.initialize().await.unwrap();
        let control = conn.controller();
        let asking = tokio::spawn({
            let control = control.clone();
            async move { control.request(json!({"subtype": "hang"}), false).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        drop(conn);
        let err = tokio::time::timeout(quick, asking).await.expect("no hang until a route timeout").unwrap().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn a_caller_giving_up_mid_write_never_cuts_a_frame_and_cancels_only_after_it() {
        use tokio::io::AsyncBufReadExt;
        // A pipe of 16 bytes: the request's write stalls until the other end reads.
        let (writer, reader) = tokio::io::duplex(16);
        let control = Controller { input: ProviderInput::new(writer), router: ControlRouter::default() };
        let question = "x".repeat(4096);
        let gave_up = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            control.request(json!({"subtype": "side_question", "question": question}), true),
        )
        .await;
        assert!(gave_up.is_err(), "the write is still stalled");
        assert!(control.router.0.lock().unwrap().pending.is_empty());
        // A frame someone else sends meanwhile queues behind the request and its cancel, whole.
        let after = tokio::spawn(control.input.send_owned(&json!({"type": "user", "after": true})));
        let mut lines = tokio::io::BufReader::new(reader).lines();
        let first: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(first["type"], "control_request");
        assert_eq!(first["request"]["question"].as_str().map(str::len), Some(4096));
        let id = first["request_id"].clone();
        let mut rest = Vec::new();
        for _ in 0..2 {
            rest.push(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap());
        }
        after.await.unwrap().unwrap();
        let cancel = rest.iter().position(|f| f["type"] == "control_cancel_request").expect("a cancel was sent");
        assert_eq!(rest[cancel]["request_id"], id, "the cancel names the request that was written in full");
        assert!(rest.iter().any(|f| f["after"] == true));

        // A caller that gives up on a request it did not ask to cancel sends nothing more.
        let (writer, reader) = tokio::io::duplex(16);
        let control = Controller { input: ProviderInput::new(writer), router: ControlRouter::default() };
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            control.request(json!({"subtype": "get_context_usage", "pad": "y".repeat(512)}), false),
        )
        .await;
        drop(control);
        let mut lines = tokio::io::BufReader::new(reader).lines();
        let only: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(only["request"]["subtype"], "get_context_usage");
        assert_eq!(lines.next_line().await.unwrap(), None, "no cancel, and the write ended cleanly");
    }

    #[tokio::test]
    async fn a_request_stuck_writing_fails_as_soon_as_the_cli_output_ends() {
        use tokio::io::AsyncBufReadExt;
        // The CLI's input is full and nobody drains it, so the request's write cannot finish.
        let (writer, reader) = tokio::io::duplex(16);
        let control = Controller { input: ProviderInput::new(writer), router: ControlRouter::default() };
        let router = control.router.clone();
        let asking = tokio::spawn({
            let control = control.clone();
            async move { control.request(json!({"subtype": "side_question", "question": "z".repeat(4096)}), true).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!asking.is_finished(), "the write is stalled");
        router.close();
        let failed = tokio::time::timeout(std::time::Duration::from_secs(2), asking)
            .await
            .expect("the request failed without waiting for its write")
            .unwrap()
            .unwrap_err();
        assert_eq!(failed.kind(), io::ErrorKind::UnexpectedEof);
        // Released now, the reader still gets the request whole, and nothing cut into it.
        let after = tokio::spawn(control.input.send_owned(&json!({"type": "user", "after": true})));
        let mut lines = tokio::io::BufReader::new(reader).lines();
        let first: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(first["request"]["question"].as_str().map(str::len), Some(4096));
        let second: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(second["after"], true);
        after.await.unwrap().unwrap();
    }

    /// A stand-in CLI for the ppm/287 tests: what a CLI that goes early leaves on its stderr.
    #[cfg(unix)]
    fn gone_cli(body: &str) -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli.sh");
        crate::test_fakes::write_fake(&cli, &format!("#!/bin/sh\n{body}\n"));
        let conn = Connection::spawn(&cli, dir.path(), &CliLogin::default(), &[]).unwrap();
        (dir, conn)
    }

    #[cfg(unix)]
    async fn handshake_error(conn: &mut Connection) -> String {
        tokio::time::timeout(Duration::from_secs(20), conn.initialize()).await.expect("no hang").unwrap_err().to_string()
    }

    #[test]
    fn exit_reason_tail_never_starts_inside_a_secret() {
        let tail_of = |raw: String| {
            let mut tail = Tail::default();
            raw.as_bytes().chunks(100).for_each(|chunk| tail.push(chunk));
            tail.text()
        };
        // The cut falls inside the token: several lines, then one line, then one line with no space at all.
        let secret = format!("sk-ant-oat01-{}", "S".repeat(200));
        let rest = "y".repeat(STDERR_TAIL_BYTES - 100);
        for (before, after, kept) in [("note\nkey ", "\n", "\n"), ("key ", " ", " "), ("key", "", "")] {
            let text = tail_of(format!("{before}{secret}{after}{rest}"));
            assert!(!text.contains("SSSS"), "{before:?}: {}", &text[..40]);
            assert_eq!(text.len(), if kept.is_empty() { 0 } else { rest.len() }, "{before:?}");
        }
        // Nothing cut: nothing dropped, a character split between chunks included.
        let whole = format!("{}é: lỗi", "a".repeat(99));
        assert_eq!(tail_of(whole.clone()), whole);
    }

    /// A CLI that refuses a flag, with `version` as the body of its `--version`. It leaves a line in `asked` each
    /// time that is run.
    #[cfg(unix)]
    fn refusing_cli(version: &str, stderr: &str) -> (tempfile::TempDir, Connection) {
        gone_cli(&format!(
            "if [ \"$1\" = --version ]; then echo asked >> \"$(dirname \"$0\")/asked\"; {version}; exit 0; fi\nread line; printf '%s\\n' {stderr} >&2; exit 1"
        ))
    }

    #[cfg(unix)]
    fn times_asked(dir: &tempfile::TempDir) -> usize {
        std::fs::read_to_string(dir.path().join("asked")).map_or(0, |s| s.lines().count())
    }

    #[cfg(unix)]
    const REFUSAL: &str = r#""error: unknown option '--thinking-display=summarized'""#;
    #[cfg(unix)]
    const REFUSED: &str = "Claude exited unexpectedly (exit 1): error: unknown option '--thinking-display=summarized'";

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_tells_an_old_cli_to_update() {
        for (version, hint) in [
            ("echo '2.1.92 (Claude Code)'", ". Claude Code on this machine is version 2.1.92, PPM needs at least 2.1.94: run `claude update`."),
            ("echo '2.1.94 (Claude Code)'", ""),
            ("echo 'no idea 1'", ". Claude Code on this machine is too old for PPM (needs 2.1.94 or newer): run `claude update`."),
        ] {
            let (dir, mut conn) = refusing_cli(version, REFUSAL);
            assert_eq!(handshake_error(&mut conn).await, format!("{REFUSED}{hint}"), "{version}");
            assert_eq!(conn.receive().await.unwrap_err().to_string(), format!("{REFUSED}{hint}"), "{version}");
            assert_eq!(times_asked(&dir), 1, "{version}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_reads_past_a_suggestion_and_hints_a_one_shot() {
        let (_dir, conn) = refusing_cli("echo '2.1.92 (Claude Code)'", r#""error: unknown option '--thinkin'" "(Did you mean --thinking?)""#);
        assert_eq!(
            conn.finish().await.unwrap_err().to_string(),
            "Claude exited unsuccessfully: error: unknown option '--thinkin'. Claude Code on this machine is version 2.1.92, PPM needs at least 2.1.94: run `claude update`."
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_asks_no_version_for_another_failure() {
        let (dir, mut conn) = refusing_cli("echo '2.1.92'", r#""hook said: error: unknown option '--x'""#);
        assert_eq!(handshake_error(&mut conn).await, "Claude exited unexpectedly (exit 1): hook said: error: unknown option '--x'");
        assert_eq!(times_asked(&dir), 0);
    }

    /// The version does not come: the reason is still whole after a read is dropped, and it is asked once.
    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_keeps_its_line_when_the_version_is_slow() {
        let (dir, mut conn) = refusing_cli("exec sleep 5", REFUSAL);
        conn.send(&json!({"type":"user"})).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(600), conn.receive()).await.is_err(), "still asking");
        assert_eq!(
            conn.receive().await.unwrap_err().to_string(),
            format!("{REFUSED}. Claude Code on this machine is too old for PPM (needs 2.1.94 or newer): run `claude update`.")
        );
        assert_eq!(times_asked(&dir), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_is_the_last_stderr_line_without_colour() {
        let (_dir, mut conn) = gone_cli(r"read line; printf 'warning: first\n\033[31mError: Session ID abc is already in use.\033[0m\n\n' >&2; exit 1");
        assert_eq!(handshake_error(&mut conn).await, "Claude exited unexpectedly (exit 1): Error: Session ID abc is already in use.");
    }

    /// The CLI is gone before PPM writes to it, so the write fails: its own reason is what is said, not the pipe's.
    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_survives_a_write_the_cli_would_not_take() {
        const WANT: &str = "Claude exited unexpectedly (exit 1): Error: gone at once";
        const BODY: &str = "exec 0<&-; echo 'Error: gone at once' >&2; exit 1";
        let (_dir, mut conn) = gone_cli(BODY);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(handshake_error(&mut conn).await, WANT);
        let (_dir, mut conn) = gone_cli(BODY);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(conn.send(&json!({"type":"user"})).await.unwrap_err().to_string(), WANT);
        for round in 0..40 {
            let (_dir, mut conn) = gone_cli(BODY);
            assert_eq!(handshake_error(&mut conn).await, WANT, "round {round}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_leaves_a_running_cli_its_write_error() {
        let (_dir, mut conn) = gone_cli("exec 0<&-; exec sleep 30");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(conn.send(&json!({"type":"user"})).await.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        conn.cancel().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_hides_secrets() {
        let (_dir, mut conn) = gone_cli(
            "read line; echo 'Error: bad key sk-ant-oat01-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA at https://x.test/cb?token=zzzzzzzzzzzz' >&2; exit 1",
        );
        let said = handshake_error(&mut conn).await;
        assert!(said.starts_with("Claude exited unexpectedly (exit 1): Error: bad key"), "{said}");
        assert!(!said.contains("AAAAAAAA") && !said.contains("zzzz"), "{said}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_follows_more_stderr_than_a_pipe_holds() {
        let (_dir, mut conn) = gone_cli(r"read line; head -c 1048576 /dev/zero | tr '\0' x >&2; printf '\nlast words\n' >&2; exit 1");
        assert_eq!(handshake_error(&mut conn).await, "Claude exited unexpectedly (exit 1): last words");
    }

    /// A process the CLI started keeps its stderr open: the reason is not held for it, and it can still write there.
    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_does_not_wait_for_or_break_a_process_holding_stderr() {
        let (dir, mut conn) = gone_cli(
            r#"read line; ( exec >/dev/null <&-; sleep 4; echo late >&2 && : > "$PWD/wrote" ) & echo 'Error: parent gone' >&2; exit 1"#,
        );
        let began = std::time::Instant::now();
        assert_eq!(handshake_error(&mut conn).await, "Claude exited unexpectedly (exit 1): Error: parent gone");
        assert!(began.elapsed() < Duration::from_secs(4), "waited {:?}", began.elapsed());
        drop(conn);
        for _ in 0..100 {
            if dir.path().join("wrote").exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the process holding stderr could not write to it any more");
    }

    /// `receive` runs inside the turn's `select!`: dropped while it waits for the reason, the next call still has it.
    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_is_kept_when_a_read_is_dropped_midway() {
        let (_dir, mut conn) = gone_cli("( exec >/dev/null <&-; sleep 5 ) & echo 'Error: kept' >&2; exit 1");
        assert!(tokio::time::timeout(Duration::from_millis(300), conn.receive()).await.is_err(), "still waiting for stderr");
        assert_eq!(conn.receive().await.unwrap_err().to_string(), "Claude exited unexpectedly (exit 1): Error: kept");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_covers_a_signal_an_early_exit_0_and_a_one_shot() {
        let (_dir, mut conn) = gone_cli("read line; echo 'out of memory' >&2; kill -9 $$");
        assert_eq!(handshake_error(&mut conn).await, "Claude was ended by signal 9: out of memory");
        let (_dir, mut conn) = gone_cli("read line; echo 'bye' >&2; exit 0");
        assert_eq!(handshake_error(&mut conn).await, "Claude exited unexpectedly (exit 0): bye");
        let (_dir, conn) = gone_cli("echo 'Error: one-shot failed' >&2; exit 2");
        assert_eq!(conn.finish().await.unwrap_err().to_string(), "Claude exited unsuccessfully: Error: one-shot failed");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_is_not_given_for_a_cli_ppm_stopped() {
        let (_dir, mut conn) = gone_cli("echo 'some noise' >&2; exec sleep 30");
        tokio::time::sleep(Duration::from_millis(300)).await;
        conn.stop();
        assert_eq!(conn.receive().await.unwrap_err().to_string(), "Claude was ended by signal 15");
    }
}

/// A fake Claude CLI for the callers' tests: records its argv and the credential in its environment, answers once.
#[cfg(test)]
pub(crate) mod one_shot_fake {
    use std::path::{Path, PathBuf};

    pub(crate) struct FakeCli {
        pub path: PathBuf,
        log: PathBuf,
    }

    impl FakeCli {
        pub(crate) fn new(dir: &Path) -> Self {
            Self::answering(dir, r#"{"type": "result", "subtype": "success", "is_error": false, "result": "feat: fake answer", "total_cost_usd": 0.01, "usage": {"input_tokens": 1, "output_tokens": 1}}"#)
        }

        /// A fake that answers the prompt with `result`, one stream-json frame.
        pub(crate) fn answering(dir: &Path, result: &str) -> Self {
            let log = dir.join("one-shot-fake.json");
            let path = dir.join("one-shot-fake.py");
            let script = format!(
                r#"#!/usr/bin/env python3
import json, os, sys
with open({log:?}, "w", encoding="utf-8") as f:
    json.dump({{"argv": sys.argv[1:], "oauth": os.environ.get("CLAUDE_CODE_OAUTH_TOKEN")}}, f)
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("type") == "control_request":
        print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": msg["request_id"], "response": {{}}}}}}), flush=True)
    elif msg.get("type") == "user":
        print(json.dumps(json.loads({result:?})), flush=True)
        break
"#,
                log = log.to_str().unwrap()
            );
            #[cfg(unix)]
            crate::test_fakes::write_fake(&path, &script);
            #[cfg(not(unix))]
            std::fs::write(&path, script).unwrap();
            Self { path, log }
        }

        fn read(&self) -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(&self.log).expect("the fake CLI never ran")).unwrap()
        }

        pub(crate) fn argv(&self) -> Vec<String> {
            serde_json::from_value(self.read()["argv"].clone()).unwrap()
        }

        /// The value of `--flag`, if given.
        pub(crate) fn flag(&self, name: &str) -> Option<String> {
            let argv = self.argv();
            argv.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
        }

        pub(crate) fn oauth_token(&self) -> Option<String> {
            self.read()["oauth"].as_str().map(str::to_owned)
        }
    }
}
