//! Replies being read aloud right now, piece by piece, so the first sentence plays while the rest is still being made
//! (TS `voice-reply-stream.ts`). One stream per answer: Listen pressed while Auto-listen is already reading that answer,
//! a second device, or a tab that opened late all follow the same stream instead of making a second reply (each costs a
//! Haiku call and a speech run, and a second file would be left in `uploads/`). A follower that joins late gets every
//! piece read so far, then the rest as it comes.
//!
//! Memory only. A finished stream is kept for [`KEEP_DONE`] for anyone still catching up, then dropped; by then the
//! reply is a stored file found by its keys.
use super::events::Entry;
use base64::Engine as _;
use serde_json::json;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// How long a finished stream stays for a late follower. Its PCM stays with it: 16-bit mono at 44.1 kHz is ~5 MB a minute,
/// small for a spoken summary; revisit if answers are ever read whole.
pub(crate) const KEEP_DONE: Duration = Duration::from_secs(2 * 60);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Made {
    pub entry: Entry,
    pub keys: Vec<String>,
}

/// How a reading ended: the stored reply, or the status and message a follower is told.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outcome {
    Made(Made),
    Failed { status: u16, message: String },
    /// No installed model reads the answer (ppm/177): `reason` is `language` (with the answer's `lang`) or
    /// `not_installed`. Whoever opened the stream, every follower is told the same, so Listen joining Auto-listen's
    /// reading learns why.
    Refused { status: u16, message: String, reason: &'static str, lang: String },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Event {
    /// 16-bit mono PCM and its rate.
    Chunk { pcm: Arc<Vec<u8>>, sample_rate: u32 },
    End(Outcome),
}

impl Event {
    /// One line of a followed stream (`application/x-ndjson`, without its newline): `{ pcm, sr }`, then
    /// `{ done, keys }` or `{ error, status }`.
    pub(crate) fn line(&self) -> String {
        match self {
            Event::Chunk { pcm, sample_rate } => json!({"pcm": base64::engine::general_purpose::STANDARD.encode(pcm.as_slice()), "sr": sample_rate}),
            Event::End(Outcome::Made(m)) => json!({"done": m.entry, "keys": m.keys}),
            Event::End(Outcome::Failed { status, message }) => json!({"error": message, "status": status}),
            Event::End(Outcome::Refused { status, message, reason, lang }) => json!({"error": message, "status": status, "reason": reason, "lang": lang}),
        }
        .to_string()
    }
}

#[derive(Default)]
struct State {
    pieces: Vec<(Arc<Vec<u8>>, u32)>,
    end: Option<Outcome>,
    followers: Vec<mpsc::UnboundedSender<Event>>,
}

pub(crate) struct Stream {
    pub id: String,
    state: Mutex<State>,
    result: watch::Sender<Option<Outcome>>,
}

impl Stream {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn chunk(&self, pcm: Vec<u8>, sample_rate: u32) {
        let pcm = Arc::new(pcm);
        let mut st = self.state();
        st.pieces.push((pcm.clone(), sample_rate));
        st.followers.retain(|f| f.send(Event::Chunk { pcm: pcm.clone(), sample_rate }).is_ok());
    }

    fn finish(&self, outcome: Outcome) {
        let mut st = self.state();
        for f in st.followers.drain(..) {
            let _ = f.send(Event::End(outcome.clone()));
        }
        st.end = Some(outcome.clone());
        drop(st);
        self.result.send_replace(Some(outcome));
    }

    /// How the reading ended, once it has.
    pub(crate) async fn wait(&self) -> Outcome {
        let mut rx = self.result.subscribe();
        let outcome = rx.wait_for(Option::is_some).await.ok().and_then(|v| v.clone());
        outcome.unwrap_or_else(|| Outcome::Failed { status: 503, message: "The answer could not be read aloud".into() })
    }
}

/// Hands each piece to its stream as soon as it is read.
#[derive(Clone)]
pub(crate) struct Sink(Arc<Stream>);

impl Sink {
    pub(crate) fn chunk(&self, pcm: Vec<u8>, sample_rate: u32) {
        self.0.chunk(pcm, sample_rate);
    }
}

