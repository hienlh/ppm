//! Chrome process lifecycle and CDP JSON-RPC connection (`chrome-launch-args.ts`,
//! `chrome-process.ts`, `cdp-connection.ts`, `cdp-transports.ts`, `chrome-memory.ts`).
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    os::unix::process::CommandExt,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::{Child, Command},
    sync::{broadcast, mpsc, oneshot, watch},
};

const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const DEVTOOLS_START_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CdpTransportKind {
    Pipe,
    Port,
}

pub fn preferred_transport() -> CdpTransportKind {
    #[cfg(unix)]
    {
        match std::env::var("PPM_WEB_BROWSER_CDP").ok().as_deref() {
            Some("port") => CdpTransportKind::Port,
            _ => CdpTransportKind::Pipe,
        }
    }
    #[cfg(not(unix))]
    {
        CdpTransportKind::Port
    }
}

pub fn data_dir(home: &Path) -> PathBuf {
    home.join("web-browser")
}

pub fn profile_dir(home: &Path) -> PathBuf {
    data_dir(home).join("profile")
}

pub fn pid_file(home: &Path) -> PathBuf {
    data_dir(home).join("chrome.pid.json")
}

pub fn tabs_file(home: &Path) -> PathBuf {
    data_dir(home).join("tabs.json")
}

pub fn downloads_dir(home: &Path) -> PathBuf {
    data_dir(home).join("downloads")
}

pub fn uploads_dir(home: &Path) -> PathBuf {
    data_dir(home).join("uploads")
}

pub fn chrome_launch_args(
    profile: &Path,
    egress_port: u16,
    transport: CdpTransportKind,
    devtools_port: Option<u16>,
) -> Result<Vec<String>, String> {
    let mut args = vec![
        "--headless=new".into(),
        format!("--user-data-dir={}", profile.display()),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        format!("--proxy-server=socks5://127.0.0.1:{egress_port}"),
        "--proxy-bypass-list=<-loopback>".into(),
        "--disable-quic".into(),
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
        "--webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
        "--disable-extensions".into(),
        "--disable-background-networking".into(),
        "--disable-features=MediaRouter,DialMediaRouteProvider,DnsOverHttps,AsyncDns".into(),
        "--dns-prefetch-disable".into(),
        "--deny-permission-prompts".into(),
        "--disable-sync".into(),
        "--password-store=basic".into(),
        "--lang=vi-VN".into(),
        "--mute-audio".into(),
        "--autoplay-policy=no-user-gesture-required".into(),
        "--window-size=1280,800".into(),
    ];
    match transport {
        CdpTransportKind::Pipe => args.push("--remote-debugging-pipe".into()),
        CdpTransportKind::Port => {
            let port = devtools_port
                .ok_or_else(|| "a DevTools port is required for the port transport".to_string())?;
            args.push("--remote-debugging-address=127.0.0.1".into());
            args.push(format!("--remote-debugging-port={port}"));
        }
    }
    args.push("about:blank".into());
    Ok(args)
}

pub fn free_loopback_port() -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    drop(listener);
    Ok(port)
}

pub(crate) fn parse_positive_pid(v: &Value) -> Option<crate::platform::ProcessId> {
    v.as_i64().and_then(crate::platform::ProcessId::from_i64)
}

