//! Bringing the relay client's session back to the console (ppm/204), from the viewer's side:
//! sign in on the relay, then the step between the sign-in and the session loop
//! (`reclaim::take_reclaim`), against a fake machine that records every attempt.

#[allow(dead_code)] // Shared helper: each test file uses part of it.
mod viewer_side;

use p256::ecdsa::SigningKey;
use ppm_console_host::credential_store::CredentialStore;
use ppm_console_host::frame_link::{memory_pair, FrameLink, MemoryLink};
use ppm_console_host::gatekeeper::Gatekeeper;
use ppm_console_host::handshake::*;
use ppm_console_host::handshake_server::ServiceIdentity;
use ppm_console_host::path_lockout::Lockouts;
use ppm_console_host::reclaim::{take_reclaim, ReclaimHost, ReclaimLimiter};
use ppm_console_host::sealed_frame::KIND_CONTROL;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use viewer_side::*;

const RELAY_RP: &str = "ppm.example.com";
const RELAY_ORIGIN: &str = "https://ppm.example.com";

#[derive(Default)]
struct FakeMachine {
    at_console: AtomicBool,
    fail: AtomicBool,
    /// Someone signed in at the machine while the viewer was scanning.
    someone_came: AtomicBool,
    calls: AtomicU32,
}

impl ReclaimHost for FakeMachine {
    fn client_at_console(&self) -> bool {
        self.at_console.load(Ordering::SeqCst)
    }
    fn ready(&self) -> Result<(), String> {
        if self.someone_came.load(Ordering::SeqCst) { Err("someone signed in at the machine meanwhile".into()) } else { Ok(()) }
    }
    fn bring_back(&self) -> Result<(), String> {
        self.ready()?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return Err("access denied".into());
        }
        self.at_console.store(true, Ordering::SeqCst);
        Ok(())
    }
}

struct World {
    gate: Arc<Gatekeeper>,
    machine: Arc<FakeMachine>,
    limiter: Arc<Mutex<ReclaimLimiter>>,
    logs: Arc<Mutex<Vec<String>>>,
    started: Instant,
}

impl World {
    fn new() -> Self {
        let identity = ServiceIdentity { static_key: SigningKey::from_slice(&[9u8; 32]).unwrap(), direct_rp_id: "hien-pc.tail1234.ts.net".into(), direct_origin: "https://hien-pc.tail1234.ts.net:8444".into(), machine_name: "HIEN-PC".into(), core_version: "1.0.0".into(), relay_enabled: true, allow_localhost_relay: false, tunnel: None };
        let gate = Gatekeeper::new(identity, CredentialStore::default(), Lockouts::default(), None, Box::new(counter_random(7)));
        Self { gate: Arc::new(gate), machine: Arc::new(FakeMachine::default()), limiter: Arc::new(Mutex::new(ReclaimLimiter::new())), logs: Arc::new(Mutex::new(vec![])), started: Instant::now() }
    }

    fn now(&self) -> u64 {
        self.started.elapsed().as_millis() as u64 + 1_000
    }

    /// The relay's half: sign-in, then the reclaim step. `Some(moved)` when the session would start.
    fn serve(&self, mut link: MemoryLink) -> JoinHandle<Option<bool>> {
        let (gate, machine, limiter, logs, started) = (self.gate.clone(), self.machine.clone(), self.limiter.clone(), self.logs.clone(), self.started);
        std::thread::spawn(move || {
            let clock = move || started.elapsed().as_millis() as u64 + 1_000;
            let log = |l: &str| logs.lock().unwrap().push(l.to_string());
            let grant = gate.admit(&mut link, Path::Relay, None, &clock, &log)?;
            let (g, moved) = take_reclaim(&mut link, grant, &gate, &clock, &log, &limiter, &*machine);
            g.map(|_| moved)
        })
    }
}

/// A hello announcing a reclaim, as the viewer sends it after `bye{no-console-user}` offered one.
fn reclaim_hello(v: &Viewer) -> Vec<u8> {
    let j = json!({"t":"hello","v":1,"path":"relay","clientEph":b64(&v.eph_point()),"reclaim":true});
    ppm_console_host::sealed_frame::plain_frame(&j.to_string()).unwrap()
}

fn next(link: &mut MemoryLink, v: &mut Viewer) -> Option<Value> {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        // The service's end closing (its thread ended) is the end of the conversation.
        let Ok(got) = link.recv(Duration::from_millis(50)) else { return None };
        if let Some(f) = got {
            let (kind, pt) = v.open_any(&f);
            if kind == KIND_CONTROL {
                return Some(serde_json::from_slice(&pt).unwrap());
            }
        }
    }
    None
}

/// Enrols on the relay with a code (a fresh sign-in), then sends `after` as the first sealed
/// message. Returns the service's verdict and the last message it sent.
fn sign_in_then(w: &World, seed: u8, after: Value) -> (bool, Option<Value>) {
    let (moved, last) = sign_in_then_moved(w, seed, after);
    (moved.is_some(), last)
}

