//! `/ws/console-host-relay`, as TS 62d8b6e2b (`server/ws/console-host-relay.ts`, `length-prefixed-frames.ts`): a blind
//! pipe between a browser and the Console Host service, for devices that cannot reach the service's own HTTPS port.
//!
//! Everything that crosses here is a sealed channel the browser and the service set up between themselves (passkey +
//! ECDH, then AES-GCM). PPM holds no key and must not try to: it does not decode, inspect or log what it carries, only
//! sizes and counts. The service acts on a relay session with the signed-in user's rights only.
//!
//! Framing: each WebSocket message becomes one record on the pipe (4-byte big-endian length + frame), and each record
//! from the pipe becomes one binary WebSocket message. The protocol has only binary, non-empty frames, so a text
//! message or an empty one ends the relay.
//!
//! One viewer at a time: a new connection takes the relay over from the previous one, which is told it was replaced.
//! Refusing the newcomer instead would lock out a phone whose old socket a tunnel kept half-open.
//!
//! The relay itself (`Relay::run`) speaks to the viewer through two channels, so it is tested without a socket; `carry`
//! joins it to the WebSocket. Writes to the viewer run in their own task: a viewer that stopped reading holds back the
//! pipe (nothing more is read from the service), never the relay's decisions, so a newer viewer still takes over.
use crate::{api, ops::console_host_service, Server};
use axum::{
    extract::{
        ws::{CloseFrame, Message, WebSocket},
        RawQuery, State,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use bytes::{Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    Arc, LazyLock, Mutex,
};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

/// Largest single frame the relay carries in either direction (TS `CONSOLE_HOST_RELAY_MAX_FRAME_BYTES`).
pub(crate) const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const LENGTH_PREFIX_BYTES: usize = 4;

/// Close codes on the browser side (TS `RELAY_CLOSE`). 4000-4999 is the application range, so a viewer can tell "the
/// service is not there" from a network drop and stop retrying.
pub(crate) mod close {
    /// A newer viewer took the relay over; this one should not reconnect on its own.
    pub const REPLACED: u16 = 4000;
    /// No service is listening on the relay pipe (not installed, stopped, or the relay is off).
    pub const SERVICE_UNAVAILABLE: u16 = 4404;
    /// The pipe exists but did not accept a connection in time (another viewer holds it).
    pub const SERVICE_BUSY: u16 = 4409;
    /// The service ended the pipe.
    pub const SERVICE_CLOSED: u16 = 4410;
    /// A frame or a buffer went over its limit.
    pub const TOO_LARGE: u16 = 1009;
    /// Not a frame the relay carries: a text message, or an empty one.
    pub const NOT_A_FRAME: u16 = 1003;
}

/// How a relay ended: the close code and reason the viewer gets. The first reason given wins.
pub(crate) type End = (u16, &'static str);

pub(crate) struct Opts {
    /// Asked at connect time, so a test can point a relay at its own pipe.
    pub pipe_path: Arc<dyn Fn() -> String + Send + Sync>,
    /// How long the service has to accept; a Windows pipe whose every instance is busy is waited on until then.
    pub connect_timeout: Duration,
    pub max_frame_bytes: usize,
    /// Bytes allowed to queue towards the service before the relay gives up on it.
    pub max_buffered_bytes: usize,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            pipe_path: Arc::new(|| console_host_service::pipes().relay),
            connect_timeout: Duration::from_millis(3_000),
            max_frame_bytes: MAX_FRAME_BYTES,
            max_buffered_bytes: 8 * 1024 * 1024,
        }
    }
}

/// What the viewer's socket delivered.
pub(crate) enum FromViewer {
    Frame(Bytes),
    Text,
    Closed,
}

pub(crate) struct Relay {
    opts: Opts,
    /// The relay currently held, and how to end it.
    active: Mutex<Option<(u64, mpsc::UnboundedSender<End>)>>,
    next_id: AtomicU64,
}

static RELAY: LazyLock<Relay> = LazyLock::new(|| Relay::new(Opts::default()));

impl Relay {
    pub(crate) fn new(opts: Opts) -> Relay {
        Relay { opts, active: Mutex::new(None), next_id: AtomicU64::new(0) }
    }

    #[cfg(all(test, unix))]
    fn has_active(&self) -> bool {
        self.active.lock().unwrap().is_some()
    }

    /// One viewer's relay, from its socket opening to its end: frames from `from_viewer` go to the service, frames from
    /// the service go to `to_viewer`. Returns how it ended, once the pipe is closed.
    pub(crate) async fn run(&self, mut from_viewer: mpsc::Receiver<FromViewer>, to_viewer: mpsc::Sender<Bytes>) -> End {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (end_tx, mut end_rx) = mpsc::unbounded_channel::<End>();
        let previous = self.active.lock().unwrap().replace((id, end_tx.clone()));
        if let Some((_, previous)) = previous {
            let _ = previous.send((close::REPLACED, "another viewer opened the relay"));
        }
        plog!(Info, "console-host-relay", "[console-host-relay] ", "opened");

        let queued = Arc::new(AtomicUsize::new(0));
        let connected = Arc::new(AtomicBool::new(false));
        let to_viewer_bytes = Arc::new(AtomicU64::new(0));
        let (records_tx, records_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let pipe = PipeSide {
            path: (self.opts.pipe_path)(),
            connect_timeout: self.opts.connect_timeout,
            max_frame_bytes: self.opts.max_frame_bytes,
            records: records_rx,
            queued: queued.clone(),
            connected: connected.clone(),
            to_viewer,
            to_viewer_bytes: to_viewer_bytes.clone(),
        };
        let pump = tokio::spawn(async move {
            let end = pipe.run().await;
            let _ = end_tx.send(end);
        });

        let mut to_service: u64 = 0;
        let end = loop {
            tokio::select! {
                biased;
                Some(end) = end_rx.recv() => break end,
                message = from_viewer.recv() => match message {
                    None | Some(FromViewer::Closed) => break (1000, "viewer closed"),
                    Some(FromViewer::Text) => break (close::NOT_A_FRAME, "text message from the viewer"),
                    Some(FromViewer::Frame(bytes)) => {
                        if bytes.is_empty() {
                            break (close::NOT_A_FRAME, "empty message from the viewer");
                        }
                        if bytes.len() > self.opts.max_frame_bytes {
                            break (close::TOO_LARGE, "frame from the viewer is over the limit");
                        }
                        let record = encode_record(&bytes);
                        to_service += bytes.len() as u64;
                        let backlog = queued.fetch_add(record.len(), Ordering::SeqCst) + record.len();
                        if backlog > self.opts.max_buffered_bytes {
                            // Input from a viewer is small; a backlog this big means the service stopped reading.
                            break (close::TOO_LARGE, if connected.load(Ordering::SeqCst) {
                                "the service is not reading"
                            } else {
                                "too much sent before the service answered"
                            });
                        }
                        let _ = records_tx.send(record);
                    }
                },
            }
        };
        pump.abort();
        let _ = pump.await;
        {
            let mut active = self.active.lock().unwrap();
            if active.as_ref().is_some_and(|(held, _)| *held == id) {
                *active = None;
            }
        }
        plog!(
            Info,
            "console-host-relay",
            "[console-host-relay] ",
            "closed ({}) after {to_service} B to the service, {} B to the viewer",
            end.1,
            to_viewer_bytes.load(Ordering::Relaxed)
        );
        end
    }
}

/// The service's half of one relay: connect, then carry records both ways until one side ends.
struct PipeSide {
    path: String,
    connect_timeout: Duration,
    max_frame_bytes: usize,
    records: mpsc::UnboundedReceiver<Vec<u8>>,
    queued: Arc<AtomicUsize>,
    connected: Arc<AtomicBool>,
    to_viewer: mpsc::Sender<Bytes>,
    to_viewer_bytes: Arc<AtomicU64>,
}

impl PipeSide {
    async fn run(mut self) -> End {
        let pipe = match tokio::time::timeout(self.connect_timeout, console_host_service::connect(&self.path)).await {
            Err(_) => return (close::SERVICE_BUSY, "the service did not accept in time"),
            Ok(Err(console_host_service::Fail::Absent)) => return (close::SERVICE_UNAVAILABLE, "the service is not listening"),
            Ok(Err(_)) => return (close::SERVICE_BUSY, "the service refused the connection"),
            Ok(Ok(pipe)) => pipe,
        };
        self.connected.store(true, Ordering::SeqCst);
        let (mut rd, mut wr) = tokio::io::split(pipe);
        let (records, queued) = (&mut self.records, &self.queued);
        // What the viewer sent before the pipe opened is queued first, so it goes out first.
        let write = async {
            while let Some(record) = records.recv().await {
                if wr.write_all(&record).await.is_err() {
                    return;
                }
                queued.fetch_sub(record.len(), Ordering::SeqCst);
            }
            // The relay is ending; it aborts this task.
            std::future::pending::<()>().await
        };
        let (to_viewer, to_viewer_bytes, max) = (&self.to_viewer, &self.to_viewer_bytes, self.max_frame_bytes);
        let read = async move {
            let mut decoder = RecordDecoder::new(max);
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = match rd.read(&mut buf).await {
                    Ok(0) => return (close::SERVICE_CLOSED, "the service closed the pipe"),
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return (close::SERVICE_CLOSED, "the service closed the pipe"),
                    Err(_) => return (close::SERVICE_CLOSED, "the service pipe failed"),
                };
                let Some(frames) = decoder.push(&buf[..n]) else {
                    return (close::TOO_LARGE, "frame from the service is over the limit");
                };
                for frame in frames {
                    if frame.is_empty() {
                        return (close::NOT_A_FRAME, "empty record from the service");
                    }
                    let len = frame.len() as u64;
                    // Waits while the viewer is behind: the pipe is not read meanwhile.
                    if to_viewer.send(frame).await.is_err() {
                        return (1000, "viewer closed");
                    }
                    to_viewer_bytes.fetch_add(len, Ordering::Relaxed);
                }
            }
        };
        tokio::select! {
            end = read => end,
            () = write => (close::SERVICE_CLOSED, "the service pipe failed"),
        }
    }
}

/// One frame as it goes onto the pipe: length prefix, then the bytes.
fn encode_record(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(LENGTH_PREFIX_BYTES + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Reassembles records from pipe reads, which split and join them at arbitrary points (TS `LengthPrefixedFrameDecoder`).
struct RecordDecoder {
    buf: BytesMut,
    /// Length of the frame being collected, once its prefix has arrived.
    pending: Option<usize>,
    max_frame_bytes: usize,
}

impl RecordDecoder {
    fn new(max_frame_bytes: usize) -> RecordDecoder {
        RecordDecoder { buf: BytesMut::new(), pending: None, max_frame_bytes }
    }

    /// Feeds one read; the frames it completed, or `None` for a prefix over the limit (and no frame from this read).
    fn push(&mut self, chunk: &[u8]) -> Option<Vec<Bytes>> {
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();
        loop {
            let len = match self.pending {
                Some(len) => len,
                None => {
                    if self.buf.len() < LENGTH_PREFIX_BYTES {
                        break;
                    }
                    let head = self.buf.split_to(LENGTH_PREFIX_BYTES);
                    let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
                    if len > self.max_frame_bytes {
                        return None;
                    }
                    self.pending = Some(len);
                    len
                }
            };
            if self.buf.len() < len {
                break;
            }
            frames.push(self.buf.split_to(len).freeze());
            self.pending = None;
        }
        Some(frames)
    }
}

/// TS `relayUpgradeRefusal`, in its order. Independent of the general `/ws/` token check, which lets everything through
/// when PPM authentication is off: a channel that reaches the desktop service must never inherit that.
fn upgrade_refusal(supported: bool, auth_enabled: bool, token_ok: bool) -> Option<Response> {
    if !supported {
        return Some((StatusCode::NOT_FOUND, "Not Found").into_response());
    }
    if !auth_enabled {
        return Some(
            (StatusCode::FORBIDDEN, "Forbidden: the Console Host relay requires PPM authentication to be enabled").into_response(),
        );
    }
    if !token_ok {
        return Some((StatusCode::UNAUTHORIZED, "Unauthorized").into_response());
    }
    None
}

pub async fn ws_upgrade(State(s): State<Server>, RawQuery(raw): RawQuery, ws: api::MaybeUpgrade) -> Response {
    let auth_enabled = match api::db(s.clone(), |c| Ok(api::auth_enabled_in(c))).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let token_ok = s.token.is(api::first_token(raw.as_deref()).as_deref());
    if let Some(refusal) = upgrade_refusal(console_host_service::pipes().supported, auth_enabled, token_ok) {
        plog!(Warn, "ws", "[WARN] ", "Refused /ws/console-host-relay: {}", refusal.status().as_u16());
        return refusal;
    }
    let ws = match api::upgrade_of(ws) {
        Ok(w) => w,
        Err(r) => return r,
    };
    // Bun's default `maxPayloadLength`; the relay's own limit (4 MiB) is checked on each frame.
    ws.max_message_size(16 * 1024 * 1024).max_frame_size(16 * 1024 * 1024).on_upgrade(|socket| carry(socket, &RELAY))
}

/// Joins one viewer's WebSocket to a relay.
async fn carry(socket: WebSocket, relay: &'static Relay) {
    let (mut sink, mut stream) = socket.split();
    let (from_viewer_tx, from_viewer_rx) = mpsc::channel::<FromViewer>(64);
    let (to_viewer_tx, mut to_viewer_rx) = mpsc::channel::<Bytes>(8);
    let (close_tx, mut close_rx) = oneshot::channel::<End>();
    let reader = tokio::spawn(async move {
        while let Some(message) = stream.next().await {
            let message = match message {
                Ok(Message::Binary(bytes)) => FromViewer::Frame(bytes),
                Ok(Message::Text(_)) => FromViewer::Text,
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => continue,
            };
            if from_viewer_tx.send(message).await.is_err() {
                return;
            }
        }
        let _ = from_viewer_tx.send(FromViewer::Closed).await;
    });
    let writer = tokio::spawn(async move {
        let mut frames_open = true;
        loop {
            tokio::select! {
                biased;
                end = &mut close_rx => {
                    if let Ok((code, reason)) = end {
                        let _ = sink.send(Message::Close(Some(CloseFrame { code, reason: reason.into() }))).await;
                    }
                    let _ = sink.close().await;
                    return;
                }
                frame = to_viewer_rx.recv(), if frames_open => match frame {
                    // A failed send means the socket is gone; the reader reports it.
                    Some(frame) => { let _ = sink.send(Message::Binary(frame)).await; }
                    None => frames_open = false,
                },
            }
        }
    });
    let end = relay.run(from_viewer_rx, to_viewer_tx).await;
    let _ = close_tx.send(end);
    reader.abort();
    // A viewer that stopped reading cannot hold the close back for long.
    let writer_abort = writer.abort_handle();
    if tokio::time::timeout(Duration::from_secs(5), writer).await.is_err() {
        writer_abort.abort();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::net::{UnixListener, UnixStream};

    /// The relay records from the protocol's shared test vectors (`vectors/relay.json` beside the service's PROTOCOL.md),
    /// as TS's relay test copies them.
    const VECTORS: [(&str, &str); 2] = [
        (
            "017b2274223a2268656c6c6f222c2276223a312c2270617468223a2272656c6179222c22636c69656e74457068223a224141227d",
            "00000034017b2274223a2268656c6c6f222c2276223a312c2270617468223a2272656c6179222c22636c69656e74457068223a224141227d",
        ),
        ("10", "0000000110"),
    ];

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn noise(n: usize, seed: u32) -> Vec<u8> {
        let mut x = seed.wrapping_mul(2_654_435_761).max(1);
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect()
    }

    struct Service {
        _dir: tempfile::TempDir,
        path: String,
        listener: UnixListener,
    }

    fn service() -> Service {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("relay.sock").to_string_lossy().into_owned();
        let listener = UnixListener::bind(&path).unwrap();
        Service { _dir: dir, path, listener }
    }

    fn relay(path: &str, max_frame_bytes: usize, max_buffered_bytes: usize) -> Arc<Relay> {
        let path = path.to_owned();
        Arc::new(Relay::new(Opts {
            pipe_path: Arc::new(move || path.clone()),
            connect_timeout: Duration::from_secs(2),
            max_frame_bytes,
            max_buffered_bytes,
        }))
    }

    struct Viewer {
        send: mpsc::Sender<FromViewer>,
        got: mpsc::Receiver<Bytes>,
        end: tokio::task::JoinHandle<End>,
    }

    fn open(relay: &Arc<Relay>) -> Viewer {
        let (send, from_viewer) = mpsc::channel(64);
        let (to_viewer, got) = mpsc::channel(8);
        let relay = relay.clone();
        let end = tokio::spawn(async move { relay.run(from_viewer, to_viewer).await });
        Viewer { send, got, end }
    }

    async fn frame(v: &Viewer, bytes: &[u8]) {
        v.send.send(FromViewer::Frame(Bytes::copy_from_slice(bytes))).await.unwrap();
    }

    async fn ended(v: Viewer) -> End {
        tokio::time::timeout(Duration::from_secs(5), v.end).await.expect("the relay ended").unwrap()
    }

    async fn accept(s: &Service) -> UnixStream {
        tokio::time::timeout(Duration::from_secs(5), s.listener.accept()).await.expect("the relay connected").unwrap().0
    }

    /// Frames the service reads, decoded, until `n` have arrived.
    async fn service_frames(conn: &mut UnixStream, n: usize) -> Vec<Vec<u8>> {
        let mut decoder = RecordDecoder::new(usize::MAX >> 1);
        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        while out.len() < n {
            let read = tokio::time::timeout(Duration::from_secs(5), conn.read(&mut buf)).await.unwrap().unwrap();
            assert!(read > 0, "the pipe ended after {} frames", out.len());
            out.extend(decoder.push(&buf[..read]).unwrap().into_iter().map(|b| b.to_vec()));
        }
        out
    }

    /// Everything left on the pipe until the relay closes it.
    async fn rest_of_pipe(conn: &mut UnixStream) -> Vec<u8> {
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), conn.read_to_end(&mut rest)).await.expect("the pipe was closed").unwrap();
        rest
    }

    #[tokio::test]
    async fn bytes_from_the_viewer_reach_the_service_unchanged_one_record_per_message() {
        let s = service();
        let r = relay(&s.path, MAX_FRAME_BYTES, 8 << 20);
        let v = open(&r);
        let sent = [vec![0, 1, 2, 255], noise(70_000, 1), vec![0x10], noise(3 * 1024 * 1024, 2)];
        for f in &sent {
            frame(&v, f).await;
        }
        let mut conn = accept(&s).await;
        assert_eq!(service_frames(&mut conn, sent.len()).await, sent);
        v.send.send(FromViewer::Closed).await.unwrap();
        assert_eq!(ended(v).await, (1000, "viewer closed"));
        assert!(rest_of_pipe(&mut conn).await.is_empty());
        assert!(!r.has_active());
    }

    #[tokio::test]
    async fn records_on_the_pipe_are_exactly_the_protocols_test_vectors_both_ways() {
        let s = service();
        let r = relay(&s.path, MAX_FRAME_BYTES, 8 << 20);
        let mut v = open(&r);
        let mut conn = accept(&s).await;
        for (f, _) in VECTORS {
            frame(&v, &unhex(f)).await;
        }
        let want: Vec<u8> = VECTORS.iter().flat_map(|(_, rec)| unhex(rec)).collect();
        let mut raw = vec![0u8; want.len()];
        tokio::time::timeout(Duration::from_secs(5), conn.read_exact(&mut raw)).await.unwrap().unwrap();
        assert_eq!(raw, want);
        conn.write_all(&want).await.unwrap();
        for (f, _) in VECTORS {
            assert_eq!(v.got.recv().await.unwrap().to_vec(), unhex(f));
        }
        assert_eq!(MAX_FRAME_BYTES, 4_194_304, "the protocol's maxRecord");
    }

    #[tokio::test]
    async fn a_text_or_an_empty_message_ends_the_relay_without_reaching_the_service() {
        for (msg, reason) in [(FromViewer::Text, "text message from the viewer"), (FromViewer::Frame(Bytes::new()), "empty message from the viewer")] {
            let s = service();
            let r = relay(&s.path, MAX_FRAME_BYTES, 8 << 20);
            let v = open(&r);
            let mut conn = accept(&s).await;
            v.send.send(msg).await.unwrap();
            assert_eq!(ended(v).await, (close::NOT_A_FRAME, reason));
            assert!(rest_of_pipe(&mut conn).await.is_empty());
        }
    }

    #[tokio::test]
    async fn an_empty_record_from_the_service_ends_the_relay() {
        let s = service();
        let r = relay(&s.path, MAX_FRAME_BYTES, 8 << 20);
        let mut v = open(&r);
        let mut conn = accept(&s).await;
        conn.write_all(&[0, 0, 0, 0]).await.unwrap();
        assert!(v.got.recv().await.is_none());
        assert_eq!(ended(v).await, (close::NOT_A_FRAME, "empty record from the service"));
    }

    #[tokio::test]
    async fn frames_from_the_service_reach_the_viewer_unchanged_however_the_pipe_splits_them() {
        let s = service();
        let r = relay(&s.path, MAX_FRAME_BYTES, 8 << 20);
        let mut v = open(&r);
        let mut conn = accept(&s).await;
        let out = [noise(10, 3), noise(200_000, 4), vec![0x11], noise(5, 5)];
        let stream: Vec<u8> = out.iter().flat_map(|f| encode_record(f)).collect();
        let writer = tokio::spawn(async move {
            for piece in stream.chunks(7_777) {
                conn.write_all(piece).await.unwrap();
                conn.flush().await.unwrap();
            }
            conn
        });
        for f in &out {
            assert_eq!(&v.got.recv().await.unwrap()[..], &f[..]);
        }
        drop(writer.await.unwrap());
    }

    #[tokio::test]
    async fn what_the_viewer_sends_before_the_pipe_opens_is_delivered_first_in_order() {
        let s = service();
        let r = relay(&s.path, MAX_FRAME_BYTES, 8 << 20);
        let v = open(&r);
        frame(&v, &[1]).await;
        frame(&v, &[2]).await;
        let mut conn = accept(&s).await;
        frame(&v, &[3]).await;
        assert_eq!(service_frames(&mut conn, 3).await, vec![vec![1], vec![2], vec![3]]);
    }

    #[tokio::test]
    async fn a_frame_from_the_viewer_over_the_limit_closes_the_relay_and_the_pipe() {
        let s = service();
        let r = relay(&s.path, 1024, 8 << 20);
        let v = open(&r);
        let mut conn = accept(&s).await;
        frame(&v, &[7; 1025]).await;
        assert_eq!(ended(v).await, (close::TOO_LARGE, "frame from the viewer is over the limit"));
        assert!(rest_of_pipe(&mut conn).await.is_empty());
    }

    #[tokio::test]
    async fn a_length_prefix_from_the_service_over_the_limit_closes_the_relay() {
        let s = service();
        let r = relay(&s.path, 1024, 8 << 20);
        let mut v = open(&r);
        let mut conn = accept(&s).await;
        // A good frame in the same read is not handed out either, as TS's decoder throws for the whole read.
        let mut bytes = encode_record(&[1]);
        bytes.extend_from_slice(&1025u32.to_be_bytes());
        conn.write_all(&bytes).await.unwrap();
        assert!(v.got.recv().await.is_none());
        assert_eq!(ended(v).await, (close::TOO_LARGE, "frame from the service is over the limit"));
    }

    #[tokio::test]
    async fn no_service_listening_closes_with_service_unavailable_and_a_dead_name_with_busy() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none.sock").to_string_lossy().into_owned();
        assert_eq!(ended(open(&relay(&missing, MAX_FRAME_BYTES, 8 << 20))).await, (close::SERVICE_UNAVAILABLE, "the service is not listening"));
        // A name nobody listens on any more: Bun's ECONNREFUSED.
        let stale = dir.path().join("stale.sock").to_string_lossy().into_owned();
        drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
        assert_eq!(ended(open(&relay(&stale, MAX_FRAME_BYTES, 8 << 20))).await, (close::SERVICE_BUSY, "the service refused the connection"));
    }

    #[tokio::test]
    async fn the_service_closing_the_pipe_closes_the_viewer() {
        let s = service();
        let r = relay(&s.path, MAX_FRAME_BYTES, 8 << 20);
        let v = open(&r);
        drop(accept(&s).await);
        assert_eq!(ended(v).await, (close::SERVICE_CLOSED, "the service closed the pipe"));
        assert!(!r.has_active());
    }

    #[tokio::test]
    async fn the_viewer_closing_its_socket_closes_the_pipe() {
        let s = service();
        let r = relay(&s.path, MAX_FRAME_BYTES, 8 << 20);
        let v = open(&r);
        let mut conn = accept(&s).await;
        drop(v.send);
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), v.end).await.unwrap().unwrap(), (1000, "viewer closed"));
        assert!(rest_of_pipe(&mut conn).await.is_empty());
        assert!(!r.has_active());
    }

    #[tokio::test]
    async fn a_second_viewer_takes_the_relay_over_and_the_first_is_told_it_was_replaced() {
        let s = service();
        let r = relay(&s.path, MAX_FRAME_BYTES, 8 << 20);
        let first = open(&r);
        let mut first_pipe = accept(&s).await;
        let second = open(&r);
        assert_eq!(ended(first).await, (close::REPLACED, "another viewer opened the relay"));
        assert!(rest_of_pipe(&mut first_pipe).await.is_empty());
        let mut second_pipe = accept(&s).await;
        frame(&second, &[9]).await;
        assert_eq!(service_frames(&mut second_pipe, 1).await, vec![vec![9]]);
        assert!(r.has_active());
    }

    #[tokio::test]
    async fn a_service_that_sends_faster_than_the_viewer_reads_is_held_back_not_dropped() {
        let s = service();
        let r = relay(&s.path, MAX_FRAME_BYTES, 256 * 1024);
        let mut v = open(&r);
        let mut conn = accept(&s).await;
        let record = encode_record(&noise(64 * 1024, 6));
        let writer = tokio::spawn(async move {
            for _ in 0..200 {
                conn.write_all(&record).await.unwrap();
            }
            conn
        });
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_micros(200)).await;
            assert_eq!(v.got.recv().await.unwrap().len(), 64 * 1024);
        }
        drop(writer.await.unwrap());
    }

    #[tokio::test]
    async fn a_service_that_stops_reading_is_given_up_on() {
        let s = service();
        let r = relay(&s.path, MAX_FRAME_BYTES, 256 * 1024);
        let v = open(&r);
        let _conn = accept(&s).await; // never read
        let big = noise(64 * 1024, 7);
        for _ in 0..64 {
            if v.end.is_finished() || v.send.send(FromViewer::Frame(Bytes::copy_from_slice(&big))).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(ended(v).await, (close::TOO_LARGE, "the service is not reading"));
    }

    #[test]
    fn the_upgrade_is_refused_in_tss_order() {
        let status = |r: Option<Response>| r.map(|r| r.status().as_u16());
        assert_eq!(status(upgrade_refusal(false, false, false)), Some(404));
        assert_eq!(status(upgrade_refusal(true, false, true)), Some(403));
        assert_eq!(status(upgrade_refusal(true, true, false)), Some(401));
        assert_eq!(status(upgrade_refusal(true, true, true)), None);
        // The token check itself: none, a wrong one, an empty one against an empty configured token.
        assert!(!api::tokens_equal(None, "t0k"));
        assert!(!api::tokens_equal(Some("nope"), "t0k"));
        assert!(!api::tokens_equal(Some(""), ""));
        assert!(api::tokens_equal(Some("t0k"), "t0k"));
    }

    #[test]
    fn the_relay_never_reads_what_it_carries() {
        let src = include_str!("console_host_relay.rs");
        let code = &src[..src.find("#[cfg(all(test, unix))]").unwrap()];
        for forbidden in ["serde_json", "from_utf8", "String::from_utf"] {
            assert!(!code.contains(forbidden), "{forbidden} in the relay");
        }
    }
}
