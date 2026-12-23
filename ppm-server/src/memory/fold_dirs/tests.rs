use super::*;
use crate::memory::status::project_key;
use std::collections::{BTreeMap, BTreeSet};

const APP: &str = "C:\\P284\\Work\\MyApp";
/// What TypeScript PPM 0.27.4 names this project's folder on Windows (`memory-paths.ts`, run on this path).
const TS: &str = "9da3e70950253af2";
/// What 0.28.0-beta.1 named it.
const BETA: &str = "8b37c261ae674a9c";

fn memory(source: &str, body: &str) -> String {
    format!("---\nname: n\ndescription: d\ntype: project\nsource: {source}\ncreated: c\nupdated: u\n---\n{body}\n")
}

struct Store(tempfile::TempDir);
impl Store {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn dir(&self, key: &str) -> PathBuf {
        self.0.path().join("projects").join(key)
    }
    fn put(&self, key: &str, path: &str, files: &[(&str, &str)]) {
        fs::create_dir_all(self.dir(key)).unwrap();
        fs::write(self.dir(key).join("project.json"), serde_json::json!({ "path": path }).to_string()).unwrap();
        for (name, text) in files {
            fs::write(self.dir(key).join(name), text).unwrap();
        }
    }
    /// Every file, as `folder/name` → text.
    fn files(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for dir in fs::read_dir(self.0.path().join("projects")).unwrap().flatten() {
            for file in fs::read_dir(dir.path()).unwrap().flatten().filter(|f| f.path().is_file()) {
                let name = format!("{}/{}", dir.file_name().to_string_lossy(), file.file_name().to_string_lossy());
                out.insert(name, fs::read_to_string(file.path()).unwrap());
            }
        }
        out
    }
    fn texts(&self) -> BTreeSet<String> {
        self.files().into_iter().filter(|(name, _)| name.ends_with(".md")).map(|(_, text)| text).collect()
    }
    /// Joins, and holds the two promises every case has: no text is lost, and a second start changes nothing and says nothing.
    fn join(&self) -> Report {
        let before = self.texts();
        let report = join(self.0.path(), true);
        let after = self.texts();
        assert!(before.is_subset(&after), "lost: {:?}", before.difference(&after).collect::<Vec<_>>());
        let files = self.files();
        assert_eq!(join(self.0.path(), true), Report::default(), "a second start");
        assert_eq!(self.files(), files, "a second start changed a file");
        report
    }
}

#[test]
fn a_folder_is_named_as_typescript_names_it() {
    assert_eq!(key_for(APP, true), TS);
    assert_eq!(key_for("c:\\p284\\work\\MYAPP", true), TS);
    assert_eq!(key_for("C:\\Users\\Tuyết\\Work\\MyApp", true), "75fffa834a57d33e");
    assert_eq!(key_for("D:/Ứng dụng/App/", true), "b5f45f8f033f72de");
    assert_eq!(key_for(APP, false), BETA, "the name before, and off Windows");
    assert_eq!(project_key(APP), key_for(APP, cfg!(windows)));
}

#[test]
fn a_typescript_folder_alone_is_left_as_it_is() {
    let s = Store::new();
    s.put(TS, APP, &[("m-1.md", &memory("ppm", "ts"))]);
    let before = s.files();
    assert_eq!(s.join(), Report::default());
    assert_eq!(s.files(), before);
}

#[test]
fn off_windows_nothing_moves() {
    let s = Store::new();
    s.put(BETA, APP, &[("m-1.md", &memory("ppm", "x"))]);
    let before = s.files();
    assert_eq!(join(s.0.path(), false), Report::default());
    assert_eq!(s.files(), before);
}

#[test]
fn a_beta_folder_alone_is_renamed_whole() {
    let s = Store::new();
    s.put(BETA, APP, &[("m-1.md", &memory("ppm", "x")), ("notes.txt", "mine")]);
    assert_eq!(s.join().moved, 1);
    assert!(!s.dir(BETA).exists());
    assert_eq!(fs::read_to_string(s.dir(TS).join("notes.txt")).unwrap(), "mine");
    assert!(s.dir(TS).join("m-1.md").exists());
}

#[test]
fn both_folders_join_and_a_taken_id_loses_neither_memory() {
    let s = Store::new();
    let (same, ts, beta) = (memory("ppm", "same"), memory("ppm", "from ts"), memory("ppm", "from beta"));
    s.put(TS, APP, &[("m-ts.md", &memory("ppm", "only ts")), ("m-same.md", &same), ("m-both.md", &ts)]);
    s.put(BETA, APP, &[("m-beta.md", &memory("ppm", "only beta")), ("m-same.md", &same), ("m-both.md", &beta)]);
    let report = s.join();
    assert_eq!((report.moved, report.failed.len()), (3, 0));
    let [(old, new)] = &report.renamed[..] else { panic!("{report:?}") };
    assert_eq!(old, "m-both");
    assert!(!s.dir(BETA).exists());
    let right = |name: &str| fs::read_to_string(s.dir(TS).join(format!("{name}.md"))).unwrap();
    assert_eq!((right("m-both"), right(new)), (ts, beta));
    assert!(right("m-beta").contains("only beta") && right("m-ts").contains("only ts") && right("m-same") == same);
}

#[test]
fn an_imported_copy_that_differs_stays_in_the_old_folder() {
    let s = Store::new();
    s.put(TS, APP, &[("claude-a.md", &memory("claude", "old copy"))]);
    s.put(BETA, APP, &[("claude-a.md", &memory("claude", "new copy")), ("claude-b.md", &memory("claude", "b"))]);
    let report = s.join();
    assert_eq!((report.moved, report.renamed.len(), report.failed.len()), (1, 0, 0));
    assert!(s.dir(BETA).join("claude-a.md").exists() && s.dir(BETA).join("project.json").exists());
    assert!(s.dir(TS).join("claude-b.md").exists());
}

