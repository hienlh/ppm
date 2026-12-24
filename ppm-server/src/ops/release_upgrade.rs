//! Upgrading, and going back from, a release folder: a folder of its own holding `ppm[.exe]`, `ppm-walk[.exe]`, `app/`
//! and `web/` (and the SDK in `node_modules/`), which no package manager owns. Every 0.27 install made from the compiled
//! binary becomes one after its upgrade (`install_parts`), on every platform, and so does a folder laid out by hand
//! (HIEN-PC's `ppm-rs`).
//!
//! Windows will not overwrite or delete an executable that runs, so nothing is replaced while PPM runs:
//! 1. the server downloads the release's platform package, checks it against npm's `dist.integrity`, and unpacks it into
//!    `<dir>/.upgrade-stage/<version>/` ([`stage`]); a failure there touches nothing that runs;
//! 2. the supervisor, once it has stopped the server and every process under it, exchanges the parts at once
//!    ([`swap_in`], [`exchange`]): all of them go in, or the folder is put back as it was. A running executable can be
//!    renamed, and every move stays on one volume. On Windows the parts include the Console Host's viewer package
//!    (`console-host/`), checked at staging as the service checks it ([`viewer_package`]);
//! 3. the new supervisor serves on probation ([`PROBATION_FILE`]): a server that never answers its health check within
//!    [`PROBATION`] stages the previous build ([`stage_previous`]) and hands over to it through the same swap.
//!
//! The folder belongs to one data home (`install_parts::owner`): only that home's PPM stages, swaps, counts probation
//! starts or sweeps here, so a scratch run from the same binary (on HIEN-PC, from the live install) changes nothing.
//!
//! When a swap fails and even putting the folder back fails (an antivirus holding a file just moved), nothing more is
//! deleted: the moves still owed are written to [`BROKEN_FILE`], and the supervisor finishes them ([`repair`]) before it
//! starts a server, which it does not start while the folder holds parts of two builds.
//!
//! The SDK and the Claude CLI are not part of the swap: a release that pins another SDK fetches it at its first start
//! (`install_parts`), as a fresh binary install does.
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) const STAGE_DIR: &str = ".upgrade-stage";
/// Names the folder holding the previous build's parts (`.upgrade-prev-<id>`) and its version. Each swap uses a new
/// folder: the edge forwarder outlives upgrades (the next supervisor adopts it), so on Windows the previous `ppm.exe` it
/// runs from stays locked, and a folder still holding it can be neither removed nor reused.
const PREV_POINTER: &str = ".upgrade-prev.json";
const PREV_PREFIX: &str = ".upgrade-prev-";
const FAILED_PREFIX: &str = ".upgrade-failed-";
pub(crate) const PROBATION_FILE: &str = ".upgrade-probation.json";
/// The moves a swap still owes the folder after putting it back failed (see the module comment).
pub(crate) const BROKEN_FILE: &str = ".upgrade-broken.json";
/// The last version that failed its probation here, which [`stage`] will not stage again for a day.
const FAILED_VERSION_FILE: &str = ".upgrade-failed.json";
const STAGE_LOCK: &str = ".upgrade-stage.lock";
const STAGE_RECORD: &str = "stage.json";
/// What the person is told after a swap that left something out, for the next start's restart news ([`take_notice`]).
const NOTICE_FILE: &str = ".upgrade-notice.json";
/// Told after an upgrade whose Console Host viewer package failed its check (the folder kept its own viewer).
pub(crate) const VIEWER_NOT_UPDATED: &str = "Console viewer not updated: signature check failed; it keeps the previous version";
/// How long a new build's server has to answer its first health check before the previous build comes back.
pub(crate) const PROBATION: Duration = Duration::from_secs(180);
/// How many starts a build on probation may take before it is given up as crashing.
pub(crate) const PROBATION_STARTS: u64 = 3;
/// How long a staged release stays good: a stage that no supervisor applied in that time (its signal was lost, PPM was
/// not running) is dropped rather than applied by some later restart or memory recycle, days on.
const STAGE_TTL_MS: u64 = 30 * 60 * 1000;
const FAILED_VERSION_MS: u64 = 24 * 60 * 60 * 1000;
const STAGE_LOCK_STALE_MS: u64 = 15 * 60 * 1000;

