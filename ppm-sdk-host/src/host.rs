//! Starting, watching and restarting the SDK host (docs/design/sdk-host.md §3), and routing its frames (§2).
//!
//! One supervisor task owns the host process. Each start is a new *generation*: Rust passes it in
//! `PPM_SDK_HOST_GEN`, checks it in `hello`, and a callback reply is only ever sent for the current one. When a host
//! dies every open query is told (`HostDied`) before the next generation is started, its CLIs are swept, and the
//! restart backs off; five crashes in two minutes stop it until [`SdkHost::retry`].

use crate::clis::CliRegistry;
use crate::frames::{stream_key, FrameError, Interleaver, LineReader, Raw, Reassembler, TooLarge};
use crate::proc;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, watch};

/// The protocol this build speaks; the host says the same in `hello`.
pub const PROTOCOL: u64 = 1;
/// The SDK version the host must have loaded: `package.json`'s exact pin (the TS reference pins its own; see
/// docs/deviations.md, "Claude Agent SDK pin").
pub const SDK_VERSION: &str = "0.3.357";
/// The oldest Bun the host runs on (docs/design/sdk-host.md §4): older Windows releases leak every idle helper
/// thread's handle and memory, which the TS reference also refuses (`bun-runtime-advisory.ts`).
pub const BUN_FLOOR: (u64, u64, u64) = if cfg!(windows) { (1, 4, 4) } else { (1, 3, 11) };

/// `Some(reason)` when `bun` (the version the host reported in `hello`) is older than [`BUN_FLOOR`] or unreadable.
/// Ordered as semver, as TS `bunRuntimeAdvisory` does with `Bun.semver.order`: build metadata (`+…`) is ignored, and
/// a prerelease (`1.4.4-canary.3`) comes before its release, so a canary of the floor is older than the floor.
pub fn bun_too_old(bun: &str, floor: (u64, u64, u64)) -> Option<String> {
    let version = bun.split('+').next().unwrap_or_default();
    let (core, prerelease) = version.split_once('-').map_or((version, false), |(core, pre)| (core, !pre.is_empty()));
    let parts: Vec<u64> = core.split('.').map(|p| p.parse().unwrap_or(u64::MAX)).collect();
    let (a, b, c) = floor;
    let wanted = format!("{a}.{b}.{c}");
    match parts[..] {
        [x, y, z] if x != u64::MAX && y != u64::MAX && z != u64::MAX => ((x, y, z) < floor || ((x, y, z) == floor && prerelease)).then(|| {
            format!("Claude is unavailable: Bun {bun} is older than {wanted}, which the SDK host needs; upgrade Bun (`bun upgrade`)")
        }),
        _ => Some(format!("Claude is unavailable: the SDK host runs on a Bun whose version is unreadable ({bun:?}); install Bun ≥ {wanted}")),
    }
}

pub type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct Config {
    /// The `bun` to run (`bun` on PATH by default, as the extension host does).
    pub bun: PathBuf,
    /// `scripts/sdk-host/main.ts` (or its bundled `.js` in an install).
    pub script: PathBuf,
    /// The PPM directory (`PPM_RS_HOME`); the host's cwd and bunfig live in `<home>/sdk-host/`.
    pub home: PathBuf,
    pub expected_sdk: String,
    /// The oldest Bun accepted in `hello` ([`BUN_FLOOR`]).
    pub bun_floor: (u64, u64, u64),
    pub hello_timeout: Duration,
    pub ping_every: Duration,
    pub ping_timeout: Duration,
    /// Missed pings in a row that count as a hang.
    pub ping_misses: u32,
    /// RSS over this for `rss_strikes` pings in a row while no query is live recycles the host quietly.
    pub rss_limit: u64,
    pub rss_strikes: u32,
    /// Restart delays after consecutive crashes; the last one repeats.
    pub backoff: Vec<Duration>,
    /// A host up this long resets the backoff.
    pub healthy_reset: Duration,
    pub crash_window: Duration,
    pub crash_limit: usize,
    /// SIGTERM → SIGKILL grace when a dead host's CLIs are swept.
    pub sweep_grace: Duration,
    /// How long a resume waits for the session's previous CLI to exit after killing it.
    pub no_overlap_wait: Duration,
    /// Grace given to `host.shutdown`.
    pub shutdown_grace: Duration,
    /// Enables the host's `test.*` ops. Tests only.
    pub test_ops: bool,
    /// Extra variables for the host's env. Tests only: the env is otherwise cleared (§3).
    pub extra_env: Vec<(OsString, OsString)>,
    /// Called after a host died and its CLIs were swept (step 4 adds the chat slices' sweep here).
    pub on_host_death: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Told, before their grace, what closed or dead CLIs left running (Windows): the server records them where its
    /// supervisor's kill and its own next start reap, since a server killed within the grace never runs the reap.
    pub track_leftovers: Option<crate::clis::TrackFn>,
    /// Where the host's stderr and this module's own lines go (`ppm.log`, prefixed `[sdk-host]`).
    pub log: LogFn,
}

