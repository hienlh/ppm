//! The language each session's latest voice message was spoken in, as Whisper heard it (TS `spoken-language-memo.ts`),
//! kept for a short while so the voice reply to it is read in the same language. A hint, not a record: memory only.
use std::collections::VecDeque;
use std::sync::Mutex;

const TTL_MS: i64 = 30 * 60 * 1000;
const MAX_ENTRIES: usize = 500;

/// Oldest first.
static MEMO: Mutex<VecDeque<(String, String, i64)>> = Mutex::new(VecDeque::new());

fn is_code(lang: &str) -> bool {
    lang.len() == 2 && lang.bytes().all(|b| b.is_ascii_lowercase())
}

pub(crate) fn remember(session_id: &str, lang: &str, now_ms: i64) {
    if session_id.is_empty() || !is_code(lang) {
        return;
    }
    let mut memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
    memo.retain(|(id, _, _)| id != session_id);
    memo.push_back((session_id.to_owned(), lang.to_owned(), now_ms));
    while memo.len() > MAX_ENTRIES {
        memo.pop_front();
    }
}

pub(crate) fn language_of(session_id: &str, now_ms: i64) -> Option<String> {
    let mut memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
    let at = memo.iter().position(|(id, _, _)| id == session_id)?;
    if now_ms - memo[at].2 > TTL_MS {
        memo.remove(at);
        return None;
    }
    Some(memo[at].1.clone())
}

/// A session moved to a new id (a new Codex chat during its first turn): its hint moves with it.
pub(crate) fn rename(from: &str, to: &str) {
    let mut memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
    for e in memo.iter_mut().filter(|(id, _, _)| id == from) {
        e.0 = to.to_owned();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hint_lasts_half_an_hour_and_moves_with_its_session() {
        remember("lm-a", "vi", 1_000);
        remember("lm-b", "english", 1_000);
        assert_eq!(language_of("lm-a", 1_000 + TTL_MS), Some("vi".into()));
        assert_eq!(language_of("lm-b", 1_000), None);
        rename("lm-a", "lm-a2");
        assert_eq!(language_of("lm-a", 2_000), None);
        assert_eq!(language_of("lm-a2", 2_000), Some("vi".into()));
        assert_eq!(language_of("lm-a2", 1_001 + TTL_MS), None);
        assert_eq!(language_of("lm-a2", 2_000), None, "an expired hint is gone");
    }
}
