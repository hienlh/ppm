//! The files a chat session's shell commands changed, for the session's review (TS
//! `session-file-baselines/shell-change-tracker.ts`, d9655127).
//!
//! A file tool names its file, so its "before" is read just ahead of the write (`capture::observe`). A shell command
//! names nothing, so each `Bash`/`PowerShell` call is bracketed with `git status` of the repositories it can reach, and
//! a file whose status or stat moved across the command is a file it changed. A file git listed before the command is
//! read before it runs; one git did not list was identical to HEAD, so it is read from the pre-command HEAD afterwards
//! through `cat-file --filters`. Every changed file also gets the command's two states in its history.
//!
//! Not seen, by design (as TS): files git ignores, files outside any repository, anything a background command writes
//! after its call returns, and a HEAD move of more than [`HEAD_MOVE_MAX_FILES`] files (a branch switch, a pull).
//!
//! When the snapshot is taken: in Bypass right after the heavy-command gate lets the call through, elsewhere once the
//! permission hook allowed it — never while its card waits. [`ShellCapture`] sits on the CLI connection and takes it
//! just before the hook's non-deny answer is written, whichever of the many answer paths writes it.
use super::capture::{self, Source};
use crate::Server;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A status that takes longer belongs to a repository too big to bracket every command with.
const GIT_TIMEOUT: Duration = Duration::from_secs(5);
/// More entries than any status worth reading; past it the repository is left alone.
const MAX_STATUS_ENTRIES: usize = 20_000;
/// Bytes of listed files read ahead of one command, across its repositories.
const PREIMAGE_BUDGET_BYTES: u64 = 32 * 1024 * 1024;
/// Repositories bracketed per command: its directory, the ones it names, the session's own.
const MAX_REPOS: usize = 6;
const MAX_SESSION_REPOS: usize = 4;
const MAX_RECORDS_PER_COMMAND: usize = 500;
const HEAD_MOVE_MAX_FILES: usize = 200;
/// A command whose end never arrived (a denied call, a dead CLI) is forgotten after this.
const PENDING_TTL: Duration = Duration::from_secs(60 * 60);
/// How long a repository that timed out or overflowed is skipped.
const SLOW_REPO_PAUSE: Duration = Duration::from_secs(10 * 60);
const BASELINE_MAX_BYTES: u64 = 5 * 1024 * 1024;
/// The tools that run a shell command (`SHELL_TOOLS_MATCHER`).
pub(crate) const SHELL_TOOLS_MATCHER: &str = "Bash|PowerShell";
/// The hook callback that ends a command's bracket (PostToolUse / PostToolUseFailure).
pub(crate) const END_CALLBACK: &str = "capture-shell";

const REPO_ENV_KEYS: [&str; 8] = [
    "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_NAMESPACE", "GIT_PREFIX",
];

/// One shell call, as the hooks name it (`shellHookCall`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Call {
    pub tool_use_id: String,
    pub cwd: Option<String>,
    pub command: Option<String>,
}

fn is_shell_tool(name: &str) -> bool {
    SHELL_TOOLS_MATCHER.split('|').any(|t| t == name)
}

/// A shell tool's hook input as the tracker needs it; None for any other tool or event.
pub(crate) fn hook_call(input: &Value) -> Option<(bool, Call)> {
    let tool_use_id = input["tool_use_id"].as_str()?;
    if !is_shell_tool(input["tool_name"].as_str().unwrap_or("")) {
        return None;
    }
    let begin = match input["hook_event_name"].as_str()? {
        "PreToolUse" => true,
        "PostToolUse" | "PostToolUseFailure" => false,
        _ => return None,
    };
    Some((begin, Call {
        tool_use_id: tool_use_id.to_owned(),
        cwd: input["cwd"].as_str().map(str::to_owned),
        command: input["tool_input"]["command"].as_str().map(str::to_owned),
    }))
}

/// One path git listed. `worktree_oid` is set when the file on disk is that index blob.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct StatusEntry {
    pub worktree_oid: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RepoStatus {
    /// HEAD's commit, or None on a branch with no commit yet.
    pub head: Option<String>,
    /// Keyed by repository-relative path, `/`-separated, as git prints it.
    pub entries: HashMap<String, StatusEntry>,
}

/// A listed file as it was before the command. `image` is None when it was not read.
struct Before {
    sig: String,
    image: Option<Source>,
}

struct RepoSnapshot {
    top: PathBuf,
    status: RepoStatus,
    before: HashMap<String, Before>,
}

