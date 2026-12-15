//! One answer made into a stored voice reply, shared by Listen (`POST /voice-replies/speak`) and Auto-listen
//! ([`super::follower`]): the spoken version of the text, the speech process read piece by piece into a
//! [`stream`](super::stream), the index under every key, and the `voice-reply:started` / `voice-reply:ready`
//! announcements to browsers and the Telegram bridge.
//!
//! One reading per answer at a time: Listen pressed while Auto-listen is reading the same answer follows its stream.
use super::audio::{self, AudioOptions, SynthInput};
use super::events::{self, Entry, Ready};
use super::stream::{self, Made, Outcome, Sink};
use super::{index, lang_memo, spoken};
use crate::{api, Server};
use serde_json::json;
use std::sync::Arc;

/// Text of one answer handed to speech: far more than a spoken summary ever needs.
pub(crate) const MAX_ANSWER_CHARS: usize = 12_000;

pub(crate) const STARTED_EVENT: &str = "voice-reply:started";

#[derive(Clone, Debug)]
pub(crate) struct Job {
    pub session_id: String,
    /// The whole answer: its text key is worked out from all of it.
    pub answer: String,
    pub keys: Vec<String>,
    pub source: &'static str,
    pub anchor: Option<String>,
    pub requested: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Failed {
    /// No sentence the voice can read (all code, or a language it does not speak).
    NothingToRead,
    /// Low memory, or the speech process failed.
    NotRead(String),
}

/// What a reply is made with; a test swaps the speech process and the model's answer.
#[derive(Clone, Default)]
pub(crate) struct Seams {
    pub audio: AudioOptions,
    /// Stands in for Claude Haiku: the spoken version's raw answer.
    #[allow(clippy::type_complexity)]
    pub ask: Option<Arc<dyn Fn(String, String) -> Result<String, String> + Send + Sync>>,
}

/// The text a reply is read from, cut to [`MAX_ANSWER_CHARS`] on a character boundary.
pub(crate) fn speech_part(answer: &str) -> &str {
    match answer.char_indices().nth(MAX_ANSWER_CHARS) {
        Some((at, _)) => &answer[..at],
        None => answer,
    }
}

fn now_iso() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Sends `ready` to browsers on `/ws/global` (without its anchor) and to the Telegram bridge.
pub(crate) fn announce(s: &Server, ready: Ready) {
    let _ = s.events.send(ready.browser_message().to_string());
    events::emit(ready);
}

/// The reply already stored for this answer under any of its keys.
pub(crate) async fn existing(s: &Server, session_id: &str, keys: &[String]) -> Option<Entry> {
    let (home, sid, keys) = (s.home.clone(), session_id.to_owned(), keys.to_vec());
    tokio::task::spawn_blocking(move || index::existing(&home, &sid, &keys)).await.ok().flatten()
}

/// What a follower is told when a reading fails. Listen says why; a reply made by itself has nobody to tell (TS returns
/// `null` from its reading and the stream says the generic line).
fn failure(job: &Job, failed: Failed) -> Outcome {
    let (status, message) = match failed {
        Failed::NothingToRead if job.requested => (422, "There is nothing in this answer the voice can read"),
        Failed::NotRead(_) if job.requested => (503, "The answer could not be read aloud (the machine is short of memory, or the speech process failed)"),
        _ => (503, "The answer could not be read aloud"),
    };
    Outcome::Failed { status, message: message.into() }
}

/// The stream reading this answer: the one already running (Auto-listen, another device), or a new one. Browsers are
/// told a new one has started (`voice-reply:started`), so the tab that asked plays the first sentence as soon as it is
/// read. `true` when this call started it.
pub(crate) fn start(s: &Server, job: Job, seams: Seams) -> (Arc<stream::Stream>, bool) {
    let text_key = events::key_for_text(&job.answer);
    let (server, reading) = (s.clone(), job.clone());
    let (stream, is_new) = stream::start(&job.session_id, &text_key, move |sink| async move {
        match read_aloud(&server, &reading, seams, sink).await {
            Ok(entry) => Outcome::Made(Made { entry, keys: reading.keys.clone() }),
            Err(failed) => failure(&reading, failed),
        }
    });
    if is_new {
        let mut started = json!({"type": STARTED_EVENT, "sessionId": job.session_id, "streamId": stream.id, "keys": job.keys});
        if job.requested {
            started["requested"] = json!(true);
        }
        let _ = s.events.send(started.to_string());
    }
    (stream, is_new)
}

async fn read_aloud(s: &Server, job: &Job, seams: Seams, sink: Sink) -> Result<Entry, Failed> {
    // Looked up again inside the stream: a reading of this answer that ended between the caller's lookup and this
    // stream's start has stored its reply by now, and reading it a second time would cost a Haiku call and a file.
    if let Some(entry) = existing(s, &job.session_id, &job.keys).await {
        return Ok(entry);
    }
    let started = std::time::Instant::now();
    let settings = api::db(s.clone(), |db| Ok(crate::speech::tts::settings::read(db))).await.map_err(|e| Failed::NotRead(e.1))?;
    let hint = lang_memo::language_of(&job.session_id, jiff::Timestamp::now().as_millisecond());
    let hint = hint.as_deref();
    // What reaches Haiku and the voice: vault values out, then secrets, home paths and emails, as the next-step
    // suggestions do (`suggestions/live.rs`).
    let scrub = |t: &str| crate::logs::redact::redact_log_text_keeping_chats(&s.vault.scrubber.scrub(t, Some(&job.session_id)));
    // One Haiku call; the tests' seam stands in for it.
    let Seams { audio: audio_opts, ask: ask_seam } = seams;
    let ask = {
        let s = s.clone();
        move |system: String, prompt: String| {
            let (ask_seam, s) = (ask_seam.clone(), s.clone());
            async move {
                match ask_seam {
                    Some(f) => f(system, prompt),
                    None => crate::speech::voice::ask_claude_haiku(&s, &system, &prompt, spoken::SPOKEN_HAIKU_TIMEOUT_MS).await,
                }
            }
        }
    };
    let Some(plan) = spoken::plan(speech_part(&job.answer), hint, &scrub) else { return Err(Failed::NothingToRead) };
    // A long answer: Haiku writes the rest while its opening is made speakable and read (review N2: Haiku took
    // ~10 s for 1,400 characters, so 4,000 at once kept the listener waiting ~25 s for the first sound).
    let (opening, rest) = match plan {
        spoken::Plan::Ready(t) => (Ok(t), None),
        spoken::Plan::Whole(stripped) => (Err(stripped), None),
        spoken::Plan::Split { opening, rest } => (Err(opening), Some(rest)),
    };
    let rest = rest.map(|rest| {
        let (ask, scrub) = (ask.clone(), &scrub);
        async move { spoken::spoken_by_haiku(&rest, hint, scrub, ask).await }
    });
    let (sid, speed, steps) = (settings["sid"].as_i64().unwrap_or(0), settings["speed"].as_f64().unwrap_or(1.0), crate::speech::tts::settings::steps(&settings));
    let first_audio_ms = Arc::new(std::sync::OnceLock::<u128>::new());
    let first = first_audio_ms.clone();
    let on_chunk: crate::speech::tts::runner::OnChunk = Box::new(move |pcm, sample_rate| {
        first.get_or_init(|| started.elapsed().as_millis());
        sink.chunk(pcm, sample_rate);
    });
    let read_opening = async {
        let spoken = match opening {
            Ok(ready) => Some(ready),
            Err(text) => spoken::spoken_by_haiku(&text, hint, &scrub, ask).await,
        };
        let spoken = spoken.ok_or(Failed::NothingToRead)?;
        let built_ms = started.elapsed().as_millis();
        let mut reading = audio::Reading::start(&s.home, audio_opts, Some(on_chunk)).await.map_err(Failed::NotRead)?;
        reading.read(&SynthInput { text: &spoken.text, lang: &spoken.lang, sid, speed, steps }).await.map_err(Failed::NotRead)?;
        Ok::<_, Failed>((spoken, built_ms, reading))
    };
    // A failed opening ends the reading at once, the rest's Haiku call with it.
    let ((spoken, built_ms, mut reading), more) = match rest {
        None => (read_opening.await?, None),
        Some(rest) => tokio::try_join!(read_opening, async { Ok(rest.await) })?,
    };
    if let Some(more) = more {
        // The rest in the opening's language: one reply is one voice. When it cannot be read, the opening the
        // listener has already heard is still the reply (`read` logs why).
        let _ = reading.read(&SynthInput { text: &more.text, lang: &spoken.lang, sid, speed, steps }).await;
    }
    let made = reading.finish().await.map_err(Failed::NotRead)?;
    let entry = Entry {
        path: made.path.to_string_lossy().into_owned(),
        duration_sec: (made.duration_sec * 10.0).round() / 10.0,
        lang: spoken.lang.clone(),
        sid,
        created_at: now_iso(),
    };
    let (home, sid, keys, stored) = (s.home.clone(), job.session_id.clone(), job.keys.clone(), entry.clone());
    match tokio::task::spawn_blocking(move || index::record(&home, &sid, &keys, &stored)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => plog!(Warn, "voice-reply", "", "voice reply not indexed: {e}"),
        Err(e) => plog!(Warn, "voice-reply", "", "voice reply not indexed: {e}"),
    }
    // Times and the route only: what was said never goes into the log.
    let first = first_audio_ms.get().map_or_else(|| "?".to_owned(), |ms| ms.to_string());
    plog!(
        Info,
        "voice-reply",
        "",
        "voice reply ready in {} ms (first audio {first} ms; text {built_ms} ms via {}, speech {} ms, {} s, {})",
        started.elapsed().as_millis(),
        spoken.via,
        made.synth_ms,
        entry.duration_sec,
        spoken.lang
    );
    announce(
        s,
        Ready {
            entry: entry.clone(),
            session_id: job.session_id.clone(),
            keys: job.keys.clone(),
            source: job.source,
            telegram_ready: made.mime == "audio/ogg",
            anchor: job.anchor.clone(),
            requested: job.requested,
        },
    );
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_reply_stored_after_the_callers_lookup_is_answered_without_reading_again() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        let session = uuid::Uuid::new_v4().to_string();
        let answer = "Hello, this is the answer.";
        let keys = events::keys_of(answer, None, Some("t-1"));
        let stored = Entry {
            path: crate::assistant::telegram::documents::uploads_dir(&s.home).join("abcd1234-voice-reply.ogg").to_string_lossy().into_owned(),
            duration_sec: 1.5,
            lang: "en".into(),
            sid: 0,
            created_at: "2026-12-12T00:00:00.000Z".into(),
        };
        index::record(&s.home, &session, &keys[1..], &stored).unwrap();
        // Neither the model nor the speech process may be asked: both fail loudly if they are.
        let seams = Seams {
            audio: AudioOptions { synth_command: Some(vec!["/nonexistent/synth".into()]), ffmpeg: Some(None), skip_memory_check: true },
            ask: Some(Arc::new(|_, _| panic!("the answer was read a second time"))),
        };
        let job = Job { session_id: session, answer: answer.into(), keys: keys.clone(), source: "ws", anchor: None, requested: true };
        let (stream, new) = start(&s, job, seams);
        assert!(new);
        assert_eq!(stream.wait().await, Outcome::Made(Made { entry: stored, keys }));
    }

