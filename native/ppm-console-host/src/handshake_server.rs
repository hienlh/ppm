//! The service's side of the handshake (`protocol/PROTOCOL.md` section 2), with no I/O of its own:
//! the caller feeds it frames from either door (the direct WebSocket or a relay pipe record) and
//! sends back what it returns. Clock, randomness and stores are passed in, so the whole flow is
//! tested end to end without a network.

use crate::credential_store::CredentialStore;
use crate::enroll_codes::EnrollCodes;
use crate::handshake::*;
use crate::handshake_checks::{b64, relay_enrollment_origin, unb64, ResumeTicket};
use crate::sealed_frame::*;
use crate::service_messages::{ByeReason, ServiceMsg};
use crate::viewer_messages::{parse_viewer, ViewerMsg};
use crate::webauthn_verify::{verify_assertion, verify_registration, Framing, Registration, ALG_EDDSA, ALG_ES256};
use p256::ecdsa::SigningKey;
use p256::SecretKey;

/// The challenge nonce is good for this long; an `auth`, `enroll-begin` or `resume` after it fails.
pub const NONCE_LIFETIME_MS: u64 = 60_000;
/// From `enroll-options` to `enroll-finish`: the person has to find and touch their authenticator.
pub const ENROLL_FINISH_MS: u64 = 120_000;
pub const HELLO_WITHIN_MS: u64 = 5_000;
pub const WHOLE_HANDSHAKE_MS: u64 = 120_000;

/// What the service is, as the handshake needs it.
pub struct ServiceIdentity {
    pub static_key: SigningKey,
    /// MagicDNS name and `https://<name>:<port>`: what direct passkeys are enrolled under.
    pub direct_rp_id: String,
    pub direct_origin: String,
    pub machine_name: String,
    pub core_version: String,
    pub relay_enabled: bool,
    /// Developer mode only: let a relay passkey be enrolled on `http://localhost:<port>`, which a
    /// browser treats as a secure context. Never set by the installed service.
    pub allow_localhost_relay: bool,
    /// The `tunnel` door, when an admin set one up; `None` refuses every tunnel hello.
    pub tunnel: Option<TunnelDoor>,
}

/// The service's own page on the owner's Cloudflare hostname (security design D19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelDoor {
    /// The hostname, and `https://<hostname>`: what tunnel passkeys are enrolled under.
    pub rp_id: String,
    pub origin: String,
    /// Full rights, as on Tailscale. Off unless an admin turned it on for an account of its own
    /// (D19.0); off, a tunnel session acts with the signed-in user's rights, like the relay.
    pub full: bool,
    /// PPM's own origins, the only pages that may run a passkey ceremony with the door's page framed.
    pub ppm_origins: Vec<String>,
}

/// The PPM origins allowed to frame the tunnel door's ceremonies (none when it is not set up).
pub fn tunnel_framers(id: &ServiceIdentity) -> &[String] {
    id.tunnel.as_ref().map(|t| t.ppm_origins.as_slice()).unwrap_or(&[])
}

/// Everything the handshake reads or changes besides its own state.
pub struct Stores<'a> {
    pub credentials: &'a mut CredentialStore,
    pub codes: &'a mut EnrollCodes,
    pub tickets: &'a mut Vec<ResumeTicket>,
    pub session_active: bool,
}

pub enum Outcome {
    /// Wait for the next frame.
    Continue,
    /// Close after sending what was returned. `count` says whether this is a failed sign-in for
    /// the path's lockout (a wrong passkey, code or proof) rather than, say, an old viewer.
    Rejected { reason: ByeReason, count: bool, detail: String, short: bool },
    Opened(Opened),
}

