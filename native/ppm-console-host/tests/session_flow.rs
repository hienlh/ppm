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
use ppm_console_host::sealed_frame::{parse_plain_frame, KIND_CONTROL, KIND_VIDEO};
use ppm_console_host::service_messages::ByeReason;
use ppm_console_host::session_loop::{self, Screen, ScreenView};
use ppm_console_host::surface::SurfaceKind;
use ppm_console_host::displays::DisplayInfo;
use ppm_console_host::media_header::VideoCodec;
use ppm_console_host::video_feed::{Pending, VideoFeed, VideoUnit};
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
const TUNNEL_RP: &str = "console.example.com";
const TUNNEL_ORIGIN: &str = "https://console.example.com";

fn tunnel_door(full: bool) -> ppm_console_host::handshake_server::TunnelDoor {
    ppm_console_host::handshake_server::TunnelDoor { rp_id: TUNNEL_RP.into(), origin: TUNNEL_ORIGIN.into(), full, ppm_origins: vec![RELAY_ORIGIN.into()] }
}

struct FakeScreen {
    surface: Mutex<SurfaceKind>,
    inputs: Mutex<Vec<protocol::InputEvent>>,
    guarded: Mutex<Vec<bool>>,
    instance: Mutex<u64>,
    refused_target: Mutex<u64>,
    refused: Mutex<u64>,
    feed: Mutex<VideoFeed>,
    keyframes: Mutex<u32>,
    quality: Mutex<Vec<(f64, u32)>>,
    displays: Mutex<Vec<DisplayInfo>>,
    display: Mutex<usize>,
    cursor: Mutex<Vec<bool>>,
    clipboard: Mutex<Option<String>>,
    clipboard_reply: Mutex<Option<Option<String>>>,
    privacy: Mutex<(bool, u64)>,
    /// Every `audio`, `privacy` and `streaming` call, in order.
    audio_calls: Mutex<Vec<bool>>,
    privacy_calls: Mutex<Vec<bool>>,
    streaming_calls: Mutex<Vec<bool>>,
    audio: Mutex<ppm_console_host::audio_feed::AudioFeed>,
    /// Ctrl+Alt+Del and other one-off actions sent to the console, in order.
    actions: Mutex<Vec<&'static str>>,
}

impl Screen for FakeScreen {
    fn view(&self) -> ScreenView {
        let surface = *self.surface.lock().unwrap();
        let (privacy, privacy_version) = *self.privacy.lock().unwrap();
        ScreenView { surface, desktop: Some("Default".into()), surface_version: 1, video_seq: self.feed.lock().unwrap().last(), encoder: "fake".into(), displays: self.displays.lock().unwrap().clone(), display: *self.display.lock().unwrap(), width: 1920, height: 1080, instance: *self.instance.lock().unwrap(), refused: *self.refused.lock().unwrap(), refused_target: *self.refused_target.lock().unwrap(), refused_image: "taskmgr.exe".into(), privacy, privacy_version }
    }
    fn input(&self, ev: protocol::InputEvent, approval: Option<Approval>) {
        if !matches!(ev, protocol::InputEvent::ReleaseAll) {
            self.guarded.lock().unwrap().push(approval.is_some_and(|a| !a.confirmed));
        }
        self.inputs.lock().unwrap().push(ev);
    }
    fn sas(&self) -> Result<(), String> {
        self.actions.lock().unwrap().push("sas");
        Ok(())
    }
    fn can_lock_console(&self) -> bool {
        true
    }
    fn lock_console(&self) {
        self.actions.lock().unwrap().push("lock");
    }
    /// Like a real encoder, starting to stream begins with a key frame.
    fn streaming(&self, on: bool) {
        self.streaming_calls.lock().unwrap().push(on);
        if on {
            self.push(true);
        }
    }
    fn video_since(&self, seen: u64) -> Pending {
        self.feed.lock().unwrap().since(seen)
    }
    /// The fake encoder answers a key frame request with one at once.
    fn keyframe(&self) {
        *self.keyframes.lock().unwrap() += 1;
        self.push(true);
    }
    fn quality(&self, ratio: f64, fps: u32) {
        self.quality.lock().unwrap().push((ratio, fps));
    }
    fn codecs(&self) -> Vec<&'static str> {
        vec!["h264", "jpeg"]
    }
    fn draws_cursor(&self) -> bool {
        true
    }
    fn cursor(&self, on: bool) {
        self.cursor.lock().unwrap().push(on);
    }
    fn has_audio(&self) -> bool {
        true
    }
    fn audio(&self, on: bool) {
        self.audio_calls.lock().unwrap().push(on);
    }
    fn audio_last(&self) -> u64 {
        self.audio.lock().unwrap().last()
    }
    fn audio_since(&self, seen: u64) -> Vec<(u64, Vec<u8>)> {
        self.audio.lock().unwrap().since(seen)
    }
    /// Like the worker, which answers every privacy command with the state it ended in.
    fn privacy(&self, on: bool) {
        self.privacy_calls.lock().unwrap().push(on);
        let mut p = self.privacy.lock().unwrap();
        *p = (on, p.1 + 1);
    }
    fn clipboard_set(&self, text: &str) {
        *self.clipboard.lock().unwrap() = Some(text.to_string());
    }
    /// Like the worker, which answers each read with what the clipboard holds.
    fn clipboard_pull(&self) {
        let now = self.clipboard.lock().unwrap().clone();
        *self.clipboard_reply.lock().unwrap() = Some(now);
    }
    fn clipboard_reply(&self) -> Option<Option<String>> {
        self.clipboard_reply.lock().unwrap().take()
    }
    /// Like the worker: switches at once and starts the new display on a key frame.
    fn select_display(&self, id: &str) -> bool {
        let list = self.displays.lock().unwrap().clone();
        match list.iter().position(|d| d.id == id) {
            Some(i) => {
                *self.display.lock().unwrap() = i;
                self.push(true);
                true
            }
            None => false,
        }
    }
}

impl FakeScreen {
    fn push(&self, key: bool) {
        self.feed.lock().unwrap().push(VideoUnit { codec: VideoCodec::H264, key, width: 1920, height: 1080, data: vec![0, 0, 0, 1, if key { 0x65 } else { 0x41 }] });
    }

    fn presses(&self) -> usize {
        self.inputs.lock().unwrap().iter().filter(|e| !matches!(e, protocol::InputEvent::ReleaseAll)).count()
    }
}

struct World {
    gate: Arc<Gatekeeper>,
    screen: Arc<FakeScreen>,
    stop: Arc<AtomicBool>,
    started: Instant,
    /// Every line the service logged, in order.
    logs: Arc<Mutex<Vec<String>>>,
    /// Milliseconds added to the service's clock, to step past a lifetime without waiting.
    skew: Arc<std::sync::atomic::AtomicU64>,
}

impl World {
    fn new(surface: SurfaceKind) -> Self {
        let identity = ServiceIdentity { static_key: SigningKey::from_slice(&[9u8; 32]).unwrap(), direct_rp_id: RP.into(), direct_origin: ORIGIN.into(), machine_name: "HIEN-PC".into(), core_version: "1.0.0".into(), relay_enabled: true, allow_localhost_relay: false, tunnel: Some(tunnel_door(false)) };
        let gate = Gatekeeper::new(identity, CredentialStore::default(), Lockouts::default(), None, Box::new(counter_random(5)));
        Self { gate: Arc::new(gate), screen: Arc::new(FakeScreen { surface: Mutex::new(surface), inputs: Mutex::new(vec![]), guarded: Mutex::new(vec![]), instance: Mutex::new(0), refused_target: Mutex::new(0), refused: Mutex::new(0), feed: Mutex::new(VideoFeed::default()), keyframes: Mutex::new(0), quality: Mutex::new(vec![]), displays: Mutex::new(vec![]), display: Mutex::new(0), cursor: Mutex::new(vec![]), clipboard: Mutex::new(None), clipboard_reply: Mutex::new(None), privacy: Mutex::new((false, 0)), audio_calls: Mutex::new(vec![]), privacy_calls: Mutex::new(vec![]), streaming_calls: Mutex::new(vec![]), audio: Mutex::new(Default::default()), actions: Mutex::new(vec![]) }), stop: Arc::new(AtomicBool::new(false)), started: Instant::now(), logs: Arc::new(Mutex::new(vec![])), skew: Arc::new(std::sync::atomic::AtomicU64::new(0)) }
    }

