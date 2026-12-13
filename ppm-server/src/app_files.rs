//! Where the files PPM runs besides its own binary are: the web UI, the extension host with the extensions it
//! ships, and the converters.
//!
//! An npm install or staged release (`scripts/npm-packages.ts`) puts them beside the binary (`web/` and `app/`,
//! with the TypeScript scripts bundled to `.js`); an unbundled release folder puts `dist/web/`, `scripts/…` and
//! `packages/…` beside the binary. Both are found from `current_exe()` (following symlinks such as `current` and
//! `ppm-server -> ppm`) rather than the working directory, so the server can run with an empty working folder
//! (`docs/gaps.md` G19). A dev-checkout run (`cargo run`, `scripts/try-ppm-rs.sh`, paired contract sandboxes)
//! still finds its files from its compile-time checkout (debug builds) or a checkout working directory.
//! The SDK host is stricter still: it is only ever found from the binary's location or a debug checkout
//! ([`sdk_host_script`]).

use std::{
    io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

const DEV_WEB: &str = "dist/web";
const EXT_HOST_TS: &str = "scripts/extension-host/main.ts";
const EXT_HOST_JS: &str = "scripts/extension-host/main.js";

/// The folder holding the binary itself, after following symlinks (`current`, `ppm-server -> ppm`).
fn resolve_exe_dir(exe: &Path) -> Option<PathBuf> {
    let resolved = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    #[cfg(windows)]
    let resolved = PathBuf::from(crate::platform::strip_windows_verbatim(
        &resolved.to_string_lossy(),
    ));
    resolved.parent().map(Path::to_path_buf)
}

fn exe_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| resolve_exe_dir(&std::env::current_exe().ok()?))
        .as_deref()
}

/// Compile-time checkout root for `cargo run` (debug builds outside `cargo test`, so unit tests running
/// in `ppm-server/` do not accidentally spawn the checkout's extension host).
fn dev_checkout() -> Option<PathBuf> {
    (cfg!(debug_assertions) && !cfg!(test)).then(|| Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))
}

/// The web UI's folder: `<exe dir>/web` or `<exe dir>/dist/web` when it holds `index.html`, else a dev
/// checkout's `dist/web` (compile-time checkout in debug builds, or `dist/web` under the working directory).
pub(crate) fn web_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dev = dev_checkout();
        let cwd = std::env::current_dir().ok();
        web_dir_for(exe_dir(), dev.as_deref(), cwd.as_deref())
    })
    .clone()
}

fn web_dir_for(exe_dir: Option<&Path>, dev_checkout: Option<&Path>, cwd: Option<&Path>) -> PathBuf {
    let has_index = |w: &PathBuf| w.join("index.html").is_file();
    if let Some(w) = exe_dir.map(|d| d.join("web")).filter(has_index) {
        return w;
    }
    if let Some(w) = exe_dir.map(|d| d.join(DEV_WEB)).filter(has_index) {
        return w;
    }
    if let Some(w) = dev_checkout.map(|d| d.join(DEV_WEB)).filter(has_index) {
        return w;
    }
    if let Some(w) = cwd.map(|d| d.join(DEV_WEB)).filter(has_index) {
        return w;
    }
    PathBuf::from(DEV_WEB)
}

/// The installed `app/` folder, when the binary has one beside it.
fn installed_app(exe_dir: Option<&Path>) -> Option<PathBuf> {
    exe_dir
        .map(|d| d.join("app"))
        .filter(|a| a.join(EXT_HOST_JS).is_file())
}

/// An unbundled checkout-shaped release folder beside the binary (no `app/`, `scripts/extension-host/main.ts`
/// directly next to the executable).
fn exe_checkout_root(exe_dir: Option<&Path>) -> Option<PathBuf> {
    exe_dir
        .filter(|d| d.join(EXT_HOST_TS).is_file())
        .map(Path::to_path_buf)
}

/// The installed `app/` beside the binary: set only for an npm install, which npm updates as a whole.
pub(crate) fn installed_app_dir() -> Option<PathBuf> {
    installed_app(exe_dir())
}

/// True when `current_exe()` (or a debug compile-time checkout) holds the web UI or extension-host
/// files beside itself, so the server does not rely on the caller's working directory to find them.
pub(crate) fn has_self_contained_files() -> bool {
    has_self_contained_files_for(exe_dir(), dev_checkout().as_deref())
}

fn has_self_contained_files_for(exe_dir: Option<&Path>, dev_checkout: Option<&Path>) -> bool {
    let has_files = |d: &Path| {
        d.join("web/index.html").is_file()
            || d.join(DEV_WEB).join("index.html").is_file()
            || d.join("app").join(EXT_HOST_JS).is_file()
            || d.join(EXT_HOST_TS).is_file()
    };
    exe_dir.is_some_and(has_files) || dev_checkout.is_some_and(has_files)
}

