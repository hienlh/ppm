//! Who gets a session, shared by both doors: the lockout check, the handshake, enrollment, resume,
//! and the rule of one session at a time (a newer sign-in replaces the open session). The session
//! loop asks it, per message, what the current session may do.

use crate::credential_store::CredentialStore;
pub use crate::enroll_codes::ADMIN_ISSUER;
use crate::enroll_codes::{new_code, EnrollCode, EnrollCodes, MAX_PER_SESSION};
use crate::frame_link::FrameLink;
use crate::handshake::{confirm_challenge, enroll_code_challenge, Hash, Path};
use crate::handshake_checks::{b64, unb64, ResumeTicket};
use crate::handshake_server::{Handshake, Opened, Outcome, ServiceIdentity, Stores, NONCE_LIFETIME_MS};
use crate::input_approval::Approval;
use crate::service_messages::BlockedReason;
use crate::session_policy::{CONFIRM_WINDOW_MS, RELAY_CONFIRMATIONS};
use crate::webauthn_verify::verify_assertion;
use crate::path_lockout::{Gate, Lockouts};
use crate::sealed_frame::{plain_frame, Opener, Sealer, MAX_PRE_AUTH_FRAME, MAX_VIEWER_FRAME};
use crate::service_messages::{ByeReason, ServiceMsg};
use crate::session_policy::{Decision, SessionPolicy};
use crate::surface::SurfaceKind;
use crate::viewer_messages::ViewerMsg;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::Duration;

#[path = "owner_management.rs"]
mod owner_management;

/// Handshakes in flight per door; past this a newcomer gets `bye{busy}` at once.
pub const MAX_PENDING_PER_PATH: usize = 4;

pub type Random = Box<dyn FnMut(&mut [u8]) + Send>;
pub type Clock = dyn Fn() -> u64 + Send + Sync;

/// Where state is saved. `None` keeps everything in memory (tests).
pub struct StateFiles {
    pub credentials: PathBuf,
    pub lockouts: PathBuf,
}

struct Current {
    id: String,
    policy: SessionPolicy,
    /// Which connection holds it; bumped on every take-over, so a replaced loop sees it is no
    /// longer the holder.
    holder: u64,
    /// Counter and the outstanding challenge of per-action confirmations.
    next_confirm: u32,
    pending_confirm: Option<PendingConfirm>,
    /// Relay codes this session has asked for; kept here rather than in the connection's loop so a
    /// resume does not start the count again.
    codes_issued: u32,
    /// Counter and the outstanding scan a relay session must answer before it is given a code.
    next_code_challenge: u32,
    pending_code: Option<PendingCode>,
}

struct PendingCode {
    n: u32,
    nonce: [u8; 32],
    /// The connection it was given on: its scan is signed over this transcript.
    th: Hash,
    at_ms: u64,
}

struct PendingConfirm {
    n: u32,
    nonce: [u8; 32],
    surface: SurfaceKind,
    instance: u64,
    at_ms: u64,
}

struct State {
    credentials: CredentialStore,
    codes: EnrollCodes,
    tickets: Vec<ResumeTicket>,
    lockouts: Lockouts,
    current: Option<Current>,
    next_holder: u64,
    /// Failed sign-ins on the tunnel door since its last success or code withdrawal (see below).
    tunnel_failures: u32,
}

/// Failed sign-ins on the tunnel door, from anywhere, after which its open enrollment codes are
/// withdrawn. The door itself never closes for them: anyone on the Internet can fail there.
pub const TUNNEL_FAILURES_BEFORE_CODE_REVOKE: u32 = 20;

/// Refusals before a session are logged at most this often per minute; the rest are counted.
const REFUSALS_LOGGED_PER_MINUTE: u32 = 20;
/// Text a viewer controls (an origin, a message type) is cut to this length in the log.
const MAX_LOGGED_DETAIL: usize = 160;

fn clip(s: &str) -> String {
    let mut out: String = s.chars().take(MAX_LOGGED_DETAIL).collect();
    if s.chars().count() > MAX_LOGGED_DETAIL {
        out.push('…');
    }
    out
}

pub struct Gatekeeper {
    owner_challenges: Mutex<std::collections::HashMap<String, (u64, String, String)>>,
    /// Behind a lock because the direct name is only known once Tailscale answers, while the relay
    /// may already be serving.
    identity: RwLock<ServiceIdentity>,
    state: Mutex<State>,
    files: Option<StateFiles>,
    random: Mutex<Random>,
    /// Handshakes in progress, one count per door (indexed by `Path::byte() - 1`).
    pending: [AtomicUsize; 3],
    /// The session that last turned privacy mode on (security design D16).
    privacy_owner: Mutex<Option<String>>,
    /// (minute, logged, skipped): someone hammering the doors must not flush the log.
    refusal_log: Mutex<(u64, u32, u32)>,
}

