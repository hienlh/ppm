//! `ppm chat stop`, `send` and `resume` (`chat-cmd-stop.ts`, `chat-cmd.ts`): the commands that talk
//! to a chat's running turn, through the chat socket of the running PPM — the one PPM's own tabs use.
//!
//! The reference runs `send` and `resume` with the provider inside the CLI process, so they work
//! with no PPM at all; here a turn belongs to the server, so both need a running PPM and say so when
//! there is none (docs/deviations.md). With one, they print what the reference prints for the same
//! events: text as it arrives, `[Tool: <name>]`, errors on stderr, and for `resume` the y/n question
//! for every tool that asks.

use super::chat_list::claude_sessions;
use super::project_ctx::{encode_uri_component, fail, resolve_chat_target, ChatTarget, C_DIM, C_GREEN, C_RED, C_RESET, C_YELLOW};
use super::schedule::slice16;
use crate::cli::{
    client::{CliClient, CliContext, ClientError},
    slice_d::{
        cmdr::{Cmd, Matches},
        js_value_string,
    },
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{tcp::OwnedReadHalf, tcp::OwnedWriteHalf, TcpStream};

const C_BOLD: &str = "\x1b[1m";
const C_BLUE: &str = "\x1b[34m";
const C_MAGENTA: &str = "\x1b[35m";
const STOP_WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(250);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn send_command() -> Cmd {
    Cmd::new("send <session-id> <message>", "Send a message and stream response to stdout").opt("-p, --project <name>", "Project name or path")
}

pub(super) fn resume_command() -> Cmd {
    Cmd::new("resume <session-id>", "Resume an interactive chat session").opt("-p, --project <name>", "Project name or path")
}

// ---------------------------------------------------------------------------------------------
// A client for the chat socket: the handshake, text frames in and out, pings answered.
// ---------------------------------------------------------------------------------------------

struct ChatSocket {
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
}

impl ChatSocket {
    /// Opens `/ws/project/<project>/chat/<id>` on the running PPM as a client with no screen
    /// (`?viewer=0`), so the server never hands it a request meant for the device the user watches.
    async fn open(client: &mut CliClient, t: &ChatTarget) -> Result<ChatSocket, ClientError> {
        let ep = client.socket_endpoint().await?;
        let mut query = format!("viewer=0{}", provider_query(t));
        if let Some(token) = &ep.token {
            query.push_str(&format!("&token={}", encode_uri_component(token)));
        }
        let path = format!(
            "/ws/project/{}/chat/{}?{query}",
            encode_uri_component(&t.project),
            encode_uri_component(&t.id)
        );
        let refused = |why: String| ClientError::ServerRefused(format!("Could not open the chat socket: {why}"));
        let mut stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((ep.connect_host.as_str(), ep.port)))
            .await
            .map_err(|_| ClientError::ServerRefused("The chat socket did not open in time".into()))?
            .map_err(|e| refused(e.to_string()))?;
        let key = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, uuid::Uuid::new_v4().as_bytes());
        let handshake = format!(
            "GET {path} HTTP/1.1\r\nHost: {}:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n",
            ep.url_host, ep.port
        );
        stream.write_all(handshake.as_bytes()).await.map_err(|e| refused(e.to_string()))?;
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 16384 {
                return Err(refused("the handshake answer is too long".into()));
            }
            tokio::time::timeout(CONNECT_TIMEOUT, stream.read_exact(&mut byte))
                .await
                .map_err(|_| ClientError::ServerRefused("The chat socket did not open in time".into()))?
                .map_err(|e| refused(e.to_string()))?;
            head.push(byte[0]);
        }
        let status = String::from_utf8_lossy(&head);
        if !status.starts_with("HTTP/1.1 101") {
            return Err(refused(status.lines().next().unwrap_or("").to_owned()));
        }
        Ok(ChatSocket::from_stream(stream))
    }

    fn from_stream(stream: TcpStream) -> ChatSocket {
        let (reader, writer) = stream.into_split();
        ChatSocket { reader, writer }
    }

    async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
        let mut frame = vec![0x80 | opcode];
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len <= 0xffff {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask: [u8; 4] = uuid::Uuid::new_v4().as_bytes()[..4].try_into().expect("four bytes");
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
        self.writer.write_all(&frame).await?;
        self.writer.flush().await
    }

    async fn send_json(&mut self, v: &Value) -> std::io::Result<()> {
        self.write_frame(0x1, v.to_string().as_bytes()).await
    }

    /// The next JSON message the server sends; `None` once the socket is closed.
    async fn next_json(&mut self) -> Option<Value> {
        let mut text: Vec<u8> = Vec::new();
        loop {
            let mut head = [0u8; 2];
            self.reader.read_exact(&mut head).await.ok()?;
            let (fin, op, masked, code) = (head[0] & 0x80 != 0, head[0] & 0x0f, head[1] & 0x80 != 0, head[1] & 0x7f);
            let len = match code {
                0..=125 => code as usize,
                126 => {
                    let mut b = [0u8; 2];
                    self.reader.read_exact(&mut b).await.ok()?;
                    u16::from_be_bytes(b) as usize
                }
                _ => {
                    let mut b = [0u8; 8];
                    self.reader.read_exact(&mut b).await.ok()?;
                    usize::try_from(u64::from_be_bytes(b)).ok().filter(|n| *n <= 64 * 1024 * 1024)?
                }
            };
            let mask = if masked {
                let mut m = [0u8; 4];
                self.reader.read_exact(&mut m).await.ok()?;
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len];
            self.reader.read_exact(&mut payload).await.ok()?;
            if let Some(m) = mask {
                payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= m[i & 3]);
            }
            match op {
                0x8 => return None,
                0x9 => {
                    self.write_frame(0xA, &payload).await.ok()?;
                }
                0x1 | 0x0 => {
                    text.extend_from_slice(&payload);
                    if fin {
                        match serde_json::from_slice::<Value>(&text) {
                            Ok(v) => return Some(v),
                            Err(_) => text.clear(),
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Closes after a short grace: closing at once after a send can drop the frame before it leaves.
    async fn close(mut self) {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = self.write_frame(0x8, &[]).await;
    }
}

fn provider_query(t: &ChatTarget) -> String {
    t.provider_id
        .as_deref()
        .filter(|p| !p.is_empty())
        .map(|p| format!("&providerId={}", encode_uri_component(p)))
        .unwrap_or_default()
}

/// "Needs a running PPM", for the commands whose turn is the server's.
fn needs_server(command: &str) -> ! {
    fail(&format!(
        "`ppm chat {command}` needs a running PPM: a chat's turn runs in the server. Start PPM (`ppm start`) and run this again."
    ))
}

// ---------------------------------------------------------------------------------------------
// stop
// ---------------------------------------------------------------------------------------------

async fn is_running(client: &mut CliClient, t: &ChatTarget) -> Result<bool, ClientError> {
    let path = format!("/project/{}/chat/sessions/running", encode_uri_component(&t.project));
    let running = client.request("GET", &path, None, super::project_ctx::DEFAULT_TIMEOUT).await?;
    Ok(running.as_array().is_some_and(|rows| rows.iter().any(|s| s["sessionId"].as_str() == Some(t.id.as_str()))))
}

/// Stops a chat's running turn through the chat socket's own stop frame, then waits for the server
/// to report the turn over. A chat with no turn running, or no PPM at all, has nothing to stop.
pub(super) async fn stop(client: &mut CliClient, t: &ChatTarget) {
    let running = match is_running(client, t).await {
        Ok(r) => r,
        Err(ClientError::ServerDown(_)) => {
            println!("{C_DIM}No PPM is running, so no turn is running.{C_RESET}");
            return;
        }
        Err(e) => fail(&e.to_string()),
    };
    if !running {
        println!("{C_DIM}No turn is running in {}.{C_RESET}", t.id);
        return;
    }
    let mut socket = ChatSocket::open(client, t).await.unwrap_or_else(|e| fail(&e.to_string()));
    if socket.send_json(&json!({ "type": "cancel" })).await.is_err() {
        fail("The chat socket closed before the stop was sent (code 1006)");
    }
    socket.close().await;
    let deadline = tokio::time::Instant::now() + STOP_WAIT;
    loop {
        match is_running(client, t).await {
            Ok(false) => break,
            Ok(true) => {}
            Err(e) => fail(&e.to_string()),
        }
        if tokio::time::Instant::now() >= deadline {
            fail(&format!("Asked {} to stop, but its turn is still running after {} s", t.id, STOP_WAIT.as_secs()));
        }
        tokio::time::sleep(POLL).await;
    }
    println!("{C_GREEN}Stopped:{C_RESET} {}", t.id);
}

// ---------------------------------------------------------------------------------------------
// send and resume
// ---------------------------------------------------------------------------------------------

/// The chat `send` and `resume` name: a full id or the start of one, among the sessions `chat list`
/// shows, as the reference finds it; its project is the one PPM recorded (or `-p`).
fn find_target(client: &CliClient, m: &Matches) -> ChatTarget {
    let wanted = m.arg(0).unwrap_or_default();
    let ctx = client.context();
    let found = claude_sessions(ctx).into_iter().find(|s| s.id == wanted || s.id.starts_with(wanted));
    let Some(found) = found else { fail(&format!("Session not found: {wanted}")) };
    resolve_chat_target(ctx, &found.id, m.value("--project")).unwrap_or_else(|e| fail(&e))
}

/// Lines of standard input, read on a thread of their own (tokio's stdin is not built in here).
struct StdinLines {
    rx: tokio::sync::mpsc::UnboundedReceiver<String>,
}

impl StdinLines {
    fn start() -> StdinLines {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        StdinLines { rx }
    }

    async fn next_line(&mut self) -> Option<String> {
        self.rx.recv().await
    }
}

/// What one turn's events print. `ask` answers a tool's question (`resume`); `send` has none.
struct Printer {
    out: Box<dyn std::io::Write + Send>,
}

impl Printer {
    fn stdout() -> Printer {
        Printer { out: Box::new(std::io::stdout()) }
    }

    fn write(&mut self, s: &str) {
        let _ = self.out.write_all(s.as_bytes());
        let _ = self.out.flush();
    }
}

/// Streams one turn: waits for the server to accept the message, then prints its events until the
/// turn is done. Returns false when the socket closed before that.
async fn stream_turn(
    socket: &mut ChatSocket,
    message: &str,
    approvals: &mut Option<&mut StdinLines>,
    printer: &mut Printer,
) -> bool {
    let client_id = uuid::Uuid::new_v4().to_string();
    if socket.send_json(&json!({ "type": "message", "content": message, "clientMessageId": client_id })).await.is_err() {
        return false;
    }
    let mut accepted = false;
    while let Some(event) = socket.next_json().await {
        let kind = event["type"].as_str().unwrap_or("");
        if kind == "message_accepted" && event["clientMessageId"].as_str() == Some(client_id.as_str()) {
            accepted = true;
            continue;
        }
        if kind == "error" {
            let message = event["message"].as_str().map(str::to_owned).unwrap_or_else(|| js_value_string(&event["message"]));
            eprint!("\n{C_RED}Error: {message}{C_RESET}\n");
            if !accepted {
                // A refusal before the message was taken has no turn behind it to wait for.
                return true;
            }
            continue;
        }
        if !accepted {
            continue;
        }
        match kind {
            "text" => printer.write(event["content"].as_str().unwrap_or("")),
            "tool_use" => printer.write(&format!("\n{C_DIM}[Tool: {}]{C_RESET}\n", js_value_string(&event["tool"]))),
            "approval_request" => {
                if let Some(lines) = approvals.as_mut() {
                    let request_id = event["requestId"].clone();
                    let tool = js_value_string(&event["tool"]);
                    let input = match &event["input"] {
                        Value::Object(_) | Value::Array(_) => event["input"].to_string(),
                        other => js_value_string(other),
                    };
                    printer.write(&format!(
                        "{C_YELLOW}[Tool: {tool}]{C_RESET} {C_DIM}{}{C_RESET}\nAllow? (y/n): ",
                        slice16(&input, 80)
                    ));
                    let answer = lines.next_line().await.unwrap_or_default().to_lowercase();
                    let approved = answer == "y" || answer == "yes";
                    let _ = socket.send_json(&json!({ "type": "approval_response", "requestId": request_id, "approved": approved })).await;
                    if !approved {
                        printer.write(&format!("{C_YELLOW}[Tool denied]{C_RESET}\n"));
                    }
                }
            }
            "done" => {
                printer.write("\n");
                return true;
            }
            _ => {}
        }
    }
    false
}

pub(super) async fn send(ctx: CliContext, m: &Matches) {
    let mut client = CliClient::new(ctx);
    let t = find_target(&client, m);
    let mut socket = match ChatSocket::open(&mut client, &t).await {
        Ok(s) => s,
        Err(ClientError::ServerDown(_)) => needs_server("send"),
        Err(e) => fail(&e.to_string()),
    };
    let mut printer = Printer::stdout();
    stream_turn(&mut socket, m.arg(1).unwrap_or_default(), &mut None, &mut printer).await;
    socket.close().await;
}

pub(super) async fn resume(ctx: CliContext, m: &Matches) {
    let mut client = CliClient::new(ctx);
    let t = find_target(&client, m);
    let mut socket = match ChatSocket::open(&mut client, &t).await {
        Ok(s) => s,
        Err(ClientError::ServerDown(_)) => needs_server("resume"),
        Err(e) => fail(&e.to_string()),
    };
    println!("{C_GREEN}Resuming session:{C_RESET} {}", t.id);
    println!("{C_DIM}Type your message and press Enter. Ctrl+C to exit.{C_RESET}\n");
    let mut printer = Printer::stdout();
    let mut lines = StdinLines::start();
    loop {
        printer.write(&format!("{C_BOLD}{C_BLUE}You:{C_RESET} "));
        let Some(line) = lines.next_line().await else { break };
        let text = crate::basic::appearance::js_trim(&line);
        if text.is_empty() {
            continue;
        }
        printer.write(&format!("{C_BOLD}{C_MAGENTA}Claude:{C_RESET} "));
        let mut approvals = Some(&mut lines);
        if !stream_turn(&mut socket, text, &mut approvals, &mut printer).await {
            eprintln!("\n{C_RED}Error:{C_RESET} The chat socket closed");
            break;
        }
    }
    println!("\n{C_DIM}Session ended.{C_RESET}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Capture {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    /// An unmasked server text frame.
    fn server_frame(v: &Value) -> Vec<u8> {
        let payload = v.to_string().into_bytes();
        let mut f = vec![0x81];
        match payload.len() {
            n if n < 126 => f.push(n as u8),
            n => {
                f.push(126);
                f.extend_from_slice(&(n as u16).to_be_bytes());
            }
        }
        f.extend(payload);
        f
    }

    /// Reads one masked client frame and returns its JSON text.
    async fn read_client_json(s: &mut TcpStream) -> Value {
        let mut head = [0u8; 2];
        s.read_exact(&mut head).await.unwrap();
        assert!(head[1] & 0x80 != 0, "client frames are masked");
        let len = match head[1] & 0x7f {
            126 => {
                let mut b = [0u8; 2];
                s.read_exact(&mut b).await.unwrap();
                u16::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mut mask = [0u8; 4];
        s.read_exact(&mut mask).await.unwrap();
        let mut payload = vec![0u8; len];
        s.read_exact(&mut payload).await.unwrap();
        payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i & 3]);
        serde_json::from_slice(&payload).unwrap()
    }

    async fn pair() -> (ChatSocket, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client, server) = tokio::join!(TcpStream::connect(addr), listener.accept());
        (ChatSocket::from_stream(client.unwrap()), server.unwrap().0)
    }

    fn printer() -> (Printer, Capture) {
        let cap = Capture::default();
        (Printer { out: Box::new(cap.clone()) }, cap)
    }

    #[tokio::test]
    async fn a_turn_prints_text_tools_and_errors_in_order() {
        let (mut socket, mut server) = pair().await;
        let (mut p, cap) = printer();
        let fake = tokio::spawn(async move {
            let sent = read_client_json(&mut server).await;
            assert_eq!(sent["type"], "message");
            assert_eq!(sent["content"], "hi \u{e9}");
            let id = sent["clientMessageId"].clone();
            // Events before the acceptance belong to another client's message and print nothing.
            for e in [
                json!({"type": "text", "content": "ignored"}),
                json!({"type": "message_accepted", "clientMessageId": id}),
                json!({"type": "text", "content": "Hel"}),
                json!({"type": "text", "content": "lo"}),
                json!({"type": "tool_use", "tool": "Bash", "input": {}}),
                json!({"type": "error", "message": "boom"}),
                json!({"type": "done"}),
            ] {
                server.write_all(&server_frame(&e)).await.unwrap();
            }
            server
        });
        assert!(stream_turn(&mut socket, "hi \u{e9}", &mut None, &mut p).await);
        let _ = fake.await.unwrap();
        assert_eq!(cap.text(), format!("Hello\n{C_DIM}[Tool: Bash]{C_RESET}\n\n"));
    }

    #[tokio::test]
    async fn an_error_before_acceptance_ends_the_turn() {
        let (mut socket, mut server) = pair().await;
        let (mut p, cap) = printer();
        let fake = tokio::spawn(async move {
            read_client_json(&mut server).await;
            server.write_all(&server_frame(&json!({"type": "error", "message": "busy"}))).await.unwrap();
            server
        });
        assert!(stream_turn(&mut socket, "x", &mut None, &mut p).await);
        let _ = fake.await.unwrap();
        assert_eq!(cap.text(), "");
    }

    #[tokio::test]
    async fn a_closed_socket_before_done_is_reported() {
        let (mut socket, mut server) = pair().await;
        let (mut p, _cap) = printer();
        let fake = tokio::spawn(async move {
            let sent = read_client_json(&mut server).await;
            let id = sent["clientMessageId"].clone();
            server.write_all(&server_frame(&json!({"type": "message_accepted", "clientMessageId": id}))).await.unwrap();
            // dropped: the socket closes with no done
        });
        assert!(!stream_turn(&mut socket, "x", &mut None, &mut p).await);
        fake.await.unwrap();
    }

    #[tokio::test]
    async fn a_tool_that_asks_is_answered_from_stdin_lines() {
        for (answer, approved, denied_line) in [("YES", true, false), ("n", false, true), ("", false, true)] {
            let (mut socket, mut server) = pair().await;
            let (mut p, cap) = printer();
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            tx.send(answer.to_owned()).unwrap();
            let mut lines = StdinLines { rx };
            let fake = tokio::spawn(async move {
                let sent = read_client_json(&mut server).await;
                let id = sent["clientMessageId"].clone();
                let long = "x".repeat(100);
                for e in [
                    json!({"type": "message_accepted", "clientMessageId": id}),
                    json!({"type": "approval_request", "requestId": "r1", "tool": "Bash", "input": {"command": long}}),
                ] {
                    server.write_all(&server_frame(&e)).await.unwrap();
                }
                let reply = read_client_json(&mut server).await;
                server.write_all(&server_frame(&json!({"type": "done"}))).await.unwrap();
                (reply, server)
            });
            let mut approvals = Some(&mut lines);
            assert!(stream_turn(&mut socket, "x", &mut approvals, &mut p).await);
            let (reply, _server) = fake.await.unwrap();
            assert_eq!(reply, json!({"type": "approval_response", "requestId": "r1", "approved": approved}));
            let out = cap.text();
            assert!(out.starts_with(&format!("{C_YELLOW}[Tool: Bash]{C_RESET} {C_DIM}{{\"command\":\"xxxx")), "{out:?}");
            assert!(out.contains(&format!("{C_RESET}\nAllow? (y/n): ")));
            assert_eq!(out.contains("[Tool denied]"), denied_line);
        }
    }

    #[tokio::test]
    async fn frames_are_masked_and_pings_answered() {
        let (mut socket, mut server) = pair().await;
        socket.send_json(&json!({"type": "cancel"})).await.unwrap();
        assert_eq!(read_client_json(&mut server).await, json!({"type": "cancel"}));
        // A ping, then a text message split in two frames.
        server.write_all(&[0x89, 0x02, b'h', b'i']).await.unwrap();
        let mut body = br#"{"a":"#.to_vec();
        let mut first = vec![0x01, body.len() as u8];
        first.append(&mut body);
        server.write_all(&first).await.unwrap();
        server.write_all(&[0x80, 0x02, b'1', b'}']).await.unwrap();
        assert_eq!(socket.next_json().await, Some(json!({"a": 1})));
        let mut pong = [0u8; 2];
        server.read_exact(&mut pong).await.unwrap();
        assert_eq!(pong[0], 0x8A);
        server.write_all(&[0x88, 0x00]).await.unwrap();
        assert_eq!(socket.next_json().await, None);
    }
}