pub async fn kill_orphan_chrome(home: &Path) {
    let path = pid_file(home);
    let Ok(raw) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(record) = serde_json::from_str::<Value>(&raw) else {
        let _ = fs::remove_file(&path);
        return;
    };
    if let (Some(pid), Some(profile)) = (
        parse_positive_pid(&record["pid"]),
        record["profileDir"].as_str(),
    ) {
        if crate::platform::process_cmdline(pid).is_some_and(|cmd| cmd.contains(profile)) {
            let _ = crate::platform::terminate_pid(pid);
            for _ in 0..20 {
                if !crate::platform::pid_is_alive(pid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if crate::platform::pid_is_alive(pid) {
                let _ = crate::platform::kill_pid(pid);
            }
        }
    }
    let _ = fs::remove_file(&path);
}

#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

type PendingMap = Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>;

pub struct CdpConnection {
    next_id: AtomicU64,
    out_tx: mpsc::UnboundedSender<String>,
    pending: Arc<PendingMap>,
    events: broadcast::Sender<CdpEvent>,
    closed: Arc<AtomicBool>,
}

impl CdpConnection {
    fn new(out_tx: mpsc::UnboundedSender<String>) -> (Arc<Self>, Arc<PendingMap>, broadcast::Sender<CdpEvent>, Arc<AtomicBool>) {
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let (events, _) = broadcast::channel(512);
        let closed = Arc::new(AtomicBool::new(false));
        let conn = Arc::new(Self {
            next_id: AtomicU64::new(1),
            out_tx,
            pending: pending.clone(),
            events: events.clone(),
            closed: closed.clone(),
        });
        (conn, pending, events, closed)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CdpEvent> {
        self.events.subscribe()
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        fail_all_pending(&self.pending, "connection closed");
    }

    pub async fn send(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(format!("CDP {method}: connection closed"));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            msg["sessionId"] = json!(sid);
        }
        if self.out_tx.send(msg.to_string()).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return Err(format!("CDP {method}: transport closed"));
        }
        match tokio::time::timeout(SEND_TIMEOUT, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(format!("CDP {method}: connection closed")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!("CDP {method}: timed out after {}ms", SEND_TIMEOUT.as_millis()))
            }
        }
    }
}

fn dispatch_raw(raw: &str, pending: &PendingMap, events: &broadcast::Sender<CdpEvent>) {
    let Ok(msg) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    if let Some(id) = msg.get("id").and_then(Value::as_u64) {
        if let Some(tx) = pending.lock().unwrap().remove(&id) {
            if let Some(err) = msg.get("error") {
                let code = err["code"].as_i64().unwrap_or(-1);
                let text = err["message"].as_str().unwrap_or("CDP error");
                let _ = tx.send(Err(format!("CDP error ({code}): {text}")));
            } else {
                let _ = tx.send(Ok(msg.get("result").cloned().unwrap_or_else(|| json!({}))));
            }
        }
        return;
    }
    if let Some(method) = msg.get("method").and_then(Value::as_str) {
        let event = CdpEvent {
            method: method.to_string(),
            params: msg.get("params").cloned().unwrap_or_else(|| json!({})),
            session_id: msg
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned),
        };
        let _ = events.send(event);
    }
}

fn fail_all_pending(pending: &PendingMap, msg: &str) {
    let mut map = pending.lock().unwrap();
    for (_, tx) in map.drain() {
        let _ = tx.send(Err(msg.to_string()));
    }
}

