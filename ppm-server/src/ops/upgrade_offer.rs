//! An update is offered only when this machine can install it now:
//! - the release's main package names this machine's platform package (`@hienlh/ppm-<os>-<cpu>`, npm's name for it) at
//!   exactly its own version, and
//! - that platform package resolves on the registry at that version, built for this OS and CPU.
//!
//! The second half matters in a real window: at 0.28.0-beta.3 the main package was visible about nine minutes before
//! the platform packages. Offered then, an install would fail (safely, but not smoothly). A release cut without one
//! platform is never offered on it either. TS 0.27.4 holds the same rule for the 0.27 → 0.28 offer; this is the Rust
//! side, for 0.28 → later.
//!
//! Cost: one request for the main package's metadata, and one more for the platform package's only when the main one
//! names it. Both are part of `check_for_update`, so they are cached wherever its answer is (the status route's
//! five-minute cache). A failure to reach the registry counts as "no update yet", like a failed dist-tags read.
use crate::notifications::http;
use serde_json::Value;
use std::sync::Mutex;

const META_TIMEOUT_SECS: u64 = 10;

/// The names in an `os`/`cpu` field, which npm allows as one string or an array of them.
fn listed(field: &Value) -> Vec<&str> {
    match field {
        Value::String(s) => vec![s.as_str()],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

/// Why `package@version` cannot be installed on `platform` (npm's name for this machine, `linux-x64`), from the main
/// package's metadata for that version and the platform package's (`None` when the registry does not have it yet);
/// `None` when it can.
pub(crate) fn why_not_installable(
    package: &str,
    version: &str,
    platform: &str,
    main: &Value,
    platform_meta: Option<&Value>,
) -> Option<String> {
    if main["name"].as_str() != Some(package) || main["version"].as_str() != Some(version) {
        return Some(format!("the registry's answer does not describe {package}@{version}"));
    }
    // Exactly the release's own version: a range or another version is not this release's build.
    let name = format!("{package}-{platform}");
    if main["optionalDependencies"][name.as_str()].as_str() != Some(version) {
        return Some(format!("it has no build for {platform}"));
    }
    let Some(meta) = platform_meta else {
        return Some(format!("{name}@{version} is not on the registry yet (try again in a few minutes)"));
    };
    if meta["name"].as_str() != Some(name.as_str()) || meta["version"].as_str() != Some(version) {
        return Some(format!("the registry's answer does not describe {name}@{version}"));
    }
    let (os, cpu) = platform.split_once('-').unwrap_or((platform, ""));
    for (key, want) in [("os", os), ("cpu", cpu)] {
        let names = listed(&meta[key]);
        // A package that lists no os/cpu restricts nothing; one that does must include this machine's.
        if !names.is_empty() && !names.contains(&want) {
            return Some(format!("{name}@{version} is not built for {platform}"));
        }
    }
    None
}

/// `{registry}/<name>/<version>`: `Ok(None)` when the registry has no such version.
async fn metadata(registry: &str, name: &str, version: &str) -> Result<Option<Value>, String> {
    let url = format!("{registry}/{}/{version}", name.replace('/', "%2f"));
    let reply = http::send("GET", &url, &[("Accept", "application/json")], None, META_TIMEOUT_SECS, true).await?;
    if reply.status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&reply.status) {
        return Err(format!("the registry answered HTTP {} for {name}@{version}", reply.status));
    }
    serde_json::from_slice(&reply.body).map(Some).map_err(|e| format!("unreadable metadata for {name}@{version}: {e}"))
}

/// Why a version is not offered: the registry says it cannot be installed here, or the registry could not be asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotOffered {
    NotInstallable(String),
    Unchecked(String),
}

impl NotOffered {
    /// The sentence `ppm upgrade --check` and an apply give for `version`.
    pub(crate) fn sentence(&self, version: &str) -> String {
        match self {
            Self::NotInstallable(why) => format!("v{version} is not offered on this machine yet: {why}"),
            Self::Unchecked(why) => format!("v{version} is not offered: whether it can be installed here could not be checked ({why})"),
        }
    }
}

/// `Ok` when `package@version` can be installed here (see the module comment), else why not.
pub(crate) async fn installable_here(registry: &str, package: &str, version: &str) -> Result<(), NotOffered> {
    let platform = super::upgrade::npm_platform().map_err(NotOffered::NotInstallable)?;
    let main = metadata(registry, package, version)
        .await
        .map_err(NotOffered::Unchecked)?
        .ok_or_else(|| NotOffered::NotInstallable(format!("{package}@{version} is not on the registry")))?;
    let name = format!("{package}-{platform}");
    // The one extra request, made only when the main package names this machine's package at this version.
    let platform_meta = if main["optionalDependencies"][name.as_str()].as_str() == Some(version) {
        metadata(registry, &name, version).await.map_err(NotOffered::Unchecked)?
    } else {
        None
    };
    why_not_installable(package, version, platform, &main, platform_meta.as_ref()).map_or(Ok(()), |w| Err(NotOffered::NotInstallable(w)))
}