impl Config {
    pub fn new(script: PathBuf, home: PathBuf) -> Self {
        Self {
            bun: PathBuf::from("bun"),
            script,
            home,
            expected_sdk: SDK_VERSION.to_owned(),
            bun_floor: BUN_FLOOR,
            hello_timeout: Duration::from_secs(20),
            ping_every: Duration::from_secs(10),
            ping_timeout: Duration::from_secs(5),
            ping_misses: 3,
            rss_limit: 1_500_000_000,
            rss_strikes: 3,
            backoff: [500, 1000, 2000, 4000, 8000, 16000, 30000].map(Duration::from_millis).to_vec(),
            healthy_reset: Duration::from_secs(60),
            crash_window: Duration::from_secs(120),
            crash_limit: 5,
            sweep_grace: Duration::from_secs(20),
            no_overlap_wait: Duration::from_secs(5),
            shutdown_grace: Duration::from_secs(5),
            test_ops: false,
            extra_env: Vec::new(),
            on_host_death: None,
            track_leftovers: None,
            log: Arc::new(|line| eprintln!("[sdk-host] {line}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum HostState {
    Starting { gen: u64 },
    Ready { gen: u64, pid: u32, sdk: String, bun: String },
    /// Waiting `delay` before starting the next generation.
    Restarting { died: u64, delay: Duration },
    /// Stopped after repeated crashes, a bad `hello` or a failed spawn; every Claude chat shows `reason`.
    Unavailable { reason: String },
    Stopped,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HostError {
    Unavailable(String),
    /// The host died while the request was in flight.
    HostDied { gen: u64, message: String },
    TooLarge,
    /// The op failed in the host (`ok:false`), e.g. `unsupported`.
    Op { code: String, message: String },
    /// A reply for a generation that is not the current one is never sent.
    Stale,
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(reason) => write!(f, "{reason}"),
            Self::HostDied { message, .. } => write!(f, "{message}"),
            Self::TooLarge => write!(f, "the answer is over 1 GiB"),
            Self::Op { code, message } => write!(f, "{message} ({code})"),
            Self::Stale => write!(f, "that host generation is gone"),
        }
    }
}

/// What a query's watcher receives.
/// What a query hears when PPM itself ended the host, on purpose: the idle recycle and the server's own shutdown.
/// Every other `HostDied` message is a failure (a crash, a hang, a protocol error).
pub const HOST_RECYCLED: &str = "Claude host was restarted; this turn was cut";
pub const HOST_SHUTDOWN: &str = "Claude host stopped for a server shutdown";

/// The host's end was PPM's own doing, not a failure.
pub fn host_ended_on_purpose(message: &str) -> bool {
    message == HOST_RECYCLED || message == HOST_SHUTDOWN
}

#[derive(Clone, Debug, PartialEq)]
pub enum QueryEvent {
    Message(Value),
    Spawned { pid: u32, start: Option<String> },
    Stderr(String),
    End { error: Option<Value> },
    Exit { code: Option<i64>, signal: Option<String> },
    /// The SDK waits on this; answer with [`SdkHost::reply`] naming `gen` and `id`.
    Call { gen: u64, id: String, call: Value },
    /// The SDK aborted that call: withdraw its card.
    Cancel { gen: u64, id: String },
    /// One of this query's frames was over 1 GiB and was dropped.
    TooLarge,
    /// The host stopped: the turn is cut, and every call of `gen` is void (withdraw their cards).
    HostDied { gen: u64, message: String },
}

struct Watcher {
    tx: mpsc::UnboundedSender<QueryEvent>,
    session: Option<String>,
}

enum Outgoing {
    Request { op: String, args: Value, answer: oneshot::Sender<Result<Value, HostError>> },
    Reply { frame: Value },
}

enum Control {
    Shutdown(oneshot::Sender<()>),
    Retry,
}

struct Shared {
    config: Config,
    state: watch::Sender<HostState>,
    conn: Mutex<Option<(u64, mpsc::UnboundedSender<Outgoing>)>>,
    watchers: Mutex<HashMap<String, Watcher>>,
    clis: CliRegistry,
    stderr_tail: Mutex<VecDeque<String>>,
    next_id: AtomicU64,
}

impl Shared {
    fn log(&self, line: &str) {
        (self.config.log)(line)
    }
    fn watchers(&self) -> std::sync::MutexGuard<'_, HashMap<String, Watcher>> {
        self.watchers.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn set_state(&self, state: HostState) {
        self.state.send_replace(state);
    }
    fn tail(&self) -> String {
        let tail = self.stderr_tail.lock().unwrap_or_else(|e| e.into_inner());
        tail.iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

/// A handle to the host. Cheap to clone; the supervisor stops with [`SdkHost::shutdown`].
#[derive(Clone)]
pub struct SdkHost {
    shared: Arc<Shared>,
    control: mpsc::UnboundedSender<Control>,
}

impl SdkHost {
    /// Starts the supervisor; the host itself starts in the background (§3, Start).
    pub fn start(config: Config) -> Self {
        let (state, _) = watch::channel(HostState::Starting { gen: 1 });
        let shared = Arc::new(Shared {
            config,
            state,
            conn: Mutex::new(None),
            watchers: Mutex::new(HashMap::new()),
            clis: CliRegistry::default(),
            stderr_tail: Mutex::new(VecDeque::new()),
            next_id: AtomicU64::new(1),
        });
        let (control, rx) = mpsc::unbounded_channel();
        tokio::spawn(supervise(shared.clone(), rx));
        Self { shared, control }
    }

    pub fn state(&self) -> HostState {
        self.shared.state.borrow().clone()
    }

    pub fn states(&self) -> watch::Receiver<HostState> {
        self.shared.state.subscribe()
    }

    pub fn clis(&self) -> &CliRegistry {
        &self.shared.clis
    }

    /// Waits for a ready host and hands back its sender, or why there is none.
    async fn ready(&self, within: Duration) -> Result<(u64, mpsc::UnboundedSender<Outgoing>), HostError> {
        let mut states = self.shared.state.subscribe();
        let wait = async {
            loop {
                let state = states.borrow_and_update().clone();
                match state {
                    HostState::Ready { .. } => {
                        if let Some(conn) = self.shared.conn.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                            return Ok(conn);
                        }
                    }
                    HostState::Unavailable { reason } => return Err(HostError::Unavailable(reason)),
                    HostState::Stopped => return Err(HostError::Unavailable("the SDK host is stopped".into())),
                    _ => {}
                }
                if states.changed().await.is_err() {
                    return Err(HostError::Unavailable("the SDK host is stopped".into()));
                }
            }
        };
        tokio::time::timeout(within, wait)
            .await
            .unwrap_or_else(|_| Err(HostError::Unavailable("the SDK host did not start".into())))
    }

    /// Sends one op and waits for its answer. Reads (`session.messages/list/info`, `host.ping`) are retried once
    /// if the host died under them (§3, Host death 2); anything else reports the death.
    pub async fn request(&self, op: &str, args: Value) -> Result<Value, HostError> {
        // Windows: a closed CLI the SDK ends with TerminateProcess leaves its MCP servers running, so what it started
        // is read before the close and ended once the close is answered, if still running (TS `abortAndReap`).
        let leftovers = if cfg!(windows) && op == "query.close" {
            self.shared.clis.leftovers_of_query(args.get("q").and_then(Value::as_str).unwrap_or_default())
        } else {
            Vec::new()
        };
        let answer = self.request_once(op, args).await;
        crate::clis::reap_later(leftovers, crate::clis::LEFTOVER_GRACE, self.shared.config.log.clone(), self.shared.config.track_leftovers.as_ref());
        answer
    }

    async fn request_once(&self, op: &str, args: Value) -> Result<Value, HostError> {
        let retry = matches!(op, "session.messages" | "session.list" | "session.info" | "host.ping");
        let mut attempt = 0;
        loop {
            attempt += 1;
            let (gen, tx) = self.ready(Duration::from_secs(60)).await?;
            let (answer, rx) = oneshot::channel();
            let died = |message: &str| HostError::HostDied { gen, message: message.to_owned() };
            let result = if tx.send(Outgoing::Request { op: op.to_owned(), args: args.clone(), answer }).is_err() {
                Err(died("the SDK host stopped"))
            } else {
                rx.await.unwrap_or_else(|_| Err(died("the SDK host stopped")))
            };
            match result {
                Err(HostError::HostDied { .. }) if retry && attempt == 1 => continue,
                other => return other,
            }
        }
    }

    /// Registers to receive query `q`'s frames. Do this before the op that opens it.
    pub fn watch_query(&self, q: &str, session: Option<&str>) -> mpsc::UnboundedReceiver<QueryEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.shared.watchers().insert(q.to_owned(), Watcher { tx, session: session.map(str::to_owned) });
        rx
    }

    pub fn forget_query(&self, q: &str) {
        self.shared.watchers().remove(q);
    }

    /// Before any query that names `session` opens (§3, "No two CLIs on one session").
    pub async fn ensure_session_free(&self, session: &str) -> Result<(), HostError> {
        self.shared
            .clis
            .ensure_gone(session, self.shared.config.no_overlap_wait)
            .await
            .map_err(HostError::Unavailable)
    }

    /// Answers a `Call`. Refused, and nothing sent, unless `gen` is the running host's generation.
    pub fn reply(&self, gen: u64, q: &str, id: &str, result: Result<Value, String>) -> Result<(), HostError> {
        let conn = self.shared.conn.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some((current, tx)) = conn.filter(|(current, _)| *current == gen) else { return Err(HostError::Stale) };
        let frame = match result {
            Ok(result) => json!({"t":"reply","gen":current,"q":q,"id":id,"ok":true,"result":result}),
            Err(message) => json!({"t":"reply","gen":current,"q":q,"id":id,"ok":false,"error":{"message":message}}),
        };
        tx.send(Outgoing::Reply { frame }).map_err(|_| HostError::Stale)
    }

    /// Starts again after the host was given up on (`Unavailable`).
    pub fn retry(&self) {
        let _ = self.control.send(Control::Retry);
    }

    /// `host.shutdown`, then waits for the host to exit (killing it after the grace).
    pub async fn shutdown(&self) {
        let (done, rx) = oneshot::channel();
        if self.control.send(Control::Shutdown(done)).is_ok() {
            let _ = rx.await;
        }
    }
}

/// Why a connection ended.
enum End {
    Died { message: String },
    Hung,
    Protocol(String),
    Recycled,
    Shutdown(oneshot::Sender<()>),
    /// Not worth retrying until told: a bad `hello`, or `bun` missing.
    Fatal(String),
}

fn death_message(status: Option<std::process::ExitStatus>) -> String {
    let how = match status {
        Some(status) => match status.code() {
            Some(code) => format!("exit {code}"),
            None => {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    format!("signal {}", status.signal().unwrap_or(0))
                }
                #[cfg(not(unix))]
                {
                    "killed".to_owned()
                }
            }
        },
        None => "no exit status".to_owned(),
    };
    format!("Claude host stopped, {how}; this turn was cut")
}

async fn supervise(shared: Arc<Shared>, mut control: mpsc::UnboundedReceiver<Control>) {
    let mut gen = 0u64;
    let mut crashes: VecDeque<Instant> = VecDeque::new();
    let mut streak = 0usize;
    loop {
        gen += 1;
        shared.set_state(HostState::Starting { gen });
        let (end, ready_at) = run_connection(&shared, gen, &mut control).await;
        let message = match &end {
            End::Died { message } => message.clone(),
            End::Hung => "Claude host stopped, it stopped answering; this turn was cut".to_owned(),
            End::Protocol(why) => format!("Claude host stopped, protocol error ({why}); this turn was cut"),
            End::Recycled => HOST_RECYCLED.to_owned(),
            End::Shutdown(_) => HOST_SHUTDOWN.to_owned(),
            End::Fatal(why) => why.clone(),
        };
        after_death(&shared, gen, &message);
        if ready_at.is_some_and(|at| at.elapsed() >= shared.config.healthy_reset) {
            streak = 0;
        }
        match end {
            End::Shutdown(done) => {
                shared.set_state(HostState::Stopped);
                let _ = done.send(());
                return;
            }
            End::Recycled => continue,
            End::Fatal(reason) => {
                shared.log(&reason);
                shared.set_state(HostState::Unavailable { reason });
                if !wait_for_retry(&shared, &mut control).await {
                    return;
                }
                crashes.clear();
                streak = 0;
            }
            End::Died { .. } | End::Hung | End::Protocol(_) => {
                let now = Instant::now();
                crashes.push_back(now);
                while crashes.front().is_some_and(|t| now.duration_since(*t) > shared.config.crash_window) {
                    crashes.pop_front();
                }
                if crashes.len() >= shared.config.crash_limit {
                    let tail = shared.tail();
                    let reason = if tail.is_empty() {
                        "Claude is unavailable: the SDK host keeps failing".to_owned()
                    } else {
                        format!("Claude is unavailable: the SDK host keeps failing\n{tail}")
                    };
                    shared.log(&format!("{} crashes in {:?}: giving up", crashes.len(), shared.config.crash_window));
                    shared.set_state(HostState::Unavailable { reason });
                    if !wait_for_retry(&shared, &mut control).await {
                        return;
                    }
                    crashes.clear();
                    streak = 0;
                    continue;
                }
                let backoff = &shared.config.backoff;
                let delay = backoff.get(streak.min(backoff.len().saturating_sub(1))).copied().unwrap_or_default();
                streak += 1;
                shared.set_state(HostState::Restarting { died: gen, delay });
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    c = control.recv() => match c {
                        Some(Control::Shutdown(done)) => {
                            shared.set_state(HostState::Stopped);
                            let _ = done.send(());
                            return;
                        }
                        Some(Control::Retry) => {}
                        None => return,
                    },
                }
            }
        }
    }
}

/// Waits in `Unavailable` for a retry. False when told to shut down instead.
async fn wait_for_retry(shared: &Shared, control: &mut mpsc::UnboundedReceiver<Control>) -> bool {
    match control.recv().await {
        Some(Control::Retry) => true,
        Some(Control::Shutdown(done)) => {
            shared.set_state(HostState::Stopped);
            let _ = done.send(());
            false
        }
        None => false,
    }
}

/// §3, Host death 2–3: every open query hears of it first (so its cards of this generation are withdrawn), then the
/// CLIs are swept and the MCP config files the host left are deleted.
fn after_death(shared: &Shared, gen: u64, message: &str) {
    let watchers: Vec<(String, Watcher)> = shared.watchers().drain().collect();
    for (_, watcher) in watchers {
        let _ = watcher.tx.send(QueryEvent::HostDied { gen, message: message.to_owned() });
    }
    // Windows: the CLIs died with the host (Bun ends its children), leaving their MCP servers; end those the last
    // ping's snapshot found, if still running.
    crate::clis::reap_later(shared.clis.take_snapshot(), crate::clis::LEFTOVER_GRACE, shared.config.log.clone(), shared.config.track_leftovers.as_ref());
    if !shared.clis.all().is_empty() {
        shared.clis.sweep(shared.config.sweep_grace);
    }
    sweep_mcp_config(&shared.config.home);
    if let Some(hook) = &shared.config.on_host_death {
        hook();
    }
}

/// `claude-mcp-config/*.json`: written 0600 by the host and deleted once read; whatever a dead host left goes.
pub fn sweep_mcp_config(home: &Path) {
    let Ok(entries) = std::fs::read_dir(home.join("claude-mcp-config")) else { return };
    for entry in entries.flatten() {
        if entry.path().extension().is_some_and(|e| e == "json") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// `<home>/sdk-host/` with an empty `bunfig.toml`, so neither `~/.bunfig.toml` nor any project's is read.
fn prepare_dir(home: &Path) -> std::io::Result<PathBuf> {
    let dir = home.join("sdk-host");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    std::fs::write(dir.join("bunfig.toml"), b"")?;
    Ok(dir)
}

/// The host's whole environment (§3): nothing of the server's env reaches it but these.
fn host_env(config: &Config, gen: u64) -> Vec<(OsString, OsString)> {
    let mut env = Vec::new();
    // `CLAUDE_CONFIG_DIR` too: the SDK's session reads must look where Rust and the CLI look (`claude_config_dir`).
    let keep: &[&str] = if cfg!(windows) {
        &["PATH", "Path", "USERPROFILE", "SystemRoot", "TEMP", "TMP", "LANG", "CLAUDE_CONFIG_DIR"]
    } else {
        &["PATH", "HOME", "LANG", "CLAUDE_CONFIG_DIR"]
    };
    for key in keep {
        if let Some(value) = std::env::var_os(key) {
            env.push((OsString::from(key), value));
        }
    }
    env.push(("PPM_RS_HOME".into(), config.home.clone().into_os_string()));
    env.push(("PPM_SDK_HOST_GEN".into(), gen.to_string().into()));
    if config.test_ops {
        env.push(("PPM_SDK_HOST_TEST_OPS".into(), "1".into()));
    }
    env.extend(config.extra_env.iter().cloned());
    env
}

enum Read {
    Frame(Value),
    TooLarge(String),
    Error(String),
    Eof,
}

/// A frame read but not yet handed on: it waits behind a joined frame of its own key that is still being parsed.
enum Held {
    Ready(Read),
    Bytes(Vec<u8>),
}

/// Reads the host's stdout into frames. A frame that came in fragments (up to 1 GiB) is parsed on the blocking pool,
/// never on this task, so pings, events and approvals of other keys keep flowing while it parses (review a35c4c05,
/// a); frames of the same key wait behind it, so one key's order is kept.
fn spawn_reader(stdout: tokio::process::ChildStdout) -> mpsc::UnboundedReceiver<Read> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut stdout = stdout;
        let mut lines = LineReader::default();
        let mut frames = Reassembler::default();
        let mut buf = vec![0u8; 256 * 1024];
        let mut got = Vec::new();
        let mut parses: tokio::task::JoinSet<(String, Read)> = tokio::task::JoinSet::new();
        // Keys with a parse running, and what arrived for them meanwhile, in order.
        let mut held: HashMap<String, VecDeque<Held>> = HashMap::new();
        let parse = |parses: &mut tokio::task::JoinSet<(String, Read)>, key: String, bytes: Vec<u8>| {
            parses.spawn_blocking(move || {
                let read = match serde_json::from_slice::<Value>(&bytes) {
                    Ok(v) => Read::Frame(v),
                    Err(e) => Read::Error(FrameError::BadFrame(e.to_string()).to_string()),
                };
                (key, read)
            });
        };
        let mut eof = false;
        loop {
            tokio::select! {
                Some(done) = parses.join_next(), if !parses.is_empty() => {
                    let (key, read) = match done {
                        Ok(pair) => pair,
                        Err(e) => (String::new(), Read::Error(format!("frame parse failed: {e}"))),
                    };
                    let stop = matches!(read, Read::Error(_));
                    if tx.send(read).is_err() || stop {
                        return;
                    }
                    // Hand on what waited behind it, up to the next joined frame of that key.
                    let mut queue = held.remove(&key).unwrap_or_default();
                    while let Some(next) = queue.pop_front() {
                        match next {
                            Held::Ready(read) => {
                                if tx.send(read).is_err() {
                                    return;
                                }
                            }
                            Held::Bytes(bytes) => {
                                parse(&mut parses, key.clone(), bytes);
                                held.insert(key.clone(), queue);
                                break;
                            }
                        }
                    }
                }
                n = stdout.read(&mut buf), if !eof => {
                    let n = match n {
                        Ok(0) | Err(_) => {
                            eof = true;
                            if parses.is_empty() {
                                let _ = tx.send(Read::Eof);
                                return;
                            }
                            continue;
                        }
                        Ok(n) => n,
                    };
                    if let Err(e) = lines.push(&buf[..n], &mut got) {
                        let _ = tx.send(Read::Error(e.to_string()));
                        return;
                    }
                    for line in got.drain(..) {
                        let (key, item) = match frames.push_raw(&line) {
                            Ok(Some(Raw::Frame(v))) => (stream_key(&v), Held::Ready(Read::Frame(v))),
                            Ok(Some(Raw::TooLarge { key })) => (key.clone(), Held::Ready(Read::TooLarge(key))),
                            Ok(Some(Raw::Joined { key, bytes })) => (key, Held::Bytes(bytes)),
                            Ok(None) => continue,
                            Err(FrameError::LineTooLong) => (String::new(), Held::Ready(Read::Error("line too long".into()))),
                            Err(e) => (String::new(), Held::Ready(Read::Error(e.to_string()))),
                        };
                        if let Some(queue) = held.get_mut(&key) {
                            queue.push_back(item);
                            continue;
                        }
                        match item {
                            Held::Bytes(bytes) => {
                                held.insert(key.clone(), VecDeque::new());
                                parse(&mut parses, key, bytes);
                            }
                            Held::Ready(read) => {
                                let stop = matches!(read, Read::Error(_));
                                if tx.send(read).is_err() || stop {
                                    return;
                                }
                            }
                        }
                    }
                }
                else => {
                    let _ = tx.send(Read::Eof);
                    return;
                }
            }
        }
    });
    rx
}

