//! Completing an install folder that holds only the binary and `web/`.
//!
//! PPM 0.27 installed from its compiled binary (`install.sh`, `install.ps1`) upgrades by swapping `ppm[.exe]` and `web/`
//! for the ones in the release archive, and nothing else. A 0.28 release ships that archive, so such a machine starts
//! this build from `~/.ppm/bin` with no `app/` (the extension host, the converters, the SDK host), no `ppm-walk`, no
//! Claude Agent SDK and no Claude Code CLI beside it, and often with no Bun at all. The server fetches what is missing
//! in the background, each part from npm (or, for Bun, a pinned release) and checked against its published hash
//! (`npm::fetch`, `bun::install`), into the folder the binary runs from. When it is done the supervisor restarts the
//! server, so the extension host and the SDK host start on the complete folder.
//!
//! A folder a package manager owns (any path through `node_modules`) or a checkout is never written to; only Bun can
//! still be fetched there, into the data folder, when the one on `PATH` is too old (Windows needs 1.4.4).
use serde::Serialize;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

pub(crate) mod bun;
pub(crate) mod npm;

pub(crate) use bun::bun_program;

/// The pieces a complete install folder has beside the binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Part {
    /// `app/` and `ppm-walk[.exe]`, from this build's own platform package.
    App,
    /// `node_modules/@anthropic-ai/claude-agent-sdk` at the version the SDK host loads.
    Sdk,
    /// The Claude Code CLI that SDK ships for this platform.
    ClaudeCli,
    /// A Bun the SDK host accepts.
    Bun,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    /// What was missing when the server started.
    pub missing: Vec<Part>,
    pub running: bool,
    /// The part being fetched.
    pub part: Option<Part>,
    pub received_bytes: u64,
    pub total_bytes: u64,
    pub error: Option<String>,
    /// Every missing part is in place.
    pub done: bool,
}

static STATUS: LazyLock<Mutex<Status>> = LazyLock::new(|| Mutex::new(Status::default()));

fn update(f: impl FnOnce(&mut Status)) {
    f(&mut STATUS.lock().unwrap_or_else(|e| e.into_inner()));
}