struct Pending {
    session: String,
    tool_use_id: String,
    started: Instant,
    /// Milliseconds since the epoch, when the command started.
    started_at: f64,
    /// The same moment on the clock files are stamped with ([`filesystem_now`]).
    fs_started_at: f64,
    repos: Vec<RepoSnapshot>,
}

#[derive(Default)]
struct Tracker {
    pending: HashMap<(String, String), Pending>,
    /// Repositories each session has worked in, most recent first, with the order sessions were last seen in.
    session_repos: HashMap<String, (u64, Vec<PathBuf>)>,
    /// The last file-tool write of each path: which session, when (ms), and the order it was made in.
    file_tool_writes: HashMap<PathBuf, (String, f64, u64)>,
    paused: HashMap<PathBuf, Instant>,
    seq: u64,
}

static TRACKER: LazyLock<Mutex<Tracker>> = LazyLock::new(Default::default);

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64() * 1000.0
}

fn user_home() -> PathBuf {
    crate::platform::user_home_dir().unwrap_or_default()
}

/// The repository holding `path`: the nearest directory at or above it with a `.git`.
pub(crate) fn repo_top_of(path: &Path) -> Option<PathBuf> {
    let mut dir = super::super::resolve(&path.to_string_lossy());
    while !dir.exists() {
        if !dir.pop() {
            return None;
        }
    }
    loop {
        // A home directory kept in git (dotfiles) would make every status walk the whole home.
        if dir.join(".git").exists() {
            return (dir != user_home() && dir.parent().is_some()).then_some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

static WORD: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#""([^"]*)"|'([^']*)'|([^\s;&|()<>`]+)"#).unwrap());

/// The paths a command names, resolved against its directory: the targets of `cd`, `pushd` and `-C`, and every word
/// that looks like a path. A guess, only used to pick which repositories to bracket.
pub(crate) fn command_paths(command: &str, cwd: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dir_next = false;
    for m in WORD.captures_iter(command) {
        if out.len() >= 32 {
            break;
        }
        let quoted = m.get(1).is_some() || m.get(2).is_some();
        let mut word = m.get(1).or(m.get(2)).or(m.get(3)).map_or("", |w| w.as_str()).to_owned();
        if !quoted && (word == "cd" || word == "pushd" || word == "-C") {
            dir_next = true;
            continue;
        }
        let named = dir_next;
        dir_next = false;
        if !named && word.starts_with('-') {
            if let Some(eq) = word.find('=').filter(|eq| *eq > 0) {
                word = word[eq + 1..].to_owned();
            }
        }
        if word.is_empty() || word.starts_with('$') || word.starts_with('-') {
            continue;
        }
        if !named && !word.contains('/') && !word.contains('\\') && !word.starts_with('~') {
            continue;
        }
        if word == "~" || word.starts_with("~/") {
            word = format!("{}{}", user_home().to_string_lossy(), &word[1..]);
        } else if word.starts_with('~') {
            continue;
        }
        out.push(if Path::new(&word).is_absolute() {
            super::super::resolve(&word)
        } else {
            super::super::resolve(&Path::new(cwd).join(&word).to_string_lossy())
        });
    }
    out
}

/// `git status --porcelain=v2 -z --branch` output; None past [`MAX_STATUS_ENTRIES`].
pub(crate) fn parse_status(out: &[u8]) -> Option<RepoStatus> {
    let text = String::from_utf8_lossy(out);
    let records: Vec<&str> = text.split('\0').collect();
    let mut head = None;
    let mut entries = HashMap::new();
    let mut i = 0;
    while i < records.len() {
        let rec = records[i];
        if let Some(oid) = rec.strip_prefix("# branch.oid ") {
            let hex = oid.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
            head = (hex && (40..=64).contains(&oid.len())).then(|| oid.to_owned());
        } else if let Some(path) = rec.strip_prefix("? ") {
            // A nested repository is listed as a directory; its files are its own repository's.
            if !rec.ends_with('/') {
                entries.insert(path.to_owned(), StatusEntry::default());
            }
        } else if let Some(kind @ (b'1' | b'2' | b'u')) = rec.bytes().next() {
            let f: Vec<&str> = rec.split(' ').collect();
            let skip = match kind { b'1' => 8, b'2' => 9, _ => 10 };
            let path = f.get(skip..).map(|p| p.join(" ")).unwrap_or_default();
            if kind == b'2' {
                i += 1; // a rename's source path follows as a record of its own
            }
            if !f.get(2).is_some_and(|s| s.starts_with('S')) {
                let xy = f.get(1).copied().unwrap_or("").as_bytes();
                let index_oid = (kind == b'1').then(|| f.get(7).copied()).flatten();
                let on_disk = xy.get(1) == Some(&b'.') && xy.first() != Some(&b'D')
                    && index_oid.is_some_and(|o| !o.is_empty() && !o.bytes().all(|b| b == b'0'));
                entries.insert(path, StatusEntry { worktree_oid: on_disk.then(|| index_oid.unwrap().to_owned()) });
            }
        }
        if entries.len() > MAX_STATUS_ENTRIES {
            return None;
        }
        i += 1;
    }
    Some(RepoStatus { head, entries })
}

struct GitRun {
    ok: bool,
    out: Vec<u8>,
    truncated: bool,
    timed_out: bool,
}

/// One git run with stdin given as bytes, stdout capped at `max` bytes, killed after [`GIT_TIMEOUT`]. Never takes an
/// optional lock (the command being tracked may be running git itself), never downloads an LFS object.
fn git(top: &Path, args: &[&str], stdin: &[u8], max: Option<usize>) -> GitRun {
    let failed = GitRun { ok: false, out: Vec::new(), truncated: false, timed_out: false };
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(top).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    for key in REPO_ENV_KEYS {
        cmd.env_remove(key);
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0").env("GIT_TERMINAL_PROMPT", "0").env("GIT_LFS_SKIP_SMUDGE", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut child) = cmd.spawn() else { return failed };
    if let Some(mut input) = child.stdin.take() {
        let bytes = stdin.to_vec();
        // A git that already exited only makes this write fail, which nothing needs to hear about.
        std::thread::spawn(move || {
            let _ = input.write_all(&bytes);
        });
    }
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return failed;
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 64 * 1024];
        let mut truncated = false;
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if max.is_some_and(|m| buf.len() > m) {
                        truncated = true;
                        break;
                    }
                }
            }
        }
        let _ = tx.send((buf, truncated));
    });
    let (out, truncated, timed_out) = match rx.recv_timeout(GIT_TIMEOUT) {
        Ok((out, truncated)) => (out, truncated, false),
        Err(_) => (Vec::new(), false, true),
    };
    if truncated || timed_out {
        let _ = child.kill();
    }
    let status = child.wait();
    GitRun { ok: !timed_out && (truncated || status.is_ok_and(|s| s.success())), out, truncated, timed_out }
}

