use crate::{api, Server};
use axum::{
    extract::{
        ws::{Message, WebSocket},
        Path, Query, State,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use portable_pty::{CommandBuilder, MasterPty, PtySize};
use serde_json::json;
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::broadcast;
pub(crate) mod proc_id;
pub(crate) mod run;
#[cfg(target_os = "linux")]
struct ShellHandle(std::os::fd::OwnedFd);

#[cfg(target_os = "linux")]
impl ShellHandle {
    fn open(pid: u32) -> Result<Self, String> {
        let pid = rustix::process::Pid::from_raw(pid as i32).ok_or("Shell PID unavailable")?;
        rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty())
            .map(Self)
            .map_err(|e| e.to_string())
    }
    fn mark_reaped(&self) {}
    async fn expire(&self) {
        if rustix::process::pidfd_send_signal(&self.0, rustix::process::Signal::HUP).is_ok() {
            tokio::time::sleep(Duration::from_millis(500)).await;
            // An interactive shell can ignore HUP. Its pidfd still identifies the same child.
            let _ = rustix::process::pidfd_send_signal(&self.0, rustix::process::Signal::KILL);
        }
    }
}

#[cfg(target_os = "macos")]
struct ShellHandle {
    pid: i32,
    start: Option<proc_id::ProcStart>,
    reaped: std::sync::atomic::AtomicBool,
}

#[cfg(target_os = "macos")]
impl ShellHandle {
    fn open(pid: u32) -> Result<Self, String> {
        let pid = i32::try_from(pid)
            .ok()
            .filter(|&p| p > 0)
            .ok_or("Shell PID unavailable")?;
        let start = proc_id::macos::start_time(pid);
        Ok(Self {
            pid,
            start,
            reaped: std::sync::atomic::AtomicBool::new(false),
        })
    }
    fn mark_reaped(&self) {
        self.reaped.store(true, std::sync::atomic::Ordering::Release);
    }
    async fn expire(&self) {
        if self.reaped.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let Some(start) = self.start else {
            return;
        };
        if proc_id::macos::signal_if_same(self.pid, start, rustix::process::Signal::HUP) {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if !self.reaped.load(std::sync::atomic::Ordering::Acquire) {
                let _ = proc_id::macos::signal_if_same(
                    self.pid,
                    start,
                    rustix::process::Signal::KILL,
                );
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
struct ShellHandle {
    pid: i32,
    reaped: std::sync::atomic::AtomicBool,
}

#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
impl ShellHandle {
    fn open(pid: u32) -> Result<Self, String> {
        let pid = i32::try_from(pid)
            .ok()
            .filter(|&p| p > 0)
            .ok_or("Shell PID unavailable")?;
        Ok(Self {
            pid,
            reaped: std::sync::atomic::AtomicBool::new(false),
        })
    }
    fn mark_reaped(&self) {
        self.reaped.store(true, std::sync::atomic::Ordering::Release);
    }
    async fn expire(&self) {
        if self.reaped.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let Some(pid) = rustix::process::Pid::from_raw(self.pid) else {
            return;
        };
        if rustix::process::kill_process(pid, rustix::process::Signal::HUP).is_ok() {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if !self.reaped.load(std::sync::atomic::Ordering::Acquire) {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
        }
    }
}

#[cfg(windows)]
struct ShellHandle {
    process: proc_id::win::PinnedProcess,
    job: Option<proc_id::win::JobObject>,
}

#[cfg(windows)]
impl ShellHandle {
    fn open(pid: u32) -> Result<Self, String> {
        let process = proc_id::win::PinnedProcess::open(pid, true).map_err(|e| e.to_string())?;
        let job = proc_id::win::JobObject::create_and_assign(&process);
        Ok(Self { process, job })
    }
    fn mark_reaped(&self) {}
    async fn expire(&self) {
        if let Some(job) = &self.job {
            job.terminate();
        }
        let _ = self.process.terminate();
    }
}

#[cfg(windows)]
impl Drop for ShellHandle {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.terminate();
        }
        let _ = self.process.terminate();
    }
}

/// Why `Sessions::write` did not type its text.
#[derive(Debug, PartialEq)]
pub(crate) enum WriteFailed {
    /// Nothing was written: the terminal is gone or its shell exited.
    NotSent(&'static str),
    /// The PTY refused part way (`write_all` or `flush`): some of the text may have reached it.
    Unconfirmed(String),
}

#[derive(Clone, Default)]
pub(crate) struct Sessions(Arc<Mutex<HashMap<String, Arc<Session>>>>);
struct Output {
    replay: String,
    generation: u64,
    connected: bool,
    exited: bool,
    expiry: Option<tokio::task::AbortHandle>,
    /// When the shell last printed anything (ms since the epoch).
    last_output_at: Option<u64>,
    cols: u16,
    rows: u16,
}
struct Session {
    /// Where the shell started.
    cwd: PathBuf,
    /// When it started (ms since the epoch).
    created_at: u64,
    /// The shell's own process id: a foreground process group other than it is a command running in the shell.
    #[cfg_attr(not(unix), allow(dead_code))]
    pid: u32,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    writer: Mutex<Box<dyn Write + Send>>,
    shell: ShellHandle,
    state: Mutex<Output>,
    events: broadcast::Sender<String>,
    /// A terminal a chat's own tool opened holds that chat's token for as long as the shell lives, so the `ppm` typed
    /// there speaks for the chat (never for the user); dropped with the terminal, which gives the hold back.
    _chat_token: Option<crate::chat_cli_token::ChatCliToken>,
}
impl Session {
    #[cfg(unix)]
    fn running_command(&self) -> bool {
        match self.master.lock().unwrap().as_ref().and_then(|m| m.process_group_leader()) {
            Some(leader) => leader != self.pid as i32,
            None => true,
        }
    }
    #[cfg(not(unix))]
    fn running_command(&self) -> bool {
        true
    }
    fn send(&self, text: String) {
        let mut out = self.state.lock().unwrap();
        out.replay.push_str(&text);
        if out.replay.len() > 1024 * 1024 {
            let mut at = out.replay.len() - 1024 * 1024;
            while !out.replay.is_char_boundary(at) {
                at += 1;
            }
            out.replay.drain(..at);
        }
        let _ = self.events.send(text);
    }
}
fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    }
}
/// A terminal shell's environment beside what it inherits from the server. A server started from a chat's shell carries
/// that chat's `PPM_CHAT_TOKEN` (and its AI-chat mark) in its own environment: a terminal is the user's, so neither is
/// handed on, or the `ppm` typed there would present a chat's narrow (and by then likely revoked) token instead of the
/// user's own.
fn shell_env(cmd: &mut CommandBuilder, home: &std::path::Path, ai_mark: bool, extra_env: &[(&str, String)]) {
    cmd.env_remove(crate::chat_cli_token::ENV);
    cmd.env_remove("PPM_AI_CHAT");
    if ai_mark {
        cmd.env("PPM_AI_CHAT", "1");
    }
    cmd.env("TERM", "xterm-256color");
    match crate::storage::home_kind() {
        // This machine's side-by-side home: `PPM_HOME` keeps a TS `ppm` on the PATH out of the real `~/.ppm`.
        crate::storage::HomeKind::RsHome => {
            cmd.env("PPM_HOME", home.join("cli"));
            cmd.env("PPM_RS_HOME", home);
        }
        // TS's folder: `ppm` is this build, and `PPM_HOME` names the folder as TS did.
        crate::storage::HomeKind::TsHome => {
            cmd.env("PPM_HOME", home);
            cmd.env_remove("PPM_RS_HOME");
        }
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
}

/// `ai_mark`: an AI typed the line waiting in this shell, so it keeps the AI-chat mark for its whole life (`terminalEnv`).
/// `chat_token`: the token of the chat whose tool opens this terminal; its shell carries it, and the terminal holds it.
fn create(
    home: &std::path::Path,
    cwd: PathBuf,
    ai_mark: bool,
    extra_env: &[(&str, String)],
    chat_token: Option<crate::chat_cli_token::ChatCliToken>,
) -> Result<Arc<Session>, String> {
    if !cwd.is_dir() {
        return Err(format!("Directory not found: {}", cwd.display()));
    }
    let pair = portable_pty::native_pty_system()
        .openpty(size(80, 24))
        .map_err(|e| e.to_string())?;
    #[cfg(not(windows))]
    let mut cmd = {
        let mut cmd = CommandBuilder::new(std::env::var_os("SHELL").unwrap_or("/bin/zsh".into()));
        cmd.arg("-l");
        cmd
    };
    #[cfg(windows)]
    let mut cmd =
        CommandBuilder::new(std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into()));
    cmd.cwd(&cwd);
    shell_env(&mut cmd, home, ai_mark, extra_env);
    if let Some(held) = &chat_token {
        let (key, token) = held.env();
        cmd.env(key, token);
    }
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    let pid = child.process_id().ok_or("Shell PID unavailable")?;
    let shell = ShellHandle::open(pid)?;
    drop(pair.slave);
    let session = Arc::new(Session {
        cwd,
        created_at: now_ms(),
        pid,
        master: Mutex::new(Some(pair.master)),
        writer: Mutex::new(writer),
        shell,
        state: Mutex::new(Output {
            replay: String::new(),
            generation: 0,
            connected: false,
            exited: false,
            expiry: None,
            last_output_at: None,
            cols: 80,
            rows: 24,
        }),
        events: broadcast::channel(256).0,
        _chat_token: chat_token,
    });
    let output = session.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        let mut pending = Vec::new();
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            pending.extend_from_slice(&buf[..n]);
            let used = match std::str::from_utf8(&pending) {
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                _ => pending.len(),
            };
            if used > 0 {
                output.state.lock().unwrap().last_output_at = Some(now_ms());
                output.send(String::from_utf8_lossy(&pending[..used]).into_owned());
                pending.drain(..used);
            }
        }
        if !pending.is_empty() {
            output.send(String::from_utf8_lossy(&pending).into_owned());
        }
        #[cfg(not(windows))]
        {
            let _ = child.wait();
            output.shell.mark_reaped();
        }
        output.send("\r\n[Process exited]\r\n".into());
        let mut state = output.state.lock().unwrap();
        state.exited = true;
        let _ = output.events.send(json!({"type":"exited"}).to_string());
    });
    #[cfg(windows)]
    {
        let waiter = session.clone();
        std::thread::spawn(move || {
            let _ = child.wait();
            waiter.shell.mark_reaped();
            // ConPTY keeps the output pipe open until ClosePseudoConsole (MasterPty::drop) runs.
            // Drop the master outside the mutex while the reader thread actively drains stdout.
            let master = waiter.master.lock().unwrap().take();
            drop(master);
        });
    }
    Ok(session)
}
pub(crate) async fn upgrade(
    State(s): State<Server>,
    Path((project, id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
    ws: api::MaybeUpgrade,
) -> Response {
    if !api::ws_authorized(&s, raw.as_deref()).await {
        return api::Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
    let ws = match api::upgrade_of(ws) { Ok(w) => w, Err(r) => return r };
    ws.on_upgrade(move |ws| attach(s, ws, project, id, q.get("cwd").cloned()))
}
async fn attach(
    s: Server,
    mut ws: WebSocket,
    project: String,
    mut id: String,
    cwd: Option<String>,
) {
    let existing = s.terminals.0.lock().unwrap().get(&id).cloned();
    let existing_id = existing.is_some();
    let session = if let Some(old) = existing {
        old
    } else {
        let dir = if let Some(cwd) = cwd.filter(|p| !p.is_empty()) {
            crate::files::system::resolve(&cwd).map_err(|e| e.1)
        } else if project.is_empty() {
            crate::files::system::resolve("~").map_err(|e| e.1)
        } else {
            api::db(s.clone(), move |db| api::project_path(db, &project))
                .await
                .map(PathBuf::from)
                .map_err(|e| e.1)
        };
        let app = s.clone();
        let instance_env = app.instance_env();
        let created =
            tokio::task::spawn_blocking(move || dir.and_then(|cwd| create(&app.home, cwd, false, &instance_env, None))).await;
        match created {
            Ok(Ok(session)) => {
                id = uuid::Uuid::new_v4().to_string();
                s.terminals
                    .0
                    .lock()
                    .unwrap()
                    .insert(id.clone(), session.clone());
                session
            }
            other => {
                let message = match other {
                    Ok(Err(error)) => error,
                    Err(error) => error.to_string(),
                    Ok(Ok(_)) => unreachable!(),
                };
                let _ = ws
                    .send(Message::Text(
                        json!({"type":"error","message":message}).to_string().into(),
                    ))
                    .await;
                // The reference leaves the socket open after the error frame and the client ends it
                // (a clean 1000); dropping it here would read as 1006.
                while let Some(Ok(frame)) = ws.recv().await {
                    if matches!(frame, Message::Close(_)) {
                        break;
                    }
                }
                return;
            }
        }
    };
    let (mut events, generation, replay, exited) = {
        let mut state = session.state.lock().unwrap();
        if let Some(timer) = state.expiry.take() {
            timer.abort();
        }
        state.generation += 1;
        state.connected = true;
        (
            session.events.subscribe(),
            state.generation,
            state.replay.clone(),
            state.exited,
        )
    };
    let connected = ws
        .send(Message::Text(
            json!({"type":"session","id":id}).to_string().into(),
        ))
        .await
        .is_ok();
    if connected && !replay.is_empty() {
        let _ = ws.send(Message::Text(replay.into())).await;
    }
    if exited {
        let _ = ws
            .send(Message::Text(json!({"type":"exited"}).to_string().into()))
            .await;
    }
    if connected {
        loop {
            tokio::select! {
                event=events.recv()=>{let Ok(text)=event else{break;};if session.state.lock().unwrap().generation!=generation{break;}if ws.send(Message::Text(text.into())).await.is_err(){break;}},
                frame=ws.recv()=>{let text=match frame{Some(Ok(Message::Text(t)))=>t.to_string(),Some(Ok(Message::Binary(b)))=>String::from_utf8_lossy(&b).into_owned(),Some(Ok(Message::Ping(_) | Message::Pong(_)))=>continue,_=>break};
                    if session.state.lock().unwrap().generation!=generation{break;}
                    if text=="\x01PING"{if ws.send(Message::Text("\x01PONG".into())).await.is_err(){break;}}
                    else if let Some((cols,rows))=text.strip_prefix("\x01RESIZE:").and_then(|s|s.split_once(',')){if let (Ok(c),Ok(r))=(cols.parse::<u16>(),rows.parse::<u16>()){if c>=20 && r>=2 && session.master.lock().unwrap().as_ref().is_some_and(|m|m.resize(size(c,r)).is_ok()){let mut state=session.state.lock().unwrap();state.cols=c;state.rows=r;}}}
                    else{let shell=session.clone();let _=tokio::task::spawn_blocking(move||shell.writer.lock().unwrap().write_all(text.as_bytes())).await;}
                }
            }
        }
    }
    // A socket that never received the session ID cannot reconnect to this new shell.
    let grace = if connected || existing_id {
        Duration::from_secs(1800)
    } else {
        Duration::ZERO
    };
    detach(&s.terminals, id, &session, generation, grace);
}

fn detach(
    sessions: &Sessions,
    id: String,
    session: &Arc<Session>,
    generation: u64,
    grace: Duration,
) {
    let mut state = session.state.lock().unwrap();
    if state.generation != generation {
        return;
    }
    state.connected = false;
    let registry = Arc::downgrade(&sessions.0);
    state.expiry = Some(
        tokio::spawn(async move {
            tokio::time::sleep(grace).await;
            let Some(registry) = registry.upgrade() else {
                return;
            };
            let session = {
                let mut map = registry.lock().unwrap();
                let Some(session) = map.get(&id).cloned() else { return };
                {
                    let state = session.state.lock().unwrap();
                    if state.generation != generation || state.connected { return }
                }
                map.remove(&id);
                session
            };
            session.shell.expire().await;
        })
        .abort_handle(),
    );
}

/// A terminal as the AI's terminal tools see it (`TerminalSessionInfo`).
pub(crate) struct Info {
    pub id: String,
    pub cwd: PathBuf,
    pub created_at: u64,
    pub connected: bool,
    pub last_output_at: Option<u64>,
}

impl Sessions {
    pub(crate) fn len(&self) -> usize {
        self.0.lock().map_or(0, |m| m.len())
    }

    /// A shell the server starts for an AI to type into: it waits, like a detached one, for a tab to attach to it.
    #[cfg(test)]
    pub(crate) fn create_marked(&self, home: &std::path::Path, cwd: PathBuf) -> Result<String, String> {
        self.create_marked_with_env(home, cwd, &[], None)
    }

    /// `chat_token`: the token of the chat whose tool opens it, carried by the shell and held until the terminal closes.
    pub(crate) fn create_marked_with_env(
        &self,
        home: &std::path::Path,
        cwd: PathBuf,
        extra_env: &[(&str, String)],
        chat_token: Option<crate::chat_cli_token::ChatCliToken>,
    ) -> Result<String, String> {
        let session = create(home, cwd, true, extra_env, chat_token)?;
        let id = uuid::Uuid::new_v4().to_string();
        self.0.lock().unwrap().insert(id.clone(), session.clone());
        detach(self, id.clone(), &session, 0, Duration::from_secs(1800));
        Ok(id)
    }

    pub(crate) fn list(&self) -> Vec<Info> {
        let map = self.0.lock().unwrap();
        map.iter()
            .map(|(id, s)| {
                let state = s.state.lock().unwrap();
                Info { id: id.clone(), cwd: s.cwd.clone(), created_at: s.created_at, connected: state.connected, last_output_at: state.last_output_at }
            })
            .collect()
    }

    /// The shell's output as the reference keeps it (without the exit notice sent to tabs), and the PTY's size.
    pub(crate) fn screen_source(&self, id: &str) -> Option<(String, u16, u16)> {
        let session = self.0.lock().unwrap().get(id).cloned()?;
        let state = session.state.lock().unwrap();
        let mut raw = state.replay.as_str();
        if state.exited {
            raw = raw.strip_suffix("\r\n[Process exited]\r\n").unwrap_or(raw);
        }
        Some((raw.to_owned(), state.cols, state.rows))
    }

    /// The terminal's working directory and raw output buffer (without exit notice) for `ui_read_tab`.
    pub(crate) fn tab_read_source(&self, id: &str) -> Option<(PathBuf, String)> {
        let session = self.0.lock().unwrap().get(id).cloned()?;
        let state = session.state.lock().unwrap();
        let mut raw = state.replay.as_str();
        if state.exited {
            raw = raw.strip_suffix("\r\n[Process exited]\r\n").unwrap_or(raw);
        }
        Some((session.cwd.clone(), raw.to_owned()))
    }

    /// `None` once the shell is gone or exited; otherwise when it last printed.
    pub(crate) fn live_output_at(&self, id: &str) -> Option<Option<u64>> {
        let session = self.0.lock().unwrap().get(id).cloned()?;
        let state = session.state.lock().unwrap();
        (!state.exited).then_some(state.last_output_at)
    }

    /// The live terminals running a command: the PTY's foreground process group is not the shell itself (a shell waiting at
    /// its prompt owns the terminal). Where that cannot be read (Windows, a PTY already gone) a live terminal counts as busy,
    /// so a caller that keeps a busy terminal open never ends one it could not see into.
    pub(crate) fn busy_ids(&self) -> Vec<String> {
        let sessions: Vec<(String, Arc<Session>)> = self.0.lock().unwrap().iter().map(|(id, s)| (id.clone(), s.clone())).collect();
        let mut busy: Vec<String> = sessions
            .into_iter()
            .filter(|(_, s)| !s.state.lock().unwrap().exited && s.running_command())
            .map(|(id, _)| id)
            .collect();
        busy.sort();
        busy
    }

    /// Count of non-exited terminals that printed within `window_ms` (`server-activity-reporter.ts`).
    pub(crate) fn active_count(&self, now_ms: u64, window_ms: u64) -> usize {
        let map = self.0.lock().unwrap();
        map.values()
            .filter(|s| {
                let state = s.state.lock().unwrap();
                !state.exited
                    && state
                        .last_output_at
                        .is_some_and(|t| now_ms.saturating_sub(t) < window_ms)
            })
            .count()
    }

    /// Types `text` at the shell's prompt; nothing when it is gone.
    /// Types `text` into a live terminal.
    pub(crate) fn write(&self, id: &str, text: &str) -> Result<(), WriteFailed> {
        let Some(session) = self.0.lock().unwrap().get(id).cloned() else { return Err(WriteFailed::NotSent("the terminal is gone")) };
        if session.state.lock().unwrap().exited {
            return Err(WriteFailed::NotSent("its shell exited"));
        }
        let mut writer = session.writer.lock().unwrap();
        writer.write_all(text.as_bytes()).and_then(|()| writer.flush()).map_err(|e| WriteFailed::Unconfirmed(e.to_string()))
    }

    pub(crate) fn kill(&self, id: &str) {
        let Some(session) = self.0.lock().unwrap().remove(id) else { return };
        if let Some(timer) = session.state.lock().unwrap().expiry.take() {
            timer.abort();
        }
        tokio::spawn(async move {
            session.shell.expire().await;
        });
    }

    /// Terminates every active PTY session (and its Windows Job Object tree) during server shutdown.
    pub(crate) async fn kill_all(&self) {
        let drained: Vec<Arc<Session>> = {
            let mut map = self.0.lock().unwrap();
            map.drain().map(|(_, s)| s).collect()
        };
        for session in &drained {
            if let Some(timer) = session.state.lock().unwrap().expiry.take() {
                timer.abort();
            }
        }
        futures_util::future::join_all(drained.into_iter().map(|s| async move {
            s.shell.expire().await;
        }))
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server's own environment is stood in for by values put on the builder first, as `CommandBuilder::new` copies
    /// the server's environment into it: a stale chat token and AI mark there never reach the user's terminal.
    #[test]
    fn terminals_do_not_inherit_a_chat_token() {
        let home = tempfile::tempdir().unwrap();
        for ai_mark in [false, true] {
            let mut cmd = CommandBuilder::new("sh");
            cmd.env(crate::chat_cli_token::ENV, "stale-chat-token");
            cmd.env("PPM_AI_CHAT", "1");
            shell_env(&mut cmd, home.path(), ai_mark, &[("PPM_INSTANCE_NAME", "x".to_owned())]);
            assert_eq!(cmd.get_env(crate::chat_cli_token::ENV), None, "ai_mark={ai_mark}");
            assert_eq!(cmd.get_env("PPM_AI_CHAT").is_some(), ai_mark, "only a line an AI typed keeps the mark");
            assert_eq!(cmd.get_env("PPM_INSTANCE_NAME"), Some(std::ffi::OsStr::new("x")));
        }
    }

    /// A terminal a chat's own tool opens (`run_in_terminal`) carries that chat's token: its shell sees it, the terminal
    /// keeps the token alive after the chat's process let go, and closing the terminal gives the hold back.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_terminal_a_chat_tool_opens_carries_that_chats_token() {
        let sessions = Sessions::default();
        let home = tempfile::tempdir().unwrap();
        let tokens = crate::chat_cli_token::ChatCliTokens::default();
        let process = tokens.open("chat-1", "demo");
        let token = process.env().1;
        let id = sessions
            .create_marked_with_env(home.path(), home.path().to_path_buf(), &[], Some(tokens.open("chat-1", "demo")))
            .unwrap();
        drop(process);
        assert!(tokens.resolve(&token).is_some(), "the terminal still holds the chat's token");
        assert_eq!(sessions.write(&id, "echo \"[$PPM_CHAT_TOKEN]\"\r"), Ok(()));
        let shown = format!("[{token}]");
        tokio::time::timeout(Duration::from_secs(10), async {
            while !sessions.screen_source(&id).is_some_and(|(raw, _, _)| raw.contains(&shown)) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the shell printed the chat's token");
        sessions.kill(&id);
        tokio::time::timeout(Duration::from_secs(10), async {
            while tokens.len() > 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("closing the terminal gives the token back");
        assert_eq!(tokens.resolve(&token), None);
    }

    /// The user's own terminal never gets a chat token, even when the server's own environment carries one (a server
    /// started from a chat's shell, or this suite run inside one): its shell prints an empty variable.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_user_terminal_carries_no_chat_token() {
        let home = tempfile::tempdir().unwrap();
        let mut cmd = CommandBuilder::new("sh");
        cmd.env(crate::chat_cli_token::ENV, "inherited-chat-token");
        shell_env(&mut cmd, home.path(), false, &[]);
        assert_eq!(cmd.get_env(crate::chat_cli_token::ENV), None);

        // The same opening the user's terminal route makes: no token passed.
        let sessions = Sessions::default();
        let session = create(home.path(), home.path().to_path_buf(), false, &[], None).unwrap();
        sessions.0.lock().unwrap().insert("user".into(), session);
        assert_eq!(sessions.write("user", "echo \"<$PPM_CHAT_TOKEN>\"\r"), Ok(()));
        tokio::time::timeout(Duration::from_secs(10), async {
            while !sessions.screen_source("user").is_some_and(|(raw, _, _)| raw.contains("<>")) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the user's shell has no chat token");
        sessions.kill("user");
    }

    #[tokio::test]
    async fn typing_is_refused_once_the_shell_exited_or_the_terminal_is_gone() {
        let sessions = Sessions::default();
        let home = tempfile::tempdir().unwrap();
        let id = sessions.create_marked(home.path(), home.path().to_path_buf()).unwrap();
        assert_eq!(sessions.write(&id, "exit\r"), Ok(()));
        let session = sessions.0.lock().unwrap().get(&id).cloned().unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !session.state.lock().unwrap().exited {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the shell exits");
        assert_eq!(sessions.write(&id, "echo late"), Err(WriteFailed::NotSent("its shell exited")));
        sessions.kill(&id);
        assert_eq!(sessions.write(&id, "echo late"), Err(WriteFailed::NotSent("the terminal is gone")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_terminal_is_busy_while_a_command_runs_and_idle_at_its_prompt() {
        let sessions = Sessions::default();
        let home = tempfile::tempdir().unwrap();
        let id = sessions.create_marked(home.path(), home.path().to_path_buf()).unwrap();
        let until = |want: bool| {
            let sessions = sessions.clone();
            let id = id.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(20), async {
                    while sessions.busy_ids().contains(&id) != want {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("the terminal never became {}", if want { "busy" } else { "idle" }));
            }
        };
        // A login shell may run a few things while it starts; it settles at its prompt.
        until(false).await;
        assert_eq!(sessions.write(&id, "sleep 30\r"), Ok(()));
        until(true).await;
        assert_eq!(sessions.write(&id, "\x03"), Ok(()));
        until(false).await;
        sessions.kill(&id);
        assert!(sessions.busy_ids().is_empty(), "a terminal that is gone is not busy");
    }

    #[tokio::test]
    async fn detached_shell_expires_and_is_reaped() {
        let sessions = Sessions::default();
        let cwd = std::env::temp_dir();
        let session = create(&cwd, cwd.clone(), false, &[], None).unwrap();
        let id = "fixture".to_owned();
        sessions
            .0
            .lock()
            .unwrap()
            .insert(id.clone(), session.clone());
        detach(
            &sessions,
            id.clone(),
            &session,
            0,
            Duration::from_millis(20),
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if session.state.lock().unwrap().exited {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("detached shell must exit and be reaped");
        assert!(!sessions.0.lock().unwrap().contains_key(&id));
    }

    #[tokio::test]
    async fn kill_all_terminates_live_pty_sessions_on_shutdown() {
        let sessions = Sessions::default();
        let home = tempfile::tempdir().unwrap();
        let id = sessions
            .create_marked(home.path(), home.path().to_path_buf())
            .unwrap();
        let session = sessions.0.lock().unwrap().get(&id).cloned().unwrap();
        assert!(!session.state.lock().unwrap().exited);

        sessions.kill_all().await;

        assert!(sessions.list().is_empty());
        tokio::time::timeout(Duration::from_secs(5), async {
            while !session.state.lock().unwrap().exited {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("kill_all must terminate live PTY shell");
    }
}
