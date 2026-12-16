//! Swapping a voice model's new folders in, and writing what says it is installed, as one step that is undone whole when
//! any part of it fails (ppm/177). A journal written before the first rename names every folder and file it will touch
//! and whether an old copy of it existed (`had_old`), so a crash part-way is undone at the next start from the journal
//! alone, never from guessing at `.old` and `.new` folders: a model installed for the first time leaves no `.old`, and a
//! crash while the old copies are being removed must finish the removal, not undo an install that already succeeded.
//!
//! Order: journal (`swapping`) → copy the old metadata files to `*.old` (each through a synced temporary file and a
//! rename, so a `.old` is always whole) → per folder `target`→`target.old`, `staged`→`target` → write the metadata →
//! journal (`committed`) → remove every `.old` → remove the journal.
//!
//! The journal is trusted only as far as the [`Scope`] the catalog gives: two phases, the component folders and the
//! metadata files, and no symbolic link on the way to any of them. A journal that is unreadable, names anything else, or
//! whose undo or clean-up fails is kept, and no other install or removal runs until it is dealt with ([`unresolved`]).
use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

const SWAPPING: &str = "swapping";
const COMMITTED: &str = "committed";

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

/// Every folder and file a transaction under `root` may touch, relative to it: what the catalog names, nothing a journal
/// says.
#[derive(Clone, Debug, Default)]
pub(crate) struct Scope {
    dirs: Vec<String>,
    files: Vec<String>,
}

impl Scope {
    /// Paths outside `root` are left out, so they can never be touched.
    pub(crate) fn new(root: &Path, dirs: &[PathBuf], files: &[PathBuf]) -> Scope {
        let keep = |ps: &[PathBuf]| ps.iter().filter_map(|p| rel(root, p).ok()).collect();
        Scope { dirs: keep(dirs), files: keep(files) }
    }
}

/// Test seams: where the step fails (and is undone) or where the process "dies" (nothing undone until [`recover`]).
/// Points are `backup:<n>` (half-way through copying the n-th old file), `rename:<n>` (the n-th folder, after its old copy
/// was moved aside), `write:<n>` (the n-th file), `after-renames` and `cleanup` (after the first old copy is removed).
/// `fail_undo: "restore"` fails the undo after its first file is put back.
#[derive(Default, Clone, Debug)]
pub(crate) struct Faults {
    pub fail: Option<String>,
    pub crash: Option<String>,
    pub fail_undo: Option<String>,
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

impl Stop {
    fn message(self) -> String {
        match self {
            Stop::Fail(e) => e,
            Stop::Crash => "crashed (test)".into(),
        }
    }
}

fn suffixed(p: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", p.display()))
}

fn old_of(p: &Path) -> PathBuf {
    suffixed(p, ".old")
}

/// A new temporary file beside `path`, named `<path>.<random>.tmp` and created exclusively: a symbolic link or file
/// already at that name fails the call instead of being written through.
fn create_temp(path: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    let tmp = suffixed(path, &format!(".{}.tmp", &uuid::Uuid::new_v4().simple().to_string()[..12]));
    let f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    Ok((tmp, f))
}

/// Removes temporary files an earlier write beside `path` left (`<name>.….tmp`, the `<name>.tmp` of older builds
/// included). A symbolic link among them is removed itself, never followed; a folder is left alone.
fn remove_temps(path: &Path) -> Result<(), String> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return Ok(()) };
    let prefix = format!("{}.", name.to_string_lossy());
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("could not read {}: {e}", dir.display())),
    };
    for e in entries.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with(&prefix) && n.ends_with(".tmp") && e.file_type().is_ok_and(|t| !t.is_dir()) {
            done_or_gone(std::fs::remove_file(e.path()), "remove", &e.path())?;
        }
    }
    Ok(())
}

fn sync_parent(path: &Path) {
    if let Some(dir) = path.parent() {
        // Best effort: makes a rename itself survive a power cut (not possible on Windows).
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
}

/// Writes `bytes` to `path` through a synced temporary file and a rename, so the file is either the old one or the new
/// one whole.
pub(crate) fn write_durable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let (tmp, mut f) = create_temp(path)?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all()).and_then(|()| {
        drop(f);
        std::fs::rename(&tmp, path)
    });
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    sync_parent(path);
    Ok(())
}