fn pause(top: &Path, why: &str) {
    let mut t = TRACKER.lock().unwrap();
    if !t.paused.contains_key(top) {
        log_warn!("session-baselines", "not tracking shell changes in {} for 10 min: {why}", top.display());
    }
    t.paused.insert(top.to_path_buf(), Instant::now() + SLOW_REPO_PAUSE);
}

fn is_paused(t: &mut Tracker, top: &Path) -> bool {
    match t.paused.get(top) {
        Some(until) if *until > Instant::now() => true,
        Some(_) => {
            t.paused.remove(top);
            false
        }
        None => false,
    }
}

fn read_status(top: &Path) -> Option<RepoStatus> {
    let run = git(top, &[
        "status", "--porcelain=v2", "-z", "--branch", "--no-ahead-behind",
        "--untracked-files=all", "--no-renames", "--ignore-submodules=all",
    ], b"", None);
    if run.timed_out {
        pause(top, &format!("git status took over {} s", GIT_TIMEOUT.as_secs()));
    }
    if !run.ok {
        return None;
    }
    let status = parse_status(&run.out);
    if status.is_none() {
        pause(top, &format!("git status listed over {MAX_STATUS_ENTRIES} files"));
    }
    status
}

/// A file's identity on disk, to tell whether a command wrote it; "-" when it is missing.
fn signature(path: &Path) -> String {
    let Ok(m) = std::fs::symlink_metadata(path) else { return "-".into() };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}:{}.{}:{}.{}:{}", m.mode(), m.size(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec(), m.ino())
    }
    #[cfg(not(unix))]
    {
        let ns = |t: std::io::Result<SystemTime>| t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        format!("{}:{}:{}:{}", m.file_type().is_file(), m.len(), ns(m.modified()), ns(m.created()))
    }
}

/// A file's ctime in milliseconds since the epoch (its last write on platforms without one).
fn ctime_ms(m: &std::fs::Metadata) -> f64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m.ctime() as f64 * 1000.0 + m.ctime_nsec() as f64 / 1e6
    }
    #[cfg(not(unix))]
    {
        m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
    }
}

