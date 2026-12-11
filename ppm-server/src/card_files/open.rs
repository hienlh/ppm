//! What Read on a card's file opens (`card-file-open.ts`): a path for the ordinary editor tab, the same thing the file
//! explorer or `open_file` would open.
//!
//! - The file itself, while it is still where the manager wrote it and the editor's own read rules allow it
//!   (`tab_target::resolve_target`: not the PPM folder, not a credential store): relative to its project when it is inside a
//!   registered one (the innermost, when projects nest), absolute otherwise. Editable, and always the latest.
//! - Otherwise PPM's copy, placed once under the file's own name in the chat uploads folder, the one part of the PPM folder
//!   the editor reads, and opened from there as a file outside any project. The card's own copy is never handed to the
//!   editor, so an edit made there never changes what the card or Telegram serve.
use super::stage::StoredCardFile;
use crate::assistant::{
    project_scope::Listed,
    tab_target::{resolve_target, Rules},
};
use crate::protected::Protected;
use serde_json::Value;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Where Read puts a copy the editor may open: `<ppm dir>/uploads/card-files/<id>/`.
pub(crate) fn view_dir(home: &Path, id: &str) -> PathBuf {
    home.join("uploads").join("card-files").join(id)
}

/// What the editor tab opens: the path it names the file by, and the project that owns it (`None` outside every project).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OpenTarget {
    pub(crate) file_path: String,
    pub(crate) project_name: Option<String>,
}

/// What a card file's Read is worked out from.
pub(crate) struct OpenEnv<'a> {
    pub(crate) home: &'a Path,
    pub(crate) user_home: &'a Path,
    pub(crate) guard: Option<Arc<Protected>>,
    pub(crate) projects: Vec<Listed>,
}

/// The stored record of a card file (its `.json`), source path included; `None` for an id PPM does not keep.
pub(crate) fn stored_record(home: &Path, id: &str) -> Option<StoredCardFile> {
    if !super::valid_id(id) {
        return None;
    }
    let dir = home.join("card-files");
    let mut text = String::new();
    super::regular(dir.join(format!("{id}.json")))?.take(1024 * 1024).read_to_string(&mut text).ok()?;
    let record: StoredCardFile = serde_json::from_str(&text).ok()?;
    (record.id == id).then_some(record)
}

/// Names Windows keeps for devices, with or without an extension (`CON`, `nul.txt`, `COM1.log`).
fn windows_device(name: &str) -> bool {
    // Windows ignores trailing spaces before the extension (`nul .txt` is NUL too).
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_lowercase();
    if matches!(stem.as_str(), "conin$" | "conout$") {
        return true;
    }
    // `COM¹`…`LPT³` are devices as well.
    let stem: String = stem.chars().map(|c| match c { '¹' => '1', '²' => '2', '³' => '3', c => c }).collect();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || ((stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.len() > 3
            && stem[3..].bytes().all(|b| b.is_ascii_digit()))
}

/// The file's name as a file name on any OS: no folder, nothing Windows refuses.
pub(crate) fn view_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = base
        .chars()
        .map(|c| if (c as u32) < 0x20 || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    let clean = clean.trim_end_matches(['.', ' ']);
    if clean.is_empty() || clean == "." || clean == ".." {
        return "file".into();
    }
    if windows_device(clean) {
        format!("_{clean}")
    } else {
        clean.to_owned()
    }
}

/// A path as the editor names a file outside any project.
/// Windows' `canonicalize` answers a verbatim `\\?\C:\…`; the editor names files the ordinary way.
fn shown(path: &Path) -> String {
    crate::platform::strip_windows_verbatim(&path.to_string_lossy())
}

fn inside(root: &Path, path: &Path) -> bool {
    path != root && crate::storage::platform_win::path_starts_with(path, root)
}

/// The file where the manager wrote it, when the editor may open it there; `None` otherwise.
fn source_target(env: &OpenEnv<'_>, file: &StoredCardFile) -> Option<OpenTarget> {
    let source = file.source_path.as_deref()?;
    // The path was a real file when the card took it. Replaced since by a link or a folder, it is not the file the card
    // was about: the copy is.
    if !fs::symlink_metadata(source).ok()?.is_file() {
        return None;
    }
    let real = crate::platform::strip_windows_verbatim_path(&fs::canonicalize(source).ok()?);
    let mut owners: Vec<Listed> = env
        .projects
        .iter()
        .filter_map(|p| {
            let root = crate::platform::strip_windows_verbatim_path(&fs::canonicalize(&p.path).ok()?);
            inside(&root, &real).then(|| Listed { name: p.name.clone(), path: root.to_string_lossy().into_owned() })
        })
        .collect();
    owners.sort_by_key(|o| std::cmp::Reverse(o.path.len()));
    let rules = Rules::new(env.home, env.user_home, env.guard.clone());
    let input = Value::String(shown(&real));
    let target = resolve_target(&rules, env.user_home, owners.first(), &input, None).ok()?;
    (!target.folder).then_some(OpenTarget { file_path: target.file_path, project_name: target.project_name })
}

/// PPM's copy under the file's own name in the uploads folder, made once: a card file's bytes never change, so a copy
/// that is there is kept, edits made to it in the editor included. Each copy is written under a name of its own and
/// renamed into place, so two Reads at once both succeed.
fn view_copy(home: &Path, file: &StoredCardFile) -> std::io::Result<PathBuf> {
    let dir = view_dir(home, &file.id);
    let path = dir.join(view_file_name(&file.name));
    if path.is_file() {
        return Ok(path);
    }
    fs::create_dir_all(&dir)?;
    let part = dir.join(format!(".{}.part", uuid::Uuid::new_v4().simple()));
    let made = (|| {
        let mut src = super::regular(home.join("card-files").join(format!("{}.bin", file.id)))
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "card file gone"))?;
        let mut out = fs::File::create(&part)?;
        std::io::copy(&mut src, &mut out)?;
        drop(out);
        fs::rename(&part, &path)
    })();
    if let Err(e) = made {
        let _ = fs::remove_file(&part);
        // Another Read put it in place first (Windows refuses a rename over a file in use).
        if path.is_file() {
            return Ok(path);
        }
        return Err(e);
    }
    Ok(path)
}

