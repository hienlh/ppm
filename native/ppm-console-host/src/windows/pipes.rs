//! Named pipes, all created with an explicit security descriptor and local clients only.
//!
//! - The control pipe answers the narrow API of [`crate::control_api`] for any signed-in user:
//!   describe the service, or turn it off (turning it off is easy, turning it on needs an admin).
//! - The two worker pipes are SYSTEM-only, single-instance, and named with a random nonce.

use crate::control_api::{Answer, StageKind, MAX_REQUEST_BYTES};
use crate::lifecycle::{StopReason, StopSignal};
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, ERROR_PIPE_CONNECTED, HLOCAL};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PeekNamedPipe, NAMED_PIPE_MODE, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

/// SYSTEM only.
pub const SDDL_SYSTEM_ONLY: &str = "D:P(A;;GA;;;SY)";
/// SYSTEM and Administrators full. Signed-in users get exactly what a client needs to open the pipe
/// for reading and writing (a request in, an answer out), and nothing that lets them serve it:
/// `0x12019B` = SYNCHRONIZE | READ_CONTROL | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES |
/// FILE_READ_EA | FILE_WRITE_EA | FILE_READ_DATA | FILE_WRITE_DATA.
/// - Generic write (`GW`) is not enough: opening for writing also needs FILE_READ_ATTRIBUTES, and
///   without it every `off` from a normal user was "Access is denied" (measured, HIEN-PC 29/11).
/// - Generic write also carries FILE_APPEND_DATA, which on a pipe is FILE_CREATE_PIPE_INSTANCE: a
///   user could add a server instance of their own and answer in the service's place. It is not
///   granted (the tests below check it).
pub const SDDL_CONTROL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x12019B;;;IU)(A;;0x12019B;;;AU)";

const BUFFER: u32 = 1024 * 1024;
const MAX_CONTROL_READERS: usize = 8;

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Which way bytes flow, seen from the server.
#[derive(Clone, Copy)]
pub enum Direction {
    /// The server reads, the client writes.
    Inbound,
    /// The server writes, the client reads.
    Outbound,
    /// Both ways on one handle. Used only with polling reads (`PeekNamedPipe`), so a read never
    /// sits blocked in `ReadFile` while another thread writes.
    Duplex,
}

/// Create one instance of a byte-mode pipe protected by `sddl`. Does not wait for a client.
pub fn create_server(name: &str, sddl: &str, dir: Direction, first_instance: bool, max_instances: u32) -> std::io::Result<File> {
    create_server_sized(name, sddl, dir, first_instance, max_instances, BUFFER)
}

/// As [`create_server`], with the in/out buffer size chosen by the caller.
pub fn create_server_sized(name: &str, sddl: &str, dir: Direction, first_instance: bool, max_instances: u32, buffer: u32) -> std::io::Result<File> {
    let wide_sddl = wide_null(sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(wide_sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None)
            .map_err(|e| std::io::Error::other(format!("SDDL: {e}")))?;
    }
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let access = match dir {
        Direction::Inbound => PIPE_ACCESS_INBOUND,
        Direction::Outbound => PIPE_ACCESS_OUTBOUND,
        Direction::Duplex => PIPE_ACCESS_DUPLEX,
    };
    let open_mode = FILE_FLAGS_AND_ATTRIBUTES(access.0 | if first_instance { FILE_FLAG_FIRST_PIPE_INSTANCE.0 } else { 0 });
    let pipe_mode = NAMED_PIPE_MODE(PIPE_TYPE_BYTE.0 | PIPE_READMODE_BYTE.0 | PIPE_WAIT.0 | PIPE_REJECT_REMOTE_CLIENTS.0);
    let wide_name = wide_null(name);
    let handle = unsafe {
        CreateNamedPipeW(PCWSTR(wide_name.as_ptr()), open_mode, pipe_mode, max_instances, buffer, buffer, 0, Some(&attrs))
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    if handle.is_invalid() {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle.0) })
}

/// Block until a client opens the pipe.
pub fn wait_for_client(pipe: &File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    let handle = windows::Win32::Foundation::HANDLE(pipe.as_raw_handle());
    match unsafe { ConnectNamedPipe(handle, None) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(()),
        Err(e) => Err(std::io::Error::other(format!("ConnectNamedPipe: {e}"))),
    }
}

/// Open an existing pipe as a client.
pub fn open_client(name: &str, dir: Direction) -> std::io::Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    match dir {
        // The server reads, so the client writes.
        Direction::Inbound => opts.write(true),
        Direction::Outbound => opts.read(true),
        Direction::Duplex => opts.read(true).write(true),
    };
    opts.open(name)
}

