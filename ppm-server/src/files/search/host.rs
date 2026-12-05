use super::*;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::{collections::BTreeMap, fs::File, io::Write, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::Command,
    time::Instant,
};

fn globs(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0u32;
    let mut start = 0;
    for (end, ch) in raw.char_indices().chain(std::iter::once((raw.len(), ','))) {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                let g = raw[start..end].trim();
                if !g.is_empty() {
                    out.push(g.to_owned());
                }
                start = end + 1;
            }
            _ => {}
        }
    }
    out
}
fn matches_case(text: &str, r: &str) -> String {
    for sep in ['-', '_'] {
        let other = if sep == '-' { '_' } else { '-' };
        let split =
            |c| text.contains(c) && r.contains(c) && text.split(c).count() == r.split(c).count();
        if split(sep) && !split(other) {
            return text
                .split(sep)
                .zip(r.split(sep))
                .map(|(a, b)| matches_case(a, b))
                .collect::<Vec<_>>()
                .join(&sep.to_string());
        }
    }
    if text.is_empty() {
        return r.into();
    }
    if text == text.to_uppercase() {
        return r.to_uppercase();
    }
    if text == text.to_lowercase() {
        return r.to_lowercase();
    }
    let mut chars = r.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    if text.starts_with(char::is_uppercase) {
        format!("{}{}", first.to_uppercase(), chars.as_str())
    } else if text.starts_with(char::is_lowercase) {
        format!("{}{}", first.to_lowercase(), chars.as_str())
    } else {
        r.into()
    }
}
fn replacement(raw: &str, is_regex: bool) -> String {
    if !is_regex {
        return raw.replace('$', "$$");
    }
    static VAR: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\$(\$|&|[0-9]{1,2})?").unwrap());
    VAR.replace_all(raw, |c: &regex::Captures| {
        match c.get(1).map(|v| v.as_str()) {
            Some("&") => "${0}".into(),
            Some("$") | None => "$$".into(),
            Some(n) => format!("${{{n}}}"),
        }
    })
    .into_owned()
}
fn rgbytes(d: &Value) -> Vec<u8> {
    d["text"]
        .as_str()
        .map(|s| s.as_bytes().to_owned())
        .or_else(|| d["bytes"].as_str().and_then(|s| STANDARD.decode(s).ok()))
        .unwrap_or_default()
}
fn context(s: &str, limit: usize, reverse: bool) -> &str {
    let mut units = 0;
    if reverse {
        for (i, c) in s.char_indices().rev() {
            units += c.len_utf16();
            if units > limit {
                return &s[i + c.len_utf8()..];
            }
        }
    } else {
        for (i, c) in s.char_indices() {
            units += c.len_utf16();
            if units > limit {
                return &s[..i];
            }
        }
    }
    s
}
#[derive(Default)]
struct Matches {
    files: BTreeMap<String, Vec<Value>>,
    total: usize,
    limit: bool,
    #[cfg(any(not(target_os = "linux"), test))]
    result_bytes: usize,
}
impl Matches {
    /// Parses submatches from a single `match` event and appends them to `self.files`.
    /// When `max_result_bytes` is `Some(cap)`, returns `true` if adding a match would exceed
    /// the byte budget (setting `self.limit = true` without adding the overflowing entry).
    fn collect_parsed(
        &mut self,
        event: &Value,
        path: &str,
        keep_case: bool,
        max_result_bytes: Option<usize>,
    ) -> bool {
        if event["type"] != "match" {
            return false;
        }
        let d = &event["data"];
        let data = rgbytes(&d["lines"]);
        let bytes = data
            .strip_suffix(b"\r\n")
            .or_else(|| data.strip_suffix(b"\n"))
            .unwrap_or(&data);
        for sub in d["submatches"].as_array().into_iter().flatten() {
            if self.total == 20_000 {
                self.limit = true;
                break;
            }
            let a = (sub["start"].as_u64().unwrap_or(0) as usize).min(bytes.len());
            let b = (sub["end"].as_u64().unwrap_or(0) as usize).clamp(a, bytes.len());
            let prefix = String::from_utf8_lossy(&bytes[..a]);
            let text = String::from_utf8_lossy(&bytes[a..b]);
            let suffix = String::from_utf8_lossy(&bytes[b..]);
            let before = context(&prefix, 26, true);
            // Match JS `String.prototype.trimStart()`, which strips UTF-8 BOM (U+FEFF) alongside
            // Unicode whitespace (exposed by grep fallback when ripgrep is absent, e.g. macOS).
            let before_trimmed = before.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
            let after = context(&suffix, 250, false);
            let mut rep_len = 0usize;
            let mut m = json!({"line":d["line_number"],"column":prefix.encode_utf16().count(),"length":text.encode_utf16().count(),"text":text,"before":before_trimmed,"cutBefore":before.len()!=prefix.len(),"after":after});
            if let Some(rep) = sub.get("replacement") {
                let raw = rgbytes(rep);
                let r = String::from_utf8_lossy(&raw);
                let out = if keep_case {
                    matches_case(&text, &r)
                } else {
                    r.into_owned()
                };
                rep_len = out.len();
                m["replacement"] = out.into();
            }
            #[cfg(any(not(target_os = "linux"), test))]
            if let Some(cap) = max_result_bytes {
                let entry_bytes = text.len() + before_trimmed.len() + after.len() + rep_len + 64;
                if self.result_bytes.saturating_add(entry_bytes) > cap {
                    self.limit = true;
                    return true;
                }
                self.result_bytes = self.result_bytes.saturating_add(entry_bytes);
            }
            #[cfg(all(target_os = "linux", not(test)))]
            let _ = (max_result_bytes, rep_len);
            self.files.entry(path.to_owned()).or_default().push(m);
            self.total += 1;
        }
        false
    }

    #[cfg(target_os = "linux")]
    fn collect(&mut self, line: &str, paths: &HashMap<String, String>, keep_case: bool) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(path) = event["data"]["path"]["text"]
            .as_str()
            .and_then(|s| paths.get(s))
        else {
            return;
        };
        self.collect_parsed(&event, path, keep_case, None);
    }
}
struct GrepMatcher {
    regex: Option<regex::Regex>,
    replacement: Option<String>,
}
impl GrepMatcher {
    fn new(q: &Params) -> Self {
        let pattern = if q.get("regex").is_some_and(|v| v == "true") {
            q["q"].clone()
        } else {
            regex::escape(&q["q"])
        };
        let pattern = if q.get("wholeWord").is_some_and(|v| v == "true") {
            format!(r"\b(?:{pattern})\b")
        } else {
            pattern
        };
        let regex = regex::RegexBuilder::new(&pattern)
            .case_insensitive(q.get("caseSensitive").is_none_or(|v| v != "true"))
            .build()
            .ok();
        Self {
            regex,
            replacement: q
                .get("replace")
                .map(|s| replacement(s, q.get("regex").is_some_and(|v| v == "true"))),
        }
    }
    fn event(&self, record: &str) -> Option<Value> {
        let (path, rest) = record.split_once('\0')?;
        let (line, text) = rest.split_once(':')?;
        let text = text.trim_end_matches('\r');
        let mut matches = Vec::new();
        if let Some(regex) = &self.regex {
            for caps in regex.captures_iter(text) {
                let m = caps.get(0)?;
                let mut sub = json!({"start":m.start(),"end":m.end()});
                if let Some(rep) = &self.replacement {
                    let mut out = String::new();
                    caps.expand(rep, &mut out);
                    sub["replacement"] = json!({"text":out});
                }
                matches.push(sub);
            }
        }
        if matches.is_empty() {
            matches.push(json!({"start":0,"end":text.len()}));
        }
        Some(
            json!({"type":"match","data":{"path":{"text":path},"lines":{"text":text},"line_number":line.parse::<usize>().ok()?,"submatches":matches}}),
        )
    }
}
#[cfg(target_os = "linux")]
fn build_search_command(q: &Params, grep: Option<&GrepMatcher>) -> Command {
    let mut cmd = Command::new(if grep.is_some() { "grep" } else { "rg" });
    let enabled = |k: &str| q.get(k).is_some_and(|v| v == "true");
    if grep.is_some() {
        cmd.args(["-H", "-n", "--null", "-I", "-s"]);
        if enabled("regex") {
            cmd.arg("-E");
        }
    } else {
        cmd.args(["--json", "--no-config", "--engine=auto", "--with-filename"]);
        if let Some(r) = q.get("replace") {
            cmd.arg("-r").arg(replacement(r, enabled("regex")));
        }
    }
    if !enabled("regex") {
        cmd.arg("-F");
    }
    if !enabled("caseSensitive") {
        cmd.arg("-i");
    }
    if enabled("wholeWord") {
        cmd.arg("-w");
    }
    cmd.arg("--").arg(&q["q"]);
    cmd
}

