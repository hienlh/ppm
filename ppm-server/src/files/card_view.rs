//! The one place under the PPM home that the editor's file doors open: the copy a card's Read made at
//! `<PPM home>/uploads/card-files/<id>/<name>` (TS `card-file-open.ts`, which relies on the fs doors' `uploads`
//! exception). Narrower than TS: only that folder, only an id a card file can have, only a file directly
//! inside it. Every step from the PPM home down (`uploads`, `card-files`, `<id>`, the file) is opened with
//! no-follow, so a link put in place of any of them carries nothing anywhere.
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

const UPLOADS: &str = "uploads";
const CARD_FILES: &str = "card-files";

/// A path the editor named that is a card file's view copy.
pub(crate) struct CardView {
    home: PathBuf,
    id: String,
    leaf: String,
}

/// `name` as `<PPM home>/uploads/card-files/<card file id>/<one name>`, the home spelled as configured or as its
/// real path; `None` for anything else, which then gets the ordinary rules (and is refused inside the PPM home).
pub(crate) fn card_view(private: &Path, name: &str) -> Option<CardView> {
    let path = Path::new(name);
    let homes = [Some(private.to_path_buf()), std::fs::canonicalize(private).ok()];
    homes.into_iter().flatten().find_map(|home| {
        let parts = crate::storage::platform_win::path_strip_prefix_components(path, &home)?;
        match parts.as_slice() {
            [uploads, card_files, id, leaf]
                if uploads == UPLOADS
                    && card_files == CARD_FILES
                    && crate::card_files::valid_id(id)
                    && crate::platform::is_single_normal_component(leaf) =>
            {
                Some(CardView { id: id.clone(), leaf: leaf.clone(), home })
            }
            _ => None,
        }
    })
}

/// `<home>/uploads/card-files/<id>`, every step opened without following a link; created (0700) when `create`.
fn view_dir(home: &Path, id: &str, create: bool) -> io::Result<File> {
    let mut dir = crate::platform::open_dir_readonly(home)?;
    for step in [UPLOADS, CARD_FILES, id] {
        dir = match crate::platform::openat_dir_nofollow(&dir, step) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                match crate::platform::mkdirat_mode(&dir, step, 0o700) {
                    Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                    _ => crate::platform::openat_dir_nofollow(&dir, step)?,
                }
            }
            other => other?,
        };
    }
    Ok(dir)
}

fn regular(file: File) -> io::Result<File> {
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"))
    }
}

impl CardView {
    /// The copy, opened for reading.
    pub(crate) fn file(&self) -> io::Result<File> {
        let dir = view_dir(&self.home, &self.id, false)?;
        regular(crate::platform::openat_file_nofollow(&dir, &self.leaf)?)
    }

    /// Replaces the copy's content (an edit saved in the editor). Only a copy that is there is written.
    pub(crate) fn replace(&self, mut content: impl Read, refused: impl Fn(&File) -> io::Result<bool>) -> io::Result<()> {
        let dir = view_dir(&self.home, &self.id, false)?;
        let existing = regular(crate::platform::openat_file_nofollow(&dir, &self.leaf)?)?;
        if refused(&existing)? {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "refused"));
        }
        let mut bytes = Vec::new();
        content.read_to_end(&mut bytes)?;
        crate::platform::atomic_replace_file_at(&dir, &self.leaf, &bytes, None, true)
    }
}

/// `<home>/uploads/card-files/<id>`, where a card file's view copy lives.
pub(crate) fn view_dir_path(home: &Path, id: &str) -> PathBuf {
    home.join(UPLOADS).join(CARD_FILES).join(id)
}

/// The view copy of a card file at `<home>/uploads/card-files/<id>/<leaf>`, made once from `source` (PPM's own
/// copy) and kept: a card file's bytes never change, so a copy that is there is the copy, edits included. Written
/// under a name of its own and renamed into place, so two Reads at once both succeed.
pub(crate) fn ensure_view_copy(home: &Path, id: &str, leaf: &str, mut source: File) -> io::Result<PathBuf> {
    let path = view_dir_path(home, id).join(leaf);
    let dir = view_dir(home, id, true)?;
    if crate::platform::openat_file_nofollow(&dir, leaf).and_then(regular).is_ok() {
        return Ok(path);
    }
    let part = format!(".{}.part", uuid::Uuid::new_v4().simple());
    let result = (|| -> io::Result<()> {
        let mut out = crate::platform::create_new_file_at(&dir, &part, 0o600)?;
        io::copy(&mut source, &mut out)?;
        drop(out);
        let at = crate::platform::fd_access_path(&dir)?;
        std::fs::rename(at.join(&part), at.join(leaf))
    })();
    if let Err(e) = result {
        let _ = crate::platform::unlinkat_file(&dir, &part);
        // Another Read put it in place first (Windows refuses a rename over a file in use).
        if crate::platform::openat_file_nofollow(&dir, leaf).and_then(regular).is_ok() {
            return Ok(path);
        }
        return Err(e);
    }
    Ok(path)
}

