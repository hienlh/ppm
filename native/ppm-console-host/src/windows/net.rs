//! The network side: HTTPS on the machine's Tailscale address only, port 8444, with tailscaled's
//! certificate for its MagicDNS name. Each connection is checked twice before TLS: by address
//! (no loopback, no LAN, not this machine) and by `whois` (the owner's own account, another
//! untagged device). Then: the page, its script, or the `/ws` upgrade, and nothing else.

use super::hub::Hub;
use super::log;
use super::tailscale_pipe;
use super::viewer::{self, ViewerContext};
use crate::http::{self, RequestHead};
use crate::lifecycle::{StopReason, StopSignal};
use crate::peer::{precheck, verdict, PeerVerdict};
use crate::tailscale_api::SelfInfo;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const PAGE_HTML: &str = include_str!("../../assets/spike-page.html");
const PAGE_JS: &str = include_str!("../../assets/spike-page.js");
/// Connections handled at once; more are closed straight away (before any `whois` or TLS).
const MAX_CONNECTIONS: usize = 8;

/// Frees a slot (connection count or the single viewer) however the thread holding it ends.
struct Slot<'a>(&'a dyn Fn());
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        (self.0)();
    }
}

pub struct NetConfig {
    pub port: u16,
    pub ctx: Arc<ViewerContext>,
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
                Err(e) => {
                    log::line(&format!("no HTTPS certificate yet: {e}"));
                    60
                }
            },
            Ok(me) if me.running && !me.cert_domains.contains(&me.dns_name) => {
                log::line("HTTPS certificates are not enabled for this machine's name in the tailnet");
                60
            }
            Ok(_) => {
                log::line("Tailscale is not running yet");
                5
            }
            Err(e) => {
                log::line(&format!("Tailscale LocalAPI: {e}"));
                5
            }
        };
        signal.wait(Duration::from_secs(wait));
    };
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
    let me = Arc::new(me);
    let viewer_busy = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicUsize::new(0));
    while !signal.is_stopped() {
        match listener.accept() {
            Ok((stream, peer)) => {
                if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    active.fetch_sub(1, Ordering::SeqCst);
                    log::throttled(&format!("refused {peer}: too many connections"));
                    continue;
                }
                let (me, tls, hub, signal, ctx, origin, busy, active) = (
                    me.clone(), tls.clone(), hub.clone(), signal.clone(), cfg.ctx.clone(), origin.clone(), viewer_busy.clone(), active.clone(),
                );
                std::thread::spawn(move || {
                    let release = || {
                        active.fetch_sub(1, Ordering::SeqCst);
                    };
                    let _slot = Slot(&release);
                    handle(stream, peer, &me, tls, hub, signal, ctx, &origin, busy);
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
fn handle(stream: TcpStream, peer: SocketAddr, me: &SelfInfo, tls: Arc<ServerConfig>, hub: Hub, signal: StopSignal, ctx: Arc<ViewerContext>, origin: &str, busy: Arc<AtomicBool>) {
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
    route(head, tls_stream, peer, &who.node_name, hub, signal, ctx, origin, busy);
}

#[allow(clippy::too_many_arguments)]
fn route(head: RequestHead, mut s: StreamOwned<ServerConnection, TcpStream>, peer: SocketAddr, device: &str, hub: Hub, signal: StopSignal, ctx: Arc<ViewerContext>, origin: &str, busy: Arc<AtomicBool>) {
    let reply = |s: &mut StreamOwned<ServerConnection, TcpStream>, body: Vec<u8>| {
        let _ = s.write_all(&body);
        let _ = s.flush();
        s.conn.send_close_notify();
        let _ = s.flush();
    };
    match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/") => reply(&mut s, http::response("200 OK", "text/html; charset=utf-8", PAGE_HTML.as_bytes())),
        ("GET", "/spike.js") => reply(&mut s, http::response("200 OK", "text/javascript; charset=utf-8", PAGE_JS.as_bytes())),
        ("GET", "/ws") if head.is_websocket_upgrade() => {
            if !http::origin_allowed(&head, origin) {
                log::line(&format!("{peer}: WebSocket refused, wrong Origin"));
                return reply(&mut s, http::response("403 Forbidden", "text/plain", b"origin"));
            }
            if busy.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
                return reply(&mut s, http::response("409 Conflict", "text/plain", b"another viewer is connected"));
            }
            let free = || busy.store(false, Ordering::SeqCst);
            let _slot = Slot(&free);
            let key = head.header("sec-websocket-key").unwrap_or("").to_string();
            let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
            if s.write_all(&http::switching_protocols(&accept)).and_then(|_| s.flush()).is_ok() {
                log::line(&format!("viewer connected from {device} ({peer})"));
                viewer::run(s, &ctx, &hub, &signal);
                log::line(&format!("viewer from {device} left"));
            }
        }
        _ => reply(&mut s, http::response("404 Not Found", "text/plain", b"not found")),
    }
}