    fn now(&self) -> u64 {
        self.started.elapsed().as_millis() as u64 + 1_000 + self.skew.load(Ordering::SeqCst)
    }

    /// The service's half of one connection, on its own thread: handshake, then the session loop.
    fn serve(&self, mut link: MemoryLink, path: Path, node: Option<&str>) -> JoinHandle<Option<ByeReason>> {
        let (gate, screen, stop, started, node, logs, skew) = (self.gate.clone(), self.screen.clone(), self.stop.clone(), self.started, node.map(str::to_string), self.logs.clone(), self.skew.clone());
        std::thread::spawn(move || {
            let clock = move || started.elapsed().as_millis() as u64 + 1_000 + skew.load(Ordering::SeqCst);
            let log = |l: &str| logs.lock().unwrap().push(l.to_string());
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
    let (rp, origin) = match path {
        Path::Relay => (RELAY_RP, RELAY_ORIGIN),
        Path::Tunnel => (TUNNEL_RP, TUNNEL_ORIGIN),
        Path::Direct => (RP, ORIGIN),
    };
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

/// Enrolling a passkey writes a line of its own, with the device name the viewer gave: a passkey
/// nobody recognises is how a viewer that read a code shows itself.
#[test]
fn enrolling_a_passkey_is_logged_with_its_device_name() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(40);
    let code = w.gate.issue_code(Path::Relay, w.now());
    let (mut mine, theirs) = memory_pair();
    let _svc = w.serve(theirs, Path::Relay, None);
    let mut v = Viewer::new(Path::Relay, 40);
    handshake(&mut mine, &mut v);
    let th = v.th();
    mine.send(&v.seal(&json!({"t":"enroll-begin","codeProof":b64(&code_client_proof(&code_key(&code.code, &th), &th)),"rpId":RELAY_RP,"origin":RELAY_ORIGIN}))).unwrap();
    next(&mut mine, &mut v, "enroll-options");
    let mut reg = auth.register(&th, RELAY_RP, RELAY_ORIGIN);
    reg["name"] = json!("Test phone");
    mine.send(&v.seal(&reg)).unwrap();
    next(&mut mine, &mut v, "enrolled");
    next(&mut mine, &mut v, "session");
    let logs = w.logs.lock().unwrap().clone();
    assert!(logs.iter().any(|l| l.starts_with("Relay passkey enrolled: ") && l.ends_with("(Test phone) with a code from an administrator (admin pipe)")), "{logs:?}");
    // Signing in again with it is not a new enrollment.
    let (mut l2, theirs) = memory_pair();
    let _svc2 = w.serve(theirs, Path::Relay, None);
    let mut v2 = Viewer::new(Path::Relay, 41);
    handshake(&mut l2, &mut v2);
    l2.send(&v2.seal(&auth.assert(&v2.th(), RELAY_RP, RELAY_ORIGIN))).unwrap();
    next(&mut l2, &mut v2, "session");
    assert_eq!(w.logs.lock().unwrap().iter().filter(|l| l.contains("passkey enrolled")).count(), 1);
}

/// Removing a passkey ends the session it opened, and it never signs in again; a sign-in with a
/// passkey is recorded as its last use.
#[test]
fn a_removed_passkey_loses_its_session_and_never_signs_in_again() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(45);
    let (_l1, _v1, _s1, svc1) = enroll(&w, Path::Relay, None, 45, &auth);
    assert_eq!(w.gate.passkeys()[0].last_used_at, None, "not used since enrolling");
    drop(_l1);
    svc1.join().unwrap();
    // Sign in again: that is a use.
    let sign_in = |auth: &mut Authenticator, seed: u8| {
        let (mut l, theirs) = memory_pair();
        let svc = w.serve(theirs, Path::Relay, None);
        let mut v = Viewer::new(Path::Relay, seed);
        handshake(&mut l, &mut v);
        l.send(&v.seal(&auth.assert(&v.th(), RELAY_RP, RELAY_ORIGIN))).unwrap();
        (l, v, svc)
    };
    let (mut l, mut v, svc) = sign_in(&mut auth, 46);
    next(&mut l, &mut v, "session");
    let listed = w.gate.passkeys();
    assert!(listed[0].last_used_at.is_some());
    let (removed, ended) = w.gate.remove_passkey(&listed[0].id, &|_| {}).unwrap();
    assert_eq!((removed.path, ended), (Path::Relay, true));
    assert_eq!(next(&mut l, &mut v, "bye")["reason"], "replaced", "its open session ends");
    assert_eq!(svc.join().unwrap(), Some(ByeReason::Replaced));
    assert!(w.gate.passkeys().is_empty());
    let (mut l2, mut v2, svc2) = sign_in(&mut auth, 47);
    assert_eq!(next(&mut l2, &mut v2, "bye")["reason"], "auth-unknown-credential", "a removed passkey signs in nowhere");
    assert_eq!(svc2.join().unwrap(), None);
}

/// Ctrl+Alt+Del from the normal desktop reaches the console, as the real keys would (Windows shows
/// its security screen); a capped session is told it needs full rights.
#[test]
fn ctrl_alt_del_works_from_the_desktop_with_full_rights_only() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, _s, svc) = enroll(&w, Path::Relay, None, 50, &Authenticator::new(50));
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    link.send(&v.seal(&json!({"t":"sas"}))).unwrap();
    link.send(&v.seal(&json!({"t":"ping","n":1}))).unwrap();
    next(&mut link, &mut v, "pong");
    assert_eq!(*w.screen.actions.lock().unwrap(), vec!["sas"]);
    drop(link);
    svc.join().unwrap();
    let (mut t, mut tv, _ts, _tsvc) = enroll(&w, Path::Tunnel, None, 51, &Authenticator::new(51));
    t.send(&tv.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut t, &mut tv, "control");
    t.send(&tv.seal(&json!({"t":"sas"}))).unwrap();
    assert_eq!(next(&mut t, &mut tv, "blocked")["reason"], "needs-direct");
    assert_eq!(w.screen.actions.lock().unwrap().len(), 1, "nothing more reached the console");
}

