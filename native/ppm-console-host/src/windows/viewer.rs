//! One viewer's WebSocket: the access code first (10 seconds to send it), then surface changes and
//! frames out, validated and rate-limited input in. Input and frames only flow while the worker
//! reports a served surface; Ctrl+Alt+Del only from the sign-in or lock screen.

use super::hub::Hub;
use super::log;
use super::sas;
use crate::auth::{AuthGate, AuthOutcome};
use crate::lifecycle::{StopReason, StopSignal};
use crate::limits::InputLimiter;
use crate::protocol::{parse_client, ClientMsg, ServerMsg, PROTOCOL_VERSION};
use crate::wire::WorkerCommand;
use rustls::{ServerConnection, StreamOwned};
use std::net::TcpStream;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tungstenite::protocol::{Role, WebSocketConfig};
use tungstenite::{Message, WebSocket};

type Ws = WebSocket<StreamOwned<ServerConnection, TcpStream>>;

pub struct ViewerContext {
    pub auth: Mutex<AuthGate>,
    pub run_ends_at: u64,
    pub expires_at: u64,
}

const AUTH_WINDOW: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(15);
/// Design D5: no client message over 64 KB.
const MAX_MESSAGE: usize = 64 * 1024;

fn send_json(ws: &mut Ws, msg: &ServerMsg) -> bool {
    ws.send(Message::text(msg.to_json())).is_ok()
}

fn is_timeout(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(io) if matches!(io.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut))
}

/// Next text message, `Ok(None)` on a read timeout; `Err` when the connection is over.
fn next_text(ws: &mut Ws) -> Result<Option<String>, ()> {
    match ws.read() {
        Ok(Message::Text(t)) => Ok(Some(t.to_string())),
        Ok(Message::Close(_)) => Err(()),
        Ok(_) => Ok(None),
        Err(e) if is_timeout(&e) => Ok(None),
        Err(_) => Err(()),
    }
}

pub fn run(stream: StreamOwned<ServerConnection, TcpStream>, ctx: &ViewerContext, hub: &Hub, signal: &StopSignal) {
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let mut ws = WebSocket::from_raw_socket(stream, Role::Server, Some(config));
    let _ = ws.get_ref().sock.set_read_timeout(Some(POLL));
    let hello = ServerMsg::Hello {
        protocol: PROTOCOL_VERSION,
        version: env!("CARGO_PKG_VERSION").to_string(),
        run_ends_at: ctx.run_ends_at,
        expires_at: ctx.expires_at,
    };
    if !send_json(&mut ws, &hello) || !authenticate(&mut ws, ctx, signal) {
        let _ = ws.close(None);
        let _ = ws.flush();
        return;
    }
    hub.send(&WorkerCommand::Stream(true));
    serve(&mut ws, hub, signal);
    hub.send(&WorkerCommand::Stream(false));
    let _ = ws.close(None);
    let _ = ws.flush();
}

fn authenticate(ws: &mut Ws, ctx: &ViewerContext, signal: &StopSignal) -> bool {
    let started = Instant::now();
    while started.elapsed() < AUTH_WINDOW && !signal.is_stopped() {
        let Ok(text) = next_text(ws) else { return false };
        let Some(text) = text else { continue };
        let Ok(ClientMsg::Auth { code }) = parse_client(&text) else {
            send_json(ws, &ServerMsg::Error { message: "sign in first".into() });
            return false;
        };
        let outcome = ctx.auth.lock().unwrap_or_else(|e| e.into_inner()).check(&code);
        return match outcome {
            AuthOutcome::Accepted => {
                log::line("access code accepted");
                true
            }
            AuthOutcome::Rejected { failures } => {
                log::line(&format!("wrong access code ({failures} this run)"));
                send_json(ws, &ServerMsg::Error { message: "wrong code".into() });
                false
            }
            AuthOutcome::LockedOut => {
                log::line("too many wrong access codes: stopping");
                send_json(ws, &ServerMsg::Bye { reason: "locked out".into() });
                signal.request(StopReason::Lockout);
                false
            }
        };
    }
    false
}

fn serve(ws: &mut Ws, hub: &Hub, signal: &StopSignal) {
    let origin = Instant::now();
    let now_ms = || origin.elapsed().as_millis() as u64;
    let mut limiter = InputLimiter::new();
    let mut sent = (u64::MAX, u64::MAX, 0u64);
    let (mut events, mut dropped, mut minute_started) = (0u64, 0u64, Instant::now());
    let _ = send_json(ws, &ServerMsg::Authed { capture: hub.method() });
    loop {
        if let Some(reason) = signal.reason() {
            let _ = send_json(ws, &ServerMsg::Bye { reason: format!("{reason:?}") });
            return;
        }
        let snap = hub.snapshot();
        if snap.surface_version != sent.0 {
            sent.0 = snap.surface_version;
            let msg = ServerMsg::Surface { kind: snap.surface.as_str().to_string(), desktop: snap.desktop.clone() };
            if !send_json(ws, &msg) {
                return;
            }
        }
        if snap.capture_version != sent.1 {
            sent.1 = snap.capture_version;
            if let Some(msg) = &snap.capture {
                if !send_json(ws, msg) {
                    return;
                }
            }
        }
        if snap.frame_seq != sent.2 && snap.surface.is_served() {
            sent.2 = snap.frame_seq;
            if let Some(frame) = &snap.frame {
                if ws.send(Message::binary(frame.as_ref().clone())).is_err() {
                    return;
                }
            }
        }
        let text = match next_text(ws) {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(()) => return,
        };
        // Design D4: anything outside the closed list ends the connection.
        let msg = match parse_client(&text) {
            Ok(m) => m,
            Err(e) => {
                log::line(&format!("closing the viewer: {e}"));
                let _ = send_json(ws, &ServerMsg::Error { message: "unknown message".into() });
                return;
            }
        };
        let t = now_ms();
        match &msg {
            ClientMsg::Sas {} => {
                if snap.surface.accepts_sas() && limiter.allow_sas(t) {
                    match sas::send_ctrl_alt_del() {
                        Ok(()) => log::line("Ctrl+Alt+Del sent"),
                        Err(e) => log::line(&format!("Ctrl+Alt+Del failed: {e}")),
                    }
                } else {
                    log::line(&format!("Ctrl+Alt+Del refused on surface {}", snap.surface.as_str()));
                }
            }
            ClientMsg::Capture { method } => {
                log::line(&format!("viewer switched capture to {method:?}"));
                hub.send(&WorkerCommand::Capture(*method));
            }
            ClientMsg::Auth { .. } => {}
            other => {
                // Letting go is never rate-limited: a dropped key-up or button-up would leave it
                // held on the console.
                let allowed = match other {
                    ClientMsg::Text { text } => limiter.allow_text(t, text.chars().count()),
                    m if m.is_release() => true,
                    _ => limiter.allow_event(t),
                };
                match (allowed && snap.surface.is_served(), other.as_input()) {
                    (true, Some(ev)) => {
                        events += 1;
                        hub.send(&WorkerCommand::Input(ev));
                    }
                    _ => dropped += 1,
                }
            }
        }
        if minute_started.elapsed() >= Duration::from_secs(60) {
            log::line(&format!("input in the last minute: {events} sent, {dropped} dropped"));
            (events, dropped, minute_started) = (0, 0, Instant::now());
        }
    }
}
