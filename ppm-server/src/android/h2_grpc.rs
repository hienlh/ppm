//! Minimal HTTP/2 (`h2c` prior knowledge) + RFC 7541 HPACK + gRPC + Protobuf client for
//! `android.emulation.control.EmulatorController` over loopback `127.0.0.1:<port>`.
//! Supports both unary and server-streaming RPCs, flow control (`WINDOW_UPDATE`), keepalive
//! `PING` acks, `RST_STREAM` cancellation, and per-call deadlines.
use std::{
    collections::{HashMap, VecDeque},
    net::Ipv4Addr,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{mpsc, Notify},
};

const H2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const MAX_RECEIVE_BYTES: usize = 64 * 1024 * 1024;
const INITIAL_CONN_WINDOW: u32 = 16 * 1024 * 1024;
const INITIAL_STREAM_WINDOW: u32 = 2 * 1024 * 1024;
const DEFAULT_FRAME_SIZE: usize = 16384;
const SERVICE_PREFIX: &str = "/android.emulation.control.EmulatorController/";

// HTTP/2 frame types
const FRAME_DATA: u8 = 0x0;
const FRAME_HEADERS: u8 = 0x1;
const FRAME_RST_STREAM: u8 = 0x3;
const FRAME_SETTINGS: u8 = 0x4;
const FRAME_PING: u8 = 0x6;
const FRAME_GOAWAY: u8 = 0x7;
const FRAME_WINDOW_UPDATE: u8 = 0x8;
const FRAME_CONTINUATION: u8 = 0x9;

// HTTP/2 error codes
const H2_ERR_FLOW_CONTROL: u32 = 0x3;
const H2_ERR_CANCEL: u32 = 0x8;

// Flags
const FLAG_END_STREAM: u8 = 0x1;
const FLAG_ACK: u8 = 0x1;
const FLAG_END_HEADERS: u8 = 0x4;
const FLAG_PADDED: u8 = 0x8;
const FLAG_PRIORITY: u8 = 0x20;

struct StreamSlot {
    buf: Vec<u8>,
    read_pos: usize,
    stream_window: u32,
    recv_window: i64,
    unacked_rx_bytes: u32,
    grpc_status: Option<i32>,
    grpc_message: Option<String>,
    http_status: Option<u16>,
    end_stream: bool,
    error: Option<String>,
    closed: bool,
    notify: Arc<Notify>,
}

impl StreamSlot {
    fn new(stream_window: u32) -> Self {
        Self {
            buf: Vec::new(),
            read_pos: 0,
            stream_window,
            recv_window: stream_window as i64,
            unacked_rx_bytes: 0,
            grpc_status: None,
            grpc_message: None,
            http_status: None,
            end_stream: false,
            error: None,
            closed: false,
            notify: Arc::new(Notify::new()),
        }
    }

    fn unread_len(&self) -> usize {
        self.buf.len().saturating_sub(self.read_pos)
    }

    fn has_complete_message(&self) -> bool {
        let rem = &self.buf[self.read_pos..];
        if rem.len() < 5 {
            return false;
        }
        let msg_len = u32::from_be_bytes([rem[1], rem[2], rem[3], rem[4]]) as usize;
        rem.len() >= 5usize.saturating_add(msg_len)
    }

    /// Check the next gRPC message header for protocol errors (compression or > 64 MiB)
    /// as soon as 5 header bytes have arrived.
    fn check_next_header(&self) -> Result<(), String> {
        let rem = &self.buf[self.read_pos..];
        if rem.len() < 5 {
            return Ok(());
        }
        let compressed = rem[0];
        let msg_len = u32::from_be_bytes([rem[1], rem[2], rem[3], rem[4]]) as usize;
        if msg_len > MAX_RECEIVE_BYTES {
            return Err("gRPC message exceeded 64 MiB limit".into());
        }
        if compressed != 0 {
            return Err("compressed gRPC frames not supported".into());
        }
        Ok(())
    }

    fn pop_message(&mut self) -> Result<Option<Vec<u8>>, String> {
        self.check_next_header()?;
        let rem = &self.buf[self.read_pos..];
        if rem.len() < 5 {
            return Ok(None);
        }
        let msg_len = u32::from_be_bytes([rem[1], rem[2], rem[3], rem[4]]) as usize;
        if rem.len() < 5 + msg_len {
            return Ok(None);
        }
        let msg = rem[5..5 + msg_len].to_vec();
        self.read_pos += 5 + msg_len;
        if self.read_pos >= self.buf.len() {
            self.buf.clear();
            self.read_pos = 0;
            if self.buf.capacity() > 4 * 1024 * 1024 {
                self.buf.shrink_to(0);
            }
        } else if self.read_pos >= 65_536 && self.read_pos * 2 >= self.buf.len() {
            self.buf.drain(..self.read_pos);
            self.read_pos = 0;
        }
        Ok(Some(msg))
    }

    fn terminal_error(&self) -> Option<String> {
        if let Some(ref e) = self.error {
            return Some(e.clone());
        }
        if let Some(status) = self.grpc_status {
            if status != 0 {
                return Some(
                    self.grpc_message
                        .clone()
                        .filter(|m| !m.is_empty())
                        .unwrap_or_else(|| format!("gRPC error status {status}")),
                );
            }
        } else if let Some(http) = self.http_status {
            if http != 200 {
                return Some(format!("gRPC HTTP status {http}"));
            }
        }
        None
    }
}

type StreamMap = Arc<Mutex<HashMap<u32, Arc<Mutex<StreamSlot>>>>>;

pub struct EmulatorChannel {
    port: u16,
    token: Option<String>,
    out_tx: mpsc::UnboundedSender<Vec<u8>>,
    streams: StreamMap,
    next_stream_id: AtomicU32,
    closed: Arc<AtomicBool>,
    peer_max_frame_size: Arc<AtomicU32>,
    stream_window: u32,
}

pub struct GrpcStream {
    stream_id: u32,
    slot: Arc<Mutex<StreamSlot>>,
    notify: Arc<Notify>,
    out_tx: mpsc::UnboundedSender<Vec<u8>>,
    streams: StreamMap,
    cancelled: bool,
}

impl GrpcStream {
    /// Bytes currently buffered (unread) for this stream. Useful for diagnostics and tests.
    #[cfg(test)]
    pub fn buffered_bytes(&self) -> usize {
        self.slot.lock().unwrap().unread_len()
    }

    pub async fn next(&mut self) -> Option<Result<Vec<u8>, String>> {
        loop {
            // Register waiter before locking so no concurrent notify_waiters() can be missed.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let (decision, win_inc) = {
                let mut slot = self.slot.lock().unwrap();
                match slot.pop_message() {
                    Ok(Some(msg)) => {
                        let mut inc = 0u32;
                        if !slot.end_stream && slot.error.is_none() && !slot.closed {
                            let half = (slot.stream_window / 2).max(1);
                            if !slot.has_complete_message() {
                                // Consumer is caught up (no complete message queued): restore full
                                // stream window once below half so large single messages never stall.
                                if slot.recv_window <= half as i64 && slot.unacked_rx_bytes > 0 {
                                    inc = slot.unacked_rx_bytes;
                                    slot.unacked_rx_bytes = 0;
                                    slot.recv_window += inc as i64;
                                }
                            } else {
                                // Complete messages still queued: credit only bytes already consumed.
                                let unread = slot.unread_len() as u32;
                                let releasable = slot.unacked_rx_bytes.saturating_sub(unread);
                                if releasable >= half {
                                    inc = releasable;
                                    slot.unacked_rx_bytes -= inc;
                                    slot.recv_window += inc as i64;
                                }
                            }
                        }
                        (Some(Ok(msg)), inc)
                    }
                    Err(e) => {
                        slot.error = Some(e.clone());
                        slot.buf.clear();
                        slot.read_pos = 0;
                        (Some(Err(e)), 0)
                    }
                    Ok(None) => {
                        if let Some(err) = slot.terminal_error() {
                            if slot.error.is_some() || slot.end_stream {
                                slot.error = None;
                                slot.grpc_status = Some(0);
                                slot.http_status = Some(200);
                                slot.end_stream = true;
                                (Some(Err(err)), 0)
                            } else {
                                (None, 0)
                            }
                        } else if slot.end_stream || slot.closed {
                            (Some(Err(String::new())), 0) // sentinel for EOF handled below
                        } else {
                            (None, 0)
                        }
                    }
                }
            };

            if win_inc > 0 {
                let _ = self.out_tx.send(build_frame(
                    FRAME_WINDOW_UPDATE,
                    0,
                    self.stream_id,
                    &win_inc.to_be_bytes(),
                ));
            }

            if let Some(res) = decision {
                return match res {
                    Ok(msg) => Some(Ok(msg)),
                    Err(e) if e.is_empty() => None,
                    Err(e) => Some(Err(e)),
                };
            }

            notified.await;
        }
    }

    pub fn cancel(&mut self) {
        if self.cancelled {
            return;
        }
        self.cancelled = true;
        self.streams.lock().unwrap().remove(&self.stream_id);
        let send_rst = {
            let mut slot = self.slot.lock().unwrap();
            let active = !slot.end_stream && slot.error.is_none() && !slot.closed;
            slot.closed = true;
            slot.buf.clear();
            slot.read_pos = 0;
            slot.buf.shrink_to(0);
            slot.notify.notify_waiters();
            active
        };
        if send_rst {
            let _ = self.out_tx.send(build_frame(
                FRAME_RST_STREAM,
                0,
                self.stream_id,
                &H2_ERR_CANCEL.to_be_bytes(),
            ));
        }
    }
}

