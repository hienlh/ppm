//! One open session on one connection: pictures and surface changes out, the viewer's messages in,
//! each checked by the gatekeeper's session rules before anything touches the console. The screen
//! side is a trait, so the loop is tested without Windows.

use crate::frame_link::FrameLink;
use crate::gatekeeper::{Clock, Gatekeeper, Grant};
use crate::handshake::Path;
use crate::handshake_checks::{b64, unb64};
use crate::input_approval::Approval;
use crate::limits::InputLimiter;
use crate::media_header::{AudioHeader, VideoHeader, AUDIO_CODEC_OPUS, VIDEO_FLAG_KEY, VIDEO_FLAG_RESET};
use crate::protocol;
use crate::quality::{ratio_and_fps, Choice, DEFAULT_TIER};
use crate::sealed_frame::{KIND_AUDIO, KIND_CONTROL, KIND_VIDEO, MAX_SERVICE_FRAME, MAX_VIEWER_FRAME};
use crate::service_messages::*;
use crate::session_minute_stats::MinuteStats;
use crate::session_policy::{clipboard_decision, lock_decision, privacy_decision, Decision, RELAY_CONFIRMATIONS};
use crate::surface::SurfaceKind;
use crate::displays::DisplayInfo;
use crate::video_feed::Pending;
use crate::video_pacer::VideoPacer;
use crate::viewer_messages::{parse_viewer, Button, InputEvent, QualityTier, ViewerMsg};
use std::time::Duration;

/// What the console looks like right now, and how to act on it.
pub trait Screen {
    fn view(&self) -> ScreenView;
    /// Encoded pictures after number `seen`, in order.
    fn video_since(&self, seen: u64) -> Pending;
    /// The next picture must decode on its own.
    fn keyframe(&self);
    /// Bitrate ratio and frame rate for the encoder (`quality`).
    fn quality(&self, ratio: f64, fps: u32);
    /// The codecs this screen may send (`caps.codecs`).
    fn codecs(&self) -> Vec<&'static str>;
    /// Show the display with this id; false when there is no such display.
    fn select_display(&self, id: &str) -> bool;
    /// Whether the pictures can carry the mouse pointer (`caps.cursor`).
    fn draws_cursor(&self) -> bool;
    /// Draw the pointer into the pictures, or stop.
    fn cursor(&self, on: bool);
    /// Whether the machine's sound can be sent (`caps.audio`).
    fn has_audio(&self) -> bool;
    /// Capture the machine's sound, or stop.
    fn audio(&self, on: bool);
    /// Number of the newest Opus packet.
    fn audio_last(&self) -> u64;
    /// Opus packets (stereo, 48 kHz, 20 ms each) after number `seen`, oldest first.
    fn audio_since(&self, seen: u64) -> Vec<(u64, Vec<u8>)>;
    /// Privacy mode at the machine on or off; the outcome comes back in `ScreenView::privacy`.
    fn privacy(&self, on: bool);
    /// Put text on the console's clipboard.
    fn clipboard_set(&self, text: &str);
    /// Ask for the clipboard's text; the answer comes back through `clipboard_reply`.
    fn clipboard_pull(&self);
    /// The answer to the last pull, once: `Some(None)` when there was no text or it could not be read.
    fn clipboard_reply(&self) -> Option<Option<String>>;
    /// `approval`: a relay input, injected only if the console still matches it at that moment.
    fn input(&self, ev: protocol::InputEvent, approval: Option<Approval>);
    fn sas(&self) -> Result<(), String>;
    fn streaming(&self, on: bool);
    /// Whether the console can be locked from here (`caps.lock`).
    fn can_lock_console(&self) -> bool {
        false
    }
    /// Lock the console (its lock screen comes up as for Win+L).
    fn lock_console(&self) {}
}

#[derive(Clone)]
pub struct ScreenView {
    pub surface: SurfaceKind,
    pub desktop: Option<String>,
    pub surface_version: u64,
    /// Number of the newest encoded picture.
    pub video_seq: u64,
    /// What encodes the pictures (`stats.encoder`).
    pub encoder: String,
    /// The console's monitors, ordered as PPM's viewer orders them; empty when not known yet.
    pub displays: Vec<DisplayInfo>,
    /// Index into `displays` of the one shown.
    pub display: usize,
    pub width: u32,
    pub height: u32,
    /// Which appearance of the surface (see `input_approval`).
    pub instance: u64,
    /// Bound inputs refused so far (each one is told to the viewer), and the elevated process the
    /// last one aimed at.
    pub refused: u64,
    pub refused_target: u64,
    pub refused_image: String,
    /// Privacy mode is up at the machine, and a count that moves with every answer about it.
    pub privacy: bool,
    pub privacy_version: u64,
}