#[cfg(target_os = "linux")]
async fn run_search_command(
    mut cmd: Command,
    paths: HashMap<String, String>,
    q: &Params,
    found: &mut Matches,
    grep: Option<&GrepMatcher>,
) -> Result<(), Failure> {
    if paths.is_empty() {
        return Ok(());
    }
    let enabled = |k: &str| q.get(k).is_some_and(|v| v == "true");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // prctl runs in the child before exec so it cannot outlive a cancelled search host.
    unsafe {
        cmd.pre_exec(|| {
            rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))
                .map_err(Into::into)
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| Failure(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let stderr = child.stderr.take().unwrap();
    let errors = tokio::spawn(async move {
        let mut out = Vec::new();
        let _ = stderr.take(65536).read_to_end(&mut out).await;
        out
    });
    while let Some(line) = lines.next_line().await.map_err(|e| bad(e.to_string()))? {
        if let Some(grep) = grep {
            if let Some(event) = grep.event(&line) {
                found.collect(&event.to_string(), &paths, enabled("preserveCase"));
            }
        } else {
            found.collect(&line, &paths, enabled("preserveCase"));
        }
        if found.limit {
            let _ = child.kill().await;
            break;
        }
    }
    let code = child.wait().await.map_err(|e| bad(e.to_string()))?.code();
    let stderr = errors.await.unwrap_or_default();
    if !found.limit && !matches!(code, Some(0 | 1)) && !stderr.is_empty() {
        let message = String::from_utf8_lossy(&stderr)
            .trim()
            .trim_start_matches("rg: ")
            .to_owned();
        return Err(bad(message));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn batch(
    q: &Params,
    files: &[(File, String)],
    found: &mut Matches,
    grep: Option<&GrepMatcher>,
) -> Result<(), Failure> {
    let mut cmd = build_search_command(q, grep);
    let mut paths = HashMap::new();
    for (file, name) in files {
        let fd = format!("/proc/self/fd/{}", file.as_raw_fd());
        cmd.arg(&fd);
        paths.insert(fd, name.clone());
    }
    inherit_in_child(&mut cmd, files.iter().map(|(file, _)| file.as_raw_fd()).collect());
    run_search_command(cmd, paths, q, found, grep).await
}

/// Lets the child inherit exactly `fds`: their close-on-exec flag is cleared in the child, after the fork, so the
/// parent's stay close-on-exec and a search spawned beside this one does not inherit them (Victor L8). The descriptors
/// must stay open until the spawn.
#[cfg(target_os = "linux")]
fn inherit_in_child(cmd: &mut Command, fds: Vec<std::os::fd::RawFd>) {
    // Async-signal-safe: one fcntl per descriptor, no allocation.
    unsafe {
        cmd.pre_exec(move || {
            for &fd in &fds {
                rustix::io::fcntl_setfd(std::os::fd::BorrowedFd::borrow_raw(fd), rustix::io::FdFlags::empty())?;
            }
            Ok(())
        });
    }
}

#[cfg(all(test, target_os = "linux"))]
mod inherit_tests {
    use super::*;

    async fn sees(cmd: &mut Command, fd: i32) -> String {
        let out = cmd.arg("-c").arg(format!("[ -e /proc/self/fd/{fd} ] && echo open || echo closed")).output().await.unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// Victor L8: only the search that names a descriptor inherits it; the parent's copy keeps close-on-exec, so any
    /// other child (another search running at the same time) does not get it.
    #[tokio::test]
    async fn only_the_named_child_inherits_the_descriptors() {
        let dir = tempfile::tempdir().unwrap();
        let file = File::create(dir.path().join("a")).unwrap();
        let fd = file.as_raw_fd();
        let mut named = Command::new("sh");
        inherit_in_child(&mut named, vec![fd]);
        assert_eq!(sees(&mut named, fd).await, "open");
        let flags = rustix::io::fcntl_getfd(&file).unwrap();
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC), "the parent's descriptor keeps close-on-exec");
        assert_eq!(sees(&mut Command::new("sh"), fd).await, "closed", "a child spawned beside it does not inherit it");
    }
}

/// Non-Linux (macOS / other Unix / Windows) zero-copy bounded streaming search:
/// runs `rg --no-follow` directly on the project root (or `grep` over non-symlink walked relative
/// paths) while keeping the pinned `Project` root handle open, reads stdout with a strict per-line
/// byte bound, verifies each matched line incrementally against a single streaming `File` cursor
/// opened via `root.file(&rel)` (zero pending-match backlog, zero raw-line cloning), bounds
/// cumulative retained result bytes, honors the 30 s deadline asynchronously, and propagates
/// unexpected open failures and non-success child exits.
#[cfg(any(not(target_os = "linux"), test))]
mod xplat_search {
    use super::*;
    use std::io::{BufRead, BufReader as SyncBufReader, Seek, SeekFrom};

    #[derive(Clone, Copy, Debug)]
    pub(super) struct SearchBudget {
        /// Maximum bytes accepted for a single `rg`/`grep` stdout line record.
        pub(super) max_record_bytes: usize,
        /// Maximum cumulative bytes retained across committed match payloads.
        pub(super) max_result_bytes: usize,
    }

    impl Default for SearchBudget {
        fn default() -> Self {
            Self {
                max_record_bytes: 4 * 1024 * 1024,
                max_result_bytes: 16 * 1024 * 1024,
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Incomplete {
        Timeout,
        Truncated,
        Partial,
    }

    impl Incomplete {
        pub(super) fn as_str(self) -> &'static str {
            match self {
                Self::Timeout => "timeout",
                Self::Truncated => "truncated",
                Self::Partial => "partial",
            }
        }

        fn merge(slot: &mut Option<Self>, next: Self) {
            let rank = |v: Self| match v {
                Self::Partial => 1,
                Self::Truncated => 2,
                Self::Timeout => 3,
            };
            if slot.is_none_or(|cur| rank(next) > rank(cur)) {
                *slot = Some(next);
            }
        }
    }

    enum ReadRecord {
        Line,
        Eof,
        Oversized,
    }

    enum SkipLine {
        NextLine,
        Eof,
        Timeout,
    }

    enum CompareLine {
        Matched,
        Mismatch,
        Timeout,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum LineCheck {
        Matched,
        Mismatch,
        Timeout,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum StreamStep {
        Continue,
        LimitHit,
        BudgetHit,
        Timeout,
    }

    pub(super) enum ActiveFile {
        Open {
            rel: String,
            reader: SyncBufReader<File>,
            next_line: usize,
        },
        Skipped {
            rel: String,
        },
    }

    impl ActiveFile {
        fn matches_rel(&self, rel: &str) -> bool {
            match self {
                Self::Open { rel: cur, .. } | Self::Skipped { rel: cur } => cur == rel,
            }
        }
    }

    pub(super) fn normalize_rel_path(raw: &str) -> Option<String> {
        let mut s = raw.replace('\\', "/");
        while let Some(rest) = s.strip_prefix("./") {
            s = rest.to_owned();
        }
        if s.is_empty() || s.starts_with('/') {
            return None;
        }
        Some(s)
    }

    fn strip_line_ending(data: &[u8]) -> &[u8] {
        data.strip_suffix(b"\r\n")
            .or_else(|| data.strip_suffix(b"\n"))
            .unwrap_or(data)
    }

    /// Reads one `\n`-terminated record from `reader` into `out`, never accumulating more than
    /// `max_bytes`. If a record exceeds `max_bytes`, drains the remainder of that single record in
    /// O(1) memory and returns `ReadRecord::Oversized`.
    async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
        reader: &mut R,
        out: &mut Vec<u8>,
        max_bytes: usize,
    ) -> std::io::Result<ReadRecord> {
        out.clear();
        loop {
            let buf = reader.fill_buf().await?;
            if buf.is_empty() {
                if out.is_empty() {
                    return Ok(ReadRecord::Eof);
                }
                if out.last() == Some(&b'\r') {
                    out.pop();
                }
                return Ok(ReadRecord::Line);
            }
            if let Some(idx) = buf.iter().position(|&b| b == b'\n') {
                if out.len().saturating_add(idx) > max_bytes {
                    reader.consume(idx + 1);
                    out.clear();
                    return Ok(ReadRecord::Oversized);
                }
                out.extend_from_slice(&buf[..idx]);
                reader.consume(idx + 1);
                if out.last() == Some(&b'\r') {
                    out.pop();
                }
                return Ok(ReadRecord::Line);
            }
            let len = buf.len();
            if out.len().saturating_add(len) > max_bytes {
                reader.consume(len);
                out.clear();
                loop {
                    let rest = reader.fill_buf().await?;
                    if rest.is_empty() {
                        break;
                    }
                    if let Some(idx) = rest.iter().position(|&b| b == b'\n') {
                        reader.consume(idx + 1);
                        break;
                    }
                    let rest_len = rest.len();
                    reader.consume(rest_len);
                }
                return Ok(ReadRecord::Oversized);
            }
            out.extend_from_slice(buf);
            reader.consume(len);
        }
    }

    fn skip_line(
        reader: &mut SyncBufReader<File>,
        since_check: &mut usize,
        deadline: Instant,
    ) -> std::io::Result<SkipLine> {
        loop {
            if *since_check >= 64 * 1024 {
                *since_check = 0;
                if Instant::now() >= deadline {
                    return Ok(SkipLine::Timeout);
                }
            }
            let buf = reader.fill_buf()?;
            if buf.is_empty() {
                return Ok(SkipLine::Eof);
            }
            if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let take = pos + 1;
                reader.consume(take);
                *since_check += take;
                return Ok(SkipLine::NextLine);
            }
            let len = buf.len();
            reader.consume(len);
            *since_check += len;
        }
    }

    fn compare_line(
        reader: &mut SyncBufReader<File>,
        want: &[u8],
        allow_utf8_bom: bool,
        since_check: &mut usize,
        deadline: Instant,
    ) -> std::io::Result<CompareLine> {
        let mut pos = 0usize;
        let mut matched = true;
        let mut pending_cr = false;
        let mut saw_any = false;
        let mut checked_bom = !allow_utf8_bom || want.starts_with(b"\xef\xbb\xbf");

        loop {
            if *since_check >= 64 * 1024 {
                *since_check = 0;
                if Instant::now() >= deadline {
                    return Ok(CompareLine::Timeout);
                }
            }
            let buf = reader.fill_buf()?;
            if buf.is_empty() {
                if pending_cr {
                    if want.get(pos) == Some(&b'\r') {
                        pos += 1;
                    } else if pos != want.len() {
                        matched = false;
                    }
                }
                return Ok(if saw_any && matched && pos == want.len() {
                    CompareLine::Matched
                } else {
                    CompareLine::Mismatch
                });
            }
            if !checked_bom {
                checked_bom = true;
                if buf.starts_with(b"\xef\xbb\xbf") {
                    reader.consume(3);
                    *since_check += 3;
                    saw_any = true;
                    continue;
                }
            }
            let newline = buf.iter().position(|&b| b == b'\n');
            let slice = match newline {
                Some(idx) => &buf[..idx],
                None => buf,
            };
            if !slice.is_empty() || newline.is_some() {
                saw_any = true;
            }
            if matched {
                for &b in slice {
                    if pending_cr {
                        if want.get(pos) == Some(&b'\r') {
                            pos += 1;
                        } else {
                            matched = false;
                            break;
                        }
                        pending_cr = false;
                    }
                    if b == b'\r' {
                        pending_cr = true;
                    } else if want.get(pos) == Some(&b) {
                        pos += 1;
                    } else {
                        matched = false;
                        break;
                    }
                }
            }
            let take = match newline {
                Some(idx) => idx + 1,
                None => buf.len(),
            };
            reader.consume(take);
            *since_check += take;
            if newline.is_some() {
                return Ok(if saw_any && matched && pos == want.len() {
                    CompareLine::Matched
                } else {
                    CompareLine::Mismatch
                });
            }
        }
    }

    /// Streams `reader` forward in O(1) memory to 1-based `target_line` and compares its bytes
    /// against `want` (zero cloning, zero truncation, honoring `deadline`).
    pub(super) fn verify_single_line(
        reader: &mut SyncBufReader<File>,
        next_line: &mut usize,
        target_line: usize,
        want: &[u8],
        deadline: Instant,
    ) -> std::io::Result<LineCheck> {
        if Instant::now() >= deadline {
            return Ok(LineCheck::Timeout);
        }
        if target_line == 0 || want.contains(&b'\n') {
            return Ok(LineCheck::Mismatch);
        }
        if target_line < *next_line {
            reader.seek(SeekFrom::Start(0))?;
            *next_line = 1;
        }
        let mut since_check = 0usize;
        while *next_line < target_line {
            if Instant::now() >= deadline {
                return Ok(LineCheck::Timeout);
            }
            match skip_line(reader, &mut since_check, deadline)? {
                SkipLine::Timeout => return Ok(LineCheck::Timeout),
                SkipLine::Eof => return Ok(LineCheck::Mismatch),
                SkipLine::NextLine => *next_line += 1,
            }
        }
        let res = compare_line(reader, want, target_line == 1, &mut since_check, deadline)?;
        match res {
            CompareLine::Timeout => Ok(LineCheck::Timeout),
            CompareLine::Matched => {
                *next_line = target_line + 1;
                Ok(LineCheck::Matched)
            }
            CompareLine::Mismatch => {
                *next_line = target_line + 1;
                Ok(LineCheck::Mismatch)
            }
        }
    }

    fn is_skippable_open_error(err: &Failure) -> bool {
        matches!(err.0, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)
            || (err.0 == StatusCode::BAD_REQUEST && err.1 == "Cannot read a directory")
    }

    /// Incrementally verifies one streamed match event against an open `ActiveFile` cursor
    /// (opening via `open_file` on file transitions). Expected denied/missing/directory-swapped
    /// files are skipped cleanly; unexpected open or read failures are propagated as `Err`.
    pub(super) fn verify_stream_match<F>(
        active: &mut Option<ActiveFile>,
        open_file: &mut F,
        rel: &str,
        line_num: usize,
        raw_line: &[u8],
        event: &Value,
        found: &mut Matches,
        keep_case: bool,
        budget: SearchBudget,
        deadline: Instant,
    ) -> Result<StreamStep, Failure>
    where
        F: FnMut(&str) -> Result<File, Failure>,
    {
        if Instant::now() >= deadline {
            return Ok(StreamStep::Timeout);
        }
        if !active.as_ref().is_some_and(|a| a.matches_rel(rel)) {
            *active = None;
            match open_file(rel) {
                Ok(file) => {
                    *active = Some(ActiveFile::Open {
                        rel: rel.to_owned(),
                        reader: SyncBufReader::with_capacity(16 * 1024, file),
                        next_line: 1,
                    });
                }
                Err(err) if is_skippable_open_error(&err) => {
                    *active = Some(ActiveFile::Skipped {
                        rel: rel.to_owned(),
                    });
                    return Ok(StreamStep::Continue);
                }
                Err(err) => return Err(err),
            }
        }
        let Some(ActiveFile::Open {
            reader, next_line, ..
        }) = active.as_mut()
        else {
            return Ok(StreamStep::Continue);
        };
        match verify_single_line(reader, next_line, line_num, raw_line, deadline) {
            Ok(LineCheck::Timeout) => return Ok(StreamStep::Timeout),
            Ok(LineCheck::Mismatch) => return Ok(StreamStep::Continue),
            Ok(LineCheck::Matched) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                *active = Some(ActiveFile::Skipped {
                    rel: rel.to_owned(),
                });
                return Ok(StreamStep::Continue);
            }
            Err(e) => return Err(bad(e.to_string())),
        }
        let budget_hit = found.collect_parsed(event, rel, keep_case, Some(budget.max_result_bytes));
        if budget_hit {
            Ok(StreamStep::BudgetHit)
        } else if found.limit {
            Ok(StreamStep::LimitHit)
        } else {
            Ok(StreamStep::Continue)
        }
    }

    fn is_benign_skip_stderr_line(line: &str) -> bool {
        let lower = line.to_ascii_lowercase();
        let fatal = lower.contains("regex")
            || lower.contains("pcre2")
            || lower.contains("error compiling pattern")
            || lower.contains("input/output error")
            || lower.contains("too many open files");
        if fatal {
            return false;
        }
        lower.contains("permission denied")
            || lower.contains("access is denied")
            || lower.contains("os error 13")
            || lower.contains("no such file or directory")
            || lower.contains("os error 2")
            || lower.contains("cannot find the file")
            || lower.contains("cannot find the path")
    }

    /// Evaluates child exit status when the child was not stopped early by us.
    /// - Exit 0 or 1: clean completion (`Ok(None)`).
    /// - Exit 2 whose stderr consists solely of per-path permission/vanished warnings:
    ///   preserves verified matches and explicitly returns `Ok(Some(Incomplete::Partial))`.
    /// - Any other non-0/1 exit (including exit 2 with empty stderr, pattern/flag/IO errors, or
    ///   termination by signal): returns `Err`.
    pub(super) fn check_child_exit(
        engine: &str,
        code: Option<i32>,
        stderr: &[u8],
    ) -> Result<Option<Incomplete>, Failure> {
        if matches!(code, Some(0 | 1)) {
            return Ok(None);
        }
        let raw = String::from_utf8_lossy(stderr);
        let msg = raw
            .trim()
            .trim_start_matches("rg: ")
            .trim_start_matches("grep: ")
            .to_owned();
        let Some(exit_code) = code else {
            return Err(Failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                if msg.is_empty() {
                    format!("{engine} terminated by signal")
                } else {
                    msg
                },
            ));
        };
        if exit_code == 2 && !msg.is_empty() {
            let lines: Vec<&str> = raw.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            if !lines.is_empty() && lines.iter().all(|l| is_benign_skip_stderr_line(l)) {
                return Ok(Some(Incomplete::Partial));
            }
        }
        Err(bad(if msg.is_empty() {
            format!("{engine} exited with status {exit_code}")
        } else {
            msg
        }))
    }

    fn path_allowed(
        root: &Project,
        rel: &str,
        includes: &[regex::Regex],
        excludes: &[regex::Regex],
    ) -> bool {
        if !root.visible(std::path::Path::new(rel)) {
            return false;
        }
        if !includes.is_empty() && !includes.iter().any(|r| r.is_match(rel)) {
            return false;
        }
        if excludes.iter().any(|r| r.is_match(rel)) {
            return false;
        }
        true
    }

    async fn run_rg_non_linux(
        root: &Project,
        q: &Params,
        ignores: bool,
        includes: &[regex::Regex],
        excludes: &[regex::Regex],
        found: &mut Matches,
        budget: SearchBudget,
        deadline: Instant,
    ) -> Result<Option<Incomplete>, Failure> {
        if Instant::now() >= deadline {
            return Ok(Some(Incomplete::Timeout));
        }
        let enabled = |k: &str| q.get(k).is_some_and(|v| v == "true");
        let keep_case = enabled("preserveCase");
        let mut cmd = Command::new("rg");
        cmd.args([
            "--json",
            "--no-config",
            "--engine=auto",
            "--with-filename",
            "--no-follow",
            "--hidden",
            "--glob",
            "!.git",
            "--glob",
            "!.git/**",
            "--glob",
            "!node_modules",
            "--glob",
            "!node_modules/**",
        ]);
        if !ignores {
            cmd.arg("--no-ignore");
        } else {
            for pat in [
                "!dist",
                "!dist/**",
                "!.next",
                "!.next/**",
                "!build",
                "!build/**",
                "!.turbo",
                "!.turbo/**",
                "!coverage",
                "!coverage/**",
                "!__pycache__",
                "!__pycache__/**",
                "!bun.lock",
                "!*.min.js",
                "!*.map",
                "!*.lock",
            ] {
                cmd.arg("--glob").arg(pat);
            }
        }
        if let Some(r) = q.get("replace") {
            cmd.arg("-r").arg(replacement(r, enabled("regex")));
        }
        if !enabled("regex") {
            cmd.arg("-F");
        }
        if !enabled("caseSensitive") {
            cmd.arg("-i");
        }
        if enabled("wholeWord") {
            cmd.arg("-w");
        }
        cmd.arg("--")
            .arg(&q["q"])
            .arg(".")
            .current_dir(&root.path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| Failure(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = child.stderr.take().unwrap();
        let errors = tokio::spawn(async move {
            let mut out = Vec::new();
            let _ = stderr.take(65536).read_to_end(&mut out).await;
            out
        });

        let mut active: Option<ActiveFile> = None;
        let mut record_buf = Vec::new();
        let mut incomplete: Option<Incomplete> = None;
        let mut stopped_early = false;
        let mut open_file = |rel: &str| root.file(rel);

        let stream_res = tokio::time::timeout_at(deadline, async {
            loop {
                match read_bounded_line(&mut stdout, &mut record_buf, budget.max_record_bytes)
                    .await
                    .map_err(|e| bad(e.to_string()))?
                {
                    ReadRecord::Eof => break,
                    ReadRecord::Oversized => {
                        Incomplete::merge(&mut incomplete, Incomplete::Truncated);
                        continue;
                    }
                    ReadRecord::Line => {}
                }
                let Ok(line) = std::str::from_utf8(&record_buf) else {
                    continue;
                };
                let Ok(event) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                match event["type"].as_str() {
                    Some("end") => {
                        active = None;
                    }
                    Some("match") => {
                        let Some(raw_path) = event["data"]["path"]["text"].as_str() else {
                            continue;
                        };
                        let Some(rel) = normalize_rel_path(raw_path) else {
                            continue;
                        };
                        if !path_allowed(root, &rel, includes, excludes) {
                            continue;
                        }
                        let Some(line_num) = event["data"]["line_number"]
                            .as_u64()
                            .and_then(|n| usize::try_from(n).ok())
                            .filter(|&n| n > 0)
                        else {
                            continue;
                        };
                        let raw_bytes = rgbytes(&event["data"]["lines"]);
                        let raw_line = strip_line_ending(&raw_bytes);
                        match verify_stream_match(
                            &mut active,
                            &mut open_file,
                            &rel,
                            line_num,
                            raw_line,
                            &event,
                            found,
                            keep_case,
                            budget,
                            deadline,
                        )? {
                            StreamStep::Continue => {}
                            StreamStep::LimitHit => {
                                stopped_early = true;
                                let _ = child.kill().await;
                                break;
                            }
                            StreamStep::BudgetHit => {
                                stopped_early = true;
                                Incomplete::merge(&mut incomplete, Incomplete::Truncated);
                                let _ = child.kill().await;
                                break;
                            }
                            StreamStep::Timeout => {
                                stopped_early = true;
                                Incomplete::merge(&mut incomplete, Incomplete::Timeout);
                                let _ = child.kill().await;
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok::<(), Failure>(())
        })
        .await;

        match stream_res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(e);
            }
            Err(_) => {
                stopped_early = true;
                Incomplete::merge(&mut incomplete, Incomplete::Timeout);
                let _ = child.kill().await;
            }
        }

        let code = child.wait().await.map_err(|e| bad(e.to_string()))?.code();
        let stderr = errors.await.unwrap_or_default();
        if !stopped_early {
            if let Some(reason) = check_child_exit("rg", code, &stderr)? {
                Incomplete::merge(&mut incomplete, reason);
            }
        }
        Ok(incomplete)
    }

    async fn run_grep_batch_non_linux(
        root: &Project,
        q: &Params,
        rel_paths: &[String],
        found: &mut Matches,
        grep: &GrepMatcher,
        budget: SearchBudget,
        deadline: Instant,
    ) -> Result<Option<Incomplete>, Failure> {
        if rel_paths.is_empty() {
            return Ok(None);
        }
        if Instant::now() >= deadline {
            return Ok(Some(Incomplete::Timeout));
        }
        let enabled = |k: &str| q.get(k).is_some_and(|v| v == "true");
        let keep_case = enabled("preserveCase");
        let mut cmd = Command::new("grep");
        cmd.args(["-H", "-n", "--null", "-I"]);
        if enabled("regex") {
            cmd.arg("-E");
        } else {
            cmd.arg("-F");
        }
        if !enabled("caseSensitive") {
            cmd.arg("-i");
        }
        if enabled("wholeWord") {
            cmd.arg("-w");
        }
        cmd.arg("--").arg(&q["q"]);
        for rel in rel_paths {
            cmd.arg(format!("./{rel}"));
        }
        cmd.current_dir(&root.path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| Failure(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = child.stderr.take().unwrap();
        let errors = tokio::spawn(async move {
            let mut out = Vec::new();
            let _ = stderr.take(65536).read_to_end(&mut out).await;
            out
        });

        let mut active: Option<ActiveFile> = None;
        let mut record_buf = Vec::new();
        let mut incomplete: Option<Incomplete> = None;
        let mut stopped_early = false;
        let mut open_file = |rel: &str| root.file(rel);

        let stream_res = tokio::time::timeout_at(deadline, async {
            loop {
                match read_bounded_line(&mut stdout, &mut record_buf, budget.max_record_bytes)
                    .await
                    .map_err(|e| bad(e.to_string()))?
                {
                    ReadRecord::Eof => break,
                    ReadRecord::Oversized => {
                        Incomplete::merge(&mut incomplete, Incomplete::Truncated);
                        continue;
                    }
                    ReadRecord::Line => {}
                }
                let line = String::from_utf8_lossy(&record_buf);
                let Some(event) = grep.event(&line) else {
                    continue;
                };
                let Some(raw_path) = event["data"]["path"]["text"].as_str() else {
                    continue;
                };
                let Some(rel) = normalize_rel_path(raw_path) else {
                    continue;
                };
                let Some(line_num) = event["data"]["line_number"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|&n| n > 0)
                else {
                    continue;
                };
                let raw_bytes = rgbytes(&event["data"]["lines"]);
                let raw_line = strip_line_ending(&raw_bytes);
                match verify_stream_match(
                    &mut active,
                    &mut open_file,
                    &rel,
                    line_num,
                    raw_line,
                    &event,
                    found,
                    keep_case,
                    budget,
                    deadline,
                )? {
                    StreamStep::Continue => {}
                    StreamStep::LimitHit => {
                        stopped_early = true;
                        let _ = child.kill().await;
                        break;
                    }
                    StreamStep::BudgetHit => {
                        stopped_early = true;
                        Incomplete::merge(&mut incomplete, Incomplete::Truncated);
                        let _ = child.kill().await;
                        break;
                    }
                    StreamStep::Timeout => {
                        stopped_early = true;
                        Incomplete::merge(&mut incomplete, Incomplete::Timeout);
                        let _ = child.kill().await;
                        break;
                    }
                }
            }
            Ok::<(), Failure>(())
        })
        .await;

        match stream_res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(e);
            }
            Err(_) => {
                stopped_early = true;
                Incomplete::merge(&mut incomplete, Incomplete::Timeout);
                let _ = child.kill().await;
            }
        }

        let code = child.wait().await.map_err(|e| bad(e.to_string()))?.code();
        let stderr = errors.await.unwrap_or_default();
        if !stopped_early {
            if let Some(reason) = check_child_exit("grep", code, &stderr)? {
                Incomplete::merge(&mut incomplete, reason);
            }
        }
        Ok(incomplete)
    }

    pub(super) async fn run_non_linux_with_budget(
        root: &Project,
        q: &Params,
        grep: Option<&GrepMatcher>,
        ignores: bool,
        includes: &[regex::Regex],
        excludes: &[regex::Regex],
        budget: SearchBudget,
        deadline: Instant,
    ) -> Result<(Matches, Option<Incomplete>), Failure> {
        let mut found = Matches::default();
        let mut incomplete: Option<Incomplete> = None;
        if let Some(grep) = grep {
            let walker = ignore::WalkBuilder::new(&root.path)
                .standard_filters(ignores)
                .hidden(false)
                .follow_links(false)
                .filter_entry(move |e| {
                    if e.depth() == 0 {
                        return true;
                    }
                    let n = e.file_name().to_string_lossy();
                    !(ignores
                        && (matches!(
                            n.as_ref(),
                            "node_modules"
                                | ".git"
                                | "dist"
                                | ".next"
                                | "build"
                                | ".turbo"
                                | "coverage"
                                | "__pycache__"
                                | "bun.lock"
                        ) || n.ends_with(".min.js")
                            || n.ends_with(".map")
                            || n.ends_with(".lock")))
                })
                .build();
            let mut batch_rels = Vec::with_capacity(64);
            for item in walker.flatten() {
                if Instant::now() >= deadline {
                    Incomplete::merge(&mut incomplete, Incomplete::Timeout);
                    break;
                }
                if !item.file_type().is_some_and(|t| t.is_file()) {
                    continue;
                }
                let Ok(rel) = item.path().strip_prefix(&root.path) else {
                    continue;
                };
                #[cfg(windows)]
                let rel = rel.to_string_lossy().replace('\\', "/");
                #[cfg(not(windows))]
                let rel = rel.to_string_lossy().into_owned();
                if !path_allowed(root, &rel, includes, excludes) {
                    continue;
                }
                batch_rels.push(rel);
                if batch_rels.len() == 64 {
                    if let Some(reason) = run_grep_batch_non_linux(
                        root,
                        q,
                        &batch_rels,
                        &mut found,
                        grep,
                        budget,
                        deadline,
                    )
                    .await?
                    {
                        Incomplete::merge(&mut incomplete, reason);
                    }
                    batch_rels.clear();
                    if matches!(incomplete, Some(Incomplete::Timeout)) || found.limit {
                        break;
                    }
                }
            }
            if !matches!(incomplete, Some(Incomplete::Timeout))
                && !found.limit
                && !batch_rels.is_empty()
            {
                if let Some(reason) = run_grep_batch_non_linux(
                    root,
                    q,
                    &batch_rels,
                    &mut found,
                    grep,
                    budget,
                    deadline,
                )
                .await?
                {
                    Incomplete::merge(&mut incomplete, reason);
                }
            }
            Ok((found, incomplete))
        } else {
            let reason = run_rg_non_linux(
                root,
                q,
                ignores,
                includes,
                excludes,
                &mut found,
                budget,
                deadline,
            )
            .await?;
            Ok((found, reason))
        }
    }

    pub(super) async fn run_non_linux(
        root: &Project,
        q: &Params,
        grep: Option<&GrepMatcher>,
        ignores: bool,
        includes: &[regex::Regex],
        excludes: &[regex::Regex],
        deadline: Instant,
    ) -> Result<(Matches, Option<Incomplete>), Failure> {
        run_non_linux_with_budget(
            root,
            q,
            grep,
            ignores,
            includes,
            excludes,
            SearchBudget::default(),
            deadline,
        )
        .await
    }
}
fn build_search_response(
    found: Matches,
    grep: Option<&GrepMatcher>,
    incomplete: Option<&str>,
) -> Value {
    let results: Vec<_> = found
        .files
        .into_iter()
        .map(|(file, matches)| json!({"file":file,"matches":matches}))
        .collect();
    // Pinned React search-panel renders a warning banner only for `limitHit` or
    // `incomplete === "timeout"`. Expose `limitHit: true` for non-timeout incomplete reasons
    // ("truncated", "partial") so the UI always warns even with 0 matches, while preserving
    // timeout semantics and retaining the diagnostic `incomplete` value.
    let limit_hit = found.limit || matches!(incomplete, Some(reason) if reason != "timeout");
    let mut value = json!({
        "engine": if grep.is_some() { "grep" } else { "rg" },
        "results": results,
        "total": found.total,
        "files": results.len(),
        "limitHit": limit_hit,
    });
    if grep.is_some_and(|g| g.regex.is_none()) {
        value["replaceUnavailable"] = true.into();
    }
    if let Some(reason) = incomplete {
        value["incomplete"] = reason.into();
    }
    value
}

pub(super) async fn run(root: Project, q: Params) -> Result<Value, Failure> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let available = |name: &str| {
        std::env::split_paths(&path).any(|p| {
            #[cfg(windows)]
            {
                p.join(name).is_file() || p.join(format!("{name}.exe")).is_file()
            }
            #[cfg(not(windows))]
            {
                p.join(name).is_file()
            }
        })
    };
    let grep = if available("rg") {
        None
    } else if available("grep") {
        Some(GrepMatcher::new(&q))
    } else {
        return Err(Failure(StatusCode::SERVICE_UNAVAILABLE,"Content search needs ripgrep or GNU grep. Install ripgrep or Git for Windows, or make grep available on PATH, then retry.".into()));
    };
    let ignores = q.get("useIgnore").is_none_or(|v| v != "false");
    let compile = |key: &str| {
        globs(q.get(key).map(String::as_str).unwrap_or(""))
            .into_iter()
            .map(|s| ppm_walk::glob_to_regex(&s))
            .collect::<Vec<_>>()
    };
    let includes = compile("include");
    let excludes = compile("exclude");
    let deadline = Instant::now() + Duration::from_secs(30);
    #[cfg(target_os = "linux")]
    let (found, incomplete) = {
        let walker = ignore::WalkBuilder::new(&root.path)
            .standard_filters(ignores)
            .hidden(false)
            .follow_links(false)
            .filter_entry(move |e| {
                if e.depth() == 0 {
                    return true;
                }
                let n = e.file_name().to_string_lossy();
                !(ignores
                    && (matches!(
                        n.as_ref(),
                        "node_modules"
                            | ".git"
                            | "dist"
                            | ".next"
                            | "build"
                            | ".turbo"
                            | "coverage"
                            | "__pycache__"
                            | "bun.lock"
                    ) || n.ends_with(".min.js")
                        || n.ends_with(".map")
                        || n.ends_with(".lock")))
            })
            .build();
        let mut found = Matches::default();
        let mut files = Vec::new();
        let mut timeout = false;
        for item in walker.flatten() {
            if Instant::now() >= deadline {
                timeout = true;
                break;
            }
            if !item.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Ok(rel) = item.path().strip_prefix(&root.path) else {
                continue;
            };
            let rel = rel.to_string_lossy();
            if (!includes.is_empty() && !includes.iter().any(|r| r.is_match(&rel)))
                || excludes.iter().any(|r| r.is_match(&rel))
            {
                continue;
            }
            if let Ok(file) = root.file(&rel) {
                files.push((file, rel.into()));
            }
            if files.len() == 64 {
                match tokio::time::timeout_at(
                    deadline,
                    batch(&q, &files, &mut found, grep.as_ref()),
                )
                .await
                {
                    Ok(r) => r?,
                    Err(_) => {
                        timeout = true;
                        break;
                    }
                }
                files.clear();
                if found.limit {
                    break;
                }
            }
        }
        if !timeout && !found.limit && !files.is_empty() {
            match tokio::time::timeout_at(deadline, batch(&q, &files, &mut found, grep.as_ref()))
                .await
            {
                Ok(r) => r?,
                Err(_) => timeout = true,
            }
        }
        (found, timeout.then_some("timeout"))
    };
    #[cfg(not(target_os = "linux"))]
    let (found, incomplete) = {
        let (found, reason) = xplat_search::run_non_linux(
            &root,
            &q,
            grep.as_ref(),
            ignores,
            &includes,
            &excludes,
            deadline,
        )
        .await?;
        (found, reason.map(xplat_search::Incomplete::as_str))
    };
    Ok(build_search_response(found, grep.as_ref(), incomplete))
}
pub(crate) async fn main() -> crate::storage::Result<()> {
    let req: Request = serde_json::from_reader(std::io::stdin().lock())?;
    let home = crate::storage::data_home()?;
    #[cfg(not(windows))]
    let user = PathBuf::from(std::env::var_os("HOME").ok_or("HOME required")?);
    #[cfg(windows)]
    let user = PathBuf::from(
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .or_else(|| {
                let drive = std::env::var_os("HOMEDRIVE")?;
                let path = std::env::var_os("HOMEPATH")?;
                let mut combined = drive;
                combined.push(path);
                Some(combined)
            })
            .ok_or("HOME or USERPROFILE required")?,
    );
    let guard = std::sync::Arc::new(crate::protected::Protected::new(&home, &user)?);
    guard.remember(req.identities)?;
    let root = Project::open(req.root, &home, "search", guard).map(|root| root.confined());
    let result = match root {
        Ok(root) => {
            if let Some(body) = req.replace {
                super::super::replace::execute(root, body)
            } else {
                run(root, req.options).await
            }
        }
        Err(e) => Err(e),
    };
    let (status, value) = match result {
        Ok(value) => (200, value),
        Err(Failure(code, error)) => (code.as_u16(), json!({"ok":false,"error":error})),
    };
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&status.to_be_bytes())?;
    if req.gzip {
        let mut gzip = flate2::write::GzEncoder::new(stdout, flate2::Compression::fast());
        serde_json::to_writer(&mut gzip, &value)?;
        drop(gzip.finish()?);
    } else {
        serde_json::to_writer(stdout, &value)?;
    }
    Ok(())
}

#[cfg(test)]
mod xplat_tests {
    use super::*;

    fn has_tool(bin: &str) -> bool {
        let path_env = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path_env).any(|p| {
            #[cfg(windows)]
            {
                p.join(bin).is_file() || p.join(format!("{bin}.exe")).is_file()
            }
            #[cfg(not(windows))]
            {
                p.join(bin).is_file()
            }
        })
    }

    #[tokio::test]
    async fn non_linux_search_blocks_swapped_parent_symlink_root_swap_double_swap_and_protected_hardlink() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ppm_home = tmp.path().join("ppm");
        let secrets = ppm_home.join("secrets");
        let proj = tmp.path().join("proj");
        let sub = proj.join("sub");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&secrets).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        std::fs::write(sub.join("note.txt"), "IN_PROJECT_NEEDLE\n").unwrap();
        std::fs::write(proj.join("bom.txt"), "\u{feff}🌱ab\r\nsecond\n").unwrap();
        std::fs::write(outside.join("note.txt"), "OUTSIDE_DECOY_SECRET\n").unwrap();
        let secret_file = secrets.join("tok");
        std::fs::write(&secret_file, "PROTECTED_CREDENTIAL_LEAK\n").unwrap();
        let _ = std::fs::hard_link(&secret_file, proj.join("hardlinked_secret.txt"));

        let guard = std::sync::Arc::new(crate::protected::Protected::new(&ppm_home, &home).unwrap());
        let root = Project::open(proj.clone(), &ppm_home, "proj", guard)
            .unwrap()
            .confined();

        let deadline = Instant::now() + Duration::from_secs(10);

        // 1. UTF-8 BOM + CRLF file matches and verifies cleanly under rg.
        if has_tool("rg") {
            let mut q_bom = Params::new();
            q_bom.insert("q".into(), "ab".into());
            let (found_bom, incomplete_bom) =
                xplat_search::run_non_linux(&root, &q_bom, None, true, &[], &[], deadline)
                    .await
                    .unwrap();
            assert_eq!(incomplete_bom, None);
            assert_eq!(found_bom.total, 1);
            assert!(found_bom.files.contains_key("bom.txt"));

            // Protected hardlink inside project must be dropped by post-verification.
            let mut q_prot = Params::new();
            q_prot.insert("q".into(), "PROTECTED_CREDENTIAL_LEAK".into());
            let (found_prot, _) =
                xplat_search::run_non_linux(&root, &q_prot, None, true, &[], &[], deadline)
                    .await
                    .unwrap();
            assert_eq!(
                found_prot.total, 0,
                "protected hardlink inside project must never leak through non-Linux search"
            );
        }

        // 2. Swap `proj/sub` with symlink -> `outside_decoy`.
        let moved = tmp.path().join("sub_moved");
        std::fs::rename(&sub, &moved).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &sub).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&outside, &sub).unwrap();
        assert_eq!(
            std::fs::read_to_string(proj.join("sub/note.txt")).unwrap(),
            "OUTSIDE_DECOY_SECRET\n"
        );

        let mut q_decoy = Params::new();
        q_decoy.insert("q".into(), "OUTSIDE_DECOY_SECRET".into());
        if has_tool("rg") {
            let (found_rg, _) =
                xplat_search::run_non_linux(&root, &q_decoy, None, true, &[], &[], deadline)
                    .await
                    .unwrap();
            assert_eq!(
                found_rg.total, 0,
                "rg --no-follow + root post-verify must never leak outside decoy"
            );
        }
        if has_tool("grep") {
            let grep = GrepMatcher::new(&q_decoy);
            let (found_grep, _) =
                xplat_search::run_non_linux(&root, &q_decoy, Some(&grep), true, &[], &[], deadline)
                    .await
                    .unwrap();
            assert_eq!(
                found_grep.total, 0,
                "grep fallback + root post-verify must never leak outside decoy"
            );
        }

        // 3. Double-swap protection: simulate a match emitted while `sub` pointed to `outside`,
        //    then verify it is dropped BOTH while swapped AND after swapping `sub` back to original.
        let fake_decoy_event = json!({
            "type": "match",
            "data": {
                "path": { "text": "sub/note.txt" },
                "lines": { "text": "OUTSIDE_DECOY_SECRET\n" },
                "line_number": 1,
                "submatches": [{ "match": { "text": "OUTSIDE_DECOY_SECRET" }, "start": 0, "end": 20 }]
            }
        });
        let mut found_swapped = Matches::default();
        let mut active = None;
        let mut open_file = |rel: &str| root.file(rel);
        xplat_search::verify_stream_match(
            &mut active,
            &mut open_file,
            "sub/note.txt",
            1,
            b"OUTSIDE_DECOY_SECRET",
            &fake_decoy_event,
            &mut found_swapped,
            false,
            xplat_search::SearchBudget::default(),
            deadline,
        )
        .unwrap();
        assert_eq!(found_swapped.total, 0, "swapped symlink match must be dropped");

        // Swap `proj/sub` back to the real directory: the decoy line still mismatches the verified
        // handle's line 1 ("IN_PROJECT_NEEDLE") and must still be dropped.
        #[cfg(unix)]
        std::fs::remove_file(&sub).unwrap();
        #[cfg(windows)]
        std::fs::remove_dir(&sub).unwrap();
        std::fs::rename(&moved, &sub).unwrap();

        let mut found_restored = Matches::default();
        let mut active2 = None;
        xplat_search::verify_stream_match(
            &mut active2,
            &mut open_file,
            "sub/note.txt",
            1,
            b"OUTSIDE_DECOY_SECRET",
            &fake_decoy_event,
            &mut found_restored,
            false,
            xplat_search::SearchBudget::default(),
            deadline,
        )
        .unwrap();
        assert_eq!(
            found_restored.total, 0,
            "double-swapped decoy line must be dropped by verified-handle byte check"
        );

        // 4. Whole-root swap after `Project::open` pinned `root`: even if `rg` runs in a swapped
        //    root pathname containing `outside_decoy`, `root.file()` opens from the pinned root
        //    handle so decoy bytes are dropped.
        let moved_proj = tmp.path().join("proj_moved");
        std::fs::rename(&proj, &moved_proj).unwrap();
        std::fs::rename(&outside, &proj).unwrap();
        std::fs::create_dir_all(proj.join("sub")).unwrap();
        std::fs::write(proj.join("sub/note.txt"), "OUTSIDE_DECOY_SECRET\n").unwrap();
        if has_tool("rg") {
            let (found_root_swap, _) =
                xplat_search::run_non_linux(&root, &q_decoy, None, true, &[], &[], deadline)
                    .await
                    .unwrap();
            assert_eq!(
                found_root_swap.total, 0,
                "whole-root swap after Project::open must never leak outside decoy"
            );
        }
    }

    #[tokio::test]
    async fn non_linux_search_honors_deadline_and_streams_large_files_without_truncation() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ppm_home = tmp.path().join("ppm");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ppm_home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        // Create a multi-MiB file with a match at the tail to verify zero-truncation streaming.
        let big_path = proj.join("big.txt");
        {
            let mut f = File::create(&big_path).unwrap();
            let filler = "x".repeat(1023) + "\n";
            for _ in 0..2048 {
                f.write_all(filler.as_bytes()).unwrap();
            }
            f.write_all(b"TAIL_MATCH_TOKEN\n").unwrap();
        }

        let guard = std::sync::Arc::new(crate::protected::Protected::new(&ppm_home, &home).unwrap());
        let root = Project::open(proj, &ppm_home, "proj", guard)
            .unwrap()
            .confined();

        // Already-expired deadline must explicitly report timeout (never complete with 0 hits).
        let expired = Instant::now() - Duration::from_millis(1);
        let mut q = Params::new();
        q.insert("q".into(), "TAIL_MATCH_TOKEN".into());
        let (found_expired, incomplete_expired) =
            xplat_search::run_non_linux(&root, &q, None, true, &[], &[], expired)
                .await
                .unwrap();
        assert_eq!(
            incomplete_expired,
            Some(xplat_search::Incomplete::Timeout),
            "expired deadline must report timeout explicitly"
        );
        assert_eq!(found_expired.total, 0);

        // `verify_single_line` also respects an expired deadline directly.
        let mut reader = std::io::BufReader::new(root.file("big.txt").unwrap());
        let mut next_line = 1usize;
        assert_eq!(
            xplat_search::verify_single_line(
                &mut reader,
                &mut next_line,
                2049,
                b"TAIL_MATCH_TOKEN",
                expired,
            )
            .unwrap(),
            xplat_search::LineCheck::Timeout
        );

        // With a live deadline, streaming verification confirms line 2049 (>2 MiB offset) accurately.
        let future = Instant::now() + Duration::from_secs(10);
        let mut reader2 = std::io::BufReader::new(root.file("big.txt").unwrap());
        let mut next_line2 = 1usize;
        assert_eq!(
            xplat_search::verify_single_line(
                &mut reader2,
                &mut next_line2,
                2049,
                b"TAIL_MATCH_TOKEN",
                future,
            )
            .unwrap(),
            xplat_search::LineCheck::Matched
        );
        if has_tool("rg") {
            let (found_live, incomplete_live) =
                xplat_search::run_non_linux(&root, &q, None, true, &[], &[], future)
                    .await
                    .unwrap();
            assert_eq!(incomplete_live, None);
            assert_eq!(found_live.total, 1);
            assert!(found_live.files.contains_key("big.txt"));
        }
    }

    #[tokio::test]
    async fn non_linux_search_bounds_oversized_record_and_result_bytes_explicitly() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ppm_home = tmp.path().join("ppm");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ppm_home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        // Single long matching line (1000+ bytes) alongside a short matching line.
        let long_line = format!("{}NEEDLE_HIT{}\n", "a".repeat(500), "b".repeat(500));
        std::fs::write(proj.join("long.txt"), &long_line).unwrap();
        std::fs::write(proj.join("short.txt"), "NEEDLE_HIT\n").unwrap();

        // Many moderate matching lines to exercise result-byte budget exhaustion.
        let many: String = (0..25)
            .map(|i| format!("line-{i:02}-NEEDLE_MANY-{}\n", "z".repeat(40)))
            .collect();
        std::fs::write(proj.join("many.txt"), &many).unwrap();

        let guard = std::sync::Arc::new(crate::protected::Protected::new(&ppm_home, &home).unwrap());
        let root = Project::open(proj, &ppm_home, "proj", guard)
            .unwrap()
            .confined();
        let deadline = Instant::now() + Duration::from_secs(10);

        // 1. Small injected record budget: long line exceeds max_record_bytes and must be drained
        //    without unbounded allocation while explicitly reporting Incomplete::Truncated.
        let mut q_hit = Params::new();
        q_hit.insert("q".into(), "NEEDLE_HIT".into());
        let small_record_budget = xplat_search::SearchBudget {
            max_record_bytes: 256,
            max_result_bytes: 16 * 1024,
        };
        if has_tool("rg") {
            let (found_rg, inc_rg) = xplat_search::run_non_linux_with_budget(
                &root,
                &q_hit,
                None,
                true,
                &[],
                &[],
                small_record_budget,
                deadline,
            )
            .await
            .unwrap();
            assert_eq!(
                inc_rg,
                Some(xplat_search::Incomplete::Truncated),
                "oversized single matching line must explicitly report truncated"
            );
            assert!(
                found_rg.files.contains_key("short.txt"),
                "normal lines alongside an oversized record should still be returned"
            );
            assert!(!found_rg.files.contains_key("long.txt"));
        }
        if has_tool("grep") {
            let grep = GrepMatcher::new(&q_hit);
            let (found_grep, inc_grep) = xplat_search::run_non_linux_with_budget(
                &root,
                &q_hit,
                Some(&grep),
                true,
                &[],
                &[],
                small_record_budget,
                deadline,
            )
            .await
            .unwrap();
            assert_eq!(inc_grep, Some(xplat_search::Incomplete::Truncated));
            assert!(found_grep.files.contains_key("short.txt"));
            assert!(!found_grep.files.contains_key("long.txt"));
        }

        // 2. Small injected result-byte budget: stops early, sets limitHit, and reports truncated.
        let mut q_many = Params::new();
        q_many.insert("q".into(), "NEEDLE_MANY".into());
        let small_result_budget = xplat_search::SearchBudget {
            max_record_bytes: 16 * 1024,
            max_result_bytes: 350,
        };
        if has_tool("rg") {
            let (found_many, inc_many) = xplat_search::run_non_linux_with_budget(
                &root,
                &q_many,
                None,
                true,
                &[],
                &[],
                small_result_budget,
                deadline,
            )
            .await
            .unwrap();
            assert!(found_many.limit, "result byte budget must set limitHit");
            assert_eq!(
                inc_many,
                Some(xplat_search::Incomplete::Truncated),
                "result byte budget exhaustion must explicitly report truncated"
            );
            assert!(found_many.total > 0 && found_many.total < 25);
        }
    }

    #[test]
    fn non_linux_search_propagates_unexpected_open_errors_and_non_success_exits_while_skipping_denied_and_missing() {
        let deadline = Instant::now() + Duration::from_secs(10);
        let budget = xplat_search::SearchBudget::default();
        let event = json!({
            "type": "match",
            "data": {
                "path": { "text": "a.txt" },
                "lines": { "text": "hello\n" },
                "line_number": 1,
                "submatches": [{ "match": { "text": "hello" }, "start": 0, "end": 5 }]
            }
        });

        // Expected skippable open errors (FORBIDDEN, NOT_FOUND, directory swap) skip cleanly.
        for err in [
            Failure(StatusCode::FORBIDDEN, "outside the project".into()),
            Failure(StatusCode::NOT_FOUND, "Not found".into()),
            Failure(StatusCode::BAD_REQUEST, "Cannot read a directory".into()),
        ] {
            let mut active = None;
            let mut found = Matches::default();
            let mut open = |_: &str| Err(Failure(err.0, err.1.clone()));
            let step = xplat_search::verify_stream_match(
                &mut active,
                &mut open,
                "a.txt",
                1,
                b"hello",
                &event,
                &mut found,
                false,
                budget,
                deadline,
            )
            .expect("expected denied/missing/dir-swap file to be skippable");
            assert_eq!(step, xplat_search::StreamStep::Continue);
            assert_eq!(found.total, 0);
        }

        // Unexpected open error (e.g. EMFILE / EIO -> 500) MUST propagate, never silently skip.
        {
            let mut active = None;
            let mut found = Matches::default();
            let mut open = |_: &str| {
                Err(Failure(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Too many open files".into(),
                ))
            };
            let err = xplat_search::verify_stream_match(
                &mut active,
                &mut open,
                "a.txt",
                1,
                b"hello",
                &event,
                &mut found,
                false,
                budget,
                deadline,
            )
            .expect_err("unexpected open failure must propagate");
            assert_eq!(err.0, StatusCode::INTERNAL_SERVER_ERROR);
        }

        // Child exit status matrix and wire strings.
        assert_eq!(xplat_search::Incomplete::Timeout.as_str(), "timeout");
        assert_eq!(xplat_search::Incomplete::Truncated.as_str(), "truncated");
        assert_eq!(xplat_search::Incomplete::Partial.as_str(), "partial");
        assert_eq!(xplat_search::check_child_exit("rg", Some(0), b"").unwrap(), None);
        assert_eq!(xplat_search::check_child_exit("rg", Some(1), b"").unwrap(), None);
        assert!(
            xplat_search::check_child_exit("rg", Some(2), b"").is_err(),
            "exit 2 with empty stderr must fail instead of returning silent complete"
        );
        assert!(
            xplat_search::check_child_exit("grep", Some(2), b"").is_err(),
            "grep exit 2 with empty stderr must fail"
        );
        assert_eq!(
            xplat_search::check_child_exit("rg", None, b"")
                .expect_err("signal termination must fail")
                .0,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert!(
            xplat_search::check_child_exit("rg", Some(2), b"rg: regex parse error").is_err(),
            "regex error must fail"
        );
        assert_eq!(
            xplat_search::check_child_exit(
                "rg",
                Some(2),
                b"rg: ./noaccess: Permission denied (os error 13)\n"
            )
            .unwrap(),
            Some(xplat_search::Incomplete::Partial),
            "permission-denied walk skip must explicitly report partial"
        );
        assert!(
            xplat_search::check_child_exit(
                "rg",
                Some(2),
                b"rg: ./noaccess: Permission denied (os error 13)\nrg: ./bad: Input/output error (os error 5)\n"
            )
            .is_err(),
            "mixed permission warning + I/O error must propagate failure"
        );
    }

    #[tokio::test]
    async fn non_linux_search_serialized_response_exposes_ui_banner_for_truncated_and_partial_even_with_zero_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ppm_home = tmp.path().join("ppm");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ppm_home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        // Only a single oversized matching line (no short matches), so total == 0.
        let long_line = format!("{}ONLY_LONG_HIT{}\n", "a".repeat(500), "b".repeat(500));
        std::fs::write(proj.join("long_only.txt"), &long_line).unwrap();

        let guard = std::sync::Arc::new(crate::protected::Protected::new(&ppm_home, &home).unwrap());
        let root = Project::open(proj.clone(), &ppm_home, "proj", guard)
            .unwrap()
            .confined();
        let deadline = Instant::now() + Duration::from_secs(10);
        let small_record_budget = xplat_search::SearchBudget {
            max_record_bytes: 256,
            max_result_bytes: 16 * 1024,
        };
        let mut q = Params::new();
        q.insert("q".into(), "ONLY_LONG_HIT".into());

        // 1. Oversized record with 0 matches on BOTH rg and grep: final serialized JSON must
        //    set `limitHit: true` (triggering React search-panel subset banner) and keep
        //    `incomplete: "truncated"`.
        if has_tool("rg") {
            let (found, inc) = xplat_search::run_non_linux_with_budget(
                &root,
                &q,
                None,
                true,
                &[],
                &[],
                small_record_budget,
                deadline,
            )
            .await
            .unwrap();
            let resp = build_search_response(found, None, inc.map(xplat_search::Incomplete::as_str));
            assert_eq!(resp["engine"], "rg");
            assert_eq!(resp["total"], 0);
            assert_eq!(resp["files"], 0);
            assert_eq!(resp["limitHit"], true, "rg oversized-only response must trigger subset banner");
            assert_eq!(resp["incomplete"], "truncated");
        }
        if has_tool("grep") {
            let grep = GrepMatcher::new(&q);
            let (found, inc) = xplat_search::run_non_linux_with_budget(
                &root,
                &q,
                Some(&grep),
                true,
                &[],
                &[],
                small_record_budget,
                deadline,
            )
            .await
            .unwrap();
            let resp =
                build_search_response(found, Some(&grep), inc.map(xplat_search::Incomplete::as_str));
            assert_eq!(resp["engine"], "grep");
            assert_eq!(resp["total"], 0);
            assert_eq!(resp["files"], 0);
            assert_eq!(resp["limitHit"], true, "grep oversized-only response must trigger subset banner");
            assert_eq!(resp["incomplete"], "truncated");
        }

        // 2. Partial exit (benign exit 2 on unreadable path) with 0 matches on BOTH rg and grep:
        //    final serialized JSON must set `limitHit: true` and `incomplete: "partial"`.
        for (engine, grep_opt) in [("rg", None), ("grep", Some(GrepMatcher::new(&q)))] {
            let inc = xplat_search::check_child_exit(
                engine,
                Some(2),
                format!("{engine}: ./noaccess: Permission denied (os error 13)\n").as_bytes(),
            )
            .unwrap();
            assert_eq!(inc, Some(xplat_search::Incomplete::Partial));
            let resp = build_search_response(
                Matches::default(),
                grep_opt.as_ref(),
                inc.map(xplat_search::Incomplete::as_str),
            );
            assert_eq!(resp["engine"], engine);
            assert_eq!(resp["total"], 0);
            assert_eq!(resp["files"], 0);
            assert_eq!(resp["limitHit"], true, "{engine} partial exit must trigger subset banner");
            assert_eq!(resp["incomplete"], "partial");
        }

        // Real rg against an unreadable directory with 0 matches (non-root Unix).
        #[cfg(unix)]
        if has_tool("rg") && rustix::process::geteuid().as_raw() != 0 {
            use std::os::unix::fs::PermissionsExt;
            let noaccess = proj.join("noaccess");
            std::fs::create_dir(&noaccess).unwrap();
            std::fs::set_permissions(&noaccess, std::fs::Permissions::from_mode(0o000)).unwrap();
            let mut q_none = Params::new();
            q_none.insert("q".into(), "NEVER_MATCHES_ANYTHING".into());
            let run_res = xplat_search::run_non_linux(&root, &q_none, None, true, &[], &[], deadline)
                .await;
            let _ = std::fs::set_permissions(&noaccess, std::fs::Permissions::from_mode(0o700));
            let (found, inc) = run_res.unwrap();
            let resp = build_search_response(found, None, inc.map(xplat_search::Incomplete::as_str));
            assert_eq!(resp["total"], 0);
            assert_eq!(resp["limitHit"], true, "real rg partial exit with 0 matches must set limitHit");
            assert_eq!(resp["incomplete"], "partial");
        }

        // Real grep against an unreadable file with 0 matches (non-root Unix).
        #[cfg(unix)]
        if has_tool("grep") && rustix::process::geteuid().as_raw() != 0 {
            use std::os::unix::fs::PermissionsExt;
            let unreadable = proj.join("unreadable.txt");
            std::fs::write(&unreadable, "SECRET\n").unwrap();
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
            let mut q_none = Params::new();
            q_none.insert("q".into(), "NEVER_MATCHES_ANYTHING".into());
            let grep = GrepMatcher::new(&q_none);
            let run_res = xplat_search::run_non_linux(
                &root,
                &q_none,
                Some(&grep),
                true,
                &[],
                &[],
                deadline,
            )
            .await;
            let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o600));
            let (found, inc) = run_res.unwrap();
            let resp =
                build_search_response(found, Some(&grep), inc.map(xplat_search::Incomplete::as_str));
            assert_eq!(resp["engine"], "grep");
            assert_eq!(resp["total"], 0);
            assert_eq!(resp["limitHit"], true, "real grep partial exit with 0 matches must set limitHit");
            assert_eq!(resp["incomplete"], "partial");
        }

        // 3. Timeout semantics remain accurate: `limitHit: false`, `incomplete: "timeout"`.
        for (engine, grep_opt) in [("rg", None), ("grep", Some(GrepMatcher::new(&q)))] {
            let resp = build_search_response(
                Matches::default(),
                grep_opt.as_ref(),
                Some(xplat_search::Incomplete::Timeout.as_str()),
            );
            assert_eq!(resp["engine"], engine);
            assert_eq!(resp["limitHit"], false, "timeout alone must not flip limitHit");
            assert_eq!(resp["incomplete"], "timeout");
        }
    }

    #[test]
    fn bom_prefix_trimmed_in_before_context_like_js_trim_start() {
        let line = "\u{feff}🌱needle\n";
        let start = "\u{feff}🌱".len();
        let end = start + "needle".len();
        let event = json!({
            "type": "match",
            "data": {
                "path": { "text": "bom.txt" },
                "lines": { "text": line },
                "line_number": 1,
                "submatches": [{ "match": { "text": "needle" }, "start": start, "end": end }]
            }
        });
        let mut found = Matches::default();
        found.collect_parsed(&event, "bom.txt", false, None);
        let m = &found.files["bom.txt"][0];
        assert_eq!(m["before"], "🌱", "leading UTF-8 BOM must be trimmed like JS trimStart()");
        assert_eq!(m["column"], 3, "UTF-16 column still counts BOM (1) + surrogate pair (2)");
        assert_eq!(m["text"], "needle");
    }
}