/// True when `cwd` itself looks like a checkout holding `dist/web/index.html` or the extension host.
pub(crate) fn cwd_provides_app_files(cwd: &Path) -> bool {
    cwd.join(DEV_WEB).join("index.html").is_file() || cwd.join(EXT_HOST_TS).is_file()
}

/// The folder the extension host runs in and the shipped extensions' relative folders
/// (`packages/ext-git-graph`) are read from:
/// - `<exe dir>/app`: an npm install or staged release folder;
/// - `<exe dir>`: an unbundled release folder beside the binary;
/// - compile-time checkout (debug builds) or working directory when it holds a dev checkout.
///
/// Never falls back to an unrelated empty working directory.
pub(crate) fn root() -> io::Result<PathBuf> {
    let dev = dev_checkout();
    let cwd = std::env::current_dir().ok();
    root_for(exe_dir(), dev.as_deref(), cwd.as_deref())
}

fn root_for(exe_dir: Option<&Path>, dev_checkout: Option<&Path>, cwd: Option<&Path>) -> io::Result<PathBuf> {
    if let Some(app) = installed_app(exe_dir) {
        return Ok(app);
    }
    if let Some(dir) = exe_checkout_root(exe_dir) {
        return Ok(dir);
    }
    if let Some(dev) = dev_checkout.filter(|d| d.join(EXT_HOST_TS).is_file()) {
        return Ok(dev.to_path_buf());
    }
    if let Some(dir) = cwd.filter(|d| d.join(EXT_HOST_TS).is_file()) {
        return Ok(dir.to_path_buf());
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        match exe_dir {
            Some(d) => format!("PPM app files not found beside {} (expected app/{EXT_HOST_JS} or {EXT_HOST_TS})", d.display()),
            None => "PPM app files not found (the ppm binary's location is unknown)".to_owned(),
        },
    ))
}

/// A script PPM runs with bun, named as it is in a checkout (`scripts/converters/draft.ts`): its bundled
/// `app/<name>.js` beside the binary when there is one, else `<exe dir>/<name>`, else a dev checkout's
/// `<name>`, else the relative name itself.
pub(crate) fn script(name: &str) -> PathBuf {
    let dev = dev_checkout();
    let cwd = std::env::current_dir().ok();
    let found = script_for(exe_dir(), dev.as_deref(), cwd.as_deref(), name);
    // `cargo test` runs in the crate folder; the converters are in the checkout root above it.
    // Tests only, and only the converters (the spec judge's `spec-view.ts`), so nothing else changes.
    #[cfg(test)]
    if name.starts_with("scripts/converters/") && found.is_relative() && !found.is_file() {
        return Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(name);
    }
    found
}

fn script_for(exe_dir: Option<&Path>, dev_checkout: Option<&Path>, cwd: Option<&Path>, name: &str) -> PathBuf {
    if let Some(p) = installed_app(exe_dir)
        .map(|app| app.join(Path::new(name).with_extension("js")))
        .filter(|p| p.is_file())
    {
        return p;
    }
    if let Some(p) = exe_dir.map(|d| d.join(name)).filter(|p| p.is_file()) {
        return p;
    }
    if let Some(p) = dev_checkout.map(|d| d.join(name)).filter(|p| p.is_file()) {
        return p;
    }
    if let Some(p) = cwd.map(|d| d.join(name)).filter(|p| p.is_file()) {
        return p;
    }
    PathBuf::from(name)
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
    let dev = dev_checkout();
    let cwd = std::env::current_dir().ok();
    extension_folder_for(exe_dir(), dev.as_deref(), cwd.as_deref(), folder)
}

fn extension_folder_for(
    exe_dir: Option<&Path>,
    dev_checkout: Option<&Path>,
    cwd: Option<&Path>,
    folder: &Path,
) -> io::Result<PathBuf> {
    if folder.is_absolute() {
        return Ok(folder.to_path_buf());
    }
    std::path::absolute(root_for(exe_dir, dev_checkout, cwd)?.join(folder))
}

