//! The TypeScript processes behind `find_references`: one for each checkout, shared by every chat, [`Limits::max`] at a time.
//!
//! Each holds a gigabyte or more, so one ends after [`Limits::idle`] without a question, when another checkout needs its place, when
//! the machine runs short of memory and when it grew past [`Limits::rss_mb`]. It never outlives the server: a stop kills it, and
//! after a `kill -9` it finds its stdin closed or its parent changed (`worker.cjs`), or, caught in a loop inside TypeScript, is
//! stopped by name when the next server starts ([`Pool::sweep`]).
use crate::user_scope;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{oneshot, watch, Notify, OnceCell},
    time::{timeout, Instant},
};

const WORKER: &str = include_str!("worker.cjs");
/// The worker comes as the first line of stdin: a Windows command line ends at 32,767 characters.
const BOOT: &str = "const lines=require('node:readline').createInterface({input:process.stdin});lines.once('line',(l)=>new Function('require','lines',JSON.parse(l))(require,lines))";
/// `--permission` came with this one. It keeps the process to reading the checkout; it does not stop the network or a socket.
const MIN_NODE: (u32, u32) = (22, 13);
const HEAP_MB: u32 = 3072;
const SCOPE_LIMIT: &str = "MemoryMax=4G";
/// What the machine must still have in physical memory for a new process: `memory_guard` counts swap as free.
const MIN_AVAILABLE_KB: u64 = 4 * 1024 * 1024;
const STOPPED: &str = "PPM is stopping, so references were not looked up.";

pub(super) struct Limits {
    pub idle: Duration,
    pub max: usize,
    /// The whole of a call: waiting for a place and for the questions before it, loading, finding. Under the MCP server's 60 s.
    pub wait: Duration,
    /// One question; past it the process is stuck.
    pub busy: Duration,
    pub rss_mb: u64,
    pub script: &'static str,
    /// Why no process may start now, given the free memory (GB) under which PPM holds heavy commands.
    pub no_room: fn(f64) -> Option<String>,
}

impl Default for Limits {
    fn default() -> Self {
        Self { idle: Duration::from_secs(180), max: 2, wait: Duration::from_secs(50), busy: Duration::from_secs(180), rss_mb: 2560, script: WORKER, no_room }
    }
}

fn no_room(block_free_gb: f64) -> Option<String> {
    let commit = crate::metrics::read_system_commit().map(|c| c.free_mb);
    let available = crate::metrics::available_memory_kb();
    let held = commit.is_some_and(|mb| crate::memory_guard::config::below_free_gb(mb, block_free_gb));
    if !held && available.is_none_or(|kb| kb >= MIN_AVAILABLE_KB) {
        return None;
    }
    let free = available.map(|kb| kb as f64 / 1024.0 / 1024.0).or(commit.map(|mb| mb as f64 / 1024.0)).unwrap_or(0.0);
    Some(format!("Not started: the machine has {free:.1} GB of memory left and TypeScript needs about 2 GB for a large checkout. Use rg now, or memory_wait and call again."))
}

pub(super) struct Question {
    pub root: PathBuf,
    /// The checkout and where its `node_modules` links lead: all the process may read.
    pub reads: Vec<PathBuf>,
    pub symbol: String,
    pub block_free_gb: f64,
}

struct Job {
    question: Question,
    answer: oneshot::Sender<Result<Value, String>>,
}

#[derive(Default)]
struct Entry {
    queue: VecDeque<Job>,
    /// Set while its process waits for a question.
    idle_since: Option<Instant>,
    /// On its way out: takes no more questions, and holds its place until its process is gone.
    closing: bool,
    wake: Arc<Notify>,
}

struct Inner {
    limits: Limits,
    /// Names this PPM's scopes apart from another PPM's on the machine.
    tag: String,
    entries: Mutex<HashMap<PathBuf, Entry>>,
    /// A place came free, or a process became idle and may be asked to leave.
    changed: Notify,
    stopped: watch::Sender<bool>,
    started: AtomicU64,
    swept: OnceCell<()>,
}

#[derive(Clone)]
pub(crate) struct Pool(Arc<Inner>);

enum Next {
    Ask(Job),
    Idle,
    Close,
}

impl Pool {
    pub(crate) fn for_home(home: &Path) -> Self {
        Self::with(home, Limits::default())
    }

    pub(super) fn with(home: &Path, limits: Limits) -> Self {
        Self(Arc::new(Inner {
            limits,
            tag: home_tag(home),
            entries: Default::default(),
            changed: Notify::new(),
            stopped: watch::channel(false).0,
            started: AtomicU64::new(0),
            swept: OnceCell::new(),
        }))
    }