/// Cut after the new id was written and before the old name was removed.
#[test]
fn a_run_cut_after_a_new_id_makes_no_third_copy() {
    let s = Store::new();
    let beta = memory("ppm", "from beta");
    s.put(TS, APP, &[("m-both.md", &memory("ppm", "from ts")), ("m-0123abcd.md", &beta)]);
    s.put(BETA, APP, &[("m-both.md", &beta)]);
    let report = s.join();
    assert_eq!((report.moved, report.renamed.len()), (1, 0));
    assert_eq!(s.files().keys().filter(|n| n.ends_with(".md")).count(), 2);
}

/// Cut while a file is being copied: its name must never hold half of it, or the next start takes that for another memory.
#[test]
fn a_file_is_never_seen_half_written() {
    let dir = tempfile::tempdir().unwrap();
    let (path, text) = (&dir.path().join("m-1.md"), "x".repeat(40 << 20));
    let sizes = std::thread::scope(|scope| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let watcher = scope.spawn(move || loop {
            match fs::metadata(path) {
                Ok(m) => return m.len(),
                Err(_) => assert!(std::time::Instant::now() < end, "the file never came"),
            }
        });
        assert!(publish(&text, path).unwrap());
        watcher.join().unwrap()
    });
    assert_eq!(sizes, text.len() as u64);
    assert!(!publish("other", path).unwrap());
    assert!(holds(path, &text).unwrap(), "and never written over");
}

#[test]
fn two_beta_folders_of_one_project_end_in_one() {
    for with_ts in [false, true] {
        let s = Store::new();
        let low = "c:\\P284\\Work\\MyApp";
        let low_key = key_for(low, false);
        assert_eq!(key_for(low, true), TS);
        if with_ts {
            s.put(TS, APP, &[("m-ts.md", &memory("ppm", "ts"))]);
        }
        s.put(BETA, APP, &[("m-a.md", &memory("ppm", "a"))]);
        s.put(&low_key, low, &[("m-b.md", &memory("ppm", "b"))]);
        let report = s.join();
        assert_eq!((report.moved, report.failed.len()), (2, 0), "with_ts={with_ts} {report:?}");
        assert!(!s.dir(BETA).exists() && !s.dir(&low_key).exists());
        assert_eq!(s.files().keys().filter(|n| n.ends_with(".md")).count(), 2 + usize::from(with_ts));
    }
}

#[test]
fn a_folder_it_cannot_name_and_files_it_does_not_know_are_left() {
    let s = Store::new();
    s.put(TS, APP, &[]);
    s.put(BETA, APP, &[("m-1.md", &memory("ppm", "x")), ("notes.txt", "mine")]);
    fs::create_dir_all(s.dir("0011223344556677")).unwrap();
    fs::write(s.dir("0011223344556677").join("project.json"), "{ broken").unwrap();
    assert_eq!(s.join().moved, 1);
    assert_eq!(fs::read_to_string(s.dir(BETA).join("notes.txt")).unwrap(), "mine");
    assert!(s.dir("0011223344556677").join("project.json").exists());
}

#[cfg(unix)]
#[test]
fn links_are_neither_followed_nor_moved() {
    use std::os::unix::fs::symlink;
    let s = Store::new();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.md"), "outside").unwrap();
    s.put(TS, APP, &[]);
    s.put(BETA, APP, &[]);
    symlink(outside.path().join("secret.md"), s.dir(BETA).join("m-link.md")).unwrap();
    assert_eq!(join(s.0.path(), true), Report::default());
    assert!(fs::symlink_metadata(s.dir(BETA).join("m-link.md")).unwrap().is_symlink());

    // The right folder is a link: nothing is written through it.
    fs::remove_dir_all(s.dir(TS)).unwrap();
    symlink(outside.path(), s.dir(TS)).unwrap();
    fs::write(s.dir(BETA).join("m-1.md"), memory("ppm", "x")).unwrap();
    let report = join(s.0.path(), true);
    assert_eq!((report.moved, report.failed.len()), (0, 1));
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);
    assert!(s.dir(BETA).join("m-1.md").exists());
}

#[cfg(unix)]
#[test]
fn what_is_held_now_is_moved_by_a_later_start() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        return;
    }
    let mode = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    let s = Store::new();
    s.put(BETA, APP, &[("m-1.md", &memory("ppm", "one")), ("m-2.md", &memory("ppm", "two"))]);
    let projects = s.0.path().join("projects");
    mode(&projects, 0o555);
    let report = join(s.0.path(), true);
    mode(&projects, 0o755);
    assert_eq!((report.moved, report.failed.len()), (0, 1), "the folder could not be renamed");

    // PPM went on and made the right folder; one file is still held.
    s.put(TS, APP, &[("m-new.md", &memory("ppm", "new"))]);
    let held = s.dir(BETA).join("m-1.md");
    mode(&held, 0o000);
    let report = join(s.0.path(), true);
    assert_eq!((report.moved, report.failed.len()), (1, 1), "one held file does not stop the next: {report:?}");
    mode(&held, 0o644);
    assert_eq!(s.join().moved, 1);
    assert_eq!(s.files().keys().filter(|n| n.starts_with(TS) && n.ends_with(".md")).count(), 3);
    assert!(!s.dir(BETA).exists());
}