/// Why a stage was made, which decides what its swap leaves behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A new release: the build it replaces is kept to go back to, and the new one serves on probation.
    Upgrade,
    /// Going back by hand: the build it leaves is kept, so the person can go forward again; no probation.
    Back,
    /// Going back from a build that failed its probation: the failed build is set aside and remembered as failed, never
    /// offered as the one to go back to; no probation, so two builds never take turns failing.
    Failed,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Upgrade => "upgrade",
            Kind::Back => "back",
            Kind::Failed => "failed",
        }
    }

    fn parse(s: Option<&str>) -> Kind {
        match s {
            Some("back") => Kind::Back,
            Some("failed") => Kind::Failed,
            _ => Kind::Upgrade,
        }
    }
}

mod viewer_package;

/// The parts a release replaces, by their names in the folder (and in the platform package). The last is the Console
/// Host's signed viewer page (`console-host/`, [`viewer_package`]), which only the win32 package carries and which is
/// [`optional`]: listed on every platform so the same swap code (and its tests) runs everywhere.
pub(crate) fn parts() -> [&'static str; 5] {
    if cfg!(windows) {
        ["ppm.exe", "ppm-walk.exe", "app", "web", viewer_package::PART]
    } else {
        ["ppm", "ppm-walk", "app", "web", viewer_package::PART]
    }
}

/// A part a build may lack: a release from before it carried the viewer, a platform whose package has none, or a stage
/// whose viewer failed its check. A build without it still swaps; the folder keeps the viewer it has.
fn optional(part: &str) -> bool {
    part == viewer_package::PART
}