/// The version last logged as not offered, so the supervisor's periodic check says it once, not every time.
static NOT_OFFERED: Mutex<Option<String>> = Mutex::new(None);

/// Logs that `version` is newer but is not offered, and why: a refusal once per version, a failed check each time
/// (it is not remembered, so the refusal a later check finds is still logged).
pub(crate) fn note_not_offered(version: &str, why: &NotOffered) {
    match why {
        NotOffered::NotInstallable(_) => {
            let mut last = NOT_OFFERED.lock().unwrap_or_else(|p| p.into_inner());
            if last.as_deref() != Some(version) {
                log_info!("upgrade", "{}", why.sentence(version));
                *last = Some(version.to_owned());
            }
        }
        NotOffered::Unchecked(_) => log_warn!("upgrade", "{}", why.sentence(version)),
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

    fn platform_meta(platform: &str, version: &str, os: Value, cpu: Value) -> Value {
        json!({ "name": format!("{PKG}-{platform}"), "version": version, "os": os, "cpu": cpu })
    }

    #[test]
    fn a_release_with_this_machines_package_published_is_installable() {
        let main = main_with(&["linux-x64", "darwin-arm64", "win32-x64"], "0.28.1");
        let plat = platform_meta("win32-x64", "0.28.1", json!(["win32"]), json!(["x64"]));
        assert_eq!(why_not_installable(PKG, "0.28.1", "win32-x64", &main, Some(&plat)), None);
        // npm allows os and cpu as a plain string too.
        let plat = platform_meta("win32-x64", "0.28.1", json!("win32"), json!("x64"));
        assert_eq!(why_not_installable(PKG, "0.28.1", "win32-x64", &main, Some(&plat)), None);
        // A platform package that lists no os/cpu restricts nothing.
        let plat = json!({ "name": format!("{PKG}-win32-x64"), "version": "0.28.1" });
        assert_eq!(why_not_installable(PKG, "0.28.1", "win32-x64", &main, Some(&plat)), None);
    }

    /// The beta.3 window: the main package is on the registry, this machine's platform package not yet.
    #[test]
    fn the_main_package_published_before_the_platform_package_is_not_offered_yet() {
        let main = main_with(&["linux-x64", "linux-arm64", "darwin-arm64", "darwin-x64", "win32-x64"], "0.28.1");
        let why = why_not_installable(PKG, "0.28.1", "linux-x64", &main, None).unwrap();
        assert!(why.contains("@hienlh/ppm-linux-x64@0.28.1 is not on the registry yet"), "{why}");
    }

    #[test]
    fn a_release_cut_without_this_platform_is_not_offered() {
        // The linux-arm64 case: three platforms built, linux in the main package's os, none for this CPU.
        let main = main_with(&["linux-x64", "darwin-arm64", "darwin-x64"], "0.28.1");
        let why = why_not_installable(PKG, "0.28.1", "linux-arm64", &main, None).unwrap();
        assert!(why.contains("no build for linux-arm64"), "{why}");
        // A TS-style main package with no platform packages at all.
        let ts = json!({ "name": PKG, "version": "0.28.1" });
        assert!(why_not_installable(PKG, "0.28.1", "linux-x64", &ts, None).is_some());
    }

    #[test]
    fn a_platform_package_at_another_version_or_for_another_system_is_not_offered() {
        // A range or another version in optionalDependencies is not the release's own build.
        let mut main = main_with(&["linux-x64"], "0.28.1");
        main["optionalDependencies"][format!("{PKG}-linux-x64")] = json!("^0.28.0");
        assert!(why_not_installable(PKG, "0.28.1", "linux-x64", &main, None).unwrap().contains("no build"));
        let main = main_with(&["linux-x64"], "0.28.1");
        let wrong_cpu = platform_meta("linux-x64", "0.28.1", json!(["linux"]), json!(["arm64"]));
        assert!(why_not_installable(PKG, "0.28.1", "linux-x64", &main, Some(&wrong_cpu)).unwrap().contains("not built for"));
        let wrong_os = platform_meta("linux-x64", "0.28.1", json!(["darwin"]), json!(["x64"]));
        assert!(why_not_installable(PKG, "0.28.1", "linux-x64", &main, Some(&wrong_os)).is_some());
        let other_version = platform_meta("linux-x64", "0.28.0", json!(["linux"]), json!(["x64"]));
        assert!(why_not_installable(PKG, "0.28.1", "linux-x64", &main, Some(&other_version)).is_some());
        let other_main = main_with(&["linux-x64"], "0.28.0");
        assert!(why_not_installable(PKG, "0.28.1", "linux-x64", &other_main, None).unwrap().contains("does not describe"));
    }
}
