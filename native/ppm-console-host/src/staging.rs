//! Installing a signed package the control pipe was handed (`stage-ui`; security design D15).
//!
//! A viewer package goes to `<program folder>\ui-staged\<version>\` (only administrators can write
//! there), the pointer `ui-staged\current` is switched to it in one rename, and the highest version
//! ever installed is recorded in the state folder, so a package can never take the service back to
//! an older page. At start the staged package, checked again with its signature, wins over the
//! installer's `ui\`.

use crate::signed_package::{compare_versions, verify, Folder, PackageSource, Verified};
use crate::ui_package::{UiPackage, PACKAGE_NAME};
use minisign_verify::PublicKey;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Versions {
    #[serde(default)]
    pub ui: Option<String>,
    #[serde(default)]
    pub core: Option<String>,
}

impl Versions {
    pub fn load(file: &Path) -> Self {
        std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, file: &Path) -> Result<(), String> {
        if let Some(d) = file.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, file).map_err(|e| format!("rename {}: {e}", file.display()))
    }
}

/// The higher of two optional versions.
fn highest<'a>(a: Option<&'a str>, b: Option<&'a str>) -> Option<&'a str> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if compare_versions(x, y) == Some(Ordering::Less) { y } else { x }),
        (x, None) => x,
        (None, y) => y,
    }
}

pub struct UiStaging {
    pub program_dir: PathBuf,
    pub versions_file: PathBuf,
}

impl UiStaging {
    fn staged_root(&self) -> PathBuf {
        self.program_dir.join("ui-staged")
    }

    fn pointer(&self) -> PathBuf {
        self.staged_root().join("current")
    }

    /// The version a new package must beat: the higher of the one served now and the highest ever
    /// recorded.
    pub fn installed_version(&self, serving: Option<&str>) -> Option<String> {
        let recorded = Versions::load(&self.versions_file);
        highest(serving, recorded.ui.as_deref()).map(str::to_string)
    }

    /// Checks and installs a package from `source`. `serving`: the version served now. Returns the
    /// package, ready to serve. (The service splits this in two: it checks as the user who asked,
    /// then installs as itself; see `install`.)
    pub fn stage(&self, source: &dyn PackageSource, keys: &[PublicKey], serving: Option<&str>, protocol: u32) -> Result<UiPackage, String> {
        let installed = self.installed_version(serving);
        let v = verify(source, keys, PACKAGE_NAME, installed.as_deref(), protocol)?;
        self.install(v)
    }

    /// Installs a package `verify` accepted (name `ppm-console-ui`, newer than `installed_version`).
    pub fn install(&self, v: Verified) -> Result<UiPackage, String> {
        if v.name != PACKAGE_NAME {
            return Err(format!("{} is not a viewer package", v.name));
        }
        if self.installed_version(None).is_some_and(|have| compare_versions(&v.version, &have) != Some(Ordering::Greater)) {
            return Err(format!("version {} is not newer than the installed one", v.version));
        }
        if !v.files.contains_key("index.html") {
            return Err("the package has no index.html".into());
        }
        let dir = self.staged_root().join(&v.version);
        if dir.exists() {
            // A folder left by an earlier attempt that never became current.
            std::fs::remove_dir_all(&dir).map_err(|e| format!("remove {}: {e}", dir.display()))?;
        }
        v.write_to(&dir)?;
        let tmp = self.staged_root().join("current.tmp");
        std::fs::write(&tmp, v.version.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, self.pointer()).map_err(|e| format!("switch to {}: {e}", v.version))?;
        let mut versions = Versions::load(&self.versions_file);
        versions.ui = Some(v.version.clone());
        versions.save(&self.versions_file)?;
        Ok(UiPackage::from_parts(v.version, v.min_protocol, v.files))
    }

