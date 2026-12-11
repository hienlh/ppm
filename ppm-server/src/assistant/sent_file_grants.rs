//! Files the user handed one PPM Assistant session from Telegram, which that session may read
//! without a card. Port of `assistant-sent-file-grants.ts` (TS `1fdb15101` + `791976de7`).
//!
//! The Assistant's rule is that PPM's own folder is private (every read asks), and uploads live
//! inside it; the user chose that a file they send to the bot is theirs to read at once. So the
//! exception is as narrow as that choice:
//!
//!  - one exact file, as its real path when the bridge delivered it, never a folder: a Glob, a Grep
//!    or a command walking the uploads folder still asks, and so does a program that parses the
//!    file (`sqlite3`, `file`);
//!  - only a file the bridge saved itself (`is_stored_telegram_file_path`), never a composer upload,
//!    a file of another chat or a path the AI makes up;
//!  - only in the session the message was delivered to (moved with it by a Codex rename, lent to
//!    no other chat), granted just before the send and taken back when the send fails;
//!  - in memory: a restart forgets every grant, and a read after it asks again.
//!
//! Reading the file is the whole grant: its contents stay data (the message says so), and nothing
//! here lets the Assistant run, move or write anything.
use super::private_paths::canonical_path;
use super::telegram::documents::is_stored_telegram_file_path;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Plenty for a conversation; the oldest grant of a session goes first beyond it.
const MAX_FILES_PER_SESSION: usize = 200;
/// Sessions remembered; the one granted longest ago goes first beyond it.
const MAX_SESSIONS: usize = 500;

#[derive(Clone, Default)]
pub(crate) struct SentFileGrants {
    /// In the order sessions were last granted in, oldest first.
    by_session: Arc<Mutex<Vec<(String, Vec<PathBuf>)>>>,
}

impl SentFileGrants {
    /// Records that these files reach `session_id`; a path the bridge did not save under `uploads`
    /// is refused.
    pub(crate) fn grant(&self, session_id: &str, paths: &[PathBuf], uploads: &Path) {
        if session_id.is_empty() || paths.is_empty() {
            return;
        }
        let real_uploads = canonical_path(uploads);
        let mut map = self.by_session.lock().unwrap();
        let mut list = match map.iter().position(|(k, _)| k == session_id) {
            Some(i) => map.remove(i).1,
            None => Vec::new(),
        };
        for path in paths {
            if !path.to_str().is_some_and(|p| is_stored_telegram_file_path(p, uploads)) {
                plog!(Warn, "assistant-policy", "[WARN] ", "session={session_id}: a file grant for a path the Telegram bridge did not save was refused");
                continue;
            }
            if let Some(real) = canonical_path(path) {
                // Checked again as resolved: a saved file swapped for a link between the check
                // above and `canonical_path` would otherwise grant whatever the link names.
                let still_stored = real_uploads
                    .as_deref()
                    .is_some_and(|u| real.to_str().is_some_and(|p| is_stored_telegram_file_path(p, u)));
                if !still_stored {
                    plog!(Warn, "assistant-policy", "[WARN] ", "session={session_id}: a file grant that no longer resolves to a saved Telegram file was refused");
                    continue;
                }
                if !list.contains(&real) {
                    list.push(real);
                }
            }
        }
        if list.is_empty() {
            return;
        }
        if list.len() > MAX_FILES_PER_SESSION {
            list.drain(..list.len() - MAX_FILES_PER_SESSION);
        }
        map.push((session_id.to_owned(), list));
        if map.len() > MAX_SESSIONS {
            let over = map.len() - MAX_SESSIONS;
            map.drain(..over);
        }
    }

    /// The real paths of every file granted to any of these ids.
    pub(crate) fn for_sessions(&self, session_ids: &[&str]) -> Vec<PathBuf> {
        let map = self.by_session.lock().unwrap();
        let mut out: Vec<PathBuf> = Vec::new();
        for (key, list) in map.iter() {
            if session_ids.iter().any(|id| !id.is_empty() && id == key) {
                for p in list {
                    if !out.contains(p) {
                        out.push(p.clone());
                    }
                }
            }
        }
        out
    }

    /// Takes back a grant whose message did not reach the session after all.
    pub(crate) fn revoke(&self, session_id: &str, paths: &[PathBuf]) {
        let gone: Vec<PathBuf> = paths.iter().filter_map(|p| canonical_path(p)).collect();
        let mut map = self.by_session.lock().unwrap();
        let Some(i) = map.iter().position(|(k, _)| k == session_id) else { return };
        map[i].1.retain(|p| !gone.contains(p));
        if map[i].1.is_empty() {
            map.remove(i);
        }
    }

    /// A Codex rename: the session's grants follow it to its new id and stay with no other chat.
    pub(crate) fn migrated(&self, old: &str, new: &str) {
        if old == new {
            return;
        }
        let mut map = self.by_session.lock().unwrap();
        let Some(i) = map.iter().position(|(k, _)| k == old) else { return };
        let (_, moved) = map.remove(i);
        match map.iter().position(|(k, _)| k == new) {
            Some(j) => {
                for p in moved {
                    if !map[j].1.contains(&p) {
                        map[j].1.push(p);
                    }
                }
            }
            None => map.push((new.to_owned(), moved)),
        }
    }
}

