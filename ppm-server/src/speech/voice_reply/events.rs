//! A voice reply as the server stores it and announces it (TS `src/shared/voice-reply-events.ts`): the entry, the keys
//! an answer finds its reply under, and the `voice-reply:ready` event sent on `/ws/global`.
use icu_normalizer::ComposingNormalizer;
use serde::{Deserialize, Serialize};

pub(crate) const READY_EVENT: &str = "voice-reply:ready";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Entry {
    /// A stored voice file (`is_stored_voice_path`), played through the uploads route.
    pub path: String,
    pub duration_sec: f64,
    /// The language it was read in.
    pub lang: String,
    pub sid: i64,
    pub created_at: String,
    /// The model it was read with (ppm/177), left out for Supertonic 3 so an entry stays what it was before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// JS `\s`: what a regex `\s` matches, which is not Rust's `char::is_whitespace` (U+0085 is not one, U+FEFF is).
pub(crate) fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

/// A hash of an answer's text that ignores whitespace (TS `answerTextHash`, cyrb53 over UTF-16 code units): the server
/// collects the answer from the stream's text pieces, the chat joins its messages with blank lines, and both must land
/// on the same key.
pub(crate) fn answer_text_hash(text: &str) -> String {
    let nfc = ComposingNormalizer::new_nfc().normalize(text);
    let squeezed: String = nfc.chars().filter(|c| !is_js_space(*c)).collect();
    let (mut h1, mut h2): (u32, u32) = (0xdeadbeef, 0x41c6ce57);
    for ch in squeezed.encode_utf16() {
        let ch = u32::from(ch);
        h1 = (h1 ^ ch).wrapping_mul(2654435761);
        h2 = (h2 ^ ch).wrapping_mul(1597334677);
    }
    h1 = (h1 ^ (h1 >> 16)).wrapping_mul(2246822507) ^ (h2 ^ (h2 >> 13)).wrapping_mul(3266489909);
    h2 = (h2 ^ (h2 >> 16)).wrapping_mul(2246822507) ^ (h1 ^ (h1 >> 13)).wrapping_mul(3266489909);
    format!("{:x}", (u64::from(h2 & 0x1f_ffff) << 32) | u64::from(h1))
}

pub(crate) fn key_for_voice(path: &str) -> String {
    format!("voice:{path}")
}
pub(crate) fn key_for_turn(turn_id: &str) -> String {
    format!("turn:{turn_id}")
}
pub(crate) fn key_for_text(text: &str) -> String {
    format!("text:{}", answer_text_hash(text))
}

/// Every key an answer may find its reply under, most specific first (TS `voiceReplyKeysOf`).
pub(crate) fn keys_of(text: &str, voice_path: Option<&str>, turn_id: Option<&str>) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(p) = voice_path.filter(|p| !p.is_empty()) {
        keys.push(key_for_voice(p));
    }
    if let Some(t) = turn_id.filter(|t| !t.is_empty()) {
        keys.push(key_for_turn(t));
    }
    if text.chars().any(|c| !is_js_space(c)) {
        keys.push(key_for_text(text));
    }
    keys
}

/// `voice-reply:ready`: a reply is stored. `source` is where the message that opened the turn came from (a Telegram one
/// also gets a voice note there); `telegram_ready` says the file is the Ogg/Opus Telegram shows as a voice note;
/// `requested` that someone pressed Listen, so that device plays it and no other does by itself.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Ready {
    #[serde(flatten)]
    pub entry: Entry,
    pub session_id: String,
    pub keys: Vec<String>,
    pub source: &'static str,
    pub telegram_ready: bool,
    /// Names the Telegram answer this reply belongs to, taken when its turn ended. Never sent to browsers.
    #[serde(skip)]
    pub anchor: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub requested: bool,
}

/// Every stored reply, for whoever forwards it: `/ws/global` and the Telegram bridge (TS `voice-reply-bus.ts`).
static BUS: std::sync::LazyLock<tokio::sync::broadcast::Sender<Ready>> = std::sync::LazyLock::new(|| tokio::sync::broadcast::channel(64).0);

pub(crate) fn subscribe() -> tokio::sync::broadcast::Receiver<Ready> {
    BUS.subscribe()
}

pub(crate) fn emit(ready: Ready) {
    let _ = BUS.send(ready);
}

/// Auto-listen is on and a Telegram voice note was answered, but there is no voice note to send: the PPM voice is not
/// installed on this computer (ppm/156; TS installs nothing and says nothing), or no installed model reads the answer's
/// language (ppm/177). The bridge says so in the chat, once per chat (and per language).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NoVoice {
    pub session_id: String,
    /// "vi" or "en": the language the note is written in.
    pub lang: &'static str,
    /// The answer's language when no installed model reads it; `None` when nothing is installed.
    pub unreadable: Option<String>,
}

static NO_VOICE_BUS: std::sync::LazyLock<tokio::sync::broadcast::Sender<NoVoice>> = std::sync::LazyLock::new(|| tokio::sync::broadcast::channel(16).0);

pub(crate) fn subscribe_no_voice() -> tokio::sync::broadcast::Receiver<NoVoice> {
    NO_VOICE_BUS.subscribe()
}

pub(crate) fn emit_no_voice(e: NoVoice) {
    let _ = NO_VOICE_BUS.send(e);
}

impl Ready {
    /// The `/ws/global` message browsers get: the event without its anchor.
    pub(crate) fn browser_message(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        v["type"] = READY_EVENT.into();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vectors printed by TS `answerTextHash` (62d8b6e2b) under bun.
    #[test]
    fn the_text_hash_is_the_one_the_chat_works_out() {
        for (text, hash) in [
            ("", "bdcb81aee8d83"),
            ("Hello world", "17fd461aa36556"),
            ("Dạ, em đã xem xong rồi ạ.", "1a76ac7e2a11d1"),
            ("Dạ, em  đã\nxem xong\trồi ạ.", "1a76ac7e2a11d1"),
            ("e\u{301}", "1efd8451e926d5"),
            ("é", "1efd8451e926d5"),
            ("😀 emoji", "34d7d68f690df"),
            ("a\u{a0}b\u{feff}c", "11f9f91ac18c8d"),
        ] {
            assert_eq!(answer_text_hash(text), hash, "{text:?}");
        }
    }

    #[test]
    fn keys_go_from_the_most_specific_to_the_text() {
        assert_eq!(keys_of("Hi", Some("/u/uploads/a.webm"), Some("t1")), ["voice:/u/uploads/a.webm", "turn:t1", "text:1c9893b0d1c6c0"]);
        assert_eq!(keys_of(" \n", None, None), Vec::<String>::new());
    }

    #[test]
    fn browsers_get_the_event_without_its_anchor() {
        let ready = Ready {
            entry: Entry { path: "/h/uploads/abcd1234-voice-reply.ogg".into(), duration_sec: 3.5, lang: "vi".into(), sid: 2, created_at: "2026-12-12T00:00:00.000Z".into(), model: None },
            session_id: "s1".into(),
            keys: vec!["text:1".into()],
            source: "telegram",
            telegram_ready: true,
            anchor: Some("a".into()),
            requested: false,
        };
        assert_eq!(
            ready.browser_message(),
            serde_json::json!({"type": "voice-reply:ready", "path": "/h/uploads/abcd1234-voice-reply.ogg", "durationSec": 3.5, "lang": "vi", "sid": 2,
                "createdAt": "2026-12-12T00:00:00.000Z", "sessionId": "s1", "keys": ["text:1"], "source": "telegram", "telegramReady": true})
        );
    }
}