/// Copies `src` to `dst` the way [`write_durable`] writes: `dst` appears only once it is whole.
fn copy_durable(src: &Path, dst: &Path, faults: &Faults, n: usize) -> Result<(), Stop> {
    let bytes = std::fs::read(src).map_err(io)?;
    let (tmp, mut f) = create_temp(dst).map_err(io)?;
    let half = bytes.len() / 2;
    f.write_all(&bytes[..half]).map_err(io)?;
    point(faults, &format!("backup:{n}"))?;
    f.write_all(&bytes[half..]).map_err(io)?;
    f.sync_all().map_err(io)?;
    drop(f);
    std::fs::rename(&tmp, dst).map_err(io)?;
    sync_parent(dst);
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

/// `Ok` when it was done or there was nothing to do: an undo or a clean-up run again after a crash finds some of its
/// work already done.
fn done_or_gone(r: std::io::Result<()>, what: &str, p: &Path) -> Result<(), String> {
    match r {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("could not {what} {}: {e}", p.display())),
    }
}

fn rel(root: &Path, p: &Path) -> Result<String, String> {
    p.strip_prefix(root).map(|r| r.to_string_lossy().into_owned()).map_err(|_| format!("{} is outside {}", p.display(), root.display()))
}

fn is_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// `root/rel`, when no folder from `root` down to it, and none of the names an install puts beside it (`.old`, the staged
/// `.new`, the unpacked `.new-unpack`), is a symbolic link: one would take a write, a rename or a removal somewhere else.
fn resolved(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let mut p = root.to_path_buf();
    if is_link(&p) {
        return Err(format!("{} is a symbolic link", p.display()));
    }
    for c in Path::new(rel).components() {
        let Component::Normal(name) = c else { return Err(format!("{rel} is not a plain relative path")) };
        p.push(name);
        if is_link(&p) {
            return Err(format!("{} is a symbolic link", p.display()));
        }
    }
    for beside in [old_of(&p), suffixed(&p, ".new"), suffixed(&p, ".new-unpack")] {
        if is_link(&beside) {
            return Err(format!("{} is a symbolic link", beside.display()));
        }
    }
    Ok(p)
}

/// `path`, when it is `root` or under it and nothing on the way is a symbolic link ([`resolved`]): checked before an
/// install creates, downloads into, probes in or removes anything there.
pub(crate) fn checked(root: &Path, path: &Path) -> Result<PathBuf, String> {
    resolved(root, &rel(root, path)?)
}

/// The journal as far as the scope allows it: one of the two phases, and only folders and files the catalog names.
fn check(root: &Path, scope: &Scope, j: &Journal) -> Result<(), String> {
    if j.phase != SWAPPING && j.phase != COMMITTED {
        return Err(format!("names an unknown phase {:?}", j.phase));
    }
    for (items, allowed, kind) in [(&j.dirs, &scope.dirs, "folder"), (&j.files, &scope.files, "file")] {
        for item in items {
            if !allowed.contains(&item.path) {
                return Err(format!("names {:?}, which is not a voice model {kind}", item.path));
            }
            resolved(root, &item.path)?;
        }
    }
    Ok(())
}

fn save(journal_path: &Path, j: &Journal) -> std::io::Result<()> {
    write_durable(journal_path, &serde_json::to_vec(j).unwrap_or_default())
}

/// Whether a journal is waiting to be finished or undone: until it is, no install or removal may run.
pub(crate) fn unresolved(journal_path: &Path) -> bool {
    exists(journal_path)
}

