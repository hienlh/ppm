//! The network side: HTTPS on the machine's Tailscale address only, port 8444, with tailscaled's
//! certificate for its MagicDNS name. Each connection is checked twice before TLS: by address
//! (no loopback, no LAN, not this machine) and by `whois` (the owner's own account, another
//! untagged device). Then the `/ws` upgrade, which carries the sealed protocol, and nothing else
//! yet: the viewer pages are a separate, signed package served here once installed.

use super::hub::Hub;
use super::log;
use super::tailscale_pipe;
use super::ws_link::WsLink;
use crate::expiry::unix_now_ms;
use crate::gatekeeper::Gatekeeper;
use crate::handshake::Path;
use crate::http::{self, RequestHead};
use crate::ui_package::UiSlot;
use crate::session_loop;
use crate::lifecycle::{StopReason, StopSignal};
use crate::peer::{precheck, verdict, PeerVerdict};
use crate::tailscale_api::SelfInfo;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Connections handled at once; more are closed straight away (before any `whois` or TLS).
const MAX_CONNECTIONS: usize = 8;

/// Waiting for Tailscale: the wait doubles from the given minimum up to a minute, an authorisation
/// refusal (401/403) waits the full minute at once, and a line identical to the previous one is
/// counted instead of written again.
#[derive(Default)]
struct RetryBackoff {
    last_wait: u64,
    last_line: String,
    repeats: u32,
}

impl RetryBackoff {
    fn failed(&mut self, line: &str, minimum: u64) -> u64 {
        if line == self.last_line {
            self.repeats += 1;
        } else {
            self.flush();
            log::line(line);
            self.last_line = line.to_string();
        }
        let refused = line.contains("answered 401") || line.contains("answered 403");
        self.last_wait = if refused { 60 } else { (self.last_wait * 2).clamp(minimum, 60) };
        self.last_wait
    }

    fn succeeded(&mut self) {
        self.flush();
        self.last_wait = 0;
    }

    fn flush(&mut self) {
        if self.repeats > 0 {
            log::line(&format!("(the line above repeated {} more times)", self.repeats));
            self.repeats = 0;
        }
    }
}

/// Frees a connection slot however the thread holding it ends.
struct Slot<'a>(&'a dyn Fn());
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        (self.0)();
    }
}

pub struct NetConfig {
    pub port: u16,
    pub gate: Arc<Gatekeeper>,
    /// The viewer page (None inside = no page, WebSocket only); stage-ui can swap it.
    pub ui: UiSlot,
}

fn tls_config(me: &SelfInfo) -> Result<Arc<ServerConfig>, String> {
    let (certs_pem, key_pem) = tailscale_pipe::cert_pair(&me.dns_name)?;
    let certs = CertificateDer::pem_slice_iter(certs_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("certificate PEM: {e:?}"))?;
    let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).map_err(|e| format!("key PEM: {e:?}"))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("TLS certificate: {e}"))?;
    Ok(Arc::new(config))
}

