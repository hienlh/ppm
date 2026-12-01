//! A script schedule's secret input values: one JSON object encrypted with the account key
//! (`account-crypto.ts`: AES-256-GCM, `iv:tag:ciphertext` in hex, the key as 64 hex digits in
//! `<home>/account.key`), and the masker that hides them in anything a script prints
//! (`secret-mask.ts`).
use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Map, Value};
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{Mutex, OnceLock},
};

pub const MASK: &str = "••••";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(text: &str) -> Option<Vec<u8>> {
    (text.len() % 2 == 0).then(|| ()).and_then(|_| (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect())
}

/// The account key, created on first use (0600) as the reference does.
fn key(home: &Path) -> Result<[u8; 32], String> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = LOCK.get_or_init(|| Mutex::new(())).lock().unwrap();
    let path = home.join("account.key");
    if let Ok(text) = fs::read_to_string(&path) {
        let bytes = unhex(text.trim()).ok_or("account.key is not hex")?;
        return bytes.try_into().map_err(|_| "account.key is not 32 bytes".to_owned());
    }
    let mut key = [0u8; 32];
    SystemRandom::new().fill(&mut key).map_err(|_| "no randomness")?;
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(|e| e.to_string())?;
    file.write_all(hex(&key).as_bytes()).map_err(|e| e.to_string())?;
    Ok(key)
}

pub fn encrypt(home: &Path, plaintext: &str) -> Result<String, String> {
    let cipher = Aes256Gcm::new_from_slice(&key(home)?).map_err(|e| e.to_string())?;
    let mut iv = [0u8; 12];
    SystemRandom::new().fill(&mut iv).map_err(|_| "no randomness")?;
    let sealed = cipher.encrypt(Nonce::from_slice(&iv), plaintext.as_bytes()).map_err(|e| e.to_string())?;
    let (ct, tag) = sealed.split_at(sealed.len() - 16);
    Ok(format!("{}:{}:{}", hex(&iv), hex(tag), hex(ct)))
}

pub fn decrypt(home: &Path, encoded: &str) -> Result<String, String> {
    let parts: Vec<&str> = encoded.split(':').collect();
    let [iv, tag, ct] = parts[..] else { return Err("Invalid encrypted format".into()) };
    let (iv, tag, ct) = (unhex(iv).ok_or("bad iv")?, unhex(tag).ok_or("bad tag")?, unhex(ct).ok_or("bad data")?);
    if iv.len() != 12 {
        return Err("bad iv".into());
    }
    let cipher = Aes256Gcm::new_from_slice(&key(home)?).map_err(|e| e.to_string())?;
    let mut sealed = ct;
    sealed.extend(tag);
    let plain = cipher.decrypt(Nonce::from_slice(&iv), sealed.as_slice()).map_err(|_| "decryption failed".to_owned())?;
    String::from_utf8(plain).map_err(|e| e.to_string())
}

const UNREADABLE: &str = "This schedule's secrets cannot be read with this PPM's key; enter them again";

/// `readSecrets`: the saved secrets as an object of strings; an error when they cannot be read.
pub fn read(home: &Path, secrets_enc: Option<&str>) -> Result<Map<String, Value>, String> {
    let Some(enc) = secrets_enc.filter(|e| !e.is_empty()) else { return Ok(Map::new()) };
    let parsed = decrypt(home, enc).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).ok_or(UNREADABLE)?;
    Ok(parsed.as_object().map(|o| o.iter().filter(|(_, v)| v.is_string()).map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default())
}

/// `encryptSecrets`: nothing at all when there are none.
pub fn seal(home: &Path, secrets: &Map<String, Value>) -> Result<Option<String>, String> {
    if secrets.is_empty() {
        return Ok(None);
    }
    encrypt(home, &super::definition::js_json(&Value::Object(secrets.clone()))).map(Some)
}

/// Shorter values are not masked: masking "abc" everywhere would garble the log and hide nothing.
const MIN_SECRET_LENGTH: usize = 4;

/// Hides secret values in text, and the forms a secret takes once it is put in a URL or a JSON string.
#[derive(Clone, Default)]
pub struct Masker(Vec<String>);

impl Masker {
    pub fn new<'a>(secrets: impl IntoIterator<Item = &'a str>) -> Self {
        let mut needles = std::collections::BTreeSet::new();
        for s in secrets {
            if s.encode_utf16().count() < MIN_SECRET_LENGTH {
                continue;
            }
            needles.insert(s.to_owned());
            needles.insert(percent_encoding::utf8_percent_encode(s, URI_COMPONENT).to_string());
            let json = Value::from(s).to_string();
            needles.insert(json[1..json.len() - 1].to_owned());
        }
        let mut list: Vec<String> = needles.into_iter().collect();
        list.sort_by_key(|n| std::cmp::Reverse(n.encode_utf16().count()));
        Masker(list)
    }

    /// `cut_at_end`: the text was cut short and may stop partway through a secret, so the longest end
    /// of it that starts one is masked too.
    pub fn mask(&self, text: &str, cut_at_end: bool) -> String {
        if self.0.is_empty() {
            return text.to_owned();
        }
        let mut out = text.to_owned();
        for needle in &self.0 {
            if out.contains(needle.as_str()) {
                out = out.replace(needle.as_str(), MASK);
            }
        }
        if !cut_at_end {
            return out;
        }
        let chars: Vec<char> = out.chars().collect();
        let mut longest = 0;
        for needle in &self.0 {
            let n: Vec<char> = needle.chars().collect();
            let mut k = (n.len().saturating_sub(1)).min(chars.len());
            while k > longest {
                if chars[chars.len() - k..] == n[..k] {
                    longest = k;
                    break;
                }
                k -= 1;
            }
        }
        if longest > 0 { format!("{}{MASK}", chars[..chars.len() - longest].iter().collect::<String>()) } else { out }
    }
}

/// `encodeURIComponent`'s unreserved set.
const URI_COMPONENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_wrong_key() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let sealed = seal(a.path(), &serde_json::from_str(r#"{"k":"s3cret!"}"#).unwrap()).unwrap().unwrap();
        assert_eq!(read(a.path(), Some(&sealed)).unwrap()["k"], "s3cret!");
        assert!(read(b.path(), Some(&sealed)).is_err());
        assert_eq!(seal(a.path(), &Map::new()).unwrap(), None);
        assert!(sealed.split(':').count() == 3);
    }

    #[test]
    fn masks_every_spelling_and_a_cut_end() {
        let m = Masker::new(["pa ss\"word"]);
        assert_eq!(m.mask("x pa ss\"word y pa%20ss%22word z pa ss\\\"word", false), "x •••• y •••• z ••••");
        assert_eq!(Masker::new(["abc"]).mask("abc", false), "abc");
        assert_eq!(Masker::new(["secretvalue"]).mask("log secretva", true), "log ••••");
    }
}