/// Whether nothing created, wrote, renamed or chmodded the file at `path` since `since`: its ctime is older. Not its
/// birth time: a file moved into a new path (`mv`, `git mv`) keeps an older one, and is one the command created there.
fn unchanged_since(path: &Path, since: f64) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| ctime_ms(&m) < since)
}

/// "Now" as the filesystem stamps it: the ctime of a file written this moment. Linux stamps inodes from the kernel's
/// coarse clock, which runs a few ms behind the wall clock, so a file a command moves into place right away could read
/// as one that was already there. Never later than the wall clock.
fn filesystem_now() -> f64 {
    let now = now_ms();
    let Ok(marker) = tempfile::NamedTempFile::with_prefix(format!("ppm-clock-{}-", std::process::id())) else { return now };
    marker.as_file().metadata().map_or(now, |m| now.min(ctime_ms(&m)))
}

/// A path the session review never copies: PPM's own folder and every guarded credential file.
pub(super) fn credential(server: &Server, path: &Path) -> bool {
    path.starts_with(&*server.home)
        || std::fs::canonicalize(path).is_ok_and(|real| real.starts_with(&*server.home))
        || std::fs::metadata(path).is_ok_and(|m| server.protected.refuses(&m).unwrap_or(true))
}

/// A listed file before the command: its signature, and its bytes while the budget lasts.
fn read_before(path: &Path, budget: &Mutex<u64>) -> Before {
    let sig = signature(path);
    let m = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
            return Before { sig, image: Some(Source::Absent) };
        }
        Err(_) => return Before { sig, image: None },
    };
    // git keeps a symlink's target, not a file's content: nothing to show as a before.
    if !m.is_file() {
        return Before { sig, image: None };
    }
    if m.len() > BASELINE_MAX_BYTES {
        return Before { sig, image: Some(Source::TooLarge) };
    }
    {
        let mut left = budget.lock().unwrap();
        if m.len() > *left {
            return Before { sig, image: None };
        }
        *left -= m.len();
    }
    match std::fs::read(path) {
        Ok(bytes) => Before { sig, image: Some(Source::Bytes(bytes)) },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Before { sig, image: Some(Source::Absent) },
        Err(_) => Before { sig, image: None },
    }
}

fn remember_repo(t: &mut Tracker, session: &str, top: &Path) {
    t.seq += 1;
    let seq = t.seq;
    let entry = t.session_repos.entry(session.to_owned()).or_default();
    entry.1.retain(|r| r != top);
    entry.1.insert(0, top.to_path_buf());
    entry.1.truncate(MAX_SESSION_REPOS);
    entry.0 = seq;
    if t.session_repos.len() > 256 {
        if let Some(oldest) = t.session_repos.iter().min_by_key(|(_, (s, _))| *s).map(|(k, _)| k.clone()) {
            t.session_repos.remove(&oldest);
        }
    }
}

/// A file tool of `session` is writing `path` (`noteFileToolWrite`). Its repository is one the session's later
/// commands are bracketed in, and a command of another session running meanwhile does not take the file.
pub(crate) fn note_file_tool_write(session: &str, path: &Path) {
    let abs = super::super::resolve(&path.to_string_lossy());
    let top = repo_top_of(&abs);
    let mut t = TRACKER.lock().unwrap();
    t.seq += 1;
    let seq = t.seq;
    t.file_tool_writes.insert(abs, (session.to_owned(), now_ms(), seq));
    if t.file_tool_writes.len() > 5000 {
        if let Some(oldest) = t.file_tool_writes.iter().min_by_key(|(_, (_, _, s))| *s).map(|(k, _)| k.clone()) {
            t.file_tool_writes.remove(&oldest);
        }
    }
    if let Some(top) = top {
        remember_repo(&mut t, session, &top);
    }
}

fn candidate_repos(session: &str, cwd: Option<&str>, command: Option<&str>) -> Vec<PathBuf> {
    let cwd_top = cwd.and_then(|c| repo_top_of(Path::new(c)));
    let mut named = Vec::new();
    if let (Some(cwd), Some(command)) = (cwd, command) {
        named = command_paths(command, cwd).iter().filter_map(|p| repo_top_of(p)).collect();
    }
    let mut t = TRACKER.lock().unwrap();
    let mut tops: Vec<PathBuf> = Vec::new();
    let remembered = t.session_repos.get(session).map(|(_, r)| r.clone()).unwrap_or_default();
    for top in cwd_top.iter().chain(named.iter()).chain(remembered.iter()) {
        if !tops.contains(top) && !is_paused(&mut t, top) {
            tops.push(top.clone());
        }
    }
    if let Some(top) = &cwd_top {
        remember_repo(&mut t, session, top);
    }
    tops.truncate(MAX_REPOS);
    tops
}

