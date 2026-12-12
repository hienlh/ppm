//! Replies being read aloud right now, piece by piece (TS `voice-reply/voice-reply-stream.ts`), so the first sentence
//! plays while the rest is still being made. One stream per answer: Listen pressed while Auto-listen already reads that
//! answer, a second device, or a tab that opened late all follow the same stream instead of making a second reply. A
//! follower that joins late gets every piece read so far, then the rest. Memory only: a finished stream is kept for
//! [`KEEP_DONE`] for anyone still catching up, then dropped; by then the reply is a stored file found by its keys.
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;

pub const KEEP_DONE: Duration = Duration::from_secs(120);

/// One event of a stream, as its followers get it.
#[derive(Clone, Debug)]
pub enum StreamEvent {
    Chunk { pcm: Arc<Vec<u8>>, sample_rate: u32 },
    Done { entry: Value, keys: Vec<String> },
    Error { status: u16, message: String },
}

impl StreamEvent {
    fn is_end(&self) -> bool {
        !matches!(self, StreamEvent::Chunk { .. })
    }
}

struct Job {
    pieces: Vec<StreamEvent>,
    end: Option<StreamEvent>,
    tx: broadcast::Sender<StreamEvent>,
}

#[derive(Default)]
struct Registry {
    by_id: HashMap<String, Arc<Mutex<Job>>>,
    by_answer: HashMap<(String, String), String>,
}

static STREAMS: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);

/// What `make` hands back: the stored reply, or why there is none.
pub enum Made {
    Reply { entry: Value, keys: Vec<String> },
    Failed { status: u16, message: String },
}

/// The publisher a `make` task feeds.
#[derive(Clone)]
pub struct Publisher(Arc<Mutex<Job>>);

impl Publisher {
    pub fn chunk(&self, pcm: Vec<u8>, sample_rate: u32) {
        let e = StreamEvent::Chunk { pcm: Arc::new(pcm), sample_rate };
        let mut job = self.0.lock().unwrap();
        job.pieces.push(e.clone());
        let _ = job.tx.send(e);
    }
}

/// The stream reading this session's answer: the one already running (`is_new` false), or a new one whose `make`
/// runs on its own task. `make` gets the publisher for its pieces and resolves with the stored reply.
pub fn start<F, Fut>(session: &str, text_key: &str, make: F) -> (String, bool)
where
    F: FnOnce(Publisher) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Made> + Send + 'static,
{
    let answer = (session.to_owned(), text_key.to_owned());
    let mut reg = STREAMS.lock().unwrap();
    if let Some(id) = reg.by_answer.get(&answer) {
        return (id.clone(), false);
    }
    let id = uuid::Uuid::new_v4().to_string();
    let job = Arc::new(Mutex::new(Job { pieces: Vec::new(), end: None, tx: broadcast::channel(1024).0 }));
    reg.by_id.insert(id.clone(), job.clone());
    reg.by_answer.insert(answer.clone(), id.clone());
    drop(reg);
    let publisher = Publisher(job.clone());
    let stream_id = id.clone();
    tokio::spawn(async move {
        let end = match make(publisher).await {
            Made::Reply { entry, keys } => StreamEvent::Done { entry, keys },
            Made::Failed { status, message } => StreamEvent::Error { status, message },
        };
        {
            let mut j = job.lock().unwrap();
            j.end = Some(end.clone());
            let _ = j.tx.send(end);
        }
        STREAMS.lock().unwrap().by_answer.remove(&answer);
        tokio::time::sleep(KEEP_DONE).await;
        STREAMS.lock().unwrap().by_id.remove(&stream_id);
    });
    (id, true)
}

/// Follows a stream: every piece read so far, then a receiver for the rest (`None` once it has ended). An unknown id
/// is a 404 error event.
pub fn follow(id: &str) -> (Vec<StreamEvent>, Option<broadcast::Receiver<StreamEvent>>) {
    let Some(job) = STREAMS.lock().unwrap().by_id.get(id).cloned() else {
        return (vec![StreamEvent::Error { status: 404, message: "This reply is no longer being read".into() }], None);
    };
    let job = job.lock().unwrap();
    let mut so_far = job.pieces.clone();
    match &job.end {
        Some(end) => {
            so_far.push(end.clone());
            (so_far, None)
        }
        // Subscribed under the same lock the publisher takes: nothing falls between the copy and the receiver.
        None => (so_far, Some(job.tx.subscribe())),
    }
}

/// Whether an event ends its stream.
pub fn ends(e: &StreamEvent) -> bool {
    e.is_end()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn one_stream_per_answer_and_a_late_follower_gets_every_piece() {
        let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
        let (id, new) = start("s", "text:1", |p| async move {
            p.chunk(vec![1, 2], 44100);
            let _ = gate_rx.await;
            p.chunk(vec![3], 44100);
            Made::Reply { entry: json!({"path": "x"}), keys: vec!["text:1".into()] }
        });
        assert!(new);
        tokio::task::yield_now().await;
        let (again, new) = start("s", "text:1", |_| async { Made::Failed { status: 503, message: "no".into() } });
        assert_eq!((again.as_str(), new), (id.as_str(), false));
        let (so_far, rx) = follow(&id);
        assert_eq!(so_far.len(), 1);
        let mut rx = rx.unwrap();
        gate_tx.send(()).unwrap();
        assert!(matches!(rx.recv().await.unwrap(), StreamEvent::Chunk { .. }));
        assert!(matches!(rx.recv().await.unwrap(), StreamEvent::Done { .. }));
        let (late, rx) = follow(&id);
        assert_eq!(late.len(), 3);
        assert!(rx.is_none() && ends(late.last().unwrap()));
        assert!(matches!(follow("nope").0[0], StreamEvent::Error { status: 404, .. }));
    }
}
