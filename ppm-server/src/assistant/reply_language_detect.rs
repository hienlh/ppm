//! Which language the user writes to the chats that work for them (a manager chat, the PPM Assistant), read from one
//! message of their own words (`user-reply-language-detect.ts`). The rule those chats follow named no language ("the
//! language of the user's own words"), and once an auto-compaction summarised away a chat's own answers in Vietnamese,
//! turns that another chat or PPM started were answered in English: the user's words left in view were often a bare
//! "OK" or a draft they corrected for someone outside, written in that person's language. So the language is read only
//! from words that say something, never from a press of OK or a choice, and English only from words typed straight
//! into the chat that quote nothing (a reply to a card may be the corrected draft itself).
//!
//! Pure: no store, no clock. Unknown is `None`, and the caller keeps what it knew before.
use crate::assistant::forward_blocks::{
    CARD_CONTEXT_BLOCK_END, CARD_CONTEXT_BLOCK_START, FROM_SESSION_BLOCK_END, FROM_SESSION_BLOCK_START,
    PROVENANCE_BLOCK_END, PROVENANCE_BLOCK_START, USER_WORDS_BLOCK_END, USER_WORDS_BLOCK_START,
};
use icu_normalizer::ComposingNormalizerBorrowed;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyLanguage {
    Vietnamese,
    English,
}

impl ReplyLanguage {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Vietnamese => "Vietnamese",
            Self::English => "English",
        }
    }
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "Vietnamese" => Some(Self::Vietnamese),
            "English" => Some(Self::English),
            _ => None,
        }
    }
}

/// Letters only Vietnamese uses among the languages a user is likely to write: `â`, `ê`, `ô`, `à`, `é`… are left out
/// because French, Portuguese and Spanish write them too.
const VIETNAMESE_ONLY: &str = "ăđơưạảằắẳẵặầấẩẫậẹẻẽềếểễệỉịĩọỏồốổỗộờớởỡợụủũừứửữựỳỵỷỹ";
/// Every accented letter Vietnamese writes, the shared ones included.
const VIETNAMESE_ACCENTED: &str = "ăâđêôơưàáảãạằắẳẵặầấẩẫậèéẻẽẹềếểễệìíỉĩịòóỏõọồốổỗộờớởỡợùúủũụừứửữựỳýỷỹỵ";
/// Common Vietnamese words: a text whose accents French or Spanish could also have written ("này giúp anh" has only
/// `à` and `ú`) counts as Vietnamese when it holds one of them.
const VIETNAMESE_WORDS: &[&str] = &[
    "anh", "em", "này", "không", "được", "nhé", "nha", "đi", "cho", "là", "của", "với", "thì", "mà", "rồi", "chưa", "có",
    "giúp", "làm", "gì", "sao", "vậy", "ạ", "nhỉ", "thế", "và", "các", "những", "đã", "sẽ", "cần", "xem",
];
/// Words that make a run of ASCII text English rather than a name, a command or unaccented Vietnamese.
const ENGLISH_WORDS: &[&str] = &[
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
static QUOTING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?m)["“”`]|^\s*>"#).unwrap());
/// A whole line PPM writes around the user's words: a `[…]` marker, or a `(…)` note for the model.
static PPM_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?mR)^[^\S\r\n]*(?:\[[^\]\r\n]*\]|\([^\r\n]*\))[^\S\r\n]*$").unwrap());
/// The several-files marker, which spans lines (`sent-file-message.ts`).
static FILES_MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?mR)^\[Attached files:\n[\s\S]*?\n\]$").unwrap());

fn letters_in(text: &str, set: &str) -> usize {
    text.chars().filter(|c| c.to_lowercase().any(|l| set.contains(l))).count()
}

fn words(text: &str) -> Vec<&str> {
    text.split_whitespace().filter(|w| w.chars().any(char::is_alphabetic)).collect()
}

