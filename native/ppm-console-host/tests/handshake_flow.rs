//! The handshake end to end: a test viewer and software passkey against the service's state
//! machine, on both paths, through every refusal the design names.

#[allow(dead_code)] // Shared helper: each test file uses part of it.
mod viewer_side;

use p256::ecdsa::SigningKey;
use ppm_console_host::credential_store::CredentialStore;
use ppm_console_host::enroll_codes::EnrollCodes;
use ppm_console_host::handshake::*;
use ppm_console_host::handshake_checks::ResumeTicket;
use ppm_console_host::handshake_server::*;
use ppm_console_host::service_messages::ByeReason;
use serde_json::{json, Value};
use viewer_side::*;

const RP: &str = "hien-pc.tail1234.ts.net";
const ORIGIN: &str = "https://hien-pc.tail1234.ts.net:8444";
const RELAY_RP: &str = "ppm.example.com";
const RELAY_ORIGIN: &str = "https://ppm.example.com";
const DIRECT_CODE: &str = "7K3M9QXR2ABP";
const RELAY_CODE: &str = "AB12CD34EF56";

struct Service {
    id: ServiceIdentity,
    credentials: CredentialStore,
    codes: EnrollCodes,
    tickets: Vec<ResumeTicket>,
    random: Box<dyn FnMut(&mut [u8])>,
}

impl Service {
    fn new() -> Self {
        let id = ServiceIdentity {
            static_key: SigningKey::from_slice(&[9u8; 32]).unwrap(),
            direct_rp_id: RP.into(),
            direct_origin: ORIGIN.into(),
            machine_name: "HIEN-PC".into(),
            core_version: "1.0.0".into(),
            relay_enabled: true,
            allow_localhost_relay: false,
            tunnel: None,
        };
        let mut codes = EnrollCodes::default();
        codes.issue(DIRECT_CODE.into(), Path::Direct, 0, "the admin pipe");
        codes.issue(RELAY_CODE.into(), Path::Relay, 0, "the admin pipe");
        Self { id, credentials: CredentialStore::default(), codes, tickets: vec![], random: Box::new(counter_random(1)) }
    }

    fn feed(&mut self, hs: &mut Handshake, frame: &[u8], now_ms: u64) -> (Vec<Vec<u8>>, Outcome) {
        let mut st = Stores { credentials: &mut self.credentials, codes: &mut self.codes, tickets: &mut self.tickets, session_active: false };
        hs.on_frame(frame, &self.id, &mut st, now_ms, &mut *self.random)
    }

    /// `hello` and `challenge`, checked by the viewer. Returns the handshake waiting for the next frame.
    fn start(&mut self, v: &mut Viewer, now_ms: u64) -> Handshake {
        let mut hs = Handshake::new(v.path, now_ms);
        let (out, outcome) = self.feed(&mut hs, &v.hello(), now_ms);
        assert!(matches!(outcome, Outcome::Continue));
        v.on_challenge(&out[0]).expect("a genuine challenge verifies");
        hs
    }
}

fn opened(o: Outcome) -> Opened {
    match o {
        Outcome::Opened(x) => x,
        Outcome::Rejected { detail, .. } => panic!("refused: {detail}"),
        Outcome::Continue => panic!("still waiting"),
    }
}

fn rejected(o: Outcome) -> (ByeReason, bool, String) {
    match o {
        Outcome::Rejected { reason, count, detail, .. } => (reason, count, detail),
        _ => panic!("expected a refusal"),
    }
}