/// One writer per pipe, interleaving frames per stream key (§2): a frame arriving while a large one is being
/// written goes out after at most one of its fragment lines.
fn spawn_writer(stdin: tokio::process::ChildStdin, log: LogFn) -> mpsc::UnboundedSender<(String, Vec<u8>)> {
    let (tx, mut rx) = mpsc::unbounded_channel::<(String, Vec<u8>)>();
    tokio::spawn(async move {
        let mut stdin = stdin;
        let mut queue = Interleaver::default();
        loop {
            if queue.is_empty() {
                match rx.recv().await {
                    Some((key, bytes)) => {
                        if queue.push(key, bytes) == Err(TooLarge) {
                            log("a frame over 1 GiB was not sent to the host");
                        }
                    }
                    None => return,
                }
            }
            while let Ok((key, bytes)) = rx.try_recv() {
                if queue.push(key, bytes) == Err(TooLarge) {
                    log("a frame over 1 GiB was not sent to the host");
                }
            }
            if let Some(line) = queue.next_line() {
                if stdin.write_all(&line).await.is_err() {
                    return;
                }
            }
        }
    });
    tx
}

fn spawn_stderr(shared: Arc<Shared>, stderr: tokio::process::ChildStderr) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            shared.log(&line);
            let mut tail = shared.stderr_tail.lock().unwrap_or_else(|e| e.into_inner());
            if tail.len() == 20 {
                tail.pop_front();
            }
            tail.push_back(line);
        }
    });
}

