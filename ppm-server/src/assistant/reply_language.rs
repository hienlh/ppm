//! Which language the user writes to the chats that work for them (a manager chat, the PPM Assistant), learned from
//! their own words and kept across restarts (TS `user-reply-language-detect.ts` + `user-reply-language.ts`, 994bc0213,
//! ppm/260).
//!
//! The rule those chats follow named no language ("the language of the user's own words"), and once an
//! auto-compaction summarised away a chat's own answers in Vietnamese, turns that another chat or PPM started were
//! answered in English: the user's words left in view were often a bare "OK" or a draft they corrected for someone
//! outside, written in that person's language. So the language is read only from words that say something, never from a
//! press of OK or a choice, and English only from words typed straight into the chat that quote nothing (a reply to a
//! card may be the corrected draft itself).
//!
//! Learned, not a setting: kept in `<ppm dir>/user-reply-language.json`, written only when it changes and read once per
//! process. Unknown (nothing learned yet, the file unreadable) is `None`, and callers keep the rule that names no
//! language. A known language changes only after two messages in a row say so. The Assistant's words teach it too, but
//! only manager chats use it: the Assistant's rule sits in its instructions, which are fixed when its stream starts.
use icu_normalizer::ComposingNormalizerBorrowed;
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyLanguage {
    Vietnamese,
    English,
}

impl ReplyLanguage {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Vietnamese => "Vietnamese",
            Self::English => "English",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        match s {
            "Vietnamese" => Some(Self::Vietnamese),
            "English" => Some(Self::English),
            _ => None,
        }
    }
}

/// Letters only Vietnamese uses among the languages a user is likely to write: `â`, `ê`, `ô`, `à`, `é`… are left out
/// because French, Portuguese and Spanish write them too.
static VIETNAMESE_ONLY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("(?i)[ăđơưạảằắẳẵặầấẩẫậẹẻẽềếểễệỉịĩọỏồốổỗộờớởỡợụủũừứửữựỳỵỷỹ]").unwrap());
/// Every accented letter Vietnamese writes, the shared ones included.
static VIETNAMESE_ACCENTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("(?i)[ăâđêôơưàáảãạằắẳẵặầấẩẫậèéẻẽẹềếểễệìíỉĩịòóỏõọồốổỗộờớởỡợùúủũụừứửữựỳýỷỹỵ]").unwrap()
});
/// Common Vietnamese words: a text whose accents French or Spanish could also have written ("này giúp anh" has only `à`
/// and `ú`) counts as Vietnamese when it holds one of them.
const VIETNAMESE_WORDS: [&str; 32] = [
    "anh", "em", "này", "không", "được", "nhé", "nha", "đi", "cho", "là", "của", "với", "thì", "mà", "rồi", "chưa", "có",
    "giúp", "làm", "gì", "sao", "vậy", "ạ", "nhỉ", "thế", "và", "các", "những", "đã", "sẽ", "cần", "xem",
];
/// Words that make a run of ASCII text English rather than a name, a command or unaccented Vietnamese.
const ENGLISH_WORDS: [&str; 42] = [
    "the", "and", "to", "is", "are", "was", "you", "it", "of", "for", "please", "that", "this", "with", "can", "what",
    "why", "how", "not", "do", "does", "i", "we", "my", "your", "should", "would", "could", "have", "has", "in", "on",
    "be", "if", "but", "or", "there", "them", "they", "will", "just", "about",
];

const MIN_VIETNAMESE_LETTERS: usize = 2;
/// Vietnamese-only letters per word: measured 0.25–0.58 on real Vietnamese, ≤ 0.05 on English quoting a name.
const MIN_VIETNAMESE_RATIO: f64 = 0.15;
const MIN_WORDS: usize = 2;
const MIN_ENGLISH_WORDS: usize = 8;
const MIN_ENGLISH_FUNCTION_WORDS: usize = 3;
/// Quotes, code and quoted lines: text that carries one is likely words meant for someone else.
static QUOTING: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?m)[\"“”`]|^\\s*>").unwrap());

