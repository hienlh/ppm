//! One file's read state and the read-a-chunk-of-new-bytes step shared by catch-up and the live tick
//! (`agent-transcript-file-tail-state.ts`, `agent-transcript-file-tail-feed.ts`, `agent-transcript-envelope.ts`).
//!
//! `offset` always sits on a line boundary: bytes read but not yet newline-terminated stay in `pending`
//! and are read again with what follows, so a line the writer is still in the middle of is never parsed
//! half-written and never skipped. A whole line that is not JSON yields nothing, as in the reference.
use super::Provider;
use crate::basic::subagent_merge::AgentTranscriptLineParser;
use crate::antigravity::history::TailParser as AgyTailParser;
use crate::chat::codex_history::RolloutTailParser;
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// Bytes read from one file in one tick; the rest is picked up as a plain continuation next tick.
pub(super) const PER_TICK_READ_BUDGET: u64 = 512 * 1024;
const CATCH_UP_MAX_BYTES: usize = 512 * 1024;
const CATCH_UP_MAX_EVENTS: usize = 500;
const TOOL_OUTPUT_MAX_CHARS: usize = 20_000;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct FileRef {
    pub key: String,
    pub path: PathBuf,
    pub provider: Provider,
}

enum Parser {
    Claude(AgentTranscriptLineParser),
    Codex(RolloutTailParser),
    Antigravity(AgyTailParser),
}

/// Bytes before a resume offset an Antigravity parser reads to learn which tool calls are still waiting for results.
const AGY_WARM_WINDOW: u64 = 64 * 1024;

/// TS `createWarmAntigravityParser`: a resumed read first feeds the 64 KB before its offset (from the first whole line),
/// so a result read next pairs with the call it answers.
fn warm_agy_parser(r: &FileRef, start: u64) -> AgyTailParser {
    let mut parser = AgyTailParser::new(&r.key);
    if start == 0 {
        return parser;
    }
    let from = start.saturating_sub(AGY_WARM_WINDOW);
    let Ok(buf) = read_range(&r.path, from, start - from) else { return parser };
    let text = String::from_utf8_lossy(&buf);
    for line in text.split('\n').skip(usize::from(from > 0)) {
        let line = crate::basic::appearance::js_trim(line);
        if !line.is_empty() {
            parser.feed(line);
        }
    }
    parser
}

fn parser_for(r: &FileRef, start: u64) -> Parser {
    match r.provider {
        Provider::Claude => Parser::Claude(AgentTranscriptLineParser::new(start > 0, usize::MAX)),
        Provider::Codex => Parser::Codex(RolloutTailParser::default()),
        Provider::Antigravity => Parser::Antigravity(warm_agy_parser(r, start)),
    }
}

pub(super) struct FileTail {
    pub r: FileRef,
    pub offset: u64,
    pending: Vec<u8>,
    pub last_growth_at: f64,
    parser: Parser,
    /// Codex: the `k` first issued for `type:toolUseId`, so a later `replace` reuses it.
    tool_use_key_by_id: HashMap<String, String>,
}

/// A file's mtime in epoch ms, as Node's `mtimeMs` computes it.
pub(super) fn mtime_ms(path: &Path) -> Option<f64> {
    let d = std::fs::metadata(path).ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(d.as_secs() as f64 * 1000.0 + d.subsec_nanos() as f64 / 1e6)
}

pub(super) fn size_of(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.len())
}

pub(super) fn read_range(path: &Path, start: u64, len: u64) -> std::io::Result<Vec<u8>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(len as usize);
    f.take(len).read_to_end(&mut buf)?;
    Ok(buf)
}

impl FileTail {
    /// Liveness is seeded from the file's own mtime, never "now": a window opened on a finished agent
    /// must not read as freshly active because that is when someone subscribed.
    pub(super) fn new(r: FileRef, start: u64, now: f64) -> Self {
        let last_growth_at = mtime_ms(&r.path).unwrap_or(now);
        let parser = parser_for(&r, start);
        Self { r, offset: start, pending: Vec::new(), last_growth_at, parser, tool_use_key_by_id: HashMap::new() }
    }

