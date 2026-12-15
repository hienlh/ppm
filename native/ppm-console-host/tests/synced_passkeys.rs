use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use ppm_console_host::{handshake::Path, webauthn_verify::*};
use sha2::{Digest, Sha256};

fn credential(backup_eligible: Option<bool>) -> (SigningKey, Credential) {
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let c = Credential {
        id: B64.encode(b"test-only"), path: Path::Direct, rp_id: "localhost".into(),
        origin: "http://localhost:8444".into(), alg: ALG_ES256,
        public_key: B64.encode(key.verifying_key().to_encoded_point(false).as_bytes()),
        sign_count: 9, backup_eligible, enrolled_at: 0, name: None, last_used_at: None,
    };
    (key, c)
}

fn assertion(key: &SigningKey, c: &Credential, flags: u8, count: u32, origin: &str, framed: bool) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut ad = Sha256::digest(c.rp_id.as_bytes()).to_vec();
    ad.push(flags | FLAG_UP | FLAG_UV);
    ad.extend(count.to_be_bytes());
    let cd = serde_json::to_vec(&serde_json::json!({"type":"webauthn.get", "challenge": B64.encode([3;32]), "origin":origin, "crossOrigin":framed, "topOrigin":"https://ppm.example"})).unwrap();
    let signed = [ad.as_slice(), &Sha256::digest(&cd)].concat();
    let sig: Signature = key.sign(&signed);
    (ad, cd, sig.to_der().as_bytes().to_vec())
}

#[test]
fn synced_counters_are_not_global_and_legacy_flags_are_supported() {
    for stored in [Some(true), None] {
        let (key, c) = credential(stored);
        for flags in [FLAG_BE, FLAG_BE | FLAG_BS] {
            for count in [0, 4, 9, 10] {
                for framed in [false, true] {
                    let (ad, cd, sig) = assertion(&key, &c, flags, count, &c.origin, framed);
                    assert_eq!(verify_assertion(&c, Path::Direct, Framing::AnyHttps, &[3;32], &ad, &cd, &sig), Ok(count));
                }
            }
        }
    }
}

#[test]
fn synced_credentials_still_require_the_right_door_origin_and_signature() {
    let (key, mut c) = credential(Some(true));
    let (ad, cd, mut sig) = assertion(&key, &c, FLAG_BE | FLAG_BS, 0, &c.origin, false);
    assert!(verify_assertion(&c, Path::Relay, Framing::Never, &[3;32], &ad, &cd, &sig).unwrap_err().contains("other path"));
    let (_, wrong_cd, _) = assertion(&key, &c, FLAG_BE | FLAG_BS, 0, "http://localhost:9444", false);
    assert!(verify_assertion(&c, Path::Direct, Framing::AnyHttps, &[3;32], &ad, &wrong_cd, &sig).unwrap_err().contains("origin"));
    sig[10] ^= 1;
    assert!(verify_assertion(&c, Path::Direct, Framing::AnyHttps, &[3;32], &ad, &cd, &sig).is_err());
    c.path = Path::Relay;
    let (ad, cd, sig) = assertion(&key, &c, FLAG_BE | FLAG_BS, 0, &c.origin, false);
    assert_eq!(verify_assertion(&c, Path::Relay, Framing::Never, &[3;32], &ad, &cd, &sig), Ok(0));
    let (ad, cd, sig) = assertion(&key, &c, FLAG_BE | FLAG_BS, 0, &c.origin, true);
    assert!(verify_assertion(&c, Path::Relay, Framing::Never, &[3;32], &ad, &cd, &sig).is_err());
}

#[test]
fn device_bound_counter_and_backup_flag_invariants_still_fail_closed() {
    let (key, c) = credential(Some(false));
    for (flags, expected) in [(0,"signature counter went backwards"), (FLAG_BS,"backup state requires backup eligibility"), (FLAG_BE,"backup eligibility changed")] {
        let (ad, cd, sig) = assertion(&key, &c, flags, 0, &c.origin, false);
        assert_eq!(verify_assertion(&c, Path::Direct, Framing::AnyHttps, &[3;32], &ad, &cd, &sig).unwrap_err(), expected);
    }
}
