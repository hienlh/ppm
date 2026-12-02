//! Vault cryptography: scrypt KDF (NFC-normalized password), AES-256-GCM DEK wrapping,
//! item encryption, and attached file encryption (`PPMVF1` framing).
use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use icu_normalizer::ComposingNormalizerBorrowed;
use ring::rand::{SecureRandom, SystemRandom};
use scrypt::{scrypt, Params as ScryptParams};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const KEY_BYTES: usize = 32;
pub const NONCE_BYTES: usize = 12;
pub const TAG_BYTES: usize = 16;
pub const SALT_BYTES: usize = 32;
const AAD_PREFIX: &str = "ppm-vault-v1";
pub const VAULT_FILE_MAGIC: &[u8; 6] = b"PPMVF1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    #[serde(rename = "N")]
    pub n: u64,
    pub r: u64,
    pub p: u64,
}

pub const VAULT_KDF_PARAMS: KdfParams = KdfParams {
    n: 1 << 17,
    r: 8,
    p: 1,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockedTier {
    Secure,
    Sealed,
}

impl LockedTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Secure => "secure",
            Self::Sealed => "sealed",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "secure" => Some(Self::Secure),
            "sealed" => Some(Self::Sealed),
            _ => None,
        }
    }
    pub fn other(self) -> Self {
        match self {
            Self::Secure => Self::Sealed,
            Self::Sealed => Self::Secure,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilePart {
    Body,
    Meta,
}

impl FilePart {
    fn as_str(self) -> &'static str {
        match self {
            Self::Body => "body",
            Self::Meta => "meta",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultPayload {
    pub value: String,
    pub note: Option<String>,
}

pub fn zero_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn dek_aad(tier: LockedTier) -> Vec<u8> {
    format!("{AAD_PREFIX}|dek|{}", tier.as_str()).into_bytes()
}

fn item_aad(tier: LockedTier, item_id: &str) -> Vec<u8> {
    format!("{AAD_PREFIX}|item|{}|{item_id}", tier.as_str()).into_bytes()
}

fn file_aad(tier: LockedTier, item_id: &str, attachment_id: &str, part: FilePart) -> Vec<u8> {
    format!(
        "{AAD_PREFIX}|file|{}|{item_id}|{attachment_id}|{}",
        tier.as_str(),
        part.as_str()
    )
    .into_bytes()
}

pub fn parse_kdf_params(raw: &str) -> Result<KdfParams, String> {
    let v: Value = serde_json::from_str(raw).map_err(|_| "Unsupported vault key parameters")?;
    let int_in = |key: &str, min: u64, max: u64| -> Option<u64> {
        let n = v.get(key)?;
        if let Some(u) = n.as_u64() {
            if (min..=max).contains(&u) {
                return Some(u);
            }
        } else if let Some(f) = n.as_f64() {
            if f.is_finite() && f.fract() == 0.0 && f >= min as f64 && f <= max as f64 {
                return Some(f as u64);
            }
        }
        None
    };
    let n = int_in("N", 1 << 10, 1 << 20).ok_or("Unsupported vault key parameters")?;
    if n & (n - 1) != 0 {
        return Err("Unsupported vault key parameters".into());
    }
    let r = int_in("r", 1, 32).ok_or("Unsupported vault key parameters")?;
    let p = int_in("p", 1, 4).ok_or("Unsupported vault key parameters")?;
    if 128u64.saturating_mul(n).saturating_mul(r) > 256 * 1024 * 1024 {
        return Err("Unsupported vault key parameters".into());
    }
    Ok(KdfParams { n, r, p })
}

pub fn derive_kek(password: &str, salt: &[u8], params: KdfParams) -> Result<[u8; KEY_BYTES], String> {
    if params.n < 2 || !params.n.is_power_of_two() {
        return Err("Key derivation failed".to_string());
    }
    let log_n = params.n.trailing_zeros() as u8;
    let r = u32::try_from(params.r).map_err(|_| "Key derivation failed".to_string())?;
    let p = u32::try_from(params.p).map_err(|_| "Key derivation failed".to_string())?;
    let sp = ScryptParams::new(log_n, r, p).map_err(|_| "Key derivation failed".to_string())?;
    let normalized = ComposingNormalizerBorrowed::new_nfc().normalize(password);
    let mut pw_bytes = normalized.into_owned().into_bytes();
    let mut key = [0u8; KEY_BYTES];
    let res = scrypt(&pw_bytes, salt, &sp, &mut key);
    zero_bytes(&mut pw_bytes);
    res.map_err(|_| "Key derivation failed".to_string())?;
    Ok(key)
}

pub fn new_salt() -> Result<[u8; SALT_BYTES], String> {
    let mut out = [0u8; SALT_BYTES];
    SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| "Random generation failed".to_string())?;
    Ok(out)
}

pub fn new_dek() -> Result<[u8; KEY_BYTES], String> {
    let mut out = [0u8; KEY_BYTES];
    SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| "Random generation failed".to_string())?;
    Ok(out)
}

fn seal(key: &[u8; KEY_BYTES], plaintext: &[u8], aad: &[u8]) -> Result<([u8; NONCE_BYTES], Vec<u8>), String> {
    let mut nonce = [0u8; NONCE_BYTES];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| "Random generation failed".to_string())?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| "Invalid key".to_string())?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: plaintext, aad })
        .map_err(|_| "Encryption failed".to_string())?;
    Ok((nonce, ciphertext))
}

