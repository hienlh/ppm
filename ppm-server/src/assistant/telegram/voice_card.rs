//! The texts of a voice message on Telegram (`assistant-telegram-voice-card.ts`): the status the bot replies with at
//! once, which is then edited into the review card, the "Sent" or "Cancelled" note, or the reason it could not be read.
//! Every piece of user or tool text is escaped here; callers pass plain text. Also the voice part a message carries
//! (`shared/voice-message.ts`: marker line, note and transcript).
use super::redact::redact_for_telegram;
use crate::notifications::escape_html;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

pub const VOICE_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// The longest voice message PPM reads, in seconds.
pub const VOICE_MAX_SECONDS: i64 = 120;
pub const WHISPER_MISSING_TEXT: &str = "PPM has no Whisper installed yet, so it can't read voice messages. Open PPM → Settings → Voice to install it.";
pub const VOICE_TRANSCRIBING_TEXT: &str = "🎙 Voice message — transcribing…";
pub const AUDIO_TRANSCRIBING_TEXT: &str = "🎵 Audio file — transcribing…";
pub const VOICE_FORWARDED_TEXT: &str = "PPM reads your own voice messages only, not forwarded ones. Nothing was sent.";
pub const AUDIO_FORMAT_TEXT: &str = "PPM reads voice messages and audio files in mp3, m4a, ogg, opus, wav or webm. Nothing was sent.";
pub const VOICE_OLD_TEXT: &str = "A voice message sent while PPM was off is not read. Send it again if it still matters.";
pub const VOICE_REPLY_HINT: &str = "Reply to this message with the corrected text to replace it.";
/// Longest replacement a card can show. Telegram refuses a message over 4096 characters, and the card adds its header,
/// the reason and the hint around the transcript: an edit that fails would leave the old transcript on screen while Send
/// delivered the new one.
pub const VOICE_REPLACE_MAX_CHARS: usize = 3_500;
pub const VOICE_REPLACE_TOO_LONG_TEXT: &str =
    "That is too long to replace the transcript with (at most 3,500 characters). The card is unchanged; send a shorter text, or Cancel and send it as a message.";
pub const VOICE_REPLY_PLEASE_TEXT: &str = "Reply with the corrected text to replace the transcript.";

fn quote(text: &str) -> String {
    format!("<blockquote>{}</blockquote>", escape_html(&redact_for_telegram(text)))
}
/// Escaped and redacted, as the quoted transcript is: a fix or a learned word must not show a secret it hides.
fn safe(text: &str) -> String {
    escape_html(&redact_for_telegram(text))
}

/// 42 -> "0:42", 125 -> "2:05".
pub fn format_voice_duration(sec: f64) -> String {
    let total = if sec.is_finite() { sec.max(0.0).round() as i64 } else { 0 };
    format!("{}:{:02}", total / 60, total % 60)
}

/// What a voice message (or an audio file) too long or too large to read is told; `None` when it can be read.
pub fn voice_refusal(voice: &Value, what: &str) -> Option<String> {
    if voice["file_id"].as_str().is_none_or(str::is_empty) {
        return Some(format!("Telegram did not hand over the {what}."));
    }
    let duration = voice["duration"].as_f64().unwrap_or(0.0);
    if duration > VOICE_MAX_SECONDS as f64 {
        return Some(format!(
            "That {what} is {} long; PPM reads {what}s up to {}. Nothing was sent.",
            format_voice_duration(duration),
            format_voice_duration(VOICE_MAX_SECONDS as f64)
        ));
    }
    if voice["file_size"].as_u64().unwrap_or(0) > VOICE_MAX_BYTES {
        return Some(format!("That {what} is larger than 10 MB. Nothing was sent."));
    }
    None
}

/// The reply sent the moment a voice message arrives; `follows_photo_at` names a photo already sent.
pub fn voice_status_html(follows_photo_at: Option<&str>, audio_file: bool) -> String {
    let head = if audio_file { AUDIO_TRANSCRIBING_TEXT } else { VOICE_TRANSCRIBING_TEXT };
    match follows_photo_at {
        Some(at) => format!("{head}\n<i>It goes on as a follow-up to the photo sent at {}.</i>", escape_html(at)),
        None => head.to_owned(),
    }
}