fn encode(frame: &Value) -> Vec<u8> {
    serde_json::to_vec(frame).expect("a Value always serializes")
}

async fn kill_and_wait(child: &mut Child) -> Option<std::process::ExitStatus> {
    let _ = child.start_kill();
    tokio::time::timeout(Duration::from_secs(5), child.wait()).await.ok().and_then(Result::ok)
}

async fn run_connection(
    shared: &Arc<Shared>,
    gen: u64,
    control: &mut mpsc::UnboundedReceiver<Control>,
) -> (End, Option<Instant>) {
    let config = &shared.config;
    let dir = match prepare_dir(&config.home) {
        Ok(dir) => dir,
        Err(e) => return (End::Fatal(format!("Claude is unavailable: cannot prepare the SDK host folder: {e}")), None),
    };
    let mut command = Command::new(&config.bun);
    command
        .arg(format!("--config={}", dir.join("bunfig.toml").display()))
        .arg("--no-env-file")
        .arg("--no-install")
        .arg(&config.script)
        .current_dir(&dir)
        .env_clear()
        .envs(host_env(config, gen))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            return (
                End::Fatal(format!(
                    "Claude is unavailable: cannot start the SDK host with `{}` ({e}); install Bun ≥ {}.{}.{}",
                    config.bun.display(),
                    config.bun_floor.0,
                    config.bun_floor.1,
                    config.bun_floor.2
                )),
                None,
            )
        }
    };
    #[cfg(windows)]
    if let Some(handle) = child.raw_handle() {
        // SAFETY: the handle belongs to `child`, which is alive and owned here.
        if !unsafe { proc::assign_to_job(handle as _) } {
            shared.log("could not put the SDK host in its Job object");
        }
    }
    let pid = child.id().unwrap_or(0);
    spawn_stderr(shared.clone(), child.stderr.take().expect("piped"));
    let mut reads = spawn_reader(child.stdout.take().expect("piped"));
    let writer = spawn_writer(child.stdin.take().expect("piped"), config.log.clone());

    // hello: protocol, generation and SDK version are checked before anything is sent.
    let hello = tokio::select! {
        read = tokio::time::timeout(config.hello_timeout, reads.recv()) => read,
        status = child.wait() => {
            return (End::Died { message: death_message(status.ok()) }, None);
        }
    };
    let hello = match hello {
        Ok(Some(Read::Frame(v))) if v.get("t").and_then(Value::as_str) == Some("hello") => v,
        Ok(Some(Read::Frame(_))) | Ok(Some(Read::TooLarge(_))) => {
            kill_and_wait(&mut child).await;
            return (End::Protocol("the first frame was not hello".into()), None);
        }
        Ok(Some(Read::Error(why))) => {
            kill_and_wait(&mut child).await;
            return (End::Protocol(why), None);
        }
        Ok(Some(Read::Eof)) | Ok(None) => {
            let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.ok().and_then(Result::ok);
            if status.is_none() {
                kill_and_wait(&mut child).await;
            }
            return (End::Died { message: death_message(status) }, None);
        }
        Err(_) => {
            kill_and_wait(&mut child).await;
            return (End::Hung, None);
        }
    };
    let sdk = hello.get("sdk").and_then(Value::as_str).unwrap_or_default().to_owned();
    let bad = if hello.get("protocol").and_then(Value::as_u64) != Some(PROTOCOL) {
        Some(format!("Claude is unavailable: the SDK host speaks protocol {}, not {PROTOCOL}", hello["protocol"]))
    } else if hello.get("gen").and_then(Value::as_u64) != Some(gen) {
        Some(format!("Claude is unavailable: the SDK host answered for generation {}, not {gen}", hello["gen"]))
    } else if let Some(reason) = bun_too_old(hello.get("bun").and_then(Value::as_str).unwrap_or_default(), config.bun_floor) {
        Some(reason)
    } else if sdk != config.expected_sdk {
        Some(if sdk.is_empty() {
            "Claude is unavailable: the SDK host could not load @anthropic-ai/claude-agent-sdk".to_owned()
        } else {
            format!("Claude is unavailable: the SDK host loaded SDK {sdk}, not {}", config.expected_sdk)
        })
    } else {
        None
    };
    if let Some(reason) = bad {
        kill_and_wait(&mut child).await;
        return (End::Fatal(reason), None);
    }

    let (out_tx, mut out_rx) = mpsc::unbounded_channel();
    *shared.conn.lock().unwrap_or_else(|e| e.into_inner()) = Some((gen, out_tx));
    let bun = hello.get("bun").and_then(Value::as_str).unwrap_or_default().to_owned();
    shared.set_state(HostState::Ready { gen, pid, sdk, bun });
    let ready_at = Instant::now();

    let mut pending: HashMap<u64, oneshot::Sender<Result<Value, HostError>>> = HashMap::new();
    let mut ping: Option<(u64, tokio::time::Instant)> = None;
    let mut misses = 0u32;
    let mut strikes = 0u32;
    let mut ticker = tokio::time::interval(config.ping_every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;
    let far = tokio::time::Instant::now() + Duration::from_secs(365 * 24 * 3600);

    let send = |frame: &Value| {
        let _ = writer.send((stream_key(frame), encode(frame)));
    };

    let end = loop {
        let deadline = ping.map(|(_, at)| at).unwrap_or(far);
        tokio::select! {
            read = reads.recv() => match read {
                Some(Read::Frame(frame)) => {
                    if let Some(id) = frame.get("id").and_then(Value::as_u64).filter(|_| frame["t"] == "res") {
                        if ping.is_some_and(|(p, _)| p == id) {
                            ping = None;
                            misses = 0;
                            let rss = frame["result"]["rss"].as_u64().unwrap_or(0);
                            let idle = frame["result"]["queries"].as_u64() == Some(0) && shared.watchers().is_empty();
                            strikes = if rss > config.rss_limit && idle { strikes + 1 } else { 0 };
                            if strikes >= config.rss_strikes {
                                shared.log(&format!("RSS {rss} over {} with no query live: recycling", config.rss_limit));
                                stop_gracefully(shared, &mut child, &send).await;
                                break End::Recycled;
                            }
                        } else if let Some(answer) = pending.remove(&id) {
                            let _ = answer.send(answer_of(&frame));
                        }
                    } else {
                        route(shared, gen, frame);
                    }
                }
                Some(Read::TooLarge(key)) => {
                    if let Some(id) = key.strip_prefix("id:").and_then(|n| n.parse::<u64>().ok()) {
                        if let Some(answer) = pending.remove(&id) {
                            let _ = answer.send(Err(HostError::TooLarge));
                        }
                    } else if let Some(q) = key.strip_prefix("q:") {
                        if let Some(w) = shared.watchers().get(q) {
                            let _ = w.tx.send(QueryEvent::TooLarge);
                        }
                    }
                }
                Some(Read::Error(why)) => {
                    shared.log(&format!("protocol error: {why}; restarting the host"));
                    kill_and_wait(&mut child).await;
                    break End::Protocol(why);
                }
                Some(Read::Eof) | None => {
                    // Learn of the death from the process exit, not from the pipe alone.
                    let status = match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
                        Ok(status) => status.ok(),
                        Err(_) => kill_and_wait(&mut child).await,
                    };
                    break End::Died { message: death_message(status) };
                }
            },
            out = out_rx.recv() => match out {
                Some(Outgoing::Request { op, args, answer }) => {
                    let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
                    pending.insert(id, answer);
                    send(&json!({"t":"req","id":id,"op":op,"args":args}));
                }
                Some(Outgoing::Reply { frame }) => send(&frame),
                None => {}
            },
            _ = ticker.tick() => {
                if cfg!(windows) {
                    shared.clis.snapshot();
                }
                if ping.is_none() {
                    let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
                    ping = Some((id, tokio::time::Instant::now() + config.ping_timeout));
                    send(&json!({"t":"req","id":id,"op":"host.ping","args":{}}));
                }
            }
            _ = tokio::time::sleep_until(deadline), if ping.is_some() => {
                ping = None;
                misses += 1;
                shared.log(&format!("ping {misses} of {} missed", config.ping_misses));
                if misses >= config.ping_misses {
                    kill_and_wait(&mut child).await;
                    break End::Hung;
                }
            }
            status = child.wait() => {
                break End::Died { message: death_message(status.ok()) };
            }
            c = control.recv() => match c {
                Some(Control::Shutdown(done)) => {
                    stop_gracefully(shared, &mut child, &send).await;
                    break End::Shutdown(done);
                }
                Some(Control::Retry) => {}
                None => {
                    kill_and_wait(&mut child).await;
                    let (done, _) = oneshot::channel();
                    break End::Shutdown(done);
                }
            },
        }
    };
    *shared.conn.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let message = match &end {
        End::Died { message } => message.clone(),
        _ => "the SDK host stopped".to_owned(),
    };
    for (_, answer) in pending.drain() {
        let _ = answer.send(Err(HostError::HostDied { gen, message: message.clone() }));
    }
    (end, Some(ready_at))
}

