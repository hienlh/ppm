//! One child process running one script (`script-process.ts`; `harness.js` is its side of the
//! protocol, the reference's harness byte for byte). This side spawns it, answers its `ctx` calls,
//! reads its output line by line, and stops it: `stop()` aborts `ctx.signal` and SIGKILLs it if it has
//! not finished within the grace period.
//!
//! On Unix the protocol is JSON lines over the channel Bun's `process.send` uses: a socket pair whose
//! child end is handed over as `NODE_CHANNEL_FD` in JSON mode (what a Node `fork` does), made
//! inheritable in the forked child only, so no other process PPM spawns at the same moment can inherit
//! it. On Windows, a single-instance owner-private Named Pipe (`\\.\pipe\ppm-sched-<uuid>`) with a
//! per-spawn secret handshake bridges `process.send` / `process.on("message")` via a small bootstrap
//! prepended before `HARNESS`.
use super::log::{read_lines, MAX_READ_LINE_BYTES};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{mpsc, watch},
};

pub const HARNESS: &str = include_str!("harness.js");

/// Prepended before `HARNESS` on Windows so `process.send` / `process.on("message")` speak JSON lines
/// over the owner-private Named Pipe created by the parent, deleting the IPC env vars before user
/// script code runs.
#[cfg(windows)]
const WINDOWS_IPC_SHIM: &str = r#"(() => {
  const pipe = process.env.PPM_IPC_PIPE;
  const auth = process.env.PPM_IPC_AUTH;
  delete process.env.PPM_IPC_PIPE;
  delete process.env.PPM_IPC_AUTH;
  if (!pipe || !auth) return;
  const net = require("node:net");
  const queue = [];
  let connected = false;
  const sock = net.connect(pipe, () => {
    connected = true;
    sock.write(JSON.stringify({ t: "auth", token: auth }) + "\n");
    while (queue.length) sock.write(queue.shift());
  });
  sock.on("error", () => {});
  let buf = "";
  sock.on("data", (chunk) => {
    buf += chunk.toString("utf8");
    let i;
    while ((i = buf.indexOf("\n")) !== -1) {
      const line = buf.slice(0, i).replace(/\r$/, "");
      buf = buf.slice(i + 1);
      if (!line) continue;
      try { process.emit("message", JSON.parse(line)); } catch {}
    }
  });
  process.send = (msg) => {
    const line = JSON.stringify(msg) + "\n";
    if (connected && !sock.destroyed) sock.write(line);
    else queue.push(line);
    return true;
  };
})();
"#;

/// Variables a child must not inherit. `NOTIFY_SOCKET` once let a child tell systemd PPM was stopping. The chat marks
/// (`chat_cli_token::SHELL_MARKS`) are there for a server started from a chat's shell: a script's `ppm chat send` speaks
/// for the user, and with a chat's token its CLI would refuse.
const WITHHELD_ENV: [&str; 6] = [
    "NOTIFY_SOCKET",
    "LISTEN_FDS",
    "LISTEN_PID",
    "LISTEN_FDNAMES",
    crate::chat_cli_token::SHELL_MARKS[0],
    crate::chat_cli_token::SHELL_MARKS[1],
];

/// Whether a script child gets the server's variable `key`.
fn inherits(key: &std::ffi::OsStr) -> bool {
    !key.to_str().is_some_and(|k| WITHHELD_ENV.contains(&k))
}

