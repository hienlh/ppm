//! `user-reply-language.test.ts`: which language a manager chat is told to write in, learned from the user's own words.
use super::*;
use crate::assistant::forward_blocks::{encode_user_words, UserWords};
use crate::assistant::telegram::documents::{with_sent_files, SentFile};
use crate::assistant::telegram::voice_card::{encode_voice_part, VoicePart};
use icu_normalizer::DecomposingNormalizerBorrowed;

const CARD: &str = "a02f69bf-65f3-4e7a-9650-84e7bb2e10fc";
pub(crate) const VI: &str = "Chưa gửi tin cho Andy nhé, em kiểm lại thread trước đã";
pub(crate) const EN_DRAFT: &str =
    "Hi Andy, thanks for checking this. The fix is in next sprint and we will let you know when it is on staging.";
pub(crate) const ENGLISH: &str = "Please check the release and tell me what is still open for this week";

pub(crate) fn forwarded(content: &str, ok: bool, choice: Option<(&str, &str)>) -> String {
    let words = UserWords {
        card_id: Some(CARD.into()),
        channel: "ppm".into(),
        at_ms: 1_797_000_000_000,
        ok,
        choice: choice.map(|(i, l)| (i.to_owned(), l.to_owned())),
        ..Default::default()
    };
    encode_user_words(content, &words).unwrap()
}

/// A message another chat sent (`kind: "assistant"` when the PPM Assistant did), as `collab/send.rs` writes it.
pub(crate) fn from_session(content: &str, assistant: bool) -> String {
    let kind = if assistant { r#","kind":"assistant""# } else { "" };
    format!(
        "{content}\n\n<ppm-from-session-v1>\nMessage from PPM session \"Setup UK server\" (claude, session 6e714757).\n\
         {{\"version\":1,\"sessionId\":\"6e714757-eefd-4f45-bcc8-d60682159cc8\",\"providerId\":\"claude\",\"projectName\":\"Nxsys\",\"title\":\"Setup UK server\",\"sentAt\":\"2026-12-11T14:35:00.000Z\"{kind}}}\n</ppm-from-session-v1>"
    )
}

fn replying(content: &str) -> String {
    let reply = crate::assistant::provenance::DecodedReply {
        session_id: "s".into(),
        provider_id: "claude".into(),
        message_id: "m".into(),
        sdk_uuid: None,
        role: "assistant".into(),
        timestamp: "2026-12-11T00:00:00Z".into(),
        quote: "quoted".into(),
        truncated: false,
    };
    crate::assistant::provenance::encode_reply(content, &reply)
}

fn detect(text: &str, english: bool) -> Option<&'static str> {
    detect_reply_language(text, english).map(ReplyLanguage::name)
}

#[test]
fn reads_vietnamese_from_its_own_letters() {
    assert_eq!(detect(VI, true), Some("Vietnamese"));
    assert_eq!(detect("Đúng rồi", true), Some("Vietnamese"));
    // Telegram can send letters decomposed: the same word, written another way.
    let nfd = DecomposingNormalizerBorrowed::new_nfd().normalize("Đúng rồi anh").into_owned();
    assert_ne!(nfd, "Đúng rồi anh");
    assert_eq!(detect(&nfd, true), Some("Vietnamese"));
}

#[test]
fn says_nothing_for_a_bare_ok_a_single_word_or_unaccented_vietnamese() {
    for text in ["OK", "ok", "  oke  ", "Được", "A dang di tap gym chua ve", "ok em", "👍"] {
        assert_eq!(detect(text, true), None, "{text}");
    }
}

#[test]
fn does_not_read_english_naming_vietnamese_people_as_vietnamese() {
    assert_eq!(detect("Thăng, please check NX-7088 on staging before Friday and tell Tuyết when it is done", true), None);
}

#[test]
fn reads_english_only_where_allowed_without_quotes_from_enough_real_words() {
    assert_eq!(detect(ENGLISH, true), Some("English"));
    assert_eq!(detect(ENGLISH, false), None);
    assert_eq!(detect(&format!("Send this: \"{ENGLISH}\""), true), None);
    assert_eq!(detect(&format!("> {ENGLISH}"), true), None);
    assert_eq!(detect("check the release now", true), None);
    assert_eq!(detect("NX-6297 PR #11616 3e99d02f merge deploy staging prod rollback", true), None);
}

#[test]
fn is_never_fooled_by_french_or_spanish_accents() {
    assert_eq!(detect("Le café est très bon à côté de la gare", false), None);
    assert_eq!(detect("¿Qué día es mañana? Está aquí", false), None);
    assert_eq!(detect("Xem file này giúp anh", false), Some("Vietnamese"));
}

fn lang(origin: Option<&str>, message: &str) -> Option<&'static str> {
    user_words_language(origin, message).map(ReplyLanguage::name)
}

