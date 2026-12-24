//! The Console Host's signed viewer page, which a Windows release carries as `console-host/ui/` (`scripts/npm-packages.ts`)
//! for an administrator to install into the service with `update.ps1 -Ui`. An in-app upgrade swaps it with the other
//! parts, so the folder never keeps the viewer of the build it was first installed from.
//!
//! The service checks a viewer package before it installs it (its `signed_package.rs`): a minisign signature over
//! `manifest.json` by a release key, read before anything else, then each listed file's size and SHA-256, and nothing
//! in the folder that the manifest does not list. A staged viewer goes through the same checks here, with the same keys
//! ([`RELEASE_KEYS`]), before it may replace the folder's: one that fails is taken out of the stage and the folder keeps
//! the viewer it has, while the rest of the upgrade goes on (the viewer is not part of what PPM runs).
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::Path,
};

/// The part's name in the release folder and in the win32 platform package.
pub(crate) const PART: &str = "console-host";
/// The package name the service expects for a viewer (`stage-ui`).
const PACKAGE_NAME: &str = "ppm-console-ui";
const MANIFEST: &str = "manifest.json";
const SIGNATURE: &str = "manifest.json.minisig";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 4 * 1024;
// The service's own limits for a viewer package (`ui_package.rs`).
const MAX_FILES: usize = 64;
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;

/// The Console Host's release keys, one minisign public key per line (see the file for where it comes from).
const RELEASE_KEYS: &str = include_str!("console-host-release-keys.txt");

#[derive(Deserialize)]
struct Manifest {
    name: String,
    version: String,
    files: Vec<ManifestFile>,
}

#[derive(Deserialize)]
struct ManifestFile {
    path: String,
    size: u64,
    sha256: String,
}

fn release_keys() -> Result<Vec<PublicKey>, String> {
    let keys = RELEASE_KEYS
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| PublicKey::from_base64(l).map_err(|e| format!("release key {l}: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    if keys.is_empty() {
        return Err("no Console Host release key is built in".into());
    }
    Ok(keys)
}

/// A plain file (no link, no folder) of at most `max` bytes.
fn read_plain(dir: &Path, name: &str, max: u64) -> Result<Vec<u8>, String> {
    let path = dir.join(name);
    let meta = fs::symlink_metadata(&path).map_err(|e| format!("{name}: {e}"))?;
    if !meta.is_file() || meta.len() > max {
        return Err(format!("{name} is not a plain file of at most {max} bytes"));
    }
    let bytes = fs::read(&path).map_err(|e| format!("{name}: {e}"))?;
    if bytes.len() as u64 > max {
        return Err(format!("{name} grew past {max} bytes"));
    }
    Ok(bytes)
}

/// The service's rule for a file name in a viewer package: flat, short, no leading or trailing dot, no `..`.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !name.eq_ignore_ascii_case(MANIFEST)
        && !name.eq_ignore_ascii_case(SIGNATURE)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks the viewer package in `ui` (a `console-host/ui` folder) as the service would: the signature first, then the
/// manifest, then every file. Returns the package's version.
pub(crate) fn verify(ui: &Path) -> Result<String, String> {
    verify_with(ui, &release_keys()?)
}

fn verify_with(ui: &Path, keys: &[PublicKey]) -> Result<String, String> {
    let manifest = read_plain(ui, MANIFEST, MAX_MANIFEST_BYTES)?;
    let signature = read_plain(ui, SIGNATURE, MAX_SIGNATURE_BYTES)?;
    let text = std::str::from_utf8(&signature).map_err(|_| "the signature is not text".to_owned())?;
    let sig = Signature::decode(text).map_err(|e| format!("the signature cannot be read: {e}"))?;
    if !keys.iter().any(|k| k.verify(&manifest, &sig, false).is_ok()) {
        return Err(format!("{MANIFEST} is not signed by a Console Host release key ({SIGNATURE} does not match it)"));
    }
    let m: Manifest = serde_json::from_slice(&manifest).map_err(|e| format!("{MANIFEST}: {e}"))?;
    if m.name != PACKAGE_NAME {
        return Err(format!("the package is {}, not {PACKAGE_NAME}", m.name));
    }
    if m.files.is_empty() || m.files.len() > MAX_FILES {
        return Err(format!("{} files listed", m.files.len()));
    }
    let mut listed = BTreeSet::new();
    let mut total = 0u64;
    for f in &m.files {
        if !valid_name(&f.path) || !listed.insert(f.path.clone()) {
            return Err(format!("file name {:?} is not allowed or listed twice", f.path));
        }
        total += f.size;
        if f.size > MAX_FILE_BYTES || total > MAX_TOTAL_BYTES {
            return Err(format!("{} makes the package too large", f.path));
        }
        let bytes = read_plain(ui, &f.path, f.size)?;
        if bytes.len() as u64 != f.size || hex(&Sha256::digest(&bytes)) != f.sha256.to_ascii_lowercase() {
            return Err(format!("{} does not match the manifest", f.path));
        }
    }
    for e in fs::read_dir(ui).map_err(|e| format!("{}: {e}", ui.display()))? {
        let name = e.map_err(|e| e.to_string())?.file_name().to_string_lossy().into_owned();
        if name != MANIFEST && name != SIGNATURE && !listed.contains(&name) {
            return Err(format!("{name} is in the package but not in the manifest"));
        }
    }
    Ok(m.version)
}

/// Checks the viewer a stage carries, when it carries one. One that fails the check is removed from the stage, so the
/// swap leaves the folder's viewer as it is; `Some(reason)` says why, for the log. A stage holding anything in
/// `console-host/` beside `ui/` is treated the same way: the part is the signed package and nothing else.
pub(crate) fn keep_only_if_signed(stage: &Path) -> Option<String> {
    let part = stage.join(PART);
    if !part.exists() {
        return None;
    }
    let only_ui = fs::read_dir(&part)
        .map(|rd| rd.flatten().all(|e| e.file_name() == "ui"))
        .unwrap_or(false);
    let result = if only_ui { verify(&part.join("ui")).map(|_| ()) } else { Err(format!("{PART}/ holds more than ui/")) };
    let reason = result.err()?;
    let _ = fs::remove_dir_all(&part);
    Some(reason)
}

#[cfg(test)]
mod tests;
