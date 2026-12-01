//! A viewer WebSocket as a [`FrameLink`]: every protocol frame is one binary message. Works over
//! the service's TLS stream and over plain loopback TCP (the developer mode).

use crate::frame_link::FrameLink;
use crate::sealed_frame::MAX_VIEWER_FRAME;
use rustls::{ServerConnection, StreamOwned};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;
use tungstenite::protocol::{Role, WebSocketConfig};
use tungstenite::{Message, WebSocket};

/// A stream whose reads can be given a timeout, so `recv` can return when nothing arrived.
pub trait TimedStream: Read + Write {
    fn set_read_wait(&self, wait: Duration);
}

impl TimedStream for TcpStream {
    fn set_read_wait(&self, wait: Duration) {
        let _ = self.set_read_timeout(Some(wait));
    }
}

impl TimedStream for StreamOwned<ServerConnection, TcpStream> {
    fn set_read_wait(&self, wait: Duration) {
        let _ = self.sock.set_read_timeout(Some(wait));
    }
}

pub struct WsLink<S: TimedStream> {
    ws: WebSocket<S>,
}

impl<S: TimedStream> WsLink<S> {
    /// Wrap a stream that has already answered the upgrade request.
    pub fn new(stream: S) -> Self {
        let config = WebSocketConfig::default().max_message_size(Some(MAX_VIEWER_FRAME)).max_frame_size(Some(MAX_VIEWER_FRAME));
        Self { ws: WebSocket::from_raw_socket(stream, Role::Server, Some(config)) }
    }

    fn limit_to(&mut self, bytes: usize) {
        self.ws.set_config(|c| *c = c.max_message_size(Some(bytes)).max_frame_size(Some(bytes)));
    }

    pub fn close(&mut self) {
        let _ = self.ws.close(None);
        let _ = self.ws.flush();
    }
}

fn gone(why: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::BrokenPipe, why.to_string())
}

impl<S: TimedStream> FrameLink for WsLink<S> {
    fn set_limit(&mut self, bytes: usize) {
        self.limit_to(bytes);
    }

    fn send(&mut self, frame: &[u8]) -> std::io::Result<()> {
        self.ws.send(Message::binary(frame.to_vec())).map_err(|e| gone(&e.to_string()))
    }

    fn recv(&mut self, wait: Duration) -> std::io::Result<Option<Vec<u8>>> {
        self.ws.get_ref().set_read_wait(wait.max(Duration::from_millis(1)));
        match self.ws.read() {
            Ok(Message::Binary(b)) => Ok(Some(b.to_vec())),
            // The protocol is binary only; a text message is a viewer that does not speak it.
            Ok(Message::Text(_)) => Err(gone("text message on a binary protocol")),
            Ok(Message::Close(_)) => Err(gone("viewer closed")),
            Ok(_) => {
                // Ping: tungstenite queues the pong; flushing sends it.
                let _ = self.ws.flush();
                Ok(None)
            }
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(None),
            Err(e) => Err(gone(&e.to_string())),
        }
    }
}
