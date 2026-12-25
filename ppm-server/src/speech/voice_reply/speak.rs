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
use crate::speech::tts::{catalog, choice, install};
use crate::{api, Server};
use serde_json::json;
use std::sync::Arc;

/// Text of one answer handed to speech: far more than a spoken summary ever needs.
pub(crate) const MAX_ANSWER_CHARS: usize = 12_000;

pub(crate) const STARTED_EVENT: &str = "voice-reply:started";
/// Auto-listen made no reply because no installed model reads the answer (ppm/177): `{ sessionId, keys, reason, lang }`.
pub(crate) const SKIPPED_EVENT: &str = "voice-reply:skipped";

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
    /// No sentence to read (all code, or Haiku found nothing to say).
    NothingToRead,
    /// No installed model reads the answer's language, or none is installed ([`choice::resolve`]).
    Refused(choice::Refused),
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
    // Whoever opened the stream: a Listen that joins Auto-listen's reading is told why, as one that started it is.
    if let Failed::Refused(r) = &failed {
        return match r.reason {
            choice::Reason::Language => Outcome::Refused {
                status: 422,
                message: format!("No installed voice reads this answer's language ({})", r.lang),
                reason: r.reason.as_str(),
                lang: r.lang.clone(),
            },
            choice::Reason::NotInstalled => Outcome::Refused { status: 409, message: "Voice replies are not installed on this host".into(), reason: r.reason.as_str(), lang: r.lang.clone() },
        };
    }
    let (status, message) = match failed {
        Failed::NothingToRead if job.requested => (422, "There is nothing in this answer the voice can read"),
        Failed::NotRead(_) if job.requested => (503, "The answer could not be read aloud (the machine is short of memory, or the speech process failed)"),
        Failed::Refused(_) | Failed::NothingToRead | Failed::NotRead(_) => (503, "The answer could not be read aloud"),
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
            Err(failed) => {
                if let Failed::Refused(r) = &failed {
                    tell_refused(&server, &reading, r);
                }
                failure(&reading, failed)
            }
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

/// A reply no installed model reads: Auto-listen tells browsers (`voice-reply:skipped`; nobody pressed anything, so
/// nothing is shown) and, for a turn opened from Telegram, the bridge (one note per chat and language).
fn tell_refused(s: &Server, job: &Job, r: &choice::Refused) {
    if !job.requested {
        let skipped = json!({"type": SKIPPED_EVENT, "sessionId": job.session_id, "keys": job.keys, "reason": r.reason.as_str(), "lang": r.lang});
        let _ = s.events.send(skipped.to_string());
    }
    if job.source == "telegram" {
        let note = if spoken::looks_vietnamese(&job.answer) { "vi" } else { "en" };
        let unreadable = (r.reason == choice::Reason::Language).then(|| r.lang.clone());
        events::emit_no_voice(events::NoVoice { session_id: job.session_id.clone(), lang: note, unreadable });
    }
}

/// The later pieces' Haiku calls, running beside the opening's; cancelled when the reading ends before them.
struct Later(Vec<tokio::task::JoinHandle<Option<spoken::SpokenText>>>);

impl Drop for Later {
    fn drop(&mut self) {
        for call in &self.0 {
            call.abort();
        }
    }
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
    // What reaches Haiku and the voice: vault values out, then secrets, home paths and emails, as the next-step
    // suggestions do (`suggestions/live.rs`). Owned, so a later piece's task can take a copy.
    let scrub = {
        let (s, sid) = (s.clone(), job.session_id.clone());
        move |t: &str| crate::logs::redact::redact_log_text_keep_chats(&s.vault.scrubber.scrub(t, Some(&sid)))
    };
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
    let Some(plan) = spoken::plan(speech_part(&job.answer), hint.as_deref(), &scrub) else { return Err(Failed::NothingToRead) };
    // A long answer is read in pieces, the opening first (review N2: Haiku took ~10 s for 1,400 characters, so 4,000 at
    // once kept the listener waiting ~25 s for the first sound).
    let (opening, later) = match plan {
        spoken::Plan::Ready(t) => (Ok(t), Vec::new()),
        spoken::Plan::Whole(stripped) => (Err(stripped), Vec::new()),
        spoken::Plan::Pieces(mut pieces) => {
            let opening = pieces.remove(0);
            (Err(opening), pieces)
        }
    };
    // Every later piece's Haiku call starts now, beside the opening's, and the pieces are read in order.
    let mut later = Later(
        later
            .into_iter()
            .map(|text| {
                let (ask, scrub, hint) = (ask.clone(), scrub.clone(), hint.clone());
                tokio::spawn(async move { spoken::spoken_by_haiku(&text, hint.as_deref(), &scrub, ask).await })
            })
            .collect(),
    );
    let speed = settings["speed"].as_f64().unwrap_or(1.0);
    let first_audio_ms = Arc::new(std::sync::OnceLock::<u128>::new());
    let first = first_audio_ms.clone();
    let on_chunk: crate::speech::tts::runner::OnChunk = Box::new(move |pcm, sample_rate| {
        first.get_or_init(|| started.elapsed().as_millis());
        sink.chunk(pcm, sample_rate);
    });
    // A failed opening ends the reading at once, the later pieces' calls with it (`Later` cancels them).
    let spoken = match opening {
        Ok(ready) => Some(ready),
        Err(text) => spoken::spoken_by_haiku(&text, hint.as_deref(), &scrub, ask).await,
    };
    let spoken = spoken.ok_or(Failed::NothingToRead)?;
    let built_ms = started.elapsed().as_millis();
    // One model and one voice for the whole reply, chosen now that the opening's language is known.
    let home = s.home.clone();
    let installed = tokio::task::spawn_blocking(move || install::installed_models(&home)).await.unwrap_or_default();
    let reads = choice::resolve(&settings, &installed, &spoken.lang, crate::speech::tts::catalog::vnni_supported()).map_err(Failed::Refused)?;
    let sid = reads.sid;
    // At the model that reads, which a fallback changes: Supertonic 3 standing in for KorvaTTS reads at its own 8.
    let steps = crate::speech::tts::settings::steps(&settings, reads.model);
    let mut reading = audio::Reading::start(&s.home, reads.model, audio_opts, Some(on_chunk)).await.map_err(Failed::NotRead)?;
    // Leased from here on; a Remove that ran between the lookup and the lease is caught here.
    let home = s.home.clone();
    if !tokio::task::spawn_blocking(move || install::installed_models(&home)).await.unwrap_or_default().contains(&reads.model) {
        return Err(Failed::NotRead(format!("{} was removed", reads.model.id)));
    }
    reading.read(&SynthInput { text: &spoken.text, lang: &spoken.lang, sid, speed, steps }).await.map_err(Failed::NotRead)?;
    for piece in later.0.iter_mut() {
        // In the opening's language: one reply is one voice. A piece Haiku says has nothing to read (skip, or a
        // language the voice cannot read) leaves no hole, so the next one follows. A piece that cannot be read ends
        // the reply where the listener is: what was heard stays the reply, and nothing after the hole is read (`read`
        // logs why); so does a call that died (`Err`).
        let more = match piece.await {
            Ok(Some(more)) if reads.model.speaks(&more.lang) => more,
            Ok(_) => continue,
            Err(_) => break,
        };
        if reading.read(&SynthInput { text: &more.text, lang: &spoken.lang, sid, speed, steps }).await.is_err() {
            break;
        }
    }
    drop(later);
    let made = reading.finish().await.map_err(Failed::NotRead)?;
    let entry = Entry {
        path: made.path.to_string_lossy().into_owned(),
        duration_sec: (made.duration_sec * 10.0).round() / 10.0,
        lang: spoken.lang.clone(),
        sid,
        created_at: now_iso(),
        model: (reads.model.id != catalog::MODEL_ID).then(|| reads.model.id.to_owned()),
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
            model: None,
        };
        index::record(&s.home, &session, &keys[1..], &stored).unwrap();
        // Neither the model nor the speech process may be asked: both fail loudly if they are.
        let seams = Seams {
            audio: AudioOptions { synth_command: Some(vec!["/nonexistent/synth".into()]), ffmpeg: Some(None), skip_memory_check: true, memory_low: None },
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
            audio: AudioOptions { synth_command: Some(vec!["/nonexistent/synth".into()]), ffmpeg: Some(None), skip_memory_check: true, memory_low: None },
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

    /// Reads one answer with KorvaTTS chosen at Quality High, Supertonic 3 installed beside it, and Haiku saying the
    /// answer is in `lang`: the speech process's requests, as sent.
    #[cfg(unix)]
    async fn read_with_korva_chosen(lang: &str) -> Vec<serde_json::Value> {
        use crate::speech::tts::catalog;
        let _serial = crate::speech::tts::runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        install::fake_install(&s.home);
        // KorvaTTS's files at their pinned sizes, and the two the install converts at theirs.
        let korva = catalog::component_dir(&s.home, catalog::KORVA_ONNX_ID);
        std::fs::create_dir_all(&korva).unwrap();
        let sized = catalog::component_files(catalog::KORVA_ONNX_ID).unwrap().into_iter().map(|f| (f.name, f.bytes));
        for (name, bytes) in sized.chain([("unicode_indexer.bin".to_owned(), 262_144), ("voice.bin".to_owned(), 517_168)]) {
            std::fs::File::create(korva.join(name)).unwrap().set_len(bytes).unwrap();
        }
        assert_eq!(install::installed_models(&s.home).iter().map(|m| m.id).collect::<Vec<_>>(), ["supertonic-3", "korva-tts"]);
        api::db(s.clone(), |db| Ok(crate::speech::tts::settings::update(db, &crate::speech::tts::settings::patch_of(&serde_json::json!({"model": "korva-tts", "quality": "high"})))?)).await.unwrap();
        let log = dir.path().join("said.log");
        let script = dir.path().join("synth.sh");
        crate::test_fakes::write_fake(
            &script,
            &format!(
                "#!/bin/sh\nreq=$(cat)\nprintf '%s\\n' \"$req\" >> '{log}'\n\
                 echo '{{\"chunk\":\"BwAHAA==\",\"sr\":1000,\"atMs\":1}}'\n\
                 echo '{{\"ok\":true,\"durationSec\":1,\"sampleRate\":1000,\"loadMs\":1,\"synthMs\":2}}'\n",
                log = log.display()
            ),
        );
        let said = format!(r#"{{"lang":"{lang}","spoken":"SPOKEN."}}"#);
        let seams = Seams {
            audio: AudioOptions { synth_command: Some(vec![script.into_os_string()]), ffmpeg: Some(None), skip_memory_check: true, memory_low: None },
            ask: Some(Arc::new(move |_, _| Ok(said.clone()))),
        };
        let answer = "Version 2 shipped today.";
        let job = Job { session_id: uuid::Uuid::new_v4().to_string(), answer: answer.into(), keys: events::keys_of(answer, None, None), source: "ws", anchor: None, requested: true };
        let (stream, _) = start(&s, job, seams);
        let _ = stream.wait().await;
        std::fs::read_to_string(&log).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn korva_reads_at_16_steps_and_supertonic_standing_in_for_it_at_its_own_8() {
        let korva = read_with_korva_chosen("vi").await;
        assert_eq!(korva.len(), 1, "{korva:?}");
        assert!(korva[0]["modelDir"].as_str().unwrap().ends_with("korva-onnx"), "{}", korva[0]);
        assert_eq!(korva[0]["steps"], 16, "KorvaTTS at High (ppm/177)");
        // Japanese is not KorvaTTS's, so Supertonic 3 reads it, at the steps Supertonic 3 takes.
        let fallback = read_with_korva_chosen("ja").await;
        assert_eq!(fallback.len(), 1, "{fallback:?}");
        assert!(!fallback[0]["modelDir"].as_str().unwrap().ends_with("korva-onnx"), "{}", fallback[0]);
        assert_eq!(fallback[0]["steps"], 8);
    }

    /// Reads a three-piece answer (11 "Alpha" sentences, 44 "Bravo", 10 "Delta": exactly the opening, the middle and
    /// the rest) with `bravo` as Haiku's answer for the middle. What the speech process was asked to read, in order,
    /// what the stream carried, and how it ended.
    #[cfg(unix)]
    async fn read_three_pieces(bravo: Result<String, String>) -> (Vec<String>, Vec<Vec<u8>>, Outcome) {
        let _serial = crate::speech::tts::runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        install::fake_install(&s.home);
        let (log, wav) = (dir.path().join("said.log"), dir.path().join("piece.wav"));
        std::fs::write(&wav, crate::speech::tts::pauses::wav16(&[0.5; 10], 1000)).unwrap();
        // A speech process that notes each request, streams one piece of sound, and fails on "FAILSYNTH".
        let script = dir.path().join("synth.sh");
        crate::test_fakes::write_fake(
            &script,
            &format!(
                "#!/bin/sh\nreq=$(cat)\nprintf '%s\\n' \"$req\" >> '{log}'\n\
                 case \"$req\" in *FAILSYNTH*) echo '{{\"ok\":false,\"error\":\"synth died\"}}'; exit 0;; esac\n\
                 out=$(printf '%s' \"$req\" | sed -n 's/.*\"outPath\":\"\\([^\"]*\\)\".*/\\1/p')\ncp '{wav}' \"$out\"\n\
                 echo '{{\"chunk\":\"BwAHAA==\",\"sr\":1000,\"atMs\":1}}'\n\
                 echo '{{\"ok\":true,\"durationSec\":1,\"sampleRate\":1000,\"loadMs\":1,\"synthMs\":2}}'\n",
                log = log.display(),
                wav = wav.display()
            ),
        );
        let bravo = Arc::new(bravo);
        let seams = Seams {
            audio: AudioOptions { synth_command: Some(vec![script.into_os_string()]), ffmpeg: Some(None), skip_memory_check: true, memory_low: None },
            ask: Some(Arc::new(move |_, prompt: String| {
                if prompt.contains("Bravo") {
                    (*bravo).clone()
                } else if prompt.contains("Alpha") {
                    Ok(r#"{"lang":"en","spoken":"ALPHA SPOKEN."}"#.into())
                } else {
                    Ok(r#"{"lang":"en","spoken":"DELTA SPOKEN."}"#.into())
                }
            })),
        };
        let answer = format!("{}{}{}", "Alpha step 1 is done here. ".repeat(11), "Bravo step 2 is done here. ".repeat(44), "Delta step 3 is done here. ".repeat(10));
        let job = Job { session_id: uuid::Uuid::new_v4().to_string(), answer: answer.clone(), keys: events::keys_of(&answer, None, None), source: "ws", anchor: None, requested: true };
        let (stream, _) = start(&s, job, seams);
        let outcome = stream.wait().await;
        let mut events = stream::follow(&stream.id);
        let mut chunks = Vec::new();
        while let Some(stream::Event::Chunk { pcm, .. }) = events.recv().await {
            chunks.push(pcm.to_vec());
        }
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        let said = said
            .lines()
            .map(|req| ["ALPHA SPOKEN", "Bravo step 2", "DELTA SPOKEN", "FAILSYNTH"].into_iter().find(|m| req.contains(m)).unwrap_or("?").to_owned())
            .collect();
        (said, chunks, outcome)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_middle_haiku_cannot_write_is_read_as_it_is_between_the_other_two() {
        let (said, chunks, outcome) = read_three_pieces(Err("Haiku is down".into())).await;
        assert_eq!(said, ["ALPHA SPOKEN", "Bravo step 2", "DELTA SPOKEN"]);
        let Outcome::Made(made) = outcome else { panic!("{outcome:?}") };
        assert_eq!(made.entry.duration_sec, 3.8, "three pieces and two pauses");
        // Each pause goes out with the next piece's first sound, never before it is made (review n1).
        let (sound, pause) = (vec![7u8, 0, 7, 0], vec![0u8; 800]);
        assert_eq!(chunks, [sound.clone(), pause.clone(), sound.clone(), pause, sound]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_middle_haiku_skips_leaves_no_hole_so_the_last_piece_is_still_read() {
        let (said, chunks, outcome) = read_three_pieces(Ok(r#"{"skip":true}"#.into())).await;
        assert_eq!(said, ["ALPHA SPOKEN", "DELTA SPOKEN"]);
        let Outcome::Made(made) = outcome else { panic!("{outcome:?}") };
        assert_eq!(made.entry.duration_sec, 2.4, "two pieces and one pause");
        let (sound, pause) = (vec![7u8, 0, 7, 0], vec![0u8; 800]);
        assert_eq!(chunks, [sound.clone(), pause, sound]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_middle_that_cannot_be_read_ends_the_reply_after_the_opening() {
        let (said, chunks, outcome) = read_three_pieces(Ok(r#"{"lang":"en","spoken":"FAILSYNTH."}"#.into())).await;
        assert_eq!(said, ["ALPHA SPOKEN", "FAILSYNTH"], "nothing after the hole is read");
        let Outcome::Made(made) = outcome else { panic!("{outcome:?}") };
        assert_eq!(made.entry.duration_sec, 1.0, "the opening the listener heard is the reply");
        assert_eq!(chunks, [vec![7u8, 0, 7, 0]], "no pause for a piece that never sounded");
    }

    fn chinese_seams() -> Seams {
        Seams {
            audio: AudioOptions { synth_command: Some(vec!["/nonexistent/synth".into()]), ffmpeg: Some(None), skip_memory_check: true, memory_low: None },
            ask: Some(Arc::new(|_, _| Ok(r#"{"lang":"zh","spoken":"第2版今天发布了。"}"#.into()))),
        }
    }

    const REFUSED_LINE: &str = r#"{"error":"No installed voice reads this answer's language (zh)","lang":"zh","reason":"language","status":422}"#;

    async fn lines(stream: &stream::Stream) -> Vec<String> {
        let mut rx = stream::follow(&stream.id);
        let mut out = Vec::new();
        while let Some(e) = rx.recv().await {
            out.push(e.line());
        }
        out
    }

    #[tokio::test]
    async fn listen_on_an_answer_no_installed_voice_reads_ends_its_stream_with_the_reason_and_language() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        install::fake_install(&s.home);
        let answer = "Version 2 shipped today.";
        let job = Job { session_id: uuid::Uuid::new_v4().to_string(), answer: answer.into(), keys: events::keys_of(answer, None, None), source: "ws", anchor: None, requested: true };
        let (stream, _) = start(&s, job, chinese_seams());
        assert!(matches!(stream.wait().await, Outcome::Refused { status: 422, reason: "language", .. }));
        let got: Vec<serde_json::Value> = lines(&stream).await.iter().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(got, vec![serde_json::from_str::<serde_json::Value>(REFUSED_LINE).unwrap()]);
    }

    #[tokio::test]
    async fn listen_joining_auto_listens_refused_reading_hears_the_same_reason_and_telegram_and_browsers_are_told() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        install::fake_install(&s.home);
        let mut browsers = s.events.subscribe();
        let mut bridge = events::subscribe_no_voice();
        let session = uuid::Uuid::new_v4().to_string();
        let answer = "Version 2 shipped today.";
        let keys = events::keys_of(answer, None, None);
        // Auto-listen reads it first (from a Telegram voice note); Listen pressed meanwhile follows the same stream.
        let auto = Job { session_id: session.clone(), answer: answer.into(), keys: keys.clone(), source: "telegram", anchor: None, requested: false };
        let (auto_stream, new) = start(&s, auto, chinese_seams());
        assert!(new);
        let listen = Job { session_id: session.clone(), answer: answer.into(), keys: keys.clone(), source: "ws", anchor: None, requested: true };
        let (joined, new) = start(&s, listen, Seams::default());
        assert!(!new && joined.id == auto_stream.id, "one stream per answer");
        let outcome = joined.wait().await;
        assert!(matches!(&outcome, Outcome::Refused { status: 422, reason: "language", lang, .. } if lang == "zh"), "not the 503 Auto-listen alone used to get: {outcome:?}");
        let last = lines(&joined).await.pop().unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&last).unwrap(), serde_json::from_str::<serde_json::Value>(REFUSED_LINE).unwrap());
        let mut skipped = None;
        while let Ok(e) = browsers.try_recv() {
            let v: serde_json::Value = serde_json::from_str(&e).unwrap();
            if v["type"] == SKIPPED_EVENT {
                skipped = Some(v);
            }
        }
        let skipped = skipped.expect("voice-reply:skipped was sent");
        assert_eq!((skipped["reason"].as_str(), skipped["lang"].as_str(), skipped["sessionId"].as_str()), (Some("language"), Some("zh"), Some(session.as_str())));
        let note = std::iter::from_fn(|| bridge.try_recv().ok()).find(|n| n.session_id == session).expect("the bridge is told");
        assert_eq!((note.session_id.as_str(), note.unreadable.as_deref(), note.lang), (session.as_str(), Some("zh"), "en"));
    }

    #[tokio::test]
    async fn a_reading_with_nothing_installed_says_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        let answer = "Version 2 shipped today.";
        let job = Job { session_id: uuid::Uuid::new_v4().to_string(), answer: answer.into(), keys: events::keys_of(answer, None, None), source: "ws", anchor: None, requested: true };
        let (stream, _) = start(&s, job, chinese_seams());
        assert!(matches!(stream.wait().await, Outcome::Refused { status: 409, reason: "not_installed", .. }));
    }

    #[test]
    fn speech_gets_at_most_twelve_thousand_characters_cut_between_them() {
        let long = "ạ".repeat(MAX_ANSWER_CHARS + 5);
        assert_eq!(speech_part(&long).chars().count(), MAX_ANSWER_CHARS);
        assert_eq!(speech_part("short"), "short");
    }
}