/// `lock` locks the console from the normal desktop on the direct path and the relay, says so in
/// `caps.lock`, and is refused where it means nothing (already locked) and on a capped session.
#[test]
fn lock_locks_the_console_with_full_rights_from_the_desktop() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, session, svc) = enroll(&w, Path::Relay, None, 52, &Authenticator::new(52));
    assert_eq!(session["caps"]["lock"], true);
    link.send(&v.seal(&json!({"t":"lock"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "view-only", "control first");
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    link.send(&v.seal(&json!({"t":"lock"}))).unwrap();
    link.send(&v.seal(&json!({"t":"ping","n":1}))).unwrap();
    next(&mut link, &mut v, "pong");
    assert_eq!(*w.screen.actions.lock().unwrap(), vec!["lock"]);
    *w.screen.surface.lock().unwrap() = SurfaceKind::Lock;
    std::thread::sleep(Duration::from_millis(60));
    link.send(&v.seal(&json!({"t":"lock"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "not-desktop", "already locked");
    drop(link);
    svc.join().unwrap();

    *w.screen.surface.lock().unwrap() = SurfaceKind::None;
    let (mut t, mut tv, _ts, _tsvc) = enroll(&w, Path::Tunnel, None, 53, &Authenticator::new(53));
    t.send(&tv.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut t, &mut tv, "control");
    t.send(&tv.seal(&json!({"t":"lock"}))).unwrap();
    assert_eq!(next(&mut t, &mut tv, "blocked")["reason"], "needs-direct");
    assert_eq!(w.screen.actions.lock().unwrap().len(), 1, "nothing more reached the console");
}

/// The session message names the passkey that opened it by the same short id the admin list and
/// the log show, on enrollment and on a later sign-in.
#[test]
fn the_session_names_its_passkey_by_its_short_id() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(48);
    let (link, _v, session, svc) = enroll(&w, Path::Relay, None, 48, &auth);
    let short = w.gate.passkeys()[0].id.clone();
    assert_eq!(short.len(), 8);
    assert_eq!(session["passkeyId"].as_str(), Some(short.as_str()));
    drop(link);
    svc.join().unwrap();
    let (mut l, theirs) = memory_pair();
    let _svc = w.serve(theirs, Path::Relay, None);
    let mut v = Viewer::new(Path::Relay, 49);
    handshake(&mut l, &mut v);
    l.send(&v.seal(&auth.assert(&v.th(), RELAY_RP, RELAY_ORIGIN))).unwrap();
    assert_eq!(next(&mut l, &mut v, "session")["passkeyId"].as_str(), Some(short.as_str()));
}

/// `status` counts the passkeys enrolled on each door.
#[test]
fn the_overview_counts_passkeys_per_door() {
    let w = World::new(SurfaceKind::None);
    assert_eq!(w.gate.overview(w.now()).passkeys, [0, 0, 0]);
    let (_l1, _v1, _s1, _svc1) = enroll(&w, Path::Direct, Some("nPHONE"), 42, &Authenticator::new(42));
    let (_l2, _v2, _s2, _svc2) = enroll(&w, Path::Relay, None, 43, &Authenticator::new(43));
    let (_l3, _v3, _s3, _svc3) = enroll(&w, Path::Relay, None, 44, &Authenticator::new(44));
    assert_eq!(w.gate.overview(w.now()).passkeys, [1, 2, 0]);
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

/// The owner's decision (security design D18.4): the relay has the direct path's rights. It clicks
/// UAC and admin windows, and sends Ctrl+Alt+Del from the lock screen; the session says it is not
/// capped, and there is nothing to confirm.
#[test]
fn the_relay_acts_on_uac_admin_windows_and_the_lock_screen_like_the_direct_path() {
    let w = World::new(SurfaceKind::Uac);
    let auth = Authenticator::new(2);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Relay, None, 2, &auth);
    assert_eq!((session["capped"].as_bool(), session["caps"]["confirm"].as_bool()), (Some(false), Some(false)));
    let (codec, flags, _, _) = next_video(&mut link, &mut v);
    assert_eq!((codec, flags & 0x01), (2, 0x01), "the UAC prompt is seen");
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    link.send(&v.seal(&press())).unwrap();
    *w.screen.surface.lock().unwrap() = SurfaceKind::Elevated;
    std::thread::sleep(Duration::from_millis(60));
    link.send(&v.seal(&press())).unwrap();
    *w.screen.surface.lock().unwrap() = SurfaceKind::Lock;
    std::thread::sleep(Duration::from_millis(60));
    link.send(&v.seal(&json!({"t":"sas"}))).unwrap();
    link.send(&v.seal(&json!({"t":"ping","n":1}))).unwrap();
    // Nothing is blocked: the first message back is the pong (pictures and surface reports aside).
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < end, "no pong");
        let Some(f) = link.recv(Duration::from_millis(50)).unwrap() else { continue };
        let (kind, pt) = v.open_any(&f);
        if kind != KIND_CONTROL {
            continue;
        }
        let m: Value = serde_json::from_slice(&pt).unwrap();
        match m["t"].as_str() {
            Some("pong") => break,
            Some("blocked") => panic!("the relay was blocked: {m}"),
            _ => {}
        }
    }
    assert_eq!(w.screen.presses(), 2, "both presses reached the console, on UAC and on the admin window");
}

#[test]
fn relay_and_direct_input_both_go_unguarded() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, _s, _svc) = enroll(&w, Path::Relay, None, 12, &Authenticator::new(12));
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    link.send(&v.seal(&press())).unwrap();
    link.send(&v.seal(&json!({"t":"ping","n":1}))).unwrap();
    next(&mut link, &mut v, "pong");
    assert_eq!(*w.screen.guarded.lock().unwrap(), vec![false], "full rights: nothing for the worker to check");
    let w2 = World::new(SurfaceKind::None);
    let (mut l2, mut v2, _s2, _svc2) = enroll(&w2, Path::Direct, Some("nPHONE"), 13, &Authenticator::new(13));
    l2.send(&v2.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut l2, &mut v2, "control");
    l2.send(&v2.seal(&press())).unwrap();
    l2.send(&v2.seal(&json!({"t":"ping","n":1}))).unwrap();
    next(&mut l2, &mut v2, "pong");
    assert_eq!(*w2.screen.guarded.lock().unwrap(), vec![false]);
}

/// Tunnel input on the normal desktop goes guarded: the worker checks what the click lands on.
#[test]
fn tunnel_input_on_the_normal_desktop_goes_guarded() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, _s, _svc) = enroll(&w, Path::Tunnel, None, 32, &Authenticator::new(32));
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    link.send(&v.seal(&press())).unwrap();
    link.send(&v.seal(&json!({"t":"ping","n":1}))).unwrap();
    next(&mut link, &mut v, "pong");
    assert_eq!(*w.screen.guarded.lock().unwrap(), vec![true], "the worker must check what the click lands on");
}

/// On the normal desktop, the worker refuses a capped session's click that lands on an admin
/// window; the viewer is told it is the direct path's job, and nothing opens it.
#[test]
fn a_tunnel_click_refused_on_an_admin_window_is_the_direct_paths_job() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, _session, _svc) = enroll(&w, Path::Tunnel, None, 14, &Authenticator::new(14));
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    *w.screen.refused_target.lock().unwrap() = 4242;
    *w.screen.refused.lock().unwrap() += 1;
    let b = next(&mut link, &mut v, "blocked");
    assert_eq!((b["reason"].as_str(), b["surface"].as_str()), (Some("needs-direct"), Some("elevated")));
    link.send(&v.seal(&json!({"t":"confirm-begin"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "needs-direct");
}

/// A `confirm` the service never asked for (there is nothing to confirm on the relay now) is a
/// forged or broken viewer: the session ends as a failed sign-in.
#[test]
fn a_confirmation_nobody_asked_for_ends_the_relay_session() {
    let w = World::new(SurfaceKind::Lock);
    let mut auth = Authenticator::new(10);
    let (mut link, mut v, _session, svc) = enroll(&w, Path::Relay, None, 10, &auth);
    let mut a = auth.assert(&v.th(), RELAY_RP, RELAY_ORIGIN);
    a["t"] = json!("confirm");
    a["n"] = json!(1);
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

#[test]
fn a_direct_session_can_invite_another_tailscale_device_without_admin() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, _, _svc) = enroll(&w, Path::Direct, Some("nPHONE"), 81, &Authenticator::new(81));
    link.send(&v.seal(&json!({"t":"enroll-code-request","path":"direct"}))).unwrap();
    let issued = next(&mut link, &mut v, "enroll-code");
    assert_eq!(issued["path"], "direct");
    let code = normalize_code(issued["code"].as_str().unwrap()).unwrap();
    let (mut r, theirs) = memory_pair();
    let _svc = w.serve(theirs, Path::Direct, Some("nLAPTOP"));
    let mut rv = Viewer::new(Path::Direct, 82);
    handshake(&mut r, &mut rv);
    let th = rv.th();
    r.send(&rv.seal(&json!({"t":"enroll-begin","codeProof":b64(&code_client_proof(&code_key(&code, &th), &th))}))).unwrap();
    next(&mut r, &mut rv, "enroll-options");
}

#[test]
fn a_relay_session_cannot_issue_a_direct_or_tunnel_code() {
    for target in ["direct", "tunnel"] {
        let w = World::new(SurfaceKind::None);
        let (mut link, mut v, _, _svc) = enroll(&w, Path::Relay, None, 83, &Authenticator::new(83));
        link.send(&v.seal(&json!({"t":"enroll-code-request","path":target}))).unwrap();
        assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "needs-direct");
    }
}