impl Drop for GrpcStream {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl EmulatorChannel {
    pub async fn connect(port: u16, token: Option<String>) -> Result<Arc<Self>, String> {
        Self::connect_with_stream_window(port, token, INITIAL_STREAM_WINDOW).await
    }

    pub async fn connect_with_stream_window(
        port: u16,
        token: Option<String>,
        stream_window: u32,
    ) -> Result<Arc<Self>, String> {
        let stream_window = stream_window.max(16_384);
        let stream = tokio::time::timeout(
            Duration::from_secs(5),
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
        )
        .await
        .map_err(|_| "emulator gRPC connect timed out".to_string())?
        .map_err(|e| format!("emulator gRPC connect failed: {e}"))?;
        let _ = stream.set_nodelay(true);

        let (mut reader, mut writer) = stream.into_split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let streams: StreamMap = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let peer_max_frame_size = Arc::new(AtomicU32::new(DEFAULT_FRAME_SIZE as u32));

        // Queue HTTP/2 preface + SETTINGS + connection WINDOW_UPDATE.
        // Connection window stays wide (16 MiB) and is replenished independently by the reader
        // so a single stalled stream cannot block unrelated RPCs on the same connection.
        let mut init = Vec::with_capacity(64);
        init.extend_from_slice(H2_PREFACE);
        let mut settings_payload = Vec::with_capacity(12);
        // SETTINGS_INITIAL_WINDOW_SIZE (0x4) = stream_window (per-stream backpressure budget)
        settings_payload.extend_from_slice(&4u16.to_be_bytes());
        settings_payload.extend_from_slice(&stream_window.to_be_bytes());
        // SETTINGS_MAX_FRAME_SIZE (0x5) = 1 MiB
        settings_payload.extend_from_slice(&5u16.to_be_bytes());
        settings_payload.extend_from_slice(&(1024u32 * 1024u32).to_be_bytes());
        init.extend_from_slice(&build_frame(FRAME_SETTINGS, 0, 0, &settings_payload));
        let conn_inc = INITIAL_CONN_WINDOW.saturating_sub(65535);
        init.extend_from_slice(&build_frame(
            FRAME_WINDOW_UPDATE,
            0,
            0,
            &conn_inc.to_be_bytes(),
        ));
        let _ = out_tx.send(init);

        let closed_w = closed.clone();
        tokio::spawn(async move {
            while let Some(buf) = out_rx.recv().await {
                if writer.write_all(&buf).await.is_err() {
                    break;
                }
            }
            closed_w.store(true, Ordering::SeqCst);
        });

        let out_tx_r = out_tx.clone();
        let streams_r = streams.clone();
        let closed_r = closed.clone();
        let max_fs_r = peer_max_frame_size.clone();
        tokio::spawn(async move {
            let mut hpack = HpackDecoder::new();
            let mut conn_unconsumed: u32 = 0;
            let mut header_block_stream: Option<(u32, bool, Vec<u8>)> = None;

            loop {
                let mut hdr = [0u8; 9];
                if reader.read_exact(&mut hdr).await.is_err() {
                    break;
                }
                let len = ((hdr[0] as usize) << 16) | ((hdr[1] as usize) << 8) | (hdr[2] as usize);
                let ftype = hdr[3];
                let flags = hdr[4];
                let sid = u32::from_be_bytes([hdr[5] & 0x7f, hdr[6], hdr[7], hdr[8]]);
                if len > 16 * 1024 * 1024 {
                    break;
                }
                let mut payload = vec![0u8; len];
                if len > 0 && reader.read_exact(&mut payload).await.is_err() {
                    break;
                }

                match ftype {
                    FRAME_SETTINGS => {
                        if (flags & FLAG_ACK) == 0 {
                            let mut i = 0;
                            while i + 6 <= payload.len() {
                                let id = u16::from_be_bytes([payload[i], payload[i + 1]]);
                                let val = u32::from_be_bytes([
                                    payload[i + 2],
                                    payload[i + 3],
                                    payload[i + 4],
                                    payload[i + 5],
                                ]);
                                if id == 5 && (16384..=16_777_215).contains(&val) {
                                    max_fs_r.store(val, Ordering::SeqCst);
                                }
                                i += 6;
                            }
                            let _ = out_tx_r.send(build_frame(FRAME_SETTINGS, FLAG_ACK, 0, &[]));
                        }
                    }
                    FRAME_PING => {
                        if (flags & FLAG_ACK) == 0 && payload.len() == 8 {
                            let _ = out_tx_r.send(build_frame(FRAME_PING, FLAG_ACK, 0, &payload));
                        }
                    }
                    FRAME_HEADERS => {
                        let frag = strip_headers_padding_priority(&payload, flags);
                        let end_stream = (flags & FLAG_END_STREAM) != 0;
                        if (flags & FLAG_END_HEADERS) != 0 {
                            let headers = hpack.decode(frag);
                            apply_headers(&streams_r, sid, &headers, end_stream);
                        } else {
                            header_block_stream = Some((sid, end_stream, frag.to_vec()));
                        }
                    }
                    FRAME_CONTINUATION => {
                        if let Some((hsid, end_stream, mut buf)) = header_block_stream.take() {
                            if hsid == sid {
                                buf.extend_from_slice(&payload);
                                if (flags & FLAG_END_HEADERS) != 0 {
                                    let headers = hpack.decode(&buf);
                                    apply_headers(&streams_r, sid, &headers, end_stream);
                                } else {
                                    header_block_stream = Some((hsid, end_stream, buf));
                                }
                            }
                        }
                    }
                    FRAME_DATA => {
                        let data = strip_data_padding(&payload, flags);
                        let flow_len = payload.len() as u32;
                        // Connection-level flow control is ALWAYS replenished here regardless of
                        // individual stream backpressure so unrelated RPCs never stall.
                        if flow_len > 0 {
                            conn_unconsumed = conn_unconsumed.saturating_add(flow_len);
                            if conn_unconsumed >= INITIAL_CONN_WINDOW / 2 {
                                let _ = out_tx_r.send(build_frame(
                                    FRAME_WINDOW_UPDATE,
                                    0,
                                    0,
                                    &conn_unconsumed.to_be_bytes(),
                                ));
                                conn_unconsumed = 0;
                            }
                        }
                        let end_stream = (flags & FLAG_END_STREAM) != 0;
                        let slot_arc = streams_r.lock().unwrap().get(&sid).cloned();
                        if let Some(slot_arc) = slot_arc {
                            let mut stream_win_inc = 0u32;
                            let mut rst_code: Option<u32> = None;
                            let mut remove_stream = end_stream;
                            {
                                let mut slot = slot_arc.lock().unwrap();
                                slot.recv_window -= flow_len as i64;
                                slot.unacked_rx_bytes = slot.unacked_rx_bytes.saturating_add(flow_len);
                                if slot.recv_window < 0 {
                                    slot.error = Some("peer violated HTTP/2 stream flow control".into());
                                    slot.buf.clear();
                                    slot.read_pos = 0;
                                    slot.buf.shrink_to(0);
                                    rst_code = Some(H2_ERR_FLOW_CONTROL);
                                    remove_stream = true;
                                } else {
                                    slot.buf.extend_from_slice(data);
                                    if slot.unread_len() > MAX_RECEIVE_BYTES + slot.stream_window as usize + 16 {
                                        slot.error = Some("gRPC message exceeded 64 MiB limit".into());
                                        slot.buf.clear();
                                        slot.read_pos = 0;
                                        slot.buf.shrink_to(0);
                                        rst_code = Some(H2_ERR_CANCEL);
                                        remove_stream = true;
                                    } else if let Err(proto_err) = slot.check_next_header() {
                                        slot.error = Some(proto_err);
                                        slot.buf.clear();
                                        slot.read_pos = 0;
                                        slot.buf.shrink_to(0);
                                        rst_code = Some(H2_ERR_CANCEL);
                                        remove_stream = true;
                                    } else {
                                        if end_stream {
                                            slot.end_stream = true;
                                        } else if !slot.has_complete_message() {
                                            // Only replenish in the reader while assembling a single
                                            // incomplete message (so messages > stream_window complete).
                                            // As soon as 1 complete message is queued, only
                                            // GrpcStream::next() replenishes stream window.
                                            let half = (slot.stream_window / 2).max(1);
                                            if slot.recv_window <= half as i64
                                                && slot.unacked_rx_bytes > 0
                                            {
                                                stream_win_inc = slot.unacked_rx_bytes;
                                                slot.unacked_rx_bytes = 0;
                                                slot.recv_window += stream_win_inc as i64;
                                            }
                                        }
                                    }
                                }
                                slot.notify.notify_waiters();
                            }
                            if remove_stream {
                                streams_r.lock().unwrap().remove(&sid);
                            }
                            if let Some(code) = rst_code {
                                let _ = out_tx_r.send(build_frame(
                                    FRAME_RST_STREAM,
                                    0,
                                    sid,
                                    &code.to_be_bytes(),
                                ));
                            } else if stream_win_inc > 0 {
                                let _ = out_tx_r.send(build_frame(
                                    FRAME_WINDOW_UPDATE,
                                    0,
                                    sid,
                                    &stream_win_inc.to_be_bytes(),
                                ));
                            }
                        }
                    }
                    FRAME_RST_STREAM => {
                        let code = if payload.len() >= 4 {
                            u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]])
                        } else {
                            0
                        };
                        if let Some(slot_arc) = streams_r.lock().unwrap().remove(&sid) {
                            let mut slot = slot_arc.lock().unwrap();
                            slot.error = Some(format!("stream reset by emulator ({code})"));
                            slot.notify.notify_waiters();
                        }
                    }
                    FRAME_GOAWAY => {
                        let drained: Vec<_> = streams_r.lock().unwrap().drain().collect();
                        for (_, slot_arc) in drained {
                            let mut slot = slot_arc.lock().unwrap();
                            slot.error = Some("emulator closed gRPC connection".into());
                            slot.notify.notify_waiters();
                        }
                        break;
                    }
                    _ => {}
                }
            }