/// Create the control pipe's first instance. The service must not run without its kill switch, so
/// a failure here (the name already exists, or anything else) stops the run.
pub fn bind_control(name: &str, sddl: &str) -> std::io::Result<File> {
    create_server(name, sddl, Direction::Duplex, true, PIPE_UNLIMITED_INSTANCES)
}

/// How the control pipe answers one request line.
pub type ControlAnswer = Arc<dyn Fn(&str) -> Answer + Send + Sync>;
/// How it installs a staged package: given the client's pipe (to read as that client), the kind and
/// the folder; returns the answer line.
pub type ControlStage = Arc<dyn Fn(&File, StageKind, &str) -> String + Send + Sync>;

/// Runs `f` as the client of `pipe` (impersonated), then as this process again. Windows lets a pipe
/// server impersonate only after the client has written, which a request always has. If going back
/// fails the process ends: a SYSTEM thread must never carry on as someone else.
pub fn as_pipe_client<T>(pipe: &File, f: impl FnOnce() -> T) -> Result<T, String> {
    use std::os::windows::io::AsRawHandle;
    struct Revert;
    impl Drop for Revert {
        fn drop(&mut self) {
            if unsafe { windows::Win32::Security::RevertToSelf() }.is_err() {
                std::process::abort();
            }
        }
    }
    unsafe { windows::Win32::System::Pipes::ImpersonateNamedPipeClient(windows::Win32::Foundation::HANDLE(pipe.as_raw_handle())) }.map_err(|e| format!("impersonate: {e}"))?;
    let _revert = Revert;
    Ok(f())
}

/// Read one request: up to the first newline, the end of the client's writes, or
/// [`MAX_REQUEST_BYTES`], within `limit` in all. Never blocks in `ReadFile` on a silent client.
fn read_request(pipe: &mut File, limit: std::time::Duration) -> String {
    let until = std::time::Instant::now() + limit;
    let mut got = Vec::new();
    let mut buf = [0u8; 512];
    while got.len() < MAX_REQUEST_BYTES && !got.contains(&b'\n') {
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() || !wait_for_bytes(pipe, left) {
            break;
        }
        match pipe.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
        }
    }
    got.truncate(MAX_REQUEST_BYTES);
    String::from_utf8_lossy(&got).lines().next().unwrap_or("").to_string()
}