    #[tokio::test]
    async fn haiku_never_sees_a_secret_an_email_or_a_home_path() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        let asked = Arc::new(std::sync::Mutex::new(String::new()));
        let seen = asked.clone();
        let seams = Seams {
            audio: AudioOptions { synth_command: Some(vec!["/nonexistent/synth".into()]), ffmpeg: Some(None), skip_memory_check: true },
            ask: Some(Arc::new(move |_, prompt| {
                *seen.lock().unwrap() = prompt;
                Err("no account".into())
            })),
        };
        let answer = "I rotated the key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123 for you. Mail ann@example.com if it fails, \
            the log sits in /home/ann/logs. Step 1 is done and step 2 starts tomorrow at 9.";
        let job = Job { session_id: uuid::Uuid::new_v4().to_string(), answer: answer.into(), keys: events::keys_of(answer, None, None), source: "ws", anchor: None, requested: true };
        let (stream, _) = start(&s, job, seams);
        let _ = stream.wait().await;
        let prompt = asked.lock().unwrap().clone();
        assert!(prompt.contains("Step 1 is done"), "{prompt}");
        for leaked in ["sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123", "ann@example.com", "/home/ann"] {
            assert!(!prompt.contains(leaked), "{leaked} reached Haiku: {prompt}");
        }
    }

    #[test]
    fn speech_gets_at_most_twelve_thousand_characters_cut_between_them() {
        let long = "ạ".repeat(MAX_ANSWER_CHARS + 5);
        assert_eq!(speech_part(&long).chars().count(), MAX_ANSWER_CHARS);
        assert_eq!(speech_part("short"), "short");
    }
}