#[test]
fn learns_from_typed_words_and_words_forwarded_from_a_card() {
    assert_eq!(lang(Some("ws"), VI), Some("Vietnamese"));
    assert_eq!(lang(Some("telegram"), VI), Some("Vietnamese"));
    assert_eq!(lang(Some("session"), &forwarded(VI, false, None)), Some("Vietnamese"));
}

#[test]
fn reads_a_voice_transcript_never_the_marker_and_note() {
    let voice = |t: &str| encode_voice_part(&VoicePart { path: "voice/a.webm".into(), duration_sec: 4.0, transcript: t.into() });
    for t in ["Không", "ok thôi", "OK em"] {
        assert_eq!(lang(Some("ws"), &voice(t)), None, "{t}");
    }
    assert_eq!(lang(Some("ws"), &voice("Chạy lại test đi em")), Some("Vietnamese"));
    assert_eq!(lang(Some("telegram"), &format!("Gửi anh nhé\n\n{}", voice("Chạy lại test đi em"))), Some("Vietnamese"));
}

#[test]
fn reads_none_of_ppm_file_markers_notes_or_the_forwarded_reply_line() {
    let files = [SentFile { path: "C:/x/a.pdf".into(), name: "a.pdf".into(), label: "PDF".into(), bytes: 2048 }];
    assert_eq!(lang(Some("telegram"), &with_sent_files("OK", &files)), None);
    assert_eq!(lang(Some("telegram"), &with_sent_files("Xem file này giúp anh", &files)), Some("Vietnamese"));
    assert_eq!(lang(Some("telegram"), "(My reply to the needs_decision card in project Nxsys.)\n\nOK"), None);
    // A line ending in \r\n is still a whole line, as JS's `m` flag reads it.
    assert_eq!(user_text_of("(My reply to the needs_decision card.)\r\nđược"), "được");
    assert_eq!(user_text_of("[Attached files:\nC:/a\nC:/b\n]\n\nđược"), "được");
}

#[test]
fn learns_nothing_from_a_press_of_ok_or_a_choice() {
    assert_eq!(lang(Some("session"), &forwarded("OK", true, None)), None);
    let label = "Chuyển 3 ticket đã xong sang Done";
    assert_eq!(lang(Some("session"), &forwarded(&format!("I choose: {label}"), false, Some(("done-3", label)))), None);
}

#[test]
fn never_learns_english_from_a_draft_corrected_for_someone_else() {
    assert_eq!(lang(Some("session"), &forwarded(EN_DRAFT, false, None)), None);
    assert_eq!(lang(Some("telegram"), &replying(EN_DRAFT)), None);
}

#[test]
fn learns_nothing_from_another_chat_the_assistant_a_schedule_or_ppm() {
    assert_eq!(lang(Some("session"), &from_session(VI, false)), None);
    assert_eq!(lang(Some("session"), &from_session(VI, true)), None);
    for origin in [Some("schedule"), Some("ppm_ui"), Some("scheduler"), Some("watch"), None] {
        assert_eq!(lang(origin, VI), None, "{origin:?}");
    }
    // PPM's own instruction to stop a background shell goes in as `ws`; it quotes its ids.
    let kill = r#"Call the KillShell tool with task_id "b1" to stop that background command, then reply with just "Stopped.""#;
    assert_eq!(lang(Some("ws"), kill), None);
    // A schedule's run block, in front of the prompt.
    let run = format!("<ppm-schedule-run-v1>\nA run of the schedule.\n{{}}\n</ppm-schedule-run-v1>\n\n{VI}");
    assert_eq!(lang(Some("ws"), &run), None);
}

#[test]
fn the_reminder_rides_on_messages_from_another_chat_a_schedule_or_ppm() {
    assert!(needs_language_reminder(Some("session"), &from_session("The audit chat finished.", false)));
    for origin in ["schedule", "scheduler", "ppm_ui", "provider"] {
        assert!(needs_language_reminder(Some(origin), "PPM Tasks — handed-off work needs you"), "{origin}");
    }
}

#[test]
fn the_reminder_never_rides_on_the_users_words_or_the_assistants_messages() {
    assert!(!needs_language_reminder(Some("ws"), VI));
    assert!(!needs_language_reminder(Some("telegram"), VI));
    assert!(!needs_language_reminder(Some("session"), &forwarded("OK", true, None)));
    assert!(!needs_language_reminder(Some("session"), &from_session("Miu hỏi tiến độ", true)));
    assert!(!needs_language_reminder(None, VI));
}

#[test]
fn the_reminder_names_the_language_in_a_short_english_line() {
    let line = language_reminder_entry(ReplyLanguage::Vietnamese);
    assert!(line.starts_with("Reply to the user in Vietnamese."));
    assert!(line.contains("drafts for other people keep their own language"));
    assert!(line.chars().count() < 220);
}
