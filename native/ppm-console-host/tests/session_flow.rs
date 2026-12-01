//! A session from the viewer's side, through the gatekeeper and the session loop, against a fake
//! screen that records what would reach the console.

#[allow(dead_code)] // Shared helper: each test file uses part of it.
mod viewer_side;

use p256::ecdsa::SigningKey;
use ppm_console_host::credential_store::CredentialStore;
use ppm_console_host::frame_link::{memory_pair, FrameLink, MemoryLink};
use ppm_console_host::gatekeeper::Gatekeeper;
use ppm_console_host::handshake::*;
use ppm_console_host::handshake_server::ServiceIdentity;
use ppm_console_host::input_approval::Approval;
use ppm_console_host::path_lockout::Lockouts;
use ppm_console_host::protocol;
use ppm_console_host::sealed_frame::{parse_plain_frame, KIND_CONTROL};
use ppm_console_host::service_messages::ByeReason;
use ppm_console_host::session_loop::{self, Screen, ScreenView};
use ppm_console_host::surface::SurfaceKind;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use viewer_side::*;

const RP: &str = "hien-pc.tail1234.ts.net";
const ORIGIN: &str = "https://hien-pc.tail1234.ts.net:8444";
const RELAY_RP: &str = "ppm.example.com";
const RELAY_ORIGIN: &str = "https://ppm.example.com";

struct FakeScreen {
    surface: Mutex<SurfaceKind>,
    inputs: Mutex<Vec<protocol::InputEvent>>,
    guarded: Mutex<Vec<bool>>,
    instance: Mutex<u64>,
    refused_target: Mutex<u64>,
    refused: Mutex<u64>,
}

impl Screen for FakeScreen {
    fn view(&self) -> ScreenView {
        let surface = *self.surface.lock().unwrap();
        ScreenView { surface, desktop: Some("Default".into()), surface_version: 1, frame: Some(Arc::new(vec![0xFF, 0xD8])), frame_seq: 1, width: 1920, height: 1080, instance: *self.instance.lock().unwrap(), refused: *self.refused.lock().unwrap(), refused_target: *self.refused_target.lock().unwrap(), refused_image: "taskmgr.exe".into() }
    }
    fn input(&self, ev: protocol::InputEvent, approval: Option<Approval>) {
        if !matches!(ev, protocol::InputEvent::ReleaseAll) {
            self.guarded.lock().unwrap().push(approval.is_some_and(|a| !a.confirmed));
        }
        self.inputs.lock().unwrap().push(ev);
    }
    fn sas(&self) -> Result<(), String> {
        Ok(())
    }
    fn streaming(&self, _on: bool) {}
}

impl FakeScreen {
    fn presses(&self) -> usize {
        self.inputs.lock().unwrap().iter().filter(|e| !matches!(e, protocol::InputEvent::ReleaseAll)).count()
    }
}

struct World {
    gate: Arc<Gatekeeper>,
    screen: Arc<FakeScreen>,
    stop: Arc<AtomicBool>,
    started: Instant,
}

impl World {
    fn new(surface: SurfaceKind) -> Self {
        let identity = ServiceIdentity { static_key: SigningKey::from_slice(&[9u8; 32]).unwrap(), direct_rp_id: RP.into(), direct_origin: ORIGIN.into(), machine_name: "HIEN-PC".into(), core_version: "1.0.0".into(), relay_enabled: true, allow_localhost_relay: false };
        let gate = Gatekeeper::new(identity, CredentialStore::default(), Lockouts::default(), None, Box::new(counter_random(5)));
        Self { gate: Arc::new(gate), screen: Arc::new(FakeScreen { surface: Mutex::new(surface), inputs: Mutex::new(vec![]), guarded: Mutex::new(vec![]), instance: Mutex::new(0), refused_target: Mutex::new(0), refused: Mutex::new(0) }), stop: Arc::new(AtomicBool::new(false)), started: Instant::now() }
    }

    fn now(&self) -> u64 {
        self.started.elapsed().as_millis() as u64 + 1_000
    }

    /// The service's half of one connection, on its own thread: handshake, then the session loop.
    fn serve(&self, mut link: MemoryLink, path: Path, node: Option<&str>) -> JoinHandle<Option<ByeReason>> {
        let (gate, screen, stop, started, node) = (self.gate.clone(), self.screen.clone(), self.stop.clone(), self.started, node.map(str::to_string));
        std::thread::spawn(move || {
            let clock = move || started.elapsed().as_millis() as u64 + 1_000;
            let log = |_: &str| {};
            let grant = gate.admit(&mut link, path, node.as_deref(), &clock, &log)?;
            let stopping = || stop.load(Ordering::SeqCst);
            Some(session_loop::run(&mut link, grant, &gate, &*screen, &clock, &stopping, &log))
        })
    }
}

