//! Which answers of a session have a voice reply, and where its audio is (TS `voice-reply-index.ts`):
//! `<PPM home>/voice-replies/<session id>.json`, `{ [key]: Entry }` keyed as [`super::events`] says. A file rather than
//! a table: the transcript belongs to the provider and cannot carry the audio, and nothing queries across sessions.
//! Written to a temp file and renamed, so a reader never sees half of one.
use super::events::Entry;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One writer at a time in this process: Listen and Auto-listen may store a reply of one session at once.
static WRITE: Mutex<()> = Mutex::new(());

pub(crate) fn dir(home: &Path) -> PathBuf {
    home.join("voice-replies")
}

/// A session id this index can name a file after.
pub(crate) fn is_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && !id.starts_with('.') && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn file(home: &Path, session_id: &str) -> Option<PathBuf> {
    is_session_id(session_id).then(|| dir(home).join(format!("{session_id}.json")))
}

/// The session's voice replies by key; an entry naming anything but a stored voice file is dropped.
pub(crate) fn read(home: &Path, session_id: &str) -> BTreeMap<String, Entry> {
    let Some(path) = file(home, session_id) else { return BTreeMap::new() };
    let Ok(text) = std::fs::read_to_string(path) else { return BTreeMap::new() };
    let Ok(Value::Object(raw)) = serde_json::from_str::<Value>(&text) else { return BTreeMap::new() };
    raw.into_iter()
        .filter_map(|(k, v)| serde_json::from_value::<Entry>(v).ok().map(|e| (k, e)))
        .filter(|(_, e)| crate::assistant::card_actions::is_stored_voice_path(&e.path))
        .collect()
}

/// The reply already stored under any of `keys`, most specific first.
pub(crate) fn existing(home: &Path, session_id: &str, keys: &[String]) -> Option<Entry> {
    let stored = read(home, session_id);
    keys.iter().find_map(|k| stored.get(k).cloned())
}

/// Stores `entry` under every one of `keys`.
pub(crate) fn record(home: &Path, session_id: &str, keys: &[String], entry: &Entry) -> std::io::Result<()> {
    let Some(path) = file(home, session_id) else { return Ok(()) };
    let _one = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(dir(home))?;
    let mut next: Map<String, Value> = read(home, session_id).into_iter().map(|(k, e)| (k, serde_json::to_value(e).unwrap_or_default())).collect();
    for key in keys {
        next.insert(key.clone(), serde_json::to_value(entry).unwrap_or_default());
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, Value::Object(next).to_string())?;
    // Windows refuses a rename onto an existing file.
    #[cfg(windows)]
    let _ = std::fs::remove_file(&path);
    std::fs::rename(&tmp, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Forgets a deleted session's voice replies and deletes their audio. Only files directly in this PPM's own uploads
/// folder are removed: the index is a file on disk, and a path it names is not taken on trust.
pub(crate) fn delete(home: &Path, session_id: &str) {
    let Some(path) = file(home, session_id) else { return };
    let uploads = crate::assistant::telegram::documents::uploads_dir(home);
    let mut seen = std::collections::HashSet::new();
    for e in read(home, session_id).into_values() {
        let p = PathBuf::from(&e.path);
        if seen.insert(p.clone()) && p.parent() == Some(uploads.as_path()) {
            let _ = std::fs::remove_file(&p);
        }
    }
    let _ = std::fs::remove_file(path);
}

/// [`delete`] for each chat a delete removed (TS `chat.service.ts` `deleteSession`).
pub(crate) fn delete_all(home: &Path, session_ids: &[String]) {
    for id in session_ids {
        delete(home, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(home: &Path, name: &str) -> Entry {
        Entry {
            path: crate::assistant::telegram::documents::uploads_dir(home).join(name).to_string_lossy().into_owned(),
            duration_sec: 2.5,
            lang: "en".into(),
            sid: 0,
            created_at: "2026-12-12T00:00:00.000Z".into(),
            model: None,
        }
    }

    #[test]
    fn a_reply_is_found_under_each_of_its_keys_and_survives_a_reread() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let e = entry(home, "abcd1234-voice-reply.ogg");
        record(home, "s-1", &["voice:/x".into(), "text:1".into()], &e).unwrap();
        record(home, "s-1", &["text:2".into()], &entry(home, "bcde2345-voice-reply.wav")).unwrap();
        let stored = read(home, "s-1");
        assert_eq!(stored.len(), 3);
        assert_eq!(existing(home, "s-1", &["turn:9".into(), "text:1".into()]), Some(e));
        assert_eq!(existing(home, "s-1", &["turn:9".into()]), None);
        assert!(read(home, "s-2").is_empty());
    }

    #[test]
    fn an_unsafe_session_id_or_an_entry_outside_uploads_is_never_used() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        for bad in ["", "../x", ".hidden", "a/b", "a b"] {
            assert!(!is_session_id(bad), "{bad:?}");
            record(home, bad, &["text:1".into()], &entry(home, "abcd1234-voice-reply.ogg")).unwrap();
        }
        assert!(!super::dir(home).exists());
        std::fs::create_dir_all(super::dir(home)).unwrap();
        std::fs::write(super::dir(home).join("s.json"), r#"{"text:1":{"path":"/etc/passwd","durationSec":1,"lang":"en","sid":0,"createdAt":"x"},"text:2":"junk"}"#).unwrap();
        assert!(read(home, "s").is_empty());
    }

    #[test]
    fn deleting_a_session_removes_its_audio_once_and_only_from_uploads() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let uploads = crate::assistant::telegram::documents::uploads_dir(home);
        std::fs::create_dir_all(&uploads).unwrap();
        let ours = entry(home, "abcd1234-voice-reply.ogg");
        std::fs::write(&ours.path, b"ogg").unwrap();
        let elsewhere = home.join("other").join("uploads").join("bcde2345-voice-reply.ogg");
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        std::fs::write(&elsewhere, b"keep").unwrap();
        record(home, "s", &["voice:/a".into(), "text:1".into()], &ours).unwrap();
        record(home, "s", &["text:2".into()], &Entry { path: elsewhere.to_string_lossy().into_owned(), ..ours.clone() }).unwrap();
        delete(home, "s");
        assert!(!Path::new(&ours.path).exists());
        assert!(elsewhere.exists(), "a file outside this PPM's uploads is never deleted");
        assert!(!super::dir(home).join("s.json").exists());
    }
}