fn words(text: &str) -> Vec<&str> {
    text.split_whitespace().filter(|w| w.chars().any(char::is_alphabetic)).collect()
}

fn letters_only(w: &str) -> String {
    w.to_lowercase().chars().filter(|c| c.is_alphabetic()).collect()
}

/// The language of one piece of the user's text, or `None` when it does not say.
pub(crate) fn detect_reply_language(text: &str, english_allowed: bool) -> Option<ReplyLanguage> {
    let normalized = ComposingNormalizerBorrowed::new_nfc().normalize(text);
    let body = crate::basic::appearance::js_trim(&normalized);
    let all = words(body);
    if all.len() < MIN_WORDS {
        return None;
    }
    let accented = VIETNAMESE_ACCENTED.find_iter(body).count();
    if accented >= MIN_VIETNAMESE_LETTERS && accented as f64 / all.len() as f64 >= MIN_VIETNAMESE_RATIO {
        let own = VIETNAMESE_ONLY.is_match(body);
        if own || all.iter().any(|w| VIETNAMESE_WORDS.contains(&letters_only(w).as_str())) {
            return Some(ReplyLanguage::Vietnamese);
        }
    }
    if !english_allowed || accented > 0 || QUOTING.is_match(body) || all.len() < MIN_ENGLISH_WORDS {
        return None;
    }
    let plain: Vec<String> =
        all.iter().map(|w| w.to_lowercase().chars().filter(|c| c.is_ascii_lowercase() || *c == '\'').collect()).collect();
    if (plain.iter().filter(|w| !w.is_empty()).count() as f64) / (all.len() as f64) < 0.8 {
        return None;
    }
    let function_words = plain.iter().filter(|w| ENGLISH_WORDS.contains(&w.as_str())).count();
    (function_words >= MIN_ENGLISH_FUNCTION_WORDS).then_some(ReplyLanguage::English)
}

/// A whole line PPM writes around the user's words: a `[…]` marker, or a `(…)` note for the model.
static PPM_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[^\S\r\n]*(?:\[[^\]\r\n]*\]|\([^\r\n]*\))[^\S\r\n]*$").unwrap());
/// The several-files marker, which spans lines (`with_sent_files`).
static FILES_MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\[Attached files:\n[\s\S]*?\n\]$").unwrap());

/// The user's own text in a message body: a voice message's transcript without its marker and the English note PPM
/// writes for the model, and none of PPM's file markers, file notes or the "(My reply to the … card.)" line a forwarded
/// reply opens with. Those are English whatever the user speaks, and a short Vietnamese reply under them read as English.
pub(crate) fn user_text_of(body: &str) -> String {
    let (before, voice) = crate::speech::voice_hints::split_voice_message(body);
    let joined = format!("{before}\n{}", voice.map(|v| v.transcript).unwrap_or_default());
    let without_files = FILES_MARKER.replace_all(&joined, "");
    crate::basic::appearance::js_trim(&PPM_LINE.replace_all(&without_files, "")).to_owned()
}

/// The JSON line that ends a server-written block (`<start>…header…\n{json}<end>`), when `text` carries one.
fn block_json(text: &str, start: &str, end: &str) -> Option<Value> {
    let at = text.rfind(start)?;
    let rest = &text[at + start.len()..];
    let body = &rest[..rest.find(end)?];
    serde_json::from_str(body.rsplit('\n').next()?).ok()
}

/// What a message's sender blocks say, as TS `decodeMessageBlocks` reads them for this purpose.
struct Senders {
    content: String,
    from_session: bool,
    from_assistant: bool,
    /// `(ok, choice)` of a user-words block.
    user_words: Option<(bool, bool)>,
    schedule_run: bool,
    reply_to: bool,
}

