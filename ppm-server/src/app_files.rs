//! Where the files PPM runs besides its own binary are: the web UI, the extension host with the extensions it
//! ships, and the converters.
//!
//! A checkout, and the cutover's release folder, keep them under the working directory, as `dist/web`,
//! `scripts/…` and `packages/…`: that is how every one of these paths was read before, and it is still the
//! fallback, unchanged. An npm install (`scripts/npm-packages.ts`) keeps them next to the binary, whatever the
//! working directory is: `web/` (the folder the updater swaps) and `app/`, which holds the same
//! `scripts/…`, `src/…` and `packages/…` names with the TypeScript scripts bundled to `.js`. What is next to the
//! binary wins when it is there. The SDK host is the exception: it is only ever found from the binary's location
//! ([`sdk_host_script`]).

use std::{
    io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

const DEV_WEB: &str = "dist/web";

fn exe_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| std::env::current_exe().ok()?.parent().map(Path::to_path_buf))
        .as_deref()
}

/// The web UI's folder: `<exe dir>/web` when it holds `index.html`, else `dist/web` under the working directory.
pub(crate) fn web_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| web_dir_for(exe_dir())).clone()
}

fn web_dir_for(exe_dir: Option<&Path>) -> PathBuf {
    exe_dir
        .map(|d| d.join("web"))
        .filter(|w| w.join("index.html").is_file())
        .unwrap_or_else(|| PathBuf::from(DEV_WEB))
}

/// The installed `app/` folder, when the binary has one beside it.
fn installed_app(exe_dir: Option<&Path>) -> Option<PathBuf> {
    exe_dir
        .map(|d| d.join("app"))
        .filter(|a| a.join("scripts/extension-host/main.js").is_file())
}

/// The installed `app/` beside the binary: set only for an npm install, which npm updates as a whole.
pub(crate) fn installed_app_dir() -> Option<PathBuf> {
    installed_app(exe_dir())
}

/// The folder the extension host runs in and the shipped extensions' relative folders
/// (`packages/ext-git-graph`) are read from: the installed `app/`, else the working directory.
pub(crate) fn root() -> io::Result<PathBuf> {
    match installed_app(exe_dir()) {
        Some(app) => Ok(app),
        None => std::env::current_dir(),
    }
}

/// A script PPM runs with bun, named as it is in a checkout (`scripts/converters/draft.ts`): its bundled
/// `app/<name>.js` beside the binary when there is one, else the name itself, read from the working directory.
pub(crate) fn script(name: &str) -> PathBuf {
    let found = script_for(exe_dir(), name);
    // `cargo test` runs in the crate folder; the converters are in the checkout root above it.
    // Tests only, and only the converters (the spec judge's `spec-view.ts`), so nothing else changes.
    #[cfg(test)]
    if name.starts_with("scripts/converters/") && found.is_relative() && !found.is_file() {
        return Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(name);
    }
    found
}

