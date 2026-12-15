//! The Console Host service's control pipe and the two Windows-only actions of `/api/console-host`, as TS 62d8b6e2b
//! (`console-host-pipes.ts`, `console-host-control-client.ts`, `console-host-status.ts`, `console-host-files.ts`).
//!
//! The control API is one JSON line in, one JSON line out, then the pipe closes. Five commands exist (`hello`,
//! `status`, `off`, `stage-ui`, `stage-core`); none of them controls the desktop, so PPM calls them with its user's
//! rights alone. The answer is data from another process: size-capped, parsed defensively, and only known fields are
//! taken out of it (`reduce_status`).
//!
//! The pipes live under `ProtectedPrefix\Administrators`, so only SYSTEM or an administrator can create them.
//! `PPM_CONSOLE_HOST_TEST_PIPES` points both at a stand-in service instead (a path prefix: Unix sockets off Windows,
//! pipe names on Windows). TS honours it only in a test run from source; ppm-rs only in a `contract-tests` build,
//! never in a release, because those names are not protected and another user could answer in the service's place.
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

pub(crate) const CONTROL_PIPE: &str = r"\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-control";
pub(crate) const RELAY_PIPE: &str = r"\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-relay";

/// Largest answer accepted; status and hello are a few hundred bytes.
const MAX_ANSWER_BYTES: usize = 64 * 1024;
const CONTROL_TIMEOUT: Duration = Duration::from_millis(3_000);

pub(crate) struct Pipes {
    /// False where no service exists yet: everything falls back to the old Remote Desktop.
    pub supported: bool,
    pub relay: String,
    pub control: String,
}

/// 0 = nothing said yet, 1 = said "used", 2 = said "ignored": each is said once, as TS's `warned`.
static WARNED: AtomicU8 = AtomicU8::new(0);

pub(crate) fn pipes() -> Pipes {
    pipes_for(std::env::var("PPM_CONSOLE_HOST_TEST_PIPES").ok().as_deref(), cfg!(feature = "contract-tests"))
}

fn pipes_for(test_pipes: Option<&str>, test_run: bool) -> Pipes {
    let prefix = test_pipes.map(str::trim).filter(|p| !p.is_empty());
    if let (Some(prefix), true) = (prefix, test_run) {
        if WARNED.swap(1, Ordering::Relaxed) != 1 {
            plog!(Warn, "console-host", "[WARN] ", "PPM_CONSOLE_HOST_TEST_PIPES is set: talking to a stand-in service, not the installed one (test run)");
        }
        return Pipes { supported: true, relay: format!("{prefix}-relay"), control: format!("{prefix}-control") };
    }
    if prefix.is_some() && WARNED.swap(2, Ordering::Relaxed) != 2 {
        plog!(Warn, "console-host", "[WARN] ", "PPM_CONSOLE_HOST_TEST_PIPES is set but ignored: it is only honoured in a test run");
    }
    Pipes { supported: cfg!(windows), relay: RELAY_PIPE.to_owned(), control: CONTROL_PIPE.to_owned() }
}

/// Why a control request got no usable answer (TS `ControlResult.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fail {
    Absent,
    Timeout,
    Refused,
    BadAnswer,
}

impl Fail {
    fn as_str(self) -> &'static str {
        match self {
            Fail::Absent => "absent",
            Fail::Timeout => "timeout",
            Fail::Refused => "refused",
            Fail::BadAnswer => "bad-answer",
        }
    }
}

/// TS `controlRequest`: one command, one answer object, within `timeout` (a busy pipe is waited on until then).
pub(crate) async fn control_request(cmd: &str, path: &str, timeout: Duration) -> Result<Map<String, Value>, Fail> {
    match tokio::time::timeout(timeout, exchange(cmd, path)).await {
        Ok(result) => result,
        Err(_) => Err(Fail::Timeout),
    }
}

