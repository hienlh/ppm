//! One viewer connection, seen as whole frames: the direct WebSocket and a relay pipe record stream
//! both look like this to the handshake and the session loop.

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

pub trait FrameLink {
    fn send(&mut self, frame: &[u8]) -> std::io::Result<()>;
    /// The next frame, `Ok(None)` if none arrived within `wait`; an error when the connection is over.
    fn recv(&mut self, wait: Duration) -> std::io::Result<Option<Vec<u8>>>;
    /// The largest frame accepted from now on: small before the viewer has signed in, so an
    /// unauthenticated peer cannot make the service take in a megabyte.
    fn set_limit(&mut self, _bytes: usize) {}
}

/// Two ends of an in-memory connection, for tests.
pub struct MemoryLink {
    tx: Sender<Vec<u8>>,
    rx: Receiver<Vec<u8>>,
}

pub fn memory_pair() -> (MemoryLink, MemoryLink) {
    let (a_tx, b_rx) = channel();
    let (b_tx, a_rx) = channel();
    (MemoryLink { tx: a_tx, rx: a_rx }, MemoryLink { tx: b_tx, rx: b_rx })
}

impl FrameLink for MemoryLink {
    fn send(&mut self, frame: &[u8]) -> std::io::Result<()> {
        self.tx.send(frame.to_vec()).map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "peer gone"))
    }

    fn recv(&mut self, wait: Duration) -> std::io::Result<Option<Vec<u8>>> {
        match self.rx.recv_timeout(wait) {
            Ok(f) => Ok(Some(f)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "peer gone")),
        }
    }
}