pub struct Opened {
    pub credential_id: String,
    /// Set when this connection enrolled the passkey it signed in with.
    pub enrolled: bool,
    /// Who issued the code that enrollment used (`EnrollCode::issued_by`); `None` without one.
    pub code_issued_by: Option<String>,
    /// Set when this connection rejoined a session with a ticket; the caller still checks the
    /// session's own rules (device, 60 seconds, eight hours) before handing it over.
    pub resumed: Option<ResumeTicket>,
    pub sealer: Sealer,
    pub opener: Opener,
    /// This connection's transcript hash; per-action confirmations are bound to it.
    pub th: Hash,
}

enum State {
    AwaitHello,
    Challenged { th: Hash, sealer: Sealer, opener: Opener, at_ms: u64 },
    Enrolling { th: Hash, sealer: Sealer, opener: Opener, at_ms: u64, rp_id: String, origin: String, issued_by: String },
    Done,
}

pub struct Handshake {
    path: Path,
    started_ms: u64,
    state: State,
}

type Step = (Vec<Vec<u8>>, Outcome);

fn reject(reason: ByeReason, count: bool, detail: impl Into<String>) -> Outcome {
    Outcome::Rejected { reason, count, detail: detail.into(), short: false }
}

/// Counted toward a short block only, never toward turning the path off for the day.
fn reject_short(reason: ByeReason, detail: impl Into<String>) -> Outcome {
    Outcome::Rejected { reason, count: true, detail: detail.into(), short: true }
}

fn plain_bye(reason: ByeReason) -> Vec<u8> {
    plain_frame(&ServiceMsg::Bye { reason }.to_json()).expect("a bye fits a plain frame")
}

impl Handshake {
    pub fn new(path: Path, now_ms: u64) -> Self {
        Self { path, started_ms: now_ms, state: State::AwaitHello }
    }

    /// When the caller gives up waiting (no `hello` yet: 5 s; otherwise the whole budget).
    pub fn deadline_ms(&self) -> u64 {
        let budget = self.started_ms + WHOLE_HANDSHAKE_MS;
        match &self.state {
            State::AwaitHello => self.started_ms + HELLO_WITHIN_MS,
            // Silence after the challenge holds a handshake slot only while the nonce could still
            // be used, not for the whole budget.
            State::Challenged { at_ms, .. } => (at_ms + NONCE_LIFETIME_MS).min(budget),
            State::Enrolling { at_ms, .. } => (at_ms + ENROLL_FINISH_MS).min(budget + ENROLL_FINISH_MS),
            State::Done => budget,
        }
    }