    pub(super) async fn ask(&self, question: Question) -> Result<Value, String> {
        let wait = self.0.limits.wait;
        timeout(wait, self.ask_in_turn(question)).await.unwrap_or_else(|_| {
            Err(format!(
                "No answer within {} s: TypeScript is still reading this checkout, or is busy with other questions. Nothing was found or ruled out. Call again in a moment, or use rg.",
                wait.as_secs()
            ))
        })
    }

    async fn ask_in_turn(&self, question: Question) -> Result<Value, String> {
        let root = question.root.clone();
        let (answer, answered) = oneshot::channel();
        let mut job = Job { question, answer };
        loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            match self.place(&root, job) {
                Ok(()) => break,
                Err(back) => job = back,
            }
            changed.await;
        }
        answered.await.unwrap_or_else(|_| Err(STOPPED.into()))
    }

    /// Puts the job in its checkout's queue, starting that one's process when there is a place for it. Hands the job back when it
    /// has to wait, having asked the process idle the longest to leave.
    fn place(&self, root: &Path, job: Job) -> Result<(), Job> {
        let mut entries = self.0.entries.lock().unwrap();
        if *self.0.stopped.borrow() {
            return Ok(()); // the dropped job answers for itself
        }
        if let Some(entry) = entries.get_mut(root) {
            if entry.closing {
                return Err(job);
            }
            entry.queue.push_back(job);
            entry.idle_since = None;
            entry.wake.notify_one();
            return Ok(());
        }
        if entries.len() < self.0.limits.max {
            let mut entry = Entry::default();
            entry.queue.push_back(job);
            tokio::spawn(run(self.clone(), root.to_owned(), entry.wake.clone()));
            entries.insert(root.to_owned(), entry);
            return Ok(());
        }
        if !entries.values().any(|e| e.closing) {
            if let Some(entry) = entries.values_mut().filter(|e| e.idle_since.is_some()).min_by_key(|e| e.idle_since) {
                entry.closing = true;
                entry.wake.notify_one();
            }
        }
        Err(job)
    }

    fn next(&self, root: &Path, has_worker: bool) -> Next {
        let mut entries = self.0.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(root) else { return Next::Close };
        if *self.0.stopped.borrow() {
            return Next::Close;
        }
        while let Some(job) = entry.queue.pop_front() {
            // Whoever asked has given up (its time ran out, its turn was stopped).
            if !job.answer.is_closed() {
                return Next::Ask(job);
            }
        }
        if entry.closing || !has_worker {
            entry.closing = true;
            return Next::Close;
        }
        if entry.idle_since.is_none() {
            entry.idle_since = Some(Instant::now());
            self.0.changed.notify_waiters();
        }
        Next::Idle
    }

    fn close_if_idle(&self, pick: impl Fn(&Path) -> bool) {
        for (root, entry) in self.0.entries.lock().unwrap().iter_mut() {
            if entry.idle_since.is_some() && pick(root) {
                entry.closing = true;
                entry.wake.notify_one();
            }
        }
    }

    /// The machine is short of memory: what nobody is asking goes now.
    pub(crate) fn close_idle(&self) {
        self.close_if_idle(|_| true);
    }

    /// The server stops: no process is left behind.
    pub(crate) async fn stop(&self) {
        self.0.stopped.send_replace(true);
        self.0.entries.lock().unwrap().values().for_each(|e| e.wake.notify_one());
        self.0.changed.notify_waiters();
        let gone = async {
            loop {
                let changed = self.0.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if self.0.entries.lock().unwrap().is_empty() {
                    return;
                }
                changed.await;
            }
        };
        let _ = timeout(Duration::from_secs(3), gone).await;
    }

    /// Stops what an earlier server of this same PPM home left behind, by unit name. Before the first process starts, once.
    pub(crate) async fn sweep(&self) {
        self.0
            .swept
            .get_or_init(|| async {
                if !user_scope::available().await {
                    return;
                }
                let mut stop = Command::new("systemctl");
                stop.args(["--user", "stop", &format!("{}*.scope", self.unit_prefix())])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true);
                let _ = timeout(Duration::from_secs(10), stop.status()).await;
            })
            .await;
    }

    fn unit_prefix(&self) -> String {
        format!("ppm-rs-refs-{}-", self.0.tag)
    }

    async fn start(&self, question: &Question) -> Result<Worker, String> {
        if let Some(why) = (self.0.limits.no_room)(question.block_free_gb) {
            return Err(why);
        }
        self.sweep().await;
        let mut command = node_command(&find_node().await?, &question.reads);
        let scoped = user_scope::available().await;
        if scoped {
            let n = self.0.started.fetch_add(1, Ordering::Relaxed) + 1;
            let unit = format!("{}{}-{n}", self.unit_prefix(), std::process::id());
            command = user_scope::wrap(command, Some(&unit), &[SCOPE_LIMIT.into()]);
        }
        let worker = Worker::start(command, question.reads.clone(), self.0.limits.script).await?;
        log_info!("references", "TypeScript process started (pid {}) for {}", worker.pid(), question.root.display());
        Ok(worker)
    }

    async fn answer(&self, slot: &mut Option<Worker>, job: Job) {
        let mut outcome = Err("TypeScript was replaced again while it was being loaded. Call again.".to_owned());
        for _ in 0..2 {
            if slot.as_ref().is_some_and(|w| w.reads != job.question.reads) {
                end(slot).await; // `node_modules` leads somewhere else now
            }
            if slot.is_none() {
                match self.start(&job.question).await {
                    Ok(w) => *slot = Some(w),
                    Err(e) => {
                        outcome = Err(e);
                        break;
                    }
                }
            }
            let worker = slot.as_mut().expect("started above");
            match timeout(self.0.limits.busy, worker.ask(&job.question.symbol)).await {
                Ok(Ok(said)) if said["restart"] == true => {
                    end(slot).await;
                    continue;
                }
                Ok(Ok(mut said)) => {
                    let grown = said["rssMb"].as_u64().is_some_and(|mb| mb > self.0.limits.rss_mb);
                    outcome = if said["ok"] == true {
                        Ok(said["result"].take())
                    } else {
                        let error = said["error"].as_str().unwrap_or("no reason given");
                        if said["refused"] != true {
                            log_warn!("references", "{} in {}: {error}", job.question.symbol, job.question.root.display());
                        }
                        Err(if said["refused"] == true { error.to_owned() } else { format!("TypeScript failed on this question: {}", error.lines().next().unwrap_or_default()) })
                    };
                    let _ = job.answer.send(outcome);
                    if grown {
                        end(slot).await;
                    }
                    return;
                }
                Ok(Err(why)) => outcome = Err(why),
                Err(_) => outcome = Err(format!("TypeScript was stuck on this question for {} s and was stopped. Use rg for it.", self.0.limits.busy.as_secs())),
            }
            end(slot).await;
            break;
        }
        if let Err(why) = &outcome {
            log_warn!("references", "{} in {}: {why}", job.question.symbol, job.question.root.display());
        }
        let _ = job.answer.send(outcome);
    }
}

