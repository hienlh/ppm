//! Post-turn transcript redaction (`transcript-redactor.ts`).
//!
//! After a turn in which an AI was handed secure or sealed vault values, rewrites the
//! provider's JSONL transcript/rollout files atomically (private 0o600 temp + rename,
//! verifying size/mtime unchanged before replacing) so those values become `[vault:<name>]`.
//! Each line read is bounded by `MAX_REDACT_LINE_BYTES` (50 MiB); an oversized line aborts
//! the rewrite without touching the original file and returns `RedactOutcome::Oversized`
//! rather than a silent `Clean`.
use super::scrubber::{js_len, loose_pattern, secret_fragments, HOLD_MS};
use crate::storage::platform_win;
use regex::Regex;
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const SETTLE_MS: u64 = 3_000;
const STABLE_MS: u64 = 1_000;
const MAX_TRIES: usize = 8;

/// Maximum bytes buffered for a single JSONL line during post-turn redaction (matches ppm-rs's 50 MiB transcript cap).
pub const MAX_REDACT_LINE_BYTES: usize = 50 * 1024 * 1024;
const BUF_SHRINK_THRESHOLD: usize = 1024 * 1024;
const BUF_BASE_CAPACITY: usize = 64 * 1024;

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Whether a turn of the chat runs now (TS `deps.running`). A provider may hold its transcript open for a whole turn: Codex
/// does, and one replaced meanwhile loses everything that turn writes.
pub type Running = Arc<dyn Fn() -> bool + Send + Sync>;

/// For a store that is changed in place, never replaced.
pub(super) fn never_running() -> Running {
    Arc::new(|| false)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone)]
pub(super) struct RedactItem {
    pub(super) name: String,
    pub(super) patterns: Vec<Regex>,
}

pub(super) fn compile_items(values: &[(String, String)]) -> Vec<RedactItem> {
    let mut out = Vec::new();
    for (name, value) in values {
        let non_ws: String = value.chars().filter(|c| !c.is_whitespace()).collect();
        if js_len(&non_ws) < 4 {
            continue;
        }
        let mut patterns = Vec::new();
        for frag in secret_fragments(value) {
            if let Some(p) = loose_pattern(&frag) {
                patterns.push(p);
            }
            if let Ok(encoded) = serde_json::to_string(&frag) {
                let inner = &encoded[1..encoded.len().saturating_sub(1)];
                if inner != frag {
                    if let Some(p) = loose_pattern(inner) {
                        patterns.push(p);
                    }
                }
            }
        }
        if !patterns.is_empty() {
            out.push(RedactItem {
                name: name.clone(),
                patterns,
            });
        }
    }
    out
}

pub(super) fn mentions(line: &str, items: &[RedactItem]) -> bool {
    items
        .iter()
        .any(|it| it.patterns.iter().any(|p| p.is_match(line)))
}

/// Rewrites every string value up to and including string leaves at depth 65 (matching TS
/// `transcript-redactor.ts`: strings are checked before the `depth > 64` container cutoff).
pub(super) fn rewrite_strings(v: Value, items: &[RedactItem], depth: usize) -> Value {
    match v {
        Value::String(mut s) => {
            for it in items {
                let clean: String = it.name.chars().filter(|c| *c != '[' && *c != ']').collect();
                let tag = format!("[vault:{clean}]");
                for p in &it.patterns {
                    if p.is_match(&s) {
                        s = p.replace_all(&s, regex::NoExpand(tag.as_str())).into_owned();
                    }
                }
            }
            Value::String(s)
        }
        other if depth > 64 => other,
        Value::Array(arr) => Value::Array(
            arr.into_iter()
                .map(|c| rewrite_strings(c, items, depth + 1))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, c) in map {
                out.insert(k, rewrite_strings(c, items, depth + 1));
            }
            Value::Object(out)
        }
        other => other,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RedactOutcome {
    Changed,
    Clean,
    Busy,
    Missing,
    /// A single line exceeded `MAX_REDACT_LINE_BYTES`; the temp file was removed and the original preserved untouched.
    Oversized,
    /// An issued vault value was seen in a line that could not be fully redacted (e.g., invalid JSON or past depth 65);
    /// never reported as `Clean`.
    Incomplete,
}

enum LineRead {
    Eof,
    Line { has_nl: bool },
    Oversized,
}

/// Reads at most `max_line_bytes` bytes (excluding trailing `\n`) into `buf` without ever
/// allocating past `max_line_bytes + 1` bytes.
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_line_bytes: usize,
) -> io::Result<LineRead> {
    buf.clear();
    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            return Ok(if buf.is_empty() {
                LineRead::Eof
            } else {
                LineRead::Line { has_nl: false }
            });
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(pos) > max_line_bytes {
                reader.consume(pos + 1);
                return Ok(LineRead::Oversized);
            }
            buf.extend_from_slice(&avail[..pos]);
            reader.consume(pos + 1);
            return Ok(LineRead::Line { has_nl: true });
        }
        let chunk_len = avail.len();
        if buf.len().saturating_add(chunk_len) > max_line_bytes {
            reader.consume(chunk_len);
            return Ok(LineRead::Oversized);
        }
        buf.extend_from_slice(avail);
        reader.consume(chunk_len);
    }
}

