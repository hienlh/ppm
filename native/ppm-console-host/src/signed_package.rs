//! Signed packages (`stage-ui`, `stage-core`; security design D15): a flat folder of files, a
//! `manifest.json` listing each with its size and SHA-256, and `manifest.json.minisig`, a minisign
//! (Ed25519) signature over the manifest by a release key built into the core.
//!
//! The order is the defence: the signature is checked **before** anything else is read, then the
//! manifest's name, version (never lower than or equal to what is installed) and protocol, then
//! each file, read once, against the manifest. What comes out is held in memory, so nothing a
//! user can still change after the check is ever what gets installed.

use crate::ui_package::{valid_name, MAX_FILES, MAX_FILE_BYTES, MAX_TOTAL_BYTES};
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::BTreeMap;

pub const MANIFEST: &str = "manifest.json";
pub const SIGNATURE: &str = "manifest.json.minisig";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 4 * 1024;

/// The release public keys built into this core, one minisign public key (base64) per line. A new
/// key is added here, by a core signed with an old one, before anything is signed with it.
const RELEASE_KEYS: &str = include_str!("../protocol/release-keys.txt");

pub fn release_keys() -> Result<Vec<PublicKey>, String> {
    let keys: Vec<PublicKey> = RELEASE_KEYS
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| PublicKey::from_base64(l).map_err(|e| format!("release key {l}: {e}")))
        .collect::<Result<_, _>>()?;
    if keys.is_empty() {
        return Err("this build has no release key: signed packages cannot be accepted".into());
    }
    Ok(keys)
}

/// Where the package's files are read from. The service reads a folder PPM prepared, as the user
/// who asked (impersonated), so it can never be pointed at a file that user cannot read.
pub trait PackageSource {
    /// The bytes of one plain file (no link, no folder), at most `max` bytes.
    fn read(&self, name: &str, max: u64) -> Result<Vec<u8>, String>;
    /// Every name in the folder.
    fn names(&self) -> Result<Vec<String>, String>;
}

/// A folder on disk, refusing links and anything that is not a plain file.
pub struct Folder(pub std::path::PathBuf);

impl PackageSource for Folder {
    fn read(&self, name: &str, max: u64) -> Result<Vec<u8>, String> {
        let path = self.0.join(name);
        let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{name}: {e}"))?;
        if !meta.is_file() || meta.len() > max {
            return Err(format!("{name} is not a plain file of at most {max} bytes"));
        }
        let bytes = std::fs::read(&path).map_err(|e| format!("{name}: {e}"))?;
        if bytes.len() as u64 > max {
            return Err(format!("{name} grew past {max} bytes"));
        }
        Ok(bytes)
    }

    fn names(&self) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.0).map_err(|e| format!("read {}: {e}", self.0.display()))? {
            out.push(entry.map_err(|e| e.to_string())?.file_name().to_string_lossy().to_string());
        }
        Ok(out)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    name: String,
    version: String,
    min_protocol: u32,
    files: Vec<ManifestFile>,
}

#[derive(Debug, Deserialize)]
struct ManifestFile {
    path: String,
    size: u64,
    sha256: String,
}