/// One checkout's queue, answered in order by its one process, until it is idle for long enough or asked to leave.
async fn run(pool: Pool, root: PathBuf, wake: Arc<Notify>) {
    let mut worker = None;
    let mut stopped = pool.0.stopped.subscribe();
    loop {
        match pool.next(&root, worker.is_some()) {
            Next::Ask(job) => tokio::select! {
                _ = async { let _ = stopped.wait_for(|s| *s).await; } => break,
                _ = pool.answer(&mut worker, job) => {}
            },
            Next::Idle => {
                if timeout(pool.0.limits.idle, wake.notified()).await.is_err() {
                    pool.close_if_idle(|r| r == root);
                }
            }
            Next::Close => break,
        }
    }
    if worker.is_some() {
        end(&mut worker).await;
        log_info!("references", "TypeScript process ended for {}", root.display());
    }
    pool.0.entries.lock().unwrap().remove(&root);
    pool.0.changed.notify_waiters();
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    /// The end of what it said on stderr: a heap that ran out is told there.
    stderr: tokio::task::JoinHandle<String>,
    reads: Vec<PathBuf>,
    asked: u64,
    /// Ends with the server there, as the scope and the parent check do elsewhere.
    #[cfg(windows)]
    _tree: crate::win_proc_tree::CliProcessTree,
}

impl Worker {
    async fn start(command: Vec<OsString>, reads: Vec<PathBuf>, script: &str) -> Result<Self, String> {
        let mut cmd = Command::new(&command[0]);
        cmd.args(&command[1..]).env_clear().current_dir(std::env::temp_dir());
        // Nothing of the server's own: no token, no NODE_OPTIONS, no NOTIFY_SOCKET. `systemd-run --user` needs XDG_RUNTIME_DIR.
        for key in ["PATH", "HOME", "LANG", "TMPDIR", "XDG_RUNTIME_DIR", "SystemRoot", "TEMP"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| format!("The TypeScript process could not start: {e}"))?;
        let mut stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut err = child.stderr.take().unwrap();
        let stderr = tokio::spawn(async move {
            let (mut kept, mut buf) = (Vec::new(), [0u8; 4096]);
            while let Ok(n @ 1..) = err.read(&mut buf).await {
                kept.extend_from_slice(&buf[..n]);
                let extra = kept.len().saturating_sub(8 * 1024);
                kept.drain(..extra);
            }
            String::from_utf8_lossy(&kept).into_owned()
        });
        #[cfg(windows)]
        let _tree = crate::win_proc_tree::CliProcessTree::attach(child.id());
        // A process that died at once says why when it is asked.
        let _ = stdin.write_all(format!("{}\n", json!(script)).as_bytes()).await;
        Ok(Self {
            child,
            stdin,
            stdout,
            stderr,
            reads,
            asked: 0,
            #[cfg(windows)]
            _tree,
        })
    }