/// Enroll `auth` with `code` on `v`'s path. The viewer pins the static key once the service proves
/// it holds the code.
fn enroll(svc: &mut Service, v: &mut Viewer, auth: &Authenticator, code: &str, rp: &str, origin: &str) -> Opened {
    let mut hs = svc.start(v, 0);
    let th = v.th();
    let key = code_key(code, &th);
    let mut begin = json!({"t":"enroll-begin","codeProof":b64(&code_client_proof(&key, &th))});
    if v.path == Path::Relay {
        begin["rpId"] = json!(rp);
        begin["origin"] = json!(origin);
    }
    let (out, outcome) = svc.feed(&mut hs, &v.seal(&begin), 10);
    assert!(matches!(outcome, Outcome::Continue));
    let options = v.open(&out[0]);
    assert_eq!(options["t"], "enroll-options");
    assert_eq!(unb64(options["serviceProof"].as_str().unwrap()), code_service_proof(&key, &th), "the service proves the code");
    assert_eq!(options["rpId"], rp);
    v.pinned = v.static_seen.clone();
    let (out, outcome) = svc.feed(&mut hs, &v.seal(&auth.register(&th, rp, origin)), 20);
    assert_eq!(v.open(&out[0])["t"], "enrolled");
    opened(outcome)
}

fn sign_in(svc: &mut Service, v: &mut Viewer, auth: &mut Authenticator, rp: &str, origin: &str, now_ms: u64) -> Outcome {
    let mut hs = svc.start(v, now_ms);
    let msg = auth.assert(&v.th(), rp, origin);
    svc.feed(&mut hs, &v.seal(&msg), now_ms + 100).1
}

#[test]
fn enroll_then_sign_in_on_the_direct_path() {
    let mut svc = Service::new();
    let mut auth = Authenticator::new(1);
    let mut v = Viewer::new(Path::Direct, 1);
    let first = enroll(&mut svc, &mut v, &auth, DIRECT_CODE, RP, ORIGIN);
    assert!(first.enrolled);
    assert_eq!(svc.credentials.credentials.len(), 1);
    let mut again = Viewer::new(Path::Direct, 2);
    again.pinned = v.pinned.clone();
    let session = opened(sign_in(&mut svc, &mut again, &mut auth, RP, ORIGIN, 1_000));
    assert_eq!(session.credential_id, b64(&auth.id));
    assert!(!session.enrolled);
}

#[test]
fn relay_passkeys_and_direct_passkeys_never_open_each_others_door() {
    let mut svc = Service::new();
    let mut relay_auth = Authenticator::new(2);
    let mut direct_auth = Authenticator::new(3);
    enroll(&mut svc, &mut Viewer::new(Path::Relay, 3), &relay_auth, RELAY_CODE, RELAY_RP, RELAY_ORIGIN);
    enroll(&mut svc, &mut Viewer::new(Path::Direct, 4), &direct_auth, DIRECT_CODE, RP, ORIGIN);
    opened(sign_in(&mut svc, &mut Viewer::new(Path::Relay, 5), &mut relay_auth, RELAY_RP, RELAY_ORIGIN, 1_000));
    let (reason, count, _) = rejected(sign_in(&mut svc, &mut Viewer::new(Path::Direct, 6), &mut relay_auth, RELAY_RP, RELAY_ORIGIN, 2_000));
    assert_eq!((reason, count), (ByeReason::AuthWrongPath, true));
    let (reason, _, _) = rejected(sign_in(&mut svc, &mut Viewer::new(Path::Relay, 7), &mut direct_auth, RP, ORIGIN, 3_000));
    assert_eq!(reason, ByeReason::AuthWrongPath);
}

#[test]
fn a_wrong_code_is_a_counted_failure_and_leaves_the_real_code_usable() {
    let mut svc = Service::new();
    let mut v = Viewer::new(Path::Direct, 8);
    let mut hs = svc.start(&mut v, 0);
    let th = v.th();
    let bad = code_client_proof(&code_key("000000000000", &th), &th);
    let (_, outcome) = svc.feed(&mut hs, &v.seal(&json!({"t":"enroll-begin","codeProof":b64(&bad)})), 10);
    assert_eq!(rejected(outcome).1, true);
    enroll(&mut svc, &mut Viewer::new(Path::Direct, 9), &Authenticator::new(4), DIRECT_CODE, RP, ORIGIN);
}

