//! An index over one log file (`log-file-index.ts` + `log-columns.ts`): where each record starts and ends, and what a filter
//! needs without the text. A record is a `[time] [LEVEL] [tag] …` line (or a cloudflared `time LVL …` line) with every line
//! after it that has no such head. A process's own stderr lands in `ppm.log` unprefixed, so a line that plainly starts such
//! a message becomes a record of its own under the `stderr` tag at the time of the record before it.
//!
//! Ids are `<kind><generation>.<byte offset>` in base 36, the generation being the time of the file's first record, so a record
//! keeps its id when rotation copies `ppm.log` to `ppm.log.1`.
//!
//! One difference from the reference, on purpose: a file is read whole and indexed again when its size or time moves, where the
//! reference extends an index in place. The records are the same; only a file that is appended to *and* has out-of-step stamps
//! can tell the two apart, because the reference settles `order` incrementally and this recomputes it.
use super::jsutil::{base36, js_slice, js_len, parse_base36_prefix, parse_iso_ms};
use crate::basic::system_procs::redact_secrets;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

pub const LEVELS: [&str; 5] = ["debug", "info", "warn", "error", "fatal"];
pub const SOURCES: [&str; 8] = ["ai", "shell", "server", "ext", "files", "auto", "tunnel", "browser"];
pub const SRC_BROWSER: u8 = 7;
pub const LV_WARN: u8 = 2;
pub const LV_ERROR: u8 = 3;
pub const FLAG_RESTART: u8 = 1;
pub const MAX_MESSAGE_CHARS: usize = 4000;
pub const MAX_MORE_LINES: usize = 300;
const HEAD_BYTES: usize = 600;
pub const UNTAGGED: &str = "ppm";
pub const STDERR_TAG: &str = "stderr";

/// `ppm.log` scope → area; anything not listed is Server (`AREA_BY_TAG`).
fn area_of_tag(tag: &str) -> u8 {
    let name = match tag {
        "sdk" | "chat" | "usage" | "accounts" | "codex" | "registry" | "nested-spy" | "proxy" | "chat-prepare" | "group-chat" | "mcp"
        | "mcp-oauth" | "mcp-control" | "design-mcp" | "design" | "session-review" | "whisper" => "ai",
        "bash-spy" | "bg-shell" | "session-baselines" | "terminal" | "spawn" => "shell",
        "ExtService" | "ExtWS" | "ext" | "RPC" | "lsp" => "ext",
        "file-watcher" | "file-index" | "fs" | "git" | "transcode" => "files",
        "scheduler" | "ppmbot" | "ppmbot-stream" | "assistant-telegram" | "assistant-watch" | "jira" | "jira-debug" | "telegram" | "notify"
        | "web-push" => "auto",
        "tunnel" | "tunnels" | "named-tunnel" | "cloudflared" | "tailscale" | "cloud" | "cloud-ws" | "preview" => "tunnel",
        _ => "server",
    };
    SOURCES.iter().position(|s| *s == name).unwrap() as u8
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Ppm,
    Cloudflared,
    /// `cloudflared-share.log`: the review address's own connector (`supervisor/share_host.rs`), in cloudflared's format.
    CloudflaredShare,
}

impl Format {
    fn is_cloudflared(self) -> bool {
        matches!(self, Format::Cloudflared | Format::CloudflaredShare)
    }
}

static PPM_HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[([0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,9})?Z)\] \[(DEBUG|INFO|WARN|ERROR|FATAL)\] (?:\[([^\]\s]{1,48})\] )?").unwrap()
});
static CLOUDFLARED_HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,9})?Z) (DBG|INF|WRN|ERR|FTL) ").unwrap()
});
static STDERR_START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\[Bun\.serve\]|Warning: |\(node:[0-9]+\) |Unhandled (?:rejection|promise)|(?:Uncaught )?(?:[A-Z][A-Za-z]*)?Error(?: \[[A-Za-z0-9_-]+\])?: )").unwrap()
});
static STDERR_WARN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:\[Bun\.serve\]|Warning: |\(node:[0-9]+\) )").unwrap());
static SESSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?-u:\b)session=([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?-u:\b)").unwrap()
});