/// Serve the control pipe until the process ends: each connection sends one request line within
/// 2 seconds and gets one answer line. At most [`MAX_CONTROL_READERS`] connections are read at
/// once, each for at most 2 s, so idle connections cannot lock `off` out for long.
pub fn serve_control(first: File, name: &str, sddl: &str, signal: StopSignal, answer: ControlAnswer, stage: ControlStage, log: impl Fn(&str) + Send + Sync + 'static) {
    let log = Arc::new(log);
    let readers = Arc::new(AtomicUsize::new(0));
    let mut next = Some(first);
    loop {
        let pipe = match next.take() {
            Some(p) => p,
            None => match create_server(name, sddl, Direction::Duplex, false, PIPE_UNLIMITED_INSTANCES) {
                Ok(p) => p,
                Err(e) => {
                    log(&format!("control pipe: new instance failed ({e}); retrying"));
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    continue;
                }
            },
        };
        if wait_for_client(&pipe).is_err() {
            continue;
        }
        // The next instance exists before this client is answered, so a client asking again
        // right after its answer always finds one waiting.
        next = create_server(name, sddl, Direction::Duplex, false, PIPE_UNLIMITED_INSTANCES).ok();
        if readers.fetch_add(1, Ordering::SeqCst) >= MAX_CONTROL_READERS {
            readers.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let (signal, log, readers, answer, stage) = (signal.clone(), log.clone(), readers.clone(), answer.clone(), stage.clone());
        std::thread::spawn(move || {
            // The slot goes back however this thread ends, a panic included; leaked slots would
            // in time leave `off` unanswered.
            struct Slot(Arc<AtomicUsize>);
            impl Drop for Slot {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let _slot = Slot(readers);
            let mut pipe = pipe;
            let request = read_request(&mut pipe, std::time::Duration::from_secs(2));
            // No flush: the pipe's buffer takes the short answer at once, and a client that never
            // reads must not hold this reader (and with it a slot `off` needs) forever.
            match answer(&request) {
                Answer::Reply(text) => {
                    let _ = pipe.write_all(format!("{text}\n").as_bytes());
                }
                Answer::ReplyThenStop(text) => {
                    let _ = pipe.write_all(format!("{text}\n").as_bytes());
                    log("control pipe: off");
                    signal.request(StopReason::OffCommand);
                }
                Answer::Stage { kind, dir } => {
                    let text = stage(&pipe, kind, &dir);
                    let _ = pipe.write_all(format!("{text}\n").as_bytes());
                }
            }
        });
    }
}

/// How long a client waits for an answer in all: a service that accepts and never answers must not
/// hang `status` (and with it the installer's health check) or `off`.
pub const CONTROL_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Opens the client end, retrying for a moment while every instance is busy or between instances
/// (the service makes the next one right after a client connects).
fn open_control_client(name: &str, until: std::time::Instant) -> std::io::Result<File> {
    loop {
        match open_client(name, Direction::Duplex) {
            Ok(f) => return Ok(f),
            // 231 = ERROR_PIPE_BUSY, 2 = no instance at this moment.
            Err(e) if matches!(e.raw_os_error(), Some(231) | Some(2)) && std::time::Instant::now() + std::time::Duration::from_millis(50) < until => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Client side: send one request, return the answer line, within [`CONTROL_REQUEST_TIMEOUT`].
/// No answer (or an empty one) is an error. Used by `ppm-console-host.exe off` and `status`.
pub fn control_request(name: &str, request: &str) -> std::io::Result<String> {
    let until = std::time::Instant::now() + CONTROL_REQUEST_TIMEOUT;
    // An absent service answers "not found" for good; only retry briefly for that.
    let mut pipe = open_control_client(name, (std::time::Instant::now() + std::time::Duration::from_secs(1)).min(until))?;
    pipe.write_all(format!("{request}\n").as_bytes())?;
    let (tx, rx) = std::sync::mpsc::channel();
    // The read blocks in ReadFile; it runs on its own thread so the deadline holds. A thread left
    // waiting on a silent service ends with this short-lived process.
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        let result = loop {
            if out.contains(&b'\n') || out.len() >= 64 * 1024 {
                break Ok(out);
            }
            match pipe.read(&mut buf) {
                Ok(0) => break Ok(out),
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) if out.is_empty() => break Err(e),
                Err(_) => break Ok(out),
            }
        };
        let _ = tx.send(result);
    });
    let left = until.saturating_duration_since(std::time::Instant::now());
    let out = match rx.recv_timeout(left) {
        Ok(r) => r?,
        Err(_) => return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the service did not answer within 5 s")),
    };
    let text = String::from_utf8_lossy(&out).trim().to_string();
    if text.is_empty() {
        return Err(std::io::Error::other("the service closed the connection without answering"));
    }
    Ok(text)
}

/// Poll until the pipe has bytes to read, up to `limit`. Never blocks in `ReadFile`, so a client
/// that connects and stays silent costs at most `limit`.
fn wait_for_bytes(pipe: &File, limit: std::time::Duration) -> bool {
    use std::os::windows::io::AsRawHandle;
    let handle = windows::Win32::Foundation::HANDLE(pipe.as_raw_handle());
    let until = std::time::Instant::now() + limit;
    while std::time::Instant::now() < until {
        let mut available = 0u32;
        match unsafe { PeekNamedPipe(handle, None, 0, None, Some(&mut available), None) } {
            Ok(()) if available > 0 => return true,
            Ok(()) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(_) => return false,
        }
    }
    false
}

/// Client side of `off`, used by `ppm-console-host.exe off`.
pub fn send_off(name: &str) -> std::io::Result<()> {
    let reply = control_request(name, r#"{"cmd":"off"}"#)?;
    if reply.contains(r#""ok":true"#) {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("the service answered {reply}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn unique(name: &str) -> String {
        let mut nonce = [0u8; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        format!(r"\\.\pipe\ppm-console-host-test-{name}-{hex}")
    }

    /// Everyone may use the test pipes: the tests run as a normal user, not SYSTEM.
    const SDDL_TEST: &str = "D:P(A;;GA;;;WD)";

    fn no_stage() -> ControlStage {
        Arc::new(|_: &File, _: StageKind, _: &str| r#"{"ok":false,"error":"no staging in tests"}"#.to_string())
    }

    fn answers() -> ControlAnswer {
        Arc::new(|line: &str| {
            crate::control_api::answer(line, || crate::control_api::Facts {
                core_version: "9.9.9".into(),
                ui_version: None,
                real: true,
                expires_at_ms: None,
                run_ends_at_ms: None,
                direct_listening: false,
                direct_url: None,
                relay_enabled: true,
                relay_pipe: "relay".into(),
                session: None,
                locked_direct: false,
                locked_relay: false,
                tunnel: None,
                locked_tunnel: false,
                passkeys: [0, 0, 0],
            })
        })
    }

    #[test]
    fn a_service_that_never_answers_fails_the_request_within_the_deadline() {
        let name = unique("silent-server");
        let server = create_server(&name, SDDL_TEST, Direction::Duplex, true, 1).unwrap();
        let held = std::thread::spawn(move || {
            let _ = wait_for_client(&server);
            std::thread::sleep(Duration::from_secs(8));
            drop(server);
        });
        std::thread::sleep(Duration::from_millis(100));
        let started = std::time::Instant::now();
        let r = control_request(&name, r#"{"cmd":"status"}"#);
        assert_eq!(r.err().map(|e| e.kind()), Some(std::io::ErrorKind::TimedOut));
        assert!(started.elapsed() < CONTROL_REQUEST_TIMEOUT + Duration::from_secs(1));
        drop(held);
    }

    #[test]
    fn no_service_fails_fast() {
        let started = std::time::Instant::now();
        assert!(control_request(&unique("absent"), r#"{"cmd":"hello"}"#).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// A normal user can read an answer through the real DACL (the service, as SYSTEM, makes the
    /// further instances; a normal-user test server cannot, which is the point of that DACL).
    #[test]
    fn a_normal_user_reads_an_answer_through_the_control_dacl() {
        let name = unique("dacl-answer");
        let signal = StopSignal::new();
        let first = bind_control(&name, SDDL_CONTROL).unwrap();
        let (n, s) = (name.clone(), signal.clone());
        std::thread::spawn(move || serve_control(first, &n, SDDL_CONTROL, s, answers(), no_stage(), |_| {}));
        std::thread::sleep(Duration::from_millis(200));
        let hello = control_request(&name, r#"{"cmd":"hello"}"#).unwrap();
        assert!(hello.contains(r#""coreVersion":"9.9.9""#), "{hello}");
    }

    #[test]
    fn requests_in_a_row_are_answered_and_the_old_bare_off_still_works() {
        let name = unique("hello");
        let signal = StopSignal::new();
        let first = bind_control(&name, SDDL_TEST).unwrap();
        let (n, s) = (name.clone(), signal.clone());
        std::thread::spawn(move || serve_control(first, &n, SDDL_TEST, s, answers(), no_stage(), |_| {}));
        std::thread::sleep(Duration::from_millis(200));
        let hello = control_request(&name, r#"{"cmd":"hello"}"#).unwrap();
        assert!(hello.contains(r#""coreVersion":"9.9.9""#), "{hello}");
        let status = control_request(&name, r#"{"cmd":"status"}"#).unwrap();
        assert!(status.contains(r#""mode":"real""#), "{status}");
        let refused = control_request(&name, r#"{"cmd":"stage-core"}"#).unwrap();
        assert!(refused.contains(r#""ok":false"#), "{refused}");
        assert!(!signal.is_stopped());
        // A client that sends the old bare word, without a newline, and leaves.
        let mut old = open_client(&name, Direction::Inbound).unwrap();
        old.write_all(b"off").unwrap();
        drop(old);
        assert!(signal.wait(Duration::from_secs(3)));
    }

    #[test]
    fn off_on_the_control_pipe_stops_the_run_and_other_text_does_not() {
        let name = unique("control");
        let signal = StopSignal::new();
        let (n, s) = (name.clone(), signal.clone());
        let first = bind_control(&name, SDDL_TEST).unwrap();
        std::thread::spawn(move || serve_control(first, &n, SDDL_TEST, s, answers(), no_stage(), |_| {}));
        std::thread::sleep(Duration::from_millis(200));

        let mut junk = open_client(&name, Direction::Inbound).unwrap();
        junk.write_all(b"start").unwrap();
        drop(junk);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!signal.is_stopped());

        send_off(&name).unwrap();
        assert!(signal.wait(Duration::from_secs(3)));
        assert_eq!(signal.reason(), Some(StopReason::OffCommand));
    }

    #[test]
    fn silent_clients_cannot_lock_off_out() {
        let name = unique("silent");
        let signal = StopSignal::new();
        let first = bind_control(&name, SDDL_TEST).unwrap();
        let (n, s) = (name.clone(), signal.clone());
        std::thread::spawn(move || serve_control(first, &n, SDDL_TEST, s, answers(), no_stage(), |_| {}));
        std::thread::sleep(Duration::from_millis(200));
        // More idle connections than there are readers; none of them ever writes.
        let mut idle = Vec::new();
        for _ in 0..(MAX_CONTROL_READERS + 4) {
            if let Ok(c) = open_client(&name, Direction::Inbound) {
                idle.push(c);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Each silent reader gives up after 2 s; `off` must get through soon after.
        let started = std::time::Instant::now();
        while !signal.is_stopped() && started.elapsed() < Duration::from_secs(8) {
            let _ = send_off(&name);
            signal.wait(Duration::from_millis(300));
        }
        assert_eq!(signal.reason(), Some(StopReason::OffCommand));
        drop(idle);
    }

    /// The control pipe's real DACL, opened by this test's own (non-elevated) user, exactly as
    /// `send_off` opens it.
    #[test]
    fn a_normal_user_can_send_off_through_the_control_dacl() {
        let name = unique("dacl");
        let signal = StopSignal::new();
        let first = bind_control(&name, SDDL_CONTROL).unwrap();
        let (n, s) = (name.clone(), signal.clone());
        std::thread::spawn(move || serve_control(first, &n, SDDL_CONTROL, s, answers(), no_stage(), |_| {}));
        std::thread::sleep(Duration::from_millis(200));
        let sent = send_off(&name);
        assert!(sent.is_ok(), "send_off through the control DACL: {sent:?}");
        assert!(signal.wait(Duration::from_secs(3)));
    }

    fn is_elevated() -> bool {
        // Any admin-only path works as the probe: the PPM dir test below only means something for
        // a normal (non-elevated) user, which is how these tests are run.
        std::fs::read_dir(r"C:\Windows\System32\config\systemprofile").is_ok()
    }

    /// Under the control DACL a normal user can open the pipe but cannot add a server instance of
    /// either direction next to the live one, so they cannot answer `off` themselves.
    #[test]
    fn a_normal_user_cannot_add_an_instance_of_the_control_pipe() {
        if is_elevated() {
            return;
        }
        let name = unique("instance");
        let _live = bind_control(&name, SDDL_CONTROL).unwrap();
        assert!(open_client(&name, Direction::Inbound).is_ok(), "the client end opens");
        for dir in [Direction::Inbound, Direction::Outbound, Direction::Duplex] {
            let squat = create_server(&name, SDDL_CONTROL, dir, false, PIPE_UNLIMITED_INSTANCES);
            assert_eq!(squat.err().and_then(|e| e.raw_os_error()), Some(5), "a second instance must be refused");
        }
    }

    /// Generic write+read, the obvious "make it open" fix, would let a normal user add an inbound
    /// instance: the reason the control DACL lists exact rights.
    #[test]
    fn generic_read_write_would_let_a_user_add_an_instance() {
        if is_elevated() {
            return;
        }
        let name = unique("generic");
        let _live = create_server(&name, "D:P(A;;GWGR;;;AU)", Direction::Inbound, true, PIPE_UNLIMITED_INSTANCES).unwrap();
        assert!(create_server(&name, "D:P(A;;GWGR;;;AU)", Direction::Inbound, false, PIPE_UNLIMITED_INSTANCES).is_ok());
    }

    /// Only administrators may create a name under ProtectedPrefix\Administrators, so a normal user
    /// cannot take the control pipe's name before the service starts.
    #[test]
    fn a_normal_user_cannot_create_a_pipe_under_the_protected_prefix() {
        if is_elevated() {
            return;
        }
        let name = format!(r"\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-test-{}", unique("pp").rsplit('-').next().unwrap());
        let r = create_server(&name, SDDL_TEST, Direction::Inbound, true, 1);
        assert!(r.is_err(), "a normal user created {name}");
    }

    #[test]
    fn the_control_pipe_refuses_to_bind_when_the_name_is_taken() {
        let name = unique("taken");
        let _squatter = create_server(&name, SDDL_TEST, Direction::Inbound, true, PIPE_UNLIMITED_INSTANCES).unwrap();
        assert!(bind_control(&name, SDDL_TEST).is_err());
    }

    #[test]
    fn a_second_server_cannot_squat_a_first_instance_pipe() {
        let name = unique("squat");
        let _first = create_server(&name, SDDL_TEST, Direction::Inbound, true, 1).unwrap();
        assert!(create_server(&name, SDDL_TEST, Direction::Inbound, true, 1).is_err());
    }

    #[test]
    fn one_way_pipes_carry_bytes_both_ways() {
        let up = unique("up");
        let server = create_server(&up, SDDL_TEST, Direction::Inbound, true, 1).unwrap();
        let up2 = up.clone();
        let client = std::thread::spawn(move || {
            let mut c = open_client(&up2, Direction::Inbound).unwrap();
            c.write_all(b"frame").unwrap();
        });
        wait_for_client(&server).unwrap();
        let mut server = server;
        let mut got = [0u8; 5];
        server.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"frame");
        client.join().unwrap();
    }
}
