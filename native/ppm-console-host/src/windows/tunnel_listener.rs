//! The tunnel door's listener (security design D19.3): plain HTTP on `127.0.0.1:8445`, the one
//! deliberate exception to "never listen on loopback", locked to the tunnel service's own process.
//!
//! Each connection, before a byte of it is read:
//! - the four parts of the connection are found `ESTABLISHED` in the TCP table, which names the
//!   process at the other end (not found: refused);
//! - that process's token must carry `NT SERVICE\PPMConsoleHostTunnel` enabled, **and** its image
//!   must be the pinned `cloudflared.exe` in the program folder. Never checked by account: many
//!   services run as LocalService.
//! Then `Host` must be the door's hostname, the visitor's address (`CF-Connecting-IP`, believable
//! only because of the check above) must be within its limits, and a WebSocket's `Origin` must be
//! `https://<hostname>`. The door listens only while an administrator has set it up.

use super::hub::Hub;
use super::log;
use super::tunnel_files::TunnelFiles;
use super::ws_link::WsLink;
use crate::expiry::unix_now_ms;
use crate::gatekeeper::Gatekeeper;
use crate::handshake::Path;
use crate::http;
use crate::lifecycle::StopSignal;
use crate::session_loop;
use crate::tunnel_config::{service_sid, TunnelSettings, DOOR_ADDR, TUNNEL_SERVICE_NAME};
use crate::tunnel_door::{client_ip, door_csp, host_matches, with_door_name, IpLimiter, DOOR_HEADERS};
use crate::ui_package::UiSlot;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TokenGroups, TOKEN_GROUPS, TOKEN_QUERY};
use windows::Win32::System::Threading::{OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

/// Connections handled at once on this door.
const MAX_CONNECTIONS: usize = 8;
/// How often the door looks whether it has been set up or removed.
const RECHECK: Duration = Duration::from_secs(2);

#[link(name = "iphlpapi")]
#[allow(non_snake_case)]
extern "system" {
    fn GetExtendedTcpTable(table: *mut u8, size: *mut u32, order: i32, af: u32, class: i32, reserved: u32) -> u32;
}

const AF_INET: u32 = 2;
const TCP_TABLE_OWNER_PID_CONNECTIONS: i32 = 4;
const MIB_TCP_STATE_ESTAB: u32 = 5;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
/// The group is enabled in the token (`SE_GROUP_ENABLED`).
const SE_GROUP_ENABLED: u32 = 0x4;

/// One row of the IPv4 TCP table: addresses as stored (network order), ports in the low 16 bits
/// in network order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TcpRow {
    pub state: u32,
    pub local: SocketAddrV4,
    pub remote: SocketAddrV4,
    pub pid: u32,
}

fn addr(ip: u32, port: u32) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::from(u32::from_be(ip)), u16::from_be(port as u16))
}

/// Decodes a `MIB_TCPTABLE_OWNER_PID`: a row count, then rows of six `u32`.
pub fn parse_table(buf: &[u8]) -> Vec<TcpRow> {
    let word = |i: usize| buf.get(i * 4..i * 4 + 4).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
    let n = word(0).unwrap_or(0) as usize;
    (0..n)
        .filter_map(|r| {
            let base = 1 + r * 6;
            Some(TcpRow { state: word(base)?, local: addr(word(base + 1)?, word(base + 2)?), remote: addr(word(base + 3)?, word(base + 4)?), pid: word(base + 5)? })
        })
        .collect()
}

/// The process at the other end of the connection `ours` (our address) ← `peer`: the row whose own
/// end is the peer and whose far end is us, established.
pub fn owner_of_peer(rows: &[TcpRow], ours: SocketAddrV4, peer: SocketAddrV4) -> Option<u32> {
    rows.iter().find(|r| r.state == MIB_TCP_STATE_ESTAB && r.local == peer && r.remote == ours).map(|r| r.pid)
}