/// What Read on this card file opens.
pub(crate) fn open_target(env: &OpenEnv<'_>, file: &StoredCardFile) -> std::io::Result<OpenTarget> {
    if let Some(target) = source_target(env, file) {
        return Ok(target);
    }
    let path = view_copy(env.home, file)?;
    Ok(OpenTarget { file_path: shown(&path), project_name: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card_files::stage::{remove_card_file, store_card_file};
    use crate::vault::scrubber::TurnSecretScrubber;

    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
        user_home: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let base = crate::platform::strip_windows_verbatim_path(&tmp.path().canonicalize().unwrap());
        let root = base.join("work");
        let home = base.join("ppm-home");
        let user_home = base.join("user");
        for d in [root.join("nxsys/plans/inner"), home.clone(), user_home.clone()] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(root.join("nxsys/plans/hal-setup-guide.md"), "# HAL setup\n").unwrap();
        fs::write(root.join("nxsys/plans/inner/note.md"), "# inner\n").unwrap();
        fs::write(root.join("loose.md"), "# outside every project\n").unwrap();
        Fixture { _tmp: tmp, root, home, user_home }
    }

    impl Fixture {
        fn env(&self, projects: Vec<(&str, PathBuf)>) -> OpenEnv<'_> {
            OpenEnv {
                home: &self.home,
                user_home: &self.user_home,
                guard: None,
                projects: projects
                    .into_iter()
                    .map(|(name, path)| Listed { name: name.into(), path: path.to_string_lossy().into_owned() })
                    .collect(),
            }
        }
        fn default_env(&self) -> OpenEnv<'_> {
            self.env(vec![("nxsys", self.root.join("nxsys")), ("plans-inner", self.root.join("nxsys/plans/inner"))])
        }
        fn store(&self, path: &Path, name: &str) -> StoredCardFile {
            let real = crate::platform::strip_windows_verbatim_path(&path.canonicalize().unwrap());
            store_card_file(&self.home, &real, name, &self.root, &TurnSecretScrubber::default()).unwrap()
        }
    }

    fn target(path: &str, project: Option<&str>) -> OpenTarget {
        OpenTarget { file_path: path.into(), project_name: project.map(str::to_owned) }
    }

    #[test]
    fn opens_the_file_in_its_project_the_innermost_when_they_nest() {
        let f = fixture();
        let guide = f.store(&f.root.join("nxsys/plans/hal-setup-guide.md"), "hal-setup-guide.md");
        assert_eq!(open_target(&f.default_env(), &guide).unwrap(), target("plans/hal-setup-guide.md", Some("nxsys")));
        let inner = f.store(&f.root.join("nxsys/plans/inner/note.md"), "note.md");
        assert_eq!(open_target(&f.default_env(), &inner).unwrap(), target("note.md", Some("plans-inner")));
    }

    #[test]
    fn opens_a_file_outside_every_project_by_its_absolute_path() {
        let f = fixture();
        let loose = f.store(&f.root.join("loose.md"), "loose.md");
        let path = shown(&f.root.join("loose.md"));
        assert_eq!(open_target(&f.default_env(), &loose).unwrap(), target(&path, None));
    }

    #[test]
    fn opens_the_uploads_copy_once_the_file_is_gone_made_once_and_removed_with_the_card() {
        let f = fixture();
        fs::write(f.root.join("audit.html"), "<h1>Gap audit</h1>").unwrap();
        let audit = f.store(&f.root.join("audit.html"), "audit.html");
        fs::remove_file(f.root.join("audit.html")).unwrap();
        let first = open_target(&f.default_env(), &audit).unwrap();
        assert_eq!(first.project_name, None);
        let expected = view_dir(&f.home, &audit.id).join("audit.html");
        assert_eq!(first.file_path, shown(&expected));
        assert_eq!(fs::read_to_string(&expected).unwrap(), "<h1>Gap audit</h1>");
        // The editor's rules let it read the copy: the uploads folder is the PPM folder's exception.
        let rules = Rules::new(&f.home, &f.user_home, None);
        assert_eq!(rules.refusal(&expected, &expected.canonicalize().unwrap()), None);
        assert_eq!(open_target(&f.default_env(), &audit).unwrap(), first);
        remove_card_file(&f.home, &audit.id);
        assert!(!view_dir(&f.home, &audit.id).exists());
    }

    #[test]
    fn never_hands_out_a_file_in_ppms_own_folder_even_inside_a_registered_project() {
        let f = fixture();
        let probe = f.home.join("probe-card-open");
        fs::create_dir_all(&probe).unwrap();
        fs::write(probe.join("secret.md"), "# private\n").unwrap();
        let secret = f.store(&probe.join("secret.md"), "secret.md");
        let opened = open_target(&f.env(vec![("ppm-home", f.home.clone())]), &secret).unwrap();
        assert_eq!(opened.project_name, None);
        assert_eq!(opened.file_path, shown(&view_dir(&f.home, &secret.id).join("secret.md")));
    }

    #[test]
    fn keeps_the_copy_once_made_an_edit_included() {
        let f = fixture();
        fs::write(f.root.join("plan.md"), "# card version\n").unwrap();
        let plan = f.store(&f.root.join("plan.md"), "plan.md");
        fs::remove_file(f.root.join("plan.md")).unwrap();
        let opened = open_target(&f.default_env(), &plan).unwrap();
        fs::write(&opened.file_path, "# edited in the editor, longer than before\n").unwrap();
        assert_eq!(open_target(&f.default_env(), &plan).unwrap(), opened);
        assert_eq!(fs::read_to_string(&opened.file_path).unwrap(), "# edited in the editor, longer than before\n");
    }

    #[test]
    fn two_reads_at_once_share_one_copy_and_leave_no_half_written_file() {
        let f = fixture();
        fs::write(f.root.join("both.csv"), "a,b\n1,2\n").unwrap();
        let both = f.store(&f.root.join("both.csv"), "both.csv");
        fs::remove_file(f.root.join("both.csv")).unwrap();
        let env = f.default_env();
        let (a, b) = std::thread::scope(|s| {
            let a = s.spawn(|| open_target(&env, &both).unwrap());
            let b = s.spawn(|| open_target(&env, &both).unwrap());
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(a, b);
        assert_eq!(fs::read_to_string(&a.file_path).unwrap(), "a,b\n1,2\n");
        let names: Vec<_> = fs::read_dir(view_dir(&f.home, &both.id)).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("both.csv")]);
    }

    #[cfg(unix)]
    #[test]
    fn opens_the_copy_once_the_path_is_a_link_rather_than_the_file_the_card_took() {
        let f = fixture();
        fs::write(f.root.join("elsewhere.md"), "# not the card's file\n").unwrap();
        let linked = f.store(&f.root.join("loose.md"), "loose.md");
        fs::remove_file(f.root.join("loose.md")).unwrap();
        std::os::unix::fs::symlink(f.root.join("elsewhere.md"), f.root.join("loose.md")).unwrap();
        let opened = open_target(&f.default_env(), &linked).unwrap();
        let copy = view_dir(&f.home, &linked.id).join("loose.md");
        assert_eq!(opened, target(&shown(&copy), None));
        assert_eq!(fs::read_to_string(copy).unwrap(), "# outside every project\n");
    }

    #[test]
    fn names_the_copy_as_a_file_any_os_accepts() {
        assert_eq!(view_file_name("report: Q4?.html"), "report_ Q4_.html");
        assert_eq!(view_file_name("dir/sub\\name.md"), "name.md");
        assert_eq!(view_file_name(".."), "file");
        assert_eq!(view_file_name("trailing. "), "trailing");
        assert_eq!(view_file_name("CON"), "_CON");
        assert_eq!(view_file_name("nul.txt"), "_nul.txt");
        assert_eq!(view_file_name("com1.log"), "_com1.log");
        assert_eq!(view_file_name("console.md"), "console.md");
        assert_eq!(view_file_name("CONOUT$"), "_CONOUT$");
        assert_eq!(view_file_name("nul .txt"), "_nul .txt");
        assert_eq!(view_file_name("com\u{b9}.log"), "_com\u{b9}.log");
    }

    #[test]
    fn the_stored_record_keeps_the_source_and_the_public_view_never_carries_it() {
        let f = fixture();
        let guide = f.store(&f.root.join("nxsys/plans/hal-setup-guide.md"), "hal-setup-guide.md");
        let record = stored_record(&f.home, &guide.id).unwrap();
        assert_eq!(record.source_path, guide.source_path);
        assert!(record.source_path.is_some());
        let public = serde_json::to_string(&guide.public()).unwrap();
        assert!(!public.contains("sourcePath") && !public.contains("projectPath"));
    }
}
