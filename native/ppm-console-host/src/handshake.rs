//! The key schedule both paths share: the direct port (TLS outside) and the relay through PPM (no
//! TLS of our own, PPM and Cloudflare in the middle). `protocol/PROTOCOL.md` is the normative text;
//! this module and the TypeScript viewer must agree byte for byte, which `protocol/vectors/` checks.
//!
//! The whole handshake hangs off one transcript hash `th`:
//! - the service signs it with its static key, so a relay that swaps either ephemeral key is caught
//!   by the browser's pinned copy of that key;
//! - the passkey signs a challenge derived from it, so the same swap breaks the passkey signature
//!   at the service;
//! - the session keys are derived with it as the salt.

use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};

pub const PROTOCOL_VERSION: u32 = 1;
const TRANSCRIPT_LABEL: &[u8] = b"ppm-console-host/1 transcript";
const STATIC_SIG_LABEL: &[u8] = b"ppm-console-host/1 static-sig";
const AUTH_CHALLENGE_LABEL: &[u8] = b"ppm-console-host/1 auth";
const ENROLL_CHALLENGE_LABEL: &[u8] = b"ppm-console-host/1 enroll";
const C2S_INFO: &[u8] = b"ppm-console-host/1 c2s";
const S2C_INFO: &[u8] = b"ppm-console-host/1 s2c";
const CODE_KEY_INFO: &[u8] = b"ppm-console-host/1 enroll-code";
const CODE_CLIENT_LABEL: &[u8] = b"ppm-console-host/1 enroll-client";
const CODE_SERVICE_LABEL: &[u8] = b"ppm-console-host/1 enroll-service";
const RESUME_LABEL: &[u8] = b"ppm-console-host/1 resume";
const CONFIRM_LABEL: &[u8] = b"ppm-console-host/1 confirm";
const ENROLL_CODE_CONFIRM_LABEL: &[u8] = b"ppm-console-host/1 enroll-code-confirm";
const USER_HANDLE_LABEL: &[u8] = b"ppm-console-host/1 user-handle";

/// Length of an uncompressed SEC1 P-256 point (`0x04 || x || y`), the only encoding on the wire.
pub const POINT_LEN: usize = 65;
pub const NONCE_LEN: usize = 32;

/// Which door the viewer came through. A passkey, enrollment code, resume ticket or lockout of one
/// door never counts at another, and each door has its own byte in the transcript hash, so two
/// doors' handshakes can never be confused.
///
/// - `Direct`: the service's own page over Tailscale. Full rights.
/// - `Relay`: through PPM. The direct path's rights, by the owner's choice (security design D18.4).
/// - `Tunnel`: the service's own page on the owner's Cloudflare hostname (D19). The user's rights
///   unless an admin turned full rights on for it; see `TunnelDoor::full`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Path {
    Direct,
    Relay,
    Tunnel,
}

impl Path {
    pub fn byte(self) -> u8 {
        match self {
            Path::Direct => 1,
            Path::Relay => 2,
            Path::Tunnel => 3,
        }
    }
}

pub type Hash = [u8; 32];