/// Rewrites one JSONL file in place via a 0o600 temp file + atomic rename, touching only lines
/// that contain a held vault value. Returns `Busy` if the file changed size or mtime while read,
/// `Oversized` if a line exceeds `MAX_REDACT_LINE_BYTES` (preserving the original untouched),
/// or `Incomplete` if an issued value remained unredacted in a line.
pub fn redact_jsonl_file(path: &Path, values: &[(String, String)]) -> RedactOutcome {
    redact_jsonl_file_with_limit(path, values, MAX_REDACT_LINE_BYTES, || false)
}

pub(crate) fn redact_jsonl_file_with_limit(
    path: &Path,
    values: &[(String, String)],
    max_line_bytes: usize,
    running: impl Fn() -> bool,
) -> RedactOutcome {
    let items = compile_items(values);
    if items.is_empty() {
        return RedactOutcome::Clean;
    }
    let Ok(before) = fs::metadata(path) else {
        return RedactOutcome::Missing;
    };
    let before_len = before.len();
    let before_mtime = before.modified().ok();

    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("jsonl");
    let tmp = path.with_file_name(format!(".{fname}.vault-{}-{seq}.tmp", std::process::id()));

    let Ok(src) = fs::File::open(path) else {
        return RedactOutcome::Missing;
    };
    let Ok(mut dst) = platform_win::open_private_create_new(&tmp) else {
        return RedactOutcome::Busy;
    };

    let mut changed_lines = 0usize;
    let mut unredacted_mentions = 0usize;
    let mut reader = BufReader::with_capacity(BUF_BASE_CAPACITY, src.take(before_len));
    let mut line_buf: Vec<u8> = Vec::with_capacity(BUF_BASE_CAPACITY.min(max_line_bytes + 1));

    loop {
        match read_bounded_line(&mut reader, &mut line_buf, max_line_bytes) {
            Ok(LineRead::Eof) => break,
            Ok(LineRead::Oversized) => {
                drop(dst);
                let _ = fs::remove_file(&tmp);
                log_warn!("vault", "redact {fname}: line exceeds {max_line_bytes} bytes; original preserved untouched"
                );
                return RedactOutcome::Oversized;
            }
            Ok(LineRead::Line { has_nl }) => {
                let has_cr = line_buf.last() == Some(&b'\r');
                let core_bytes = if has_cr {
                    &line_buf[..line_buf.len() - 1]
                } else {
                    &line_buf[..]
                };
                let mut rewritten_line: Option<String> = None;
                if !core_bytes.is_empty() {
                    let text = std::str::from_utf8(core_bytes)
                        .map(std::borrow::Cow::Borrowed)
                        .unwrap_or_else(|_| String::from_utf8_lossy(core_bytes));
                    if mentions(&text, &items) {
                        match serde_json::from_str::<Value>(&text) {
                            Ok(parsed) => {
                                let rewritten = rewrite_strings(parsed, &items, 0).to_string();
                                if rewritten != text.as_ref() {
                                    changed_lines += 1;
                                    if mentions(&rewritten, &items) {
                                        unredacted_mentions += 1;
                                    }
                                    rewritten_line = Some(rewritten);
                                } else {
                                    unredacted_mentions += 1;
                                }
                            }
                            Err(_) => {
                                unredacted_mentions += 1;
                            }
                        }
                    }
                }
                let out_bytes = rewritten_line
                    .as_deref()
                    .map(str::as_bytes)
                    .unwrap_or(core_bytes);
                if dst.write_all(out_bytes).is_err()
                    || (has_cr && dst.write_all(b"\r").is_err())
                    || (has_nl && dst.write_all(b"\n").is_err())
                {
                    drop(dst);
                    let _ = fs::remove_file(&tmp);
                    return RedactOutcome::Busy;
                }
                if line_buf.capacity() > BUF_SHRINK_THRESHOLD {
                    line_buf.clear();
                    line_buf.shrink_to(BUF_BASE_CAPACITY);
                }
            }
            Err(_) => {
                drop(dst);
                let _ = fs::remove_file(&tmp);
                return RedactOutcome::Busy;
            }
        }
    }
    drop(dst);

    if unredacted_mentions > 0 {
        log_warn!("vault", "redact {fname}: {unredacted_mentions} line(s) still held an issued vault value after rewrite"
        );
    }

    if changed_lines == 0 {
        let _ = fs::remove_file(&tmp);
        return if unredacted_mentions > 0 {
            RedactOutcome::Incomplete
        } else {
            RedactOutcome::Clean
        };
    }

    let Ok(after) = fs::metadata(path) else {
        let _ = fs::remove_file(&tmp);
        return RedactOutcome::Missing;
    };
    if after.len() != before_len || after.modified().ok() != before_mtime || running() {
        let _ = fs::remove_file(&tmp);
        return RedactOutcome::Busy;
    }
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        return RedactOutcome::Busy;
    }
    if unredacted_mentions > 0 {
        RedactOutcome::Incomplete
    } else {
        RedactOutcome::Changed
    }
}

