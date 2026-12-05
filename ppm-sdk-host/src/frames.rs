//! The SDK host's wire format (docs/design/sdk-host.md §2): one JSON object per `\n`-terminated line. A frame whose
//! UTF-8 JSON is over [`PIECE`] bytes travels as `frag` lines, each carrying the base64 of a slice of the frame's
//! **bytes**, so a cut inside a multi-byte character or a surrogate pair is harmless: nothing is decoded as text
//! before the bytes are joined. Fragments of different stream keys interleave one line at a time; one key's frames
//! keep their order. `scripts/sdk-host/frames.ts` is the host's half of the same rules.

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};

/// Bytes of a frame per fragment.
pub const PIECE: usize = 3 * 1024 * 1024;
/// Longest line either side accepts: a fragment line is `PIECE * 4/3` plus its envelope.
pub const MAX_LINE: usize = 8 * 1024 * 1024;
/// A reassembled frame must be shorter than this: 1 GiB − 1 bytes at most.
pub const MAX_FRAME: usize = 1 << 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    /// A line over [`MAX_LINE`]: a protocol error, the host is restarted.
    LineTooLong,
    /// A line that is not JSON, or a `frag` without its fields.
    BadFrame(String),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LineTooLong => write!(f, "line over {MAX_LINE} bytes"),
            Self::BadFrame(why) => write!(f, "unreadable frame: {why}"),
        }
    }
}

/// Splits a byte stream into lines, refusing one longer than [`MAX_LINE`] before it is buffered whole.
#[derive(Default)]
pub struct LineReader {
    partial: Vec<u8>,
}

impl LineReader {
    /// Appends every complete line in `chunk` (without its `\n`) to `out`.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<Vec<u8>>) -> Result<(), FrameError> {
        let mut start = 0;
        while let Some(at) = memchr::memchr(b'\n', &chunk[start..]) {
            let piece = &chunk[start..start + at];
            if self.partial.len() + piece.len() > MAX_LINE {
                return Err(FrameError::LineTooLong);
            }
            if self.partial.is_empty() {
                out.push(piece.to_vec());
            } else {
                let mut line = std::mem::take(&mut self.partial);
                line.extend_from_slice(piece);
                out.push(line);
            }
            start += at + 1;
        }
        let rest = &chunk[start..];
        if self.partial.len() + rest.len() > MAX_LINE {
            return Err(FrameError::LineTooLong);
        }
        self.partial.extend_from_slice(rest);
        Ok(())
    }
}

/// What a line amounts to once fragments are joined.
#[derive(Debug, PartialEq)]
pub enum Received {
    Frame(Value),
    /// A frame reached [`MAX_FRAME`]: its pieces were dropped. `key` names whose frame it was (`id:<n>`, `q:<id>`).
    TooLarge { key: String },
}

/// What a line amounts to before a joined frame is parsed: see [`Reassembler::push_raw`].
#[derive(Debug, PartialEq)]
pub enum Raw {
    Frame(Value),
    /// The bytes of a frame that came in fragments, under the stream key its sender named.
    Joined { key: String, bytes: Vec<u8> },
    TooLarge { key: String },
}

struct Partial {
    key: String,
    bytes: Vec<u8>,
    over: bool,
}

/// Joins `frag` lines back into frames: one buffer per fragment id, bytes joined before the frame is parsed.
pub struct Reassembler {
    open: HashMap<u64, Partial>,
    limit: usize,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::with_limit(MAX_FRAME)
    }
}

/// Exact decoded size of padded base64 text.
fn decoded_len(text: &str) -> usize {
    let pad = text.bytes().rev().take_while(|b| *b == b'=').count().min(2);
    (text.len() / 4 * 3).saturating_sub(pad)
}

impl Reassembler {
    pub fn with_limit(limit: usize) -> Self {
        Self { open: HashMap::new(), limit }
    }

    pub fn push(&mut self, line: &[u8]) -> Result<Option<Received>, FrameError> {
        Ok(match self.push_raw(line)? {
            None => None,
            Some(Raw::Frame(v)) => Some(Received::Frame(v)),
            Some(Raw::TooLarge { key }) => Some(Received::TooLarge { key }),
            Some(Raw::Joined { bytes, .. }) => {
                Some(Received::Frame(serde_json::from_slice(&bytes).map_err(|e| FrameError::BadFrame(e.to_string()))?))
            }
        })
    }