/// A session handed to one connection.
pub struct Grant {
    pub session_id: String,
    pub holder: u64,
    pub path: Path,
    /// The session acts with the signed-in user's rights only (see `SessionPolicy::capped`).
    pub capped: bool,
    pub resumed: bool,
    pub ticket: ResumeTicket,
    pub sealer: Sealer,
    pub opener: Opener,
    /// This connection's transcript hash: confirmations are bound to it.
    pub th: Hash,
}

impl Gatekeeper {
    pub fn new(identity: ServiceIdentity, credentials: CredentialStore, lockouts: Lockouts, files: Option<StateFiles>, random: Random) -> Self {
        let state = State { credentials, codes: EnrollCodes::default(), tickets: vec![], lockouts, current: None, next_holder: 1, tunnel_failures: 0 };
        Self { owner_challenges: Mutex::new(Default::default()), identity: RwLock::new(identity), state: Mutex::new(state), files, random: Mutex::new(random), pending: [AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0)], privacy_owner: Mutex::new(None), refusal_log: Mutex::new((0, 0, 0)) }
    }

    /// The MagicDNS name and `https://<name>:<port>` direct passkeys are enrolled under.
    pub fn set_direct_name(&self, rp_id: &str, origin: &str) {
        let mut id = self.identity.write().unwrap_or_else(|e| e.into_inner());
        id.direct_rp_id = rp_id.to_string();
        id.direct_origin = origin.to_string();
    }

    /// The tunnel door as saved, at start: nothing else changes.
    pub fn load_tunnel(&self, tunnel: Option<crate::handshake_server::TunnelDoor>) {
        self.identity.write().unwrap_or_else(|e| e.into_inner()).tunnel = tunnel;
    }

    /// An administrator set the tunnel door up again (`Some`) or removed it (`None`). Whatever was
    /// granted under the old setting ends: the open tunnel session (its loop then sees it was
    /// replaced), its resume tickets and open enrollment codes. Passkeys enrolled under the old
    /// hostname go too when the door is removed or its hostname changes; a revocation that left
    /// anything working would revoke nothing.
    pub fn set_tunnel(&self, tunnel: Option<crate::handshake_server::TunnelDoor>, log: &dyn Fn(&str)) -> TunnelChange {
        let old_host = {
            let mut id = self.identity.write().unwrap_or_else(|e| e.into_inner());
            let old = id.tunnel.as_ref().map(|t| t.rp_id.clone());
            id.tunnel = tunnel.clone();
            old
        };
        let mut st = self.lock();
        let ended_session = st.current.as_ref().is_some_and(|c| c.policy.path == Path::Tunnel);
        if ended_session {
            st.current = None;
        }
        st.tickets.retain(|t| t.path != Path::Tunnel);
        st.codes.revoke(Path::Tunnel);
        let host_changed = tunnel.as_ref().map(|t| Some(&t.rp_id) != old_host.as_ref()).unwrap_or(true);
        let removed_passkeys = if host_changed { st.credentials.remove_path(Path::Tunnel) } else { 0 };
        self.save(&st, log);
        TunnelChange { ended_session, removed_passkeys }
    }

    pub fn core_version(&self) -> String {
        self.identity.read().unwrap_or_else(|e| e.into_inner()).core_version.clone()
    }

    /// Log a refusal before a session, at most [`REFUSALS_LOGGED_PER_MINUTE`] a minute.
    fn log_refusal(&self, now_ms: u64, log: &dyn Fn(&str), line: &str) {
        let minute = now_ms / 60_000;
        let mut t = self.refusal_log.lock().unwrap_or_else(|e| e.into_inner());
        if t.0 != minute {
            if t.2 > 0 {
                log(&format!("{} more refusals were not logged in the previous minute", t.2));
            }
            *t = (minute, 0, 0);
        }
        if t.1 < REFUSALS_LOGGED_PER_MINUTE {
            t.1 += 1;
            drop(t);
            log(line);
        } else {
            t.2 += 1;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn random(&self, out: &mut [u8]) {
        (self.random.lock().unwrap_or_else(|e| e.into_inner()))(out)
    }

    fn save(&self, st: &State, log: &dyn Fn(&str)) {
        let Some(f) = &self.files else { return };
        if let Err(e) = st.credentials.save(&f.credentials) {
            log(&format!("could not save passkeys: {e}"));
        }
        if let Err(e) = st.lockouts.save(&f.lockouts) {
            log(&format!("could not save the lockout state: {e}"));
        }
    }

    /// Issue a one-time enrollment code from the admin pipe (the installer, the `enroll-code`
    /// command) or developer mode.
    pub fn issue_code(&self, path: Path, now_ms: u64) -> EnrollCode {
        self.issue_code_by(path, now_ms, ADMIN_ISSUER)
    }

    /// Issue a one-time enrollment code on behalf of `issued_by` (`Relay passkey 1a2b3c4d (Pixel)`,
    /// or [`ADMIN_ISSUER`]), which the enrollment it leads to names in the log.
    pub fn issue_code_by(&self, path: Path, now_ms: u64, issued_by: &str) -> EnrollCode {
        let code = new_code(|b| self.random(b));
        self.lock().codes.issue(code, path, now_ms, issued_by)
    }

    /// A relay enrollment code asked for by a **direct** session, at most [`MAX_PER_SESSION`] times.
    /// A relay session goes through [`Gatekeeper::code_challenge_begin`] and
    /// [`Gatekeeper::issue_confirmed_code`] instead: its viewer is PPM's page, where any script could
    /// ask, so it must scan again for each code and a script cannot get one by itself. The tunnel
    /// door never gets one. The code remembers the session's passkey, so the enrollment it
    /// leads to names it in the log.
    pub fn issue_session_code(&self, g: &Grant, now_ms: u64) -> Result<EnrollCode, BlockedReason> {
        self.issue_session_code_for(g, Path::Relay, now_ms)
    }

    /// A direct authenticated session may invite to its own door or the relay. A relay/tunnel
    /// must never mint a direct code. The explicit request and three-code cap remain required.
    pub fn issue_session_code_for(&self, g: &Grant, target: Path, now_ms: u64) -> Result<EnrollCode, BlockedReason> {
        if target == Path::Tunnel { return Err(BlockedReason::Unsupported); }
        match g.path {
            Path::Direct => {}
            Path::Relay => return Err(BlockedReason::Unsupported),
            Path::Tunnel => return Err(BlockedReason::NeedsDirect),
        }
        let issued_by = {
            let mut st = self.lock();
            let st = &mut *st;
            let Some(c) = st.current.as_mut().filter(|c| c.id == g.session_id && c.holder == g.holder) else {
                return Err(BlockedReason::Unsupported);
            };
            if c.codes_issued >= MAX_PER_SESSION {
                return Err(BlockedReason::RateLimited);
            }
            c.codes_issued += 1;
            issuer_label(&st.credentials, c.policy.credential_id(), g.path)
        };
        Ok(self.issue_code_by(target, now_ms, &issued_by))
    }

    /// A relay session asked for a code: the scan it must answer first. A fresh nonce each time, and
    /// a new request replaces the one before it, so only the latest challenge can be answered.
    /// Refused before any scan when the session has had its three codes.
    pub fn code_challenge_begin(&self, g: &Grant, now_ms: u64) -> Result<(u32, [u8; 32]), BlockedReason> {
        if g.path != Path::Relay {
            return Err(BlockedReason::Unsupported);
        }
        let mut nonce = [0u8; 32];
        self.random(&mut nonce);
        let mut st = self.lock();
        let c = st.current.as_mut().filter(|c| c.id == g.session_id && c.holder == g.holder).ok_or(BlockedReason::Unsupported)?;
        if c.codes_issued >= MAX_PER_SESSION {
            return Err(BlockedReason::RateLimited);
        }
        c.next_code_challenge += 1;
        c.pending_code = Some(PendingCode { n: c.next_code_challenge, nonce, th: g.th, at_ms: now_ms });
        Ok((c.next_code_challenge, nonce))
    }

    /// The scan for a relay code came back. `Ok(Ok(code))`: the code. `Ok(Err(reason))`: refused
    /// without blame: the session has had its three codes, or a genuine scan (its signature checks
    /// out) came back after the challenge's 60 seconds, which a slow authenticator can do. `Err(why)`:
    /// an assertion that does not check out (no challenge was asked for, a stale or replayed one, one
    /// from another connection or passkey, a bad signature), which closes the connection and counts
    /// as a failed sign-in on the relay, like a wrong confirmation. Whatever happens, the challenge
    /// is used up.
    #[allow(clippy::too_many_arguments)]
    pub fn issue_confirmed_code(&self, g: &Grant, n: u32, cred_id: &str, auth_data: &[u8], client_data: &[u8], signature: &[u8], now_ms: u64, log: &dyn Fn(&str)) -> Result<Result<EnrollCode, BlockedReason>, String> {
        let issued_by = {
            let mut st = self.lock();
            let checked = check_code_scan(&mut st, g, n, cred_id, auth_data, client_data, signature, now_ms);
            if checked.is_err() {
                st.lockouts.path(g.path).record_failure(now_ms / 1000);
            }
            self.save(&st, log);
            if !checked? {
                return Ok(Err(BlockedReason::Unsupported));
            }
            let st = &mut *st;
            let c = st.current.as_mut().expect("checked above");
            if c.codes_issued >= MAX_PER_SESSION {
                return Ok(Err(BlockedReason::RateLimited));
            }
            c.codes_issued += 1;
            issuer_label(&st.credentials, c.policy.credential_id(), g.path)
        };
        Ok(Ok(self.issue_code_by(Path::Relay, now_ms, &issued_by)))
    }

    /// The enrollment link for `code` (see [`crate::enroll_codes::enroll_link`]), or `None` when the
    /// page it would open is not known: a relay code with no PPM address, a direct code before the
    /// machine has a MagicDNS name, a tunnel code with no door. `ppm_origin` must already have passed
    /// [`crate::enroll_codes::ppm_link_origin`].
    ///
    /// A relay link without `ppm_origin` falls back only to an address an administrator set (the PPM
    /// addresses given to `set-tunnel`), never to one a relay viewer stated when it enrolled: anyone
    /// with a relay session can enrol a passkey under a domain of their own, and the next QR code
    /// would then send its code there.
    pub fn enroll_link(&self, path: Path, code: &str, ppm_origin: Option<&str>) -> Option<String> {
        let base = match path {
            Path::Relay => ppm_origin.map(str::to_string).or_else(|| {
                let id = self.identity.read().unwrap_or_else(|e| e.into_inner());
                id.tunnel.as_ref().and_then(|t| t.ppm_origins.iter().find_map(|o| crate::enroll_codes::ppm_link_origin(o).ok()))
            }),
            Path::Direct => Some(self.identity.read().unwrap_or_else(|e| e.into_inner()).direct_origin.clone()).filter(|o| o.starts_with("https://")),
            Path::Tunnel => self.identity.read().unwrap_or_else(|e| e.into_inner()).tunnel.as_ref().map(|t| t.origin.clone()),
        }?;
        Some(crate::enroll_codes::enroll_link(&base, path, code))
    }

    /// Every enrolled passkey without its key, oldest first: what `list-passkeys` shows an
    /// administrator. The id is the short form the log uses.
    pub fn passkeys(&self) -> Vec<PasskeySummary> {
        let st = self.lock();
        let mut out: Vec<PasskeySummary> = st.credentials.credentials.iter().map(PasskeySummary::of).collect();
        out.sort_by_key(|p| p.enrolled_at);
        out
    }

    /// Removes the one passkey whose id starts with `prefix` (at least the short form the list and
    /// the log show). The open session it opened ends, and so do its resume tickets: a removal that
    /// left a way back in would remove nothing.
    pub fn remove_passkey(&self, prefix: &str, log: &dyn Fn(&str)) -> Result<(PasskeySummary, bool), String> {
        if prefix.len() < SHORT_ID {
            return Err(format!("give at least the {SHORT_ID} characters list-passkeys shows"));
        }
        let mut st = self.lock();
        let id = match st.credentials.matching(prefix).as_slice() {
            [] => return Err("no passkey starts with that".into()),
            [one] => one.id.clone(),
            _ => return Err("more than one passkey starts with that; give more of its id".into()),
        };
        let removed = st.credentials.remove(&id).expect("matched above");
        let ended = st.current.as_ref().is_some_and(|c| c.policy.credential_id() == id);
        if ended {
            st.current = None;
        }
        st.tickets.retain(|t| t.credential_id != id);
        self.save(&st, log);
        let summary = PasskeySummary::of(&removed);
        log(&format!(
            "admin pipe: removed {:?} passkey {} ({}); open session ended: {ended}",
            summary.path,
            summary.id,
            summary.name.as_deref().map(clip).unwrap_or_else(|| "no device name".into())
        ));
        Ok((summary, ended))
    }

    /// Clear a path's lockout, a turned-off path included (the admin pipe's `reopen`).
    pub fn reopen(&self, path: Path, log: &dyn Fn(&str)) {
        let mut st = self.lock();
        *st.lockouts.path(path) = Default::default();
        self.save(&st, log);
        log(&format!("{path:?} path reopened by an administrator"));
    }

    /// Run the handshake on `link`. Returns the session it opened, or `None` after sending a `bye`.
    pub fn admit(&self, link: &mut dyn FrameLink, path: Path, node_id: Option<&str>, clock: &Clock, log: &dyn Fn(&str)) -> Option<Grant> {
        let slot = &self.pending[(path.byte() - 1) as usize];
        if slot.fetch_add(1, Ordering::SeqCst) >= MAX_PENDING_PER_PATH {
            slot.fetch_sub(1, Ordering::SeqCst);
            let _ = link.send(&plain_frame(&ServiceMsg::Bye { reason: ByeReason::Busy }.to_json()).expect("fits"));
            return None;
        }
        link.set_limit(MAX_PRE_AUTH_FRAME);
        let grant = self.admit_inner(link, path, node_id, clock, log);
        slot.fetch_sub(1, Ordering::SeqCst);
        if grant.is_some() {
            link.set_limit(MAX_VIEWER_FRAME);
        }
        grant
    }

    fn admit_inner(&self, link: &mut dyn FrameLink, path: Path, node_id: Option<&str>, clock: &Clock, log: &dyn Fn(&str)) -> Option<Grant> {
        let gate = self.lock().lockouts.path(path).gate(clock() / 1000);
        if gate != Gate::Open {
            self.log_refusal(clock(), log, &format!("refusing a {path:?} viewer: that path is locked ({gate:?})"));
            let _ = link.send(&plain_frame(&ServiceMsg::Bye { reason: ByeReason::LockedOut }.to_json()).expect("fits"));
            return None;
        }
        let mut hs = Handshake::new(path, clock());
        let opened = loop {
            let now = clock();
            if now >= hs.deadline_ms() {
                log(&format!("{path:?} handshake timed out"));
                return None;
            }
            let frame = match link.recv(Duration::from_millis((hs.deadline_ms() - now).min(500))) {
                Ok(Some(f)) if f.len() <= MAX_PRE_AUTH_FRAME => f,
                Ok(Some(_)) => {
                    log("pre-session frame too large");
                    return None;
                }
                Ok(None) => continue,
                Err(_) => return None,
            };
            let (out, outcome) = {
                let mut st = self.lock();
                let st = &mut *st;
                let mut stores = Stores { credentials: &mut st.credentials, codes: &mut st.codes, tickets: &mut st.tickets, session_active: st.current.is_some() };
                let mut random = self.random.lock().unwrap_or_else(|e| e.into_inner());
                let id = self.identity.read().unwrap_or_else(|e| e.into_inner());
                hs.on_frame(&frame, &id, &mut stores, now, &mut *random)
            };
            for f in &out {
                if link.send(f).is_err() {
                    return None;
                }
            }
            match outcome {
                Outcome::Continue => continue,
                Outcome::Opened(o) => break o,
                Outcome::Rejected { reason, count, detail, short } => {
                    self.log_refusal(now, log, &format!("{path:?} viewer refused ({reason:?}): {}", clip(&detail)));
                    if count && path == Path::Tunnel {
                        // On the tunnel door a failure before sign-in costs only the sender's own
                        // address (the listener's per-address limit, IPv6 by /64): a stranger can
                        // never close the door. Many failures from anywhere withdraw its open
                        // enrollment codes, the one thing guessing from many places could win.
                        let mut st = self.lock();
                        st.tunnel_failures += 1;
                        if st.tunnel_failures >= TUNNEL_FAILURES_BEFORE_CODE_REVOKE {
                            st.tunnel_failures = 0;
                            let n = st.codes.revoke(Path::Tunnel);
                            log(&format!("{TUNNEL_FAILURES_BEFORE_CODE_REVOKE} failed sign-ins on the tunnel door: {n} open tunnel enrollment code(s) withdrawn"));
                        }
                    } else if count {
                        let mut st = self.lock();
                        let lock = st.lockouts.path(path);
                        let after = if short { lock.record_short_failure(now / 1000) } else { lock.record_failure(now / 1000) };
                        if after != Gate::Open {
                            log(&format!("{path:?} path is now locked ({after:?})"));
                        }
                        self.save(&st, log);
                    }
                    return None;
                }
            }
        };
        self.grant(opened, path, node_id, clock(), log)
    }

    fn grant(&self, o: Opened, path: Path, node_id: Option<&str>, now: u64, log: &dyn Fn(&str)) -> Option<Grant> {
        // A tunnel session gets full rights only if an admin gave the door them (D19.0).
        let full_tunnel = path == Path::Tunnel && self.identity.read().unwrap_or_else(|e| e.into_inner()).tunnel.as_ref().is_some_and(|t| t.full);
        let mut st = self.lock();
        let holder = st.next_holder;
        st.next_holder += 1;
        let resumed = o.resumed.is_some();
        let session_id = match o.resumed {
            Some(ticket) => {
                let ok = st.current.as_ref().filter(|c| c.id == ticket.session_id).map(|c| c.policy.may_resume(path, &ticket.credential_id, node_id, now));
                match ok {
                    Some(Ok(())) => {
                        let cur = st.current.as_mut().expect("checked");
                        cur.policy.resumed();
                        cur.holder = holder;
                        // A challenge belongs to the connection it was given on: a resume starts clean.
                        cur.pending_code = None;
                        cur.pending_confirm = None;
                        cur.id.clone()
                    }
                    Some(Err(why)) => {
                        log(&format!("resume refused: {why}"));
                        return None;
                    }
                    None => {
                        log("resume refused: that session is gone");
                        return None;
                    }
                }
            }
            None => {
                let mut id = [0u8; 16];
                drop(st);
                self.random(&mut id);
                st = self.lock();
                let id = b64(&id);
                if st.current.is_some() {
                    log("a newer sign-in replaces the open session");
                }
                st.current = Some(Current { id: id.clone(), policy: if full_tunnel { SessionPolicy::open(path, &o.credential_id, node_id, now).with_full_rights() } else { SessionPolicy::open(path, &o.credential_id, node_id, now) }, holder, next_confirm: 0, pending_confirm: None, codes_issued: 0, next_code_challenge: 0, pending_code: None });
                id
            }
        };
        let mut secret = [0u8; 32];
        let mut tid = [0u8; 16];
        drop(st);
        self.random(&mut secret);
        self.random(&mut tid);
        let ticket = ResumeTicket { id: b64(&tid), secret, session_id: session_id.clone(), path, credential_id: o.credential_id.clone() };
        let mut st = self.lock();
        // Only now is a session really handed over; a refused resume above clears nothing.
        st.lockouts.path(path).record_success();
        if path == Path::Tunnel {
            st.tunnel_failures = 0;
        }
        st.tickets.retain(|t| t.session_id != session_id);
        st.tickets.push(ticket.clone());
        self.save(&st, log);
        if o.enrolled {
            // A passkey nobody recognises later is the sign of a viewer that read a code (D18.4).
            let name = st.credentials.find(&o.credential_id, path).and_then(|c| c.name.clone());
            let by = o.code_issued_by.as_deref().map(|b| format!(" with a code from {b}")).unwrap_or_default();
            log(&format!("{path:?} passkey enrolled: {} ({}){by}", short(&o.credential_id), name.as_deref().map(clip).unwrap_or_else(|| "no device name".into())));
        }
        log(&format!("{path:?} session {} for passkey {}", if resumed { "resumed" } else { "opened" }, short(&o.credential_id)));
        // Read back from the session itself; one that is somehow not ours any more stays capped.
        let capped = st.current.as_ref().filter(|c| c.id == session_id).is_none_or(|c| c.policy.capped());
        drop(st);
        Some(Grant { session_id, holder, path, capped, resumed, ticket, sealer: o.sealer, opener: o.opener, th: o.th })
    }

    /// `g`'s session turned privacy mode on: it is that session's to turn off.
    pub fn claim_privacy(&self, g: &Grant) {
        *self.privacy_owner.lock().unwrap_or_else(|e| e.into_inner()) = Some(g.session_id.clone());
    }

    /// `g`'s session is ending: whether privacy mode, if on, is left with nobody to answer for it,
    /// because `g`'s session owns it or its owner is no longer the open session. A newer session that
    /// turned it on since keeps it. Clears the owner when the answer is yes.
    pub fn privacy_left_behind(&self, g: &Grant) -> bool {
        let current = self.lock().current.as_ref().map(|c| c.id.clone());
        let mut owner = self.privacy_owner.lock().unwrap_or_else(|e| e.into_inner());
        let left = match owner.as_deref() {
            None => true,
            Some(o) if o == g.session_id => true,
            Some(o) => current.as_deref() != Some(o),
        };
        if left {
            *owner = None;
        }
        left
    }

    /// Whether `g` is still the open session (expired or not): false once another sign-in has replaced it.
    pub fn holds(&self, g: &Grant) -> bool {
        self.lock().current.as_ref().is_some_and(|c| c.id == g.session_id && c.holder == g.holder)
    }

    /// Why this connection must stop, if it must: replaced by a newer sign-in, or past eight hours.
    pub fn still_holds(&self, g: &Grant, now_ms: u64) -> Result<(), ByeReason> {
        let st = self.lock();
        match &st.current {
            Some(c) if c.id == g.session_id && c.holder == g.holder => {
                if c.policy.expired(now_ms) { Err(ByeReason::Expired) } else { Ok(()) }
            }
            _ => Err(ByeReason::Replaced),
        }
    }

    pub fn decide(&self, g: &Grant, msg: &ViewerMsg, surface: SurfaceKind, instance: u64, now_ms: u64) -> Decision {
        let st = self.lock();
        match &st.current {
            Some(c) if c.id == g.session_id && c.holder == g.holder => c.policy.decide(msg, surface, instance, now_ms),
            _ => Decision::Drop(None),
        }
    }

    /// Whether input that passed the session rules still goes as guarded input: on the relay, outside
    /// a confirmed sensitive surface, the worker refuses anything aimed at an elevated window.
    pub fn approval(&self, g: &Grant, surface: SurfaceKind, instance: u64, now_ms: u64) -> Option<Approval> {
        let st = self.lock();
        match st.current.as_ref().filter(|c| c.id == g.session_id && c.holder == g.holder) {
            Some(c) => c.policy.approval(surface, instance, now_ms),
            // Not the holder any more: the input must not go anywhere unbound.
            None => Some(Approval { kind: SurfaceKind::Unknown, instance: 0, confirmed: true }),
        }
    }

    /// The console now shows `surface`; a confirmation for another surface ends.
    pub fn note_surface(&self, g: &Grant, surface: SurfaceKind, instance: u64) {
        let mut st = self.lock();
        if let Some(c) = st.current.as_mut().filter(|c| c.id == g.session_id && c.holder == g.holder) {
            c.policy.note_surface(surface, instance);
        }
    }

    /// Issue a confirmation challenge for `surface` (relay sessions, sensitive surfaces only).
    pub fn confirm_begin(&self, g: &Grant, surface: SurfaceKind, instance: u64, refused_target: u64, now_ms: u64) -> Result<(u32, [u8; 32], SurfaceKind), BlockedReason> {
        let mut nonce = [0u8; 32];
        self.random(&mut nonce);
        let mut st = self.lock();
        let c = st.current.as_mut().filter(|c| c.id == g.session_id && c.holder == g.holder).ok_or(BlockedReason::Unsupported)?;
        if c.policy.capped() && !RELAY_CONFIRMATIONS {
            return Err(BlockedReason::NeedsDirect);
        }
        let (target, target_instance) = c.policy.confirm_target(surface, instance, refused_target).ok_or(BlockedReason::Unsupported)?;
        c.next_confirm += 1;
        c.pending_confirm = Some(PendingConfirm { n: c.next_confirm, nonce, surface: target, instance: target_instance, at_ms: now_ms });
        Ok((c.next_confirm, nonce, target))
    }

    /// Check a confirmation and open its window. A wrong one ends the session and counts as a
    /// failed sign-in on the relay.
    #[allow(clippy::too_many_arguments)]
    pub fn confirm_finish(&self, g: &Grant, n: u32, cred_id: &str, auth_data: &[u8], client_data: &[u8], signature: &[u8], now_ms: u64, log: &dyn Fn(&str)) -> Result<(SurfaceKind, u64), String> {
        let mut st = self.lock();
        let result = check_confirm(&mut st, g, n, cred_id, auth_data, client_data, signature, now_ms);
        if result.is_err() {
            st.lockouts.path(g.path).record_failure(now_ms / 1000);
        }
        self.save(&st, log);
        result
    }

    pub fn set_control(&self, g: &Grant, enabled: bool) -> bool {
        let mut st = self.lock();
        match st.current.as_mut() {
            Some(c) if c.id == g.session_id && c.holder == g.holder => {
                c.policy.control = enabled;
                true
            }
            _ => false,
        }
    }

    pub fn expires_at_ms(&self, g: &Grant) -> u64 {
        self.lock().current.as_ref().filter(|c| c.id == g.session_id).map(|c| c.policy.expires_at_ms()).unwrap_or(0)
    }

    pub fn control(&self, g: &Grant) -> bool {
        self.lock().current.as_ref().filter(|c| c.id == g.session_id).map(|c| c.policy.control).unwrap_or(false)
    }

    /// The connection went away: the session waits 60 seconds for a resume, then is forgotten.
    pub fn connection_closed(&self, g: &Grant, now_ms: u64) {
        let mut st = self.lock();
        if let Some(c) = st.current.as_mut().filter(|c| c.id == g.session_id && c.holder == g.holder) {
            c.policy.connection_dropped(now_ms);
        }
    }

    /// Forget a session nobody resumed within the window, and its ticket.
    pub fn sweep(&self, now_ms: u64) {
        let mut st = self.lock();
        let gone = st.current.as_ref().is_some_and(|c| c.policy.abandoned(now_ms));
        if gone {
            let id = st.current.take().map(|c| c.id).unwrap_or_default();
            st.tickets.retain(|t| t.session_id != id);
        }
    }

    pub fn session_open(&self) -> bool {
        self.lock().current.is_some()
    }

    /// Whether some viewer is connected right now: a session is open and its connection has not
    /// dropped (a dropped one waiting for its resume does not count).
    pub fn viewer_connected(&self) -> bool {
        self.lock().current.as_ref().is_some_and(|c| c.policy.connected())
    }

    /// For the control pipe's `status`: the open session and since when, whether each path is
    /// locked, and the direct origin (set only once the direct port is bound). No secrets.
    pub fn overview(&self, now_ms: u64) -> Overview {
        let (direct_origin, tunnel) = {
            let id = self.identity.read().unwrap_or_else(|e| e.into_inner());
            (id.direct_origin.clone(), id.tunnel.as_ref().map(|t| (t.rp_id.clone(), t.full)))
        };
        let mut st = self.lock();
        let session = st.current.as_ref().map(|c| (c.policy.path, c.policy.started_ms()));
        let now = now_ms / 1000;
        let locked = |g: Gate| g != Gate::Open;
        let (locked_direct, locked_relay) = (locked(st.lockouts.path(Path::Direct).gate(now)), locked(st.lockouts.path(Path::Relay).gate(now)));
        let locked_tunnel = locked(st.lockouts.path(Path::Tunnel).gate(now));
        let count = |p: Path| st.credentials.credentials.iter().filter(|c| c.path == p).count();
        let passkeys = [count(Path::Direct), count(Path::Relay), count(Path::Tunnel)];
        Overview { session, locked_direct, locked_relay, locked_tunnel, tunnel, direct_origin: (!direct_origin.is_empty()).then_some(direct_origin), passkeys }
    }
}

/// What changing the tunnel door ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TunnelChange {
    pub ended_session: bool,
    pub removed_passkeys: usize,
}