fn senders(message: &str) -> Senders {
    let (content, blocks) = crate::chat::rollout::decode_message_blocks(message);
    let from_assistant = blocks.from_session
        && block_json(message, crate::assistant::forward_blocks::FROM_SESSION_BLOCK_START, "\n</ppm-from-session-v1>")
            .is_some_and(|v| v["kind"] == "assistant");
    let user_words = blocks.user_words.then(|| {
        let v = block_json(message, "\n\n<ppm-user-words-v1>\n", "\n</ppm-user-words-v1>").unwrap_or(Value::Null);
        (v["ok"] == true, v["choice"].is_object())
    });
    Senders {
        content,
        from_session: blocks.from_session,
        from_assistant,
        user_words,
        schedule_run: blocks.schedule_run,
        reply_to: crate::assistant::provenance::decode_reply(message).1.is_some(),
    }
}

/// The language of a message the user sent to a chat that works for them, or `None` when the message is not the user's
/// own words (another chat's, the Assistant's, PPM's) or its words do not say. A press (OK, a choice) says nothing: its
/// words are the card's, written by an AI. `origin` is the trace origin (`ws`, `telegram`, `session`, …).
pub(crate) fn user_words_language(origin: &str, message: &str) -> Option<ReplyLanguage> {
    let s = senders(message);
    if s.from_session || s.schedule_run {
        return None;
    }
    if let Some((ok, choice)) = s.user_words {
        if ok || choice {
            return None;
        }
        return detect_reply_language(&user_text_of(&s.content), false);
    }
    if !matches!(origin, "ws" | "telegram") {
        return None;
    }
    // A reply to a message (a card on Telegram, a line in the chat) may be the corrected draft itself.
    detect_reply_language(&user_text_of(&s.content), !s.reply_to)
}

/// Whether a message into a manager chat gets the language reminder: one another chat, a schedule or PPM sent (or the
/// provider carrying on by itself). Never the user's own words (typed, or forwarded from a card) and never the PPM
/// Assistant's: the user's turn needs no reminder, and the Assistant passes the answer on itself.
pub(crate) fn needs_language_reminder(origin: &str, message: &str) -> bool {
    if matches!(origin, "schedule" | "scheduler" | "ppm_ui" | "provider") {
        return true;
    }
    if origin != "session" {
        return false;
    }
    let s = senders(message);
    s.user_words.is_none() && !s.from_assistant
}

/// The line a manager chat reads in such a turn, last in the PPM block of that very message: the rule in its rules entry
/// is sent once per compaction and ends up hundreds of thousands of tokens behind the turn.
pub(crate) fn language_reminder_entry(language: ReplyLanguage) -> String {
    format!(
        "Reply to the user in {}. The user reads what you write at the end of this turn, although another chat or PPM sent this message; drafts for other people keep their own language.",
        language.as_str()
    )
}

const FILE: &str = "user-reply-language.json";

#[derive(Default)]
struct Held {
    language: Option<ReplyLanguage>,
    /// Another language seen once, waiting for a second message in a row before it is adopted.
    pending: Option<ReplyLanguage>,
}

/// One per PPM folder, loaded on first use.
static HELD: LazyLock<Mutex<HashMap<PathBuf, Held>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn load(home: &Path) -> Held {
    let path = home.join(FILE);
    let language = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            plog!(Warn, "reply-language", "", "could not read {FILE}: {e}");
            None
        }
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(v) => v["language"].as_str().and_then(ReplyLanguage::parse),
            Err(e) => {
                plog!(Warn, "reply-language", "", "could not read {FILE}: {e}");
                None
            }
        },
    };
    Held { language, pending: None }
}

fn save(home: &Path, language: ReplyLanguage) {
    let path = home.join(FILE);
    // Per process: a dev server and the live one may share the PPM folder.
    let tmp = home.join(format!("{FILE}.{}.tmp", std::process::id()));
    let body = serde_json::json!({ "language": language.as_str(), "at": jiff::Timestamp::now().to_string() }).to_string();
    match std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, &path)) {
        Ok(()) => plog!(Info, "reply-language", "", "the user's reply language is now {}", language.as_str()),
        Err(e) => plog!(Warn, "reply-language", "", "could not save the reply language: {e}"),
    }
}

