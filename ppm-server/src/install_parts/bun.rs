//! The Bun every script PPM runs (the SDK host, the extension host, the converters, script schedules) runs on.
//!
//! `bun` on `PATH` when it is new enough ([`ppm_sdk_host::host::BUN_FLOOR`]: 1.4.4 on Windows, whose older releases
//! leak a handle and 32 MB for every idle helper thread; 1.3.11 elsewhere). Otherwise the Bun PPM downloaded itself:
//! one pinned release, checked against its SHA-256 (card af0f8ded), kept in the data folder as
//! `runtime/bun-<version>/bun[.exe]` and never put on anyone's `PATH`. A machine that ran PPM 0.27 from its compiled
//! binary (`install.sh`, `install.ps1`) has no Bun at all, and one that ran it from npm on Windows usually has an
//! older one.
use std::{
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

/// The Bun PPM downloads when the machine has none it can use.
pub(crate) const PINNED_VERSION: &str = "1.4.4";

/// One release asset of [`PINNED_VERSION`], from the release's `SHASUMS256.txt`. The x64 builds are the `baseline`
/// ones, which run on CPUs without AVX2, as the TS release did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Asset {
    pub file: &'static str,
    pub sha256: &'static str,
}

impl Asset {
    pub(crate) fn url(&self) -> String {
        format!("https://github.com/oven-sh/bun/releases/download/bun-v{PINNED_VERSION}/{}", self.file)
    }
}

/// The asset for npm's name of a platform (`npm_platform`), `None` for one PPM has no build for.
pub(crate) fn asset_for(platform: &str) -> Option<Asset> {
    let (file, sha256) = match platform {
        "win32-x64" => ("bun-windows-x64-baseline.zip", "0f20ce6674d4f2dbcc8c5d59fdf99f7ba45f8c3b367e0f5781cbfa30a1c78d99"),
        "darwin-arm64" => ("bun-darwin-aarch64.zip", "c240d7f0ccb90c263a849fcdb09b7ee62630d921348ed6aafda86b9d577bc510"),
        "darwin-x64" => ("bun-darwin-x64-baseline.zip", "d4a155adfbfd09155eb3ba05c9e3a544f39297d7a68616d3c7759f67ab5c47dc"),
        "linux-x64" => ("bun-linux-x64-baseline.zip", "e0446eb55995772eb9894bebae9a6be368d985a8b9271ee124486f9946eedd76"),
        "linux-arm64" => ("bun-linux-aarch64.zip", "baa6bb36f51d6e58561e02bbea825038a9df454f673d6d776e8bbf86f8c7850e"),
        _ => return None,
    };
    Some(Asset { file, sha256 })
}

fn exe_name() -> &'static str {
    if cfg!(windows) { "bun.exe" } else { "bun" }
}

/// Where the downloaded Bun lives in a data folder.
pub(crate) fn managed_path(home: &Path) -> PathBuf {
    home.join("runtime").join(format!("bun-{PINNED_VERSION}")).join(exe_name())
}

/// True when `version` (what `bun --version` prints) is at least `floor`; the same order as the SDK host's check.
pub(crate) fn meets_floor(version: &str, floor: (u64, u64, u64)) -> bool {
    ppm_sdk_host::host::bun_too_old(version.trim(), floor).is_none()
}

fn version_of(program: &Path) -> Option<String> {
    let out = crate::hidden_spawn::command(program).arg("--version").output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Whether the `bun` on `PATH` is one the SDK host accepts. Asked once per process: a Bun installed or upgraded on
/// `PATH` while PPM runs is seen at its next start.
pub(crate) fn path_bun_ok() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| version_of(Path::new("bun")).is_some_and(|v| meets_floor(&v, ppm_sdk_host::host::BUN_FLOOR)))
}

/// The program to spawn as `bun`: `bun` on `PATH` when it is new enough, else the downloaded one when it is there,
/// else `bun` (whose error then says what is missing, while the download runs).
/// A debug build (`cargo run`, the test suites with their fake `bun` on `PATH`) always takes `bun` from `PATH`.
pub(crate) fn bun_program() -> OsString {
    if cfg!(debug_assertions) || path_bun_ok() {
        return "bun".into();
    }
    let managed = crate::storage::data_home_path().ok().map(|home| managed_path(&home)).filter(|p| p.is_file());
    managed.map_or_else(|| "bun".into(), PathBuf::into_os_string)
}