fn snapshot_repo(server: &Server, top: &Path, budget: &Mutex<u64>) -> Option<RepoSnapshot> {
    let status = read_status(top)?;
    let mut before = HashMap::new();
    for rel in status.entries.keys() {
        let abs = top.join(rel);
        // Read even when the session already kept a "before": the command's own goes in the history.
        if credential(server, &abs) {
            continue;
        }
        before.insert(rel.clone(), read_before(&abs, budget));
    }
    Some(RepoSnapshot { top: top.to_path_buf(), status, before })
}

/// Before a shell command runs: the status of every repository it can reach (`beginShellCommand`). Never fails.
pub(crate) fn begin(server: &Server, session: &str, call: &Call) {
    if !super::valid(session) || call.tool_use_id.is_empty() {
        return;
    }
    let started = Instant::now();
    let started_at = now_ms();
    TRACKER.lock().unwrap().pending.retain(|_, job| started.duration_since(job.started) <= PENDING_TTL);
    let fs_started_at = filesystem_now();
    let budget = Mutex::new(PREIMAGE_BUDGET_BYTES);
    let tops = candidate_repos(session, call.cwd.as_deref(), call.command.as_deref());
    // All repositories at once, as TS's `Promise.all`: one slow status costs its own 5 s, not the sum.
    let repos: Vec<RepoSnapshot> = std::thread::scope(|scope| {
        let runs: Vec<_> = tops.iter().map(|top| scope.spawn(|| snapshot_repo(server, top, &budget))).collect();
        runs.into_iter().filter_map(|run| run.join().ok().flatten()).collect()
    });
    if !repos.is_empty() {
        TRACKER.lock().unwrap().pending.insert((session.to_owned(), call.tool_use_id.clone()), Pending {
            session: session.to_owned(),
            tool_use_id: call.tool_use_id.clone(),
            started,
            started_at,
            fs_started_at,
            repos,
        });
    }
}

/// Paths that differ between two commits, or None when there are too many to be the command's.
fn changed_between(top: &Path, from: &str, to: &str) -> Option<Vec<String>> {
    let run = git(top, &["diff", "--name-only", "-z", "--no-renames", "--ignore-submodules=all", from, to], b"", Some(1024 * 1024));
    if !run.ok || run.truncated {
        return None;
    }
    let paths: Vec<String> = String::from_utf8_lossy(&run.out).split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect();
    (paths.len() <= HEAD_MOVE_MAX_FILES).then_some(paths)
}

/// Each path's blob in `head`: Some(blob), None when the commit has no such file, absent from the map if unknown.
fn blobs_at(top: &Path, head: &str, rels: &[String]) -> HashMap<String, Option<(String, u64)>> {
    let mut out = HashMap::new();
    // One `<commit>:<path>` per line: a path with a newline in it cannot be asked for.
    let asked: Vec<&String> = rels.iter().filter(|r| !r.contains('\n')).collect();
    if asked.is_empty() {
        return out;
    }
    let stdin: String = asked.iter().map(|r| format!("{head}:{r}\n")).collect();
    let run = git(top, &["cat-file", "--batch-check"], stdin.as_bytes(), None);
    if !run.ok {
        return out;
    }
    let text = String::from_utf8_lossy(&run.out);
    let lines: Vec<&str> = text.split('\n').collect();
    for (i, rel) in asked.iter().enumerate() {
        let line = lines.get(i).copied().unwrap_or("");
        let parts: Vec<&str> = line.split(' ').collect();
        let oid_ok = |o: &str| (40..=64).contains(&o.len()) && o.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if parts.len() == 3 && oid_ok(parts[0]) && parts[2].bytes().all(|b| b.is_ascii_digit()) && !parts[2].is_empty() {
            if parts[1] == "blob" {
                out.insert((*rel).clone(), Some((parts[0].to_owned(), parts[2].parse().unwrap_or(0))));
            }
        } else if line.ends_with(" missing") {
            out.insert((*rel).clone(), None);
        }
    }
    out
}