#[test]
fn a_code_for_one_path_does_not_enroll_the_other() {
    let mut svc = Service::new();
    let mut v = Viewer::new(Path::Relay, 10);
    let mut hs = svc.start(&mut v, 0);
    let th = v.th();
    let proof = code_client_proof(&code_key(DIRECT_CODE, &th), &th);
    let begin = json!({"t":"enroll-begin","codeProof":b64(&proof),"rpId":RELAY_RP,"origin":RELAY_ORIGIN});
    assert_eq!(rejected(svc.feed(&mut hs, &v.seal(&begin), 10).1).0, ByeReason::AuthInvalidCode);
}

#[test]
fn a_quick_tunnel_cannot_be_enrolled_on() {
    let mut svc = Service::new();
    let mut v = Viewer::new(Path::Relay, 11);
    let mut hs = svc.start(&mut v, 0);
    let th = v.th();
    let proof = code_client_proof(&code_key(RELAY_CODE, &th), &th);
    let begin = json!({"t":"enroll-begin","codeProof":b64(&proof),"rpId":"abc.trycloudflare.com","origin":"https://abc.trycloudflare.com"});
    let (reason, count, detail) = rejected(svc.feed(&mut hs, &v.seal(&begin), 10).1);
    assert_eq!((reason, count), (ByeReason::AuthFailed, false));
    assert!(detail.contains("quick tunnel"), "{detail}");
}

#[test]
fn an_auth_captured_on_one_connection_is_useless_on_the_next() {
    let mut svc = Service::new();
    let mut auth = Authenticator::new(5);
    enroll(&mut svc, &mut Viewer::new(Path::Direct, 12), &auth, DIRECT_CODE, RP, ORIGIN);
    let mut v = Viewer::new(Path::Direct, 13);
    let mut hs = svc.start(&mut v, 0);
    let captured = v.seal(&auth.assert(&v.th(), RP, ORIGIN));
    opened(svc.feed(&mut hs, &captured, 50).1);
    // A relay replays the captured frame into a new connection of its own.
    let mut attacker = Viewer::new(Path::Direct, 14);
    let mut hs2 = svc.start(&mut attacker, 1_000);
    let (reason, count, _) = rejected(svc.feed(&mut hs2, &captured, 1_050).1);
    assert_eq!((reason, count), (ByeReason::Protocol, true), "the new keys cannot open it");
}

#[test]
fn a_relay_swapping_keys_mid_handshake_is_caught_on_both_sides() {
    let mut svc = Service::new();
    let auth = Authenticator::new(6);
    let mut honest = Viewer::new(Path::Relay, 15);
    enroll(&mut svc, &mut honest, &auth, RELAY_CODE, RELAY_RP, RELAY_ORIGIN);
    // Swap the service's ephemeral key: the static signature no longer matches the transcript.
    let mut v = Viewer::new(Path::Relay, 16);
    v.pinned = honest.pinned.clone();
    let mut hs = Handshake::new(Path::Relay, 0);
    let (out, _) = svc.feed(&mut hs, &v.hello(), 0);
    let mut c: Value = serde_json::from_slice(&out[0][1..]).unwrap();
    c["serviceEph"] = json!(b64(&Viewer::new(Path::Relay, 99).eph_point()));
    let forged = ppm_console_host::sealed_frame::plain_frame(&c.to_string()).unwrap();
    assert!(v.on_challenge(&forged).is_err());
    // Swap the viewer's ephemeral key in hello: the service signs a transcript without the viewer's
    // key, and the viewer stops before it ever asks for a fingerprint.
    let mut v2 = Viewer::new(Path::Relay, 17);
    v2.pinned = honest.pinned.clone();
    let decoy = Viewer::new(Path::Relay, 18);
    let mut hs2 = Handshake::new(Path::Relay, 0);
    let (out, _) = svc.feed(&mut hs2, &decoy.hello(), 0);
    assert!(v2.on_challenge(&out[0]).is_err());
    // A different static key (a fake service) is refused against the pin.
    let mut fake = Service::new();
    fake.id.static_key = SigningKey::from_slice(&[8u8; 32]).unwrap();
    let mut v3 = Viewer::new(Path::Relay, 19);
    v3.pinned = honest.pinned.clone();
    let mut hs3 = Handshake::new(Path::Relay, 0);
    let (out, _) = fake.feed(&mut hs3, &v3.hello(), 0);
    assert!(v3.on_challenge(&out[0]).unwrap_err().contains("pinned"));
}

