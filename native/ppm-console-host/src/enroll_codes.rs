//! One-time enrollment codes: 12 characters, valid 10 minutes, one path each, used once.
//!
//! A code comes from the installer or the admin command (both write `state\enroll-codes.json`,
//! which only administrators can write), or from a direct-path session asking for a relay code.
//! PPM never issues one. The codes are stored as typed (the HMAC key is derived from them), in the
//! admin-only state folder.

use crate::handshake::{code_client_proof, code_key, same, Hash, Path, CODE_ALPHABET, CODE_LEN};
use serde::{Deserialize, Serialize};

pub const CODE_LIFETIME_MS: u64 = 10 * 60 * 1000;
/// Live codes per path; issuing another drops the oldest.
pub const MAX_LIVE_PER_PATH: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollCode {
    pub code: String,
    pub path: Path,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollCodes {
    pub codes: Vec<EnrollCode>,
}

/// A fresh code from 12 random characters of the code alphabet (60 bits).
pub fn new_code(random: impl FnOnce(&mut [u8; CODE_LEN])) -> String {
    let mut bytes = [0u8; CODE_LEN];
    random(&mut bytes);
    // 256 is a multiple of 32, so taking the low five bits keeps every character equally likely.
    bytes.iter().map(|b| CODE_ALPHABET[(b & 31) as usize] as char).collect()
}

impl EnrollCodes {
    fn forget_expired(&mut self, now_ms: u64) {
        self.codes.retain(|c| c.expires_at_ms > now_ms);
    }

    pub fn issue(&mut self, code: String, path: Path, now_ms: u64) -> EnrollCode {
        self.forget_expired(now_ms);
        while self.codes.iter().filter(|c| c.path == path).count() >= MAX_LIVE_PER_PATH {
            let oldest = self.codes.iter().position(|c| c.path == path).expect("counted above");
            self.codes.remove(oldest);
        }
        let entry = EnrollCode { code, path, expires_at_ms: now_ms + CODE_LIFETIME_MS };
        self.codes.push(entry.clone());
        entry
    }

    /// Finds the live code for `path` whose proof matches, comparing every candidate in constant
    /// time, and removes it: a code works once, whatever happens next.
    pub fn redeem(&mut self, path: Path, proof: &[u8], th: &Hash, now_ms: u64) -> Option<Hash> {
        self.forget_expired(now_ms);
        let mut hit = None;
        for (i, c) in self.codes.iter().enumerate() {
            let key = code_key(&c.code, th);
            let matches = c.path == path && same(&code_client_proof(&key, th), proof);
            if matches && hit.is_none() {
                hit = Some((i, key));
            }
        }
        hit.map(|(i, key)| {
            self.codes.remove(i);
            key
        })
    }

    /// Codes the admin command or the installer wrote since the service started.
    pub fn merge_from_file(&mut self, file: &std::path::Path, now_ms: u64) {
        let Ok(text) = std::fs::read_to_string(file) else { return };
        let Ok(on_disk) = serde_json::from_str::<EnrollCodes>(&text) else { return };
        for c in on_disk.codes {
            let normal = crate::handshake::normalize_code(&c.code);
            if normal.as_deref() == Some(c.code.as_str()) && c.expires_at_ms > now_ms && !self.codes.contains(&c) {
                self.codes.push(c);
            }
        }
        self.forget_expired(now_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handshake::normalize_code;

    const TH: Hash = [3u8; 32];

    fn proof(code: &str) -> Hash {
        code_client_proof(&code_key(code, &TH), &TH)
    }

    #[test]
    fn new_codes_use_only_the_alphabet() {
        let c = new_code(|b| b.iter_mut().enumerate().for_each(|(i, x)| *x = (i * 37) as u8));
        assert_eq!(c.len(), CODE_LEN);
        assert_eq!(normalize_code(&c).as_deref(), Some(c.as_str()));
    }

    #[test]
    fn a_code_works_once_on_its_own_path_within_ten_minutes() {
        let mut codes = EnrollCodes::default();
        codes.issue("7K3M9QXR2ABP".into(), Path::Relay, 0);
        assert!(codes.redeem(Path::Direct, &proof("7K3M9QXR2ABP"), &TH, 1).is_none(), "wrong path");
        assert!(codes.redeem(Path::Relay, &proof("0000000000AB"), &TH, 1).is_none(), "wrong code");
        assert!(codes.redeem(Path::Relay, &proof("7K3M9QXR2ABP"), &TH, 1).is_some());
        assert!(codes.redeem(Path::Relay, &proof("7K3M9QXR2ABP"), &TH, 2).is_none(), "used once");
        codes.issue("7K3M9QXR2ABP".into(), Path::Relay, 0);
        assert!(codes.redeem(Path::Relay, &proof("7K3M9QXR2ABP"), &TH, CODE_LIFETIME_MS).is_none(), "expired");
    }

    #[test]
    fn only_four_codes_live_per_path() {
        let mut codes = EnrollCodes::default();
        for c in ["AAAAAAAAAAA1", "AAAAAAAAAAA2", "AAAAAAAAAAA3", "AAAAAAAAAAA4", "AAAAAAAAAAA5"] {
            codes.issue(c.into(), Path::Direct, 0);
        }
        assert!(codes.redeem(Path::Direct, &proof("AAAAAAAAAAA1"), &TH, 1).is_none(), "the oldest was dropped");
        assert!(codes.redeem(Path::Direct, &proof("AAAAAAAAAAA5"), &TH, 1).is_some());
    }

    #[test]
    fn codes_from_the_admin_file_are_picked_up_and_bad_ones_ignored() {
        let dir = std::env::temp_dir().join(format!("ppm-ch-codes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("enroll-codes.json");
        let on_disk = EnrollCodes {
            codes: vec![
                EnrollCode { code: "7K3M9QXR2ABP".into(), path: Path::Direct, expires_at_ms: 1_000 },
                EnrollCode { code: "lowercase-no".into(), path: Path::Direct, expires_at_ms: 1_000 },
                EnrollCode { code: "AAAAAAAAAAA1".into(), path: Path::Direct, expires_at_ms: 5 },
            ],
        };
        std::fs::write(&file, serde_json::to_vec(&on_disk).unwrap()).unwrap();
        let mut codes = EnrollCodes::default();
        codes.merge_from_file(&file, 10);
        assert_eq!(codes.codes.len(), 1);
        assert!(codes.redeem(Path::Direct, &proof("7K3M9QXR2ABP"), &TH, 11).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