/// Swaps `swaps` in and writes `writes`, all under `root` (the voice reply folder) and within `scope`, journalled in
/// `journal_path`. Refused while an earlier journal is unresolved. On `Err` everything is as it was before, unless putting
/// it back failed too (the error says so, and the journal is kept for [`recover`]) or a test asked for a crash.
pub(crate) fn commit(root: &Path, journal_path: &Path, scope: &Scope, swaps: &[Swap], writes: &[FileWrite], faults: &Faults) -> Result<(), String> {
    if unresolved(journal_path) {
        return Err("an earlier voice model install was interrupted and is not finished or undone yet".into());
    }
    let mut journal = Journal {
        phase: SWAPPING.into(),
        dirs: swaps.iter().map(|s| Ok(Item { path: rel(root, &s.target)?, had_old: exists(&s.target) })).collect::<Result<_, String>>()?,
        files: writes.iter().map(|w| Ok(Item { path: rel(root, &w.path)?, had_old: exists(&w.path) })).collect::<Result<_, String>>()?,
    };
    check(root, scope, &journal)?;
    // A `.old` left from before would be taken for this step's old copy by an undo; a temporary file left from before is
    // only removed (never written through).
    remove_temps(journal_path)?;
    for item in &journal.dirs {
        let p = root.join(&item.path);
        done_or_gone(std::fs::remove_dir_all(old_of(&p)), "remove", &old_of(&p))?;
    }
    for item in &journal.files {
        let p = root.join(&item.path);
        done_or_gone(std::fs::remove_file(old_of(&p)), "remove", &old_of(&p))?;
        remove_temps(&p)?;
    }
    save(journal_path, &journal).map_err(|e| e.to_string())?;
    let steps = (|| -> Result<(), Stop> {
        for (n, (item, w)) in journal.files.iter().zip(writes).enumerate() {
            if item.had_old {
                copy_durable(&w.path, &old_of(&w.path), faults, n)?;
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
        Err(Stop::Fail(e)) => return Err(undo(root, journal_path, &journal, faults, e)),
        Ok(()) => {}
    }
    journal.phase = COMMITTED.into();
    if let Err(e) = save(journal_path, &journal) {
        // The metadata is written but not marked committed (the journal on disk still says swapping): undo it all, so
        // no half-recorded install remains.
        journal.phase = SWAPPING.into();
        return Err(undo(root, journal_path, &journal, faults, e.to_string()));
    }
    match clean_up(root, journal_path, &journal, faults) {
        Err(Stop::Crash) => Err("crashed (test)".into()),
        Err(Stop::Fail(e)) => {
            // The install stands; the journal stays, and the clean-up is finished before the next install or removal.
            plog!(Warn, "tts", "", "a voice model was installed, but removing its old copies failed (retried before the next change): {e}");
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

/// Undoes a failed step; the error to answer with. The journal goes only once everything is back.
fn undo(root: &Path, journal_path: &Path, j: &Journal, faults: &Faults, e: String) -> String {
    match roll_back(root, j, faults) {
        Ok(()) => {
            // Left behind, it is only undone again (finding everything back) before the next change.
            let _ = std::fs::remove_file(journal_path);
            e
        }
        Err(e2) => format!("{e}; putting the previous files back failed too, retried before the next change: {e2}"),
    }
}

/// Puts every folder and file back as the journal found them. Run again after it stopped part-way, it finishes the job.
fn roll_back(root: &Path, j: &Journal, faults: &Faults) -> Result<(), String> {
    for (n, item) in j.files.iter().enumerate() {
        let path = root.join(&item.path);
        // Covers the copy to `.old` too (`<name>.old.….tmp`).
        remove_temps(&path)?;
        if item.had_old {
            // No `.old` means the old file was never overwritten (the writes come after every copy is whole), or it was
            // already put back.
            if exists(&old_of(&path)) {
                std::fs::rename(old_of(&path), &path).map_err(|e| format!("could not put back {}: {e}", path.display()))?;
            }
        } else {
            done_or_gone(std::fs::remove_file(&path), "remove", &path)?;
        }
        if n == 0 && faults.fail_undo.as_deref() == Some("restore") {
            return Err("failed at restore (test)".into());
        }
    }
    for item in j.dirs.iter().rev() {
        let target = root.join(&item.path);
        if item.had_old {
            // No `.old` means the old folder was never moved aside, or was already put back: it is the target.
            if exists(&old_of(&target)) {
                done_or_gone(std::fs::remove_dir_all(&target), "remove", &target)?;
                std::fs::rename(old_of(&target), &target).map_err(|e| format!("could not put back {}: {e}", target.display()))?;
            }
        } else {
            done_or_gone(std::fs::remove_dir_all(&target), "remove", &target)?;
        }
        let staged = suffixed(&target, ".new");
        done_or_gone(std::fs::remove_dir_all(&staged), "remove", &staged)?;
    }
    Ok(())
}

fn clean_up(root: &Path, journal_path: &Path, j: &Journal, faults: &Faults) -> Result<(), Stop> {
    let mut first = true;
    for item in j.dirs.iter().filter(|i| i.had_old) {
        let old = old_of(&root.join(&item.path));
        done_or_gone(std::fs::remove_dir_all(&old), "remove", &old).map_err(Stop::Fail)?;
        if std::mem::take(&mut first) {
            point(faults, "cleanup")?;
        }
    }
    for item in j.files.iter().filter(|i| i.had_old) {
        let old = old_of(&root.join(&item.path));
        done_or_gone(std::fs::remove_file(&old), "remove", &old).map_err(Stop::Fail)?;
    }
    std::fs::remove_file(journal_path).map_err(io)
}

/// At start and before any install or removal: an install interrupted while swapping is undone, one interrupted after it
/// was committed has its old copies removed. `Ok(None)` when there was nothing to do, `Ok(Some(what was done))`, or `Err`
/// with the journal kept: unreadable, outside the scope, or its undo or clean-up failed (tried again next time).
pub(crate) fn recover(root: &Path, journal_path: &Path, scope: &Scope) -> Result<Option<&'static str>, String> {
    recover_with(root, journal_path, scope, &Faults::default())
}

fn recover_with(root: &Path, journal_path: &Path, scope: &Scope, faults: &Faults) -> Result<Option<&'static str>, String> {
    if !unresolved(journal_path) {
        return Ok(None);
    }
    let kept = |why: String| format!("the voice model install journal {} {why}; it is kept, and installs and removals wait until it is dealt with", journal_path.display());
    if is_link(journal_path) {
        return Err(kept("is a symbolic link".into()));
    }
    let text = std::fs::read(journal_path).map_err(|e| kept(format!("cannot be read ({e})")))?;
    // `commit` writes it whole or not at all, so an unreadable one is not one it wrote.
    let j = serde_json::from_slice::<Journal>(&text).map_err(|e| kept(format!("is not one PPM wrote ({e})")))?;
    check(root, scope, &j).map_err(kept)?;
    if j.phase == COMMITTED {
        clean_up(root, journal_path, &j, faults).map_err(|e| kept(format!("could not be finished ({})", e.message())))?;
        Ok(Some("finished"))
    } else {
        roll_back(root, &j, faults).map_err(|e| kept(format!("could not be undone ({e})")))?;
        std::fs::remove_file(journal_path).map_err(|e| kept(format!("was undone but could not be removed ({e})")))?;
        Ok(Some("rolled back"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        dir: tempfile::TempDir,
        root: PathBuf,
        journal: PathBuf,
        scope: Scope,
    }

    impl Fixture {
        fn commit(&self, swaps: &[Swap], writes: &[FileWrite], faults: Faults) -> Result<(), String> {
            commit(&self.root, &self.journal, &self.scope, swaps, writes, &faults)
        }
        fn recover(&self) -> Result<Option<&'static str>, String> {
            recover(&self.root, &self.journal, &self.scope)
        }
    }

    fn fail(at: &str) -> Faults {
        Faults { fail: Some(at.into()), ..Default::default() }
    }

    fn crash(at: &str) -> Faults {
        Faults { crash: Some(at.into()), ..Default::default() }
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
        let scope = Scope::new(&root, &[root.join("lib"), root.join("models/m")], &[root.join("meta-a.json"), root.join("meta-b.json")]);
        (Fixture { dir, root, journal, scope }, swaps, writes)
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
                if p.is_dir() && !is_link(&p) {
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
        assert_eq!(std::fs::read(f.root.join("meta-a.json")).unwrap(), b"A0", "old metadata is back, byte for byte");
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
        f.commit(&swaps, &writes, Faults::default()).unwrap();
        assert_installed(&f);
    }

    #[test]
    fn a_failed_second_metadata_write_undoes_the_first_write_and_every_folder() {
        let (f, swaps, writes) = fixture();
        let err = f.commit(&swaps, &writes, fail("write:1")).unwrap_err();
        assert!(err.contains("write:1"), "{err}");
        assert_as_before(&f);
    }

    #[test]
    fn a_failed_first_metadata_write_undoes_every_folder() {
        let (f, swaps, writes) = fixture();
        f.commit(&swaps, &writes, fail("write:0")).unwrap_err();
        assert_as_before(&f);
    }

    #[test]
    fn a_failed_second_rename_puts_the_first_folder_back() {
        let (f, swaps, writes) = fixture();
        f.commit(&swaps, &writes, fail("rename:1")).unwrap_err();
        assert_as_before(&f);
    }

    #[test]
    fn a_crash_after_the_last_rename_is_undone_at_start_even_for_a_folder_that_had_no_old_copy() {
        let (f, swaps, writes) = fixture();
        f.commit(&swaps, &writes, crash("after-renames")).unwrap_err();
        // What a guess from `.old`/`.new` would miss: the fresh folder is in place with nothing beside it.
        assert!(f.root.join("models/m/f").exists() && !f.root.join("models/m.old").exists() && !f.root.join("models/m.new").exists());
        assert_eq!(f.recover(), Ok(Some("rolled back")));
        assert_as_before(&f);
    }

    #[test]
    fn a_crash_while_removing_the_old_copies_finishes_the_install_at_start_and_never_undoes_it() {
        let (f, swaps, writes) = fixture();
        std::fs::create_dir_all(f.root.join("models/m")).unwrap();
        std::fs::write(f.root.join("models/m/f"), "M0").unwrap();
        f.commit(&swaps, &writes, crash("cleanup")).unwrap_err();
        assert!(f.root.join("models/m.old").exists(), "the second old copy is still there");
        assert_eq!(f.recover(), Ok(Some("finished")));
        assert_installed(&f);
    }

    #[test]
    fn a_crash_before_any_rename_is_undone_and_no_journal_means_nothing_to_do() {
        let (f, swaps, writes) = fixture();
        f.commit(&swaps, &writes, crash("rename:0")).unwrap_err();
        assert!(f.root.join("lib.old").exists() && !f.root.join("lib").exists(), "died with the library moved aside");
        assert_eq!(f.recover(), Ok(Some("rolled back")));
        assert_as_before(&f);
        assert_eq!(f.recover(), Ok(None));
    }

    #[test]
    fn a_crash_half_way_through_copying_an_old_file_never_puts_a_partial_copy_back() {
        let (f, swaps, writes) = fixture();
        let original = b"{\"supertonic-3\":{\"at\":\"2026-12-01T00:00:00Z\"}}".to_vec();
        std::fs::write(f.root.join("meta-a.json"), &original).unwrap();
        f.commit(&swaps, &writes, crash("backup:0")).unwrap_err();
        assert!(!f.root.join("meta-a.json.old").exists(), "no `.old` until the copy is whole");
        let temps = || listing(&f.root).into_iter().filter(|p| p.ends_with(".tmp")).collect::<Vec<_>>();
        let cut = temps();
        assert!(cut.len() == 1 && cut[0].starts_with("meta-a.json.old."), "{cut:?}");
        assert!(std::fs::read(f.root.join(&cut[0])).unwrap().len() < original.len(), "the cut copy is only the temporary file");
        assert_eq!(f.recover(), Ok(Some("rolled back")));
        assert_eq!(std::fs::read(f.root.join("meta-a.json")).unwrap(), original, "the original, byte for byte");
        assert!(temps().is_empty() && !f.journal.exists());
        // And failing there (not dying) is undone at once, the same way.
        f.commit(&swaps, &writes, fail("backup:0")).unwrap_err();
        assert_eq!(std::fs::read(f.root.join("meta-a.json")).unwrap(), original);
        assert!(temps().is_empty() && !f.journal.exists());
    }

    #[test]
    fn an_undo_that_fails_keeps_the_journal_blocks_the_next_commit_and_is_finished_by_recover() {
        let (f, swaps, writes) = fixture();
        let err = f.commit(&swaps, &writes, Faults { fail: Some("write:1".into()), fail_undo: Some("restore".into()), ..Default::default() }).unwrap_err();
        assert!(err.contains("write:1") && err.contains("restore"), "{err}");
        assert!(f.journal.exists(), "kept for the retry");
        let again = f.commit(&swaps, &writes, Faults::default()).unwrap_err();
        assert!(again.contains("not finished or undone"), "{again}");
        assert!(f.journal.exists(), "never overwritten by the refused commit");
        assert_eq!(f.recover(), Ok(Some("rolled back")));
        assert_as_before(&f);
    }

    #[test]
    fn a_recover_whose_undo_fails_keeps_the_journal_and_the_next_one_finishes() {
        let (f, swaps, writes) = fixture();
        f.commit(&swaps, &writes, crash("after-renames")).unwrap_err();
        let err = recover_with(&f.root, &f.journal, &f.scope, &Faults { fail_undo: Some("restore".into()), ..Default::default() }).unwrap_err();
        assert!(err.contains("could not be undone") && err.contains("kept"), "{err}");
        assert!(f.journal.exists());
        assert_eq!(f.recover(), Ok(Some("rolled back")));
        assert_as_before(&f);
    }

    #[test]
    fn a_failed_clean_up_keeps_the_install_and_the_journal_until_recover_finishes_it() {
        let (f, swaps, writes) = fixture();
        std::fs::create_dir_all(f.root.join("models/m")).unwrap();
        std::fs::write(f.root.join("models/m/f"), "M0").unwrap();
        f.commit(&swaps, &writes, fail("cleanup")).unwrap();
        assert!(f.journal.exists() && f.root.join("models/m.old").exists(), "the journal waits for the rest of the clean-up");
        assert!(f.commit(&swaps, &writes, Faults::default()).is_err(), "nothing else is committed meanwhile");
        let err = recover_with(&f.root, &f.journal, &f.scope, &fail("cleanup")).unwrap_err();
        assert!(err.contains("could not be finished"), "{err}");
        assert!(f.journal.exists());
        assert_eq!(f.recover(), Ok(Some("finished")));
        assert_installed(&f);
    }

    /// A folder beside the voice folder, holding what a journal outside the scope would point at.
    fn outside(f: &Fixture) -> PathBuf {
        let out = f.dir.path().join("outside");
        std::fs::create_dir_all(out.join("m")).unwrap();
        std::fs::write(out.join("m/keep"), "K").unwrap();
        std::fs::write(out.join("keep.json"), "J").unwrap();
        out
    }

    fn assert_outside_untouched(out: &Path) {
        assert_eq!(read(&out.join("m/keep")).as_deref(), Some("K"));
        assert_eq!(read(&out.join("keep.json")).as_deref(), Some("J"));
        assert_eq!(listing(out), ["keep.json", "m", "m/keep"]);
    }

    #[test]
    fn a_journal_naming_anything_outside_the_scope_is_kept_and_touches_nothing() {
        let (f, swaps, writes) = fixture();
        let out = outside(&f);
        let before = listing(&f.root);
        for journal in [
            r#"{"phase":"swapping","dirs":[{"path":"../outside/m","had_old":false}],"files":[]}"#,
            r#"{"phase":"swapping","dirs":[],"files":[{"path":"../outside/keep.json","had_old":false}]}"#,
            r#"{"phase":"committed","dirs":[{"path":"../outside/m","had_old":true}],"files":[]}"#,
            r#"{"phase":"swapping","dirs":[{"path":"/etc","had_old":false}],"files":[]}"#,
            r#"{"phase":"swapping","dirs":[{"path":"lib/../../outside/m","had_old":false}],"files":[]}"#,
            r#"{"phase":"swapping","dirs":[{"path":"meta-a.json","had_old":false}],"files":[]}"#,
            r#"{"phase":"undo-everything","dirs":[{"path":"lib","had_old":false}],"files":[]}"#,
            r#"{cut"#,
        ] {
            std::fs::write(&f.journal, journal).unwrap();
            let err = f.recover().unwrap_err();
            assert!(err.contains("kept"), "{journal}: {err}");
            assert_eq!(read(&f.journal).as_deref(), Some(journal), "the journal is kept as it was");
            assert!(f.commit(&swaps, &writes, Faults::default()).is_err(), "{journal}: no commit while it waits");
            assert_outside_untouched(&out);
            let mut now = listing(&f.root);
            now.retain(|p| p != "txn.json");
            assert_eq!(now, before, "{journal}: nothing under the voice folder moved");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_journal_reaching_through_a_symbolic_link_is_kept_and_touches_nothing() {
        let (f, swaps, writes) = fixture();
        let out = outside(&f);
        // `models` points outside: `models/m` is in the scope, but undoing it would remove `outside/m`.
        std::fs::remove_dir_all(f.root.join("models")).unwrap();
        std::os::unix::fs::symlink(&out, f.root.join("models")).unwrap();
        std::fs::write(&f.journal, r#"{"phase":"swapping","dirs":[{"path":"models/m","had_old":false}],"files":[]}"#).unwrap();
        let err = f.recover().unwrap_err();
        assert!(err.contains("symbolic link"), "{err}");
        assert!(f.journal.exists());
        assert_outside_untouched(&out);
        // A commit through it is refused before it writes anything.
        std::fs::remove_file(&f.journal).unwrap();
        let err = f.commit(&swaps, &writes, Faults::default()).unwrap_err();
        assert!(err.contains("symbolic link"), "{err}");
        assert!(!f.journal.exists());
        assert_outside_untouched(&out);
        assert_eq!(read(&f.root.join("lib/f")).as_deref(), Some("L0"));
    }

    #[cfg(unix)]
    #[test]
    fn temporary_files_left_as_symbolic_links_are_removed_never_written_through() {
        let (f, swaps, writes) = fixture();
        let out = outside(&f);
        // The fixed names older builds wrote through, the journal's included: each points at a file outside.
        for (name, target) in [("txn.json.tmp", "keep.json"), ("meta-a.json.tmp", "m/keep"), ("meta-a.json.old.tmp", "keep.json"), ("meta-b.json.x.tmp", "m/keep")] {
            std::os::unix::fs::symlink(out.join(target), f.root.join(name)).unwrap();
        }
        f.commit(&swaps, &writes, Faults::default()).unwrap();
        assert_outside_untouched(&out);
        assert_installed(&f);
        // A temporary name is new each time and created exclusively: one already there (a link) fails, never followed.
        let p = f.root.join("meta-a.json");
        let (tmp, _file) = create_temp(&p).unwrap();
        assert!(tmp.file_name().unwrap().to_string_lossy().starts_with("meta-a.json.") && tmp.extension().unwrap() == "tmp");
        drop(_file);
        std::fs::remove_file(&tmp).unwrap();
        std::os::unix::fs::symlink(out.join("keep.json"), &tmp).unwrap();
        assert!(std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).is_err(), "create_new refuses an existing link");
        assert_outside_untouched(&out);
    }

    #[test]
    fn a_commit_outside_the_scope_is_refused_before_anything_is_written() {
        let (f, mut swaps, writes) = fixture();
        swaps.push(Swap { staged: f.root.join("other.new"), target: f.root.join("other") });
        let err = f.commit(&swaps, &writes, Faults::default()).unwrap_err();
        assert!(err.contains("not a voice model folder"), "{err}");
        assert!(!f.journal.exists());
        assert_eq!(read(&f.root.join("lib/f")).as_deref(), Some("L0"));
    }
}