pub fn session_id_of(text: &str) -> Option<String> {
    SESSION.captures(text).map(|c| c[1].to_string())
}

struct Head {
    ts: f64,
    lv: u8,
    src: u8,
    tag: String,
    /// Where the message starts on the first line, in bytes.
    head_bytes: usize,
}

fn level_index(name: &str) -> u8 {
    LEVELS.iter().position(|l| *l == name).unwrap_or(1) as u8
}

fn parse_head(format: Format, line: &str) -> Option<Head> {
    match format {
        Format::Ppm => {
            let m = PPM_HEAD.captures(line)?;
            let tag = m.get(3).map(|t| t.as_str()).unwrap_or(UNTAGGED).to_string();
            Some(Head {
                ts: parse_iso_ms(&m[1]),
                lv: level_index(&m[2].to_lowercase()),
                src: area_of_tag(&tag),
                tag,
                head_bytes: m.get(0).unwrap().end(),
            })
        }
        Format::Cloudflared | Format::CloudflaredShare => {
            let m = CLOUDFLARED_HEAD.captures(line)?;
            let lv = match &m[2] {
                "DBG" => 0,
                "WRN" => 2,
                "ERR" => 3,
                "FTL" => 4,
                _ => 1,
            };
            let tag = if format == Format::CloudflaredShare { "cloudflared-share" } else { "cloudflared" };
            Some(Head { ts: parse_iso_ms(&m[1]), lv, src: 6, tag: tag.into(), head_bytes: m.get(0).unwrap().end() })
        }
    }
}

/// How `build` reads one `ppm.log` line that starts a record: its time (NaN for a stderr line, which takes the time of the
/// record before it), level and area. `None` for a line that continues the record before it.
pub fn ppm_record_start(line: &str) -> Option<(f64, u8, u8)> {
    if let Some(h) = parse_head(Format::Ppm, line) {
        return Some((h.ts, h.lv, h.src));
    }
    STDERR_START.is_match(line).then(|| (f64::NAN, if STDERR_WARN.is_match(line) { LV_WARN } else { LV_ERROR }, 2))
}

/// How a cloudflared log line that starts a record reads: its time, level and area (always `tunnel`). `None` for a line
/// that continues the record before it.
pub fn cloudflared_record_start(line: &str) -> Option<(f64, u8, u8)> {
    parse_head(Format::Cloudflared, line).map(|h| (h.ts, h.lv, h.src))
}