            closed_r.store(true, Ordering::SeqCst);
            let drained: Vec<_> = streams_r.lock().unwrap().drain().collect();
            for (_, slot_arc) in drained {
                let mut slot = slot_arc.lock().unwrap();
                if slot.error.is_none() && !slot.end_stream {
                    slot.error = Some("emulator gRPC connection closed".into());
                }
                slot.notify.notify_waiters();
            }
        });

        Ok(Arc::new(Self {
            port,
            token,
            out_tx,
            streams,
            next_stream_id: AtomicU32::new(1),
            closed,
            peer_max_frame_size,
            stream_window,
        }))
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let drained: Vec<_> = self.streams.lock().unwrap().drain().collect();
        for (_, slot_arc) in drained {
            let mut slot = slot_arc.lock().unwrap();
            slot.closed = true;
            slot.buf.clear();
            slot.read_pos = 0;
            slot.notify.notify_waiters();
        }
    }

    fn open_stream(&self, method: &str, request_proto: &[u8]) -> Result<GrpcStream, String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("emulator gRPC channel closed".into());
        }
        let sid = self.next_stream_id.fetch_add(2, Ordering::SeqCst);
        let slot = Arc::new(Mutex::new(StreamSlot::new(self.stream_window)));
        let notify = slot.lock().unwrap().notify.clone();
        self.streams.lock().unwrap().insert(sid, slot.clone());

        let path = format!("{SERVICE_PREFIX}{method}");
        let authority = format!("127.0.0.1:{}", self.port);
        let header_block = encode_grpc_headers(&path, &authority, self.token.as_deref());
        let mut out = build_frame(FRAME_HEADERS, FLAG_END_HEADERS, sid, &header_block);

        // Length-prefixed gRPC payload
        let mut framed = Vec::with_capacity(5 + request_proto.len());
        framed.push(0u8);
        framed.extend_from_slice(&(request_proto.len() as u32).to_be_bytes());
        framed.extend_from_slice(request_proto);

        let max_fs = (self.peer_max_frame_size.load(Ordering::SeqCst) as usize).max(DEFAULT_FRAME_SIZE);
        let mut offset = 0usize;
        while offset < framed.len() {
            let end = (offset + max_fs).min(framed.len());
            let flags = if end == framed.len() {
                FLAG_END_STREAM
            } else {
                0
            };
            out.extend_from_slice(&build_frame(FRAME_DATA, flags, sid, &framed[offset..end]));
            offset = end;
        }
        if framed.is_empty() {
            out.extend_from_slice(&build_frame(FRAME_DATA, FLAG_END_STREAM, sid, &[]));
        }

        if self.out_tx.send(out).is_err() {
            self.streams.lock().unwrap().remove(&sid);
            return Err("emulator gRPC channel write closed".into());
        }

        Ok(GrpcStream {
            stream_id: sid,
            slot,
            notify,
            out_tx: self.out_tx.clone(),
            streams: self.streams.clone(),
            cancelled: false,
        })
    }

    pub async fn unary(
        &self,
        method: &str,
        request_proto: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        let mut stream = self.open_stream(method, request_proto)?;
        let fut = async {
            let mut reply = Vec::new();
            while let Some(item) = stream.next().await {
                match item {
                    Ok(bytes) => reply = bytes,
                    Err(e) => return Err(e),
                }
            }
            Ok(reply)
        };
        match tokio::time::timeout(timeout, fut).await {
            Ok(res) => res,
            Err(_) => {
                stream.cancel();
                Err(format!("gRPC {method} timed out after {}ms", timeout.as_millis()))
            }
        }
    }

    pub fn server_stream(&self, method: &str, request_proto: &[u8]) -> Result<GrpcStream, String> {
        self.open_stream(method, request_proto)
    }
}

fn build_frame(ftype: u8, flags: u8, sid: u32, payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let mut out = Vec::with_capacity(9 + len);
    out.push(((len >> 16) & 0xff) as u8);
    out.push(((len >> 8) & 0xff) as u8);
    out.push((len & 0xff) as u8);
    out.push(ftype);
    out.push(flags);
    out.extend_from_slice(&(sid & 0x7fff_ffff).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn strip_data_padding(payload: &[u8], flags: u8) -> &[u8] {
    if (flags & FLAG_PADDED) == 0 {
        return payload;
    }
    if payload.is_empty() {
        return &[];
    }
    let pad = payload[0] as usize;
    let body = &payload[1..];
    if pad >= body.len() {
        &[]
    } else {
        &body[..body.len() - pad]
    }
}

fn strip_headers_padding_priority(payload: &[u8], flags: u8) -> &[u8] {
    let mut start = 0usize;
    let mut pad = 0usize;
    if (flags & FLAG_PADDED) != 0 {
        if payload.is_empty() {
            return &[];
        }
        pad = payload[0] as usize;
        start += 1;
    }
    if (flags & FLAG_PRIORITY) != 0 {
        start += 5;
    }
    if start + pad >= payload.len() {
        &[]
    } else {
        &payload[start..payload.len() - pad]
    }
}

fn apply_headers(
    streams: &StreamMap,
    sid: u32,
    headers: &[(String, String)],
    end_stream: bool,
) {
    let slot_arc = if end_stream {
        streams.lock().unwrap().remove(&sid)
    } else {
        streams.lock().unwrap().get(&sid).cloned()
    };
    let Some(slot_arc) = slot_arc else {
        return;
    };
    let mut slot = slot_arc.lock().unwrap();
    for (k, v) in headers {
        match k.as_str() {
            ":status" => slot.http_status = v.parse().ok(),
            "grpc-status" => slot.grpc_status = v.parse().ok(),
            "grpc-message" => {
                slot.grpc_message = Some(
                    percent_encoding::percent_decode_str(v)
                        .decode_utf8_lossy()
                        .into_owned(),
                );
            }
            _ => {}
        }
    }
    if end_stream {
        slot.end_stream = true;
        slot.notify.notify_waiters();
    }
}

// -----------------------------------------------------------------------------
// HPACK encoder (uncompressed literals) + RFC 7541 decoder (static/dynamic/Huffman)
// -----------------------------------------------------------------------------

fn encode_hpack_int(out: &mut Vec<u8>, prefix_bits: u8, prefix_mask: u8, value: usize) {
    let max_prefix = (1usize << prefix_bits) - 1;
    if value < max_prefix {
        out.push(prefix_mask | (value as u8));
    } else {
        out.push(prefix_mask | (max_prefix as u8));
        let mut rem = value - max_prefix;
        while rem >= 128 {
            out.push(((rem & 0x7f) as u8) | 0x80);
            rem >>= 7;
        }
        out.push(rem as u8);
    }
}

fn encode_hpack_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    encode_hpack_int(out, 7, 0x00, b.len());
    out.extend_from_slice(b);
}

fn encode_grpc_headers(path: &str, authority: &str, token: Option<&str>) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    // :method: POST (static index 3)
    out.push(0x83);
    // :scheme: http (static index 6)
    out.push(0x86);
    // :path (static index 4, literal without indexing)
    out.push(0x04);
    encode_hpack_str(&mut out, path);
    // :authority (static index 1, literal without indexing)
    out.push(0x01);
    encode_hpack_str(&mut out, authority);
    // content-type: application/grpc (static index 31)
    encode_hpack_int(&mut out, 4, 0x00, 31);
    encode_hpack_str(&mut out, "application/grpc");
    // te: trailers (literal without indexing, new name)
    out.push(0x00);
    encode_hpack_str(&mut out, "te");
    encode_hpack_str(&mut out, "trailers");
    if let Some(tok) = token {
        // authorization (static index 23, literal never indexed = 0x10)
        encode_hpack_int(&mut out, 4, 0x10, 23);
        encode_hpack_str(&mut out, &format!("Bearer {tok}"));
    }
    out
}