    /// As [`push`](Self::push), but a frame that came in fragments is handed back as its joined bytes, unparsed,
    /// so the caller can parse a large one off its reading task (review a35c4c05, a).
    pub fn push_raw(&mut self, line: &[u8]) -> Result<Option<Raw>, FrameError> {
        let value: Value = serde_json::from_slice(line).map_err(|e| FrameError::BadFrame(e.to_string()))?;
        if value.get("t").and_then(Value::as_str) != Some("frag") {
            return Ok(Some(Raw::Frame(value)));
        }
        let bad = |what: &str| FrameError::BadFrame(format!("frag without {what}"));
        let f = value.get("f").and_then(Value::as_u64).ok_or_else(|| bad("f"))?;
        let data = value.get("data").and_then(Value::as_str).ok_or_else(|| bad("data"))?;
        let last = value.get("last").and_then(Value::as_bool).ok_or_else(|| bad("last"))?;
        let entry = self.open.entry(f).or_insert_with(|| Partial {
            key: value.get("k").and_then(Value::as_str).unwrap_or_default().to_owned(),
            bytes: Vec::new(),
            over: false,
        });
        let mut result = None;
        if !entry.over {
            if entry.bytes.len() + decoded_len(data) >= self.limit {
                entry.over = true;
                entry.bytes = Vec::new();
                result = Some(Raw::TooLarge { key: entry.key.clone() });
            } else {
                STANDARD.decode_vec(data, &mut entry.bytes).map_err(|e| FrameError::BadFrame(e.to_string()))?;
            }
        }
        if last {
            let entry = self.open.remove(&f).expect("entry inserted above");
            if !entry.over {
                result = Some(Raw::Joined { key: entry.key, bytes: entry.bytes });
            }
        }
        Ok(result)
    }

    /// Fragments still being joined (dropped with the reassembler when the host restarts).
    pub fn open_count(&self) -> usize {
        self.open.len()
    }
}

/// The lines of one frame: itself, or its fragments, made one at a time so a 1 GiB frame is never base64'd whole.
struct FrameLines {
    bytes: Vec<u8>,
    key: String,
    off: usize,
    f: Option<u64>,
    done: bool,
}

impl FrameLines {
    fn next_line(&mut self, next_f: &mut u64) -> Option<Vec<u8>> {
        if self.done {
            return None;
        }
        if self.bytes.len() <= PIECE {
            self.done = true;
            let mut line = std::mem::take(&mut self.bytes);
            line.push(b'\n');
            return Some(line);
        }
        let f = *self.f.get_or_insert_with(|| {
            *next_f += 1;
            *next_f
        });
        let end = (self.off + PIECE).min(self.bytes.len());
        let last = end == self.bytes.len();
        let head = format!(
            r#"{{"t":"frag","f":{f},"k":{},"last":{last},"data":""#,
            Value::String(self.key.clone())
        );
        let mut line = Vec::with_capacity(head.len() + (end - self.off).div_ceil(3) * 4 + 3);
        line.extend_from_slice(head.as_bytes());
        let at = line.len();
        line.resize(at + (end - self.off).div_ceil(3) * 4, 0);
        let written = STANDARD.encode_slice(&self.bytes[self.off..end], &mut line[at..]).expect("sized above");
        line.truncate(at + written);
        line.extend_from_slice(b"\"}\n");
        self.off = end;
        if last {
            self.done = true;
            self.bytes = Vec::new();
        }
        Some(line)
    }
}

/// The frame was [`MAX_FRAME`] bytes or more and was not queued.
#[derive(Debug, PartialEq, Eq)]
pub struct TooLarge;

/// Frames queued per stream key, handed out one line at a time in turns between keys: a small frame waits behind
/// at most one fragment line of another key, and a key's frames go out in the order they were queued.
pub struct Interleaver {
    queues: HashMap<String, VecDeque<FrameLines>>,
    order: Vec<String>,
    turn: usize,
    next_f: u64,
    limit: usize,
}

impl Default for Interleaver {
    fn default() -> Self {
        Self::with_limit(MAX_FRAME)
    }
}

impl Interleaver {
    pub fn with_limit(limit: usize) -> Self {
        Self { queues: HashMap::new(), order: Vec::new(), turn: 0, next_f: 0, limit }
    }