/// The language of one piece of the user's text, or `None` when it does not say.
pub(crate) fn detect_reply_language(text: &str, english_allowed: bool) -> Option<ReplyLanguage> {
    let nfc = ComposingNormalizerBorrowed::new_nfc().normalize(text);
    let body = nfc.trim();
    let all = words(body);
    if all.len() < MIN_WORDS {
        return None;
    }
    let accented = letters_in(body, VIETNAMESE_ACCENTED);
    if accented >= MIN_VIETNAMESE_LETTERS && accented as f64 / all.len() as f64 >= MIN_VIETNAMESE_RATIO {
        let own = letters_in(body, VIETNAMESE_ONLY) > 0;
        let common = all.iter().any(|w| {
            let bare: String = w.to_lowercase().chars().filter(|c| c.is_alphabetic()).collect();
            VIETNAMESE_WORDS.contains(&bare.as_str())
        });
        if own || common {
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
    (plain.iter().filter(|w| ENGLISH_WORDS.contains(&w.as_str())).count() >= MIN_ENGLISH_FUNCTION_WORDS)
        .then_some(ReplyLanguage::English)
}

/// The user's own text in a message body: a voice message's transcript without its marker and the English note PPM
/// writes for the model, and none of PPM's file markers, file notes or the "(My reply to the … card.)" line a forwarded
/// reply opens with. Those are English whatever the user speaks, and a short Vietnamese reply under them read as English.
pub(crate) fn user_text_of(body: &str) -> String {
    let (before, voice) = crate::speech::voice_hints::split_voice_message(body);
    let joined = format!("{before}\n{}", voice.map(|v| v.transcript).unwrap_or_default());
    let no_files = FILES_MARKER.replace_all(&joined, "");
    PPM_LINE.replace_all(&no_files, "").trim().to_owned()
}

/// A trailing `start … end` block whose JSON is on the line after its header (`json_last_line`: on its last line), split
/// off `content`. The markers are written by the server alone (a sender's text has them broken), so a block's shape is
/// enough here: nothing this module decides authorizes anything.
fn trailing_block<'a>(content: &'a str, start: &str, end: &str, json_last_line: bool) -> Option<(&'a str, Value)> {
    let inner_end = content.strip_suffix(end)?;
    let at = inner_end.rfind(start)?;
    let inner = &inner_end[at + start.len()..];
    let split = if json_last_line { inner.rfind('\n')? } else { inner.find('\n')? };
    let json: Value = serde_json::from_str(&inner[split + 1..]).ok()?;
    json.is_object().then_some((&content[..at], json))
}

/// What `decodeMessageBlocks` tells this module: the text the user wrote, and the blocks that say whose words they are.
struct Blocks {
    content: String,
    reply_to: bool,
    from_session: Option<Value>,
    user_words: Option<Value>,
    schedule_run: bool,
}

const SCHEDULE_RUN_START: &str = "<ppm-schedule-run-v1>\n";
const SCHEDULE_RUN_END_BEFORE: &str = "\n</ppm-schedule-run-v1>\n\n";
const SCHEDULE_RUN_START_AFTER: &str = "\n\n<ppm-schedule-run-v1>\n";
const SCHEDULE_RUN_END_AFTER: &str = "\n</ppm-schedule-run-v1>";

/// The blocks of a message in `decodeMessageBlocks`' order: reply, turn refs, task refs, from-session (and its
/// provenance), the card and the user's words it pairs with, a schedule's run, voice hints.
fn decode_blocks(message: &str) -> Blocks {
    let (after_reply, reply) = crate::assistant::provenance::decode_reply(message);
    let (after_refs, _) = crate::tab_tools::decode_turn_refs(after_reply);
    let (after_tasks, _) = crate::assistant::forward_blocks::decode_task_refs(&after_refs);
    let (mut content, from_session) = match trailing_block(after_tasks, FROM_SESSION_BLOCK_START, FROM_SESSION_BLOCK_END, false) {
        Some((rest, from)) => (rest, Some(from)),
        None => (after_tasks, None),
    };
    let mut user_words = None;
    if let Some(ref from) = from_session {
        // A provenance block means something only on a message the PPM Assistant sent.
        if from["kind"] == "assistant" {
            if let Some((rest, _)) = trailing_block(content, PROVENANCE_BLOCK_START, PROVENANCE_BLOCK_END, false) {
                content = rest;
            }
        }
    } else {
        // The card's block rides right after the user's words and counts only beside a block naming the same card.
        let paired = trailing_block(content, CARD_CONTEXT_BLOCK_START, CARD_CONTEXT_BLOCK_END, true).and_then(|(rest, card)| {
            let (before, words) = trailing_block(rest, USER_WORDS_BLOCK_START, USER_WORDS_BLOCK_END, false)?;
            let same = words["cardId"].as_str().zip(card["cardId"].as_str()).is_some_and(|(w, c)| w.eq_ignore_ascii_case(c));
            same.then_some((before, words))
        });
        if let Some((before, words)) =
            paired.or_else(|| trailing_block(content, USER_WORDS_BLOCK_START, USER_WORDS_BLOCK_END, false))
        {
            content = before;
            user_words = Some(words);
        }
    }
    // A schedule's run is never another session's message nor the user's forwarded words.
    let mut schedule_run = false;
    if from_session.is_none() && user_words.is_none() {
        if let Some(rest) = content.strip_prefix(SCHEDULE_RUN_START) {
            if let Some(end) = rest.find(SCHEDULE_RUN_END_BEFORE) {
                content = &rest[end + SCHEDULE_RUN_END_BEFORE.len()..];
                schedule_run = true;
            }
        } else if let Some(at) = content.strip_suffix(SCHEDULE_RUN_END_AFTER).and_then(|c| c.rfind(SCHEDULE_RUN_START_AFTER)) {
            content = &content[..at];
            schedule_run = true;
        }
    }
    // Voice hints ride only on a message the user sent themself: no other sender, no forward, no run.
    let content = if from_session.is_none() && user_words.is_none() && !schedule_run {
        crate::speech::voice_hints::decode_voice_hints(content).0.to_owned()
    } else {
        content.to_owned()
    };
    Blocks { content, reply_to: reply.is_some(), from_session, user_words, schedule_run }
}

/// Origins of what the user types themself: in a PPM chat, or on Telegram to the Assistant.
const TYPED: &[&str] = &["ws", "telegram"];

/// The language of a message the user sent to a chat that works for them, or `None` when the message is not the user's
/// own words (another chat's, the Assistant's, PPM's) or its words do not say. A press (OK, a choice) says nothing: its
/// words are the card's, written by an AI.
pub(crate) fn user_words_language(origin: Option<&str>, message: &str) -> Option<ReplyLanguage> {
    let blocks = decode_blocks(message);
    if blocks.from_session.is_some() || blocks.schedule_run {
        return None;
    }
    if let Some(words) = blocks.user_words {
        if words["ok"] == true || words["choice"].is_object() {
            return None;
        }
        return detect_reply_language(&user_text_of(&blocks.content), false);
    }
    if !origin.is_some_and(|o| TYPED.contains(&o)) {
        return None;
    }
    // A reply to a message (a card on Telegram, a line in the chat) may be the corrected draft itself.
    detect_reply_language(&user_text_of(&blocks.content), !blocks.reply_to)
}

/// Origins of turns nobody watching the chat started: a schedule, a script schedule, PPM itself, and the provider
/// carrying on by itself after background work finished.
const UNATTENDED: &[&str] = &["schedule", "scheduler", "ppm_ui", "provider"];

/// Whether a message into a manager chat gets the language reminder: one another chat, a schedule or PPM sent. Never
/// the user's own words (typed, or forwarded from a card) and never the PPM Assistant's: the user's turn needs no
/// reminder, and the Assistant passes the answer on itself.
pub(crate) fn needs_language_reminder(origin: Option<&str>, message: &str) -> bool {
    if origin.is_some_and(|o| UNATTENDED.contains(&o)) {
        return true;
    }
    if origin != Some("session") {
        return false;
    }
    let blocks = decode_blocks(message);
    blocks.user_words.is_none() && !blocks.from_session.is_some_and(|f| f["kind"] == "assistant")
}

/// The line a manager chat reads in such a turn, in the PPM block of that very message: the rule in its rules entry is
/// sent once per compaction and ends up hundreds of thousands of tokens behind the turn, behind English Slack threads
/// and tool output, where it lost to them.
pub(crate) fn language_reminder_entry(language: ReplyLanguage) -> String {
    format!(
        "Reply to the user in {}. The user reads what you write at the end of this turn, although another chat or PPM \
         sent this message; drafts for other people keep their own language.",
        language.name()
    )
}

#[cfg(test)]
#[path = "reply_language_detect_tests.rs"]
pub(crate) mod tests;