/// Read `/json/version` from a loopback DevTools HTTP server and return `webSocketDebuggerUrl`.
async fn read_devtools_url(port: u16, deadline: Instant) -> Result<String, String> {
    let prefix = format!("ws://127.0.0.1:{port}/");
    while Instant::now() < deadline {
        if let Ok(Ok(mut stream)) =
            tokio::time::timeout(Duration::from_secs(1), TcpStream::connect((Ipv4Addr::LOCALHOST, port))).await
        {
            let req = format!(
                "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            );
            if stream.write_all(req.as_bytes()).await.is_ok() {
                let mut buf = Vec::new();
                if tokio::time::timeout(Duration::from_secs(1), stream.read_to_end(&mut buf))
                    .await
                    .is_ok()
                {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]);
                        if head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200") {
                            if let Ok(val) = serde_json::from_slice::<Value>(&buf[pos + 4..]) {
                                if let Some(url) = val["webSocketDebuggerUrl"].as_str() {
                                    if url.starts_with(&prefix) {
                                        return Ok(url.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("Chrome did not open its DevTools port".into())
}

/// Minimal RFC 6455 loopback client WebSocket (no `Origin` header, matching Chrome DevTools).
async fn connect_ws_cdp(ws_url: &str) -> Result<Arc<CdpConnection>, String> {
    let parsed = url::Url::parse(ws_url).map_err(|e| format!("invalid DevTools URL: {e}"))?;
    let host = parsed.host_str().unwrap_or("127.0.0.1");
    let port = parsed.port().ok_or("DevTools URL missing port")?;
    let mut path = parsed.path().to_string();
    if let Some(q) = parsed.query() {
        path.push('?');
        path.push_str(q);
    }
    let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((host, port)))
        .await
        .map_err(|_| "DevTools socket connect timed out".to_string())?
        .map_err(|e| format!("DevTools socket connect failed: {e}"))?;

    let nonce = uuid::Uuid::new_v4();
    let key = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, nonce.as_bytes());
    let handshake = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream
        .write_all(handshake.as_bytes())
        .await
        .map_err(|e| format!("DevTools handshake write failed: {e}"))?;

    let mut resp = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        stream
            .read_exact(&mut byte)
            .await
            .map_err(|e| format!("DevTools handshake read failed: {e}"))?;
        resp.push(byte[0]);
        if resp.len() > 16384 {
            return Err("DevTools handshake header too large".into());
        }
        if resp.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&resp);
    if !head.starts_with("HTTP/1.1 101") {
        return Err(format!(
            "DevTools socket rejected upgrade: {}",
            head.lines().next().unwrap_or("")
        ));
    }

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let (conn, pending, events, closed) = CdpConnection::new(out_tx);
    let (mut reader, mut writer) = stream.into_split();
    let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<(u8, Vec<u8>)>();

    let closed_w = closed.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(msg) = out_rx.recv() => {
                    if write_ws_frame(&mut writer, 0x1, msg.as_bytes()).await.is_err() {
                        break;
                    }
                }
                Some((op, payload)) = ctrl_rx.recv() => {
                    if write_ws_frame(&mut writer, op, &payload).await.is_err() {
                        break;
                    }
                }
                else => break,
            }
        }
        closed_w.store(true, Ordering::SeqCst);
    });

    tokio::spawn(async move {
        let mut frag = Vec::new();
        while let Ok((fin, op, payload)) = read_ws_frame(&mut reader).await {
            match op {
                0x1 => {
                    if fin {
                        if let Ok(text) = String::from_utf8(payload) {
                            dispatch_raw(&text, &pending, &events);
                        }
                    } else {
                        frag = payload;
                    }
                }
                0x0 => {
                    frag.extend_from_slice(&payload);
                    if fin {
                        let full = std::mem::take(&mut frag);
                        if let Ok(text) = String::from_utf8(full) {
                            dispatch_raw(&text, &pending, &events);
                        }
                    }
                }
                0x9 => {
                    let _ = ctrl_tx.send((0xA, payload));
                }
                0x8 => break,
                _ => {}
            }
        }
        closed.store(true, Ordering::SeqCst);
        fail_all_pending(&pending, "connection closed");
    });

    Ok(conn)
}

async fn write_ws_frame(
    w: &mut tokio::net::tcp::OwnedWriteHalf,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mut header = Vec::with_capacity(14);
    header.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len < 126 {
        header.push(0x80 | (len as u8));
    } else if len <= 0xffff {
        header.push(0x80 | 126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(0x80 | 127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mask = *uuid::Uuid::new_v4().as_bytes();
    let mask4 = [mask[0], mask[1], mask[2], mask[3]];
    header.extend_from_slice(&mask4);
    w.write_all(&header).await?;
    let mut masked = payload.to_vec();
    for (i, b) in masked.iter_mut().enumerate() {
        *b ^= mask4[i & 3];
    }
    w.write_all(&masked).await?;
    w.flush().await
}

async fn read_ws_frame(
    r: &mut tokio::net::tcp::OwnedReadHalf,
) -> std::io::Result<(bool, u8, Vec<u8>)> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b).await?;
    let fin = (b[0] & 0x80) != 0;
    let op = b[0] & 0x0f;
    let masked = (b[1] & 0x80) != 0;
    let len_code = b[1] & 0x7f;
    let len = match len_code {
        0..=125 => len_code as usize,
        126 => {
            let mut ext = [0u8; 2];
            r.read_exact(&mut ext).await?;
            u16::from_be_bytes(ext) as usize
        }
        _ => {
            let mut ext = [0u8; 8];
            r.read_exact(&mut ext).await?;
            let n = u64::from_be_bytes(ext);
            if n > 64 * 1024 * 1024 {
                return Err(std::io::Error::other("WS frame too large"));
            }
            n as usize
        }
    };
    let mask = if masked {
        let mut m = [0u8; 4];
        r.read_exact(&mut m).await?;
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload).await?;
    if let Some(m) = mask {
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= m[i & 3];
        }
    }
    Ok((fin, op, payload))
}

