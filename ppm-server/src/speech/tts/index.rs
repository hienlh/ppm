//! Which answers of a session have a voice reply, and where its audio is (TS `voice-reply/voice-reply-index.ts`):
//! `<ppm dir>/voice-replies/<session id>.json`, `{ [key]: entry }` keyed as `reply_keys` says. A file rather than a
//! table: the transcript belongs to the provider and cannot carry the audio, and nothing queries across sessions.
//! Written to a temp file and renamed, so a reader never sees half of one.
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub fn dir(home: &Path) -> PathBuf {
    home.join("voice-replies")
}

/// A session id this index can name a file after.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && !id.starts_with('.') && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn file(home: &Path, session: &str) -> Option<PathBuf> {
    valid_session_id(session).then(|| dir(home).join(format!("{session}.json")))
}

/// The session's voice replies by key; entries naming anything but a stored voice file are dropped.
pub fn read(home: &Path, session: &str) -> Map<String, Value> {
    let Some(f) = file(home, session) else { return Map::new() };
    let Ok(raw) = std::fs::read_to_string(&f) else { return Map::new() };
    let Ok(Value::Object(all)) = serde_json::from_str::<Value>(&raw) else { return Map::new() };
    all.into_iter()
        .filter(|(_, e)| e["path"].as_str().is_some_and(crate::assistant::card_actions::is_stored_voice_path) && e["durationSec"].is_number())
        .collect()
}

/// The reply already stored under any of `keys`, if any.
pub fn existing(home: &Path, session: &str, keys: &[String]) -> Option<Value> {
    let have = read(home, session);
    keys.iter().find_map(|k| have.get(k).cloned())
}

/// Stores `entry` under each of `keys`.
pub fn record(home: &Path, session: &str, keys: &[String], entry: &Value) {
    let Some(f) = file(home, session) else { return };
    if std::fs::create_dir_all(dir(home)).is_err() {
        return;
    }
    let mut next = read(home, session);
    for k in keys {
        next.insert(k.clone(), entry.clone());
    }
    let tmp = f.with_extension(format!("json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, Value::Object(next).to_string()).is_ok() {
        // Windows refuses a rename onto an existing file.
        let _ = std::fs::remove_file(&f);
        let _ = std::fs::rename(&tmp, &f);
    }
}

/// Forgets a deleted session's voice replies and deletes their audio: only files in this PPM's own uploads folder,
/// since the index is a file on disk and a path it names is not taken on trust.
pub fn delete(home: &Path, session: &str) {
    let Some(f) = file(home, session) else { return };
    let uploads = crate::assistant::telegram::documents::uploads_dir(home);
    let mut seen = std::collections::HashSet::new();
    for e in read(home, session).values() {
        if let Some(p) = e["path"].as_str().filter(|p| seen.insert(p.to_owned())) {
            if Path::new(p).parent() == Some(uploads.as_path()) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    let _ = std::fs::remove_file(&f);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_reply_is_found_under_each_of_its_keys_and_goes_with_its_session() {
        let home = tempfile::tempdir().unwrap();
        let uploads = home.path().join("uploads");
        std::fs::create_dir_all(&uploads).unwrap();
        let audio = uploads.join("abcd1234-voice-reply.ogg");
        std::fs::write(&audio, b"ogg").unwrap();
        let entry = json!({"path": audio, "durationSec": 3.2, "lang": "vi", "sid": 0, "createdAt": "x"});
        record(home.path(), "s-1", &["turn:t".into(), "text:abc".into()], &entry);
        assert_eq!(existing(home.path(), "s-1", &["text:abc".into()]), Some(entry.clone()));
        assert_eq!(read(home.path(), "s-1").len(), 2);
        // A path outside an uploads folder is not one of ours.
        record(home.path(), "s-1", &["voice:x".into()], &json!({"path": "/etc/passwd", "durationSec": 1}));
        assert!(!read(home.path(), "s-1").contains_key("voice:x"));
        assert!(!valid_session_id("../x") && !valid_session_id(".hidden"));
        delete(home.path(), "s-1");
        assert!(!audio.exists() && read(home.path(), "s-1").is_empty());
    }
}