pub struct Overview {
    pub session: Option<(Path, u64)>,
    pub locked_direct: bool,
    pub locked_relay: bool,
    pub locked_tunnel: bool,
    /// The tunnel door's hostname and whether it has full rights.
    pub tunnel: Option<(String, bool)>,
    pub direct_origin: Option<String>,
    /// Enrolled passkeys per door: direct, relay, tunnel.
    pub passkeys: [usize; 3],
}

#[allow(clippy::too_many_arguments)]
/// How the log names the passkey a session was opened with when it issues a code:
/// `Relay passkey 1a2b3c4d (Pixel)`.
fn issuer_label(credentials: &CredentialStore, cred_id: &str, path: Path) -> String {
    let name = credentials.find(cred_id, path).and_then(|p| p.name.clone());
    format!("{path:?} passkey {} ({})", short(cred_id), name.as_deref().map(clip).unwrap_or_else(|| "no device name".into()))
}

/// The relay session's fresh scan before a code: the latest challenge, given on this connection,
/// signed by the passkey that opened the session, with user verification (`verify_assertion`
/// requires UV). `Ok(true)`: in time. `Ok(false)`: a genuine scan that came back after the
/// challenge's lifetime, which gives no code but is no one's fault.
#[allow(clippy::too_many_arguments)]
fn check_code_scan(st: &mut State, g: &Grant, n: u32, cred_id: &str, auth_data: &[u8], client_data: &[u8], signature: &[u8], now_ms: u64) -> Result<bool, String> {
    let c = st.current.as_mut().filter(|c| c.id == g.session_id && c.holder == g.holder).ok_or("the session is gone")?;
    let p = c.pending_code.take().ok_or("no code was asked for")?;
    if p.n != n {
        return Err(format!("code scan {n}, expected {}", p.n));
    }
    if p.th != g.th {
        return Err("the code scan's challenge was given on another connection".into());
    }
    if cred_id != c.policy.credential_id() {
        return Err("only the passkey that opened the session may ask for a code in it".into());
    }
    let cred = st.credentials.find(cred_id, g.path).ok_or("that passkey is no longer enrolled")?.clone();
    let sid: [u8; 16] = unb64(&g.session_id)?.try_into().map_err(|_| "session id is not 16 bytes".to_string())?;
    let challenge = enroll_code_challenge(&g.th, &sid, n, &p.nonce);
    let count = verify_assertion(&cred, g.path, crate::webauthn_verify::Framing::for_path(g.path, &[]), &challenge, auth_data, client_data, signature)?;
    st.credentials.set_sign_count(cred_id, count);
    st.credentials.remember_backup_eligibility(cred_id, auth_data);
    Ok(now_ms.saturating_sub(p.at_ms) <= NONCE_LIFETIME_MS)
}