const POLL: Duration = Duration::from_millis(15);
/// The same `blocked` reason is not repeated more often than this.
const BLOCKED_EVERY_MS: u64 = 2_000;
/// A refused click names what `confirm-begin` on the desktop confirms, for this long and once.
const REFUSED_TARGET_FOR_MS: u64 = 15_000;
/// At most one paste or clipboard read this often.
const CLIPBOARD_EVERY_MS: u64 = 250;
/// A clipboard read the worker has not answered by then is reported as failed.
const CLIPBOARD_REPLY_MS: u64 = 3_000;

/// Surfaces on which no sound is sent, for any session (security design D14): sign-in, lock, UAC and
/// the secure desktop, where Narrator would read a typed PIN aloud. Unknown counts as one of them.
pub fn sound_paused_on(surface: SurfaceKind) -> bool {
    matches!(surface, SurfaceKind::Login | SurfaceKind::Lock | SurfaceKind::Uac | SurfaceKind::Secure | SurfaceKind::Unknown)
}

/// The test build streams the whole virtual screen as one picture; one entry stands for it.
fn displays(v: &ScreenView) -> Vec<Display> {
    if v.displays.is_empty() {
        // No monitor known yet (or a screen that has none): the whole picture as one entry.
        return vec![Display { id: "all".into(), label: "All displays".into(), primary: true, x: 0, y: 0, width: v.width, height: v.height }];
    }
    v.displays.iter().map(|d| Display { id: d.id.clone(), label: d.label.clone(), primary: d.primary, x: d.x, y: d.y, width: d.width, height: d.height }).collect()
}

/// Index of the display shown, within `displays(v)`.
fn shown(v: &ScreenView) -> usize {
    if v.displays.is_empty() { 0 } else { v.display.min(v.displays.len() - 1) }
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

/// What a session turned on at the machine, for it to turn off again when it ends. Privacy mode is
/// tracked by the gatekeeper instead (`claim_privacy`), so a session that never reached its loop
/// cannot leave it on.
#[derive(Default)]
struct TurnedOn {
    audio: bool,
}

/// Runs until the connection ends, the session is replaced or expires, or the service stops.
/// Returns why it ended.
pub fn run(link: &mut dyn FrameLink, mut g: Grant, gate: &Gatekeeper, screen: &dyn Screen, clock: &Clock, stopping: &dyn Fn() -> bool, log: &dyn Fn(&str)) -> ByeReason {
    let mut turned = TurnedOn::default();
    let mut minute = MinuteStats::new(clock());
    let reason = serve(link, &mut g, gate, screen, clock, stopping, log, &mut turned, &mut minute);
    if let Some(line) = minute.last(clock()) {
        log(&line);
    }
    // A session another sign-in replaced leaves the screen alone: it is the new session's now, and
    // stopping its pictures, its sound or its privacy mode here would undo what it just turned on.
    if gate.holds(&g) {
        // Sound and privacy mode never outlive the session that turned them on (D14, D16).
        if turned.audio {
            screen.audio(false);
        }
        screen.streaming(false);
        screen.input(protocol::InputEvent::ReleaseAll, None);
    }
    // Privacy mode never outlives the session that turned it on, nor sits on with nobody's session
    // left to answer for it (D16): off unless a session still holding the screen turned it on since.
    if screen.view().privacy && gate.privacy_left_behind(&g) {
        screen.privacy(false);
        log("privacy mode turned off: the session that turned it on ended");
    }
    gate.connection_closed(&g, clock());
    reason
}

fn tier_name(t: QualityTier) -> &'static str {
    match t {
        QualityTier::Best => "best",
        QualityTier::Balanced => "balanced",
        QualityTier::Low => "low",
    }
}

