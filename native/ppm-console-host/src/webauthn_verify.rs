//! Passkey checks done by hand, without attestation: the service only needs to know that the
//! signature came from the key enrolled for this path, with the user verified, over this
//! connection's challenge, from the origin the key was enrolled on.
//!
//! The browser hands over the enrolled public key as SPKI (`getPublicKey()`), so no CBOR is parsed
//! in a SYSTEM process. That claim is trustworthy because `enroll-finish` travels sealed under keys
//! the enrollment code authenticated: a relay cannot swap in a key of its own.

use crate::handshake::{same, Hash, Path};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::pkcs8::DecodePublicKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const FLAG_UP: u8 = 0x01;
pub const FLAG_UV: u8 = 0x04;
pub const FLAG_BE: u8 = 0x08;
pub const FLAG_BS: u8 = 0x10;
pub const FLAG_AT: u8 = 0x40;
/// COSE algorithm ids the service accepts.
pub const ALG_ES256: i64 = -7;
pub const ALG_EDDSA: i64 = -8;
const MAX_CLIENT_DATA: usize = 4096;
const MAX_CREDENTIAL_ID: usize = 1023;

/// One enrolled passkey, as the service stores it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credential {
    /// base64url, as the browser reports it.
    pub id: String,
    pub path: Path,
    pub rp_id: String,
    pub origin: String,
    pub alg: i64,
    /// 65-byte P-256 point for ES256, 32 bytes for EdDSA; base64url.
    pub public_key: String,
    pub sign_count: u32,
    /// Older stores did not record backup eligibility. Learn it only from a verified assertion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_eligible: Option<bool>,
    pub enrolled_at: u64,
    /// The device name the viewer gave at enrollment, if any (shown in the log and passkey list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Unix seconds of the last sign-in with it; `None` until it is used after enrolling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<u64>,
}

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(rename = "crossOrigin", default)]
    cross_origin: Option<bool>,
    /// The framing page's origin, which browsers give for a framed ceremony.
    #[serde(rename = "topOrigin", default)]
    top_origin: Option<String>,
}

/// Who may run a passkey ceremony with this door's page inside their frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Framing<'a> {
    /// The Tailscale door: PPM frames it, from whatever HTTPS origin PPM is opened on.
    AnyHttps,
    /// The relay: never inside another site's frame.
    Never,
    /// The tunnel door: only inside one of PPM's origins given to `set-tunnel` (none: never).
    Only(&'a [String]),
}

impl<'a> Framing<'a> {
    pub fn for_path(path: Path, tunnel_framers: &'a [String]) -> Self {
        match path {
            Path::Direct => Framing::AnyHttps,
            Path::Relay => Framing::Never,
            Path::Tunnel => Framing::Only(tunnel_framers),
        }
    }
}

fn b64(s: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).map_err(|_| "bad base64url".to_string())
}

/// `allow_cross_origin`: only the direct viewer runs framed inside another page (PPM). A relay
/// viewer is PPM's own page; a relay ceremony run from inside some other site's frame is refused.
fn check_client_data(client_data_json: &[u8], kind: &str, challenge: &Hash, origin: &str, framing: Framing) -> Result<(), String> {
    if client_data_json.len() > MAX_CLIENT_DATA {
        return Err("clientDataJSON too large".into());
    }
    let cd: ClientData = serde_json::from_slice(client_data_json).map_err(|_| "clientDataJSON is not JSON".to_string())?;
    if cd.kind != kind {
        return Err(format!("clientDataJSON type is {}, expected {kind}", cd.kind));
    }
    if !same(&b64(&cd.challenge)?, challenge) {
        return Err("challenge does not match this connection".into());
    }
    if cd.origin != origin {
        return Err(format!("origin {} is not the enrolled origin", cd.origin));
    }
    if cd.cross_origin == Some(true) {
        match framing {
            Framing::AnyHttps => {}
            Framing::Never => return Err("a relay ceremony may not run inside another site's frame".into()),
            Framing::Only(framers) => {
                if !cd.top_origin.as_ref().is_some_and(|t| framers.iter().any(|f| f == t)) {
                    return Err("this door may be framed only by the PPM origins it was set up with".into());
                }
            }
        }
    }
    Ok(())
}