fn check_confirm(st: &mut State, g: &Grant, n: u32, cred_id: &str, auth_data: &[u8], client_data: &[u8], signature: &[u8], now_ms: u64) -> Result<(SurfaceKind, u64), String> {
    let c = st.current.as_mut().filter(|c| c.id == g.session_id && c.holder == g.holder).ok_or("the session is gone")?;
    let p = c.pending_confirm.take().ok_or("no confirmation was asked for")?;
    if p.n != n {
        return Err(format!("confirmation {n}, expected {}", p.n));
    }
    if now_ms.saturating_sub(p.at_ms) > NONCE_LIFETIME_MS {
        return Err("the confirmation challenge expired".into());
    }
    if cred_id != c.policy.credential_id() {
        return Err("only the passkey that opened the session may confirm in it".into());
    }
    let cred = st.credentials.find(cred_id, g.path).ok_or("that passkey is no longer enrolled")?.clone();
    let sid: [u8; 16] = unb64(&g.session_id)?.try_into().map_err(|_| "session id is not 16 bytes".to_string())?;
    let challenge = confirm_challenge(&g.th, &sid, p.surface.confirm_byte(), n, &p.nonce);
    // Confirmations are switched off (RELAY_CONFIRMATIONS); were they on, the strictest framing applies.
    let count = verify_assertion(&cred, g.path, crate::webauthn_verify::Framing::for_path(g.path, &[]), &challenge, auth_data, client_data, signature)?;
    st.credentials.set_sign_count(cred_id, count);
    st.credentials.remember_backup_eligibility(cred_id, auth_data);
    let until = now_ms + CONFIRM_WINDOW_MS;
    let c = st.current.as_mut().expect("checked above");
    c.policy.grant_confirm(p.surface, p.instance, until);
    Ok((p.surface, until))
}

/// Characters of a passkey id the log and the passkey list show.
pub const SHORT_ID: usize = 8;

fn short(id: &str) -> &str {
    short_id(id)
}

/// The short form of a passkey id the log, the admin list and the `session` message show.
pub fn short_id(id: &str) -> &str {
    // Ids are base64url (ASCII), so slicing by bytes stays on a character boundary.
    &id[..id.len().min(SHORT_ID)]
}

/// One enrolled passkey as an administrator sees it: never its key.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PasskeySummary {
    pub path: Path,
    /// The first [`SHORT_ID`] characters of its id, as in the log.
    pub id: String,
    pub name: Option<String>,
    /// Unix seconds.
    pub enrolled_at: u64,
    pub last_used_at: Option<u64>,
    /// The page it was enrolled on (for the relay, PPM's address).
    pub origin: String,
}

impl PasskeySummary {
    fn of(c: &crate::webauthn_verify::Credential) -> Self {
        Self { path: c.path, id: short(&c.id).to_string(), name: c.name.clone(), enrolled_at: c.enrolled_at, last_used_at: c.last_used_at, origin: c.origin.clone() }
    }
}
