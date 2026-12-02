//! Which folders the PPM Assistant must not register as a project (or move one to), and the stores it never reads unasked.
//! Registering a folder is what lets the Assistant read inside it without asking, so a folder that would put any of these
//! inside a project is refused before anyone is asked: the user can still add it themselves in PPM. Reference:
//! `project-folder-refusal.ts` + `assistant/assistant-private-paths.ts` (pin `b22b8718`); Linux only, like the server.
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
};

/// Under the home folder, relative to it: where common tools keep logins and keys.
const HOME_CREDENTIAL_STORES: [&str; 17] = [
    ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker/config.json", ".npmrc", ".pypirc", ".netrc", "_netrc", ".git-credentials", ".config/git/credentials",
    ".config/gcloud", ".config/gh", ".claude.json", ".claude/.credentials.json", ".codex/auth.json",
];

/// Where things are on this machine, so a test can name a scratch home.
#[derive(Clone, Debug)]
pub(crate) struct Places {
    pub home: PathBuf,
    /// PPM's own data folder.
    pub ppm_dir: PathBuf,
    /// Every folder holding database snapshots.
    pub backups: Vec<PathBuf>,
    /// Environment variables visible to the checked tool or shell (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
    /// `XDG_CONFIG_HOME`, `GNUPGHOME`, `RIPGREP_CONFIG_PATH`, `GREP_OPTIONS`, `GIT_*`, …).
    pub env: HashMap<String, String>,
}
impl Places {
    pub(crate) fn live(ppm_dir: &Path) -> Self {
        let home = PathBuf::from(
            std::env::var_os("HOME")
                .or_else(|| cfg!(windows).then(|| std::env::var_os("USERPROFILE")).flatten())
                .unwrap_or_default(),
        );
        let env = ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "XDG_CONFIG_HOME", "GNUPGHOME"].into_iter().filter_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()).map(|v| (k.to_owned(), v))).collect();
        Self { backups: vec![home.join(".ppm-backups"), home.join(".ppm-rs-backups"), ppm_dir.join("backups")], home, ppm_dir: ppm_dir.to_owned(), env }
    }

    /// Live places carrying the full inherited environment (minus `RIPGREP_CONFIG_PATH` when the child
    /// CLI was spawned without it, matching TS `assistantContext`'s `cliEnv`).
    pub(crate) fn live_for_cli(ppm_dir: &Path, strip_ripgrep: bool) -> Self {
        let home = PathBuf::from(
            std::env::var_os("HOME")
                .or_else(|| cfg!(windows).then(|| std::env::var_os("USERPROFILE")).flatten())
                .unwrap_or_default(),
        );
        let mut env: HashMap<String, String> = std::env::vars().filter(|(_, v)| !v.is_empty()).collect();
        if strip_ripgrep {
            env.remove("RIPGREP_CONFIG_PATH");
        }
        Self { backups: vec![home.join(".ppm-backups"), home.join(".ppm-rs-backups"), ppm_dir.join("backups")], home, ppm_dir: ppm_dir.to_owned(), env }
    }
}

