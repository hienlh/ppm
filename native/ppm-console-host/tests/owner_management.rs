use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use ppm_console_host::{credential_store::CredentialStore, gatekeeper::Gatekeeper,
    handshake::Path, handshake_checks::b64, handshake_server::ServiceIdentity,
    path_lockout::Lockouts, webauthn_verify::Credential};
use serde_json::{json, Value};

fn fixture() -> (Gatekeeper, SigningKey) {
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let identity = ServiceIdentity { static_key: key.clone(), direct_rp_id: "localhost".into(),
        direct_origin: "http://localhost:9444".into(), machine_name: "test".into(), core_version: "test".into(),
        relay_enabled: true, allow_localhost_relay: true, tunnel: None };
    let credentials = [Some(true), Some(false), None].into_iter().enumerate().map(|(i, be)| Credential {
        id: format!("private-credential-material-{i}"), path: Path::Direct, rp_id: "localhost".into(),
        origin: "http://localhost:9444".into(), alg: -7, public_key: "private-public-key-material".into(),
        sign_count: 0, backup_eligible: be, enrolled_at: i as u64, name: Some(format!("test {i}")), last_used_at: None,
    }).collect();
    (Gatekeeper::new(identity, CredentialStore { credentials, ..Default::default() }, Lockouts::default(), None,
        Box::new(|b| getrandom::getrandom(b).unwrap())), key)
}
fn request(g: &Gatekeeper, v: Value, now: u64) -> Value {
    serde_json::from_str(&g.owner_control(&v.to_string(), now).unwrap()).unwrap()
}
fn signed(g: &Gatekeeper, key: &SigningKey, op: &str, id: &str, now: u64) -> Value {
    let c = request(g, json!({"cmd":"owner-challenge", "operation":op, "id":id}), now);
    assert_eq!(c["ok"], true);
    let payload = json!(["ppm-console-host-owner-v1", c["nonce"], c["machineKey"], op, id]).to_string();
    let sig: Signature = key.sign(payload.as_bytes());
    json!({"cmd":op, "id":id, "nonce":c["nonce"], "signature":b64(&sig.to_bytes())})
}
fn bind(g: &Gatekeeper, key: &SigningKey) {
    g.bind_ppm_owner(Some(&b64(key.verifying_key().to_encoded_point(false).as_bytes()))).unwrap();
}

#[test]
fn unprovisioned_unsigned_and_other_user_keys_are_refused() {
    let (g, key) = fixture();
    let r = signed(&g, &key, "owner-passkeys-list", "", 0);
    assert_eq!(request(&g, r, 1)["ok"], false);
    bind(&g, &key);
    assert_eq!(request(&g, json!({"cmd":"owner-passkeys-list"}), 2)["ok"], false);
    let other = SigningKey::from_slice(&[9;32]).unwrap();
    let r = signed(&g, &other, "owner-passkeys-list", "", 3);
    assert_eq!(request(&g, r, 4)["ok"], false);
    assert!(g.owner_control(r#"{"cmd":"bind-ppm-owner"}"#, 5).is_none());
}

#[test]
fn owner_gets_only_safe_metadata_and_can_revoke_exactly_one() {
    let (g, key) = fixture(); bind(&g, &key);
    let r = signed(&g, &key, "owner-passkeys-list", "", 0);
    let list = request(&g, r, 1);
    assert_eq!(list["passkeys"].as_array().unwrap().len(), 3);
    let text = list.to_string();
    assert!(!text.contains("private-") && !text.contains("publicKey") && !text.contains("origin"));
    assert_eq!(list["passkeys"][0]["synced"], true);
    assert_eq!(list["passkeys"][1]["synced"], false);
    assert!(list["passkeys"][2]["synced"].is_null());
    let id = list["passkeys"][0]["id"].as_str().unwrap();
    let r = signed(&g, &key, "owner-passkey-remove", id, 2);
    assert_eq!(request(&g, r.clone(), 3)["ok"], true);
    assert_eq!(request(&g, r, 4)["ok"], false, "no replay");
    assert_eq!(g.passkeys().len(), 2);
}

#[test]
fn expired_altered_and_rotated_challenges_fail_closed() {
    let (g, key) = fixture(); bind(&g, &key);
    let r = signed(&g, &key, "owner-passkeys-list", "", 0);
    assert_eq!(request(&g, r, 30_001)["ok"], false);
    let mut r = signed(&g, &key, "owner-passkeys-list", "", 40_000);
    r["cmd"] = json!("owner-passkey-remove");
    assert_eq!(request(&g, r, 40_001)["ok"], false);
    let r = signed(&g, &key, "owner-passkeys-list", "", 40_002);
    bind(&g, &SigningKey::from_slice(&[9;32]).unwrap());
    assert_eq!(request(&g, r, 40_003)["ok"], false);
    let r = signed(&g, &key, "owner-passkeys-list", "", 40_004);
    assert_eq!(request(&g, r, 40_005)["ok"], false);
    g.bind_ppm_owner(None).unwrap();
    let r = signed(&g, &key, "owner-passkeys-list", "", 40_006);
    assert_eq!(request(&g, r, 40_007)["ok"], false);
}