fn settle_repo(server: &Server, job: &Pending, repo: &RepoSnapshot, after: Option<RepoStatus>, room: usize) -> Vec<PathBuf> {
    let Some(after) = after else { return Vec::new() };
    let writes: HashMap<PathBuf, (String, f64)> = {
        let t = TRACKER.lock().unwrap();
        t.file_tool_writes.iter().map(|(k, (s, at, _))| (k.clone(), (s.clone(), *at))).collect()
    };
    // Written by another session's file tool while the command ran: that change is not this one's.
    let foreign = |abs: &Path| writes.get(abs).is_some_and(|(s, at)| *s != job.session && *at >= job.started_at);
    let abs_of = |rel: &str| super::super::resolve(&repo.top.join(rel).to_string_lossy());
    // Each file the command changed (in the order found), and what it held before where that is known.
    let mut changed: Vec<(PathBuf, Option<Source>)> = Vec::new();
    // Clean before the command, so identical to HEAD then.
    let mut clean: Vec<String> = Vec::new();

    let mut seen = HashSet::new();
    let mut rels: Vec<&String> = repo.status.entries.keys().chain(after.entries.keys()).filter(|r| seen.insert(*r)).collect();
    rels.sort();
    for rel in rels {
        if changed.len() >= room {
            break;
        }
        let abs = abs_of(rel);
        if foreign(&abs) {
            continue;
        }
        if !repo.status.entries.contains_key(rel) {
            clean.push(rel.clone());
            continue;
        }
        let Some(was) = repo.before.get(rel) else { continue };
        if signature(&abs) == was.sig {
            continue;
        }
        changed.push((abs, was.image.clone()));
    }

    if let (Some(head), Some(after_head)) = (&repo.status.head, &after.head) {
        if head != after_head {
            for rel in changed_between(&repo.top, head, after_head).unwrap_or_default() {
                if !repo.status.entries.contains_key(&rel) && !after.entries.contains_key(&rel) && !foreign(&abs_of(&rel)) {
                    clean.push(rel);
                }
            }
        }
    }
    if !clean.is_empty() {
        let blobs: HashMap<String, Option<(String, u64)>> = match &repo.status.head {
            Some(head) => blobs_at(&repo.top, head, &clean),
            None => clean.iter().map(|r| (r.clone(), None)).collect(),
        };
        for rel in &clean {
            if changed.len() >= room {
                break;
            }
            let Some(blob) = blobs.get(rel) else { continue };
            // Only the index moved (`git rm --cached`, `git reset --soft`): the file still holds HEAD's blob.
            if let Some((oid, _)) = blob {
                if after.entries.get(rel).and_then(|e| e.worktree_oid.as_deref()) == Some(oid.as_str()) {
                    continue;
                }
            }
            let source = match blob {
                Some((_, size)) if *size > BASELINE_MAX_BYTES => Source::TooLarge,
                Some((oid, _)) => {
                    let path_arg = format!("--path={rel}");
                    let run = git(&repo.top, &["cat-file", "--filters", &path_arg, oid], b"", Some(BASELINE_MAX_BYTES as usize));
                    if !run.ok {
                        continue;
                    }
                    if run.truncated { Source::TooLarge } else { Source::Bytes(run.out) }
                }
                None => {
                    // Not listed, not in HEAD, and untouched by the command: git ignored it until the command rewrote a
                    // `.gitignore` or ran `git add -f`. Kept as created, a Revert would delete it.
                    if unchanged_since(&repo.top.join(rel), job.fs_started_at) {
                        continue;
                    }
                    Source::Absent
                }
            };
            changed.push((abs_of(rel), Some(source)));
        }
    }

    // The first "before" of a file is the session's; every command's two states go in its history.
    let mut recorded = Vec::new();
    for (abs, source) in changed {
        if credential(server, &abs) {
            continue;
        }
        let path = abs.to_string_lossy();
        if let Some(source) = &source {
            if !capture::has_baseline(&server.home, &job.session, &path)
                && capture::record_baseline(&server.home, &job.session, &path, source)
            {
                recorded.push(abs.clone());
            }
            capture::observe_state(server, &job.session, &path, &job.tool_use_id, true, Some(source));
        }
        capture::observe_state(server, &job.session, &path, &job.tool_use_id, false, None);
    }
    recorded
}

/// After a shell command ends, however it ended (`endShellCommand`): keep a "before" for each file it changed that the
/// session had none for, and the command's two states of every file it changed in that file's history. Returns the
/// files given a "before". Never fails.
pub(crate) fn end(server: &Server, session: &str, tool_use_id: &str) -> Vec<PathBuf> {
    let Some(job) = TRACKER.lock().unwrap().pending.remove(&(session.to_owned(), tool_use_id.to_owned())) else { return Vec::new() };
    // The statuses after the command at once (they are what can take 5 s each); then each repository in turn, as TS
    // does, so the records cap is shared in order.
    let afters: Vec<Option<RepoStatus>> = std::thread::scope(|scope| {
        let runs: Vec<_> = job.repos.iter().map(|repo| scope.spawn(|| read_status(&repo.top))).collect();
        runs.into_iter().map(|run| run.join().ok().flatten()).collect()
    });
    let mut recorded = Vec::new();
    for (repo, after) in job.repos.iter().zip(afters) {
        recorded.extend(settle_repo(server, &job, repo, after, MAX_RECORDS_PER_COMMAND.saturating_sub(recorded.len())));
    }
    recorded
}

