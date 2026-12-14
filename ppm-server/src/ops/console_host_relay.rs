//! `/ws/console-host-relay` (`src/server/ws/console-host-relay.ts`): a blind pipe between a browser and
//! the Console Host service, for devices that cannot reach the service's own HTTPS port over Tailscale.
//!
//! Everything that crosses here is a sealed channel the browser and the service set up between
//! themselves (passkey + ECDH, then AES-GCM). PPM holds no key and must not try to: it does not decode,
//! inspect or log what it carries, only sizes and counts. The service decides what a relay session may
//! do (since 02/12/2026 the relay has the direct path's rights: UAC, the lock and sign-in screens,
//! Ctrl+Alt+Del), not PPM.
//!
//! Framing: each WebSocket message becomes one record on the pipe (4-byte big-endian length + frame),
//! and each record from the pipe becomes one binary WebSocket message. The protocol has only binary,
//! non-empty frames, so a text message or an empty one ends the relay.
//!
//! One viewer at a time: a new connection takes the relay over from the previous one. Refusing the
//! newcomer instead would lock out a phone whose old socket a tunnel kept half-open after the network
//! dropped (a tunnel does not pass disconnects on), until the idle timeout.
use super::console_host_pipe::{connect, encode_frame, pipes, ConnectError, FrameDecoder, Pipes};
use crate::{api, Server};
use axum::{
    extract::{
        ws::{CloseFrame, Message, WebSocket},
        RawQuery, State,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

/// Largest single frame the relay carries in either direction (`CONSOLE_HOST_RELAY_MAX_FRAME_BYTES`).
pub(crate) const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Close codes the browser sees (`RELAY_CLOSE`): 4000-4999 is the application range, so a viewer can
/// tell "the service is not there" from a network drop (1006) and stop retrying.
pub(crate) mod close {
    pub const REPLACED: u16 = 4000;
    pub const SERVICE_UNAVAILABLE: u16 = 4404;
    pub const SERVICE_BUSY: u16 = 4409;
    pub const SERVICE_CLOSED: u16 = 4410;
    pub const TOO_LARGE: u16 = 1009;
    pub const NOT_A_FRAME: u16 = 1003;
    pub const REFUSED: u16 = 1008;
    pub const NORMAL: u16 = 1000;
}

#[derive(Debug, Clone)]
pub(crate) struct RelayOptions {
    pub pipes: Pipes,
    /// How long to wait for the service to accept, busy pipe included (the reference's 3 s).
    pub connect_timeout: Duration,
    pub max_frame_bytes: usize,
    /// Bytes allowed to queue towards either side before the relay pushes back or gives up.
    pub max_buffered_bytes: usize,
}

impl RelayOptions {
    pub(crate) fn defaults(pipes: Pipes) -> Self {
        Self { pipes, connect_timeout: Duration::from_secs(3), max_frame_bytes: MAX_FRAME_BYTES, max_buffered_bytes: 8 * 1024 * 1024 }
    }
}

/// What the viewer side delivered.
#[derive(Debug)]
pub(crate) enum ViewerMsg {
    Binary(Vec<u8>),
    Text,
    /// Ping/pong and the like: carried by the socket itself, nothing for the service.
    Other,
}

/// The browser end of the relay. The axum socket in production, channels in tests.
pub(crate) trait Viewer: Send {
    /// The next message, or `None` once the viewer is gone.
    fn recv(&mut self) -> impl std::future::Future<Output = Option<ViewerMsg>> + Send;
    /// Sends one frame; false when the socket could not take it.
    fn send(&mut self, frame: Vec<u8>) -> impl std::future::Future<Output = bool> + Send;
    fn close(&mut self, code: u16, reason: &str) -> impl std::future::Future<Output = ()> + Send;
}

impl Viewer for WebSocket {
    async fn recv(&mut self) -> Option<ViewerMsg> {
        match WebSocket::recv(self).await? {
            Ok(Message::Binary(b)) => Some(ViewerMsg::Binary(b.to_vec())),
            Ok(Message::Text(_)) => Some(ViewerMsg::Text),
            Ok(Message::Close(_)) | Err(_) => None,
            Ok(_) => Some(ViewerMsg::Other),
        }
    }
    async fn send(&mut self, frame: Vec<u8>) -> bool {
        WebSocket::send(self, Message::Binary(frame.into())).await.is_ok()
    }
    async fn close(&mut self, code: u16, reason: &str) {
        let _ = WebSocket::send(self, Message::Close(Some(CloseFrame { code, reason: reason.to_owned().into() }))).await;
    }
}

/// The relay held right now: a new viewer ends it with `replaced`.
static ACTIVE: Mutex<Option<(u64, mpsc::UnboundedSender<(u16, String)>)>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// For tests: whether a relay is currently held.
#[cfg(all(test, unix))]
pub(crate) fn has_active() -> bool {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

fn why_not_connected(e: ConnectError) -> (u16, String) {
    match e {
        ConnectError::Absent => (close::SERVICE_UNAVAILABLE, "the service is not listening".into()),
        ConnectError::Busy => (close::SERVICE_BUSY, "the service did not accept in time".into()),
        ConnectError::Refused(_) => (close::SERVICE_BUSY, "the service refused the connection".into()),
        ConnectError::NotTheService(why) => {
            log_warn!("console-host-relay", "refused to relay: {why}");
            (close::REFUSED, "the relay pipe is not served by the Console Host service".into())
        }
    }
}

/// Runs one relay from open to close: takes the relay over, connects the pipe, carries frames both
/// ways, and closes the viewer with the first reason anything gave.
pub(crate) async fn run_relay<V: Viewer>(viewer: &mut V, opts: RelayOptions) {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (kill_tx, mut kill_rx) = mpsc::unbounded_channel::<(u16, String)>();
    {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, previous)) = active.take() {
            let _ = previous.send((close::REPLACED, "another viewer opened the relay".into()));
        }
        *active = Some((id, kill_tx.clone()));
    }
    log_info!("console-host-relay", "opened");

    let connected = Arc::new(AtomicBool::new(false));
    // Bytes queued towards the service and not yet written to the pipe.
    let to_pipe_backlog = Arc::new(AtomicUsize::new(0));
    let (to_pipe_tx, to_pipe_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    // Bytes read from the pipe and not yet taken by the viewer's socket: the pipe is not read past this.
    let viewer_budget = Arc::new(Semaphore::new(opts.max_buffered_bytes));
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<(Vec<u8>, OwnedSemaphorePermit)>();

    let pipe_task = tokio::spawn(pipe_side(
        opts.clone(),
        to_pipe_rx,
        out_tx,
        kill_tx.clone(),
        connected.clone(),
        to_pipe_backlog.clone(),
        viewer_budget.clone(),
    ));

    let mut to_service = 0usize;
    let mut to_viewer = 0usize;
    let (code, reason) = loop {
        tokio::select! {
            biased;
            k = kill_rx.recv() => break k.unwrap_or((close::SERVICE_CLOSED, "the service closed the pipe".into())),
            out = out_rx.recv() => {
                // The pipe side ended (it reports why through `kill`, which is read first).
                let Some((frame, permit)) = out else {
                    break (close::SERVICE_CLOSED, "the service closed the pipe".into());
                };
                let n = frame.len();
                // A browser that stopped reading must not hold the service pipe through takeover.
                let sent = tokio::select! {
                    biased;
                    k = kill_rx.recv() => break k.unwrap_or((close::SERVICE_CLOSED, "the service closed the pipe".into())),
                    sent = viewer.send(frame) => sent,
                };
                if !sent {
                    break (close::SERVICE_CLOSED, "viewer socket dropped a frame".into());
                }
                to_viewer += n;
                drop(permit);
            }
            msg = viewer.recv() => match msg {
                None => break (close::NORMAL, "viewer closed".into()),
                Some(ViewerMsg::Other) => {}
                Some(ViewerMsg::Text) => break (close::NOT_A_FRAME, "text message from the viewer".into()),
                Some(ViewerMsg::Binary(b)) if b.is_empty() => break (close::NOT_A_FRAME, "empty message from the viewer".into()),
                Some(ViewerMsg::Binary(b)) if b.len() > opts.max_frame_bytes => {
                    break (close::TOO_LARGE, "frame from the viewer is over the limit".into())
                }
                Some(ViewerMsg::Binary(b)) => {
                    let record = encode_frame(&b);
                    to_service += b.len();
                    let queued = to_pipe_backlog.fetch_add(record.len(), Ordering::SeqCst) + record.len();
                    if queued > opts.max_buffered_bytes {
                        break if connected.load(Ordering::SeqCst) {
                            // Input from a viewer is small; a backlog this big means the service stopped reading.
                            (close::TOO_LARGE, "the service is not reading".into())
                        } else {
                            (close::TOO_LARGE, "too much sent before the service answered".into())
                        };
                    }
                    let _ = to_pipe_tx.send(record);
                }
            },
        }
    };

    pipe_task.abort();
    let _ = pipe_task.await;
    {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if active.as_ref().is_some_and(|(held, _)| *held == id) {
            *active = None;
        }
    }
    log_info!("console-host-relay", "closed ({reason}) after {to_service} B to the service, {to_viewer} B to the viewer");
    // The peer may also be unable to receive the close frame. Drop the socket after this grace.
    let _ = tokio::time::timeout(Duration::from_secs(1), viewer.close(code, &reason)).await;
}

/// The service's end: connects, then writes what the viewer sent and reads what the service sends.
/// Whatever ends it reports through `kill`.
async fn pipe_side(
    opts: RelayOptions,
    mut to_pipe_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    out_tx: mpsc::UnboundedSender<(Vec<u8>, OwnedSemaphorePermit)>,
    kill: mpsc::UnboundedSender<(u16, String)>,
    connected: Arc<AtomicBool>,
    backlog: Arc<AtomicUsize>,
    budget: Arc<Semaphore>,
) {
    let pipe = match connect(&opts.pipes.relay, opts.pipes.check_server, opts.connect_timeout).await {
        Ok(p) => p,
        Err(e) => {
            let _ = kill.send(why_not_connected(e));
            return;
        }
    };
    connected.store(true, Ordering::SeqCst);
    let (mut reader, mut writer) = tokio::io::split(pipe);

    let writer_kill = kill.clone();
    let write = async move {
        // Frames the browser sent before the pipe was open (its first handshake message) wait in the
        // channel and go first, in order.
        while let Some(record) = to_pipe_rx.recv().await {
            let n = record.len();
            if writer.write_all(&record).await.is_err() || writer.flush().await.is_err() {
                let _ = writer_kill.send((close::SERVICE_CLOSED, "the service pipe failed".into()));
                return;
            }
            backlog.fetch_sub(n, Ordering::SeqCst);
        }
    };

    let read = async move {
        let mut decoder = FrameDecoder::new(opts.max_frame_bytes);
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let n = match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => {
                    // EOF can arrive immediately after a final protocol frame. Let queued frames
                    // reach the viewer before the priority close signal, but never wait forever
                    // for a browser that stopped reading. Takeover still interrupts immediately.
                    let _ = tokio::time::timeout(
                        Duration::from_secs(1),
                        budget.clone().acquire_many_owned(opts.max_buffered_bytes as u32),
                    ).await;
                    let _ = kill.send((close::SERVICE_CLOSED, "the service closed the pipe".into()));
                    return;
                }
                Ok(n) => n,
            };
            let frames = match decoder.push(&chunk[..n]) {
                Ok(f) => f,
                Err(_) => {
                    let _ = kill.send((close::TOO_LARGE, "frame from the service is over the limit".into()));
                    return;
                }
            };
            for frame in frames {
                if frame.is_empty() {
                    let _ = kill.send((close::NOT_A_FRAME, "empty record from the service".into()));
                    return;
                }
                // Stop reading the pipe while the browser is behind.
                let permits = frame.len().min(opts.max_buffered_bytes) as u32;
                let Ok(permit) = budget.clone().acquire_many_owned(permits).await else { return };
                if out_tx.send((frame, permit)).is_err() {
                    return;
                }
            }
            if decoder.buffered() > opts.max_frame_bytes + 4 {
                let _ = kill.send((close::TOO_LARGE, "partial frame from the service is over the limit".into()));
                return;
            }
        }
    };
    tokio::join!(write, read);
}