/// The Claude Code CLI every Claude process PPM starts runs: `PPM_RS_CLAUDE_CLI` when set; else, in an install (an
/// `app/` beside the binary), the CLI the pinned SDK ships, as TS gets it (the SDK picks its own CLI when PPM names
/// none); else `claude` on `PATH`.
///
/// The `PATH` CLI used to be the default, and nothing ties its version to the SDK's: on a Windows machine whose
/// `claude` was a WinGet 2.1.177, every chat ended at once with "version 2.1.280 or newer is required" for the default
/// model. A checkout (no `app/` beside the binary: `cargo run`, the suites) keeps `PATH`, where the suites put their
/// fake CLIs.
pub(crate) fn claude_cli() -> std::ffi::OsString {
    if let Some(cli) = std::env::var_os("PPM_RS_CLAUDE_CLI").filter(|v| !v.is_empty()) {
        return cli;
    }
    // Only a found CLI is kept: an install that is still fetching its parts (`install_parts`) finds it a minute later.
    static BUNDLED: OnceLock<PathBuf> = OnceLock::new();
    if let Some(found) = BUNDLED.get() {
        return found.clone().into_os_string();
    }
    let found = exe_dir().filter(|dir| installed_app(Some(*dir)).is_some()).and_then(|dir| {
        bundled_claude_cli(dir, std::env::consts::OS, std::env::consts::ARCH, cfg!(target_env = "musl"), &|p| p.is_file())
    });
    match found {
        Some(cli) => BUNDLED.get_or_init(|| cli).clone().into_os_string(),
        None => "claude".into(),
    }
}

/// The Claude CLI the SDK ships for this machine, as an install whose binary is in `exe_dir` finds it.
pub(crate) fn bundled_claude_cli_from(exe_dir: &Path) -> Option<PathBuf> {
    bundled_claude_cli(exe_dir, std::env::consts::OS, std::env::consts::ARCH, cfg!(target_env = "musl"), &|p| p.is_file())
}