fn script_for(exe_dir: Option<&Path>, name: &str) -> PathBuf {
    installed_app(exe_dir)
        .map(|app| app.join(Path::new(name).with_extension("js")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

/// The SDK host's script (docs/design/sdk-host.md §6, step 8), found from the binary's own location and never from
/// the working directory: Bun would run whatever `scripts/sdk-host/main.ts` the folder a command was started in holds,
/// a foreign repository's included. In order:
/// - `<exe dir>/app/scripts/sdk-host/main.js`: an npm install or a release folder (`scripts/npm-packages.ts`);
/// - `<exe dir>/scripts/sdk-host/main.ts`: a binary placed in a checkout-shaped folder (the paired suites bind the
///   host there);
/// - a debug build only: the checkout it was built from (`cargo run`), a path fixed at compile time.
///
/// `Err` names what is missing, as the refusal every Claude chat then shows.
pub(crate) fn sdk_host_script() -> Result<PathBuf, String> {
    let dev = cfg!(debug_assertions).then(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/sdk-host/main.ts"));
    sdk_host_script_for(exe_dir(), dev.as_deref())
}

fn sdk_host_script_for(exe_dir: Option<&Path>, dev: Option<&Path>) -> Result<PathBuf, String> {
    let beside = exe_dir
        .into_iter()
        .flat_map(|d| [d.join("app/scripts/sdk-host/main.js"), d.join("scripts/sdk-host/main.ts")]);
    if let Some(found) = beside.chain(dev.map(Path::to_path_buf)).find(|p| p.is_file()) {
        return Ok(found);
    }
    Err(match exe_dir {
        Some(d) => format!(
            "Claude is unavailable: the SDK host is not installed beside this ppm (no {} next to {}); reinstall ppm",
            Path::new("app/scripts/sdk-host/main.js").display(),
            d.display()
        ),
        None => "Claude is unavailable: the SDK host cannot be found (the ppm binary's location is unknown)".to_owned(),
    })
}

/// A shipped extension's folder as the catalog stores it (`packages/ext-git-graph`), made absolute against
/// [`root`]; a folder stored absolute (an installed extension) is left as it is.
pub(crate) fn extension_folder(folder: &Path) -> io::Result<PathBuf> {
    if folder.is_absolute() {
        return Ok(folder.to_path_buf());
    }
    std::path::absolute(root()?.join(folder))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_checkout_reads_everything_from_the_working_directory_as_before() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(web_dir_for(Some(dir.path())), PathBuf::from("dist/web"));
        assert_eq!(web_dir_for(None), PathBuf::from("dist/web"));
        assert_eq!(installed_app(Some(dir.path())), None);
        assert_eq!(
            script_for(Some(dir.path()), "scripts/converters/draft.ts"),
            PathBuf::from("scripts/converters/draft.ts")
        );
        // An empty `web/` (an interrupted install) is not taken for the UI.
        fs::create_dir_all(dir.path().join("web")).unwrap();
        assert_eq!(web_dir_for(Some(dir.path())), PathBuf::from("dist/web"));
    }

    #[test]
    fn an_install_reads_everything_from_beside_the_binary() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path();
        fs::create_dir_all(exe.join("web")).unwrap();
        fs::write(exe.join("web/index.html"), "<html>").unwrap();
        fs::create_dir_all(exe.join("app/scripts/extension-host")).unwrap();
        fs::write(exe.join("app/scripts/extension-host/main.js"), "").unwrap();
        fs::create_dir_all(exe.join("app/scripts/converters")).unwrap();
        fs::write(exe.join("app/scripts/converters/docx.js"), "").unwrap();
        assert_eq!(web_dir_for(Some(exe)), exe.join("web"));
        assert_eq!(installed_app(Some(exe)), Some(exe.join("app")));
        assert_eq!(
            script_for(Some(exe), "scripts/extension-host/main.ts"),
            exe.join("app/scripts/extension-host/main.js")
        );
        assert_eq!(
            script_for(Some(exe), "scripts/converters/docx.mjs"),
            exe.join("app/scripts/converters/docx.js")
        );
        // A script the install does not have falls back to the working directory's.
        assert_eq!(
            script_for(Some(exe), "scripts/converters/spec-view.ts"),
            PathBuf::from("scripts/converters/spec-view.ts")
        );
    }

    #[test]
    fn the_sdk_host_is_found_beside_the_binary_never_in_the_working_directory() {
        let exe = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        // A foreign checkout in the working directory is never taken (the lookup has no cwd input at all).
        fs::create_dir_all(cwd.path().join("scripts/sdk-host")).unwrap();
        fs::write(cwd.path().join("scripts/sdk-host/main.ts"), "").unwrap();
        let refused = sdk_host_script_for(Some(exe.path()), None).unwrap_err();
        assert!(refused.starts_with("Claude is unavailable: the SDK host is not installed beside this ppm"), "{refused}");
        assert!(refused.contains(&exe.path().display().to_string()), "{refused}");
        assert!(sdk_host_script_for(None, None).unwrap_err().starts_with("Claude is unavailable"));

        // A debug build's own checkout, when nothing is beside the binary.
        let dev = cwd.path().join("scripts/sdk-host/main.ts");
        assert_eq!(sdk_host_script_for(Some(exe.path()), Some(&dev)).unwrap(), dev);
        // A checkout-shaped folder holding the binary wins over the dev checkout.
        fs::create_dir_all(exe.path().join("scripts/sdk-host")).unwrap();
        fs::write(exe.path().join("scripts/sdk-host/main.ts"), "").unwrap();
        assert_eq!(sdk_host_script_for(Some(exe.path()), Some(&dev)).unwrap(), exe.path().join("scripts/sdk-host/main.ts"));
        // The install's bundled app/ wins over both.
        fs::create_dir_all(exe.path().join("app/scripts/sdk-host")).unwrap();
        fs::write(exe.path().join("app/scripts/sdk-host/main.js"), "").unwrap();
        assert_eq!(sdk_host_script_for(Some(exe.path()), Some(&dev)).unwrap(), exe.path().join("app/scripts/sdk-host/main.js"));
        // A folder in place of the file is not a script.
        let odd = tempfile::tempdir().unwrap();
        fs::create_dir_all(odd.path().join("app/scripts/sdk-host/main.js")).unwrap();
        assert!(sdk_host_script_for(Some(odd.path()), None).is_err());
    }

    #[test]
    fn an_installed_extension_folder_is_kept_absolute() {
        let abs = std::env::temp_dir().join("ext");
        assert_eq!(extension_folder(&abs).unwrap(), abs);
    }
}
