//! Voice messages sent to the PPM Assistant's bot (`assistant-telegram-voice.ts`, `-voice-pending.ts`, `-voice-deps.ts`):
//! read with the same pipeline as PPM's composer (Whisper, then a Claude clean-up), then sent as one message with
//! whatever was gathered with them.
//!
//! Reading takes seconds, so it runs off the chat's lane: texts and photos keep arriving meanwhile and join the voice's
//! bundle, which stays open until the transcript is ready. Only the end of it comes back onto the lane (`push_work`), so
//! it never races a typed message or a button.
//!
//! The status message the bot replies with at once is the one later edited into the review card (Send / Cancel; a reply
//! to it with text replaces the transcript) or into "Sent". A card nobody answers for a day expires with its buttons.
//! Everything here is in memory: after a restart every card is gone, as the buttons are.
//!
//! Not here: a voice that answers a card or a task (`words`), which needs the card and task services.
use super::{
    inbound::{Action, Inbound},
    ports::{BoxFut, Image},
    send_queue::{outcome_of, Outcome, Task},
    voice_card::*,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

/// What the bridge needs from PPM's voice-message pipeline, behind one interface so tests can stand in for Whisper and
/// Haiku.
pub trait VoiceDeps: Send + Sync {
    /// The feature's switch (`voice_message.enabled`); off means a voice message is answered with how to turn it on.
    fn enabled(&self) -> bool;
    /// Whisper is installed, so the "turn voice messages on" button can work.
    fn whisper_ready(&self) -> bool;
    /// The "turn voice messages on" button: the same switch as Settings → Voice.
    fn enable(&self) -> Result<(), String>;
    /// Wait for the user to read the transcript before sending.
    fn review_before_send(&self) -> bool;
    /// Errors with code `whisper_missing` / `ffmpeg_missing` / … when it cannot read the audio.
    fn process(&self, input: ProcessInput) -> BoxFut<Result<ProcessResult, VoiceError>>;
    /// The corrections learned from the user editing a transcript (only the new ones).
    fn learn(&self, project: &str, before: &str, after: &str) -> BoxFut<Result<Vec<Learned>, String>>;
    /// The chat's uploads folder: the audio is kept there, like a pasted image, and the message names the file.
    fn uploads_dir(&self) -> PathBuf;
}

pub struct ProcessInput {
    pub audio: Vec<u8>,
    pub project: String,
    pub session_id: Option<String>,
    pub provider_id: Option<String>,
}

#[derive(Clone)]
pub struct ProcessResult {
    #[cfg(all(unix, test))]
    pub raw: String,
    pub text: String,
    pub cleaned: bool,
    pub cleanup_error: Option<String>,
    /// Telegram sends Whisper's text with hints instead of a Haiku clean-up: by choice.
    pub cleanup_skipped: bool,
    pub transcribe_ms: u64,
    pub cleanup_ms: u64,
    /// Words the clean-up replaced, shown on the card.
    pub fixes: Vec<Fix>,
    /// Words self-learning learned from this message's clean-up.
    pub learned: Vec<Learned>,
}

/// This build has no voice pipeline: the feature is off and Whisper is not installed, as on a PPM without it.
pub struct NoVoice;
impl VoiceDeps for NoVoice {
    fn enabled(&self) -> bool {
        false
    }
    fn whisper_ready(&self) -> bool {
        false
    }
    fn enable(&self) -> Result<(), String> {
        Err("no voice pipeline".into())
    }
    fn review_before_send(&self) -> bool {
        true
    }
    fn process(&self, _: ProcessInput) -> BoxFut<Result<ProcessResult, VoiceError>> {
        Box::pin(async { Err(VoiceError { code: Some("whisper_missing".into()), message: WHISPER_MISSING_TEXT.into() }) })
    }
    fn learn(&self, _: &str, _: &str, _: &str) -> BoxFut<Result<Vec<Learned>, String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn uploads_dir(&self) -> PathBuf {
        std::env::temp_dir()
    }
}

/// A voice message aimed at a card or a task rather than the Assistant.
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceWordsAim {
    pub message_id: i64,
    pub reply_to_message_id: Option<i64>,
}

/// What a chat gathered into one message. `voice`: the id of the voice message that owns it.
#[derive(Default)]
pub struct BundleData {
    pub update_ids: Vec<i64>,
    pub parts: Vec<String>,
    pub images: Vec<Image>,
    /// Files sent in the burst, already saved by the bridge (`documents.rs`).
    pub files: Vec<super::documents::SentFile>,
    pub quote: Option<super::reply_quote::TelegramQuote>,
    pub voice: Option<String>,
    pub words: Option<VoiceWordsAim>,
}
/// Shared by the chat's lane (which keeps gathering into it) and the voice job that owns it.
pub type Bundle = Arc<Mutex<BundleData>>;

pub fn has_rest(bundle: &Bundle) -> bool {
    let b = bundle.lock().unwrap();
    !b.images.is_empty() || !b.files.is_empty() || b.parts.iter().any(|p| !p.trim().is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
enum State {
    /// Being read.
    #[default]
    Processing,
    /// Its card waits for Send/Cancel.
    Review,
    /// Sent or dropped.
    Done,
}

#[derive(Default)]
struct St {
    /// The bot message showing this voice message's status, then its card.
    message_id: Option<i64>,
    /// The stored audio, once saved.
    path: Option<PathBuf>,
    state: State,
    /// What the pipeline returned, for telling an edit apart.
    proposed: String,
    transcript: String,
    label: Option<Label>,
    reason: Option<String>,
    fixes: Vec<Fix>,
    timing: Option<Timing>,
    learned: Vec<Learned>,
    markup: Option<Value>,
    /// Wakes the sweep when this card's day is up.
    timer: Option<tokio::task::AbortHandle>,
}

pub struct Job {
    pub id: String,
    pub chat: String,
    pub bundle: Bundle,
    duration_sec: f64,
    /// An audio file (mp3, m4a…) rather than a voice note: its file extension, for the stored copy.
    audio_ext: Option<String>,
    expires_at: i64,
    st: Mutex<St>,
}

type Expire = Arc<dyn Fn(Arc<Job>) + Send + Sync>;

/// Voice messages being read or held for the user's review.
pub struct Pending {
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    jobs: Mutex<HashMap<String, Arc<Job>>>,
    on_expire: Expire,
}

impl Pending {
    pub fn new(now: Arc<dyn Fn() -> i64 + Send + Sync>, on_expire: Expire) -> Arc<Self> {
        Arc::new(Self { now, jobs: Mutex::default(), on_expire })
    }

    fn add(&self, job: Arc<Job>) {
        self.prune();
        self.jobs.lock().unwrap().insert(job.id.clone(), job);
    }

    fn get(&self, id: &str) -> Option<Arc<Job>> {
        self.prune();
        self.jobs.lock().unwrap().get(id).cloned()
    }

    /// The card waiting for review that a chat's message `message_id` shows.
    fn card_at(&self, chat: &str, message_id: i64) -> Option<Arc<Job>> {
        self.prune();
        self.jobs.lock().unwrap().values().find(|j| {
            let st = j.st.lock().unwrap();
            j.chat == chat && st.state == State::Review && st.message_id == Some(message_id)
        }).cloned()
    }

    /// Done with it: `keep_audio` when it was sent (the message names the file).
    fn finish(&self, job: &Arc<Job>, keep_audio: bool) {
        let path = {
            let mut st = job.st.lock().unwrap();
            if let Some(t) = st.timer.take() {
                t.abort();
            }
            st.state = State::Done;
            st.path.clone()
        };
        self.jobs.lock().unwrap().remove(&job.id);
        if let (false, Some(p)) = (keep_audio, path) {
            if let Err(e) = std::fs::remove_file(&p) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log_warn!("telegram", "Could not delete an unsent voice message's audio: {e}");
                }
            }
        }
    }

    /// Whether any voice message is still being read.
    #[cfg(test)]
    pub fn reading(&self) -> bool {
        self.jobs.lock().unwrap().values().any(|j| j.st.lock().unwrap().state == State::Processing)
    }

    fn forget_chat(&self, chat: &str) {
        let jobs: Vec<_> = self.jobs.lock().unwrap().values().filter(|j| j.chat == chat).cloned().collect();
        for j in jobs {
            self.finish(&j, false);
        }
    }

    fn clear(&self) {
        let jobs: Vec<_> = self.jobs.lock().unwrap().values().cloned().collect();
        for j in jobs {
            self.finish(&j, false);
        }
    }

    /// Ends every card nobody answered for a day; also run by each card's own timer.
    pub fn sweep(&self) {
        self.prune();
    }

    /// A card nobody answered for a day: its buttons are gone, so it is too — but never silently.
    fn prune(&self) {
        let now = (self.now)();
        let expired: Vec<_> = self.jobs.lock().unwrap().values().filter(|j| j.st.lock().unwrap().state == State::Review && j.expires_at <= now).cloned().collect();
        for j in expired {
            self.finish(&j, false);
            (self.on_expire)(j);
        }
    }
}

pub struct Voice {
    pub deps: Arc<dyn VoiceDeps>,
    pub pending: Arc<Pending>,
}

impl Voice {
    /// Starts reading `m`'s voice note — or audio file, whose extension `audio_ext` names — for `bundle` (the chat's
    /// burst, now owned by this voice) and returns.
    pub fn start(self: &Arc<Self>, host: &Arc<Inbound>, chat: &str, m: &Value, bundle: Bundle, audio_ext: Option<String>) {
        let media = if m["voice"].is_object() { &m["voice"] } else { &m["audio"] };
        let job = Arc::new(Job {
            id: uuid::Uuid::new_v4().simple().to_string()[..12].to_owned(),
            chat: chat.to_owned(),
            bundle: bundle.clone(),
            duration_sec: media["duration"].as_f64().unwrap_or(0.0),
            audio_ext: audio_ext.clone(),
            expires_at: host.now() + super::buttons::CODE_TTL_MS,
            st: Mutex::new(St { label: Some(Label::Cleaned), ..Default::default() }),
        });
        bundle.lock().unwrap().voice = Some(job.id.clone());
        self.pending.add(job.clone());
        let follows = host.recent_photo_at(chat);
        self.show(host, &job, voice_status_html(follows.as_deref(), audio_ext.is_some()), None);
        let (me, host, file_id) = (self.clone(), host.clone(), media["file_id"].as_str().unwrap_or("").to_owned());
        tokio::spawn(async move {
            let result = me.read(&host, &job, &file_id).await;
            let chat = job.chat.clone();
            host.push_work(&chat, move |h| {
                Box::pin(async move {
                    match result {
                        Ok(r) => me.ready(&h, job, r).await,
                        Err(e) => me.failed(&h, job, e).await,
                    }
                })
            });
        });
    }

    /// A reply with text to a review card replaces its transcript; false when `m` is not one.
    pub fn replace(&self, host: &Arc<Inbound>, chat: &str, m: &Value) -> bool {
        let Some(replied_to) = m["reply_to_message"]["message_id"].as_i64() else { return false };
        let Some(job) = self.pending.card_at(chat, replied_to) else { return false };
        let text = m["text"].as_str().or(m["caption"].as_str()).unwrap_or("").trim();
        if text.is_empty() {
            host.reply(chat, VOICE_REPLY_PLEASE_TEXT.into(), None);
            return true;
        }
        // Telegram counts a message in UTF-16 units.
        if text.encode_utf16().count() > VOICE_REPLACE_MAX_CHARS {
            host.reply(chat, VOICE_REPLACE_TOO_LONG_TEXT.into(), None);
            return true;
        }
        {
            let mut st = job.st.lock().unwrap();
            st.transcript = text.to_owned();
            st.label = Some(Label::Replaced);
        }
        self.show_card(host, &job);
        true
    }

    /// Send or Cancel on a review card: the toast to show. Runs on the chat's lane.
    pub async fn press(self: &Arc<Self>, host: &Arc<Inbound>, chat: &str, id: &str, send: bool, group: &str) -> String {
        let job = self.pending.get(id);
        host.drop_group(group);
        let Some(job) = job.filter(|j| j.chat == chat && j.st.lock().unwrap().state == State::Review) else {
            return "This button is no longer valid.".into();
        };
        if send {
            self.send(host, &job, false).await;
            return "Sending it now.".into();
        }
        self.pending.finish(&job, false);
        let rest = has_rest(&job.bundle);
        self.show(host, &job, voice_cancelled_html(rest).into(), None);
        job.bundle.lock().unwrap().voice = None;
        if rest {
            host.deliver_bundle(chat, &job.bundle, None).await;
        }
        "Cancelled.".into()
    }

    pub fn forget_chat(&self, chat: &str) {
        self.pending.forget_chat(chat);
    }

    /// Whether a voice message is still being downloaded or read (not one waiting on the user).
    #[cfg(test)]
    pub fn reading(&self) -> bool {
        self.pending.reading()
    }

    pub fn stop(&self) {
        self.pending.clear();
    }

    /// Downloads, stores and reads the audio. Runs off the lane: it takes seconds.
    async fn read(&self, host: &Arc<Inbound>, job: &Arc<Job>, file_id: &str) -> Result<ProcessResult, VoiceError> {
        let client = host.client();
        let file = client.get_file(file_id).await;
        let Some(path) = file.as_ref().ok().and_then(|f| f["file_path"].as_str()).filter(|p| !p.is_empty()) else {
            return Err(VoiceError::new("Telegram did not hand over the voice message."));
        };
        let bytes = client.download_file(path, VOICE_MAX_BYTES).await.map_err(|f| {
            VoiceError::new(if f.description == "file too large" { "it is larger than 10 MB." } else { "it could not be downloaded from Telegram." })
        })?;
        // Kept with the chat, like a pasted image: the message names this file and PPM plays it back.
        let name = job.audio_ext.as_ref().map_or("telegram-voice.ogg".to_owned(), |e| format!("telegram-audio.{e}"));
        let dir = self.deps.uploads_dir();
        let stored = dir.join(format!("{}-{name}", &uuid::Uuid::new_v4().simple().to_string()[..8]));
        std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&stored, &bytes)).map_err(|e| VoiceError::new(&e.to_string()))?;
        job.st.lock().unwrap().path = Some(stored.clone());
        // Forgotten while it downloaded (chat disconnected, bridge stopped): finish() had no file to delete.
        if job.st.lock().unwrap().state == State::Done {
            let _ = std::fs::remove_file(&stored);
            return Err(VoiceError::new("the voice message was dropped while it downloaded."));
        }
        let bound = host.bound(&job.chat);
        self.deps
            .process(ProcessInput {
                audio: bytes,
                project: crate::assistant::sessions::PROJECT.to_owned(),
                session_id: bound.as_ref().map(|b| b.session_id.clone()),
                provider_id: bound.map(|b| b.provider_id),
            })
            .await
    }

    async fn ready(self: &Arc<Self>, host: &Arc<Inbound>, job: Arc<Job>, result: ProcessResult) {
        if job.st.lock().unwrap().state != State::Processing {
            return; // forgotten meanwhile (chat disconnected, bridge stopped)
        }
        if result.text.trim().is_empty() {
            return self.failed(host, job, VoiceError::new("no speech was heard in it.")).await;
        }
        host.release(&job.chat, &job.bundle);
        {
            let mut st = job.st.lock().unwrap();
            st.proposed = result.text.trim().to_owned();
            st.transcript = st.proposed.clone();
            st.label = Some(if result.cleaned { Label::Cleaned } else if result.cleanup_skipped { Label::Plain } else { Label::Raw });
            if let Some(e) = &result.cleanup_error {
                st.reason = Some(e.clone());
            }
            st.fixes = result.fixes.clone();
            st.timing = Some(Timing { whisper_ms: result.transcribe_ms, haiku_ms: (result.cleaned || result.cleanup_error.is_some()).then_some(result.cleanup_ms) });
            st.learned = result.learned.clone();
        }
        // A transcript Haiku could not tidy is always read first: it may be wrong in ways nobody fixed. One the user chose
        // not to have tidied follows the review setting like a tidied one.
        if (result.cleaned || result.cleanup_skipped) && !self.deps.review_before_send() {
            return self.send(host, &job, true).await;
        }
        let group = format!("voice:{}", job.id);
        let button = |label: &str, send: bool| json!({"text":label,"callback_data":host.mint(&job.chat, &group, Action::Voice { id: job.id.clone(), send })});
        let markup = json!({"inline_keyboard":[[button("Send", true), button("Cancel", false)]]});
        {
            let mut st = job.st.lock().unwrap();
            st.state = State::Review;
            st.markup = Some(markup);
        }
        self.show_card(host, &job);
        // Waiting on a person can take hours; the updates must not be read again after a restart.
        host.confirm(&job.bundle);
        // Nothing else would look at the card again if nobody touches the chat: its own timer does.
        let wait = Duration::from_millis((job.expires_at - host.now()).max(0) as u64 + 1000);
        let pending = self.pending.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            pending.sweep();
        });
        job.st.lock().unwrap().timer = Some(timer.abort_handle());
    }

    /// A card's day ran out: the buttons go, the card says so, and what came with the voice is sent. On the chat's lane.
    pub async fn expired(self: &Arc<Self>, host: &Arc<Inbound>, job: Arc<Job>) {
        host.drop_group(&format!("voice:{}", job.id));
        let rest = has_rest(&job.bundle);
        self.show(host, &job, voice_expired_html(rest).into(), None);
        job.bundle.lock().unwrap().voice = None;
        if rest {
            host.deliver_bundle(&job.chat, &job.bundle, None).await;
        }
    }

    async fn failed(self: &Arc<Self>, host: &Arc<Inbound>, job: Arc<Job>, e: VoiceError) {
        if job.st.lock().unwrap().state != State::Processing {
            return;
        }
        log_info!("telegram", "Telegram chat {}: voice message not read: {}", job.chat, e.message);
        host.release(&job.chat, &job.bundle);
        self.pending.finish(&job, false);
        self.show(host, &job, voice_error_html(&e), None);
        // What came with the voice still goes; only the voice is lost.
        job.bundle.lock().unwrap().voice = None;
        if has_rest(&job.bundle) {
            host.deliver_bundle(&job.chat, &job.bundle, None).await;
        } else {
            host.confirm(&job.bundle);
        }
    }

    /// `no_card`: sent without a review card, so the "Sent" note carries the fixes and times itself.
    async fn send(self: &Arc<Self>, host: &Arc<Inbound>, job: &Arc<Job>, no_card: bool) {
        self.pending.finish(job, true);
        let (transcript, proposed, fixes, timing, learned, path) = {
            let st = job.st.lock().unwrap();
            (st.transcript.clone(), st.proposed.clone(), st.fixes.clone(), st.timing, st.learned.clone(), st.path.clone())
        };
        let answers = job.bundle.lock().unwrap().words.is_some();
        let extras = |learned: &[Learned]| {
            voice_sent_html(
                &transcript,
                &SentExtras {
                    learned,
                    fixes: (no_card && !fixes.is_empty()).then_some(&fixes[..]),
                    timing: if no_card { timing } else { None },
                    answers,
                },
            )
        };
        self.show(host, job, extras(&learned), None);
        job.bundle.lock().unwrap().voice = None;
        let part = VoicePart { path: path.map(|p| p.display().to_string()).unwrap_or_default(), duration_sec: job.duration_sec, transcript: transcript.clone() };
        host.deliver_bundle(&job.chat, &job.bundle, Some(part)).await;
        if transcript == proposed {
            return;
        }
        // Learned after the message went: the user waits for nothing, and a failure costs only a hint.
        let (me, host, job) = (self.clone(), host.clone(), job.clone());
        tokio::spawn(async move {
            match me.deps.learn(crate::assistant::sessions::PROJECT, &proposed, &transcript).await {
                Ok(words) if !words.is_empty() => {
                    let all: Vec<Learned> = learned.iter().cloned().chain(words).collect();
                    let html = voice_sent_html(
                        &transcript,
                        &SentExtras {
                            learned: &all,
                            fixes: (no_card && !fixes.is_empty()).then_some(&fixes[..]),
                            timing: if no_card { timing } else { None },
                            answers,
                        },
                    );
                    me.show(&host, &job, html, None);
                }
                Ok(_) => {}
                Err(e) => log_warn!("telegram", "Telegram chat {}: learning from a corrected transcript failed: {e}", job.chat),
            }
        });
    }

    fn show_card(&self, host: &Arc<Inbound>, job: &Arc<Job>) {
        let (html, markup) = {
            let st = job.st.lock().unwrap();
            let b = job.bundle.lock().unwrap();
            let with_it = with_it_text(b.images.len(), b.parts.iter().any(|p| !p.trim().is_empty()));
            let html = voice_card_html(&CardView {
                transcript: &st.transcript,
                label: st.label.unwrap_or(Label::Cleaned),
                reason: st.reason.as_deref(),
                with_it: with_it.as_deref(),
                fixes: &st.fixes,
                timing: st.timing,
            });
            (html, st.markup.clone())
        };
        self.show(host, job, html, markup);
    }

    /// Sends the job's status message the first time, edits it after; queued in the chat's send lane, so an edit always
    /// runs after the send that made the message. No markup takes the buttons away.
    fn show(&self, host: &Arc<Inbound>, job: &Arc<Job>, html: String, markup: Option<Value>) {
        let (job, queue, chat) = (job.clone(), host.queue(), job.chat.clone());
        let attempts = Arc::new(Mutex::new(0u32));
        let (html, markup) = (Arc::new(html), Arc::new(markup));
        let (chat_for_run, queue_for_run) = (chat.clone(), queue.clone());
        let run: Arc<dyn Fn(Arc<super::client::Client>) -> BoxFut<Outcome> + Send + Sync> = Arc::new(move |client| {
            let (job, chat, queue, attempts, html, markup) = (job.clone(), chat_for_run.clone(), queue_for_run.clone(), attempts.clone(), html.clone(), markup.clone());
            Box::pin(async move {
                let n = {
                    let mut a = attempts.lock().unwrap();
                    *a += 1;
                    *a
                };
                let existing = job.st.lock().unwrap().message_id;
                match existing {
                    None => {
                        let options = super::client::SendOptions { reply_markup: markup.as_ref().clone(), ..Default::default() };
                        let res = client.send_message(&chat, &html, &options).await;
                        if let Ok(sent) = &res {
                            job.st.lock().unwrap().message_id = sent["message_id"].as_i64();
                            queue.note_sent(&chat);
                        }
                        outcome_of(&res.map(|_| ()), n)
                    }
                    Some(id) => match client.edit_message_text(&chat, id, &html, markup.as_ref().as_ref(), true).await {
                        Ok(_) => Outcome::Done,
                        Err(f) => outcome_of(&Err(f), n),
                    },
                }
            })
        });
        queue.enqueue(&chat, Task { key: None, final_: true, label: "voice message".into(), run, on_dropped: None });
    }
}

