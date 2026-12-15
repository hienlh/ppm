//! PPM owner bridge to the explicitly admin-bound Console Host. The login token never crosses
//! the pipe. Its domain-separated signing key changes when PPM's login token rotates.
use super::console_host_pipe::{self as pipe, ControlResult, Pipes, CONTROL_TIMEOUT};
use crate::{api, Server};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Passkey {
    pub id: String,
    pub name: Option<String>,
    pub door: String,
    pub created_at: u64,
    pub last_used_at: Option<u64>,
    pub synced: Option<bool>,
}

fn signing_key(token: &str) -> Result<SigningKey, String> {
    if token.is_empty() { return Err("PPM owner authentication is required".into()); }
    let digest = Sha256::digest([b"ppm-console-host-owner-signing-v1\0".as_slice(), token.as_bytes()].concat());
    SigningKey::from_slice(&digest).map_err(|_| "Could not derive owner signing key".into())
}

pub(crate) async fn owner_key(s: &Server) -> Result<SigningKey, String> {
    if !api::auth_enabled(s).await { return Err("Enable PPM authentication before managing passkeys".into()); }
    signing_key(&s.token.get())
}

pub(crate) async fn public_key(s: &Server) -> Result<Value, String> {
    let key = owner_key(s).await?;
    let public = B64.encode(key.verifying_key().to_encoded_point(false).as_bytes());
    Ok(json!({"publicKey":public, "provisioningCommand":format!("ppm-console-host.exe bind-ppm-owner {public} --all-passkeys"),
        "runAs":"An administrator in an elevated Windows terminal",
        "scope":"All existing and future passkeys on this Console Host. Re-provision after changing PPM's password."}))
}

async fn exchange(pipes: &Pipes, request: Value) -> Result<Value, String> {
    match pipe::control_json(pipes, &request, CONTROL_TIMEOUT).await {
        ControlResult::Answer(v) if v.get("ok") == Some(&Value::Bool(true)) => Ok(Value::Object(v)),
        ControlResult::Answer(_) => Err("Console Host refused owner management. An administrator must provision this PPM owner.".into()),
        _ => Err("Console Host owner management is unavailable".into()),
    }
}

async fn managed(s: &Server, cmd: &str, id: &str) -> Result<Value, String> {
    let key = owner_key(s).await?;
    let pipes = pipe::pipes();
    if !pipes.supported { return Err("Console Host passkey management is only available on Windows".into()); }
    let c = exchange(&pipes, json!({"cmd":"owner-challenge", "operation":cmd, "id":id})).await?;
    let nonce = c["nonce"].as_str().filter(|n| n.len() == 43).ok_or("Invalid owner challenge")?;
    let machine = c["machineKey"].as_str().filter(|m| m.len() == 87).ok_or("Invalid service identity")?;
    let payload = json!(["ppm-console-host-owner-v1", nonce, machine, cmd, id]).to_string();
    let signature: Signature = key.sign(payload.as_bytes());
    exchange(&pipes, json!({"cmd":cmd, "id":id, "nonce":nonce, "signature":B64.encode(signature.to_bytes())})).await
}

fn safe_rows(value: &Value) -> Result<Vec<Passkey>, String> {
    let rows: Vec<Passkey> = serde_json::from_value(value.clone()).map_err(|_| "Invalid passkey metadata")?;
    if rows.len() > 48 || rows.iter().any(|p| !valid_id(&p.id) || !["direct", "relay", "tunnel"].contains(&p.door.as_str())
        || p.name.as_ref().is_some_and(|n| n.len() > 1024)) { return Err("Invalid passkey metadata".into()); }
    Ok(rows)
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 43 && B64.decode(id).is_ok_and(|b| b.len() == 32)
}

pub(crate) async fn list(s: &Server) -> Result<Vec<Passkey>, String> {
    let v = managed(s, "owner-passkeys-list", "").await?;
    safe_rows(&v["passkeys"])
}

/// Only the Assistant's card-gated executor calls this; there is no raw HTTP delete route.
pub(crate) async fn remove(s: &Server, id: &str) -> Result<Value, String> {
    if !valid_id(id) { return Err("Use the exact id returned by remote_desktop_passkeys_list".into()); }
    let v = managed(s, "owner-passkey-remove", id).await?;
    let rows = safe_rows(&json!([v["removed"]]))?;
    if rows[0].id != id { return Err("Console Host returned a different passkey".into()); }
    Ok(json!({"removed": rows[0], "endedSession":v["endedSession"].as_bool().unwrap_or(false)}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::{Request, StatusCode}};
    use tower::ServiceExt;

    #[tokio::test]
    async fn owner_http_endpoints_refuse_unauthenticated_and_other_tokens_even_with_global_auth_off() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        api::db(s.clone(), |db| {
            db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('auth', '{\"enabled\":false}')", [])?;
            Ok(())
        }).await.unwrap();
        let app = super::super::console_host::routes().with_state(s.clone());
        for route in ["/api/console-host/passkeys", "/api/console-host/owner-public-key"] {
            for token in [None, Some("different-windows-user")] {
                let mut req = Request::get(route);
                if let Some(token) = token { req = req.header("authorization", format!("Bearer {token}")); }
                assert_eq!(app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap().status(), StatusCode::UNAUTHORIZED);
            }
            let req = Request::get(route).header("authorization", format!("Bearer {}", s.token.get())).body(Body::empty()).unwrap();
            assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
        }
    }
    #[test]
    fn metadata_is_allowlisted_and_selectors_are_not_credential_prefixes() {
        let id = B64.encode([4;32]);
        let rows = safe_rows(&json!([{"id":id,"name":"Phone","door":"direct","createdAt":1,
            "lastUsedAt":null,"synced":null,"credentialId":"SECRET","publicKey":"SECRET"}])).unwrap();
        assert!(!serde_json::to_string(&rows).unwrap().contains("SECRET"));
        assert_eq!(rows[0].synced, None);
        assert!(!valid_id("short-id"));
    }
    #[test]
    fn owner_signing_key_is_stable_domain_separated_and_rotates() {
        assert!(signing_key("").is_err());
        let first = signing_key("scratch-owner-one").unwrap();
        assert_eq!(first.to_bytes(), signing_key("scratch-owner-one").unwrap().to_bytes());
        assert_ne!(first.to_bytes(), signing_key("scratch-owner-two").unwrap().to_bytes());
        assert_ne!(first.to_bytes().as_slice(), Sha256::digest(b"scratch-owner-one").as_slice());
    }
}