async fn exchange(cmd: &str, path: &str) -> Result<Map<String, Value>, Fail> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut pipe = connect(path).await?;
    let line = format!("{}\n", json!({ "cmd": cmd }));
    // A write the service refuses is answered by what it said before closing, as the socket's `end` is in TS.
    let _ = pipe.write_all(line.as_bytes()).await;
    let mut got: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = match pipe.read(&mut buf).await {
            Ok(n) => n,
            // TS's socket `error` after connecting is not handled there; the timer answers it. A closed read is an end.
            Err(_) => 0,
        };
        if n == 0 {
            return if got.is_empty() { Err(Fail::BadAnswer) } else { parse_answer(&String::from_utf8_lossy(&got)) };
        }
        let seen = got.len();
        got.extend_from_slice(&buf[..n]);
        if got.len() > MAX_ANSWER_BYTES {
            return Err(Fail::BadAnswer);
        }
        // A newline byte is never part of another UTF-8 character, so only the new bytes need looking at.
        if let Some(nl) = got[seen..].iter().position(|&b| b == b'\n') {
            return parse_answer(&String::from_utf8_lossy(&got[..seen + nl]));
        }
    }
}

#[cfg(windows)]
pub(crate) async fn connect(path: &str) -> Result<tokio::net::windows::named_pipe::NamedPipeClient, Fail> {
    use tokio::net::windows::named_pipe::ClientOptions;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;
    loop {
        match ClientOptions::new().open(path) {
            Ok(client) => return Ok(client),
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => return Err(Fail::Absent),
            // Every instance is taken: wait for one, as the caller's timer allows.
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => tokio::time::sleep(Duration::from_millis(50)).await,
            Err(_) => return Err(Fail::Refused),
        }
    }
}

#[cfg(unix)]
pub(crate) async fn connect(path: &str) -> Result<tokio::net::UnixStream, Fail> {
    match tokio::net::UnixStream::connect(path).await {
        Ok(stream) => Ok(stream),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Fail::Absent),
        Err(_) => Err(Fail::Refused),
    }
}

fn parse_answer(line: &str) -> Result<Map<String, Value>, Fail> {
    match serde_json::from_str::<Value>(crate::basic::appearance::js_trim(line)) {
        Ok(Value::Object(answer)) => Ok(answer),
        _ => Err(Fail::BadAnswer),
    }
}

// ---- what PPM shows

/// A string of 1 to `max` UTF-16 units.
fn str_field(v: Option<&Value>, max: usize) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty() && s.encode_utf16().count() <= max)
}

fn bool_field(v: Option<&Value>) -> Option<bool> {
    v.and_then(Value::as_bool)
}

/// `Number.isSafeInteger(v) && v >= 0`: `1.0` is an integer to JS, `-0` is 0.
fn int_field(v: Option<&Value>) -> Option<u64> {
    let n = v?.as_f64()?;
    (n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n)).then_some(n as u64)
}

fn obj_field(v: Option<&Value>) -> Option<&Map<String, Value>> {
    v.and_then(Value::as_object)
}

/// TS `safeDirectOrigin`: only `https://<host>:<port>` with no path, so the UI never frames something else.
pub(crate) fn safe_direct_origin(v: Option<&Value>) -> Option<String> {
    let s = str_field(v, 300)?;
    let u = url::Url::parse(s).ok()?;
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() || u.path() != "/" {
        return None;
    }
    // `u.search` and `u.hash` are "" for a bare `?` or `#`.
    if u.query().is_some_and(|q| !q.is_empty()) || u.fragment().is_some_and(|f| !f.is_empty()) {
        return None;
    }
    Some(u.origin().ascii_serialization())
}

/// TS `safeHostname`: a DNS name only (letters, digits, dots, hyphens), so it can be shown and linked safely.
pub(crate) fn safe_hostname(v: Option<&Value>) -> Option<String> {
    let s = str_field(v, 253)?.to_lowercase();
    static NAME: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let name = NAME.get_or_init(|| regex::Regex::new(r"^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$").expect("pattern"));
    (!s.is_empty() && s.len() <= 253 && name.is_match(&s)).then_some(s)
}

