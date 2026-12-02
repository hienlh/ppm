//! The file a tab opens for the `path` an agent passed (`resolveTabTarget` of `tab-target.ts`, file case): a file inside the
//! project is named relative to it, the way the explorer names it, so a tab the user already has open is the one reused; any
//! other file by its absolute path. The rules are the editor's own read rules: the PPM folder, `~/.cloudflared` and the
//! snapshot folder are refused, so the agent hears why instead of the user seeing a tab that cannot load.
use super::project_scope::Listed;
use crate::protected::Protected;
use serde_json::Value;
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

const MAX_PATH_UNITS: usize = 4096;

/// A folder as configured and as the filesystem spells it: a real path never spells a root through a link.
fn spellings(root: &Path) -> Vec<PathBuf> {
    let mut all = vec![root.to_path_buf()];
    if let Ok(real) = std::fs::canonicalize(root) {
        if real != root {
            all.push(real);
        }
    }
    all
}

/// Which places the editor's reads refuse (`assertNotPpmDir`), spelled once.
pub(crate) struct Rules {
    ppm: Vec<PathBuf>,
    cloudflared: Vec<PathBuf>,
    backups: Vec<PathBuf>,
    /// Chat uploads and Codex's generated pictures lift the PPM-folder refusal, and only that one.
    uploads: Vec<PathBuf>,
    codex_homes: Vec<PathBuf>,
    guard: Option<Arc<Protected>>,
}

impl Rules {
    pub(crate) fn new(ppm_dir: &Path, user_home: &Path, guard: Option<Arc<Protected>>) -> Self {
        let ppm = spellings(ppm_dir);
        // Spelled from the PPM folder's own spellings, never from the real path of the folder itself: a link put in the
        // place of `uploads` must not carry the exception to where it points.
        let under = |sub: &str| ppm.iter().map(|p| p.join(sub)).collect::<Vec<_>>();
        Self {
            uploads: under("uploads"),
            codex_homes: [under("codex-accounts"), under("assistant/codex-homes")].concat(),
            cloudflared: spellings(&user_home.join(".cloudflared")),
            backups: [spellings(&user_home.join(".ppm-backups")), spellings(&user_home.join(".ppm-rs-backups"))].concat(),
            ppm,
            guard,
        }
    }

    fn inside(path: &Path, roots: &[PathBuf]) -> bool {
        roots
            .iter()
            .any(|r| crate::storage::platform_win::path_starts_with(path, r))
    }

    /// `<codex home>/<account>/generated_images/<at least one more segment>`
    fn generated_image(&self, path: &Path) -> bool {
        self.codex_homes.iter().any(|root| {
            crate::storage::platform_win::path_strip_prefix_components(path, root).is_some_and(
                |parts| {
                    parts.len() >= 3
                        && if cfg!(windows) {
                            parts[1].eq_ignore_ascii_case("generated_images")
                        } else {
                            parts[1] == "generated_images"
                        }
                },
            )
        })
    }

    fn denied(&self, path: &Path) -> bool {
        let excepted = Self::inside(path, &self.uploads) || self.generated_image(path);
        Self::inside(path, &self.cloudflared) || Self::inside(path, &self.backups) || (Self::inside(path, &self.ppm) && !excepted)
    }

    /// Why the read rules refuse `absolute` (checked as given, then at the real path), or `None`.
    pub(crate) fn refusal(&self, absolute: &Path, real: &Path) -> Option<String> {
        (self.denied(absolute) || self.denied(real)).then(|| format!("PPM does not open {}: it is in a folder PPM keeps private.", absolute.display()))
    }
}

/// `node:path.resolve`: join onto `base` when relative, fold `.` and `..` lexically.
fn normalise(base: &Path, raw: &str) -> PathBuf {
    let joined = if Path::new(raw).is_absolute() { PathBuf::from(raw) } else { base.join(raw) };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `resolvePath`: only a bare `~` or `~/` expands; `~foo` is a relative name.
fn resolve_path(raw: &str, user_home: &Path) -> PathBuf {
    if raw == "~" {
        return user_home.to_path_buf();
    }
    match raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        Some(rest) => normalise(user_home, rest),
        None => normalise(&std::env::current_dir().unwrap_or_default(), raw),
    }
}

