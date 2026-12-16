//! Swapping a voice model's new folders in, and writing what says it is installed, as one step that is undone whole when
//! any part of it fails (ppm/177). A journal written before the first rename names every folder and file it will touch
//! and whether an old copy of it existed (`had_old`), so a crash part-way is undone at the next start from the journal
//! alone, never from guessing at `.old` and `.new` folders: a model installed for the first time leaves no `.old`, and a
//! crash while the old copies are being removed must finish the removal, not undo an install that already succeeded.
//!
//! Order: journal (`swapping`) → copy the old metadata files to `*.old` → per folder `target`→`target.old`, `staged`→
//! `target` → write the metadata → journal (`committed`) → remove every `.old` → remove the journal.
use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// A staged folder that replaces `target`.
pub(crate) struct Swap {
    pub staged: PathBuf,
    pub target: PathBuf,
}

/// A file written whole as part of the install.
pub(crate) struct FileWrite {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
}

/// Test seams: where the step fails (and is undone) or where the process "dies" (nothing undone until [`recover`]).
/// Points are `rename:<n>` (the n-th folder, after its old copy was moved aside), `write:<n>` (the n-th file),
/// `after-renames` and `cleanup` (after the first old copy is removed).
#[derive(Default, Clone, Debug)]
pub(crate) struct Faults {
    pub fail: Option<String>,
    pub crash: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Item {
    /// Relative to the voice reply folder.
    path: String,
    had_old: bool,
}

#[derive(Serialize, Deserialize, Debug)]
struct Journal {
    phase: String,
    dirs: Vec<Item>,
    files: Vec<Item>,
}

enum Stop {
    Fail(String),
    Crash,
}

fn old_of(p: &Path) -> PathBuf {
    PathBuf::from(format!("{}.old", p.display()))
}

fn tmp_of(p: &Path) -> PathBuf {
    PathBuf::from(format!("{}.tmp", p.display()))
}

/// Writes `bytes` to `path` through a synced temporary file and a rename, so the file is either the old one or the new
/// one whole.
pub(crate) fn write_durable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = tmp_of(path);
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    if let Some(dir) = path.parent() {
        // Best effort: makes the rename itself survive a power cut (not possible on Windows).
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

fn point(faults: &Faults, at: &str) -> Result<(), Stop> {
    if faults.crash.as_deref() == Some(at) {
        return Err(Stop::Crash);
    }
    if faults.fail.as_deref() == Some(at) {
        return Err(Stop::Fail(format!("failed at {at} (test)")));
    }
    Ok(())
}

fn io(e: std::io::Error) -> Stop {
    Stop::Fail(e.to_string())
}

fn rel(root: &Path, p: &Path) -> Result<String, String> {
    p.strip_prefix(root).map(|r| r.to_string_lossy().into_owned()).map_err(|_| format!("{} is outside {}", p.display(), root.display()))
}

fn save(journal_path: &Path, j: &Journal) -> std::io::Result<()> {
    write_durable(journal_path, &serde_json::to_vec(j).unwrap_or_default())
}

/// Swaps `swaps` in and writes `writes`, all under `root` (the voice reply folder), journalled in `journal_path`.
/// On `Err` everything is as it was before, unless a test asked for a crash.
pub(crate) fn commit(root: &Path, journal_path: &Path, swaps: &[Swap], writes: &[FileWrite], faults: &Faults) -> Result<(), String> {
    let mut journal = Journal {
        phase: "swapping".into(),
        dirs: swaps.iter().map(|s| Ok(Item { path: rel(root, &s.target)?, had_old: s.target.exists() })).collect::<Result<_, String>>()?,
        files: writes.iter().map(|w| Ok(Item { path: rel(root, &w.path)?, had_old: w.path.exists() })).collect::<Result<_, String>>()?,
    };
    save(journal_path, &journal).map_err(|e| e.to_string())?;
    let steps = (|| -> Result<(), Stop> {
        for (item, w) in journal.files.iter().zip(writes) {
            if item.had_old {
                std::fs::copy(&w.path, old_of(&w.path)).map_err(io)?;
                std::fs::File::open(old_of(&w.path)).and_then(|f| f.sync_all()).map_err(io)?;
            }
        }
        for (n, (item, s)) in journal.dirs.iter().zip(swaps).enumerate() {
            if item.had_old {
                std::fs::rename(&s.target, old_of(&s.target)).map_err(io)?;
            }
            point(faults, &format!("rename:{n}"))?;
            if let Some(parent) = s.target.parent() {
                std::fs::create_dir_all(parent).map_err(io)?;
            }
            std::fs::rename(&s.staged, &s.target).map_err(io)?;
        }
        point(faults, "after-renames")?;
        for (n, w) in writes.iter().enumerate() {
            point(faults, &format!("write:{n}"))?;
            write_durable(&w.path, &w.bytes).map_err(io)?;
        }
        Ok(())
    })();
    match steps {
        Err(Stop::Crash) => return Err("crashed (test)".into()),
        Err(Stop::Fail(e)) => {
            roll_back(root, &journal);
            let _ = std::fs::remove_file(journal_path);
            return Err(e);
        }
        Ok(()) => {}
    }
    journal.phase = "committed".into();
    if let Err(e) = save(journal_path, &journal) {
        // The metadata is written but not marked committed: undo it all, so no half-recorded install remains.
        journal.phase = "swapping".into();
        roll_back(root, &journal);
        let _ = std::fs::remove_file(journal_path);
        return Err(e.to_string());
    }
    match clean_up(root, journal_path, &journal, faults) {
        Err(Stop::Crash) => Err("crashed (test)".into()),
        // The install stands; a leftover `.old` is removed at the next start.
        _ => Ok(()),
    }
}

/// Puts every folder and file back as the journal found them.
fn roll_back(root: &Path, j: &Journal) {
    for item in &j.files {
        let path = root.join(&item.path);
        let _ = std::fs::remove_file(tmp_of(&path));
        if item.had_old {
            if old_of(&path).exists() {
                let _ = std::fs::rename(old_of(&path), &path);
            }
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
    for item in j.dirs.iter().rev() {
        let target = root.join(&item.path);
        if item.had_old {
            // No `.old` means the old folder was never moved aside: it is still the target.
            if old_of(&target).exists() {
                let _ = std::fs::remove_dir_all(&target);
                let _ = std::fs::rename(old_of(&target), &target);
            }
        } else {
            let _ = std::fs::remove_dir_all(&target);
        }
        let _ = std::fs::remove_dir_all(PathBuf::from(format!("{}.new", target.display())));
    }
}

fn clean_up(root: &Path, journal_path: &Path, j: &Journal, faults: &Faults) -> Result<(), Stop> {
    let mut first = true;
    for item in j.dirs.iter().filter(|i| i.had_old) {
        let old = old_of(&root.join(&item.path));
        if old.exists() {
            std::fs::remove_dir_all(&old).map_err(io)?;
        }
        if std::mem::take(&mut first) {
            point(faults, "cleanup")?;
        }
    }
    for item in j.files.iter().filter(|i| i.had_old) {
        let _ = std::fs::remove_file(old_of(&root.join(&item.path)));
    }
    std::fs::remove_file(journal_path).map_err(io)
}

/// At start, before anything reads which models are installed: an install interrupted while swapping is undone, one
/// interrupted after it was committed has its old copies removed. What was done, if anything.
pub(crate) fn recover(root: &Path, journal_path: &Path) -> Option<&'static str> {
    let text = std::fs::read_to_string(journal_path).ok()?;
    let Ok(j) = serde_json::from_str::<Journal>(&text) else {
        // Unreadable: written by nothing but `commit`, so it was cut while being written, before any rename.
        let _ = std::fs::remove_file(journal_path);
        return Some("dropped an unreadable journal");
    };
    if j.phase == "committed" {
        let _ = clean_up(root, journal_path, &j, &Faults::default());
        let _ = std::fs::remove_file(journal_path);
        Some("finished")
    } else {
        roll_back(root, &j);
        let _ = std::fs::remove_file(journal_path);
        Some("rolled back")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        journal: PathBuf,
    }

    /// `root/lib` (old "L0"), `root/models/m` absent (fresh), `root/meta-a.json` old "A0", `root/meta-b.json` absent;
    /// staged `lib.new` ("L1") and `models/m.new` ("M1").
    fn fixture() -> (Fixture, Vec<Swap>, Vec<FileWrite>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tts");
        for (d, v) in [("lib", "L0"), ("lib.new", "L1"), ("models/m.new", "M1")] {
            std::fs::create_dir_all(root.join(d)).unwrap();
            std::fs::write(root.join(d).join("f"), v).unwrap();
        }
        std::fs::write(root.join("meta-a.json"), "A0").unwrap();
        let swaps = vec![Swap { staged: root.join("lib.new"), target: root.join("lib") }, Swap { staged: root.join("models/m.new"), target: root.join("models/m") }];
        let writes = vec![FileWrite { path: root.join("meta-a.json"), bytes: b"A1".to_vec() }, FileWrite { path: root.join("meta-b.json"), bytes: b"B1".to_vec() }];
        let journal = root.join("txn.json");
        (Fixture { _dir: dir, root, journal }, swaps, writes)
    }

    fn read(p: &Path) -> Option<String> {
        std::fs::read_to_string(p).ok()
    }

    /// Every entry under `root`, sorted, for "nothing else is left".
    fn listing(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                out.push(p.strip_prefix(base).unwrap().to_string_lossy().into_owned());
                if p.is_dir() {
                    walk(base, &p, out);
                }
            }
        }
        walk(root, root, &mut out);
        out.sort();
        out
    }

    fn assert_as_before(f: &Fixture) {
        assert_eq!(read(&f.root.join("lib/f")).as_deref(), Some("L0"), "the old library is back");
        assert!(!f.root.join("models/m").exists(), "a folder that had no old copy is removed");
        assert_eq!(read(&f.root.join("meta-a.json")).as_deref(), Some("A0"), "old metadata is back");
        assert!(!f.root.join("meta-b.json").exists(), "metadata that did not exist is removed");
        let left = listing(&f.root);
        assert!(left.iter().all(|p| ["lib", "lib/f", "meta-a.json", "models", "lib.new", "lib.new/f"].contains(&p.as_str())), "{left:?}");
        assert!(!f.journal.exists());
    }

    fn assert_installed(f: &Fixture) {
        assert_eq!(read(&f.root.join("lib/f")).as_deref(), Some("L1"));
        assert_eq!(read(&f.root.join("models/m/f")).as_deref(), Some("M1"));
        assert_eq!(read(&f.root.join("meta-a.json")).as_deref(), Some("A1"));
        assert_eq!(read(&f.root.join("meta-b.json")).as_deref(), Some("B1"));
        assert_eq!(listing(&f.root), ["lib", "lib/f", "meta-a.json", "meta-b.json", "models", "models/m", "models/m/f"]);
    }

    #[test]
    fn a_commit_swaps_every_folder_writes_the_metadata_and_leaves_no_old_copy() {
        let (f, swaps, writes) = fixture();
        commit(&f.root, &f.journal, &swaps, &writes, &Faults::default()).unwrap();
        assert_installed(&f);
    }

    #[test]
    fn a_failed_second_metadata_write_undoes_the_first_write_and_every_folder() {
        let (f, swaps, writes) = fixture();
        let err = commit(&f.root, &f.journal, &swaps, &writes, &Faults { fail: Some("write:1".into()), ..Default::default() }).unwrap_err();
        assert!(err.contains("write:1"), "{err}");
        assert_as_before(&f);
    }

    #[test]
    fn a_failed_first_metadata_write_undoes_every_folder() {
        let (f, swaps, writes) = fixture();
        commit(&f.root, &f.journal, &swaps, &writes, &Faults { fail: Some("write:0".into()), ..Default::default() }).unwrap_err();
        assert_as_before(&f);
    }

    #[test]
    fn a_failed_second_rename_puts_the_first_folder_back() {
        let (f, swaps, writes) = fixture();
        commit(&f.root, &f.journal, &swaps, &writes, &Faults { fail: Some("rename:1".into()), ..Default::default() }).unwrap_err();
        assert_as_before(&f);
    }

    #[test]
    fn a_crash_after_the_last_rename_is_undone_at_start_even_for_a_folder_that_had_no_old_copy() {
        let (f, swaps, writes) = fixture();
        commit(&f.root, &f.journal, &swaps, &writes, &Faults { crash: Some("after-renames".into()), ..Default::default() }).unwrap_err();
        // What a guess from `.old`/`.new` would miss: the fresh folder is in place with nothing beside it.
        assert!(f.root.join("models/m/f").exists() && !f.root.join("models/m.old").exists() && !f.root.join("models/m.new").exists());
        assert_eq!(recover(&f.root, &f.journal), Some("rolled back"));
        assert_as_before(&f);
    }

    #[test]
    fn a_crash_while_removing_the_old_copies_finishes_the_install_at_start_and_never_undoes_it() {
        let (f, swaps, writes) = fixture();
        std::fs::create_dir_all(f.root.join("models/m")).unwrap();
        std::fs::write(f.root.join("models/m/f"), "M0").unwrap();
        commit(&f.root, &f.journal, &swaps, &writes, &Faults { crash: Some("cleanup".into()), ..Default::default() }).unwrap_err();
        assert!(f.root.join("models/m.old").exists(), "the second old copy is still there");
        assert_eq!(recover(&f.root, &f.journal), Some("finished"));
        assert_installed(&f);
    }

    #[test]
    fn a_crash_before_any_rename_is_undone_and_no_journal_means_nothing_to_do() {
        let (f, swaps, writes) = fixture();
        commit(&f.root, &f.journal, &swaps, &writes, &Faults { crash: Some("rename:0".into()), ..Default::default() }).unwrap_err();
        assert!(f.root.join("lib.old").exists() && !f.root.join("lib").exists(), "died with the library moved aside");
        assert_eq!(recover(&f.root, &f.journal), Some("rolled back"));
        assert_as_before(&f);
        assert_eq!(recover(&f.root, &f.journal), None);
        std::fs::write(&f.journal, "{cut").unwrap();
        assert_eq!(recover(&f.root, &f.journal), Some("dropped an unreadable journal"));
        assert!(!f.journal.exists());
    }
}