/// Whether `resolved` names an NTFS alternate data stream (`file.txt:secret`), which is not the
/// granted file. Port of `tool-path-scope.ts:namesAlternateStream` (decided on Windows' parse, so
/// a colon after the root counts on every platform, as in TS).
pub(crate) fn names_alternate_stream(resolved: &Path) -> bool {
    let s = resolved.to_string_lossy();
    // `canonicalize` on Windows answers `\\?\C:\…` (or `\\?\UNC\server\share\…`); the
    // prefix's `?` is no stream name, so the root is read after it.
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let b = s.as_bytes();
    let root_len = if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/') {
        3
    } else if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        2
    } else if matches!(b.first(), Some(b'/' | b'\\')) {
        1
    } else {
        0
    };
    s[root_len..].contains(':')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, b"x").unwrap();
        p
    }

    #[test]
    fn only_a_file_the_bridge_saved_is_granted_and_only_to_its_session() {
        let tmp = tempfile::tempdir().unwrap();
        let uploads = tmp.path().canonicalize().unwrap().join("uploads");
        std::fs::create_dir(&uploads).unwrap();
        let sent = stored(&uploads, "0123abcd-tg-report.pdf");
        let composer = stored(&uploads, "0123abcd-report.pdf");
        let elsewhere = stored(tmp.path(), "0123abcd-tg-x.pdf");
        let g = SentFileGrants::default();
        g.grant("s1", &[sent.clone(), composer, elsewhere, uploads.join("0123abcd-tg-missing.pdf")], &uploads);
        assert_eq!(g.for_sessions(&["s1"]), [sent.clone()]);
        assert!(g.for_sessions(&["s2"]).is_empty());
        assert!(g.for_sessions(&[""]).is_empty());
        g.revoke("s1", &[sent]);
        assert!(g.for_sessions(&["s1"]).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_grant_is_kept_as_the_real_path_and_a_symlink_is_never_granted() {
        let tmp = tempfile::tempdir().unwrap();
        let real_tmp = tmp.path().canonicalize().unwrap();
        let uploads = real_tmp.join("uploads");
        std::fs::create_dir(&uploads).unwrap();
        let sent = stored(&uploads, "0123abcd-tg-a.txt");
        std::os::unix::fs::symlink(&sent, uploads.join("0123abcd-tg-link.txt")).unwrap();
        let g = SentFileGrants::default();
        g.grant("s1", &[uploads.join("0123abcd-tg-link.txt")], &uploads);
        assert!(g.for_sessions(&["s1"]).is_empty(), "a link the bridge never wrote is refused");
        g.grant("s1", &[sent.clone()], &uploads);
        assert_eq!(g.for_sessions(&["s1"]), [sent]);
    }

    #[cfg(unix)]
    #[test]
    fn a_ppm_folder_reached_through_a_link_still_grants_its_saved_file() {
        // macOS: `/tmp` → `/private/tmp`. The re-check after resolving compares real paths.
        let tmp = tempfile::tempdir().unwrap();
        let real_tmp = tmp.path().canonicalize().unwrap();
        std::fs::create_dir(real_tmp.join("home")).unwrap();
        std::os::unix::fs::symlink(real_tmp.join("home"), real_tmp.join("link")).unwrap();
        let uploads = real_tmp.join("link/uploads");
        std::fs::create_dir(&uploads).unwrap();
        let sent = stored(&uploads, "0123abcd-tg-a.txt");
        let g = SentFileGrants::default();
        g.grant("s1", &[sent], &uploads);
        assert_eq!(g.for_sessions(&["s1"]), [real_tmp.join("home/uploads/0123abcd-tg-a.txt")]);
    }

    #[test]
    fn a_codex_rename_moves_the_grant_and_lends_it_to_no_other_chat() {
        let tmp = tempfile::tempdir().unwrap();
        let uploads = tmp.path().canonicalize().unwrap();
        let a = stored(&uploads, "0123abcd-tg-a.txt");
        let b = stored(&uploads, "0123abcd-tg-b.txt");
        let g = SentFileGrants::default();
        g.grant("row-id", &[a.clone()], &uploads);
        g.grant("thread-id", &[b.clone()], &uploads);
        g.migrated("row-id", "thread-id");
        assert!(g.for_sessions(&["row-id"]).is_empty());
        assert_eq!(g.for_sessions(&["thread-id"]), [b, a]);
        assert!(g.for_sessions(&["other"]).is_empty());
    }

    #[test]
    fn grants_are_capped_per_session_and_in_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let uploads = tmp.path().canonicalize().unwrap();
        let files: Vec<PathBuf> = (0..MAX_FILES_PER_SESSION + 2).map(|i| stored(&uploads, &format!("0123abcd-tg-{i}.txt"))).collect();
        let g = SentFileGrants::default();
        g.grant("s", &files, &uploads);
        let kept = g.for_sessions(&["s"]);
        assert_eq!(kept.len(), MAX_FILES_PER_SESSION);
        assert_eq!(kept[0], files[2], "the oldest go first");
        for i in 0..MAX_SESSIONS {
            g.grant(&format!("other-{i}"), &files[..1], &uploads);
        }
        assert!(g.for_sessions(&["s"]).is_empty(), "the session granted longest ago goes first");
        assert_eq!(g.for_sessions(&["other-0"]).len(), 1);
    }

    #[test]
    fn an_alternate_data_stream_is_not_the_file() {
        assert!(names_alternate_stream(Path::new("C:\\up\\a.txt:secret")));
        assert!(names_alternate_stream(Path::new("/up/a.txt:secret")));
        assert!(!names_alternate_stream(Path::new("C:\\up\\a.txt")));
        assert!(!names_alternate_stream(Path::new("/up/0123abcd-tg-a.txt")));
        // What `canonicalize` answers on Windows.
        assert!(!names_alternate_stream(Path::new(r"\\?\C:\up\0123abcd-tg-a.txt")));
        assert!(names_alternate_stream(Path::new(r"\\?\C:\up\a.txt:secret")));
        assert!(!names_alternate_stream(Path::new(r"\\?\UNC\server\share\a.txt")));
        assert!(names_alternate_stream(Path::new(r"\\?\UNC\server\share\a.txt:secret")));
    }
}