/// The upgrade check, independent of the general `/ws/` token check: that one lets everything through
/// when PPM authentication is off, and a channel that reaches the desktop service must never inherit
/// that (`relayUpgradeRefusal`). `None` upgrades.
pub(crate) fn upgrade_refusal(supported: bool, auth_enabled: bool, token_ok: bool) -> Option<(StatusCode, &'static str)> {
    if !supported {
        return Some((StatusCode::NOT_FOUND, "Not Found"));
    }
    if !auth_enabled {
        return Some((StatusCode::FORBIDDEN, "Forbidden: the Console Host relay requires PPM authentication to be enabled"));
    }
    if !token_ok {
        return Some((StatusCode::UNAUTHORIZED, "Unauthorized"));
    }
    None
}

pub async fn ws_upgrade(State(s): State<Server>, RawQuery(raw): RawQuery, ws: api::MaybeUpgrade) -> Response {
    let pipes = pipes();
    let auth_enabled = match api::db(s.clone(), |db| Ok(api::auth_enabled_in(db))).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let token_ok = s.token.is(api::first_token(raw.as_deref()).as_deref());
    if let Some((status, text)) = upgrade_refusal(pipes.supported, auth_enabled, token_ok) {
        return (status, text).into_response();
    }
    let ws = match api::upgrade_of(ws) {
        Ok(w) => w,
        Err(r) => return r,
    };
    // A frame of up to 4 MiB plus its WebSocket framing.
    ws.max_message_size(MAX_FRAME_BYTES + 64)
        .max_frame_size(MAX_FRAME_BYTES + 64)
        .on_upgrade(move |mut socket| async move { run_relay(&mut socket, RelayOptions::defaults(pipes)).await })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::ops::console_host_pipe::{pipes_for, tests::hex};
    use tokio::net::{UnixListener, UnixStream};

    /// The relay holds a process-wide "active" slot, so these tests run one at a time.
    static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct ChanViewer {
        rx: mpsc::UnboundedReceiver<ViewerMsg>,
        tx: mpsc::UnboundedSender<Vec<u8>>,
        closed: Arc<Mutex<Option<(u16, String)>>>,
        /// How long each send takes: a slow browser.
        send_delay: Duration,
    }

    impl Viewer for ChanViewer {
        async fn recv(&mut self) -> Option<ViewerMsg> {
            self.rx.recv().await
        }
        async fn send(&mut self, frame: Vec<u8>) -> bool {
            if !self.send_delay.is_zero() {
                tokio::time::sleep(self.send_delay).await;
            }
            self.tx.send(frame).is_ok()
        }
        async fn close(&mut self, code: u16, reason: &str) {
            *self.closed.lock().unwrap() = Some((code, reason.to_owned()));
        }
    }

    struct Harness {
        to_relay: mpsc::UnboundedSender<ViewerMsg>,
        from_relay: mpsc::UnboundedReceiver<Vec<u8>>,
        closed: Arc<Mutex<Option<(u16, String)>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Harness {
        async fn closed_with(&mut self) -> (u16, String) {
            tokio::time::timeout(Duration::from_secs(5), &mut self.task).await.expect("relay ended").unwrap();
            self.closed.lock().unwrap().clone().expect("closed")
        }
        /// The viewer goes away (its socket closes).
        fn hang_up(&mut self) {
            self.to_relay = mpsc::unbounded_channel().0;
        }
        fn send(&self, b: &[u8]) {
            self.to_relay.send(ViewerMsg::Binary(b.to_vec())).unwrap();
        }
        async fn next(&mut self) -> Vec<u8> {
            tokio::time::timeout(Duration::from_secs(5), self.from_relay.recv()).await.expect("a frame").expect("open")
        }
    }

    fn start(opts: RelayOptions, send_delay: Duration) -> Harness {
        let (to_relay, rx) = mpsc::unbounded_channel();
        let (tx, from_relay) = mpsc::unbounded_channel();
        let closed = Arc::new(Mutex::new(None));
        let mut viewer = ChanViewer { rx, tx, closed: closed.clone(), send_delay };
        let task = tokio::spawn(async move { run_relay(&mut viewer, opts).await });
        Harness { to_relay, from_relay, closed, task }
    }

    struct Service {
        _dir: tempfile::TempDir,
        listener: UnixListener,
        opts: RelayOptions,
    }

    fn service() -> Service {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("ch").to_string_lossy().into_owned();
        let listener = UnixListener::bind(format!("{prefix}-relay")).unwrap();
        let mut opts = RelayOptions::defaults(pipes_for(Some(&prefix), false, true));
        opts.max_buffered_bytes = 256 * 1024;
        Service { _dir: dir, listener, opts }
    }

    async fn accept(s: &Service) -> UnixStream {
        tokio::time::timeout(Duration::from_secs(5), s.listener.accept()).await.expect("accepted").unwrap().0
    }

    async fn read_exact(sock: &mut UnixStream, n: usize) -> Vec<u8> {
        let mut buf = vec![0u8; n];
        tokio::time::timeout(Duration::from_secs(5), sock.read_exact(&mut buf)).await.expect("read").unwrap();
        buf
    }

    #[tokio::test]
    async fn bytes_from_the_viewer_reach_the_service_unchanged_one_record_per_message() {
        let _g = SERIAL.lock().await;
        let svc = service();
        let mut h = start(svc.opts.clone(), Duration::ZERO);
        let mut pipe = accept(&svc).await;
        let frame = hex("017b2274223a2268656c6c6f222c2276223a312c2270617468223a2272656c6179222c22636c69656e74457068223a224141227d");
        h.send(&frame);
        h.send(&[0x10]);
        assert_eq!(read_exact(&mut pipe, 4 + frame.len()).await, hex("00000034017b2274223a2268656c6c6f222c2276223a312c2270617468223a2272656c6179222c22636c69656e74457068223a224141227d"));
        assert_eq!(read_exact(&mut pipe, 5).await, hex("0000000110"));
        h.hang_up();
        assert_eq!(h.closed_with().await, (1000, "viewer closed".into()));
    }

    #[tokio::test]
    async fn frames_from_the_service_reach_the_viewer_unchanged_however_the_pipe_splits_them() {
        let _g = SERIAL.lock().await;
        let svc = service();
        let mut h = start(svc.opts.clone(), Duration::ZERO);
        let mut pipe = accept(&svc).await;
        let mut stream = encode_frame(b"first");
        stream.extend(encode_frame(&[9u8; 70_000]));
        for part in stream.chunks(3) {
            pipe.write_all(part).await.unwrap();
        }
        assert_eq!(h.next().await, b"first");
        assert_eq!(h.next().await, vec![9u8; 70_000]);
        drop(pipe);
        assert_eq!(h.closed_with().await, (4410, "the service closed the pipe".into()));
    }

    #[tokio::test]
    async fn what_the_viewer_sends_before_the_pipe_opens_is_delivered_first_in_order() {
        let _g = SERIAL.lock().await;
        let svc = service();
        let h = start(svc.opts.clone(), Duration::ZERO);
        h.send(b"a");
        h.send(b"bc");
        let mut pipe = accept(&svc).await;
        h.send(b"d");
        let mut want = encode_frame(b"a");
        want.extend(encode_frame(b"bc"));
        want.extend(encode_frame(b"d"));
        assert_eq!(read_exact(&mut pipe, want.len()).await, want);
    }

    #[tokio::test]
    async fn a_text_or_empty_message_ends_the_relay_rather_than_reaching_the_service() {
        let _g = SERIAL.lock().await;
        let svc = service();
        let mut h = start(svc.opts.clone(), Duration::ZERO);
        let mut pipe = accept(&svc).await;
        h.to_relay.send(ViewerMsg::Text).unwrap();
        assert_eq!(h.closed_with().await, (1003, "text message from the viewer".into()));
        let mut rest = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(2), pipe.read_to_end(&mut rest)).await;
        assert!(rest.is_empty(), "nothing reached the service");

        let mut h = start(svc.opts.clone(), Duration::ZERO);
        let _pipe = accept(&svc).await;
        h.send(&[]);
        assert_eq!(h.closed_with().await, (1003, "empty message from the viewer".into()));
    }

    #[tokio::test]
    async fn an_empty_or_oversized_record_from_the_service_ends_the_relay() {
        let _g = SERIAL.lock().await;
        let svc = service();
        let mut h = start(svc.opts.clone(), Duration::ZERO);
        let mut pipe = accept(&svc).await;
        pipe.write_all(&0u32.to_be_bytes()).await.unwrap();
        assert_eq!(h.closed_with().await, (1003, "empty record from the service".into()));

        let mut h = start(svc.opts.clone(), Duration::ZERO);
        let mut pipe = accept(&svc).await;
        pipe.write_all(&((MAX_FRAME_BYTES + 1) as u32).to_be_bytes()).await.unwrap();
        assert_eq!(h.closed_with().await, (1009, "frame from the service is over the limit".into()));
    }

    #[tokio::test]
    async fn a_frame_from_the_viewer_over_the_limit_closes_the_relay_and_the_pipe() {
        let _g = SERIAL.lock().await;
        let svc = service();
        let mut opts = svc.opts.clone();
        opts.max_frame_bytes = 1024;
        let mut h = start(opts, Duration::ZERO);
        let mut pipe = accept(&svc).await;
        h.send(&[1u8; 1025]);
        assert_eq!(h.closed_with().await, (1009, "frame from the viewer is over the limit".into()));
        let mut rest = Vec::new();
        let r = tokio::time::timeout(Duration::from_secs(2), pipe.read_to_end(&mut rest)).await;
        assert!(r.is_ok() && rest.is_empty(), "the pipe was closed and carried nothing");
    }

    #[tokio::test]
    async fn no_service_listening_closes_with_service_unavailable() {
        let _g = SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let opts = RelayOptions::defaults(pipes_for(Some(&dir.path().join("none").to_string_lossy()), false, true));
        let mut h = start(opts, Duration::ZERO);
        assert_eq!(h.closed_with().await, (4404, "the service is not listening".into()));
        assert!(!has_active());
    }

    #[tokio::test]
    async fn a_second_viewer_takes_the_relay_over_and_the_first_is_told_it_was_replaced() {
        let _g = SERIAL.lock().await;
        let svc = service();
        let mut first = start(svc.opts.clone(), Duration::ZERO);
        let _p1 = accept(&svc).await;
        let second = start(svc.opts.clone(), Duration::ZERO);
        let mut p2 = accept(&svc).await;
        assert_eq!(first.closed_with().await, (4000, "another viewer opened the relay".into()));
        second.send(b"x");
        assert_eq!(read_exact(&mut p2, 5).await, encode_frame(b"x"));
        assert!(has_active());
        let mut second = second;
        second.hang_up();
    }

    #[tokio::test]
    async fn a_final_service_frame_is_delivered_before_pipe_eof_closes_the_viewer() {
        let _g = SERIAL.lock().await;
        let svc = service();
        let mut h = start(svc.opts.clone(), Duration::from_millis(20));
        let mut pipe = accept(&svc).await;
        pipe.write_all(&encode_frame(b"final protocol frame")).await.unwrap();
        drop(pipe);
        assert_eq!(h.next().await, b"final protocol frame");
        assert_eq!(h.closed_with().await.0, close::SERVICE_CLOSED);
    }

    #[tokio::test]
    async fn takeover_and_service_close_interrupt_a_blocked_viewer_send() {
        struct BlockedViewer {
            entered: Arc<tokio::sync::Notify>,
            closed: Arc<Mutex<Option<u16>>>,
        }
        impl Viewer for BlockedViewer {
            async fn recv(&mut self) -> Option<ViewerMsg> { std::future::pending().await }
            async fn send(&mut self, _: Vec<u8>) -> bool {
                self.entered.notify_one();
                std::future::pending().await
            }
            async fn close(&mut self, code: u16, _: &str) {
                *self.closed.lock().unwrap() = Some(code);
                // Even an unresponsive close must eventually release the socket.
                std::future::pending().await
            }
        }
        let _g = SERIAL.lock().await;
        for takeover in [true, false] {
            let svc = service();
            let entered = Arc::new(tokio::sync::Notify::new());
            let closed = Arc::new(Mutex::new(None));
            let mut viewer = BlockedViewer { entered: entered.clone(), closed: closed.clone() };
            let opts = svc.opts.clone();
            let task = tokio::spawn(async move { run_relay(&mut viewer, opts).await });
            let mut pipe = accept(&svc).await;
            pipe.write_all(&encode_frame(b"screen")).await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), entered.notified()).await.unwrap();
            let mut replacement = if takeover {
                let h = start(svc.opts.clone(), Duration::ZERO);
                let mut next_pipe = accept(&svc).await;
                h.send(b"new viewer");
                assert_eq!(read_exact(&mut next_pipe, 14).await, encode_frame(b"new viewer"));
                let mut byte = [0];
                assert_eq!(tokio::time::timeout(Duration::from_secs(5), pipe.read(&mut byte)).await.unwrap().unwrap(), 0);
                Some((h, next_pipe))
            } else {
                drop(pipe);
                None
            };
            tokio::time::timeout(Duration::from_secs(5), task).await.expect("blocked viewer released").unwrap();
            assert_eq!(*closed.lock().unwrap(), Some(if takeover { close::REPLACED } else { close::SERVICE_CLOSED }));
            if let Some((ref mut h, _)) = replacement {
                assert!(has_active(), "old relay must not clear its replacement");
                h.hang_up();
                assert_eq!(h.closed_with().await.0, close::NORMAL);
            }
            assert!(!has_active());
        }
    }

    #[tokio::test]
    async fn a_service_faster_than_the_viewer_is_paused_not_buffered_without_end() {
        let _g = SERIAL.lock().await;
        let svc = service();
        // 256 KiB budget and a viewer that never takes a frame.
        let h = start(svc.opts.clone(), Duration::from_secs(3600));
        let mut pipe = accept(&svc).await;
        let frame = encode_frame(&[5u8; 64 * 1024]);
        let writer = tokio::spawn(async move {
            let mut written = 0usize;
            for _ in 0..200 {
                if tokio::time::timeout(Duration::from_millis(500), pipe.write_all(&frame)).await.is_err() {
                    break;
                }
                written += frame.len();
            }
            written
        });
        let written = writer.await.unwrap();
        // The relay holds at most its budget plus what the OS socket buffers; 200 frames (13 MB) never fit.
        assert!(written < 200 * (64 * 1024 + 4), "the service was paused ({written} B written)");
        h.task.abort();
    }

    #[test]
    fn the_upgrade_check() {
        assert_eq!(upgrade_refusal(false, true, true).map(|r| r.0), Some(StatusCode::NOT_FOUND));
        assert_eq!(upgrade_refusal(true, false, true).map(|r| r.0), Some(StatusCode::FORBIDDEN));
        assert_eq!(upgrade_refusal(true, true, false).map(|r| r.0), Some(StatusCode::UNAUTHORIZED));
        assert_eq!(upgrade_refusal(true, true, true), None);
        // An empty configured token never matches (`tokens_equal`).
        assert!(!crate::api::tokens_equal(Some(""), ""));
    }
}
