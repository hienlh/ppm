//! Design skill installer (`design-skill-install.service.ts` + `POST /api/settings/design/skill`).
use crate::speech::install::download_verified;
use flate2::read::GzDecoder;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tokio::sync::watch;

pub const DESIGN_SKILL_PKG_NAME: &str = "ui-ux-pro-max-cli";
pub const DESIGN_SKILL_PKG_URL: &str =
    "https://registry.npmjs.org/ui-ux-pro-max-cli/-/ui-ux-pro-max-cli-2.15.0.tgz";
pub const DESIGN_SKILL_PKG_SHA256: &str =
    "50966c6c1cf99db6c9706222df6a3094e8043413e8b94a477ff8339ebc3fef52";

const ASSETS_PREFIX: &str = "package/assets/";

type InFlightSlot = Mutex<Option<watch::Receiver<Option<Result<Vec<Value>, String>>>>>;
static IN_FLIGHT: OnceLock<InFlightSlot> = OnceLock::new();

fn in_flight() -> &'static InFlightSlot {
    IN_FLIGHT.get_or_init(|| Mutex::new(None))
}

pub fn has_python_on_path() -> bool {
    ["python3", "python"]
        .iter()
        .any(|bin| crate::storage::platform_win::which_in_path(bin, None).is_some())
}

pub fn design_skills_dir(runtime: &str, home: &Path, claude_config_dir: Option<&Path>) -> PathBuf {
    if runtime == "codex" {
        return home.join(".agents").join("skills");
    }
    match claude_config_dir {
        Some(dir) if !dir.as_os_str().is_empty() => {
            let resolved = if dir.is_absolute() {
                dir.to_path_buf()
            } else {
                std::env::current_dir()
                    .unwrap_or_else(|_| home.to_path_buf())
                    .join(dir)
            };
            resolved.join("skills")
        }
        _ => home.join(".claude").join("skills"),
    }
}

struct InFlightGuard(&'static InFlightSlot);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = None;
        }
    }
}

pub async fn install_design_skill(
    ppm_dir: &Path,
    runtimes: Vec<String>,
) -> Result<Vec<Value>, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| ppm_dir.to_path_buf());
    let claude_cfg = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    install_design_skill_dedup(
        in_flight(),
        home,
        ppm_dir.to_path_buf(),
        claude_cfg,
        runtimes,
        DESIGN_SKILL_PKG_URL.to_string(),
        DESIGN_SKILL_PKG_SHA256.to_string(),
    )
    .await
}

async fn install_design_skill_dedup(
    slot_lock: &'static InFlightSlot,
    home: PathBuf,
    ppm_dir: PathBuf,
    claude_cfg: Option<PathBuf>,
    runtimes: Vec<String>,
    pkg_url: String,
    pkg_sha256: String,
) -> Result<Vec<Value>, String> {
    let mut rx = {
        let mut slot = slot_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref existing) = *slot {
            existing.clone()
        } else {
            let (tx, rx) = watch::channel(None);
            *slot = Some(rx.clone());
            // Run detached so dropping the first caller's HTTP future neither aborts an in-flight
            // install nor leaves IN_FLIGHT permanently wedged; InFlightGuard clears the slot even
            // on panic.
            tokio::spawn(async move {
                let _guard = InFlightGuard(slot_lock);
                let result = install_design_skill_with_pkg(
                    &home,
                    &ppm_dir,
                    claude_cfg.as_deref(),
                    &runtimes,
                    &pkg_url,
                    &pkg_sha256,
                )
                .await;
                let _ = tx.send(Some(result));
            });
            rx
        }
    };

    loop {
        if let Some(res) = rx.borrow().clone() {
            return res;
        }
        if rx.changed().await.is_err() {
            return Err("Design skill install ended unexpectedly".into());
        }
    }
}