/// The next control message of type `t`, skipping video frames and other messages.
fn next(link: &mut MemoryLink, v: &mut Viewer, t: &str) -> Value {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if let Some(f) = link.recv(Duration::from_millis(50)).unwrap() {
            let (kind, pt) = v.open_any(&f);
            if kind == KIND_CONTROL {
                let m: Value = serde_json::from_slice(&pt).unwrap();
                if m["t"] == t {
                    return m;
                }
            }
        }
    }
    panic!("no {t} within 5 s");
}

fn handshake(link: &mut MemoryLink, v: &mut Viewer) {
    link.send(&v.hello()).unwrap();
    let c = link.recv(Duration::from_secs(5)).unwrap().unwrap();
    v.on_challenge(&c).unwrap();
}

/// Enroll and open a session; returns the viewer's end of the link and the session message.
fn enroll(w: &World, path: Path, node: Option<&str>, seed: u8, auth: &Authenticator) -> (MemoryLink, Viewer, Value, JoinHandle<Option<ByeReason>>) {
    let code = w.gate.issue_code(path, w.now());
    let (mut mine, theirs) = memory_pair();
    let svc = w.serve(theirs, path, node);
    let mut v = Viewer::new(path, seed);
    handshake(&mut mine, &mut v);
    let th = v.th();
    let mut begin = json!({"t":"enroll-begin","codeProof":b64(&code_client_proof(&code_key(&code.code, &th), &th))});
    let (rp, origin) = if path == Path::Relay { (RELAY_RP, RELAY_ORIGIN) } else { (RP, ORIGIN) };
    if path == Path::Relay {
        begin["rpId"] = json!(rp);
        begin["origin"] = json!(origin);
    }
    mine.send(&v.seal(&begin)).unwrap();
    next(&mut mine, &mut v, "enroll-options");
    mine.send(&v.seal(&auth.register(&th, rp, origin))).unwrap();
    next(&mut mine, &mut v, "enrolled");
    let session = next(&mut mine, &mut v, "session");
    (mine, v, session, svc)
}

fn press() -> Value {
    json!({"t":"input","e":{"k":"pointer","x":0.5,"y":0.5,"button":"left","down":true}})
}

#[test]
fn a_session_is_view_only_until_control_is_turned_on() {
    let w = World::new(SurfaceKind::Login);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Direct, Some("nPHONE"), 1, &Authenticator::new(1));
    assert_eq!(session["control"], false);
    assert_eq!(session["capped"], false);
    link.send(&v.seal(&press())).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "view-only");
    link.send(&v.seal(&json!({"t":"input","e":{"k":"key","code":"KeyA","down":false}}))).unwrap();
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "control")["enabled"], true);
    assert_eq!(w.screen.presses(), 1, "only the key-up got through while view-only");
    link.send(&v.seal(&press())).unwrap();
    link.send(&v.seal(&json!({"t":"ping","n":3}))).unwrap();
    next(&mut link, &mut v, "pong");
    assert_eq!(w.screen.presses(), 2, "with control on, the press reaches the console");
}

/// Ask for a confirmation and sign it, as a relay viewer does before acting on a sensitive surface.
fn confirm(link: &mut MemoryLink, v: &mut Viewer, auth: &mut Authenticator, session: &Value) -> Value {
    link.send(&v.seal(&json!({"t":"confirm-begin"}))).unwrap();
    let c = next(link, v, "confirm-challenge");
    let byte = match c["surface"].as_str().unwrap() { "login" => 1, "lock" => 2, "uac" => 3, "elevated" => 5, "secure" => 6, other => panic!("{other}") };
    let sid: [u8; 16] = unb64(session["sessionId"].as_str().unwrap()).try_into().unwrap();
    let nonce: [u8; 32] = unb64(c["nonce"].as_str().unwrap()).try_into().unwrap();
    let n = c["n"].as_u64().unwrap() as u32;
    let mut a = auth.assert_challenge(&confirm_challenge(&v.th(), &sid, byte, n, &nonce), RELAY_RP, RELAY_ORIGIN);
    a["t"] = json!("confirm");
    a["n"] = json!(n);
    link.send(&v.seal(&a)).unwrap();
    next(link, v, "confirmed")
}

