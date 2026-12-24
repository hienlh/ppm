//! Post-turn scrub of Antigravity's own store (ppm/92, ppm/129, ppm/139).
//!
//! An agy conversation lives in these places under a store root (`<root>/brain` is a brain dir):
//! - `<root>/brain/<id>/.system_generated/logs/transcript.jsonl`, `transcript_full.jsonl` and their
//!   `chunks/*/*.jsonl` copies: rewritten line by line like a Claude transcript (`redactor.rs`).
//! - `<root>/conversations/<id>.db`: SQLite (WAL) whose rows hold protobuf blobs (`steps.step_payload`,
//!   `gen_metadata.data`, …).
//! - `<root>/jetbox_summaries_proto.pb`, `agyhub_summaries_proto.pb`: one protobuf message each (ids, titles, short
//!   previews), masked in place at the same length (ppm/142). `implicit/*.pb` is encrypted and not read.
//! - `<root>/conversation_summaries.db`: per-store SQLite (`conversation_summaries` table plus the
//!   standalone FTS5 search index `conversations_fts` with `title`, `user_body`, `agent_body`, …).
//!
//! Both databases are scrubbed here through SQLite's own locking (agy may hold them open), never
//! by renaming a copy over them: an open SQLite connection keeps writing to the old inode and its WAL
//! would no longer match the new file.
//!
//! A protobuf blob keeps its length: each non-whitespace byte of a match becomes a byte of
//! `[vault:<name>]` (then `#`), and only bytes inside a length-delimited payload that does not itself
//! parse as a message (a string, bytes, packed numbers) may change. No length prefix moves, so the blob
//! stays valid without its schema; a match that touches framing is left alone and reported. Standalone
//! FTS5 virtual tables (`conversations_fts`) have their indexed text columns updated through FTS5 —
//! preserving exact UTF-8 byte lengths when the table carries `*_byte_offsets` step-offset columns so
//! offsets into `user_body`/`agent_body` never shift — and then `INSERT INTO <fts>(<fts>) VALUES('optimize')`
//! merges away old index segments (external-content FTS5 tables run `'rebuild'` after their content
//! table is scrubbed; contentless FTS5 tables report `Incomplete`). Then the database is vacuumed when
//! rows or the main file held a value (skipped when only the WAL held it and checkpointing leaves the
//! main file clean) and its WAL truncated, and the raw bytes of the file and its WAL/journal are
//! scanned again. See docs/deviations.md → "Antigravity store scrub".
use super::redactor::{compile_items, mentions, rewrite_strings, RedactItem, RedactOutcome};
use regex::bytes::Regex as BytesRegex;
use rusqlite::{types::Value as SqlValue, Connection, ErrorCode, OpenFlags, TransactionBehavior};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

const SCAN_CHUNK: usize = 8 << 20;
/// Bytes kept from one chunk to the next, so a match straddling a chunk boundary is still seen.
const SCAN_OVERLAP: usize = 1 << 20;
const MAX_PROTO_DEPTH: usize = 64;

/// Every store file of one agy conversation under `brain_dirs` (regular files only, no links).
pub fn agy_store_files(conversation_id: &str, brain_dirs: &[PathBuf]) -> Vec<PathBuf> {
    if !crate::antigravity::history::is_safe_session_id(conversation_id) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for brain in brain_dirs {
        let logs = brain.join(conversation_id).join(".system_generated").join("logs");
        for name in ["transcript.jsonl", "transcript_full.jsonl"] {
            push_file(&mut out, logs.join(name));
        }
        if let Ok(kinds) = fs::read_dir(logs.join("chunks")) {
            for kind in kinds.flatten() {
                if !kind.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                if let Ok(chunks) = fs::read_dir(kind.path()) {
                    for chunk in chunks.flatten() {
                        let p = chunk.path();
                        if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                            push_file(&mut out, p);
                        }
                    }
                }
            }
        }
        if let Some(root) = brain.parent() {
            push_file(&mut out, root.join("conversations").join(format!("{conversation_id}.db")));
            push_file(&mut out, root.join("conversation_summaries.db"));
            for name in SUMMARIES_PROTO_FILES {
                push_file(&mut out, root.join(name));
            }
        }
    }
    out
}

/// The per-store summary files agy keeps beside its databases (protobuf: conversation ids, titles, ~45-char previews).
pub(super) fn is_summaries_proto(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| SUMMARIES_PROTO_FILES.contains(&n))
}

pub(super) const SUMMARIES_PROTO_FILES: [&str; 2] = ["jetbox_summaries_proto.pb", "agyhub_summaries_proto.pb"];

/// The largest summaries file read whole (the real ones are about 100 KB).
const MAX_SUMMARIES_PROTO_BYTES: u64 = 256 << 20;

/// Same-length scrub of one `*_summaries_proto.pb` file (ppm/142): the file is one protobuf message, so a value is
/// masked the way a database blob's is (no length prefix moves) and the bytes are written back in place. A file that
/// changes while it is read (agy rewrites it) is `Busy` and read again on the next try; a value that cannot be masked
/// safely (framing, or a file that does not parse) is `Incomplete`, never `Clean`.
pub fn scrub_summaries_proto(path: &Path, values: &[(String, String)]) -> RedactOutcome {
    let items = compile_items(values);
    if items.is_empty() {
        return RedactOutcome::Clean;
    }
    let bytes = byte_items(&items);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("pb").to_owned();
    let before = match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            log_warn!("vault", "agy store {name}: not a regular file; left untouched");
            return RedactOutcome::Incomplete;
        }
        Err(_) => return RedactOutcome::Missing,
    };
    if before.len() > MAX_SUMMARIES_PROTO_BYTES {
        log_warn!("vault", "agy store {name}: too large to scrub ({} bytes); an issued vault value may remain in it", before.len());
        return RedactOutcome::Incomplete;
    }
    let mut buf = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return RedactOutcome::Missing,
        Err(_) => return RedactOutcome::Busy,
    };
    if !bytes_mention(&buf, &bytes) {
        return RedactOutcome::Clean;
    }
    let (changed, left) = mask_blob(&mut buf, &bytes);
    if changed {
        // Not the file we read any more: agy rewrote it, so writing our copy back would undo its write.
        let same = fs::metadata(path).is_ok_and(|m| m.len() == before.len() && m.modified().ok() == before.modified().ok());
        if !same {
            return RedactOutcome::Busy;
        }
        let written = fs::OpenOptions::new().write(true).open(path).and_then(|mut f| {
            use std::io::Write;
            f.write_all(&buf)?;
            f.flush()
        });
        if written.is_err() {
            return RedactOutcome::Busy;
        }
    }
    if left > 0 || file_mentions(path, &bytes).unwrap_or(true) {
        log_warn!("vault", "agy store {name}: an issued vault value is still in the file after the scrub ({left} match(es) left)");
        return RedactOutcome::Incomplete;
    }
    RedactOutcome::Changed
}

/// Schedules the scrub of an agy turn's store exactly once: on `fire` when the turn ends, or when the guard is dropped
/// by any other way out of the turn (a `?`, a cancelled future), so no exit leaves a handed-out value in agy's store.
pub struct TurnScrub {
    redactor: super::redactor::TranscriptRedactor,
    session_id: String,
    conversation: String,
    brain_dirs: Vec<PathBuf>,
    fired: bool,
}

impl TurnScrub {
    pub fn new(redactor: &super::redactor::TranscriptRedactor, session_id: &str, conversation: &str, brain_dirs: &[PathBuf]) -> Self {
        Self { redactor: redactor.clone(), session_id: session_id.to_owned(), conversation: conversation.to_owned(), brain_dirs: brain_dirs.to_vec(), fired: false }
    }

    pub fn fire(&mut self) {
        if self.fired {
            return;
        }
        self.fired = true;
        let (conversation, dirs) = (self.conversation.clone(), self.brain_dirs.clone());
        self.redactor.schedule_turn_ended(self.session_id.clone(), super::redactor::never_running(), move || agy_store_files(&conversation, &dirs));
    }
}

impl Drop for TurnScrub {
    fn drop(&mut self) {
        // Scheduling spawns a task: with no runtime (a process shutting down) there is nothing left to run it.
        if tokio::runtime::Handle::try_current().is_ok() {
            self.fire();
        }
    }
}

fn push_file(out: &mut Vec<PathBuf>, p: PathBuf) {
    if fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) && !out.contains(&p) {
        out.push(p);
    }
}

struct ByteItem {
    tag: Vec<u8>,
    patterns: Vec<BytesRegex>,
}

/// The redactor's patterns over bytes. The tag keeps only characters that are inert in JSON and text.
fn byte_items(items: &[RedactItem]) -> Vec<ByteItem> {
    items
        .iter()
        .map(|it| {
            let clean: String = it
                .name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.'))
                .collect();
            ByteItem {
                tag: format!("[vault:{clean}]").into_bytes(),
                patterns: it.patterns.iter().filter_map(|p| BytesRegex::new(p.as_str()).ok()).collect(),
            }
        })
        .collect()
}

fn bytes_mention(buf: &[u8], items: &[ByteItem]) -> bool {
    items.iter().any(|it| it.patterns.iter().any(|p| p.is_match(buf)))
}