/// The tracker as it rides a chat's CLI connection: it learns each shell call's PreToolUse request when the CLI asks,
/// and takes the call's snapshot just before PPM's answer is written, unless that answer denies the call. Every answer
/// path (Bypass's heavy-command gate; elsewhere the permission hook's many allow paths, a card answered later, Smart's
/// async half) ends in that one write, so none of them has to remember to take it. A file tool's write is noted for
/// the session's later brackets the same way (`noteFileToolWrite`): only once the call is let through, as TS's
/// `thenCapture` does outside Bypass.
pub(crate) struct ShellCapture {
    server: Server,
    session: String,
    /// The CLI is in Bypass right now (read per frame: a chat's mode changes while its CLI runs). In Bypass the heavy gate
    /// and the file-write hook let a call through; elsewhere the permission hook does, and the others answer `{}`.
    bypass: std::sync::Arc<std::sync::atomic::AtomicBool>,
    asked: Mutex<HashMap<String, Asked>>,
}

enum Asked {
    Shell(Call),
    File(PathBuf),
}

/// The file a file tool's hook input names (`fileWriteTarget`), resolved against the call's directory.
fn file_target(input: &Value) -> Option<PathBuf> {
    let key = match input["tool_name"].as_str()? {
        "Write" | "Edit" | "MultiEdit" => "file_path",
        "NotebookEdit" => "notebook_path",
        _ => return None,
    };
    let raw = input["tool_input"][key].as_str().filter(|s| !s.is_empty())?;
    Some(match input["cwd"].as_str() {
        Some(cwd) if !Path::new(raw).is_absolute() => Path::new(cwd).join(raw),
        _ => PathBuf::from(raw),
    })
}

/// The hooks whose PreToolUse request lets a shell call and a file tool's call run: in Bypass the heavy gate and the
/// file-write hook, elsewhere the permission hook for both. The others answer `{}` and are not remembered.
fn hook_names(bypass: bool) -> (&'static str, &'static str) {
    if bypass { ("heavy-gate", "capture-write") } else { ("approve-write", "approve-write") }
}

impl ShellCapture {
    pub(crate) fn new(server: Server, session: String, bypass: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self { server, session, bypass, asked: Mutex::default() }
    }

    /// A frame the CLI wrote: the PreToolUse request of the hook that lets a call run is remembered by request id —
    /// a shell call's (`heavy-gate` in Bypass, `approve-write` elsewhere) and a file tool's (`capture-write` in
    /// Bypass, `approve-write` elsewhere).
    pub(crate) fn saw(&self, frame: &Value) {
        if frame["type"] != "control_request" || frame["request"]["subtype"] != "hook_callback" {
            return;
        }
        let input = &frame["request"]["input"];
        if input["hook_event_name"] != "PreToolUse" {
            return;
        }
        let Some(id) = frame["request_id"].as_str() else { return };
        let (shell_hook, file_hook) = hook_names(self.bypass.load(std::sync::atomic::Ordering::SeqCst));
        let callback = frame["request"]["callback_id"].as_str().unwrap_or("");
        let asked = if callback == shell_hook {
            hook_call(input).map(|(_, call)| Asked::Shell(call))
        } else {
            None
        };
        let Some(asked) = asked.or_else(|| (callback == file_hook).then(|| file_target(input)).flatten().map(Asked::File)) else { return };
        let mut map = self.asked.lock().unwrap();
        if map.len() > 256 {
            map.clear();
        }
        map.insert(id.to_owned(), asked);
    }

    /// A frame PPM is about to write: when it is the answer that lets a remembered call run, the shell call's snapshot
    /// to take first (a file tool's write is noted at once).
    pub(crate) fn before_send(&self, frame: &Value) -> Option<impl std::future::Future<Output = ()> + Send + 'static> {
        if frame["type"] != "control_response" {
            return None;
        }
        let asked = self.asked.lock().unwrap().remove(frame["response"]["request_id"].as_str()?)?;
        let response = &frame["response"];
        if response["subtype"] != "success" || response["response"]["hookSpecificOutput"]["permissionDecision"] == "deny" {
            return None;
        }
        let call = match asked {
            Asked::Shell(call) => call,
            Asked::File(path) => {
                note_file_tool_write(&self.session, &path);
                return None;
            }
        };
        let (server, session) = (self.server.clone(), self.session.clone());
        Some(async move {
            let _ = tokio::task::spawn_blocking(move || begin(&server, &session, &call)).await;
        })
    }
}