#[test]
fn the_relay_clicks_uac_only_within_a_fresh_confirmation() {
    let w = World::new(SurfaceKind::Uac);
    let mut auth = Authenticator::new(2);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Relay, None, 2, &auth);
    assert_eq!((session["capped"].as_bool(), session["caps"]["confirm"].as_bool()), (Some(false), Some(true)));
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    link.send(&v.seal(&press())).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "needs-confirm");
    assert_eq!(w.screen.presses(), 0);
    let ok = confirm(&mut link, &mut v, &mut auth, &session);
    assert_eq!(ok["surface"], "uac");
    link.send(&v.seal(&press())).unwrap();
    link.send(&v.seal(&json!({"t":"ping","n":1}))).unwrap();
    next(&mut link, &mut v, "pong");
    assert_eq!(w.screen.presses(), 1, "inside the window the UAC prompt is clicked");
    // The console moves on to an elevated window: that needs its own confirmation.
    *w.screen.surface.lock().unwrap() = SurfaceKind::Elevated;
    std::thread::sleep(Duration::from_millis(60));
    link.send(&v.seal(&press())).unwrap();
    let b = next(&mut link, &mut v, "blocked");
    assert_eq!((b["reason"].as_str(), b["surface"].as_str()), (Some("needs-confirm"), Some("elevated")));
    assert_eq!(confirm(&mut link, &mut v, &mut auth, &session)["surface"], "elevated");
    link.send(&v.seal(&press())).unwrap();
    link.send(&v.seal(&json!({"t":"ping","n":2}))).unwrap();
    next(&mut link, &mut v, "pong");
    assert_eq!(w.screen.presses(), 2);
    assert_eq!(*w.screen.guarded.lock().unwrap(), vec![false, false], "inside a confirmation the click is not guarded");
}

#[test]
fn relay_input_on_the_normal_desktop_goes_guarded_and_direct_input_does_not() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, _s, _svc) = enroll(&w, Path::Relay, None, 12, &Authenticator::new(12));
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    link.send(&v.seal(&press())).unwrap();
    link.send(&v.seal(&json!({"t":"ping","n":1}))).unwrap();
    next(&mut link, &mut v, "pong");
    assert_eq!(*w.screen.guarded.lock().unwrap(), vec![true], "the worker must check what the click lands on");
    let w2 = World::new(SurfaceKind::None);
    let (mut l2, mut v2, _s2, _svc2) = enroll(&w2, Path::Direct, Some("nPHONE"), 13, &Authenticator::new(13));
    l2.send(&v2.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut l2, &mut v2, "control");
    l2.send(&v2.seal(&press())).unwrap();
    l2.send(&v2.seal(&json!({"t":"ping","n":1}))).unwrap();
    next(&mut l2, &mut v2, "pong");
    assert_eq!(*w2.screen.guarded.lock().unwrap(), vec![false]);
}

#[test]
fn on_the_normal_desktop_the_relay_confirms_elevated_and_then_stops_guarding() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(14);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Relay, None, 14, &auth);
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    // A click on a covered admin window (process 4242) was refused: the viewer confirms, and the
    // surface it gets is elevated even though the desktop shows.
    link.send(&v.seal(&json!({"t":"confirm-begin"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "unsupported", "nothing was refused yet, nothing to confirm");
    *w.screen.refused_target.lock().unwrap() = 4242;
    *w.screen.refused.lock().unwrap() += 1;
    assert_eq!(next(&mut link, &mut v, "blocked")["surface"], "elevated", "the refused click is told");
    let ok = confirm(&mut link, &mut v, &mut auth, &session);
    assert_eq!(ok["surface"], "elevated");
    link.send(&v.seal(&press())).unwrap();
    *w.screen.instance.lock().unwrap() = 4242;
    *w.screen.surface.lock().unwrap() = SurfaceKind::Elevated;
    std::thread::sleep(Duration::from_millis(60));
    link.send(&v.seal(&press())).unwrap();
    link.send(&v.seal(&json!({"t":"ping","n":1}))).unwrap();
    next(&mut link, &mut v, "pong");
    assert_eq!(*w.screen.guarded.lock().unwrap(), vec![false, false], "inside the confirmation, on and off the admin window");
}

#[test]
fn a_forged_confirmation_ends_the_relay_session() {
    let w = World::new(SurfaceKind::Lock);
    let mut auth = Authenticator::new(10);
    let (mut link, mut v, _session, svc) = enroll(&w, Path::Relay, None, 10, &auth);
    link.send(&v.seal(&json!({"t":"confirm-begin"}))).unwrap();
    let c = next(&mut link, &mut v, "confirm-challenge");
    // Signed over the plain auth challenge instead of the confirmation challenge.
    let mut a = auth.assert(&v.th(), RELAY_RP, RELAY_ORIGIN);
    a["t"] = json!("confirm");
    a["n"] = c["n"].clone();
    link.send(&v.seal(&a)).unwrap();
    assert_eq!(next(&mut link, &mut v, "bye")["reason"], "auth-failed");
    assert_eq!(svc.join().unwrap(), Some(ByeReason::AuthFailed));
}

#[test]
fn the_direct_port_needs_no_confirmation() {
    let w = World::new(SurfaceKind::Uac);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Direct, Some("nPHONE"), 11, &Authenticator::new(11));
    assert_eq!(session["caps"]["confirm"], false);
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    link.send(&v.seal(&press())).unwrap();
    link.send(&v.seal(&json!({"t":"ping","n":1}))).unwrap();
    next(&mut link, &mut v, "pong");
    assert_eq!(w.screen.presses(), 1);
}

#[test]
fn a_newer_sign_in_replaces_the_open_session() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(3);
    let (mut first, mut v1, _, svc1) = enroll(&w, Path::Direct, Some("nPHONE"), 3, &auth);
    let (mut second, theirs) = memory_pair();
    let _svc2 = w.serve(theirs, Path::Direct, Some("nLAPTOP"));
    let mut v2 = Viewer::new(Path::Direct, 4);
    second.send(&v2.hello()).unwrap();
    let c: Value = serde_json::from_str(parse_plain_frame(&second.recv(Duration::from_secs(5)).unwrap().unwrap()).unwrap()).unwrap();
    assert_eq!(c["active"], true, "the challenge says a session is open");
    let challenge = ppm_console_host::sealed_frame::plain_frame(&c.to_string()).unwrap();
    v2.on_challenge(&challenge).unwrap();
    second.send(&v2.seal(&auth.assert(&v2.th(), RP, ORIGIN))).unwrap();
    next(&mut second, &mut v2, "session");
    assert_eq!(next(&mut first, &mut v1, "bye")["reason"], "replaced");
    assert_eq!(svc1.join().unwrap(), Some(ByeReason::Replaced));
}

