//! Where the Console Host service listens and how PPM reaches it (`console-host-pipes.ts`,
//! `local-pipe-connect.ts`, `console-host-control-client.ts`, `length-prefixed-frames.ts`).
//!
//! The service's two Windows named pipes live under `ProtectedPrefix\Administrators`, so only SYSTEM or
//! an administrator can create those names. On top of that, every connection checks who is serving
//! the pipe: its server process must be the `PPMConsoleHost` service itself, or the core that service's
//! launcher started (a child of the service process, created after it). Anything else is refused,
//! never talked to: a program that managed to serve the name would otherwise read PPM's relay bytes
//! and answer its status and off.
//!
//! `PPM_CONSOLE_HOST_TEST_PIPES` points both pipes at a stand-in service instead (Unix sockets on
//! Linux/macOS, pipe names on Windows). It is honoured only in a test build (`cargo test`, or the
//! `console-host-test-pipes` feature, which no release carries), because the names it gives are not
//! protected; whenever it is set, PPM says so in its log, used or ignored. The server-process check is
//! skipped for a stand-in, which is not a service.
//!
//! A connection that finds every instance of the pipe busy is retried until the caller's deadline and
//! then reported as busy, distinct from "no pipe at all" (absent).
use serde_json::{Map, Value};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Pipe of the service's narrow control API (one JSON line per request).
pub(crate) const CONTROL_PIPE: &str = r"\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-control";
/// Pipe that carries the sealed channel between PPM and the service.
pub(crate) const RELAY_PIPE: &str = r"\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-relay";
/// The service's name in the Service Control Manager.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SERVICE_NAME: &str = "PPMConsoleHost";
/// Image name (lowercased, no `.exe`) of both the service and the core its launcher starts.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SERVICE_IMAGE: &str = "ppm-console-host";
/// Largest answer accepted on the control pipe; status and hello are a few hundred bytes.
const MAX_ANSWER_BYTES: usize = 64 * 1024;
/// How long a control request may take, from connecting to the answer (the reference's 3 s).
pub(crate) const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);
/// Pause between two attempts while every instance of the pipe is busy.
#[cfg_attr(not(windows), allow(dead_code))]
const BUSY_RETRY: Duration = Duration::from_millis(50);
pub(crate) const TEST_PIPES_ENV: &str = "PPM_CONSOLE_HOST_TEST_PIPES";
/// Test builds only: `1` keeps the server-process check on for stand-in pipes (which then fail it).
pub(crate) const TEST_CHECK_SERVER_ENV: &str = "PPM_CONSOLE_HOST_TEST_CHECK_SERVER";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pipes {
    /// False where no service exists (everything but Windows): Remote Desktop keeps the old path.
    pub supported: bool,
    pub relay: String,
    pub control: String,
    /// Whether the pipe's server process must be the installed service (false for a stand-in).
    pub check_server: bool,
}

/// Whether this build honours `PPM_CONSOLE_HOST_TEST_PIPES` (`isConsoleHostTestRun`).
pub(crate) const fn honours_test_pipes() -> bool {
    cfg!(any(test, feature = "console-host-test-pipes"))
}

static WARNED: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);

fn warn_once(used: bool) {
    let mut w = WARNED.lock().unwrap_or_else(|e| e.into_inner());
    if *w == Some(used) {
        return;
    }
    *w = Some(used);
    if used {
        log_warn!("console-host", "PPM_CONSOLE_HOST_TEST_PIPES is set: talking to a stand-in service, not the installed one (test build)");
    } else {
        log_warn!("console-host", "PPM_CONSOLE_HOST_TEST_PIPES is set but ignored: it is only honoured in a test build");
    }
}

/// Where the pipes are, from the environment of this process (`consoleHostPipes`).
pub(crate) fn pipes() -> Pipes {
    let mut p = pipes_for(std::env::var(TEST_PIPES_ENV).ok().as_deref(), cfg!(windows), honours_test_pipes());
    // A test build may ask for the server-process check on a stand-in too, to see it refuse one.
    if honours_test_pipes() && std::env::var(TEST_CHECK_SERVER_ENV).as_deref() == Ok("1") {
        p.check_server = true;
    }
    p
}