/// The `capture-shell` hook: the end of a shell call's bracket. Never fails.
pub(crate) async fn observe_end(server: &Server, session: &str, input: &Value) {
    let Some((false, call)) = hook_call(input) else { return };
    let (server, session) = (server.clone(), session.to_owned());
    let _ = tokio::task::spawn_blocking(move || end(&server, &session, &call.tool_use_id)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_v2() {
        let oid = "a".repeat(40);
        let out = format!(
            "# branch.oid {oid}\0# branch.head main\01 .M N... 100644 100644 100644 {oid} {oid} a b.txt\0\
             1 M. N... 100644 100644 100644 {oid} {oid} staged.txt\0? new.txt\0? nested/\0\
             2 R. N... 100644 100644 100644 {oid} {oid} R100 to.txt\0from.txt\0\
             1 .M S.M. 160000 160000 160000 {oid} {oid} sub\0"
        );
        let s = parse_status(out.as_bytes()).unwrap();
        assert_eq!(s.head.as_deref(), Some(oid.as_str()));
        let mut keys: Vec<&String> = s.entries.keys().collect();
        keys.sort();
        assert_eq!(keys, ["a b.txt", "new.txt", "staged.txt", "to.txt"]);
        assert_eq!(s.entries["staged.txt"].worktree_oid.as_deref(), Some(oid.as_str()));
        assert_eq!(s.entries["a b.txt"].worktree_oid, None);
        assert_eq!(parse_status(b"# branch.oid (initial)\0").unwrap().head, None);
    }

    #[test]
    fn names_the_paths_a_command_reaches() {
        let got = command_paths("cd ../other && sed -i s/a/b/ src/x.ts --out=dist/y \"q d/z\" $HOME/w plain -C there", "/r/p");
        // `s/a/b/` holds a slash, so it is a path to TS too (d9655127 answers the same list).
        let want: Vec<PathBuf> = ["/r/other", "/r/p/s/a/b", "/r/p/src/x.ts", "/r/p/dist/y", "/r/p/q d/z", "/r/p/there"].iter().map(PathBuf::from).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn the_hook_that_lets_a_call_run_follows_the_mode_the_cli_is_in_now() {
        assert_eq!(hook_names(true), ("heavy-gate", "capture-write"));
        assert_eq!(hook_names(false), ("approve-write", "approve-write"));
    }

    #[tokio::test]
    async fn a_mode_change_between_two_calls_changes_which_hook_is_remembered() {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let dir = tempfile::tempdir().unwrap();
        let capture = ShellCapture::new(crate::test_server(dir.path()), "s1".into(), flag.clone());
        let frame = |callback: &str, id: &str| {
            serde_json::json!({
                "type":"control_request","request_id":id,
                "request":{"subtype":"hook_callback","callback_id":callback,"input":{
                    "hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":id,"cwd":"/r","tool_input":{"command":"ls"}}}})
        };
        // Ask mode: only the permission hook's request is remembered.
        capture.saw(&frame("heavy-gate", "a1"));
        capture.saw(&frame("approve-write", "a2"));
        assert!(capture.asked.lock().unwrap().contains_key("a2"));
        assert!(!capture.asked.lock().unwrap().contains_key("a1"));
        // The same CLI switched to Bypass: now the heavy gate's request is the one that lets the call run.
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        capture.saw(&frame("approve-write", "b1"));
        capture.saw(&frame("heavy-gate", "b2"));
        assert!(capture.asked.lock().unwrap().contains_key("b2"));
        assert!(!capture.asked.lock().unwrap().contains_key("b1"));
    }

    #[test]
    fn hook_call_reads_only_shell_tools() {
        let input = serde_json::json!({"tool_use_id":"t","tool_name":"Bash","hook_event_name":"PostToolUseFailure","cwd":"/r","tool_input":{"command":"ls"}});
        assert_eq!(hook_call(&input), Some((false, Call { tool_use_id: "t".into(), cwd: Some("/r".into()), command: Some("ls".into()) })));
        let edit = serde_json::json!({"tool_use_id":"t","tool_name":"Edit","hook_event_name":"PreToolUse"});
        assert_eq!(hook_call(&edit), None);
    }
}
