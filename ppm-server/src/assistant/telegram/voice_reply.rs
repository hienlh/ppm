//! Voice replies on Telegram (`assistant-telegram-voice-reply.ts`): when the Assistant's answer to a voice note sent
//! from Telegram has been read aloud (`voice-reply:ready`), the bot sends it as a voice note, as a reply to the newest
//! message of that answer (named when its turn ended: `anchor`), after the answer itself: it goes through the chat's
//! send lane, behind the answer's own messages.
//!
//! Silent: the written answer already rang the phone a few seconds earlier. Marked as AI speech in a small caption (the
//! model's license asks that machine-made speech say so). Never re-sent when Telegram may already have it (`maybe_sent`,
//! a 5xx): a lost voice note costs nothing, the text is there.
use super::{
    backend::Backend,
    client::{Client, SendOptions},
    own_answers::anchored_answer_message,
    send_queue::{outcome_of, Outcome, SendQueue, Task},
};
use crate::speech::voice_reply::events::{NoVoice, Ready};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
};

pub(crate) fn caption(lang: &str) -> &'static str {
    if lang == "vi" { "🔊 <i>Giọng đọc AI</i>" } else { "🔊 <i>AI voice</i>" }
}

/// Queues the reply for every connected chat bound to its session; the number of chats it went to.
pub(crate) fn deliver(e: &Ready, queue: &SendQueue, backend: &dyn Backend, read_audio: &dyn Fn(&str) -> std::io::Result<Vec<u8>>) -> usize {
    if e.source != "telegram" || !e.telegram_ready {
        return 0;
    }
    let chats = backend.chats_for(&e.session_id);
    if chats.is_empty() {
        return 0;
    }
    let bytes = match read_audio(&e.entry.path) {
        Ok(b) => Arc::new(b),
        Err(err) => {
            plog!(Warn, "assistant-telegram", "", "voice reply not sent: its audio could not be read ({err})");
            return 0;
        }
    };
    let filename: Arc<str> = std::path::Path::new(&e.entry.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into();
    for chat in &chats {
        let attempts = Arc::new(AtomicU32::new(0));
        let (chat_id, bytes, filename, anchor) = (chat.clone(), bytes.clone(), filename.clone(), e.anchor.clone());
        let (duration, lang) = (e.entry.duration_sec, e.entry.lang.clone());
        queue.enqueue(
            chat,
            Task {
                key: None,
                final_: false,
                label: "voice reply".into(),
                run: Arc::new(move |client: Arc<Client>| {
                    let (chat_id, bytes, filename, anchor, lang, attempts) = (chat_id.clone(), bytes.clone(), filename.clone(), anchor.clone(), lang.clone(), attempts.clone());
                    Box::pin(async move {
                        let n = attempts.fetch_add(1, Ordering::Relaxed) + 1;
                        // The answer of the turn this reply was made for, not whatever answer is newest by now.
                        let reply_to = anchored_answer_message(&chat_id, anchor.as_deref());
                        let opts = SendOptions { reply_markup: None, reply_to, silent: true };
                        let res = client.send_voice(&chat_id, (*bytes).clone(), &filename, Some(duration), Some(caption(&lang)), &opts).await.map(|_| ());
                        match &res {
                            Err(f) if f.maybe_sent => Outcome::Failed("may already have arrived; not sent again".into()),
                            // A 5xx page may have been delivered all the same; only a refusal that sent nothing is retried.
                            Err(f) if f.error_code.is_some_and(|c| c >= 500) => Outcome::Failed(format!("{}; not sent again", f.error_code.unwrap_or_default())),
                            _ => outcome_of(&res, n),
                        }
                    })
                }),
                on_dropped: None,
            },
        );
    }
    chats.len()
}

/// The note for an answer in `unreadable`, which no installed voice model reads (ppm/177).
pub(crate) fn unreadable_note(lang: &str, unreadable: &str) -> String {
    if lang == "vi" {
        format!("🔇 Trả lời bằng giọng nói đang bật, nhưng không giọng đọc nào đã cài trên máy chạy PPM đọc được ngôn ngữ của câu trả lời ({unreadable}), nên không có tin nhắn thoại.")
    } else {
        format!("🔇 Voice replies are on, but no voice installed on the computer running PPM reads this answer's language ({unreadable}), so there is no voice note.")
    }
}

pub(crate) fn no_voice_note(lang: &str) -> &'static str {
    if lang == "vi" {
        "🔇 Trả lời bằng giọng nói đang bật, nhưng máy chạy PPM chưa cài giọng đọc nên không có tin nhắn thoại. Cài trong PPM: Settings → Voice Input → PPM voice on this computer."
    } else {
        "🔇 Voice replies are on, but the PPM voice is not installed on the computer running PPM, so there is no voice note. Install it in PPM: Settings → Voice Input → PPM voice on this computer."
    }
}