/// TS `reduceStatus`: the two answers turned into what the UI shows; absent fields are left out, in TS's order.
pub(crate) fn reduce_status(hello: &Map<String, Value>, status: &Map<String, Value>) -> Value {
    let direct = obj_field(status.get("direct"));
    let relay = obj_field(status.get("relay"));
    let session = obj_field(status.get("session"));
    let lockout = obj_field(status.get("lockout"));
    let tunnel = obj_field(status.get("tunnel"));
    let mut out = Map::new();
    out.insert("supported".into(), json!(true));
    out.insert("service".into(), json!("on"));
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            out.insert(k.into(), v);
        }
    };
    put("coreVersion", str_field(hello.get("coreVersion"), 64).map(|s| json!(s)));
    put("uiVersion", str_field(hello.get("uiVersion"), 64).map(|s| json!(s)));
    put("protocolVersion", int_field(hello.get("protocolVersion")).map(|n| json!(n)));
    put(
        "relayEnabled",
        bool_field(relay.and_then(|r| r.get("enabled"))).or_else(|| bool_field(hello.get("relay"))).map(|b| json!(b)),
    );
    put("directOrigin", safe_direct_origin(direct.and_then(|d| d.get("url"))).map(|s| json!(s)));
    put("directListening", bool_field(direct.and_then(|d| d.get("listening"))).map(|b| json!(b)));
    put("mode", status.get("mode").and_then(Value::as_str).filter(|m| *m == "test" || *m == "real").map(|m| json!(m)));
    put("expiresAt", int_field(status.get("expiresAt")).map(|n| json!(n)));
    let session_path = session.and_then(|s| s.get("path")).and_then(Value::as_str).filter(|p| *p == "direct" || *p == "relay");
    let session_since = int_field(session.and_then(|s| s.get("since")));
    put("session", session_path.zip(session_since).map(|(path, since)| json!({ "path": path, "since": since })));
    let tunnel_host = safe_hostname(tunnel.and_then(|t| t.get("hostname")));
    let tunnel_rights = tunnel.and_then(|t| t.get("rights")).and_then(Value::as_str).filter(|r| *r == "user" || *r == "full");
    put("tunnel", tunnel_host.zip(tunnel_rights).map(|(hostname, rights)| json!({ "hostname": hostname, "rights": rights })));
    let lock = |k: &str| bool_field(lockout.and_then(|l| l.get(k)));
    put(
        "lockout",
        lock("direct").zip(lock("relay")).map(|(direct, relay)| {
            let mut l = json!({ "direct": direct, "relay": relay });
            if let Some(tunnel) = lock("tunnel") {
                l["tunnel"] = json!(tunnel);
            }
            l
        }),
    );
    Value::Object(out)
}

/// `{ok:false, error}` from the service: its words are not shown, only that it refused.
fn refused(answer: &Map<String, Value>) -> bool {
    answer.get("ok") != Some(&Value::Bool(true))
}

/// TS `getConsoleHostStatus`.
pub(crate) async fn status() -> Value {
    status_within(CONTROL_TIMEOUT).await
}

/// TS `getConsoleHostStatus({ timeoutMs })`: `timeout` is per control request (`hello`, then `status`).
pub(crate) async fn status_within(timeout: Duration) -> Value {
    let p = pipes();
    if !p.supported {
        return json!({ "supported": false, "service": "absent" });
    }
    status_at(&p.control, timeout).await
}

pub(crate) async fn status_at(control: &str, timeout: Duration) -> Value {
    let hello = match control_request("hello", control, timeout).await {
        Ok(answer) => answer,
        Err(Fail::Absent) => return json!({ "supported": true, "service": "absent" }),
        Err(why) => return json!({ "supported": true, "service": "error", "error": format!("the service did not answer ({})", why.as_str()) }),
    };
    if refused(&hello) {
        return json!({ "supported": true, "service": "error", "error": "the service refused hello" });
    }
    let status = match control_request("status", control, timeout).await {
        Ok(answer) => answer,
        Err(why) => {
            return json!({ "supported": true, "service": "error", "error": format!("the service did not report its status ({})", why.as_str()) })
        }
    };
    if refused(&status) {
        return json!({ "supported": true, "service": "error", "error": "the service refused status" });
    }
    reduce_status(&hello, &status)
}