/// `host.shutdown`: the host closes every query and waits for its CLIs; Rust kills it after the grace + 1 s.
async fn stop_gracefully(shared: &Shared, child: &mut Child, send: &impl Fn(&Value)) {
    let grace = shared.config.shutdown_grace;
    let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
    send(&json!({"t":"req","id":id,"op":"host.shutdown","args":{"graceMs":grace.as_millis() as u64}}));
    if tokio::time::timeout(grace + Duration::from_secs(1), child.wait()).await.is_err() {
        kill_and_wait(child).await;
    }
}

fn answer_of(frame: &Value) -> Result<Value, HostError> {
    if frame.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(frame.get("result").cloned().unwrap_or(Value::Null));
    }
    let error = frame.get("error").cloned().unwrap_or(Value::Null);
    let code = error.get("code").and_then(Value::as_str).unwrap_or("error").to_owned();
    if code == "too_large" {
        return Err(HostError::TooLarge);
    }
    let message = error.get("message").and_then(Value::as_str).unwrap_or("the SDK host refused the op").to_owned();
    Err(HostError::Op { code, message })
}

/// `ev`, `call` and `cancel` frames go to their query's watcher; `spawned`/`exit` also feed the CLI registry.
fn route(shared: &Shared, gen: u64, frame: Value) {
    let kind = frame.get("t").and_then(Value::as_str).unwrap_or_default();
    let q = frame.get("q").and_then(Value::as_str).unwrap_or_default().to_owned();
    let event = match kind {
        "ev" => match frame.get("kind").and_then(Value::as_str).unwrap_or_default() {
            "message" => QueryEvent::Message(frame.get("msg").cloned().unwrap_or(Value::Null)),
            "spawned" => {
                let pid = frame.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;
                let start = frame.get("startTime").and_then(Value::as_str).map(str::to_owned);
                let session = shared.watchers().get(&q).and_then(|w| w.session.clone());
                if pid != 0 {
                    shared.clis.record(session.as_deref(), &q, pid, start.clone());
                }
                QueryEvent::Spawned { pid, start: start.or_else(|| proc::start_time(pid)) }
            }
            "stderr" => QueryEvent::Stderr(frame.get("line").and_then(Value::as_str).unwrap_or_default().to_owned()),
            "end" => QueryEvent::End { error: frame.get("error").filter(|e| !e.is_null()).cloned() },
            "exit" => {
                let mine = shared.clis.all().into_iter().filter(|r| r.q == q);
                for r in mine {
                    if !proc::alive(r.pid, r.start.as_deref()) {
                        shared.clis.exited(r.pid);
                    }
                }
                QueryEvent::Exit {
                    code: frame.get("code").and_then(Value::as_i64),
                    signal: frame.get("signal").and_then(Value::as_str).map(str::to_owned),
                }
            }
            other => {
                shared.log(&format!("unknown event kind {other}"));
                return;
            }
        },
        "call" if frame.get("gen").and_then(Value::as_u64) == Some(gen) => {
            let id = frame.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
            QueryEvent::Call { gen, id, call: frame }
        }
        "cancel" => {
            QueryEvent::Cancel { gen, id: frame.get("id").and_then(Value::as_str).unwrap_or_default().to_owned() }
        }
        other => {
            shared.log(&format!("unexpected {other} frame dropped"));
            return;
        }
    };
    let watchers = shared.watchers();
    match watchers.get(&q) {
        Some(w) => {
            let _ = w.tx.send(event);
        }
        None if matches!(event, QueryEvent::Call { .. }) => {
            shared.log("a call for a query nobody watches was dropped");
        }
        None => {}
    }
}