fn check_auth_data_head(auth_data: &[u8], rp_id: &str, need: u8) -> Result<u32, String> {
    if auth_data.len() < 37 {
        return Err("authenticatorData too short".into());
    }
    let rp_hash: Hash = Sha256::digest(rp_id.as_bytes()).into();
    if !same(&auth_data[..32], &rp_hash) {
        return Err("rpIdHash does not match".into());
    }
    let flags = auth_data[32];
    if flags & FLAG_BS != 0 && flags & FLAG_BE == 0 {
        return Err("backup state requires backup eligibility".into());
    }
    if flags & FLAG_UP == 0 {
        return Err("user presence flag missing".into());
    }
    if flags & FLAG_UV == 0 {
        return Err("user verification flag missing".into());
    }
    if flags & need != need {
        return Err("attested credential data missing".into());
    }
    Ok(u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]))
}

fn verify_signature(cred: &Credential, signed: &[u8], signature: &[u8]) -> Result<(), String> {
    let key = b64(&cred.public_key)?;
    match cred.alg {
        ALG_ES256 => {
            use p256::ecdsa::signature::Verifier;
            let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(&key).map_err(|_| "stored ES256 key is invalid".to_string())?;
            let sig = p256::ecdsa::Signature::from_der(signature).map_err(|_| "ES256 signature is not DER".to_string())?;
            // Authenticators are free to emit either of the two valid `s` values.
            let sig = sig.normalize_s().unwrap_or(sig);
            vk.verify(signed, &sig).map_err(|_| "signature does not verify".to_string())
        }
        ALG_EDDSA => {
            let key: [u8; 32] = key.try_into().map_err(|_| "stored EdDSA key is not 32 bytes".to_string())?;
            let vk = ed25519_dalek::VerifyingKey::from_bytes(&key).map_err(|_| "stored EdDSA key is invalid".to_string())?;
            let sig = ed25519_dalek::Signature::from_slice(signature).map_err(|_| "EdDSA signature is not 64 bytes".to_string())?;
            vk.verify_strict(signed, &sig).map_err(|_| "signature does not verify".to_string())
        }
        other => Err(format!("algorithm {other} is not accepted")),
    }
}

/// Checks an assertion against the stored credential. Returns the new signature counter, which the
/// caller stores. Synced credentials cannot provide a global monotonic counter across copies.
/// Keep the clone check for device-bound credentials; always verify the challenge and signature.
pub fn verify_assertion(cred: &Credential, path: Path, framing: Framing, challenge: &Hash, auth_data: &[u8], client_data_json: &[u8], signature: &[u8]) -> Result<u32, String> {
    if cred.path != path {
        return Err("this passkey was enrolled for the other path".into());
    }
    check_client_data(client_data_json, "webauthn.get", challenge, &cred.origin, framing)?;
    let count = check_auth_data_head(auth_data, &cred.rp_id, 0)?;
    let backed_up = auth_data[32] & FLAG_BE != 0;
    if cred.backup_eligible.is_some_and(|stored| stored != backed_up) {
        return Err("backup eligibility changed".into());
    }
    if !backed_up && (count != 0 || cred.sign_count != 0) && count <= cred.sign_count {
        return Err("signature counter went backwards".into());
    }
    let cd_hash = Sha256::digest(client_data_json);
    let signed = [auth_data, &cd_hash[..]].concat();
    verify_signature(cred, &signed, signature)?;
    Ok(count)
}

/// What `enroll-finish` carries, decoded from base64url.
pub struct Registration<'a> {
    pub credential_id: &'a [u8],
    pub auth_data: &'a [u8],
    pub client_data_json: &'a [u8],
    pub alg: i64,
    pub public_key_spki: &'a [u8],
}