/// The reply to a voice message while the feature is off — said plainly, instead of the generic "text, photos and files only".
/// The button to turn it on is offered by the caller only when Whisper is installed; without it the reply says where to
/// install.
pub fn voice_off_html(whisper_ready: bool) -> String {
    let how = if whisper_ready { "Turn them on here, or in PPM → Settings → Voice." } else { "Install Whisper and turn them on in PPM → Settings → Voice." };
    format!("🔇 Voice messages are turned off in PPM, so this one was not read and nothing was sent.\n<i>{how}</i>")
}

/// Seconds as the card shows them: "4.1 s". JS rounds an exact tie (…25 → …3) up where Rust's formatter goes to even.
fn seconds(ms: u64) -> String {
    let exact_tie = ms % 500 == 250;
    format!("{:.1} s", (if exact_tie { ms + 50 } else { ms }) as f64 / 1000.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timing {
    pub whisper_ms: u64,
    pub haiku_ms: Option<u64>,
}

/// How long each step took, on one line; Haiku only when it ran.
pub fn voice_timing_text(t: &Timing) -> String {
    match t.haiku_ms {
        Some(h) => format!("Whisper {} · Haiku {}", seconds(t.whisper_ms), seconds(h)),
        None => format!("Whisper {}", seconds(t.whisper_ms)),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fix {
    pub from: String,
    pub to: String,
}

/// "Fixed: <s>BPM</s> → <b>PPM</b> · …": every word the clean-up replaced, so none goes unseen.
pub fn voice_fixes_html(fixes: &[Fix]) -> Option<String> {
    (!fixes.is_empty()).then(|| format!("Fixed: {}", fixes.iter().map(|f| format!("<s>{}</s> → <b>{}</b>", safe(&f.from), safe(&f.to))).collect::<Vec<_>>().join(" · ")))
}

/// The extension an audio file is stored under — one the chat's player accepts — from its MIME type, else from its file
/// name; `None` for a format PPM does not read.
pub fn audio_file_ext(audio: &Value) -> Option<String> {
    let by_mime = audio["mime_type"].as_str().and_then(|m| {
        Some(match m.to_ascii_lowercase().split(';').next().unwrap_or("").trim() {
            "audio/mpeg" | "audio/mp3" => "mp3",
            "audio/mp4" | "audio/x-m4a" | "audio/m4a" | "audio/aac" => "m4a",
            "audio/ogg" => "ogg",
            "audio/opus" => "opus",
            "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
            "audio/webm" => "webm",
            _ => return None,
        })
    });
    if let Some(e) = by_mime {
        return Some(e.to_owned());
    }
    let name = audio["file_name"].as_str().unwrap_or("");
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).filter(|e| (2..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()))?;
    ["mp3", "m4a", "mp4", "ogg", "oga", "opus", "wav", "webm"].contains(&ext.as_str()).then_some(ext)
}

/// A word self-learning learned: "PPM (heard as BPM)".
#[derive(Clone, Debug, PartialEq)]
pub struct Learned {
    pub word: String,
    pub from: String,
}
fn learned_text(l: &Learned) -> String {
    if l.from.is_empty() { l.word.clone() } else { format!("{} (heard as {})", l.word, l.from) }
}

/// "1 photo · your text": what else goes with the voice in the same message; `None` when nothing.
pub fn with_it_text(images: usize, has_text: bool) -> Option<String> {
    let mut parts = Vec::new();
    if images > 0 {
        parts.push(format!("{images} photo{}", if images == 1 { "" } else { "s" }));
    }
    if has_text {
        parts.push("your text".to_owned());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Label {
    /// Haiku tidied it.
    Cleaned,
    /// It could not be tidied (see the reason).
    Raw,
    /// The user's own words.
    Replaced,
    /// The clean-up is off.
    Plain,
}

pub struct CardView<'a> {
    pub transcript: &'a str,
    pub label: Label,
    pub reason: Option<&'a str>,
    pub with_it: Option<&'a str>,
    pub fixes: &'a [Fix],
    pub timing: Option<Timing>,
}

pub fn voice_card_html(v: &CardView) -> String {
    let head = match v.label {
        Label::Raw => "⚠️ <b>Transcript · raw</b>",
        Label::Replaced => "✏️ <b>Transcript · replaced</b>",
        Label::Plain => "🎙 <b>Transcript</b>",
        Label::Cleaned => "🎙 <b>Transcript · cleaned</b>",
    };
    let mut lines = vec![head.to_owned()];
    if v.label == Label::Raw {
        lines.push(match v.reason {
            Some(r) if !r.is_empty() => format!("Could not tidy it: {}", escape_html(r)),
            _ => "Could not tidy it.".to_owned(),
        });
    }
    lines.push(quote(v.transcript));
    // A replaced transcript is the user's own words: the clean-up's fixes no longer describe it.
    if let Some(f) = (v.label == Label::Cleaned).then(|| voice_fixes_html(v.fixes)).flatten() {
        lines.push(f);
    }
    if let Some(w) = v.with_it {
        lines.push(format!("With it: {}", escape_html(w)));
    }
    if let Some(t) = &v.timing {
        lines.push(format!("<i>{}</i>", voice_timing_text(t)));
    }
    lines.push(format!("<i>{VOICE_REPLY_HINT}</i>"));
    lines.join("\n")
}

#[derive(Default)]
pub struct SentExtras<'a> {
    pub learned: &'a [Learned],
    /// Given only when no card was shown (review off): otherwise the card already said them.
    pub fixes: Option<&'a [Fix]>,
    pub timing: Option<Timing>,
    /// It answers a card or a task: whether it went there is said in the line after this note.
    pub answers: bool,
}

pub fn voice_sent_html(transcript: &str, extras: &SentExtras) -> String {
    let head = if extras.answers { "🎙 <b>Transcript</b>" } else { "✅ <b>Sent</b>" };
    let mut lines = vec![head.to_owned(), quote(transcript)];
    if let Some(f) = extras.fixes.and_then(voice_fixes_html) {
        lines.push(f);
    }
    if let Some(t) = &extras.timing {
        lines.push(format!("<i>{}</i>", voice_timing_text(t)));
    }
    if !extras.learned.is_empty() {
        lines.push(format!("<i>Learned: {}. Undo in PPM → Settings → Voice.</i>", safe(&extras.learned.iter().map(learned_text).collect::<Vec<_>>().join(", "))));
    }
    lines.join("\n")
}

pub fn voice_expired_html(rest_sent: bool) -> &'static str {
    if rest_sent {
        "⌛ <b>Expired</b> — nobody pressed Send within a day, so the voice message was dropped; what came with it was sent without it."
    } else {
        "⌛ <b>Expired</b> — nobody pressed Send within a day, so the voice message was dropped."
    }
}

pub fn voice_cancelled_html(rest_sent: bool) -> &'static str {
    if rest_sent { "<b>Cancelled</b> — the voice message was dropped; the rest was sent without it." } else { "<b>Cancelled</b> — nothing was sent." }
}

/// Why the audio could not be read: the pipeline's error code and message.
#[derive(Clone, Debug, Default)]
pub struct VoiceError {
    pub code: Option<String>,
    pub message: String,
}
impl VoiceError {
    pub fn new(message: &str) -> Self {
        Self { code: None, message: message.to_owned() }
    }
}

/// What a failure to read the audio says, by the pipeline's error code.
pub fn voice_error_html(e: &VoiceError) -> String {
    match e.code.as_deref() {
        Some("whisper_missing") => format!("⚠️ {}", escape_html(WHISPER_MISSING_TEXT)),
        Some("ffmpeg_missing") => format!("⚠️ {}", escape_html(&e.message)),
        _ => format!("⚠️ Couldn't read the voice message: {}", escape_html(&e.message)),
    }
}

/// The voice part of a message: the stored audio, its length and its transcript.
pub struct VoicePart {
    pub path: String,
    pub duration_sec: f64,
    pub transcript: String,
}

const NOTE: &str = "(Transcribed automatically from speech, so words may be misheard, especially technical terms and names. Read it in context; where something does not make sense, ask instead of guessing.)";
static MARKER_AT_LINE_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^([^\S\r\n]*)\[Voice message \(").unwrap());

fn marker_line(path: &str, duration_sec: f64) -> String {
    let one_line = path.split(['\r', '\n']).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    format!("[Voice message ({}), transcribed below; the audio needs no opening: {}]", format_voice_duration(duration_sec), one_line.trim())
}

/// The voice part as the message carries it: marker line, note, transcript. A transcript line that would pass for a
/// marker is made not to.
pub fn encode_voice_part(p: &VoicePart) -> String {
    let transcript = MARKER_AT_LINE_START.replace_all(p.transcript.trim(), "${1}\u{200b}[Voice message (").into_owned();
    format!("{}\n{NOTE}\n{transcript}", marker_line(&p.path, p.duration_sec))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_voice_message_too_long_too_large_or_missing_is_refused_in_words() {
        assert_eq!(voice_refusal(&json!({"duration":3}), "voice message").unwrap(), "Telegram did not hand over the voice message.");
        assert_eq!(
            voice_refusal(&json!({"file_id":"f","duration":125}), "audio file").unwrap(),
            "That audio file is 2:05 long; PPM reads audio files up to 2:00. Nothing was sent."
        );
        assert_eq!(voice_refusal(&json!({"file_id":"f","file_size":11_000_000}), "voice message").unwrap(), "That voice message is larger than 10 MB. Nothing was sent.");
        assert!(voice_refusal(&json!({"file_id":"f","duration":120,"file_size":10_485_760}), "voice message").is_none());
    }

    #[test]
    fn the_card_says_what_was_tidied_and_how_long_it_took() {
        let fixes = [Fix { from: "BPM".into(), to: "PPM".into() }];
        let card = voice_card_html(&CardView {
            transcript: "Deploy <PPM>",
            label: Label::Cleaned,
            reason: None,
            with_it: with_it_text(2, true).as_deref(),
            fixes: &fixes,
            timing: Some(Timing { whisper_ms: 4125, haiku_ms: Some(250) }),
        });
        assert_eq!(
            card,
            "🎙 <b>Transcript · cleaned</b>\n<blockquote>Deploy &lt;PPM&gt;</blockquote>\nFixed: <s>BPM</s> → <b>PPM</b>\nWith it: 2 photos · your text\n<i>Whisper 4.1 s · Haiku 0.3 s</i>\n<i>Reply to this message with the corrected text to replace it.</i>"
        );
        let raw = voice_card_html(&CardView { transcript: "x", label: Label::Raw, reason: Some("no <key>"), with_it: None, fixes: &fixes, timing: None });
        assert!(raw.starts_with("⚠️ <b>Transcript · raw</b>\nCould not tidy it: no &lt;key&gt;\n<blockquote>x</blockquote>\n<i>Reply"), "{raw}");
        assert!(!raw.contains("Fixed:"), "fixes only describe a cleaned transcript");
    }

    #[test]
    fn audio_files_are_known_by_their_mime_type_then_their_name() {
        assert_eq!(audio_file_ext(&json!({"mime_type":"audio/mpeg; codecs=x"})).as_deref(), Some("mp3"));
        assert_eq!(audio_file_ext(&json!({"mime_type":"application/octet-stream","file_name":"Memo.M4A"})).as_deref(), Some("m4a"));
        assert_eq!(audio_file_ext(&json!({"file_name":"memo.flac"})), None);
        assert_eq!(audio_file_ext(&json!({})), None);
    }

    #[test]
    fn a_transcript_cannot_pass_for_a_marker_and_the_path_stays_on_one_line() {
        let part = VoicePart { path: "/u/a\nb.ogg ".into(), duration_sec: 65.4, transcript: "  hi\n  [Voice message (9:99)] x ".into() };
        assert_eq!(
            encode_voice_part(&part),
            format!("[Voice message (1:05), transcribed below; the audio needs no opening: /u/a b.ogg]\n{NOTE}\nhi\n  \u{200b}[Voice message (9:99)] x")
        );
    }

    #[test]
    fn errors_name_the_missing_tool_and_the_sent_note_lists_what_was_learned() {
        assert_eq!(voice_error_html(&VoiceError { code: Some("whisper_missing".into()), message: "x".into() }), "⚠️ PPM has no Whisper installed yet, so it can't read voice messages. Open PPM → Settings → Voice to install it.");
        assert_eq!(voice_error_html(&VoiceError::new("boom <1>")), "⚠️ Couldn't read the voice message: boom &lt;1&gt;");
        let learned = [Learned { word: "Hono".into(), from: "hô nô".into() }, Learned { word: "PPM".into(), from: String::new() }];
        assert_eq!(
            voice_sent_html("ok", &SentExtras { learned: &learned, ..Default::default() }),
            "✅ <b>Sent</b>\n<blockquote>ok</blockquote>\n<i>Learned: Hono (heard as hô nô), PPM. Undo in PPM → Settings → Voice.</i>"
        );
    }
}
