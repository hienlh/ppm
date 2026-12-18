//! Upgrading, and going back from, a release folder: a folder of its own holding `ppm[.exe]`, `ppm-walk[.exe]`, `app/`
//! and `web/` (and the SDK in `node_modules/`), which no package manager owns. Every 0.27 install made from the compiled
//! binary becomes one after its upgrade (`install_parts`), on every platform, and so does a folder laid out by hand
//! (HIEN-PC's `ppm-rs`).
//!
//! Windows will not overwrite or delete an executable that runs, so nothing is replaced while PPM runs:
//! 1. the server downloads the release's platform package, checks it against npm's `dist.integrity`, and unpacks it into
//!    `<dir>/.upgrade-stage/<version>/` ([`stage`]); a failure there touches nothing that runs;
//! 2. the supervisor, once it has stopped the server and every process under it, renames each live part into
//!    `<dir>/.upgrade-prev/` and the staged one into its place ([`swap_in`]): a running executable can be renamed, and
//!    every move stays on one volume;
//! 3. the new supervisor serves on probation ([`PROBATION_FILE`]): a server that never answers its health check within
//!    [`PROBATION`] puts the previous parts back ([`swap_back`]) and hands over to the previous build.
//!
//! The SDK and the Claude CLI are not part of the swap: a release that pins another SDK fetches it at its first start
//! (`install_parts`), as a fresh binary install does. Going back by hand ([`stage_previous`]) stages the previous parts
//! and runs the same swap, so the build it leaves is kept as the previous one in turn.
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
const STAGE_RECORD: &str = "stage.json";
/// How long a new build's server has to answer its first health check before the previous build comes back.
pub(crate) const PROBATION: Duration = Duration::from_secs(180);

/// The parts a release replaces, by their names in the folder (and in the platform package).
pub(crate) fn parts() -> [&'static str; 4] {
    if cfg!(windows) {
        ["ppm.exe", "ppm-walk.exe", "app", "web"]
    } else {
        ["ppm", "ppm-walk", "app", "web"]
    }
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
    parts().iter().any(|p| prev.join(p).exists()).then_some((prev, version))
}

/// The version of the previous build, when there is one to go back to.
pub(crate) fn previous_version(dir: &Path) -> Option<String> {
    previous(dir).map(|(_, v)| v)
}