/// As `sign_in_then`, with whether a session was moved (`Some(true)`: the console is locked later).
fn sign_in_then_moved(w: &World, seed: u8, after: Value) -> (Option<bool>, Option<Value>) {
    let code = w.gate.issue_code(Path::Relay, w.now());
    let (mut mine, theirs) = memory_pair();
    let svc = w.serve(theirs);
    let mut v = Viewer::new(Path::Relay, seed);
    mine.send(&reclaim_hello(&v)).unwrap();
    let c = mine.recv(Duration::from_secs(5)).unwrap().unwrap();
    v.on_challenge(&c).unwrap();
    let th = v.th();
    let begin = json!({"t":"enroll-begin","codeProof":b64(&code_client_proof(&code_key(&code.code, &th), &th)),"rpId":RELAY_RP,"origin":RELAY_ORIGIN});
    mine.send(&v.seal(&begin)).unwrap();
    assert_eq!(next(&mut mine, &mut v).unwrap()["t"], "enroll-options");
    let auth = Authenticator::new(seed.wrapping_add(100));
    mine.send(&v.seal(&auth.register(&th, RELAY_RP, RELAY_ORIGIN))).unwrap();
    mine.send(&v.seal(&after)).unwrap();
    let mut last = None;
    while let Some(m) = next(&mut mine, &mut v) {
        let bye = m["t"] == "bye";
        last = Some(m);
        if bye {
            break;
        }
    }
    (svc.join().unwrap(), last)
}

#[test]
fn a_sealed_reclaim_after_a_fresh_sign_in_brings_the_session_back_once() {
    let w = World::new();
    let (started, _) = sign_in_then(&w, 1, json!({"t":"reclaim"}));
    assert!(started, "the session starts once the session is back");
    assert_eq!(w.machine.calls.load(Ordering::SeqCst), 1);
    let logs = w.logs.lock().unwrap().join("\n");
    assert!(logs.contains("brings the user's session back to the console") && logs.contains("is back on the console"), "{logs}");
}

#[test]
fn anything_else_first_brings_nothing_back() {
    let w = World::new();
    let (started, last) = sign_in_then(&w, 2, json!({"t":"ping","n":1}));
    assert!(!started);
    assert_eq!(last.unwrap()["reason"], "protocol");
    assert_eq!(w.machine.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn windows_refusing_ends_with_reclaim_failed() {
    let w = World::new();
    w.machine.fail.store(true, Ordering::SeqCst);
    let (started, last) = sign_in_then(&w, 3, json!({"t":"reclaim"}));
    assert!(!started);
    assert_eq!(last.unwrap()["reason"], "reclaim-failed");
    assert!(w.logs.lock().unwrap().iter().any(|l| l.contains("bringing the session back failed: access denied")));
}

#[test]
fn a_second_attempt_within_a_minute_is_refused_before_windows_is_asked() {
    let w = World::new();
    w.machine.fail.store(true, Ordering::SeqCst);
    let _ = sign_in_then(&w, 4, json!({"t":"reclaim"}));
    let (started, last) = sign_in_then(&w, 5, json!({"t":"reclaim"}));
    assert!(!started);
    assert_eq!(last.unwrap()["reason"], "reclaim-failed");
    assert_eq!(w.machine.calls.load(Ordering::SeqCst), 1, "the limit holds before the call, failed or not");
    assert!(w.logs.lock().unwrap().iter().any(|l| l.contains("less than a minute since the last one")));
}

#[test]
fn someone_signing_in_at_the_machine_meanwhile_is_never_pushed_off_and_costs_no_attempt() {
    let w = World::new();
    w.machine.someone_came.store(true, Ordering::SeqCst);
    let (started, last) = sign_in_then(&w, 7, json!({"t":"reclaim"}));
    assert!(!started);
    assert_eq!(last.unwrap()["reason"], "reclaim-failed");
    assert_eq!(w.machine.calls.load(Ordering::SeqCst), 0);
    // The limit was not touched: the next real attempt goes through at once.
    w.machine.someone_came.store(false, Ordering::SeqCst);
    let (started, _) = sign_in_then(&w, 8, json!({"t":"reclaim"}));
    assert!(started);
    assert_eq!(w.machine.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_session_already_back_is_left_alone() {
    let w = World::new();
    w.machine.at_console.store(true, Ordering::SeqCst);
    let (moved, _) = sign_in_then_moved(&w, 6, json!({"t":"reclaim"}));
    assert_eq!(moved, Some(false), "nothing moved: no lock is owed later");
    assert_eq!(w.machine.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_moved_session_is_reported_as_moved() {
    let w = World::new();
    let (moved, _) = sign_in_then_moved(&w, 9, json!({"t":"reclaim"}));
    assert_eq!(moved, Some(true), "the console a reclaim unlocked is locked again later");
}

#[test]
fn a_reclaim_hello_is_relay_only() {
    use ppm_console_host::viewer_messages::parse_viewer;
    let ok = br#"{"t":"hello","v":1,"path":"relay","clientEph":"AAAA","reclaim":true}"#;
    assert!(parse_viewer(ok).is_ok());
    let direct = br#"{"t":"hello","v":1,"path":"direct","clientEph":"AAAA","reclaim":true}"#;
    assert!(parse_viewer(direct).is_err(), "only the relay brings a session back");
    let plain = br#"{"t":"hello","v":1,"path":"direct","clientEph":"AAAA"}"#;
    assert!(parse_viewer(plain).is_ok(), "an ordinary hello is unchanged");
}