/// The scan a relay session answers before it is given a code: an assertion by `auth` over the
/// challenge in `challenge`, retagged as `enroll-code-confirm`.
fn code_scan(auth: &mut Authenticator, v: &Viewer, session: &Value, challenge: &Value) -> Value {
    let sid: [u8; 16] = unb64(session["sessionId"].as_str().unwrap()).try_into().unwrap();
    let nonce: [u8; 32] = unb64(challenge["nonce"].as_str().unwrap()).try_into().unwrap();
    let n = challenge["n"].as_u64().unwrap() as u32;
    let mut a = auth.assert_challenge(&enroll_code_challenge(&v.th(), &sid, n, &nonce), RELAY_RP, RELAY_ORIGIN);
    a["t"] = json!("enroll-code-confirm");
    a["n"] = json!(n);
    a
}

/// Ask for a relay code on a relay session, scan again, and return the `enroll-code` answer.
fn relay_code(link: &mut MemoryLink, v: &mut Viewer, auth: &mut Authenticator, session: &Value) -> Value {
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    let challenge = next(link, v, "enroll-code-challenge");
    let scan = code_scan(auth, v, session, &challenge);
    link.send(&v.seal(&scan)).unwrap();
    next(link, v, "enroll-code")
}

/// A relay session has full rights, so it may let a second device in through PPM, after a fresh
/// scan; the log then says which passkey let which passkey in.
#[test]
fn a_relay_session_hands_out_a_relay_code_and_the_log_names_who_let_whom_in() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(60);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Relay, None, 60, &auth);
    assert_eq!(session["caps"]["enrollCode"], true, "offered on the relay");
    let issued = relay_code(&mut link, &mut v, &mut auth, &session);
    assert_eq!(issued["path"], "relay");
    let code = normalize_code(issued["code"].as_str().unwrap()).unwrap();
    let first = session["passkeyId"].as_str().unwrap().to_string();

    // The second device enrolls with it, on the relay, under its own name.
    let (mut r, theirs) = memory_pair();
    let _svc2 = w.serve(theirs, Path::Relay, None);
    let mut rv = Viewer::new(Path::Relay, 61);
    handshake(&mut r, &mut rv);
    let th = rv.th();
    r.send(&rv.seal(&json!({"t":"enroll-begin","codeProof":b64(&code_client_proof(&code_key(&code, &th), &th)),"rpId":RELAY_RP,"origin":RELAY_ORIGIN}))).unwrap();
    next(&mut r, &mut rv, "enroll-options");
    let mut reg = Authenticator::new(61).register(&th, RELAY_RP, RELAY_ORIGIN);
    reg["name"] = json!("Second laptop");
    r.send(&rv.seal(&reg)).unwrap();
    next(&mut r, &mut rv, "enrolled");
    next(&mut r, &mut rv, "session");

    let logs = w.logs.lock().unwrap().clone();
    let line = logs.iter().find(|l| l.starts_with("Relay passkey enrolled: ") && l.contains("(Second laptop)")).unwrap_or_else(|| panic!("{logs:?}"));
    assert!(line.ends_with(&format!("with a code from Relay passkey {first} (no device name)")), "{line}");
    assert!(logs.iter().any(|l| l.starts_with("issued a relay enrollment code to a Relay session after a fresh scan (Relay passkey ")), "{logs:?}");
}

/// The request alone brings only a challenge: without the scan there is no code, and the
/// assertion that opened the session does not count as one.
#[test]
fn a_relay_code_needs_a_fresh_scan_not_the_sign_in() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(64);
    let (mut link, mut v, _session, svc) = enroll(&w, Path::Relay, None, 64, &auth);
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    let challenge = next(&mut link, &mut v, "enroll-code-challenge");
    assert_eq!(challenge["windowMs"], 60_000);
    // Nothing else comes for it: a ping is answered, no code is.
    link.send(&v.seal(&json!({"t":"ping","n":9}))).unwrap();
    let mut saw_code = false;
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        if let Some(f) = link.recv(Duration::from_millis(50)).unwrap() {
            let (kind, pt) = v.open_any(&f);
            if kind == KIND_CONTROL && serde_json::from_slice::<Value>(&pt).unwrap()["t"] == "enroll-code" {
                saw_code = true;
            }
        }
    }
    assert!(!saw_code, "a request with no scan gave a code");
    // A sign-in assertion (the `auth` challenge, not this one) sent as the scan ends the session.
    let mut sign_in = auth.assert(&v.th(), RELAY_RP, RELAY_ORIGIN);
    sign_in["t"] = json!("enroll-code-confirm");
    sign_in["n"] = challenge["n"].clone();
    link.send(&v.seal(&sign_in)).unwrap();
    assert_eq!(next(&mut link, &mut v, "bye")["reason"], "auth-failed");
    assert_eq!(svc.join().unwrap(), Some(ByeReason::AuthFailed));
    let logs = w.logs.lock().unwrap().clone();
    assert!(!logs.iter().any(|l| l.starts_with("issued a relay enrollment code")), "{logs:?}");
}

/// A scan answers one challenge once: sent again it finds nothing to answer and ends the session.
#[test]
fn a_scan_cannot_be_replayed_for_a_second_code() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(65);
    let (mut link, mut v, session, svc) = enroll(&w, Path::Relay, None, 65, &auth);
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    let challenge = next(&mut link, &mut v, "enroll-code-challenge");
    let scan = code_scan(&mut auth, &v, &session, &challenge);
    link.send(&v.seal(&scan)).unwrap();
    next(&mut link, &mut v, "enroll-code");
    link.send(&v.seal(&scan)).unwrap();
    assert_eq!(next(&mut link, &mut v, "bye")["reason"], "auth-failed");
    assert_eq!(svc.join().unwrap(), Some(ByeReason::AuthFailed));
}

/// A newer request replaces the challenge before it, so an older scan cannot be held back and used.
#[test]
fn only_the_latest_challenge_can_be_answered() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(66);
    let (mut link, mut v, session, svc) = enroll(&w, Path::Relay, None, 66, &auth);
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    let first = next(&mut link, &mut v, "enroll-code-challenge");
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    let second = next(&mut link, &mut v, "enroll-code-challenge");
    assert_ne!(first["n"], second["n"]);
    assert_ne!(first["nonce"], second["nonce"]);
    link.send(&v.seal(&code_scan(&mut auth, &v, &session, &first))).unwrap();
    assert_eq!(next(&mut link, &mut v, "bye")["reason"], "auth-failed");
    assert_eq!(svc.join().unwrap(), Some(ByeReason::AuthFailed));
}

/// Another passkey's scan, even a valid one for this challenge, is not the session's.
#[test]
fn only_the_passkey_that_opened_the_session_can_scan_for_a_code() {
    let w = World::new(SurfaceKind::None);
    let mut other = Authenticator::new(68);
    let (_l0, _v0, _s0, _svc0) = enroll(&w, Path::Relay, None, 68, &other);
    let (mut link, mut v, session, svc) = enroll(&w, Path::Relay, None, 67, &Authenticator::new(67));
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    let challenge = next(&mut link, &mut v, "enroll-code-challenge");
    link.send(&v.seal(&code_scan(&mut other, &v, &session, &challenge))).unwrap();
    assert_eq!(next(&mut link, &mut v, "bye")["reason"], "auth-failed");
    assert_eq!(svc.join().unwrap(), Some(ByeReason::AuthFailed));
}