/// The whole `init` message, serialised by the caller so every object keeps the key order the
/// script will read (`ctx.state`, `ctx.inputs`).
pub struct ScriptInit {
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct ScriptExit {
    /// What the script threw, or why it ended without finishing. Not yet masked.
    pub error: Option<String>,
    /// `ctx.state` as JSON when the script finished.
    pub state: Option<String>,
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

fn build_exit(
    status: Option<i32>,
    done: Option<(Option<String>, Option<String>)>,
    reason: Option<String>,
) -> ScriptExit {
    match done {
        Some((state, error)) => ScriptExit { error, state },
        None => {
            let error = match (&reason, status) {
                (Some(r), _) => Some(format!("Stopped: {r}")),
                (None, Some(0)) => None,
                (None, code) => Some(format!(
                    "The script's process exited with code {} before it finished",
                    code.map_or("unknown".to_owned(), |c| c.to_string())
                )),
            };
            ScriptExit { error, state: None }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn drive_script<R, W>(
    mut child: Child,
    mut stdin: Option<ChildStdin>,
    read_half: R,
    mut write_half: W,
    init: ScriptInit,
    on_call: OnCall,
    heartbeat_timeout: Option<Duration>,
    line_readers: tokio::task::JoinHandle<()>,
    tx: mpsc::UnboundedSender<Cmd>,
    mut inbox: mpsc::UnboundedReceiver<Cmd>,
    driver_reason: Arc<Mutex<Option<String>>>,
    exit_tx: watch::Sender<Option<ScriptExit>>,
    expect_auth: Option<String>,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = BufReader::new(read_half).lines();
    let mut done: Option<(Option<String>, Option<String>)> = None;
    let mut last_beat = Instant::now();
    let mut beat = tokio::time::interval(
        heartbeat_timeout.map_or(Duration::from_secs(3600), |l| l.min(Duration::from_secs(5))),
    );
    let mut ipc_open = true;
    let mut authed = expect_auth.is_none();
    let status = loop {
        tokio::select! {
            status = child.wait() => break status.ok().and_then(|s| s.code()),
            line = lines.next_line(), if ipc_open => match line {
                Ok(Some(text)) => {
                    let Ok(m) = serde_json::from_str::<Value>(&text) else { continue };
                    if !authed {
                        if m["t"].as_str() == Some("auth")
                            && expect_auth.as_deref().is_some_and(|tok| m["token"].as_str() == Some(tok))
                        {
                            authed = true;
                        } else {
                            ipc_open = false;
                        }
                        continue;
                    }
                    match m["t"].as_str() {
                        Some("ready") => {
                            let _ = tx.send(Cmd::Send(init.message.clone()));
                        }
                        Some("hb") => last_beat = Instant::now(),
                        Some("call") => {
                            let (id, method, params) = (m["id"].clone(), m["method"].as_str().unwrap_or("").to_owned(), m["params"].clone());
                            let (on_call, tx) = (on_call.clone(), tx.clone());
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
                    if ipc_open && authed && write_half.write_all(format!("{v}\n").as_bytes()).await.is_err() {
                        ipc_open = false;
                    }
                }
                Some(Cmd::Kill) => { let _ = child.start_kill(); }
                None => {}
            },
            _ = beat.tick() => {
                if let Some(limit) = heartbeat_timeout {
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
    let _ = exit_tx.send(Some(build_exit(status, done, reason)));
}

impl ScriptProcess {
    pub fn spawn(opts: SpawnOptions) -> std::io::Result<Self> {
        let mut cmd = Command::new(std::env::var_os("PPM_RS_BUN").unwrap_or_else(crate::install_parts::bun_program));
        cmd.current_dir(&opts.cwd);
        cmd.env_clear();
        for (k, v) in std::env::vars_os() {
            if inherits(&k) {
                cmd.env(k, v);
            }
        }
        cmd.env("BUN_BE_BUN", "1").env("PPM_SCHEDULE_RUN", &opts.token);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        #[cfg(unix)]
        let (mut child, socket) = {
            use std::os::{fd::AsRawFd, unix::process::CommandExt};
            let (parent, child_end) = std::os::unix::net::UnixStream::pair()?;
            let fd = child_end.as_raw_fd();
            cmd.arg("--eval").arg(HARNESS);
            cmd.env("NODE_CHANNEL_FD", fd.to_string())
                .env("NODE_CHANNEL_SERIALIZATION_MODE", "json");
            // SAFETY: runs in the forked child before exec and only clears close-on-exec on its own copy of the channel.
            unsafe {
                cmd.as_std_mut().pre_exec(move || {
                    let borrowed = std::os::fd::BorrowedFd::borrow_raw(fd);
                    rustix::io::fcntl_setfd(borrowed, rustix::io::FdFlags::empty())
                        .map_err(std::io::Error::from)
                });
            }
            let child = cmd.spawn()?;
            drop(child_end);
            parent.set_nonblocking(true)?;
            let socket = tokio::net::UnixStream::from_std(parent)?;
            (child, socket)
        };

        #[cfg(windows)]
        let (mut child, pipe_server, ipc_auth) = {
            let pipe_name = format!(r"\\.\pipe\ppm-sched-{}", uuid::Uuid::new_v4().simple());
            let ipc_auth = uuid::Uuid::new_v4().to_string();
            let pipe_server = crate::platform::create_private_named_pipe(&pipe_name)?;
            let eval_code = format!("{WINDOWS_IPC_SHIM}{HARNESS}");
            cmd.arg("--eval").arg(eval_code);
            cmd.env("PPM_IPC_PIPE", &pipe_name).env("PPM_IPC_AUTH", &ipc_auth);
            let child = cmd.spawn()?;
            (child, pipe_server, ipc_auth)
        };

        let pid = child.id().ok_or_else(|| std::io::Error::other("the child exited at once"))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (commands, inbox) = mpsc::unbounded_channel::<Cmd>();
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
        let init = opts.init;
        let on_call = opts.on_call;
        let heartbeat_timeout = opts.heartbeat_timeout;

        #[cfg(unix)]
        tokio::spawn(async move {
            let (read_half, write_half) = socket.into_split();
            drive_script(
                child,
                stdin,
                read_half,
                write_half,
                init,
                on_call,
                heartbeat_timeout,
                line_readers,
                tx,
                inbox,
                driver_reason,
                exit_tx,
                None,
            )
            .await;
        });

        #[cfg(windows)]
        tokio::spawn(async move {
            let mut inbox = inbox;
            let connect_deadline = tokio::time::sleep(Duration::from_secs(15));
            tokio::pin!(connect_deadline);
            let connected = loop {
                tokio::select! {
                    res = pipe_server.connect() => break res.is_ok(),
                    status = child.wait() => {
                        drop(stdin);
                        let _ = line_readers.await;
                        let reason = driver_reason.lock().unwrap().clone();
                        let _ = exit_tx.send(Some(build_exit(status.ok().and_then(|s| s.code()), None, reason)));
                        return;
                    }
                    cmd = inbox.recv() => {
                        if matches!(cmd, Some(Cmd::Kill)) {
                            let _ = child.start_kill();
                        }
                    }
                    _ = &mut connect_deadline => {
                        let _ = child.start_kill();
                        break false;
                    }
                }
            };
            if !connected {
                let status = child.wait().await.ok().and_then(|s| s.code());
                drop(stdin);
                let _ = line_readers.await;
                let reason = driver_reason.lock().unwrap().clone();
                let _ = exit_tx.send(Some(build_exit(status, None, reason)));
                return;
            }
            let (read_half, write_half) = tokio::io::split(pipe_server);
            drive_script(
                child,
                stdin,
                read_half,
                write_half,
                init,
                on_call,
                heartbeat_timeout,
                line_readers,
                tx,
                inbox,
                driver_reason,
                exit_tx,
                Some(ipc_auth),
            )
            .await;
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
                return rx.borrow().clone().unwrap_or(ScriptExit { error: Some("lost".into()), state: None });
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

#[cfg(test)]
mod tests {
    use super::inherits;
    use std::ffi::OsStr;

    /// A script runs `ppm` with the user's own credential: a chat token (or AI mark) the server inherited from a chat's
    /// shell is never handed to it, while the rest of the server's environment is.
    #[test]
    fn script_children_do_not_inherit_a_chat_token() {
        assert!(!inherits(OsStr::new(crate::chat_cli_token::ENV)));
        assert!(!inherits(OsStr::new("PPM_AI_CHAT")));
        assert!(!inherits(OsStr::new("NOTIFY_SOCKET")));
        for kept in ["PATH", "HOME", "PPM_HOME", "PPM_RS_HOME"] {
            assert!(inherits(OsStr::new(kept)), "{kept}");
        }
    }
}