const STATIC_TABLE: &[(&str, &str)] = &[
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

struct HpackDecoder {
    dynamic: VecDeque<(String, String)>,
    dyn_size: usize,
    max_size: usize,
}

impl HpackDecoder {
    fn new() -> Self {
        Self {
            dynamic: VecDeque::new(),
            dyn_size: 0,
            max_size: 4096,
        }
    }

    fn lookup(&self, idx: usize) -> Option<(String, String)> {
        if idx == 0 {
            return None;
        }
        if idx <= STATIC_TABLE.len() {
            let (k, v) = STATIC_TABLE[idx - 1];
            return Some((k.to_string(), v.to_string()));
        }
        let d_idx = idx - STATIC_TABLE.len() - 1;
        self.dynamic.get(d_idx).cloned()
    }

    fn insert(&mut self, name: String, value: String) {
        let entry_size = name.len() + value.len() + 32;
        while self.dyn_size + entry_size > self.max_size {
            if let Some((k, v)) = self.dynamic.pop_back() {
                self.dyn_size = self.dyn_size.saturating_sub(k.len() + v.len() + 32);
            } else {
                break;
            }
        }
        if entry_size <= self.max_size {
            self.dynamic.push_front((name, value));
            self.dyn_size += entry_size;
        }
    }

    fn set_max_size(&mut self, max: usize) {
        self.max_size = max;
        while self.dyn_size > self.max_size {
            if let Some((k, v)) = self.dynamic.pop_back() {
                self.dyn_size = self.dyn_size.saturating_sub(k.len() + v.len() + 32);
            } else {
                break;
            }
        }
    }

    fn decode(&mut self, block: &[u8]) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos < block.len() {
            let b = block[pos];
            if (b & 0x80) != 0 {
                let Some(idx) = decode_hpack_int(block, &mut pos, 7) else {
                    break;
                };
                if let Some(pair) = self.lookup(idx) {
                    out.push(pair);
                }
            } else if (b & 0xc0) == 0x40 {
                let Some(idx) = decode_hpack_int(block, &mut pos, 6) else {
                    break;
                };
                let name = if idx == 0 {
                    let Some(n) = decode_hpack_str(block, &mut pos) else {
                        break;
                    };
                    n
                } else if let Some((n, _)) = self.lookup(idx) {
                    n
                } else {
                    break;
                };
                let Some(value) = decode_hpack_str(block, &mut pos) else {
                    break;
                };
                self.insert(name.clone(), value.clone());
                out.push((name, value));
            } else if (b & 0xe0) == 0x20 {
                let Some(sz) = decode_hpack_int(block, &mut pos, 5) else {
                    break;
                };
                self.set_max_size(sz);
            } else {
                let Some(idx) = decode_hpack_int(block, &mut pos, 4) else {
                    break;
                };
                let name = if idx == 0 {
                    let Some(n) = decode_hpack_str(block, &mut pos) else {
                        break;
                    };
                    n
                } else if let Some((n, _)) = self.lookup(idx) {
                    n
                } else {
                    break;
                };
                let Some(value) = decode_hpack_str(block, &mut pos) else {
                    break;
                };
                out.push((name, value));
            }
        }
        out
    }
}

fn decode_hpack_int(buf: &[u8], pos: &mut usize, prefix_bits: u8) -> Option<usize> {
    if *pos >= buf.len() {
        return None;
    }
    let mask = ((1u16 << prefix_bits) - 1) as u8;
    let first = (buf[*pos] & mask) as usize;
    *pos += 1;
    if first < mask as usize {
        return Some(first);
    }
    let mut value = first;
    let mut shift = 0u32;
    loop {
        if *pos >= buf.len() || shift > 28 {
            return None;
        }
        let b = buf[*pos];
        *pos += 1;
        value = value.checked_add(((b & 0x7f) as usize) << shift)?;
        if (b & 0x80) == 0 {
            return Some(value);
        }
        shift += 7;
    }
}

fn decode_hpack_str(buf: &[u8], pos: &mut usize) -> Option<String> {
    if *pos >= buf.len() {
        return None;
    }
    let huffman = (buf[*pos] & 0x80) != 0;
    let len = decode_hpack_int(buf, pos, 7)?;
    if *pos + len > buf.len() {
        return None;
    }
    let raw = &buf[*pos..*pos + len];
    *pos += len;
    if huffman {
        let decoded = huffman_decode(raw)?;
        Some(String::from_utf8_lossy(&decoded).into_owned())
    } else {
        Some(String::from_utf8_lossy(raw).into_owned())
    }
}

