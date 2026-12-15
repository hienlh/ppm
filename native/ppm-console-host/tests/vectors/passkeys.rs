//! `passkeys.json`: assertions and registrations the service must accept or refuse, signed with
//! fixed keys so the TypeScript mock service can replay them too.

use super::handshake_frames::{keys, th_for};
use super::{b64, fixed};
use ppm_console_host::handshake::{auth_challenge, enroll_challenge, Hash, Path};
use ppm_console_host::webauthn_verify::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const RELAY_RP: &str = "ppm.example.com";
pub const RELAY_ORIGIN: &str = "https://ppm.example.com";
pub const DIRECT_RP: &str = "hien-pc.tail1234.ts.net";
pub const DIRECT_ORIGIN: &str = "https://hien-pc.tail1234.ts.net:8444";

fn es256_key() -> p256::ecdsa::SigningKey {
    p256::ecdsa::SigningKey::from_slice(&fixed("passkey es256")).unwrap()
}

fn ed_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&fixed("passkey ed25519"))
}

fn client_data(kind: &str, challenge: &Hash, origin: &str) -> Vec<u8> {
    format!(r#"{{"type":"{kind}","challenge":"{}","origin":"{origin}","crossOrigin":false}}"#, b64(challenge)).into_bytes()
}

fn auth_data(rp: &str, flags: u8, count: u32, attested: Option<&[u8]>) -> Vec<u8> {
    let mut ad = Sha256::digest(rp.as_bytes()).to_vec();
    ad.push(flags);
    ad.extend_from_slice(&count.to_be_bytes());
    if let Some(id) = attested {
        ad.extend_from_slice(&[0u8; 16]);
        ad.extend_from_slice(&(id.len() as u16).to_be_bytes());
        ad.extend_from_slice(id);
        // The COSE key follows here; the service never parses it (it takes the SPKI instead).
        ad.extend_from_slice(&[0xa5, 0x01, 0x02]);
    }
    ad
}

fn sign_es256(msg: &[u8], high_s: bool) -> Vec<u8> {
    use p256::ecdsa::signature::Signer;
    let sig: p256::ecdsa::Signature = es256_key().sign(msg);
    let sig = if high_s { p256::ecdsa::Signature::from_scalars(sig.r(), -sig.s()).unwrap() } else { sig };
    sig.to_der().as_bytes().to_vec()
}

fn sign_ed(msg: &[u8]) -> Vec<u8> {
    use ed25519_dalek::Signer;
    ed_key().sign(msg).to_bytes().to_vec()
}

pub fn credentials() -> (Credential, Credential) {
    let es = Credential {
        id: b64(b"es256-credential-id"),
        path: Path::Relay,
        rp_id: RELAY_RP.into(),
        origin: RELAY_ORIGIN.into(),
        alg: ALG_ES256,
        public_key: b64(&ppm_console_host::handshake::point_bytes(&es256_key().verifying_key().into())),
        sign_count: 5, backup_eligible: None,
        enrolled_at: 1_764_547_200,
        name: None,
        last_used_at: None,
    };
    let ed = Credential { id: b64(b"ed25519-credential-id"), alg: ALG_EDDSA, public_key: b64(ed_key().verifying_key().as_bytes()), sign_count: 0, ..es.clone() };
    (es, ed)
}

fn assertion(case: &str, cred: &Credential, verify_path: Path, ad: Vec<u8>, cd: Vec<u8>, ed: bool, tamper: bool, high_s: bool) -> Value {
    let signed = [&ad[..], &Sha256::digest(&cd)[..]].concat();
    let mut sig = if ed { sign_ed(&signed) } else { sign_es256(&signed, high_s) };
    if tamper {
        let last = sig.len() - 1;
        sig[last] ^= 1;
    }
    let th = th_for(Path::Relay, &keys());
    let expect = match verify_assertion(cred, verify_path, Framing::for_path(verify_path, &[]), &auth_challenge(&th), &ad, &cd, &sig) {
        Ok(n) => json!({"ok": n}),
        Err(e) => json!({"error": e}),
    };
    json!({"case": case, "credentialId": cred.id, "verifyPath": verify_path, "authenticatorData": b64(&ad), "clientDataJSON": b64(&cd), "signature": b64(&sig), "expect": expect})
}

fn registration(case: &str, alg: i64, ad_id: &[u8], claimed_id: &[u8], flags: u8, kind: &str) -> Value {
    let th = th_for(Path::Relay, &keys());
    let ch = enroll_challenge(&th);
    let spki = if alg == ALG_EDDSA {
        use ed25519_dalek::pkcs8::EncodePublicKey;
        ed_key().verifying_key().to_public_key_der().unwrap().as_bytes().to_vec()
    } else {
        use p256::pkcs8::EncodePublicKey;
        p256::PublicKey::from(es256_key().verifying_key()).to_public_key_der().unwrap().as_bytes().to_vec()
    };
    let ad = auth_data(RELAY_RP, flags, 0, Some(ad_id));
    let cd = client_data(kind, &ch, RELAY_ORIGIN);
    let reg = Registration { credential_id: claimed_id, auth_data: &ad, client_data_json: &cd, alg, public_key_spki: &spki };
    let expect = match verify_registration(&reg, Path::Relay, Framing::Never, RELAY_RP, RELAY_ORIGIN, &ch, 1_764_547_200) {
        Ok(c) => json!({"ok": c}),
        Err(e) => json!({"error": e}),
    };
    json!({"case": case, "credId": b64(claimed_id), "alg": alg, "publicKey": b64(&spki), "authenticatorData": b64(&ad), "clientDataJSON": b64(&cd), "expect": expect})
}

pub fn passkeys() -> Value {
    let (es, ed) = credentials();
    let th = th_for(Path::Relay, &keys());
    let ch = auth_challenge(&th);
    let mut stale_keys = keys();
    stale_keys.nonce = fixed("an older challenge nonce");
    let stale = auth_challenge(&th_for(Path::Relay, &stale_keys));
    let uvup = FLAG_UP | FLAG_UV;
    let good_cd = client_data("webauthn.get", &ch, RELAY_ORIGIN);
    let a = |case, cred: &Credential, p, ad, cd, ed, t, h| assertion(case, cred, p, ad, cd, ed, t, h);
    json!({
        "about": "Relay-path passkeys. Challenges come from the relay transcript of handshake.json (authChallenge / enrollChallenge). expect.ok is the new signature counter (or the stored credential); expect.error is the service's reason.",
        "authChallenge": b64(&ch),
        "credentials": [es, ed],
        "assertions": [
            a("good ES256, counter goes up", &es, Path::Relay, auth_data(RELAY_RP, uvup, 6, None), good_cd.clone(), false, false, false),
            a("good ES256 with the high-s signature form", &es, Path::Relay, auth_data(RELAY_RP, uvup, 7, None), good_cd.clone(), false, false, true),
            a("good EdDSA, counters both zero", &ed, Path::Relay, auth_data(RELAY_RP, uvup, 0, None), good_cd.clone(), true, false, false),
            a("wrong origin", &es, Path::Relay, auth_data(RELAY_RP, uvup, 6, None), client_data("webauthn.get", &ch, "https://evil.example"), false, false, false),
            a("user not verified", &es, Path::Relay, auth_data(RELAY_RP, FLAG_UP, 6, None), good_cd.clone(), false, false, false),
            a("challenge from an older connection", &es, Path::Relay, auth_data(RELAY_RP, uvup, 6, None), client_data("webauthn.get", &stale, RELAY_ORIGIN), false, false, false),
            a("counter did not go up (replay)", &es, Path::Relay, auth_data(RELAY_RP, uvup, 5, None), good_cd.clone(), false, false, false),
            a("rpIdHash of another site", &es, Path::Relay, auth_data("evil.example", uvup, 6, None), good_cd.clone(), false, false, false),
            a("signature altered", &es, Path::Relay, auth_data(RELAY_RP, uvup, 6, None), good_cd.clone(), false, true, false),
            a("relay passkey presented on the direct path", &es, Path::Direct, auth_data(RELAY_RP, uvup, 6, None), good_cd.clone(), false, false, false),
            a("registration clientData used for an assertion", &es, Path::Relay, auth_data(RELAY_RP, uvup, 6, None), client_data("webauthn.create", &ch, RELAY_ORIGIN), false, false, false),
        ],
        "enrollChallenge": b64(&enroll_challenge(&th)),
        "rpId": RELAY_RP,
        "origin": RELAY_ORIGIN,
        "registrations": [
            registration("good ES256", ALG_ES256, b"new-es256", b"new-es256", uvup | FLAG_AT, "webauthn.create"),
            registration("good EdDSA", ALG_EDDSA, b"new-ed25519", b"new-ed25519", uvup | FLAG_AT, "webauthn.create"),
            registration("claimed id differs from authenticatorData", ALG_ES256, b"new-es256", b"other-id", uvup | FLAG_AT, "webauthn.create"),
            registration("user not verified", ALG_ES256, b"new-es256", b"new-es256", FLAG_UP | FLAG_AT, "webauthn.create"),
            registration("no attested credential data", ALG_ES256, b"new-es256", b"new-es256", uvup, "webauthn.create"),
            registration("assertion clientData used to register", ALG_ES256, b"new-es256", b"new-es256", uvup | FLAG_AT, "webauthn.get"),
            registration("RS256 is not accepted", -257, b"new-es256", b"new-es256", uvup | FLAG_AT, "webauthn.create"),
        ],
        "directRpId": DIRECT_RP,
        "directOrigin": DIRECT_ORIGIN,
    })
}
