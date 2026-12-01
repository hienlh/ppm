//! The bytes of one WebSocket message (direct path) or one length-prefixed pipe record (relay path).
//!
//! Only `hello` and `challenge` travel in the clear. Everything after `challenge`, including the
//! passkey assertion, the enrollment code proof and the resume proof, is sealed: AES-256-GCM, one
//! key per direction, the nonce built from a counter that must go up by exactly one per frame. A
//! relay that drops, repeats, reorders or edits a frame breaks the stream instead of steering it.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};

/// Frame kinds (first byte). Values below `0x10` are plaintext, `0x10` and up are sealed.
pub const KIND_PLAIN: u8 = 0x01;
pub const KIND_CONTROL: u8 = 0x10;
pub const KIND_VIDEO: u8 = 0x11;
pub const KIND_AUDIO: u8 = 0x12;

pub const COUNTER_LEN: usize = 8;
pub const TAG_LEN: usize = 16;
pub const SEALED_HEADER_LEN: usize = 1 + COUNTER_LEN;

/// Largest plaintext JSON frame (`hello`, `challenge`, a pre-session `bye`).
pub const MAX_PLAIN_JSON: usize = 4096;
/// Largest sealed frame the service accepts before the viewer is authenticated.
pub const MAX_PRE_AUTH_FRAME: usize = 16 * 1024;
/// Largest sealed frame the service accepts from an authenticated viewer: a 1 MB clipboard paste
/// plus its JSON envelope. Every other viewer message is held to 64 KB after decryption.
pub const MAX_VIEWER_FRAME: usize = 1024 * 1024 + 4096;
/// Largest frame the service sends (an H.264 or JPEG keyframe at 4K fits with room to spare).
pub const MAX_SERVICE_FRAME: usize = 4 * 1024 * 1024;

pub fn is_sealed_kind(kind: u8) -> bool {
    matches!(kind, KIND_CONTROL | KIND_VIDEO | KIND_AUDIO)
}

fn nonce_for(counter: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&counter.to_be_bytes());
    n
}

/// One direction of the sealed stream: encrypts with the next counter, starting at 0.
pub struct Sealer {
    cipher: Aes256Gcm,
    next: u64,
}

impl Sealer {
    pub fn new(key: &[u8; 32]) -> Self {
        Self { cipher: Aes256Gcm::new(key.into()), next: 0 }
    }

    pub fn seal(&mut self, kind: u8, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        if !is_sealed_kind(kind) {
            return Err(format!("kind {kind:#04x} is not a sealed kind"));
        }
        let counter = self.next;
        self.next = self.next.checked_add(1).ok_or("frame counter exhausted")?;
        let ct = self
            .cipher
            .encrypt(Nonce::from_slice(&nonce_for(counter)), Payload { msg: plaintext, aad: &[kind] })
            .map_err(|_| "seal failed".to_string())?;
        let mut out = Vec::with_capacity(SEALED_HEADER_LEN + ct.len());
        out.push(kind);
        out.extend_from_slice(&counter.to_be_bytes());
        out.extend_from_slice(&ct);
        Ok(out)
    }
}

/// The other direction: accepts only the next counter, and only a frame that authenticates.
pub struct Opener {
    cipher: Aes256Gcm,
    expected: u64,
}

impl Opener {
    pub fn new(key: &[u8; 32]) -> Self {
        Self { cipher: Aes256Gcm::new(key.into()), expected: 0 }
    }

    /// Returns `(kind, plaintext)`. Any error is fatal for the connection: the caller closes it.
    pub fn open(&mut self, frame: &[u8]) -> Result<(u8, Vec<u8>), String> {
        if frame.len() < SEALED_HEADER_LEN + TAG_LEN {
            return Err("sealed frame too short".into());
        }
        let kind = frame[0];
        if !is_sealed_kind(kind) {
            return Err(format!("kind {kind:#04x} is not a sealed kind"));
        }
        let mut counter = [0u8; COUNTER_LEN];
        counter.copy_from_slice(&frame[1..SEALED_HEADER_LEN]);
        let counter = u64::from_be_bytes(counter);
        if counter != self.expected {
            return Err(format!("frame counter {counter}, expected {}", self.expected));
        }
        let pt = self
            .cipher
            .decrypt(Nonce::from_slice(&nonce_for(counter)), Payload { msg: &frame[SEALED_HEADER_LEN..], aad: &[kind] })
            .map_err(|_| "frame does not authenticate".to_string())?;
        self.expected += 1;
        Ok((kind, pt))
    }
}

/// A plaintext JSON frame: `0x01 || UTF-8 JSON`.
pub fn plain_frame(json: &str) -> Result<Vec<u8>, String> {
    if json.len() > MAX_PLAIN_JSON {
        return Err("plaintext frame too large".into());
    }
    let mut out = Vec::with_capacity(1 + json.len());
    out.push(KIND_PLAIN);
    out.extend_from_slice(json.as_bytes());
    Ok(out)
}

pub fn parse_plain_frame(frame: &[u8]) -> Result<&str, String> {
    match frame.split_first() {
        Some((&KIND_PLAIN, body)) if body.len() <= MAX_PLAIN_JSON => {
            std::str::from_utf8(body).map_err(|_| "plaintext frame is not UTF-8".to_string())
        }
        Some((&KIND_PLAIN, _)) => Err("plaintext frame too large".into()),
        _ => Err("expected a plaintext frame".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_must_advance_by_exactly_one() {
        let key = [7u8; 32];
        let mut s = Sealer::new(&key);
        let f0 = s.seal(KIND_CONTROL, b"a").unwrap();
        let f1 = s.seal(KIND_VIDEO, b"b").unwrap();
        let f2 = s.seal(KIND_CONTROL, b"c").unwrap();
        let mut o = Opener::new(&key);
        assert_eq!(o.open(&f0).unwrap(), (KIND_CONTROL, b"a".to_vec()));
        assert!(o.open(&f0).is_err(), "a repeated frame is refused");
        let mut o2 = Opener::new(&key);
        o2.open(&f0).unwrap();
        assert!(o2.open(&f2).is_err(), "a skipped frame is refused");
        assert_eq!(o.open(&f1).unwrap(), (KIND_VIDEO, b"b".to_vec()));
    }

    #[test]
    fn kind_is_authenticated_and_tampering_is_caught() {
        let key = [9u8; 32];
        let mut f = Sealer::new(&key).seal(KIND_CONTROL, b"{}").unwrap();
        f[0] = KIND_AUDIO;
        assert!(Opener::new(&key).open(&f).is_err());
        let mut g = Sealer::new(&key).seal(KIND_CONTROL, b"{}").unwrap();
        let last = g.len() - 1;
        g[last] ^= 1;
        assert!(Opener::new(&key).open(&g).is_err());
        assert!(Opener::new(&[1u8; 32]).open(&Sealer::new(&key).seal(KIND_CONTROL, b"{}").unwrap()).is_err());
    }

    #[test]
    fn plaintext_frames_are_bounded() {
        assert_eq!(parse_plain_frame(&plain_frame("{}").unwrap()).unwrap(), "{}");
        assert!(plain_frame(&"x".repeat(MAX_PLAIN_JSON + 1)).is_err());
        assert!(parse_plain_frame(&[KIND_CONTROL, b'{']).is_err());
    }
}