/// Open a session from `nPHONE`, drop the connection, then present its ticket from `node`.
fn drop_and_resume(node: &str, seed: u8) -> (Value, MemoryLink, Viewer, JoinHandle<Option<ByeReason>>) {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, session, svc) = enroll(&w, Path::Direct, Some("nPHONE"), seed, &Authenticator::new(seed));
    let ticket = next(&mut link, &mut v, "resume-ticket");
    drop(link);
    assert_eq!(svc.join().unwrap(), Some(ByeReason::Closed));
    let (mut mine, theirs) = memory_pair();
    let svc = w.serve(theirs, Path::Direct, Some(node));
    let mut v = Viewer::new(Path::Direct, seed + 100);
    handshake(&mut mine, &mut v);
    let secret: [u8; 32] = unb64(ticket["secret"].as_str().unwrap()).try_into().unwrap();
    let proof = resume_proof(&secret, &v.th());
    mine.send(&v.seal(&json!({"t":"resume","ticketId":ticket["ticketId"],"proof":b64(&proof)}))).unwrap();
    // The service thread holds its own handles to the gatekeeper and screen, so `w` may go.
    (session, mine, v, svc)
}

#[test]
fn a_dropped_session_resumes_with_its_ticket_from_the_same_device() {
    let (session, mut link, mut v, _svc) = drop_and_resume("nPHONE", 5);
    assert_eq!(next(&mut link, &mut v, "session")["sessionId"], session["sessionId"]);
}

#[test]
fn a_ticket_presented_from_another_device_is_refused_and_used_up() {
    let (_session, _link, _v, svc) = drop_and_resume("nLAPTOP", 6);
    assert_eq!(svc.join().unwrap(), None, "another device may not take it over");
}

#[test]
fn a_direct_session_can_hand_out_a_relay_code_that_works_once() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, _, _svc) = enroll(&w, Path::Direct, Some("nPHONE"), 8, &Authenticator::new(8));
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    let issued = next(&mut link, &mut v, "enroll-code");
    assert_eq!(issued["path"], "relay");
    let code = normalize_code(issued["code"].as_str().unwrap()).unwrap();
    let (mut r, theirs) = memory_pair();
    let _svc = w.serve(theirs, Path::Relay, None);
    let mut rv = Viewer::new(Path::Relay, 9);
    handshake(&mut r, &mut rv);
    let th = rv.th();
    let begin = json!({"t":"enroll-begin","codeProof":b64(&code_client_proof(&code_key(&code, &th), &th)),"rpId":RELAY_RP,"origin":RELAY_ORIGIN});
    r.send(&rv.seal(&begin)).unwrap();
    next(&mut r, &mut rv, "enroll-options");
}
