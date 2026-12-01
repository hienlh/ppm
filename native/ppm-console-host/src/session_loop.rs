//! One open session on one connection: pictures and surface changes out, the viewer's messages in,
//! each checked by the gatekeeper's session rules before anything touches the console. The screen
//! side is a trait, so the loop is tested without Windows.

use crate::frame_link::FrameLink;
use crate::gatekeeper::{Clock, Gatekeeper, Grant};
use crate::handshake::Path;
use crate::handshake_checks::{b64, unb64};
use crate::input_approval::Approval;
use crate::limits::InputLimiter;
use crate::media_header::{VideoCodec, VideoHeader, VIDEO_FLAG_KEY, VIDEO_FLAG_RESET};
use crate::protocol;
use crate::sealed_frame::{KIND_CONTROL, KIND_VIDEO, MAX_VIEWER_FRAME};
use crate::service_messages::*;
use crate::session_policy::Decision;
use crate::surface::SurfaceKind;
use crate::viewer_messages::{parse_viewer, Button, InputEvent, ViewerMsg};
use std::sync::Arc;
use std::time::Duration;

/// What the console looks like right now, and how to act on it.
pub trait Screen {
    fn view(&self) -> ScreenView;
    /// `approval`: a relay input, injected only if the console still matches it at that moment.
    fn input(&self, ev: protocol::InputEvent, approval: Option<Approval>);
    fn sas(&self) -> Result<(), String>;
    fn streaming(&self, on: bool);
}

#[derive(Clone)]
pub struct ScreenView {
    pub surface: SurfaceKind,
    pub desktop: Option<String>,
    pub surface_version: u64,
    /// The latest JPEG of the whole console.
    pub frame: Option<Arc<Vec<u8>>>,
    pub frame_seq: u64,
    pub width: u32,
    pub height: u32,
    /// Which appearance of the surface (see `input_approval`).
    pub instance: u64,
    /// Bound inputs refused so far (each one is told to the viewer), and the elevated process the
    /// last one aimed at.
    pub refused: u64,
    pub refused_target: u64,
    pub refused_image: String,
}

const POLL: Duration = Duration::from_millis(15);
/// The same `blocked` reason is not repeated more often than this.
const BLOCKED_EVERY_MS: u64 = 2_000;
/// A refused click names what `confirm-begin` on the desktop confirms, for this long and once.
const REFUSED_TARGET_FOR_MS: u64 = 15_000;

/// The test build streams the whole virtual screen as one picture; one entry stands for it.
fn displays(v: &ScreenView) -> Vec<Display> {
    vec![Display { id: "all".into(), label: "All displays".into(), primary: true, x: 0, y: 0, width: v.width, height: v.height }]
}

/// The viewer's input in the worker's terms. The middle button and sideways wheel are not
/// injected yet, so they are dropped rather than turned into something else.
fn to_worker(e: &InputEvent) -> Option<protocol::InputEvent> {
    Some(match e {
        InputEvent::Pointer { x, y, button, down } => {
            let button = match button {
                None => None,
                Some(Button::Left) => Some(protocol::Button::Left),
                Some(Button::Right) => Some(protocol::Button::Right),
                Some(Button::Middle) => return None,
            };
            protocol::InputEvent::Pointer { x: *x, y: *y, button, down: *down }
        }
        InputEvent::Wheel { dy, .. } if *dy != 0.0 => protocol::InputEvent::Wheel { dy: *dy },
        InputEvent::Wheel { .. } => return None,
        InputEvent::Key { code, down } => protocol::InputEvent::Key { code: code.clone(), down: *down },
        InputEvent::Text { text } => protocol::InputEvent::Text { text: text.clone() },
        InputEvent::ReleaseAll {} => protocol::InputEvent::ReleaseAll,
    })
}

struct Out<'a> {
    link: &'a mut dyn FrameLink,
    g: &'a mut Grant,
}

