//! Transport for tailscaled's LocalAPI on Windows: HTTP over the named pipe tailscaled serves to
//! administrators and SYSTEM. Only GET requests are ever sent.

use crate::tailscale_api::{self, SelfInfo, WhoIs};
use std::io::{Read, Write};
use std::net::SocketAddr;

const LOCALAPI_PIPE: &str = r"\\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled";
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// A LocalAPI call that does not answer within 5 seconds is given up on (the thread doing the
/// read is left to finish on its own; the connection cap in `net.rs` bounds how many can wait).
fn get(path_and_query: &str) -> Result<Vec<u8>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let path = path_and_query.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(get_blocking(&path));
    });
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .unwrap_or_else(|_| Err(format!("LocalAPI {path_and_query}: no answer within 5 s")))
}

fn get_blocking(path_and_query: &str) -> Result<Vec<u8>, String> {
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(LOCALAPI_PIPE)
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
    tailscale_api::split_cert_pair(&get(&format!("/localapi/v0/cert/{domain}?type=pair"))?)
}