// RFC 7541 Appendix B Huffman codes: (code, bit_len) for symbols 0..256.
const HUFFMAN_TABLE: [(u32, u8); 256] = [
    (0x1ff8, 13), (0x7fffd8, 23), (0xfffffe2, 28), (0xfffffe3, 28),
    (0xfffffe4, 28), (0xfffffe5, 28), (0xfffffe6, 28), (0xfffffe7, 28),
    (0xfffffe8, 28), (0xffffea, 24), (0x3ffffffc, 30), (0xfffffe9, 28),
    (0xfffffea, 28), (0x3ffffffd, 30), (0xfffffeb, 28), (0xfffffec, 28),
    (0xfffffed, 28), (0xfffffee, 28), (0xfffffef, 28), (0xffffff0, 28),
    (0xffffff1, 28), (0xffffff2, 28), (0x3ffffffe, 30), (0xffffff3, 28),
    (0xffffff4, 28), (0xffffff5, 28), (0xffffff6, 28), (0xffffff7, 28),
    (0xffffff8, 28), (0xffffff9, 28), (0xffffffa, 28), (0xffffffb, 28),
    (0x14, 6), (0x3f8, 10), (0x3f9, 10), (0xffa, 12),
    (0x1ff9, 13), (0x15, 6), (0xf8, 8), (0x7fa, 11),
    (0x3fa, 10), (0x3fb, 10), (0xf9, 8), (0x7fb, 11),
    (0xfa, 8), (0x16, 6), (0x17, 6), (0x18, 6),
    (0x0, 5), (0x1, 5), (0x2, 5), (0x19, 6),
    (0x1a, 6), (0x1b, 6), (0x1c, 6), (0x1d, 6),
    (0x1e, 6), (0x1f, 6), (0x5c, 7), (0xfb, 8),
    (0x7ffc, 15), (0x20, 6), (0xffb, 12), (0x3fc, 10),
    (0x1ffa, 13), (0x21, 6), (0x5d, 7), (0x5e, 7),
    (0x5f, 7), (0x60, 7), (0x61, 7), (0x62, 7),
    (0x63, 7), (0x64, 7), (0x65, 7), (0x66, 7),
    (0x67, 7), (0x68, 7), (0x69, 7), (0x6a, 7),
    (0x6b, 7), (0x6c, 7), (0x6d, 7), (0x6e, 7),
    (0x6f, 7), (0x70, 7), (0x71, 7), (0x72, 7),
    (0xfc, 8), (0x73, 7), (0xfd, 8), (0x1ffb, 13),
    (0x7fff0, 19), (0x1ffc, 13), (0x3ffc, 14), (0x22, 6),
    (0x7ffd, 15), (0x3, 5), (0x23, 6), (0x4, 5),
    (0x24, 6), (0x5, 5), (0x25, 6), (0x26, 6),
    (0x27, 6), (0x6, 5), (0x74, 7), (0x75, 7),
    (0x28, 6), (0x29, 6), (0x2a, 6), (0x7, 5),
    (0x2b, 6), (0x76, 7), (0x2c, 6), (0x8, 5),
    (0x9, 5), (0x2d, 6), (0x77, 7), (0x78, 7),
    (0x79, 7), (0x7a, 7), (0x7b, 7), (0x7ffe, 15),
    (0x7fc, 11), (0x3ffd, 14), (0x1ffd, 13), (0xffffffc, 28),
    (0xfffe6, 20), (0x3fffd2, 22), (0xfffe7, 20), (0xfffe8, 20),
    (0x3fffd3, 22), (0x3fffd4, 22), (0x3fffd5, 22), (0x7fffd9, 23),
    (0x3fffd6, 22), (0x7fffda, 23), (0x7fffdb, 23), (0x7fffdc, 23),
    (0x7fffdd, 23), (0x7fffde, 23), (0xffffeb, 24), (0x7fffdf, 23),
    (0xffffec, 24), (0xffffed, 24), (0x3fffd7, 22), (0x7fffe0, 23),
    (0xffffee, 24), (0x7fffe1, 23), (0x7fffe2, 23), (0x7fffe3, 23),
    (0x7fffe4, 23), (0x1fffdc, 21), (0x3fffd8, 22), (0x7fffe5, 23),
    (0x3fffd9, 22), (0x7fffe6, 23), (0x7fffe7, 23), (0xffffef, 24),
    (0x3fffda, 22), (0x1fffdd, 21), (0xfffe9, 20), (0x3fffdb, 22),
    (0x3fffdc, 22), (0x7fffe8, 23), (0x7fffe9, 23), (0x1fffde, 21),
    (0x7fffea, 23), (0x3fffdd, 22), (0x3fffde, 22), (0xfffff0, 24),
    (0x1fffdf, 21), (0x3fffdf, 22), (0x7fffeb, 23), (0x7fffec, 23),
    (0x1fffe0, 21), (0x1fffe1, 21), (0x3fffe0, 22), (0x1fffe2, 21),
    (0x7fffed, 23), (0x3fffe1, 22), (0x7fffee, 23), (0x7fffef, 23),
    (0xfffea, 20), (0x3fffe2, 22), (0x3fffe3, 22), (0x3fffe4, 22),
    (0x7ffff0, 23), (0x3fffe5, 22), (0x3fffe6, 22), (0x7ffff1, 23),
    (0x3ffffe0, 26), (0x3ffffe1, 26), (0xfffeb, 20), (0x7fff1, 19),
    (0x3fffe7, 22), (0x7ffff2, 23), (0x3fffe8, 22), (0x1ffffec, 25),
    (0x3ffffe2, 26), (0x3ffffe3, 26), (0x3ffffe4, 26), (0x7ffffde, 27),
    (0x7ffffdf, 27), (0x3ffffe5, 26), (0xfffff1, 24), (0x1ffffed, 25),
    (0x7fff2, 19), (0x1fffe3, 21), (0x3ffffe6, 26), (0x7ffffe0, 27),
    (0x7ffffe1, 27), (0x3ffffe7, 26), (0x7ffffe2, 27), (0xfffff2, 24),
    (0x1fffe4, 21), (0x1fffe5, 21), (0x3ffffe8, 26), (0x3ffffe9, 26),
    (0xffffffd, 28), (0x7ffffe3, 27), (0x7ffffe4, 27), (0x7ffffe5, 27),
    (0xfffec, 20), (0xfffff3, 24), (0xfffed, 20), (0x1fffe6, 21),
    (0x3fffe9, 22), (0x1fffe7, 21), (0x1fffe8, 21), (0x7ffff3, 23),
    (0x3fffea, 22), (0x3fffeb, 22), (0x1ffffee, 25), (0x1ffffef, 25),
    (0xfffff4, 24), (0xfffff5, 24), (0x3ffffea, 26), (0x7ffff4, 23),
    (0x3ffffeb, 26), (0x7ffffe6, 27), (0x3ffffec, 26), (0x3ffffed, 26),
    (0x7ffffe7, 27), (0x7ffffe8, 27), (0x7ffffe9, 27), (0x7ffffea, 27),
    (0x7ffffeb, 27), (0xffffffe, 28), (0x7ffffec, 27), (0x7ffffed, 27),
    (0x7ffffee, 27), (0x7ffffef, 27), (0x7fffff0, 27), (0x3ffffee, 26),
];

#[derive(Default)]
struct HuffNode {
    children: [Option<usize>; 2],
    symbol: Option<u8>,
}

fn huffman_trie() -> &'static [HuffNode] {
    static TRIE: OnceLock<Vec<HuffNode>> = OnceLock::new();
    TRIE.get_or_init(|| {
        let mut nodes = vec![HuffNode::default()];
        for (sym, &(code, bits)) in HUFFMAN_TABLE.iter().enumerate() {
            let mut cur = 0usize;
            for shift in (0..bits).rev() {
                let bit = ((code >> shift) & 1) as usize;
                let next = match nodes[cur].children[bit] {
                    Some(n) => n,
                    None => {
                        let idx = nodes.len();
                        nodes.push(HuffNode::default());
                        nodes[cur].children[bit] = Some(idx);
                        idx
                    }
                };
                cur = next;
            }
            nodes[cur].symbol = Some(sym as u8);
        }
        nodes
    })
}

pub(crate) fn huffman_decode(input: &[u8]) -> Option<Vec<u8>> {
    let trie = huffman_trie();
    let mut out = Vec::with_capacity(input.len());
    let mut cur = 0usize;
    let mut bits_since_sym = 0u32;
    let mut all_ones = true;
    for &byte in input {
        for shift in (0..8).rev() {
            let bit = ((byte >> shift) & 1) as usize;
            if bit == 0 {
                all_ones = false;
            }
            bits_since_sym += 1;
            cur = trie[cur].children[bit]?;
            if let Some(sym) = trie[cur].symbol {
                out.push(sym);
                cur = 0;
                bits_since_sym = 0;
                all_ones = true;
            }
        }
    }
    if cur != 0 && (bits_since_sym > 7 || !all_ones) {
        return None;
    }
    Some(out)
}

// -----------------------------------------------------------------------------
// Protobuf wire helpers + EmulatorController typed RPC wrappers
// -----------------------------------------------------------------------------

fn pb_write_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

fn pb_write_tag(out: &mut Vec<u8>, field: u32, wire: u32) {
    pb_write_varint(out, ((field as u64) << 3) | (wire as u64));
}

fn pb_write_bytes(out: &mut Vec<u8>, field: u32, data: &[u8]) {
    pb_write_tag(out, field, 2);
    pb_write_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn pb_read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut out = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        out |= ((b & 0x7f) as u64) << shift;
        if (b & 0x80) == 0 {
            return Some(out);
        }
        shift += 7;
    }
    None
}

fn pb_read_field<'a>(buf: &'a [u8], pos: &mut usize) -> Option<(u32, u32, PbVal<'a>)> {
    if *pos >= buf.len() {
        return None;
    }
    let tag = pb_read_varint(buf, pos)?;
    let field = (tag >> 3) as u32;
    let wire = (tag & 7) as u32;
    let val = match wire {
        0 => PbVal::Varint(pb_read_varint(buf, pos)?),
        1 => {
            if *pos + 8 > buf.len() {
                return None;
            }
            let s = &buf[*pos..*pos + 8];
            *pos += 8;
            PbVal::Fixed64(u64::from_le_bytes(s.try_into().ok()?))
        }
        2 => {
            let len = pb_read_varint(buf, pos)? as usize;
            if *pos + len > buf.len() {
                return None;
            }
            let s = &buf[*pos..*pos + len];
            *pos += len;
            PbVal::Bytes(s)
        }
        5 => {
            if *pos + 4 > buf.len() {
                return None;
            }
            let s = &buf[*pos..*pos + 4];
            *pos += 4;
            PbVal::Fixed32(u32::from_le_bytes(s.try_into().ok()?))
        }
        _ => return None,
    };
    Some((field, wire, val))
}

