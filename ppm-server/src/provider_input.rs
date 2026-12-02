//! A provider CLI's stdin, shared so that one frame's write can outlive the task that started it.
//!
//! On Windows Tokio's `ChildStdin` is `io::Blocking`: `poll_write` queues the bytes on a blocking thread and answers
//! `Ready(n)` at once, and only `poll_flush` waits for that write and reports its failure. A frame is therefore written
//! once `write_all` *and* `flush` have returned, never before. A caller that may be dropped between the two (a turn's
//! actor writing a card's decision) runs the pair through `write_owned` in a task of its own, so the provider having
//! the frame and PPM knowing it can never part (Hold 11).

use serde_json::Value;
use std::{future::Future, io, sync::Arc};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::Mutex,
};

type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// The actor's own writes and the owned writes it starts share one lock, and Tokio's lock is fair, so frames keep the
/// order they were started in.
#[derive(Clone)]
pub(crate) struct ProviderInput(Arc<Mutex<Option<Writer>>>);

impl ProviderInput {
    pub(crate) fn new(writer: impl AsyncWrite + Send + Unpin + 'static) -> Self {
        Self(Arc::new(Mutex::new(Some(Box::new(writer)))))
    }

    /// No writer (a provider started without a stdin, or one closed): every write fails `NotConnected`.
    pub(crate) fn closed() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }

    /// `write_all` then `flush`: the bytes count as written only once both returned. Says which step failed.
    pub(crate) async fn write_detailed(&self, bytes: &[u8]) -> Result<(), WriteError> {
        let mut writer = self.0.lock().await;
        let Some(writer) = writer.as_mut() else {
            return Err(WriteError::Closed);
        };
        writer.write_all(bytes).await.map_err(WriteError::Write)?;
        writer.flush().await.map_err(WriteError::Flush)
    }

    /// `write_detailed` as one `io::Error` (a closed input is `NotConnected`).
    pub(crate) async fn write(&self, bytes: &[u8]) -> io::Result<()> {
        self.write_detailed(bytes).await.map_err(|e| match e {
            WriteError::Closed => io::Error::new(io::ErrorKind::NotConnected, "the provider's input is closed"),
            WriteError::Write(e) | WriteError::Flush(e) => e,
        })
    }

    /// One newline-delimited JSON frame through `write`.
    pub(crate) async fn send(&self, frame: &Value) -> io::Result<()> {
        self.write(&line(frame)?).await
    }

    /// One frame through `write_detailed`.
    pub(crate) async fn send_detailed(&self, frame: &Value) -> Result<(), WriteError> {
        self.write_detailed(&line(frame).map_err(WriteError::Write)?).await
    }

    /// `send` as an owned future, for a task that must finish the write whoever started it.
    pub(crate) fn send_owned(&self, frame: &Value) -> impl Future<Output = io::Result<()>> + Send + 'static {
        let bytes = line(frame);
        let input = self.clone();
        async move { input.write(&bytes?).await }
    }

    /// Ends the input (EOF to the provider) once any write in flight has finished.
    pub(crate) async fn close(&self) {
        self.0.lock().await.take();
    }
}

/// Which step of a provider write failed.
#[derive(Debug)]
pub(crate) enum WriteError {
    /// No writer: the provider has no stdin, or it was closed.
    Closed,
    Write(io::Error),
    Flush(io::Error),
}

fn line(frame: &Value) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(frame)?;
    bytes.push(b'\n');
    Ok(bytes)
}