pub(crate) fn pipes_for(test_prefix: Option<&str>, windows: bool, test_build: bool) -> Pipes {
    if let Some(prefix) = test_prefix.map(str::trim).filter(|p| !p.is_empty()) {
        if test_build {
            warn_once(true);
            return Pipes { supported: true, relay: format!("{prefix}-relay"), control: format!("{prefix}-control"), check_server: false };
        }
        warn_once(false);
    }
    Pipes { supported: windows, relay: RELAY_PIPE.to_owned(), control: CONTROL_PIPE.to_owned(), check_server: true }
}

/// Why a pipe could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConnectError {
    /// No such pipe: the service is not installed, stopped, or switched off.
    Absent,
    /// Every instance of the pipe stayed busy until the deadline.
    Busy,
    /// The pipe exists but refused or failed the connection.
    Refused(String),
    /// Someone other than the Console Host service serves the pipe (only checked on Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    NotTheService(String),
}

pub(crate) trait PipeIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> PipeIo for T {}
pub(crate) type PipeStream = Box<dyn PipeIo>;

/// Opens a client end of `path`, waiting at most `deadline` while the pipe is busy.
pub(crate) async fn connect(path: &str, check_server: bool, deadline: Duration) -> Result<PipeStream, ConnectError> {
    imp::connect(path, check_server, deadline).await
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use tokio::net::windows::named_pipe::ClientOptions;

    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;

    pub(super) async fn connect(path: &str, check_server: bool, deadline: Duration) -> Result<PipeStream, ConnectError> {
        let until = tokio::time::Instant::now() + deadline;
        loop {
            match ClientOptions::new().open(path) {
                Ok(client) => {
                    if check_server {
                        verify_server(client.as_raw_handle())?;
                    }
                    return Ok(Box::new(client));
                }
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    if tokio::time::Instant::now() + BUSY_RETRY > until {
                        return Err(ConnectError::Busy);
                    }
                    tokio::time::sleep(BUSY_RETRY).await;
                }
                Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) || e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(ConnectError::Absent)
                }
                Err(e) => return Err(ConnectError::Refused(e.to_string())),
            }
        }
    }

    fn verify_server(handle: std::os::windows::io::RawHandle) -> Result<(), ConnectError> {
        let server = super::win::pipe_server_pid(handle)
            .ok_or_else(|| ConnectError::NotTheService("Windows could not say which process serves the pipe".into()))?;
        let service = super::win::service_pid()
            .ok_or_else(|| ConnectError::NotTheService("the PPMConsoleHost service is not running".into()))?;
        let table = crate::win_proc_tree::reaper::read_windows_process_list().unwrap_or_default();
        if super::server_is_service(server, service, &table) {
            Ok(())
        } else {
            Err(ConnectError::NotTheService(format!(
                "the pipe is served by process {server}, which is not the PPMConsoleHost service (process {service})"
            )))
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    /// Unix sockets: only ever a stand-in service (test builds); the installed service is Windows-only.
    pub(super) async fn connect(path: &str, _check_server: bool, deadline: Duration) -> Result<PipeStream, ConnectError> {
        match tokio::time::timeout(deadline, tokio::net::UnixStream::connect(path)).await {
            Err(_) => Err(ConnectError::Busy),
            Ok(Ok(s)) => Ok(Box::new(s)),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Err(ConnectError::Absent),
            Ok(Err(e)) => Err(ConnectError::Refused(e.to_string())),
        }
    }
}

/// Whether `server` (the process serving the pipe) is the `PPMConsoleHost` service (`service`): the
/// service process itself, or the core its launcher started, i.e. a `ppm-console-host` process whose
/// parent is the service and that was created no earlier than it (a parent id alone can be a reused
/// one). A pure function so every case is a table test.
#[cfg(any(windows, test))]
pub(crate) fn server_is_service(server: u32, service: u32, table: &[crate::win_proc_tree::reaper::ProcessEntry]) -> bool {
    if service == 0 || server == 0 {
        return false;
    }
    if server == service {
        return true;
    }
    let Some(child) = table.iter().find(|p| p.pid == server) else { return false };
    let Some(parent) = table.iter().find(|p| p.pid == service) else { return false };
    child.ppid == service
        && child.name == SERVICE_IMAGE
        && child.create_time_100ns > 0
        && parent.create_time_100ns > 0
        && child.create_time_100ns >= parent.create_time_100ns
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    const SC_MANAGER_CONNECT: u32 = 0x0001;
    const SERVICE_QUERY_STATUS: u32 = 0x0004;
    const SC_STATUS_PROCESS_INFO: u32 = 0;
    const SERVICE_RUNNING: u32 = 4;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetNamedPipeServerProcessId(pipe: *mut c_void, server_pid: *mut u32) -> i32;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenSCManagerW(machine: *const u16, database: *const u16, access: u32) -> *mut c_void;
        fn OpenServiceW(scm: *mut c_void, name: *const u16, access: u32) -> *mut c_void;
        fn QueryServiceStatusEx(service: *mut c_void, level: u32, buffer: *mut u8, size: u32, needed: *mut u32) -> i32;
        fn CloseServiceHandle(handle: *mut c_void) -> i32;
    }

    pub(super) fn pipe_server_pid(handle: std::os::windows::io::RawHandle) -> Option<u32> {
        let mut pid = 0u32;
        let ok = unsafe { GetNamedPipeServerProcessId(handle as *mut c_void, &mut pid) };
        (ok != 0 && pid != 0).then_some(pid)
    }

    /// The running `PPMConsoleHost` service's process id (`SERVICE_STATUS_PROCESS.dwProcessId`).
    pub(super) fn service_pid() -> Option<u32> {
        let name: Vec<u16> = super::SERVICE_NAME.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return None;
            }
            let svc = OpenServiceW(scm, name.as_ptr(), SERVICE_QUERY_STATUS);
            if svc.is_null() {
                CloseServiceHandle(scm);
                return None;
            }
            // SERVICE_STATUS_PROCESS: nine DWORDs; dwCurrentState is the second, dwProcessId the eighth.
            let mut buf = [0u32; 9];
            let mut needed = 0u32;
            let ok = QueryServiceStatusEx(svc, SC_STATUS_PROCESS_INFO, buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf) as u32, &mut needed);
            CloseServiceHandle(svc);
            CloseServiceHandle(scm);
            (ok != 0 && buf[1] == SERVICE_RUNNING && buf[7] != 0).then_some(buf[7])
        }
    }
}