fn tcp_table() -> Result<Vec<TcpRow>, String> {
    let mut size = 0u32;
    let mut buf: Vec<u8> = Vec::new();
    for _ in 0..4 {
        let r = unsafe { GetExtendedTcpTable(if buf.is_empty() { std::ptr::null_mut() } else { buf.as_mut_ptr() }, &mut size, 0, AF_INET, TCP_TABLE_OWNER_PID_CONNECTIONS, 0) };
        match r {
            0 if !buf.is_empty() => return Ok(parse_table(&buf[..size as usize])),
            0 | ERROR_INSUFFICIENT_BUFFER => buf = vec![0u8; size as usize + 4096],
            e => return Err(format!("GetExtendedTcpTable: error {e}")),
        }
    }
    Err("GetExtendedTcpTable: the table kept growing".into())
}

/// The process `pid` runs the pinned `cloudflared.exe` and carries the tunnel service's SID.
fn is_tunnel_service(pid: u32, cloudflared: &FsPath) -> Result<(), String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(|e| format!("opening process {pid}: {e}"))?;
        let mut name = vec![0u16; 1024];
        let mut len = name.len() as u32;
        let image = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut len).map(|_| String::from_utf16_lossy(&name[..len as usize]));
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(process);
        let image = image.map_err(|e| format!("image of process {pid}: {e}"))?;
        if !image.eq_ignore_ascii_case(&cloudflared.to_string_lossy()) {
            return Err(format!("process {pid} is {image}, not the pinned cloudflared"));
        }
        opened.map_err(|e| format!("token of process {pid}: {e}"))?;
        let has = token_has_enabled_sid(token, &service_sid(TUNNEL_SERVICE_NAME));
        let _ = CloseHandle(token);
        if has? { Ok(()) } else { Err(format!("process {pid} does not run as the tunnel service")) }
    }
}