/// TS `turnConsoleHostOff`: the emergency off. Anyone may ask for it; turning the service back on needs an administrator.
pub(crate) async fn turn_off() -> Result<(), String> {
    off_at(&pipes().control, CONTROL_TIMEOUT).await
}

pub(crate) async fn off_at(control: &str, timeout: Duration) -> Result<(), String> {
    match control_request("off", control, timeout).await {
        Ok(answer) if refused(&answer) => Err("the service refused".into()),
        Ok(_) => Ok(()),
        Err(Fail::Absent) => Err("the service is not running".into()),
        Err(why) => Err(format!("the service did not answer ({})", why.as_str())),
    }
}

// ---- files and restart, with the signed-in user's own rights

/// The clipboard's file list, read in the user's own session. Base64 on the way out, because PowerShell writes its
/// console in whatever code page is active and a Vietnamese file name would not survive that.
#[cfg_attr(not(windows), allow(dead_code))]
const READ_COPIED_FILES: &str = concat!(
    "$ErrorActionPreference='Stop'; ",
    "$l = Get-Clipboard -Format FileDropList; ",
    "$o = @(foreach ($f in $l) { $i = Get-Item -LiteralPath $f.FullName -ErrorAction SilentlyContinue; if ($i) { [pscustomobject]@{ path = $i.FullName; name = $i.Name; isDir = [bool]$i.PSIsContainer; size = $(if ($i.PSIsContainer) { 0 } else { $i.Length }) } } }); ",
    "[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -InputObject $o -Compress)))",
);

/// TS `parseCopiedFiles`: what the script prints; anything malformed is dropped, never passed on. At most 500.
pub(crate) fn parse_copied_files(stdout: &str) -> Vec<Value> {
    let bytes = crate::extensions::vscode_api::node_base64(crate::basic::appearance::js_trim(stdout));
    let Ok(list) = serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)) else {
        return Vec::new();
    };
    let items: Vec<Value> = match list {
        Value::Array(items) => items,
        Value::Object(_) => vec![list],
        _ => Vec::new(),
    };
    items
        .iter()
        .filter_map(|it| {
            let path = it.get("path")?.as_str()?;
            let name = it.get("name")?.as_str()?;
            let size = int_field(it.get("size")).unwrap_or(0);
            Some(json!({ "path": path, "name": name, "size": size, "isDir": it.get("isDir") == Some(&Value::Bool(true)) }))
        })
        .take(500)
        .collect()
}

/// TS `readCopiedFiles`.
pub(crate) async fn read_copied_files() -> Value {
    #[cfg(windows)]
    {
        let r = crate::basic::system_info::run_program(&["powershell.exe", "-NoProfile", "-NonInteractive", "-STA", "-Command", READ_COPIED_FILES], 10_000).await;
        if r.code != Some(0) {
            let error = if r.timed_out { "reading the clipboard timed out" } else { "could not read the clipboard" };
            return json!({ "supported": true, "files": [], "error": error });
        }
        json!({ "supported": true, "files": parse_copied_files(&r.stdout) })
    }
    #[cfg(not(windows))]
    {
        json!({ "supported": false, "files": [] })
    }
}

