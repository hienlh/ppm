//! What Read on a card's file opens (TS `card-file-open.ts`): a path for the ordinary editor tab, the same thing
//! the file explorer or `open_file` would open.
//! - The file itself, while it is still where the manager wrote it and the editor's own read rules allow it
//!   (`resolve_target`: not the PPM folder, `~/.cloudflared` or a snapshot folder, not a protected file), and,
//!   stricter than TS, not where logins or keys are kept (`is_private_path`: the path came from an AI): relative
//!   to its project when it is inside a registered one (the innermost, when projects nest), absolute otherwise.
//! - Otherwise PPM's copy, placed once under the file's own name in `<PPM home>/uploads/card-files/<id>/`, the one
//!   part of the PPM home the editor reads (`files/card_view.rs`), opened as a file outside any project. The
//!   card's own copy is never handed to the editor, so an edit made there never changes what the card or Telegram
//!   serve.
use super::stage::StoredCardFile;
use crate::assistant::{
    private_paths::{is_private_path, Places},
    project_scope::Listed,
    tab_target::{resolve_target, Rules},
};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct OpenTarget {
    #[serde(rename = "filePath")]
    pub(crate) file_path: String,
    #[serde(rename = "projectName")]
    pub(crate) project_name: Option<String>,
}

/// The rules a card file's source path is held to, when it is recorded and again when it is opened.
pub(crate) struct SourceRules<'a> {
    pub(crate) rules: &'a Rules,
    pub(crate) user_home: &'a Path,
    pub(crate) places: &'a Places,
    /// Registered projects (name, folder as configured).
    pub(crate) projects: &'a [(String, PathBuf)],
}

fn inside(path: &Path, root: &Path) -> bool {
    crate::storage::platform_win::path_starts_with(path, root) && path != root
}

impl SourceRules<'_> {
    /// The editor tab for `source` while it is an ordinary file the editor may open; `None` otherwise.
    pub(crate) fn target(&self, source: &Path) -> Option<OpenTarget> {
        // A real file when the card took it; replaced since by a link or a folder, it is not the card's file.
        if !std::fs::symlink_metadata(source).ok()?.is_file() {
            return None;
        }
        let real = std::fs::canonicalize(source).ok()?;
        let roots: Vec<PathBuf> = self.projects.iter().map(|(_, p)| p.clone()).collect();
        if is_private_path(source, self.places, &roots) || is_private_path(&real, self.places, &roots) {
            return None;
        }
        let mut owners: Vec<(&str, PathBuf)> = self
            .projects
            .iter()
            .filter_map(|(name, path)| {
                let root = std::fs::canonicalize(crate::assistant::private_paths::resolve(path)).ok()?;
                inside(&real, &root).then_some((name.as_str(), root))
            })
            .collect();
        owners.sort_by_key(|(_, root)| std::cmp::Reverse(root.as_os_str().len()));
        let owner = owners.first().map(|(name, root)| Listed {
            name: (*name).to_owned(),
            path: root.to_string_lossy().into_owned(),
        });
        let input = serde_json::Value::String(real.to_string_lossy().into_owned());
        let target = resolve_target(self.rules, self.user_home, owner.as_ref(), &input, None).ok()?;
        (!target.folder).then_some(OpenTarget { file_path: target.file_path, project_name: target.project_name })
    }
}