    fn reset(&mut self, now: f64) {
        self.offset = 0;
        self.pending.clear();
        self.last_growth_at = now;
        self.parser = parser_for(&self.r, 0);
        self.tool_use_key_by_id.clear();
    }
}

/// TS `capToolOutput` + `makeEnvelope`.
pub(super) fn envelope(k: String, mut ev: Value, ts: i64, replace: bool) -> Value {
    if ev["type"] == "tool_result" {
        if let Some(output) = ev.get("output") {
            let capped = crate::chat::codex_redact::redact_truncate(output, TOOL_OUTPUT_MAX_CHARS);
            if output.as_str() != Some(capped.as_str()) {
                ev["output"] = Value::String(capped);
            }
        }
    }
    let mut e = json!({"ev": ev, "ts": ts, "k": k});
    if replace {
        e["replace"] = json!(true);
    }
    e
}

/// TS `codexEnvelope`: a `replace` reuses the key first issued for the same `type:toolUseId`.
fn codex_envelope(f: &mut FileTail, fresh: String, ev: Value, ts: i64, replace: bool) -> Value {
    let Some(id) = ev["toolUseId"].as_str().map(str::to_owned) else {
        return envelope(fresh, ev, ts, false);
    };
    let map_key = format!("{}:{id}", ev["type"].as_str().unwrap_or("undefined"));
    if replace {
        if let Some(original) = f.tool_use_key_by_id.get(&map_key) {
            return envelope(original.clone(), ev, ts, true);
        }
    }
    f.tool_use_key_by_id.insert(map_key, fresh.clone());
    envelope(fresh, ev, ts, false)
}

/// An envelope with the file it came from and the offset fully consumed once it is delivered.
pub(super) struct Tagged {
    pub envelope: Value,
    pub file_key: String,
    pub consumed: u64,
}

#[derive(Default)]
pub(super) struct Processed {
    pub items: Vec<Tagged>,
    pub links: Vec<String>,
    pub reset: bool,
    pub more: bool,
}

struct Fed {
    items: Vec<Tagged>,
    links: Vec<String>,
    parser_reset: bool,
}

fn feed_chunk(f: &mut FileTail, chunk: Vec<u8>, growth_at: f64) -> Fed {
    let mut all = std::mem::take(&mut f.pending);
    all.extend_from_slice(&chunk);
    let Some(last_nl) = all.iter().rposition(|b| *b == b'\n') else {
        f.pending = all;
        return Fed { items: Vec::new(), links: Vec::new(), parser_reset: false };
    };
    f.pending = all.split_off(last_nl + 1);
    let consumed = all;
    let chunk_start = f.offset;
    f.offset += consumed.len() as u64;
    f.last_growth_at = growth_at;

    let mut items = Vec::new();
    let mut links = Vec::new();
    let mut parser_reset = false;
    let mut idx = 0usize;
    let mut file_offset = chunk_start;
    for raw in consumed.split_inclusive(|b| *b == b'\n') {
        file_offset += raw.len() as u64;
        let text = String::from_utf8_lossy(&raw[..raw.len() - 1]);
        let line = crate::basic::appearance::js_trim(&text);
        if line.is_empty() {
            continue;
        }
        let key = f.r.key.clone();
        let codex_fed = match &mut f.parser {
            Parser::Claude(p) => {
                for timed in p.feed(line) {
                    items.push(Tagged {
                        envelope: envelope(format!("{key}:{chunk_start}:{idx}"), timed.ev, timed.ts, false),
                        file_key: key.clone(),
                        consumed: file_offset,
                    });
                    idx += 1;
                }
                None
            }
            Parser::Codex(p) => Some(p.feed_line(line)),
            Parser::Antigravity(p) => {
                let step = p.feed(line);
                for (ev, ts) in step.events {
                    items.push(Tagged {
                        envelope: envelope(format!("{key}:{chunk_start}:{idx}"), ev, ts, false),
                        file_key: key.clone(),
                        consumed: file_offset,
                    });
                    idx += 1;
                }
                links.extend(step.links);
                None
            }
        };
        if let Some(fed) = codex_fed {
            if fed.reset {
                // A rewrite inside this same read: what earlier lines produced is no longer authoritative.
                items.clear();
                f.tool_use_key_by_id.clear();
                parser_reset = true;
            }
            for e in fed.events {
                let fresh = format!("{key}:{chunk_start}:{idx}");
                idx += 1;
                let env = codex_envelope(f, fresh, e.ev, e.ts, e.replace);
                items.push(Tagged { envelope: env, file_key: key.clone(), consumed: file_offset });
            }
            links.extend(fed.links);
        }
    }
    Fed { items, links, parser_reset }
}

