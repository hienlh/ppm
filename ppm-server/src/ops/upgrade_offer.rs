//! An update is offered only when this machine can install it: the release's main package must name this machine's
//! platform package (`@hienlh/ppm-<os>-<cpu>`, npm's name for it) at exactly its own version. A release cut without one
//! platform is then never offered on it, and no install starts that would end in "nothing was upgraded"
//! (`upgrade_npm_install_within`) or a 404 for the tarball. TS 0.27.4 holds the same rule for the 0.27 → 0.28 offer;
//! this is the Rust side, for 0.28 → later.
//!
//! The platform package itself is not asked for: the release publishes every platform package before the main package
//! that names them (`docs/release-ci.md`), and one that is missing anyway still fails its install safely.
//!
//! `check_for_update` (the supervisor's check, `ppm upgrade`, Settings → Updates and `apply`) asks this once dist-tags
//! name a newer version; a failure to reach the registry counts as "no update yet", like a failed dist-tags read.
use crate::notifications::http;
use serde_json::Value;
use std::sync::Mutex;

const META_TIMEOUT_SECS: u64 = 10;

/// Why `package@version` cannot be installed on `platform` (npm's name for this machine, `linux-x64`), read from the main
/// package's metadata for that version; `None` when it can.
pub(crate) fn why_not_installable(package: &str, version: &str, platform: &str, main: &Value) -> Option<String> {
    if main["name"].as_str() != Some(package) || main["version"].as_str() != Some(version) {
        return Some(format!("the registry's answer does not describe {package}@{version}"));
    }
    // Exactly the release's own version: a range or another version is not this release's build.
    let name = format!("{package}-{platform}");
    (main["optionalDependencies"][name.as_str()].as_str() != Some(version))
        .then(|| format!("v{version} has no build for {platform} yet"))
}

/// `Ok` when `package@version` can be installed here (see the module comment), else why not.
pub(crate) async fn installable_here(registry: &str, package: &str, version: &str) -> Result<(), String> {
    let platform = super::upgrade::npm_platform()?;
    let url = format!("{registry}/{}/{version}", package.replace('/', "%2f"));
    let reply = http::send("GET", &url, &[("Accept", "application/json")], None, META_TIMEOUT_SECS, true).await?;
    if reply.status == 404 {
        return Err(format!("v{version} is not on the registry"));
    }
    if !(200..300).contains(&reply.status) {
        return Err(format!("npm metadata for {package}@{version}: HTTP {}", reply.status));
    }
    let main: Value =
        serde_json::from_slice(&reply.body).map_err(|e| format!("npm metadata for {package}@{version}: {e}"))?;
    why_not_installable(package, version, platform, &main).map_or(Ok(()), Err)
}

/// The version last logged as not offered, so the supervisor's periodic check says it once, not every time.
static NOT_OFFERED: Mutex<Option<String>> = Mutex::new(None);

/// Logs, once per version, that `version` is newer but is not offered, and why.
pub(crate) fn note_not_offered(version: &str, why: &str) {
    let mut last = NOT_OFFERED.lock().unwrap_or_else(|p| p.into_inner());
    if last.as_deref() != Some(version) {
        log_info!("upgrade", "v{version} is published but not offered on this machine: {why}");
        *last = Some(version.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PKG: &str = "@hienlh/ppm";

    fn main_with(platforms: &[&str], version: &str) -> Value {
        let deps: serde_json::Map<String, Value> =
            platforms.iter().map(|p| (format!("{PKG}-{p}"), Value::from(version))).collect();
        json!({ "name": PKG, "version": version, "optionalDependencies": deps })
    }

    #[test]
    fn a_release_naming_this_machines_package_at_its_own_version_is_installable() {
        let main = main_with(&["linux-x64", "darwin-arm64", "win32-x64"], "0.28.1");
        assert_eq!(why_not_installable(PKG, "0.28.1", "win32-x64", &main), None);
        assert_eq!(why_not_installable(PKG, "0.28.1", "linux-x64", &main), None);
    }

    #[test]
    fn a_release_cut_without_this_platform_is_not_offered() {
        // The linux-arm64 case: three platforms built, linux in the main package's os, none for this CPU.
        let main = main_with(&["linux-x64", "darwin-arm64", "darwin-x64"], "0.28.1");
        let why = why_not_installable(PKG, "0.28.1", "linux-arm64", &main).unwrap();
        assert!(why.contains("no build for linux-arm64"), "{why}");
        // A TS-style main package with no platform packages at all.
        let ts = json!({ "name": PKG, "version": "0.28.1" });
        assert!(why_not_installable(PKG, "0.28.1", "linux-x64", &ts).is_some());
    }

    #[test]
    fn a_platform_package_named_at_another_version_or_a_wrong_answer_is_not_offered() {
        let mut main = main_with(&["linux-x64"], "0.28.1");
        main["optionalDependencies"][format!("{PKG}-linux-x64")] = json!("^0.28.0");
        assert!(why_not_installable(PKG, "0.28.1", "linux-x64", &main).unwrap().contains("no build"));
        main["optionalDependencies"][format!("{PKG}-linux-x64")] = json!("0.28.0");
        assert!(why_not_installable(PKG, "0.28.1", "linux-x64", &main).is_some());
        let other = main_with(&["linux-x64"], "0.28.0");
        assert!(why_not_installable(PKG, "0.28.1", "linux-x64", &other).unwrap().contains("does not describe"));
    }
}