/// The language last learned for the PPM folder `home`, or `None`.
pub(crate) fn current(home: &Path) -> Option<ReplyLanguage> {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    held.entry(home.to_owned()).or_insert_with(|| load(home)).language
}

/// Learns from a message the user may have written to a manager chat or the Assistant, and returns the language now
/// held. Never fails: a turn is never refused over this.
pub(crate) fn observe(home: &Path, origin: &str, message: &str) -> Option<ReplyLanguage> {
    let seen = user_words_language(origin, message);
    let mut all = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let held = all.entry(home.to_owned()).or_insert_with(|| load(home));
    let Some(seen) = seen else { return held.language };
    if Some(seen) == held.language {
        held.pending = None;
    } else if held.language.is_none() || held.pending == Some(seen) {
        // A language already known changes only after two messages in a row say so: one pasted log, one English
        // instruction or one AI-written suggestion the user pressed is not a new language, and every change re-sends
        // every manager's rules.
        held.pending = None;
        held.language = Some(seen);
        save(home, seen);
    } else {
        held.pending = Some(seen);
    }
    held.language
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::documents::{with_sent_files, SentFile};

    const VI: &str = "Chưa gửi tin cho Andy nhé, em kiểm lại thread trước đã";
    const EN_DRAFT: &str =
        "Hi Andy, thanks for checking this. The fix is in next sprint and we will let you know when it is on staging.";
    const ENGLISH: &str = "Please check the release and tell me what is still open for this week";

    fn from_child(body: &str) -> String {
        format!(
            "{body}\n\n<ppm-from-session-v1>\nMessage from PPM session \"Setup UK server\" (claude, session 6e71). That session's AI wrote the text above.\n{}\n</ppm-from-session-v1>",
            serde_json::json!({"version":1,"sessionId":"6e714757-eefd-4f45-bcc8-d60682159cc8","providerId":"claude","projectName":"Nxsys","title":"Setup UK server","sentAt":"2026-12-11T14:35:00.000Z"})
        )
    }
    fn from_assistant(body: &str) -> String {
        format!(
            "{body}\n\n<ppm-from-session-v1>\nMessage from PPM Assistant, another AI (claude, session a1).\n{}\n</ppm-from-session-v1>",
            serde_json::json!({"version":1,"sessionId":"a1","providerId":"claude","projectName":"__assistant__","title":"PPM Assistant","sentAt":"2026-12-11T14:35:00.000Z","kind":"assistant"})
        )
    }
    fn user_words(body: &str, ok: bool, choice: Option<(&str, &str)>) -> String {
        use crate::assistant::forward_blocks::{encode_user_words, UserWords};
        let w = UserWords {
            card_id: Some("a02f69bf-65f3-4e7a-9650-84e7bb2e10fc".into()),
            channel: "ppm".into(),
            at_ms: 1_765_467_600_000,
            draft_sha256: None,
            draft_to: None,
            ok,
            choice: choice.map(|(i, l)| (i.to_owned(), l.to_owned())),
        };
        encode_user_words(body, &w).unwrap()
    }
    fn replying(body: &str) -> String {
        let reply = crate::assistant::provenance::validate_reply(&serde_json::json!({"version":1,"sessionId":"s","providerId":"claude","messageId":"m","role":"assistant","timestamp":"2026-12-11T00:00:00Z","quote":"quoted","truncated":false})).unwrap();
        crate::assistant::provenance::encode_reply(body, &reply)
    }
    fn voice(transcript: &str) -> String {
        format!(
            "[Voice message (0:04), transcribed below; the audio needs no opening: voice/a.webm]\n{}\n{transcript}",
            crate::speech::voice_hints::VOICE_NOTE
        )
    }

    #[test]
    fn the_language_of_one_piece_of_text() {
        assert_eq!(detect_reply_language(VI, true), Some(ReplyLanguage::Vietnamese));
        assert_eq!(detect_reply_language("Đúng rồi", true), Some(ReplyLanguage::Vietnamese));
        // Telegram can send letters decomposed: the same word, written another way.
        let nfd: String = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd().normalize("Đúng rồi anh").into_owned();
        assert_ne!(nfd, "Đúng rồi anh");
        assert_eq!(detect_reply_language(&nfd, true), Some(ReplyLanguage::Vietnamese));
        // A bare OK, a single word or unaccented Vietnamese says nothing.
        for text in ["OK", "ok", "  oke  ", "Được", "A dang di tap gym chua ve", "ok em", "👍"] {
            assert_eq!(detect_reply_language(text, true), None, "{text}");
        }
        // English naming Vietnamese people is not Vietnamese, and the mix is not guessed at.
        let names = "Thăng, please check NX-7088 on staging before Friday and tell Tuyết when it is done";
        assert_eq!(detect_reply_language(names, true), None);
        // English only where allowed, without quotes, from enough real words.
        assert_eq!(detect_reply_language(ENGLISH, true), Some(ReplyLanguage::English));
        assert_eq!(detect_reply_language(ENGLISH, false), None);
        assert_eq!(detect_reply_language(&format!("Send this: \"{ENGLISH}\""), true), None);
        assert_eq!(detect_reply_language(&format!("> {ENGLISH}"), true), None);
        assert_eq!(detect_reply_language("check the release now", true), None);
        assert_eq!(detect_reply_language("NX-6297 PR #11616 3e99d02f merge deploy staging prod rollback", true), None);
        // French and Spanish accents are not Vietnamese; Vietnamese with only the shared accents is.
        assert_eq!(detect_reply_language("Le café est très bon à côté de la gare", false), None);
        assert_eq!(detect_reply_language("¿Qué día es mañana? Está aquí", false), None);
        assert_eq!(detect_reply_language("Xem file này giúp anh", false), Some(ReplyLanguage::Vietnamese));
    }

    #[test]
    fn learns_from_typed_words_and_card_replies_only() {
        assert_eq!(user_words_language("ws", VI), Some(ReplyLanguage::Vietnamese));
        assert_eq!(user_words_language("telegram", VI), Some(ReplyLanguage::Vietnamese));
        assert_eq!(user_words_language("session", &user_words(VI, false, None)), Some(ReplyLanguage::Vietnamese));
        // A voice message's transcript, never the marker and note PPM writes around it.
        for t in ["Không", "ok thôi", "OK em"] {
            assert_eq!(user_words_language("ws", &voice(t)), None, "{t}");
        }
        assert_eq!(user_words_language("ws", &voice("Chạy lại test đi em")), Some(ReplyLanguage::Vietnamese));
        assert_eq!(
            user_words_language("telegram", &format!("Gửi anh nhé\n\n{}", voice("Chạy lại test đi em"))),
            Some(ReplyLanguage::Vietnamese)
        );
        // None of PPM's file markers and notes, nor the line a forwarded reply opens with.
        let files = [SentFile { path: "C:/x/a.pdf".into(), name: "a.pdf".into(), label: "PDF".into(), bytes: 2048 }];
        assert_eq!(user_words_language("telegram", &with_sent_files("OK", &files)), None);
        assert_eq!(user_words_language("telegram", &with_sent_files("Xem file này giúp anh", &files)), Some(ReplyLanguage::Vietnamese));
        assert_eq!(user_words_language("telegram", "(My reply to the needs_decision card in project Nxsys.)\n\nOK"), None);
        assert_eq!(user_text_of("[Attached files:\nC:/a\nC:/b\n]\n\nđược"), "được");
        // A press of OK or of a choice: those words are the card's.
        assert_eq!(user_words_language("session", &user_words("OK", true, None)), None);
        let chosen = "I choose: Chuyển 3 ticket đã xong sang Done";
        assert_eq!(
            user_words_language("session", &user_words(chosen, false, Some(("done-3", "Chuyển 3 ticket đã xong sang Done")))),
            None
        );
        // Never English from a draft the user corrected for someone else.
        assert_eq!(user_words_language("session", &user_words(EN_DRAFT, false, None)), None);
        assert_eq!(user_words_language("telegram", &replying(EN_DRAFT)), None);
        assert_eq!(user_words_language("ws", &replying(VI)), Some(ReplyLanguage::Vietnamese));
        // Nothing from another chat, the Assistant, a schedule or PPM.
        assert_eq!(user_words_language("session", &from_child(VI)), None);
        assert_eq!(user_words_language("session", &from_assistant(VI)), None);
        for origin in ["schedule", "ppm_ui", "scheduler", "watch", ""] {
            assert_eq!(user_words_language(origin, VI), None, "{origin}");
        }
        // PPM's own instruction to stop a background shell goes in as `ws`; it quotes its ids.
        let kill = "Call the KillShell tool with task_id \"b1\" to stop that background command, then reply with just \"Stopped.\".";
        assert_eq!(user_words_language("ws", kill), None);
    }

    #[test]
    fn the_reminder_rides_on_messages_nobody_watching_sent() {
        assert!(needs_language_reminder("session", &from_child("The audit chat finished.")));
        for origin in ["schedule", "scheduler", "ppm_ui", "provider"] {
            assert!(needs_language_reminder(origin, "PPM Tasks — handed-off work needs you"), "{origin}");
        }
        assert!(!needs_language_reminder("ws", VI));
        assert!(!needs_language_reminder("telegram", VI));
        assert!(!needs_language_reminder("session", &user_words("OK", true, None)));
        assert!(!needs_language_reminder("session", &from_assistant("Miu hỏi tiến độ")));
        assert!(!needs_language_reminder("", VI));
        let line = language_reminder_entry(ReplyLanguage::Vietnamese);
        assert!(line.starts_with("Reply to the user in Vietnamese."));
        assert!(line.contains("drafts for other people keep their own language"));
        assert!(line.chars().count() < 220);
    }

    #[test]
    fn the_language_ppm_keeps() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        assert_eq!(current(home), None);
        assert_eq!(observe(home, "ws", VI), Some(ReplyLanguage::Vietnamese));
        assert_eq!(observe(home, "session", &user_words("OK", true, None)), Some(ReplyLanguage::Vietnamese));
        assert_eq!(observe(home, "session", &user_words(EN_DRAFT, false, None)), Some(ReplyLanguage::Vietnamese));
        assert_eq!(observe(home, "session", &from_child(EN_DRAFT)), Some(ReplyLanguage::Vietnamese));
        // One English message does not change it; two in a row do, and one that says nothing does not break the run.
        assert_eq!(observe(home, "ws", ENGLISH), Some(ReplyLanguage::Vietnamese));
        assert_eq!(observe(home, "ws", VI), Some(ReplyLanguage::Vietnamese));
        assert_eq!(observe(home, "ws", ENGLISH), Some(ReplyLanguage::Vietnamese));
        assert_eq!(observe(home, "ws", "OK"), Some(ReplyLanguage::Vietnamese));
        assert_eq!(observe(home, "ws", ENGLISH), Some(ReplyLanguage::English));
    }

    #[test]
    fn it_survives_a_restart_and_an_unreadable_file_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        observe(home, "ws", VI);
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(home.join(FILE)).unwrap()).unwrap();
        assert_eq!(saved["language"], "Vietnamese");
        // A new process reads it back.
        assert_eq!(load(home).language, Some(ReplyLanguage::Vietnamese));
        std::fs::write(home.join(FILE), "{not json").unwrap();
        assert_eq!(load(home).language, None);
        std::fs::write(home.join(FILE), r#"{"language":"Klingon"}"#).unwrap();
        assert_eq!(load(home).language, None);
    }
}