unsafe fn token_has_enabled_sid(token: HANDLE, wanted: &str) -> Result<bool, String> {
    let mut len = 0u32;
    let _ = GetTokenInformation(token, TokenGroups, None, 0, &mut len);
    if len == 0 {
        return Err("token groups: no size".into());
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    GetTokenInformation(token, TokenGroups, Some(buf.as_mut_ptr().cast()), len, &mut len).map_err(|e| format!("token groups: {e}"))?;
    let groups = &*(buf.as_ptr() as *const TOKEN_GROUPS);
    let entries = std::slice::from_raw_parts(groups.Groups.as_ptr(), groups.GroupCount as usize);
    for g in entries {
        if g.Attributes & SE_GROUP_ENABLED == 0 {
            continue;
        }
        let mut text = PWSTR::null();
        if ConvertSidToStringSidW(g.Sid, &mut text).is_ok() {
            let s = text.to_string().unwrap_or_default();
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
            if s.eq_ignore_ascii_case(wanted) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The peer of `stream` is the tunnel service's cloudflared, or why not.
fn check_peer(stream: &TcpStream, cloudflared: &FsPath) -> Result<(), String> {
    let (SocketAddr::V4(ours), SocketAddr::V4(peer)) = (stream.local_addr().map_err(|e| e.to_string())?, stream.peer_addr().map_err(|e| e.to_string())?) else {
        return Err("not IPv4".into());
    };
    if !peer.ip().is_loopback() {
        return Err(format!("{peer} is not this machine"));
    }
    let pid = owner_of_peer(&tcp_table()?, ours, peer).ok_or_else(|| format!("{peer} is not in the TCP table"))?;
    is_tunnel_service(pid, cloudflared)
}

pub struct TunnelDoorConfig {
    pub files: Arc<TunnelFiles>,
    /// `<program folder>\cloudflared\cloudflared.exe`, the only image let in.
    pub cloudflared: PathBuf,
    pub gate: Arc<Gatekeeper>,
    pub ui: UiSlot,
}

/// Runs until the service stops: listens while the door is set up, stops listening once removed.
pub fn serve(cfg: TunnelDoorConfig, hub: Hub, signal: StopSignal) {
    let limiter = Arc::new(Mutex::new(IpLimiter::default()));
    let active = Arc::new(AtomicUsize::new(0));
    let mut listener: Option<TcpListener> = None;
    let mut next_check = std::time::Instant::now();
    while !signal.is_stopped() {
        if std::time::Instant::now() >= next_check {
            next_check = std::time::Instant::now() + RECHECK;
            let set_up = matches!(cfg.files.load(), Ok(Some(_)));
            match (set_up, listener.is_some()) {
                (true, false) => match TcpListener::bind(DOOR_ADDR).and_then(|l| l.set_nonblocking(true).map(|_| l)) {
                    Ok(l) => {
                        log::line(&format!("tunnel door listening on {DOOR_ADDR}"));
                        listener = Some(l);
                    }
                    Err(e) => log::throttled(&format!("tunnel door: cannot listen on {DOOR_ADDR}: {e}")),
                },
                (false, true) => {
                    listener = None;
                    log::line("tunnel door closed");
                }
                _ => {}
            }
        }
        let Some(l) = &listener else {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        };
        match l.accept() {
            Ok((stream, peer)) => {
                if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    active.fetch_sub(1, Ordering::SeqCst);
                    log::throttled(&format!("tunnel door: refused {peer}: too many connections"));
                    continue;
                }
                let (files, cloudflared, gate, ui, hub, signal, limiter, active) =
                    (cfg.files.clone(), cfg.cloudflared.clone(), cfg.gate.clone(), cfg.ui.clone(), hub.clone(), signal.clone(), limiter.clone(), active.clone());
                std::thread::spawn(move || {
                    handle(stream, &files, &cloudflared, &gate, &ui, hub, &signal, &limiter);
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                log::throttled(&format!("tunnel door accept: {e}"));
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

/// Gives the address its open-connection slot back however the connection ends.
struct OpenSlot<'a>(&'a Mutex<IpLimiter>, std::net::IpAddr);
impl Drop for OpenSlot<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).close(self.1);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle(mut stream: TcpStream, files: &TunnelFiles, cloudflared: &FsPath, gate: &Arc<Gatekeeper>, ui: &UiSlot, hub: Hub, signal: &StopSignal, limiter: &Mutex<IpLimiter>) {
    let _ = stream.set_nonblocking(false);
    if let Err(why) = check_peer(&stream, cloudflared) {
        log::throttled(&format!("tunnel door: refused a connection: {why}"));
        return;
    }
    let Ok(Some(settings)) = files.load() else { return };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let head = match http::read_head(&mut stream) {
        Ok(h) => h,
        Err(_) => return,
    };
    let csp = door_csp(&settings.ppm_origins);
    let mut reply = |status: &str, ctype: &str, body: &[u8]| {
        let _ = stream.write_all(&http::response_with_csp(status, ctype, body, &csp, DOOR_HEADERS));
        let _ = stream.flush();
    };
    // Host before anything else: a second hostname aimed at this tunnel gets nothing.
    if !host_matches(&head, &settings.hostname) {
        return reply("404 Not Found", "text/plain", b"not found");
    }
    let Some(ip) = client_ip(&head) else { return reply("400 Bad Request", "text/plain", b"no client address") };
    let admitted = {
        let mut l = limiter.lock().unwrap_or_else(|e| e.into_inner());
        l.allow(ip, unix_now_ms()) && l.open(ip)
    };
    if !admitted {
        log::throttled(&format!("tunnel door: {ip} is over its limit"));
        return reply("429 Too Many Requests", "text/plain", b"slow down");
    }
    let _open = OpenSlot(limiter, ip);
    route(head, stream, &settings, ip, gate, ui, hub, signal, limiter, &csp);
}

#[allow(clippy::too_many_arguments)]
fn route(head: http::RequestHead, mut stream: TcpStream, settings: &TunnelSettings, ip: std::net::IpAddr, gate: &Arc<Gatekeeper>, ui: &UiSlot, hub: Hub, signal: &StopSignal, limiter: &Mutex<IpLimiter>, csp: &str) {
    let reply = |s: &mut TcpStream, status: &str, ctype: &str, body: &[u8]| {
        let _ = s.write_all(&http::response_with_csp(status, ctype, body, csp, DOOR_HEADERS));
        let _ = s.flush();
    };
    match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/ws") if head.is_websocket_upgrade() => {
            if !http::origin_allowed(&head, &settings.origin()) {
                log::line(&format!("tunnel door: {ip}: WebSocket refused, wrong Origin"));
                return reply(&mut stream, "403 Forbidden", "text/plain", b"origin");
            }
            let key = head.header("sec-websocket-key").unwrap_or("").to_string();
            let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
            if stream.write_all(&http::switching_protocols(&accept)).and_then(|_| stream.flush()).is_err() {
                return;
            }
            log::line(&format!("viewer connected through the tunnel door from {ip}"));
            let mut link = WsLink::new(stream);
            let clock = unix_now_ms;
            let log_line = |l: &str| log::line(l);
            match gate.admit(&mut link, Path::Tunnel, None, &clock, &log_line) {
                Some(grant) => {
                    limiter.lock().unwrap_or_else(|e| e.into_inner()).succeeded(ip);
                    let stopping = || signal.is_stopped();
                    let reason = session_loop::run(&mut link, grant, gate, &hub, &clock, &stopping, &log_line);
                    log::line(&format!("viewer from {ip} (tunnel door) left: {reason:?}"));
                }
                None => limiter.lock().unwrap_or_else(|e| e.into_inner()).failed(ip, unix_now_ms()),
            }
            link.close();
        }
        ("GET", path) => {
            let package = ui.read().unwrap_or_else(|e| e.into_inner()).clone();
            match package.as_deref().and_then(|u| u.file_for(path)) {
                // The page learns its door from the service, never from its own address.
                Some((body, ctype)) if ctype.starts_with("text/html") => reply(&mut stream, "200 OK", ctype, &with_door_name(body, "tunnel")),
                Some((body, ctype)) => reply(&mut stream, "200 OK", ctype, body),
                None => reply(&mut stream, "404 Not Found", "text/plain", b"not found"),
            }
        }
        _ => reply(&mut stream, "404 Not Found", "text/plain", b"not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(state: u32, local: (u32, u16), remote: (u32, u16), pid: u32) -> [u32; 6] {
        [state, local.0.to_be(), (local.1.to_be()) as u32, remote.0.to_be(), (remote.1.to_be()) as u32, pid]
    }

    #[test]
    fn the_peer_is_found_by_all_four_parts_of_an_established_connection() {
        let lo = u32::from(Ipv4Addr::LOCALHOST);
        let rows = [row(5, (lo, 50123), (lo, 8445), 4242), row(2, (lo, 50124), (lo, 8445), 666), row(5, (lo, 8445), (lo, 50123), 1)];
        let mut buf = (rows.len() as u32).to_ne_bytes().to_vec();
        for r in rows {
            for w in r {
                buf.extend_from_slice(&w.to_ne_bytes());
            }
        }
        let table = parse_table(&buf);
        assert_eq!(table.len(), 3);
        let ours = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8445);
        assert_eq!(owner_of_peer(&table, ours, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 50123)), Some(4242), "the client end, not our own row");
        assert_eq!(owner_of_peer(&table, ours, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 50124)), None, "not established");
        assert_eq!(owner_of_peer(&table, ours, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 50999)), None, "not there");
    }

    /// The real table on this machine: a loopback connection made here is found, owned by this test.
    #[test]
    fn this_process_owns_its_own_loopback_connection() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (server, _) = l.accept().unwrap();
        let (SocketAddr::V4(ours), SocketAddr::V4(peer)) = (server.local_addr().unwrap(), server.peer_addr().unwrap()) else { panic!() };
        assert_eq!(owner_of_peer(&tcp_table().unwrap(), ours, peer), Some(std::process::id()));
        // And this process is not the tunnel service.
        let exe = std::env::current_exe().unwrap();
        assert!(is_tunnel_service(std::process::id(), &exe).unwrap_err().contains("tunnel service"));
        assert!(is_tunnel_service(std::process::id(), FsPath::new(r"C:\nowhere\cloudflared.exe")).unwrap_err().contains("not the pinned"));
        drop(client);
    }
}