/// Tells each chat bound to the session, once per chat while the server runs, that its voice note has no voice reply
/// because the PPM voice is not installed (the browser voice reads aloud only in a PPM tab), or once per chat and
/// language that no installed voice reads the answer's language. The number of chats told.
pub(crate) fn deliver_no_voice(e: &NoVoice, queue: &SendQueue, backend: &dyn Backend, told: &std::sync::Mutex<std::collections::HashSet<String>>) -> usize {
    let mut n = 0;
    for chat in backend.chats_for(&e.session_id) {
        let once = match &e.unreadable {
            None => chat.clone(),
            Some(l) => format!("{chat}\u{0}{l}"),
        };
        if !told.lock().unwrap_or_else(|p| p.into_inner()).insert(once) {
            continue;
        }
        let text = match &e.unreadable {
            None => no_voice_note(e.lang).to_owned(),
            Some(l) => unreadable_note(e.lang, l),
        };
        let chat_id = chat.clone();
        queue.enqueue(
            &chat,
            Task {
                key: None,
                final_: false,
                label: "voice reply note".into(),
                run: Arc::new(move |client: Arc<Client>| {
                    let (chat_id, text) = (chat_id.clone(), text.clone());
                    Box::pin(async move {
                        let opts = SendOptions { reply_markup: None, reply_to: None, silent: true };
                        match client.send_message(&chat_id, &text, &opts).await {
                            Err(f) if f.maybe_sent => Outcome::Failed("may already have arrived; not sent again".into()),
                            res => outcome_of(&res.map(|_| ()), 1),
                        }
                    })
                }),
                on_dropped: None,
            },
        );
        n += 1;
    }
    n
}

