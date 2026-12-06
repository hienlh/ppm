//! The viewer package the service serves on its direct port (`ppm-console-ui`): a flat folder of
//! files listed, with size and SHA-256, in its `manifest.json`. Checked as a whole when the service
//! starts and then served from memory, so a file changed afterwards is never what goes out; a
//! folder that does not match its manifest is not served at all.
//!
//! The same rules a signed package will follow: flat names from a short alphabet, no `..`, no
//! subfolders, no file the manifest does not list, sizes capped. The one file besides the manifest
//! the folder may hold is the release signature, `manifest.json.minisig`: a released package is
//! the folder plus its signature. It is allowed only under that exact name, as a plain file, and is
//! never one of the files the manifest lists or the service serves.

use crate::signed_package::SIGNATURE;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

/// The page being served; `stage-ui` swaps it while the service runs.
pub type UiSlot = Arc<RwLock<Option<Arc<UiPackage>>>>;

pub const PACKAGE_NAME: &str = "ppm-console-ui";
pub const MAX_FILES: usize = 64;
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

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

#[derive(Debug)]
pub struct UiPackage {
    pub version: String,
    pub min_protocol: u32,
    files: BTreeMap<String, Vec<u8>>,
}

/// A name a package may use: letters, digits, `-`, `_`, `.`, not starting or ending with a dot, no
/// `..`. Not ending with one because Windows drops a trailing dot when it opens a file, so
/// `manifest.json.minisig.` would name the signature itself.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !name.eq_ignore_ascii_case("manifest.json")
        && !name.eq_ignore_ascii_case(SIGNATURE)
}

