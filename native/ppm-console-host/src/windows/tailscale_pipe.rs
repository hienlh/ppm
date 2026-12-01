//! Transport for tailscaled's LocalAPI on Windows: HTTP over the named pipe tailscaled serves to
//! administrators and SYSTEM. Only GET requests are ever sent.

use crate::tailscale_api::{self, SelfInfo, WhoIs};
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::os::windows::fs::OpenOptionsExt;

const LOCALAPI_PIPE: &str = r"\\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled";
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// `SECURITY_IDENTIFICATION` (SecurityIdentification << 16). Rust adds `SECURITY_SQOS_PRESENT`.
const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

/// How to open tailscaled's pipe: read/write, with an explicit security quality of service at
/// Identification level, exactly like Tailscale's own client (`winio.DialPipeAccessImpLevel(...,
/// PipeImpLevelIdentification)` in `safesocket/pipe_windows.go`).
///
/// tailscaled reads the caller's token as soon as it accepts the connection, before it has read
/// any request bytes (`ConnContext` in `ipn/ipnserver/server.go`). Opened without an explicit
/// quality of service, as `OpenOptions` does by default, the pipe carries the caller's security
/// context with each message instead, so at accept time there is nothing to impersonate yet and
/// tailscaled answers 401 "Unable to impersonate using a named pipe until data has been read from
/// that pipe". Identification also means tailscaled may look at who we are but never act as us.
pub(crate) fn localapi_open_options() -> std::fs::OpenOptions {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION);
    opts
}

/// A LocalAPI call that does not answer within 5 seconds is given up on (the thread doing the
/// read is left to finish on its own; the connection cap in `net.rs` bounds how many can wait).
fn get(path_and_query: &str) -> Result<Vec<u8>, String> {
    get_within(path_and_query, 5)
}

fn get_within(path_and_query: &str, secs: u64) -> Result<Vec<u8>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let path = path_and_query.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(get_blocking(&path));
    });
    rx.recv_timeout(std::time::Duration::from_secs(secs))
        .unwrap_or_else(|_| Err(format!("LocalAPI {path_and_query}: no answer within {secs} s")))
}

/// Windows' ERROR_PIPE_BUSY: every instance of the pipe is connected to some other client.
const ERROR_PIPE_BUSY: i32 = 231;
/// tailscaled serves a few instances of its pipe, and opening it while all of them are taken by
/// other LocalAPI clients fails at once with ERROR_PIPE_BUSY. A viewer connecting in that moment was
/// refused and had to reconnect (seen several times on HIEN-PC, 2–5 s lost each time), so the open
/// is tried again this many times, this far apart, before giving up.
const PIPE_BUSY_RETRIES: u32 = 3;
const PIPE_BUSY_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

/// Calls `open` until it succeeds, fails with anything but ERROR_PIPE_BUSY, or has been retried
/// `retries` times `delay` apart.
fn open_retrying_busy<T>(mut open: impl FnMut() -> std::io::Result<T>, retries: u32, delay: std::time::Duration) -> std::io::Result<T> {
    let mut left = retries;
    loop {
        match open() {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && left > 0 => {
                left -= 1;
                std::thread::sleep(delay);
            }
            other => return other,
        }
    }
}

fn get_blocking(path_and_query: &str) -> Result<Vec<u8>, String> {
    let mut pipe = open_retrying_busy(|| localapi_open_options().open(LOCALAPI_PIPE), PIPE_BUSY_RETRIES, PIPE_BUSY_DELAY)
        .map_err(|e| format!("open tailscaled LocalAPI: {e}"))?;
    pipe.write_all(tailscale_api::request(path_and_query).as_bytes()).map_err(|e| format!("LocalAPI write: {e}"))?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > MAX_RESPONSE_BYTES {
                    return Err("LocalAPI response too large".into());
                }
            }
            // tailscaled closes its end after an HTTP/1.0 response: that is the end of the body.
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => break,
            Err(e) if e.raw_os_error() == Some(109) => break,
            Err(e) => return Err(format!("LocalAPI read: {e}")),
        }
    }
    let (code, body) = tailscale_api::parse_response(&raw)?;
    if code != 200 {
        let text = String::from_utf8_lossy(&body);
        return Err(format!("LocalAPI {path_and_query} answered {code}: {}", text.chars().take(200).collect::<String>()));
    }
    Ok(body)
}

pub fn status() -> Result<SelfInfo, String> {
    tailscale_api::parse_status(&get("/localapi/v0/status?peers=false")?)
}

pub fn whois(peer: SocketAddr) -> Result<WhoIs, String> {
    tailscale_api::parse_whois(&get(&format!("/localapi/v0/whois?addr={peer}"))?)
}

/// Certificate chain and key for `domain`, as tailscaled holds them (it fetches or renews them
/// itself when HTTPS certificates are on for the tailnet).
pub fn cert_pair(domain: &str) -> Result<(String, String), String> {
    let ok = !domain.is_empty() && domain.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    if !ok {
        return Err(format!("refusing an odd certificate domain: {domain}"));
    }
    // The first certificate for a name is ordered from Let's Encrypt by tailscaled while we wait,
    // which can take a minute; later calls answer from its cache at once.
    tailscale_api::split_cert_pair(&get_within(&format!("/localapi/v0/cert/{domain}?type=pair"), 90)?)
}