/// Forwards every stored reply while the bridge runs, and the note that there is none to make.
pub(crate) fn spawn(queue: SendQueue, backend: Arc<dyn Backend>) -> tokio::task::JoinHandle<()> {
    use tokio::sync::broadcast::error::RecvError;
    let mut rx = crate::speech::voice_reply::events::subscribe();
    let mut no_voice = crate::speech::voice_reply::events::subscribe_no_voice();
    let told = std::sync::Mutex::new(std::collections::HashSet::new());
    tokio::spawn(async move {
        loop {
            tokio::select! {
                r = rx.recv() => match r {
                    Ok(e) => {
                        let _ = deliver(&e, &queue, backend.as_ref(), &|p| std::fs::read(p));
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                },
                r = no_voice.recv() => match r {
                    Ok(e) => {
                        let _ = deliver_no_voice(&e, &queue, backend.as_ref(), &told);
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                },
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::{
        client::{
            fake::{client, Fake},
            Failure,
        },
        inbound::tests::FakeBackend,
        own_answers::{anchor_answer_turn, note_answer_turn, record_answer_message, AnswerTurn},
        send_queue::Options,
    };
    use crate::speech::voice_reply::events::Entry;
    use std::time::Duration;

    fn ready(source: &'static str, telegram_ready: bool, anchor: Option<String>) -> Ready {
        Ready {
            entry: Entry { path: "/h/uploads/abcd1234-voice-reply.ogg".into(), duration_sec: 2.4, lang: "vi".into(), sid: 0, created_at: "x".into(), model: None },
            session_id: "vr-s".into(),
            keys: vec![],
            source,
            telegram_ready,
            anchor,
            requested: false,
        }
    }

    fn setup() -> (Arc<Fake>, SendQueue, FakeBackend) {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(client(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let backend = FakeBackend::default();
        *backend.chats.lock().unwrap() = vec!["7".into()];
        (fake, queue, backend)
    }

    #[tokio::test]
    async fn a_telegram_turns_reply_goes_as_a_silent_voice_note_under_its_own_answer() {
        let (fake, queue, backend) = setup();
        let turn = AnswerTurn::new("vr-s", true);
        note_answer_turn(&turn);
        record_answer_message("7", 41, turn);
        let anchor = anchor_answer_turn("vr-s", 0);
        assert!(anchor.is_some());
        let read = |_: &str| -> std::io::Result<Vec<u8>> { Ok(b"OggS".to_vec()) };
        assert_eq!(deliver(&ready("telegram", true, anchor), &queue, &backend, &read), 1);
        queue.when_idle().await;
        let sent = fake.sent("sendVoice");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["filename"], "abcd1234-voice-reply.ogg");
        assert_eq!(sent[0]["mime"], "audio/ogg");
        assert_eq!(sent[0]["duration"], 2);
        assert_eq!(sent[0]["disable_notification"], true);
        assert_eq!(sent[0]["reply_parameters"]["message_id"], 41);
        assert!(sent[0]["caption"].as_str().unwrap().contains("Giọng đọc AI"));
    }

    #[tokio::test]
    async fn nothing_is_sent_for_a_browser_turn_a_wav_or_a_reply_that_may_have_arrived() {
        let (fake, queue, backend) = setup();
        let read = |_: &str| -> std::io::Result<Vec<u8>> { Ok(b"OggS".to_vec()) };
        assert_eq!(deliver(&ready("ws", true, None), &queue, &backend, &read), 0);
        assert_eq!(deliver(&ready("telegram", false, None), &queue, &backend, &read), 0);
        let unreadable = |_: &str| -> std::io::Result<Vec<u8>> { Err(std::io::Error::other("gone")) };
        assert_eq!(deliver(&ready("telegram", true, None), &queue, &backend, &unreadable), 0);
        fake.script("sendVoice", Err(Failure { error_code: None, description: "timed out".into(), retry_after: None, maybe_sent: true }));
        assert_eq!(deliver(&ready("telegram", true, None), &queue, &backend, &read), 1);
        queue.when_idle().await;
        assert_eq!(fake.sent("sendVoice").len(), 1, "a voice note that may have arrived is not sent again");
        assert!(fake.sent("sendVoice")[0].get("reply_parameters").is_none());
    }

    #[tokio::test]
    async fn with_no_ppm_voice_each_chat_is_told_once_in_the_answers_language() {
        let (fake, queue, backend) = setup();
        let told = std::sync::Mutex::new(std::collections::HashSet::new());
        let e = NoVoice { session_id: "vr-s".into(), lang: "vi", unreadable: None };
        assert_eq!(deliver_no_voice(&e, &queue, &backend, &told), 1);
        assert_eq!(deliver_no_voice(&e, &queue, &backend, &told), 0);
        queue.when_idle().await;
        let sent = fake.sent("sendMessage");
        assert_eq!(sent.len(), 1);
        assert!(sent[0]["text"].as_str().unwrap().contains("chưa cài giọng đọc"), "{}", sent[0]);
        assert!(fake.sent("sendVoice").is_empty());
    }

    #[tokio::test]
    async fn an_answer_no_installed_voice_reads_is_noted_once_per_chat_and_language() {
        let (fake, queue, backend) = setup();
        let told = std::sync::Mutex::new(std::collections::HashSet::new());
        let ja = NoVoice { session_id: "vr-s".into(), lang: "en", unreadable: Some("ja".into()) };
        assert_eq!(deliver_no_voice(&ja, &queue, &backend, &told), 1);
        assert_eq!(deliver_no_voice(&ja, &queue, &backend, &told), 0, "once per language");
        let zh = NoVoice { unreadable: Some("zh".into()), ..ja.clone() };
        assert_eq!(deliver_no_voice(&zh, &queue, &backend, &told), 1);
        // The "not installed" note is its own: a chat told about a language is still told about that.
        assert_eq!(deliver_no_voice(&NoVoice { unreadable: None, ..ja }, &queue, &backend, &told), 1);
        queue.when_idle().await;
        let texts: Vec<String> = fake.sent("sendMessage").iter().map(|m| m["text"].as_str().unwrap().to_owned()).collect();
        assert!(texts[0].contains("(ja)") && texts[1].contains("(zh)") && texts[2].contains("not installed"), "{texts:?}");
        assert!(fake.sent("sendVoice").is_empty());
    }
}