// ---- control pipe: one JSON line in, one JSON line out ----

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ControlResult {
    Answer(Map<String, Value>),
    Absent,
    Timeout,
    Refused(String),
    BadAnswer(&'static str),
    /// The pipe is served by something other than the service: never talked to.
    NotTheService(String),
}

impl ControlResult {
    /// The reference's `reason` word for a failed request.
    pub(crate) fn reason(&self) -> &'static str {
        match self {
            Self::Answer(_) => "ok",
            Self::Absent => "absent",
            Self::Timeout => "timeout",
            Self::Refused(_) => "refused",
            Self::BadAnswer(_) => "bad-answer",
            Self::NotTheService(_) => "not-the-service",
        }
    }
}

/// `controlRequest`: one command on the control pipe of `pipes`, answered within `timeout`.
pub(crate) async fn control_request(pipes: &Pipes, cmd: &str, timeout: Duration) -> ControlResult {
    control_json(pipes, &serde_json::json!({"cmd":cmd}), timeout).await
}

pub(crate) async fn control_json(pipes: &Pipes, request: &Value, timeout: Duration) -> ControlResult {
    match tokio::time::timeout(timeout, control_inner(pipes, request, timeout)).await {
        Ok(r) => r,
        Err(_) => ControlResult::Timeout,
    }
}

async fn control_inner(pipes: &Pipes, request: &Value, timeout: Duration) -> ControlResult {
    let mut pipe = match connect(&pipes.control, pipes.check_server, timeout).await {
        Ok(p) => p,
        Err(ConnectError::Absent) => return ControlResult::Absent,
        Err(ConnectError::Busy) => return ControlResult::Timeout,
        Err(ConnectError::Refused(why)) => return ControlResult::Refused(why),
        Err(ConnectError::NotTheService(why)) => return ControlResult::NotTheService(why),
    };
    let line = format!("{request}\n");
    if let Err(e) = pipe.write_all(line.as_bytes()).await {
        return ControlResult::Refused(e.to_string());
    }
    let _ = pipe.flush().await;
    let mut got: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = match pipe.read(&mut chunk).await {
            Ok(n) => n,
            // A pipe the service closed after answering reads as an error on Windows (broken pipe).
            Err(_) if !got.is_empty() => 0,
            Err(e) => return ControlResult::Refused(e.to_string()),
        };
        if n == 0 {
            return if got.is_empty() { ControlResult::BadAnswer("empty answer") } else { parse_answer(&got) };
        }
        got.extend_from_slice(&chunk[..n]);
        if got.len() > MAX_ANSWER_BYTES {
            return ControlResult::BadAnswer("answer too large");
        }
        if let Some(nl) = got.iter().position(|&b| b == b'\n') {
            return parse_answer(&got[..nl]);
        }
    }
}

