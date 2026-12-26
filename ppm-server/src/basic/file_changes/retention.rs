//! How long `<home>/session-baselines/<session>/` is kept: the review's "before" copies, the history of every file a chat
//! wrote, and the review marks and undo journals beside them.
//!
//! A session's folder goes with its chat, and otherwise a month after the last thing written in it (the reference
//! server's rule). "The last thing written" is the newest file inside the folder, not the folder's own modified time:
//! the history files are appended to in place, which moves no folder's time. A chat PPM still has open is never pruned,
//! and an optional size limit drops the least recently written folders first.
use super::valid;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// A folder written to within this long ago is not dropped to fit the size limit.
const GRACE_MS: i64 = 60 * 60_000;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionDir {
    pub id: String,
    pub bytes: u64,
    /// Modified time of the newest file inside, in milliseconds (the folder's own time when it holds none).
    pub last_ms: i64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    pub removed: usize,
    pub freed: u64,
}

fn root(home: &Path) -> PathBuf {
    home.join("session-baselines")
}

/// The ids to remove. Pure: `open` says whether PPM has the chat open.
pub(crate) fn plan(dirs: &[SessionDir], open: &dyn Fn(&str) -> bool, now_ms: i64, days: i64, max_bytes: Option<u64>) -> Vec<String> {
    let cutoff = now_ms.saturating_sub(days.saturating_mul(DAY_MS));
    let mut gone: Vec<&SessionDir> = dirs.iter().filter(|d| d.last_ms < cutoff && !open(&d.id)).collect();
    if let Some(max) = max_bytes {
        let mut total: u64 = dirs.iter().map(|d| d.bytes).sum::<u64>().saturating_sub(gone.iter().map(|d| d.bytes).sum::<u64>());
        let mut rest: Vec<&SessionDir> = dirs
            .iter()
            .filter(|d| !gone.iter().any(|g| g.id == d.id) && now_ms.saturating_sub(d.last_ms) >= GRACE_MS && !open(&d.id))
            .collect();
        rest.sort_by(|a, b| (a.last_ms, &a.id).cmp(&(b.last_ms, &b.id)));
        for d in rest {
            if total <= max {
                break;
            }
            total = total.saturating_sub(d.bytes);
            gone.push(d);
        }
    }
    gone.into_iter().map(|d| d.id.clone()).collect()
}

fn ms_of(t: std::time::SystemTime) -> Option<i64> {
    t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_millis() as i64)
}

/// Bytes and newest modified time of every regular file under `dir` (links are neither followed nor counted).
fn measure(dir: &Path, depth: usize, bytes: &mut u64, newest: &mut i64) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            if depth > 0 {
                measure(&entry.path(), depth - 1, bytes, newest);
            }
        } else if kind.is_file() {
            if let Ok(meta) = entry.metadata() {
                *bytes = bytes.saturating_add(meta.len());
                if let Some(ms) = meta.modified().ok().and_then(ms_of) {
                    *newest = (*newest).max(ms);
                }
            }
        }
    }
}

/// Every session folder: id, size and the time of the newest file in it.
pub(crate) fn scan(home: &Path) -> Vec<SessionDir> {
    let Ok(entries) = fs::read_dir(root(home)) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !valid(&name) || !entry.file_type().is_ok_and(|k| k.is_dir()) {
            continue;
        }
        let mut bytes = 0u64;
        let mut newest = 0i64;
        // `history/`, `reviewed/` and `undo/` sit one level down; two is room to spare.
        measure(&entry.path(), 2, &mut bytes, &mut newest);
        // The folder's own time says nothing about when something was last written in it, so it only stands in for a
        // folder that holds no file at all.
        if newest == 0 {
            newest = entry.metadata().ok().and_then(|m| m.modified().ok()).and_then(ms_of).unwrap_or(0);
        }
        out.push(SessionDir { id: name, bytes, last_ms: newest });
    }
    out
}

/// Removes one session's folder. A name that could not be a session id is left alone.
pub(crate) fn delete_one(home: &Path, id: &str) -> bool {
    valid(id) && fs::remove_dir_all(root(home).join(id)).is_ok()
}

/// The folders of chats that were deleted (every id the chat was known by) go with them.
pub(crate) fn delete_all(home: &Path, ids: &[String]) {
    for id in ids {
        delete_one(home, id);
    }
}