/// What `GET /api/install/parts` answers, and what a chat refused for a missing part says.
pub(crate) fn status() -> Status {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The sentence a chat shows while a part it needs is still being fetched, `None` when nothing is pending.
pub(crate) fn pending_note() -> Option<String> {
    let s = status();
    if s.done || s.missing.is_empty() {
        return None;
    }
    if let Some(e) = s.error {
        return Some(format!("PPM could not finish installing its parts ({e}); Settings → Updates can try again"));
    }
    let pct = (s.total_bytes > 0).then(|| format!(" ({}%)", s.received_bytes * 100 / s.total_bytes)).unwrap_or_default();
    Some(format!("PPM is finishing its install after the upgrade{pct}; chats start once it is done"))
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// Written into a folder once PPM has completed it, so it is known as PPM's own from then on.
pub(crate) const MARKER: &str = ".ppm-install";
/// Inside `app/`: the version it belongs to. An `app/` that says another version is fetched again; one that says
/// nothing (a folder laid out by hand) is left as it is.
pub(crate) const APP_VERSION_FILE: &str = ".ppm-version";

fn app_is_stale(exe_dir: &Path) -> bool {
    std::fs::read_to_string(exe_dir.join("app").join(APP_VERSION_FILE))
        .is_ok_and(|v| v.trim() != crate::ops::upgrade::VERSION)
}

fn canonical(p: &Path) -> PathBuf {
    let real = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    #[cfg(windows)]
    let real = crate::storage::without_verbatim_prefix(real);
    real
}

/// The data home that owns the folder, from its [`MARKER`].
pub(crate) fn owner(dir: &Path) -> Option<PathBuf> {
    let raw = std::fs::read(dir.join(MARKER)).ok()?;
    serde_json::from_slice::<Value>(&raw).ok()?["home"].as_str().map(PathBuf::from)
}

/// True when `home` is the account's own default data folder, the only one that may claim an unowned folder: a scratch
/// run (`PPM_HOME`/`PPM_RS_HOME` elsewhere, or on Windows a data folder outside the account's profile) never can.
fn home_is_default(home: &Path) -> bool {
    let Ok(user) = crate::supervisor::autostart::user_home_dir() else { return false };
    !crate::supervisor::autostart::is_isolated_home(&user)
        && canonical(home) == canonical(&crate::supervisor::autostart::default_data_dir(&user))
}

/// Whether `home`'s PPM may change the folder its binary runs from (complete it, stage, swap, count probation, sweep):
/// the home its marker names, or, for a folder no home has claimed yet, the account's default data folder. A scratch
/// run from the same binary (on HIEN-PC, from the live install) changes nothing in the folder.
pub(crate) fn may_act(dir: &Path, home: &Path) -> bool {
    match owner(dir) {
        Some(o) => canonical(&o) == canonical(home),
        None => home_is_default(home),
    }
}

/// Records `home` as the folder's owner, with the version that wrote it, when it may act there.
pub(crate) fn claim(dir: &Path, home: &Path) {
    if may_act(dir, home) {
        let rec = serde_json::json!({ "home": canonical(home), "version": crate::ops::upgrade::VERSION });
        let _ = std::fs::write(dir.join(MARKER), format!("{rec:#}\n"));
    }
}

/// True when `dir` holds PPM's own `app/` (its SDK host and extension host), which nothing else ships.
pub(crate) fn has_ppm_app(dir: &Path) -> bool {
    let app = dir.join("app/scripts");
    app.join("sdk-host/main.js").is_file() && app.join("extension-host/main.js").is_file()
}

/// Never a release folder: a package manager's (`node_modules`, which it updates as a whole), cargo's output, a checkout.
pub(crate) fn excluded_folder(dir: &Path) -> bool {
    dir.components().any(|c| matches!(c.as_os_str().to_str(), Some("node_modules" | "target")))
        || dir.join("scripts/sdk-host/main.ts").exists()
        || dir.join("Cargo.toml").exists()
}

/// True when PPM may write the parts it lacks into the folder its binary runs from: a release build, a folder that is
/// not excluded, and one shown to be PPM's own, never merely a folder that holds a `ppm` binary: `<home>/bin` (where
/// `install.sh`/`install.ps1` put 0.27), a folder PPM marked after completing it ([`MARKER`]), or one with PPM's own
/// `app/` already. A `ppm.exe` dropped into a project folder beside an unrelated `app/` is never completed.
pub(crate) fn completable(exe_dir: &Path, home: &Path, release_build: bool) -> bool {
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    release_build
        && !excluded_folder(exe_dir)
        && (same(exe_dir, &home.join("bin")) || exe_dir.join(MARKER).is_file() || has_ppm_app(exe_dir))
        && may_act(exe_dir, home)
}

fn sdk_dir(exe_dir: &Path) -> PathBuf {
    exe_dir.join("node_modules").join("@anthropic-ai").join("claude-agent-sdk")
}

fn cli_package(platform: &str) -> String {
    format!("@anthropic-ai/claude-agent-sdk-{platform}")
}

fn cli_dir(exe_dir: &Path, platform: &str) -> PathBuf {
    exe_dir.join("node_modules").join(cli_package(platform))
}

fn package_version(dir: &Path) -> Option<String> {
    let raw = std::fs::read(dir.join("package.json")).ok()?;
    serde_json::from_slice::<Value>(&raw).ok()?["version"].as_str().map(str::to_owned)
}

/// The CLI package version the SDK pins for `platform` (its `optionalDependencies`).
fn pinned_cli_version(sdk_package_json: &Value, platform: &str) -> Option<String> {
    sdk_package_json["optionalDependencies"][cli_package(platform)].as_str().map(str::to_owned)
}

/// What a folder still lacks. `path_bun_ok` is whether `bun` on `PATH` is new enough; `cli_overridden` whether
/// `PPM_RS_CLAUDE_CLI` names a CLI of the user's own.
pub(crate) fn missing_parts(
    exe_dir: &Path,
    home: &Path,
    platform: &str,
    completable: bool,
    path_bun_ok: bool,
    cli_overridden: bool,
) -> Vec<Part> {
    let mut out = Vec::new();
    if !path_bun_ok && !bun::managed_path(home).is_file() {
        out.push(Part::Bun);
    }
    if !completable {
        return out;
    }
    let walk = exe_dir.join(if cfg!(windows) { "ppm-walk.exe" } else { "ppm-walk" });
    if !exe_dir.join("app/scripts/extension-host/main.js").is_file() || !walk.is_file() || app_is_stale(exe_dir) {
        out.push(Part::App);
    }
    let sdk = sdk_dir(exe_dir);
    if package_version(&sdk).as_deref() != Some(ppm_sdk_host::SDK_VERSION) {
        out.push(Part::Sdk);
    }
    if !cli_overridden {
        let want = std::fs::read(sdk.join("package.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|pkg| pinned_cli_version(&pkg, platform));
        // Without the SDK in place the pin is unknown: the CLI is fetched after it.
        if want.is_none() || package_version(&cli_dir(exe_dir, platform)) != want {
            out.push(Part::ClaudeCli);
        }
    }
    out
}

/// Renames `from` to `to`, replacing `to`, retrying while an antivirus scan of a freshly written executable holds it.
pub(crate) fn rename_with_retry(from: &Path, to: &Path) -> Result<(), String> {
    let deadline = Instant::now() + bun::RENAME_RETRY;
    loop {
        if to.is_dir() {
            let _ = std::fs::remove_dir_all(to);
        } else if to.exists() {
            let _ = std::fs::remove_file(to);
        }
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if Instant::now() >= deadline => {
                return Err(format!("cannot move {} to {}: {e}", from.display(), to.display()));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

/// Moves `name` (a file or folder) from an unpacked package root into `exe_dir`, when the package has it. An `app/`
/// already there that is not PPM's own is never replaced: the fetch stops instead.
fn take(root: &Path, exe_dir: &Path, name: &str) -> Result<(), String> {
    let from = root.join(name);
    if !from.exists() {
        return Ok(());
    }
    let to = exe_dir.join(name);
    if name == "app" && to.exists() && !has_ppm_app(exe_dir) && !exe_dir.join(MARKER).is_file() {
        return Err(format!("{} is not PPM's; it is left alone", to.display()));
    }
    replace(&from, &to)
}

/// Puts `from` at `to`, moving what is there aside first and back again if the move fails: a folder in use (a file held
/// open on Windows) is never half deleted, it either stays whole or is replaced whole.
fn replace(from: &Path, to: &Path) -> Result<(), String> {
    if !to.exists() {
        return rename_with_retry(from, to);
    }
    let parent = to.parent().ok_or("no folder")?;
    let aside = parent.join(format!(".parts-old-{}", uuid::Uuid::new_v4().simple()));
    rename_with_retry(to, &aside)?;
    if let Err(e) = rename_with_retry(from, to) {
        let _ = rename_with_retry(&aside, to);
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(&aside).or_else(|_| std::fs::remove_file(&aside));
    Ok(())
}

const REGISTRY: &str = crate::ops::upgrade::NPM_REGISTRY;

/// Runs file moves and other blocking work (a rename may retry for seconds while an antivirus scans a new executable)
/// on a blocking thread, never on the server's async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

async fn fetch_part(part: Part, exe_dir: &Path, home: &Path, platform: &str, stage: &Path) -> Result<(), String> {
    let progress = |received: u64, total: u64| update(|s| (s.received_bytes, s.total_bytes) = (received, total));
    update(|s| (s.part, s.received_bytes, s.total_bytes) = (Some(part), 0, 0));
    match part {
        Part::Bun => bun::install(home, platform, stage, progress).await.map(|_| ()),
        Part::App => {
            let name = format!("{}-{platform}", crate::ops::upgrade::NPM_PACKAGE);
            let root = npm::fetch(REGISTRY, &name, crate::ops::upgrade::VERSION, stage, progress).await?;
            let dir = exe_dir.to_path_buf();
            blocking(move || {
                let _ = std::fs::write(root.join("app").join(APP_VERSION_FILE), crate::ops::upgrade::VERSION);
                take(&root, &dir, "app")?;
                take(&root, &dir, if cfg!(windows) { "ppm-walk.exe" } else { "ppm-walk" })
            })
            .await
        }
        Part::Sdk => {
            let root = npm::fetch(REGISTRY, "@anthropic-ai/claude-agent-sdk", ppm_sdk_host::SDK_VERSION, stage, progress).await?;
            let to = sdk_dir(exe_dir);
            blocking(move || {
                std::fs::create_dir_all(to.parent().unwrap()).map_err(|e| e.to_string())?;
                replace(&root, &to)
            })
            .await
        }
        Part::ClaudeCli => {
            let raw = std::fs::read(sdk_dir(exe_dir).join("package.json")).map_err(|e| format!("the SDK is not in place: {e}"))?;
            let pkg: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
            let version = pinned_cli_version(&pkg, platform).ok_or_else(|| format!("the SDK pins no Claude CLI for {platform}"))?;
            let root = npm::fetch(REGISTRY, &cli_package(platform), &version, stage, progress).await?;
            let to = cli_dir(exe_dir, platform);
            blocking(move || {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(root.join("claude"), std::fs::Permissions::from_mode(0o755));
                }
                replace(&root, &to)
            })
            .await
        }
    }
}

/// Fetches every part in `missing`, in an order where each needs only what came before (the CLI's version is read
/// from the SDK), each through a staging folder of its own beside the binary (same volume, so the final move is a
/// rename) that is removed afterwards. Stops at the first failure.
async fn complete(missing: &[Part], exe_dir: &Path, home: &Path, platform: &str) -> Result<(), String> {
    for &part in [Part::Bun, Part::App, Part::Sdk, Part::ClaudeCli].iter().filter(|p| missing.contains(*p)) {
        let base = if part == Part::Bun { home.join("runtime") } else { exe_dir.to_path_buf() };
        std::fs::create_dir_all(&base).map_err(|e| format!("cannot write {}: {e}", base.display()))?;
        let stage = base.join(format!(".parts-stage-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
        let result = fetch_part(part, exe_dir, home, platform, &stage).await;
        let _ = blocking(move || Ok(std::fs::remove_dir_all(&stage).unwrap_or(()))).await;
        result.map_err(|e| format!("{part:?}: {e}"))?;
        log_info!("install-parts", "{part:?} is in place");
    }
    Ok(())
}

/// Removes staging folders a server stopped mid-fetch left behind.
fn sweep_stale_stages(dirs: &[PathBuf]) {
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for e in entries.flatten() {
            if e.file_name().to_string_lossy().starts_with(".parts-stage-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

/// Where a failed fetch is remembered, so a server that keeps restarting does not download 100+ MB each time.
fn failure_record(home: &Path) -> PathBuf {
    home.join("runtime").join("parts-failed.json")
}

/// How long after a failed fetch a start leaves it alone (Settings → Updates can try again sooner).
const FAILED_BACKOFF_MS: u64 = 60 * 60 * 1000;

fn failed_recently(home: &Path) -> Option<String> {
    let raw = std::fs::read(failure_record(home)).ok()?;
    let rec: Value = serde_json::from_slice(&raw).ok()?;
    let at = rec["at"].as_u64()?;
    let now = crate::supervisor::start_reason::now_ms().max(0) as u64;
    (now.saturating_sub(at) < FAILED_BACKOFF_MS)
        .then(|| rec["error"].as_str().unwrap_or("an earlier fetch failed").to_owned())
}

/// Whether the server must restart once the parts are in place: only when one the hosts start from was absent, not
/// merely out of date: without `app/`, the SDK or a Bun the SDK host accepts, no chat could have run, so the restart
/// cuts none. A part that was only out of date (chats may be running on it) takes effect at the next restart, and a
/// missing Claude CLI alone is found by the next chat.
fn needs_restart(absent: &[Part]) -> bool {
    absent.iter().any(|p| *p != Part::ClaudeCli)
}

/// The parts of `missing` that were not there at all (as opposed to there at another version).
fn absent_parts(missing: &[Part], exe_dir: &Path) -> Vec<Part> {
    missing
        .iter()
        .copied()
        .filter(|p| match p {
            Part::App => !exe_dir.join("app/scripts/extension-host/main.js").is_file(),
            Part::Sdk => !sdk_dir(exe_dir).join("package.json").is_file(),
            Part::ClaudeCli => true,
            // A Bun older than the SDK host accepts is as good as none: no chat ran on it.
            Part::Bun => true,
        })
        .collect()
}

/// Asks the supervisor for the restart, again while another command holds it ("busy"), for up to ten minutes.
async fn ask_restart(home: &Path) -> &'static str {
    for _ in 0..20 {
        let asked = crate::network::supervisor_state::request_server_restart(home);
        if asked != "busy" {
            return asked;
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
    "busy"
}

/// Starts fetching what this install lacks, in the background, at server start (or again from `retry`). Does nothing
/// when nothing is missing. Once every part is in place it asks the supervisor to restart the server when the hosts
/// need it (`needs_restart`).
pub(crate) fn start_if_needed(home: PathBuf) {
    start(home, false);
}

fn start(home: PathBuf, retried: bool) {
    let Some(exe_dir) = exe_dir() else { return };
    let Ok(platform) = crate::ops::upgrade::npm_platform() else { return };
    tokio::spawn(async move {
        // Reading the folder and asking `bun --version` block: off the server's async threads.
        let (dir, h) = (exe_dir.clone(), home.clone());
        let detected = tokio::task::spawn_blocking(move || {
            let completable = completable(&dir, &h, !cfg!(debug_assertions));
            let cli_overridden = std::env::var_os("PPM_RS_CLAUDE_CLI").is_some_and(|v| !v.is_empty());
            let path_bun_ok = cfg!(debug_assertions) || bun::path_bun_ok();
            sweep_stale_stages(&[dir.clone(), h.join("runtime")]);
            if completable {
                claim(&dir, &h);
            }
            let missing = missing_parts(&dir, &h, platform, completable, path_bun_ok, cli_overridden);
            let absent = absent_parts(&missing, &dir);
            (completable, cli_overridden, path_bun_ok, missing, absent)
        })
        .await;
        let Ok((completable, cli_overridden, path_bun_ok, missing, absent)) = detected else { return };
        if missing.is_empty() {
            let _ = std::fs::remove_file(failure_record(&home));
            update(|s| *s = Status { done: true, ..Status::default() });
            return;
        }
        if !retried {
            if let Some(why) = failed_recently(&home) {
                log_info!("install-parts", "missing {missing:?}, but the last fetch failed within the hour ({why}); not trying again yet");
                update(|s| *s = Status { missing: missing.clone(), error: Some(why), ..Status::default() });
                return;
            }
        }
        log_info!("install-parts", "missing beside {}: {missing:?}; fetching them", exe_dir.display());
        update(|s| *s = Status { missing: missing.clone(), running: true, ..Status::default() });
        let mut result = complete(&missing, &exe_dir, &home, platform).await;
        // A part fetched but still not seen would make every start fetch it again and restart: never restart then.
        if result.is_ok() {
            let (dir, h) = (exe_dir.clone(), home.clone());
            let left = tokio::task::spawn_blocking(move || {
                missing_parts(&dir, &h, platform, completable, path_bun_ok, cli_overridden)
            })
            .await
            .unwrap_or_default();
            if !left.is_empty() {
                result = Err(format!("still missing after the fetch: {left:?}"));
            }
        }
        let ok = result.is_ok();
        update(|s| {
            s.running = false;
            s.part = None;
            s.done = ok;
            s.error = result.as_ref().err().cloned();
        });
        match result {
            Ok(()) => {
                let _ = std::fs::remove_file(failure_record(&home));
                if completable {
                    claim(&exe_dir, &home);
                }
                if needs_restart(&absent) {
                    let asked = ask_restart(&home).await;
                    log_info!("install-parts", "every part is in place; server restart: {asked}");
                } else {
                    log_info!("install-parts", "every part is in place");
                }
            }
            Err(e) => {
                let _ = std::fs::create_dir_all(home.join("runtime"));
                let rec = serde_json::json!({ "at": crate::supervisor::start_reason::now_ms(), "error": e });
                let _ = std::fs::write(failure_record(&home), rec.to_string());
                log_warn!("install-parts", "could not finish the install: {e}");
            }
        }
    });
}

/// `POST /api/install/parts/retry`: tries again after a failure (a network that was down, a disk that was full).
pub(crate) fn retry(home: PathBuf) -> Result<(), String> {
    let s = status();
    if s.running {
        return Err("already fetching".into());
    }
    if s.done {
        return Err("nothing is missing".into());
    }
    start(home, true);
    Ok(())
}

#[cfg(test)]
mod tests;
