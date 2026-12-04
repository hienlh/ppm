//! Slice (d) Family 6b — what `ppm system` needs from a server-sent-events stream
//! (`sse-first-event.ts`, `b22b8718`): the n-th accepted frame of one event type within a time
//! limit. The caller ends the stream's session on the server afterwards (`release`), so the command
//! leaves no subscriber behind whatever happened here.

use super::{js_trim, jsc_json, js_value_string};
use crate::cli::http_loopback::LoopbackStream;
use serde_json::Value;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct SseFrame {
    pub event: String,
    pub data: String,
}

/// `new TextDecoder().decode(chunk, { stream: true })`: a character split between two chunks is
/// completed by the next one, and bytes that are no UTF-8 become U+FFFD.
#[derive(Default)]
pub(super) struct Utf8Stream {
    carry: Vec<u8>,
}

impl Utf8Stream {
    pub(super) fn push(&mut self, bytes: &[u8]) -> String {
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(bytes);
        let mut out = String::new();
        let mut rest: &[u8] = &data;
        loop {
            match std::str::from_utf8(rest) {
                Ok(text) => {
                    out.push_str(text);
                    break;
                }
                Err(e) => {
                    let (valid, after) = rest.split_at(e.valid_up_to());
                    out.push_str(std::str::from_utf8(valid).unwrap_or_default());
                    match e.error_len() {
                        None => {
                            self.carry = after.to_vec();
                            break;
                        }
                        Some(n) => {
                            out.push('\u{FFFD}');
                            rest = &after[n..];
                        }
                    }
                }
            }
        }
        out
    }
}

/// Splits what arrives into frames (`event:` and `data:` lines up to a blank line); a block with no
/// data line is no frame.
#[derive(Default)]
pub(super) struct FrameSplitter {
    decoder: Utf8Stream,
    buf: String,
}

impl FrameSplitter {
    pub(super) fn feed(&mut self, bytes: &[u8]) -> Vec<SseFrame> {
        self.buf.push_str(&self.decoder.push(bytes).replace("\r\n", "\n"));
        let mut frames = Vec::new();
        while let Some(cut) = self.buf.find("\n\n") {
            let block: String = self.buf[..cut].to_owned();
            self.buf.drain(..cut + 2);
            let mut event = "message".to_owned();
            let mut data: Vec<String> = Vec::new();
            for line in block.split('\n') {
                if let Some(rest) = line.strip_prefix("event:") {
                    event = js_trim(rest).to_owned();
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
                }
            }
            if !data.is_empty() {
                frames.push(SseFrame { event, data: data.join("\n") });
            }
        }
        frames
    }
}

/// How a read ended: the frame, or why not. `sid` is the session the stream opened with, which the
/// caller releases before it answers.
pub(super) struct SseRead {
    pub result: Result<Value, String>,
    pub sid: Option<String>,
}

/// The `n`-th (1-based) `event` frame of `stream` that `accept` takes, parsed as JSON.
pub(super) async fn read_sse_event(
    stream: &mut LoopbackStream,
    event: &str,
    n: usize,
    limit: Duration,
    accept: impl Fn(&Value) -> bool,
) -> SseRead {
    let deadline = Instant::now() + limit;
    let mut sid: Option<String> = None;
    let mut splitter = FrameSplitter::default();
    let mut seen = 0usize;
    let result = 'read: loop {
        let chunk = match timeout_at(deadline, stream.next_chunk()).await {
            Err(_) => {
                break Err(format!("No {event} arrived within {}s", (limit.as_millis() as f64 / 1000.0).round() as u64));
            }
            Ok(Err(e)) => break Err(e.to_string()),
            Ok(Ok(None)) => {
                break Err(format!(
                    "The stream ended before {} arrived",
                    if n > 1 { format!("{n} {event} frames") } else { format!("a {event}") }
                ));
            }
            Ok(Ok(Some(bytes))) => bytes,
        };
        for frame in splitter.feed(&chunk) {
            let data = match jsc_json::parse_exact(&frame.data).map(|(value, _)| value) {
                Ok(v) => v,
                Err(message) => break 'read Err(message),
            };
            if frame.event == "session" {
                if let Some(id) = data.get("sid").and_then(Value::as_str) {
                    sid = Some(id.to_owned());
                }
            } else if frame.event == "error" {
                break 'read Err(match data.get("error") {
                    None | Some(Value::Null) => "The stream reported an error".to_owned(),
                    Some(v) => js_value_string(v),
                });
            } else if frame.event == event && accept(&data) {
                seen += 1;
                if seen >= n {
                    break 'read Ok(data);
                }
            }
        }
    };
    SseRead { result, sid }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_split_on_blank_lines_and_a_block_without_data_is_none() {
        let mut s = FrameSplitter::default();
        let frames = s.feed(b"event: session\ndata: {\"sid\":\"a\"}\n\n: ping\n\nevent:snapshot\r\ndata:{\"ts\":1}\r\n\r\ndata: x\ndata:  y\n\n");
        assert_eq!(
            frames,
            vec![
                SseFrame { event: "session".into(), data: "{\"sid\":\"a\"}".into() },
                SseFrame { event: "snapshot".into(), data: "{\"ts\":1}".into() },
                SseFrame { event: "message".into(), data: "x\n y".into() },
            ]
        );
    }

    #[test]
    fn a_frame_and_a_character_can_arrive_in_pieces() {
        let bytes = "event: snapshot\ndata: \"é\"\n\n".as_bytes();
        let mut s = FrameSplitter::default();
        let mut frames = Vec::new();
        for b in bytes.chunks(1) {
            frames.extend(s.feed(b));
        }
        assert_eq!(frames, vec![SseFrame { event: "snapshot".into(), data: "\"é\"".into() }]);
    }

    #[test]
    fn a_carriage_return_split_from_its_line_feed_is_not_joined() {
        // `.replace(/\r\n/g, "\n")` runs on each chunk: a CR at the end of one chunk stays one.
        let mut s = FrameSplitter::default();
        assert!(s.feed(b"data: a\r").is_empty());
        assert!(s.feed(b"\n\r").is_empty());
        assert_eq!(s.feed(b"\n\n"), vec![SseFrame { event: "message".into(), data: "a\r".into() }]);
    }

    #[test]
    fn invalid_bytes_become_replacement_characters() {
        let mut d = Utf8Stream::default();
        assert_eq!(d.push(b"a\xFFb"), "a\u{FFFD}b");
        assert_eq!(d.push(&[0xC3]), "");
        assert_eq!(d.push(&[0xA9]), "é");
    }

    #[test]
    fn an_event_name_is_trimmed_like_javascript() {
        let mut s = FrameSplitter::default();
        let frames = s.feed("event: \u{FEFF} snapshot \u{A0}\ndata: 1\n\n".as_bytes());
        assert_eq!(frames[0].event, "snapshot");
    }
}