/// The release folder `exe` runs from, when it is one: a release build in a folder no package manager or checkout owns,
/// holding PPM's own `app/` (`install_parts::has_ppm_app`), so a part this swap moves is always PPM's.
pub(crate) fn release_folder(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    (!cfg!(debug_assertions) && !crate::install_parts::excluded_folder(dir) && crate::install_parts::has_ppm_app(dir))
        .then(|| dir.to_path_buf())
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write_json(path: &Path, v: &Value) -> Result<(), String> {
    fs::write(path, format!("{v:#}\n")).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn now() -> u64 {
    crate::supervisor::start_reason::now_ms().max(0) as u64
}

/// `Err` unless `home`'s PPM may change this folder (`install_parts::may_act`).
fn owned(dir: &Path, home: &Path) -> Result<(), String> {
    if crate::install_parts::may_act(dir, home) {
        Ok(())
    } else {
        Err(format!("{} belongs to another PPM's data folder; this one leaves it alone", dir.display()))
    }
}

/// The one staged release in `dir`, with the version it upgrades from and to.
pub(crate) fn staged(dir: &Path) -> Option<(PathBuf, String, String)> {
    let root = dir.join(STAGE_DIR);
    fs::read_dir(&root).ok()?.flatten().find_map(|e| {
        let rec = read_json(&e.path().join(STAGE_RECORD))?;
        Some((e.path(), rec["from"].as_str()?.to_owned(), rec["to"].as_str()?.to_owned()))
    })
}

/// The folder holding the previous build's parts and its version, when there is one to go back to.
fn previous(dir: &Path) -> Option<(PathBuf, String)> {
    let rec = read_json(&dir.join(PREV_POINTER))?;
    let name = rec["dir"].as_str().filter(|n| n.starts_with(PREV_PREFIX) && !n.contains(['/', '\\']))?;
    let prev = dir.join(name);
    let version = rec["version"].as_str()?.to_owned();
    has_every_part(&prev).then_some((prev, version))
}

/// The version of the previous build, when there is one to go back to.
pub(crate) fn previous_version(dir: &Path) -> Option<String> {
    previous(dir).map(|(_, v)| v)
}

fn has_every_part(dir: &Path) -> bool {
    parts().iter().all(|p| optional(p) || dir.join(p).exists()) && dir.join("web/index.html").is_file()
}

/// Removes, as far as it can, every previous or failed build the pointer no longer names: one whose executable still
/// runs (an old edge forwarder) stays until a later sweep. Never while moves are owed ([`BROKEN_FILE`]).
pub(crate) fn sweep(dir: &Path) {
    if dir.join(BROKEN_FILE).exists() {
        return;
    }
    let keep = previous(dir).map(|(p, _)| p);
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if (name.starts_with(PREV_PREFIX) || name.starts_with(FAILED_PREFIX)) && keep.as_deref() != Some(e.path().as_path()) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

fn unique(dir: &Path, prefix: &str) -> PathBuf {
    dir.join(format!("{prefix}{}", uuid::Uuid::new_v4().simple()))
}

/// One staging at a time per folder: the server's download, a CLI going back and the probation all lay out
/// `.upgrade-stage`. Removed when dropped; one older than 15 minutes is a staging that died and is taken over.
struct StageLock(PathBuf);

impl StageLock {
    fn take(dir: &Path) -> Result<StageLock, String> {
        let path = dir.join(STAGE_LOCK);
        for _ in 0..2 {
            match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => {
                    let _ = fs::write(&path, now().to_string());
                    return Ok(StageLock(path));
                }
                Err(_) => {
                    let at = fs::read_to_string(&path).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
                    if now().saturating_sub(at) < STAGE_LOCK_STALE_MS {
                        return Err("another upgrade is being prepared for this folder; try again in a minute".into());
                    }
                    let _ = fs::remove_file(&path);
                }
            }
        }
        Err("another upgrade is being prepared for this folder".into())
    }
}

impl Drop for StageLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Lays out `<dir>/.upgrade-stage/<to>/` from an unpacked platform package `root` (or the previous parts, going back),
/// replacing any stage left from before, and records what it upgrades from and to, and why.
fn lay_out_stage(dir: &Path, from_root: &Path, from: &str, to: &str, kind: Kind, take: bool) -> Result<PathBuf, String> {
    if !has_every_part(from_root) {
        let needed: Vec<&str> = parts().into_iter().filter(|p| !optional(p)).collect();
        return Err(format!("{} does not hold every part of a build ({})", from_root.display(), needed.join(", ")));
    }
    let stage_root = dir.join(STAGE_DIR);
    let _ = fs::remove_dir_all(&stage_root);
    let stage = stage_root.join(to);
    fs::create_dir_all(&stage).map_err(|e| format!("cannot create {}: {e}", stage.display()))?;
    for part in parts() {
        let src = from_root.join(part);
        if optional(part) && !src.exists() {
            continue;
        }
        if take {
            crate::install_parts::rename_with_retry(&src, &stage.join(part))?;
        } else {
            copy_tree(&src, &stage.join(part))?;
        }
    }
    // The version `app/` and `web/` belong to, which `install_parts` checks so a stale one is fetched again.
    for folder in ["app", "web"] {
        let _ = fs::write(stage.join(folder).join(crate::install_parts::APP_VERSION_FILE), to);
    }
    write_json(&stage.join(STAGE_RECORD), &json!({ "from": from, "to": to, "at": now(), "kind": kind.as_str() }))?;
    Ok(stage)
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    if from.is_dir() {
        fs::create_dir_all(to).map_err(|e| e.to_string())?;
        for e in fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
            copy_tree(&e.path(), &to.join(e.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(from, to).map(|_| ()).map_err(|e| format!("cannot copy {}: {e}", from.display()))
    }
}

/// Records in the stage that its viewer package was left out, so the swap tells the person ([`swap_in`]).
fn note_viewer_skipped(stage: &Path, why: &str) -> Result<(), String> {
    let path = stage.join(STAGE_RECORD);
    let mut rec = read_json(&path).unwrap_or_else(|| json!({}));
    rec["viewerSkipped"] = json!(why);
    write_json(&path, &rec)
}

/// The notice the last swap left for the build `home` now runs, taken once: `Some` only for this folder's own home and
/// only when the swap put this very version in place.
pub(crate) fn take_notice(dir: &Path, home: &Path) -> Option<String> {
    if !crate::install_parts::may_act(dir, home) {
        return None;
    }
    let path = dir.join(NOTICE_FILE);
    let rec = read_json(&path)?;
    let _ = fs::remove_file(&path);
    (rec["to"].as_str() == Some(crate::ops::upgrade::VERSION)).then(|| rec["notice"].as_str().map(str::to_owned)).flatten()
}

/// Runs a staged binary once with `--version` and checks it answers `version`, so a truncated or foreign download
/// never becomes the live build.
fn check_runs(exe: &Path, version: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(exe, fs::Permissions::from_mode(0o755));
    }
    let out = crate::hidden_spawn::command(exe)
        .arg("--version")
        .output()
        .map_err(|e| format!("the staged build does not start: {e}"))?;
    let said = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || !said.split_whitespace().any(|w| w.trim_start_matches('v') == version) {
        return Err(format!("the staged build answers {:?} to --version, not {version}", said.trim()));
    }
    Ok(())
}

/// `Err` when `version` failed its probation here within the last day.
fn refuse_failed_version(dir: &Path, version: &str) -> Result<(), String> {
    let Some(rec) = read_json(&dir.join(FAILED_VERSION_FILE)) else { return Ok(()) };
    let recent = now().saturating_sub(rec["at"].as_u64().unwrap_or(0)) < FAILED_VERSION_MS;
    if recent && rec["version"].as_str() == Some(version) {
        return Err(format!("v{version} failed to start here within the last day and was rolled back; it is not installed again yet"));
    }
    Ok(())
}

/// Step 1, in the server: downloads `package@version`'s platform package and stages it in `dir`. Refused for a folder
/// another data home owns, while another PPM runs from it (`folder_users`), while another staging runs, and for a
/// version that failed here within the day.
pub(crate) async fn stage(dir: &Path, home: &Path, platform_package: &str, version: &str) -> Result<(), String> {
    let (d, h, v) = (dir.to_path_buf(), home.to_path_buf(), version.to_owned());
    let lock = tokio::task::spawn_blocking(move || {
        owned(&d, &h)?;
        refuse_failed_version(&d, &v)?;
        super::folder_users::refuse_if_shared(&d, &h)?;
        StageLock::take(&d)
    })
    .await
    .map_err(|e| e.to_string())??;
    let tmp = dir.join(format!(".upgrade-download-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&tmp).map_err(|e| format!("cannot write {}: {e}", dir.display()))?;
    let result = async {
        let root = crate::install_parts::npm::fetch(crate::ops::upgrade::NPM_REGISTRY, platform_package, version, &tmp, |_, _| {}).await?;
        let (d, v) = (dir.to_path_buf(), version.to_owned());
        tokio::task::spawn_blocking(move || {
            let stage = lay_out_stage(&d, &root, crate::ops::upgrade::VERSION, &v, Kind::Upgrade, true)?;
            // Checked as the Console Host checks it at `update.ps1 -Ui`; one that fails stays out, the folder keeps its own,
            // and the swap leaves a notice. Nothing remembers the failure: the next release's viewer is checked afresh.
            if let Some(why) = viewer_package::keep_only_if_signed(&stage) {
                log_warn!("upgrade", "v{v}'s Console Host viewer package is left out, the folder keeps its own: {why}");
                note_viewer_skipped(&stage, &why)?;
            }
            check_runs(&stage.join(parts()[0]), &v)
        })
        .await
        .map_err(|e| e.to_string())?
    }
    .await;
    let _ = fs::remove_dir_all(&tmp);
    if result.is_err() {
        let _ = fs::remove_dir_all(dir.join(STAGE_DIR));
    }
    drop(lock);
    result
}

/// Going back by hand: stages the previous build's parts (copied, so the previous build stays whole until the swap).
pub(crate) fn stage_previous(dir: &Path, home: &Path) -> Result<String, String> {
    owned(dir, home)?;
    super::folder_users::refuse_if_shared(dir, home)?;
    let _lock = StageLock::take(dir)?;
    let (prev, version) = previous(dir).ok_or("there is no previous build to go back to")?;
    lay_out_stage(dir, &prev, crate::ops::upgrade::VERSION, &version, Kind::Back, false)?;
    Ok(version)
}

/// Going back from a build that failed its probation. Not held back by other PPM processes running from the folder
/// (`folder_users`): the failing build must not stay in place because of a `ppm` command someone left open.
pub(crate) fn stage_after_failed_probation(dir: &Path, home: &Path) -> Result<String, String> {
    owned(dir, home)?;
    let _lock = StageLock::take(dir)?;
    let (prev, version) = previous(dir).ok_or("there is no previous build to go back to")?;
    lay_out_stage(dir, &prev, crate::ops::upgrade::VERSION, &version, Kind::Failed, false)?;
    Ok(version)
}

/// Why an [`exchange`] failed, and whether the folder is whole again: `owed` lists the moves (from, to) that putting it
/// back could not make, which leave it holding parts of two builds until [`repair`] makes them.
#[derive(Debug)]
pub(crate) struct ExchangeError {
    pub message: String,
    pub owed: Vec<(PathBuf, PathBuf)>,
}

type Mover<'a> = &'a dyn Fn(&Path, &Path) -> Result<(), String>;

/// Puts `incoming/<part>` in place of `dir/<part>` for every part, moving what was there into `outgoing/<part>`: all
/// or none (an [`optional`] part `incoming` lacks is not one of them). `incoming` must hold every part. A part that cannot move puts back every part moved before it; a move
/// that putting back cannot make is returned as owed, never dropped.
fn exchange(dir: &Path, incoming: &Path, outgoing: &Path) -> Result<(), ExchangeError> {
    exchange_with(dir, incoming, outgoing, &|a, b| crate::install_parts::rename_with_retry(a, b))
}

fn exchange_with(dir: &Path, incoming: &Path, outgoing: &Path, mv: Mover<'_>) -> Result<(), ExchangeError> {
    if !has_every_part(incoming) {
        return Err(ExchangeError { message: format!("{} does not hold every part of a build", incoming.display()), owed: Vec::new() });
    }
    let mut done: Vec<(&str, bool)> = Vec::new();
    let mut failure = None;
    let mut owed = Vec::new();
    for part in parts() {
        // A build without an optional part leaves the folder's own in place (it neither goes out nor comes in).
        if optional(part) && !incoming.join(part).exists() {
            continue;
        }
        let live = dir.join(part);
        let had_live = live.exists();
        if had_live {
            if let Err(e) = mv(&live, &outgoing.join(part)) {
                failure = Some(e);
                break;
            }
        }
        if let Err(e) = mv(&incoming.join(part), &live) {
            if had_live && mv(&outgoing.join(part), &live).is_err() {
                owed.push((outgoing.join(part), live.clone()));
            }
            failure = Some(e);
            break;
        }
        done.push((part, had_live));
    }
    let Some(failure) = failure else { return Ok(()) };
    for (part, had_live) in done.into_iter().rev() {
        let live = dir.join(part);
        if mv(&live, &incoming.join(part)).is_err() {
            owed.push((live.clone(), incoming.join(part)));
            if had_live {
                owed.push((outgoing.join(part), live));
            }
            continue;
        }
        if had_live && mv(&outgoing.join(part), &live).is_err() {
            owed.push((outgoing.join(part), live));
        }
    }
    let message = if owed.is_empty() {
        failure
    } else {
        format!("{failure}; putting the folder back is not finished ({} moves owed), and PPM finishes it before it starts", owed.len())
    };
    Err(ExchangeError { message, owed })
}

/// Records the moves an exchange still owes ([`BROKEN_FILE`]). Nothing they name is deleted meanwhile.
fn record_owed(dir: &Path, owed: &[(PathBuf, PathBuf)], why: &str) {
    let moves: Vec<Value> = owed.iter().map(|(a, b)| json!([a, b])).collect();
    let _ = write_json(&dir.join(BROKEN_FILE), &json!({ "at": now(), "why": why, "moves": moves }));
}

/// A move [`repair`] owes, made without deleting anything: refused while something is at `to` (never replaced), and
/// retried for about ten seconds while a file stays held open.
fn move_owed(from: &Path, to: &Path) -> Result<(), String> {
    if to.exists() {
        return Err(format!("{} is in the way", to.display()));
    }
    let mut last = String::new();
    for _ in 0..20 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => last = e.to_string(),
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(format!("cannot move {} to {}: {last}", from.display(), to.display()))
}

/// A path the record may name: inside this folder, with no `..` (the record is a file anyone with write access to the
/// folder could edit).
fn inside(dir: &Path, path: &Path) -> bool {
    path.starts_with(dir) && !path.components().any(|c| matches!(c, std::path::Component::ParentDir))
}

/// Makes the moves a failed exchange still owes, in order, and stops at the first that fails: a later move made before
/// an earlier one would put parts where the earlier one then moves them away. Nothing is deleted here. `Ok` when the
/// folder is whole (nothing was owed, or everything owed is done); `Err` while it still holds parts of two builds, in
/// which case the supervisor starts no server.
pub(crate) fn repair(dir: &Path) -> Result<(), String> {
    let path = dir.join(BROKEN_FILE);
    let Some(rec) = read_json(&path) else { return Ok(()) };
    let mut left = Vec::new();
    let mut stopped = None;
    for m in rec["moves"].as_array().cloned().unwrap_or_default() {
        let (Some(from), Some(to)) = (m[0].as_str(), m[1].as_str()) else { continue };
        let (from, to) = (PathBuf::from(from), PathBuf::from(to));
        if !inside(dir, &from) || !inside(dir, &to) {
            continue;
        }
        if stopped.is_some() {
            left.push(json!([from, to]));
            continue;
        }
        // Made already (an earlier repair got this far).
        if !from.exists() && to.exists() {
            continue;
        }
        if let Err(e) = move_owed(&from, &to) {
            stopped = Some(e);
            left.push(json!([from, to]));
        }
    }
    if left.is_empty() {
        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir_all(dir.join(STAGE_DIR));
        sweep(dir);
        return Ok(());
    }
    let _ = write_json(&path, &json!({ "at": now(), "why": rec["why"], "moves": left }));
    Err(format!(
        "{} holds parts of two builds after a failed upgrade, and {} moves to put it back are not made yet ({}); \
         close what holds them and start PPM again",
        dir.display(),
        left.len(),
        stopped.unwrap_or_default()
    ))
}

/// Step 2, in the supervisor with the server and every process under it stopped: the staged parts go in, all or none
/// ([`exchange`]). `Ok(None)` when nothing usable is staged. A failed swap removes the stage, so it is never finished
/// later as a mixed build, unless moves are owed: then nothing is deleted and [`repair`] finishes them.
pub(crate) fn swap_in(dir: &Path, home: &Path) -> Result<Option<(String, String)>, String> {
    // While moves are owed, some may lead into the stage: it is left exactly as it is until `repair` has made them.
    if dir.join(BROKEN_FILE).exists() {
        return Ok(None);
    }
    let Some((stage, from, to)) = staged(dir) else { return Ok(None) };
    // Another home's PPM never applies, or drops, this home's stage.
    owned(dir, home)?;
    let stage_root = dir.join(STAGE_DIR);
    let rec = read_json(&stage.join(STAGE_RECORD)).unwrap_or(Value::Null);
    let kind = Kind::parse(rec["kind"].as_str());
    let at = rec["at"].as_u64().unwrap_or(0);
    if !has_every_part(&stage) || now().saturating_sub(at) > STAGE_TTL_MS {
        let _ = fs::remove_dir_all(&stage_root);
        return Ok(None);
    }
    if kind != Kind::Failed {
        if let Err(e) = super::folder_users::refuse_if_shared(dir, home) {
            let _ = fs::remove_dir_all(&stage_root);
            return Err(e);
        }
    }
    let outgoing = unique(dir, if kind == Kind::Failed { FAILED_PREFIX } else { PREV_PREFIX });
    fs::create_dir_all(&outgoing).map_err(|e| format!("cannot create {}: {e}", outgoing.display()))?;
    if let Err(e) = exchange(dir, &stage, &outgoing) {
        if e.owed.is_empty() {
            let _ = fs::remove_dir_all(&stage_root);
            let _ = fs::remove_dir_all(&outgoing);
        } else {
            record_owed(dir, &e.owed, &e.message);
        }
        return Err(format!("could not put v{to} in place: {}", e.message));
    }
    let name = outgoing.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let _ = fs::remove_file(dir.join(PROBATION_FILE));
    let _ = fs::remove_file(dir.join(NOTICE_FILE));
    if rec["viewerSkipped"].is_string() {
        let _ = write_json(&dir.join(NOTICE_FILE), &json!({ "to": to, "notice": VIEWER_NOT_UPDATED, "why": rec["viewerSkipped"] }));
    }
    match kind {
        Kind::Upgrade => {
            write_json(&dir.join(PREV_POINTER), &json!({ "dir": name, "version": from }))?;
            write_json(&dir.join(PROBATION_FILE), &json!({ "from": from, "to": to, "at": now(), "starts": 0 }))?;
        }
        Kind::Back => write_json(&dir.join(PREV_POINTER), &json!({ "dir": name, "version": from }))?,
        Kind::Failed => {
            let _ = fs::remove_file(dir.join(PREV_POINTER));
            write_json(&dir.join(FAILED_VERSION_FILE), &json!({ "version": from, "at": now() }))?;
        }
    }
    let _ = fs::remove_dir_all(&stage_root);
    sweep(dir);
    Ok(Some((from, to)))
}

/// Puts the previous parts back, all or none, keeping the failed ones in a `.upgrade-failed-<id>` folder until the next
/// sweep, and ends the probation. Only for a folder whose new build has nothing running (its replacement never took
/// over, and was stopped with everything under it); a running build goes back through [`stage_after_failed_probation`]
/// and the supervisor's self-replace, which stops it first. Returns the version restored.
pub(crate) fn swap_back(dir: &Path) -> Result<String, String> {
    let (prev, version) = previous(dir).ok_or("there is no previous build to go back to")?;
    let failed = unique(dir, FAILED_PREFIX);
    fs::create_dir_all(&failed).map_err(|e| e.to_string())?;
    if let Err(e) = exchange(dir, &prev, &failed) {
        if !e.owed.is_empty() {
            record_owed(dir, &e.owed, &e.message);
        }
        return Err(e.message);
    }
    let _ = fs::remove_file(dir.join(PROBATION_FILE));
    let _ = fs::remove_file(dir.join(PREV_POINTER));
    sweep(dir);
    Ok(version)
}

/// Counts one start of this build on probation. Called at the very top of the supervisor, before anything that can
/// make it exit, so a supervisor that crashes or exits at start under systemd or launchd is counted too. Only the
/// folder's own home counts.
pub(crate) fn count_probation_start(dir: &Path, home: &Path) {
    if !crate::install_parts::may_act(dir, home) {
        return;
    }
    let path = dir.join(PROBATION_FILE);
    let Some(mut rec) = read_json(&path) else { return };
    if rec["to"].as_str() != Some(crate::ops::upgrade::VERSION) {
        return;
    }
    rec["starts"] = json!(rec["starts"].as_u64().unwrap_or(0) + 1);
    let _ = write_json(&path, &rec);
}

/// The probation this build serves, when it is the `to` of the last swap and this home owns the folder, with how many
/// times it has started on it (counted by [`count_probation_start`]).
pub(crate) fn on_probation(dir: &Path, home: &Path) -> Option<(String, String, u64)> {
    if !crate::install_parts::may_act(dir, home) {
        return None;
    }
    let rec = read_json(&dir.join(PROBATION_FILE))?;
    let (from, to) = (rec["from"].as_str()?.to_owned(), rec["to"].as_str()?.to_owned());
    (to == crate::ops::upgrade::VERSION).then(|| (from, to, rec["starts"].as_u64().unwrap_or(0)))
}

pub(crate) fn end_probation(dir: &Path) {
    let _ = fs::remove_file(dir.join(PROBATION_FILE));
}

/// Drops a stage nothing will apply (its supervisor could not be told).
pub(crate) fn drop_stage(dir: &Path) {
    let _ = fs::remove_dir_all(dir.join(STAGE_DIR));
}

#[cfg(test)]
mod tests;