/// TS `processFileTail`: whatever is new for one file, at most `PER_TICK_READ_BUDGET` of it. A file that
/// shrank, or a Codex history rewrite, starts the file over from byte 0. Never fails: a vanished or locked
/// file is "nothing new this tick".
pub(super) fn process(f: &mut FileTail, now: f64) -> Processed {
    let Some(size) = size_of(&f.r.path) else {
        return Processed::default();
    };
    let mut truncated = false;
    if size < f.offset {
        f.reset(now);
        truncated = true;
    }
    let mut disk_pos = f.offset + f.pending.len() as u64;
    if size < disk_pos {
        f.pending.clear();
        disk_pos = f.offset;
    }
    if size <= disk_pos {
        return Processed { reset: truncated, ..Default::default() };
    }
    let growth_at = mtime_ms(&f.r.path).unwrap_or(now);
    let to_read = (size - disk_pos).min(PER_TICK_READ_BUDGET);
    let Ok(chunk) = read_range(&f.r.path, disk_pos, to_read) else {
        return Processed { reset: truncated, more: size > disk_pos, ..Default::default() };
    };
    let fed = feed_chunk(f, chunk, growth_at);
    if !fed.parser_reset {
        let more = size > f.offset + f.pending.len() as u64;
        return Processed { items: fed.items, links: fed.links, reset: truncated, more };
    }
    f.reset(now);
    let Ok(full) = read_range(&f.r.path, 0, size.min(PER_TICK_READ_BUDGET)) else {
        return Processed { reset: true, more: size > 0, ..Default::default() };
    };
    let fed = feed_chunk(f, full, growth_at);
    let more = size > f.offset + f.pending.len() as u64;
    Processed { items: fed.items, links: fed.links, reset: true, more }
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// TS `paginateTagged`: at most 500 envelopes and roughly 512 KB of JSON a page; one oversized envelope
/// still gets a page of its own.
pub(super) fn paginate(items: Vec<Tagged>) -> Vec<Vec<Tagged>> {
    let mut pages = Vec::new();
    let mut page: Vec<Tagged> = Vec::new();
    let mut bytes = 0usize;
    for item in items {
        let size = utf16_len(&item.envelope.to_string());
        if !page.is_empty() && (page.len() >= CATCH_UP_MAX_EVENTS || bytes + size > CATCH_UP_MAX_BYTES) {
            pages.push(std::mem::take(&mut page));
            bytes = 0;
        }
        bytes += size;
        page.push(item);
    }
    if !page.is_empty() {
        pages.push(page);
    }
    pages
}

/// The cursor a client resumes from: each file's line-boundary offset.
pub(super) fn cursor_of(files: &[FileTail]) -> Map<String, Value> {
    files.iter().map(|f| (f.r.key.clone(), json!(f.offset))).collect()
}

/// TS `sanitizeOffset`: only a safe non-negative integer is trusted, clamped to the file's size.
pub(super) fn sanitize_offset(value: Option<&Value>, size: u64) -> u64 {
    let Some(n) = value.and_then(Value::as_f64) else { return 0 };
    if !(n >= 0.0) || n.fract() != 0.0 || n > 9_007_199_254_740_991.0 {
        return 0;
    }
    (n as u64).min(size)
}
