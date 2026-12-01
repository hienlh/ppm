//! Builders for `protocol/vectors/*.json`. Every value comes from fixed inputs through the crate's
//! own code, so the committed files pin today's behaviour and the TypeScript viewer checks itself
//! against exactly the same bytes.

pub mod displays;
pub mod handshake_frames;
pub mod messages;
pub mod passkeys;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex")).collect()
}

pub fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// A fixed 32-byte value derived from a label, so the files say where each input came from.
pub fn fixed(label: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(format!("ppm-console-host test vector: {label}").as_bytes()).into()
}
