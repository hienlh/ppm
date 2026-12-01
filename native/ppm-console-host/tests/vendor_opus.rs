//! The libopus sources built into the service are exactly the ones checked against Xiph's
//! published hash (vendor/opus/README): every file is pinned in vendor/opus/SHA256SUMS, and a
//! changed, added or missing file fails here rather than being compiled silently by build.rs.

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn vendor() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vendor").join("opus")
}

fn files_under(dir: &Path, root: &Path, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            files_under(&p, root, out);
        } else {
            out.push(p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
        }
    }
}

#[test]
fn every_vendored_libopus_file_matches_its_pinned_hash() {
    let root = vendor();
    let sums = std::fs::read_to_string(root.join("SHA256SUMS")).expect("vendor/opus/SHA256SUMS");
    let pinned: BTreeMap<String, String> = sums.lines().filter(|l| !l.is_empty()).map(|l| {
        let (hash, path) = l.split_once("  ").expect("hash, two spaces, path");
        (path.to_string(), hash.to_string())
    }).collect();
    assert!(pinned.len() > 150, "the list covers the sources ({} entries)", pinned.len());
    let mut present = Vec::new();
    files_under(&root, &root, &mut present);
    // Written for this repository, not taken from the tarball.
    present.retain(|p| !matches!(p.as_str(), "README" | "SHA256SUMS" | ".gitattributes"));
    for p in &present {
        let want = pinned.get(p).unwrap_or_else(|| panic!("vendor/opus/{p} is not in SHA256SUMS: an added file"));
        let got = format!("{:x}", Sha256::digest(std::fs::read(root.join(p)).unwrap()));
        assert_eq!(&got, want, "vendor/opus/{p} changed");
    }
    for p in pinned.keys() {
        assert!(present.contains(p), "vendor/opus/{p} is listed but missing");
    }
}

/// The one function copied out of upstream's decoder file, unchanged (see the file).
#[test]
fn the_packet_helper_copied_from_upstream_is_unchanged() {
    let shim = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("opus-shim").join("opus_packet_frames.c");
    let got = format!("{:x}", Sha256::digest(std::fs::read(shim).unwrap()));
    assert_eq!(got, "6c592e876b40d7d03dfb315b756e4012ae2d6b141a1aa97922a3744f770bbe55");
}