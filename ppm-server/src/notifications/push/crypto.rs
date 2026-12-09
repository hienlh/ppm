//! Web Push message encryption (RFC 8291 over RFC 8188's `aes128gcm`) and VAPID (RFC 8292).
//! One ECDH, three HKDFs, one AES-GCM and one ES256 signature. The unit test checks the output byte for
//! byte against the worked example in RFC 8291 Appendix A.
use aes_gcm::{aead::Aead, Aes128Gcm, KeyInit, Nonce};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hkdf::Hkdf;
use p256::{
    ecdh::diffie_hellman,
    ecdsa::{signature::Signer, Signature, SigningKey},
    elliptic_curve::sec1::ToEncodedPoint,
    PublicKey, SecretKey,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use sha2::Sha256;

pub fn b64_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Node's `Buffer.from(text, "base64url")`: it skips what is not in the alphabet (either one) and ignores a
/// dangling sixth bit, and it never throws, so neither does this.
pub fn b64_decode(text: &str) -> Vec<u8> {
    let mut clean: String = text.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '/')).map(|c| match c {
        '+' => '-',
        '/' => '_',
        c => c,
    }).collect();
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    static LENIENT: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireNone)
            .with_decode_allow_trailing_bits(true),
    );
    LENIENT.decode(clean).unwrap_or_default()
}

const RECORD_SIZE: u32 = 4096;
const TAG_LENGTH: usize = 16;
/// salt(16) | record size(4) | key id length(1) | key id: the sender's 65-byte public key.
const HEADER_LENGTH: usize = 16 + 4 + 1 + 65;
/// Largest plaintext a push service has to take: 4096 less the header, the delimiter and the tag (RFC 8291 §4).
pub const MAX_PLAINTEXT_BYTES: usize = 4096 - HEADER_LENGTH - 1 - TAG_LENGTH;

pub fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut out = [0u8; N];
    SystemRandom::new().fill(&mut out).map_err(|_| "no random bytes".to_owned())?;
    Ok(out)
}

fn secret_key() -> Result<SecretKey, String> {
    // A 32-byte string is a valid P-256 scalar with probability 1 - 2^-32; asking again is the whole retry.
    for _ in 0..8 {
        if let Ok(key) = SecretKey::from_slice(&random::<32>()?) {
            return Ok(key);
        }
    }
    Err("no random key".into())
}

fn expand(salt: &[u8], ikm: &[u8], info: &[u8], out: &mut [u8]) -> Result<(), String> {
    Hkdf::<Sha256>::new(Some(salt), ikm).expand(info, out).map_err(|e| e.to_string())
}