fn open(key: &[u8], nonce: &[u8], sealed: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    if key.len() != KEY_BYTES || nonce.len() != NONCE_BYTES || sealed.len() < TAG_BYTES {
        return None;
    }
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    cipher
        .decrypt(Nonce::from_slice(nonce), Payload { msg: sealed, aad })
        .ok()
}

pub fn wrap_dek(kek: &[u8; KEY_BYTES], dek: &[u8; KEY_BYTES], tier: LockedTier) -> Result<([u8; NONCE_BYTES], Vec<u8>), String> {
    seal(kek, dek, &dek_aad(tier))
}

pub fn unwrap_dek(kek: &[u8; KEY_BYTES], nonce: &[u8], wrapped: &[u8], tier: LockedTier) -> Option<[u8; KEY_BYTES]> {
    let mut dek_vec = open(kek, nonce, wrapped, &dek_aad(tier))?;
    if dek_vec.len() != KEY_BYTES {
        zero_bytes(&mut dek_vec);
        return None;
    }
    let mut out = [0u8; KEY_BYTES];
    out.copy_from_slice(&dek_vec);
    zero_bytes(&mut dek_vec);
    Some(out)
}

pub fn encrypt_item(
    dek: &[u8; KEY_BYTES],
    tier: LockedTier,
    item_id: &str,
    payload: &VaultPayload,
) -> Result<([u8; NONCE_BYTES], Vec<u8>), String> {
    let obj = match payload.note.as_deref().filter(|s| !s.is_empty()) {
        Some(note) => json!({ "value": payload.value, "note": note }),
        None => json!({ "value": payload.value }),
    };
    let mut plain = serde_json::to_vec(&obj).map_err(|_| "Serialization failed".to_string())?;
    let res = seal(dek, &plain, &item_aad(tier, item_id));
    zero_bytes(&mut plain);
    res
}

pub fn decrypt_item(
    dek: &[u8; KEY_BYTES],
    tier: LockedTier,
    item_id: &str,
    nonce: &[u8],
    ciphertext: &[u8],
) -> Option<VaultPayload> {
    let mut plain = open(dek, nonce, ciphertext, &item_aad(tier, item_id))?;
    let parsed = serde_json::from_slice::<Value>(&plain).ok();
    zero_bytes(&mut plain);
    let parsed = parsed?;
    let value = parsed.get("value")?.as_str()?.to_string();
    let note = parsed.get("note").and_then(|v| v.as_str()).map(|s| s.to_string());
    Some(VaultPayload { value, note })
}

pub fn encrypt_file_part(
    dek: &[u8; KEY_BYTES],
    tier: LockedTier,
    item_id: &str,
    attachment_id: &str,
    part: FilePart,
    plaintext: &[u8],
) -> Result<([u8; NONCE_BYTES], Vec<u8>), String> {
    seal(dek, plaintext, &file_aad(tier, item_id, attachment_id, part))
}

