use crate::{api, Server};
use axum::{
    extract::{
        ws::{Message, WebSocket},
        Path, Query, State, WebSocketUpgrade,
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
pub(crate) mod run;
#[derive(Clone, Default)]
pub(crate) struct Sessions(Arc<Mutex<HashMap<String, Arc<Session>>>>);
struct Output {
    replay: String,
    generation: u64,
    connected: bool,
    exited: bool,
    expiry: Option<tokio::task::AbortHandle>,
}
struct Session {
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    shell: std::os::fd::OwnedFd,
    state: Mutex<Output>,
    events: broadcast::Sender<String>,
}
impl Session {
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
fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    }
}
fn create(home: &std::path::Path, cwd: PathBuf) -> Result<Arc<Session>, String> {
    if !cwd.is_dir() {
        return Err(format!("Directory not found: {}", cwd.display()));
    }
    let pair = portable_pty::native_pty_system()
        .openpty(size(80, 24))
        .map_err(|e| e.to_string())?;
    let mut cmd = CommandBuilder::new(std::env::var_os("SHELL").unwrap_or("/bin/zsh".into()));
    cmd.arg("-l");
    cmd.cwd(cwd);
    cmd.env_remove("PPM_AI_CHAT");
    cmd.env("TERM", "xterm-256color");
    cmd.env("PPM_HOME", home.join("cli"));
    cmd.env("PPM_RS_HOME", home);
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    let pid=child.process_id().and_then(|id|rustix::process::Pid::from_raw(id as i32)).ok_or("Shell PID unavailable")?;
    let shell=rustix::process::pidfd_open(pid,rustix::process::PidfdFlags::empty()).map_err(|e|e.to_string())?;
    drop(pair.slave);
    let session = Arc::new(Session {
        master: Mutex::new(pair.master),
        writer: Mutex::new(writer),
        shell,
        state: Mutex::new(Output {
            replay: String::new(),
            generation: 0,
            connected: false,
            exited: false,
            expiry: None,
        }),
        events: broadcast::channel(256).0,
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
                output.send(String::from_utf8_lossy(&pending[..used]).into_owned());
                pending.drain(..used);
            }
        }
        if !pending.is_empty() {
            output.send(String::from_utf8_lossy(&pending).into_owned());
        }
        let _ = child.wait();
        output.send("\r\n[Process exited]\r\n".into());
        let mut state = output.state.lock().unwrap();
        state.exited = true;
        let _ = output.events.send(json!({"type":"exited"}).to_string());
    });
    Ok(session)
}
pub(crate) async fn upgrade(
    State(s): State<Server>,
    Path((project, id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    if !s.token.is(q.get("token").map(String::as_str)) {
        return api::Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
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
        let created =
            tokio::task::spawn_blocking(move || dir.and_then(|cwd| create(&app.home, cwd))).await;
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
                    else if let Some((cols,rows))=text.strip_prefix("\x01RESIZE:").and_then(|s|s.split_once(',')){if let (Ok(c),Ok(r))=(cols.parse::<u16>(),rows.parse::<u16>()){if c>=20 && r>=2{let _=session.master.lock().unwrap().resize(size(c,r));}}}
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
            if rustix::process::pidfd_send_signal(&session.shell,rustix::process::Signal::HUP).is_ok() {
                tokio::time::sleep(Duration::from_millis(500)).await;
                // An interactive shell can ignore HUP. Its pidfd still identifies the same child.
                let _=rustix::process::pidfd_send_signal(&session.shell,rustix::process::Signal::KILL);
            }
        })
        .abort_handle(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn detached_shell_expires_and_is_reaped() {
        let sessions = Sessions::default();
        let cwd = std::env::temp_dir();
        let session = create(&cwd, cwd.clone()).unwrap();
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
}