/// Checks a registration made under this connection's enrollment challenge and returns the record
/// to store.
pub fn verify_registration(reg: &Registration, path: Path, framing: Framing, rp_id: &str, origin: &str, challenge: &Hash, now: u64) -> Result<Credential, String> {
    check_client_data(reg.client_data_json, "webauthn.create", challenge, origin, framing)?;
    let count = check_auth_data_head(reg.auth_data, rp_id, FLAG_AT)?;
    if reg.credential_id.is_empty() || reg.credential_id.len() > MAX_CREDENTIAL_ID {
        return Err("credential id length".into());
    }
    // Attested credential data: aaguid (16) at 37, id length (u16 BE) at 53, id at 55.
    let ad = reg.auth_data;
    if ad.len() < 55 {
        return Err("authenticatorData has no attested credential".into());
    }
    let id_len = u16::from_be_bytes([ad[53], ad[54]]) as usize;
    if ad.len() < 55 + id_len || &ad[55..55 + id_len] != reg.credential_id {
        return Err("credential id differs from the one in authenticatorData".into());
    }
    let raw = match reg.alg {
        ALG_ES256 => {
            let pk = p256::PublicKey::from_public_key_der(reg.public_key_spki).map_err(|_| "ES256 public key is not P-256 SPKI".to_string())?;
            crate::handshake::point_bytes(&pk).to_vec()
        }
        ALG_EDDSA => {
            use ed25519_dalek::pkcs8::DecodePublicKey as _;
            let vk = ed25519_dalek::VerifyingKey::from_public_key_der(reg.public_key_spki).map_err(|_| "EdDSA public key is not Ed25519 SPKI".to_string())?;
            vk.to_bytes().to_vec()
        }
        other => return Err(format!("algorithm {other} is not accepted")),
    };
    Ok(Credential {
        id: URL_SAFE_NO_PAD.encode(reg.credential_id),
        path,
        rp_id: rp_id.to_string(),
        origin: origin.to_string(),
        alg: reg.alg,
        public_key: URL_SAFE_NO_PAD.encode(raw),
        sign_count: count,
        backup_eligible: Some(reg.auth_data[32] & FLAG_BE != 0),
        enrolled_at: now,
        name: None,
        last_used_at: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;

    fn cd(cross: bool, challenge: &Hash) -> Vec<u8> {
        format!(r#"{{"type":"webauthn.get","challenge":"{}","origin":"https://ppm.example.com","crossOrigin":{cross}}}"#, URL_SAFE_NO_PAD.encode(challenge)).into_bytes()
    }

    fn framed_by(top: &str, challenge: &Hash) -> Vec<u8> {
        format!(r#"{{"type":"webauthn.get","challenge":"{}","origin":"https://console.example.com","crossOrigin":true,"topOrigin":"{top}"}}"#, URL_SAFE_NO_PAD.encode(challenge)).into_bytes()
    }

    #[test]
    fn only_the_direct_path_accepts_a_framed_ceremony() {
        let ch = [4u8; 32];
        assert!(check_client_data(&cd(true, &ch), "webauthn.get", &ch, "https://ppm.example.com", Framing::AnyHttps).is_ok());
        assert!(check_client_data(&cd(true, &ch), "webauthn.get", &ch, "https://ppm.example.com", Framing::Never).is_err());
        assert!(check_client_data(&cd(false, &ch), "webauthn.get", &ch, "https://ppm.example.com", Framing::Never).is_ok());
    }

    #[test]
    fn the_tunnel_door_may_be_framed_only_by_its_ppm_origins() {
        let ch = [5u8; 32];
        let ppm = vec!["https://ppm.example.com".to_string()];
        let o = "https://console.example.com";
        assert!(check_client_data(&framed_by("https://ppm.example.com", &ch), "webauthn.get", &ch, o, Framing::Only(&ppm)).is_ok());
        assert!(check_client_data(&framed_by("https://evil.example", &ch), "webauthn.get", &ch, o, Framing::Only(&ppm)).is_err());
        assert!(check_client_data(&framed_by("https://ppm.example.com", &ch), "webauthn.get", &ch, o, Framing::Only(&[])).is_err(), "no origins set up: never framed");
        assert!(check_client_data(&cd(true, &ch).iter().copied().collect::<Vec<u8>>(), "webauthn.get", &ch, "https://ppm.example.com", Framing::Only(&ppm)).is_err(), "a framed ceremony without topOrigin");
    }
}