pub(crate) async fn install_design_skill_with_pkg(
    home: &Path,
    ppm_dir: &Path,
    claude_config_dir: Option<&Path>,
    runtimes: &[String],
    pkg_url: &str,
    pkg_sha256: &str,
) -> Result<Vec<Value>, String> {
    let mut deduped = Vec::new();
    for r in runtimes {
        if !deduped.contains(r) {
            deduped.push(r.clone());
        }
    }

    let work = ppm_dir.join("design-skill");
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let stage = tempfile::Builder::new()
        .prefix("staging-")
        .tempdir_in(&work)
        .map_err(|e| e.to_string())?;
    let tarball = stage.path().join("package.tgz");

    download_verified(pkg_url, &tarball, pkg_sha256, |_, _| {}).await?;

    let tar_bytes = std::fs::read(&tarball).map_err(|e| e.to_string())?;
    let assets = read_assets(&tar_bytes)?;

    let home_owned = home.to_path_buf();
    let claude_cfg_owned = claude_config_dir.map(Path::to_path_buf);
    tokio::task::spawn_blocking(move || {
        let mut results = Vec::with_capacity(deduped.len());
        for runtime in &deduped {
            let skills_dir =
                design_skills_dir(runtime, &home_owned, claude_cfg_owned.as_deref());
            results.push(install_for(runtime, &assets, &skills_dir, &home_owned)?);
        }
        Ok(results)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn read_tar_str(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn parse_octal(field: &[u8]) -> Option<usize> {
    let s = read_tar_str(field);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Some(0);
    }
    usize::from_str_radix(trimmed, 8).ok()
}

fn parse_pax_path(data: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(data).ok()?;
    let mut rest = text;
    while !rest.is_empty() {
        let sp = rest.find(' ')?;
        let len: usize = rest[..sp].parse().ok()?;
        if len == 0 || len > rest.len() {
            break;
        }
        let rec = &rest[sp + 1..len];
        if let Some(val) = rec.strip_prefix("path=") {
            return Some(val.trim_end_matches('\n').to_string());
        }
        rest = &rest[len..];
    }
    None
}

fn read_assets(tgz: &[u8]) -> Result<HashMap<String, Vec<u8>>, String> {
    let mut gz = GzDecoder::new(tgz);
    let mut tar = Vec::new();
    gz.read_to_end(&mut tar)
        .map_err(|e| format!("Failed to decompress {DESIGN_SKILL_PKG_NAME}: {e}"))?;

    let mut assets = HashMap::new();
    let mut offset = 0usize;
    let mut next_long_name: Option<String> = None;

    while offset + 512 <= tar.len() {
        let hdr = &tar[offset..offset + 512];
        offset += 512;
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let size = parse_octal(&hdr[124..136])
            .ok_or_else(|| format!("Malformed tar entry in {DESIGN_SKILL_PKG_NAME}"))?;
        let typeflag = hdr[156];
        let data_end = offset
            .checked_add(size)
            .filter(|&end| end <= tar.len())
            .ok_or_else(|| format!("Truncated tar entry in {DESIGN_SKILL_PKG_NAME}"))?;
        let data = &tar[offset..data_end];
        let padded = (size + 511) & !511;
        offset = offset.saturating_add(padded);

        if typeflag == b'L' {
            next_long_name = Some(read_tar_str(data).trim_end_matches('\n').to_string());
            continue;
        }
        if typeflag == b'x' {
            if let Some(p) = parse_pax_path(data) {
                next_long_name = Some(p);
            }
            continue;
        }

        let name = if let Some(long) = next_long_name.take() {
            long
        } else {
            let base = read_tar_str(&hdr[0..100]);
            let prefix = read_tar_str(&hdr[345..500]);
            if prefix.is_empty() {
                base
            } else {
                format!("{prefix}/{base}")
            }
        };

        if typeflag != 0 && typeflag != b'0' {
            continue;
        }
        let normalized = name.strip_prefix("./").unwrap_or(&name);
        let Some(rel) = normalized.strip_prefix(ASSETS_PREFIX) else {
            continue;
        };
        if rel.is_empty()
            || rel.contains('\\')
            || rel.contains(':')
            || rel
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(format!("Unexpected path in {DESIGN_SKILL_PKG_NAME}: {name}"));
        }
        assets.insert(rel.to_string(), data.to_vec());
    }

    Ok(assets)
}

fn asset_text(assets: &HashMap<String, Vec<u8>>, rel: &str) -> Result<String, String> {
    let bytes = assets
        .get(rel)
        .ok_or_else(|| format!("{DESIGN_SKILL_PKG_NAME} has no {rel}"))?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn home_relative(file: &Path, home: &Path) -> String {
    if let Ok(rel) = file.strip_prefix(home) {
        let s = rel.to_string_lossy().replace('\\', "/");
        if !s.is_empty() {
            return format!("~/{s}");
        }
    }
    file.to_string_lossy().into_owned()
}

fn render_frontmatter(fm: Option<&serde_json::Map<String, Value>>) -> String {
    let Some(map) = fm else {
        return String::new();
    };
    let mut lines = vec!["---".to_string()];
    for (k, v) in map {
        let val = v.as_str().unwrap_or("");
        if val.contains(':') || val.contains('"') || val.contains('\n') {
            lines.push(format!("{k}: \"{}\"", val.replace('"', "\\\"")));
        } else {
            lines.push(format!("{k}: {val}"));
        }
    }
    lines.push("---".to_string());
    lines.push(String::new());
    lines.join("\n")
}

fn render_skill_file(
    cfg: &Value,
    skill_tpl: &str,
    quick_ref_tpl: &str,
    script_path: &str,
) -> String {
    let quick_ref = if cfg["sections"]["quickReference"] == true {
        format!("\n{quick_ref_tpl}")
    } else {
        String::new()
    };
    let content = skill_tpl
        .replace("{{TITLE}}", cfg["title"].as_str().unwrap_or(""))
        .replace("{{DESCRIPTION}}", cfg["description"].as_str().unwrap_or(""))
        .replace("{{SCRIPT_PATH}}", script_path)
        .replace(
            "{{SKILL_OR_WORKFLOW}}",
            cfg["skillOrWorkflow"].as_str().unwrap_or(""),
        )
        .replace("{{QUICK_REFERENCE}}", &quick_ref);
    format!(
        "{}{content}",
        render_frontmatter(cfg["frontmatter"].as_object())
    )
}

fn write_file_exclusive(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())
}

fn copy_dir_contents_exclusive(
    src: &Path,
    dst: &Path,
    on_file: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let mut entries: Vec<_> = std::fs::read_dir(src)
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let target = dst.join(entry.file_name());
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_dir() {
            std::fs::create_dir(&target).map_err(|e| e.to_string())?;
            copy_dir_contents_exclusive(&entry.path(), &target, on_file)?;
        } else {
            on_file(&target)?;
            let mut src_file = std::fs::File::open(entry.path()).map_err(|e| e.to_string())?;
            let mut dst_file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|e| e.to_string())?;
            std::io::copy(&mut src_file, &mut dst_file).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Copies `src` into a brand-new `dst` using atomic `mkdir` + `O_CREAT|O_EXCL` per file.
/// Never overwrites an existing destination, and removes `dst` if any late copy step fails.
fn copy_dir_exclusive_with_hook(
    src: &Path,
    dst: &Path,
    on_file: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<(), String> {
    std::fs::create_dir(dst).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!("Destination already exists: {}", dst.display())
        } else {
            e.to_string()
        }
    })?;
    if let Err(e) = copy_dir_contents_exclusive(src, dst, on_file) {
        let _ = std::fs::remove_dir_all(dst);
        return Err(e);
    }
    Ok(())
}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
enum RenameError {
    AlreadyExists,
    Exdev,
    #[cfg(any(not(windows), test))]
    Unsupported,
    Other(String),
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn map_posix_rename_errno(err: rustix::io::Errno) -> RenameError {
    use rustix::io::Errno;
    match err {
        Errno::EXIST | Errno::NOTEMPTY => RenameError::AlreadyExists,
        Errno::XDEV => RenameError::Exdev,
        Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP => RenameError::Unsupported,
        // On Darwin ENOTSUP (45) is distinct from EOPNOTSUPP (102) and is what
        // renameatx_np(2) returns when the filesystem lacks RENAME_EXCL support.
        #[cfg(target_os = "macos")]
        Errno::NOTSUP => RenameError::Unsupported,
        e => RenameError::Other(e.to_string()),
    }
}

/// Atomic non-replacing rename: invokes `renameat2(..., RENAME_NOREPLACE)` on Linux and
/// `renameatx_np(AT_FDCWD, ..., RENAME_EXCL)` on macOS (via `rustix::fs::renameat_with`,
/// which returns `ENOSYS` if `renameatx_np` is unavailable).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_noreplace(from: &Path, to: &Path) -> Result<(), RenameError> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(map_posix_rename_errno)
}

#[cfg(windows)]
fn rename_noreplace(from: &Path, to: &Path) -> Result<(), RenameError> {
    const ERROR_NOT_SAME_DEVICE: i32 = 17;
    const ERROR_FILE_EXISTS: i32 = 80;
    const ERROR_ALREADY_EXISTS: i32 = 183;
    match crate::storage::platform_win::move_file_noreplace(from, to) {
        Ok(()) => Ok(()),
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                || matches!(
                    e.raw_os_error(),
                    Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS)
                ) =>
        {
            Err(RenameError::AlreadyExists)
        }
        Err(e) if e.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE) => Err(RenameError::Exdev),
        Err(e) => Err(RenameError::Other(e.to_string())),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn rename_noreplace(_from: &Path, _to: &Path) -> Result<(), RenameError> {
    Err(RenameError::Unsupported)
}

fn publish_via_dest_volume_copy_with(
    from: &Path,
    to: &Path,
    on_file: &mut dyn FnMut(&Path) -> Result<(), String>,
    rename_fn: &mut dyn FnMut(&Path, &Path) -> Result<(), RenameError>,
) -> Result<(), String> {
    let parent = to
        .parent()
        .ok_or_else(|| format!("Destination has no parent: {}", to.display()))?;
    let sibling_tmp = tempfile::Builder::new()
        .prefix(".ppm-design-skill-copy-")
        .tempdir_in(parent)
        .map_err(|e| e.to_string())?;
    let staged_copy = sibling_tmp.path().join("staged");
    copy_dir_exclusive_with_hook(from, &staged_copy, on_file)?;
    match rename_fn(&staged_copy, to) {
        Ok(()) => Ok(()),
        Err(RenameError::AlreadyExists) => {
            Err(format!("Destination already exists: {}", to.display()))
        }
        #[cfg(any(not(windows), test))]
        Err(RenameError::Unsupported) => Err(format!(
            "This filesystem cannot publish {} atomically without replacing existing files",
            to.display()
        )),
        Err(RenameError::Exdev) => Err("Cross-device rename inside destination directory".into()),
        Err(RenameError::Other(msg)) => Err(msg),
    }
}

/// Publishes `from` to `to` without replacing any existing file, symlink, empty dir, or
/// non-empty dir. Never creates `to` before all files are staged: uses atomic
/// `renameat2(RENAME_NOREPLACE)` on Linux, `renameatx_np(RENAME_EXCL)` on macOS, or
/// non-replacing move on Windows, staging into a sibling tempdir on `to`'s volume on `EXDEV`,
/// and failing before exposing `to` if the filesystem lacks atomic non-replacing rename.
fn publish_dir_noreplace_with(
    from: &Path,
    to: &Path,
    rename_fn: &mut dyn FnMut(&Path, &Path) -> Result<(), RenameError>,
) -> Result<(), String> {
    match rename_fn(from, to) {
        Ok(()) => Ok(()),
        Err(RenameError::AlreadyExists) => {
            Err(format!("Destination already exists: {}", to.display()))
        }
        Err(RenameError::Exdev) => {
            publish_via_dest_volume_copy_with(from, to, &mut |_| Ok(()), rename_fn)
        }
        #[cfg(any(not(windows), test))]
        Err(RenameError::Unsupported) => Err(format!(
            "This filesystem cannot publish {} atomically without replacing existing files",
            to.display()
        )),
        Err(RenameError::Other(msg)) => Err(msg),
    }
}

fn publish_dir_noreplace(from: &Path, to: &Path) -> Result<(), String> {
    publish_dir_noreplace_with(from, to, &mut rename_noreplace)
}

#[cfg(unix)]
struct SkillsDirLock {
    _fd: rustix::fd::OwnedFd,
}

#[cfg(unix)]
impl SkillsDirLock {
    /// Exclusive cross-process lock on the destination skills directory itself (`flock` on an
    /// `O_DIRECTORY | O_CLOEXEC` fd). Serializes existing-state checks, staging, companion and
    /// main publication, and rollback across threads and independent processes without leaving
    /// a lockfile behind in the skills folder.
    fn acquire(skills_dir: &Path) -> Result<Self, String> {
        use rustix::fs::{flock, open, FlockOperation, Mode, OFlags};
        use rustix::io::Errno;
        std::fs::create_dir_all(skills_dir).map_err(|e| e.to_string())?;
        let fd = open(
            skills_dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| format!("Failed to open skills dir {}: {e}", skills_dir.display()))?;
        loop {
            match flock(&fd, FlockOperation::LockExclusive) {
                Ok(()) => return Ok(Self { _fd: fd }),
                Err(Errno::INTR) => continue,
                Err(e) => {
                    return Err(format!(
                        "Failed to lock skills dir {}: {e}",
                        skills_dir.display()
                    ))
                }
            }
        }
    }
}

#[cfg(not(unix))]
struct SkillsDirLock;

#[cfg(not(unix))]
impl SkillsDirLock {
    fn acquire(skills_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(skills_dir).map_err(|e| e.to_string())?;
        Ok(Self)
    }
}

fn rollback_published(published: &[PathBuf]) {
    for path in published.iter().rev() {
        let _ = std::fs::remove_dir_all(path);
    }
}

fn companion_names(assets: &HashMap<String, Vec<u8>>) -> Vec<String> {
    let mut names = BTreeSet::new();
    for rel in assets.keys() {
        if let Some(rest) = rel.strip_prefix("skills/") {
            if let Some((name, _)) = rest.split_once('/') {
                if !name.is_empty() {
                    names.insert(name.to_string());
                }
            }
        }
    }
    names.into_iter().collect()
}

fn install_for(
    runtime: &str,
    assets: &HashMap<String, Vec<u8>>,
    skills_dir: &Path,
    home: &Path,
) -> Result<Value, String> {
    install_for_with_publish(runtime, assets, skills_dir, home, &mut publish_dir_noreplace)
}

fn install_for_with_publish(
    runtime: &str,
    assets: &HashMap<String, Vec<u8>>,
    skills_dir: &Path,
    home: &Path,
    publish: &mut dyn FnMut(&Path, &Path) -> Result<(), String>,
) -> Result<Value, String> {
    let plat_file = if runtime == "codex" {
        "codex.json"
    } else {
        "claude.json"
    };
    let cfg_raw = asset_text(assets, &format!("templates/platforms/{plat_file}"))?;
    let cfg: Value = serde_json::from_str(&cfg_raw)
        .map_err(|_| format!("{DESIGN_SKILL_PKG_NAME} has an unexpected {plat_file}"))?;

    let skill_path = cfg["folderStructure"]["skillPath"].as_str().unwrap_or("");
    let filename = cfg["folderStructure"]["filename"].as_str().unwrap_or("");
    let data_path_present = cfg["folderStructure"]["dataPath"]
        .as_str()
        .is_some_and(|s| !s.is_empty());
    let script_path_cfg = cfg["scriptPath"].as_str().unwrap_or("");
    let skill_dir_parent = skill_path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    let fits = !skill_path.is_empty()
        && skill_dir_parent == "skills"
        && !filename.is_empty()
        && !data_path_present
        && script_path_cfg.starts_with(&format!("{skill_path}/"))
        && cfg["title"].is_string()
        && cfg["description"].is_string();
    if !fits {
        return Err(format!(
            "{DESIGN_SKILL_PKG_NAME} has an unexpected {plat_file}"
        ));
    }

    let skill_name = skill_path.rsplit('/').next().unwrap_or(skill_path);
    let dir = skills_dir.join(skill_name);

    // Hold the per-destination exclusive lock across existing-state checks, staging,
    // companion+main publication, rollback, and staging cleanup so two independent installers
    // cannot interleave companion publication and rollback.
    let _dir_lock = SkillsDirLock::acquire(skills_dir)?;

    if std::fs::symlink_metadata(&dir).is_ok() {
        return Ok(json!({
            "runtime": runtime,
            "dir": dir.to_string_lossy(),
            "installed": false,
            "companions": [],
        }));
    }

    let in_skill = &script_path_cfg[skill_path.len() + 1..];
    let mut abs_script = dir.clone();
    for seg in in_skill.split('/') {
        abs_script.push(seg);
    }
    let script_path = home_relative(&abs_script, home);
    let skill_tpl = asset_text(assets, "templates/base/skill-content.md")?;
    let quick_tpl = asset_text(assets, "templates/base/quick-reference.md")?;
    let skill_md = render_skill_file(&cfg, &skill_tpl, &quick_tpl, &script_path);

    // Stage directly on the destination volume so publication is a same-volume atomic rename
    // without EXDEV partial copies; TempDir cleans up the staging folder before `_dir_lock` drops.
    let rt_stage = tempfile::Builder::new()
        .prefix(".ppm-design-skill-staging-")
        .tempdir_in(skills_dir)
        .map_err(|e| e.to_string())?;

    let mut sorted_assets: Vec<(&String, &Vec<u8>)> = assets.iter().collect();
    sorted_assets.sort_by_key(|(k, _)| *k);

    let staged = rt_stage.path().join(skill_name);
    write_file_exclusive(&staged.join(filename), skill_md.as_bytes())?;
    for (rel, bytes) in &sorted_assets {
        if rel.starts_with("data/") || rel.starts_with("scripts/") {
            let mut target = staged.clone();
            for seg in rel.split('/') {
                target.push(seg);
            }
            write_file_exclusive(&target, bytes)?;
        }
    }

    let mut companions = Vec::new();
    for name in companion_names(assets) {
        if name == skill_name || std::fs::symlink_metadata(skills_dir.join(&name)).is_ok() {
            continue;
        }
        let prefix = format!("skills/{name}/");
        for (rel, bytes) in &sorted_assets {
            if let Some(sub) = rel.strip_prefix(&prefix) {
                let mut target = rt_stage.path().join(&name);
                for seg in sub.split('/') {
                    target.push(seg);
                }
                write_file_exclusive(&target, bytes)?;
            }
        }
        companions.push(name);
    }

    // Publish companions BEFORE the main skill directory and roll back anything we published
    // on any failure: a failed/interrupted install never leaves `dir` behind to trick retry
    // into skipping failed companions or partially copied files.
    let mut published: Vec<PathBuf> = Vec::new();
    for name in &companions {
        let target = skills_dir.join(name);
        if let Err(e) = publish(&rt_stage.path().join(name), &target) {
            rollback_published(&published);
            return Err(e);
        }
        published.push(target);
    }
    if let Err(e) = publish(&staged, &dir) {
        rollback_published(&published);
        return Err(e);
    }

    Ok(json!({
        "runtime": runtime,
        "dir": dir.to_string_lossy(),
        "installed": true,
        "companions": companions,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn build_tgz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (name, data) in files {
            let mut hdr = [0u8; 512];
            let nb = name.as_bytes();
            hdr[..nb.len()].copy_from_slice(nb);
            hdr[100..108].copy_from_slice(b"0000644\0");
            hdr[108..116].copy_from_slice(b"0000000\0");
            hdr[116..124].copy_from_slice(b"0000000\0");
            let sz = format!("{:011o}\0", data.len());
            hdr[124..136].copy_from_slice(sz.as_bytes());
            hdr[136..148].copy_from_slice(b"00000000000\0");
            hdr[148..156].copy_from_slice(b"        ");
            hdr[156] = b'0';
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[263..265].copy_from_slice(b"00");
            let sum: u32 = hdr.iter().map(|&b| b as u32).sum();
            let cksum = format!("{sum:06o}\0 ");
            hdr[148..156].copy_from_slice(cksum.as_bytes());
            tar.extend_from_slice(&hdr);
            tar.extend_from_slice(data);
            let pad = (512 - (data.len() % 512)) % 512;
            tar.resize(tar.len() + pad, 0);
        }
        tar.resize(tar.len() + 1024, 0);
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&tar).unwrap();
        enc.finish().unwrap()
    }

    #[tokio::test]
    async fn installs_design_skill_with_companions_and_is_idempotent() {
        let claude_cfg = json!({
            "folderStructure": { "skillPath": "skills/ui-ux-pro-max", "filename": "SKILL.md" },
            "scriptPath": "skills/ui-ux-pro-max/scripts/search.py",
            "frontmatter": { "name": "ui-ux-pro-max", "description": "Design: guide" },
            "sections": { "quickReference": true },
            "title": "UI UX Pro Max",
            "description": "Design intelligence",
            "skillOrWorkflow": "skill"
        })
        .to_string();
        let codex_cfg = claude_cfg.clone();
        let tgz = build_tgz(&[
            ("package/assets/templates/platforms/claude.json", claude_cfg.as_bytes()),
            ("package/assets/templates/platforms/codex.json", codex_cfg.as_bytes()),
            ("package/assets/templates/base/skill-content.md", b"# {{TITLE}}\nRun {{SCRIPT_PATH}}{{QUICK_REFERENCE}}\n"),
            ("package/assets/templates/base/quick-reference.md", b"\nQuick ref"),
            ("package/assets/data/styles.csv", b"name\nminimal\n"),
            ("package/assets/scripts/search.py", b"print('ok')\n"),
            ("package/assets/skills/brand/SKILL.md", b"# Brand\n"),
        ]);
        let sha = format!("{:x}", Sha256::digest(&tgz));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let tgz_srv = tgz.clone();
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    tgz_srv.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&tgz_srv).await;
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let ppm_dir = dir.path().join("ppm");
        std::fs::create_dir_all(&home).unwrap();
        let url = format!("http://{addr}/ui-ux-pro-max-cli-2.15.0.tgz");

        let res1 = install_design_skill_with_pkg(
            &home,
            &ppm_dir,
            None,
            &["claude".into(), "codex".into()],
            &url,
            &sha,
        )
        .await
        .expect("first install should succeed");
        assert_eq!(res1.len(), 2);
        assert_eq!(res1[0]["installed"], true);
        assert_eq!(res1[0]["companions"], json!(["brand"]));
        let skill_md = std::fs::read_to_string(home.join(".claude/skills/ui-ux-pro-max/SKILL.md")).unwrap();
        assert!(skill_md.contains("description: \"Design: guide\""));
        assert!(skill_md.contains("Run ~/.claude/skills/ui-ux-pro-max/scripts/search.py"));
        assert!(skill_md.contains("Quick ref"));
        assert!(home.join(".agents/skills/ui-ux-pro-max/scripts/search.py").exists());
        assert!(home.join(".agents/skills/brand/SKILL.md").exists());

        // Second install sees existing folders and returns installed=false
        let res2 = install_design_skill_with_pkg(
            &home,
            &ppm_dir,
            None,
            &["claude".into(), "codex".into()],
            &url,
            &sha,
        )
        .await
        .expect("second install should report already installed");
        assert_eq!(res2[0]["installed"], false);
        assert_eq!(res2[1]["installed"], false);

        let _ = srv.await;
    }

    #[test]
    fn rejects_path_traversal_in_archive() {
        let tgz = build_tgz(&[("package/assets/../evil.txt", b"boom")]);
        let err = read_assets(&tgz).unwrap_err();
        assert!(err.contains("Unexpected path"), "unexpected err: {err}");
    }

    #[tokio::test]
    async fn dedups_concurrent_installs_and_survives_dropped_first_caller() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        static TEST_SLOT: OnceLock<InFlightSlot> = OnceLock::new();
        let slot = TEST_SLOT.get_or_init(|| Mutex::new(None));

        let claude_cfg = json!({
            "folderStructure": { "skillPath": "skills/ui-ux-pro-max", "filename": "SKILL.md" },
            "scriptPath": "skills/ui-ux-pro-max/scripts/search.py",
            "title": "UI UX Pro Max",
            "description": "Design intelligence",
            "skillOrWorkflow": "skill"
        })
        .to_string();
        let tgz = build_tgz(&[
            ("package/assets/templates/platforms/claude.json", claude_cfg.as_bytes()),
            ("package/assets/templates/base/skill-content.md", b"# {{TITLE}}\n{{SCRIPT_PATH}}\n"),
            ("package/assets/templates/base/quick-reference.md", b""),
            ("package/assets/scripts/search.py", b"print('ok')\n"),
        ]);
        let sha = format!("{:x}", Sha256::digest(&tgz));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let downloads = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let dl_cnt = downloads.clone();
        let tgz_srv = tgz.clone();
        let srv = tokio::spawn(async move {
            let mut started_tx = Some(started_tx);
            let mut release_rx = Some(release_rx);
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                dl_cnt.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                if let Some(tx) = started_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = release_rx.take() {
                    let _ = rx.await;
                }
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    tgz_srv.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&tgz_srv).await;
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let ppm_dir = dir.path().join("ppm");
        std::fs::create_dir_all(&home).unwrap();
        let url = format!("http://{addr}/ui-ux-pro-max-cli-2.15.0.tgz");

        let mut first = Box::pin(install_design_skill_dedup(
            slot,
            home.clone(),
            ppm_dir.clone(),
            None,
            vec!["claude".into()],
            url.clone(),
            sha.clone(),
        ));
        // Poll first caller until the HTTP download is active, then join with second caller and drop first.
        tokio::select! {
            _ = &mut first => panic!("first install finished before server released response"),
            _ = started_rx => {}
        }
        let mut second = Box::pin(install_design_skill_dedup(
            slot,
            home.clone(),
            ppm_dir.clone(),
            None,
            vec!["claude".into()],
            url.clone(),
            sha.clone(),
        ));
        tokio::select! {
            _ = &mut second => panic!("second install finished before server released response"),
            _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => {}
        }
        drop(first);

        let _ = release_tx.send(());
        let res = second.await.expect("second caller should receive completed install");
        assert_eq!(res.len(), 1);
        assert_eq!(res[0]["installed"], true);
        assert_eq!(downloads.load(Ordering::SeqCst), 1, "concurrent callers must share one download");

        // Slot must be cleared after completion so a follow-up call starts cleanly and sees already installed.
        let res2 = install_design_skill_dedup(
            slot,
            home.clone(),
            ppm_dir.clone(),
            None,
            vec!["claude".into()],
            url,
            sha,
        )
        .await
        .expect("follow-up install should not wedge");
        assert_eq!(res2[0]["installed"], false);
        assert_eq!(downloads.load(Ordering::SeqCst), 2);
        let _ = srv.await;
    }

    fn sample_assets() -> HashMap<String, Vec<u8>> {
        let claude_cfg = json!({
            "folderStructure": { "skillPath": "skills/ui-ux-pro-max", "filename": "SKILL.md" },
            "scriptPath": "skills/ui-ux-pro-max/scripts/search.py",
            "frontmatter": { "name": "ui-ux-pro-max", "description": "Design: guide" },
            "sections": { "quickReference": true },
            "title": "UI UX Pro Max",
            "description": "Design intelligence",
            "skillOrWorkflow": "skill"
        })
        .to_string();
        let tgz = build_tgz(&[
            ("package/assets/templates/platforms/claude.json", claude_cfg.as_bytes()),
            ("package/assets/templates/base/skill-content.md", b"# {{TITLE}}\nRun {{SCRIPT_PATH}}{{QUICK_REFERENCE}}\n"),
            ("package/assets/templates/base/quick-reference.md", b"\nQuick ref"),
            ("package/assets/data/styles.csv", b"name\nminimal\n"),
            ("package/assets/scripts/search.py", b"print('ok')\n"),
            ("package/assets/skills/alpha/SKILL.md", b"# Alpha\n"),
            ("package/assets/skills/brand/SKILL.md", b"# Brand\n"),
        ]);
        read_assets(&tgz).unwrap()
    }

    fn assert_no_staging_leftovers(skills_dir: &Path) {
        if !skills_dir.exists() {
            return;
        }
        for entry in std::fs::read_dir(skills_dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".ppm-design-skill-"),
                "leftover staging dir in {}: {name}",
                skills_dir.display()
            );
        }
    }

    fn assert_all_requested_files(skills_dir: &Path) {
        assert!(skills_dir.join("ui-ux-pro-max/SKILL.md").is_file());
        assert_eq!(
            std::fs::read_to_string(skills_dir.join("ui-ux-pro-max/data/styles.csv")).unwrap(),
            "name\nminimal\n"
        );
        assert_eq!(
            std::fs::read_to_string(skills_dir.join("ui-ux-pro-max/scripts/search.py")).unwrap(),
            "print('ok')\n"
        );
        assert_eq!(
            std::fs::read_to_string(skills_dir.join("alpha/SKILL.md")).unwrap(),
            "# Alpha\n"
        );
        assert_eq!(
            std::fs::read_to_string(skills_dir.join("brand/SKILL.md")).unwrap(),
            "# Brand\n"
        );
    }

    #[test]
    fn late_copy_failure_leaves_no_partial_dir_and_retry_installs_all() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let skills_dir = home.join(".claude/skills");
        let assets = sample_assets();

        // Fail on the last file (`search.py`) while publishing the main skill via dest-volume copy.
        let err = install_for_with_publish("claude", &assets, &skills_dir, &home, &mut |src, dst| {
            if dst.file_name().and_then(|n| n.to_str()) == Some("ui-ux-pro-max") {
                publish_via_dest_volume_copy_with(
                    src,
                    dst,
                    &mut |file| {
                        if file.file_name().and_then(|n| n.to_str()) == Some("search.py") {
                            return Err("simulated late copy failure on search.py".into());
                        }
                        Ok(())
                    },
                    &mut rename_noreplace,
                )
            } else {
                publish_dir_noreplace(src, dst)
            }
        })
        .unwrap_err();
        assert!(err.contains("simulated late copy failure"), "unexpected err: {err}");

        // Neither main skill nor previously published companions remain, and staging is cleaned up.
        assert!(!skills_dir.join("ui-ux-pro-max").exists());
        assert!(!skills_dir.join("alpha").exists());
        assert!(!skills_dir.join("brand").exists());
        assert_no_staging_leftovers(&skills_dir);

        // Also pin the direct copy_dir_exclusive fallback failing on the last file.
        let src_dir = dir.path().join("src-copy");
        write_file_exclusive(&src_dir.join("a.txt"), b"first").unwrap();
        write_file_exclusive(&src_dir.join("sub/z.txt"), b"last").unwrap();
        let copy_dst = dir.path().join("copy-dst");
        let err2 = copy_dir_exclusive_with_hook(&src_dir, &copy_dst, &mut |file| {
            if file.file_name().and_then(|n| n.to_str()) == Some("z.txt") {
                return Err("simulated fallback late failure".into());
            }
            Ok(())
        })
        .unwrap_err();
        assert!(err2.contains("simulated fallback late failure"));
        assert!(!copy_dst.exists(), "fallback copy must delete partial dst on late error");

        // Retry installs main skill and every companion cleanly.
        let res = install_for("claude", &assets, &skills_dir, &home).expect("retry should succeed");
        assert_eq!(res["installed"], true);
        assert_eq!(res["companions"], json!(["alpha", "brand"]));
        assert_all_requested_files(&skills_dir);
        assert_no_staging_leftovers(&skills_dir);
    }

    #[test]
    fn late_companion_failure_rolls_back_and_retry_installs_all_files() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let skills_dir = home.join(".claude/skills");
        let assets = sample_assets();

        // Companion `alpha` publishes first, then `brand` fails.
        let err = install_for_with_publish("claude", &assets, &skills_dir, &home, &mut |src, dst| {
            if dst.file_name().and_then(|n| n.to_str()) == Some("brand") {
                return Err("simulated companion publish failure".into());
            }
            publish_dir_noreplace(src, dst)
        })
        .unwrap_err();
        assert!(err.contains("simulated companion publish failure"));

        // Rollback removes `alpha`, `ui-ux-pro-max` was never published, and staging is gone.
        assert!(!skills_dir.join("alpha").exists());
        assert!(!skills_dir.join("brand").exists());
        assert!(!skills_dir.join("ui-ux-pro-max").exists());
        assert_no_staging_leftovers(&skills_dir);

        // Retry installs all requested files including both companions.
        let res = install_for("claude", &assets, &skills_dir, &home).expect("retry should succeed");
        assert_eq!(res["installed"], true);
        assert_eq!(res["companions"], json!(["alpha", "brand"]));
        assert_all_requested_files(&skills_dir);
        assert_no_staging_leftovers(&skills_dir);

        // Also simulate an abrupt crash (no rollback) after `alpha` published before `ui-ux-pro-max`:
        // retry must still finish installing `brand` and `ui-ux-pro-max`.
        let skills_crash = home.join(".agents/skills");
        write_file_exclusive(&skills_crash.join("alpha/SKILL.md"), b"# Alpha\n").unwrap();
        let res_crash = install_for("claude", &assets, &skills_crash, &home).expect("crash retry should succeed");
        assert_eq!(res_crash["installed"], true);
        assert_eq!(res_crash["companions"], json!(["brand"]));
        assert_all_requested_files(&skills_crash);
        assert_no_staging_leftovers(&skills_crash);
    }

    #[test]
    fn concurrently_appearing_destination_preserves_existing_bytes_and_retry_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let assets = sample_assets();

        // Case 1: main skill appears concurrently with user bytes right before publish.
        let skills_main = home.join("case-main/skills");
        let err = install_for_with_publish("claude", &assets, &skills_main, &home, &mut |src, dst| {
            if dst.file_name().and_then(|n| n.to_str()) == Some("ui-ux-pro-max") {
                write_file_exclusive(&dst.join("SKILL.md"), b"USER-MAIN-SENTINEL").unwrap();
            }
            publish_dir_noreplace(src, dst)
        })
        .unwrap_err();
        assert!(err.contains("Destination already exists"), "unexpected err: {err}");
        assert_eq!(
            std::fs::read(skills_main.join("ui-ux-pro-max/SKILL.md")).unwrap(),
            b"USER-MAIN-SENTINEL"
        );
        // Companions we had just published were rolled back; staging cleaned up.
        assert!(!skills_main.join("alpha").exists());
        assert!(!skills_main.join("brand").exists());
        assert_no_staging_leftovers(&skills_main);
        // Retry sees main already exists and preserves user bytes.
        let res_main = install_for("claude", &assets, &skills_main, &home).unwrap();
        assert_eq!(res_main["installed"], false);
        assert_eq!(
            std::fs::read(skills_main.join("ui-ux-pro-max/SKILL.md")).unwrap(),
            b"USER-MAIN-SENTINEL"
        );

        // Case 2: empty main directory appears concurrently (plain rename would replace it; RENAME_NOREPLACE refuses).
        let skills_empty = home.join("case-empty/skills");
        let err_empty = install_for_with_publish("claude", &assets, &skills_empty, &home, &mut |src, dst| {
            if dst.file_name().and_then(|n| n.to_str()) == Some("ui-ux-pro-max") {
                std::fs::create_dir(dst).unwrap();
            }
            publish_dir_noreplace(src, dst)
        })
        .unwrap_err();
        assert!(err_empty.contains("Destination already exists"), "unexpected err: {err_empty}");
        assert!(skills_empty.join("ui-ux-pro-max").is_dir());
        assert!(!skills_empty.join("ui-ux-pro-max/SKILL.md").exists());
        assert_no_staging_leftovers(&skills_empty);

        // Case 3: companion `brand` appears concurrently right before publish (after `alpha` published).
        let skills_comp = home.join("case-comp/skills");
        let err_comp = install_for_with_publish("claude", &assets, &skills_comp, &home, &mut |src, dst| {
            if dst.file_name().and_then(|n| n.to_str()) == Some("brand") {
                write_file_exclusive(&dst.join("SKILL.md"), b"USER-BRAND-SENTINEL").unwrap();
            }
            publish_dir_noreplace(src, dst)
        })
        .unwrap_err();
        assert!(err_comp.contains("Destination already exists"), "unexpected err: {err_comp}");
        assert_eq!(
            std::fs::read(skills_comp.join("brand/SKILL.md")).unwrap(),
            b"USER-BRAND-SENTINEL"
        );
        assert!(!skills_comp.join("alpha").exists());
        assert!(!skills_comp.join("ui-ux-pro-max").exists());
        assert_no_staging_leftovers(&skills_comp);

        // Retry skips existing `brand` (preserving its bytes) and installs `alpha` + full `ui-ux-pro-max`.
        let res_comp = install_for("claude", &assets, &skills_comp, &home).expect("retry should succeed");
        assert_eq!(res_comp["installed"], true);
        assert_eq!(res_comp["companions"], json!(["alpha"]));
        assert_eq!(
            std::fs::read(skills_comp.join("brand/SKILL.md")).unwrap(),
            b"USER-BRAND-SENTINEL"
        );
        assert_eq!(
            std::fs::read_to_string(skills_comp.join("alpha/SKILL.md")).unwrap(),
            "# Alpha\n"
        );
        assert!(skills_comp.join("ui-ux-pro-max/SKILL.md").is_file());
        assert_eq!(
            std::fs::read_to_string(skills_comp.join("ui-ux-pro-max/data/styles.csv")).unwrap(),
            "name\nminimal\n"
        );
        assert_eq!(
            std::fs::read_to_string(skills_comp.join("ui-ux-pro-max/scripts/search.py")).unwrap(),
            "print('ok')\n"
        );
        assert_no_staging_leftovers(&skills_comp);

        // Case 4: dest-volume copy path with destination appearing mid-copy preserves existing bytes.
        let src_dir = dir.path().join("src-race");
        write_file_exclusive(&src_dir.join("SKILL.md"), b"NEW-BYTES").unwrap();
        let race_parent = dir.path().join("race-parent");
        std::fs::create_dir_all(&race_parent).unwrap();
        let race_dst = race_parent.join("ui-ux-pro-max");
        let err_race = publish_via_dest_volume_copy_with(
            &src_dir,
            &race_dst,
            &mut |_| {
                if !race_dst.exists() {
                    write_file_exclusive(&race_dst.join("SKILL.md"), b"CONCURRENT-SENTINEL")
                        .unwrap();
                }
                Ok(())
            },
            &mut rename_noreplace,
        )
        .unwrap_err();
        assert!(err_race.contains("Destination already exists"), "unexpected err: {err_race}");
        assert_eq!(
            std::fs::read(race_dst.join("SKILL.md")).unwrap(),
            b"CONCURRENT-SENTINEL"
        );
        assert_no_staging_leftovers(&race_parent);

        // Case 5: copy_dir_exclusive_with_hook never overwrites or removes an existing destination.
        let err_direct =
            copy_dir_exclusive_with_hook(&src_dir, &race_dst, &mut |_| Ok(())).unwrap_err();
        assert!(err_direct.contains("Destination already exists"));
        assert_eq!(
            std::fs::read(race_dst.join("SKILL.md")).unwrap(),
            b"CONCURRENT-SENTINEL"
        );
    }

    #[test]
    fn two_independent_installers_serialize_across_barrier_before_main() {
        use std::sync::mpsc;
        use std::time::Duration;

        // Subcase A: Installer A publishes companions and pauses at a barrier before main.
        // Independent installer B must block on the per-destination lock rather than skipping A's
        // companions and racing ahead to publish main. Once A publishes main, B observes the
        // complete install (`installed: false`) and every requested file survives intact.
        {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            let skills_dir = home.join(".claude/skills");
            let assets = sample_assets();

            let (at_main_tx, at_main_rx) = mpsc::channel::<()>();
            let (release_main_tx, release_main_rx) = mpsc::channel::<()>();

            let assets_a = assets.clone();
            let skills_a = skills_dir.clone();
            let home_a = home.clone();
            let handle_a = std::thread::spawn(move || {
                install_for_with_publish("claude", &assets_a, &skills_a, &home_a, &mut |src, dst| {
                    if dst.file_name().and_then(|n| n.to_str()) == Some("ui-ux-pro-max") {
                        // Companions are published; pause before main so installer B arrives here.
                        assert!(skills_a.join("alpha/SKILL.md").is_file());
                        assert!(skills_a.join("brand/SKILL.md").is_file());
                        at_main_tx.send(()).unwrap();
                        release_main_rx.recv().unwrap();
                    }
                    publish_dir_noreplace(src, dst)
                })
            });

            at_main_rx.recv_timeout(Duration::from_secs(5)).unwrap();

            let (b_done_tx, b_done_rx) = mpsc::channel();
            let assets_b = assets.clone();
            let skills_b = skills_dir.clone();
            let home_b = home.clone();
            let handle_b = std::thread::spawn(move || {
                let res = install_for("claude", &assets_b, &skills_b, &home_b);
                let _ = b_done_tx.send(());
                res
            });

            // B must wait behind A's destination lock while A is paused before main.
            assert!(
                b_done_rx.recv_timeout(Duration::from_millis(80)).is_err(),
                "installer B entered install_for while installer A held the destination lock"
            );

            release_main_tx.send(()).unwrap();
            let res_a = handle_a.join().unwrap().expect("installer A should succeed");
            let res_b = handle_b.join().unwrap().expect("installer B should observe completed install");
            assert_eq!(res_a["installed"], true);
            assert_eq!(res_a["companions"], json!(["alpha", "brand"]));
            assert_eq!(res_b["installed"], false);
            assert_eq!(res_b["companions"], json!([]));
            assert_all_requested_files(&skills_dir);
            assert_no_staging_leftovers(&skills_dir);
        }

        // Subcase B: Installer A publishes companions, pauses before main, then fails on main and
        // rolls back companions while B is waiting. Because rollback finishes before the lock is
        // released, B observes a clean state and installs both companions + main completely.
        {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            let skills_dir = home.join(".claude/skills");
            let assets = sample_assets();

            let (at_main_tx, at_main_rx) = mpsc::channel::<()>();
            let (release_main_tx, release_main_rx) = mpsc::channel::<()>();

            let assets_a = assets.clone();
            let skills_a = skills_dir.clone();
            let home_a = home.clone();
            let handle_a = std::thread::spawn(move || {
                install_for_with_publish("claude", &assets_a, &skills_a, &home_a, &mut |src, dst| {
                    if dst.file_name().and_then(|n| n.to_str()) == Some("ui-ux-pro-max") {
                        assert!(skills_a.join("alpha/SKILL.md").is_file());
                        assert!(skills_a.join("brand/SKILL.md").is_file());
                        at_main_tx.send(()).unwrap();
                        release_main_rx.recv().unwrap();
                        return Err("simulated main failure after companions".into());
                    }
                    publish_dir_noreplace(src, dst)
                })
            });

            at_main_rx.recv_timeout(Duration::from_secs(5)).unwrap();

            let (b_done_tx, b_done_rx) = mpsc::channel();
            let assets_b = assets.clone();
            let skills_b = skills_dir.clone();
            let home_b = home.clone();
            let handle_b = std::thread::spawn(move || {
                let res = install_for("claude", &assets_b, &skills_b, &home_b);
                let _ = b_done_tx.send(());
                res
            });

            assert!(
                b_done_rx.recv_timeout(Duration::from_millis(80)).is_err(),
                "installer B must wait until A finishes rollback"
            );

            release_main_tx.send(()).unwrap();
            let err_a = handle_a.join().unwrap().unwrap_err();
            assert!(err_a.contains("simulated main failure"));
            let res_b = handle_b.join().unwrap().expect("installer B should install cleanly after A's rollback");
            assert_eq!(res_b["installed"], true);
            assert_eq!(res_b["companions"], json!(["alpha", "brand"]));
            assert_all_requested_files(&skills_dir);
            assert_no_staging_leftovers(&skills_dir);
        }
    }

    #[test]
    fn unsupported_atomic_rename_fails_without_exposing_destination_and_retry_installs_all() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let skills_dir = home.join(".claude/skills");
        let assets = sample_assets();

        // Direct publish on a filesystem lacking RENAME_NOREPLACE fails BEFORE creating `to`.
        let src = dir.path().join("staged-unsupported");
        write_file_exclusive(&src.join("SKILL.md"), b"content").unwrap();
        let dst = dir.path().join("dst-unsupported");
        let err_direct =
            publish_dir_noreplace_with(&src, &dst, &mut |_, _| Err(RenameError::Unsupported))
                .unwrap_err();
        assert!(err_direct.contains("cannot publish"), "unexpected err: {err_direct}");
        assert!(
            std::fs::symlink_metadata(&dst).is_err(),
            "unsupported atomic rename must never create or expose final destination"
        );

        // EXDEV copy path on a filesystem lacking RENAME_NOREPLACE also fails BEFORE exposing `to`
        // and cleans up its sibling staging dir.
        let copy_parent = dir.path().join("exdev-unsupported");
        std::fs::create_dir_all(&copy_parent).unwrap();
        let copy_dst = copy_parent.join("ui-ux-pro-max");
        let err_exdev = publish_via_dest_volume_copy_with(
            &src,
            &copy_dst,
            &mut |_| Ok(()),
            &mut |_, _| Err(RenameError::Unsupported),
        )
        .unwrap_err();
        assert!(err_exdev.contains("cannot publish"), "unexpected err: {err_exdev}");
        assert!(std::fs::symlink_metadata(&copy_dst).is_err());
        assert_no_staging_leftovers(&copy_parent);

        // Full install hitting Unsupported on main rolls back companions without exposing main,
        // and retry succeeds installing every requested file.
        let err_install = install_for_with_publish("claude", &assets, &skills_dir, &home, &mut |s, d| {
            if d.file_name().and_then(|n| n.to_str()) == Some("ui-ux-pro-max") {
                publish_dir_noreplace_with(s, d, &mut |_, _| Err(RenameError::Unsupported))
            } else {
                publish_dir_noreplace(s, d)
            }
        })
        .unwrap_err();
        assert!(err_install.contains("cannot publish"));
        assert!(std::fs::symlink_metadata(skills_dir.join("ui-ux-pro-max")).is_err());
        assert!(std::fs::symlink_metadata(skills_dir.join("alpha")).is_err());
        assert!(std::fs::symlink_metadata(skills_dir.join("brand")).is_err());
        assert_no_staging_leftovers(&skills_dir);

        let res = install_for("claude", &assets, &skills_dir, &home).expect("retry should succeed");
        assert_eq!(res["installed"], true);
        assert_eq!(res["companions"], json!(["alpha", "brand"]));
        assert_all_requested_files(&skills_dir);
        assert_no_staging_leftovers(&skills_dir);
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn rename_noreplace_moves_absent_target_and_refuses_existing_entries() {
        let dir = tempfile::tempdir().unwrap();

        // Moving into an absent destination succeeds and preserves contents.
        let src_ok = dir.path().join("src-ok");
        write_file_exclusive(&src_ok.join("SKILL.md"), b"FRESH").unwrap();
        let dst_ok = dir.path().join("dst-ok");
        rename_noreplace(&src_ok, &dst_ok).expect("rename into absent destination must succeed");
        assert!(!src_ok.exists());
        assert_eq!(std::fs::read(dst_ok.join("SKILL.md")).unwrap(), b"FRESH");

        // Refuses replacing an existing regular file without clobbering it.
        let src_file = dir.path().join("src-file");
        write_file_exclusive(&src_file.join("SKILL.md"), b"NEW").unwrap();
        let dst_file = dir.path().join("dst-file");
        write_file_exclusive(&dst_file, b"KEEP-FILE").unwrap();
        assert_eq!(rename_noreplace(&src_file, &dst_file), Err(RenameError::AlreadyExists));
        assert!(src_file.join("SKILL.md").is_file());
        assert_eq!(std::fs::read(&dst_file).unwrap(), b"KEEP-FILE");

        // Refuses replacing an existing empty directory (plain rename(2) would overwrite it).
        let src_empty = dir.path().join("src-empty");
        write_file_exclusive(&src_empty.join("SKILL.md"), b"NEW").unwrap();
        let dst_empty = dir.path().join("dst-empty");
        std::fs::create_dir(&dst_empty).unwrap();
        assert_eq!(rename_noreplace(&src_empty, &dst_empty), Err(RenameError::AlreadyExists));
        assert!(src_empty.join("SKILL.md").is_file());
        assert!(dst_empty.is_dir() && !dst_empty.join("SKILL.md").exists());

        // Refuses replacing an existing non-empty directory.
        let src_nonempty = dir.path().join("src-nonempty");
        write_file_exclusive(&src_nonempty.join("SKILL.md"), b"NEW").unwrap();
        let dst_nonempty = dir.path().join("dst-nonempty");
        write_file_exclusive(&dst_nonempty.join("SKILL.md"), b"KEEP-DIR").unwrap();
        assert_eq!(rename_noreplace(&src_nonempty, &dst_nonempty), Err(RenameError::AlreadyExists));
        assert_eq!(std::fs::read(dst_nonempty.join("SKILL.md")).unwrap(), b"KEEP-DIR");

        // Refuses replacing an existing dangling symlink without following or overwriting it.
        #[cfg(unix)]
        {
            let src_link = dir.path().join("src-link");
            write_file_exclusive(&src_link.join("SKILL.md"), b"NEW").unwrap();
            let dst_link = dir.path().join("dst-link");
            std::os::unix::fs::symlink(dir.path().join("dangling-target"), &dst_link).unwrap();
            assert_eq!(rename_noreplace(&src_link, &dst_link), Err(RenameError::AlreadyExists));
            assert!(std::fs::symlink_metadata(&dst_link).unwrap().file_type().is_symlink());
            assert!(src_link.join("SKILL.md").is_file());
        }

        // Missing source maps to Other rather than AlreadyExists or Unsupported.
        let missing_src = dir.path().join("does-not-exist");
        let missing_dst = dir.path().join("never-created");
        assert!(matches!(rename_noreplace(&missing_src, &missing_dst), Err(RenameError::Other(_))));
        assert!(std::fs::symlink_metadata(&missing_dst).is_err());
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    #[test]
    fn rename_noreplace_returns_unsupported_on_fallback_targets() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src-fallback");
        write_file_exclusive(&src.join("SKILL.md"), b"FRESH").unwrap();
        let dst = dir.path().join("dst-fallback");
        assert_eq!(rename_noreplace(&src, &dst), Err(RenameError::Unsupported));
        assert!(src.join("SKILL.md").is_file());
        assert!(std::fs::symlink_metadata(&dst).is_err());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn posix_rename_errno_mapping_matches_semantics() {
        use rustix::io::Errno;
        assert_eq!(map_posix_rename_errno(Errno::EXIST), RenameError::AlreadyExists);
        assert_eq!(map_posix_rename_errno(Errno::NOTEMPTY), RenameError::AlreadyExists);
        assert_eq!(map_posix_rename_errno(Errno::XDEV), RenameError::Exdev);
        assert_eq!(map_posix_rename_errno(Errno::INVAL), RenameError::Unsupported);
        assert_eq!(map_posix_rename_errno(Errno::NOSYS), RenameError::Unsupported);
        assert_eq!(map_posix_rename_errno(Errno::OPNOTSUPP), RenameError::Unsupported);
        #[cfg(target_os = "macos")]
        assert_eq!(map_posix_rename_errno(Errno::NOTSUP), RenameError::Unsupported);
        assert!(matches!(map_posix_rename_errno(Errno::NOENT), RenameError::Other(_)));
        assert!(matches!(map_posix_rename_errno(Errno::ACCESS), RenameError::Other(_)));
    }
}
