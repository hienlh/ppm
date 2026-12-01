//! The direct port's WebSocket as a [`FrameLink`]: every protocol frame is one binary message.

use crate::frame_link::FrameLink;
use crate::sealed_frame::MAX_VIEWER_FRAME;
use rustls::{ServerConnection, StreamOwned};
use std::net::TcpStream;
use std::time::Duration;
use tungstenite::protocol::{Role, WebSocketConfig};
use tungstenite::{Message, WebSocket};

pub struct WsLink {
    ws: WebSocket<StreamOwned<ServerConnection, TcpStream>>,
}

impl WsLink {
    /// Wrap a stream that has already answered the upgrade request.
    pub fn new(stream: StreamOwned<ServerConnection, TcpStream>) -> Self {
        let config = WebSocketConfig::default().max_message_size(Some(MAX_VIEWER_FRAME)).max_frame_size(Some(MAX_VIEWER_FRAME));
        Self { ws: WebSocket::from_raw_socket(stream, Role::Server, Some(config)) }
    }

    pub fn close(&mut self) {
        let _ = self.ws.close(None);
        let _ = self.ws.flush();
    }
}

fn gone(why: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::BrokenPipe, why.to_string())
}

impl FrameLink for WsLink {
    fn send(&mut self, frame: &[u8]) -> std::io::Result<()> {
        self.ws.send(Message::binary(frame.to_vec())).map_err(|e| gone(&e.to_string()))
    }

    fn recv(&mut self, wait: Duration) -> std::io::Result<Option<Vec<u8>>> {
        let _ = self.ws.get_ref().sock.set_read_timeout(Some(wait.max(Duration::from_millis(1))));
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
