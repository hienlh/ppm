//! Admin-delegated PPM owner management. A Windows login alone grants no access.
use super::*;
use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const LIST: &str = "owner-passkeys-list";
const REMOVE: &str = "owner-passkey-remove";
const TTL_MS: u64 = 30_000;

fn selector(machine: &str, credential: &str) -> String {
    b64(&Sha256::digest(format!("ppm-passkey-management-v1\0{machine}\0{credential}")))
}

fn summary(machine: &str, c: &crate::webauthn_verify::Credential) -> Value {
    json!({"id": selector(machine, &c.id), "name": c.name, "door": c.path,
        "createdAt": c.enrolled_at, "lastUsedAt": c.last_used_at, "synced": c.backup_eligible})
}

impl Gatekeeper {
    /// Called only after the admin pipe checks elevation, or explicitly in synthetic dev mode.
    pub fn bind_ppm_owner(&self, key: Option<&str>) -> Result<(), String> {
        if let Some(key) = key {
            VerifyingKey::from_sec1_bytes(&unb64(key)?).map_err(|_| "invalid owner public key")?;
        }
        let mut pending = self.owner_challenges.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = self.lock();
        let old = st.credentials.ppm_owner_key.clone();
        st.credentials.ppm_owner_key = key.map(str::to_owned);
        if let Some(files) = &self.files {
            if st.credentials.save(&files.credentials).is_err() {
                st.credentials.ppm_owner_key = old;
                return Err("could not persist owner binding".into());
            }
        }
        pending.clear();
        Ok(())
    }

    /// Returns None for the ordinary control API. No request or signature is logged.
    pub fn owner_control(&self, line: &str, now: u64) -> Option<String> {
        let v: Value = serde_json::from_str(line).ok()?;
        let cmd = v["cmd"].as_str()?;
        if !matches!(cmd, "owner-challenge" | LIST | REMOVE) { return None; }
        let result = self.owner_request(&v, now);
        Some(match result {
            Ok(v) => v,
            Err(e) => json!({"ok": false, "error": e}),
        }.to_string())
    }

    fn owner_request(&self, v: &Value, now: u64) -> Result<Value, String> {
        let denied = || "PPM owner authorization required".to_owned();
        let cmd = v["cmd"].as_str().ok_or_else(denied)?;
        let machine = b64(self.identity.read().unwrap_or_else(|e| e.into_inner()).static_key.verifying_key().to_encoded_point(false).as_bytes());
        let mut pending = self.owner_challenges.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|_, (at, _, _)| now >= *at && now - *at <= TTL_MS);
        if cmd == "owner-challenge" {
            let op = v["operation"].as_str().ok_or_else(denied)?;
            let id = v["id"].as_str().unwrap_or("");
            if !matches!(op, LIST | REMOVE) || (op == LIST && !id.is_empty())
                || (op == REMOVE && (id.len() != 43 || unb64(id).map_or(true, |b| b.len() != 32))) {
                return Err(denied());
            }
            if pending.len() >= 64 { return Err("owner challenge capacity reached".into()); }
            let mut nonce = [0; 32];
            (self.random.lock().unwrap_or_else(|e| e.into_inner()))(&mut nonce);
            let nonce = b64(&nonce);
            pending.insert(nonce.clone(), (now, op.into(), id.into()));
            return Ok(json!({"ok": true, "nonce": nonce, "machineKey": machine}));
        }
        let nonce = v["nonce"].as_str().ok_or_else(denied)?;
        // Consume before checking the signature: every challenge gets one attempt.
        let (_, op, id) = pending.remove(nonce).ok_or_else(denied)?;
        if op != cmd || v["id"].as_str().unwrap_or("") != id { return Err(denied()); }
        let mut st = self.lock();
        let key = st.credentials.ppm_owner_key.as_deref().ok_or_else(denied)?;
        let key = VerifyingKey::from_sec1_bytes(&unb64(key)?).map_err(|_| denied())?;
        let sig = unb64(v["signature"].as_str().ok_or_else(denied)?).map_err(|_| denied())?;
        let sig = Signature::from_slice(&sig).map_err(|_| denied())?;
        let payload = json!(["ppm-console-host-owner-v1", nonce, machine, cmd, id]).to_string();
        key.verify(payload.as_bytes(), &sig).map_err(|_| denied())?;
        if cmd == LIST {
            let mut rows: Vec<_> = st.credentials.credentials.iter().map(|c| summary(&machine, c)).collect();
            rows.sort_by_key(|c| c["createdAt"].as_u64());
            return Ok(json!({"ok": true, "passkeys": rows}));
        }
        let index = st.credentials.credentials.iter().position(|c| selector(&machine, &c.id) == id)
            .ok_or("passkey not found")?;
        let removed = st.credentials.credentials.remove(index);
        // Do not report success if the revocation would be lost on restart.
        if let Some(files) = &self.files {
            if st.credentials.save(&files.credentials).is_err() {
                st.credentials.credentials.insert(index, removed);
                return Err("could not persist passkey removal".into());
            }
        }
        let ended = st.current.as_ref().is_some_and(|c| c.policy.credential_id() == removed.id);
        if ended { st.current = None; }
        st.tickets.retain(|t| t.credential_id != removed.id);
        Ok(json!({"ok": true, "removed": summary(&machine, &removed), "endedSession": ended}))
    }
}