/// Removes, as far as it can, every previous or failed build the pointer no longer names: one whose executable still
/// runs (an old edge forwarder) stays until a later sweep.
pub(crate) fn sweep(dir: &Path) {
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

/// Lays out `<dir>/.upgrade-stage/<to>/` from an unpacked platform package `root` (or the previous parts, going back),
/// replacing any stage left from before, and records what it upgrades from and to.
fn lay_out_stage(dir: &Path, from_root: &Path, from: &str, to: &str, take: bool) -> Result<PathBuf, String> {
    let stage_root = dir.join(STAGE_DIR);
    let _ = fs::remove_dir_all(&stage_root);
    let stage = stage_root.join(to);
    fs::create_dir_all(&stage).map_err(|e| format!("cannot create {}: {e}", stage.display()))?;
    let exe = parts()[0];
    if !from_root.join(exe).is_file() || !from_root.join("web/index.html").is_file() {
        return Err(format!("the release has no {exe} or web/"));
    }
    for part in parts() {
        let src = from_root.join(part);
        if src.exists() {
            if take {
                crate::install_parts::rename_with_retry(&src, &stage.join(part))?;
            } else {
                copy_tree(&src, &stage.join(part))?;
            }
        }
    }
    // The version `app/` belongs to, which `install_parts` checks so a stale `app/` is fetched again.
    if stage.join("app").is_dir() {
        let _ = fs::write(stage.join("app").join(crate::install_parts::APP_VERSION_FILE), to);
    }
    let at = crate::supervisor::start_reason::now_ms();
    write_json(&stage.join(STAGE_RECORD), &json!({ "from": from, "to": to, "at": at }))?;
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

/// Step 1, in the server: downloads `package@version`'s platform package and stages it in `dir`. Refused while another
/// PPM (not this home's, `folder_users`) runs from `dir`: its files are not this one's to replace.
pub(crate) async fn stage(dir: &Path, home: &Path, platform_package: &str, version: &str) -> Result<(), String> {
    let (d, h) = (dir.to_path_buf(), home.to_path_buf());
    tokio::task::spawn_blocking(move || super::folder_users::refuse_if_shared(&d, &h)).await.map_err(|e| e.to_string())??;
    let tmp = dir.join(format!(".upgrade-download-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&tmp).map_err(|e| format!("cannot write {}: {e}", dir.display()))?;
    let result = async {
        let root = crate::install_parts::npm::fetch(crate::ops::upgrade::NPM_REGISTRY, platform_package, version, &tmp, |_, _| {}).await?;
        let (d, v) = (dir.to_path_buf(), version.to_owned());
        tokio::task::spawn_blocking(move || {
            let stage = lay_out_stage(&d, &root, crate::ops::upgrade::VERSION, &v, true)?;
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
    result
}

/// Going back by hand: stages the previous build's parts (copied, so `.upgrade-prev` stays whole until the swap).
pub(crate) fn stage_previous(dir: &Path, home: &Path) -> Result<String, String> {
    super::folder_users::refuse_if_shared(dir, home)?;
    let (prev, version) = previous(dir).ok_or("there is no previous build to go back to")?;
    lay_out_stage(dir, &prev, crate::ops::upgrade::VERSION, &version, false)?;
    Ok(version)
}

/// How long a staged release stays good: a stage that no supervisor applied in that time (its signal was lost, PPM was
/// not running) is dropped rather than applied by some later restart or memory recycle, days on.
const STAGE_TTL_MS: u64 = 30 * 60 * 1000;

/// Puts `incoming/<part>` in place of `dir/<part>` for every part `incoming` holds, moving what was there into
/// `outgoing/<part>`: all of them or none. A part that cannot move puts back every part moved before it, so the folder
/// is never left with one build's binary and another's `app/` or `web/`. `Err` says what failed, and also what could
/// not be put back, if anything.
fn exchange(dir: &Path, incoming: &Path, outgoing: &Path) -> Result<(), String> {
    use crate::install_parts::rename_with_retry as mv;
    let mut done: Vec<(&str, bool)> = Vec::new();
    let mut failure = None;
    for part in parts() {
        if !incoming.join(part).exists() {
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
            if had_live {
                let _ = mv(&outgoing.join(part), &live);
            }
            failure = Some(e);
            break;
        }
        done.push((part, had_live));
    }
    let Some(failure) = failure else { return Ok(()) };
    let mut stuck = Vec::new();
    for (part, had_live) in done.into_iter().rev() {
        let live = dir.join(part);
        if let Err(e) = mv(&live, &incoming.join(part)) {
            stuck.push(e);
            continue;
        }
        if had_live {
            if let Err(e) = mv(&outgoing.join(part), &live) {
                stuck.push(e);
            }
        }
    }
    Err(if stuck.is_empty() {
        failure
    } else {
        format!("{failure}; and putting the folder back failed too, it may hold parts of two builds: {}", stuck.join("; "))
    })
}

/// Step 2, in the supervisor with the server and every process under it stopped: the staged parts go in, the live ones
/// into a new `.upgrade-prev-<id>`, all or none (`exchange`). `Ok(None)` when nothing usable is staged. Whatever the
/// outcome, the stage is gone afterwards, so a failed swap is never finished later as a mixed build.
pub(crate) fn swap_in(dir: &Path, home: &Path) -> Result<Option<(String, String)>, String> {
    let Some((stage, from, to)) = staged(dir) else { return Ok(None) };
    if let Err(e) = super::folder_users::refuse_if_shared(dir, home) {
        let _ = fs::remove_dir_all(dir.join(STAGE_DIR));
        return Err(e);
    }
    let stage_root = dir.join(STAGE_DIR);
    let at = read_json(&stage.join(STAGE_RECORD)).and_then(|r| r["at"].as_u64()).unwrap_or(0);
    let complete = stage.join(parts()[0]).is_file() && stage.join("web/index.html").is_file();
    if !complete || crate::supervisor::start_reason::now_ms().saturating_sub(at) > STAGE_TTL_MS {
        let _ = fs::remove_dir_all(&stage_root);
        return Ok(None);
    }
    let prev = unique(dir, PREV_PREFIX);
    fs::create_dir_all(&prev).map_err(|e| format!("cannot create {}: {e}", prev.display()))?;
    if let Err(e) = exchange(dir, &stage, &prev) {
        let _ = fs::remove_dir_all(&stage_root);
        let _ = fs::remove_dir_all(&prev);
        return Err(format!("could not put v{to} in place ({e}); v{from} stays"));
    }
    let name = prev.file_name().unwrap_or_default().to_string_lossy().into_owned();
    write_json(&dir.join(PREV_POINTER), &json!({ "dir": name, "version": from }))?;
    write_json(
        &dir.join(PROBATION_FILE),
        &json!({ "from": from, "to": to, "at": crate::supervisor::start_reason::now_ms(), "starts": 0 }),
    )?;
    let _ = fs::remove_dir_all(&stage_root);
    sweep(dir);
    Ok(Some((from, to)))
}

/// Puts the previous parts back, all or none, keeping the failed ones in a `.upgrade-failed-<id>` folder until the next
/// sweep, and ends the probation. Only for a folder whose new build has nothing running (its replacement never took
/// over, and was stopped with everything under it); a running build goes back through [`stage_previous`] and the
/// supervisor's self-replace, which stops it first. Returns the version restored.
pub(crate) fn swap_back(dir: &Path) -> Result<String, String> {
    let (prev, version) = previous(dir).ok_or("there is no previous build to go back to")?;
    let failed = unique(dir, FAILED_PREFIX);
    fs::create_dir_all(&failed).map_err(|e| e.to_string())?;
    exchange(dir, &prev, &failed)?;
    let _ = fs::remove_file(dir.join(PROBATION_FILE));
    let _ = fs::remove_file(dir.join(PREV_POINTER));
    sweep(dir);
    Ok(version)
}

/// The probation this build serves, when it is the `to` of the last swap, with how many times it has started on it
/// (this start included): a supervisor that never gets as far as its probation check (a crash at start, restarted by
/// systemd or launchd) is still caught by the count.
pub(crate) fn on_probation(dir: &Path) -> Option<(String, String, u64)> {
    let path = dir.join(PROBATION_FILE);
    let mut rec = read_json(&path)?;
    let (from, to) = (rec["from"].as_str()?.to_owned(), rec["to"].as_str()?.to_owned());
    if to != crate::ops::upgrade::VERSION {
        return None;
    }
    let starts = rec["starts"].as_u64().unwrap_or(0) + 1;
    rec["starts"] = json!(starts);
    let _ = write_json(&path, &rec);
    Some((from, to, starts))
}

/// How many starts a build on probation may take before it is given up as crashing.
pub(crate) const PROBATION_STARTS: u64 = 3;

pub(crate) fn end_probation(dir: &Path) {
    let _ = fs::remove_file(dir.join(PROBATION_FILE));
}

/// Drops a stage nothing will apply (its supervisor could not be told).
pub(crate) fn drop_stage(dir: &Path) {
    let _ = fs::remove_dir_all(dir.join(STAGE_DIR));
}

#[cfg(test)]
mod tests;