/// The request body for one subscription: the `aes128gcm` header followed by the single record.
/// `salt` and `sender` are test seams; production draws both fresh per message.
pub fn encrypt(plaintext: &[u8], receiver: &[u8], auth: &[u8], salt: Option<[u8; 16]>, sender: Option<SecretKey>) -> Result<Vec<u8>, String> {
    if receiver.len() != 65 || receiver[0] != 0x04 {
        return Err("p256dh is not an uncompressed P-256 public key".into());
    }
    if auth.len() != 16 {
        return Err("auth secret must be 16 bytes".into());
    }
    if plaintext.len() > MAX_PLAINTEXT_BYTES {
        return Err(format!("payload is {} bytes; the limit is {MAX_PLAINTEXT_BYTES}", plaintext.len()));
    }
    let salt = match salt {
        Some(s) => s,
        None => random::<16>()?,
    };
    let sender = match sender {
        Some(s) => s,
        None => secret_key()?,
    };
    let sender_public = sender.public_key().to_encoded_point(false);
    let receiver_key = PublicKey::from_sec1_bytes(receiver).map_err(|_| "p256dh is not a point on P-256".to_owned())?;
    let shared = diffie_hellman(sender.to_nonzero_scalar(), receiver_key.as_affine());

    // RFC 8291 §3.4: the auth secret salts the ECDH secret, bound to both public keys.
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(receiver);
    key_info.extend_from_slice(sender_public.as_bytes());
    let mut ikm = [0u8; 32];
    expand(auth, shared.raw_secret_bytes(), &key_info, &mut ikm)?;
    let mut key = [0u8; 16];
    let mut nonce = [0u8; 12];
    expand(&salt, &ikm, b"Content-Encoding: aes128gcm\0", &mut key)?;
    expand(&salt, &ikm, b"Content-Encoding: nonce\0", &mut nonce)?;

    // 0x02 marks the last (and only) record; no padding.
    let mut record = plaintext.to_vec();
    record.push(0x02);
    let sealed = Aes128Gcm::new_from_slice(&key)
        .map_err(|e| e.to_string())?
        .encrypt(Nonce::from_slice(&nonce), record.as_slice())
        .map_err(|_| "encryption failed".to_owned())?;

    // RFC 8188 §2.1 header: salt(16) | record size(4, big-endian) | key id length(1) | key id
    let mut body = Vec::with_capacity(HEADER_LENGTH + sealed.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(sender_public.len() as u8);
    body.extend_from_slice(sender_public.as_bytes());
    body.extend_from_slice(&sealed);
    Ok(body)
}

/// What a receiver does with one body: RFC 8291 §3.4 and RFC 8188, one record. The test seam of every caller
/// that encrypts; no production code decrypts.
#[cfg(test)]
pub fn decrypt(body: &[u8], receiver: &SecretKey, auth: &[u8]) -> Result<Vec<u8>, String> {
    if body.len() < HEADER_LENGTH + TAG_LENGTH + 1 {
        return Err("body too short".into());
    }
    let (salt, id_len) = (&body[..16], body[20] as usize);
    if body[16..20] != RECORD_SIZE.to_be_bytes() || id_len != 65 {
        return Err("not one 4096-byte record from a 65-byte key".into());
    }
    let sender = PublicKey::from_sec1_bytes(&body[21..21 + id_len]).map_err(|e| e.to_string())?;
    let shared = diffie_hellman(receiver.to_nonzero_scalar(), sender.as_affine());
    let receiver_public = receiver.public_key().to_encoded_point(false);
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(receiver_public.as_bytes());
    key_info.extend_from_slice(&body[21..21 + id_len]);
    let mut ikm = [0u8; 32];
    expand(auth, shared.raw_secret_bytes(), &key_info, &mut ikm)?;
    let (mut key, mut nonce) = ([0u8; 16], [0u8; 12]);
    expand(salt, &ikm, b"Content-Encoding: aes128gcm\0", &mut key)?;
    expand(salt, &ikm, b"Content-Encoding: nonce\0", &mut nonce)?;
    let mut record = Aes128Gcm::new_from_slice(&key)
        .map_err(|e| e.to_string())?
        .decrypt(Nonce::from_slice(&nonce), &body[HEADER_LENGTH..])
        .map_err(|_| "decryption failed".to_owned())?;
    while record.last() == Some(&0) {
        record.pop();
    }
    if record.pop() != Some(0x02) {
        return Err("last record is not marked".into());
    }
    Ok(record)
}

/// The application server's key pair. `public_key` is what browsers pass as `applicationServerKey`;
/// the private half is stored as a JWK, the shape the TypeScript server wrote.
#[derive(Clone)]
pub struct VapidKeys {
    pub public_key: String,
    pub private_jwk: Value,
}

pub fn generate_vapid_keys() -> Result<VapidKeys, String> {
    let secret = secret_key()?;
    let point = secret.public_key().to_encoded_point(false);
    let (x, y) = (point.x().ok_or("no x")?, point.y().ok_or("no y")?);
    Ok(VapidKeys {
        public_key: b64_encode(point.as_bytes()),
        private_jwk: json!({"key_ops":["sign"],"ext":true,"kty":"EC","x":b64_encode(x),"y":b64_encode(y),"crv":"P-256","d":b64_encode(&secret.to_bytes())}),
    })
}

/// Push services reject a token valid for more than 24 hours; half that leaves room for clock skew.
const VAPID_TOKEN_LIFETIME_S: u64 = 12 * 3600;

/// `new URL(endpoint).origin` for an http(s) endpoint.
pub fn origin_of(endpoint: &str) -> Option<String> {
    let url = url::Url::parse(endpoint).ok()?;
    matches!(url.scheme(), "https" | "http").then(|| url.origin().ascii_serialization())
}

/// The `Authorization` header for one push request (RFC 8292 §3).
pub fn vapid_authorization(endpoint: &str, keys: &VapidKeys, subject: &str, now_seconds: u64) -> Result<String, String> {
    let header = b64_encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = b64_encode(json!({"aud":origin_of(endpoint).ok_or("endpoint is not a URL")?,"exp":now_seconds + VAPID_TOKEN_LIFETIME_S,"sub":subject}).to_string().as_bytes());
    let input = format!("{header}.{claims}");
    let d = b64_decode(keys.private_jwk["d"].as_str().ok_or("VAPID key has no d")?);
    let signing = SigningKey::from_slice(&d).map_err(|_| "VAPID private key is not valid".to_owned())?;
    // ES256 in a JWS is r||s, 64 bytes: what `to_bytes` gives.
    let signature: Signature = signing.sign(input.as_bytes());
    Ok(format!("vapid t={input}.{}, k={}", b64_encode(&signature.to_bytes()), keys.public_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(text: &str) -> Vec<u8> {
        b64_decode(&text.split_whitespace().collect::<String>())
    }

    /// RFC 8291 Appendix A, byte for byte.
    #[test]
    fn the_rfc_8291_example_encrypts_to_the_published_bytes() {
        let sender = SecretKey::from_slice(&d("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        let salt: [u8; 16] = d("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let body = encrypt(
            &d("V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24"),
            &d("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4"),
            &d("BTBZMqHH6r4Tts7J_aSIgg"),
            Some(salt),
            Some(sender),
        )
        .unwrap();
        let header = d("DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8");
        let sealed = d("8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEsbI_0LpXMuGvnzQ");
        assert_eq!(&body[..86], header.as_slice());
        assert_eq!(&body[86..], sealed.as_slice());
    }
    #[test]
    fn refuses_what_it_cannot_encrypt() {
        let key = SecretKey::from_slice(&random::<32>().unwrap()).unwrap().public_key().to_encoded_point(false);
        assert!(encrypt(b"x", &[4; 64], &[0; 16], None, None).is_err());
        assert!(encrypt(b"x", key.as_bytes(), &[0; 15], None, None).is_err());
        assert!(encrypt(&vec![0; MAX_PLAINTEXT_BYTES + 1], key.as_bytes(), &[0; 16], None, None).is_err());
        assert!(encrypt(&vec![0; MAX_PLAINTEXT_BYTES], key.as_bytes(), &[0; 16], None, None).is_ok());
        assert!(encrypt(b"x", &[&[4u8][..], &[1u8; 64]].concat(), &[0; 16], None, None).is_err());
    }
    #[test]
    fn a_vapid_token_verifies_against_the_published_key() {
        use p256::ecdsa::{signature::Verifier, VerifyingKey};
        let keys = generate_vapid_keys().unwrap();
        let header = vapid_authorization("https://push.example:8443/send/abc", &keys, "https://example.test/", 1000).unwrap();
        let token = header.strip_prefix("vapid t=").unwrap().split(", k=").next().unwrap();
        let (input, signature) = token.rsplit_once('.').unwrap();
        let claims: Value = serde_json::from_slice(&b64_decode(input.split('.').nth(1).unwrap())).unwrap();
        assert_eq!(claims, json!({"aud":"https://push.example:8443","exp":1000 + 12 * 3600,"sub":"https://example.test/"}));
        let key = VerifyingKey::from_sec1_bytes(&b64_decode(&keys.public_key)).unwrap();
        key.verify(input.as_bytes(), &Signature::from_slice(&b64_decode(signature)).unwrap()).unwrap();
        assert!(header.ends_with(&format!(", k={}", keys.public_key)));
    }
    #[test]
    fn decoding_is_as_lenient_as_nodes() {
        assert_eq!(b64_decode("aGk="), b"hi");
        assert_eq!(b64_decode("aG k\n"), b"hi");
        assert_eq!(b64_decode("aGk"), b"hi");
        assert_eq!(b64_decode("a"), b"");
        assert_eq!(b64_decode("a+b/"), b64_decode("a-b_"));
        assert_eq!(b64_decode("!!"), b"");
    }
    #[test]
    fn origins_drop_default_ports_and_paths() {
        assert_eq!(origin_of("https://push.example:443/x").unwrap(), "https://push.example");
        assert_eq!(origin_of("https://Push.Example/x?y").unwrap(), "https://push.example");
        assert!(origin_of("not a url").is_none());
    }
}