    pub fn on_frame(&mut self, frame: &[u8], id: &ServiceIdentity, st: &mut Stores, now_ms: u64, random: &mut dyn FnMut(&mut [u8])) -> Step {
        match std::mem::replace(&mut self.state, State::Done) {
            State::AwaitHello => self.on_hello(frame, id, st, now_ms, random),
            State::Challenged { th, mut sealer, mut opener, at_ms } => {
                let msg = match open_control(&mut opener, frame) {
                    Ok(m) => m,
                    Err(e) => return (vec![], reject(ByeReason::Protocol, true, e)),
                };
                if now_ms.saturating_sub(at_ms) > NONCE_LIFETIME_MS {
                    return (seal_bye(&mut sealer, ByeReason::Timeout), reject(ByeReason::Timeout, false, "challenge expired"));
                }
                match msg {
                    ViewerMsg::Auth { cred_id, authenticator_data, client_data_json, signature } => {
                        let checked = (|| {
                            let cred = st.credentials.find_any(&cred_id).ok_or("no such passkey on this path")?.clone();
                            let count = verify_assertion(&cred, self.path, Framing::for_path(self.path, tunnel_framers(id)), &auth_challenge(&th), &unb64(&authenticator_data)?, &unb64(&client_data_json)?, &unb64(&signature)?)?;
                            st.credentials.mark_used(&cred_id, count, now_ms / 1000);
                            st.credentials.remember_backup_eligibility(&cred_id, &unb64(&authenticator_data)?);
                            Ok::<_, String>(())
                        })();
                        match checked {
                            Ok(()) => (vec![], Outcome::Opened(Opened { credential_id: cred_id, enrolled: false, code_issued_by: None, resumed: None, sealer, opener, th })),
                            Err(e) => { let reason = crate::auth_failure::reason(&e); (seal_bye(&mut sealer, reason), reject(reason, true, e)) },
                        }
                    }
                    ViewerMsg::EnrollBegin { code_proof, rp_id, origin } => {
                        let place = match self.path {
                            // The direct page is served by the service itself, so it enrolls under the
                            // service's own name; a viewer that states something else is refused.
                            Path::Direct if rp_id.as_deref().is_some_and(|r| r != id.direct_rp_id) => Err("rpId is not this machine".to_string()),
                            Path::Direct if origin.as_deref().is_some_and(|o| o != id.direct_origin) => Err("origin is not this machine's port".to_string()),
                            Path::Direct => Ok((id.direct_rp_id.clone(), id.direct_origin.clone())),
                            Path::Relay if id.allow_localhost_relay && rp_id.as_deref() == Some("localhost") && origin.as_deref().is_some_and(|o| o.starts_with("http://localhost:")) => {
                                Ok(("localhost".to_string(), origin.clone().unwrap_or_default()))
                            }
                            Path::Relay => relay_enrollment_origin(rp_id.as_deref(), origin.as_deref()),
                            // Like the direct page: served by the service on its own hostname.
                            Path::Tunnel => match &id.tunnel {
                                None => Err("the tunnel door is not set up".to_string()),
                                Some(t) if rp_id.as_deref().is_some_and(|r| r != t.rp_id) => Err("rpId is not this tunnel's hostname".to_string()),
                                Some(t) if origin.as_deref().is_some_and(|o| o != t.origin) => Err("origin is not this tunnel's hostname".to_string()),
                                Some(t) => Ok((t.rp_id.clone(), t.origin.clone())),
                            },
                        };
                        let (rp_id, origin) = match place {
                            Ok(p) => p,
                            Err(e) => return (seal_bye(&mut sealer, ByeReason::AuthFailed), reject(ByeReason::AuthFailed, false, e)),
                        };
                        let Some((key, issued_by)) = unb64(&code_proof).ok().and_then(|p| st.codes.redeem(self.path, &p, &th, now_ms)) else {
                            return (seal_bye(&mut sealer, ByeReason::AuthInvalidCode), reject(ByeReason::AuthInvalidCode, true, "no live code matches"));
                        };
                        let options = ServiceMsg::EnrollOptions {
                            service_proof: b64(&code_service_proof(&key, &th)),
                            rp_id: rp_id.clone(),
                            rp_name: "PPM Console Host".into(),
                            user_id: b64(&user_handle(&point_bytes(&id.static_key.verifying_key().into()))),
                            user_name: id.machine_name.clone(),
                            user_display_name: format!("PPM Console Host on {}", id.machine_name),
                            algs: vec![ALG_ES256, ALG_EDDSA],
                            timeout_ms: ENROLL_FINISH_MS as u32,
                        };
                        let out = vec![seal_json(&mut sealer, &options)];
                        self.state = State::Enrolling { th, sealer, opener, at_ms: now_ms, rp_id, origin, issued_by };
                        (out, Outcome::Continue)
                    }
                    ViewerMsg::Resume { ticket_id, proof } => {
                        let pos = st.tickets.iter().position(|t| t.id == ticket_id && t.path == self.path);
                        let ok = pos.is_some_and(|i| unb64(&proof).is_ok_and(|p| same(&p, &resume_proof(&st.tickets[i].secret, &th))));
                        match (pos, ok) {
                            (Some(i), true) => {
                                let ticket = st.tickets.remove(i);
                                (vec![], Outcome::Opened(Opened { credential_id: ticket.credential_id.clone(), enrolled: false, code_issued_by: None, resumed: Some(ticket), sealer, opener, th }))
                            }
                            _ => (seal_bye(&mut sealer, ByeReason::AuthFailed), reject(ByeReason::AuthFailed, true, "unknown ticket or wrong proof")),
                        }
                    }
                    other => (seal_bye(&mut sealer, ByeReason::Protocol), reject(ByeReason::Protocol, true, format!("{other:?} before the session"))),
                }
            }
            State::Enrolling { th, mut sealer, mut opener, at_ms, rp_id, origin, issued_by } => {
                let msg = match open_control(&mut opener, frame) {
                    Ok(m) => m,
                    Err(e) => return (vec![], reject(ByeReason::Protocol, true, e)),
                };
                if now_ms.saturating_sub(at_ms) > ENROLL_FINISH_MS {
                    return (seal_bye(&mut sealer, ByeReason::Timeout), reject(ByeReason::Timeout, false, "enrollment took too long"));
                }
                let ViewerMsg::EnrollFinish { cred_id, authenticator_data, client_data_json, alg, public_key, name, .. } = msg else {
                    return (seal_bye(&mut sealer, ByeReason::Protocol), reject(ByeReason::Protocol, true, "expected enroll-finish"));
                };
                let result = (|| {
                    let (id_bytes, ad, cd, spki) = (unb64(&cred_id)?, unb64(&authenticator_data)?, unb64(&client_data_json)?, unb64(&public_key)?);
                    let reg = Registration { credential_id: &id_bytes, auth_data: &ad, client_data_json: &cd, alg, public_key_spki: &spki };
                    let mut cred = verify_registration(&reg, self.path, Framing::for_path(self.path, tunnel_framers(id)), &rp_id, &origin, &enroll_challenge(&th), now_ms / 1000)?;
                    cred.name = name.clone();
                    if st.credentials.find_any(&cred.id).is_some_and(|c| c.path != self.path) {
                        return Err("this passkey is already enrolled for the other path".to_string());
                    }
                    let enrolled = cred.id.clone();
                    st.credentials.add(cred)?;
                    Ok(enrolled)
                })();
                match result {
                    Ok(cred_id) => {
                        let out = vec![seal_json(&mut sealer, &ServiceMsg::Enrolled { cred_id: cred_id.clone() })];
                        (out, Outcome::Opened(Opened { credential_id: cred_id, enrolled: true, code_issued_by: Some(issued_by), resumed: None, sealer, opener, th }))
                    }
                    Err(e) => { let reason = crate::auth_failure::reason(&e); (seal_bye(&mut sealer, reason), reject(reason, true, e)) },
                }
            }
            State::Done => (vec![], reject(ByeReason::Protocol, false, "handshake already over")),
        }
    }