/// Wait for Tailscale (it may start after us at boot), then serve until stopped.
pub fn serve(cfg: NetConfig, hub: Hub, signal: StopSignal) {
    let mut backoff = RetryBackoff::default();
    let (me, tls) = loop {
        if signal.is_stopped() {
            return;
        }
        // Tailscale may still be starting (5 s between looks). A certificate is only asked for when
        // the tailnet allows one for this name, and at most once a minute: each request can make
        // tailscaled order a certificate.
        let wait = match tailscale_pipe::status() {
            Ok(me) if me.running && me.ipv4().is_some() && me.cert_domains.contains(&me.dns_name) => match tls_config(&me) {
                Ok(tls) => break (me, tls),
                Err(e) => backoff.failed(&format!("no HTTPS certificate yet: {e}"), 60),
            },
            Ok(me) if me.running && !me.cert_domains.contains(&me.dns_name) => {
                backoff.failed("HTTPS certificates are not enabled for this machine's name in the tailnet", 60)
            }
            Ok(_) => backoff.failed("Tailscale is not running yet", 5),
            Err(e) => backoff.failed(&format!("Tailscale LocalAPI: {e}"), 5),
        };
        signal.wait(Duration::from_secs(wait));
    };
    backoff.succeeded();
    let addr = SocketAddr::new(me.ipv4().expect("checked above"), cfg.port);
    let listener = match TcpListener::bind(addr) {
        Ok(l) => l,
        Err(e) => {
            signal.request(StopReason::Fatal(format!("bind {addr}: {e}")));
            return;
        }
    };
    let _ = listener.set_nonblocking(true);
    let origin = format!("https://{}:{}", me.dns_name, cfg.port);
    log::line(&format!("listening on {addr} as {origin} for {}'s devices", me.owner_login));
    cfg.gate.set_direct_name(&me.dns_name, &origin);
    let me = Arc::new(me);
    let active = Arc::new(AtomicUsize::new(0));
    while !signal.is_stopped() {
        match listener.accept() {
            Ok((stream, peer)) => {
                if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    active.fetch_sub(1, Ordering::SeqCst);
                    log::throttled(&format!("refused {peer}: too many connections"));
                    continue;
                }
                let (me, tls, hub, signal, gate, origin, active, ui) =
                    (me.clone(), tls.clone(), hub.clone(), signal.clone(), cfg.gate.clone(), origin.clone(), active.clone(), cfg.ui.clone());
                std::thread::spawn(move || {
                    let release = || {
                        active.fetch_sub(1, Ordering::SeqCst);
                    };
                    let _slot = Slot(&release);
                    handle(stream, peer, &me, tls, hub, signal, gate, &origin, &ui);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                log::line(&format!("accept: {e}"));
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    log::line("listener closed");
}

#[allow(clippy::too_many_arguments)]
fn handle(stream: TcpStream, peer: SocketAddr, me: &SelfInfo, tls: Arc<ServerConfig>, hub: Hub, signal: StopSignal, gate: Arc<Gatekeeper>, origin: &str, ui: &UiSlot) {
    if let PeerVerdict::Refuse(why) = precheck(&peer.ip(), me) {
        log::throttled(&format!("refused {peer}: {why}"));
        return;
    }
    let who = match tailscale_pipe::whois(peer) {
        Ok(w) => w,
        Err(e) => {
            log::throttled(&format!("refused {peer}: whois failed: {e}"));
            return;
        }
    };
    if let PeerVerdict::Refuse(why) = verdict(&who, me) {
        log::throttled(&format!("refused {peer} ({}): {why}", who.node_name));
        return;
    }
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let Ok(conn) = ServerConnection::new(tls) else { return };
    let mut tls_stream = StreamOwned::new(conn, stream);
    let head = match http::read_head(&mut tls_stream) {
        Ok(h) => h,
        Err(e) => {
            log::line(&format!("{peer}: {e}"));
            return;
        }
    };
    route(head, tls_stream, peer, &who.node_name, &who.node_id, hub, signal, gate, origin, ui);
}

#[allow(clippy::too_many_arguments)]
fn route(head: RequestHead, mut s: StreamOwned<ServerConnection, TcpStream>, peer: SocketAddr, device: &str, node_id: &str, hub: Hub, signal: StopSignal, gate: Arc<Gatekeeper>, origin: &str, ui: &UiSlot) {
    let reply = |s: &mut StreamOwned<ServerConnection, TcpStream>, body: Vec<u8>| {
        let _ = s.write_all(&body);
        let _ = s.flush();
        s.conn.send_close_notify();
        let _ = s.flush();
    };
    match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/ws") if head.is_websocket_upgrade() => {
            if !http::origin_allowed(&head, origin) {
                log::line(&format!("{peer}: WebSocket refused, wrong Origin"));
                return reply(&mut s, http::response("403 Forbidden", "text/plain", b"origin"));
            }
            let key = head.header("sec-websocket-key").unwrap_or("").to_string();
            let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
            if s.write_all(&http::switching_protocols(&accept)).and_then(|_| s.flush()).is_ok() {
                log::line(&format!("viewer connected from {device} ({peer})"));
                let _ = s.sock.set_write_timeout(Some(Duration::from_secs(10)));
                let mut link = WsLink::new(s);
                let clock = unix_now_ms;
                let log_line = |l: &str| log::line(l);
                if let Some(grant) = gate.admit(&mut link, Path::Direct, Some(node_id), &clock, &log_line) {
                    let stopping = || signal.is_stopped();
                    let reason = session_loop::run(&mut link, grant, &gate, &hub, &clock, &stopping, &log_line);
                    log::line(&format!("viewer from {device} left: {reason:?}"));
                }
                link.close();
            }
        }
        ("GET", path) => {
            let package = ui.read().unwrap_or_else(|e| e.into_inner()).clone();
            match package.as_deref().and_then(|u| u.file_for(path)) {
                Some((body, ctype)) => reply(&mut s, http::response("200 OK", ctype, body)),
                None => reply(&mut s, http::response("404 Not Found", "text/plain", b"not found")),
            }
        }
        _ => reply(&mut s, http::response("404 Not Found", "text/plain", b"not found")),
    }
}

#[cfg(test)]
mod tests {
    use super::RetryBackoff;

    #[test]
    fn a_refusal_waits_a_full_minute_every_time() {
        let mut b = RetryBackoff::default();
        let line = "Tailscale LocalAPI: LocalAPI /localapi/v0/status?peers=false answered 401 : authentication failed";
        assert_eq!(b.failed(line, 5), 60);
        assert_eq!(b.failed(line, 5), 60);
        assert_eq!(b.repeats, 1, "the second identical line is counted, not written");
    }

    #[test]
    fn other_failures_back_off_from_the_minimum_to_a_minute() {
        let mut b = RetryBackoff::default();
        let waits: Vec<u64> = (0..7).map(|_| b.failed("Tailscale is not running yet", 5)).collect();
        assert_eq!(waits, vec![5, 10, 20, 40, 60, 60, 60]);
        b.succeeded();
        assert_eq!(b.failed("Tailscale is not running yet", 5), 5);
    }
}