/// A package that passed every check, its files in memory.
#[derive(Debug)]
pub struct Verified {
    pub name: String,
    pub version: String,
    pub min_protocol: u32,
    pub manifest: Vec<u8>,
    pub signature: Vec<u8>,
    pub files: BTreeMap<String, Vec<u8>>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `1.2.3` or `1.2.3-beta.4`: the three numbers, then pre-release identifiers (a version without
/// one is higher; numeric identifiers compare as numbers).
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    fn parse(v: &str) -> Option<([u64; 3], Option<Vec<String>>)> {
        let (core, pre) = match v.split_once('-') {
            Some((c, p)) => (c, Some(p.split('.').map(str::to_string).collect::<Vec<_>>())),
            None => (v, None),
        };
        let mut nums = [0u64; 3];
        let parts: Vec<&str> = core.split('.').collect();
        if parts.len() != 3 {
            return None;
        }
        for (i, p) in parts.iter().enumerate() {
            nums[i] = p.parse().ok()?;
        }
        if pre.as_ref().is_some_and(|p| p.iter().any(|s| s.is_empty() || !s.chars().all(|c| c.is_ascii_alphanumeric()))) {
            return None;
        }
        Some((nums, pre))
    }
    let (an, ap) = parse(a)?;
    let (bn, bp) = parse(b)?;
    Some(an.cmp(&bn).then_with(|| match (&ap, &bp) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => {
            for (p, q) in x.iter().zip(y) {
                let o = match (p.parse::<u64>(), q.parse::<u64>()) {
                    (Ok(m), Ok(n)) => m.cmp(&n),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    _ => p.cmp(q),
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        }
    }))
}

/// Checks a package against `keys`: it must be `expected_name`, newer than `installed` (if any),
/// and need no newer protocol than `protocol`.
pub fn verify(source: &dyn PackageSource, keys: &[PublicKey], expected_name: &str, installed: Option<&str>, protocol: u32) -> Result<Verified, String> {
    // 1. The signature, before anything else is read or parsed.
    let manifest = source.read(MANIFEST, MAX_MANIFEST_BYTES)?;
    let signature = source.read(SIGNATURE, MAX_SIGNATURE_BYTES)?;
    let sig_text = std::str::from_utf8(&signature).map_err(|_| "the signature is not text")?;
    let sig = Signature::decode(sig_text).map_err(|e| format!("the signature cannot be read: {e}"))?;
    if !keys.iter().any(|k| k.verify(&manifest, &sig, false).is_ok()) {
        return Err("the manifest is not signed by a release key".into());
    }
    // 2. The manifest.
    let m: Manifest = serde_json::from_slice(&manifest).map_err(|e| format!("manifest.json: {e}"))?;
    if m.name != expected_name {
        return Err(format!("the package is {}, not {expected_name}", m.name));
    }
    if let Some(have) = installed {
        match compare_versions(&m.version, have) {
            Some(Ordering::Greater) => {}
            Some(_) => return Err(format!("version {} is not newer than the installed {have}", m.version)),
            None => return Err(format!("version {} or {have} is not a version", m.version)),
        }
    } else if compare_versions(&m.version, "0.0.0").is_none() {
        return Err(format!("version {} is not a version", m.version));
    }
    if m.min_protocol > protocol {
        return Err(format!("the package needs protocol {}, this core speaks {protocol}", m.min_protocol));
    }
    if m.files.is_empty() || m.files.len() > MAX_FILES {
        return Err(format!("{} files listed", m.files.len()));
    }
    // 3. Each file, read once.
    let mut files = BTreeMap::new();
    let mut total = 0u64;
    for f in &m.files {
        if !valid_name(&f.path) || f.path.eq_ignore_ascii_case(SIGNATURE) {
            return Err(format!("file name {:?} is not allowed", f.path));
        }
        if files.contains_key(&f.path) {
            return Err(format!("{} is listed twice", f.path));
        }
        if f.size > MAX_FILE_BYTES {
            return Err(format!("{} is too large", f.path));
        }
        total += f.size;
        if total > MAX_TOTAL_BYTES {
            return Err("the package is too large".into());
        }
        let bytes = source.read(&f.path, f.size)?;
        if bytes.len() as u64 != f.size || hex(&Sha256::digest(&bytes)) != f.sha256.to_ascii_lowercase() {
            return Err(format!("{} does not match the manifest", f.path));
        }
        files.insert(f.path.clone(), bytes);
    }
    for name in source.names()? {
        if name != MANIFEST && name != SIGNATURE && !files.contains_key(&name) {
            return Err(format!("{name} is in the package but not in the manifest"));
        }
    }
    Ok(Verified { name: m.name, version: m.version, min_protocol: m.min_protocol, manifest, signature, files })
}

impl Verified {
    /// Writes the package into `dir`, which must not exist yet: every file, the manifest and its
    /// signature (so the package can be checked again from there).
    pub fn write_to(&self, dir: &std::path::Path) -> Result<(), String> {
        if dir.exists() {
            return Err(format!("{} already exists", dir.display()));
        }
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let write = |name: &str, bytes: &[u8]| std::fs::write(dir.join(name), bytes).map_err(|e| format!("write {name}: {e}"));
        for (name, bytes) in &self.files {
            write(name, bytes)?;
        }
        write(MANIFEST, &self.manifest)?;
        write(SIGNATURE, &self.signature)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    pub struct TestKey {
        pub pk: minisign::PublicKey,
        pub sk: minisign::SecretKey,
    }

    impl TestKey {
        pub fn new() -> Self {
            let kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
            Self { pk: kp.pk, sk: kp.sk }
        }
        pub fn verify_key(&self) -> PublicKey {
            PublicKey::from_base64(&self.pk.to_base64()).unwrap()
        }
        pub fn sign(&self, data: &[u8]) -> Vec<u8> {
            minisign::sign(Some(&self.pk), &self.sk, Cursor::new(data), Some("ppm test"), Some("test")).unwrap().into_string().into_bytes()
        }
    }

    /// An in-memory package source.
    pub struct Mem(pub BTreeMap<String, Vec<u8>>);

    impl PackageSource for Mem {
        fn read(&self, name: &str, max: u64) -> Result<Vec<u8>, String> {
            let b = self.0.get(name).ok_or(format!("{name} is missing"))?;
            if b.len() as u64 > max {
                return Err(format!("{name} is too large"));
            }
            Ok(b.clone())
        }
        fn names(&self) -> Result<Vec<String>, String> {
            Ok(self.0.keys().cloned().collect())
        }
    }

    pub fn package(key: &TestKey, name: &str, version: &str, files: &[(&str, &[u8])]) -> Mem {
        let list: Vec<_> = files.iter().map(|(n, b)| serde_json::json!({"path": n, "size": b.len(), "sha256": hex(&Sha256::digest(b))})).collect();
        let manifest = serde_json::json!({"name": name, "version": version, "minProtocol": 1, "files": list}).to_string().into_bytes();
        let mut m: BTreeMap<String, Vec<u8>> = files.iter().map(|(n, b)| (n.to_string(), b.to_vec())).collect();
        m.insert(SIGNATURE.into(), key.sign(&manifest));
        m.insert(MANIFEST.into(), manifest);
        Mem(m)
    }

    const FILES: &[(&str, &[u8])] = &[("index.html", b"<html>"), ("viewer.js", b"js")];

    #[test]
    fn a_signed_newer_package_passes_and_carries_its_files() {
        let k = TestKey::new();
        let v = verify(&package(&k, "ppm-console-ui", "1.2.0", FILES), &[k.verify_key()], "ppm-console-ui", Some("1.1.9"), 1).unwrap();
        assert_eq!((v.name.as_str(), v.version.as_str()), ("ppm-console-ui", "1.2.0"));
        assert_eq!(v.files["viewer.js"], b"js");
    }

    #[test]
    fn a_wrong_key_a_tampered_manifest_or_a_bad_signature_is_refused_before_any_file_is_read() {
        let (k, other) = (TestKey::new(), TestKey::new());
        let p = package(&k, "ppm-console-ui", "1.0.0", FILES);
        assert!(verify(&p, &[other.verify_key()], "ppm-console-ui", None, 1).unwrap_err().contains("not signed"));
        let mut tampered = package(&k, "ppm-console-ui", "1.0.0", FILES);
        let m = String::from_utf8(tampered.0[MANIFEST].clone()).unwrap().replace("1.0.0", "9.0.0");
        tampered.0.insert(MANIFEST.into(), m.into_bytes());
        assert!(verify(&tampered, &[k.verify_key()], "ppm-console-ui", None, 1).unwrap_err().contains("not signed"));
        let mut garbage = package(&k, "ppm-console-ui", "1.0.0", FILES);
        garbage.0.insert(SIGNATURE.into(), b"not a signature".to_vec());
        assert!(verify(&garbage, &[k.verify_key()], "ppm-console-ui", None, 1).is_err());
        // A file that would fail its hash is never reached when the signature fails.
        let mut both = package(&k, "ppm-console-ui", "1.0.0", FILES);
        both.0.insert("viewer.js".into(), b"JS".to_vec());
        assert!(verify(&both, &[other.verify_key()], "ppm-console-ui", None, 1).unwrap_err().contains("not signed"));
    }

    #[test]
    fn older_equal_or_unparsable_versions_and_the_wrong_name_are_refused() {
        let k = TestKey::new();
        for (version, installed) in [("1.0.0", "1.0.0"), ("0.9.9", "1.0.0"), ("1.0.0-beta.2", "1.0.0"), ("1.0.0-beta.1", "1.0.0-beta.2"), ("1.0", "0.1.0"), ("x.y.z", "0.1.0")] {
            assert!(verify(&package(&k, "ppm-console-ui", version, FILES), &[k.verify_key()], "ppm-console-ui", Some(installed), 1).is_err(), "{version} over {installed}");
        }
        assert!(verify(&package(&k, "ppm-console-host", "2.0.0", FILES), &[k.verify_key()], "ppm-console-ui", None, 1).unwrap_err().contains("not ppm-console-ui"));
    }

    #[test]
    fn missing_extra_changed_badly_named_or_oversized_files_are_refused() {
        let k = TestKey::new();
        let key = [k.verify_key()];
        let mut missing = package(&k, "ppm-console-ui", "1.0.0", FILES);
        missing.0.remove("viewer.js");
        assert!(verify(&missing, &key, "ppm-console-ui", None, 1).is_err());
        let mut extra = package(&k, "ppm-console-ui", "1.0.0", FILES);
        extra.0.insert("extra.js".into(), b"x".to_vec());
        assert!(verify(&extra, &key, "ppm-console-ui", None, 1).unwrap_err().contains("not in the manifest"));
        let mut changed = package(&k, "ppm-console-ui", "1.0.0", FILES);
        changed.0.insert("viewer.js".into(), b"JS".to_vec());
        assert!(verify(&changed, &key, "ppm-console-ui", None, 1).unwrap_err().contains("does not match"));
        for bad in ["..\\up.js", "a/b.js", ".hidden", "manifest.json"] {
            let p = package(&k, "ppm-console-ui", "1.0.0", &[("index.html", b"<html>"), (bad, b"x")]);
            assert!(verify(&p, &key, "ppm-console-ui", None, 1).is_err(), "{bad}");
        }
        let big = vec![0u8; (MAX_FILE_BYTES + 1) as usize];
        let p = package(&k, "ppm-console-ui", "1.0.0", &[("index.html", &big)]);
        assert!(verify(&p, &key, "ppm-console-ui", None, 1).unwrap_err().contains("too large"));
    }

    #[test]
    fn a_package_needing_a_newer_protocol_is_refused() {
        let k = TestKey::new();
        let p = package(&k, "ppm-console-ui", "1.0.0", FILES);
        assert!(verify(&p, &[k.verify_key()], "ppm-console-ui", None, 0).unwrap_err().contains("protocol"));
    }

    #[test]
    fn a_folder_source_refuses_links_and_a_written_package_checks_again() {
        let k = TestKey::new();
        let v = verify(&package(&k, "ppm-console-ui", "1.0.0", FILES), &[k.verify_key()], "ppm-console-ui", None, 1).unwrap();
        let mut n = [0u8; 6];
        getrandom::getrandom(&mut n).unwrap();
        let dir = std::env::temp_dir().join(format!("ppm-signed-{}", hex(&n)));
        v.write_to(&dir).unwrap();
        assert!(v.write_to(&dir).is_err(), "never into an existing folder");
        let again = verify(&Folder(dir.clone()), &[k.verify_key()], "ppm-console-ui", None, 1).unwrap();
        assert_eq!(again.files, v.files);
        std::fs::create_dir(dir.join("sub")).unwrap();
        assert!(verify(&Folder(dir.clone()), &[k.verify_key()], "ppm-console-ui", None, 1).is_err(), "a folder inside is refused");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn versions_order_like_semver() {
        assert_eq!(compare_versions("1.0.0", "0.9.9"), Some(Ordering::Greater));
        assert_eq!(compare_versions("1.0.0", "1.0.0-rc.1"), Some(Ordering::Greater));
        assert_eq!(compare_versions("1.0.0-beta.10", "1.0.0-beta.9"), Some(Ordering::Greater));
        assert_eq!(compare_versions("1.0.0-beta", "1.0.0-alpha"), Some(Ordering::Greater));
        assert_eq!(compare_versions("0.27.0-beta.1", "0.27.0-beta.1"), Some(Ordering::Equal));
        assert_eq!(compare_versions("1.0", "1.0.0"), None);
    }

    /// The owner's release key, as the owner gave it (its public half only).
    const OWNER_KEY: &str = "RWS620I8hX7pDpe/zZGEOzyJkGkjHwCYtv5MWUO7URdukJFIK5fQXIu8";

    #[test]
    fn this_build_carries_the_owners_release_key_0ee97e853c42dbba() {
        let keys = release_keys().expect("the release key list parses");
        assert_eq!(keys.len(), 1);
        assert!(RELEASE_KEYS.lines().any(|l| l.trim() == OWNER_KEY));
        // A minisign public key is "Ed", the key id (8 bytes, little-endian), then the 32-byte key.
        use base64::Engine;
        let raw = base64::engine::general_purpose::STANDARD.decode(OWNER_KEY).unwrap();
        assert_eq!((raw.len(), &raw[..2]), (42, &b"Ed"[..]));
        let mut id = raw[2..10].to_vec();
        id.reverse();
        let hex: String = id.iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(hex, "0EE97E853C42DBBA");
    }

    /// A signature carrying the owner key's id but not made with the owner's secret key is refused.
    /// (No valid signature exists in this repository: only the owner can make one.)
    #[test]
    fn a_forged_signature_under_the_owners_key_id_is_refused() {
        use base64::Engine;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let raw = base64::engine::general_purpose::STANDARD.decode(OWNER_KEY).unwrap();
        let key_id = &raw[2..10];
        let mut sig = b"Ed".to_vec();
        sig.extend_from_slice(key_id);
        sig.extend_from_slice(&[7u8; 64]);
        let text = format!("untrusted comment: forged\n{}\ntrusted comment: timestamp:0\tfile:manifest.json\n{}\n", b64(&sig), b64(&[9u8; 64]));
        let signature = Signature::decode(&text).expect("well-formed, so it reaches the key check");
        let key = PublicKey::from_base64(OWNER_KEY).unwrap();
        assert!(key.verify(b"{\"name\":\"ppm-console-ui\"}", &signature, false).is_err());
        assert!(key.verify(b"{\"name\":\"ppm-console-ui\"}", &signature, true).is_err());
    }
}
