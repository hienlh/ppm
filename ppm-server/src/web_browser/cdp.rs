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
    os::fd::{AsRawFd, BorrowedFd},
    os::unix::process::CommandExt,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::{Child, Command},
    sync::{broadcast, mpsc, oneshot, watch},
};

const SEND_TIMEOUT: Duration = Duration::from_secs(30);

tokio::task_local! {
    /// When the AI's browser call running this task has to be answered: no command waits past it, and none is
    /// sent after it.
    pub(crate) static AI_DEADLINE: tokio::time::Instant;
}
const DEVTOOLS_START_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CdpTransportKind {
    #[cfg(unix)]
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

/// The finest picture the stream sends, in device pixels per CSS pixel. Chrome's screencast ignores
/// `Emulation.setDeviceMetricsOverride`'s scale unless Chrome itself runs at least at that scale:
/// without this flag a 2x viewer got 1x pictures, stretched and blurred (ppm/90). With it the
/// picture follows each viewer's override up to this cap, measured: override 1 → 1280x800,
/// 2 → 2560x1600, 3 → 2560x1600 for a 1280x800 viewport. So a dpr change needs no relaunch.
pub const MAX_PICTURE_DPR: f64 = 2.0;

/// Where Chrome keeps the key it encrypts cookies and saved passwords with. On macOS that is the login keychain of
/// `$HOME`; where `$HOME` has none (a test run or sandbox with a scratch `HOME`, an account without a login keychain)
/// macOS showed whoever sat at the machine a "Keychain Not Found … store Chrome" dialog on every start (ppm/291).
/// `--use-mock-keychain` keeps the key inside Chrome instead, so nothing asks the Security framework at all.
///
/// A `HOME` that does have its login keychain keeps using it: a profile that switched to the mock key could no longer
/// read the cookies it had encrypted with the keychain's, so every site a real PPM browser is signed in to would sign
/// it out once. The choice follows `HOME`, which a profile does not change between starts. `--password-store=basic`,
/// in the common list, is the Linux half of the same choice (no desktop keyring prompt).
pub(crate) fn keychain_args(user_home: Option<&Path>) -> Vec<String> {
    keychain_args_on(cfg!(target_os = "macos"), user_home)
}

fn keychain_args_on(macos: bool, user_home: Option<&Path>) -> Vec<String> {
    if !macos {
        return Vec::new();
    }
    let has_login_keychain = user_home.filter(|h| h.is_absolute()).is_some_and(|h| {
        let dir = h.join("Library").join("Keychains");
        dir.join("login.keychain-db").exists() || dir.join("login.keychain").exists()
    });
    if has_login_keychain {
        Vec::new()
    } else {
        vec!["--use-mock-keychain".into()]
    }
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
        format!("--force-device-scale-factor={MAX_PICTURE_DPR}"),
    ];
    // Chrome inherits PPM's environment, so its `HOME` is this process's.
    args.extend(keychain_args(std::env::var_os("HOME").as_deref().map(Path::new)));
    match transport {
        #[cfg(unix)]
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

/// Chrome refuses remote debugging when `USERPROFILE` is not the account's real profile folder (measured in TS:
/// "DevTools remote debugging requires a non-default data directory", whatever `--user-data-dir` says). PPM passes
/// its own environment through unchanged; an isolated test sandbox that moves `USERPROFILE` names the real folder
/// here, as the TS server reads it (`chrome-process.ts`).
pub const CHROME_USERPROFILE_ENV: &str = "PPM_WEB_BROWSER_CHROME_USERPROFILE";

pub(crate) fn chrome_env_override(
    real_profile: Option<std::ffi::OsString>,
) -> Option<(&'static str, std::ffi::OsString)> {
    real_profile
        .filter(|v| !v.is_empty())
        .map(|v| ("USERPROFILE", v))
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

fn path_matches_profile(candidate: &str, expected_profile: &Path) -> bool {
    if candidate.is_empty() || expected_profile.as_os_str().is_empty() {
        return false;
    }
    let cand = Path::new(candidate);
    if cand == expected_profile {
        return true;
    }
    match (fs::canonicalize(cand), fs::canonicalize(expected_profile)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn cmdline_matches_profile(args: &[String], expected_profile: &Path) -> bool {
    if expected_profile.as_os_str().is_empty() {
        return false;
    }
    for (i, arg) in args.iter().enumerate() {
        if let Some(val) = arg.strip_prefix("--user-data-dir=") {
            if path_matches_profile(val, expected_profile) {
                return true;
            }
        } else if arg == "--user-data-dir" {
            if let Some(val) = args.get(i + 1) {
                if path_matches_profile(val, expected_profile) {
                    return true;
                }
            }
        }
    }
    false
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
    let expected_profile = profile_dir(home);
    if let (Some(pid), Some(recorded_profile)) = (
        parse_positive_pid(&record["pid"]),
        record["profileDir"].as_str(),
    ) {
        if !path_matches_profile(recorded_profile, &expected_profile) {
            let _ = fs::remove_file(&path);
            return;
        }
        let expected_birth = match record.get("birth") {
            Some(v) => match v.as_str().and_then(crate::platform::ProcessBirth::decode) {
                Some(b) => Some(b),
                None => {
                    let _ = fs::remove_file(&path);
                    return;
                }
            },
            None => None,
        };
        if let Some(proc_handle) = crate::platform::PinnedProcess::open(pid) {
            terminate_orphan_pinned(
                &proc_handle,
                &expected_profile,
                expected_birth,
                Duration::from_secs(1),
            )
            .await;
        }
    }
    let _ = fs::remove_file(&path);
}

async fn terminate_orphan_pinned(
    proc_handle: &crate::platform::PinnedProcess,
    expected_profile: &Path,
    expected_birth: Option<crate::platform::ProcessBirth>,
    term_wait: Duration,
) {
    let args = proc_handle.cmdline_args();
    terminate_orphan_with_args(proc_handle, expected_profile, expected_birth, args, term_wait)
        .await;
}

async fn terminate_orphan_with_args(
    proc_handle: &crate::platform::PinnedProcess,
    expected_profile: &Path,
    expected_birth: Option<crate::platform::ProcessBirth>,
    args: Option<Vec<String>>,
    term_wait: Duration,
) {
    if let Some(expected) = expected_birth {
        if proc_handle.birth() != expected {
            return;
        }
    }
    let Some(args) = args else {
        return;
    };
    if !cmdline_matches_profile(&args, expected_profile) {
        return;
    }
    if proc_handle.terminate().is_err() {
        return;
    }
    escalate_kill_pinned(proc_handle, term_wait).await;
}

async fn escalate_kill_pinned(proc_handle: &crate::platform::PinnedProcess, term_wait: Duration) {
    let deadline = Instant::now() + term_wait;
    while Instant::now() < deadline {
        if !proc_handle.is_alive() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if proc_handle.is_alive() {
        let _ = proc_handle.kill();
    }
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
    closed_notify: Arc<tokio::sync::Notify>,
}

impl CdpConnection {
    fn new(
        out_tx: mpsc::UnboundedSender<String>,
    ) -> (
        Arc<Self>,
        Arc<PendingMap>,
        broadcast::Sender<CdpEvent>,
        Arc<AtomicBool>,
        Arc<tokio::sync::Notify>,
    ) {
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let (events, _) = broadcast::channel(512);
        let closed = Arc::new(AtomicBool::new(false));
        let closed_notify = Arc::new(tokio::sync::Notify::new());
        let conn = Arc::new(Self {
            next_id: AtomicU64::new(1),
            out_tx,
            pending: pending.clone(),
            events: events.clone(),
            closed: closed.clone(),
            closed_notify: closed_notify.clone(),
        });
        (conn, pending, events, closed, closed_notify)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CdpEvent> {
        self.events.subscribe()
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(crate) fn closed_notify(&self) -> Arc<tokio::sync::Notify> {
        self.closed_notify.clone()
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.closed_notify.notify_waiters();
        fail_all_pending(&self.pending, "connection closed");
    }

    pub async fn send(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, String> {
        self.send_timeout(method, params, session_id, SEND_TIMEOUT)
            .await
    }

    pub(crate) async fn send_timeout(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(format!("CDP {method}: connection closed"));
        }
        let timeout = match AI_DEADLINE.try_with(|by| by.saturating_duration_since(tokio::time::Instant::now())) {
            Ok(left) if left.is_zero() => return Err(format!("CDP {method}: not sent, the call's time was up")),
            Ok(left) => timeout.min(left),
            Err(_) => timeout,
        };
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if self.closed.load(Ordering::SeqCst) {
            self.pending.lock().unwrap().remove(&id);
            return Err(format!("CDP {method}: connection closed"));
        }
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            msg["sessionId"] = json!(sid);
        }
        if self.out_tx.send(msg.to_string()).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return Err(format!("CDP {method}: transport closed"));
        }
        let sent = std::time::Instant::now();
        let answered = tokio::time::timeout(timeout, rx).await;
        if sent.elapsed() >= Duration::from_secs(10) {
            log_warn!("web-browser", "CDP {method} took {} ms", sent.elapsed().as_millis());
        }
        match answered {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(format!("CDP {method}: connection closed")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!(
                    "CDP {method}: timed out after {}ms",
                    timeout.as_millis()
                ))
            }
        }
    }
}

/// Whether a command's error says it ran out of time (`send_timeout`), rather than that Chrome refused it.
pub(crate) fn timed_out(error: &str) -> bool {
    error.contains(": timed out after ") || error.ends_with("the call's time was up")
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

/// What a `/json/version` answer read so far amounts to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum JsonVersionReply {
    /// More bytes are needed before the answer can be judged.
    Incomplete,
    /// The whole answer is in and names the browser's WebSocket on this port.
    Url(String),
    /// The whole answer is in and is not usable (not a 200, no URL, another host or port).
    Unusable,
}

/// Judge the bytes of a `/json/version` answer. Chrome's DevTools HTTP server keeps the connection open after
/// answering, whatever `Connection: close` asks (measured on Chrome 159, Windows: the socket was still open 3 s
/// after the 200), so the body ends where `Content-Length` says, never at EOF. Waiting for EOF is what made every
/// start on the port transport time out with "Chrome did not open its DevTools port" (ppm/266).
pub(crate) fn parse_json_version_reply(buf: &[u8], port: u16, eof: bool) -> JsonVersionReply {
    const MAX_REPLY: usize = 64 * 1024;
    let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if eof || buf.len() > MAX_REPLY {
            JsonVersionReply::Unusable
        } else {
            JsonVersionReply::Incomplete
        };
    };
    let head = String::from_utf8_lossy(&buf[..pos]);
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or("");
    if !(status.starts_with("HTTP/1.1 200") || status.starts_with("HTTP/1.0 200")) {
        return JsonVersionReply::Unusable;
    }
    let content_length = lines.find_map(|l| {
        let (name, value) = l.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())?
    });
    let body = &buf[pos + 4..];
    let body = match content_length {
        Some(n) if n > MAX_REPLY => return JsonVersionReply::Unusable,
        Some(n) if body.len() < n => {
            return if eof { JsonVersionReply::Unusable } else { JsonVersionReply::Incomplete };
        }
        Some(n) => &body[..n],
        None if !eof => return JsonVersionReply::Incomplete,
        None => body,
    };
    let prefix = format!("ws://127.0.0.1:{port}/");
    match serde_json::from_slice::<Value>(body) {
        Ok(val) => match val["webSocketDebuggerUrl"].as_str() {
            Some(url) if url.starts_with(&prefix) => JsonVersionReply::Url(url.to_string()),
            _ => JsonVersionReply::Unusable,
        },
        Err(_) => JsonVersionReply::Unusable,
    }
}

/// Ask a loopback DevTools HTTP server for `/json/version` once; `None` when it is not (yet) answering usefully.
async fn ask_json_version(port: u16) -> Option<String> {
    let mut stream =
        tokio::time::timeout(Duration::from_secs(1), TcpStream::connect((Ipv4Addr::LOCALHOST, port)))
            .await
            .ok()?
            .ok()?;
    let req =
        format!("GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.ok()?;
    let read_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = tokio::time::timeout_at(read_deadline, stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if n > 0 {
            buf.extend_from_slice(&chunk[..n]);
        }
        match parse_json_version_reply(&buf, port, n == 0) {
            JsonVersionReply::Incomplete => continue,
            JsonVersionReply::Url(url) => return Some(url),
            JsonVersionReply::Unusable => return None,
        }
    }
}

/// The last lines Chrome wrote to stderr, kept so a start that fails can say why
/// (Chrome logs "Cannot start http server for devtools" and keeps running when it cannot bind the port).
#[derive(Clone, Default)]
pub(crate) struct ChromeStderrTail(Arc<Mutex<std::collections::VecDeque<String>>>);

impl ChromeStderrTail {
    const MAX_LINES: usize = 40;
    const MAX_LINE: usize = 400;

    pub(crate) fn push(&self, line: &str) {
        let line = line.trim_end();
        if line.is_empty() {
            return;
        }
        let line: String = line.chars().take(Self::MAX_LINE).collect();
        let mut q = self.0.lock().unwrap();
        if q.len() == Self::MAX_LINES {
            q.pop_front();
        }
        q.push_back(line);
    }

    /// The last error-level line, with Chrome's `[pid:tid:time:LEVEL:file(line)]` prefix removed.
    pub(crate) fn last_error(&self) -> Option<String> {
        let q = self.0.lock().unwrap();
        q.iter().rev().find(|l| l.contains(":ERROR:") || l.contains(":FATAL:")).map(|l| {
            match (l.starts_with('['), l.find("] ")) {
                (true, Some(end)) => l[end + 2..].trim().to_string(),
                _ => l.clone(),
            }
        })
    }

    /// Keep reading `stderr` for Chrome's whole life: a pipe nobody drains would stall Chrome once it fills.
    fn drain(&self, stderr: tokio::process::ChildStderr) {
        let tail = self.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tail.push(&line);
            }
        });
    }
}

/// The message for a DevTools port that never answered, naming Chrome's own reason when it gave one.
pub(crate) fn devtools_port_failure(exited: Option<String>, tail: &ChromeStderrTail) -> String {
    let mut msg = String::from("Chrome did not open its DevTools port");
    if let Some(status) = exited {
        msg.push_str(&format!(" (Chrome exited: {status})"));
    }
    if let Some(reason) = tail.last_error() {
        msg.push_str(&format!(": {reason}"));
    }
    msg
}

/// Wait for the DevTools HTTP server on `port` and return `webSocketDebuggerUrl`. Gives up early if Chrome exits.
async fn read_devtools_url(
    port: u16,
    deadline: Instant,
    child: &mut Child,
    tail: &ChromeStderrTail,
) -> Result<String, String> {
    while Instant::now() < deadline {
        if let Some(url) = ask_json_version(port).await {
            return Ok(url);
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(devtools_port_failure(Some(status.to_string()), tail));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(devtools_port_failure(None, tail))
}

/// Minimal RFC 6455 loopback client WebSocket (no `Origin` header, matching Chrome DevTools).
pub(crate) async fn connect_ws_cdp(ws_url: &str) -> Result<Arc<CdpConnection>, String> {
    let parsed = url::Url::parse(ws_url).map_err(|e| format!("invalid DevTools URL: {e}"))?;
    let host = parsed.host_str().unwrap_or("127.0.0.1");
    let port = parsed.port().ok_or("DevTools URL missing port")?;
    let mut path = parsed.path().to_string();
    if let Some(q) = parsed.query() {
        path.push('?');
        path.push_str(q);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut stream = tokio::time::timeout_at(deadline, TcpStream::connect((host, port)))
        .await
        .map_err(|_| "DevTools socket connect timed out".to_string())?
        .map_err(|e| format!("DevTools socket connect failed: {e}"))?;

    let nonce = uuid::Uuid::new_v4();
    let key = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, nonce.as_bytes());
    let handshake = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    let resp = tokio::time::timeout_at(deadline, async {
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
        Ok::<Vec<u8>, String>(resp)
    })
    .await
    .map_err(|_| "The browser's DevTools did not answer".to_string())??;
    let head = String::from_utf8_lossy(&resp);
    if !head.starts_with("HTTP/1.1 101") {
        return Err(format!(
            "DevTools socket rejected upgrade: {}",
            head.lines().next().unwrap_or("")
        ));
    }

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let (conn, pending, events, closed, closed_notify) = CdpConnection::new(out_tx);
    let (mut reader, mut writer) = stream.into_split();
    let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<(u8, Vec<u8>)>();

    let closed_w = closed.clone();
    let notify_w = closed_notify.clone();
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
        notify_w.notify_waiters();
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
        closed_notify.notify_waiters();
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

#[derive(Clone, Copy)]
enum StopSignal {
    Terminate,
    Kill,
}

pub struct RunningChrome {
    pub pid: u32,
    pub cdp: Arc<CdpConnection>,
    pub devtools_port: Option<u16>,
    pub exited_rx: watch::Receiver<Option<Option<i32>>>,
    stop_tx: mpsc::UnboundedSender<StopSignal>,
    home: PathBuf,
}

async fn wait_for_exit(
    exited_rx: &mut watch::Receiver<Option<Option<i32>>>,
    timeout: Duration,
) -> bool {
    if exited_rx.borrow().is_some() {
        return true;
    }
    match tokio::time::timeout(timeout, exited_rx.wait_for(|v| v.is_some()))
        .await
        .map(|r| r.is_ok())
    {
        Ok(_) => true,
        Err(_) => exited_rx.borrow().is_some(),
    }
}

fn signal_unreaped_child(
    child: &mut Child,
    pinned: Option<&crate::platform::PinnedProcess>,
    sig: StopSignal,
) {
    #[cfg(windows)]
    {
        // Both Terminate and Kill operate strictly on `child`'s owned Win32 HANDLE
        // (never reopening by raw PID via `OpenProcess`).
        let _ = (pinned, sig);
        let _ = child.start_kill();
    }
    #[cfg(not(windows))]
    {
        // `child` is guaranteed unreaped here (`child.try_wait()` just returned `Ok(None)`),
        // so its PID cannot be reused by the OS. When pinned, also enforce birth-identity
        // (and Linux `pidfd_send_signal`) before signaling.
        if let Some(proc_handle) = pinned {
            match sig {
                StopSignal::Terminate => {
                    let _ = proc_handle.terminate();
                }
                StopSignal::Kill => {
                    let _ = proc_handle.kill();
                }
            }
        } else {
            match sig {
                StopSignal::Terminate => {
                    if let Some(pid) = child.id().and_then(crate::platform::ProcessId::from_u32) {
                        let _ = crate::platform::terminate_pid(pid);
                    }
                }
                StopSignal::Kill => {
                    let _ = child.start_kill();
                }
            }
        }
    }
}

impl RunningChrome {
    fn spawn_monitor(
        child: Child,
        pid: u32,
        cdp: Arc<CdpConnection>,
        devtools_port: Option<u16>,
        home: PathBuf,
        pinned: Option<crate::platform::PinnedProcess>,
    ) -> Self {
        #[cfg(windows)]
        let pinned: Option<crate::platform::PinnedProcess> = {
            drop(pinned);
            None
        };

        let (exit_tx, exited_rx) = watch::channel(None);
        let (stop_tx, mut stop_rx) = mpsc::unbounded_channel::<StopSignal>();
        let cdp_c = cdp.clone();
        let home_c = home.clone();
        tokio::spawn(async move {
            let mut child: Child = child;
            let code = loop {
                tokio::select! {
                    biased;
                    res = child.wait() => {
                        break res.ok().and_then(|s| s.code());
                    }
                    cmd = stop_rx.recv() => {
                        let Some(sig) = cmd else {
                            // The `RunningChrome` was dropped without `stop()` (a test that panicked or was cut
                            // short, a state torn down by hand): nothing can reach this Chrome any more, so it must
                            // not outlive its handle. Waiting for it to exit by itself left one running for good.
                            if let Ok(None) = child.try_wait() {
                                signal_unreaped_child(&mut child, pinned.as_ref(), StopSignal::Kill);
                            }
                            break child.wait().await.ok().and_then(|s| s.code());
                        };
                        if let Ok(Some(status)) = child.try_wait() {
                            break status.code();
                        }
                        signal_unreaped_child(&mut child, pinned.as_ref(), sig);
                    }
                }
            };
            drop(pinned);
            cdp_c.close();
            let _ = fs::remove_file(pid_file(&home_c));
            let _ = exit_tx.send(Some(code));
        });

        Self {
            pid,
            cdp,
            devtools_port,
            exited_rx,
            stop_tx,
            home,
        }
    }

    pub async fn stop(self) {
        self.stop_with_timeouts(Duration::from_secs(1), Duration::from_secs(1))
            .await;
    }

    async fn stop_with_timeouts(mut self, graceful_wait: Duration, term_wait: Duration) {
        let _ = self.cdp.send("Browser.close", json!({}), None).await;
        self.cdp.close();
        if !wait_for_exit(&mut self.exited_rx, graceful_wait).await {
            let _ = self.stop_tx.send(StopSignal::Terminate);
            if !wait_for_exit(&mut self.exited_rx, term_wait).await {
                let _ = self.stop_tx.send(StopSignal::Kill);
                let _ = wait_for_exit(&mut self.exited_rx, Duration::from_millis(500)).await;
            }
        }
        let _ = fs::remove_file(pid_file(&self.home));
    }
}

#[cfg(unix)]
pub(crate) fn spawn_pipe_cdp(
    cmd: &mut Command,
    executable: &str,
) -> Result<(Child, Arc<CdpConnection>), String> {
    let (to_r, mut to_w) = std::io::pipe().map_err(|e| format!("pipe failed: {e}"))?;
    let (mut from_r, from_w) = std::io::pipe().map_err(|e| format!("pipe failed: {e}"))?;
    let to_r_fd = to_r.as_raw_fd();
    let from_w_fd = from_w.as_raw_fd();
    // SAFETY: runs in forked child before exec, uses only async-signal-safe fcntl/dup2.
    unsafe {
        cmd.as_std_mut().pre_exec(move || {
            let tmp_r = rustix::io::fcntl_dupfd_cloexec(BorrowedFd::borrow_raw(to_r_fd), 10)
                .map_err(std::io::Error::from)?;
            let tmp_w = rustix::io::fcntl_dupfd_cloexec(BorrowedFd::borrow_raw(from_w_fd), 10)
                .map_err(std::io::Error::from)?;
            // Raw dup2 onto 3 and 4: an `OwnedFd` naming a descriptor that may not be open breaks its contract, and
            // one dropped by an early `?` would close fd 3 or 4 (Victor's unsafe-table nit).
            extern "C" {
                fn dup2(oldfd: std::os::raw::c_int, newfd: std::os::raw::c_int) -> std::os::raw::c_int;
            }
            for (tmp, target) in [(&tmp_r, 3), (&tmp_w, 4)] {
                if dup2(tmp.as_raw_fd(), target) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn browser {executable}: {e}"))?;
    drop(to_r);
    drop(from_w);

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let (conn, pending, events, closed, closed_notify) = CdpConnection::new(out_tx);
    let closed_w = closed.clone();
    let notify_w = closed_notify.clone();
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
        notify_w.notify_waiters();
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
        closed_notify.notify_waiters();
        fail_all_pending(&pending, "connection closed");
    });
    Ok((child, conn))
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

    // Dropping the `Child` kills Chrome: a start cancelled while it waits for the DevTools port, or a monitor dropped
    // with its runtime (a test that ended without `stop()`), would otherwise leave a Chrome nobody can reach. The
    // monitor only lets go of the `Child` once Chrome has exited, so a running browser is never killed by this.
    let mut cmd = Command::new(executable);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some((key, value)) = chrome_env_override(std::env::var_os(CHROME_USERPROFILE_ENV)) {
        cmd.env(key, value);
    }

    let (child, cdp) = match transport {
        #[cfg(unix)]
        CdpTransportKind::Pipe => spawn_pipe_cdp(&mut cmd, executable)?,
        CdpTransportKind::Port => {
            let port = devtools_port.ok_or("missing DevTools port")?;
            let tail = ChromeStderrTail::default();
            let mut child = cmd
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("failed to spawn browser {executable}: {e}"))?;
            if let Some(stderr) = child.stderr.take() {
                tail.drain(stderr);
            }
            let deadline = Instant::now() + DEVTOOLS_START_TIMEOUT;
            let ws_url = match read_devtools_url(port, deadline, &mut child, &tail).await {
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
    let pinned = crate::platform::ProcessId::from_u32(pid)
        .and_then(crate::platform::PinnedProcess::open);
    let _ = fs::create_dir_all(data_dir(home));
    let mut record = json!({ "pid": pid, "profileDir": profile.to_string_lossy() });
    if let Some(ref p) = pinned {
        record["birth"] = json!(p.birth().encode());
    }
    let _ = fs::write(pid_file(home), record.to_string());

    Ok(RunningChrome::spawn_monitor(
        child,
        pid,
        cdp,
        devtools_port,
        home.to_path_buf(),
        pinned,
    ))
}

fn read_process_memory_mb_f64(pid: u32) -> Option<f64> {
    if pid == 0 {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return Some((kb as f64) / 1024.0);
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
        Some((kb as f64) / 1024.0)
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        #[repr(C)]
        struct ProcessMemoryCountersEx {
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
            private_usage: usize,
        }
        #[cfg(target_pointer_width = "64")]
        const _: () = assert!(std::mem::size_of::<ProcessMemoryCountersEx>() == 80);
        #[cfg(target_pointer_width = "64")]
        const _: () = assert!(std::mem::offset_of!(ProcessMemoryCountersEx, private_usage) == 72);
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(
                dwDesiredAccess: u32,
                bInheritHandle: i32,
                dwProcessId: u32,
            ) -> *mut c_void;
            fn CloseHandle(hObject: *mut c_void) -> i32;
            fn K32GetProcessMemoryInfo(
                process: *mut c_void,
                ppsmem_counters: *mut ProcessMemoryCountersEx,
                cb: u32,
            ) -> i32;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let mut counters = ProcessMemoryCountersEx {
            cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
            private_usage: 0,
        };
        let ok = unsafe { K32GetProcessMemoryInfo(handle, &mut counters, counters.cb) };
        unsafe {
            CloseHandle(handle);
        }
        (ok != 0).then_some((counters.private_usage as f64) / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
fn decode_win_private_usage_bytes_64(bytes: &[u8]) -> Option<u64> {
    const COUNTERS_EX_SIZE_64: usize = 80;
    const OFFSET_PRIVATE_USAGE_64: usize = 72;
    if bytes.len() < COUNTERS_EX_SIZE_64 {
        return None;
    }
    let slice: [u8; 8] = bytes[OFFSET_PRIVATE_USAGE_64..OFFSET_PRIVATE_USAGE_64 + 8]
        .try_into()
        .ok()?;
    Some(u64::from_le_bytes(slice))
}

fn collect_chrome_pids(browser_pid: u32, process_info: Option<&Value>) -> Vec<u32> {
    let mut pids = vec![browser_pid];
    if let Some(entries) = process_info
        .and_then(|v| v.get("processInfo"))
        .and_then(Value::as_array)
    {
        for entry in entries {
            if let Some(id) = entry
                .get("id")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0)
            {
                if !pids.contains(&id) {
                    pids.push(id);
                }
            }
        }
    }
    pids
}

fn sum_process_memory_mb(
    pids: &[u32],
    mut read_one: impl FnMut(u32) -> Option<f64>,
) -> Option<u64> {
    let mut total = 0.0_f64;
    let mut measured = false;
    for &pid in pids {
        if let Some(mb) = read_one(pid) {
            total += mb;
            measured = true;
        }
    }
    measured.then(|| total.round() as u64)
}

/// Total MB across every Chrome process reported by `SystemInfo.getProcessInfo` (falling back to
/// `browser_pid` alone), matching TS `chromeMemoryMB`: private bytes on Windows, VmRSS on Linux.
pub async fn chrome_memory_mb(cdp: &CdpConnection, browser_pid: u32) -> Option<u64> {
    let info = cdp
        .send_timeout(
            "SystemInfo.getProcessInfo",
            json!({}),
            None,
            Duration::from_secs(2),
        )
        .await
        .ok();
    let pids = collect_chrome_pids(browser_pid, info.as_ref());
    sum_process_memory_mb(&pids, read_process_memory_mb_f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ppm/271: a `browser_*` call has one budget for all its commands, and a command it never got to is not sent
    /// afterwards: the AI was already told the call failed.
    #[tokio::test]
    async fn no_command_waits_past_the_ai_deadline_or_is_sent_after_it() {
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let (conn, ..) = CdpConnection::new(out_tx);
        let by = tokio::time::Instant::now() + Duration::from_millis(200);
        AI_DEADLINE
            .scope(by, async {
                let started = std::time::Instant::now();
                let waiting = tokio::time::timeout(Duration::from_secs(5), conn.send("Page.navigate", json!({}), None)).await;
                assert!(waiting.is_ok_and(|r| r.is_err()), "still waiting after {:?}", started.elapsed());
                assert!(out_rx.try_recv().is_ok(), "the command in time was sent");
                let late = tokio::time::timeout(Duration::from_secs(5), conn.send("Input.dispatchMouseEvent", json!({}), None)).await;
                assert!(late.is_ok_and(|r| r.is_err()), "a command after the deadline still waits");
                assert!(out_rx.try_recv().is_err(), "a command after the deadline was sent");
            })
            .await;
    }

    use tokio::io::{AsyncBufReadExt, BufReader};

    fn dummy_cdp() -> Arc<CdpConnection> {
        let (tx, _rx) = mpsc::unbounded_channel();
        let (conn, _, _, _, _) = CdpConnection::new(tx);
        conn.close();
        conn
    }

    async fn wait_ready(stdout: tokio::process::ChildStdout) {
        let mut line = String::new();
        let mut reader = BufReader::new(stdout);
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("child READY timed out")
            .expect("child READY read failed");
        assert!(line.contains("READY"), "unexpected handshake: {line:?}");
    }

    #[test]
    fn mock_keychain_on_macos_only_where_home_has_no_login_keychain() {
        let tmp = tempfile::tempdir().unwrap();
        let mock = vec!["--use-mock-keychain".to_string()];

        // A scratch `HOME` (every cargo test run on the Mac) has no keychain: Chrome must not go looking for one.
        let scratch = tmp.path().join("scratch-home");
        fs::create_dir_all(&scratch).unwrap();
        assert_eq!(keychain_args_on(true, Some(&scratch)), mock);
        assert_eq!(keychain_args_on(true, None), mock);
        assert_eq!(keychain_args_on(true, Some(Path::new("relative/home"))), mock);

        // A real `HOME` keeps its keychain, under either file name macOS has used.
        for name in ["login.keychain-db", "login.keychain"] {
            let home = tmp.path().join(format!("home-{name}"));
            let dir = home.join("Library").join("Keychains");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(name), b"").unwrap();
            assert!(keychain_args_on(true, Some(&home)).is_empty(), "{name}");
        }

        // Other systems have no keychain to ask.
        assert!(keychain_args_on(false, Some(&scratch)).is_empty());
        assert!(keychain_args_on(false, None).is_empty());
    }

    #[test]
    fn launch_args_carry_the_keychain_choice_for_this_processes_home() {
        let profile = std::env::temp_dir().join("ppm-launch-args-profile");
        let args = chrome_launch_args(&profile, 1080, CdpTransportKind::Port, Some(9222)).unwrap();
        assert!(args.iter().any(|a| a == "--password-store=basic"), "{args:?}");
        let expected = keychain_args(std::env::var_os("HOME").as_deref().map(Path::new));
        assert_eq!(
            args.iter().any(|a| a == "--use-mock-keychain"),
            !expected.is_empty(),
            "{args:?}"
        );
        #[cfg(not(target_os = "macos"))]
        assert!(expected.is_empty());
        assert_eq!(args.last().map(String::as_str), Some("about:blank"));
    }

    /// A stand-in for Chrome: records its pid, then sleeps until something kills it.
    #[cfg(unix)]
    fn fake_chrome(dir: &Path) -> (PathBuf, PathBuf) {
        let pid_path = dir.join("fake-chrome.pid");
        let exe = dir.join("fake-chrome");
        crate::test_fake_script::write_fake_script(
            &exe,
            &format!("#!/bin/sh\necho $$ > '{}'\nexec sleep 120\n", pid_path.display()),
        );
        (exe, pid_path)
    }

    #[cfg(unix)]
    async fn fake_chrome_pid(pid_path: &Path) -> crate::platform::ProcessId {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(pid) = fs::read_to_string(pid_path)
                .ok()
                .and_then(|raw| raw.trim().parse::<u32>().ok())
                .and_then(crate::platform::ProcessId::from_u32)
            {
                return pid;
            }
            assert!(Instant::now() < deadline, "the fake Chrome never started");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[cfg(unix)]
    async fn assert_fake_chrome_gone(pid: crate::platform::ProcessId, case: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while crate::platform::PinnedProcess::open(pid).is_some_and(|p| p.is_alive()) {
            assert!(
                Instant::now() < deadline,
                "{case}: the fake Chrome {} is still running",
                pid.as_u32()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A test that panicked or ended early drops its browser without `stop()`. The monitor used to wait for Chrome to
    /// exit by itself, which it never does: the Mac build box collected Chromes whose parent was launchd (ppm/291).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_chrome_dropped_without_stop_is_killed() {
        let tmp = tempfile::tempdir().unwrap();
        let (exe, pid_path) = fake_chrome(tmp.path());
        let home = tmp.path().join("ppm-home");
        let running = start_chrome(&home, exe.to_str().unwrap(), 1, CdpTransportKind::Pipe, None)
            .await
            .unwrap();
        let pid = fake_chrome_pid(&pid_path).await;
        assert_eq!(pid.as_u32(), running.pid);
        assert!(pid_file(&home).exists());
        let mut exited = running.exited_rx.clone();

        drop(running);
        assert!(
            wait_for_exit(&mut exited, Duration::from_secs(10)).await,
            "the monitor never saw Chrome exit"
        );
        assert_fake_chrome_gone(pid, "dropped handle").await;
        assert!(!pid_file(&home).exists());
    }

    /// The runtime ending under a running browser (a `#[tokio::test]` returning or unwinding) drops the monitor
    /// task, and with it the `Child`: that must kill Chrome rather than hand it to launchd.
    #[cfg(unix)]
    #[test]
    fn a_chrome_outliving_its_runtime_is_killed() {
        let tmp = tempfile::tempdir().unwrap();
        let (exe, pid_path) = fake_chrome(tmp.path());
        let home = tmp.path().join("ppm-home");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (running, pid) = rt.block_on(async {
            let running = start_chrome(&home, exe.to_str().unwrap(), 1, CdpTransportKind::Pipe, None)
                .await
                .unwrap();
            let pid = fake_chrome_pid(&pid_path).await;
            (running, pid)
        });
        // The handle itself outlives the runtime, as a browser state held by a test's server does.
        // The CDP writer thread waits on the handle's sender, so the runtime cannot wait for every blocking task.
        rt.shutdown_timeout(Duration::from_secs(1));
        let check = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        check.block_on(assert_fake_chrome_gone(pid, "runtime ended"));
        drop(running);
    }

    /// A start abandoned while it waits for the DevTools port (the caller timed out, the test was cut short) drops the
    /// `Child` before any monitor owns it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_start_abandoned_while_waiting_for_devtools_kills_chrome() {
        let tmp = tempfile::tempdir().unwrap();
        let (exe, pid_path) = fake_chrome(tmp.path());
        let home = tmp.path().join("ppm-home");
        let port = free_loopback_port().unwrap();
        let exe_s = exe.to_str().unwrap().to_owned();
        let home_c = home.clone();
        let start = tokio::spawn(async move {
            start_chrome(&home_c, &exe_s, 1, CdpTransportKind::Port, Some(port)).await.map(|_| ())
        });
        let pid = fake_chrome_pid(&pid_path).await;
        assert!(!start.is_finished(), "the fake Chrome never opens a DevTools port");
        start.abort();
        let _ = start.await;
        assert_fake_chrome_gone(pid, "abandoned start").await;
    }

    #[tokio::test]
    async fn kill_orphan_chrome_changed_identity_and_escalation_never_signal_replacement() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let profile = profile_dir(home);
        fs::create_dir_all(&profile).unwrap();
        let marker = tmp.path().join("orphan-hit.marker");
        let profile_arg = format!("--user-data-dir={}", profile.display());

        #[cfg(unix)]
        let mut replacement = Command::new("sh")
            .args([
                "-c",
                r#"trap 'kill $! 2>/dev/null; echo HIT > "$1"; exit 42' TERM; sleep 30 & echo READY; wait"#,
                "_",
                marker.to_str().unwrap(),
                &profile_arg,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let mut replacement = Command::new("cmd")
            .args([
                "/C",
                &format!("echo READY & ping -n 30 127.0.0.1 >NUL & rem {profile_arg}"),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        wait_ready(replacement.stdout.take().unwrap()).await;

        let pid_u32 = replacement.id().unwrap();
        let pid = crate::platform::ProcessId::from_u32(pid_u32).unwrap();
        let mut mismatched = crate::platform::PinnedProcess::open(pid).unwrap();
        let real_birth = mismatched.birth();
        mismatched.alter_birth_for_test();
        let wrong_birth = mismatched.birth();

        // (a) Changed birth in chrome.pid.json must not signal replacement, even with matching cmdline.
        fs::write(
            pid_file(home),
            json!({
                "pid": pid_u32,
                "profileDir": profile.to_string_lossy(),
                "birth": wrong_birth.encode(),
            })
            .to_string(),
        )
        .unwrap();
        kill_orphan_chrome(home).await;
        assert!(!pid_file(home).exists());
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!marker.exists(), "changed birth in pid file must not signal replacement");
        assert!(replacement.try_wait().unwrap().is_none());

        // (b) Changed identity during escalation must never send SIGKILL / TerminateProcess.
        escalate_kill_pinned(&mismatched, Duration::from_millis(60)).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!marker.exists(), "changed identity during escalation must not signal replacement");
        assert!(replacement.try_wait().unwrap().is_none());

        // (c) Positive control: on exact-argv targets matching pid + profile + birth terminates
        //     the orphan cleanly; on other Unix targets where exact argv is unavailable, orphan
        //     cleanup fails closed without signaling and we reap the child explicitly.
        fs::write(
            pid_file(home),
            json!({
                "pid": pid_u32,
                "profileDir": profile.to_string_lossy(),
                "birth": real_birth.encode(),
            })
            .to_string(),
        )
        .unwrap();
        kill_orphan_chrome(home).await;
        assert!(!pid_file(home).exists());
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            let status = tokio::time::timeout(Duration::from_secs(5), replacement.wait())
                .await
                .expect("orphan did not exit")
                .unwrap();
            #[cfg(unix)]
            {
                assert_eq!(status.code(), Some(42));
                assert!(marker.exists(), "matching orphan must receive SIGTERM");
            }
            #[cfg(windows)]
            {
                let _ = status;
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert!(!marker.exists(), "other Unix without exact argv must not signal orphan");
            assert!(replacement.try_wait().unwrap().is_none());
            let _ = replacement.kill().await;
            let _ = replacement.wait().await;
        }
    }

    #[tokio::test]
    async fn running_chrome_stop_never_signals_changed_identity_and_escalates_owned_child() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        fs::create_dir_all(data_dir(home)).unwrap();

        // (a) Already-exited child completes stop cleanly without hanging or signaling.
        #[cfg(unix)]
        let exited_child = Command::new("sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let exited_child = Command::new("cmd")
            .args(["/C", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let exited_pid = exited_child.id().unwrap_or(1);
        let mut exited_chrome = RunningChrome::spawn_monitor(
            exited_child,
            exited_pid,
            dummy_cdp(),
            None,
            home.to_path_buf(),
            None,
        );
        assert!(wait_for_exit(&mut exited_chrome.exited_rx, Duration::from_secs(5)).await);
        exited_chrome
            .stop_with_timeouts(Duration::from_millis(20), Duration::from_millis(20))
            .await;

        // (b) Changed birth identity on Unix stops RunningChrome::stop from sending any signal.
        #[cfg(unix)]
        {
            let marker = tmp.path().join("stop-hit.marker");
            let mut child = Command::new("sh")
                .args([
                    "-c",
                    r#"trap 'kill $! 2>/dev/null; echo HIT > "$1"; exit 42' TERM; sleep 30 & echo READY; wait"#,
                    "_",
                    marker.to_str().unwrap(),
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            wait_ready(child.stdout.take().unwrap()).await;
            let pid_u32 = child.id().unwrap();
            let pid = crate::platform::ProcessId::from_u32(pid_u32).unwrap();
            let real = crate::platform::PinnedProcess::open(pid).unwrap();
            let mut mismatched = crate::platform::PinnedProcess::open(pid).unwrap();
            mismatched.alter_birth_for_test();

            let chrome = RunningChrome::spawn_monitor(
                child,
                pid_u32,
                dummy_cdp(),
                None,
                home.to_path_buf(),
                Some(mismatched),
            );
            let mut exited_rx = chrome.exited_rx.clone();
            chrome
                .stop_with_timeouts(Duration::from_millis(20), Duration::from_millis(60))
                .await;
            assert!(!marker.exists(), "RunningChrome::stop must not signal changed identity");
            assert!(real.is_alive(), "replacement must stay alive after changed-identity stop");
            real.kill().unwrap();
            assert!(wait_for_exit(&mut exited_rx, Duration::from_secs(5)).await);
        }

        // (c) Positive control: owned child ignoring SIGTERM is terminated via escalation.
        #[cfg(unix)]
        let mut stubborn = Command::new("sh")
            .args(["-c", r#"trap '' TERM; echo READY; exec sleep 30"#])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let mut stubborn = Command::new("cmd")
            .args(["/C", "echo READY & ping -n 30 127.0.0.1 >NUL"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_ready(stubborn.stdout.take().unwrap()).await;
        let stubborn_pid = stubborn.id().unwrap();
        let pinned = crate::platform::ProcessId::from_u32(stubborn_pid)
            .and_then(crate::platform::PinnedProcess::open);
        fs::write(pid_file(home), json!({ "pid": stubborn_pid }).to_string()).unwrap();
        let chrome = RunningChrome::spawn_monitor(
            stubborn,
            stubborn_pid,
            dummy_cdp(),
            None,
            home.to_path_buf(),
            pinned,
        );
        let mut exited_rx = chrome.exited_rx.clone();
        chrome
            .stop_with_timeouts(Duration::from_millis(20), Duration::from_millis(80))
            .await;
        assert!(wait_for_exit(&mut exited_rx, Duration::from_secs(5)).await);
        assert!(!pid_file(home).exists());
    }

    #[test]
    fn cmdline_matches_profile_rejects_empty_wrong_and_lookalike_prefixes() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("my ppm home");
        let profile = profile_dir(&home);
        let other = tmp.path().join("other home/web-browser/profile");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&other).unwrap();
        let p = profile.to_string_lossy();

        // Empty / wrong profileDir validation.
        assert!(!path_matches_profile("", &profile));
        assert!(!path_matches_profile(&other.to_string_lossy(), &profile));
        assert!(!path_matches_profile(&format!("{p}-other"), &profile));
        assert!(!path_matches_profile(&format!("{p}2"), &profile));
        assert!(path_matches_profile(&p, &profile));

        // Exact --user-data-dir argument matching (including spaces).
        let args = |xs: &[&str]| xs.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(cmdline_matches_profile(
            &args(&["chrome", &format!("--user-data-dir={p}"), "--no-first-run"]),
            &profile
        ));
        assert!(cmdline_matches_profile(
            &args(&["chrome", "--user-data-dir", &p, "--no-first-run"]),
            &profile
        ));

        // Lookalikes, substrings, wrong dirs, and missing flag must all be rejected.
        assert!(!cmdline_matches_profile(&args(&["chrome", "--user-data-dir="]), &profile));
        assert!(!cmdline_matches_profile(
            &args(&["chrome", &format!("--user-data-dir={p}-other")]),
            &profile
        ));
        assert!(!cmdline_matches_profile(
            &args(&["chrome", &format!("--user-data-dir={p}2")]),
            &profile
        ));
        assert!(!cmdline_matches_profile(
            &args(&["chrome", &format!("--user-data-dir={p} extra")]),
            &profile
        ));
        assert!(!cmdline_matches_profile(
            &args(&["chrome", &format!("--user-data-dir={p}/sub")]),
            &profile
        ));
        assert!(!cmdline_matches_profile(
            &args(&["chrome", &format!("--other=--user-data-dir={p}")]),
            &profile
        ));
        assert!(!cmdline_matches_profile(
            &args(&["tail", "-f", &format!("{p}/chrome.log")]),
            &profile
        ));
        assert!(!cmdline_matches_profile(
            &args(&["chrome", "--user-data-dir", &other.to_string_lossy()]),
            &profile
        ));
        assert!(!cmdline_matches_profile(&args(&["chrome", &p]), &profile));
    }

    #[tokio::test]
    async fn kill_orphan_chrome_rejects_empty_wrong_and_lookalike_profiles_without_birth() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("my ppm home");
        let profile = profile_dir(&home);
        let lookalike_profile = home.join("web-browser").join("profile-other");
        let wrong_profile = tmp.path().join("wrong-home").join("web-browser").join("profile");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&lookalike_profile).unwrap();
        fs::create_dir_all(&wrong_profile).unwrap();

        let marker = tmp.path().join("lookalike-hit.marker");
        let lookalike_arg = format!("--user-data-dir={}", lookalike_profile.display());

        // Spawn a process using a lookalike prefix (--user-data-dir=.../profile-other).
        #[cfg(unix)]
        let mut bystander = Command::new("sh")
            .args([
                "-c",
                r#"trap 'kill $! 2>/dev/null; echo HIT > "$1"; exit 42' TERM; sleep 30 & echo READY; wait"#,
                "_",
                marker.to_str().unwrap(),
                &lookalike_arg,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let mut bystander = Command::new("cmd")
            .args([
                "/C",
                &format!(r#"echo READY & ping -n 30 127.0.0.1 >NUL & rem "{lookalike_arg}""#),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        wait_ready(bystander.stdout.take().unwrap()).await;
        let bystander_pid = bystander.id().unwrap();

        // 1. Legacy record without birth and empty profileDir: must NOT signal bystander.
        fs::write(
            pid_file(&home),
            json!({ "pid": bystander_pid, "profileDir": "" }).to_string(),
        )
        .unwrap();
        kill_orphan_chrome(&home).await;
        assert!(!pid_file(&home).exists());

        // 2. Legacy record without birth and wrong profileDir: must NOT signal bystander.
        fs::write(
            pid_file(&home),
            json!({ "pid": bystander_pid, "profileDir": wrong_profile.to_string_lossy() }).to_string(),
        )
        .unwrap();
        kill_orphan_chrome(&home).await;
        assert!(!pid_file(&home).exists());

        // 3. Legacy record without birth and valid profileDir pointing at bystander with lookalike cmdline:
        //    must NOT signal bystander because --user-data-dir=.../profile-other != .../profile.
        fs::write(
            pid_file(&home),
            json!({ "pid": bystander_pid, "profileDir": profile.to_string_lossy() }).to_string(),
        )
        .unwrap();
        kill_orphan_chrome(&home).await;
        assert!(!pid_file(&home).exists());

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!marker.exists(), "bystander must not receive any signal");
        assert!(bystander.try_wait().unwrap().is_none());
        let _ = bystander.kill().await;
        let _ = bystander.wait().await;

        // 4. Positive control: legacy record without birth and a process with exact
        //    --user-data-dir=<profile with spaces> is terminated on exact-argv targets;
        //    on other Unix targets without exact argv it survives and is reaped explicitly.
        #[cfg(unix)]
        let orphan_marker = tmp.path().join("space-orphan-hit.marker");
        let exact_arg = format!("--user-data-dir={}", profile.display());
        #[cfg(unix)]
        let mut orphan = Command::new("sh")
            .args([
                "-c",
                r#"trap 'kill $! 2>/dev/null; echo HIT > "$1"; exit 42' TERM; sleep 30 & echo READY; wait"#,
                "_",
                orphan_marker.to_str().unwrap(),
                &exact_arg,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let mut orphan = Command::new("cmd")
            .args([
                "/C",
                &format!(r#"echo READY & ping -n 30 127.0.0.1 >NUL & rem "{exact_arg}""#),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        wait_ready(orphan.stdout.take().unwrap()).await;
        fs::write(
            pid_file(&home),
            json!({ "pid": orphan.id().unwrap(), "profileDir": profile.to_string_lossy() }).to_string(),
        )
        .unwrap();
        kill_orphan_chrome(&home).await;
        assert!(!pid_file(&home).exists());
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            let status = tokio::time::timeout(Duration::from_secs(5), orphan.wait())
                .await
                .expect("orphan with spaces in profile path did not exit")
                .unwrap();
            #[cfg(unix)]
            {
                assert_eq!(status.code(), Some(42));
                assert!(orphan_marker.exists());
            }
            #[cfg(windows)]
            {
                let _ = status;
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert!(!orphan_marker.exists(), "other Unix without exact argv must not signal orphan");
            assert!(orphan.try_wait().unwrap().is_none());
            let _ = orphan.kill().await;
            let _ = orphan.wait().await;
        }
    }

    #[tokio::test]
    async fn kill_orphan_chrome_unavailable_or_ambiguous_argv_sends_no_signal() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("my ppm home");
        let profile = profile_dir(&home);
        fs::create_dir_all(&profile).unwrap();

        let marker = tmp.path().join("ambiguous-hit.marker");
        // Single argument embedding a space-separated `--user-data-dir=<profile>` substring:
        // whitespace-splitting would falsely match it, whereas exact argv rejects it.
        let embedded_arg = format!("note --user-data-dir={}", profile.display());

        #[cfg(unix)]
        let mut bystander = Command::new("sh")
            .args([
                "-c",
                r#"trap 'kill $! 2>/dev/null; echo HIT > "$1"; exit 42' TERM; sleep 30 & echo READY; wait"#,
                "_",
                marker.to_str().unwrap(),
                &embedded_arg,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let mut bystander = Command::new("cmd")
            .args([
                "/C",
                &format!(r#"echo READY & ping -n 30 127.0.0.1 >NUL & rem "{embedded_arg}""#),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        wait_ready(bystander.stdout.take().unwrap()).await;
        let pid_u32 = bystander.id().unwrap();
        let pid = crate::platform::ProcessId::from_u32(pid_u32).unwrap();
        let pinned = crate::platform::PinnedProcess::open(pid).unwrap();

        // 1. Unavailable argv (`None`): must never terminate even when pid and birth match.
        terminate_orphan_with_args(
            &pinned,
            &profile,
            Some(pinned.birth()),
            None,
            Duration::from_millis(40),
        )
        .await;

        // 2. Ambiguous single-arg containing whitespace + `--user-data-dir=<profile>`: must not match.
        fs::write(
            pid_file(&home),
            json!({
                "pid": pid_u32,
                "profileDir": profile.to_string_lossy(),
                "birth": pinned.birth().encode(),
            })
            .to_string(),
        )
        .unwrap();
        kill_orphan_chrome(&home).await;
        assert!(!pid_file(&home).exists());

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!marker.exists(), "unavailable/ambiguous argv must send zero signals");
        assert!(bystander.try_wait().unwrap().is_none());

        let _ = bystander.kill().await;
        let _ = bystander.wait().await;
    }

    #[test]
    fn chrome_memory_sums_processes_and_decodes_windows_private_usage() {
        // 80-byte 64-bit PROCESS_MEMORY_COUNTERS_EX: PrivateUsage lives at offset 72.
        let mut raw = [0u8; 80];
        let private_bytes: u64 = 128 * 1024 * 1024 + 600 * 1024; // ~128.586 MiB -> rounds to 129
        raw[0..4].copy_from_slice(&80u32.to_le_bytes());
        raw[16..24].copy_from_slice(&(12u64 * 1024 * 1024).to_le_bytes()); // WorkingSetSize ignored
        raw[72..80].copy_from_slice(&private_bytes.to_le_bytes());
        assert_eq!(decode_win_private_usage_bytes_64(&raw), Some(private_bytes));
        assert_eq!(decode_win_private_usage_bytes_64(&raw[..72]), None);

        // Multi-process PID collection deduplicates browser_pid and skips invalid/zero ids.
        let info = json!({
            "processInfo": [
                { "id": 100 },
                { "id": 101 },
                { "id": 101 },
                { "id": 0 },
                { "id": -5 },
                { "id": 102 }
            ]
        });
        let pids = collect_chrome_pids(100, Some(&info));
        assert_eq!(pids, vec![100, 101, 102]);

        let mb = sum_process_memory_mb(&pids, |pid| match pid {
            100 => Some((private_bytes as f64) / (1024.0 * 1024.0)),
            101 => Some(40.1),
            _ => None, // exited child skipped, remaining processes still summed
        });
        assert_eq!(mb, Some(169));
        assert_eq!(sum_process_memory_mb(&[999], |_| None), None);
        assert_eq!(read_process_memory_mb_f64(0), None);
        // Self process memory is measurable on Linux and Windows.
        #[cfg(any(target_os = "linux", windows))]
        assert!(read_process_memory_mb_f64(std::process::id()).is_some_and(|v| v > 0.0));
    }

    const VERSION_BODY: &str = r#"{"Browser":"Chrome/159.0.8154.58","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/browser/abc"}"#;

    fn version_reply(body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Security-Policy:frame-ancestors 'none'\r\nContent-Length:{}\r\nContent-Type:application/json; charset=UTF-8\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[test]
    fn json_version_reply_ends_at_content_length_not_at_eof() {
        let full = version_reply(VERSION_BODY);
        let url = JsonVersionReply::Url("ws://127.0.0.1:9222/devtools/browser/abc".into());
        // The connection is still open (eof = false), as Chrome leaves it: the length alone completes the answer.
        assert_eq!(parse_json_version_reply(&full, 9222, false), url);
        assert_eq!(parse_json_version_reply(&full, 9222, true), url);
        // Every shorter prefix waits for more, and is unusable once the server has hung up.
        for cut in [0, 10, full.len() / 2, full.len() - 1] {
            assert_eq!(parse_json_version_reply(&full[..cut], 9222, false), JsonVersionReply::Incomplete, "cut {cut}");
            assert_eq!(parse_json_version_reply(&full[..cut], 9222, true), JsonVersionReply::Unusable, "cut {cut}");
        }
        // Bytes past the length (a pipelined answer) are not part of the body.
        let mut extra = full.clone();
        extra.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
        assert_eq!(parse_json_version_reply(&extra, 9222, false), url);
    }

    #[test]
    fn json_version_reply_refuses_what_is_not_this_browser() {
        assert_eq!(parse_json_version_reply(&version_reply(VERSION_BODY), 9223, false), JsonVersionReply::Unusable);
        let other_host = VERSION_BODY.replace("127.0.0.1", "10.0.0.5");
        assert_eq!(parse_json_version_reply(&version_reply(&other_host), 9222, false), JsonVersionReply::Unusable);
        assert_eq!(parse_json_version_reply(&version_reply("{}"), 9222, false), JsonVersionReply::Unusable);
        assert_eq!(parse_json_version_reply(&version_reply("not json"), 9222, false), JsonVersionReply::Unusable);
        let not_found = b"HTTP/1.1 404 Not Found\r\nContent-Length:0\r\n\r\n";
        assert_eq!(parse_json_version_reply(not_found, 9222, false), JsonVersionReply::Unusable);
        // Without a length only EOF ends the body.
        let no_len = format!("HTTP/1.1 200 OK\r\n\r\n{VERSION_BODY}");
        assert_eq!(parse_json_version_reply(no_len.as_bytes(), 9222, false), JsonVersionReply::Incomplete);
        assert!(matches!(parse_json_version_reply(no_len.as_bytes(), 9222, true), JsonVersionReply::Url(_)));
        // A huge length or a header that never ends is refused rather than buffered.
        let huge = b"HTTP/1.1 200 OK\r\nContent-Length: 999999999\r\n\r\n{";
        assert_eq!(parse_json_version_reply(huge, 9222, false), JsonVersionReply::Unusable);
        assert_eq!(parse_json_version_reply(&vec![b'a'; 70_000], 9222, false), JsonVersionReply::Unusable);
    }

    /// Chrome's DevTools server answers and then holds the socket open. The old reader waited for EOF under a 1 s
    /// timeout, never parsed the answer, and every Windows start failed after 15 s (ppm/266).
    #[tokio::test]
    async fn json_version_is_read_from_a_server_that_keeps_the_connection_open() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = VERSION_BODY.replace("9222", &port.to_string());
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = [0u8; 1024];
            let _ = sock.read(&mut req).await.unwrap();
            // Answer in two writes, then keep the socket open well past the reader's deadline.
            let reply = version_reply(&body);
            let (a, b) = reply.split_at(reply.len() / 2);
            sock.write_all(a).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            sock.write_all(b).await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(sock);
        });
        let started = Instant::now();
        let url = ask_json_version(port).await;
        assert_eq!(url, Some(format!("ws://127.0.0.1:{port}/devtools/browser/abc")));
        assert!(started.elapsed() < Duration::from_secs(1), "took {:?}", started.elapsed());
        server.abort();
    }

    #[tokio::test]
    async fn json_version_gives_up_on_a_server_that_never_answers() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (_sock, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let started = Instant::now();
        assert_eq!(ask_json_version(port).await, None);
        assert!(started.elapsed() < Duration::from_secs(4), "took {:?}", started.elapsed());
        server.abort();
    }

    #[test]
    fn a_failed_start_names_chromes_own_reason() {
        let tail = ChromeStderrTail::default();
        assert_eq!(devtools_port_failure(None, &tail), "Chrome did not open its DevTools port");
        tail.push("");
        tail.push("[52184:41512:1214/162947.310:ERROR:net\\socket\\tcp_socket_win.cc:590] bind() returned an error: Only one usage of each socket address is normally permitted. (0x2740)");
        tail.push("[52184:41512:1214/162947.313:ERROR:content\\browser\\devtools\\devtools_http_handler.cc:327] Cannot start http server for devtools.");
        tail.push("[52184:41512:1214/162947.400:INFO:CONSOLE(1)] noise");
        assert_eq!(
            devtools_port_failure(None, &tail),
            "Chrome did not open its DevTools port: Cannot start http server for devtools."
        );
        assert_eq!(
            devtools_port_failure(Some("exit code: 21".into()), &tail),
            "Chrome did not open its DevTools port (Chrome exited: exit code: 21): Cannot start http server for devtools."
        );
        // Only the last lines are kept, each cut to a bounded length.
        for i in 0..100 {
            tail.push(&format!("line {i} {}", "x".repeat(1000)));
        }
        assert_eq!(tail.last_error(), None);
        let q = tail.0.lock().unwrap();
        assert_eq!(q.len(), ChromeStderrTail::MAX_LINES);
        assert!(q.iter().all(|l| l.chars().count() <= ChromeStderrTail::MAX_LINE));
    }

    #[test]
    fn userprofile_is_moved_only_when_a_real_folder_is_named() {
        assert_eq!(chrome_env_override(None), None);
        assert_eq!(chrome_env_override(Some("".into())), None);
        assert_eq!(
            chrome_env_override(Some(r"C:\Users\PC".into())),
            Some(("USERPROFILE", std::ffi::OsString::from(r"C:\Users\PC")))
        );
    }

    #[test]
    fn port_transport_binds_devtools_to_loopback_only() {
        let args = chrome_launch_args(Path::new("/p"), 1080, CdpTransportKind::Port, Some(51234)).unwrap();
        assert!(args.contains(&"--remote-debugging-address=127.0.0.1".to_string()));
        assert!(args.contains(&"--remote-debugging-port=51234".to_string()));
        assert!(!args.iter().any(|a| a == "--remote-debugging-pipe"));
        assert!(chrome_launch_args(Path::new("/p"), 1080, CdpTransportKind::Port, None).is_err());
        // The OS hands out a port that can be bound again once released (Chrome binds it next).
        let port = free_loopback_port().unwrap();
        assert!(port > 0);
        drop(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("released port is bindable"));
    }
}
