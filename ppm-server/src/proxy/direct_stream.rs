//! The body of a direct (curl) forward: a task pumps curl's stdout into a small channel the response reads from.
//!
//! The task, not the response, owns curl, the staged request body and the concurrency place. So the place is given
//! back when the upstream answer ends, when the caller hangs up, and also when the caller stops reading but keeps the
//! connection open: a send that waits longer than the idle limit stops curl and ends the task. curl's own low-speed
//! limit covers the other side (Anthropic sending nothing).
use super::agent::TurnSlot;
use bytes::Bytes;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, BufReader};
use tokio::sync::mpsc;

/// Chunks (up to 8 KiB each) buffered for a caller that reads slower than Anthropic writes.
const CHANNEL_CHUNKS: usize = 8;

type Item = Result<Bytes, std::io::Error>;

fn cut(why: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::UnexpectedEof, why)
}

/// Streams the rest of curl's stdout. A clean curl exit ends the body cleanly; anything else (an upstream reset,
/// curl's idle or hard limit, the caller not reading for `idle_secs`) ends it with an error, so a cut answer never
/// looks whole. `slot` is held until the pump ends.
pub(super) fn upstream_stream(
    mut reader: BufReader<tokio::process::ChildStdout>,
    mut child: tokio::process::Child,
    body_file: Option<tempfile::NamedTempFile>,
    slot: Option<TurnSlot>,
    idle_secs: u64,
) -> impl futures_util::Stream<Item = Item> {
    let idle = Duration::from_secs(idle_secs);
    let (tx, rx) = mpsc::channel::<Item>(CHANNEL_CHUNKS);
    let stalled = Arc::new(AtomicBool::new(false));
    let stalled_pump = stalled.clone();
    tokio::spawn(async move {
        // Dropped when the pump ends, whichever way: the place, then the staged body.
        let _slot = slot;
        let _body_file = body_file;
        loop {
            let mut buf = vec![0u8; 8192];
            let read = tokio::select! {
                r = reader.read(&mut buf) => r,
                // The caller hung up while Anthropic was quiet: stop now rather than at the next chunk.
                _ = tx.closed() => {
                    let _ = child.kill().await;
                    return;
                }
            };
            match read {
                Ok(0) => {
                    let ended = match child.wait().await {
                        Ok(s) if s.success() => None,
                        Ok(s) => Some(cut(format!("upstream stream ended abnormally ({s})"))),
                        Err(e) => Some(e),
                    };
                    if let Some(e) = ended {
                        let _ = tx.send_timeout(Err(e), idle).await;
                    }
                    return;
                }
                Ok(n) => {
                    buf.truncate(n);
                    if tx.send_timeout(Ok(Bytes::from(buf)), idle).await.is_err() {
                        // Gone, or not reading for `idle`: stop curl and give the place back.
                        stalled_pump.store(true, Ordering::SeqCst);
                        let _ = child.kill().await;
                        return;
                    }
                }
                Err(e) => {
                    let _ = child.kill().await;
                    let _ = tx.send_timeout(Err(e), idle).await;
                    return;
                }
            }
        }
    });
    futures_util::stream::unfold((rx, stalled, false), |(mut rx, stalled, done)| async move {
        if done {
            return None;
        }
        match rx.recv().await {
            Some(item) => Some((item, (rx, stalled, false))),
            // The pump stopped on a stalled caller: what was buffered went out, now say the answer was cut.
            None if stalled.load(Ordering::SeqCst) => {
                Some((Err(cut("the caller read nothing for too long; the stream was stopped".into())), (rx, stalled, true)))
            }
            None => None,
        }
    })
}