/// Names Windows keeps for devices, with or without an extension (`CON`, `nul.txt`, `COM1.log`).
fn windows_device(name: &str) -> bool {
    let stem = name.split_once('.').map_or(name, |(stem, _)| stem).to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || ((stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit())
}

/// The file's name as a file name on any OS (TS `viewFileName`): no folder, nothing Windows refuses.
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

/// What Read opens for `file`: its source while the editor may open it, else PPM's view copy.
pub(crate) fn open_target(home: &Path, file: &StoredCardFile, rules: &SourceRules) -> std::io::Result<OpenTarget> {
    if let Some(target) = file.source_path.as_deref().and_then(|p| rules.target(Path::new(p))) {
        return Ok(target);
    }
    let original = crate::platform::open_regular_nofollow(&home.join("card-files").join(format!("{}.bin", file.id)))?;
    let path = crate::files::card_view::ensure_view_copy(home, &file.id, &view_file_name(&file.name), original)?;
    Ok(OpenTarget { file_path: path.to_string_lossy().into_owned(), project_name: None })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        card_files::stage::{read_stored, remove_card_file, stage_report_files, store_card_file},
        files::{card_view::view_dir_path, project::Project},
        protected::Protected,
        vault::scrubber::TurnSecretScrubber,
    };
    use std::{collections::HashMap, fs, os::unix::fs::symlink, sync::Arc};

    struct Env {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        /// PPM's home.
        home: PathBuf,
        /// The user's home.
        user: PathBuf,
        guard: Arc<Protected>,
        places: Places,
        rules: Rules,
        projects: Vec<(String, PathBuf)>,
    }

    impl Env {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let (home, user) = (root.join("ppm-home"), root.join("user"));
            for d in [home.clone(), user.join(".ssh"), user.join(".cloudflared"), root.join("nxsys/plans/inner")] {
                fs::create_dir_all(d).unwrap();
            }
            fs::write(home.join("ppm.db"), "credential database").unwrap();
            fs::write(user.join(".ssh/id_rsa"), "PRIVATE KEY").unwrap();
            fs::write(user.join(".cloudflared/cert.pem"), "TUNNEL CERT").unwrap();
            fs::write(root.join("nxsys/plans/hal-setup-guide.md"), "# HAL setup\n").unwrap();
            fs::write(root.join("nxsys/plans/inner/note.md"), "# inner\n").unwrap();
            fs::write(root.join("loose.md"), "# outside every project\n").unwrap();
            let guard = Arc::new(Protected::new(&home, &user).unwrap());
            let places = Places { home: user.clone(), ppm_dir: home.clone(), backups: vec![], env: HashMap::new() };
            let rules = Rules::new(&home, &user, Some(guard.clone()));
            let projects = vec![
                ("nxsys".to_owned(), root.join("nxsys")),
                ("plans-inner".to_owned(), root.join("nxsys/plans/inner")),
            ];
            Self { _tmp: tmp, root, home, user, guard, places, rules, projects }
        }
        fn sources(&self) -> SourceRules<'_> {
            SourceRules { rules: &self.rules, user_home: &self.user, places: &self.places, projects: &self.projects }
        }
        /// A card file of `path`, its source recorded as the staging would (or forced, for open-time checks).
        fn store(&self, path: &Path, name: &str) -> StoredCardFile {
            let real = path.canonicalize().unwrap();
            store_card_file(&self.home, &real, name, &self.root, Some(real.to_string_lossy().into_owned()), &TurnSecretScrubber::default())
                .unwrap()
        }
        fn open(&self, file: &StoredCardFile) -> OpenTarget {
            open_target(&self.home, file, &self.sources()).unwrap()
        }
        fn copy_of(&self, file: &StoredCardFile, name: &str) -> OpenTarget {
            OpenTarget {
                file_path: view_dir_path(&self.home, &file.id).join(name).to_string_lossy().into_owned(),
                project_name: None,
            }
        }
    }

    #[test]
    fn opens_the_file_in_its_project_while_it_is_there_the_innermost_when_they_nest() {
        let env = Env::new();
        let guide = env.store(&env.root.join("nxsys/plans/hal-setup-guide.md"), "hal-setup-guide.md");
        assert_eq!(
            env.open(&guide),
            OpenTarget { file_path: "plans/hal-setup-guide.md".into(), project_name: Some("nxsys".into()) }
        );
        let inner = env.store(&env.root.join("nxsys/plans/inner/note.md"), "note.md");
        assert_eq!(env.open(&inner), OpenTarget { file_path: "note.md".into(), project_name: Some("plans-inner".into()) });
    }

    #[test]
    fn opens_a_file_outside_every_project_by_its_absolute_path() {
        let env = Env::new();
        let loose = env.store(&env.root.join("loose.md"), "loose.md");
        assert_eq!(
            env.open(&loose),
            OpenTarget { file_path: env.root.join("loose.md").to_string_lossy().into_owned(), project_name: None }
        );
    }

    #[test]
    fn opens_ppms_copy_once_the_file_is_gone_where_the_editor_reads_and_writes_it() {
        let env = Env::new();
        fs::write(env.root.join("audit.html"), "<h1>Gap audit</h1>").unwrap();
        let audit = env.store(&env.root.join("audit.html"), "audit.html");
        fs::remove_file(env.root.join("audit.html")).unwrap();
        let first = env.open(&audit);
        assert_eq!(first, env.copy_of(&audit, "audit.html"));
        // The editor's own door reads it, and saves an edit to it, though it is inside the PPM home.
        let system = Project::system(&env.home, env.guard.clone()).unwrap();
        assert_eq!(system.bytes(&first.file_path).unwrap(), b"<h1>Gap audit</h1>");
        system.write(&first.file_path, &b"<h1>edited</h1>"[..]).unwrap();
        // Made once and kept, the edit included.
        assert_eq!(env.open(&audit), first);
        assert_eq!(fs::read_to_string(&first.file_path).unwrap(), "<h1>edited</h1>");
        // Removing the card's file removes the copy the editor opened.
        remove_card_file(&env.home, &audit.id);
        assert!(!view_dir_path(&env.home, &audit.id).exists());
    }

    #[test]
    fn never_hands_out_a_file_in_ppms_own_folder_even_inside_a_registered_project() {
        let mut env = Env::new();
        fs::create_dir_all(env.home.join("probe")).unwrap();
        fs::write(env.home.join("probe/secret.md"), "# private\n").unwrap();
        let file = env.store(&env.home.join("probe/secret.md"), "secret.md");
        env.projects = vec![("ppm-home".into(), env.home.clone())];
        assert_eq!(env.open(&file), env.copy_of(&file, "secret.md"));
    }

    #[test]
    fn never_hands_out_a_file_where_logins_or_keys_are_kept_stricter_than_ts() {
        let env = Env::new();
        // Recorded by hand: the staging would never have taken it.
        fs::write(env.user.join(".ssh/notes.md"), "# notes\n").unwrap();
        let notes = env.store(&env.user.join(".ssh/notes.md"), "notes.md");
        assert_eq!(env.open(&notes), env.copy_of(&notes, "notes.md"));
        // A folder on the way swapped for a link into ~/.ssh after the card took the file: the last step is still an
        // ordinary file, its real path is not.
        fs::create_dir_all(env.root.join("nxsys/docs")).unwrap();
        fs::write(env.root.join("nxsys/docs/notes.md"), "# card's notes\n").unwrap();
        let docs = env.store(&env.root.join("nxsys/docs/notes.md"), "notes.md");
        fs::rename(env.root.join("nxsys/docs"), env.root.join("docs-moved")).unwrap();
        symlink(env.user.join(".ssh"), env.root.join("nxsys/docs")).unwrap();
        let opened = env.open(&docs);
        assert_eq!(opened, env.copy_of(&docs, "notes.md"));
        assert_eq!(fs::read_to_string(&opened.file_path).unwrap(), "# card's notes\n");
    }

    #[test]
    fn opens_the_copy_once_the_files_path_is_a_link_rather_than_the_file_the_card_took() {
        let env = Env::new();
        fs::write(env.root.join("elsewhere.md"), "# not the card's file\n").unwrap();
        let linked = env.store(&env.root.join("loose.md"), "loose.md");
        fs::remove_file(env.root.join("loose.md")).unwrap();
        symlink(env.root.join("elsewhere.md"), env.root.join("loose.md")).unwrap();
        let opened = env.open(&linked);
        assert_eq!(opened, env.copy_of(&linked, "loose.md"));
        assert_eq!(fs::read_to_string(&opened.file_path).unwrap(), "# outside every project\n");
    }

    #[test]
    fn serves_two_reads_at_once_from_one_copy_leaving_no_half_written_file() {
        let env = Env::new();
        fs::write(env.root.join("both.csv"), "a,b\n1,2\n").unwrap();
        let both = env.store(&env.root.join("both.csv"), "both.csv");
        fs::remove_file(env.root.join("both.csv")).unwrap();
        let (a, b) = std::thread::scope(|s| {
            let a = s.spawn(|| env.open(&both));
            let b = s.spawn(|| env.open(&both));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(a, b);
        assert_eq!(fs::read_to_string(&a.file_path).unwrap(), "a,b\n1,2\n");
        let names: Vec<_> = fs::read_dir(view_dir_path(&env.home, &both.id)).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["both.csv"]);
    }

    /// PM point 1: between Read answering a path and the editor reading it, the path can change. The editor's door
    /// runs its own guard again at read time, so a file swapped for a link into a place PPM keeps private is refused
    /// there. (A link into `~/.ssh` is not: the editor opens the signed-in user's own files, as in TS; `/open` alone
    /// keeps an AI-named `~/.ssh` path from being handed out — see docs/deviations.md.)
    #[test]
    fn a_file_swapped_for_a_link_after_read_answered_is_refused_when_the_editor_reads_it() {
        let env = Env::new();
        let guide_path = env.root.join("nxsys/plans/hal-setup-guide.md");
        let guide = env.store(&guide_path, "hal-setup-guide.md");
        let target = env.open(&guide);
        assert_eq!(target.project_name.as_deref(), Some("nxsys"));
        let project = || Project::open(env.root.join("nxsys"), &env.home, &target.file_path, env.guard.clone()).unwrap();
        assert_eq!(project().bytes(&target.file_path).unwrap(), b"# HAL setup\n");
        for private in [env.user.join(".cloudflared/cert.pem"), env.home.join("ppm.db")] {
            fs::remove_file(&guide_path).unwrap();
            symlink(&private, &guide_path).unwrap();
            let refused = project().bytes(&target.file_path).unwrap_err();
            assert_eq!(refused.0, axum::http::StatusCode::FORBIDDEN, "{private:?}");
        }
        // The view copy the same way: swapped for a link after `/open`, refused by the system door.
        fs::remove_file(&guide_path).unwrap();
        let copy = env.open(&guide);
        assert_eq!(copy, env.copy_of(&guide, "hal-setup-guide.md"));
        fs::remove_file(&copy.file_path).unwrap();
        symlink(env.home.join("ppm.db"), &copy.file_path).unwrap();
        let system = Project::system(&env.home, env.guard.clone()).unwrap();
        assert_eq!(system.bytes(&copy.file_path).unwrap_err().0, axum::http::StatusCode::FORBIDDEN);
        assert!(system.write(&copy.file_path, &b"x"[..]).is_err());
        assert_eq!(fs::read_to_string(env.home.join("ppm.db")).unwrap(), "credential database");
    }

    /// PM point 2: a source path is recorded only when the editor's rules allowed it when the card took it.
    #[test]
    fn staging_records_the_source_only_for_a_path_the_editor_may_open_and_info_never_carries_it() {
        let env = Env::new();
        let project = env.root.join("nxsys");
        let stage = |sources: Option<&SourceRules>| {
            let staged = stage_report_files(&env.home, &["plans/hal-setup-guide.md".into()], &project, &[], &env.places, sources, &TurnSecretScrubber::default());
            let id = staged.by_path["plans/hal-setup-guide.md"].as_ref().unwrap().id.clone();
            read_stored(&env.home, &id).unwrap()
        };
        let allowed = stage(Some(&env.sources()));
        assert_eq!(allowed.source_path, Some(project.join("plans/hal-setup-guide.md").to_string_lossy().into_owned()));
        // Rules that refuse the project's folder (as they refuse the PPM folder): nothing recorded, Read opens the copy.
        let refusing = Rules::new(&project, &env.user, Some(env.guard.clone()));
        let strict = SourceRules { rules: &refusing, ..env.sources() };
        let refused = stage(Some(&strict));
        assert_eq!(refused.source_path, None);
        assert_eq!(env.open(&refused), env.copy_of(&refused, "hal-setup-guide.md"));
        // Without rules (a caller that has none), nothing is recorded either.
        assert_eq!(stage(None).source_path, None);
        // `/info` answers the public part only.
        let (meta, _) = crate::card_files::stored(&env.home.join("card-files"), &allowed.id).unwrap();
        let info = serde_json::to_string(&meta).unwrap();
        assert!(!info.contains("sourcePath") && !info.contains("projectPath"), "{info}");
    }

    #[test]
    fn names_the_copy_as_a_file_any_os_accepts() {
        for (name, want) in [
            ("report: Q4?.html", "report_ Q4_.html"),
            ("dir/sub\\name.md", "name.md"),
            ("..", "file"),
            ("trailing. ", "trailing"),
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("com1.log", "_com1.log"),
            ("console.md", "console.md"),
            ("tab\there.md", "tab_here.md"),
        ] {
            assert_eq!(view_file_name(name), want, "{name:?}");
        }
    }
}
