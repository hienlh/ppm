//! A test viewer and a software passkey, written from `protocol/PROTOCOL.md`, to drive the
//! service's handshake end to end without a browser.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::SigningKey;
use p256::SecretKey;
use ppm_console_host::handshake::*;
use ppm_console_host::sealed_frame::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub fn b64(b: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(b)
}

pub fn unb64(s: &str) -> Vec<u8> {
    URL_SAFE_NO_PAD.decode(s).unwrap()
}

/// Deterministic "random" bytes for the service, so failures reproduce.
pub fn counter_random(seed: u8) -> impl FnMut(&mut [u8]) {
    let mut n = 0u64;
    move |out: &mut [u8]| {
        for chunk in out.chunks_mut(32) {
            n += 1;
            let block = Sha256::digest([&[seed][..], &n.to_be_bytes()].concat());
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
    }
}

pub struct Viewer {
    pub path: Path,
    eph: SecretKey,
    /// The service static key this viewer pinned at enrollment.
    pub pinned: Option<Vec<u8>>,
    pub th: Option<Hash>,
    pub static_seen: Option<Vec<u8>>,
    sealer: Option<Sealer>,
    opener: Option<Opener>,
}

impl Viewer {
    pub fn new(path: Path, seed: u8) -> Self {
        let eph = SecretKey::from_slice(&Sha256::digest([b'v', seed])).unwrap();
        Self { path, eph, pinned: None, th: None, static_seen: None, sealer: None, opener: None }
    }

    pub fn eph_point(&self) -> Vec<u8> {
        point_bytes(&self.eph.public_key()).to_vec()
    }

    pub fn hello(&self) -> Vec<u8> {
        let j = json!({"t":"hello","v":1,"path":self.path,"clientEph":b64(&self.eph_point())});
        plain_frame(&j.to_string()).unwrap()
    }

    /// Checks the challenge the way the viewer must: static signature, then the pin if there is one.
    pub fn on_challenge(&mut self, frame: &[u8]) -> Result<Value, String> {
        let c: Value = serde_json::from_str(parse_plain_frame(frame)?).map_err(|e| e.to_string())?;
        if c["t"] != "challenge" {
            return Err(format!("not a challenge: {c}"));
        }
        let field = |k: &str| unb64(c[k].as_str().unwrap());
        let (service_eph, service_static, nonce) = (field("serviceEph"), field("serviceStatic"), field("nonce"));
        let th = transcript_hash(self.path, &self.eph_point().try_into().unwrap(), &service_eph.clone().try_into().unwrap(), &service_static.clone().try_into().unwrap(), &nonce.try_into().unwrap());
        let static_pub = parse_point(&service_static)?;
        if !verify_transcript(&static_pub, &th, &field("staticSig")) {
            return Err("static signature does not verify".into());
        }
        if self.pinned.as_ref().is_some_and(|p| p != &service_static) {
            return Err("service static key differs from the pinned one".into());
        }
        let keys = derive_session_keys(&ecdh_shared(&self.eph, &parse_point(&service_eph)?), &th);
        self.sealer = Some(Sealer::new(&keys.client_to_service));
        self.opener = Some(Opener::new(&keys.service_to_client));
        self.th = Some(th);
        self.static_seen = Some(service_static);
        Ok(c)
    }

    pub fn seal(&mut self, msg: &Value) -> Vec<u8> {
        self.sealer.as_mut().unwrap().seal(KIND_CONTROL, msg.to_string().as_bytes()).unwrap()
    }

    pub fn open(&mut self, frame: &[u8]) -> Value {
        let (kind, pt) = self.opener.as_mut().unwrap().open(frame).unwrap();
        assert_eq!(kind, KIND_CONTROL);
        serde_json::from_slice(&pt).unwrap()
    }

    /// Any sealed frame: `(kind, plaintext)`.
    pub fn open_any(&mut self, frame: &[u8]) -> (u8, Vec<u8>) {
        self.opener.as_mut().unwrap().open(frame).unwrap()
    }

    pub fn th(&self) -> Hash {
        self.th.unwrap()
    }
}

/// A software passkey (ES256), with its own signature counter.
pub struct Authenticator {
    key: SigningKey,
    pub id: Vec<u8>,
    pub count: u32,
}

impl Authenticator {
    pub fn new(seed: u8) -> Self {
        Self { key: SigningKey::from_slice(&Sha256::digest([b'a', seed])).unwrap(), id: format!("cred-{seed}").into_bytes(), count: 0 }
    }

    fn client_data(kind: &str, challenge: &Hash, origin: &str) -> Vec<u8> {
        json!({"type": kind, "challenge": b64(challenge), "origin": origin, "crossOrigin": false}).to_string().into_bytes()
    }

    fn auth_data(&self, rp_id: &str, flags: u8, attested: bool) -> Vec<u8> {
        let mut ad = Sha256::digest(rp_id.as_bytes()).to_vec();
        ad.push(flags | if attested { 0x40 } else { 0 });
        ad.extend_from_slice(&self.count.to_be_bytes());
        if attested {
            ad.extend_from_slice(&[0u8; 16]);
            ad.extend_from_slice(&(self.id.len() as u16).to_be_bytes());
            ad.extend_from_slice(&self.id);
            ad.extend_from_slice(&[0xa5]);
        }
        ad
    }

    pub fn register(&self, th: &Hash, rp_id: &str, origin: &str) -> Value {
        use p256::pkcs8::EncodePublicKey;
        let spki = p256::PublicKey::from(self.key.verifying_key()).to_public_key_der().unwrap();
        json!({
            "t": "enroll-finish", "credId": b64(&self.id), "alg": -7, "publicKey": b64(spki.as_bytes()),
            "authenticatorData": b64(&self.auth_data(rp_id, 0x05, true)),
            "clientDataJSON": b64(&Self::client_data("webauthn.create", &enroll_challenge(th), origin)),
        })
    }

    pub fn assert(&mut self, th: &Hash, rp_id: &str, origin: &str) -> Value {
        self.assert_challenge(&auth_challenge(th), rp_id, origin)
    }

    /// An assertion over any 32-byte challenge, as `auth` (callers retag it for `confirm`).
    pub fn assert_challenge(&mut self, challenge: &Hash, rp_id: &str, origin: &str) -> Value {
        self.count += 1;
        let ad = self.auth_data(rp_id, 0x05, false);
        let cd = Self::client_data("webauthn.get", challenge, origin);
        let sig: p256::ecdsa::Signature = self.key.sign(&[&ad[..], &Sha256::digest(&cd)[..]].concat());
        json!({"t":"auth","credId":b64(&self.id),"authenticatorData":b64(&ad),"clientDataJSON":b64(&cd),"signature":b64(sig.to_der().as_bytes())})
    }
}