#[derive(Default)]
struct Registry {
    by_id: HashMap<String, Arc<Stream>>,
    by_answer: HashMap<String, Arc<Stream>>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

fn answer_key(session_id: &str, text_key: &str) -> String {
    format!("{session_id}\u{0}{text_key}")
}

/// The stream reading this session's answer: the one already running, or a new one running `make`, which hands each
/// piece to the [`Sink`] as soon as it exists. `true` when this call started it (so only the starter announces it).
pub(crate) fn start<F, Fut>(session_id: &str, text_key: &str, make: F) -> (Arc<Stream>, bool)
where
    F: FnOnce(Sink) -> Fut,
    Fut: Future<Output = Outcome> + Send + 'static,
{
    let key = answer_key(session_id, text_key);
    let mut reg = registry();
    if let Some(running) = reg.by_answer.get(&key) {
        return (running.clone(), false);
    }
    let stream = Arc::new(Stream { id: uuid::Uuid::new_v4().to_string(), state: Default::default(), result: watch::channel(None).0 });
    reg.by_id.insert(stream.id.clone(), stream.clone());
    reg.by_answer.insert(key.clone(), stream.clone());
    drop(reg);
    let reading = tokio::spawn(make(Sink(stream.clone())));
    let done = stream.clone();
    tokio::spawn(async move {
        // What went wrong stays in the log; a browser is told what TS tells it.
        let outcome = reading.await.unwrap_or_else(|e| {
            plog!(Warn, "voice-reply", "", "voice reply failed: {e}");
            Outcome::Failed { status: 503, message: "The answer could not be read aloud".into() }
        });
        done.finish(outcome);
        {
            let mut reg = registry();
            if reg.by_answer.get(&key).is_some_and(|s| Arc::ptr_eq(s, &done)) {
                reg.by_answer.remove(&key);
            }
        }
        tokio::time::sleep(KEEP_DONE).await;
        registry().by_id.remove(&done.id);
    });
    (stream, true)
}

/// Follows a stream: every piece read so far at once, then each new one, then its end, after which the channel closes.
/// Dropping the receiver stops following, never the reading. An id that is not (or no longer) known answers one 404.
pub(crate) fn follow(id: &str) -> mpsc::UnboundedReceiver<Event> {
    let (tx, rx) = mpsc::unbounded_channel();
    let Some(stream) = registry().by_id.get(id).cloned() else {
        let _ = tx.send(Event::End(Outcome::Failed { status: 404, message: "This reply is no longer being read".into() }));
        return rx;
    };
    let mut st = stream.state();
    for (pcm, sample_rate) in &st.pieces {
        let _ = tx.send(Event::Chunk { pcm: pcm.clone(), sample_rate: *sample_rate });
    }
    match &st.end {
        Some(end) => {
            let _ = tx.send(Event::End(end.clone()));
        }
        None => st.followers.push(tx),
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Entry {
        Entry { path: "/h/uploads/abcd1234-voice-reply.ogg".into(), duration_sec: 1.5, lang: "en".into(), sid: 0, created_at: "2026-12-12T00:00:00.000Z".into(), model: None }
    }

    async fn drain(mut rx: mpsc::UnboundedReceiver<Event>) -> Vec<String> {
        let mut lines = vec![];
        while let Some(e) = rx.recv().await {
            lines.push(e.line());
        }
        lines
    }

    #[tokio::test]
    async fn a_late_follower_gets_every_piece_so_far_then_the_rest_and_the_end() {
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let session = uuid::Uuid::new_v4().to_string();
        let (stream, new) = start(&session, "text:1", |sink| async move {
            sink.chunk(vec![1, 0], 44_100);
            let _ = wait.await;
            sink.chunk(vec![2, 0], 44_100);
            Outcome::Made(Made { entry: entry(), keys: vec!["text:1".into()] })
        });
        assert!(new);
        while stream.state().pieces.is_empty() {
            tokio::task::yield_now().await;
        }
        let late = follow(&stream.id);
        go.send(()).unwrap();
        let lines = drain(late).await;
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(lines[0], r#"{"pcm":"AQA=","sr":44100}"#);
        assert_eq!(lines[1], r#"{"pcm":"AgA=","sr":44100}"#);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&lines[2]).unwrap(),
            json!({"done": {"path": "/h/uploads/abcd1234-voice-reply.ogg", "durationSec": 1.5, "lang": "en", "sid": 0, "createdAt": "2026-12-12T00:00:00.000Z"}, "keys": ["text:1"]})
        );
        assert!(matches!(stream.wait().await, Outcome::Made(_)));
        // Finished, it is still there for anyone catching up: all of it at once.
        assert_eq!(drain(follow(&stream.id)).await, lines);
    }

    #[tokio::test]
    async fn the_same_answer_is_read_once_and_a_new_reading_starts_only_after_it_ended() {
        let session = uuid::Uuid::new_v4().to_string();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let r = runs.clone();
        let (first, new) = start(&session, "text:2", move |_| async move {
            r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = wait.await;
            Outcome::Failed { status: 422, message: "There is nothing in this answer the voice can read".into() }
        });
        assert!(new);
        let r = runs.clone();
        let (second, new) = start(&session, "text:2", move |_| async move {
            r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Outcome::Failed { status: 503, message: "x".into() }
        });
        assert!(!new);
        assert_eq!(first.id, second.id);
        // Another session's same text is another answer.
        let (other, new) = start(&uuid::Uuid::new_v4().to_string(), "text:2", |_| async { Outcome::Failed { status: 503, message: "x".into() } });
        assert!(new);
        assert_ne!(other.id, first.id);
        go.send(()).unwrap();
        assert_eq!(second.wait().await, Outcome::Failed { status: 422, message: "There is nothing in this answer the voice can read".into() });
        assert_eq!(drain(follow(&first.id)).await, [r#"{"error":"There is nothing in this answer the voice can read","status":422}"#]);
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
        // Ended: the next Listen on it reads again (by then its reply would be stored and found by key instead).
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let (again, new) = start(&session, "text:2", |_| async { Outcome::Failed { status: 503, message: "x".into() } });
            if new {
                assert_ne!(again.id, first.id);
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "the ended stream still holds the answer");
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn an_unknown_stream_answers_404_and_a_reading_that_panics_ends_as_a_failure() {
        assert_eq!(drain(follow("00000000-0000-0000-0000-000000000000")).await, [r#"{"error":"This reply is no longer being read","status":404}"#]);
        let (stream, _) = start(&uuid::Uuid::new_v4().to_string(), "text:3", |_| async { panic!("boom") });
        assert_eq!(drain(follow(&stream.id)).await, [r#"{"error":"The answer could not be read aloud","status":503}"#], "no panic text reaches a browser");
    }

    #[tokio::test]
    async fn a_follower_that_leaves_never_stops_the_reading() {
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let (stream, _) = start(&uuid::Uuid::new_v4().to_string(), "text:4", |sink| async move {
            let _ = wait.await;
            sink.chunk(vec![3, 0], 24_000);
            Outcome::Made(Made { entry: entry(), keys: vec![] })
        });
        drop(follow(&stream.id));
        go.send(()).unwrap();
        assert!(matches!(stream.wait().await, Outcome::Made(_)));
        assert!(stream.state().followers.is_empty());
    }
}
