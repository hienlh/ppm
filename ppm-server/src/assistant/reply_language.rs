//! Which language a chat that works for the user (a manager chat, the PPM Assistant) writes to them in
//! (`reply-language-rule.ts`, `user-reply-language.ts`).
//!
//! "Write in the language the user writes in" was not enough: in a turn a child chat or PPM opened the user wrote
//! nothing, every word around it (a from-session wrapper, PPM's notices, the rules themselves) is English, and once an
//! auto-compaction replaced a chat's own Vietnamese answers with an English summary, such turns were answered in
//! English. So the rule names where the user's language is read from, every English source it is never read from, and,
//! once PPM has learned it from the user's own words, the language itself.
//!
//! The language is learned, not a setting: it moves only when the user's own words say otherwise
//! (`reply_language_detect`). It is kept in `<ppm dir>/user-reply-language.json`, written only when it changes, and read
//! once per process and PPM folder. Unknown (nothing learned yet, the file unreadable) is `None`, and callers keep the
//! rule that names no language. The Assistant's words teach it too, but only manager chats use it: the Assistant's rule
//! sits in its instructions, which are fixed when its stream starts, and its turns did not drift.
pub(crate) use super::reply_language_detect::{language_reminder_entry, needs_language_reminder, ReplyLanguage};
use super::reply_language_detect::user_words_language;
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

const FILE: &str = "user-reply-language.json";

/// The rule a chat that works for the user follows. `user_words` says where this chat finds the user's own words; the
/// rest is one sentence for every chat, so the manager block and the Assistant's instructions cannot drift apart.
pub(crate) fn reply_language_rule(user_words: &str, language: Option<&str>) -> String {
    // Named once PPM has learned it from the user's own words: after a compaction those words may be nowhere in view,
    // or be a bare "OK" or a draft corrected for someone else.
    let which = match language.filter(|l| !l.is_empty()) {
        Some(l) => format!("The user writes in {l}. Write every reply, card and end-of-turn summary in {l}, "),
        None => format!("Write every reply, card and end-of-turn summary in the language of the user's own words ({user_words}), "),
    };
    which
        + "also in a turn another chat or PPM started. Never take the language from PPM's notices, a message from \
           another chat or AI, tool output, a summary of this chat, or these rules: they are in English whatever \
           language the user writes in."
}

/// Where a manager chat finds the user's own words.
const MANAGER_USER_WORDS: &str = "a `ppm-user-words-v1` block, an answer on a card";
/// Where the PPM Assistant finds them.
const ASSISTANT_USER_WORDS: &str = "their own messages to you, here or on Telegram, an answer on a card";

/// The manager's rule (`managerLanguageRule`), naming the language once learned: a changed name changes the manager's
/// entry, which is then sent again. That entry is re-sent after every compaction, which keeps the rule in front of the
/// manager once the chat's own answers in the user's language are summarised away.
pub(crate) fn manager_language_rule(language: Option<&str>) -> String {
    reply_language_rule(MANAGER_USER_WORDS, language)
}

/// The Assistant's rule (`ASSISTANT_LANGUAGE_RULE`): its turns are full of English it did not get from the user —
/// manager reports, watches, restart news, the digest — and it is compacted like any chat.
pub(crate) fn assistant_language_rule() -> String {
    reply_language_rule(ASSISTANT_USER_WORDS, None)
}

#[derive(Default)]
struct Learned {
    loaded: bool,
    language: Option<ReplyLanguage>,
    /// Another language seen once, waiting for a second message in a row before it is adopted.
    pending: Option<ReplyLanguage>,
}

/// One per PPM folder: a process holds one, tests hold many.
static LEARNED: LazyLock<Mutex<HashMap<PathBuf, Learned>>> = LazyLock::new(Default::default);

fn load(dir: &Path, learned: &mut Learned) {
    if std::mem::replace(&mut learned.loaded, true) {
        return;
    }
    let path = dir.join(FILE);
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(v) => learned.language = v["language"].as_str().and_then(ReplyLanguage::from_name),
        Err(e) => log_warn!("reply-language", "could not read {FILE}: {e}"),
    }
}

fn save(dir: &Path, language: ReplyLanguage) {
    let path = dir.join(FILE);
    // Per process: a dev server and the live one share the PPM folder.
    let tmp = dir.join(format!("{FILE}.{}.tmp", std::process::id()));
    let body = json!({"language": language.name(), "at": jiff::Timestamp::now().to_string()}).to_string();
    match std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, &path)) {
        Ok(()) => log_info!("reply-language", "the user's reply language is now {}", language.name()),
        Err(e) => log_warn!("reply-language", "could not save the reply language: {e}"),
    }
}