/// The generation a file's ids carry, from its first line: its first record's time in base 36.
pub fn read_first_gen(path: &Path, format: Format) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; HEAD_BYTES];
    let mut got = 0;
    while got < HEAD_BYTES {
        match file.read(&mut buf[got..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    let head = parse_head(format, &String::from_utf8_lossy(&buf[..got]))?;
    Some(base36(head.ts.round()))
}

pub struct Record {
    pub ts: f64,
    pub order: f64,
    pub lv: u8,
    pub src: u8,
    pub tag: String,
    pub sid: Option<String>,
    pub flags: u8,
    pub off: u64,
    pub len: u64,
}

pub struct FileIndex {
    pub path: PathBuf,
    pub format: Format,
    pub gen: String,
    pub recs: Vec<Record>,
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

impl FileIndex {
    pub fn count(&self) -> usize {
        self.recs.len()
    }

    fn prefix(&self) -> char {
        match self.format {
            Format::Ppm => 'p',
            Format::Cloudflared => 'c',
            Format::CloudflaredShare => 's',
        }
    }

    pub fn id_of(&self, i: usize) -> String {
        format!("{}{}.{}", self.prefix(), self.gen, base36(self.recs[i].off as f64))
    }

    /// The record an id names, if it is in this file.
    pub fn index_of_id(&self, id: &str) -> Option<usize> {
        let dot = id.find('.')?;
        if !id.starts_with(self.prefix()) || id.get(1..dot)? != self.gen {
            return None;
        }
        let off = parse_base36_prefix(&id[dot + 1..])?;
        self.recs.binary_search_by(|r| (r.off as f64).partial_cmp(&off).unwrap()).ok()
    }

    /// First record whose `order` is at or after `ts`.
    pub fn lower_bound(&self, ts: f64) -> usize {
        let (mut lo, mut hi) = (0, self.recs.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.recs[mid].order < ts {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// The text of record `i`, or `None` when its bytes are gone (the file shrank under us).
    pub fn read_text(&self, file: &mut std::fs::File, size: u64, i: usize) -> Option<String> {
        let r = &self.recs[i];
        if r.off + r.len > size {
            return None;
        }
        file.seek(SeekFrom::Start(r.off)).ok()?;
        let mut buf = vec![0u8; r.len as usize];
        file.read_exact(&mut buf).ok()?;
        Some(lossy(&buf))
    }

    /// A record as the browser gets it, from its text.
    pub fn entry_from_text(&self, i: usize, text: &str) -> Entry {
        let (first, rest) = match text.find('\n') {
            Some(nl) => (&text[..nl], Some(&text[nl + 1..])),
            None => (text, None),
        };
        let head = parse_head(self.format, first);
        let mut msg = match &head {
            Some(h) => first[h.head_bytes..].to_string(),
            None => first.to_string(),
        };
        if self.format.is_cloudflared() {
            msg = redact_secrets(&msg);
        }
        if js_len(&msg) > MAX_MESSAGE_CHARS {
            msg = format!("{}…", js_slice(&msg, MAX_MESSAGE_CHARS));
        }
        let r = &self.recs[i];
        let mut more = None;
        if let Some(rest) = rest {
            let mut lines: Vec<String> = rest.split('\n').map(|l| if self.format.is_cloudflared() { redact_secrets(l) } else { l.to_string() }).collect();
            if lines.len() > MAX_MORE_LINES {
                let cut = lines.len() - MAX_MORE_LINES;
                lines.truncate(MAX_MORE_LINES);
                lines.push(format!("… {cut} more lines"));
            }
            more = Some(
                lines
                    .into_iter()
                    .map(|l| if js_len(&l) > MAX_MESSAGE_CHARS { format!("{}…", js_slice(&l, MAX_MESSAGE_CHARS)) } else { l })
                    .collect(),
            );
        }
        Entry { id: self.id_of(i), ts: r.ts, lv: r.lv, src: r.src, tag: r.tag.clone(), msg, more, sid: r.sid.clone() }
    }

    /// Records `indices` as entries; one whose bytes could not be read is left out.
    pub fn read_entries(&self, indices: &[usize]) -> Vec<Entry> {
        let Ok(mut file) = std::fs::File::open(&self.path) else { return vec![] };
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        indices.iter().filter_map(|&i| self.read_text(&mut file, size, i).map(|t| self.entry_from_text(i, &t))).collect()
    }
}

/// One record as the browser gets it.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub ts: f64,
    pub lv: u8,
    pub src: u8,
    pub tag: String,
    pub msg: String,
    pub more: Option<Vec<String>>,
    pub sid: Option<String>,
}

impl Entry {
    pub fn json(&self) -> Value {
        let mut v = json!({"id": self.id, "ts": ts_json(self.ts), "lv": LEVELS[self.lv as usize], "src": SOURCES[self.src as usize], "tag": self.tag, "msg": self.msg});
        if let Some(more) = &self.more {
            v["more"] = json!(more);
        }
        if let Some(sid) = &self.sid {
            v["sid"] = json!(sid);
        }
        v
    }
}

/// A time as JSON: whole milliseconds as an integer, `null` for the NaN JSON cannot hold.
pub fn ts_json(ts: f64) -> Value {
    if ts.is_finite() && ts.fract() == 0.0 {
        json!(ts as i64)
    } else if ts.is_finite() {
        json!(ts)
    } else {
        Value::Null
    }
}

/// Settles `order` for every record: the longest run whose stamps never go back (patience sorting), with each record off that run
/// taking the time of the last in-step one before it. File order is the order things happened; a stamp is only a claim about it.
fn settle_order(recs: &mut [Record]) {
    let n = recs.len();
    let mut tails = vec![0usize; n];
    let mut prev = vec![-1i64; n];
    let mut len = 0usize;
    for i in 0..n {
        let t = recs[i].ts;
        if t.is_nan() {
            continue;
        }
        let (mut lo, mut hi) = (0usize, len);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if recs[tails[mid]].ts <= t {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        prev[i] = if lo > 0 { tails[lo - 1] as i64 } else { -1 };
        tails[lo] = i;
        if lo == len {
            len += 1;
        }
    }
    let mut in_step = vec![false; n];
    let mut i = if len > 0 { tails[len - 1] as i64 } else { -1 };
    while i >= 0 {
        in_step[i as usize] = true;
        i = prev[i as usize];
    }
    let first = in_step.iter().position(|x| *x);
    let mut at = first.map(|f| recs[f].ts).unwrap_or(f64::NAN);
    for i in 0..n {
        if in_step[i] {
            at = recs[i].ts;
        }
        recs[i].order = at;
    }
}

/// Reads and indexes a file; `None` when it cannot be read.
pub fn build(path: &Path, format: Format, mtime_ms: f64) -> Option<FileIndex> {
    let bytes = std::fs::read(path).ok()?;
    let mut recs: Vec<Record> = Vec::new();
    let mut gen = String::new();
    let mut orphan = false;
    let mut pos = 0usize;
    while pos < bytes.len() {
        let Some(rel) = bytes[pos..].iter().position(|b| *b == b'\n') else { break };
        let nl = pos + rel;
        let end = if nl > pos && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
        let text = if end > pos { lossy(&bytes[pos..end.min(pos + HEAD_BYTES)]) } else { String::new() };
        let head = if text.is_empty() { None } else { parse_head(format, &text) };
        let push = |recs: &mut Vec<Record>, ts: f64, lv: u8, src: u8, tag: String, sid: Option<String>, flags: u8| {
            recs.push(Record { ts, order: f64::NAN, lv, src, tag, sid, flags, off: pos as u64, len: (end - pos) as u64 });
        };
        if let Some(h) = head {
            let flags = if format == Format::Ppm && h.tag == "supervisor" && text.contains("Server started (PID") { FLAG_RESTART } else { 0 };
            if gen.is_empty() {
                gen = base36(h.ts.round());
            }
            push(&mut recs, h.ts, h.lv, h.src, h.tag, session_id_of(&text), flags);
        } else if format == Format::Ppm && !text.is_empty() && STDERR_START.is_match(&text) {
            let ts = recs.last().map(|r| r.ts).unwrap_or(f64::NAN);
            let lv = if STDERR_WARN.is_match(&text) { LV_WARN } else { LV_ERROR };
            if recs.is_empty() {
                orphan = true;
            }
            push(&mut recs, ts, lv, 2, STDERR_TAG.into(), None, 0);
        } else if let Some(last) = recs.last_mut() {
            last.len = end as u64 - last.off;
        } else {
            // Text before the file's first record: kept as a record of its own so nothing is hidden.
            orphan = true;
            push(&mut recs, f64::NAN, 1, 2, STDERR_TAG.into(), None, 0);
        }
        pos = nl + 1;
    }
    if orphan && !recs.is_empty() {
        let mut known = recs.iter().map(|r| r.ts).find(|t| !t.is_nan()).unwrap_or(f64::NAN);
        if known.is_nan() {
            known = if mtime_ms > 0.0 { mtime_ms } else { now_ms() };
        }
        for r in recs.iter_mut() {
            if !r.ts.is_nan() {
                break;
            }
            r.ts = known;
        }
        if gen.is_empty() {
            gen = base36(known.round());
        }
    }
    settle_order(&mut recs);
    Some(FileIndex { path: path.to_path_buf(), format, gen, recs })
}

fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0)
}

type Signature = (u64, u64, u128);

static CACHE: LazyLock<Mutex<HashMap<PathBuf, (Signature, Arc<FileIndex>)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// The index of a file as it stands, reused while its inode, size and time are unchanged; `None` when the file does not exist.
pub fn index_for(path: &Path, format: Format) -> Option<Arc<FileIndex>> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = crate::storage::platform_win::mtime_ns_u128(&meta);
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = crate::storage::platform_win::file_identity_path(path, true)
        .map(|(_, ino, _)| ino)
        .unwrap_or(0);
    let sig: Signature = (ino, meta.len(), mtime);
    if let Some((cached, index)) = CACHE.lock().unwrap().get(path) {
        if *cached == sig {
            return Some(index.clone());
        }
    }
    let index = Arc::new(build(
        path,
        format,
        crate::storage::platform_win::mtime_ms_i64(&meta) as f64,
    )?);
    CACHE.lock().unwrap().insert(path.to_path_buf(), (sig, index.clone()));
    Some(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(text: &str) -> FileIndex {
        let dir = tempfile_dir();
        let path = dir.join("ppm.log");
        std::fs::write(&path, text).unwrap();
        build(&path, Format::Ppm, 0.0).unwrap()
    }

    fn tempfile_dir() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("ppm-logs-test-{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_record_takes_its_continuation_lines_and_stderr_starts_its_own() {
        let ix = index("[2026-01-01T00:00:00.000Z] [INFO] [chat] one session=11111111-2222-3333-4444-555555555555\n  stack a\n  stack b\nTypeError: boom\n[2026-01-01T00:00:01.000Z] [WARN] two\n");
        assert_eq!(ix.count(), 3);
        assert_eq!(ix.recs[0].sid.as_deref(), Some("11111111-2222-3333-4444-555555555555"));
        assert_eq!((ix.recs[1].tag.as_str(), ix.recs[1].lv), (STDERR_TAG, LV_ERROR));
        assert_eq!(ix.recs[1].ts, ix.recs[0].ts);
        assert_eq!(ix.recs[2].tag, UNTAGGED);
        let e = ix.read_entries(&[0]);
        assert_eq!(e[0].more.as_ref().unwrap(), &vec!["  stack a".to_string(), "  stack b".to_string()]);
    }

    #[test]
    fn a_stamp_out_of_step_takes_the_time_of_the_line_before_it() {
        let ix = index("[2026-01-01T00:00:00.000Z] [INFO] a\n[2026-01-01T06:00:00.000Z] [INFO] b\n[2026-01-01T00:00:02.000Z] [INFO] c\n[2026-01-01T00:00:03.000Z] [INFO] d\n");
        let orders: Vec<f64> = ix.recs.iter().map(|r| r.order).collect();
        assert_eq!(orders[1], orders[0]);
        assert_eq!(orders[2], ix.recs[2].ts);
    }

    #[test]
    fn ids_round_trip_and_a_partial_last_line_waits() {
        let ix = index("[2026-01-01T00:00:00.000Z] [INFO] a\n[2026-01-01T00:00:01.000Z] [INFO] b\n[2026-01-01T00:00:02.000Z] [INFO] unfinished");
        assert_eq!(ix.count(), 2);
        let id = ix.id_of(1);
        assert_eq!(ix.index_of_id(&id), Some(1));
        assert_eq!(ix.index_of_id("c1.0"), None);
    }
}