enum PbVal<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

#[derive(Debug, Clone)]
pub struct EmulatorStatus {
    pub booted: bool,
    pub uptime_ms: u64,
    pub display_width: Option<u32>,
    pub display_height: Option<u32>,
    pub display_density: Option<u32>,
}

pub async fn get_emulator_status(
    ch: &EmulatorChannel,
    timeout: Duration,
) -> Result<EmulatorStatus, String> {
    let raw = ch.unary("getStatus", &[], timeout).await?;
    let mut status = EmulatorStatus {
        booted: false,
        uptime_ms: 0,
        display_width: None,
        display_height: None,
        display_density: None,
    };
    let mut hw = HashMap::<String, String>::new();
    let mut pos = 0;
    while let Some((f, _, v)) = pb_read_field(&raw, &mut pos) {
        match (f, v) {
            (2, PbVal::Varint(u)) => status.uptime_ms = u,
            (3, PbVal::Varint(b)) => status.booted = b != 0,
            (5, PbVal::Bytes(entry_list)) => {
                let mut p2 = 0;
                while let Some((f2, _, v2)) = pb_read_field(entry_list, &mut p2) {
                    if f2 == 1 {
                        if let PbVal::Bytes(entry) = v2 {
                            let mut p3 = 0;
                            let mut k = String::new();
                            let mut val = String::new();
                            while let Some((f3, _, v3)) = pb_read_field(entry, &mut p3) {
                                if let PbVal::Bytes(b) = v3 {
                                    if f3 == 1 {
                                        k = String::from_utf8_lossy(b).into_owned();
                                    } else if f3 == 2 {
                                        val = String::from_utf8_lossy(b).into_owned();
                                    }
                                }
                            }
                            if !k.is_empty() {
                                hw.insert(k, val);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let parse_pos = |k: &str| {
        hw.get(k)
            .and_then(|v| v.trim().parse::<u32>().ok())
            .filter(|&n| n > 0)
    };
    status.display_width = parse_pos("hw.lcd.width");
    status.display_height = parse_pos("hw.lcd.height");
    status.display_density = parse_pos("hw.lcd.density");
    Ok(status)
}

pub async fn request_shutdown(ch: &EmulatorChannel, timeout: Duration) -> Result<(), String> {
    // VmRunState { state = SHUTDOWN (5) }
    let mut req = Vec::new();
    pb_write_tag(&mut req, 1, 0);
    pb_write_varint(&mut req, 5);
    ch.unary("setVmState", &req, timeout).await.map(|_| ())
}

#[derive(Debug, Clone)]
pub struct EmulatorImage {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub rotation: u16, // 0 | 90 | 180 | 270
}

pub fn decode_image(raw: &[u8]) -> EmulatorImage {
    let mut fmt_w = 0u32;
    let mut fmt_h = 0u32;
    let mut top_w = 0u32;
    let mut top_h = 0u32;
    let mut rot_enum = 0u64;
    let mut data = Vec::new();
    let mut pos = 0;
    while let Some((f, _, v)) = pb_read_field(raw, &mut pos) {
        match (f, v) {
            (1, PbVal::Bytes(fmt)) => {
                let mut p2 = 0;
                while let Some((f2, _, v2)) = pb_read_field(fmt, &mut p2) {
                    match (f2, v2) {
                        (2, PbVal::Bytes(rot)) => {
                            let mut p3 = 0;
                            while let Some((f3, _, v3)) = pb_read_field(rot, &mut p3) {
                                if f3 == 1 {
                                    if let PbVal::Varint(r) = v3 {
                                        rot_enum = r;
                                    }
                                }
                            }
                        }
                        (3, PbVal::Varint(w)) => fmt_w = w as u32,
                        (4, PbVal::Varint(h)) => fmt_h = h as u32,
                        _ => {}
                    }
                }
            }
            (2, PbVal::Varint(w)) => top_w = w as u32,
            (3, PbVal::Varint(h)) => top_h = h as u32,
            (4, PbVal::Bytes(img)) => data = img.to_vec(),
            _ => {}
        }
    }
    let rotation = match rot_enum {
        1 => 90,
        2 => 180,
        3 => 270,
        _ => 0,
    };
    EmulatorImage {
        data,
        width: if fmt_w > 0 { fmt_w } else { top_w },
        height: if fmt_h > 0 { fmt_h } else { top_h },
        rotation,
    }
}

pub fn encode_image_format(format_enum: u64, width: u32, height: u32) -> Vec<u8> {
    let mut req = Vec::new();
    if format_enum != 0 {
        pb_write_tag(&mut req, 1, 0);
        pb_write_varint(&mut req, format_enum);
    }
    if width > 0 {
        pb_write_tag(&mut req, 3, 0);
        pb_write_varint(&mut req, width as u64);
    }
    if height > 0 {
        pb_write_tag(&mut req, 4, 0);
        pb_write_varint(&mut req, height as u64);
    }
    req
}

pub async fn get_screenshot_png(
    ch: &EmulatorChannel,
    timeout: Duration,
) -> Result<EmulatorImage, String> {
    let req = encode_image_format(0, 0, 0); // PNG = 0
    let raw = ch.unary("getScreenshot", &req, timeout).await?;
    let img = decode_image(&raw);
    if img.data.is_empty() {
        return Err("the emulator returned an empty screenshot".into());
    }
    Ok(img)
}

pub fn stream_screenshot_rgb888(
    ch: &EmulatorChannel,
    width: u32,
    height: u32,
) -> Result<GrpcStream, String> {
    let req = encode_image_format(2, width, height); // RGB888 = 2
    ch.server_stream("streamScreenshot", &req)
}

pub async fn get_clipboard(ch: &EmulatorChannel, timeout: Duration) -> Result<String, String> {
    let raw = ch.unary("getClipboard", &[], timeout).await?;
    let mut pos = 0;
    while let Some((f, _, v)) = pb_read_field(&raw, &mut pos) {
        if f == 1 {
            if let PbVal::Bytes(b) = v {
                return Ok(String::from_utf8_lossy(b).into_owned());
            }
        }
    }
    Ok(String::new())
}

pub async fn set_clipboard(
    ch: &EmulatorChannel,
    text: &str,
    timeout: Duration,
) -> Result<(), String> {
    let mut req = Vec::new();
    if !text.is_empty() {
        pb_write_bytes(&mut req, 1, text.as_bytes());
    }
    ch.unary("setClipboard", &req, timeout).await.map(|_| ())
}

#[derive(Debug, Clone, Copy)]
pub struct TouchPointInput {
    pub x: i32,
    pub y: i32,
    pub identifier: i32,
    pub pressure: i32,
}

pub async fn send_touch(
    ch: &EmulatorChannel,
    touches: &[TouchPointInput],
    timeout: Duration,
) -> Result<(), String> {
    let mut req = Vec::new();
    for t in touches {
        let mut msg = Vec::new();
        if t.x != 0 {
            pb_write_tag(&mut msg, 1, 0);
            pb_write_varint(&mut msg, t.x as i64 as u64);
        }
        if t.y != 0 {
            pb_write_tag(&mut msg, 2, 0);
            pb_write_varint(&mut msg, t.y as i64 as u64);
        }
        if t.identifier != 0 {
            pb_write_tag(&mut msg, 3, 0);
            pb_write_varint(&mut msg, t.identifier as i64 as u64);
        }
        if t.pressure != 0 {
            pb_write_tag(&mut msg, 4, 0);
            pb_write_varint(&mut msg, t.pressure as i64 as u64);
        }
        pb_write_bytes(&mut req, 1, &msg);
    }
    ch.unary("sendTouch", &req, timeout).await.map(|_| ())
}

pub async fn send_key(
    ch: &EmulatorChannel,
    event_type: u64, // 0=keydown, 1=keyup, 2=keypress
    key: Option<&str>,
    text: Option<&str>,
    timeout: Duration,
) -> Result<(), String> {
    let mut req = Vec::new();
    if event_type != 0 {
        pb_write_tag(&mut req, 2, 0);
        pb_write_varint(&mut req, event_type);
    }
    if let Some(k) = key {
        if !k.is_empty() {
            pb_write_bytes(&mut req, 4, k.as_bytes());
        }
    }
    if let Some(t) = text {
        if !t.is_empty() {
            pb_write_bytes(&mut req, 5, t.as_bytes());
        }
    }
    ch.unary("sendKey", &req, timeout).await.map(|_| ())
}

pub async fn set_rotation(
    ch: &EmulatorChannel,
    degrees: u16,
    timeout: Duration,
) -> Result<(), String> {
    let z: f32 = if degrees == 270 { -90.0 } else { degrees as f32 };
    let mut data_packed = Vec::with_capacity(12);
    data_packed.extend_from_slice(&0.0f32.to_le_bytes());
    data_packed.extend_from_slice(&0.0f32.to_le_bytes());
    data_packed.extend_from_slice(&z.to_le_bytes());
    let mut param_val = Vec::new();
    pb_write_bytes(&mut param_val, 1, &data_packed);

    let mut req = Vec::new();
    // target = ROTATION (1)
    pb_write_tag(&mut req, 1, 0);
    pb_write_varint(&mut req, 1);
    pb_write_bytes(&mut req, 3, &param_val);
    ch.unary("setPhysicalModel", &req, timeout).await.map(|_| ())
}

pub fn stream_logcat(ch: &EmulatorChannel) -> Result<GrpcStream, String> {
    ch.server_stream("streamLogcat", &[])
}

pub fn decode_log_message(raw: &[u8]) -> String {
    let mut pos = 0;
    while let Some((f, _, v)) = pb_read_field(raw, &mut pos) {
        if f == 1 {
            if let PbVal::Bytes(b) = v {
                return String::from_utf8_lossy(b).into_owned();
            }
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::net::TcpListener;

    fn push_hpack_literal(out: &mut Vec<u8>, name: &str, value: &str) {
        out.push(0x00); // Literal Header Field without Indexing — New Name
        encode_hpack_str(out, name);
        encode_hpack_str(out, value);
    }

    fn hpack_resp_headers() -> Vec<u8> {
        // Indexed :status 200 (0x88) + literal content-type: application/grpc
        let mut h = vec![0x88];
        push_hpack_literal(&mut h, "content-type", "application/grpc");
        h
    }

    fn hpack_ok_trailers() -> Vec<u8> {
        let mut h = Vec::new();
        push_hpack_literal(&mut h, "grpc-status", "0");
        h
    }

    fn grpc_frame(proto: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(5 + proto.len());
        out.push(0u8);
        out.extend_from_slice(&(proto.len() as u32).to_be_bytes());
        out.extend_from_slice(proto);
        out
    }

    struct FakeH2Stats {
        stream_bytes_sent: AtomicUsize,
        paused_notify: Notify,
        rst_events: Mutex<Vec<(u32, u32)>>,
        rst_notify: Notify,
    }

    /// Minimal deterministic HTTP/2 server supporting RFC 7540 per-stream + connection windows,
    /// `streamScreenshot` (40 x 24 KiB frames), `getScreenshot` (1 x 150 KiB single message),
    /// `getClipboard` (fast unary RPC), and an optional `ignore_window` misbehaving mode.
    async fn spawn_fake_h2_server(ignore_window: bool) -> (u16, Arc<FakeH2Stats>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let stats = Arc::new(FakeH2Stats {
            stream_bytes_sent: AtomicUsize::new(0),
            paused_notify: Notify::new(),
            rst_events: Mutex::new(Vec::new()),
            rst_notify: Notify::new(),
        });
        let st = stats.clone();

        tokio::spawn(async move {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            let _ = sock.set_nodelay(true);
            let (mut reader, mut writer) = sock.into_split();

            let mut preface = [0u8; 24];
            if reader.read_exact(&mut preface).await.is_err() || &preface != H2_PREFACE {
                return;
            }
            let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
            let _ = tx.send(build_frame(FRAME_SETTINGS, 0, 0, &[]));
            tokio::spawn(async move {
                while let Some(buf) = rx.recv().await {
                    if writer.write_all(&buf).await.is_err() {
                        break;
                    }
                }
            });

            let conn_win = Arc::new(Mutex::new(65_535i64));
            let init_stream_win = Arc::new(AtomicU32::new(65_535));
            let stream_wins: Arc<Mutex<HashMap<u32, i64>>> = Arc::new(Mutex::new(HashMap::new()));
            let cancelled: Arc<Mutex<std::collections::HashSet<u32>>> =
                Arc::new(Mutex::new(std::collections::HashSet::new()));
            let win_notify = Arc::new(Notify::new());
            let mut hpack = HpackDecoder::new();

            loop {
                let mut hdr = [0u8; 9];
                if reader.read_exact(&mut hdr).await.is_err() {
                    break;
                }
                let len = ((hdr[0] as usize) << 16) | ((hdr[1] as usize) << 8) | (hdr[2] as usize);
                let ftype = hdr[3];
                let flags = hdr[4];
                let sid = u32::from_be_bytes([hdr[5] & 0x7f, hdr[6], hdr[7], hdr[8]]);
                let mut payload = vec![0u8; len];
                if len > 0 && reader.read_exact(&mut payload).await.is_err() {
                    break;
                }

                match ftype {
                    FRAME_SETTINGS => {
                        if (flags & FLAG_ACK) == 0 {
                            let mut i = 0;
                            while i + 6 <= payload.len() {
                                let id = u16::from_be_bytes([payload[i], payload[i + 1]]);
                                let val = u32::from_be_bytes([
                                    payload[i + 2],
                                    payload[i + 3],
                                    payload[i + 4],
                                    payload[i + 5],
                                ]);
                                if id == 4 {
                                    init_stream_win.store(val, Ordering::SeqCst);
                                }
                                i += 6;
                            }
                            let _ = tx.send(build_frame(FRAME_SETTINGS, FLAG_ACK, 0, &[]));
                        }
                    }
                    FRAME_WINDOW_UPDATE => {
                        if payload.len() >= 4 {
                            let inc = u32::from_be_bytes([
                                payload[0], payload[1], payload[2], payload[3],
                            ]) as i64;
                            if sid == 0 {
                                *conn_win.lock().unwrap() += inc;
                            } else if let Some(w) = stream_wins.lock().unwrap().get_mut(&sid) {
                                *w += inc;
                            }
                            win_notify.notify_waiters();
                        }
                    }
                    FRAME_RST_STREAM => {
                        let code = if payload.len() >= 4 {
                            u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]])
                        } else {
                            0
                        };
                        cancelled.lock().unwrap().insert(sid);
                        st.rst_events.lock().unwrap().push((sid, code));
                        st.rst_notify.notify_waiters();
                        win_notify.notify_waiters();
                    }
                    FRAME_HEADERS => {
                        let frag = strip_headers_padding_priority(&payload, flags);
                        let headers = hpack.decode(frag);
                        let path = headers
                            .iter()
                            .find(|(k, _)| k == ":path")
                            .map(|(_, v)| v.clone())
                            .unwrap_or_default();

                        if path.ends_with("/getClipboard") {
                            let mut reply = Vec::new();
                            pb_write_bytes(&mut reply, 1, b"healthy-unary");
                            let data = grpc_frame(&reply);
                            let _ = tx.send(build_frame(
                                FRAME_HEADERS,
                                FLAG_END_HEADERS,
                                sid,
                                &hpack_resp_headers(),
                            ));
                            let _ = tx.send(build_frame(FRAME_DATA, 0, sid, &data));
                            let _ = tx.send(build_frame(
                                FRAME_HEADERS,
                                FLAG_END_HEADERS | FLAG_END_STREAM,
                                sid,
                                &hpack_ok_trailers(),
                            ));
                        } else if path.ends_with("/getScreenshot") {
                            // Single 150 KiB message (> 64 KiB stream window) to verify no deadlock.
                            let init_w = init_stream_win.load(Ordering::SeqCst) as i64;
                            stream_wins.lock().unwrap().insert(sid, init_w);
                            let tx_s = tx.clone();
                            let cw = conn_win.clone();
                            let sw = stream_wins.clone();
                            let can = cancelled.clone();
                            let wn = win_notify.clone();
                            tokio::spawn(async move {
                                let _ = tx_s.send(build_frame(
                                    FRAME_HEADERS,
                                    FLAG_END_HEADERS,
                                    sid,
                                    &hpack_resp_headers(),
                                ));
                                let body = vec![0x5au8; 150 * 1024];
                                let data = grpc_frame(&body);
                                let mut off = 0usize;
                                while off < data.len() {
                                    if can.lock().unwrap().contains(&sid) {
                                        return;
                                    }
                                    let avail = {
                                        let c = *cw.lock().unwrap();
                                        let s = *sw.lock().unwrap().get(&sid).unwrap_or(&0);
                                        c.min(s).max(0) as usize
                                    };
                                    if avail == 0 {
                                        wn.notified().await;
                                        continue;
                                    }
                                    let chunk = (data.len() - off).min(avail).min(16_384);
                                    *cw.lock().unwrap() -= chunk as i64;
                                    if let Some(w) = sw.lock().unwrap().get_mut(&sid) {
                                        *w -= chunk as i64;
                                    }
                                    let _ = tx_s.send(build_frame(
                                        FRAME_DATA,
                                        0,
                                        sid,
                                        &data[off..off + chunk],
                                    ));
                                    off += chunk;
                                }
                                let _ = tx_s.send(build_frame(
                                    FRAME_HEADERS,
                                    FLAG_END_HEADERS | FLAG_END_STREAM,
                                    sid,
                                    &hpack_ok_trailers(),
                                ));
                            });
                        } else if path.ends_with("/streamScreenshot") {
                            let init_w = init_stream_win.load(Ordering::SeqCst) as i64;
                            stream_wins.lock().unwrap().insert(sid, init_w);
                            let tx_s = tx.clone();
                            let cw = conn_win.clone();
                            let sw = stream_wins.clone();
                            let can = cancelled.clone();
                            let wn = win_notify.clone();
                            let st_s = st.clone();
                            tokio::spawn(async move {
                                let _ = tx_s.send(build_frame(
                                    FRAME_HEADERS,
                                    FLAG_END_HEADERS,
                                    sid,
                                    &hpack_resp_headers(),
                                ));
                                for seq in 0u32..40 {
                                    let mut payload = vec![0x42u8; 24 * 1024];
                                    payload[..4].copy_from_slice(&seq.to_be_bytes());
                                    let data = grpc_frame(&payload);
                                    let mut off = 0usize;
                                    while off < data.len() {
                                        if can.lock().unwrap().contains(&sid) {
                                            return;
                                        }
                                        let chunk = if ignore_window {
                                            (data.len() - off).min(16_384)
                                        } else {
                                            let avail = {
                                                let c = *cw.lock().unwrap();
                                                let s = *sw.lock().unwrap().get(&sid).unwrap_or(&0);
                                                c.min(s).max(0) as usize
                                            };
                                            if avail == 0 {
                                                st_s.paused_notify.notify_waiters();
                                                wn.notified().await;
                                                continue;
                                            }
                                            let c = (data.len() - off).min(avail).min(16_384);
                                            *cw.lock().unwrap() -= c as i64;
                                            if let Some(w) = sw.lock().unwrap().get_mut(&sid) {
                                                *w -= c as i64;
                                            }
                                            c
                                        };
                                        let _ = tx_s.send(build_frame(
                                            FRAME_DATA,
                                            0,
                                            sid,
                                            &data[off..off + chunk],
                                        ));
                                        st_s.stream_bytes_sent.fetch_add(chunk, Ordering::SeqCst);
                                        off += chunk;
                                    }
                                }
                                let _ = tx_s.send(build_frame(
                                    FRAME_HEADERS,
                                    FLAG_END_HEADERS | FLAG_END_STREAM,
                                    sid,
                                    &hpack_ok_trailers(),
                                ));
                            });
                        }
                    }
                    _ => {}
                }
            }
        });

        (port, stats)
    }

    #[tokio::test]
    async fn slow_consumer_stream_bounds_backlog_allows_unrelated_rpc_and_recovers_after_cancel() {
        let (port, stats) = spawn_fake_h2_server(false).await;
        let window: u32 = 65_536;
        let ch = EmulatorChannel::connect_with_stream_window(port, None, window)
            .await
            .unwrap();

        // Start a 40 x 24 KiB (~960 KiB) stream and deliberately do NOT consume it yet.
        let paused = stats.paused_notify.notified();
        tokio::pin!(paused);
        paused.as_mut().enable();
        let mut stream = ch.server_stream("streamScreenshot", &[]).unwrap();

        // Wait deterministically until the server's per-stream window hits 0.
        tokio::time::timeout(Duration::from_secs(2), paused)
            .await
            .expect("fake server should pause on stream flow control");
        // Give the reader loop a brief moment to ingest all in-flight DATA frames.
        tokio::time::sleep(Duration::from_millis(40)).await;

        let sent = stats.stream_bytes_sent.load(Ordering::SeqCst);
        let buffered = stream.buffered_bytes();
        assert!(
            sent <= window as usize,
            "server must stop at stream window ({window}), sent={sent}"
        );
        assert!(
            buffered <= window as usize,
            "client backlog must stay bounded by stream window ({window}), buffered={buffered}"
        );

        // Unrelated unary RPC on the SAME channel must complete without blocking while stream 1 is stalled.
        let clip = get_clipboard(&ch, Duration::from_secs(2)).await.unwrap();
        assert_eq!(clip, "healthy-unary");

        // Now consume 4 frames (96 KiB > 64 KiB initial window) — proves consumer-driven WINDOW_UPDATE works.
        for expected_seq in 0u32..4 {
            let msg = tokio::time::timeout(Duration::from_secs(2), stream.next())
                .await
                .expect("next frame should arrive once consumer drains")
                .expect("stream should stay open")
                .expect("frame ok");
            assert_eq!(msg.len(), 24 * 1024);
            let got_seq = u32::from_be_bytes([msg[0], msg[1], msg[2], msg[3]]);
            assert_eq!(got_seq, expected_seq);
        }

        // Cancel the stalled stream and verify RST_STREAM(CANCEL) + zero retained buffer.
        let rst = stats.rst_notify.notified();
        tokio::pin!(rst);
        rst.as_mut().enable();
        stream.cancel();
        assert_eq!(stream.buffered_bytes(), 0);
        tokio::time::timeout(Duration::from_secs(2), rst)
            .await
            .expect("server should receive RST_STREAM");
        let events = stats.rst_events.lock().unwrap().clone();
        assert!(
            events.iter().any(|&(sid, code)| sid == 1 && code == H2_ERR_CANCEL),
            "expected RST_STREAM(1, CANCEL), got {events:?}"
        );

        // Subsequent RPC on the same channel remains completely healthy.
        let clip2 = get_clipboard(&ch, Duration::from_secs(2)).await.unwrap();
        assert_eq!(clip2, "healthy-unary");
        ch.close();
    }

    #[tokio::test]
    async fn large_single_message_exceeding_stream_window_completes_without_deadlock() {
        let (port, _stats) = spawn_fake_h2_server(false).await;
        let ch = EmulatorChannel::connect_with_stream_window(port, None, 65_536)
            .await
            .unwrap();
        let reply = ch
            .unary("getScreenshot", &[], Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(reply.len(), 150 * 1024);
        assert!(reply.iter().all(|&b| b == 0x5a));
        ch.close();
    }

    #[tokio::test]
    async fn peer_ignoring_stream_flow_control_is_reset_with_flow_control_error() {
        let (port, stats) = spawn_fake_h2_server(true).await;
        let ch = EmulatorChannel::connect_with_stream_window(port, None, 65_536)
            .await
            .unwrap();
        let rst = stats.rst_notify.notified();
        tokio::pin!(rst);
        rst.as_mut().enable();
        let mut stream = ch.server_stream("streamScreenshot", &[]).unwrap();

        tokio::time::timeout(Duration::from_secs(2), rst)
            .await
            .expect("client must reset flow-control violator");
        let events = stats.rst_events.lock().unwrap().clone();
        assert!(
            events
                .iter()
                .any(|&(sid, code)| sid == 1 && code == H2_ERR_FLOW_CONTROL),
            "expected RST_STREAM(1, FLOW_CONTROL_ERROR), got {events:?}"
        );
        assert_eq!(stream.buffered_bytes(), 0);
        let err = stream.next().await.unwrap().unwrap_err();
        assert!(err.contains("flow control"), "unexpected error: {err}");

        // Channel itself stays usable for subsequent RPCs.
        let clip = get_clipboard(&ch, Duration::from_secs(2)).await.unwrap();
        assert_eq!(clip, "healthy-unary");
        ch.close();
    }
}
