//! Enrolled passkeys and the service's own static key, kept in the service's state folder (SYSTEM
//! and Administrators only). Neither is ever sent to PPM; the static key's public half is what the
//! browser pins at enrollment.

use crate::handshake::Path;
use crate::webauthn_verify::Credential;
use p256::ecdsa::SigningKey;
use serde::{Deserialize, Serialize};

/// Enough for every phone and laptop one person owns, on each path.
pub const MAX_PER_PATH: usize = 16;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CredentialStore {
    pub credentials: Vec<Credential>,
    /// Explicit administrator delegation of all service passkeys to one PPM owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ppm_owner_key: Option<String>,
}

impl CredentialStore {
    pub fn find(&self, id: &str, path: Path) -> Option<&Credential> {
        self.credentials.iter().find(|c| c.id == id && c.path == path)
    }

    pub fn find_any(&self, id: &str) -> Option<&Credential> {
        self.credentials.iter().find(|c| c.id == id)
    }

    /// Removes every passkey enrolled on `path`; returns how many there were.
    pub fn remove_path(&mut self, path: Path) -> usize {
        let before = self.credentials.len();
        self.credentials.retain(|c| c.path != path);
        before - self.credentials.len()
    }

    pub fn set_sign_count(&mut self, id: &str, count: u32) {
        if let Some(c) = self.credentials.iter_mut().find(|c| c.id == id) {
            c.sign_count = count;
        }
    }

    /// Call only after signature verification. This migrates pre-backup-flag stores safely.
    pub fn remember_backup_eligibility(&mut self, id: &str, auth_data: &[u8]) {
        if let (Some(c), Some(flags)) = (self.credentials.iter_mut().find(|c| c.id == id), auth_data.get(32)) {
            c.backup_eligible = Some(flags & crate::webauthn_verify::FLAG_BE != 0);
        }
    }

    /// A sign-in with `id` checked out: its new counter, and when (Unix seconds).
    pub fn mark_used(&mut self, id: &str, count: u32, now_secs: u64) {
        if let Some(c) = self.credentials.iter_mut().find(|c| c.id == id) {
            c.sign_count = count;
            c.last_used_at = Some(now_secs);
        }
    }

    /// The passkeys whose id starts with `prefix`.
    pub fn matching(&self, prefix: &str) -> Vec<&Credential> {
        self.credentials.iter().filter(|c| c.id.starts_with(prefix)).collect()
    }

    /// Removes the passkey with exactly this id.
    pub fn remove(&mut self, id: &str) -> Option<Credential> {
        let i = self.credentials.iter().position(|c| c.id == id)?;
        Some(self.credentials.remove(i))
    }

    /// Adds a newly enrolled passkey. Re-enrolling the same id replaces it; a full path refuses.
    pub fn add(&mut self, cred: Credential) -> Result<(), String> {
        self.credentials.retain(|c| c.id != cred.id);
        if self.credentials.iter().filter(|c| c.path == cred.path).count() >= MAX_PER_PATH {
            return Err(format!("already {MAX_PER_PATH} passkeys on this path; remove one first"));
        }
        self.credentials.push(cred);
        Ok(())
    }

    /// A missing file is an empty store. An unreadable one is an error: the service must not start
    /// believing nobody is enrolled and hand out codes against a store it failed to read.
    pub fn load(file: &std::path::Path) -> Result<Self, String> {
        match std::fs::read_to_string(file) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", file.display())),
        }
    }

    pub fn save(&self, file: &std::path::Path) -> std::io::Result<()> {
        write_atomically(file, &serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)
    }
}

/// Temporary file next to the target, then a rename: a crash never leaves half a file.
pub fn write_atomically(file: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, file)
}

/// The service's long-term P-256 key: read it, or make it on the first start. The file holds the
/// 32-byte scalar and nothing else.
pub fn load_or_create_static_key(file: &std::path::Path, random: impl FnOnce(&mut [u8; 32])) -> Result<SigningKey, String> {
    match std::fs::read(file) {
        Ok(bytes) => SigningKey::from_slice(&bytes).map_err(|_| format!("{} is not a P-256 key", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut seed = [0u8; 32];
            random(&mut seed);
            let key = SigningKey::from_slice(&seed).map_err(|_| "random scalar out of range".to_string())?;
            write_atomically(file, &seed).map_err(|e| format!("{}: {e}", file.display()))?;
            Ok(key)
        }
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cred(id: &str, path: Path) -> Credential {
        Credential { id: id.into(), path, rp_id: "r".into(), origin: "https://r".into(), alg: -7, public_key: "AA".into(), sign_count: 0, backup_eligible: None, enrolled_at: 0, name: None, last_used_at: None }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ppm-ch-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn lookups_respect_the_path_and_the_cap_holds() {
        let mut s = CredentialStore::default();
        s.add(cred("a", Path::Relay)).unwrap();
        assert!(s.find("a", Path::Relay).is_some());
        assert!(s.find("a", Path::Direct).is_none());
        for i in 1..MAX_PER_PATH {
            s.add(cred(&format!("r{i}"), Path::Relay)).unwrap();
        }
        assert!(s.add(cred("one-too-many", Path::Relay)).is_err());
        s.add(cred("d", Path::Direct)).unwrap();
        s.add(cred("a", Path::Relay)).unwrap();
        assert_eq!(s.credentials.iter().filter(|c| c.id == "a").count(), 1, "re-enrolling replaces");
    }

    #[test]
    fn the_store_round_trips_and_a_corrupt_file_is_an_error() {
        let dir = scratch("roundtrip");
        let file = dir.join("credentials.json");
        assert_eq!(CredentialStore::load(&file).unwrap(), CredentialStore::default());
        let mut s = CredentialStore::default();
        s.add(cred("a", Path::Direct)).unwrap();
        s.save(&file).unwrap();
        assert_eq!(CredentialStore::load(&file).unwrap(), s);
        std::fs::write(&file, b"[").unwrap();
        assert!(CredentialStore::load(&file).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_static_key_is_made_once_and_then_kept() {
        let dir = scratch("static");
        let file = dir.join("service-static.key");
        let first = load_or_create_static_key(&file, |b| *b = [7u8; 32]).unwrap();
        let again = load_or_create_static_key(&file, |_| panic!("must not make a second key")).unwrap();
        assert_eq!(first.verifying_key(), again.verifying_key());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