    fn on_hello(&mut self, frame: &[u8], id: &ServiceIdentity, st: &Stores, now_ms: u64, random: &mut dyn FnMut(&mut [u8])) -> Step {
        // On the tunnel door anyone on the Internet can send a first frame: junk before a valid hello
        // only costs the sender's own address (the listener's per-address limit), never the door's
        // day-long lockout, which counts failures after a valid hello (security design D19.3).
        let counts = self.path != Path::Tunnel;
        let hello = parse_plain_frame(frame).and_then(|json| parse_viewer(json.as_bytes()));
        let (v, path, client_eph) = match hello {
            Ok(ViewerMsg::Hello { v, path, client_eph, .. }) => (v, path, client_eph),
            Ok(_) => return (vec![plain_bye(ByeReason::Protocol)], reject(ByeReason::Protocol, counts, "first frame was not hello")),
            Err(e) => return (vec![plain_bye(ByeReason::Protocol)], reject(ByeReason::Protocol, counts, e)),
        };
        if v != PROTOCOL_VERSION {
            // Counted: an endless stream of wrong-version hellos is probing, and must not cost nothing.
            let detail = format!("viewer speaks v{v}");
            return (vec![plain_bye(ByeReason::Version)], if counts { reject_short(ByeReason::Version, detail) } else { reject(ByeReason::Version, false, detail) });
        }
        if path != self.path {
            return (vec![plain_bye(ByeReason::Protocol)], reject(ByeReason::Protocol, counts, "hello names the other path"));
        }
        if path == Path::Direct && id.direct_rp_id.is_empty() {
            return (vec![plain_bye(ByeReason::ServiceStopping)], reject(ByeReason::ServiceStopping, false, "the direct name is not known yet"));
        }
        if path == Path::Tunnel && id.tunnel.is_none() {
            return (vec![plain_bye(ByeReason::ServiceStopping)], reject(ByeReason::ServiceStopping, false, "the tunnel door is not set up"));
        }
        if path == Path::Relay && !id.relay_enabled {
            return (vec![plain_bye(ByeReason::RelayDisabled)], reject(ByeReason::RelayDisabled, false, "relay is off"));
        }
        let client_point = match unb64(&client_eph).and_then(|b| parse_point(&b).map(|p| (b, p))) {
            Ok(p) => p,
            Err(e) => return (vec![plain_bye(ByeReason::Protocol)], reject(ByeReason::Protocol, counts, e)),
        };
        let eph = loop {
            let mut seed = [0u8; 32];
            random(&mut seed);
            if let Ok(k) = SecretKey::from_slice(&seed) {
                break k;
            }
        };
        let mut nonce = [0u8; NONCE_LEN];
        random(&mut nonce);
        let client_bytes: [u8; POINT_LEN] = client_point.0.as_slice().try_into().expect("parse_point checked the length");
        let service_eph = point_bytes(&eph.public_key());
        let service_static = point_bytes(&id.static_key.verifying_key().into());
        let th = transcript_hash(path, &client_bytes, &service_eph, &service_static, &nonce);
        let keys = derive_session_keys(&ecdh_shared(&eph, &client_point.1), &th);
        // The page states where passkeys live on the doors the service serves itself; the relay's
        // passkeys keep the origin each was enrolled on.
        let place = match path {
            Path::Direct => Some((id.direct_rp_id.clone(), id.direct_origin.clone())),
            Path::Tunnel => id.tunnel.as_ref().map(|t| (t.rp_id.clone(), t.origin.clone())),
            Path::Relay => None,
        };
        let challenge = ServiceMsg::Challenge {
            v: PROTOCOL_VERSION,
            service_eph: b64(&service_eph),
            service_static: b64(&service_static),
            static_sig: b64(&sign_transcript(&id.static_key, &th)),
            nonce: b64(&nonce),
            rp_id: place.as_ref().map(|p| p.0.clone()),
            origin: place.map(|p| p.1),
            active: st.session_active,
            core_version: id.core_version.clone(),
        };
        let frame = plain_frame(&challenge.to_json()).expect("a challenge fits a plain frame");
        self.state = State::Challenged {
            th,
            sealer: Sealer::new(&keys.service_to_client),
            opener: Opener::new(&keys.client_to_service),
            at_ms: now_ms,
        };
        (vec![frame], Outcome::Continue)
    }
}

fn open_control(opener: &mut Opener, frame: &[u8]) -> Result<ViewerMsg, String> {
    if frame.len() > MAX_PRE_AUTH_FRAME {
        return Err("pre-session frame too large".into());
    }
    let (kind, pt) = opener.open(frame)?;
    if kind != KIND_CONTROL {
        return Err("only control frames before the session".into());
    }
    let msg = parse_viewer(&pt)?;
    if !msg.is_pre_session() {
        return Err("session message before the session".into());
    }
    Ok(msg)
}

pub fn seal_json(sealer: &mut Sealer, msg: &ServiceMsg) -> Vec<u8> {
    sealer.seal(KIND_CONTROL, msg.to_json().as_bytes()).expect("control kind is sealed")
}

/// A sealed `bye`, as the one frame to send before closing.
fn seal_bye(sealer: &mut Sealer, reason: ByeReason) -> Vec<Vec<u8>> {
    vec![seal_json(sealer, &ServiceMsg::Bye { reason })]
}