pub fn decrypt_file_part(
    dek: &[u8; KEY_BYTES],
    tier: LockedTier,
    item_id: &str,
    attachment_id: &str,
    part: FilePart,
    nonce: &[u8],
    ciphertext: &[u8],
) -> Option<Vec<u8>> {
    open(dek, nonce, ciphertext, &file_aad(tier, item_id, attachment_id, part))
}

pub fn vault_file_bytes(nonce: &[u8; NONCE_BYTES], ciphertext: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(VAULT_FILE_MAGIC.len() + NONCE_BYTES + ciphertext.len());
    out.extend_from_slice(VAULT_FILE_MAGIC);
    out.extend_from_slice(nonce);
    out.extend_from_slice(ciphertext);
    out
}

pub fn parse_vault_file_bytes(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let head = VAULT_FILE_MAGIC.len();
    if bytes.len() < head + NONCE_BYTES + TAG_BYTES || &bytes[..head] != VAULT_FILE_MAGIC {
        return None;
    }
    Some((&bytes[head..head + NONCE_BYTES], &bytes[head + NONCE_BYTES..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        s.as_bytes()
            .chunks_exact(2)
            .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn decrypts_ts_pin_vault_kek_dek_and_item_vector() {
        // Generated by TS pin b22b8718a85105537545ea20077409a2586a75a9:src/services/vault/vault-crypto.ts
        // using deriveKek("ca\u{0301}fe\u{0301}-vault-pw", salt, { N: 1024, r: 8, p: 1 }), wrapDek, encryptItem, encryptFilePart.
        let params = KdfParams { n: 1024, r: 8, p: 1 };
        let salt = unhex("00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff");
        let expected_kek = unhex("cb715dc4c9fd82ad1540098e2e79cf59760becaf9e0b5600d861884e202a5548");
        let expected_dek = unhex("ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100");
        let wrap_nonce = unhex("4147f77fe7386e3c4282d93c");
        let wrapped = unhex("cf6403a30281622ce7c65786734aeff175826268311a76c10130b1168e3f74e5a01783f5500f4c6f79b4b2b2df462237");
        let item_nonce = unhex("760a4d23bda0cb0c06061966");
        let item_ct = unhex("6aeeac62fbe493f09e008e82dcd65162eb28add44ee8b1d734c74d54bb0557156ec20bf1c113bf8bef2a3c7abf63268b8ec4e8c2d4a4dd67c54e85cfd7a8411a");
        let file_nonce = unhex("1614bd84c2bb464d9190c44f");
        let file_ct = unhex("08c14866c0a68e1bacb5a60e6595e6fa122f99c03c4b163ca8297ccbf7");

        // Both NFD and NFC forms of the password derive the exact TS-pin KEK.
        let kek_nfd = derive_kek("ca\u{0301}fe\u{0301}-vault-pw", &salt, params).unwrap();
        let kek_nfc = derive_kek("c\u{00e1}f\u{00e9}-vault-pw", &salt, params).unwrap();
        assert_eq!(kek_nfd.as_slice(), expected_kek.as_slice());
        assert_eq!(kek_nfc, kek_nfd);

        let dek = unwrap_dek(&kek_nfc, &wrap_nonce, &wrapped, LockedTier::Secure).expect("unwrap TS DEK");
        assert_eq!(dek.as_slice(), expected_dek.as_slice());
        assert!(unwrap_dek(&kek_nfc, &wrap_nonce, &wrapped, LockedTier::Sealed).is_none());

        let payload = decrypt_item(&dek, LockedTier::Secure, "item-ts-1", &item_nonce, &item_ct)
            .expect("decrypt TS item");
        assert_eq!(payload, VaultPayload {
            value: "ts-secret-value".into(),
            note: Some("from ts pin".into()),
        });

        let file_plain = decrypt_file_part(&dek, LockedTier::Secure, "item-ts-1", "att-1", FilePart::Body, &file_nonce, &file_ct)
            .expect("decrypt TS file part");
        assert_eq!(file_plain, b"ts-file-bytes");
    }
}