fn is_db_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("db")
}

/// One file of a provider's store: an Antigravity SQLite database (`conversations/<id>.db`,
/// `conversation_summaries.db`) is scrubbed through SQLite and agy's two `*_summaries_proto.pb` files at the same
/// length (`agy_store.rs`), anything else is a JSONL transcript.
fn redact_store_file_with(
    path: &Path,
    values: &[(String, String)],
    scrub_db: impl Fn(&Path, &[(String, String)]) -> RedactOutcome,
    running: &Running,
) -> RedactOutcome {
    if is_db_file(path) {
        scrub_db(path, values)
    } else if super::agy_store::is_summaries_proto(path) {
        super::agy_store::scrub_summaries_proto(path, values)
    } else {
        redact_jsonl_file_with_limit(path, values, MAX_REDACT_LINE_BYTES, || running())
    }
}

fn busy_warning(session_id: &str, path: &Path, tries: usize) -> String {
    if !is_db_file(path) && !super::agy_store::is_summaries_proto(path) {
        return format!("session={session_id}: its transcript is still busy after {tries} tries; an issued vault value may remain in it");
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("db");
    format!(
        "agy store {name}: still busy after {tries} tries; an issued vault value may remain in the file or its WAL"
    )
}

#[derive(Clone)]
struct Noted {
    values: Vec<(String, String)>,
    until: i64,
}

#[derive(Default)]
struct RedactorState {
    noted: HashMap<String, Noted>,
    aliases: HashMap<String, String>,
}

impl RedactorState {
    fn canonical(&self, id: &str) -> String {
        let mut cur = id;
        for _ in 0..16 {
            match self.aliases.get(cur) {
                Some(next) if next != cur => cur = next.as_str(),
                _ => break,
            }
        }
        cur.to_owned()
    }
}

#[derive(Clone, Default)]
pub struct TranscriptRedactor {
    state: Arc<Mutex<RedactorState>>,
    working: Arc<Mutex<HashSet<String>>>,
    again: Arc<Mutex<HashSet<String>>>,
}

impl TranscriptRedactor {
    pub fn note(&self, session_id: &str, items: &[(String, String)]) {
        let now = now_ms();
        let mut st = self.state.lock().unwrap();
        st.noted.retain(|_, n| n.until > now);
        let canon = st.canonical(session_id);
        let entry = st.noted.entry(canon.clone()).or_insert(Noted {
            values: Vec::new(),
            until: 0,
        });
        for (name, val) in items {
            let non_ws: String = val.chars().filter(|c| !c.is_whitespace()).collect();
            if js_len(&non_ws) < 4 {
                continue;
            }
            if !entry.values.iter().any(|(n, v)| n == name && v == val) {
                entry.values.push((name.clone(), val.clone()));
            }
        }
        entry.until = now + HOLD_MS;
        if entry.values.is_empty() {
            st.noted.remove(&canon);
        }
    }

    pub fn values_for(&self, session_id: &str) -> Vec<(String, String)> {
        let now = now_ms();
        let mut st = self.state.lock().unwrap();
        st.noted.retain(|_, n| n.until > now);
        let canon = st.canonical(session_id);
        st.noted
            .get(&canon)
            .map(|n| n.values.clone())
            .unwrap_or_default()
    }

    pub fn forget(&self, session_id: &str) {
        let mut st = self.state.lock().unwrap();
        let canon = st.canonical(session_id);
        st.noted.remove(session_id);
        st.noted.remove(&canon);
        st.aliases
            .retain(|k, v| k != session_id && k != &canon && v != session_id && v != &canon);
    }

    pub fn rekey(&self, old_id: &str, new_id: &str) {
        if old_id == new_id {
            return;
        }
        let mut st = self.state.lock().unwrap();
        let old_canon = st.canonical(old_id);
        if old_canon == new_id {
            return;
        }
        for target in st.aliases.values_mut() {
            if *target == old_id || *target == old_canon {
                *target = new_id.to_owned();
            }
        }
        st.aliases.insert(old_id.to_owned(), new_id.to_owned());
        if old_canon != old_id {
            st.aliases.insert(old_canon.clone(), new_id.to_owned());
        }
        let Some(old) = st.noted.remove(&old_canon).or_else(|| st.noted.remove(old_id)) else {
            return;
        };
        let entry = st.noted.entry(new_id.to_owned()).or_insert(Noted {
            values: Vec::new(),
            until: 0,
        });
        for (n, v) in old.values {
            if !entry.values.iter().any(|(en, ev)| en == &n && ev == &v) {
                entry.values.push((n, v));
            }
        }
        entry.until = entry.until.max(old.until);
    }

    /// Collects the main Claude JSONL transcript and any `subagents/*.jsonl` beside it.
    pub fn claude_files(main: &Path) -> Vec<PathBuf> {
        let mut out = vec![main.to_path_buf()];
        let sub_dir = main.with_extension("").join("subagents");
        if let Ok(entries) = fs::read_dir(&sub_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    out.push(p);
                }
            }
        }
        out
    }

    /// One settle + retry pass over `collect_files`. Logs a `WARN` naming any `.db` file still
    /// `Busy` (or changing) after all `max_tries` attempts (never including any secret value), and
    /// returns the warning messages emitted.
    async fn redact_pass<F, D>(
        &self,
        session_id: &str,
        running: &Running,
        collect_files: &F,
        settle: Duration,
        stable: Duration,
        max_tries: usize,
        scrub_db: D,
    ) -> Vec<String>
    where
        F: Fn() -> Vec<PathBuf> + Send + Sync,
        D: Fn(&Path, &[(String, String)]) -> RedactOutcome + Send + Sync + Copy + 'static,
    {
        let mut warnings = Vec::new();
        tokio::time::sleep(settle).await;
        let mut attempt = 0;
        while attempt < max_tries {
            let values = self.values_for(session_id);
            if values.is_empty() {
                break;
            }
            // However long the turn goes on: what it is waited for costs no try.
            if running() {
                tokio::time::sleep(settle.max(stable)).await;
                continue;
            }
            let files = collect_files();
            if files.is_empty() {
                let msg = format!("session={session_id}: its transcript was not found; an issued vault value may remain in it");
                log_warn!("vault", "{msg}");
                warnings.push(msg);
                break;
            }
            let mut all_done = true;
            let mut busy: Vec<PathBuf> = Vec::new();
            for file in files {
                if !file.exists() {
                    continue;
                }
                let Ok(a) = fs::metadata(&file) else {
                    continue;
                };
                tokio::time::sleep(stable).await;
                let Ok(b) = fs::metadata(&file) else {
                    continue;
                };
                if a.len() != b.len() || a.modified().ok() != b.modified().ok() || running() {
                    all_done = false;
                    busy.push(file);
                    continue;
                }
                let vals = values.clone();
                let (f, running) = (file.clone(), running.clone());
                let res =
                    tokio::task::spawn_blocking(move || redact_store_file_with(&f, &vals, scrub_db, &running))
                        .await
                        .ok();
                if res == Some(RedactOutcome::Busy) {
                    all_done = false;
                    busy.push(file);
                }
            }
            if all_done {
                break;
            }
            // A turn that started meanwhile is waited for above.
            if !running() {
                attempt += 1;
            }
            if attempt == max_tries {
                for file in busy {
                    let msg = busy_warning(session_id, &file, max_tries);
                    log_warn!("vault", "{msg}");
                    warnings.push(msg);
                }
                break;
            }
            tokio::time::sleep(stable).await;
        }
        warnings
    }

    #[cfg(test)]
    pub(super) fn is_working(&self, session_id: &str) -> bool {
        self.working.lock().unwrap().contains(session_id)
    }

    #[cfg(test)]
    pub(super) fn is_pending_again(&self, session_id: &str) -> bool {
        self.again.lock().unwrap().contains(session_id)
    }

    /// Redacts the transcript files produced by `collect_files` after settling + stability check,
    /// matching TS `transcript-redactor.ts` (`SETTLE_MS=3000`, `STABLE_MS=1000`, `MAX_TRIES=8`).
    /// Nothing is replaced while `running`: the pass waits for that turn, whoever runs it, for as long as the values are held.
    pub fn schedule_turn_ended<F>(&self, session_id: String, running: Running, collect_files: F)
    where
        F: Fn() -> Vec<PathBuf> + Send + Sync + 'static,
    {
        if self.values_for(&session_id).is_empty() {
            return;
        }
        {
            let mut working = self.working.lock().unwrap();
            if working.contains(&session_id) {
                self.again.lock().unwrap().insert(session_id);
                return;
            }
            working.insert(session_id.clone());
        }
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let _ = me
                    .redact_pass(
                        &session_id,
                        &running,
                        &collect_files,
                        Duration::from_millis(SETTLE_MS),
                        Duration::from_millis(STABLE_MS),
                        MAX_TRIES,
                        super::agy_store::scrub_conversation_db,
                    )
                    .await;
                // Under one lock, or a turn that ends between the two would find this pass at work and be left to it.
                let mut working = me.working.lock().unwrap();
                if !me.again.lock().unwrap().remove(&session_id) {
                    working.remove(&session_id);
                    break;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A transcript nobody can find, or one that never comes to rest, is said once, without the value or its name.
    #[tokio::test]
    async fn a_value_that_stays_in_a_transcript_is_logged_without_it() {
        let dir = tempfile::tempdir().unwrap();
        let (secret, name) = ("made-up-horse-battery-91", "Mail of the user");
        let redactor = TranscriptRedactor::default();
        redactor.note("chat-1", &[(name.into(), secret.into())]);
        let none = redactor.redact_pass("chat-1", &never_running(), &Vec::new, Duration::ZERO, Duration::ZERO, MAX_TRIES, |_, _| RedactOutcome::Clean).await;
        // Written to between every two looks at it; its other copy is at rest and is cleaned all the same.
        let (busy, at_rest) = (dir.path().join("a.jsonl"), dir.path().join("b.jsonl"));
        for file in [&busy, &at_rest] {
            fs::write(file, format!("{{\"m\":\"{secret}\"}}\n")).unwrap();
        }
        let files = vec![busy.clone(), at_rest.clone()];
        let writer = tokio::spawn(async move {
            loop {
                use std::io::Write;
                writeln!(fs::OpenOptions::new().append(true).open(&busy).unwrap(), "{{}}").unwrap();
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        let stuck = redactor.redact_pass("chat-1", &never_running(), &move || files.clone(), Duration::ZERO, Duration::from_millis(40), 2, |_, _| RedactOutcome::Clean).await;
        writer.abort();
        for (said, what) in [(&none, "not found"), (&stuck, "still busy after 2 tries")] {
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(said[0].contains("chat-1") && said[0].contains(what) && !said[0].contains(secret) && !said[0].contains(name), "{said:?}");
        }
        assert!(!fs::read_to_string(&at_rest).unwrap().contains(secret));
    }

    /// However long another turn goes on, the pass is still there when it ends.
    #[tokio::test]
    async fn a_pass_waits_for_a_turn_longer_than_its_tries() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.jsonl");
        fs::write(&file, "{\"m\":\"made-up-horse-battery-91\"}\n").unwrap();
        let redactor = TranscriptRedactor::default();
        redactor.note("chat-1", &[("Mail".into(), "made-up-horse-battery-91".into())]);
        let asked = Arc::new(AtomicU64::new(0));
        let running: Running = {
            let asked = asked.clone();
            Arc::new(move || asked.fetch_add(1, Ordering::SeqCst) < 40)
        };
        let files = vec![file.clone()];
        let said = redactor.redact_pass("chat-1", &running, &move || files.clone(), Duration::ZERO, Duration::from_millis(1), 2, |_, _| RedactOutcome::Clean).await;
        assert!(said.is_empty() && asked.load(Ordering::SeqCst) > 40, "{said:?}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "{\"m\":\"[vault:Mail]\"}\n");
    }

    /// A pass that waits for a turn hides what that turn was handed too, and does not outlive the values: not a deleted chat's,
    /// not those past their 24 hours.
    #[tokio::test]
    async fn a_waiting_pass_takes_what_is_noted_meanwhile_and_ends_with_its_values() {
        for how in ["noted", "deleted", "expired"] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("a.jsonl");
            let text = "{\"m\":\"made-up-horse-battery-91 made-up-second-value-17\"}\n";
            fs::write(&file, text).unwrap();
            let redactor = TranscriptRedactor::default();
            redactor.note("chat-1", &[("Mail".into(), "made-up-horse-battery-91".into())]);
            let turn = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let running: Running = {
                let turn = turn.clone();
                Arc::new(move || turn.load(Ordering::SeqCst))
            };
            let (me, files) = (redactor.clone(), vec![file.clone()]);
            let pass = tokio::spawn(async move {
                me.redact_pass("chat-1", &running, &move || files.clone(), Duration::ZERO, Duration::from_millis(1), 2, |_, _| RedactOutcome::Clean).await
            });
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(!pass.is_finished(), "{how}");
            match how {
                "noted" => {
                    redactor.note("chat-1", &[("Bank".into(), "made-up-second-value-17".into())]);
                    turn.store(false, Ordering::SeqCst);
                }
                "deleted" => redactor.forget("chat-1"),
                _ => redactor.state.lock().unwrap().noted.get_mut("chat-1").unwrap().until = 0,
            }
            let said = tokio::time::timeout(Duration::from_secs(5), pass).await.expect(how).unwrap();
            assert!(said.is_empty(), "{how}: {said:?}");
            let want = if how == "noted" { "{\"m\":\"[vault:Mail] [vault:Bank]\"}\n" } else { text };
            assert_eq!(fs::read_to_string(&file).unwrap(), want, "{how}");
        }
    }

    /// The chat's next turn starts while its transcript is being rewritten: the transcript stays, and nothing is left beside it.
    #[test]
    fn a_turn_that_starts_before_the_replacement_keeps_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rollout.jsonl");
        let text = "{\"m\":\"made-up-horse-battery-91\"}\n";
        fs::write(&file, text).unwrap();
        let values = [("Mail".to_owned(), "made-up-horse-battery-91".to_owned())];
        assert_eq!(redact_jsonl_file_with_limit(&file, &values, MAX_REDACT_LINE_BYTES, || true), RedactOutcome::Busy);
        assert_eq!((fs::read_to_string(&file).unwrap().as_str(), fs::read_dir(dir.path()).unwrap().count()), (text, 1));
        assert_eq!(redact_jsonl_file(&file, &values), RedactOutcome::Changed);
    }

    fn nested_json(depth: usize, leaf: &str) -> String {
        let mut v = Value::String(leaf.to_owned());
        for _ in 0..depth {
            let mut map = Map::new();
            map.insert("n".into(), v);
            v = Value::Object(map);
        }
        v.to_string()
    }

    #[test]
    fn redacts_matching_jsonl_lines_and_preserves_unmatched_lines_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("session.jsonl");
        let untouched = "{\"type\":\"meta\",\"id\":\"abc\",\"kept\":  true}";
        let leaked = "{\"type\":\"assistant\",\"text\":\"NI is QQ123456C\"}";
        fs::write(&p, format!("{untouched}\n{leaked}\n")).unwrap();

        let out = redact_jsonl_file(&p, &[("NI".into(), "QQ 12 34 56 C".into())]);
        assert_eq!(out, RedactOutcome::Changed);

        let after = fs::read_to_string(&p).unwrap();
        let lines: Vec<&str> = after.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], untouched, "untouched lines are copied byte-for-byte");
        let parsed: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(parsed["text"], Value::String("NI is [vault:NI]".into()));
    }

    #[test]
    fn depth_64_and_65_string_leaves_are_redacted_and_depth_66_is_preserved_not_clean() {
        let dir = tempfile::tempdir().unwrap();
        let vals = vec![("NI".into(), "QQ 12 34 56 C".into())];

        // Depth 64 and 65 string leaves MUST both be redacted in persisted bytes (matching TS transcript-redactor.ts:59-65).
        for depth in [64usize, 65usize] {
            let p = dir.path().join(format!("d{depth}.jsonl"));
            let line = nested_json(depth, "leaf QQ 12 34 56 C");
            fs::write(&p, format!("{line}\n")).unwrap();
            let out = redact_jsonl_file(&p, &vals);
            assert_eq!(out, RedactOutcome::Changed, "depth {depth} must redact");
            let persisted = fs::read_to_string(&p).unwrap();
            assert!(!persisted.contains("QQ 12 34 56 C"), "depth {depth} raw value survived");
            assert!(persisted.contains("leaf [vault:NI]"), "depth {depth} missing vault tag");
        }

        // Depth 66 stops at container depth 65 (matching TS) and must NOT silently report Clean while the issued value remains.
        let p66 = dir.path().join("d66.jsonl");
        let line66 = nested_json(66, "leaf QQ 12 34 56 C");
        fs::write(&p66, format!("{line66}\n")).unwrap();
        let out66 = redact_jsonl_file(&p66, &vals);
        assert_eq!(out66, RedactOutcome::Incomplete);
        let persisted66 = fs::read_to_string(&p66).unwrap();
        assert_eq!(persisted66, format!("{line66}\n"));
    }

    #[test]
    fn oversized_line_aborts_preserves_original_and_never_returns_clean() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("oversized.jsonl");
        let vals = vec![("NI".into(), "QQ 12 34 56 C".into())];

        let line1 = "{\"text\":\"first QQ 12 34 56 C\"}";
        let big = format!("{{\"pad\":\"{}\",\"tail\":\"QQ 12 34 56 C\"}}", "x".repeat(4096));
        let original = format!("{line1}\n{big}\n");
        fs::write(&p, &original).unwrap();

        let out = redact_jsonl_file_with_limit(&p, &vals, 1024, || false);
        assert_eq!(out, RedactOutcome::Oversized);
        assert_eq!(fs::read_to_string(&p).unwrap(), original, "original must remain intact");
        let entries: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 1, "no leftover temp file");
    }

    #[test]
    fn unparsable_line_with_issued_value_never_returns_clean() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("bad.jsonl");
        let raw = "not-json QQ 12 34 56 C\n";
        fs::write(&p, raw).unwrap();
        let out = redact_jsonl_file(&p, &[("NI".into(), "QQ 12 34 56 C".into())]);
        assert_eq!(out, RedactOutcome::Incomplete);
        assert_eq!(fs::read_to_string(&p).unwrap(), raw);
    }

    #[test]
    fn large_scratch_transcript_streams_multi_line_and_rejects_single_line_over_50mib() {
        let dir = tempfile::tempdir().unwrap();
        let vals = vec![("NI".into(), "QQ 12 34 56 C".into())];

        // 1. A >50 MiB transcript made of normal-sized lines redacts cleanly without hitting the per-line cap.
        let multi = dir.path().join("multi-52mib.jsonl");
        {
            let mut f = fs::File::create(&multi).unwrap();
            let filler = format!("{{\"type\":\"filler\",\"pad\":\"{}\"}}\n", "a".repeat(64 * 1024));
            for _ in 0..820 {
                f.write_all(filler.as_bytes()).unwrap();
            }
            f.write_all(b"{\"type\":\"assistant\",\"text\":\"tail QQ 12 34 56 C\"}\n").unwrap();
        }
        assert!(fs::metadata(&multi).unwrap().len() > MAX_REDACT_LINE_BYTES as u64);
        let out_multi = redact_jsonl_file(&multi, &vals);
        assert_eq!(out_multi, RedactOutcome::Changed);
        // Check tail line was redacted without reading whole file into RAM.
        let mut tail_file = fs::File::open(&multi).unwrap();
        let len = tail_file.metadata().unwrap().len();
        std::io::Seek::seek(&mut tail_file, io::SeekFrom::Start(len - 200)).unwrap();
        let mut tail = String::new();
        tail_file.read_to_string(&mut tail).unwrap();
        assert!(tail.contains("tail [vault:NI]"));
        assert!(!tail.contains("QQ 12 34 56 C"));

        // 2. A single line >50 MiB aborts without touching the original file and never reports Clean.
        let single = dir.path().join("single-51mib.jsonl");
        {
            let mut f = fs::File::create(&single).unwrap();
            f.write_all(b"{\"pad\":\"").unwrap();
            let chunk = vec![b'b'; 1024 * 1024];
            for _ in 0..51 {
                f.write_all(&chunk).unwrap();
            }
            f.write_all(b"\",\"secret\":\"QQ 12 34 56 C\"}\n").unwrap();
        }
        let before_meta = fs::metadata(&single).unwrap();
        let out_single = redact_jsonl_file(&single, &vals);
        assert_eq!(out_single, RedactOutcome::Oversized);
        let after_meta = fs::metadata(&single).unwrap();
        assert_eq!(after_meta.len(), before_meta.len());
        assert_eq!(after_meta.modified().ok(), before_meta.modified().ok());
        // No leftover temp files beside `single`.
        let temps: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".vault-"))
            .collect();
        assert!(temps.is_empty(), "leftover temp files: {temps:?}");
    }

    #[tokio::test]
    async fn db_still_busy_after_max_tries_logs_warn_naming_file_without_secret() {
        use rusqlite::Connection;
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let dir = tempfile::tempdir().unwrap();
        let secret = "AGY-BUSY-SECRET-9f8e7d6c";
        let conv_db = dir.path().join("11111111-2222-4333-8444-555555555555.db");
        let sum_db = dir.path().join("conversation_summaries.db");

        // Create two real SQLite DBs containing the secret and lock both with BEGIN IMMEDIATE.
        let c1 = Connection::open(&conv_db).unwrap();
        c1.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE steps(idx INTEGER PRIMARY KEY, note TEXT);
             INSERT INTO steps VALUES(1, 'leaked AGY-BUSY-SECRET-9f8e7d6c');
             BEGIN IMMEDIATE;",
        )
        .unwrap();

        let c2 = Connection::open(&sum_db).unwrap();
        c2.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE VIRTUAL TABLE conversations_fts USING fts5(conversation_id UNINDEXED, title, user_body, agent_body);
             INSERT INTO conversations_fts VALUES('c1', 'T', 'user AGY-BUSY-SECRET-9f8e7d6c', 'ok');
             BEGIN IMMEDIATE;",
        )
        .unwrap();

        let redactor = TranscriptRedactor::default();
        redactor.note("s-busy", &[("Busy secret".into(), secret.into())]);

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = calls.clone();
        let files_list = vec![conv_db.clone(), sum_db.clone()];
        let warnings = redactor
            .redact_pass(
                "s-busy",
                &never_running(),
                &move || {
                    calls_ref.fetch_add(1, AtomicOrdering::SeqCst);
                    files_list.clone()
                },
                Duration::ZERO,
                Duration::from_millis(5),
                MAX_TRIES,
                |p, v| super::super::agy_store::scrub_conversation_db_with_timeout(p, v, Duration::from_millis(10)),
            )
            .await;

        assert_eq!(calls.load(AtomicOrdering::SeqCst), MAX_TRIES, "must retry all {MAX_TRIES} attempts");
        assert_eq!(warnings.len(), 2, "expected one WARN per still-busy .db: {warnings:?}");
        assert!(
            warnings.iter().any(|w| w.contains("11111111-2222-4333-8444-555555555555.db")),
            "must name conversation db: {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("conversation_summaries.db")),
            "must name summaries db: {warnings:?}"
        );
        for w in &warnings {
            assert!(w.contains("8"), "must note 8 tries: {w}");
            assert!(!w.contains(secret), "WARN must never leak secret: {w}");
            assert!(!w.to_ascii_lowercase().contains(&secret.to_ascii_lowercase()), "WARN must never leak secret: {w}");
        }

        // Transient Busy: unlocked before the final try -> scrubs cleanly with 0 warnings.
        c2.execute_batch("ROLLBACK").unwrap();
        let c1_holder = Arc::new(Mutex::new(Some(c1)));
        let c1_for_collect = c1_holder.clone();
        let attempt_num = Arc::new(AtomicUsize::new(0));
        let attempt_ref = attempt_num.clone();
        let files_list2 = vec![conv_db.clone(), sum_db.clone()];
        let warnings_transient = redactor
            .redact_pass(
                "s-busy",
                &never_running(),
                &move || {
                    let n = attempt_ref.fetch_add(1, AtomicOrdering::SeqCst);
                    if n == 2 {
                        if let Some(conn) = c1_for_collect.lock().unwrap().take() {
                            conn.execute_batch("ROLLBACK").unwrap();
                        }
                    }
                    files_list2.clone()
                },
                Duration::ZERO,
                Duration::from_millis(5),
                MAX_TRIES,
                |p, v| super::super::agy_store::scrub_conversation_db_with_timeout(p, v, Duration::from_millis(10)),
            )
            .await;
        assert!(warnings_transient.is_empty(), "transient busy must not warn: {warnings_transient:?}");
        assert_eq!(attempt_num.load(AtomicOrdering::SeqCst), 3, "stops as soon as all files succeed");
        assert_eq!(super::super::agy_store::scrub_conversation_db(&conv_db, &[("Busy secret".into(), secret.into())]), RedactOutcome::Clean);
        assert_eq!(super::super::agy_store::scrub_conversation_db(&sum_db, &[("Busy secret".into(), secret.into())]), RedactOutcome::Clean);

        // A WAL reader holding a read snapshot keeps wal_checkpoint(TRUNCATE) / VACUUM Busy
        // across all 8 tries, which also logs a WARN naming the file without the secret.
        let wal_db = dir.path().join("wal-reader-summaries.db");
        let writer = Connection::open(&wal_db).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE VIRTUAL TABLE conversations_fts USING fts5(conversation_id UNINDEXED, title, user_body, agent_body);
                 INSERT INTO conversations_fts VALUES('c2', 'T', 'user AGY-BUSY-SECRET-9f8e7d6c', 'ok');",
            )
            .unwrap();
        let reader = Connection::open(&wal_db).unwrap();
        reader.execute_batch("BEGIN DEFERRED;").unwrap();
        let _: i64 = reader.query_row("SELECT count(*) FROM conversations_fts", [], |r| r.get(0)).unwrap();

        let wal_list = vec![wal_db.clone()];
        let warnings_wal = redactor
            .redact_pass(
                "s-busy",
                &never_running(),
                &move || wal_list.clone(),
                Duration::ZERO,
                Duration::from_millis(5),
                MAX_TRIES,
                |p, v| super::super::agy_store::scrub_conversation_db_with_timeout(p, v, Duration::from_millis(10)),
            )
            .await;
        assert_eq!(warnings_wal.len(), 1, "expected WARN for WAL-reader busy db: {warnings_wal:?}");
        assert!(warnings_wal[0].contains("wal-reader-summaries.db"), "{warnings_wal:?}");
        assert!(!warnings_wal[0].contains(secret), "WARN must never leak secret: {warnings_wal:?}");
        reader.execute_batch("ROLLBACK").unwrap();
        drop(reader);
        drop(writer);
    }
}