/// Downloads the pinned Bun for `platform` into `home`, unless it is already there: through `stage` (a folder of the
/// caller's on the same volume), checked against its SHA-256, then started once with `--version`, which must answer
/// the pinned version before it is moved into place.
pub(crate) async fn install(home: &Path, platform: &str, stage: &Path, on_progress: impl FnMut(u64, u64)) -> Result<PathBuf, String> {
    let target = managed_path(home);
    if target.is_file() {
        return Ok(target);
    }
    let asset = asset_for(platform).ok_or_else(|| format!("there is no Bun build for {platform}"))?;
    let archive = stage.join(asset.file);
    crate::speech::install::download_verified(&asset.url(), &archive, asset.sha256, on_progress).await?;
    let staged = stage.join(exe_name());
    let (from, to) = (archive.clone(), staged.clone());
    tokio::task::spawn_blocking(move || unzip_exe(&from, &to))
        .await
        .map_err(|e| e.to_string())??;
    let _ = std::fs::remove_file(&archive);
    // Starting it and moving it into place block (a rename retries while an antivirus scans the new file).
    tokio::task::spawn_blocking(move || {
        match version_of(&staged) {
            Some(v) if v == PINNED_VERSION => {}
            Some(v) => return Err(format!("the downloaded Bun reports {v}, not {PINNED_VERSION}")),
            None => return Err("the downloaded Bun does not start".into()),
        }
        let dir = target.parent().ok_or("no folder for Bun")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        super::rename_with_retry(&staged, &target)?;
        Ok(target)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Writes the one `bun[.exe]` entry of a Bun release zip (`bun-<os>-<arch>/bun`) to `dest`: no other entry, no path
/// from inside the archive, and executable on Unix.
fn unzip_exe(archive: &Path, dest: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("the Bun archive is not a zip: {e}"))?;
    let want = exe_name();
    let index = (0..zip.len())
        .find(|&i| {
            zip.by_index_raw(i).ok().is_some_and(|e| {
                !e.is_dir() && !e.is_symlink() && e.name().is_ok_and(|n| n.rsplit('/').next() == Some(want))
            })
        })
        .ok_or_else(|| format!("the Bun archive has no {want}"))?;
    let mut entry = zip.by_index(index).map_err(|e| e.to_string())?;
    let mut out = std::fs::File::create(dest).map_err(|e| e.to_string())?;
    // A Bun binary is under 200 MB; a larger entry is not one.
    let copied = std::io::copy(&mut (&mut entry).take(400 * 1024 * 1024), &mut out).map_err(|e| e.to_string())?;
    if copied == 0 {
        return Err("the Bun archive's binary is empty".into());
    }
    drop(out);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// How long a freshly written executable may stay locked by an antivirus scan before a rename gives up.
pub(super) const RENAME_RETRY: Duration = Duration::from_secs(10);

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn every_platform_ppm_ships_for_has_a_pinned_bun() {
        for p in ["win32-x64", "darwin-arm64", "darwin-x64", "linux-x64", "linux-arm64"] {
            let a = asset_for(p).unwrap_or_else(|| panic!("{p}"));
            assert_eq!(a.sha256.len(), 64, "{p}");
            assert!(a.url().starts_with("https://github.com/oven-sh/bun/releases/download/bun-v1.4.4/"), "{p}");
        }
        assert_eq!(asset_for("win32-arm64"), None);
    }

    #[test]
    fn the_floor_is_the_sdk_host_s() {
        assert!(meets_floor("1.4.4\n", (1, 4, 4)));
        assert!(!meets_floor("1.3.12", (1, 4, 4)));
        assert!(!meets_floor("1.4.4-canary.2", (1, 4, 4)));
        assert!(meets_floor("1.3.11", (1, 3, 11)));
        assert!(!meets_floor("", (1, 3, 11)));
    }

    #[test]
    fn only_the_bun_entry_is_taken_from_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("bun.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            w.add_directory("bun-x/", opts).unwrap();
            w.start_file("bun-x/README", opts).unwrap();
            w.write_all(b"not me").unwrap();
            w.start_file(format!("bun-x/{}", exe_name()), opts).unwrap();
            w.write_all(b"the binary").unwrap();
            w.finish().unwrap();
        }
        let out = dir.path().join("out");
        unzip_exe(&zip_path, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"the binary");

        let empty = dir.path().join("empty.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&empty).unwrap());
            w.start_file("bun-x/README", zip::write::SimpleFileOptions::default()).unwrap();
            w.finish().unwrap();
        }
        assert!(unzip_exe(&empty, &dir.path().join("o2")).unwrap_err().contains("has no"));
    }

    #[test]
    fn the_downloaded_bun_lives_under_the_data_folder_by_version() {
        let p = managed_path(Path::new("/h"));
        assert!(p.starts_with("/h/runtime/bun-1.4.4"));
    }
}