    /// The staged package the pointer names, checked again with its signature; `None` if there is
    /// none or it does not pass (the installer's `ui\` is used then).
    pub fn load_current(&self, keys: &[PublicKey], protocol: u32) -> Result<Option<UiPackage>, String> {
        let Ok(version) = std::fs::read_to_string(self.pointer()) else { return Ok(None) };
        let version = version.trim();
        if compare_versions(version, "0.0.0").is_none() {
            return Err(format!("ui-staged\\current names {version:?}, not a version"));
        }
        let v = verify(&Folder(self.staged_root().join(version)), keys, PACKAGE_NAME, None, protocol)?;
        if v.version != version {
            return Err(format!("ui-staged\\{version} holds version {}", v.version));
        }
        Ok(Some(UiPackage::from_parts(v.version, v.min_protocol, v.files)))
    }
}

/// The core package's name and the program it must carry.
pub const CORE_PACKAGE: &str = "ppm-console-host";
pub const CORE_EXE: &str = "ppm-console-host.exe";

/// Installing a staged core (`stage-core`): only when the launcher runs this core, which is the one
/// that can switch to it. The package goes to `<program folder>\core\<version>\` and becomes the
/// launcher's `pending`; this core then exits with `EXIT_UPDATE` and the launcher starts the new one
/// (going back by itself if it does not come up).
pub struct CoreStaging {
    pub program_dir: PathBuf,
    pub versions_file: PathBuf,
    pub launcher_file: PathBuf,
}

impl CoreStaging {
    /// The version a new core must beat: the running one or the highest ever recorded.
    pub fn installed_version(&self, running: &str) -> Option<String> {
        let recorded = Versions::load(&self.versions_file);
        highest(Some(running), recorded.core.as_deref()).map(str::to_string)
    }