/// Removes a card file's view copy and its folder, never following a link.
pub(crate) fn remove_view_copy(home: &Path, id: &str) {
    if !crate::card_files::valid_id(id) {
        return;
    }
    let Ok(home) = crate::platform::open_dir_readonly(home) else { return };
    let Ok(uploads) = crate::platform::openat_dir_nofollow(&home, UPLOADS) else { return };
    let Ok(files) = crate::platform::openat_dir_nofollow(&uploads, CARD_FILES) else { return };
    let _ = crate::platform::remove_dir_all_at(&files, id);
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::files::project::Project;
    use axum::http::StatusCode;
    use std::{fs, os::unix::fs::symlink, sync::Arc};

    const ID: &str = "0123456789abcdef0123456789abcdef";

    struct Home {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
        guard: Arc<crate::protected::Protected>,
    }

    impl Home {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let (home, user) = (root.join("ppm-home"), root.join("user"));
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&user).unwrap();
            fs::write(home.join("ppm.db"), "credential database").unwrap();
            fs::write(root.join("card.bin"), "# card\n").unwrap();
            let guard = Arc::new(crate::protected::Protected::new(&home, &user).unwrap());
            ensure_view_copy(&home, ID, "plan.md", File::open(root.join("card.bin")).unwrap()).unwrap();
            Self { _tmp: tmp, root, home, guard }
        }
        fn system(&self) -> Project {
            Project::system(&self.home, self.guard.clone()).unwrap()
        }
        fn path(&self, rest: &str) -> String {
            self.home.join(rest).to_string_lossy().into_owned()
        }
    }

    #[test]
    fn the_editor_reads_and_saves_a_card_files_copy_and_nothing_else_in_the_ppm_home() {
        let h = Home::new();
        let copy = h.path(&format!("uploads/card-files/{ID}/plan.md"));
        assert_eq!(h.system().bytes(&copy).unwrap(), b"# card\n");
        h.system().write(&copy, &b"# edited\n"[..]).unwrap();
        assert_eq!(h.system().bytes(&copy).unwrap(), b"# edited\n");
        // Everything around it stays refused.
        fs::write(h.home.join("uploads/other.txt"), "chat upload").unwrap();
        fs::write(h.home.join(format!("uploads/card-files/{ID}.txt")), "beside").unwrap();
        fs::create_dir_all(h.home.join(format!("uploads/card-files/{ID}/sub"))).unwrap();
        fs::write(h.home.join(format!("uploads/card-files/{ID}/sub/deeper.md")), "deeper").unwrap();
        for refused in [
            "ppm.db".to_owned(),
            "uploads/other.txt".to_owned(),
            format!("uploads/card-files/{ID}.txt"),
            format!("uploads/card-files/{ID}/sub/deeper.md"),
        ] {
            assert_eq!(h.system().bytes(&h.path(&refused)).unwrap_err().0, StatusCode::FORBIDDEN, "{refused}");
        }
        // An id no card file can have gets no exception, even for a file laid out the same way.
        for bad in ["0123456789ABCDEF0123456789ABCDEF", "0123456789abcdef", "0123456789abcdef0123456789abcdeg"] {
            fs::create_dir_all(h.home.join(format!("uploads/card-files/{bad}"))).unwrap();
            fs::write(h.home.join(format!("uploads/card-files/{bad}/plan.md")), "x").unwrap();
            let path = h.path(&format!("uploads/card-files/{bad}/plan.md"));
            assert!(card_view(&h.home, &path).is_none(), "{bad}");
            assert_eq!(h.system().bytes(&path).unwrap_err().0, StatusCode::FORBIDDEN, "{bad}");
        }
        // Saving never creates a file the card did not make.
        let new = h.path(&format!("uploads/card-files/{ID}/new.md"));
        assert!(h.system().write(&new, &b"x"[..]).is_err());
        assert!(!h.home.join(format!("uploads/card-files/{ID}/new.md")).exists());
        // A project root never takes the exception, even one that is the PPM home's parent.
        let project = Project::open(h.root.clone(), &h.home, "ppm-home", h.guard.clone()).unwrap();
        assert!(project.card_view(&copy).is_none());
    }

    /// PM point 1 of the A choice: every step from the PPM home down is checked; a link in place of any of
    /// `uploads`, `card-files`, `<id>` or the file is refused for reading and writing, and nothing it points at changes.
    #[test]
    fn a_link_in_place_of_any_step_is_refused() {
        for step in ["uploads", "uploads/card-files", &format!("uploads/card-files/{ID}"), &format!("uploads/card-files/{ID}/plan.md")] {
            let h = Home::new();
            // Elsewhere holds the same layout, so following the link would succeed.
            let elsewhere = h.root.join("elsewhere");
            let decoy = elsewhere.join(format!("uploads/card-files/{ID}"));
            fs::create_dir_all(&decoy).unwrap();
            fs::write(decoy.join("plan.md"), "DECOY").unwrap();
            let link_target = elsewhere.join(step);
            let placed = h.home.join(step);
            fs::rename(&placed, h.root.join("moved-aside")).unwrap();
            symlink(&link_target, &placed).unwrap();
            let copy = h.path(&format!("uploads/card-files/{ID}/plan.md"));
            assert_eq!(h.system().bytes(&copy).unwrap_err().0, StatusCode::FORBIDDEN, "{step}");
            assert_eq!(h.system().write(&copy, &b"x"[..]).unwrap_err().0, StatusCode::FORBIDDEN, "{step}");
            assert_eq!(fs::read_to_string(decoy.join("plan.md")).unwrap(), "DECOY", "{step}");
            // Making a copy through the link is refused too, and writes nothing there.
            let made = ensure_view_copy(&h.home, ID, "other.md", File::open(h.root.join("card.bin")).unwrap());
            if step.ends_with("plan.md") {
                assert!(made.is_ok());
            } else {
                assert!(made.is_err(), "{step}");
                assert!(!decoy.join("other.md").exists(), "{step}");
            }
            // Removing the card's copy never follows the link either.
            remove_view_copy(&h.home, ID);
            assert_eq!(fs::read_to_string(decoy.join("plan.md")).unwrap(), "DECOY", "{step}");
        }
    }
}