/// Whether a file's raw bytes hold a value, read in chunks. A missing file holds none.
fn file_mentions(path: &Path, items: &[ByteItem]) -> io::Result<bool> {
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let mut buf: Vec<u8> = Vec::with_capacity(SCAN_CHUNK + SCAN_OVERLAP);
    let mut chunk = vec![0u8; SCAN_CHUNK];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            return Ok(false);
        }
        buf.extend_from_slice(&chunk[..n]);
        if bytes_mention(&buf, items) {
            return Ok(true);
        }
        if buf.len() > SCAN_OVERLAP {
            buf.drain(..buf.len() - SCAN_OVERLAP);
        }
    }
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn sidecars_mention(path: &Path, items: &[ByteItem]) -> io::Result<bool> {
    Ok(file_mentions(&sidecar_path(path, "-wal"), items)?
        || file_mentions(&sidecar_path(path, "-journal"), items)?)
}

fn store_mentions(path: &Path, items: &[ByteItem]) -> io::Result<bool> {
    Ok(file_mentions(path, items)? || sidecars_mention(path, items)?)
}

fn varint(b: &[u8]) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for (i, &byte) in b.iter().enumerate().take(10) {
        v |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

/// The bytes of a protobuf message that may change without changing its framing: those inside a
/// length-delimited payload that does not itself parse as a message. `None` when `buf` is no message.
/// A string that happens to parse as a message only makes fewer bytes free (a refusal, never damage).
fn free_bytes(buf: &[u8]) -> Option<Vec<bool>> {
    let mut free = vec![false; buf.len()];
    parse_message(buf, 0, 0, &mut free).then_some(free)
}

fn parse_message(buf: &[u8], base: usize, depth: usize, free: &mut [bool]) -> bool {
    let mut i = 0;
    while i < buf.len() {
        let Some((key, n)) = varint(&buf[i..]) else { return false };
        i += n;
        if key >> 3 == 0 {
            return false;
        }
        match key & 7 {
            0 => {
                let Some((_, n)) = varint(&buf[i..]) else { return false };
                i += n;
            }
            1 | 5 => {
                let width = if key & 7 == 1 { 8 } else { 4 };
                if buf.len() - i < width {
                    return false;
                }
                i += width;
            }
            2 => {
                let Some((len, n)) = varint(&buf[i..]) else { return false };
                i += n;
                let Some(len) = usize::try_from(len).ok().filter(|l| *l <= buf.len() - i) else {
                    return false;
                };
                let at = base + i;
                let nested = depth < MAX_PROTO_DEPTH
                    && len > 0
                    && parse_message(&buf[i..i + len], at, depth + 1, free);
                if !nested {
                    // Also clears what a failed attempt marked. Past the depth limit nothing is free.
                    let mark = depth < MAX_PROTO_DEPTH;
                    free[at..at + len].iter_mut().for_each(|f| *f = mark);
                }
                i += len;
            }
            // Groups (3, 4) are not used by agy and cannot be framed without a schema.
            _ => return false,
        }
    }
    true
}

/// `k` bytes of `[vault:<name>]`, padded with `#`, or as much of `[vault]` as fits.
fn marker(tag: &[u8], k: usize) -> Vec<u8> {
    let head: &[u8] = if k >= tag.len() {
        tag
    } else if k >= 7 {
        b"[vault]"
    } else {
        b""
    };
    let mut out = head.to_vec();
    out.resize(k, b'#');
    out
}

/// Masks every match in a protobuf blob in place, keeping its length. Returns (changed, matches left).
fn mask_blob(blob: &mut [u8], items: &[ByteItem]) -> (bool, usize) {
    let free = free_bytes(blob);
    let mut changed = false;
    let mut left = 0;
    for item in items {
        for p in &item.patterns {
            let ranges: Vec<_> = p.find_iter(blob).map(|m| m.range()).collect();
            for r in ranges {
                let positions: Vec<usize> = r.filter(|&i| !blob[i].is_ascii_whitespace() && blob[i] != 0x0b).collect();
                if !free.as_ref().is_some_and(|f| positions.iter().all(|&i| f[i])) {
                    left += 1;
                    continue;
                }
                for (&i, b) in positions.iter().zip(marker(&item.tag, positions.len())) {
                    blob[i] = b;
                }
                changed = true;
            }
        }
    }
    (changed, left)
}

/// A text column: JSON is rewritten string by string as in a transcript, other text by pattern.
fn scrub_text(text: &str, items: &[RedactItem]) -> (Option<String>, bool) {
    if !mentions(text, items) {
        return (None, false);
    }
    let out = match serde_json::from_str::<Value>(text) {
        Ok(v) => rewrite_strings(v, items, 0).to_string(),
        Err(_) => {
            let mut s = text.to_owned();
            for it in items {
                let clean: String = it.name.chars().filter(|c| *c != '[' && *c != ']').collect();
                let tag = format!("[vault:{clean}]");
                for p in &it.patterns {
                    s = p.replace_all(&s, regex::NoExpand(tag.as_str())).into_owned();
                }
            }
            s
        }
    };
    let left = mentions(&out, items);
    ((out != text).then_some(out), left)
}

/// Byte-length-preserving text replacement for FTS5 tables that carry `*_byte_offsets` columns
/// pointing into `user_body`/`agent_body` (ppm/139). Each matched UTF-8 span keeps its exact byte
/// count using ASCII `marker` (`[vault:<clean>]` padded with `#`, or `[vault]#…`, or `###`), while
/// keeping `\n`/`\r` line boundaries at their original byte offsets.
fn scrub_text_same_len(text: &str, items: &[RedactItem]) -> (Option<String>, bool) {
    if !mentions(text, items) {
        return (None, false);
    }
    let mut out = text.to_owned();
    for it in items {
        let clean: String = it
            .name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.'))
            .collect();
        let tag = format!("[vault:{clean}]").into_bytes();
        for p in &it.patterns {
            let ranges: Vec<_> = p.find_iter(&out).map(|m| m.range()).collect();
            if ranges.is_empty() {
                continue;
            }
            let mut next = String::with_capacity(out.len());
            let mut cursor = 0usize;
            for r in ranges {
                next.push_str(&out[cursor..r.start]);
                let matched = &out[r.start..r.end];
                let non_nl_bytes: usize = matched
                    .chars()
                    .filter(|&c| c != '\n' && c != '\r')
                    .map(char::len_utf8)
                    .sum();
                let mark = marker(&tag, non_nl_bytes);
                let mut mi = 0usize;
                for ch in matched.chars() {
                    if ch == '\n' || ch == '\r' {
                        next.push(ch);
                    } else {
                        let n = ch.len_utf8();
                        // `mark` is pure ASCII, so every byte slice is valid UTF-8 of length `n`.
                        next.push_str(std::str::from_utf8(&mark[mi..mi + n]).unwrap());
                        mi += n;
                    }
                }
                cursor = r.end;
            }
            next.push_str(&out[cursor..]);
            debug_assert_eq!(next.len(), out.len());
            out = next;
        }
    }
    let left = mentions(&out, items);
    ((out != text).then_some(out), left)
}

fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn split_sql_word(s: &str) -> Option<(&str, &str)> {
    let end = s
        .char_indices()
        .find(|&(_, c)| !(c.is_ascii_alphanumeric() || c == '_'))
        .map(|(i, _)| i)
        .unwrap_or(s.len());
    (end > 0).then(|| (&s[..end], &s[end..]))
}

fn take_sql_ident(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    let first = s.chars().next()?;
    match first {
        '"' | '`' | '\'' => {
            let mut out = String::new();
            let mut chars = s[first.len_utf8()..].char_indices().peekable();
            while let Some((i, c)) = chars.next() {
                if c == first {
                    if let Some(&(_, next)) = chars.peek() {
                        if next == first {
                            chars.next();
                            out.push(first);
                            continue;
                        }
                    }
                    return Some((out, &s[first.len_utf8() + i + c.len_utf8()..]));
                }
                out.push(c);
            }
            None
        }
        '[' => {
            let close = s[1..].find(']')?;
            Some((s[1..1 + close].to_owned(), &s[2 + close..]))
        }
        _ => {
            let end = s
                .char_indices()
                .find(|&(_, c)| c.is_whitespace() || matches!(c, '(' | ')' | ',' | '=' | '.'))
                .map(|(i, _)| i)
                .unwrap_or(s.len());
            (end > 0).then(|| (s[..end].to_owned(), &s[end..]))
        }
    }
}

fn extract_paren_body(s: &str) -> Option<&str> {
    let mut depth = 1usize;
    let mut quote: Option<char> = None;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if q == '[' {
                if c == ']' {
                    quote = None;
                }
            } else if c == q {
                if chars.peek().is_some_and(|&(_, next)| next == q) {
                    chars.next();
                } else {
                    quote = None;
                }
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' | '[' => quote = Some(c),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[..i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_sql_args(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if q == '[' {
                if c == ']' {
                    quote = None;
                }
            } else if c == q {
                if chars.peek().is_some_and(|&(_, next)| next == q) {
                    chars.next();
                } else {
                    quote = None;
                }
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' | '[' => quote = Some(c),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn find_unquoted_eq(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if q == '[' {
                if c == ']' {
                    quote = None;
                }
            } else if c == q {
                if chars.peek().is_some_and(|&(_, next)| next == q) {
                    chars.next();
                } else {
                    quote = None;
                }
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' | '[' => quote = Some(c),
            '=' => return Some(i),
            _ => {}
        }
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
enum Fts5Kind {
    /// Standalone contentful FTS5 table (no `content=` option). Holds lowercase `UNINDEXED` column names.
    Standalone(HashSet<String>),
    /// External-content FTS5 table (`content='other_table'`). Rebuilt via `'rebuild'` after regular tables are scrubbed.
    ExternalContent,
    /// Contentless FTS5 table (`content=''`). Cannot be updated or rebuilt; forces `Incomplete`.
    Contentless,
}

/// Parses a `CREATE VIRTUAL TABLE ... USING fts5(...)` DDL, classifying standalone, external-content
/// (`content='tbl'`) and contentless (`content=''`) tables. Returns `None` for non-FTS5 tables.
fn parse_fts5_table(sql: &str) -> Option<Fts5Kind> {
    let mut rest = sql.trim_start();
    for kw in ["CREATE", "VIRTUAL", "TABLE"] {
        let (tok, after) = split_sql_word(rest)?;
        if !tok.eq_ignore_ascii_case(kw) {
            return None;
        }
        rest = after.trim_start();
    }
    if let Some((tok, after)) = split_sql_word(rest) {
        if tok.eq_ignore_ascii_case("IF") {
            let (t2, a2) = split_sql_word(after.trim_start())?;
            let (t3, a3) = split_sql_word(a2.trim_start())?;
            if t2.eq_ignore_ascii_case("NOT") && t3.eq_ignore_ascii_case("EXISTS") {
                rest = a3.trim_start();
            }
        }
    }
    let (_, after_name) = take_sql_ident(rest)?;
    rest = after_name.trim_start();
    if let Some(after_dot) = rest.strip_prefix('.') {
        let (_, after_tbl) = take_sql_ident(after_dot.trim_start())?;
        rest = after_tbl.trim_start();
    }
    let (using_kw, after_using) = split_sql_word(rest)?;
    if !using_kw.eq_ignore_ascii_case("USING") {
        return None;
    }
    let (module, after_mod) = split_sql_word(after_using.trim_start())?;
    if !module.eq_ignore_ascii_case("fts5") {
        return None;
    }
    let open = after_mod.trim_start().strip_prefix('(')?;
    let body = extract_paren_body(open)?;

    let mut unindexed = HashSet::new();
    let mut content_option: Option<bool> = None; // Some(true) = external content, Some(false) = contentless
    for raw_arg in split_sql_args(body) {
        let arg = raw_arg.trim();
        if arg.is_empty() {
            continue;
        }
        if let Some(eq) = find_unquoted_eq(arg) {
            let key_raw = arg[..eq].trim();
            let key = take_sql_ident(key_raw)
                .map(|(k, _)| k)
                .unwrap_or_else(|| key_raw.to_owned());
            if key.eq_ignore_ascii_case("content") {
                let val_raw = arg[eq + 1..].trim();
                let val = take_sql_ident(val_raw)
                    .map(|(v, _)| v)
                    .unwrap_or_else(|| val_raw.to_owned());
                content_option = Some(!val.is_empty());
            }
            continue;
        }
        let Some((col, tail)) = take_sql_ident(arg) else {
            continue;
        };
        if tail.split_whitespace().any(|w| w.eq_ignore_ascii_case("UNINDEXED")) {
            unindexed.insert(col.to_ascii_lowercase());
        }
    }
    match content_option {
        Some(true) => Some(Fts5Kind::ExternalContent),
        Some(false) => Some(Fts5Kind::Contentless),
        None => Some(Fts5Kind::Standalone(unindexed)),
    }
}

fn scrub_fts5_table(
    tx: &rusqlite::Transaction<'_>,
    table: &str,
    unindexed: &HashSet<String>,
    items: &[RedactItem],
    rows: &mut usize,
    left: &mut usize,
) -> rusqlite::Result<()> {
    let t = quote_ident(table);
    let all_cols: Vec<String> = tx
        .prepare("SELECT name FROM pragma_table_info(?1)")?
        .query_map([table], |r| r.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    let preserve_len = all_cols
        .iter()
        .any(|c| c.to_ascii_lowercase().ends_with("_byte_offsets"));
    let cols: Vec<String> = all_cols
        .into_iter()
        .filter(|c| !unindexed.contains(&c.to_ascii_lowercase()))
        .collect();
    if cols.is_empty() {
        return Ok(());
    }
    let quoted_cols: Vec<String> = cols.iter().map(|c| quote_ident(c)).collect();
    let ids: Vec<i64> = tx
        .prepare(&format!("SELECT rowid FROM {t}"))?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let select_sql = format!("SELECT {} FROM {t} WHERE rowid=?1", quoted_cols.join(", "));
    let mut select_stmt = tx.prepare(&select_sql)?;
    for id in ids {
        let values: Vec<SqlValue> = select_stmt.query_row([id], |r| {
            (0..cols.len()).map(|i| r.get(i)).collect()
        })?;
        let mut set_clauses = Vec::new();
        let mut params = Vec::new();
        for (qcol, val) in quoted_cols.iter().zip(values) {
            if let SqlValue::Text(s) = val {
                let (out, l) = if preserve_len {
                    scrub_text_same_len(&s, items)
                } else {
                    scrub_text(&s, items)
                };
                *left += usize::from(l);
                if let Some(new_s) = out {
                    params.push(SqlValue::Text(new_s));
                    set_clauses.push(format!("{qcol}=?{}", params.len()));
                }
            }
        }
        if !set_clauses.is_empty() {
            params.push(SqlValue::Integer(id));
            let update_sql = format!(
                "UPDATE {t} SET {} WHERE rowid=?{}",
                set_clauses.join(", "),
                params.len()
            );
            tx.execute(&update_sql, rusqlite::params_from_iter(params))?;
            *rows += 1;
        }
    }
    Ok(())
}

struct Scrubbed {
    rows: usize,
    left: usize,
    wal_busy: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    vacuumed: bool,
}

fn scrub_rows(
    path: &Path,
    items: &[RedactItem],
    bytes: &[ByteItem],
    busy_timeout: Duration,
    main_has: bool,
) -> rusqlite::Result<Scrubbed> {
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(busy_timeout)?;
    conn.pragma_update(None, "secure_delete", "ON")?;
    let mut rows = 0;
    let mut left = 0;
    let mut fts5_optimize: Vec<String> = Vec::new();
    let mut fts5_rebuild: Vec<String> = Vec::new();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let tables: Vec<(String, String)> = tx
        .prepare("SELECT name, coalesce(sql,'') FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite!_%' ESCAPE '!'")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let virtual_tables: Vec<String> = tables
        .iter()
        .filter(|(_, sql)| sql.trim_start().to_ascii_uppercase().starts_with("CREATE VIRTUAL"))
        .map(|(n, _)| format!("{n}_"))
        .collect();
    for (table, sql) in &tables {
        let upper = sql.trim_start().to_ascii_uppercase();
        if upper.starts_with("CREATE VIRTUAL") {
            match parse_fts5_table(sql) {
                Some(Fts5Kind::Standalone(unindexed)) => {
                    scrub_fts5_table(&tx, table, &unindexed, items, &mut rows, &mut left)?;
                    fts5_optimize.push(table.clone());
                }
                Some(Fts5Kind::ExternalContent) => {
                    // Rebuild after all regular tables (including the backing content table) are scrubbed.
                    fts5_rebuild.push(table.clone());
                }
                Some(Fts5Kind::Contentless) => {
                    // Contentless FTS5 cannot be updated or rebuilt; report Incomplete.
                    left += 1;
                }
                None => {}
            }
            continue;
        }
        // Shadow tables of virtual tables and WITHOUT ROWID tables are not rewritten directly;
        // whatever they hold is still seen by the raw scan afterwards and reported.
        if upper.contains("WITHOUT ROWID")
            || virtual_tables.iter().any(|v| table.starts_with(v.as_str()))
        {
            continue;
        }
        let t = quote_ident(table);
        let cols: Vec<String> = tx
            .prepare("SELECT name FROM pragma_table_info(?1) WHERE pk = 0")?
            .query_map([table], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for col in cols {
            let c = quote_ident(&col);
            let ids: Vec<i64> = tx
                .prepare(&format!("SELECT rowid FROM {t} WHERE typeof({c}) IN ('blob','text')"))?
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for id in ids {
                let value: SqlValue = tx.query_row(&format!("SELECT {c} FROM {t} WHERE rowid=?1"), [id], |r| r.get(0))?;
                let new = match value {
                    SqlValue::Blob(mut b) => {
                        let (changed, l) = mask_blob(&mut b, bytes);
                        left += l;
                        changed.then_some(SqlValue::Blob(b))
                    }
                    SqlValue::Text(s) => {
                        let (out, l) = scrub_text(&s, items);
                        left += usize::from(l);
                        out.map(SqlValue::Text)
                    }
                    _ => None,
                };
                if let Some(new) = new {
                    tx.execute(&format!("UPDATE {t} SET {c}=?1 WHERE rowid=?2"), rusqlite::params![new, id])?;
                    rows += 1;
                }
            }
        }
    }
    // Merge standalone FTS5 segments and rebuild external-content FTS5 tables before VACUUM.
    for table in &fts5_optimize {
        let t = quote_ident(table);
        tx.execute(&format!("INSERT INTO {t}({t}) VALUES('optimize')"), [])?;
    }
    for table in &fts5_rebuild {
        let t = quote_ident(table);
        tx.execute(&format!("INSERT INTO {t}({t}) VALUES('rebuild')"), [])?;
    }
    tx.commit()?;
    // Old copies of a row (agy rewrites a step as it streams) and old FTS5 segments sit in free pages
    // and freeblocks. When rows and the main file are already clean and only the WAL held the value,
    // truncate the WAL directly and fall back to VACUUM only if checkpointing moved dirty bytes into
    // the main file.
    let mut vacuumed = false;
    let mut wal_busy;
    if main_has || rows > 0 {
        conn.execute_batch("VACUUM")?;
        vacuumed = true;
        wal_busy = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i64>(0))? != 0;
    } else {
        wal_busy = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i64>(0))? != 0;
        if !wal_busy && file_mentions(path, bytes).unwrap_or(true) {
            conn.execute_batch("VACUUM")?;
            vacuumed = true;
            wal_busy = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i64>(0))? != 0;
        }
    }
    Ok(Scrubbed { rows, left, wal_busy, vacuumed })
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if matches!(f.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

/// Scrubs one Antigravity SQLite database (`conversations/<id>.db` or `conversation_summaries.db`).
/// `Clean` when neither the file nor its WAL/journal holds a value; `Busy` when agy held a lock
/// (the redactor tries again); `Incomplete` when a value is still in the file's bytes afterwards.
pub fn scrub_conversation_db(path: &Path, values: &[(String, String)]) -> RedactOutcome {
    scrub_conversation_db_with_timeout(path, values, Duration::from_secs(2))
}

pub(super) fn scrub_conversation_db_with_timeout(
    path: &Path,
    values: &[(String, String)],
    busy_timeout: Duration,
) -> RedactOutcome {
    let items = compile_items(values);
    if items.is_empty() {
        return RedactOutcome::Clean;
    }
    let bytes = byte_items(&items);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("db").to_owned();
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => {
            log_warn!("vault", "agy store {name}: not a regular file; left untouched");
            return RedactOutcome::Incomplete;
        }
        Err(_) => return RedactOutcome::Missing,
    }
    let main_has = match file_mentions(path, &bytes) {
        Ok(v) => v,
        Err(_) => return RedactOutcome::Busy,
    };
    let sidecar_has = match sidecars_mention(path, &bytes) {
        Ok(v) => v,
        Err(_) => return RedactOutcome::Busy,
    };
    if !main_has && !sidecar_has {
        return RedactOutcome::Clean;
    }
    let scrubbed = match scrub_rows(path, &items, &bytes, busy_timeout, main_has) {
        Ok(s) => s,
        Err(e) if is_busy(&e) => return RedactOutcome::Busy,
        Err(e) => {
            log_warn!("vault", "agy store {name}: scrub failed: {e}");
            return RedactOutcome::Incomplete;
        }
    };
    if scrubbed.wal_busy {
        return RedactOutcome::Busy;
    }
    if scrubbed.left > 0 || store_mentions(path, &bytes).unwrap_or(true) {
        log_warn!("vault", "agy store {name}: an issued vault value is still in the file after the scrub ({} match(es) left in rows, {} row(s) rewritten)", scrubbed.left, scrubbed.rows);
        return RedactOutcome::Incomplete;
    }
    RedactOutcome::Changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::redactor::TranscriptRedactor;

    const CANARY: &str = "AGY-CANARY-7f3a91c2";
    const NAME: &str = "Agy canary";
    const TOKEN_CANARY: &str = "AGYUNBROKENSECRET998877";
    const TOKEN_NAME: &str = "Agy token";

    fn vals() -> Vec<(String, String)> {
        vec![(NAME.into(), CANARY.into())]
    }

    fn both_vals() -> Vec<(String, String)> {
        vec![(NAME.into(), CANARY.into()), (TOKEN_NAME.into(), TOKEN_CANARY.into())]
    }

    // A minimal protobuf writer for the fixtures.
    fn key(field: u64, wt: u64, out: &mut Vec<u8>) {
        put_varint((field << 3) | wt, out);
    }
    fn put_varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    fn len_field(field: u64, body: &[u8], out: &mut Vec<u8>) {
        key(field, 2, out);
        put_varint(body.len() as u64, out);
        out.extend_from_slice(body);
    }
    fn int_field(field: u64, v: u64, out: &mut Vec<u8>) {
        key(field, 0, out);
        put_varint(v, out);
    }

    /// Shaped like an agy step: ids and status varints, a nested message with the model's text and a
    /// tool call whose arguments are a JSON string (escaped canary inside).
    fn step_blob(text: &str) -> Vec<u8> {
        let mut call = Vec::new();
        len_field(1, b"run_command", &mut call);
        let args = serde_json::to_string(&serde_json::json!({"CommandLine": format!("echo \"{text}\"")})).unwrap();
        len_field(2, args.as_bytes(), &mut call);
        let mut planner = Vec::new();
        len_field(1, format!("The key is {text}, done.").as_bytes(), &mut planner);
        len_field(7, &call, &mut planner);
        int_field(3, 1_765_000_000, &mut planner);
        let mut step = Vec::new();
        int_field(1, 15, &mut step);
        int_field(4, 3, &mut step);
        len_field(5, &planner, &mut step);
        key(9, 1, &mut step);
        step.extend_from_slice(&42u64.to_le_bytes());
        step
    }

    /// Reads a message into (field, wire type, payload) leaves, recursing where `nested` says so.
    fn decode(buf: &[u8]) -> Vec<(u64, u64, Vec<u8>)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < buf.len() {
            let (k, n) = varint(&buf[i..]).expect("key");
            i += n;
            match k & 7 {
                0 => {
                    let (_, n) = varint(&buf[i..]).expect("varint");
                    out.push((k >> 3, 0, buf[i..i + n].to_vec()));
                    i += n;
                }
                1 => {
                    out.push((k >> 3, 1, buf[i..i + 8].to_vec()));
                    i += 8;
                }
                2 => {
                    let (l, n) = varint(&buf[i..]).expect("len");
                    i += n;
                    out.push((k >> 3, 2, buf[i..i + l as usize].to_vec()));
                    i += l as usize;
                }
                wt => panic!("wire type {wt}"),
            }
        }
        assert_eq!(i, buf.len(), "message ends on a field boundary");
        out
    }

    fn agy_schema(conn: &Connection) {
        conn.execute_batch(
            "PRAGMA auto_vacuum=INCREMENTAL;
             PRAGMA journal_mode=WAL;
             CREATE TABLE `trajectory_meta` (`trajectory_id` text,`cascade_id` text,`trajectory_type` integer,`source` integer,PRIMARY KEY (`trajectory_id`));
             CREATE TABLE `steps` (`idx` integer,`step_type` integer NOT NULL DEFAULT 0,`status` integer NOT NULL DEFAULT 0,`has_subtrajectory` numeric NOT NULL DEFAULT false,`metadata` blob,`error_details` blob,`permissions` blob,`task_details` blob,`render_info` blob,`step_payload` blob,`step_format` integer NOT NULL DEFAULT 0,PRIMARY KEY (`idx`));
             CREATE INDEX `idx_steps_status` ON `steps`(`status`);
             CREATE TABLE `gen_metadata` (`idx` integer,`data` blob,`size` integer NOT NULL DEFAULT 0,PRIMARY KEY (`idx`));
             CREATE TABLE `trajectory_metadata_blob` (`id` text DEFAULT \"main\",`data` blob,PRIMARY KEY (`id`));",
        )
        .unwrap();
    }

    /// A store root with one conversation that has seen the canary: transcripts, chunks and a
    /// conversation database in WAL mode, including an old copy of a step that agy overwrote.
    fn fake_store(root: &Path, id: &str) -> (PathBuf, Connection) {
        let logs = root.join("brain").join(id).join(".system_generated").join("logs");
        fs::create_dir_all(logs.join("chunks").join("transcript")).unwrap();
        let line = |i: usize, text: &str| {
            serde_json::json!({"step_index": i, "type": "PLANNER_RESPONSE", "content": text, "tool_calls": [{"name": "run_command", "args": {"CommandLine": format!("echo {text}")}}]}).to_string()
        };
        let body = format!(
            "{}\n{}\n",
            serde_json::json!({"step_index": 0, "type": "USER_INPUT", "content": "read the key"}),
            line(1, &format!("The key is {CANARY}"))
        );
        fs::write(logs.join("transcript.jsonl"), &body).unwrap();
        fs::write(logs.join("transcript_full.jsonl"), &body).unwrap();
        fs::write(logs.join("chunks").join("transcript").join("00000000.jsonl"), &body).unwrap();
        fs::create_dir_all(root.join("conversations")).unwrap();
        let db = root.join("conversations").join(format!("{id}.db"));
        let agy = Connection::open(&db).unwrap();
        agy_schema(&agy);
        agy.execute("INSERT INTO trajectory_meta VALUES (?1, 'c1', 1, 2)", [id]).unwrap();
        // agy streams a step and rewrites it: the first version's pages are freed, not wiped.
        let streaming = step_blob(&format!("{CANARY} {}", "x".repeat(6000)));
        agy.execute("INSERT INTO steps(idx, step_type, metadata, step_payload) VALUES (0, 14, ?1, ?2)", rusqlite::params![step_blob("hello"), streaming]).unwrap();
        agy.execute("UPDATE steps SET step_payload=?1 WHERE idx=0", [step_blob("short")]).unwrap();
        agy.execute("INSERT INTO steps(idx, step_type, metadata, step_payload) VALUES (1, 15, ?1, ?2)", rusqlite::params![step_blob("meta"), step_blob(CANARY)]).unwrap();
        // The value split across two fields by bytes that are whitespace and framing at once (the second
        // field's `\n` key and `\t` length) is still masked, and the framing is kept.
        let mut split = Vec::new();
        len_field(1, b"half AGY-CANARY", &mut split);
        len_field(1, b"-7f3a91c2", &mut split);
        agy.execute("INSERT INTO gen_metadata(idx, data, size) VALUES (0, ?1, 1)", [split]).unwrap();
        agy.execute("INSERT INTO trajectory_metadata_blob(id, data) VALUES ('main', ?1)", [step_blob("nothing")]).unwrap();
        (db, agy)
    }

    fn raw_store_holds(path: &Path) -> bool {
        let items = byte_items(&compile_items(&vals()));
        store_mentions(path, &items).unwrap()
    }

    fn assert_jsonl_clean(path: &Path) {
        let text = fs::read_to_string(path).unwrap();
        assert!(!text.contains(CANARY), "{} still holds the canary", path.display());
        for line in text.lines() {
            serde_json::from_str::<Value>(line).expect("every line still parses");
        }
        assert!(text.contains(&format!("[vault:{NAME}]")), "{} has no tag", path.display());
    }

    #[test]
    fn free_bytes_frees_only_string_payloads() {
        let blob = step_blob(CANARY);
        let free = free_bytes(&blob).expect("a step parses");
        let at = blob.windows(CANARY.len()).position(|w| w == CANARY.as_bytes()).unwrap();
        assert!(free[at..at + CANARY.len()].iter().all(|f| *f));
        assert!(!free[0], "a key byte is framing");
        assert!(free_bytes(b"\x0b\x00").is_none(), "a group is not a message this scrub reads");
    }

    #[test]
    fn a_blob_keeps_its_length_and_shape_and_loses_the_value() {
        let before = step_blob(CANARY);
        let mut after = before.clone();
        let (changed, left) = mask_blob(&mut after, &byte_items(&compile_items(&vals())));
        assert!(changed);
        assert_eq!(left, 0);
        assert_eq!(after.len(), before.len());
        assert!(!after.windows(CANARY.len()).any(|w| w == CANARY.as_bytes()));
        // Same fields at every level; the planner's text and the JSON arguments still read.
        let (b, a) = (decode(&before), decode(&after));
        assert_eq!(b.iter().map(|f| (f.0, f.1)).collect::<Vec<_>>(), a.iter().map(|f| (f.0, f.1)).collect::<Vec<_>>());
        let planner = decode(&a.iter().find(|f| f.0 == 5).unwrap().2);
        let text = String::from_utf8(planner.iter().find(|f| f.0 == 1).unwrap().2.clone()).unwrap();
        assert_eq!(text, format!("The key is [vault:{NAME}]{}, done.", "#".repeat(CANARY.len() - NAME.len() - 8)));
        let call = decode(&planner.iter().find(|f| f.0 == 7).unwrap().2);
        let args: Value = serde_json::from_slice(&call.iter().find(|f| f.0 == 2).unwrap().2).expect("arguments are still JSON");
        assert!(args["CommandLine"].as_str().unwrap().starts_with("echo \"[vault:"));
    }

    #[test]
    fn a_match_across_framing_is_left_alone_and_reported() {
        // "ABCD" ends one field and the next key is 0x52 ('R'): the pattern "ABCDR" would touch a key byte.
        let mut blob = Vec::new();
        len_field(1, b"xxABCD", &mut blob);
        len_field(10, b"\x03zz", &mut blob);
        let original = blob.clone();
        let (changed, left) = mask_blob(&mut blob, &byte_items(&compile_items(&[("K".into(), "ABCDR".into())])));
        assert!(!changed);
        assert_eq!(left, 1);
        assert_eq!(blob, original);
    }

    #[test]
    fn short_and_long_markers_fill_exactly() {
        assert_eq!(marker(b"[vault:K]", 12), b"[vault:K]###");
        assert_eq!(marker(b"[vault:Long name]", 8), b"[vault]#");
        assert_eq!(marker(b"[vault:K]", 5), b"#####");
    }

    #[test]
    fn store_files_are_the_transcripts_chunks_and_conversation_db() {
        let dir = tempfile::tempdir().unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        let (db, _agy) = fake_store(dir.path(), id);
        let summaries = dir.path().join("conversation_summaries.db");
        let _sum = seed_summaries_db(&summaries, id, "WAL");
        let files = agy_store_files(id, &[dir.path().join("brain"), dir.path().join("missing").join("brain")]);
        let logs = dir.path().join("brain").join(id).join(".system_generated").join("logs");
        assert_eq!(
            files,
            vec![
                logs.join("transcript.jsonl"),
                logs.join("transcript_full.jsonl"),
                logs.join("chunks").join("transcript").join("00000000.jsonl"),
                db,
                summaries
            ]
        );
        assert!(agy_store_files("../etc", &[dir.path().join("brain")]).is_empty());
    }

    #[test]
    fn the_conversation_db_is_scrubbed_while_agy_holds_it_open_and_stays_usable() {
        let dir = tempfile::tempdir().unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        let (db, agy) = fake_store(dir.path(), id);
        assert!(raw_store_holds(&db), "the fixture holds the canary in its raw bytes");

        assert_eq!(scrub_conversation_db(&db, &vals()), RedactOutcome::Changed);
        assert!(!raw_store_holds(&db), "neither the file nor its WAL holds the canary");
        assert_eq!(scrub_conversation_db(&db, &vals()), RedactOutcome::Clean, "a second pass finds nothing");

        // agy's own connection, open the whole time, still reads and writes.
        let check: String = agy.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(check, "ok");
        let payload: Vec<u8> = agy.query_row("SELECT step_payload FROM steps WHERE idx=1", [], |r| r.get(0)).unwrap();
        assert_eq!(payload.len(), step_blob(CANARY).len());
        assert_eq!(decode(&payload).len(), decode(&step_blob(CANARY)).len());
        let split: Vec<u8> = agy.query_row("SELECT data FROM gen_metadata WHERE idx=0", [], |r| r.get(0)).unwrap();
        let halves = decode(&split);
        assert_eq!(halves.len(), 2, "the split value's framing is intact");
        assert_eq!(halves[0].2, b"half [vault:Agy".to_vec());
        assert_eq!(halves[1].2, b" canary]#".to_vec());
        agy.execute("INSERT INTO steps(idx, step_payload) VALUES (2, ?1)", [step_blob("next turn")]).unwrap();
        let mode: String = agy.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        drop(agy);

        // A fresh reader (as agy after a restart) opens it and reads every blob.
        let fresh = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let n: i64 = fresh.query_row("SELECT count(*) FROM steps", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 3);
        let mut stmt = fresh.prepare("SELECT step_payload FROM steps").unwrap();
        for blob in stmt.query_map([], |r| r.get::<_, Vec<u8>>(0)).unwrap() {
            decode(&blob.unwrap());
        }
    }

    #[test]
    fn a_locked_db_is_busy_and_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        let (db, agy) = fake_store(dir.path(), id);
        agy.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert_eq!(scrub_conversation_db(&db, &vals()), RedactOutcome::Busy);
        agy.execute_batch("ROLLBACK").unwrap();
        assert!(raw_store_holds(&db));
        assert_eq!(scrub_conversation_db(&db, &vals()), RedactOutcome::Changed);
    }

    /// A fake agy turn: the vault value is noted for the chat, the turn ends, and the redactor's own
    /// schedule (settle, stability check, retries) scrubs every store file including conversation_summaries.db.
    #[tokio::test]
    async fn a_fake_agy_turn_leaves_no_canary_in_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        let (db, agy) = fake_store(dir.path(), id);
        let summaries = dir.path().join("conversation_summaries.db");
        let agy_sum = seed_summaries_db(&summaries, id, "WAL");
        let brain_dirs = vec![dir.path().join("brain")];
        let redactor = TranscriptRedactor::default();
        redactor.note("ppm-chat-1", &both_vals());
        let (conv, dirs) = (id.to_owned(), brain_dirs.clone());
        redactor.schedule_turn_ended("ppm-chat-1".into(), super::super::redactor::never_running(), move || agy_store_files(&conv, &dirs));

        let files = agy_store_files(id, &brain_dirs);
        assert_eq!(files.len(), 5);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let jsonl_clean = files[..3].iter().all(|f| !fs::read_to_string(f).unwrap().contains(CANARY));
            let sum_clean = !raw_db_and_sidecars_contain_ci(&summaries, CANARY)
                && !raw_db_and_sidecars_contain_ci(&summaries, TOKEN_CANARY);
            if jsonl_clean && !raw_store_holds(&db) && sum_clean {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "the store was not scrubbed in time");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        for f in &files[..3] {
            assert_jsonl_clean(f);
        }
        let check: String = agy.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(check, "ok");
        let sum_check: String = agy_sum.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(sum_check, "ok");
        agy_sum
            .execute("INSERT INTO conversations_fts(conversations_fts) VALUES('integrity-check')", [])
            .expect("FTS5 integrity-check passes after scheduled turn scrub");
    }

    /// agy's per-store summary files: a protobuf whose strings hold a title and a short preview of the conversation.
    fn summaries_proto(id: &str, title: &str, preview: &str) -> Vec<u8> {
        let mut inner = Vec::new();
        len_field(1, title.as_bytes(), &mut inner);
        int_field(2, 96, &mut inner);
        let mut detail = Vec::new();
        len_field(1, preview.as_bytes(), &mut detail);
        len_field(2, b"file:///tmp/project", &mut detail);
        len_field(9, &detail, &mut inner);
        let mut entry = Vec::new();
        len_field(1, id.as_bytes(), &mut entry);
        len_field(2, &inner, &mut entry);
        let mut file = Vec::new();
        len_field(1, &entry, &mut file);
        file
    }

    /// ppm/142 (a): `jetbox_summaries_proto.pb` and `agyhub_summaries_proto.pb` hold conversation titles and previews,
    /// so they are part of the store scrub: listed, and masked at the same length with the protobuf still valid.
    #[test]
    fn the_summaries_proto_files_are_listed_and_masked_at_the_same_length() {
        let dir = tempfile::tempdir().unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        let (_db, _agy) = fake_store(dir.path(), id);
        let preview = format!("the key is {CANARY} ok");
        let original = summaries_proto(id, &format!("About {CANARY}"), &preview);
        for name in SUMMARIES_PROTO_FILES {
            fs::write(dir.path().join(name), &original).unwrap();
        }
        let files = agy_store_files(id, &[dir.path().join("brain")]);
        for name in SUMMARIES_PROTO_FILES {
            assert!(files.contains(&dir.path().join(name)), "{name} not listed: {files:?}");
        }
        for name in SUMMARIES_PROTO_FILES {
            let path = dir.path().join(name);
            assert_eq!(scrub_summaries_proto(&path, &vals()), RedactOutcome::Changed, "{name}");
            let after = fs::read(&path).unwrap();
            assert_eq!(after.len(), original.len(), "{name}: the length moved");
            assert!(!after.windows(CANARY.len()).any(|w| w.eq_ignore_ascii_case(CANARY.as_bytes())), "{name} still holds the canary");
            assert!(after.windows(NAME.len()).any(|w| w == NAME.as_bytes()) || after.windows(7).any(|w| w == b"[vault]") || after.contains(&b'#'), "{name} has no mask");
            // Still the same message: the id, the integer and the untouched path are where they were.
            assert!(after.windows(id.len()).any(|w| w == id.as_bytes()));
            assert!(after.windows(19).any(|w| w == b"file:///tmp/project"));
            assert_eq!(scrub_summaries_proto(&path, &vals()), RedactOutcome::Clean, "{name}: second pass");
        }
    }

    /// A file that holds nothing is left byte for byte, a missing file is `Missing`, and a value that touches framing
    /// is reported `Incomplete` rather than `Clean`.
    #[test]
    fn a_clean_or_missing_summaries_file_is_left_alone_and_a_garbled_one_is_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let clean = dir.path().join("jetbox_summaries_proto.pb");
        let bytes = summaries_proto("11111111-2222-4333-8444-555555555555", "Nothing here", "just words");
        fs::write(&clean, &bytes).unwrap();
        assert_eq!(scrub_summaries_proto(&clean, &vals()), RedactOutcome::Clean);
        assert_eq!(fs::read(&clean).unwrap(), bytes);
        assert_eq!(scrub_summaries_proto(&dir.path().join("agyhub_summaries_proto.pb"), &vals()), RedactOutcome::Missing);
        // Not a protobuf at all: the value cannot be masked safely, so it is never reported clean.
        let garbled = dir.path().join("agyhub_summaries_proto.pb");
        let mut junk = vec![0xffu8, 0xff];
        junk.extend_from_slice(format!(" plain {CANARY} tail").as_bytes());
        fs::write(&garbled, junk).unwrap();
        assert_eq!(scrub_summaries_proto(&garbled, &vals()), RedactOutcome::Incomplete);
    }

    /// ppm/142 (b): an early exit from an agy turn (a `?`, a cancelled future) still schedules the scrub, and a
    /// turn that ends normally schedules it once.
    #[tokio::test]
    async fn the_turn_scrub_runs_on_an_early_exit_too() {
        let dir = tempfile::tempdir().unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        let (db, _agy) = fake_store(dir.path(), id);
        let brain_dirs = vec![dir.path().join("brain")];
        let redactor = TranscriptRedactor::default();
        redactor.note("ppm-chat-1", &both_vals());
        {
            let _guard = TurnScrub::new(&redactor, "ppm-chat-1", id, &brain_dirs);
            // the turn is left here without `fire`, as `self.accept(..).await?` does
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let files = agy_store_files(id, &brain_dirs);
        loop {
            let jsonl_clean = files[..3].iter().all(|f| !fs::read_to_string(f).unwrap().contains(CANARY));
            if jsonl_clean && !raw_store_holds(&db) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "an early exit left the store unscrubbed");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    #[tokio::test]
    async fn the_turn_scrub_is_scheduled_once_when_fired_and_dropped() {
        let redactor = TranscriptRedactor::default();
        redactor.note("ppm-chat-2", &both_vals());
        let mut guard = TurnScrub::new(&redactor, "ppm-chat-2", "11111111-2222-4333-8444-555555555555", &[]);
        guard.fire();
        assert!(redactor.is_working("ppm-chat-2"), "fire schedules the pass");
        guard.fire();
        drop(guard);
        assert!(!redactor.is_pending_again("ppm-chat-2"), "a second schedule would have queued another pass");
    }

    #[test]
    fn parse_fts5_table_distinguishes_standalone_external_and_contentless() {
        let agy_sql = "CREATE VIRTUAL TABLE conversations_fts USING fts5(\n\
            \tconversation_id UNINDEXED,\n\
            \tuser_step_byte_offsets UNINDEXED,\n\
            \ttitle,\n\
            \tuser_body,\n\
            \tagent_body,\n\
            \ttokenize = 'unicode61 remove_diacritics 2',\n\
            \tprefix = '1 2 3'\n\
        )";
        let Fts5Kind::Standalone(unindexed) = parse_fts5_table(agy_sql).expect("standalone fts5") else {
            panic!("expected standalone fts5");
        };
        assert!(unindexed.contains("conversation_id"));
        assert!(unindexed.contains("user_step_byte_offsets"));
        assert!(!unindexed.contains("title"));
        assert!(!unindexed.contains("user_body"));
        assert!(!unindexed.contains("agent_body"));

        let quoted = r#"CREATE VIRTUAL TABLE "my fts" USING FTS5("id col" UNINDEXED, `body`, tokenize='ascii')"#;
        let Fts5Kind::Standalone(q) = parse_fts5_table(quoted).expect("quoted fts5") else {
            panic!("expected standalone quoted fts5");
        };
        assert!(q.contains("id col"));
        assert!(!q.contains("body"));

        assert_eq!(
            parse_fts5_table("CREATE VIRTUAL TABLE x USING fts5(body, content='')"),
            Some(Fts5Kind::Contentless)
        );
        assert_eq!(
            parse_fts5_table("CREATE VIRTUAL TABLE x USING fts5(body, content='docs', content_rowid='id')"),
            Some(Fts5Kind::ExternalContent)
        );
        assert!(parse_fts5_table("CREATE VIRTUAL TABLE r USING rtree(id, x0, x1)").is_none());
        assert!(parse_fts5_table("CREATE TABLE regular(id INTEGER PRIMARY KEY, body TEXT)").is_none());
    }

    fn summaries_schema(conn: &Connection, journal_mode: &str) {
        conn.execute_batch(&format!(
            "PRAGMA auto_vacuum=INCREMENTAL;
             PRAGMA journal_mode={journal_mode};
             CREATE TABLE `conversation_summaries` (
                 `conversation_id` text,
                 `title` text NOT NULL DEFAULT \"\",
                 `preview` text NOT NULL DEFAULT \"\",
                 `step_count` integer NOT NULL DEFAULT 0,
                 `last_modified_time` datetime NOT NULL DEFAULT '2026-12-13T00:00:00Z',
                 `workspace_uris` text NOT NULL DEFAULT '[]',
                 `raw_summary` blob,
                 PRIMARY KEY (`conversation_id`)
             );
             CREATE TABLE conversation_parents (
                 conversation_id TEXT PRIMARY KEY,
                 parent_id TEXT NOT NULL
             ) WITHOUT ROWID;
             CREATE VIRTUAL TABLE conversations_fts USING fts5(
                 conversation_id UNINDEXED,
                 chunk_index UNINDEXED,
                 chunk_first_step UNINDEXED,
                 chunk_last_step UNINDEXED,
                 last_modified_time UNINDEXED,
                 step_count UNINDEXED,
                 last_step_created_at UNINDEXED,
                 archived UNINDEXED,
                 user_step_byte_offsets UNINDEXED,
                 agent_step_byte_offsets UNINDEXED,
                 title,
                 workspace,
                 project,
                 user_body,
                 agent_body,
                 tokenize = 'unicode61 remove_diacritics 2',
                 prefix = '1 2 3'
             );
             CREATE TABLE search_schema_version (version INTEGER PRIMARY KEY);"
        ))
        .unwrap();
    }

    fn seed_summaries_db(path: &Path, id: &str, journal_mode: &str) -> Connection {
        let conn = Connection::open(path).unwrap();
        summaries_schema(&conn, journal_mode);
        // Multiple filler transactions create several FTS5 segments.
        for i in 0..4 {
            conn.execute(
                "INSERT INTO conversations_fts(conversation_id, chunk_index, title, workspace, project, user_body, agent_body)
                 VALUES (?1, 0, ?2, '/ws', 'ppm', ?3, ?4)",
                rusqlite::params![format!("other-{i}"), format!("Filler {i}"), format!("pad {} {}", i, "x".repeat(2000)), format!("reply {i}")],
            )
            .unwrap();
        }
        // An earlier big row holding TOKEN_CANARY that agy overwrote without secure_delete leaves
        // bytes on a freelist page AND in an old FTS5 segment.
        conn.execute(
            "INSERT INTO conversations_fts(conversation_id, chunk_index, title, workspace, project, user_body, agent_body)
             VALUES ('stale-conv', 0, 'Old title', '/ws', 'ppm', ?1, 'done')",
            [format!("stale {TOKEN_CANARY} {}", "z".repeat(8000))],
        )
        .unwrap();
        conn.execute(
            "UPDATE conversations_fts SET user_body='overwritten' WHERE conversation_id='stale-conv'",
            [],
        )
        .unwrap();
        // Live row holding both canaries across title, user_body and agent_body, plus UNINDEXED blob offsets.
        conn.execute(
            "INSERT INTO conversations_fts(
                 conversation_id, chunk_index, chunk_first_step, chunk_last_step,
                 last_modified_time, step_count, last_step_created_at, archived,
                 user_step_byte_offsets, agent_step_byte_offsets,
                 title, workspace, project, user_body, agent_body
             ) VALUES (?1, 0, 0, 2, 1765000000, 3, 1765000000, 0, ?2, ?3, ?4, '/ws', 'ppm', ?5, ?6)",
            rusqlite::params![
                id,
                b"[[0,0]]".as_slice(),
                b"[[1,12]]".as_slice(),
                format!("Title with {CANARY} keptword"),
                format!("User asks about {CANARY} and {TOKEN_CANARY} keptword"),
                format!("Agent replies {TOKEN_CANARY} and {CANARY} keptword")
            ],
        )
        .unwrap();
        // Update once more so FTS5 has an extra segment with a delete tombstone too.
        conn.execute(
            "UPDATE conversations_fts SET agent_body=?1 WHERE conversation_id=?2",
            rusqlite::params![format!("Agent final {TOKEN_CANARY} and {CANARY} keptword"), id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries(conversation_id, title, preview, raw_summary) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                id,
                format!("Summary {CANARY}"),
                format!("Preview {TOKEN_CANARY}"),
                step_blob(CANARY)
            ],
        )
        .unwrap();
        conn.execute("INSERT INTO conversation_parents VALUES (?1, 'parent-0')", [id]).unwrap();
        conn.execute("INSERT INTO search_schema_version VALUES (3)", []).unwrap();
        conn
    }

    fn raw_db_and_sidecars_contain_ci(path: &Path, needle: &str) -> bool {
        let lower = needle.to_ascii_lowercase().into_bytes();
        let mut paths = vec![path.to_path_buf()];
        for suffix in ["-wal", "-journal"] {
            let mut s = path.as_os_str().to_owned();
            s.push(suffix);
            paths.push(PathBuf::from(s));
        }
        for p in paths {
            let Ok(bytes) = fs::read(&p) else { continue };
            let lowered: Vec<u8> = bytes.iter().map(u8::to_ascii_lowercase).collect();
            if lowered.windows(lower.len()).any(|w| w == lower.as_slice()) {
                return true;
            }
        }
        false
    }

    #[test]
    fn conversation_summaries_fts5_is_scrubbed_including_segments_and_free_pages() {
        for mode in ["WAL", "DELETE"] {
            let dir = tempfile::tempdir().unwrap();
            let id = "11111111-2222-4333-8444-555555555555";
            fs::create_dir_all(dir.path().join("brain")).unwrap();
            let summaries = dir.path().join("conversation_summaries.db");
            let agy = seed_summaries_db(&summaries, id, mode);

            let files = agy_store_files(id, &[dir.path().join("brain")]);
            assert!(
                files.contains(&summaries),
                "mode {mode}: agy_store_files must include conversation_summaries.db, got {files:?}"
            );
            assert!(raw_db_and_sidecars_contain_ci(&summaries, CANARY));
            assert!(raw_db_and_sidecars_contain_ci(&summaries, TOKEN_CANARY));

            assert_eq!(
                scrub_conversation_db(&summaries, &both_vals()),
                RedactOutcome::Changed,
                "mode {mode}: scrub should succeed cleanly"
            );
            assert!(
                !raw_db_and_sidecars_contain_ci(&summaries, CANARY),
                "mode {mode}: raw bytes still contain CANARY"
            );
            assert!(
                !raw_db_and_sidecars_contain_ci(&summaries, TOKEN_CANARY),
                "mode {mode}: raw bytes still contain TOKEN_CANARY (old FTS5 segment or free page)"
            );
            assert_eq!(scrub_conversation_db(&summaries, &both_vals()), RedactOutcome::Clean);

            // Open agy connection stays healthy: integrity_check, FTS5 integrity-check, FTS5 MATCH, writes.
            let check: String = agy.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
            assert_eq!(check, "ok", "mode {mode}");
            agy.execute("INSERT INTO conversations_fts(conversations_fts) VALUES('integrity-check')", [])
                .expect("FTS5 integrity-check passes");
            let hits: i64 = agy
                .query_row(
                    "SELECT count(*) FROM conversations_fts WHERE conversations_fts MATCH ?1",
                    [TOKEN_CANARY],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(hits, 0, "mode {mode}: FTS5 MATCH must not find scrubbed token");

            let (conv_id, uoff, aoff, title, ubody, abody): (String, Vec<u8>, Vec<u8>, String, String, String) = agy
                .query_row(
                    "SELECT conversation_id, user_step_byte_offsets, agent_step_byte_offsets, title, user_body, agent_body
                     FROM conversations_fts WHERE conversations_fts MATCH 'keptword'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .unwrap();
            assert_eq!(conv_id, id);
            assert_eq!(uoff, b"[[0,0]]");
            assert_eq!(aoff, b"[[1,12]]");
            // conversations_fts has *_byte_offsets columns, so replacements keep the exact byte length.
            let canary_tag = format!("[vault:{NAME}]#");
            let token_tag = format!("[vault:{TOKEN_NAME}]######");
            assert_eq!(canary_tag.len(), CANARY.len());
            assert_eq!(token_tag.len(), TOKEN_CANARY.len());
            assert_eq!(title, format!("Title with {canary_tag} keptword"));
            assert_eq!(ubody, format!("User asks about {canary_tag} and {token_tag} keptword"));
            assert_eq!(abody, format!("Agent final {token_tag} and {canary_tag} keptword"));

            let (stitle, spreview, sraw): (String, String, Vec<u8>) = agy
                .query_row(
                    "SELECT title, preview, raw_summary FROM conversation_summaries WHERE conversation_id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(stitle, format!("Summary [vault:{NAME}]"));
            assert_eq!(spreview, format!("Preview [vault:{TOKEN_NAME}]"));
            assert_eq!(sraw.len(), step_blob(CANARY).len());
            decode(&sraw);

            agy.execute(
                "INSERT INTO conversations_fts(conversation_id, chunk_index, title, workspace, project, user_body, agent_body)
                 VALUES ('after-scrub', 0, 'Fresh', '/ws', 'ppm', 'still writable', 'ok')",
                [],
            )
            .unwrap();
        }
    }

    #[test]
    fn fts_step_byte_offsets_and_body_byte_lengths_survive_scrub() {
        let dir = tempfile::tempdir().unwrap();
        let id = "22222222-3333-4444-8555-666666666666";
        let summaries = dir.path().join("conversation_summaries.db");
        let agy = Connection::open(&summaries).unwrap();
        summaries_schema(&agy, "WAL");

        // Cover: secret longer than tag (pads with '#'), secret shorter than tag (cut to [vault]# or ###),
        // multi-byte UTF-8 secrets (Vietnamese diacritic + 4-byte emojis) and multi-byte surrounding text.
        let utf8_secret = "CaféSecret9988"; // 14 chars, 15 UTF-8 bytes
        let emoji_secret = "🔑🔐🔒ab7"; // 6 chars, 15 UTF-8 bytes
        let short8 = "S9K2M4P7"; // 8 bytes (< tag len -> "[vault]#")
        let short5 = "Q7W8Z"; // 5 bytes (< 7 -> "#####")
        let secrets = vec![
            ("Agy token".to_owned(), TOKEN_CANARY.to_owned()),
            ("Cafe".to_owned(), utf8_secret.to_owned()),
            ("Very long vault item name".to_owned(), short8.to_owned()),
            ("Tiny".to_owned(), short5.to_owned()),
            ("Emoji".to_owned(), emoji_secret.to_owned()),
        ];

        let u_s0 = format!("Bước 0: đọc mã {utf8_secret} rồi tiếp\n");
        let u_s4 = format!("Bước 4: mã ngắn {short8} và {short5}\n");
        let u_s9 = "Bước 9: giữ nguyên mốc bước này keptstep";
        let u_off4 = u_s0.len();
        let u_off9 = u_off4 + u_s4.len();
        let orig_user_body = format!("{u_s0}{u_s4}{u_s9}");
        let u_offsets = serde_json::to_vec(&serde_json::json!([[0, 0], [4, u_off4], [9, u_off9]])).unwrap();

        let a_s1 = "\n";
        let a_s5 = format!("Kết quả: {TOKEN_CANARY} và {emoji_secret}\n");
        let a_s22 = "Bước 22: mốc sau bí mật keptagent";
        let a_off5 = a_s1.len();
        let a_off22 = a_off5 + a_s5.len();
        let orig_agent_body = format!("{a_s1}{a_s5}{a_s22}");
        let a_offsets = serde_json::to_vec(&serde_json::json!([[1, 0], [5, a_off5], [22, a_off22]])).unwrap();

        let orig_title = format!("Tiêu đề {short8} kepttitle");
        agy.execute(
            "INSERT INTO conversations_fts(
                 conversation_id, chunk_index, chunk_first_step, chunk_last_step,
                 last_modified_time, step_count, last_step_created_at, archived,
                 user_step_byte_offsets, agent_step_byte_offsets,
                 title, workspace, project, user_body, agent_body
             ) VALUES (?1, 0, 0, 22, 1765000000, 23, 1765000000, 0, ?2, ?3, ?4, '/ws', 'ppm', ?5, ?6)",
            rusqlite::params![id, u_offsets, a_offsets, orig_title, orig_user_body, orig_agent_body],
        )
        .unwrap();

        assert_eq!(scrub_conversation_db(&summaries, &secrets), RedactOutcome::Changed);

        // Secrets gone from raw bytes (case-insensitive, including diacritic-folded FTS5 token).
        for needle in [TOKEN_CANARY, utf8_secret, "cafesecret9988", emoji_secret, short8, short5] {
            assert!(
                !raw_db_and_sidecars_contain_ci(&summaries, needle),
                "raw bytes still contain {needle}"
            );
        }

        // FTS5 integrity & MATCH = 0 for every scrubbed secret.
        let check: String = agy.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(check, "ok");
        agy.execute("INSERT INTO conversations_fts(conversations_fts) VALUES('integrity-check')", [])
            .expect("FTS5 integrity-check passes");
        for term in [TOKEN_CANARY, "CafeSecret9988", short8, short5] {
            let hits: i64 = agy
                .query_row(
                    "SELECT count(*) FROM conversations_fts WHERE conversations_fts MATCH ?1",
                    [term],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(hits, 0, "FTS5 MATCH still found {term}");
        }

        let (title, ubody, abody, uoff_raw, aoff_raw): (String, String, String, Vec<u8>, Vec<u8>) = agy
            .query_row(
                "SELECT title, user_body, agent_body, user_step_byte_offsets, agent_step_byte_offsets
                 FROM conversations_fts WHERE conversations_fts MATCH 'keptstep'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();

        // Exact BYTE lengths preserved for title, user_body and agent_body.
        assert_eq!(title.len(), orig_title.len(), "title byte length shifted: {title:?}");
        assert_eq!(ubody.len(), orig_user_body.len(), "user_body byte length shifted: {ubody:?}");
        assert_eq!(abody.len(), orig_agent_body.len(), "agent_body byte length shifted: {abody:?}");

        // Stored step byte offsets still land on the exact same step starts.
        let u_pairs: Vec<[usize; 2]> = serde_json::from_slice(&uoff_raw).unwrap();
        assert!(ubody[u_pairs[0][1]..].starts_with("Bước 0: đọc mã [vault:Cafe]###"));
        assert!(ubody[u_pairs[1][1]..].starts_with("Bước 4: mã ngắn [vault]# và #####\n"));
        assert_eq!(&ubody[u_pairs[2][1]..], u_s9);

        let a_pairs: Vec<[usize; 2]> = serde_json::from_slice(&aoff_raw).unwrap();
        assert_eq!(a_pairs[0][1], 0);
        assert!(abody[a_pairs[1][1]..].starts_with("Kết quả: [vault:Agy token]###### và [vault:Emoji]##\n"));
        assert_eq!(&abody[a_pairs[2][1]..], a_s22);
    }

    #[test]
    fn external_content_fts5_is_rebuilt_and_contentless_fts5_returns_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let vals = vec![(TOKEN_NAME.to_owned(), TOKEN_CANARY.to_owned())];

        // 1. External-content FTS5 (`content='docs'`): scrub content table, then rebuild FTS5.
        let ext_db = dir.path().join("external_fts.db");
        let conn = Connection::open(&ext_db).unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE docs(id INTEGER PRIMARY KEY, title TEXT, body TEXT);
             CREATE VIRTUAL TABLE docs_fts USING fts5(title, body, content='docs', content_rowid='id');
             INSERT INTO docs VALUES(1, 'Keep', 'Secret {TOKEN_CANARY} keptext');
             INSERT INTO docs_fts(docs_fts) VALUES('rebuild');"
        ))
        .unwrap();
        assert_eq!(scrub_conversation_db(&ext_db, &vals), RedactOutcome::Changed);
        assert!(!raw_db_and_sidecars_contain_ci(&ext_db, TOKEN_CANARY));
        conn.execute("INSERT INTO docs_fts(docs_fts) VALUES('integrity-check')", [])
            .expect("external-content FTS5 integrity-check passes");
        let hits: i64 = conn
            .query_row("SELECT count(*) FROM docs_fts WHERE docs_fts MATCH ?1", [TOKEN_CANARY], |r| r.get(0))
            .unwrap();
        assert_eq!(hits, 0);
        let body: String = conn
            .query_row("SELECT body FROM docs_fts WHERE docs_fts MATCH 'keptext'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(body, format!("Secret [vault:{TOKEN_NAME}] keptext"));
        drop(conn);

        // 2. Contentless FTS5 (`content=''`): cannot be updated or rebuilt -> Incomplete.
        let cl_db = dir.path().join("contentless_fts.db");
        let conn = Connection::open(&cl_db).unwrap();
        conn.execute_batch(&format!(
            "CREATE VIRTUAL TABLE ghost_fts USING fts5(body, content='');
             INSERT INTO ghost_fts(rowid, body) VALUES(1, 'Hidden {TOKEN_CANARY}');"
        ))
        .unwrap();
        assert_eq!(scrub_conversation_db(&cl_db, &vals), RedactOutcome::Incomplete);
        drop(conn);
    }

    #[test]
    fn wal_only_secret_skips_vacuum_when_rows_are_already_clean() {
        let dir = tempfile::tempdir().unwrap();
        let vals = vec![(TOKEN_NAME.to_owned(), TOKEN_CANARY.to_owned())];
        let items = compile_items(&vals);
        let bytes = byte_items(&items);

        // 1. Secret written and then overwritten inside the WAL only: main .db and live rows are clean.
        let db = dir.path().join("wal_only.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA wal_autocheckpoint=0;
             PRAGMA secure_delete=ON;
             CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO notes VALUES(1, 'baseline');",
        )
        .unwrap();
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i64>(0)).unwrap();
        // Write secret to WAL, then overwrite it with clean text (stays only in older WAL frames).
        conn.execute("UPDATE notes SET body=?1 WHERE id=1", [format!("temp {TOKEN_CANARY}")]).unwrap();
        conn.execute("UPDATE notes SET body='clean again' WHERE id=1", []).unwrap();

        assert!(!file_mentions(&db, &bytes).unwrap(), "main .db must not contain the secret");
        assert!(sidecars_mention(&db, &bytes).unwrap(), "WAL must contain the old frame");

        let scrubbed = scrub_rows(&db, &items, &bytes, Duration::from_secs(2), false).unwrap();
        assert_eq!(scrubbed.rows, 0);
        assert!(!scrubbed.wal_busy);
        assert!(!scrubbed.vacuumed, "must skip VACUUM when rows and main .db are already clean");
        assert!(!raw_db_and_sidecars_contain_ci(&db, TOKEN_CANARY));
        assert_eq!(scrub_conversation_db(&db, &vals), RedactOutcome::Clean);
        drop(conn);

        // 2. Large overflow page freed in WAL without secure_delete: checkpointing lands dirty free
        //    page in main .db, so the fallback VACUUM still wipes it cleanly.
        let db2 = dir.path().join("wal_freepage.db");
        let conn2 = Connection::open(&db2).unwrap();
        conn2
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA wal_autocheckpoint=0;
                 PRAGMA secure_delete=OFF;
                 CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT);
                 INSERT INTO notes VALUES(1, 'baseline');",
            )
            .unwrap();
        conn2.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i64>(0)).unwrap();
        conn2
            .execute("UPDATE notes SET body=?1 WHERE id=1", [format!("big {TOKEN_CANARY} {}", "x".repeat(12000))])
            .unwrap();
        conn2.execute("UPDATE notes SET body='tiny' WHERE id=1", []).unwrap();
        assert!(!file_mentions(&db2, &bytes).unwrap());
        assert!(sidecars_mention(&db2, &bytes).unwrap());

        assert_eq!(scrub_conversation_db(&db2, &vals), RedactOutcome::Changed);
        assert!(!raw_db_and_sidecars_contain_ci(&db2, TOKEN_CANARY));
        drop(conn2);
    }

    /// Survey of a real store (read-only, never written): every blob of every conversation database
    /// in `PPM_AGY_STORE_SAMPLE` (a `conversations` directory) parses as protobuf for `free_bytes`.
    #[test]
    #[ignore = "reads a real agy store; run by hand with PPM_AGY_STORE_SAMPLE"]
    fn every_blob_of_a_real_store_parses() {
        let Some(dir) = std::env::var_os("PPM_AGY_STORE_SAMPLE") else { return };
        let (mut dbs, mut blobs, mut odd) = (0, 0, Vec::new());
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("db") {
                continue;
            }
            let uri = format!("file:{}?mode=ro&immutable=1", p.display());
            let conn = Connection::open_with_flags(&uri, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI).unwrap();
            dbs += 1;
            for (t, c) in [("steps", "metadata"), ("steps", "step_payload"), ("steps", "render_info"), ("steps", "task_details"), ("steps", "permissions"), ("steps", "error_details"), ("gen_metadata", "data"), ("executor_metadata", "data"), ("parent_references", "data"), ("trajectory_metadata_blob", "data"), ("battle_mode_infos", "data")] {
                let Ok(mut stmt) = conn.prepare(&format!("SELECT {c} FROM {t} WHERE typeof({c})='blob'")) else { continue };
                for b in stmt.query_map([], |r| r.get::<_, Vec<u8>>(0)).unwrap().flatten() {
                    blobs += 1;
                    if free_bytes(&b).is_none() {
                        odd.push(format!("{} {t}.{c} {} bytes", p.display(), b.len()));
                    }
                }
            }
        }
        eprintln!("{dbs} databases, {blobs} blobs, {} not protobuf", odd.len());
        assert!(odd.is_empty(), "{odd:?}");
    }
}