#[cfg(test)]
mod bun_floor_tests {
    use super::*;

    #[test]
    fn bun_older_than_the_floor_is_refused_with_the_fix() {
        let unix = (1, 3, 11);
        assert_eq!(bun_too_old("1.3.11", unix), None);
        assert_eq!(bun_too_old("1.3.13", unix), None);
        assert_eq!(bun_too_old("1.4.0", unix), None);
        assert_eq!(bun_too_old("2.0.0", unix), None);
        assert_eq!(bun_too_old("1.3.12-canary.5+abc", unix), None);
        let old = bun_too_old("1.3.10", unix).unwrap();
        assert!(old.starts_with("Claude is unavailable: Bun 1.3.10 is older than 1.3.11"), "{old}");
        assert!(old.contains("bun upgrade"), "{old}");
        assert!(bun_too_old("1.2.23", unix).is_some());
        let windows = (1, 4, 4);
        assert!(bun_too_old("1.3.12", windows).unwrap().contains("older than 1.4.4"));
        assert_eq!(bun_too_old("1.4.4", windows), None);
        assert_eq!(bun_too_old("1.4.4+abc", windows), None, "build metadata does not order (semver)");
        assert_eq!(bun_too_old("1.4.5-canary.1", windows), None);
        for odd in ["", "nightly", "1.3", "1.x.2"] {
            assert!(bun_too_old(odd, unix).unwrap().contains("unreadable"), "{odd}");
        }
    }

    /// As TS `bunRuntimeAdvisory` (`Bun.semver.order(version, "1.4.4") < 0`): a prerelease of the floor comes before it.
    #[test]
    fn a_prerelease_of_the_floor_is_older_than_the_floor() {
        let windows = (1, 4, 4);
        let canary = bun_too_old("1.4.4-canary.3+f1c4a8b4b", windows).expect("1.4.4-canary is below 1.4.4");
        assert!(canary.contains("older than 1.4.4"), "{canary}");
        assert!(bun_too_old("1.3.11-canary.1", (1, 3, 11)).is_some());
        assert_eq!(bun_too_old("1.3.11+abc", (1, 3, 11)), None);
    }
}