#[cfg(test)]
mod tests {
    use super::super::inbound::tests::{rig_with, Rig, PORTS_LOCK};
    use super::*;
    use crate::notifications::escape_html;
    use std::sync::atomic::Ordering;
    use tokio::sync::Notify;

    /// A stand-in for Whisper + Haiku, held at a gate until the test opens it.
    struct FakeVoice {
        enabled: Mutex<bool>,
        ready: Mutex<bool>,
        review: Mutex<bool>,
        result: Mutex<ProcessResult>,
        failure: Mutex<Option<VoiceError>>,
        gate: Mutex<Option<Arc<Notify>>>,
        processed: Mutex<Vec<(String, Option<String>)>>,
        learned: Mutex<Vec<(String, String)>>,
        dir: tempfile::TempDir,
    }
    impl FakeVoice {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                enabled: Mutex::new(true),
                ready: Mutex::new(true),
                review: Mutex::new(true),
                result: Mutex::new(cleaned("Deploy the Hono app.")),
                failure: Mutex::default(),
                gate: Mutex::default(),
                processed: Mutex::default(),
                learned: Mutex::default(),
                dir: tempfile::tempdir().unwrap(),
            })
        }
        fn hold(&self) -> Arc<Notify> {
            let n = Arc::new(Notify::new());
            *self.gate.lock().unwrap() = Some(n.clone());
            n
        }
    }
    fn cleaned(text: &str) -> ProcessResult {
        ProcessResult {
            #[cfg(all(unix, test))]
            raw: text.to_lowercase(),
            text: text.into(),
            cleaned: true,
            cleanup_error: None,
            cleanup_skipped: false,
            transcribe_ms: 5,
            cleanup_ms: 5,
            fixes: vec![],
            learned: vec![],
        }
    }
    impl VoiceDeps for FakeVoice {
        fn enabled(&self) -> bool {
            *self.enabled.lock().unwrap()
        }
        fn whisper_ready(&self) -> bool {
            *self.ready.lock().unwrap()
        }
        fn enable(&self) -> Result<(), String> {
            *self.enabled.lock().unwrap() = true;
            Ok(())
        }
        fn review_before_send(&self) -> bool {
            *self.review.lock().unwrap()
        }
        fn process(&self, input: ProcessInput) -> BoxFut<Result<ProcessResult, VoiceError>> {
            self.processed.lock().unwrap().push((input.project, input.session_id));
            let gate = self.gate.lock().unwrap().clone();
            let failure = self.failure.lock().unwrap().clone();
            let result = self.result.lock().unwrap().clone();
            Box::pin(async move {
                if let Some(g) = gate {
                    g.notified().await;
                }
                failure.map_or(Ok(result), Err)
            })
        }
        fn learn(&self, _: &str, before: &str, after: &str) -> BoxFut<Result<Vec<Learned>, String>> {
            self.learned.lock().unwrap().push((before.into(), after.into()));
            Box::pin(async { Ok(vec![Learned { word: "Hono".into(), from: "hô nô".into() }]) })
        }
        fn uploads_dir(&self) -> PathBuf {
            self.dir.path().to_path_buf()
        }
    }

    struct V {
        r: Rig,
        v: Arc<FakeVoice>,
        next: i64,
    }
    fn v() -> V {
        let v = FakeVoice::new();
        V { r: rig_with(v.clone()), v, next: 0 }
    }
    async fn until(what: &str, f: impl Fn() -> bool) {
        for _ in 0..400 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("never became true: {what}");
    }
    impl V {
        fn id(&mut self) -> i64 {
            self.next += 1;
            self.next
        }
        fn message(&mut self, extra: Value) -> Value {
            let id = self.id();
            let mut u = self.r.text(id, "");
            let m = u["message"].as_object_mut().unwrap();
            m.remove("text");
            for (k, val) in extra.as_object().unwrap() {
                m.insert(k.clone(), val.clone());
            }
            u
        }
        fn voice(&mut self, duration: i64) -> Value {
            let id = self.next + 1;
            self.r.fake.add_file(&format!("v{id}"), &format!("voice/file_{id}.oga"), &[0x4f, 0x67]);
            self.message(json!({"voice":{"duration":duration,"file_id":format!("v{id}"),"mime_type":"audio/ogg","file_size":2}}))
        }
        fn audio(&mut self, duration: i64, mime: &str, name: &str) -> Value {
            let id = self.next + 1;
            self.r.fake.add_file(&format!("a{id}"), &format!("music/file_{id}.mp3"), &[0x49, 0x44]);
            self.message(json!({"audio":{"duration":duration,"file_id":format!("a{id}"),"mime_type":mime,"file_name":name,"file_size":2}}))
        }
        fn photo(&mut self, caption: Option<&str>) -> Value {
            let id = self.next + 1;
            // Telegram sends every size it made, smallest first; the last is the original.
            let bytes = [0xff, 0xd8, 0xff, 0xd9];
            self.r.fake.add_file(&format!("p{id}t"), &format!("photos/file_{id}_thumb.jpg"), &bytes);
            self.r.fake.add_file(&format!("p{id}f"), &format!("photos/file_{id}_full.jpg"), &bytes);
            let mut extra = json!({"photo":[
                {"file_id":format!("p{id}t"),"width":90,"height":90,"file_size":4},
                {"file_id":format!("p{id}f"),"width":1280,"height":720,"file_size":4}
            ]});
            if let Some(c) = caption {
                extra["caption"] = json!(c);
            }
            self.message(extra)
        }
        fn text(&mut self, text: &str) -> Value {
            let id = self.id();
            self.r.text(id, text)
        }
        fn edits(&self) -> Vec<Value> {
            self.r.fake.sent("editMessageText")
        }
        /// The last edit of the status message that is a review card.
        fn card(&self) -> Value {
            self.edits().into_iter().rev().find(|e| e["text"].as_str().unwrap().contains("Transcript")).expect("a card")
        }
        fn press(&self, card: &Value, label: &str, update_id: i64) -> Value {
            let code = card["reply_markup"]["inline_keyboard"][0].as_array().unwrap().iter().find(|b| b["text"] == label).expect("a button")["callback_data"].clone();
            json!({"update_id":update_id,"callback_query":{"id":"q","data":code,"from":{"id":5},"message":{"message_id":101,"chat":{"id":5,"type":"private"}}}})
        }
        fn sent_texts(&self) -> Vec<String> {
            self.r.control.sent.lock().unwrap().iter().map(|s| s.1.clone()).collect()
        }
        fn toasts(&self) -> Vec<String> {
            self.r.fake.sent("answerCallbackQuery").iter().map(|b| b["text"].as_str().unwrap().to_owned()).collect()
        }
    }
    fn voice_part_of(text: &str) -> (String, f64, String, String) {
        let lines: Vec<&str> = text.split('\n').collect();
        let i = lines.iter().rposition(|l| l.starts_with("[Voice message (")).expect("a marker");
        let marker = lines[i];
        let (mm, ss) = marker["[Voice message (".len()..].split_once(')').unwrap().0.split_once(':').unwrap();
        let path = marker.rsplit_once(": ").unwrap().1.trim_end_matches(']').to_owned();
        (lines[..i].join("\n").trim().to_owned(), mm.parse::<f64>().unwrap() * 60.0 + ss.parse::<f64>().unwrap(), path, lines[i + 2..].join("\n"))
    }

    #[tokio::test]
    async fn voice_messages_off_are_said_plainly_and_the_button_turns_them_on() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        *t.v.enabled.lock().unwrap() = false;
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        let reply = t.r.fake.sent("sendMessage").pop().unwrap();
        assert!(reply["text"].as_str().unwrap().contains("Voice messages are turned off in PPM") && reply["text"].as_str().unwrap().contains("nothing was sent"));
        assert!(!reply["text"].as_str().unwrap().contains(super::super::inbound::UNREADABLE_MESSAGE_NOTE));
        assert!(t.v.processed.lock().unwrap().is_empty());
        let card = json!({"reply_markup": reply["reply_markup"]});
        let p = t.press(&card, "Turn on voice messages", 90);
        t.r.inbound.dispatch(p);
        t.r.settle().await;
        assert!(*t.v.enabled.lock().unwrap());
        assert_eq!(t.toasts(), ["Voice messages are on. Send the voice message again."]);
        // Whisper missing: no button, and where to install it.
        *t.v.enabled.lock().unwrap() = false;
        *t.v.ready.lock().unwrap() = false;
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        let reply = t.r.fake.sent("sendMessage").pop().unwrap();
        assert!(reply["text"].as_str().unwrap().contains("Install Whisper") && reply["reply_markup"].is_null());
    }

    #[tokio::test]
    async fn a_review_card_then_send_delivers_one_message_ending_with_the_voice_part() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        let u = t.voice(42);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        assert_eq!(t.r.fake.texts(), ["🎙 Voice message — transcribing…"]);
        let card = t.card();
        assert!(card["text"].as_str().unwrap().starts_with("🎙 <b>Transcript · cleaned</b>\n<blockquote>Deploy the Hono app.</blockquote>"));
        assert!(card["text"].as_str().unwrap().ends_with("<i>Reply to this message with the corrected text to replace it.</i>"));
        let labels: Vec<&str> = card["reply_markup"]["inline_keyboard"][0].as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap()).collect();
        assert_eq!(labels, ["Send", "Cancel"]);
        assert!(t.sent_texts().is_empty(), "nothing goes before Send");
        assert_eq!(*t.r.delivered.lock().unwrap(), [1], "the voice's update is handed on once its card waits");
        let p = t.press(&card, "Send", 50);
        t.r.inbound.dispatch(p);
        t.r.settle().await;
        let sent = t.sent_texts();
        assert_eq!(sent.len(), 1);
        let (before, secs, path, transcript) = voice_part_of(&sent[0]);
        assert_eq!((before.as_str(), secs, transcript.as_str()), ("", 42.0, "Deploy the Hono app."));
        assert!(path.starts_with(t.v.dir.path().to_str().unwrap()) && path.ends_with("-telegram-voice.ogg"), "{path}");
        assert!(std::path::Path::new(&path).exists(), "the audio is kept for playback");
        assert_eq!(t.toasts(), ["Sending it now."]);
        let last = t.edits().pop().unwrap();
        assert_eq!(last["text"], "✅ <b>Sent</b>\n<blockquote>Deploy the Hono app.</blockquote>");
        assert!(last.get("reply_markup").is_none(), "the buttons are taken away");
        assert_eq!(t.v.processed.lock().unwrap()[0].0, "__assistant__");
        assert!(t.v.learned.lock().unwrap().is_empty());
        // The card's code is spent.
        let again = t.press(&card, "Send", 51);
        t.r.inbound.dispatch(again);
        t.r.settle().await;
        assert_eq!(t.toasts().last().unwrap(), "This button is no longer valid.");
        assert_eq!(t.sent_texts().len(), 1);
    }

    #[tokio::test]
    async fn an_audio_file_is_read_like_a_voice_note_and_kept_under_its_extension() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        let u = t.audio(20, "audio/mpeg", "memo.mp3");
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        assert_eq!(t.r.fake.texts(), ["🎵 Audio file — transcribing…"]);
        let p = t.press(&t.card(), "Send", 50);
        t.r.inbound.dispatch(p);
        t.r.settle().await;
        let (_, secs, path, _) = voice_part_of(&t.sent_texts()[0]);
        assert_eq!(secs, 20.0);
        assert!(path.ends_with("-telegram-audio.mp3"), "{path}");
        // A format it does not read, a forwarded voice, one too long, one sent while PPM was off: refused in words.
        let before = t.v.processed.lock().unwrap().len();
        let flac = t.audio(5, "audio/x-flac", "take.flac");
        let mut fwd = t.voice(3);
        fwd["message"]["forward_origin"] = json!({"type":"user","sender_user":{"first_name":"Ann"}});
        let long = t.voice(150);
        let mut old = t.voice(3);
        old["message"]["date"] = json!(t.r.now.load(Ordering::Relaxed) / 1000 - 3600);
        for u in [flac, fwd, long, old] {
            t.r.inbound.dispatch(u);
        }
        t.r.settle().await;
        let texts = t.r.fake.texts();
        assert_eq!(texts[1], escape_html(AUDIO_FORMAT_TEXT));
        assert_eq!(texts[2], VOICE_FORWARDED_TEXT);
        assert_eq!(texts[3], "That voice message is 2:30 long; PPM reads voice messages up to 2:00. Nothing was sent.");
        assert_eq!(texts[4], VOICE_OLD_TEXT);
        assert_eq!(t.v.processed.lock().unwrap().len(), before);
    }

    #[tokio::test]
    async fn the_card_shows_what_the_clean_up_changed_and_the_sent_note_what_was_learned() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        *t.v.result.lock().unwrap() = ProcessResult { transcribe_ms: 4100, cleanup_ms: 2600, fixes: vec![Fix { from: "BPM".into(), to: "PPM".into() }], ..cleaned("Deploy the Hono app.") };
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        let text = t.card()["text"].as_str().unwrap().to_owned();
        assert!(text.contains("Fixed: <s>BPM</s> → <b>PPM</b>") && text.contains("Whisper 4.1 s · Haiku 2.6 s"), "{text}");
        // Review off: no card, the Sent note carries the fixes, the times and the learned words.
        *t.v.review.lock().unwrap() = false;
        t.v.result.lock().unwrap().learned = vec![Learned { word: "PPM".into(), from: "BPM".into() }];
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        let sent = t.edits().pop().unwrap()["text"].as_str().unwrap().to_owned();
        assert_eq!(
            sent,
            "✅ <b>Sent</b>\n<blockquote>Deploy the Hono app.</blockquote>\nFixed: <s>BPM</s> → <b>PPM</b>\n<i>Whisper 4.1 s · Haiku 2.6 s</i>\n<i>Learned: PPM (heard as BPM). Undo in PPM → Settings → Voice.</i>"
        );
        assert_eq!(t.sent_texts().len(), 1);
    }

    #[tokio::test]
    async fn a_reply_to_the_card_replaces_the_transcript_and_the_edit_is_learned_from() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        let card = t.card();
        let status_id = 101; // the first message the fake bot sent
        let mut reply = t.text("Deploy the Nxsys app.");
        reply["message"]["reply_to_message"] = json!({"message_id":status_id,"chat":{"id":5,"type":"private"}});
        t.r.inbound.dispatch(reply);
        t.r.settle().await;
        let replaced = t.card();
        assert!(replaced["text"].as_str().unwrap().starts_with("✏️ <b>Transcript · replaced</b>\n<blockquote>Deploy the Nxsys app.</blockquote>"));
        assert_eq!(replaced["reply_markup"], card["reply_markup"], "the buttons stay");
        assert!(t.sent_texts().is_empty());
        let p = t.press(&replaced, "Send", 60);
        t.r.inbound.dispatch(p);
        t.r.settle().await;
        assert_eq!(voice_part_of(&t.sent_texts()[0]).3, "Deploy the Nxsys app.");
        until("the learned note", || t.edits().last().is_some_and(|e| e["text"].as_str().unwrap().contains("Learned: Hono (heard as hô nô)"))).await;
        assert_eq!(*t.v.learned.lock().unwrap(), [("Deploy the Hono app.".to_owned(), "Deploy the Nxsys app.".to_owned())]);
        // An empty reply, a reply that is too long, and a reply to some other message are each handled.
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        let status2 = t.r.fake.sent("sendMessage").pop().unwrap();
        assert!(status2["text"].as_str().unwrap().starts_with("🎙"));
    }

    #[tokio::test]
    async fn a_reply_that_is_empty_or_too_long_leaves_the_card_as_it_was() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        let before = t.edits().len();
        let mut caption_only = t.photo(None);
        caption_only["message"].as_object_mut().unwrap().remove("photo");
        caption_only["message"]["caption"] = json!("  ");
        caption_only["message"]["reply_to_message"] = json!({"message_id":101});
        t.r.inbound.dispatch(caption_only);
        let mut long = t.text(&"x".repeat(3501));
        long["message"]["reply_to_message"] = json!({"message_id":101});
        t.r.inbound.dispatch(long);
        let mut exact = t.text(&"é".repeat(3500));
        exact["message"]["reply_to_message"] = json!({"message_id":101});
        t.r.inbound.dispatch(exact);
        t.r.settle().await;
        let texts = t.r.fake.texts();
        assert_eq!(texts[1], VOICE_REPLY_PLEASE_TEXT);
        assert_eq!(texts[2], VOICE_REPLACE_TOO_LONG_TEXT);
        assert_eq!(t.edits().len(), before + 1, "3,500 characters is allowed: only that reply edited the card");
        assert_eq!(*t.r.delivered.lock().unwrap(), [1, 2, 3, 4], "replies are answered, never gathered");
    }

    #[tokio::test]
    async fn review_off_sends_by_itself_and_a_plain_transcript_has_no_warning() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        *t.v.review.lock().unwrap() = false;
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        assert_eq!(voice_part_of(&t.sent_texts()[0]).3, "Deploy the Hono app.");
        assert!(t.edits().iter().all(|e| !e["text"].as_str().unwrap().contains("Transcript ·")));
        // The clean-up switched off: Whisper's text goes by itself, with no "raw" warning.
        *t.v.result.lock().unwrap() = ProcessResult { cleaned: false, cleanup_skipped: true, cleanup_ms: 0, ..cleaned("deploy the hono app") };
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        assert_eq!(voice_part_of(&t.sent_texts()[1]).3, "deploy the hono app");
        assert!(t.edits().iter().all(|e| !e["text"].as_str().unwrap().contains("raw") && !e["text"].as_str().unwrap().contains("Could not tidy")));
        // With review on, a plain card.
        *t.v.review.lock().unwrap() = true;
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        let card = t.card()["text"].as_str().unwrap().to_owned();
        assert!(card.starts_with("🎙 <b>Transcript</b>\n<blockquote>deploy the hono app</blockquote>"), "{card}");
    }

    #[tokio::test]
    async fn a_failed_clean_up_always_shows_the_card_even_with_review_off() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        *t.v.review.lock().unwrap() = false;
        *t.v.result.lock().unwrap() = ProcessResult {
            cleaned: false,
            cleanup_error: Some("Claude is out of quota until 17:20".into()),
            cleanup_ms: 7,
            ..cleaned("deploy the hono app")
        };
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        let card = t.card();
        let text = card["text"].as_str().unwrap();
        assert!(text.starts_with("⚠️ <b>Transcript · raw</b>\nCould not tidy it: Claude is out of quota until 17:20\n<blockquote>deploy the hono app</blockquote>"), "{text}");
        assert!(text.contains("<i>Whisper 0.0 s · Haiku 0.0 s</i>"));
        assert!(t.sent_texts().is_empty());
    }

    #[tokio::test]
    async fn the_gather_stays_open_while_the_voice_is_read_and_everything_goes_in_one_message() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        *t.v.review.lock().unwrap() = false;
        let gate = t.v.hold();
        *t.r.backend.debounce.lock().unwrap() = 1;
        let (a, b, c) = (t.voice(3), t.photo(Some("this screen")), t.text("and this text"));
        for u in [a, b, c] {
            t.r.inbound.dispatch(u);
        }
        until("the photo and text gathered", || t.v.processed.lock().unwrap().len() == 1).await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(t.sent_texts().is_empty(), "nothing goes while the transcript is not ready");
        gate.notify_one();
        t.r.settle().await;
        assert_eq!(t.sent_texts().len(), 1);
        let (before, _, _, transcript) = voice_part_of(&t.sent_texts()[0]);
        assert_eq!((before.as_str(), transcript.as_str()), ("this screen\n\nand this text", "Deploy the Hono app."));
        assert_eq!(t.r.control.images.lock().unwrap()[0].len(), 1);
        assert_eq!(*t.r.delivered.lock().unwrap(), [1, 2, 3]);
    }

    #[tokio::test]
    async fn a_voice_after_a_photo_is_its_follow_up_and_a_message_of_its_own() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        *t.v.review.lock().unwrap() = false;
        let p = t.photo(Some("the error"));
        t.r.inbound.dispatch(p);
        t.r.settle().await;
        let photo_at = jiff::Timestamp::from_millisecond(t.r.now.load(Ordering::Relaxed)).unwrap().to_zoned(jiff::tz::TimeZone::system());
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        assert_eq!(t.sent_texts().len(), 2);
        assert_eq!(t.r.control.images.lock().unwrap().iter().map(Vec::len).collect::<Vec<_>>(), [1, 0]);
        assert_eq!(
            t.r.fake.texts()[0],
            format!("🎙 Voice message — transcribing…\n<i>It goes on as a follow-up to the photo sent at {:02}:{:02}.</i>", photo_at.hour(), photo_at.minute())
        );
        // An hour later the photo is no longer "a moment ago".
        t.r.now.fetch_add(BACKLOG_AGE_MS_TEST + 1, Ordering::Relaxed);
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        assert_eq!(t.r.fake.texts()[1], "🎙 Voice message — transcribing…");
    }
    const BACKLOG_AGE_MS_TEST: i64 = super::super::inbound::BACKLOG_AGE_MS;

    #[tokio::test]
    async fn cancel_drops_the_voice_but_still_sends_the_photo_that_came_with_it() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        let gate = t.v.hold();
        *t.r.backend.debounce.lock().unwrap() = 1;
        let (a, b) = (t.voice(3), t.photo(None));
        t.r.inbound.dispatch(a);
        t.r.inbound.dispatch(b);
        until("both gathered", || t.v.processed.lock().unwrap().len() == 1).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        gate.notify_one();
        t.r.settle().await;
        let card = t.card();
        assert!(card["text"].as_str().unwrap().contains("\nWith it: 1 photo\n"), "{}", card["text"]);
        let p = t.press(&card, "Cancel", 70);
        t.r.inbound.dispatch(p);
        t.r.settle().await;
        let sent = t.sent_texts();
        assert_eq!(sent.len(), 1);
        assert!(!sent[0].contains("[Voice message ("), "{}", sent[0]);
        assert_eq!(t.r.control.images.lock().unwrap()[0].len(), 1);
        assert_eq!(t.edits().pop().unwrap()["text"], "<b>Cancelled</b> — the voice message was dropped; the rest was sent without it.");
        assert_eq!(t.toasts(), ["Cancelled."]);
        // Alone, Cancel sends nothing.
        *t.v.gate.lock().unwrap() = None;
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        let p = t.press(&t.card(), "Cancel", 71);
        t.r.inbound.dispatch(p);
        t.r.settle().await;
        assert_eq!(t.edits().pop().unwrap()["text"], "<b>Cancelled</b> — nothing was sent.");
        assert_eq!(t.sent_texts().len(), 1);
    }

    #[tokio::test]
    async fn a_card_nobody_answers_for_a_day_expires_and_what_came_with_it_is_sent() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        let gate = t.v.hold();
        *t.r.backend.debounce.lock().unwrap() = 1;
        let (a, b, c) = (t.voice(3), t.text("look at this"), t.photo(None));
        for u in [a, b, c] {
            t.r.inbound.dispatch(u);
        }
        until("gathered", || t.v.processed.lock().unwrap().len() == 1).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        gate.notify_one();
        t.r.settle().await;
        let card = t.card();
        assert!(t.sent_texts().is_empty());
        t.r.now.fetch_add(crate::assistant::telegram::buttons::CODE_TTL_MS + 1, Ordering::Relaxed);
        t.r.inbound.voice.pending.sweep();
        t.r.settle().await;
        assert_eq!(t.edits().pop().unwrap()["text"], voice_expired_html(true));
        assert_eq!(t.sent_texts(), ["look at this"]);
        assert_eq!(t.r.control.images.lock().unwrap()[0].len(), 1);
        // Its buttons are gone with it.
        let p = t.press(&card, "Send", 80);
        t.r.inbound.dispatch(p);
        t.r.settle().await;
        assert_eq!(t.toasts().last().unwrap(), "This button is no longer valid.");
        assert_eq!(t.sent_texts().len(), 1);
    }

    #[tokio::test]
    async fn a_voice_that_cannot_be_read_says_why_and_what_came_with_it_still_goes() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        *t.v.failure.lock().unwrap() = Some(VoiceError { code: Some("whisper_missing".into()), message: "Whisper is not installed.".into() });
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        t.r.settle().await;
        assert_eq!(t.edits().pop().unwrap()["text"], format!("⚠️ {}", escape_html(WHISPER_MISSING_TEXT)));
        assert!(t.sent_texts().is_empty());
        assert_eq!(*t.r.delivered.lock().unwrap(), [1], "its update is confirmed");
        // No speech: Whisper answered with nothing. The text sent beside it goes without the voice.
        *t.v.failure.lock().unwrap() = None;
        *t.v.result.lock().unwrap() = cleaned("   ");
        let gate = t.v.hold();
        *t.r.backend.debounce.lock().unwrap() = 1;
        let (a, b) = (t.voice(3), t.text("still here"));
        t.r.inbound.dispatch(a);
        t.r.inbound.dispatch(b);
        until("gathered", || t.v.processed.lock().unwrap().len() == 2).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        gate.notify_one();
        t.r.settle().await;
        assert_eq!(t.edits().pop().unwrap()["text"], "⚠️ Couldn't read the voice message: no speech was heard in it.");
        assert_eq!(t.sent_texts(), ["still here"]);
    }

    #[tokio::test]
    async fn a_photo_goes_on_as_an_image_with_its_caption_and_a_failed_one_is_told() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        let p = t.photo(Some("what is this error?"));
        t.r.inbound.dispatch(p);
        t.r.settle().await;
        assert_eq!(t.sent_texts(), ["what is this error?"]);
        let images = t.r.control.images.lock().unwrap()[0].clone();
        assert_eq!((images.len(), images[0].media_type.as_str(), images[0].data.as_str()), (1, "image/jpeg", "/9j/2Q=="));
        // A photo Telegram will not hand over: the user is told, and a caption still goes.
        let mut gone = t.photo(Some("and this"));
        for size in gone["message"]["photo"].as_array_mut().unwrap() {
            size["file_id"] = json!("nope");
        }
        t.r.inbound.dispatch(gone);
        t.r.settle().await;
        assert_eq!(t.r.fake.texts(), ["⚠️ Telegram did not hand over the photo."]);
        assert_eq!(t.sent_texts()[1], "and this");
        // A photo with nothing else and no way to fetch it: only the reason, never the generic line.
        let mut bare = t.photo(None);
        for size in bare["message"]["photo"].as_array_mut().unwrap() {
            size["file_id"] = json!("nope");
        }
        t.r.inbound.dispatch(bare);
        t.r.settle().await;
        assert_eq!(t.r.fake.texts().len(), 2);
        assert_eq!(t.sent_texts().len(), 2);
    }

    #[tokio::test]
    async fn an_album_of_more_than_five_photos_sends_five_and_says_so() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        *t.r.backend.debounce.lock().unwrap() = 20;
        for _ in 0..6 {
            let p = t.photo(None);
            t.r.inbound.dispatch(p);
        }
        t.r.settle().await;
        assert_eq!(t.r.control.images.lock().unwrap()[0].len(), 5);
        assert_eq!(t.r.fake.texts(), ["Only the first 5 photos were sent."]);
        assert_eq!(t.sent_texts(), [""], "photos alone go with no text");
    }

    #[tokio::test]
    async fn a_photo_sent_while_ppm_was_off_is_kept_with_its_question_and_runs_with_its_image() {
        let _g = PORTS_LOCK.lock().await;
        let mut t = v();
        let mut old = t.photo(Some("deploy this"));
        old["message"]["date"] = json!(t.r.now.load(Ordering::Relaxed) / 1000 - 3600);
        t.r.inbound.dispatch(old);
        t.r.settle().await;
        assert!(t.sent_texts().is_empty());
        let asked = t.r.fake.sent("sendMessage").pop().unwrap();
        assert!(asked["text"].as_str().unwrap().contains("<blockquote>deploy this</blockquote>"));
        let p = t.press(&json!({"reply_markup": asked["reply_markup"]}), "Run", 91);
        t.r.inbound.dispatch(p);
        t.r.settle().await;
        assert_eq!(t.sent_texts(), ["deploy this"]);
        assert_eq!(t.r.control.images.lock().unwrap()[0].len(), 1);
        // A forgotten chat takes a voice being read with it, and its audio.
        let gate = t.v.hold();
        let u = t.voice(3);
        t.r.inbound.dispatch(u);
        until("read started", || t.v.processed.lock().unwrap().len() == 1).await;
        t.r.inbound.forget_chat("5");
        gate.notify_one();
        t.r.settle().await;
        assert!(t.sent_texts().len() == 1 && t.edits().is_empty(), "nothing more is said or sent: {:?}", t.edits());
        let left: Vec<_> = std::fs::read_dir(t.v.dir.path()).unwrap().collect();
        assert!(left.is_empty(), "the unsent audio is deleted");
    }

    // ── The scenarios in tests/contracts/voice-traces, recorded from the pinned TypeScript bridge ──────────────────────────
    //
    // The TS side runs its real bridge (fake Bot API, stub provider, a stand-in for Whisper + Haiku) and records what the bot said
    // to the phone and what reached the Assistant; this replays the same steps through the Rust inbound router and must record the
    // same. Per step the messages are kept in order per message and everything else as a sorted list (see voice-trace.ts).

    fn clean(text: &str, uploads: &str) -> String {
        let text = text.replace(uploads, "<uploads>");
        let text = regex::Regex::new(r"/[0-9a-f]{8}-telegram-").unwrap().replace_all(&text, "/<id>-telegram-").into_owned();
        let text = regex::Regex::new(r"photo sent at \d\d:\d\d").unwrap().replace_all(&text, "photo sent at <time>").into_owned();
        regex::Regex::new(r"^Sent at \d\d:\d\d ").unwrap().replace(&text, "Sent at <time> ").into_owned()
    }

    fn button_labels(markup: &Value) -> Value {
        Value::Array(markup["inline_keyboard"].as_array().map(|rows| rows.iter().map(|r| Value::Array(r.as_array().unwrap().iter().map(|b| b["text"].clone()).collect())).collect()).unwrap_or_default())
    }

    /// The newest message that shows buttons now: its id and its keyboard.
    fn with_buttons(fake: &super::super::client::fake::Fake) -> Option<(i64, Value)> {
        let mut shown: std::collections::BTreeMap<i64, Value> = Default::default();
        let mut sends = 0;
        for (method, body) in fake.calls.lock().unwrap().iter() {
            match method.as_str() {
                "sendMessage" => {
                    sends += 1;
                    if !body["reply_markup"].is_null() {
                        shown.insert(100 + sends, body["reply_markup"].clone());
                    }
                }
                "editMessageText" => {
                    let id = body["message_id"].as_i64().unwrap();
                    if body["reply_markup"].is_null() { shown.remove(&id); } else { shown.insert(id, body["reply_markup"].clone()); }
                }
                "editMessageReplyMarkup" => {
                    shown.remove(&body["message_id"].as_i64().unwrap());
                }
                _ => {}
            }
        }
        shown.into_iter().next_back()
    }

    async fn replay(scenario: &str) -> Value {
        use base64::Engine;
        let scenario: Value = serde_json::from_str(scenario).unwrap();
        let mut t = v();
        let uploads = t.v.dir.path().to_str().unwrap().to_owned();
        let (mut seen, mut sends, mut kept, mut seen_received) = (0usize, 0i64, 0usize, 0usize);
        let mut label: std::collections::HashMap<i64, usize> = Default::default();
        let mut out = Vec::new();
        for (n, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            let op = step["op"].as_str().unwrap();
            match op {
                "cfg" => {
                    if let Some(b) = step["enabled"].as_bool() { *t.v.enabled.lock().unwrap() = b; }
                    if let Some(b) = step["review"].as_bool() { *t.v.review.lock().unwrap() = b; }
                    if let Some(b) = step["whisperReady"].as_bool() { *t.v.ready.lock().unwrap() = b; }
                    if step["result"].is_object() {
                        let r = &step["result"];
                        let text = r["text"].as_str().unwrap();
                        let fixes = r["fixes"].as_array().map(|a| a.iter().map(|f| Fix { from: f["from"].as_str().unwrap().into(), to: f["to"].as_str().unwrap().into() }).collect()).unwrap_or_default();
                        let learned = r["learned"].as_array().map(|a| a.iter().map(|l| Learned { word: l["word"].as_str().unwrap().into(), from: l["from"].as_str().unwrap().into() }).collect()).unwrap_or_default();
                        *t.v.result.lock().unwrap() = ProcessResult {
                            #[cfg(all(unix, test))]
                            raw: text.to_lowercase(),
                            text: text.into(),
                            cleaned: r["cleaned"].as_bool().unwrap_or(true),
                            cleanup_error: r["cleanupError"].as_str().map(str::to_owned),
                            cleanup_skipped: r["cleanupSkipped"].as_bool().unwrap_or(false),
                            transcribe_ms: r["transcribeMs"].as_u64().unwrap_or(5),
                            cleanup_ms: r["cleanupMs"].as_u64().unwrap_or(5),
                            fixes,
                            learned,
                        };
                    }
                    if step.get("failure").is_some() {
                        let f = &step["failure"];
                        *t.v.failure.lock().unwrap() = f.is_object().then(|| VoiceError { code: f["code"].as_str().map(str::to_owned), message: f["message"].as_str().unwrap().into() });
                    }
                    if step["hold"].as_bool() == Some(true) {
                        t.v.hold();
                    }
                }
                "open" => {
                    if let Some(g) = t.v.gate.lock().unwrap().take() {
                        g.notify_one();
                    }
                }
                "voice" | "audio" => {
                    let duration = step["duration"].as_i64().unwrap_or(3);
                    let mut u = if op == "voice" { t.voice(duration) } else { t.audio(duration, step["mime"].as_str().unwrap(), step["fileName"].as_str().unwrap()) };
                    if step["forwarded"].as_bool() == Some(true) {
                        u["message"]["forward_origin"] = json!({"type":"user","sender_user":{"first_name":"Ann"}});
                    }
                    if step["old"].as_bool() == Some(true) {
                        u["message"]["date"] = json!(t.r.now.load(Ordering::Relaxed) / 1000 - 3600);
                    }
                    t.r.inbound.dispatch(u);
                }
                "photo" => {
                    for _ in 0..step["count"].as_i64().unwrap_or(1) {
                        let mut u = t.photo(step["caption"].as_str());
                        if step["forwarded"].as_bool() == Some(true) {
                            u["message"]["forward_origin"] = json!({"type":"user","sender_user":{"first_name":"Ann"}});
                        }
                        if step["old"].as_bool() == Some(true) {
                            u["message"]["date"] = json!(t.r.now.load(Ordering::Relaxed) / 1000 - 3600);
                        }
                        t.r.inbound.dispatch(u);
                    }
                }
                "text" => {
                    let text = step["text"].as_str().unwrap();
                    let mut u = t.text(&text.repeat(step["repeat"].as_u64().unwrap_or(1) as usize));
                    if step["replyToButtons"].as_bool() == Some(true) {
                        let (id, _) = with_buttons(&t.r.fake).expect("a message with buttons");
                        u["message"]["reply_to_message"] = json!({"message_id":id,"chat":{"id":5,"type":"private"}});
                    }
                    if step["old"].as_bool() == Some(true) {
                        u["message"]["date"] = json!(t.r.now.load(Ordering::Relaxed) / 1000 - 3600);
                    }
                    t.r.inbound.dispatch(u);
                }
                "press" => {
                    let (id, markup) = with_buttons(&t.r.fake).expect("a message with buttons");
                    let code = markup["inline_keyboard"].as_array().unwrap().iter().flat_map(|r| r.as_array().unwrap()).find(|b| b["text"] == step["label"]).expect("the button")["callback_data"].clone();
                    let uid = t.id();
                    t.r.inbound.dispatch(json!({"update_id":uid,"callback_query":{"id":"q","data":code,"from":{"id":5},"message":{"message_id":id,"chat":{"id":5,"type":"private"}}}}));
                }
                "wait" => tokio::time::sleep(Duration::from_millis(60)).await,
                other => panic!("unknown op {other}"),
            }
            // Quiet: nothing new said, sent, read or learned for a while.
            let activity = |t: &V| (t.r.fake.calls.lock().unwrap().len(), t.sent_texts().len(), t.v.processed.lock().unwrap().len(), t.v.learned.lock().unwrap().len());
            let (mut last, mut stable) = (activity(&t), 0);
            while stable < 12 {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let now = activity(&t);
                if now == last { stable += 1 } else { last = now; stable = 0 }
            }
            let mut messages: std::collections::BTreeMap<String, Vec<Value>> = Default::default();
            let mut other: Vec<Value> = Vec::new();
            let calls: Vec<(String, Value)> = t.r.fake.calls.lock().unwrap().clone();
            for (method, body) in &calls[seen..] {
                let markup = |b: &Value| if b["reply_markup"].is_null() { json!({}) } else { json!({"buttons": button_labels(&b["reply_markup"])}) };
                let entry = |kind: &str, b: &Value| {
                    let mut e = json!({"m":kind,"text":clean(b["text"].as_str().unwrap_or(""), &uploads)});
                    e.as_object_mut().unwrap().extend(markup(b).as_object().unwrap().clone());
                    e
                };
                match method.as_str() {
                    "sendMessage" => {
                        sends += 1;
                        kept += 1;
                        label.insert(100 + sends, kept);
                        messages.entry(format!("m{kept}")).or_default().push(entry("send", body));
                    }
                    "editMessageText" => {
                        let n = label[&body["message_id"].as_i64().unwrap()];
                        messages.entry(format!("m{n}")).or_default().push(entry("edit", body));
                    }
                    "answerCallbackQuery" => other.push(json!({"m":"toast","text":body["text"].clone()})),
                    "editMessageReplyMarkup" => other.push(json!({"m":"unbutton","n":label[&body["message_id"].as_i64().unwrap()]})),
                    "getFile" => other.push(json!({"m":"getFile"})),
                    _ => {}
                }
            }
            seen = calls.len();
            other.sort_by_key(|v| v.to_string());
            let sent = t.r.control.sent.lock().unwrap().clone();
            let all_images = t.r.control.images.lock().unwrap().clone();
            let received: Vec<Value> = (seen_received..sent.len())
                .map(|i| {
                    let images: Vec<Value> = all_images[i]
                        .iter()
                        .map(|im| json!({"mediaType":im.media_type,"bytes":base64::engine::general_purpose::STANDARD.decode(&im.data).unwrap().len()}))
                        .collect();
                    json!({"text":clean(&sent[i].1, &uploads),"images":images})
                })
                .collect();
            seen_received = sent.len();
            out.push(json!({"step":n,"op":op,"messages":messages,"other":other,"received":received,"learned":t.v.learned.lock().unwrap().len()}));
        }
        t.r.inbound.stop();
        Value::Array(out)
    }

    macro_rules! scenario {
        ($name:ident, $file:literal) => {
            #[tokio::test]
            async fn $name() {
                let _g = PORTS_LOCK.lock().await;
                let got = replay(include_str!(concat!("../../../../tests/contracts/voice-traces/", $file, ".json"))).await;
                let want: Value = serde_json::from_str(include_str!(concat!("../../../../tests/contracts/voice-traces/", $file, ".golden.json"))).unwrap();
                assert_eq!(got, want, "{}", $file);
            }
        };
    }
    scenario!(trace_review_send, "review-send");
    scenario!(trace_voice_off, "voice-off");
    scenario!(trace_audio_and_refusals, "audio-and-refusals");
    scenario!(trace_fixes_timing_learned, "fixes-timing-learned");
    scenario!(trace_review_off_plain_and_raw, "review-off-plain-and-raw");
    scenario!(trace_gather_held_open, "gather-held-open");
    scenario!(trace_follow_up_and_failures, "follow-up-and-failures");
    scenario!(trace_photos, "photos");
    scenario!(trace_replace_limits, "replace-limits");
}