/// A genuine scan that comes back after the challenge's 60 seconds (a slow authenticator) gives no
/// code, but is nobody's fault: the session goes on and a new request works.
#[test]
fn a_late_but_genuine_scan_gives_no_code_and_no_blame() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(70);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Relay, None, 70, &auth);
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    let challenge = next(&mut link, &mut v, "enroll-code-challenge");
    w.skew.store(61_000, Ordering::SeqCst);
    // The loop reads its clock once per turn, before it waits: a round trip makes the next turn
    // start after the clock moved.
    link.send(&v.seal(&json!({"t":"ping","n":2}))).unwrap();
    next(&mut link, &mut v, "pong");
    link.send(&v.seal(&code_scan(&mut auth, &v, &session, &challenge))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "unsupported");
    let logs = w.logs.lock().unwrap().clone();
    assert!(!logs.iter().any(|l| l.starts_with("issued a relay enrollment code")), "{logs:?}");
    link.send(&v.seal(&json!({"t":"ping","n":3}))).unwrap();
    next(&mut link, &mut v, "pong");
    relay_code(&mut link, &mut v, &mut auth, &session);
}

/// Undecodable fields count like a bad signature: the connection closes as a failed sign-in.
#[test]
fn a_garbled_scan_is_a_failed_sign_in() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(71);
    let (mut link, mut v, session, svc) = enroll(&w, Path::Relay, None, 71, &auth);
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    let challenge = next(&mut link, &mut v, "enroll-code-challenge");
    let mut scan = code_scan(&mut auth, &v, &session, &challenge);
    scan["signature"] = json!("AA");
    link.send(&v.seal(&scan)).unwrap();
    assert_eq!(next(&mut link, &mut v, "bye")["reason"], "auth-failed");
    assert_eq!(svc.join().unwrap(), Some(ByeReason::AuthFailed));
}

/// A direct session never needs a scan; one sent anyway answers no challenge and ends the connection.
#[test]
fn a_scan_on_the_direct_path_answers_nothing() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(72);
    let (mut link, mut v, _session, svc) = enroll(&w, Path::Direct, Some("nPHONE"), 72, &auth);
    let mut scan = auth.assert(&v.th(), RP, ORIGIN);
    scan["t"] = json!("enroll-code-confirm");
    scan["n"] = json!(1);
    link.send(&v.seal(&scan)).unwrap();
    assert_eq!(next(&mut link, &mut v, "bye")["reason"], "auth-failed");
    assert_eq!(svc.join().unwrap(), Some(ByeReason::AuthFailed));
}

/// The relay's three codes: the fourth request is refused before anyone is asked to scan.
#[test]
fn a_relay_session_gets_three_codes_and_no_fourth_scan() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(69);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Relay, None, 69, &auth);
    for _ in 0..3 {
        relay_code(&mut link, &mut v, &mut auth, &session);
    }
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "rate-limited");
}

#[test]
fn one_session_gets_at_most_three_codes() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, _, _svc) = enroll(&w, Path::Direct, Some("nPHONE"), 62, &Authenticator::new(62));
    for _ in 0..3 {
        link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
        next(&mut link, &mut v, "enroll-code");
    }
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "rate-limited");
}