pub struct RunningChrome {
    pub pid: u32,
    pub cdp: Arc<CdpConnection>,
    pub devtools_port: Option<u16>,
    pub exited_rx: watch::Receiver<Option<Option<i32>>>,
    home: PathBuf,
}

impl RunningChrome {
    pub async fn stop(self) {
        let _ = self.cdp.send("Browser.close", json!({}), None).await;
        self.cdp.close();
        if let Some(pid) = crate::platform::ProcessId::from_u32(self.pid) {
            for _ in 0..20 {
                if self.exited_rx.borrow().is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if self.exited_rx.borrow().is_none() {
                let _ = crate::platform::terminate_pid(pid);
                for _ in 0..20 {
                    if self.exited_rx.borrow().is_some() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            if self.exited_rx.borrow().is_none() {
                let _ = crate::platform::kill_pid(pid);
            }
        }
        let _ = fs::remove_file(pid_file(&self.home));
    }
}

pub async fn start_chrome(
    home: &Path,
    executable: &str,
    egress_port: u16,
    transport: CdpTransportKind,
    devtools_port: Option<u16>,
) -> Result<RunningChrome, String> {
    let profile = profile_dir(home);
    fs::create_dir_all(&profile).map_err(|e| format!("failed to create browser profile dir: {e}"))?;
    let args = chrome_launch_args(&profile, egress_port, transport, devtools_port)?;

    let mut cmd = Command::new(executable);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(false);

    let (child, cdp) = match transport {
        CdpTransportKind::Pipe => {
            #[cfg(unix)]
            {
                let (to_r, mut to_w) = std::io::pipe().map_err(|e| format!("pipe failed: {e}"))?;
                let (mut from_r, from_w) = std::io::pipe().map_err(|e| format!("pipe failed: {e}"))?;
                let to_r_fd = to_r.as_raw_fd();
                let from_w_fd = from_w.as_raw_fd();
                // SAFETY: runs in forked child before exec, uses only async-signal-safe fcntl/dup2.
                unsafe {
                    cmd.as_std_mut().pre_exec(move || {
                        let tmp_r = rustix::io::fcntl_dupfd_cloexec(
                            BorrowedFd::borrow_raw(to_r_fd),
                            10,
                        )
                        .map_err(std::io::Error::from)?;
                        let tmp_w = rustix::io::fcntl_dupfd_cloexec(
                            BorrowedFd::borrow_raw(from_w_fd),
                            10,
                        )
                        .map_err(std::io::Error::from)?;
                        let mut fd3 = OwnedFd::from_raw_fd(3);
                        rustix::io::dup2(&tmp_r, &mut fd3).map_err(std::io::Error::from)?;
                        std::mem::forget(fd3);
                        let mut fd4 = OwnedFd::from_raw_fd(4);
                        rustix::io::dup2(&tmp_w, &mut fd4).map_err(std::io::Error::from)?;
                        std::mem::forget(fd4);
                        Ok(())
                    });
                }
                let child = cmd
                    .spawn()
                    .map_err(|e| format!("failed to spawn browser {executable}: {e}"))?;
                drop(to_r);
                drop(from_w);

                let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
                let (conn, pending, events, closed) = CdpConnection::new(out_tx);
                let closed_w = closed.clone();
                tokio::task::spawn_blocking(move || {
                    while let Some(msg) = out_rx.blocking_recv() {
                        if to_w.write_all(msg.as_bytes()).is_err()
                            || to_w.write_all(&[0u8]).is_err()
                            || to_w.flush().is_err()
                        {
                            break;
                        }
                    }
                    closed_w.store(true, Ordering::SeqCst);
                });
                tokio::task::spawn_blocking(move || {
                    const MAX_PIPE_MSG: usize = 64 * 1024 * 1024;
                    let mut buf = [0u8; 16384];
                    let mut acc = Vec::new();
                    'read: loop {
                        match from_r.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let slice = &buf[..n];
                                let mut start = 0usize;
                                while let Some(pos) = slice[start..].iter().position(|&b| b == 0) {
                                    if acc.len().saturating_add(pos) > MAX_PIPE_MSG {
                                        break 'read;
                                    }
                                    acc.extend_from_slice(&slice[start..start + pos]);
                                    let raw = String::from_utf8_lossy(&acc).into_owned();
                                    acc.clear();
                                    dispatch_raw(&raw, &pending, &events);
                                    start += pos + 1;
                                }
                                if start < slice.len() {
                                    if acc.len().saturating_add(slice.len() - start) > MAX_PIPE_MSG {
                                        break 'read;
                                    }
                                    acc.extend_from_slice(&slice[start..]);
                                }
                            }
                        }
                    }
                    closed.store(true, Ordering::SeqCst);
                    fail_all_pending(&pending, "connection closed");
                });
                (child, conn)
            }
            #[cfg(not(unix))]
            {
                return Err(
                    "Pipe CDP transport is only supported on Unix; use Port transport on Windows"
                        .to_string(),
                );
            }
        }
        CdpTransportKind::Port => {
            let port = devtools_port.ok_or("missing DevTools port")?;
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("failed to spawn browser {executable}: {e}"))?;
            let deadline = Instant::now() + DEVTOOLS_START_TIMEOUT;
            let ws_url = match read_devtools_url(port, deadline).await {
                Ok(u) => u,
                Err(e) => {
                    let _ = child.kill().await;
                    return Err(e);
                }
            };
            let conn = match connect_ws_cdp(&ws_url).await {
                Ok(c) => c,
                Err(e) => {
                    let _ = child.kill().await;
                    return Err(e);
                }
            };
            (child, conn)
        }
    };

    let pid = child
        .id()
        .ok_or_else(|| "browser exited immediately".to_string())?;
    let _ = fs::create_dir_all(data_dir(home));
    let _ = fs::write(
        pid_file(home),
        json!({ "pid": pid, "profileDir": profile.to_string_lossy() }).to_string(),
    );

    let (exit_tx, exited_rx) = watch::channel(None);
    let cdp_c = cdp.clone();
    let home_c = home.to_path_buf();
    tokio::spawn(async move {
        let mut child: Child = child;
        let code = child.wait().await.ok().and_then(|s| s.code());
        cdp_c.close();
        let _ = fs::remove_file(pid_file(&home_c));
        let _ = exit_tx.send(Some(code));
    });

    Ok(RunningChrome {
        pid,
        cdp,
        devtools_port,
        exited_rx,
        home: home.to_path_buf(),
    })
}

pub fn chrome_memory_mb(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return Some(kb / 1024);
            }
        }
        None
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let kb: u64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
        Some(kb / 1024)
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> *mut c_void;
            fn CloseHandle(hObject: *mut c_void) -> i32;
            fn K32GetProcessMemoryInfo(
                process: *mut c_void,
                ppsmem_counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let mut counters = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
        };
        let ok = unsafe { K32GetProcessMemoryInfo(handle, &mut counters, counters.cb) };
        unsafe {
            CloseHandle(handle);
        }
        (ok != 0).then_some((counters.working_set_size as u64) / (1024 * 1024))
    }
}