#[cfg(test)]
mod tests {
    //! Reproduces the 401 seen on HIEN-PC on 29/11 without tailscaled: a pipe server that, like
    //! tailscaled, impersonates its client right after the connection and before reading anything.
    use super::localapi_open_options;
    use crate::windows::pipes::{create_server, wait_for_client, Direction};
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::RevertToSelf;
    use windows::Win32::System::Pipes::ImpersonateNamedPipeClient;

    const ERROR_CANNOT_IMPERSONATE: i32 = 1368;

    fn impersonate_before_reading(open: impl FnOnce(&str) -> std::fs::File + Send + 'static) -> Result<(), i32> {
        let mut nonce = [0u8; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let name = format!(r"\\.\pipe\ppm-console-host-test-imp-{}", nonce.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let server = create_server(&name, "D:P(A;;GA;;;WD)", Direction::Inbound, true, 1).unwrap();
        let n = name.clone();
        let client = std::thread::spawn(move || {
            let mut c = open(&n);
            use std::io::Write;
            std::thread::sleep(std::time::Duration::from_millis(300));
            let _ = c.write_all(b"GET / HTTP/1.0\r\n\r\n");
            c
        });
        wait_for_client(&server).unwrap();
        let result = unsafe { ImpersonateNamedPipeClient(HANDLE(server.as_raw_handle())) };
        let outcome = match result {
            Ok(()) => {
                unsafe { RevertToSelf().unwrap() };
                Ok(())
            }
            Err(e) => Err(e.code().0 & 0xFFFF),
        };
        drop(client.join());
        outcome
    }

    #[test]
    fn default_open_options_cannot_be_impersonated_at_accept_time() {
        let outcome = impersonate_before_reading(|name| std::fs::OpenOptions::new().write(true).open(name).unwrap());
        assert_eq!(outcome, Err(ERROR_CANNOT_IMPERSONATE));
    }

    #[test]
    fn the_localapi_options_can_be_identified_at_accept_time() {
        let outcome = impersonate_before_reading(|name| localapi_open_options().read(false).open(name).unwrap());
        assert_eq!(outcome, Ok(()));
    }

    fn busy() -> std::io::Error {
        std::io::Error::from_raw_os_error(super::ERROR_PIPE_BUSY)
    }

    #[test]
    fn a_busy_pipe_is_tried_three_more_times_then_given_up() {
        let mut calls = 0;
        let started = std::time::Instant::now();
        let r: std::io::Result<()> = super::open_retrying_busy(
            || {
                calls += 1;
                Err(busy())
            },
            3,
            std::time::Duration::from_millis(100),
        );
        assert_eq!(r.unwrap_err().raw_os_error(), Some(super::ERROR_PIPE_BUSY));
        assert_eq!(calls, 4, "the first try and three retries");
        assert!(started.elapsed() >= std::time::Duration::from_millis(300));
    }

    #[test]
    fn other_errors_are_not_retried_and_success_stops_the_retries() {
        let mut calls = 0;
        let r: std::io::Result<()> = super::open_retrying_busy(
            || {
                calls += 1;
                Err(std::io::Error::from_raw_os_error(2))
            },
            3,
            std::time::Duration::from_millis(100),
        );
        assert_eq!(r.unwrap_err().raw_os_error(), Some(2));
        assert_eq!(calls, 1, "a missing pipe is not waited for here");

        let mut calls = 0;
        let r = super::open_retrying_busy(
            || {
                calls += 1;
                if calls < 3 { Err(busy()) } else { Ok(calls) }
            },
            3,
            std::time::Duration::from_millis(1),
        );
        assert_eq!(r.unwrap(), 3);
    }

    /// A real pipe whose only instance is taken answers ERROR_PIPE_BUSY; once the server offers a
    /// second instance 150 ms later, the retried open gets it instead of refusing the caller.
    #[test]
    fn a_pipe_freed_within_the_retries_is_opened() {
        let mut nonce = [0u8; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let name = format!(r"\\.\pipe\ppm-console-host-test-busy-{}", nonce.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let first = create_server(&name, "D:P(A;;GA;;;WD)", Direction::Inbound, true, 2).unwrap();
        let _taken = localapi_open_options().read(false).open(&name).unwrap();
        let direct = localapi_open_options().read(false).open(&name);
        assert_eq!(direct.unwrap_err().raw_os_error(), Some(super::ERROR_PIPE_BUSY), "every instance is taken");

        let n = name.clone();
        let offer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let second = create_server(&n, "D:P(A;;GA;;;WD)", Direction::Inbound, false, 2).unwrap();
            wait_for_client(&second).unwrap();
            second
        });
        let opened = super::open_retrying_busy(|| localapi_open_options().read(false).open(&name), super::PIPE_BUSY_RETRIES, super::PIPE_BUSY_DELAY);
        assert!(opened.is_ok(), "{:?}", opened.err());
        drop(offer.join().unwrap());
        drop(first);
    }
}