    fn pid(&self) -> u32 {
        self.child.id().unwrap_or(0)
    }

    async fn ask(&mut self, symbol: &str) -> Result<Value, String> {
        self.asked += 1;
        let _ = self.stdin.write_all(format!("{}\n", json!({"id": self.asked, "symbol": symbol})).as_bytes()).await;
        while let Ok(Some(line)) = self.stdout.next_line().await {
            if let Ok(said) = serde_json::from_str::<Value>(&line) {
                if said["id"] == self.asked {
                    return Ok(said);
                }
            }
        }
        let status = timeout(Duration::from_secs(5), self.child.wait()).await.ok().and_then(Result::ok);
        let said = timeout(Duration::from_secs(1), &mut self.stderr).await.ok().and_then(Result::ok).unwrap_or_default();
        if said.contains("heap out of memory") || killed(status) {
            return Err(format!("TypeScript needed more than the {} GB it may use for this checkout and was stopped. Use rg here.", HEAP_MB / 1024));
        }
        let last = said.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("it said nothing");
        Err(format!("The TypeScript process stopped: {last}"))
    }
}

/// SIGKILL is how a scope past its `MemoryMax` ends.
fn killed(status: Option<std::process::ExitStatus>) -> bool {
    #[cfg(unix)]
    return status.is_some_and(|s| std::os::unix::process::ExitStatusExt::signal(&s) == Some(9));
    #[cfg(not(unix))]
    return status.is_none();
}

async fn end(slot: &mut Option<Worker>) {
    if let Some(mut worker) = slot.take() {
        let _ = worker.child.start_kill();
        let _ = timeout(Duration::from_secs(5), worker.child.wait()).await;
    }
}

fn node_command(node: &Path, reads: &[PathBuf]) -> Vec<OsString> {
    let mut out: Vec<OsString> = vec![node.into(), "--permission".into()];
    for dir in reads {
        for tail in ["", "/*"] {
            let mut allow = OsString::from("--allow-fs-read=");
            allow.push(dir);
            allow.push(tail);
            out.push(allow);
        }
    }
    out.extend([format!("--max-old-space-size={HEAP_MB}").into(), "-e".into(), BOOT.into()]);
    out.extend(reads.iter().map(OsString::from));
    out
}

/// `v22.13.1` → (22, 13).
fn node_version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.trim().strip_prefix('v')?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Where Node may be: the PATH of a service holds few of a shell's folders.
fn node_places(on_path: Option<PathBuf>, home: &Path) -> Vec<PathBuf> {
    let mut nvm: Vec<_> = std::fs::read_dir(home.join(".nvm/versions/node"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((node_version(&e.file_name().to_string_lossy())?, e.path().join("bin/node"))))
        .collect();
    nvm.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
    let known = [home.join(".volta/bin/node"), "/usr/local/bin/node".into(), "/opt/homebrew/bin/node".into()];
    on_path.into_iter().chain(nvm.into_iter().map(|(_, p)| p)).chain(known).filter(|p| p.is_file()).collect()
}

async fn find_node() -> Result<PathBuf, String> {
    static FOUND: Mutex<Option<PathBuf>> = Mutex::new(None);
    if let Some(node) = FOUND.lock().unwrap().clone().filter(|p| p.is_file()) {
        return Ok(node);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let mut too_old = None;
    for node in node_places(crate::storage::platform_win::which_in_path("node", None), &home) {
        let asked = Command::new(&node).arg("--version").stdin(Stdio::null()).kill_on_drop(true).output();
        let Ok(Ok(out)) = timeout(Duration::from_secs(5), asked).await else { continue };
        match node_version(&String::from_utf8_lossy(&out.stdout)) {
            Some(version) if version >= MIN_NODE => {
                *FOUND.lock().unwrap() = Some(node.clone());
                return Ok(node);
            }
            Some((major, minor)) => too_old = too_old.or(Some(format!(" The newest one found is {major}.{minor}, at {}.", node.display()))),
            None => {}
        }
    }
    Err(format!("find_references needs Node.js {}.{} or later on this machine.{} Use rg meanwhile.", MIN_NODE.0, MIN_NODE.1, too_old.unwrap_or_default()))
}

#[cfg(target_os = "linux")]
fn home_tag(home: &Path) -> String {
    crate::chat_session_processes::instance_tag(&std::fs::canonicalize(home).unwrap_or_else(|_| home.into()).to_string_lossy())
}
#[cfg(not(target_os = "linux"))]
fn home_tag(_home: &Path) -> String {
    String::new()
}

#[cfg(test)]
#[path = "pool_tests.rs"]
mod tests;