/// TS `restartMachine`: this machine restarts in five seconds, as the signed-in user could from the Start menu.
pub(crate) async fn restart_machine() -> Result<(), String> {
    #[cfg(windows)]
    {
        let r = crate::basic::system_info::run_program(&["shutdown.exe", "/r", "/t", "5", "/c", "Restarted from PPM Remote Desktop"], 10_000).await;
        if r.code == Some(0) {
            Ok(())
        } else {
            Err("Windows refused the restart".into())
        }
    }
    #[cfg(not(windows))]
    {
        Err("restarting from PPM is only offered on Windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type Answers = Vec<(&'static str, Option<String>)>;

    /// Answers one connection: reads one line, records its `cmd`, writes the table's answer (`None` = never answers).
    async fn answer_one<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(stream: S, answers: Answers, seen: Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (r, mut w) = tokio::io::split(stream);
        let mut line = String::new();
        if BufReader::new(r).read_line(&mut line).await.is_err() {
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
    }

    /// A control pipe that answers each command from a table (`None` = never answers); records what it was asked.
    /// A Unix socket off Windows, a named pipe on Windows (the same transport the service uses).
    #[cfg(unix)]
    async fn fake_control(answers: Answers) -> (tempfile::TempDir, String, Arc<Mutex<Vec<String>>>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sock").to_string_lossy().into_owned();
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(answer_one(stream, answers.clone(), seen.clone()));
            }
        });
        (dir, path, asked)
    }

    #[cfg(windows)]
    async fn fake_control(answers: Answers) -> (tempfile::TempDir, String, Arc<Mutex<Vec<String>>>) {
        use tokio::net::windows::named_pipe::ServerOptions;
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = tempfile::tempdir().unwrap();
        let path = format!(r"\\.\pipe\ppm-rs-test-control-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let mut server = ServerOptions::new().first_pipe_instance(true).create(&path).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (seen, name) = (asked.clone(), path.clone());
        tokio::spawn(async move {
            while server.connect().await.is_ok() {
                // The next instance exists before this one is answered, so a second connection never finds no pipe.
                let Ok(next) = ServerOptions::new().create(&name) else { break };
                let connected = std::mem::replace(&mut server, next);
                tokio::spawn(answer_one(connected, answers.clone(), seen.clone()));
            }
        });
        (dir, path, asked)
    }

    #[tokio::test]
    async fn the_control_client_sends_one_line_and_reads_one_answer_like_ts() {
        let (_d, path, asked) = fake_control(vec![("hello", Some(r#"{"ok":true,"coreVersion":"1.0.0"}"#.into())), ("x", None), ("arr", Some("[1,2]".into()))]).await;
        let answer = control_request("hello", &path, CONTROL_TIMEOUT).await.unwrap();
        assert_eq!(Value::Object(answer), json!({"ok": true, "coreVersion": "1.0.0"}));
        assert_eq!(*asked.lock().unwrap(), ["hello"]);
        assert_eq!(control_request("hello", &format!("{path}.none"), CONTROL_TIMEOUT).await, Err(Fail::Absent));
        assert_eq!(control_request("x", &path, Duration::from_millis(200)).await, Err(Fail::Timeout));
        assert_eq!(control_request("arr", &path, CONTROL_TIMEOUT).await, Err(Fail::BadAnswer));
    }

    #[tokio::test]
    async fn an_answer_over_64k_or_empty_is_a_bad_answer() {
        let (_d, path, _) = fake_control(vec![("big", Some(format!("{{\"ok\":true,\"x\":\"{}\"}}", "a".repeat(70_000)))), ("none", Some(String::new()))]).await;
        assert_eq!(control_request("big", &path, CONTROL_TIMEOUT).await, Err(Fail::BadAnswer));
        // An empty line is "" to JSON.parse: not an object.
        assert_eq!(control_request("none", &path, CONTROL_TIMEOUT).await, Err(Fail::BadAnswer));
    }

    #[tokio::test]
    async fn hello_and_status_become_what_settings_shows() {
        let status = json!({
            "ok": true, "mode": "test", "expiresAt": 1764633600000u64, "runEndsAt": null,
            "direct": { "listening": true, "url": "https://hien-pc.tail1.ts.net:8444" },
            "relay": { "enabled": true, "pipe": RELAY_PIPE },
            "session": { "path": "relay", "since": 1764572400000u64 }, "lockout": { "direct": false, "relay": false },
        });
        let hello = json!({ "ok": true, "coreVersion": "1.0.0", "uiVersion": "1.0.3", "protocolVersion": 1, "minProtocol": 1, "relay": true });
        let (_d, path, _) = fake_control(vec![("hello", Some(hello.to_string())), ("status", Some(status.to_string()))]).await;
        let got = status_at(&path, CONTROL_TIMEOUT).await;
        assert_eq!(
            got.to_string(),
            json!({
                "supported": true, "service": "on", "coreVersion": "1.0.0", "uiVersion": "1.0.3", "protocolVersion": 1, "relayEnabled": true,
                "directOrigin": "https://hien-pc.tail1.ts.net:8444", "directListening": true, "mode": "test", "expiresAt": 1764633600000u64,
                "session": { "path": "relay", "since": 1764572400000u64 }, "lockout": { "direct": false, "relay": false },
            })
            .to_string()
        );

        let (_d2, refusing, _) = fake_control(vec![("hello", Some(r#"{"ok":false,"error":"<b>anything</b>"}"#.into()))]).await;
        assert_eq!(status_at(&refusing, CONTROL_TIMEOUT).await, json!({"supported": true, "service": "error", "error": "the service refused hello"}));
        assert_eq!(status_at(&format!("{path}.none"), CONTROL_TIMEOUT).await, json!({"supported": true, "service": "absent"}));
        let (_d3, silent, _) = fake_control(vec![("hello", None)]).await;
        assert_eq!(
            status_at(&silent, Duration::from_millis(200)).await,
            json!({"supported": true, "service": "error", "error": "the service did not answer (timeout)"})
        );
    }

    /// `ppm_status` → `remoteDesktop` from a service that answers, one that does not, and none at all: the links are
    /// read from the status the control pipe gives (TS f04c72f11), and a service that hangs costs at most the timeout.
    #[tokio::test]
    async fn the_remote_desktop_links_come_from_the_live_status() {
        use crate::ops::console_host_links::remote_desktop_links;
        let status = json!({ "ok": true, "direct": { "listening": true, "url": "https://hien-pc.tail1.ts.net:8444" }, "relay": { "enabled": true } });
        let hello = json!({ "ok": true, "coreVersion": "1.0.0", "relay": true });
        let (_d, path, _) = fake_control(vec![("hello", Some(hello.to_string())), ("status", Some(status.to_string()))]).await;
        let on = status_at(&path, Duration::from_millis(1_500)).await;
        let links = remote_desktop_links(&on, Some("https://pc.example.com/x?token=t"));
        assert_eq!(
            links.to_string(),
            json!({
                "consoleHost": "on",
                "tailscale": { "url": "https://hien-pc.tail1.ts.net:8444/", "listening": true,
                    "needs": "the Tailscale app on the device, signed in to the owner's Tailscale account; this page also enrols a new device's fingerprint" },
                "throughPpm": { "url": "https://pc.example.com/", "usable": true,
                    "needs": "open the address, sign in to PPM, then Remote Desktop; a new device enrols with a one-time code from Add a device on a device already enrolled (QR code, fingerprint scan first)" },
                "addDevice": "In Remote Desktop on a device already enrolled: the Add a device button above the picture.",
            })
            .to_string()
        );

        let (_d2, silent, _) = fake_control(vec![("hello", None)]).await;
        let started = std::time::Instant::now();
        let hung = status_at(&silent, Duration::from_millis(300)).await;
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(remote_desktop_links(&hung, Some("https://pc.example.com"))["consoleHost"], "error");
        let absent = status_at(&format!("{path}.none"), Duration::from_millis(300)).await;
        assert_eq!(
            remote_desktop_links(&absent, Some("https://pc.example.com")),
            json!({ "consoleHost": "absent", "tailscale": null, "throughPpm": null, "addDevice": null })
        );
    }

    #[tokio::test]
    async fn off_is_sent_and_reported() {
        let (_d, path, asked) = fake_control(vec![("off", Some(r#"{"ok":true}"#.into()))]).await;
        assert_eq!(off_at(&path, CONTROL_TIMEOUT).await, Ok(()));
        assert_eq!(*asked.lock().unwrap(), ["off"]);
        assert_eq!(off_at(&format!("{path}.none"), CONTROL_TIMEOUT).await, Err("the service is not running".into()));
        let (_d2, refusing, _) = fake_control(vec![("off", Some(r#"{"ok":false}"#.into()))]).await;
        assert_eq!(off_at(&refusing, CONTROL_TIMEOUT).await, Err("the service refused".into()));
    }

    #[test]
    fn fields_of_the_wrong_type_or_size_are_dropped_and_the_address_must_be_a_bare_https_origin() {
        let m = |v: Value| v.as_object().unwrap().clone();
        let s = reduce_status(&m(json!({})), &m(json!({ "tunnel": { "hostname": "PC.Example.com", "rights": "user" }, "lockout": { "direct": false, "relay": false, "tunnel": true } })));
        assert_eq!(s["tunnel"], json!({ "hostname": "pc.example.com", "rights": "user" }));
        assert_eq!(s["lockout"], json!({ "direct": false, "relay": false, "tunnel": true }));
        assert!(reduce_status(&m(json!({})), &m(json!({ "tunnel": null }))).get("tunnel").is_none());
        assert!(reduce_status(&m(json!({})), &m(json!({ "tunnel": { "hostname": "evil.com/x", "rights": "user" } }))).get("tunnel").is_none());
        assert!(reduce_status(&m(json!({})), &m(json!({ "tunnel": { "hostname": "pc.example.com", "rights": "admin" } }))).get("tunnel").is_none());
        assert_eq!(reduce_status(&m(json!({})), &m(json!({ "lockout": { "direct": true, "relay": false } })))["lockout"], json!({ "direct": true, "relay": false }));

        let s = reduce_status(
            &m(json!({ "coreVersion": 7, "uiVersion": "x".repeat(65), "protocolVersion": 1.5, "relay": "yes" })),
            &m(json!({ "mode": "forever", "relay": { "enabled": "yes" }, "session": { "path": "elsewhere", "since": 1 }, "lockout": { "direct": 1, "relay": true }, "expiresAt": -5 })),
        );
        assert_eq!(s, json!({ "supported": true, "service": "on" }));
        let s = reduce_status(&m(json!({ "ok": true, "coreVersion": "1.0.0", "uiVersion": null })), &m(json!({ "ok": true, "session": null, "direct": { "listening": false, "url": null } })));
        assert_eq!(s, json!({ "supported": true, "service": "on", "coreVersion": "1.0.0", "directListening": false }));
        // JS reads 1.0 as an integer.
        assert_eq!(reduce_status(&m(json!({ "protocolVersion": 1.0 })), &m(json!({})))["protocolVersion"], json!(1));

        let origin = |s: &str| safe_direct_origin(Some(&json!(s)));
        assert_eq!(origin("https://hien-pc.tail1.ts.net:8444").as_deref(), Some("https://hien-pc.tail1.ts.net:8444"));
        assert_eq!(origin("https://hien-pc.tail1.ts.net:8444/").as_deref(), Some("https://hien-pc.tail1.ts.net:8444"));
        assert_eq!(origin("https://HIEN-PC.example:443/?#").as_deref(), Some("https://hien-pc.example"));
        for bad in ["http://hien-pc.tail1.ts.net:8444", "https://evil.example/path", "https://u:p@host:8444", "javascript:alert(1)", "https://a.b/?x=1", "https://a.b/#f"] {
            assert_eq!(origin(bad), None, "{bad}");
        }
    }

    #[test]
    fn copied_files_are_read_from_base64_json_and_anything_malformed_is_dropped() {
        use base64::Engine;
        let enc = |v: Value| base64::engine::general_purpose::STANDARD.encode(v.to_string());
        let out = parse_copied_files(&format!(
            "  {}\r\n",
            enc(json!([
                { "path": "C:\\Users\\a\\báo cáo.pdf", "name": "báo cáo.pdf", "isDir": false, "size": 12 },
                { "path": "C:\\Users\\a\\Ảnh", "name": "Ảnh", "isDir": true, "size": 0 },
                { "path": 7, "name": "x" },
                { "path": "C:\\y", "name": "y", "size": -1 },
            ]))
        ));
        assert_eq!(
            Value::Array(out),
            json!([
                { "path": "C:\\Users\\a\\báo cáo.pdf", "name": "báo cáo.pdf", "size": 12, "isDir": false },
                { "path": "C:\\Users\\a\\Ảnh", "name": "Ảnh", "size": 0, "isDir": true },
                { "path": "C:\\y", "name": "y", "size": 0, "isDir": false },
            ])
        );
        // One file: ConvertTo-Json writes an object, not a list.
        assert_eq!(parse_copied_files(&enc(json!({ "path": "C:\\a", "name": "a", "size": 1 }))).len(), 1);
        assert!(parse_copied_files("not base64 at all!!").is_empty());
        assert!(parse_copied_files("").is_empty());
        let many: Vec<Value> = (0..600).map(|i| json!({ "path": format!("C:\\{i}"), "name": format!("{i}") })).collect();
        assert_eq!(parse_copied_files(&enc(Value::Array(many))).len(), 500);
    }

    #[test]
    fn test_pipes_are_honoured_only_in_a_test_build() {
        let p = pipes_for(Some(" /tmp/x "), true);
        assert!(p.supported);
        assert_eq!((p.control.as_str(), p.relay.as_str()), ("/tmp/x-control", "/tmp/x-relay"));
        let p = pipes_for(Some("/tmp/x"), false);
        assert_eq!((p.supported, p.control.as_str()), (cfg!(windows), CONTROL_PIPE));
        let p = pipes_for(Some("  "), true);
        assert_eq!(p.control, CONTROL_PIPE);
    }

    /// The viewer package ppm-rs carries for the service (`native/ppm-console-host/ui`, vendored from the TS pin): it is
    /// what TS's `checkBundledUi` accepts, every byte matches the pin record, and the manifest is the one the release
    /// signature names. ppm-rs does not sign it; the service checks the signature and every hash again itself.
    #[test]
    fn the_vendored_viewer_package_is_whole_and_matches_its_pin() {
        use sha2::{Digest, Sha256};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../native/ppm-console-host");
        let sha = |p: &std::path::Path| format!("{:x}", Sha256::digest(std::fs::read(p).unwrap()));
        let ui = root.join("ui");

        // TS `checkBundledUi`.
        let m: Value = serde_json::from_slice(&std::fs::read(ui.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(m["name"], "ppm-console-ui");
        let version = regex::Regex::new(r"^(\d+)\.(\d+)\.(\d+)(?:-[A-Za-z]+\.(\d+))?$").unwrap();
        assert!(version.is_match(m["version"].as_str().unwrap()), "{}", m["version"]);
        assert!(m["minProtocol"].is_u64());
        let safe = regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").unwrap();
        let files = m["files"].as_array().unwrap();
        assert!(!files.is_empty() && files.len() <= 512);
        let mut listed = std::collections::BTreeSet::new();
        for f in files {
            let path = f["path"].as_str().unwrap();
            assert!(safe.is_match(path) && path != "manifest.json" && path != "manifest.json.minisig", "{path}");
            assert!(listed.insert(path.to_owned()), "{path} listed twice");
            let file = ui.join(path);
            assert_eq!(std::fs::metadata(&file).unwrap().len(), f["size"].as_u64().unwrap(), "{path}");
            assert_eq!(sha(&file), f["sha256"].as_str().unwrap(), "{path}");
        }
        for entry in std::fs::read_dir(&ui).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(listed.contains(&name) || name == "manifest.json" || name == "manifest.json.minisig", "{name} is not in the manifest");
        }
        assert!(ui.join("manifest.json.minisig").is_file(), "no signature beside the manifest");

        // The release record names this manifest, and every vendored byte is the pin's.
        let release: Value = serde_json::from_slice(&std::fs::read(root.join("ui-release.json")).unwrap()).unwrap();
        assert_eq!(release["version"], m["version"]);
        assert_eq!(release["manifestSha256"].as_str().unwrap(), sha(&ui.join("manifest.json")));
        let pin: Value = serde_json::from_slice(&std::fs::read(root.join("ui-pin.json")).unwrap()).unwrap();
        let pinned = pin["files"].as_object().unwrap();
        let mut on_disk: Vec<String> = vec!["ui-release.json".into(), "ui-release.minisig".into()];
        on_disk.extend(std::fs::read_dir(&ui).unwrap().map(|e| format!("ui/{}", e.unwrap().file_name().to_string_lossy())));
        on_disk.sort();
        assert_eq!(on_disk, pinned.keys().cloned().collect::<Vec<_>>());
        for (rel, want) in pinned {
            assert_eq!(sha(&root.join(rel)), want.as_str().unwrap(), "{rel} differs from the pin");
        }
    }
}
