//! One-time enrollment codes: 12 characters, valid 10 minutes, one path each, used once.
//!
//! A code comes from the admin pipe (the installer and the `enroll-code` command, both elevated) or
//! from a direct or relay session asking for a relay code. PPM never issues one. Codes live only in
//! the service's memory: a code read back from a file could be used again after it was redeemed.
//! Each code remembers who issued it, so the enrollment it leads to can say which device let which
//! device in.

use crate::handshake::{code_client_proof, code_key, same, Hash, Path, CODE_ALPHABET, CODE_LEN};
use serde::{Deserialize, Serialize};

pub const CODE_LIFETIME_MS: u64 = 10 * 60 * 1000;
/// Live codes per path; issuing another drops the oldest.
pub const MAX_LIVE_PER_PATH: usize = 4;
/// Codes one session may ask for. A session that wants more is either spamming or stuck in a loop;
/// an administrator can still issue more through the admin pipe.
pub const MAX_PER_SESSION: u32 = 3;
/// Who issued a code that came through the admin pipe (or developer mode), as the log names it.
pub const ADMIN_ISSUER: &str = "an administrator (admin pipe)";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollCode {
    pub code: String,
    pub path: Path,
    pub expires_at_ms: u64,
    /// Who asked for it, as the log shows it: `the admin pipe`, or `relay passkey 1a2b3c4d (Pixel)`.
    #[serde(default)]
    pub issued_by: String,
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

/// PPM's address as a relay enrollment link may name it: HTTPS on a name that does not change, by
/// the same rule the relay checks a viewer's origin with at enrollment. A trailing `/` is dropped.
pub fn ppm_link_origin(input: &str) -> Result<String, String> {
    let origin = input.trim().trim_end_matches('/');
    let rest = origin.strip_prefix("https://");
    let (host, port) = match rest.map(|r| r.rsplit_once(':')) {
        Some(Some((h, p))) => (Some(h), Some(p)),
        Some(None) => (rest, None),
        None => (None, None),
    };
    let checked = crate::handshake_checks::relay_enrollment_origin(host, Some(origin)).map(|(_, o)| o)?;
    // Stricter than a viewer's origin, since an administrator types this: a trailing dot would slip
    // a quick tunnel's name past the suffix check, and a passkey cannot be bound to an IP address.
    let host = host.unwrap_or_default();
    if host.ends_with('.') || host.split('.').all(|label| !label.is_empty() && label.bytes().all(|b| b.is_ascii_digit())) {
        return Err("PPM's address must be a stable domain name, not an IP address or a name ending in a dot".into());
    }
    if port.is_some_and(|p| p.parse::<u16>().map_or(true, |n| n == 0)) {
        return Err("PPM's address has a port out of range".into());
    }
    Ok(checked)
}

/// The link a phone opens by scanning the installer's QR code. `base` is the page the code is
/// entered on: PPM for the relay (which then opens Remote Desktop on the relay path), the service's
/// own page for the direct path and the tunnel door. The code rides in the fragment, which a browser
/// never sends to a server, so no access log on the way sees it.
pub fn enroll_link(base: &str, path: Path, code: &str) -> String {
    let base = base.trim_end_matches('/');
    match path {
        Path::Relay => format!("{base}/?consoleHostEnrol=relay#code={code}"),
        Path::Direct | Path::Tunnel => format!("{base}/#code={code}"),
    }
}

impl EnrollCodes {
    fn forget_expired(&mut self, now_ms: u64) {
        self.codes.retain(|c| c.expires_at_ms > now_ms);
    }

    pub fn issue(&mut self, code: String, path: Path, now_ms: u64, issued_by: &str) -> EnrollCode {
        self.forget_expired(now_ms);
        // A session's codes never push out an administrator's: the issuer's own oldest code goes
        // first, then the oldest a session asked for, and an administrator's only when nothing else
        // is left to drop.
        while self.codes.iter().filter(|c| c.path == path).count() >= MAX_LIVE_PER_PATH {
            let on_path = |c: &&EnrollCode| c.path == path;
            let victim = self.codes.iter().filter(on_path).position(|c| c.issued_by == issued_by)
                .or_else(|| self.codes.iter().filter(on_path).position(|c| c.issued_by != ADMIN_ISSUER))
                .unwrap_or(0);
            let index = self.codes.iter().enumerate().filter(|(_, c)| c.path == path).nth(victim).map(|(i, _)| i).expect("counted above");
            self.codes.remove(index);
        }
        let entry = EnrollCode { code, path, expires_at_ms: now_ms + CODE_LIFETIME_MS, issued_by: issued_by.to_string() };
        self.codes.push(entry.clone());
        entry
    }

    /// Withdraws every live code for `path`; returns how many there were.
    pub fn revoke(&mut self, path: Path) -> usize {
        let before = self.codes.len();
        self.codes.retain(|c| c.path != path);
        before - self.codes.len()
    }

    /// Finds the live code for `path` whose proof matches, comparing every candidate in constant
    /// time, and removes it: a code works once, whatever happens next. Answers the code's key and
    /// who issued it.
    pub fn redeem(&mut self, path: Path, proof: &[u8], th: &Hash, now_ms: u64) -> Option<(Hash, String)> {
        self.forget_expired(now_ms);
        let mut hit = None;
        for (i, c) in self.codes.iter().enumerate() {
            let key = code_key(&c.code, th);
            let matches = c.path == path && same(&code_client_proof(&key, th), proof);
            if matches && hit.is_none() {
                hit = Some((i, key));
            }
        }
        hit.map(|(i, key)| (key, self.codes.remove(i).issued_by))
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
        codes.issue("7K3M9QXR2ABP".into(), Path::Relay, 0, "the admin pipe");
        assert!(codes.redeem(Path::Direct, &proof("7K3M9QXR2ABP"), &TH, 1).is_none(), "wrong path");
        assert!(codes.redeem(Path::Relay, &proof("0000000000AB"), &TH, 1).is_none(), "wrong code");
        assert!(codes.redeem(Path::Relay, &proof("7K3M9QXR2ABP"), &TH, 1).is_some());
        assert!(codes.redeem(Path::Relay, &proof("7K3M9QXR2ABP"), &TH, 2).is_none(), "used once");
        codes.issue("7K3M9QXR2ABP".into(), Path::Relay, 0, "the admin pipe");
        assert!(codes.redeem(Path::Relay, &proof("7K3M9QXR2ABP"), &TH, CODE_LIFETIME_MS).is_none(), "expired");
    }

    #[test]
    fn only_four_codes_live_per_path() {
        let mut codes = EnrollCodes::default();
        for c in ["AAAAAAAAAAA1", "AAAAAAAAAAA2", "AAAAAAAAAAA3", "AAAAAAAAAAA4", "AAAAAAAAAAA5"] {
            codes.issue(c.into(), Path::Direct, 0, "the admin pipe");
        }
        assert!(codes.redeem(Path::Direct, &proof("AAAAAAAAAAA1"), &TH, 1).is_none(), "the oldest was dropped");
        assert!(codes.redeem(Path::Direct, &proof("AAAAAAAAAAA5"), &TH, 1).is_some());
    }

    #[test]
    fn links_carry_the_code_in_the_fragment_only() {
        assert_eq!(enroll_link("https://pc.example.com/", Path::Relay, "7K3M9QXR2ABP"), "https://pc.example.com/?consoleHostEnrol=relay#code=7K3M9QXR2ABP");
        assert_eq!(enroll_link("https://hien-pc.tail1.ts.net:8444", Path::Direct, "7K3M9QXR2ABP"), "https://hien-pc.tail1.ts.net:8444/#code=7K3M9QXR2ABP");
        for path in [Path::Relay, Path::Direct, Path::Tunnel] {
            let link = enroll_link("https://a.example.com", path, "7K3M9QXR2ABP");
            assert!(!link.split('#').next().unwrap().contains("7K3M9QXR2ABP"), "{link}");
        }
    }

    #[test]
    fn a_relay_link_points_only_at_a_stable_https_ppm() {
        assert_eq!(ppm_link_origin(" https://PC.Example.com/ ").as_deref(), Ok("https://pc.example.com"));
        assert_eq!(ppm_link_origin("https://pc.example.com:8443").as_deref(), Ok("https://pc.example.com:8443"));
        for bad in ["http://pc.example.com", "https://x.trycloudflare.com", "https://x.trycloudflare.com.", "https://pc.example.com/app", "https://localhost", "pc.example.com", "", "https://192.168.1.5", "https://pc.example.com:0", "https://pc.example.com:70000", "https://u@pc.example.com"] {
            assert!(ppm_link_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_session_never_pushes_out_an_administrators_code() {
        let mut codes = EnrollCodes::default();
        codes.issue("AAAAAAAAAAA1".into(), Path::Relay, 0, ADMIN_ISSUER);
        for c in ["BBBBBBBBBBB1", "BBBBBBBBBBB2", "BBBBBBBBBBB3"] {
            codes.issue(c.into(), Path::Relay, 0, "Relay passkey aaaaaaaa (a)");
        }
        // Another session fills the path: a session's code goes, the administrator's stays.
        codes.issue("CCCCCCCCCCC1".into(), Path::Relay, 0, "Relay passkey cccccccc (c)");
        assert!(codes.redeem(Path::Relay, &proof("AAAAAAAAAAA1"), &TH, 1).is_some(), "the administrator's code is still live");
        assert!(codes.redeem(Path::Relay, &proof("BBBBBBBBBBB1"), &TH, 1).is_none(), "the oldest session code was dropped");
        assert!(codes.redeem(Path::Relay, &proof("CCCCCCCCCCC1"), &TH, 1).is_some());
    }

    #[test]
    fn a_redeemed_code_says_who_issued_it() {
        let mut codes = EnrollCodes::default();
        codes.issue("7K3M9QXR2ABP".into(), Path::Relay, 0, "relay passkey 1a2b3c4d (Pixel)");
        let (_, by) = codes.redeem(Path::Relay, &proof("7K3M9QXR2ABP"), &TH, 1).expect("live code");
        assert_eq!(by, "relay passkey 1a2b3c4d (Pixel)");
    }
}
