//! One answer made into a stored voice reply, shared by Listen (`POST /voice-replies/speak`) and Auto-listen
//! ([`super::follower`]): the spoken version of the text, the speech process, the index under every key, and the
//! `voice-reply:ready` announcement to browsers and the Telegram bridge.
//!
//! One reading per answer at a time: Listen pressed while Auto-listen is reading the same answer waits for it and gets
//! the reply it made (TS shares one reply stream per answer; the pieces as they are read come with H3).
use super::audio::{self, AudioOptions, SynthInput};
use super::events::{self, Entry, Ready};
use super::{index, lang_memo, spoken};
use crate::{api, Server};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

/// Text of one answer handed to speech: far more than a spoken summary ever needs.
pub(crate) const MAX_ANSWER_CHARS: usize = 12_000;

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

static IN_FLIGHT: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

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

/// Makes the reply, or answers the one already stored under any of the job's keys (`Ok((entry, false))`). `true` when
/// this call made it.
pub(crate) async fn make(s: &Server, job: Job, seams: Seams) -> Result<(Entry, bool), Failed> {
    let slot_key = format!("{}\u{0}{}", job.session_id, events::key_for_text(&job.answer));
    let slot = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).entry(slot_key.clone()).or_default().clone();
    let result = {
        let _one = slot.lock().await;
        make_alone(s, &job, seams).await
    };
    let mut all = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    // Nobody else holds it: done with this answer.
    if all.get(&slot_key).is_some_and(|held| Arc::strong_count(held) <= 2) {
        all.remove(&slot_key);
    }
    result
}

async fn make_alone(s: &Server, job: &Job, seams: Seams) -> Result<(Entry, bool), Failed> {
    let (home, sid, keys) = (s.home.clone(), job.session_id.clone(), job.keys.clone());
    let have = tokio::task::spawn_blocking(move || index::existing(&home, &sid, &keys)).await.ok().flatten();
    if let Some(entry) = have {
        return Ok((entry, false));
    }
    let started = std::time::Instant::now();
    let settings = api::db(s.clone(), |db| Ok(crate::speech::tts::settings::read(db))).await.map_err(|e| Failed::NotRead(e.1))?;
    let hint = lang_memo::language_of(&job.session_id, jiff::Timestamp::now().as_millisecond());
    let scrub = |t: &str| s.vault.scrubber.scrub(t, Some(&job.session_id));
    let ask_seam = seams.ask.clone();
    let built = spoken::build_spoken_text(speech_part(&job.answer), hint.as_deref(), &scrub, |system, prompt| async move {
        match ask_seam {
            Some(f) => f(system, prompt),
            None => crate::speech::voice::ask_claude_haiku(s, &system, &prompt, spoken::SPOKEN_HAIKU_TIMEOUT_MS).await,
        }
    })
    .await;
    let Some(spoken) = built else { return Err(Failed::NothingToRead) };
    let built_ms = started.elapsed().as_millis();
    let input = SynthInput {
        text: &spoken.text,
        lang: &spoken.lang,
        sid: settings["sid"].as_i64().unwrap_or(0),
        speed: settings["speed"].as_f64().unwrap_or(1.0),
        steps: crate::speech::tts::settings::steps(&settings),
    };
    let made = audio::synthesize(&s.home, &input, seams.audio).await.map_err(Failed::NotRead)?;
    let entry = Entry {
        path: made.path.to_string_lossy().into_owned(),
        duration_sec: (made.duration_sec * 10.0).round() / 10.0,
        lang: spoken.lang.clone(),
        sid: input.sid,
        created_at: now_iso(),
    };
    let (home, sid, keys, stored) = (s.home.clone(), job.session_id.clone(), job.keys.clone(), entry.clone());
    match tokio::task::spawn_blocking(move || index::record(&home, &sid, &keys, &stored)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => plog!(Warn, "voice-reply", "", "voice reply not indexed: {e}"),
        Err(e) => plog!(Warn, "voice-reply", "", "voice reply not indexed: {e}"),
    }
    // Times and the route only: what was said never goes into the log.
    plog!(
        Info,
        "voice-reply",
        "",
        "voice reply ready in {} ms (text {built_ms} ms via {}, speech {} ms, {} s, {})",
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
    Ok((entry, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_gets_at_most_twelve_thousand_characters_cut_between_them() {
        let long = "ạ".repeat(MAX_ANSWER_CHARS + 5);
        assert_eq!(speech_part(&long).chars().count(), MAX_ANSWER_CHARS);
        assert_eq!(speech_part("short"), "short");
    }
}
