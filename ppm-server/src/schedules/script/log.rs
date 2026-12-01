//! A script's log (`script-log.ts`): every line it prints, masked and cut to size, kept twice — in a
//! ring the UI reads live (per schedule, across restarts of an always-on child) and in the bounded
//! output of the run record.
use super::super::{run::Buffer, secrets::Masker};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const MAX_LINE_CHARS: usize = 4096;
const RING_SIZE: usize = 1000;
/// The longest line kept from a script's output; until its newline arrives a line is held in the server.
pub const MAX_READ_LINE_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub struct Ring {
    lines: VecDeque<(u64, String, String)>,
    seq: u64,
}
impl Ring {
    pub fn push(&mut self, text: String) {
        self.seq += 1;
        self.lines.push_back((self.seq, super::super::cron::to_iso(chrono::Utc::now()), text));
        while self.lines.len() > RING_SIZE {
            self.lines.pop_front();
        }
    }
    /// The number of the last line pushed; it starts again from 0 when the server does.
    pub fn last(&self) -> u64 {
        self.seq
    }
    /// Lines after `seq` (all of those still held when `seq` is 0).
    pub fn since(&self, seq: u64) -> Vec<Value> {
        self.lines.iter().filter(|l| l.0 > seq).map(|(seq, at, text)| json!({"seq":seq,"at":at,"text":text})).collect()
    }
}

pub type SharedRing = Arc<Mutex<Ring>>;

/// One run's log: what it prints goes to the schedule's ring and to this run's output.
pub struct RunLog {
    pub output: Mutex<Buffer>,
    pub lines: Mutex<usize>,
    ring: SharedRing,
    mask: Masker,
}
impl RunLog {
    pub fn new(ring: SharedRing, mask: Masker) -> Self {
        Self { output: Mutex::new(Buffer::default()), lines: Mutex::new(0), ring, mask }
    }
    /// Masked before it is cut, so a cut can never leave half a secret showing. A line already `cut`
    /// can end partway through a secret, so the mask hides that end too.
    pub fn push(&self, raw: &str, cut: bool) {
        let masked = self.mask.mask(raw, cut);
        let text = if cut || masked.encode_utf16().count() > MAX_LINE_CHARS {
            format!("{} … [line cut]", masked.chars().take(MAX_LINE_CHARS).collect::<String>())
        } else {
            masked
        };
        *self.lines.lock().unwrap() += 1;
        self.output.lock().unwrap().append(&format!("{text}\n"));
        self.ring.lock().unwrap().push(text);
    }
    pub fn text(&self) -> String {
        self.output.lock().unwrap().text()
    }
    pub fn count(&self) -> usize {
        *self.lines.lock().unwrap()
    }
}

/// `readLines`: calls `on_line` for each line of a byte stream, the last one included even without
/// a newline. A line longer than `max` is passed on as soon as it is that long, cut, with `cut` set,
/// and the rest of it is dropped up to its newline.
pub async fn read_lines(mut stream: impl AsyncRead + Unpin, mut on_line: impl FnMut(&str, bool), max: usize) {
    let (mut rest, mut dropping) = (Vec::<u8>::new(), false);
    let mut buf = vec![0u8; 8192];
    loop {
        let n = match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        rest.extend_from_slice(&buf[..n]);
        loop {
            let nl = rest.iter().position(|b| *b == b'\n');
            if dropping {
                match nl {
                    None => {
                        rest.clear();
                        break;
                    }
                    Some(i) => {
                        dropping = false;
                        rest.drain(..=i);
                    }
                }
            } else if nl.is_some_and(|i| i > max) || (nl.is_none() && rest.len() > max) {
                on_line(&String::from_utf8_lossy(&rest[..max]), true);
                dropping = true;
                rest.drain(..max);
            } else if let Some(i) = nl {
                let line = String::from_utf8_lossy(&rest[..i]).into_owned();
                on_line(line.strip_suffix('\r').unwrap_or(&line), false);
                rest.drain(..=i);
            } else {
                break;
            }
        }
    }
    if !rest.is_empty() && !dropping {
        let line = String::from_utf8_lossy(&rest).into_owned();
        on_line(line.strip_suffix('\r').unwrap_or(&line), false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lines_split_cut_and_keep_the_last() {
        let mut got = Vec::new();
        read_lines(&b"one\r\ntwo\nlong-line-here\nlast"[..], |l, c| got.push((l.to_owned(), c)), 8).await;
        assert_eq!(got, vec![("one".into(), false), ("two".into(), false), ("long-lin".into(), true), ("last".into(), false)]);
    }

    #[test]
    fn ring_numbers_lines_and_forgets_old_ones() {
        let mut r = Ring::default();
        for i in 0..1005 {
            r.push(format!("l{i}"));
        }
        assert_eq!(r.last(), 1005);
        assert_eq!(r.since(0).len(), 1000);
        assert_eq!(r.since(1003).len(), 2);
    }

    #[test]
    fn run_log_masks_before_cutting() {
        let ring: SharedRing = Default::default();
        let log = RunLog::new(ring.clone(), Masker::new(["hunter22"]));
        log.push("token hunter22 end", false);
        assert_eq!(log.text(), "token •••• end\n");
        assert_eq!(ring.lock().unwrap().since(0)[0]["text"], "token •••• end");
    }
}