#[test]
fn an_old_challenge_times_out_without_counting() {
    let mut svc = Service::new();
    let mut auth = Authenticator::new(7);
    enroll(&mut svc, &mut Viewer::new(Path::Direct, 20), &auth, DIRECT_CODE, RP, ORIGIN);
    let mut v = Viewer::new(Path::Direct, 21);
    let mut hs = svc.start(&mut v, 0);
    let msg = auth.assert(&v.th(), RP, ORIGIN);
    let (reason, count, _) = rejected(svc.feed(&mut hs, &v.seal(&msg), NONCE_LIFETIME_MS + 1).1);
    assert_eq!((reason, count), (ByeReason::Timeout, false));
}

#[test]
fn a_signature_counter_going_backwards_is_refused() {
    let mut svc = Service::new();
    let mut auth = Authenticator::new(8);
    enroll(&mut svc, &mut Viewer::new(Path::Direct, 22), &auth, DIRECT_CODE, RP, ORIGIN);
    opened(sign_in(&mut svc, &mut Viewer::new(Path::Direct, 23), &mut auth, RP, ORIGIN, 1_000));
    opened(sign_in(&mut svc, &mut Viewer::new(Path::Direct, 24), &mut auth, RP, ORIGIN, 2_000));
    auth.count -= 2; // a cloned authenticator
    assert_eq!(rejected(sign_in(&mut svc, &mut Viewer::new(Path::Direct, 25), &mut auth, RP, ORIGIN, 3_000)).0, ByeReason::AuthCounter);
}

#[test]
fn a_resume_ticket_works_once() {
    let mut svc = Service::new();
    svc.tickets.push(ResumeTicket { id: "dGlj".into(), secret: [4u8; 32], session_id: "s".into(), path: Path::Direct, credential_id: "c".into() });
    let resume = |svc: &mut Service, seed: u8| {
        let mut v = Viewer::new(Path::Direct, seed);
        let mut hs = svc.start(&mut v, 0);
        let proof = resume_proof(&[4u8; 32], &v.th());
        svc.feed(&mut hs, &v.seal(&json!({"t":"resume","ticketId":"dGlj","proof":b64(&proof)})), 10).1
    };
    assert!(opened(resume(&mut svc, 26)).resumed.is_some());
    assert_eq!(rejected(resume(&mut svc, 27)).0, ByeReason::AuthFailed);
}

#[test]
fn hello_problems_are_answered_in_the_clear() {
    let mut svc = Service::new();
    let v = Viewer::new(Path::Relay, 28);
    let mut on_direct = Handshake::new(Path::Direct, 0);
    assert_eq!(rejected(svc.feed(&mut on_direct, &v.hello(), 0).1).0, ByeReason::Protocol, "hello names the other door");
    let old = ppm_console_host::sealed_frame::plain_frame(&json!({"t":"hello","v":2,"path":"relay","clientEph":b64(&v.eph_point())}).to_string()).unwrap();
    assert_eq!(rejected(svc.feed(&mut Handshake::new(Path::Relay, 0), &old, 0).1).0, ByeReason::Version);
    svc.id.relay_enabled = false;
    let (out, outcome) = svc.feed(&mut Handshake::new(Path::Relay, 0), &v.hello(), 0);
    assert_eq!(rejected(outcome).0, ByeReason::RelayDisabled);
    assert_eq!(serde_json::from_slice::<Value>(&out[0][1..]).unwrap()["reason"], "relay-disabled");
}

#[test]
fn session_messages_before_the_session_are_refused() {
    let mut svc = Service::new();
    let mut v = Viewer::new(Path::Direct, 29);
    let mut hs = svc.start(&mut v, 0);
    let (reason, count, _) = rejected(svc.feed(&mut hs, &v.seal(&json!({"t":"control","enabled":true})), 10).1);
    assert_eq!((reason, count), (ByeReason::Protocol, true));
}