fn sha256_parts(parts: &[&[u8]]) -> Hash {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

/// A public key as it travels: 65 bytes, uncompressed, on the curve. Anything else is refused.
pub fn parse_point(bytes: &[u8]) -> Result<PublicKey, String> {
    if bytes.len() != POINT_LEN || bytes[0] != 0x04 {
        return Err("public key must be a 65-byte uncompressed P-256 point".into());
    }
    PublicKey::from_sec1_bytes(bytes).map_err(|_| "public key is not on P-256".to_string())
}

pub fn point_bytes(key: &PublicKey) -> [u8; POINT_LEN] {
    let encoded = key.to_encoded_point(false);
    let mut out = [0u8; POINT_LEN];
    out.copy_from_slice(encoded.as_bytes());
    out
}

/// `th = SHA-256(label || 0x00 || path || clientEph || serviceEph || serviceStatic || nonce)`.
/// Fixed-length fields only, so there is no encoding ambiguity to argue about.
pub fn transcript_hash(path: Path, client_eph: &[u8; POINT_LEN], service_eph: &[u8; POINT_LEN], service_static: &[u8; POINT_LEN], nonce: &[u8; NONCE_LEN]) -> Hash {
    sha256_parts(&[TRANSCRIPT_LABEL, &[0, path.byte()], client_eph, service_eph, service_static, nonce])
}

fn static_sig_message(th: &Hash) -> Vec<u8> {
    [STATIC_SIG_LABEL, &[0u8][..], th].concat()
}

/// ECDSA P-256 / SHA-256 over `label || 0x00 || th`, as the 64-byte `r || s` form WebCrypto verifies.
pub fn sign_transcript(static_key: &SigningKey, th: &Hash) -> [u8; 64] {
    let sig: Signature = static_key.sign(&static_sig_message(th));
    let mut out = [0u8; 64];
    out.copy_from_slice(&sig.to_bytes());
    out
}

pub fn verify_transcript(static_pub: &PublicKey, th: &Hash, sig: &[u8]) -> bool {
    let Ok(sig) = Signature::from_slice(sig) else { return false };
    VerifyingKey::from(static_pub).verify(&static_sig_message(th), &sig).is_ok()
}

/// The 32 bytes the browser hands to `navigator.credentials.get` as `challenge`.
pub fn auth_challenge(th: &Hash) -> Hash {
    sha256_parts(&[AUTH_CHALLENGE_LABEL, &[0], th])
}

/// The 32 bytes the browser hands to `navigator.credentials.create` as `challenge`.
pub fn enroll_challenge(th: &Hash) -> Hash {
    sha256_parts(&[ENROLL_CHALLENGE_LABEL, &[0], th])
}

/// One key per direction, from the ephemeral ECDH secret, salted with the transcript.
pub struct SessionKeys {
    pub client_to_service: [u8; 32],
    pub service_to_client: [u8; 32],
}

pub fn ecdh_shared(own: &SecretKey, peer: &PublicKey) -> [u8; 32] {
    let shared = p256::ecdh::diffie_hellman(own.to_nonzero_scalar(), peer.as_affine());
    let mut out = [0u8; 32];
    out.copy_from_slice(shared.raw_secret_bytes());
    out
}

pub fn derive_session_keys(shared: &[u8; 32], th: &Hash) -> SessionKeys {
    let hk = Hkdf::<Sha256>::new(Some(th), shared);
    let mut c2s = [0u8; 32];
    let mut s2c = [0u8; 32];
    hk.expand(C2S_INFO, &mut c2s).expect("32 bytes is a valid HKDF length");
    hk.expand(S2C_INFO, &mut s2c).expect("32 bytes is a valid HKDF length");
    SessionKeys { client_to_service: c2s, service_to_client: s2c }
}

/// Crockford base32 without `I L O U`: what an enrollment code is written in.
pub const CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
pub const CODE_LEN: usize = 12;

/// Upper-case, drop separators, read `O` as `0` and `I`/`L` as `1`. `None` unless exactly
/// [`CODE_LEN`] characters of the alphabet remain.
pub fn normalize_code(typed: &str) -> Option<String> {
    let mut out = String::with_capacity(CODE_LEN);
    for c in typed.chars() {
        let c = c.to_ascii_uppercase();
        let c = match c {
            '-' | ' ' => continue,
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        };
        if !c.is_ascii() || !CODE_ALPHABET.contains(&(c as u8)) {
            return None;
        }
        out.push(c);
    }
    (out.len() == CODE_LEN).then_some(out)
}

/// Format a code for display: `XXXX-XXXX-XXXX`.
pub fn format_code(normalized: &str) -> String {
    normalized.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-")
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> Hash {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes any key length");
    for p in parts {
        mac.update(p);
    }
    mac.finalize().into_bytes().into()
}

pub fn code_key(normalized_code: &str, th: &Hash) -> Hash {
    let hk = Hkdf::<Sha256>::new(Some(th), normalized_code.as_bytes());
    let mut out = [0u8; 32];
    hk.expand(CODE_KEY_INFO, &mut out).expect("32 bytes is a valid HKDF length");
    out
}

/// What the browser sends to prove it holds the code, bound to this transcript.
pub fn code_client_proof(code_key: &Hash, th: &Hash) -> Hash {
    hmac(code_key, &[CODE_CLIENT_LABEL, &[0], th])
}

/// What the service sends back, so the browser may pin the static key it saw in this transcript.
pub fn code_service_proof(code_key: &Hash, th: &Hash) -> Hash {
    hmac(code_key, &[CODE_SERVICE_LABEL, &[0], th])
}

/// Proof of a resume ticket's secret, bound to the new connection's transcript.
pub fn resume_proof(ticket_secret: &[u8; 32], th: &Hash) -> Hash {
    hmac(ticket_secret, &[RESUME_LABEL, &[0], th])
}

/// The 32 bytes a relay viewer hands to `navigator.credentials.get` to confirm one action on a
/// sensitive surface: bound to this connection (`th`), this session, the surface it is for, and the
/// service's counter and nonce for this confirmation, so it is good for exactly one window.
pub fn confirm_challenge(th: &Hash, session_id: &[u8; 16], surface_byte: u8, n: u32, nonce: &[u8; NONCE_LEN]) -> Hash {
    sha256_parts(&[CONFIRM_LABEL, &[0], th, session_id, &[surface_byte], &n.to_be_bytes(), nonce])
}

/// The 32 bytes a relay viewer hands to `navigator.credentials.get` before it is given a relay
/// enrollment code: a fresh scan for this one request, bound to this connection (`th`), this
/// session and the service's counter and nonce, so neither the sign-in that opened the session nor
/// an earlier request's scan can stand in for it.
pub fn enroll_code_challenge(th: &Hash, session_id: &[u8; 16], n: u32, nonce: &[u8; NONCE_LEN]) -> Hash {
    sha256_parts(&[ENROLL_CODE_CONFIRM_LABEL, &[0], th, session_id, &n.to_be_bytes(), nonce])
}

/// The WebAuthn `user.id` of every passkey enrolled with this service. Derived from the static key,
/// so a viewer that has no pin yet (a frame inside PPM, a new browser profile) reads the pin back
/// from the passkey's `userHandle` instead of enrolling again.
pub fn user_handle(service_static: &[u8; POINT_LEN]) -> Hash {
    sha256_parts(&[USER_HANDLE_LABEL, &[0], service_static])
}

/// Constant-time equality for proofs and hashes.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.ct_eq(b))
}