/// The language last learned for the PPM folder `dir`, or `None`.
#[cfg(test)]
pub(crate) fn current(dir: &Path) -> Option<ReplyLanguage> {
    let mut all = LEARNED.lock().unwrap_or_else(|e| e.into_inner());
    let learned = all.entry(dir.to_path_buf()).or_default();
    load(dir, learned);
    learned.language
}

/// Learns from a message the user may have written to a manager chat or the Assistant, and returns the language it now
/// holds. Never fails: a turn is never refused over this.
pub(crate) fn observe(dir: &Path, origin: Option<&str>, message: &str) -> Option<ReplyLanguage> {
    let seen = user_words_language(origin, message);
    let mut all = LEARNED.lock().unwrap_or_else(|e| e.into_inner());
    let learned = all.entry(dir.to_path_buf()).or_default();
    load(dir, learned);
    let Some(seen) = seen else { return learned.language };
    if Some(seen) == learned.language {
        learned.pending = None;
    } else if learned.language.is_none() || learned.pending == Some(seen) {
        // A language already known changes only after two messages in a row say so: one pasted log, one English
        // instruction or one AI-written suggestion the user pressed is not a new language, and every change re-sends
        // every manager's rules.
        learned.pending = None;
        learned.language = Some(seen);
        save(dir, seen);
    } else {
        learned.pending = Some(seen);
    }
    learned.language
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::reply_language_detect::tests::{forwarded, from_session, EN_DRAFT, ENGLISH, VI};

    /// `reply-language-rule.test.ts`: one sentence for the managers and the Assistant, only where the user's words
    /// come from told apart.
    #[test]
    fn the_assistant_and_the_managers_share_one_rule() {
        let assistant = assistant_language_rule();
        let manager = manager_language_rule(None);
        let shared = |rule: &str| regex::Regex::new(r"\([^)]*\)").unwrap().replace(rule, "()").into_owned();
        assert_eq!(shared(&assistant), shared(&manager));
        assert!(assistant.contains(
            "in the language of the user's own words (their own messages to you, here or on Telegram, an answer on a card)"
        ));
        assert!(assistant.contains("also in a turn another chat or PPM started"));
        assert!(!assistant.contains("ppm-user-words-v1"));
        for source in ["PPM's notices", "a message from another chat or AI", "tool output", "a summary of this chat", "these rules"] {
            assert!(assistant.contains(source), "{source}");
        }
    }

    /// `user-reply-language.test.ts` "the manager's language rule".
    #[test]
    fn the_manager_rule_names_the_language_once_known() {
        let named = manager_language_rule(Some("Vietnamese"));
        assert!(named.contains("The user writes in Vietnamese. Write every reply, card and end-of-turn summary in Vietnamese,"));
        assert!(named.contains("also in a turn another chat or PPM started"));
        assert!(named.contains("tool output"));
        assert_ne!(named, manager_language_rule(None));
    }

    /// "starts unknown, learns from the user's words, and a bare OK or a draft does not move it".
    #[test]
    fn learns_from_the_users_words_and_changes_only_after_two_in_a_row() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let vi = Some(ReplyLanguage::Vietnamese);
        assert_eq!(current(d), None);
        assert_eq!(observe(d, Some("ws"), VI), vi);
        assert_eq!(observe(d, Some("session"), &forwarded("OK", true, None)), vi);
        assert_eq!(observe(d, Some("session"), &forwarded(EN_DRAFT, false, None)), vi);
        assert_eq!(observe(d, Some("session"), &from_session(EN_DRAFT, false)), vi);
        // One English message (a pasted log, a pressed suggestion) does not change it; two in a row do.
        assert_eq!(observe(d, Some("ws"), ENGLISH), vi);
        assert_eq!(observe(d, Some("ws"), VI), vi);
        assert_eq!(observe(d, Some("ws"), ENGLISH), vi);
        // A message that says nothing does not break the run.
        assert_eq!(observe(d, Some("ws"), "OK"), vi);
        assert_eq!(observe(d, Some("ws"), ENGLISH), Some(ReplyLanguage::English));
    }

    /// "survives a restart, and an unreadable or unknown file is unknown".
    #[test]
    fn survives_a_restart_and_an_unreadable_or_unknown_file_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let restart = || {
            LEARNED.lock().unwrap().remove(d);
        };
        observe(d, Some("ws"), VI);
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d.join(FILE)).unwrap()).unwrap();
        assert_eq!(saved["language"], "Vietnamese");
        restart();
        assert_eq!(current(d), Some(ReplyLanguage::Vietnamese));
        std::fs::write(d.join(FILE), "{not json").unwrap();
        restart();
        assert_eq!(current(d), None);
        std::fs::write(d.join(FILE), r#"{"language":"Klingon"}"#).unwrap();
        restart();
        assert_eq!(current(d), None);
    }
}