impl Out<'_> {
    fn msg(&mut self, m: &ServiceMsg) -> bool {
        let f = self.g.sealer.seal(KIND_CONTROL, m.to_json().as_bytes()).expect("control is sealed");
        self.link.send(&f).is_ok()
    }
}

/// Runs until the connection ends, the session is replaced or expires, or the service stops.
/// Returns why it ended.
pub fn run(link: &mut dyn FrameLink, mut g: Grant, gate: &Gatekeeper, screen: &dyn Screen, clock: &Clock, stopping: &dyn Fn() -> bool, log: &dyn Fn(&str)) -> ByeReason {
    let reason = serve(link, &mut g, gate, screen, clock, stopping, log);
    screen.streaming(false);
    screen.input(protocol::InputEvent::ReleaseAll, None);
    gate.connection_closed(&g, clock());
    reason
}

fn serve(link: &mut dyn FrameLink, g: &mut Grant, gate: &Gatekeeper, screen: &dyn Screen, clock: &Clock, stopping: &dyn Fn() -> bool, log: &dyn Fn(&str)) -> ByeReason {
    let view = screen.view();
    let path = g.path;
    let session = ServiceMsg::Session {
        session_id: g.session_id.clone(),
        path,
        capped: false,
        control: gate.control(g),
        displays: displays(&view),
        display: 0,
        caps: Caps { codecs: vec!["jpeg"], audio: false, clipboard: false, privacy: false, sas: true, enroll_code: path == Path::Direct, confirm: path == Path::Relay },
        quality: QualityState { tier: None, percent: None, fps: view.surface.max_fps() },
        expires_at: gate.expires_at_ms(g),
        core_version: gate.core_version(),
        ui_version: None,
    };
    let ticket = ServiceMsg::ResumeTicket { ticket_id: g.ticket.id.clone(), secret: b64(&g.ticket.secret), expires_in_ms: 60_000 };
    let mut out = Out { link, g };
    if !out.msg(&session) || !out.msg(&ticket) {
        return ByeReason::Closed;
    }
    screen.streaming(true);
    let mut limiter = InputLimiter::new();
    let (mut seen_surface, mut seen_frame, mut video_seq) = (u64::MAX, 0u64, 0u32);
    // The same reason on the same surface is not repeated within BLOCKED_EVERY_MS; a new surface always is.
    let mut last_blocked: Option<(BlockedReason, SurfaceKind, u64)> = None;
    let mut last_kind = (view.surface, view.instance);
    let mut seen_refused = view.refused;
    let mut refused_click: Option<(u64, String, u64)> = None;
    loop {
        let now = clock();
        if stopping() {
            out.msg(&ServiceMsg::Bye { reason: ByeReason::ServiceStopping });
            return ByeReason::ServiceStopping;
        }
        if let Err(reason) = gate.still_holds(out.g, now) {
            out.msg(&ServiceMsg::Bye { reason });
            return reason;
        }
        let v = screen.view();
        if v.refused != seen_refused {
            seen_refused = v.refused;
            refused_click = (v.refused_target != 0).then(|| (v.refused_target, v.refused_image.clone(), now));
            // Input aimed at an admin window from the relay: it needs a confirmation of its own. Told
            // once per BLOCKED_EVERY_MS, like every other blocked reason.
            let repeat = last_blocked.is_some_and(|(r, k, t)| r == BlockedReason::NeedsConfirm && k == SurfaceKind::Elevated && now.saturating_sub(t) < BLOCKED_EVERY_MS);
            if !repeat {
                last_blocked = Some((BlockedReason::NeedsConfirm, SurfaceKind::Elevated, now));
                out.msg(&ServiceMsg::Blocked { reason: BlockedReason::NeedsConfirm, surface: SurfaceKind::Elevated.to_wire() });
            }
        }
        if (v.surface, v.instance) != last_kind {
            last_kind = (v.surface, v.instance);
            gate.note_surface(out.g, v.surface, v.instance);
        }
        let mut reset = false;
        if v.surface_version != seen_surface {
            seen_surface = v.surface_version;
            reset = true;
            if !out.msg(&ServiceMsg::Surface { kind: v.surface.to_wire(), desktop: v.desktop.clone() }) {
                return ByeReason::Closed;
            }
        }
        if v.frame_seq != seen_frame && v.surface.is_served() {
            if let Some(jpeg) = &v.frame {
                seen_frame = v.frame_seq;
                let flags = VIDEO_FLAG_KEY | if reset { VIDEO_FLAG_RESET } else { 0 };
                let h = VideoHeader { codec: VideoCodec::Jpeg, flags, display: 0, seq: video_seq, ts_us: now * 1000, width: v.width.min(u16::MAX as u32) as u16, height: v.height.min(u16::MAX as u32) as u16 };
                video_seq = video_seq.wrapping_add(1);
                let f = out.g.sealer.seal(KIND_VIDEO, &[&h.encode()[..], jpeg].concat()).expect("video is sealed");
                if out.link.send(&f).is_err() {
                    return ByeReason::Closed;
                }
            }
        }
        let frame = match out.link.recv(POLL) {
            Ok(Some(f)) => f,
            Ok(None) => continue,
            Err(_) => return ByeReason::Closed,
        };
        let msg = match open(out.g, &frame) {
            Ok(m) => m,
            Err(e) => {
                log(&format!("closing the viewer: {e}"));
                out.msg(&ServiceMsg::Bye { reason: ByeReason::Protocol });
                return ByeReason::Protocol;
            }
        };
        // Judge input against the console as it is now, not as it was before waiting for this
        // message: the surface can change while the loop sits in `recv`.
        let now_view = screen.view();
        let (surface, instance) = (now_view.surface, now_view.instance);
        gate.note_surface(out.g, surface, instance);
        let mut blocked = |out: &mut Out, reason: BlockedReason| {
            let repeat = last_blocked.is_some_and(|(r, k, t)| r == reason && k == surface && now.saturating_sub(t) < BLOCKED_EVERY_MS);
            if !repeat {
                last_blocked = Some((reason, surface, now));
                out.msg(&ServiceMsg::Blocked { reason, surface: surface.to_wire() });
            }
        };
        match &msg {
            ViewerMsg::Input { .. } | ViewerMsg::Sas {} => match gate.decide(out.g, &msg, surface, instance, now) {
                Decision::Drop(Some(reason)) => blocked(&mut out, reason),
                Decision::Drop(None) => {}
                Decision::Pass => {
                    if let ViewerMsg::Input { e } = &msg {
                        let allowed = match e {
                            InputEvent::Text { text } => limiter.allow_text(now, text.chars().count()),
                            _ if msg.is_release() => limiter.allow_release(now),
                            _ => limiter.allow_event(now),
                        };
                        match (allowed, to_worker(e)) {
                            (true, Some(ev)) => {
                                // A release, on either path, only lets go of what the worker itself pressed and
                                // never moves the pointer: bound input handles releases before anything else.
                                let approval = if msg.is_release() { Some(Approval { kind: SurfaceKind::None, instance: 0, confirmed: false }) } else { gate.approval(out.g, surface, instance, now) };
                                screen.input(ev, approval)
                            }
                            (false, _) => blocked(&mut out, BlockedReason::RateLimited),
                            (true, None) => {}
                        }
                    } else if limiter.allow_sas(now) {
                        match screen.sas() {
                            Ok(()) => log("Ctrl+Alt+Del sent"),
                            Err(e) => log(&format!("Ctrl+Alt+Del failed: {e}")),
                        }
                    } else {
                        blocked(&mut out, BlockedReason::RateLimited);
                    }
                }
            },
            ViewerMsg::Control { enabled } => {
                gate.set_control(out.g, *enabled);
                if !*enabled {
                    screen.input(protocol::InputEvent::ReleaseAll, None);
                }
                log(&format!("control turned {}", if *enabled { "on" } else { "off" }));
                out.msg(&ServiceMsg::Control { enabled: *enabled });
            }
            ViewerMsg::Ping { n } => {
                out.msg(&ServiceMsg::Pong { n: *n });
            }
            ViewerMsg::Display { id } if id == "all" => {
                out.msg(&ServiceMsg::Displays { displays: displays(&v), display: 0 });
            }
            ViewerMsg::EnrollCodeRequest {} if path == Path::Direct => {
                let code = gate.issue_code(Path::Relay, now);
                log("issued a relay enrollment code to a direct session");
                out.msg(&ServiceMsg::EnrollCode { code: crate::handshake::format_code(&code.code), path: Path::Relay, expires_at: code.expires_at_ms });
            }
            ViewerMsg::EnrollCodeRequest {} => blocked(&mut out, BlockedReason::NeedsDirect),
            // Not built yet in this core: answered honestly rather than pretended.
            ViewerMsg::Quality { .. } | ViewerMsg::Display { .. } | ViewerMsg::Audio { .. } | ViewerMsg::Clipboard { .. } | ViewerMsg::ClipboardPull {} | ViewerMsg::Privacy { .. } => {
                blocked(&mut out, BlockedReason::Unsupported)
            }
            ViewerMsg::ConfirmBegin {} => {
                let fresh = refused_click.take().filter(|(_, _, t)| now.saturating_sub(*t) <= REFUSED_TARGET_FOR_MS);
                let (target_pid, target_image) = fresh.map(|(p, i, _)| (p, Some(i))).unwrap_or((0, None));
                match gate.confirm_begin(out.g, surface, instance, target_pid, now) {
                    Ok((n, nonce, target)) => {
                        let process = if surface.is_sensitive() { None } else { target_image };
                        out.msg(&ServiceMsg::ConfirmChallenge { n, nonce: b64(&nonce), surface: target.to_wire(), window_ms: crate::session_policy::CONFIRM_WINDOW_MS as u32, process });
                    }
                    Err(reason) => blocked(&mut out, reason),
                }
            }
            ViewerMsg::Confirm { n, cred_id, authenticator_data, client_data_json, signature } => {
                let checked = (|| {
                    let (ad, cd, sig) = (unb64(authenticator_data)?, unb64(client_data_json)?, unb64(signature)?);
                    gate.confirm_finish(out.g, *n, cred_id, &ad, &cd, &sig, now, log)
                })();
                match checked {
                    Ok((kind, until_ms)) => {
                        log(&format!("relay action on {} confirmed", kind.as_str()));
                        out.msg(&ServiceMsg::Confirmed { n: *n, surface: kind.to_wire(), until_ms });
                    }
                    Err(e) => {
                        log(&format!("closing the viewer: confirmation refused: {e}"));
                        out.msg(&ServiceMsg::Bye { reason: ByeReason::AuthFailed });
                        return ByeReason::AuthFailed;
                    }
                }
            }
            ViewerMsg::Ack { .. } | ViewerMsg::Keyframe {} => {}
            ViewerMsg::Hello { .. } | ViewerMsg::Auth { .. } | ViewerMsg::EnrollBegin { .. } | ViewerMsg::EnrollFinish { .. } | ViewerMsg::Resume { .. } => {
                log("closing the viewer: handshake message inside a session");
                out.msg(&ServiceMsg::Bye { reason: ByeReason::Protocol });
                return ByeReason::Protocol;
            }
        }
    }
}

fn open(g: &mut Grant, frame: &[u8]) -> Result<ViewerMsg, String> {
    if frame.len() > MAX_VIEWER_FRAME {
        return Err("frame too large".into());
    }
    let (kind, pt) = g.opener.open(frame)?;
    if kind != KIND_CONTROL {
        return Err("viewers only send control frames".into());
    }
    parse_viewer(&pt)
}