/// Applies a quality choice and returns the state to report.
fn apply_quality(screen: &dyn Screen, choice: Choice) -> QualityState {
    let (ratio, fps) = ratio_and_fps(choice);
    screen.quality(ratio, fps);
    match choice {
        Choice::Tier(t) => QualityState { tier: Some(t), percent: None, fps },
        Choice::Custom { percent, .. } => QualityState { tier: None, percent: Some(percent), fps },
    }
}

#[allow(clippy::too_many_arguments)]
fn serve(link: &mut dyn FrameLink, g: &mut Grant, gate: &Gatekeeper, screen: &dyn Screen, clock: &Clock, stopping: &dyn Fn() -> bool, log: &dyn Fn(&str), turned: &mut TurnedOn, minute: &mut MinuteStats) -> ByeReason {
    // Every session starts with sound and privacy mode off, whatever a replaced session left on,
    // before anything is sent: a connection that drops before its first message must not leave
    // the machine black and its keyboard blocked with no session at all.
    if screen.has_audio() {
        screen.audio(false);
    }
    // Counted from before the reset, so the viewer hears that privacy mode went off.
    let before = screen.view();
    if before.privacy {
        screen.privacy(false);
        log("privacy mode turned off: a new session started");
    }
    let view = screen.view();
    let path = g.path;
    let quality = apply_quality(screen, Choice::Tier(DEFAULT_TIER));
    let session = ServiceMsg::Session {
        session_id: g.session_id.clone(),
        path,
        passkey_id: crate::gatekeeper::short_id(&g.ticket.credential_id).to_string(),
        capped: g.capped,
        control: gate.control(g),
        displays: displays(&view),
        display: shown(&view) as u16,
        caps: Caps { codecs: screen.codecs(), audio: screen.has_audio(), clipboard: true, privacy: true, sas: true, cursor: screen.draws_cursor(), enroll_code: matches!(path, Path::Direct | Path::Relay), confirm: path == Path::Relay && RELAY_CONFIRMATIONS, lock: screen.can_lock_console() },
        quality,
        expires_at: gate.expires_at_ms(g),
        core_version: gate.core_version(),
        ui_version: None,
    };
    let ticket = ServiceMsg::ResumeTicket { ticket_id: g.ticket.id.clone(), secret: b64(&g.ticket.secret), expires_in_ms: 60_000 };
    let mut out = Out { link, g };
    if !out.msg(&session) || !out.msg(&ticket) {
        return ByeReason::Closed;
    }
    // Every session starts with the pointer shown, whatever the previous viewer chose.
    if screen.draws_cursor() {
        screen.cursor(true);
    }
    screen.streaming(true);
    let mut limiter = InputLimiter::new();
    let mut seen_surface = u64::MAX;
    // The display list and the one shown, as last told to the viewer.
    let mut seen_displays = (displays(&view), shown(&view));
    let mut pacer = VideoPacer::new(view.video_seq, clock());
    // The desktop the pictures come from; a change resets the viewer's decoder on a key frame.
    let mut scene: Option<(SurfaceKind, Option<String>)> = None;
    // The same reason on the same surface is not repeated within BLOCKED_EVERY_MS; a new surface always is.
    let mut last_blocked: Option<(BlockedReason, SurfaceKind, u64)> = None;
    let mut last_kind = (view.surface, view.instance);
    let mut seen_refused = view.refused;
    let mut refused_click: Option<(u64, String, u64)> = None;
    let mut last_clipboard = 0u64;
    // When the pending clipboard read was asked for; an answer with none pending is thrown away.
    let mut pull_since: Option<u64> = None;
    let mut seen_privacy = before.privacy_version;
    // The last Opus packet sent while sound is on; `None` while it is off (the default).
    let mut audio_seen: Option<u64> = None;
    let _ = screen.clipboard_reply();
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
            // Input aimed at an admin window from the relay: the direct path's job (or, were
            // confirmations on, one of its own). Told once per BLOCKED_EVERY_MS, like every other
            // blocked reason.
            let reason = if RELAY_CONFIRMATIONS { BlockedReason::NeedsConfirm } else { BlockedReason::NeedsDirect };
            let repeat = last_blocked.is_some_and(|(r, k, t)| r == reason && k == SurfaceKind::Elevated && now.saturating_sub(t) < BLOCKED_EVERY_MS);
            if !repeat {
                last_blocked = Some((reason, SurfaceKind::Elevated, now));
                out.msg(&ServiceMsg::Blocked { reason, surface: SurfaceKind::Elevated.to_wire() });
            }
        }
        if (v.surface, v.instance) != last_kind {
            last_kind = (v.surface, v.instance);
            gate.note_surface(out.g, v.surface, v.instance);
        }
        if v.surface_version != seen_surface {
            seen_surface = v.surface_version;
            if !out.msg(&ServiceMsg::Surface { kind: v.surface.to_wire(), desktop: v.desktop.clone() }) {
                return ByeReason::Closed;
            }
            let now_scene = (v.surface, v.desktop.clone());
            if scene.as_ref() != Some(&now_scene) {
                // Starting to stream already asked for a key frame; only a later change asks again.
                if scene.is_some() {
                    screen.keyframe();
                }
                scene = Some(now_scene);
                pacer.surface_changed();
            }
        }
        let now_displays = (displays(&v), shown(&v));
        if now_displays != seen_displays {
            // Another display (or the list changed): the viewer resets its decoder on the next key frame.
            if now_displays.1 != seen_displays.1 || now_displays.0.get(now_displays.1) != seen_displays.0.get(seen_displays.1) {
                pacer.surface_changed();
            }
            seen_displays = now_displays.clone();
            if !out.msg(&ServiceMsg::Displays { displays: now_displays.0, display: now_displays.1 as u16 }) {
                return ByeReason::Closed;
            }
        }
        if v.privacy_version != seen_privacy {
            seen_privacy = v.privacy_version;
            if !out.msg(&ServiceMsg::Privacy { on: v.privacy }) {
                return ByeReason::Closed;
            }
        }
        match (pull_since, screen.clipboard_reply()) {
            (Some(_), Some(Some(text))) => {
                pull_since = None;
                let m = ServiceMsg::Clipboard { text };
                // Escaping can grow the text past what one sealed frame holds; refuse rather than fail to seal.
                if m.to_json().len() + 64 > MAX_SERVICE_FRAME {
                    out.msg(&ServiceMsg::Blocked { reason: BlockedReason::Unsupported, surface: v.surface.to_wire() });
                } else {
                    if let ServiceMsg::Clipboard { text } = &m {
                        log(&format!("clipboard: {} characters sent to the viewer", text.chars().count()));
                    }
                    if !out.msg(&m) {
                        return ByeReason::Closed;
                    }
                }
            }
            (Some(_), Some(None)) => {
                pull_since = None;
                out.msg(&ServiceMsg::Blocked { reason: BlockedReason::Unsupported, surface: v.surface.to_wire() });
            }
            (Some(t), None) if now.saturating_sub(t) > CLIPBOARD_REPLY_MS => {
                pull_since = None;
                log("clipboard read: no answer from the console");
                out.msg(&ServiceMsg::Blocked { reason: BlockedReason::Unsupported, surface: v.surface.to_wire() });
            }
            _ => {}
        }
        if v.surface.is_served() {            let plan = pacer.plan(screen.video_since(pacer.seen()), now);
            if plan.ask_keyframe {
                screen.keyframe();
            }
            for s in plan.send {
                let flags = if s.unit.key { VIDEO_FLAG_KEY } else { 0 } | if s.reset { VIDEO_FLAG_RESET } else { 0 };
                let h = VideoHeader { codec: s.unit.codec, flags, display: seen_displays.1.min(u16::MAX as usize) as u16, seq: s.seq, ts_us: now * 1000, width: s.unit.width.min(u16::MAX as u32) as u16, height: s.unit.height.min(u16::MAX as u32) as u16 };
                let f = out.g.sealer.seal(KIND_VIDEO, &[&h.encode()[..], &s.unit.data[..]].concat()).expect("video is sealed");
                if out.link.send(&f).is_err() {
                    return ByeReason::Closed;
                }
                pacer.sent(s.seq, &s.unit, now);
            }
        }
        // No sound goes out while sign-in, lock, UAC or the secure desktop shows (security design
        // D14): Narrator reads every character typed into a PIN box aloud. Checked every pass, so it
        // stops the moment the surface changes; what was captured meanwhile is skipped, never sent late.
        if audio_seen.is_some() && sound_paused_on(v.surface) {
            audio_seen = Some(screen.audio_last());
        } else if let Some(seen) = audio_seen {
            for (n, packet) in screen.audio_since(seen) {
                let h = AudioHeader { codec: AUDIO_CODEC_OPUS, channels: 2, seq: n as u32, ts_us: now * 1000 };
                let f = out.g.sealer.seal(KIND_AUDIO, &[&h.encode()[..], &packet[..]].concat()).expect("audio is sealed");
                if out.link.send(&f).is_err() {
                    return ByeReason::Closed;
                }
                audio_seen = Some(n);
            }
        }
        if let Some(st) = pacer.stats(now) {
            minute.second(&st, &v.encoder);
            if let Some(line) = minute.due(now) {
                log(&line);
            }
            let m = ServiceMsg::Stats { fps: st.fps, kbps: st.kbps, encoder: v.encoder.clone(), width: st.width, height: st.height, queue_ms: st.queue_ms, dropped: st.dropped };
            if !out.msg(&m) {
                return ByeReason::Closed;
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
                Decision::Drop(reason) => {
                    if matches!(msg, ViewerMsg::Input { .. }) {
                        minute.input_dropped();
                    }
                    if let Some(reason) = reason {
                        blocked(&mut out, reason);
                    }
                }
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
                                minute.input_sent();
                                screen.input(ev, approval)
                            }
                            (false, _) => {
                                minute.input_dropped();
                                blocked(&mut out, BlockedReason::RateLimited)
                            }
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
            // Locking is a full-rights action from the normal desktop; once per 5 s, like Ctrl+Alt+Del.
            ViewerMsg::Lock {} => match lock_decision(screen.can_lock_console(), gate.control(out.g), out.g.capped, surface) {
                Ok(()) if limiter.allow_sas(now) => {
                    screen.lock_console();
                    log("lock sent to the console");
                }
                Ok(()) => blocked(&mut out, BlockedReason::RateLimited),
                Err(reason) => blocked(&mut out, reason),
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
            ViewerMsg::Display { id } => {
                // The answer is the `displays` message once the worker has switched; an id that is
                // not in the list is refused here.
                if v.displays.is_empty() && id == "all" {
                    out.msg(&ServiceMsg::Displays { displays: displays(&v), display: 0 });
                } else if !screen.select_display(id) {
                    blocked(&mut out, BlockedReason::Unsupported);
                }
            }
            // A session with full rights may let one more device in through PPM; the gatekeeper caps
            // how many codes one session gets. On the relay, a script on PPM's page could ask, so the
            // person scans again first: the request only brings the challenge.
            ViewerMsg::EnrollCodeRequest { path: Some(target) } if *target != path && path != Path::Direct => blocked(&mut out, BlockedReason::NeedsDirect),
            ViewerMsg::EnrollCodeRequest { .. } if path == Path::Relay => match gate.code_challenge_begin(out.g, now) {
                Ok((n, nonce)) => {
                    out.msg(&ServiceMsg::EnrollCodeChallenge { n, nonce: b64(&nonce), window_ms: crate::handshake_server::NONCE_LIFETIME_MS as u32 });
                }
                Err(reason) => blocked(&mut out, reason),
            },
            ViewerMsg::EnrollCodeRequest { path: target } => match gate.issue_session_code_for(out.g, target.unwrap_or(Path::Relay), now) {
                Ok(code) => {
                    log(&format!("issued a {:?} enrollment code to a {path:?} session ({})", code.path, code.issued_by));
                    out.msg(&ServiceMsg::EnrollCode { code: crate::handshake::format_code(&code.code), path: code.path, expires_at: code.expires_at_ms });
                }
                Err(reason) => blocked(&mut out, reason),
            },
            ViewerMsg::EnrollCodeConfirm { n, cred_id, authenticator_data, client_data_json, signature } => {
                // Undecodable fields go in empty, so they fail like any other bad scan: the challenge is
                // used up and the failure counts.
                let (ad, cd, sig) = (unb64(authenticator_data).unwrap_or_default(), unb64(client_data_json).unwrap_or_default(), unb64(signature).unwrap_or_default());
                let checked = gate.issue_confirmed_code(out.g, *n, cred_id, &ad, &cd, &sig, now, log);
                match checked {
                    Ok(Ok(code)) => {
                        log(&format!("issued a relay enrollment code to a {path:?} session after a fresh scan ({})", code.issued_by));
                        out.msg(&ServiceMsg::EnrollCode { code: crate::handshake::format_code(&code.code), path: Path::Relay, expires_at: code.expires_at_ms });
                    }
                    Ok(Err(reason)) => blocked(&mut out, reason),
                    Err(e) => {
                        log(&format!("closing the connection: the scan for a relay code was refused: {e}"));
                        out.msg(&ServiceMsg::Bye { reason: ByeReason::AuthFailed });
                        return ByeReason::AuthFailed;
                    }
                }
            }
            // Not built yet in this core: answered honestly rather than pretended.
            ViewerMsg::Quality { tier, percent, fps } => {
                // `viewer_messages` already checked that exactly one of tier/percent is set.
                let choice = match (tier, percent) {
                    (Some(t), _) => Choice::Tier(tier_name(*t)),
                    (None, Some(p)) => Choice::Custom { percent: *p, fps: fps.unwrap_or(30) },
                    (None, None) => Choice::Tier(DEFAULT_TIER),
                };
                let state = apply_quality(screen, choice);
                out.msg(&ServiceMsg::Quality(state));
            }
            ViewerMsg::Cursor { on } if screen.draws_cursor() => {
                screen.cursor(*on);
                out.msg(&ServiceMsg::Cursor { on: *on });
            }
            ViewerMsg::Cursor { .. } => blocked(&mut out, BlockedReason::Unsupported),
            ViewerMsg::Clipboard { .. } | ViewerMsg::ClipboardPull {} => match clipboard_decision(gate.control(out.g), out.g.capped, surface) {
                Err(reason) => blocked(&mut out, reason),
                Ok(()) if now.saturating_sub(last_clipboard) < CLIPBOARD_EVERY_MS || pull_since.is_some() => blocked(&mut out, BlockedReason::RateLimited),
                Ok(()) => {
                    last_clipboard = now;
                    if let ViewerMsg::Clipboard { text } = &msg {
                        // Only the length is logged, never the text (security design D6).
                        log(&format!("clipboard: {} characters pasted from the viewer", text.chars().count()));
                        screen.clipboard_set(text);
                    } else {
                        pull_since = Some(now);
                        screen.clipboard_pull();
                    }
                }
            },
            ViewerMsg::Privacy { on: false } => screen.privacy(false),
            ViewerMsg::Privacy { on: true } => match privacy_decision(gate.control(out.g), out.g.capped, surface) {
                Err(reason) => blocked(&mut out, reason),
                Ok(()) => {
                    log("privacy mode asked for");
                    gate.claim_privacy(out.g);
                    screen.privacy(true);
                }
            },
            ViewerMsg::Audio { on } if screen.has_audio() => {
                screen.audio(*on);
                turned.audio |= *on;
                // Only sound from now on: a backlog from before would only arrive late.
                audio_seen = on.then(|| screen.audio_last());
                log(&format!("sound turned {}", if *on { "on" } else { "off" }));
                out.msg(&ServiceMsg::Audio { on: *on });
            }
            ViewerMsg::Audio { .. } => blocked(&mut out, BlockedReason::Unsupported),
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
            ViewerMsg::Ack { seq } => pacer.ack(*seq),
            ViewerMsg::Keyframe {} => {
                pacer.keyframe_requested();
                screen.keyframe();
            }
            // Only ever the first message after a relay sign-in that asked for it (`relay_pipe`).
            ViewerMsg::Reclaim {} => {
                log("closing the viewer: reclaim inside a session");
                out.msg(&ServiceMsg::Bye { reason: ByeReason::Protocol });
                return ByeReason::Protocol;
            }
            ViewerMsg::Hello { .. } | ViewerMsg::Auth { .. } | ViewerMsg::EnrollBegin { .. } | ViewerMsg::EnrollFinish { .. } | ViewerMsg::Resume { .. } => {
                log("closing the viewer: handshake message inside a session");
                out.msg(&ServiceMsg::Bye { reason: ByeReason::Protocol });
                return ByeReason::Protocol;
            }
        }
    }
}

/// One sealed control frame of `g`'s connection, parsed.
pub fn open(g: &mut Grant, frame: &[u8]) -> Result<ViewerMsg, String> {
    if frame.len() > MAX_VIEWER_FRAME {
        return Err("frame too large".into());
    }
    let (kind, pt) = g.opener.open(frame)?;
    if kind != KIND_CONTROL {
        return Err("viewers only send control frames".into());
    }
    parse_viewer(&pt)
}