#[test]
fn the_tunnel_door_issues_no_codes() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Tunnel, None, 63, &Authenticator::new(63));
    assert_eq!(session["caps"]["enrollCode"], false);
    link.send(&v.seal(&json!({"t":"enroll-code-request"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "needs-direct");
}

/// The next video frame: `(codec, flags, seq, payload)`.
fn next_video(link: &mut MemoryLink, v: &mut Viewer) -> (u8, u8, u32, Vec<u8>) {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if let Some(f) = link.recv(Duration::from_millis(50)).unwrap() {
            let (kind, pt) = v.open_any(&f);
            if kind == KIND_VIDEO {
                return (pt[0], pt[1], u32::from_be_bytes([pt[4], pt[5], pt[6], pt[7]]), pt[24..].to_vec());
            }
        }
    }
    panic!("no video within 5 s");
}

#[test]
fn video_starts_on_a_reset_key_frame_and_quality_keyframe_and_stats_work() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Direct, Some("nPHONE"), 1, &Authenticator::new(1));
    assert_eq!(session["caps"]["codecs"], json!(["h264", "jpeg"]));
    assert_eq!(session["quality"], json!({"tier": "balanced", "fps": 30}));
    assert_eq!(w.screen.quality.lock().unwrap()[0], (0.67, 30), "the encoder starts on the balanced tier");

    let (codec, flags, seq, data) = next_video(&mut link, &mut v);
    assert_eq!((codec, flags, seq), (2, 0x03, 0), "first picture: H.264, key frame, decoder reset");
    assert_eq!(data[4], 0x65);
    w.screen.push(false);
    let (codec, flags, seq, _) = next_video(&mut link, &mut v);
    assert_eq!((codec, flags, seq), (2, 0x00, 1), "then deltas, numbered on");

    link.send(&v.seal(&json!({"t":"quality","tier":"best"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "quality"), json!({"t":"quality","tier":"best","fps":30}));
    assert_eq!(*w.screen.quality.lock().unwrap().last().unwrap(), (1.5, 30));
    link.send(&v.seal(&json!({"t":"quality","percent":100,"fps":60}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "quality"), json!({"t":"quality","percent":100,"fps":60}));
    assert_eq!(*w.screen.quality.lock().unwrap().last().unwrap(), (2.0, 60), "100% is ratio 2.0");

    let before = *w.screen.keyframes.lock().unwrap();
    link.send(&v.seal(&json!({"t":"keyframe"}))).unwrap();
    let (_, flags, _, _) = next_video(&mut link, &mut v);
    assert_eq!(flags & 0x01, 0x01, "a key frame follows the request");
    assert!(*w.screen.keyframes.lock().unwrap() > before);

    link.send(&v.seal(&json!({"t":"ack","seq":2}))).unwrap();
    let stats = next(&mut link, &mut v, "stats");
    assert_eq!((stats["encoder"].as_str(), stats["width"].as_u64()), (Some("fake"), Some(1920)));
}
fn display(id: &str, primary: bool, x: i32) -> DisplayInfo {
    DisplayInfo { id: id.into(), label: id.replace(r"\\.\DISPLAY", "Display "), primary, x, y: 0, width: 1920, height: 1080 }
}

/// The video header's display index (bytes 2-3, big-endian).
fn video_display(link: &mut MemoryLink, v: &mut Viewer) -> (u8, u16) {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if let Some(f) = link.recv(Duration::from_millis(50)).unwrap() {
            let (kind, pt) = v.open_any(&f);
            if kind == KIND_VIDEO {
                return (pt[1], u16::from_be_bytes([pt[2], pt[3]]));
            }
        }
    }
    panic!("no video within 5 s");
}

#[test]
fn the_viewer_switches_displays_by_id_and_the_new_one_starts_on_a_reset_key_frame() {
    let w = World::new(SurfaceKind::None);
    *w.screen.displays.lock().unwrap() = vec![display(r"\\.\DISPLAY1", true, 0), display(r"\\.\DISPLAY2", false, 1920)];
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Direct, Some("nPHONE"), 3, &Authenticator::new(3));
    let ids: Vec<&str> = session["displays"].as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec![r"\\.\DISPLAY1", r"\\.\DISPLAY2"]);
    assert_eq!((session["display"].as_u64(), session["displays"][1]["x"].as_i64()), (Some(0), Some(1920)));
    assert_eq!(video_display(&mut link, &mut v).1, 0, "the primary first");

    link.send(&v.seal(&json!({"t":"display","id":r"\\.\DISPLAY2"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "displays")["display"], 1);
    let (flags, index) = video_display(&mut link, &mut v);
    assert_eq!((flags & 0x03, index), (0x03, 1), "key frame, decoder reset, display 1");

    link.send(&v.seal(&json!({"t":"display","id":r"\\.\DISPLAY9"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "unsupported", "an id not in the list");
}

#[test]
fn with_no_monitor_known_the_whole_picture_is_one_entry() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Direct, Some("nPHONE"), 4, &Authenticator::new(4));
    assert_eq!((session["displays"][0]["id"].as_str(), session["displays"].as_array().unwrap().len()), (Some("all"), 1));
    link.send(&v.seal(&json!({"t":"display","id":"all"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "displays")["display"], 0);
}
/// The pointer is drawn unless a viewer asks otherwise, and each new session starts with it shown.
#[test]
fn the_pointer_is_shown_by_default_and_a_viewer_can_hide_it() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(7);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Direct, Some("nPHONE"), 7, &auth);
    assert_eq!(session["caps"]["cursor"], true);
    link.send(&v.seal(&json!({"t":"cursor","on":false}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "cursor")["on"], false);
    assert_eq!(*w.screen.cursor.lock().unwrap(), vec![true, false], "shown at the start, then hidden");
    // The next viewer gets the pointer back whatever the previous one chose.
    let (mut l2, theirs) = memory_pair();
    let _svc2 = w.serve(theirs, Path::Direct, Some("nPHONE"));
    let mut v2 = Viewer::new(Path::Direct, 8);
    handshake(&mut l2, &mut v2);
    l2.send(&v2.seal(&auth.assert(&v2.th(), RP, ORIGIN))).unwrap();
    next(&mut l2, &mut v2, "session");
    assert_eq!(w.screen.cursor.lock().unwrap().last(), Some(&true));
}
/// A paste and a read with control on, on the normal desktop; refused while view-only and on the
/// lock screen, so a password typed there never leaves through the clipboard.
#[test]
fn the_clipboard_works_on_the_desktop_with_control_and_nowhere_else() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Direct, Some("nPHONE"), 9, &Authenticator::new(9));
    assert_eq!(session["caps"]["clipboard"], true);
    link.send(&v.seal(&json!({"t":"clipboard","text":"xin chÃ o"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "view-only");
    assert_eq!(*w.screen.clipboard.lock().unwrap(), None);
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    link.send(&v.seal(&json!({"t":"clipboard","text":"xin chÃ o"}))).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    link.send(&v.seal(&json!({"t":"clipboard-pull"}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "clipboard")["text"], "xin chÃ o", "the paste landed and reads back");
    *w.screen.surface.lock().unwrap() = SurfaceKind::Lock;
    std::thread::sleep(Duration::from_millis(300));
    link.send(&v.seal(&json!({"t":"clipboard-pull"}))).unwrap();
    let b = next(&mut link, &mut v, "blocked");
    assert_eq!((b["reason"].as_str(), b["surface"].as_str()), (Some("not-desktop"), Some("lock")));
}
/// Privacy mode needs control and full rights (the direct path or the relay), and goes off when the
/// session ends. A capped session is refused (the tunnel door's test checks that).
#[test]
fn privacy_mode_needs_control_and_full_rights_and_ends_with_the_session() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, session, svc) = enroll(&w, Path::Direct, Some("nPHONE"), 10, &Authenticator::new(10));
    assert_eq!(session["caps"]["privacy"], true);
    link.send(&v.seal(&json!({"t":"privacy","on":true}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "view-only");
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    link.send(&v.seal(&json!({"t":"privacy","on":true}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "privacy")["on"], true);
    assert!(w.screen.privacy.lock().unwrap().0);
    drop(link);
    svc.join().unwrap();
    assert!(!w.screen.privacy.lock().unwrap().0, "the session ended, so privacy mode did");

    let (mut r, mut rv, _, _rsvc) = enroll(&w, Path::Relay, None, 11, &Authenticator::new(11));
    r.send(&rv.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut r, &mut rv, "control");
    r.send(&rv.seal(&json!({"t":"privacy","on":true}))).unwrap();
    assert_eq!(next(&mut r, &mut rv, "privacy")["on"], true, "the relay has full rights");
}
/// Sound is off until the viewer asks; then each Opus packet goes out as one audio frame with
/// its header, nothing from before the request, and it is off again for the next session.
#[test]
fn sound_is_off_by_default_and_sent_in_audio_frames_once_asked_for() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, session, svc) = enroll(&w, Path::Direct, Some("nPHONE"), 12, &Authenticator::new(12));
    assert_eq!(session["caps"]["audio"], true);
    w.screen.audio.lock().unwrap().push(vec![0xAA]);
    link.send(&v.seal(&json!({"t":"audio","on":true}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "audio")["on"], true);
    assert_eq!(w.screen.audio_calls.lock().unwrap().last(), Some(&true));
    w.screen.audio.lock().unwrap().push(vec![0xFC, 1, 2]);
    let end = Instant::now() + Duration::from_secs(5);
    let frame = loop {
        assert!(Instant::now() < end, "no audio frame within 5 s");
        if let Some(f) = link.recv(Duration::from_millis(50)).unwrap() {
            let (kind, pt) = v.open_any(&f);
            if kind == ppm_console_host::sealed_frame::KIND_AUDIO {
                break pt;
            }
        }
    };
    let h = ppm_console_host::media_header::AudioHeader::decode(&frame).unwrap();
    assert_eq!((h.codec, h.channels, h.seq), (1, 2, 2), "Opus, stereo, the packet after the request");
    assert_eq!(&frame[16..], &[0xFC, 1, 2]);
    drop(link);
    svc.join().unwrap();
    assert_eq!(w.screen.audio_calls.lock().unwrap().last(), Some(&false), "the session ended, so capture stopped");
}
/// A newer sign-in replaces a session that had sound and privacy mode on. The replaced session
/// ending must not stop the new session's pictures, sound or privacy mode: only the new session
/// decides those, and the viewer never has to turn them on again.
#[test]
fn a_replaced_session_leaves_the_new_sessions_screen_alone() {
    let w = World::new(SurfaceKind::None);
    let auth = Authenticator::new(13);
    let (mut a, mut av, _, a_svc) = enroll(&w, Path::Direct, Some("nPHONE"), 13, &auth);
    a.send(&av.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut a, &mut av, "control");
    a.send(&av.seal(&json!({"t":"audio","on":true}))).unwrap();
    next(&mut a, &mut av, "audio");
    a.send(&av.seal(&json!({"t":"privacy","on":true}))).unwrap();
    assert_eq!(next(&mut a, &mut av, "privacy")["on"], true);

    // The same passkey signs in again from a second connection.
    let (mut b, theirs) = memory_pair();
    let _b_svc = w.serve(theirs, Path::Direct, Some("nPHONE"));
    let mut bv = Viewer::new(Path::Direct, 14);
    handshake(&mut b, &mut bv);
    let mut auth = auth;
    b.send(&bv.seal(&auth.assert(&bv.th(), RP, ORIGIN))).unwrap();
    next(&mut b, &mut bv, "session");
    // The new session starts with sound and privacy mode off, as every session does, and says so.
    assert_eq!(next(&mut b, &mut bv, "privacy")["on"], false);
    b.send(&bv.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut b, &mut bv, "control");
    b.send(&bv.seal(&json!({"t":"audio","on":true}))).unwrap();
    next(&mut b, &mut bv, "audio");
    b.send(&bv.seal(&json!({"t":"privacy","on":true}))).unwrap();
    assert_eq!(next(&mut b, &mut bv, "privacy")["on"], true);

    // Only now let the replaced session finish: whatever order the two ran in, it must not have
    // touched anything after its replacement.
    assert_eq!(next(&mut a, &mut av, "bye")["reason"], "replaced");
    assert_eq!(a_svc.join().unwrap(), Some(ByeReason::Replaced));
    assert!(w.screen.privacy.lock().unwrap().0, "the new session's privacy mode is still on");
    // Exact call lists: the old session's end used to add a `false` to each, in whatever order the
    // threads happened to run, so these fail on that code every time and not only on unlucky timing.
    assert_eq!(*w.screen.streaming_calls.lock().unwrap(), vec![true, true], "A starts, B starts: A's end stopped nothing");
    assert_eq!(*w.screen.audio_calls.lock().unwrap(), vec![false, true, false, true], "A's fresh start, A on, B's fresh start, B on");
    assert_eq!(*w.screen.privacy_calls.lock().unwrap(), vec![true, false, true], "A on, B's fresh start, B on: nothing from A's end");
}
/// The tunnel door (security design D19) is a door of its own: by default it acts with the
/// signed-in user's rights, like the relay, and only an admin's full-rights setting changes that.
#[test]
fn the_tunnel_door_acts_with_the_users_rights_unless_an_admin_gave_it_full_rights() {
    let w = World::new(SurfaceKind::Uac);
    let mut auth = Authenticator::new(15);
    let (mut link, mut v, session, _svc) = enroll(&w, Path::Tunnel, None, 15, &auth);
    assert_eq!((session["path"].as_str(), session["caps"]["enrollCode"].as_bool()), (Some("tunnel"), Some(false)));
    assert_eq!(session["capped"].as_bool(), Some(true), "the session says it is capped");
    link.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut link, &mut v, "control");
    link.send(&v.seal(&press())).unwrap();
    let b = next(&mut link, &mut v, "blocked");
    assert_eq!((b["reason"].as_str(), b["surface"].as_str()), (Some("needs-direct"), Some("uac")));
    *w.screen.surface.lock().unwrap() = SurfaceKind::None;
    std::thread::sleep(Duration::from_millis(60));
    link.send(&v.seal(&json!({"t":"privacy","on":true}))).unwrap();
    assert_eq!(next(&mut link, &mut v, "blocked")["reason"], "needs-direct", "privacy mode blocks input the user cannot block");
    assert_eq!(w.screen.presses(), 0);

    // An admin gives the door full rights: the next session clicks the UAC prompt.
    w.gate.set_tunnel(Some(tunnel_door(true)), &|_| {});
    *w.screen.surface.lock().unwrap() = SurfaceKind::Uac;
    let (mut l2, theirs) = memory_pair();
    let _svc2 = w.serve(theirs, Path::Tunnel, None);
    let mut v2 = Viewer::new(Path::Tunnel, 16);
    handshake(&mut l2, &mut v2);
    l2.send(&v2.seal(&auth.assert(&v2.th(), TUNNEL_RP, TUNNEL_ORIGIN))).unwrap();
    assert_eq!(next(&mut l2, &mut v2, "session")["capped"].as_bool(), Some(false), "a door given full rights is not capped");
    l2.send(&v2.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut l2, &mut v2, "control");
    l2.send(&v2.seal(&press())).unwrap();
    l2.send(&v2.seal(&json!({"t":"ping","n":1}))).unwrap();
    next(&mut l2, &mut v2, "pong");
    assert_eq!(w.screen.presses(), 1, "with full rights the press reaches the UAC prompt");
}

/// A passkey or enrollment code of one door never opens another: each door has its own byte in
/// the transcript hash and its own passkeys and codes.
#[test]
fn a_passkey_or_code_from_one_door_never_opens_the_tunnel_door() {
    let w = World::new(SurfaceKind::None);
    let mut auth = Authenticator::new(17);
    let (_d, _dv, _, _dsvc) = enroll(&w, Path::Direct, Some("nPHONE"), 17, &auth);
    // The direct passkey, signed for the tunnel's hostname, on the tunnel door: no such passkey there.
    let (mut l, theirs) = memory_pair();
    let svc = w.serve(theirs, Path::Tunnel, None);
    let mut v = Viewer::new(Path::Tunnel, 18);
    handshake(&mut l, &mut v);
    l.send(&v.seal(&auth.assert(&v.th(), TUNNEL_RP, TUNNEL_ORIGIN))).unwrap();
    assert_eq!(next(&mut l, &mut v, "bye")["reason"], "auth-wrong-path");
    assert!(svc.join().unwrap().is_none());
    // A tunnel enrollment code on the direct door: refused.
    let code = w.gate.issue_code(Path::Tunnel, w.now());
    let (mut l, theirs) = memory_pair();
    let svc = w.serve(theirs, Path::Direct, Some("nPHONE"));
    let mut v = Viewer::new(Path::Direct, 19);
    handshake(&mut l, &mut v);
    let th = v.th();
    l.send(&v.seal(&json!({"t":"enroll-begin","codeProof":b64(&code_client_proof(&code_key(&code.code, &th), &th))}))).unwrap();
    assert_eq!(next(&mut l, &mut v, "bye")["reason"], "auth-invalid-code");
    assert!(svc.join().unwrap().is_none());
    // A viewer that says "direct" on the tunnel door is refused before any key is made.
    let (mut l, theirs) = memory_pair();
    let svc = w.serve(theirs, Path::Tunnel, None);
    l.send(&Viewer::new(Path::Direct, 20).hello()).unwrap();
    let f = l.recv(Duration::from_secs(5)).unwrap().unwrap();
    let bye: Value = serde_json::from_str(parse_plain_frame(&f).unwrap()).unwrap();
    assert_eq!((bye["t"].as_str(), bye["reason"].as_str()), (Some("bye"), Some("protocol")));
    assert!(svc.join().unwrap().is_none());
}
/// Junk from the Internet before a valid hello costs the tunnel door nothing: after many bad first
/// frames the owner still signs in there. (On the Tailscale door the same frames count.)
#[test]
fn junk_before_a_valid_hello_never_locks_the_tunnel_door() {
    let w = World::new(SurfaceKind::None);
    for i in 0..12 {
        let (mut l, theirs) = memory_pair();
        let svc = w.serve(theirs, Path::Tunnel, None);
        let junk = if i % 2 == 0 { ppm_console_host::sealed_frame::plain_frame(r#"{"t":"ping","n":1}"#).unwrap() } else { Viewer::new(Path::Direct, 30).hello() };
        l.send(&junk).unwrap();
        let _ = l.recv(Duration::from_secs(5));
        assert!(svc.join().unwrap().is_none());
    }
    let (_link, _v, session, _svc) = enroll(&w, Path::Tunnel, None, 31, &Authenticator::new(31));
    assert_eq!(session["path"], "tunnel", "the door is still open to the owner");
}
/// A session with privacy mode on is replaced by a sign-in whose connection drops at once, before
/// its first message. No session is left, so privacy mode must not be either (security design D16).
#[test]
fn privacy_mode_does_not_outlive_a_replaced_session_whose_successor_drops_at_once() {
    let w = World::new(SurfaceKind::None);
    let auth = Authenticator::new(40);
    let (mut a, mut av, _, a_svc) = enroll(&w, Path::Direct, Some("nPHONE"), 40, &auth);
    a.send(&av.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut a, &mut av, "control");
    a.send(&av.seal(&json!({"t":"privacy","on":true}))).unwrap();
    assert_eq!(next(&mut a, &mut av, "privacy")["on"], true);

    // The same passkey signs in again and the connection is dropped right after the assertion.
    let (mut b, theirs) = memory_pair();
    let b_svc = w.serve(theirs, Path::Direct, Some("nPHONE"));
    let mut bv = Viewer::new(Path::Direct, 41);
    handshake(&mut b, &mut bv);
    let mut auth = auth;
    b.send(&bv.seal(&auth.assert(&bv.th(), RP, ORIGIN))).unwrap();
    drop(b);
    let _ = b_svc.join().unwrap();
    assert_eq!(next(&mut a, &mut av, "bye")["reason"], "replaced");
    assert_eq!(a_svc.join().unwrap(), Some(ByeReason::Replaced));
    assert!(!w.screen.privacy.lock().unwrap().0, "no session is left, and neither is privacy mode");
}
/// Strangers failing to sign in on the tunnel door, from anywhere, never close it: after enough
/// failures its open enrollment codes are withdrawn, and a fresh code still works.
#[test]
fn failed_sign_ins_on_the_tunnel_door_withdraw_its_codes_but_never_close_it() {
    use ppm_console_host::gatekeeper::TUNNEL_FAILURES_BEFORE_CODE_REVOKE;
    let w = World::new(SurfaceKind::None);
    let old_code = w.gate.issue_code(Path::Tunnel, w.now());
    for i in 0..TUNNEL_FAILURES_BEFORE_CODE_REVOKE {
        let (mut l, theirs) = memory_pair();
        let svc = w.serve(theirs, Path::Tunnel, None);
        let mut v = Viewer::new(Path::Tunnel, 50 + (i % 100) as u8);
        handshake(&mut l, &mut v);
        // A passkey nobody enrolled here.
        let mut stranger = Authenticator::new(200 + (i % 50) as u8);
        l.send(&v.seal(&stranger.assert(&v.th(), TUNNEL_RP, TUNNEL_ORIGIN))).unwrap();
        assert_eq!(next(&mut l, &mut v, "bye")["reason"], "auth-unknown-credential");
        assert!(svc.join().unwrap().is_none());
    }
    // The code given out before the failures is gone.
    let (mut l, theirs) = memory_pair();
    let svc = w.serve(theirs, Path::Tunnel, None);
    let mut v = Viewer::new(Path::Tunnel, 199);
    handshake(&mut l, &mut v);
    let th = v.th();
    l.send(&v.seal(&json!({"t":"enroll-begin","codeProof":b64(&code_client_proof(&code_key(&old_code.code, &th), &th))}))).unwrap();
    assert_eq!(next(&mut l, &mut v, "bye")["reason"], "auth-invalid-code", "the old code was withdrawn");
    assert!(svc.join().unwrap().is_none());
    // The door itself is open: a fresh code enrolls and opens a session.
    let (_link, _v, session, _svc) = enroll(&w, Path::Tunnel, None, 198, &Authenticator::new(198));
    assert_eq!(session["path"], "tunnel");
}
/// Changing the tunnel door revokes what the old setting granted: the open session ends at once
/// (so full rights taken away do not linger for eight hours), and a new hostname or a removed door
/// takes the old hostname's passkeys with it.
#[test]
fn changing_the_tunnel_door_ends_its_session_and_a_new_hostname_drops_its_passkeys() {
    let w = World::new(SurfaceKind::Uac);
    w.gate.set_tunnel(Some(tunnel_door(true)), &|_| {});
    let mut auth = Authenticator::new(60);
    let (mut link, mut v, _session, svc) = enroll(&w, Path::Tunnel, None, 60, &auth);
    // Full rights are taken away: the open session ends now.
    let change = w.gate.set_tunnel(Some(tunnel_door(false)), &|_| {});
    assert_eq!((change.ended_session, change.removed_passkeys), (true, 0));
    assert_eq!(next(&mut link, &mut v, "bye")["reason"], "replaced");
    assert_eq!(svc.join().unwrap(), Some(ByeReason::Replaced));
    // Same hostname: the passkey still signs in, now with the user's rights.
    let sign_in = |auth: &mut Authenticator, seed: u8| {
        let (mut l, theirs) = memory_pair();
        let svc = w.serve(theirs, Path::Tunnel, None);
        let mut v = Viewer::new(Path::Tunnel, seed);
        handshake(&mut l, &mut v);
        l.send(&v.seal(&auth.assert(&v.th(), TUNNEL_RP, TUNNEL_ORIGIN))).unwrap();
        (l, v, svc)
    };
    let (mut l, mut v2, _s) = sign_in(&mut auth, 61);
    next(&mut l, &mut v2, "session");
    l.send(&v2.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut l, &mut v2, "control");
    l.send(&v2.seal(&press())).unwrap();
    assert_eq!(next(&mut l, &mut v2, "blocked")["reason"], "needs-direct");
    // Another hostname: the old one's passkeys are gone.
    let mut other = tunnel_door(false);
    other.rp_id = "other.example.com".into();
    other.origin = "https://other.example.com".into();
    let change = w.gate.set_tunnel(Some(other), &|_| {});
    assert_eq!((change.ended_session, change.removed_passkeys), (true, 1));
    w.gate.set_tunnel(Some(tunnel_door(false)), &|_| {});
    let (mut l, mut v3, s3) = sign_in(&mut auth, 62);
    assert_eq!(next(&mut l, &mut v3, "bye")["reason"], "auth-unknown-credential", "the passkey went with its hostname");
    assert!(s3.join().unwrap().is_none());
    assert_eq!(w.gate.set_tunnel(None, &|_| {}).removed_passkeys, 0, "nothing left to remove");
}
/// The next audio frame, skipping everything else; `None` if none comes within `wait`.
fn next_audio(link: &mut MemoryLink, v: &mut Viewer, wait: Duration) -> Option<Vec<u8>> {
    let end = Instant::now() + wait;
    while Instant::now() < end {
        if let Some(f) = link.recv(Duration::from_millis(20)).unwrap() {
            let (kind, pt) = v.open_any(&f);
            if kind == ppm_console_host::sealed_frame::KIND_AUDIO {
                return Some(pt);
            }
        }
    }
    None
}

/// Sound playing on the desktop stops the moment a UAC prompt shows (and on sign-in, lock and the
/// secure desktop), for every session: Narrator would read a typed PIN aloud. What was captured
/// meanwhile is never sent late; sound comes back with the desktop.
#[test]
fn sound_stops_the_moment_uac_shows_and_what_played_meanwhile_is_never_sent() {
    let w = World::new(SurfaceKind::None);
    let (mut link, mut v, _session, _svc) = enroll(&w, Path::Direct, Some("nPHONE"), 70, &Authenticator::new(70));
    link.send(&v.seal(&json!({"t":"audio","on":true}))).unwrap();
    next(&mut link, &mut v, "audio");
    w.screen.audio.lock().unwrap().push(vec![0xFC, 1]);
    let first = next_audio(&mut link, &mut v, Duration::from_secs(5)).expect("sound on the desktop");
    assert_eq!(&first[16..], &[0xFC, 1]);
    // A UAC prompt: no message from the viewer, the next pass of the loop already holds sound back.
    *w.screen.surface.lock().unwrap() = SurfaceKind::Uac;
    std::thread::sleep(Duration::from_millis(60));
    w.screen.audio.lock().unwrap().push(vec![0xFC, 2]);
    assert!(next_audio(&mut link, &mut v, Duration::from_millis(400)).is_none(), "nothing while UAC shows");
    // Back to the desktop: only sound from now on.
    *w.screen.surface.lock().unwrap() = SurfaceKind::None;
    std::thread::sleep(Duration::from_millis(60));
    w.screen.audio.lock().unwrap().push(vec![0xFC, 3]);
    let after = next_audio(&mut link, &mut v, Duration::from_secs(5)).expect("sound back on the desktop");
    assert_eq!(&after[16..], &[0xFC, 3], "the packet captured during UAC was skipped");
    for s in [SurfaceKind::Login, SurfaceKind::Lock, SurfaceKind::Uac, SurfaceKind::Secure] {
        assert!(session_loop::sound_paused_on(s), "{s:?}");
    }
    assert!(!session_loop::sound_paused_on(SurfaceKind::None) && !session_loop::sound_paused_on(SurfaceKind::Elevated));
}