/// Applies the limits. `open` says whether PPM has a chat open.
pub(crate) fn prune(home: &Path, open: &dyn Fn(&str) -> bool, now_ms: i64, days: i64, max_bytes: Option<u64>) -> Report {
    let dirs = scan(home);
    let mut report = Report::default();
    for id in plan(&dirs, open, now_ms, days, max_bytes) {
        let freed = dirs.iter().find(|d| d.id == id).map_or(0, |d| d.bytes);
        if delete_one(home, &id) {
            report.removed += 1;
            report.freed = report.freed.saturating_add(freed);
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 100 * DAY_MS;
    const MB: u64 = 1024 * 1024;

    fn dir(id: &str, age_days: i64, mb: u64) -> SessionDir {
        SessionDir { id: id.into(), bytes: mb * MB, last_ms: NOW - age_days * DAY_MS }
    }
    fn none_open(_: &str) -> bool {
        false
    }

    #[test]
    fn a_folder_untouched_for_more_than_the_days_goes_and_a_newer_one_stays() {
        let dirs = vec![dir("old", 31, 1), dir("edge", 29, 1), dir("new", 1, 1)];
        assert_eq!(plan(&dirs, &none_open, NOW, 30, None), vec!["old".to_owned()]);
    }

    #[test]
    fn a_chat_that_is_open_is_never_dropped_for_age_or_size() {
        let dirs = vec![dir("open", 90, 500), dir("idle", 90, 1)];
        let open = |id: &str| id == "open";
        assert_eq!(plan(&dirs, &open, NOW, 30, Some(10 * MB)), vec!["idle".to_owned()]);
    }

    #[test]
    fn the_size_limit_drops_the_least_recently_written_first_and_stops_under_it() {
        let dirs = vec![dir("a", 10, 100), dir("b", 5, 100), dir("c", 2, 100)];
        assert_eq!(plan(&dirs, &none_open, NOW, 30, Some(250 * MB)), vec!["a".to_owned()]);
        assert_eq!(plan(&dirs, &none_open, NOW, 30, Some(150 * MB)), vec!["a".to_owned(), "b".to_owned()]);
    }

    #[test]
    fn without_a_size_limit_only_age_decides() {
        let dirs = vec![dir("a", 10, 10_000), dir("b", 5, 10_000)];
        assert!(plan(&dirs, &none_open, NOW, 30, None).is_empty());
    }

    #[test]
    fn a_folder_written_within_the_hour_is_not_dropped_to_fit_the_size() {
        let mut fresh = dir("fresh", 0, 500);
        fresh.last_ms = NOW - 5 * 60_000;
        let dirs = vec![fresh, dir("old", 3, 100)];
        assert_eq!(plan(&dirs, &none_open, NOW, 30, Some(50 * MB)), vec!["old".to_owned()]);
    }

    fn write(path: &Path, len: usize, age_days: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![b'x'; len]).unwrap();
        let at = std::time::SystemTime::now() - std::time::Duration::from_secs(age_days * 86_400);
        fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
    }

    #[test]
    fn the_time_of_a_folder_is_its_newest_file_even_when_the_folder_itself_is_old() {
        let home = tempfile::tempdir().unwrap();
        let base = root(home.path());
        // `busy`: a month-old "before" and a history file appended to yesterday (appending moves no folder's time).
        write(&base.join("busy").join("aaaa.json"), 10, 60);
        write(&base.join("busy").join("history").join("aaaa.jsonl"), 20, 1);
        // `stale`: everything written 60 days ago.
        write(&base.join("stale").join("bbbb.json"), 10, 60);
        write(&base.join("stale").join("history").join("bbbb.jsonl"), 20, 60);
        // Make both folders themselves look old.
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(90 * 86_400);
        for name in ["busy", "stale"] {
            fs::File::open(base.join(name)).unwrap().set_modified(long_ago).unwrap();
        }
        let now = ms_of(std::time::SystemTime::now()).unwrap();
        let report = prune(home.path(), &none_open, now, 30, None);
        assert_eq!(report, Report { removed: 1, freed: 30 });
        assert!(base.join("busy").join("history").join("aaaa.jsonl").exists());
        assert!(!base.join("stale").exists());
    }

    #[test]
    fn a_folder_just_created_does_not_look_active_when_every_file_in_it_is_old_and_an_empty_one_uses_its_own_time() {
        let home = tempfile::tempdir().unwrap();
        let base = root(home.path());
        // The folder itself was written now (its files were put there with old times), the files are 60 days old.
        write(&base.join("stale").join("x.json"), 3, 60);
        fs::create_dir_all(base.join("empty")).unwrap();
        let dirs = scan(home.path());
        let find = |id: &str| dirs.iter().find(|d| d.id == id).unwrap().clone();
        let now = ms_of(std::time::SystemTime::now()).unwrap();
        assert!(now - find("stale").last_ms > 59 * DAY_MS, "the newest file decides");
        assert!(now - find("empty").last_ms < DAY_MS, "no file: the folder's own time");
        assert_eq!(prune(home.path(), &none_open, now, 30, None), Report { removed: 1, freed: 3 });
        assert!(base.join("empty").exists());
    }

    #[test]
    fn deleting_a_chat_removes_the_folders_of_all_its_ids_and_nothing_else() {
        let home = tempfile::tempdir().unwrap();
        let base = root(home.path());
        write(&base.join("chat-a").join("x.json"), 1, 0);
        write(&base.join("chat-a-alias").join("x.json"), 1, 0);
        write(&base.join("other").join("x.json"), 1, 0);
        delete_all(home.path(), &["chat-a".to_owned(), "chat-a-alias".to_owned(), "../escape".to_owned(), "missing".to_owned()]);
        assert!(!base.join("chat-a").exists() && !base.join("chat-a-alias").exists());
        assert!(base.join("other").join("x.json").exists());
    }

    #[test]
    fn a_stray_file_and_a_name_that_is_no_session_id_are_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let base = root(home.path());
        write(&base.join("stray.txt"), 5, 90);
        write(&base.join("bad name").join("x.json"), 5, 90);
        let now = ms_of(std::time::SystemTime::now()).unwrap();
        assert_eq!(prune(home.path(), &none_open, now, 30, None), Report::default());
        assert!(base.join("stray.txt").exists() && base.join("bad name").join("x.json").exists());
    }
}
