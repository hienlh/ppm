//! One child process running one script (`script-process.ts`; `harness.js` is its side of the
//! protocol, the reference's harness byte for byte). This side spawns it, answers its `ctx` calls,
//! reads its output line by line, and stops it: `stop()` aborts `ctx.signal` and SIGKILLs it if it has
//! not finished within the grace period.
//!
//! The protocol is JSON lines over the channel Bun's `process.send` uses: a socket pair whose child
//! end is handed over as `NODE_CHANNEL_FD` in JSON mode (what a Node `fork` does), made inheritable
//! in the forked child only, so no other process PPM spawns at the same moment can inherit it.
use super::log::{read_lines, MAX_READ_LINE_BYTES};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, watch},
};

pub const HARNESS: &str = include_str!("harness.js");

/// Variables a child must not inherit. `NOTIFY_SOCKET` once let a child tell systemd PPM was stopping.
const WITHHELD_ENV: [&str; 4] = ["NOTIFY_SOCKET", "LISTEN_FDS", "LISTEN_PID", "LISTEN_FDNAMES"];

/// The whole `init` message, serialised by the caller so every object keeps the key order the
/// script will read (`ctx.state`, `ctx.inputs`).
pub struct ScriptInit {
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct ScriptExit {
    pub code: Option<i32>,
    /// The harness reported `done`: the script's function returned or threw.
    pub finished: bool,
    /// What the script threw, or why it ended without finishing. Not yet masked.
    pub error: Option<String>,
    /// `ctx.state` as JSON when the script finished.
    pub state: Option<String>,
    /// Set when PPM ended the run: a stop, a timeout, a missed heartbeat.
    pub stop_reason: Option<String>,
}

pub type OnLine = Arc<dyn Fn(&str, bool) + Send + Sync>;
pub type OnCall = Arc<dyn Fn(String, Value) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

pub struct SpawnOptions {
    pub init: ScriptInit,
    pub cwd: PathBuf,
    /// Put in the child's environment, so a restarted PPM can tell its own leftover child apart.
    pub token: String,
    pub on_call: OnCall,
    pub on_line: OnLine,
    /// Kill the child when no heartbeat came for this long. Off when unset.
    pub heartbeat_timeout: Option<Duration>,
}

enum Cmd {
    Send(String),
    Kill,
}

#[derive(Clone)]
pub struct ScriptProcess {
    pub pid: u32,
    commands: mpsc::UnboundedSender<Cmd>,
    exited: watch::Receiver<Option<ScriptExit>>,
    stop_reason: Arc<Mutex<Option<String>>>,
}

impl ScriptProcess {
    pub fn spawn(opts: SpawnOptions) -> std::io::Result<Self> {
        let (parent, child_end) = std::os::unix::net::UnixStream::pair()?;
        let fd = child_end.as_raw_fd();
        let mut cmd = Command::new(std::env::var_os("PPM_RS_BUN").unwrap_or_else(|| "bun".into()));
        cmd.arg("--eval").arg(HARNESS).current_dir(&opts.cwd);
        cmd.env_clear();
        for (k, v) in std::env::vars_os() {
            if !k.to_str().is_some_and(|k| WITHHELD_ENV.contains(&k)) {
                cmd.env(k, v);
            }
        }
        cmd.env("BUN_BE_BUN", "1").env("PPM_SCHEDULE_RUN", &opts.token).env("NODE_CHANNEL_FD", fd.to_string()).env("NODE_CHANNEL_SERIALIZATION_MODE", "json");
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // SAFETY: runs in the forked child before exec and only clears close-on-exec on its own copy of the channel.
        unsafe {
            cmd.as_std_mut().pre_exec(move || {
                let borrowed = std::os::fd::BorrowedFd::borrow_raw(fd);
                rustix::io::fcntl_setfd(borrowed, rustix::io::FdFlags::empty()).map_err(std::io::Error::from)
            });
        }
        let mut child = cmd.spawn()?;
        drop(child_end);
        let pid = child.id().ok_or_else(|| std::io::Error::other("the child exited at once"))?;
        parent.set_nonblocking(true)?;
        let socket = tokio::net::UnixStream::from_std(parent)?;
        let (read_half, mut write_half) = socket.into_split();
        let mut stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (commands, mut inbox) = mpsc::unbounded_channel::<Cmd>();
        let (exit_tx, exited) = watch::channel(None);
        let stop_reason = Arc::new(Mutex::new(None::<String>));

        let line_readers = {
            let (a, b) = (opts.on_line.clone(), opts.on_line.clone());
            tokio::spawn(async move {
                let one = tokio::spawn(async move { read_lines(stdout, |l, c| a(l, c), MAX_READ_LINE_BYTES).await });
                let two = tokio::spawn(async move { read_lines(stderr, |l, c| b(l, c), MAX_READ_LINE_BYTES).await });
                let _ = tokio::join!(one, two);
            })
        };

        let driver_reason = stop_reason.clone();
        let tx = commands.clone();
        tokio::spawn(async move {
            let init = opts.init;
            let mut lines = BufReader::new(read_half).lines();
            let mut done: Option<(Option<String>, Option<String>)> = None;
            let mut last_beat = Instant::now();
            let mut beat = tokio::time::interval(opts.heartbeat_timeout.map_or(Duration::from_secs(3600), |l| l.min(Duration::from_secs(5))));
            let mut ipc_open = true;
            let status = loop {
                tokio::select! {
                    status = child.wait() => break status.ok().and_then(|s| s.code()),
                    line = lines.next_line(), if ipc_open => match line {
                        Ok(Some(text)) => {
                            let Ok(m) = serde_json::from_str::<Value>(&text) else { continue };
                            match m["t"].as_str() {
                                Some("ready") => {
                                    let _ = tx.send(Cmd::Send(init.message.clone()));
                                }
                                Some("hb") => last_beat = Instant::now(),
                                Some("call") => {
                                    let (id, method, params) = (m["id"].clone(), m["method"].as_str().unwrap_or("").to_owned(), m["params"].clone());
                                    let (on_call, tx) = (opts.on_call.clone(), tx.clone());
                                    tokio::spawn(async move {
                                        let reply = match on_call(method, params).await {
                                            Ok(value) => json!({"t":"result","id":id,"ok":true,"value":value}),
                                            Err(e) => json!({"t":"result","id":id,"ok":false,"error":e}),
                                        };
                                        let _ = tx.send(Cmd::Send(reply.to_string()));
                                    });
                                }
                                Some("done") => {
                                    done = Some((m["state"].as_str().map(str::to_owned), m["error"].as_str().map(str::to_owned)));
                                    stdin = None; // the harness exits once its stdin closes
                                }
                                _ => {}
                            }
                        }
                        _ => ipc_open = false,
                    },
                    cmd = inbox.recv() => match cmd {
                        Some(Cmd::Send(v)) => {
                            if ipc_open && write_half.write_all(format!("{v}\n").as_bytes()).await.is_err() {
                                ipc_open = false;
                            }
                        }
                        Some(Cmd::Kill) => { let _ = child.start_kill(); }
                        None => {}
                    },
                    _ = beat.tick() => {
                        if let Some(limit) = opts.heartbeat_timeout {
                            if last_beat.elapsed() > limit {
                                driver_reason.lock().unwrap().get_or_insert_with(|| format!("no heartbeat for {} s", (limit.as_secs_f64()).round() as u64));
                                let _ = child.start_kill();
                            }
                        }
                    }
                }
            };
            drop(stdin);
            let _ = line_readers.await;
            let reason = driver_reason.lock().unwrap().clone();
            let exit = match done {
                Some((state, error)) => ScriptExit { code: status, finished: true, error, state, stop_reason: reason },
                None => {
                    let error = match (&reason, status) {
                        (Some(r), _) => Some(format!("Stopped: {r}")),
                        (None, Some(0)) => None,
                        (None, code) => Some(format!("The script's process exited with code {} before it finished", code.map_or("unknown".to_owned(), |c| c.to_string()))),
                    };
                    ScriptExit { code: status, finished: false, error, state: None, stop_reason: reason }
                }
            };
            let _ = exit_tx.send(Some(exit));
        });
        Ok(Self { pid, commands, exited, stop_reason })
    }