/// `resolve()`: the path made lexical (no `.` or `..`), absolute against the working directory.
pub(crate) fn resolve(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() { path.to_owned() } else { std::env::current_dir().unwrap_or_default().join(path) };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `child` is `parent` or somewhere inside it.
pub(crate) fn is_inside(child: &Path, parent: &Path) -> bool {
    crate::storage::platform_win::path_starts_with(&resolve(child), &resolve(parent))
}

/// Whether `target` exists as a filesystem entry (including a dangling symlink).
pub(crate) fn entry_exists(target: &Path) -> bool {
    target.symlink_metadata().is_ok()
}

/// Realpath of the path, or of its nearest existing ancestor with the missing tail re-appended.
/// Returns `None` when nothing along the chain resolves or when an existing entry cannot be
/// canonicalized (e.g. a dangling symlink — fail-closed, matching `tool-path-scope.ts:canonicalPath`).
pub(crate) fn canonical_path(target: &Path) -> Option<PathBuf> {
    let mut current = resolve(target);
    let mut tail: Vec<std::ffi::OsString> = vec![];
    loop {
        if let Ok(real) = current.canonicalize() {
            return Some(tail.iter().rev().fold(real, |acc, part| acc.join(part)));
        }
        // Something is there but cannot be resolved — typically a dangling symlink, which a
        // Write or Read would follow to wherever it points. Only a truly absent entry may fall
        // back to its parent.
        if entry_exists(&current) {
            return None;
        }
        let parent = current.parent()?.to_owned();
        if parent == current {
            return None;
        }
        let name = current.file_name()?.to_owned();
        tail.push(name);
        current = parent;
    }
}

/// The path resolved through symlinks; a path that does not exist yet through its deepest existing ancestor, which is what
/// makes a symlinked parent visible.
pub(crate) fn real_or_self(target: &Path) -> PathBuf {
    let mut current = target.to_owned();
    let mut tail: Vec<std::ffi::OsString> = vec![];
    loop {
        if let Ok(real) = current.canonicalize() {
            return tail.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (current.parent().map(Path::to_owned), current.file_name().map(|n| n.to_owned())) {
            (Some(parent), Some(name)) => {
                tail.push(name);
                current = parent;
            }
            _ => return target.to_owned(),
        }
    }
}

/// A path as configured and as the filesystem has it: a path is judged by its real location, which never spells a root
/// through a symlink.
fn spellings(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = vec![];
    for path in paths {
        for p in [path.clone(), real_or_self(&path)] {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Every fixed private root, each in both spellings. Read per call: a store created later may be a link.
pub(crate) fn private_roots(places: &Places) -> Vec<PathBuf> {
    let home = &places.home;
    let env = |k: &str| places.env.get(k).map(PathBuf::from);
    let mut roots = vec![places.ppm_dir.clone(), places.ppm_dir.join("codex-accounts"), home.join(".cloudflared")];
    roots.extend(places.backups.iter().cloned());
    roots.extend(HOME_CREDENTIAL_STORES.iter().map(|e| home.join(e)));
    if let Some(d) = env("CLAUDE_CONFIG_DIR") {
        roots.extend([d.join(".credentials.json"), d.join(".claude.json")]);
    }
    if let Some(d) = env("CODEX_HOME") {
        roots.push(d.join("auth.json"));
    }
    if let Some(d) = env("XDG_CONFIG_HOME") {
        roots.extend([d.join("gcloud"), d.join("gh"), d.join("git/credentials")]);
    }
    if let Some(d) = env("GNUPGHOME") {
        roots.push(d);
    }
    roots.extend(["/proc", "/sys", "/dev"].map(PathBuf::from));
    spellings(roots.iter().map(|r| resolve(r)))
}

/// Where applications keep their own state under a home folder: every dot-entry and macOS's `Library`. Too many tools keep
/// logins in these for a list of known stores to cover.
pub(crate) fn is_home_state_entry(name: &str) -> bool {
    name.starts_with('.') || name == "Library"
}

/// The first folder name below `home` on the way to `abs`, or None when `abs` is not below it.
fn first_segment_below(abs: &Path, home: &Path) -> Option<String> {
    let rel = resolve(abs).strip_prefix(resolve(home)).ok()?.to_owned();
    rel.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned())
}

/// Whether `abs` is the PPM folder, `~/.cloudflared` or a snapshot folder, or inside one (each in both spellings).
fn is_credential_path(abs: &Path, places: &Places) -> bool {
    let roots = spellings([places.ppm_dir.clone(), places.home.join(".cloudflared")].into_iter().chain(places.backups.iter().cloned()));
    roots.iter().any(|root| is_inside(abs, root))
}

/// `isAssistantPrivatePath`: whether `path` (already resolved through links) lies in a private root, or in the home
/// folder's application-state area while every registered project holding it is the home folder or one of its ancestors
/// (a project registered inside `~/.config/nvim` holds its own tree as any project does).
pub(crate) fn is_private_path(path: &Path, places: &Places, project_roots: &[PathBuf]) -> bool {
    if private_roots(places).iter().any(|root| is_inside(path, root)) {
        return true;
    }
    let homes = spellings([places.home.clone()]);
    let roots = spellings(project_roots.iter().map(|r| resolve(r)));
    for home in &homes {
        if !first_segment_below(path, home).is_some_and(|f| is_home_state_entry(&f)) {
            continue;
        }
        let holders: Vec<&PathBuf> = roots.iter().filter(|root| is_inside(path, root)).collect();
        return !holders.is_empty() && holders.iter().all(|root| homes.iter().any(|h| is_inside(h, root)));
    }
    false
}

/// A private root lying inside the folder `dir` — what a recursive search from `dir` would walk
/// into — or None. A folder holding the home folder holds its application-state area too.
/// Matches `assistant-private-paths.ts:privateRootWithin`.
pub(crate) fn private_root_within(dir: &Path, places: &Places) -> Option<PathBuf> {
    if let Some(root) = private_roots(places).into_iter().find(|root| is_inside(root, dir)) {
        return Some(root);
    }
    spellings([resolve(&places.home)]).into_iter().find(|home| is_inside(home, dir))
}

/// Why an AI must not register (or move a project to) the folder `abs`, or None when it may ask to. Stricter than the
/// reference, which judges the spelling it was given: a link to `~/.ssh` is judged by where it points too, since the
/// project would then hold that store and be read unasked.
pub(crate) fn folder_refusal(abs: &Path, places: &Places) -> Option<String> {
    refusal_of(abs, places).or_else(|| {
        let real = real_or_self(abs);
        (real != abs).then(|| refusal_of(&real, places)).flatten().map(|why| format!("{} is a link, and {why}", abs.display()))
    })
}

fn refusal_of(abs: &Path, places: &Places) -> Option<String> {
    let shown = abs.display();
    if abs.parent().is_none() {
        return Some(format!("{shown} is a whole drive."));
    }
    if is_inside(&places.home, abs) {
        return Some(format!("{shown} holds your whole home folder."));
    }
    if is_inside(&places.ppm_dir, abs) || is_inside(abs, &places.ppm_dir) || is_credential_path(abs, places) {
        return Some(format!("{shown} holds PPM's own data and credentials."));
    }
    if let Some(first) = first_segment_below(abs, &places.home).filter(|f| is_home_state_entry(f)) {
        return Some(format!("{shown} is inside {first} in your home folder, where applications keep their own data and logins."));
    }
    private_roots(places).into_iter().find(|root| is_inside(abs, root) || is_inside(root, abs)).map(|root| {
        format!("{shown} {} {}, which keeps logins or keys.", if is_inside(abs, &root) { "is inside" } else { "holds" }, root.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(home: &Path) -> Places {
        Places { home: home.to_owned(), ppm_dir: home.join(".ppm-test"), backups: vec![home.join(".ppm-backups")], env: HashMap::new() }
    }
    fn refusal(abs: &Path, p: &Places) -> String {
        folder_refusal(abs, p).unwrap_or_default()
    }

    #[test]
    fn a_drive_the_home_folder_and_what_holds_it_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let p = places(&home);
        assert_eq!(refusal(Path::new("/"), &p), "/ is a whole drive.");
        assert!(refusal(&home, &p).ends_with("holds your whole home folder."));
        assert!(refusal(tmp.path(), &p).ends_with("holds your whole home folder."));
        assert_eq!(folder_refusal(&home.join("work/app"), &p), None);
        assert_eq!(folder_refusal(&home.join("work"), &p), None);
    }

    #[test]
    fn ppms_own_folder_and_the_cloudflare_login_and_backups_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_owned();
        let p = places(&home);
        for dir in [home.join(".ppm-test"), home.join(".ppm-test/uploads"), home.join(".cloudflared"), home.join(".ppm-backups/x")] {
            assert!(refusal(&dir, &p).ends_with("holds PPM's own data and credentials."), "{}", dir.display());
        }
    }

    #[test]
    fn a_home_state_entry_and_a_credential_store_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_owned();
        let p = places(&home);
        for (dir, entry) in [(".config/nvim", ".config"), (".mozilla", ".mozilla"), ("Library/Keychains", "Library"), (".local/share/x", ".local")] {
            let got = refusal(&home.join(dir), &p);
            assert!(got.ends_with(&format!("is inside {entry} in your home folder, where applications keep their own data and logins.")), "{dir}: {got}");
        }
        // A store under a folder that is not a state entry is still private, and one that holds it is refused.
        let mut q = places(&home);
        q.env.insert("GNUPGHOME".into(), home.join("keys/gnupg").to_string_lossy().into_owned());
        assert!(refusal(&home.join("keys/gnupg/x"), &q).contains("is inside"));
        assert!(refusal(&home.join("keys"), &q).contains("holds"));
        assert_eq!(folder_refusal(&home.join("keys2"), &q), None);
        q.env.insert("XDG_CONFIG_HOME".into(), home.join("xdg").to_string_lossy().into_owned());
        assert!(refusal(&home.join("xdg/gh"), &q).contains("keeps logins or keys"));
        assert!(refusal(Path::new("/proc/self"), &q).contains("is inside /proc"));
        assert!(refusal(Path::new("/dev"), &q).contains("is inside /dev"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_a_private_folder_is_judged_by_where_it_points() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".aws")).unwrap();
        std::fs::create_dir_all(home.join("work")).unwrap();
        std::os::unix::fs::symlink(home.join(".aws"), home.join("work/link")).unwrap();
        let p = places(&home);
        // The configured spelling of the root is the link's target; the folder asked about is only a path through the link.
        assert!(!is_inside(&home.join("work/link"), &home.join(".aws")));
        let roots = private_roots(&p);
        let real = real_or_self(&home.join("work/link"));
        assert!(roots.iter().any(|r| is_inside(&real, r)));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_private_folder_or_home_is_refused_as_what_it_points_to() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap().join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join("work/app")).unwrap();
        std::os::unix::fs::symlink(home.join(".ssh"), home.join("work/keys")).unwrap();
        std::os::unix::fs::symlink(&home, home.join("work/me")).unwrap();
        std::os::unix::fs::symlink(home.join("work/app"), home.join("work/fine")).unwrap();
        let p = places(&home);
        let keys = refusal(&home.join("work/keys"), &p);
        assert!(keys.starts_with(&format!("{} is a link, and ", home.join("work/keys").display())) && keys.contains("is inside .ssh in your home folder"), "{keys}");
        // A link that holds or is the home folder is refused through the link too.
        assert!(folder_refusal(&home.join("work/me"), &p).is_some());
        assert_eq!(folder_refusal(&home.join("work/fine"), &p), None);
        assert_eq!(folder_refusal(&home.join("work/app"), &p), None);
    }

    #[test]
    fn lexical_paths_do_not_escape_with_dots() {
        assert_eq!(resolve(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
        assert!(is_inside(Path::new("/a/b/../b/c"), Path::new("/a/b")));
        assert!(!is_inside(Path::new("/a/bc"), Path::new("/a/b")));
        assert!(!is_inside(Path::new("/a/b/../x"), Path::new("/a/b")));
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_path_resolves_through_its_existing_parent() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("real")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("real"), tmp.path().join("link")).unwrap();
        let got = real_or_self(&tmp.path().join("link/not/yet"));
        assert_eq!(got, tmp.path().canonicalize().unwrap().join("real/not/yet"));
    }

    #[cfg(unix)]
    #[test]
    fn canonical_path_fails_closed_on_dangling_symlinks_and_resolves_missing_tails() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("live")).unwrap();
        std::os::unix::fs::symlink(root.join("nowhere/secret"), root.join("dangling")).unwrap();
        assert_eq!(canonical_path(&root.join("live/new/file.txt")), Some(root.join("real/new/file.txt")));
        assert_eq!(canonical_path(&root.join("dangling")), None);
        assert_eq!(canonical_path(&root.join("dangling/sub")), None);
    }

    #[test]
    fn private_root_within_catches_home_and_fixed_private_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        let work = home.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let p = places(&home);
        assert!(private_root_within(&home, &p).is_some());
        assert!(private_root_within(&root, &p).is_some());
        assert_eq!(private_root_within(&work, &p), None);
    }
}