pub fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl UiPackage {
    /// A package already checked elsewhere (a signed staged package), served from these bytes.
    pub fn from_parts(version: String, min_protocol: u32, files: BTreeMap<String, Vec<u8>>) -> Self {
        Self { version, min_protocol, files }
    }

    /// Reads and checks the whole folder. `protocol`: the service's protocol version, which the
    /// package must not need more than.
    pub fn load(dir: &Path, protocol: u32) -> Result<Self, String> {
        let manifest_path = dir.join("manifest.json");
        let meta = std::fs::symlink_metadata(&manifest_path).map_err(|e| format!("manifest.json: {e}"))?;
        if !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES {
            return Err("manifest.json is not a plain file of sensible size".into());
        }
        let text = std::fs::read_to_string(&manifest_path).map_err(|e| format!("manifest.json: {e}"))?;
        let m: Manifest = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("manifest.json: {e}"))?;
        if m.name != PACKAGE_NAME {
            return Err(format!("manifest names {}, not {PACKAGE_NAME}", m.name));
        }
        if m.min_protocol > protocol {
            return Err(format!("the package needs protocol {}, this service speaks {protocol}", m.min_protocol));
        }
        if m.files.is_empty() || m.files.len() > MAX_FILES {
            return Err(format!("{} files listed", m.files.len()));
        }
        if !m.files.iter().any(|f| f.path == "index.html") {
            return Err("no index.html".into());
        }
        let mut files = BTreeMap::new();
        let mut total = 0u64;
        for f in &m.files {
            if !valid_name(&f.path) {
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
            let path = dir.join(&f.path);
            // A link could point anywhere; only plain files of the stated size are read.
            let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", f.path))?;
            if !meta.is_file() || meta.len() != f.size {
                return Err(format!("{} is not a plain file of {} bytes", f.path, f.size));
            }
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", f.path))?;
            if bytes.len() as u64 != f.size || hex(&Sha256::digest(&bytes)) != f.sha256.to_ascii_lowercase() {
                return Err(format!("{} does not match the manifest", f.path));
            }
            files.insert(f.path.clone(), bytes);
        }
        // Nothing in the folder that the manifest does not list, except the manifest itself and the
        // release signature beside it (exact name, a plain file; it is never read or served here).
        for entry in std::fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name == SIGNATURE {
                let meta = std::fs::symlink_metadata(entry.path()).map_err(|e| format!("{name}: {e}"))?;
                if !meta.is_file() {
                    return Err(format!("{name} is not a plain file"));
                }
                continue;
            }
            if name != "manifest.json" && !files.contains_key(&name) {
                return Err(format!("{name} is in the folder but not in the manifest"));
            }
        }
        Ok(Self { version: m.version, min_protocol: m.min_protocol, files })
    }

    /// The file for a request path: `/` is `index.html`, `/embed` is `embed.html` (or
    /// `index.html`), `/<name>` is that file. Query strings are ignored.
    pub fn file_for(&self, url_path: &str) -> Option<(&[u8], &'static str)> {
        let path = url_path.split(['?', '#']).next().unwrap_or("");
        let name = match path {
            "/" | "" => "index.html",
            "/embed" => {
                if self.files.contains_key("embed.html") {
                    "embed.html"
                } else {
                    "index.html"
                }
            }
            p => p.strip_prefix('/')?,
        };
        if !valid_name(name) {
            return None;
        }
        self.files.get(name).map(|b| (b.as_slice(), content_type(name)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn folder(tag: &str) -> PathBuf {
        let mut n = [0u8; 6];
        getrandom::getrandom(&mut n).unwrap();
        let dir = std::env::temp_dir().join(format!("ppm-ui-{tag}-{}", hex(&n)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_package(dir: &Path, files: &[(&str, &[u8])], tweak: impl Fn(&mut serde_json::Value)) {
        let mut list = Vec::new();
        for (name, body) in files {
            std::fs::write(dir.join(name), body).unwrap();
            list.push(serde_json::json!({"path": name, "size": body.len(), "sha256": hex(&Sha256::digest(body))}));
        }
        let mut m = serde_json::json!({"name": PACKAGE_NAME, "version": "1.2.3", "minProtocol": 1, "protocol": 1, "files": list});
        tweak(&mut m);
        std::fs::write(dir.join("manifest.json"), m.to_string()).unwrap();
    }

    fn good(dir: &Path) {
        write_package(dir, &[("index.html", b"<html>"), ("viewer-1.js", b"js"), ("viewer-2.css", b"css")], |_| {});
    }

    #[test]
    fn a_matching_package_is_served_by_path() {
        let dir = folder("ok");
        good(&dir);
        let p = UiPackage::load(&dir, 1).unwrap();
        assert_eq!(p.version, "1.2.3");
        assert_eq!(p.file_for("/").unwrap(), (&b"<html>"[..], "text/html; charset=utf-8"));
        assert_eq!(p.file_for("/embed?x=1").unwrap().0, b"<html>", "embed falls back to index");
        assert_eq!(p.file_for("/viewer-1.js").unwrap().1, "text/javascript; charset=utf-8");
        for bad in ["/manifest.json", "/manifest.json.minisig", "/../config.json", "/missing.js", "/a/b.js", "//index.html", "/.hidden"] {
            assert!(p.file_for(bad).is_none(), "{bad}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_changed_extra_missing_or_badly_named_file_refuses_the_whole_package() {
        let cases: Vec<(&str, Box<dyn Fn(&Path)>)> = vec![
            ("changed", Box::new(|d: &Path| std::fs::write(d.join("viewer-1.js"), b"JS").unwrap())),
            ("extra", Box::new(|d: &Path| std::fs::write(d.join("extra.js"), b"x").unwrap())),
            ("missing", Box::new(|d: &Path| std::fs::remove_file(d.join("viewer-2.css")).unwrap())),
            ("subfolder", Box::new(|d: &Path| std::fs::create_dir(d.join("sub")).unwrap())),
        ];
        for (tag, damage) in cases {
            let dir = folder(tag);
            good(&dir);
            damage(&dir);
            assert!(UiPackage::load(&dir, 1).is_err(), "{tag} was accepted");
            std::fs::remove_dir_all(&dir).unwrap();
        }
        let tweaks: Vec<(&str, Box<dyn Fn(&mut serde_json::Value)>)> = vec![
            ("dotdot", Box::new(|m: &mut serde_json::Value| m["files"][1]["path"] = "..\\x.js".into())),
            ("name", Box::new(|m: &mut serde_json::Value| m["name"] = "other".into())),
            ("protocol", Box::new(|m: &mut serde_json::Value| m["minProtocol"] = 2.into())),
            ("size", Box::new(|m: &mut serde_json::Value| m["files"][1]["size"] = 3.into())),
            ("twice", Box::new(|m: &mut serde_json::Value| m["files"][2] = m["files"][1].clone())),
            ("noindex", Box::new(|m: &mut serde_json::Value| m["files"][0]["path"] = "start.html".into())),
        ];
        for (tag, tweak) in tweaks {
            let dir = folder(tag);
            write_package(&dir, &[("index.html", b"<html>"), ("viewer-1.js", b"js"), ("viewer-2.css", b"css")], &tweak);
            assert!(UiPackage::load(&dir, 1).is_err(), "{tag} was accepted");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn names_are_flat_and_plain() {
        for ok in ["index.html", "viewer-IyLFa1qs.js", "a_b.woff2"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", ".env", "a/b", "a\\b", "..", "a..b", "manifest.json", "manifest.json.minisig", "MANIFEST.JSON.MINISIG", "manifest.json.minisig.", "index.html.", "c:x", "a b"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    /// A released package carries its signature beside the manifest: that one file is allowed, and
    /// it is not served.
    #[test]
    fn the_release_signature_beside_the_manifest_is_allowed() {
        let dir = folder("signed");
        good(&dir);
        std::fs::write(dir.join(SIGNATURE), b"untrusted comment: x\nRWQ...\n").unwrap();
        let p = UiPackage::load(&dir, 1).unwrap();
        assert!(p.file_for("/manifest.json.minisig").is_none(), "the signature is never served");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Only that exact name, only as a file, and never smuggled in as a listed file: anything else
    /// beside the signature still refuses the package.
    #[test]
    fn the_signature_opens_no_door_for_anything_else() {
        let damages: Vec<(&str, Box<dyn Fn(&Path)>)> = vec![
            ("signed-plus-extra", Box::new(|d: &Path| {
                std::fs::write(d.join(SIGNATURE), b"sig").unwrap();
                std::fs::write(d.join("extra.js"), b"x").unwrap();
            })),
            ("other-signature-name", Box::new(|d: &Path| std::fs::write(d.join("index.html.minisig"), b"sig").unwrap())),
            ("signature-folder", Box::new(|d: &Path| std::fs::create_dir(d.join(SIGNATURE)).unwrap())),
        ];
        for (tag, damage) in damages {
            let dir = folder(tag);
            good(&dir);
            damage(&dir);
            assert!(UiPackage::load(&dir, 1).is_err(), "{tag} was accepted");
            std::fs::remove_dir_all(&dir).unwrap();
        }
        // A manifest that lists the signature as one of its files is refused, so it can never be
        // served or copied as part of the page.
        let dir = folder("listed-signature");
        write_package(&dir, &[("index.html", b"<html>"), (SIGNATURE, b"sig")], |_| {});
        assert!(UiPackage::load(&dir, 1).is_err(), "a listed signature was accepted");
        std::fs::remove_dir_all(&dir).unwrap();
        // Nor under the name with a trailing dot, which Windows would open as the signature itself.
        let dir = folder("listed-signature-dot");
        good(&dir);
        std::fs::write(dir.join(SIGNATURE), b"sig").unwrap();
        let sig_sha = hex(&Sha256::digest(b"sig"));
        let m: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
        let mut m = m;
        m["files"].as_array_mut().unwrap().push(serde_json::json!({"path": "manifest.json.minisig.", "size": 3, "sha256": sig_sha}));
        std::fs::write(dir.join("manifest.json"), m.to_string()).unwrap();
        assert!(UiPackage::load(&dir, 1).is_err(), "the signature listed with a trailing dot was accepted");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The real viewer package, when present, passes as it is.
    #[test]
    fn the_viewer_package_in_the_repository_passes_when_present() {
        // PPM_UI_PACKAGE_DIR points the test at a package elsewhere (another stream's worktree).
        let dir = std::env::var_os("PPM_UI_PACKAGE_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui"));
        if dir.join("manifest.json").exists() {
            let p = UiPackage::load(&dir, crate::control_api::PROTOCOL_VERSION).unwrap();
            assert!(p.file_for("/").is_some());
        }
    }
}