    pub fn has_exited(&self) -> bool {
        self.exited.borrow().is_some()
    }

    /// Waits for the process to end and everything it printed to be read.
    pub async fn exited(&self) -> ScriptExit {
        let mut rx = self.exited.clone();
        loop {
            if let Some(exit) = rx.borrow_and_update().clone() {
                return exit;
            }
            if rx.changed().await.is_err() {
                return rx.borrow().clone().unwrap_or(ScriptExit { code: None, finished: false, error: Some("lost".into()), state: None, stop_reason: None });
            }
        }
    }

    /// Abort `ctx.signal`, then SIGKILL after `grace` if the script has not finished by then.
    pub async fn stop(&self, reason: &str, grace: Duration) -> ScriptExit {
        if !self.has_exited() {
            self.stop_reason.lock().unwrap().get_or_insert_with(|| reason.to_owned());
            let _ = self.commands.send(Cmd::Send(json!({"t":"stop","reason":reason}).to_string()));
            let killer = self.clone();
            let reason = reason.to_owned();
            tokio::spawn(async move {
                tokio::time::sleep(grace).await;
                if !killer.has_exited() {
                    killer.kill(&reason);
                }
            });
        }
        self.exited().await
    }

    pub fn kill(&self, reason: &str) {
        if self.has_exited() {
            return;
        }
        self.stop_reason.lock().unwrap().get_or_insert_with(|| reason.to_owned());
        let _ = self.commands.send(Cmd::Kill);
    }
}
