//! One npm package fetched from the registry the way the upgrade does it (`ops/upgrade.rs`): its metadata names the
//! tarball and its `dist.integrity`, the tarball is refused unless it hashes to that integrity, and it is unpacked
//! with the system `tar` into a staging folder of the caller's, which then moves what it wants into place.
use crate::notifications::http;
use serde_json::Value;
use std::path::{Path, PathBuf};

const META_TIMEOUT_SECS: u64 = 20;

/// Where a release's tarball is and what it must hash to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Dist {
    pub tarball: String,
    pub integrity: String,
}

/// `{registry}/<name>/<version>`, with the scope's slash escaped as npm does.
pub(super) fn metadata_url(registry: &str, name: &str, version: &str) -> String {
    format!("{registry}/{}/{version}", name.replace('/', "%2f"))
}

/// Reads `dist` out of a version's metadata, refusing an answer about another package or version, a tarball served
/// from anywhere but `registry`, or one with no sha512 integrity (the only hash `download_verified` accepts from npm).
pub(super) fn parse_dist(meta: &Value, registry: &str, name: &str, version: &str) -> Result<Dist, String> {
    if meta["name"].as_str() != Some(name) || meta["version"].as_str() != Some(version) {
        return Err(format!("npm metadata does not describe {name}@{version}"));
    }
    let tarball = meta["dist"]["tarball"].as_str().ok_or_else(|| format!("npm metadata has no tarball for {name}@{version}"))?;
    if !tarball.starts_with(&format!("{registry}/")) {
        return Err(format!("the tarball of {name}@{version} is outside {registry}"));
    }
    let integrity = meta["dist"]["integrity"].as_str().unwrap_or_default();
    if !integrity.split_whitespace().any(|h| h.starts_with("sha512-")) {
        return Err(format!("npm metadata has no sha512 integrity for {name}@{version}"));
    }
    Ok(Dist { tarball: tarball.to_owned(), integrity: integrity.to_owned() })
}

pub(super) async fn dist(registry: &str, name: &str, version: &str) -> Result<Dist, String> {
    let url = metadata_url(registry, name, version);
    let reply = http::send("GET", &url, &[("Accept", "application/json")], None, META_TIMEOUT_SECS, true).await?;
    if reply.status == 404 {
        return Err(format!("{name}@{version} is not on npm"));
    }
    if !(200..300).contains(&reply.status) {
        return Err(format!("npm metadata for {name}@{version}: HTTP {}", reply.status));
    }
    let meta: Value = serde_json::from_slice(&reply.body).map_err(|e| format!("npm metadata for {name}@{version}: {e}"))?;
    parse_dist(&meta, registry, name, version)
}

/// Downloads and checks `name@version` into `stage`, unpacks it there, and returns the unpacked package's root (npm
/// puts everything under `package/`). `on_progress(received, total)` follows the download.
pub(crate) async fn fetch(
    registry: &str,
    name: &str,
    version: &str,
    stage: &Path,
    on_progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let dist = dist(registry, name, version).await?;
    let archive = stage.join("package.tgz");
    crate::speech::install::download_verified(&dist.tarball, &archive, &dist.integrity, on_progress).await?;
    let unpacked = stage.join("x");
    std::fs::create_dir_all(&unpacked).map_err(|e| e.to_string())?;
    crate::ops::upgrade::extract_archive(&archive, &unpacked).await?;
    let _ = std::fs::remove_file(&archive);
    let root = unpacked.join("package");
    if !root.join("package.json").is_file() {
        return Err(format!("{name}@{version}: the tarball has no package/package.json"));
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const REG: &str = "https://registry.npmjs.org";

    fn meta(tarball: &str, integrity: &str) -> Value {
        json!({ "name": "@hienlh/ppm-win32-x64", "version": "0.28.0", "dist": { "tarball": tarball, "integrity": integrity } })
    }

    #[test]
    fn a_scoped_name_is_escaped_in_the_metadata_url() {
        assert_eq!(
            metadata_url(REG, "@anthropic-ai/claude-agent-sdk", "0.3.322"),
            "https://registry.npmjs.org/@anthropic-ai%2fclaude-agent-sdk/0.3.322"
        );
    }

    #[test]
    fn dist_is_read_only_from_an_answer_about_this_release_served_by_the_registry_with_sha512() {
        let tgz = format!("{REG}/@hienlh/ppm-win32-x64/-/ppm-win32-x64-0.28.0.tgz");
        let ok = parse_dist(&meta(&tgz, "sha1-abc sha512-xyz"), REG, "@hienlh/ppm-win32-x64", "0.28.0").unwrap();
        assert_eq!(ok, Dist { tarball: tgz.clone(), integrity: "sha1-abc sha512-xyz".into() });

        let other_version = parse_dist(&meta(&tgz, "sha512-xyz"), REG, "@hienlh/ppm-win32-x64", "0.28.1");
        assert!(other_version.unwrap_err().contains("does not describe"));
        let other_host = parse_dist(&meta("https://evil.example/p.tgz", "sha512-xyz"), REG, "@hienlh/ppm-win32-x64", "0.28.0");
        assert!(other_host.unwrap_err().contains("outside"));
        let no_sha512 = parse_dist(&meta(&tgz, "sha1-abc"), REG, "@hienlh/ppm-win32-x64", "0.28.0");
        assert!(no_sha512.unwrap_err().contains("sha512"));
    }
}