fn relative(root: &Path, path: &Path) -> String {
    crate::storage::platform_win::path_strip_prefix_components(path, root)
        .map(|parts| parts.join("/"))
        .unwrap_or_else(|| {
            path.components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        })
}

/// The file the tab opens: its path (relative to the project when inside it) and the project that owns it. `Err` is worded
/// for the agent and names `` `path` ``.
pub(crate) fn resolve_file(rules: &Rules, user_home: &Path, project: &Listed, input: &Value) -> Result<(String, Option<String>), String> {
    resolve_target(rules, user_home, Some(project), input, None).map(|t| (t.file_path, t.project_name))
}

/// What a tab tool opens: `file_path` is what the device names the file by, `display` what the result names it back as.
pub(crate) struct Target {
    pub(crate) file_path: String,
    pub(crate) project_name: Option<String>,
    pub(crate) display: String,
    pub(crate) html: bool,
    /// A folder, which `open_file` opens in the file browser; `file_path` is then absolute.
    pub(crate) folder: bool,
}

/// What a folder is held to: no store of logins or keys (the Assistant's `ui_open_file_browser` rule).
pub(crate) struct FolderScope {
    pub(crate) places: super::private_paths::Places,
    pub(crate) project_roots: Vec<PathBuf>,
}

/// `resolveTabTarget`: `folders` is `Some` when a folder is a target too (`open_file`); otherwise one is refused. `project` is
/// `None` for a chat with no project folder, which can only name absolute paths.
pub(crate) fn resolve_target(rules: &Rules, user_home: &Path, project: Option<&Listed>, input: &Value, folders: Option<&FolderScope>) -> Result<Target, String> {
    let Some(text) = input.as_str().filter(|s| !crate::database::js_trim(s).is_empty()) else {
        return Err("`path` is required: the file to open.".into());
    };
    if text.encode_utf16().count() > MAX_PATH_UNITS || text.contains('\0') {
        return Err("`path` is not a valid file path.".into());
    }
    let raw = crate::database::js_trim(text);
    let absolute = if Path::new(raw).is_absolute() || raw.starts_with('/') || raw.starts_with('~') {
        resolve_path(raw, user_home)
    } else if let Some(project) = project {
        normalise(Path::new(&project.path), raw)
    } else {
        return Err("This chat has no project folder, so `path` must be absolute.".into());
    };
    // As given first, before anything reaches the disk.
    if let Some(early) = rules.refusal(&absolute, &absolute) {
        return Err(early);
    }
    let Ok(real) = std::fs::canonicalize(&absolute) else {
        return Err(format!("There is no file at {}. Write the file first, then call again.", absolute.display()));
    };
    let Ok(meta) = std::fs::metadata(&real) else {
        return Err(format!("{} could not be read.", absolute.display()));
    };
    let folder = meta.is_dir();
    if !folder && !meta.is_file() {
        return Err(format!("{} is not a file or a folder.", absolute.display()));
    }
    if folder && folders.is_none() {
        return Err(format!("{} is a folder, not a file.", absolute.display()));
    }
    if let Some(late) = rules.refusal(&absolute, &real) {
        return Err(late);
    }
    let root = project.map(|p| normalise(Path::new("/"), &p.path));
    if let (true, Some(scope)) = (folder, folders) {
        use super::private_paths::is_private_path;
        if is_private_path(&absolute, &scope.places, &scope.project_roots) || is_private_path(&real, &scope.places, &scope.project_roots) {
            return Err(format!("{} is where logins or keys are kept; PPM does not open it from here. Open it yourself if you need it.", absolute.display()));
        }
        let display = match &root {
            Some(root)
                if crate::storage::platform_win::path_starts_with(&absolute, root)
                    && absolute != *root =>
            {
                relative(root, &absolute)
            }
            _ => absolute.to_string_lossy().into_owned(),
        };
        return Ok(Target { file_path: absolute.to_string_lossy().into_owned(), project_name: None, display, html: false, folder: true });
    }
    // A hard link to the credential database has an ordinary path; its identity is what gives it away.
    if rules.guard.as_ref().is_some_and(|g| g.refuses_path(&real).unwrap_or(true)) {
        return Err(format!("PPM does not open {}: it is in a folder PPM keeps private.", absolute.display()));
    }
    let lowered = absolute.to_string_lossy().to_lowercase();
    let html = lowered.ends_with(".html") || lowered.ends_with(".htm");
    if let (Some(project), Some(root)) = (project, &root) {
        let real_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if crate::storage::platform_win::path_starts_with(&absolute, root)
            && crate::storage::platform_win::path_starts_with(&real, &real_root)
            && absolute != *root
        {
            let file_path = relative(root, &absolute);
            return Ok(Target { display: file_path.clone(), file_path, project_name: Some(project.name.clone()), html, folder: false });
        }
    }
    let file_path = absolute.to_string_lossy().into_owned();
    Ok(Target { display: file_path.clone(), file_path, project_name: None, html, folder: false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    struct Rig {
        _dir: tempfile::TempDir,
        home: PathBuf,
        ppm: PathBuf,
        project: Listed,
        rules: Rules,
    }

    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let ppm = home.join(".ppm");
        let project_dir = root.join("work/demo");
        for d in [&ppm.join("uploads"), &home.join(".cloudflared"), &project_dir.join("src"), &root.join("elsewhere")] {
            fs::create_dir_all(d).unwrap();
        }
        let project = Listed { name: "demo".into(), path: project_dir.to_string_lossy().into_owned() };
        Rig { rules: Rules::new(&ppm, &home, None), _dir: dir, home, ppm, project }
    }
    fn resolve(r: &Rig, input: Value) -> Result<(String, Option<String>), String> {
        resolve_file(&r.rules, &r.home, &r.project, &input)
    }

    #[test]
    fn a_file_in_the_project_is_named_relative_and_one_outside_by_its_absolute_path() {
        let r = rig();
        let inside = Path::new(&r.project.path).join("src/a.rs");
        fs::write(&inside, "x").unwrap();
        let outside = r.home.parent().unwrap().join("elsewhere/b.txt");
        fs::write(&outside, "x").unwrap();
        assert_eq!(resolve(&r, json!("src/a.rs")).unwrap(), ("src/a.rs".into(), Some("demo".into())));
        assert_eq!(resolve(&r, json!("  src/../src/a.rs ")).unwrap(), ("src/a.rs".into(), Some("demo".into())));
        assert_eq!(resolve(&r, json!(inside.to_string_lossy())).unwrap(), ("src/a.rs".into(), Some("demo".into())));
        assert_eq!(resolve(&r, json!(outside.to_string_lossy())).unwrap(), (outside.to_string_lossy().into_owned(), None));
        fs::write(r.home.join("n.txt"), "x").unwrap();
        assert_eq!(resolve(&r, json!("~/n.txt")).unwrap(), (r.home.join("n.txt").to_string_lossy().into_owned(), None));
    }

    #[test]
    fn a_path_that_climbs_out_of_the_project_is_the_absolute_file_not_the_projects() {
        let r = rig();
        let outside = r.home.parent().unwrap().join("elsewhere/b.txt");
        fs::write(&outside, "x").unwrap();
        assert_eq!(resolve(&r, json!("../../elsewhere/b.txt")).unwrap(), (outside.to_string_lossy().into_owned(), None));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_project_is_named_by_its_absolute_path() {
        let r = rig();
        let outside = r.home.parent().unwrap().join("elsewhere/b.txt");
        fs::write(&outside, "x").unwrap();
        let link = Path::new(&r.project.path).join("src/link.txt");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert_eq!(resolve(&r, json!("src/link.txt")).unwrap(), (link.to_string_lossy().into_owned(), None));
    }

    #[test]
    fn malformed_input_is_refused_in_words() {
        let r = rig();
        for bad in [json!(null), json!(5), json!(""), json!("   ")] {
            assert_eq!(resolve(&r, bad).unwrap_err(), "`path` is required: the file to open.");
        }
        assert_eq!(resolve(&r, json!("a\0b")).unwrap_err(), "`path` is not a valid file path.");
        assert_eq!(resolve(&r, json!("a".repeat(4097))).unwrap_err(), "`path` is not a valid file path.");
        let missing = Path::new(&r.project.path).join("nope.rs");
        assert_eq!(resolve(&r, json!("nope.rs")).unwrap_err(), format!("There is no file at {}. Write the file first, then call again.", missing.display()));
        let folder = Path::new(&r.project.path).join("src");
        assert_eq!(resolve(&r, json!("src")).unwrap_err(), format!("{} is a folder, not a file.", folder.display()));
    }

    #[test]
    fn the_ppm_folder_the_cloudflare_login_and_the_snapshots_are_refused_but_chat_uploads_are_not() {
        let r = rig();
        let db = r.ppm.join("ppm.db");
        let cert = r.home.join(".cloudflared/cert.pem");
        let upload = r.ppm.join("uploads/pic.png");
        for f in [&db, &cert, &upload] {
            fs::write(f, "x").unwrap();
        }
        for f in [&db, &cert] {
            assert_eq!(resolve(&r, json!(f.to_string_lossy())).unwrap_err(), format!("PPM does not open {}: it is in a folder PPM keeps private.", f.display()));
        }
        // Also when the agent reaches them through `~` or a link inside the project.
        assert!(resolve(&r, json!("~/.ppm/ppm.db")).is_err());
        #[cfg(unix)]
        {
            let link = Path::new(&r.project.path).join("sneaky.db");
            std::os::unix::fs::symlink(&db, &link).unwrap();
            assert_eq!(resolve(&r, json!("sneaky.db")).unwrap_err(), format!("PPM does not open {}: it is in a folder PPM keeps private.", link.display()));
        }
        assert_eq!(resolve(&r, json!(upload.to_string_lossy())).unwrap(), (upload.to_string_lossy().into_owned(), None));
        // The exception does not reach what a link inside `uploads` points at.
        #[cfg(unix)]
        {
            let smuggled = r.ppm.join("uploads/smuggled");
            std::os::unix::fs::symlink(&db, &smuggled).unwrap();
            assert!(resolve(&r, json!(smuggled.to_string_lossy())).is_err());
        }
    }

    #[test]
    fn only_a_generated_image_of_a_codex_home_is_excepted() {
        let r = rig();
        let pic = r.ppm.join("codex-accounts/acct/generated_images/t/1.png");
        let auth = r.ppm.join("codex-accounts/acct/auth.json");
        fs::create_dir_all(pic.parent().unwrap()).unwrap();
        fs::write(&pic, "x").unwrap();
        fs::write(&auth, "x").unwrap();
        assert!(resolve(&r, json!(pic.to_string_lossy())).is_ok());
        assert!(resolve(&r, json!(auth.to_string_lossy())).is_err());
        let direct = r.ppm.join("codex-accounts/generated_images/x.png");
        fs::create_dir_all(direct.parent().unwrap()).unwrap();
        fs::write(&direct, "x").unwrap();
        assert!(resolve(&r, json!(direct.to_string_lossy())).is_err(), "generated_images must sit under an account folder");
        let shallow = r.ppm.join("codex-accounts/acct/generated_images/x.png");
        fs::write(&shallow, "x").unwrap();
        assert!(resolve(&r, json!(shallow.to_string_lossy())).is_ok(), "one segment beyond generated_images is enough");
    }
}