    /// Queues a frame's UTF-8 JSON under `key`.
    pub fn push(&mut self, key: String, bytes: Vec<u8>) -> Result<(), TooLarge> {
        if bytes.len() >= self.limit {
            return Err(TooLarge);
        }
        let queue = self.queues.entry(key.clone()).or_insert_with(|| {
            self.order.push(key.clone());
            VecDeque::new()
        });
        queue.push_back(FrameLines { bytes, key, off: 0, f: None, done: false });
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// The next bytes to write, taking turns between keys. A turn is one fragment line of a large frame, or as many
    /// of a key's queued single-line frames as fit in one [`PIECE`]: a key's Nth small frame waits behind at most
    /// one fragment of another key, not N (review a35c4c05, b).
    pub fn next_line(&mut self) -> Option<Vec<u8>> {
        while !self.order.is_empty() {
            if self.turn >= self.order.len() {
                self.turn = 0;
            }
            let queue = self.queues.get_mut(&self.order[self.turn]).expect("every ordered key has a queue");
            let mut out: Vec<u8> = Vec::new();
            while let Some(frame) = queue.front_mut() {
                let small = frame.f.is_none() && frame.bytes.len() <= PIECE && !frame.done;
                if !out.is_empty() && (!small || out.len() >= PIECE) {
                    break;
                }
                match frame.next_line(&mut self.next_f) {
                    Some(line) => {
                        let done = frame.done;
                        out.extend_from_slice(&line);
                        if done {
                            queue.pop_front();
                        }
                        if !small {
                            break;
                        }
                    }
                    None => {
                        queue.pop_front();
                    }
                }
            }
            if queue.is_empty() {
                self.queues.remove(&self.order[self.turn]);
                self.order.remove(self.turn);
            } else {
                self.turn += 1;
            }
            if !out.is_empty() {
                return Some(out);
            }
        }
        None
    }
}

/// The stream key a frame travels under: an answer has its own `id:<n>`, one query's frames share `q:<id>`, and
/// everything else is `ctl`.
pub fn stream_key(frame: &Value) -> String {
    if frame.get("t").and_then(Value::as_str) == Some("res") {
        return format!("id:{}", frame.get("id").unwrap_or(&Value::Null));
    }
    let q = frame.get("q").or_else(|| frame.get("args").and_then(|a| a.get("q")));
    match q.and_then(Value::as_str) {
        Some(q) => format!("q:{q}"),
        None => "ctl".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    /// Tests that hold a frame near 1 GiB run one at a time, so the test binary stays far under its memory cap.
    static BIG: Mutex<()> = Mutex::new(());

    fn read_back(lines: &[Vec<u8>], limit: usize) -> Vec<Received> {
        let all: Vec<u8> = lines.concat();
        let mut reader = LineReader::default();
        let mut re = Reassembler::with_limit(limit);
        let mut out = Vec::new();
        for chunk in all.chunks(1_000_003) {
            let mut got = Vec::new();
            reader.push(chunk, &mut got).unwrap();
            for line in got {
                out.extend(re.push(&line).unwrap());
            }
        }
        out
    }

    /// Every line the interleaver hands out, a round of several small frames split into its lines.
    fn drain(il: &mut Interleaver) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        while let Some(round) = il.next_line() {
            lines.extend(split_lines(&round));
        }
        lines
    }

    fn split_lines(round: &[u8]) -> Vec<Vec<u8>> {
        round.split_inclusive(|b| *b == b'\n').map(<[u8]>::to_vec).collect()
    }

    /// A `res` whose string result puts `ch` across the first PIECE boundary, `into` of its bytes before the cut.
    fn across_cut(ch: &str, into: usize) -> Value {
        let head = r#"{"t":"res","id":1,"ok":true,"result":""#.len();
        let text = format!("{}{ch}{}", "a".repeat(PIECE - into - head), "b".repeat(PIECE));
        let frame = json!({"t":"res","id":1,"ok":true,"result":text});
        let bytes = serde_json::to_vec(&frame).unwrap();
        assert_eq!(std::str::from_utf8(&bytes[PIECE - into..PIECE - into + ch.len()]).unwrap(), ch);
        frame
    }

    #[test]
    fn a_cut_inside_a_surrogate_pair_or_a_3_byte_character_is_joined_intact() {
        for (ch, cuts) in [("😀", 1..4), ("ệ", 1..3)] {
            for into in cuts {
                let frame = across_cut(ch, into);
                let mut il = Interleaver::default();
                il.push("id:1".into(), serde_json::to_vec(&frame).unwrap()).unwrap();
                let lines = drain(&mut il);
                assert!(lines.len() >= 2, "fragmented");
                // The cut really is inside the character: neither piece decodes as UTF-8 on its own.
                let first: Value = serde_json::from_slice(&lines[0][..lines[0].len() - 1]).unwrap();
                let piece = STANDARD.decode(first["data"].as_str().unwrap()).unwrap();
                assert!(std::str::from_utf8(&piece).is_err());
                assert_eq!(read_back(&lines, MAX_FRAME), vec![Received::Frame(frame)]);
            }
        }
    }

    #[test]
    fn the_host_s_fragments_parse_too() {
        // What frames.ts writes for a frame cut inside an emoji (one piece shortened to keep the fixture small).
        let bytes = r#"{"t":"ev","q":"a","s":"😀"}"#.as_bytes();
        let cut = bytes.len() - 4;
        let line = |f: u64, data: &[u8], last: bool| {
            format!(r#"{{"t":"frag","f":{f},"k":"q:a","last":{last},"data":"{}"}}"#, STANDARD.encode(data)).into_bytes()
        };
        let mut re = Reassembler::default();
        assert_eq!(re.push(&line(4, &bytes[..cut], false)).unwrap(), None);
        assert_eq!(
            re.push(&line(4, &bytes[cut..], true)).unwrap(),
            Some(Received::Frame(json!({"t":"ev","q":"a","s":"😀"})))
        );
        assert_eq!(re.open_count(), 0);
    }

    #[test]
    fn a_line_over_8_mib_is_refused_and_8_mib_is_not() {
        let mut reader = LineReader::default();
        let mut out = Vec::new();
        reader.push(&vec![b'a'; MAX_LINE - 10], &mut out).unwrap();
        assert_eq!(reader.push(&[b'a'; 20], &mut out), Err(FrameError::LineTooLong));
        let mut ok = LineReader::default();
        ok.push(&vec![b'a'; MAX_LINE], &mut out).unwrap();
        ok.push(b"\n", &mut out).unwrap();
        assert_eq!(out.pop().unwrap().len(), MAX_LINE);
        // A long line inside one chunk is refused too.
        let mut one = LineReader::default();
        let mut chunk = vec![b'a'; MAX_LINE + 1];
        chunk.push(b'\n');
        assert_eq!(one.push(&chunk, &mut out), Err(FrameError::LineTooLong));
    }

    #[test]
    fn every_written_line_fits_the_line_limit() {
        let mut il = Interleaver::default();
        il.push("id:2".into(), serde_json::to_vec(&json!({"r": "€".repeat(4 * PIECE)})).unwrap()).unwrap();
        let lines = drain(&mut il);
        assert!(lines.len() > 4);
        assert!(lines.iter().all(|l| l.len() < MAX_LINE));
    }

    /// The JSON bytes of a `res` frame `len` long, made piece by piece so the test never holds two copies.
    fn padded_res(len: usize) -> Vec<u8> {
        let head = br#"{"t":"res","id":3,"ok":true,"result":""#;
        let tail = br#""}"#;
        let mut bytes = Vec::with_capacity(len);
        bytes.extend_from_slice(head);
        bytes.resize(len - tail.len(), b'x');
        bytes.extend_from_slice(tail);
        bytes
    }

    #[test]
    fn a_frame_of_1_gib_minus_1_passes_and_1_gib_is_too_large() {
        let _one = BIG.lock().unwrap_or_else(|e| e.into_inner());
        // Writer side: 1 GiB is refused before anything is queued.
        let mut il = Interleaver::default();
        assert_eq!(il.push("id:3".into(), vec![0; MAX_FRAME]), Err(TooLarge));
        assert!(il.is_empty());

        // 1 GiB − 1 travels and parses. Lines are fed straight into the reader, never all held at once.
        il.push("id:3".into(), padded_res(MAX_FRAME - 1)).unwrap();
        let mut re = Reassembler::default();
        let mut got = None;
        let mut count = 0;
        while let Some(line) = il.next_line() {
            count += 1;
            assert!(line.len() < MAX_LINE);
            if let Some(r) = re.push(&line[..line.len() - 1]).unwrap() {
                got = Some(r);
            }
        }
        assert_eq!(count, (MAX_FRAME - 1).div_ceil(PIECE));
        match got {
            Some(Received::Frame(v)) => assert_eq!(v["result"].as_str().unwrap().len(), MAX_FRAME - 1 - 40),
            other => panic!("expected the frame, got {:?}", other.map(|_| "something else")),
        }
        drop(re);

        // Received side: a sender that cuts 1 GiB anyway gets `too_large` once, naming the key, and nothing is kept.
        let mut wide = Interleaver::with_limit(usize::MAX);
        wide.push("id:3".into(), padded_res(MAX_FRAME)).unwrap();
        let mut re = Reassembler::default();
        let mut results = Vec::new();
        while let Some(line) = wide.next_line() {
            results.extend(re.push(&line[..line.len() - 1]).unwrap());
        }
        assert_eq!(results, vec![Received::TooLarge { key: "id:3".into() }]);
        assert_eq!(re.open_count(), 0);
    }

    #[test]
    fn a_200_mb_answer_interleaves_with_a_running_query_and_each_key_keeps_its_order() {
        let _one = BIG.lock().unwrap_or_else(|e| e.into_inner());
        let mut il = Interleaver::default();
        il.push("id:7".into(), padded_res(200 * 1000 * 1000)).unwrap();
        let first = il.next_line().unwrap();
        // Frames of a live query arrive while the answer is going out.
        let mut sent = Vec::new();
        for n in 1..=6 {
            let frame = if n == 4 {
                json!({"t":"call","gen":1,"q":"a","id":"u-1","kind":"canUseTool"})
            } else {
                json!({"t":"ev","q":"a","kind":"message","msg":{"n":n}})
            };
            il.push(stream_key(&frame), serde_json::to_vec(&frame).unwrap()).unwrap();
            sent.push(frame);
        }
        let mut lines = split_lines(&first);
        lines.extend(drain(&mut il));
        let mut frags = 0;
        let mut small = Vec::new();
        for line in &lines {
            let v: Value = serde_json::from_slice(&line[..line.len() - 1]).unwrap();
            if v["t"] == "frag" {
                frags += 1;
            } else {
                // Queued together, the query's frames go out in one turn: one fragment ahead of each, not i + 1.
                assert!(frags <= 1, "{frags} fragments before frame {}", small.len());
                small.push(v);
            }
        }
        assert_eq!(small, sent);
        assert_eq!(frags, (200 * 1000 * 1000usize).div_ceil(PIECE));
        let back = read_back(&lines, MAX_FRAME);
        assert!(matches!(&back[6], Received::Frame(v) if v["result"].as_str().unwrap().len() == 200 * 1000 * 1000 - 40));
    }

    #[test]
    fn a_key_s_queued_small_frames_go_out_in_one_turn() {
        let mut il = Interleaver::default();
        il.push("id:1".into(), padded_res(4 * PIECE)).unwrap();
        for n in 0..50 {
            il.push("q:a".into(), serde_json::to_vec(&json!({"t":"ev","q":"a","n":n})).unwrap()).unwrap();
        }
        let rounds: Vec<Vec<u8>> = std::iter::from_fn(|| il.next_line()).collect();
        // A fragment, then all 50 frames of `q:a` in one round, then the rest of the answer.
        assert_eq!(split_lines(&rounds[1]).len(), 50);
        assert_eq!(rounds.len(), 4 + 1);
        let mut lines = Vec::new();
        for round in &rounds {
            lines.extend(split_lines(round));
        }
        let ns: Vec<u64> = lines.iter().filter_map(|l| serde_json::from_slice::<Value>(&l[..l.len() - 1]).ok()?["n"].as_u64()).collect();
        assert_eq!(ns, (0..50).collect::<Vec<_>>());
        // A round of small frames stops at a PIECE, so another key still waits behind about one fragment.
        let mut il = Interleaver::default();
        for n in 0..4 {
            il.push("q:b".into(), serde_json::to_vec(&json!({"n":n,"s":"x".repeat(PIECE / 2)})).unwrap()).unwrap();
        }
        let first = il.next_line().unwrap();
        assert_eq!(split_lines(&first).len(), 2);
    }

    #[test]
    fn two_large_frames_of_one_key_never_mix() {
        let mut il = Interleaver::default();
        il.push("q:b".into(), serde_json::to_vec(&json!({"n":1,"s":"1".repeat(2 * PIECE)})).unwrap()).unwrap();
        il.push("q:b".into(), serde_json::to_vec(&json!({"n":2,"s":"2".repeat(2 * PIECE)})).unwrap()).unwrap();
        let lines = drain(&mut il);
        let fs: Vec<u64> = lines
            .iter()
            .map(|l| serde_json::from_slice::<Value>(&l[..l.len() - 1]).unwrap()["f"].as_u64().unwrap())
            .collect();
        assert_eq!(fs, vec![1, 1, 1, 2, 2, 2]);
        let back = read_back(&lines, MAX_FRAME);
        assert!(matches!(&back[..], [Received::Frame(a), Received::Frame(b)] if a["n"] == 1 && b["n"] == 2));
    }

    #[test]
    fn stream_keys() {
        assert_eq!(stream_key(&json!({"t":"res","id":17})), "id:17");
        assert_eq!(stream_key(&json!({"t":"ev","q":"x"})), "q:x");
        assert_eq!(stream_key(&json!({"t":"reply","q":"x","id":"u"})), "q:x");
        assert_eq!(stream_key(&json!({"t":"req","id":3,"op":"query.send","args":{"q":"x"}})), "q:x");
        assert_eq!(stream_key(&json!({"t":"req","id":3,"op":"host.ping"})), "ctl");
    }
}