    pub fn install(&self, v: Verified) -> Result<String, String> {
        if v.name != CORE_PACKAGE {
            return Err(format!("{} is not a core package", v.name));
        }
        if !v.files.contains_key(CORE_EXE) {
            return Err(format!("the package has no {CORE_EXE}"));
        }
        let mut launcher = crate::launcher_state::LauncherState::load(&self.launcher_file)?;
        if compare_versions(&v.version, &launcher.current) != Some(Ordering::Greater) {
            return Err(format!("version {} is not newer than the running core {}", v.version, launcher.current));
        }
        let dir = self.program_dir.join("core").join(&v.version);
        if dir.exists() {
            if launcher.current == v.version || launcher.previous.as_deref() == Some(v.version.as_str()) {
                return Err(format!("core {} is in use", v.version));
            }
            std::fs::remove_dir_all(&dir).map_err(|e| format!("remove {}: {e}", dir.display()))?;
        }
        v.write_to(&dir)?;
        launcher.pending = Some(v.version.clone());
        launcher.save(&self.launcher_file)?;
        let mut versions = Versions::load(&self.versions_file);
        versions.core = Some(v.version.clone());
        versions.save(&self.versions_file)?;
        Ok(v.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signed_package::tests::{package, TestKey};

    fn place() -> (UiStaging, PathBuf) {
        let mut n = [0u8; 6];
        getrandom::getrandom(&mut n).unwrap();
        let root = std::env::temp_dir().join(format!("ppm-staging-{}", n.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        let s = UiStaging { program_dir: root.join("program"), versions_file: root.join("data").join("state").join("versions.json") };
        std::fs::create_dir_all(&s.program_dir).unwrap();
        (s, root)
    }

    const FILES: &[(&str, &[u8])] = &[("index.html", b"<html>v"), ("viewer.js", b"js")];

    #[test]
    fn a_staged_package_is_served_recorded_and_found_again_at_start() {
        let (s, root) = place();
        let k = TestKey::new();
        let p = s.stage(&package(&k, PACKAGE_NAME, "1.0.0", FILES), &[k.verify_key()], Some("0.27.0-beta.1"), 1).unwrap();
        assert_eq!(p.version, "1.0.0");
        assert_eq!(p.file_for("/").unwrap().0, b"<html>v");
        assert_eq!(Versions::load(&s.versions_file).ui.as_deref(), Some("1.0.0"));
        let again = s.load_current(&[k.verify_key()], 1).unwrap().unwrap();
        assert_eq!(again.version, "1.0.0");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn nothing_older_than_what_is_served_or_was_ever_installed_is_accepted() {
        let (s, root) = place();
        let k = TestKey::new();
        let key = [k.verify_key()];
        assert!(s.stage(&package(&k, PACKAGE_NAME, "0.27.0", FILES), &key, Some("0.28.0"), 1).is_err(), "older than served");
        s.stage(&package(&k, PACKAGE_NAME, "2.0.0", FILES), &key, None, 1).unwrap();
        // Even with the service back on an older page (the staged folder gone), the record holds.
        std::fs::remove_dir_all(s.program_dir.join("ui-staged")).unwrap();
        std::fs::create_dir_all(s.program_dir.join("ui-staged")).unwrap();
        assert!(s.stage(&package(&k, PACKAGE_NAME, "1.5.0", FILES), &key, Some("0.27.0"), 1).unwrap_err().contains("not newer"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_staged_folder_changed_on_disk_is_not_served_at_start() {
        let (s, root) = place();
        let k = TestKey::new();
        s.stage(&package(&k, PACKAGE_NAME, "1.0.0", FILES), &[k.verify_key()], None, 1).unwrap();
        std::fs::write(s.program_dir.join("ui-staged").join("1.0.0").join("viewer.js"), b"JS").unwrap();
        assert!(s.load_current(&[k.verify_key()], 1).is_err());
        std::fs::write(s.program_dir.join("ui-staged").join("current"), b"..\\..\\x").unwrap();
        assert!(s.load_current(&[k.verify_key()], 1).is_err(), "the pointer must name a version");
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn core_place(current: &str) -> (CoreStaging, PathBuf) {
        let (s, root) = place();
        let c = CoreStaging { program_dir: s.program_dir.clone(), versions_file: s.versions_file.clone(), launcher_file: root.join("data").join("state").join("launcher.json") };
        std::fs::create_dir_all(c.launcher_file.parent().unwrap()).unwrap();
        crate::launcher_state::LauncherState { current: current.into(), previous: None, pending: None, failures: 0 }.save(&c.launcher_file).unwrap();
        (c, root)
    }

    #[test]
    fn a_staged_core_lands_in_its_version_folder_and_becomes_the_launchers_pending() {
        let (c, root) = core_place("1.0.0");
        let k = TestKey::new();
        let installed = c.installed_version("1.0.0");
        let v = verify(&package(&k, CORE_PACKAGE, "1.1.0", &[(CORE_EXE, b"MZ...")]), &[k.verify_key()], CORE_PACKAGE, installed.as_deref(), 1).unwrap();
        assert_eq!(c.install(v).unwrap(), "1.1.0");
        assert_eq!(std::fs::read(c.program_dir.join("core").join("1.1.0").join(CORE_EXE)).unwrap(), b"MZ...");
        let l = crate::launcher_state::LauncherState::load(&c.launcher_file).unwrap();
        assert_eq!((l.current.as_str(), l.pending.as_deref()), ("1.0.0", Some("1.1.0")));
        assert_eq!(Versions::load(&c.versions_file).core.as_deref(), Some("1.1.0"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_core_package_without_its_exe_or_not_newer_than_the_running_one_is_refused() {
        let (c, root) = core_place("1.2.0");
        let k = TestKey::new();
        let no_exe = verify(&package(&k, CORE_PACKAGE, "1.3.0", &[("readme.txt", b"x")]), &[k.verify_key()], CORE_PACKAGE, None, 1).unwrap();
        assert!(c.install(no_exe).unwrap_err().contains(CORE_EXE));
        let older = verify(&package(&k, CORE_PACKAGE, "1.1.0", &[(CORE_EXE, b"MZ")]), &[k.verify_key()], CORE_PACKAGE, None, 1).unwrap();
        assert!(c.install(older).unwrap_err().contains("not newer"));
        let ui = verify(&package(&k, PACKAGE_NAME, "9.0.0", &[("index.html", b"x")]), &[k.verify_key()], PACKAGE_NAME, None, 1).unwrap();
        assert!(c.install(ui).unwrap_err().contains("not a core package"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn no_pointer_means_no_staged_package() {
        let (s, root) = place();
        assert!(s.load_current(&[TestKey::new().verify_key()], 1).unwrap().is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