fn parse_answer(line: &[u8]) -> ControlResult {
    match serde_json::from_slice::<Value>(String::from_utf8_lossy(line).trim().as_bytes()) {
        Ok(Value::Object(m)) => ControlResult::Answer(m),
        _ => ControlResult::BadAnswer("not a JSON object"),
    }
}

// ---- relay pipe records: u32 big-endian length, then the frame ----

pub(crate) const LENGTH_PREFIX_BYTES: usize = 4;

/// One frame as it goes onto the pipe: the length prefix followed by the bytes.
pub(crate) fn encode_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(LENGTH_PREFIX_BYTES + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameTooLarge(pub usize);

/// Reassembles frames from pipe reads, which split and join them at arbitrary points.
pub(crate) struct FrameDecoder {
    buf: Vec<u8>,
    max: usize,
}

impl FrameDecoder {
    pub(crate) fn new(max: usize) -> Self {
        Self { buf: Vec::new(), max }
    }

    /// Bytes held while waiting for the rest of a frame.
    pub(crate) fn buffered(&self) -> usize {
        self.buf.len()
    }

    /// Feeds one read; returns the frames it completed, or the length of a frame over the limit.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<Vec<u8>>, FrameTooLarge> {
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();
        let mut at = 0usize;
        loop {
            let rest = &self.buf[at..];
            if rest.len() < LENGTH_PREFIX_BYTES {
                break;
            }
            let len = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
            if len > self.max {
                return Err(FrameTooLarge(len));
            }
            if rest.len() < LENGTH_PREFIX_BYTES + len {
                break;
            }
            frames.push(rest[LENGTH_PREFIX_BYTES..LENGTH_PREFIX_BYTES + len].to_vec());
            at += LENGTH_PREFIX_BYTES + len;
        }
        self.buf.drain(..at);
        Ok(frames)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::win_proc_tree::reaper::ProcessEntry;

    fn entry(pid: u32, ppid: u32, name: &str, created: u64) -> ProcessEntry {
        ProcessEntry { pid, ppid, name: name.into(), create_time_100ns: created, started_at: 0 }
    }

    #[test]
    fn only_windows_has_a_service_unless_a_stand_in_is_named() {
        assert!(pipes_for(None, true, false).supported);
        assert!(!pipes_for(None, false, false).supported);
        let p = pipes_for(Some("/tmp/x"), false, true);
        assert_eq!((p.supported, p.relay.as_str(), p.control.as_str(), p.check_server), (true, "/tmp/x-relay", "/tmp/x-control", false));
    }

    #[test]
    fn outside_a_test_build_the_stand_in_pipes_are_ignored() {
        let p = pipes_for(Some(r"\\.\pipe\evil"), true, false);
        assert_eq!(p.control, CONTROL_PIPE);
        assert_eq!(p.relay, RELAY_PIPE);
        assert!(p.check_server);
    }

    #[test]
    fn the_pipe_must_be_served_by_the_service_or_the_core_its_launcher_started() {
        let table = [
            entry(100, 4, "ppm-console-host", 1_000),
            entry(200, 100, "ppm-console-host", 2_000),
            entry(300, 100, "evil", 2_000),
            entry(400, 100, "ppm-console-host", 500),
            entry(500, 7, "ppm-console-host", 3_000),
        ];
        assert!(server_is_service(100, 100, &table), "the service itself");
        assert!(server_is_service(200, 100, &table), "the core the launcher started");
        assert!(!server_is_service(300, 100, &table), "another program the service started");
        assert!(!server_is_service(400, 100, &table), "older than the service: a reused parent id");
        assert!(!server_is_service(500, 100, &table), "a console host that is not the service's child");
        assert!(!server_is_service(600, 100, &table), "not in the process table");
        assert!(!server_is_service(100, 0, &table), "no service running");
    }

    #[test]
    fn records_on_the_pipe_are_exactly_the_protocol_vectors() {
        // `native/ppm-console-host/protocol/vectors/relay.json` (main), which this branch does not carry.
        let v = serde_json::json!({
            "maxRecord": 4194304,
            "records": [
                {"frame": "017b2274223a2268656c6c6f222c2276223a312c2270617468223a2272656c6179222c22636c69656e74457068223a224141227d",
                 "record": "00000034017b2274223a2268656c6c6f222c2276223a312c2270617468223a2272656c6179222c22636c69656e74457068223a224141227d"},
                {"frame": "10", "record": "0000000110"}
            ]
        });
        assert_eq!(v["maxRecord"].as_u64(), Some(4 * 1024 * 1024));
        for r in v["records"].as_array().unwrap() {
            let frame = hex(r["frame"].as_str().unwrap());
            let record = hex(r["record"].as_str().unwrap());
            assert_eq!(encode_frame(&frame), record);
            let mut d = FrameDecoder::new(4 * 1024 * 1024);
            assert_eq!(d.push(&record).unwrap(), vec![frame]);
        }
    }

    pub(crate) fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn the_decoder_joins_and_splits_frames_at_any_point() {
        let mut stream = encode_frame(b"abc");
        stream.extend(encode_frame(&[7u8; 300]));
        stream.extend(encode_frame(b"z"));
        for split in [1usize, 2, 3, 5, 17, 299, stream.len()] {
            let mut d = FrameDecoder::new(1024);
            let mut out = Vec::new();
            for c in stream.chunks(split) {
                out.extend(d.push(c).unwrap());
            }
            assert_eq!(out, vec![b"abc".to_vec(), vec![7u8; 300], b"z".to_vec()], "split {split}");
            assert_eq!(d.buffered(), 0);
        }
        let mut d = FrameDecoder::new(10);
        assert_eq!(d.push(&11u32.to_be_bytes()), Err(FrameTooLarge(11)));
    }

    /// A stand-in control pipe: answers each command from `answers` (None = never answers).
    #[cfg(unix)]
    pub(crate) async fn fake_control(answers: Vec<(&'static str, Option<String>)>) -> (tempfile::TempDir, String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::AsyncBufReadExt;
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("ch").to_string_lossy().into_owned();
        let path = format!("{prefix}-control");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = asked.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let answers = answers.clone();
                let seen = seen.clone();
                tokio::spawn(async move {
                    let (r, mut w) = sock.into_split();
                    let mut line = String::new();
                    let mut r = tokio::io::BufReader::new(r);
                    if r.read_line(&mut line).await.is_err() {
                        return;
                    }
                    let cmd = serde_json::from_str::<Value>(&line).ok().and_then(|v| v["cmd"].as_str().map(str::to_owned)).unwrap_or_default();
                    seen.lock().unwrap().push(cmd.clone());
                    match answers.iter().find(|(c, _)| *c == cmd).map(|(_, a)| a.clone()) {
                        Some(None) => tokio::time::sleep(Duration::from_secs(30)).await,
                        Some(Some(a)) => {
                            let _ = w.write_all(format!("{a}\n").as_bytes()).await;
                        }
                        None => {
                            let _ = w.write_all(b"{\"error\":\"unknown\"}\n").await;
                        }
                    }
                });
            }
        });
        (dir, prefix, asked)
    }

    #[cfg(unix)]
    pub(crate) fn stand_in(prefix: &str) -> Pipes {
        pipes_for(Some(prefix), false, true)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_control_client_sends_one_json_line_and_returns_the_answer() {
        let (_d, prefix, asked) = fake_control(vec![("hello", Some(r#"{"ok":true,"coreVersion":"1.0.0"}"#.into()))]).await;
        let r = control_request(&stand_in(&prefix), "hello", CONTROL_TIMEOUT).await;
        let ControlResult::Answer(m) = r else { panic!("{r:?}") };
        assert_eq!(Value::Object(m), serde_json::json!({"ok": true, "coreVersion": "1.0.0"}));
        assert_eq!(*asked.lock().unwrap(), vec!["hello".to_owned()]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_pipe_is_absent_a_silent_service_times_out_and_a_non_object_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let missing = stand_in(&dir.path().join("none").to_string_lossy());
        assert_eq!(control_request(&missing, "hello", CONTROL_TIMEOUT).await, ControlResult::Absent);
        let (_d, prefix, _) = fake_control(vec![("hello", None), ("status", Some("[1,2]".into()))]).await;
        assert_eq!(control_request(&stand_in(&prefix), "hello", Duration::from_millis(200)).await, ControlResult::Timeout);
        assert!(matches!(control_request(&stand_in(&prefix), "status", CONTROL_TIMEOUT).await, ControlResult::BadAnswer(_)));
    }
}