/// The SDK's own lookup (`@anthropic-ai/claude-agent-sdk-<os>-<arch>[-musl]/claude[.exe]`, glibc before musl unless
/// this build is musl), done the way Node resolves a package from `exe_dir`: in `node_modules` of each folder up from
/// it, and under the main package's own `node_modules` when npm nested the SDK there.
fn bundled_claude_cli(exe_dir: &Path, os: &str, arch: &str, musl: bool, exists: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let os = match os {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    };
    let arch = match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let base = format!("claude-agent-sdk-{os}-{arch}");
    let packages = if os == "linux" {
        let (first, second) = (base.clone(), format!("{base}-musl"));
        if musl { vec![second, first] } else { vec![first, second] }
    } else {
        vec![base]
    };
    let file = if os == "win32" { "claude.exe" } else { "claude" };
    let main = crate::ops::upgrade::NPM_PACKAGE;
    exe_dir.ancestors().find_map(|dir| {
        [dir.join("node_modules"), dir.join("node_modules").join(main).join("node_modules")]
            .into_iter()
            .flat_map(|nm| packages.iter().map(move |p| nm.join("@anthropic-ai").join(p).join(file)))
            .find(|candidate| exists(candidate))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn the_sdk_s_own_cli_is_found_as_node_would_find_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let put = |rel: &str| {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"x").unwrap();
            p
        };
        let exists = |p: &Path| p.is_file();
        // A Windows install folder: the SDK beside the binary.
        let win = put("win/node_modules/@anthropic-ai/claude-agent-sdk-win32-x64/claude.exe");
        assert_eq!(bundled_claude_cli(&root.join("win"), "windows", "x86_64", false, &exists), Some(win));
        // npm, hoisted: the binary in its platform package, the SDK two folders up.
        let hoisted = put("g/node_modules/@anthropic-ai/claude-agent-sdk-darwin-arm64/claude");
        let bin = root.join("g/node_modules/@hienlh/ppm-darwin-arm64");
        assert_eq!(bundled_claude_cli(&bin, "macos", "aarch64", false, &exists), Some(hoisted));
        // npm, nested under the main package.
        let nested = put("n/node_modules/@hienlh/ppm/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude");
        let bin = root.join("n/node_modules/@hienlh/ppm-linux-x64");
        assert_eq!(bundled_claude_cli(&bin, "linux", "x86_64", false, &exists), Some(nested));
        // glibc before musl, unless the build is musl.
        let glibc = put("m/node_modules/@anthropic-ai/claude-agent-sdk-linux-arm64/claude");
        let musl = put("m/node_modules/@anthropic-ai/claude-agent-sdk-linux-arm64-musl/claude");
        assert_eq!(bundled_claude_cli(&root.join("m"), "linux", "aarch64", false, &exists), Some(glibc));
        assert_eq!(bundled_claude_cli(&root.join("m"), "linux", "aarch64", true, &exists), Some(musl));
        // Another platform's CLI is never taken, and nothing found means `PATH`.
        assert_eq!(bundled_claude_cli(&root.join("win"), "linux", "x86_64", false, &exists), None);
        assert_eq!(bundled_claude_cli(&root.join("none"), "windows", "x86_64", false, &|_| false), None);
    }

    #[test]
    fn a_checkout_reads_everything_from_the_working_directory_as_before() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(web_dir_for(Some(dir.path()), None, None), PathBuf::from("dist/web"));
        assert_eq!(web_dir_for(None, None, None), PathBuf::from("dist/web"));
        assert_eq!(installed_app(Some(dir.path())), None);
        assert_eq!(
            script_for(Some(dir.path()), None, None, "scripts/converters/draft.ts"),
            PathBuf::from("scripts/converters/draft.ts")
        );
        // An empty `web/` (an interrupted install) is not taken for the UI.
        fs::create_dir_all(dir.path().join("web")).unwrap();
        assert_eq!(web_dir_for(Some(dir.path()), None, None), PathBuf::from("dist/web"));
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
        assert_eq!(web_dir_for(Some(exe), None, None), exe.join("web"));
        assert_eq!(installed_app(Some(exe)), Some(exe.join("app")));
        assert_eq!(root_for(Some(exe), None, None).unwrap(), exe.join("app"));
        assert_eq!(
            script_for(Some(exe), None, None, "scripts/extension-host/main.ts"),
            exe.join("app/scripts/extension-host/main.js")
        );
        assert_eq!(
            script_for(Some(exe), None, None, "scripts/converters/docx.mjs"),
            exe.join("app/scripts/converters/docx.js")
        );
        // A script the install does not have falls back to the working directory's.
        assert_eq!(
            script_for(Some(exe), None, None, "scripts/converters/spec-view.ts"),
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

    #[test]
    fn an_unbundled_release_folder_is_found_beside_the_binary_regardless_of_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let release = dir.path().join("releases/abc123");
        let work_dir = dir.path().join("work");
        fs::create_dir_all(&work_dir).unwrap();
        fs::create_dir_all(release.join("dist/web")).unwrap();
        fs::write(release.join("dist/web/index.html"), "<html>").unwrap();
        fs::create_dir_all(release.join("scripts/extension-host")).unwrap();
        fs::write(release.join("scripts/extension-host/main.ts"), "").unwrap();
        fs::create_dir_all(release.join("scripts/converters")).unwrap();
        fs::write(release.join("scripts/converters/docx.mjs"), "").unwrap();
        fs::create_dir_all(release.join("packages/ext-git-graph")).unwrap();
        fs::write(release.join("ppm"), "").unwrap();

        #[cfg(unix)]
        let resolved_exe_dir = {
            std::os::unix::fs::symlink("ppm", release.join("ppm-server")).unwrap();
            let current = dir.path().join("releases/current");
            std::os::unix::fs::symlink(&release, &current).unwrap();
            resolve_exe_dir(&current.join("ppm-server")).unwrap()
        };
        #[cfg(not(unix))]
        let resolved_exe_dir = resolve_exe_dir(&release.join("ppm")).unwrap();

        let canonical_release = fs::canonicalize(&release).unwrap();
        assert_eq!(resolved_exe_dir, canonical_release);

        // Even with an empty work_dir (or a decoy checkout in cwd), the release beside the binary wins.
        assert_eq!(root_for(Some(&resolved_exe_dir), None, Some(&work_dir)).unwrap(), canonical_release);
        assert_eq!(web_dir_for(Some(&resolved_exe_dir), None, Some(&work_dir)), canonical_release.join("dist/web"));
        assert_eq!(
            script_for(Some(&resolved_exe_dir), None, Some(&work_dir), "scripts/extension-host/main.ts"),
            canonical_release.join("scripts/extension-host/main.ts")
        );
        assert_eq!(
            script_for(Some(&resolved_exe_dir), None, Some(&work_dir), "scripts/converters/docx.mjs"),
            canonical_release.join("scripts/converters/docx.mjs")
        );
        assert_eq!(
            extension_folder_for(Some(&resolved_exe_dir), None, Some(&work_dir), Path::new("packages/ext-git-graph")).unwrap(),
            canonical_release.join("packages/ext-git-graph")
        );

        // A decoy checkout planted inside cwd must not override the binary's release folder.
        fs::create_dir_all(work_dir.join("scripts/extension-host")).unwrap();
        fs::write(work_dir.join("scripts/extension-host/main.ts"), "// decoy").unwrap();
        fs::create_dir_all(work_dir.join("dist/web")).unwrap();
        fs::write(work_dir.join("dist/web/index.html"), "decoy").unwrap();
        assert_eq!(root_for(Some(&resolved_exe_dir), None, Some(&work_dir)).unwrap(), canonical_release);
        assert_eq!(web_dir_for(Some(&resolved_exe_dir), None, Some(&work_dir)), canonical_release.join("dist/web"));
    }

    #[test]
    fn a_bundled_release_behind_current_symlink_is_found_with_an_empty_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let release = dir.path().join("releases/30c20b9b");
        let work_dir = dir.path().join("state-work");
        fs::create_dir_all(&work_dir).unwrap();
        fs::create_dir_all(release.join("web")).unwrap();
        fs::write(release.join("web/index.html"), "<html>").unwrap();
        fs::create_dir_all(release.join("app/scripts/extension-host")).unwrap();
        fs::write(release.join("app/scripts/extension-host/main.js"), "").unwrap();
        fs::create_dir_all(release.join("app/scripts/converters")).unwrap();
        fs::write(release.join("app/scripts/converters/draft.js"), "").unwrap();
        fs::create_dir_all(release.join("app/packages/ext-git-graph")).unwrap();
        fs::write(release.join("ppm"), "").unwrap();

        #[cfg(unix)]
        let resolved_exe_dir = {
            std::os::unix::fs::symlink("ppm", release.join("ppm-server")).unwrap();
            let current = dir.path().join("releases/current");
            std::os::unix::fs::symlink(&release, &current).unwrap();
            resolve_exe_dir(&current.join("ppm-server")).unwrap()
        };
        #[cfg(not(unix))]
        let resolved_exe_dir = resolve_exe_dir(&release.join("ppm")).unwrap();

        let canonical_release = fs::canonicalize(&release).unwrap();
        assert_eq!(resolved_exe_dir, canonical_release);
        assert_eq!(root_for(Some(&resolved_exe_dir), None, Some(&work_dir)).unwrap(), canonical_release.join("app"));
        assert_eq!(web_dir_for(Some(&resolved_exe_dir), None, Some(&work_dir)), canonical_release.join("web"));
        assert_eq!(
            script_for(Some(&resolved_exe_dir), None, Some(&work_dir), "scripts/converters/draft.ts"),
            canonical_release.join("app/scripts/converters/draft.js")
        );
        assert_eq!(
            extension_folder_for(Some(&resolved_exe_dir), None, Some(&work_dir), Path::new("packages/ext-git-graph")).unwrap(),
            canonical_release.join("app/packages/ext-git-graph")
        );
    }

    #[test]
    fn a_dev_checkout_works_and_an_empty_cwd_is_never_returned_as_root() {
        let dir = tempfile::tempdir().unwrap();
        let target_debug = dir.path().join("target/debug");
        let checkout = dir.path().join("repo");
        let empty_work = dir.path().join("empty-work");
        fs::create_dir_all(&target_debug).unwrap();
        fs::create_dir_all(&empty_work).unwrap();
        fs::create_dir_all(checkout.join("dist/web")).unwrap();
        fs::write(checkout.join("dist/web/index.html"), "<html>").unwrap();
        fs::create_dir_all(checkout.join("scripts/extension-host")).unwrap();
        fs::write(checkout.join("scripts/extension-host/main.ts"), "").unwrap();
        fs::create_dir_all(checkout.join("scripts/converters")).unwrap();
        fs::write(checkout.join("scripts/converters/spec-view.ts"), "").unwrap();

        // `cargo run` from the repo root (release or sandbox where compile-time checkout is absent): cwd works.
        assert_eq!(root_for(Some(&target_debug), None, Some(&checkout)).unwrap(), checkout);
        assert_eq!(web_dir_for(Some(&target_debug), None, Some(&checkout)), checkout.join("dist/web"));
        assert_eq!(
            script_for(Some(&target_debug), None, Some(&checkout), "scripts/converters/spec-view.ts"),
            checkout.join("scripts/converters/spec-view.ts")
        );

        // `cargo run` from another directory (debug build): compile-time checkout works.
        assert_eq!(root_for(Some(&target_debug), Some(&checkout), Some(&empty_work)).unwrap(), checkout);
        assert_eq!(web_dir_for(Some(&target_debug), Some(&checkout), Some(&empty_work)), checkout.join("dist/web"));
        assert_eq!(
            script_for(Some(&target_debug), Some(&checkout), Some(&empty_work), "scripts/converters/spec-view.ts"),
            checkout.join("scripts/converters/spec-view.ts")
        );

        // With nothing beside the binary and no checkout in dev/cwd, root() refuses instead of returning empty_work.
        let err = root_for(Some(&target_debug), None, Some(&empty_work)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
}
