//! Folder and file paths in Telegram messages (Assistant answers, manager cards, card reply
//! follow-ups) turned into links that open PPM's file browser (`/files?path=…`).
//!
//! Reference (pin `b22b8718`):
//! - `src/web/lib/source-location.ts` (`splitSourceLocation`)
//! - `src/web/lib/local-path-detect.ts` (`looksLikeLocalPath`, `inlineCodePath`, `findPathsInText`)
//! - `src/services/telegram/telegram-path-link-cache.ts` (`pathLinkCache`, `telegramPathLink`)
//! - `src/services/telegram/telegram-path-links.ts` (`telegramPathCandidates`, `primeTelegramPathLinks`)
//! - `src/services/file-browser-target.ts` (`resolveFileBrowserTarget`, `fileBrowserScope`)
//!
//! `markdown_to_telegram_html` stays synchronous and never touches the disk: callers invoke
//! [`prime_telegram_path_links`] before formatting, which verifies each absolute path under the
//! same rules as `ui_open_file_browser` (single-open handle verification via `open_nonblock` +
//! `fd_real_path`, rejecting missing paths, non-files/non-dirs, network mounts, PPM private
//! folders, protected files, and Assistant credential stores) and caches the result for 5 minutes.
use crate::{
    api,
    assistant::{
        private_paths::{is_private_path, resolve as resolve_lexical, Places},
        tab_target::Rules as TabRules,
    },
    notifications::{self, format::encode_component},
    Server,
};
use regex::Regex;
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

/// How long a primed path decision stays valid in the synchronous formatter cache.
pub const PATH_LINK_TTL_MS: i64 = 5 * 60_000;
const MAX_CACHE_ENTRIES: usize = 500;
const MAX_PATHS_PER_MESSAGE: usize = 40;
/// Whole-message priming budget: past it the sender proceeds with whatever was cached so far.
const PRIME_BUDGET_MS: u64 = 2_000;
/// Per-path disk check deadline so a sleeping/dead mount cannot stall a sender.
const DISK_DEADLINE_MS: u64 = 1_500;
const MAX_PATH_CHARS: usize = 1024;
const MAX_FILE_BROWSER_PATH_CHARS: usize = 4096;
const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLine {
    pub start: u64,
    pub end: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedPath {
    /// Byte start/end inside the scanned prose slice (including any `:line` / `#L` suffix).
    pub start: usize,
    pub end: usize,
    /// The path itself without a `:line` / `#L` suffix.
    pub path: String,
    pub line: Option<SourceLine>,
}

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

// `source-location.ts`: `:120`, `:120:5`, `:120-140`, `#L120`, `#L120-L140`.
static SOURCE_LOCATION_RE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(.*?)(?::(\d+)(?::\d+|-(\d+))?|#L(\d+)(?:-L?(\d+))?)$"));

// `local-path-detect.ts`
static FORBIDDEN: LazyLock<Regex> = LazyLock::new(|| re(r#"["<>|*?{}\[\]`]"#));
static LEADING_STRIP: LazyLock<Regex> = LazyLock::new(|| re(r#"^[("'«“‘]+"#));
static TRAILING_STRIP: LazyLock<Regex> = LazyLock::new(|| re(r#"[)"'.,;:!?»”’]+$"#));
static WINDOWS_ABS: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z]:[\\/]"));
static HOME_REL: LazyLock<Regex> = LazyLock::new(|| re(r"^~[\\/]"));
static SEGMENT: LazyLock<Regex> = LazyLock::new(|| re(r"^[\p{L}\p{N}_.@+\-~() ,]+$"));
static EXTENSION: LazyLock<Regex> = LazyLock::new(|| re(r"\.[A-Za-z0-9]{1,10}$"));
static NUMERIC: LazyLock<Regex> = LazyLock::new(|| re(r"^[\d.,:-]+$"));
static URL_SCHEME: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^[a-z][a-z\d+.-]*://"));
static WWW_PREFIX: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^www\."));
static CODE_SPAN: LazyLock<Regex> = LazyLock::new(|| re(r"`([^`\n]+)`"));
static NON_WS: LazyLock<Regex> = LazyLock::new(|| re(r"\S+"));

/// Exact port of `source-location.ts::splitSourceLocation`.
pub fn split_source_location(text: &str) -> Option<(String, Option<SourceLine>)> {
    let Some(cap) = SOURCE_LOCATION_RE.captures(text) else {
        return Some((text.to_owned(), None));
    };
    let head = cap.get(1)?.as_str();
    let start_str = cap.get(2).or_else(|| cap.get(4))?.as_str();
    let start = start_str.parse::<u64>().ok()?;
    if start < 1 || start > MAX_SAFE_INT {
        return None;
    }
    if let Some(end_m) = cap.get(3).or_else(|| cap.get(5)) {
        let end = end_m.as_str().parse::<u64>().ok()?;
        if end > MAX_SAFE_INT || end < start {
            return None;
        }
        return Some((head.to_owned(), Some(SourceLine { start, end: Some(end) })));
    }
    Some((head.to_owned(), Some(SourceLine { start, end: None })))
}

fn split_line(token: &str) -> Option<(String, Option<SourceLine>)> {
    let (path, line) = split_source_location(token)?;
    if path.is_empty() {
        return None;
    }
    Some((path, line))
}

fn segments_of(path: &str) -> Vec<&str> {
    path.split(['/', '\\']).filter(|s| !s.is_empty()).collect()
}

fn plausible_names(names: &[&str]) -> bool {
    !names.is_empty()
        && names.iter().all(|n| *n == "." || *n == ".." || SEGMENT.is_match(n))
        && !names.iter().all(|n| NUMERIC.is_match(n))
}

/// Exact port of `local-path-detect.ts::looksLikeLocalPath`.
pub fn looks_like_local_path(path: &str, quoted: bool) -> bool {
    if path.is_empty()
        || path.encode_utf16().count() > MAX_PATH_CHARS
        || path.chars().any(|c| (c as u32) <= 0x1f)
    {
        return false;
    }
    if URL_SCHEME.is_match(path)
        || WWW_PREFIX.is_match(path)
        || path.starts_with("//")
        || path.starts_with(r"\\")
    {
        return false;
    }
    if FORBIDDEN.is_match(path) {
        return false;
    }
    if !quoted && path.chars().any(char::is_whitespace) {
        return false;
    }

    if WINDOWS_ABS.is_match(path) {
        let names = segments_of(&path[3..]);
        return if names.is_empty() { quoted } else { plausible_names(&names) };
    }
    if HOME_REL.is_match(path) {
        return plausible_names(&segments_of(&path[2..]));
    }
    if path.starts_with('/') {
        let names = segments_of(path);
        if !plausible_names(&names) {
            return false;
        }
        return names.len() >= 2 || EXTENSION.is_match(names[0]) || quoted;
    }
    if !path.contains('/') && !path.contains('\\') {
        return false;
    }
    let names = segments_of(path);
    let trailing_sep = path.ends_with('/') || path.ends_with('\\');
    if names.len() < 2 && !(names.len() == 1 && trailing_sep) {
        return false;
    }
    if !plausible_names(&names) {
        return false;
    }
    if quoted {
        return true;
    }
    let separators = path.bytes().filter(|b| *b == b'/' || *b == b'\\').count();
    EXTENSION.is_match(names[names.len() - 1]) || trailing_sep || separators >= 2
}

/// Exact port of `local-path-detect.ts::inlineCodePath`.
pub fn inline_code_path(text: &str) -> Option<(String, Option<SourceLine>)> {
    let raw = text.trim();
    if raw.is_empty() || (!raw.contains('/') && !raw.contains('\\')) {
        return None;
    }
    let (path, line) = split_line(raw)?;
    if !looks_like_local_path(&path, true) {
        return None;
    }
    Some((path, line))
}

/// Exact port of `local-path-detect.ts::findPathsInText`.
pub fn find_paths_in_text(text: &str) -> Vec<DetectedPath> {
    let mut found = Vec::new();
    if !text.contains('/') && !text.contains('\\') {
        return found;
    }
    for m in NON_WS.find_iter(text) {
        let word = m.as_str();
        if (!word.contains('/') && !word.contains('\\')) || word.contains("://") {
            continue;
        }
        let lead = LEADING_STRIP.find(word).map_or(0, |l| l.end());
        let after_lead = &word[lead..];
        let trail_len = TRAILING_STRIP.find(after_lead).map_or(0, |t| t.len());
        let token = &after_lead[..after_lead.len() - trail_len];
        if token.is_empty() {
            continue;
        }
        let Some((path, line)) = split_line(token) else {
            continue;
        };
        if !looks_like_local_path(&path, false) {
            continue;
        }
        let start = m.start() + lead;
        found.push(DetectedPath {
            start,
            end: start + token.len(),
            path,
            line,
        });
    }
    found
}

/// Whether `p` is an absolute path (`C:\…`, `~/…`, `/…`), matching `telegram-path-links.ts`.
pub fn is_absolute_path(p: &str) -> bool {
    WINDOWS_ABS.is_match(p) || HOME_REL.is_match(p) || p.starts_with('/')
}

/// The absolute paths `md` names, in inline code and prose, preserving first-seen order, capped at 40.
pub fn telegram_path_candidates(md: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push = |p: String| {
        if out.len() < MAX_PATHS_PER_MESSAGE && seen.insert(p.clone()) {
            out.push(p);
        }
    };
    for cap in CODE_SPAN.captures_iter(md) {
        if let Some((path, _)) = inline_code_path(&cap[1]) {
            if is_absolute_path(&path) {
                push(path);
            }
        }
    }
    let stripped = CODE_SPAN.replace_all(md, " ");
    for hit in find_paths_in_text(&stripped) {
        if is_absolute_path(&hit.path) {
            push(hit.path);
        }
    }
    out
}

/// `/files?path=<encodeURIComponent(path)>` on `base`, matching `shared/file-browser-target.ts`.
pub fn file_browser_link(base: &str, path: &str) -> String {
    format!("{}/files?path={}", base.trim_end_matches('/'), encode_component(path))
}

// ---- bounded synchronous cache (telegram-path-link-cache.ts) ----

#[derive(Clone, Debug)]
struct CacheEntry {
    path: String,
    link: Option<String>,
    at_ms: i64,
}

#[derive(Default)]
struct Cache {
    entries: VecDeque<CacheEntry>,
}

impl Cache {
    fn get_fresh(&self, path: &str, now_ms: i64) -> Option<Option<String>> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.path == path)
            .filter(|e| now_ms - e.at_ms < PATH_LINK_TTL_MS)
            .map(|e| e.link.clone())
    }

    fn set(&mut self, path: String, link: Option<String>, at_ms: i64) {
        if let Some(idx) = self.entries.iter().position(|e| e.path == path) {
            self.entries.remove(idx);
        }
        self.entries.push_back(CacheEntry { path, link, at_ms });
        while self.entries.len() > MAX_CACHE_ENTRIES {
            self.entries.pop_front();
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

/// The `/files?path=` link for a path that was primed and allowed, or `None`.
/// Synchronous and disk-free, called by `markdown_to_telegram_html`.
pub fn telegram_path_link(path: &str) -> Option<String> {
    let now = notifications::now_ms();
    CACHE.lock().unwrap().get_fresh(path, now).flatten()
}

fn cache_is_fresh(path: &str, now_ms: i64) -> bool {
    CACHE.lock().unwrap().get_fresh(path, now_ms).is_some()
}

pub fn cache_set(path: String, link: Option<String>, at_ms: i64) {
    CACHE.lock().unwrap().set(path, link, at_ms);
}

// ---- server disk rules & async priming (telegram-path-links.ts + file-browser-target.ts) ----

/// PPM's origin as Telegram links name it: public tunnel / Tailscale Service when active, else localhost.
pub async fn link_base(s: &Server) -> Option<String> {
    let raw = notifications::public_base_url(s)
        .await
        .filter(|b| !b.trim().is_empty())
        .unwrap_or_else(|| format!("http://localhost:{}", notifications::port()));
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let origin = parsed.origin().ascii_serialization();
    (origin != "null").then_some(origin)
}

fn under_network_root(p: &Path) -> bool {
    #[cfg(windows)]
    {
        let _ = p;
        false
    }
    #[cfg(not(windows))]
    {
        p == Path::new("/net")
            || p.starts_with("/net")
            || p == Path::new("/Network")
            || p.starts_with("/Network")
    }
}

fn is_unc(raw: &str) -> bool {
    raw.starts_with(r"\\") || raw.starts_with("//")
}

/// Expands `~` / `~/` / `~\` against `user_home` and folds `.` / `..` lexically.
fn resolve_candidate(raw: &str, user_home: &Path) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.encode_utf16().count() > MAX_FILE_BROWSER_PATH_CHARS
        || raw.contains('\0')
        || is_unc(raw)
    {
        return None;
    }
    if raw == "~" {
        return Some(resolve_lexical(user_home));
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return Some(resolve_lexical(&user_home.join(rest)));
    }
    if Path::new(raw).is_absolute() || WINDOWS_ABS.is_match(raw) {
        return Some(resolve_lexical(Path::new(raw)));
    }
    None
}

struct CheckScope {
    user_home: PathBuf,
    places: Places,
    project_roots: Vec<PathBuf>,
    tab_rules: TabRules,
    dot_ppm: Vec<PathBuf>,
    protected: Arc<crate::protected::Protected>,
}

impl CheckScope {
    fn with_home(s: &Server, project_roots: Vec<PathBuf>, user_home: PathBuf, places: Places) -> Self {
        let tab_rules = TabRules::new(&s.home, &user_home, Some(s.protected.clone()));
        let mut dot_ppm = vec![user_home.join(".ppm")];
        if let Ok(real) = std::fs::canonicalize(&dot_ppm[0]) {
            let clean = crate::platform::strip_windows_verbatim_path(&real);
            if clean != dot_ppm[0] {
                dot_ppm.push(clean);
            }
        }
        Self {
            user_home,
            places,
            project_roots,
            tab_rules,
            dot_ppm,
            protected: s.protected.clone(),
        }
    }

    fn is_refused(&self, absolute: &Path, target: &Path) -> bool {
        let target = crate::platform::strip_windows_verbatim_path(target);
        if is_unc(&target.to_string_lossy()) || under_network_root(&target) {
            return true;
        }
        if self.tab_rules.refusal(absolute, &target).is_some() {
            return true;
        }
        if self
            .dot_ppm
            .iter()
            .any(|p| crate::storage::platform_win::path_starts_with(&target, p))
        {
            return true;
        }
        is_private_path(&target, &self.places, &self.project_roots)
    }

    /// Single-open handle verification matching `resolveFileBrowserTarget` (`file-browser-target.ts`):
    /// refuses private paths before touching the disk, then opens once and checks `fd_real_path`,
    /// file/dir type, `Protected::refuses_file`, and (for files) the real parent directory.
    fn allows(&self, raw: &str) -> bool {
        let Some(absolute) = resolve_candidate(raw, &self.user_home) else {
            return false;
        };
        if self.is_refused(&absolute, &absolute) {
            return false;
        }
        let handle = match crate::platform::open_nonblock(&absolute, true, false) {
            Ok(f) => f,
            Err(e) => {
                #[cfg(windows)]
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    match crate::platform::open_dir_readonly(&absolute) {
                        Ok(d) => d,
                        Err(_) => return false,
                    }
                } else {
                    return false;
                }
                #[cfg(not(windows))]
                {
                    let _ = e;
                    return false;
                }
            }
        };
        let Ok(real) = crate::platform::fd_real_path(&handle) else {
            return false;
        };
        if self.is_refused(&absolute, &real) {
            return false;
        }
        let Ok(meta) = handle.metadata() else {
            return false;
        };
        if !(meta.is_file() || meta.is_dir()) {
            return false;
        }
        if self.protected.refuses_file(&handle).unwrap_or(true) {
            return false;
        }
        if !meta.is_dir() {
            let Some(parent) = absolute.parent() else {
                return false;
            };
            let Ok(parent_dir) = crate::platform::open_dir_readonly(parent) else {
                return false;
            };
            let Ok(real_parent) = crate::platform::fd_real_path(&parent_dir) else {
                return false;
            };
            if self.is_refused(parent, &real_parent) {
                return false;
            }
            if self.protected.refuses_file(&parent_dir).unwrap_or(true) {
                return false;
            }
        }
        true
    }
}

pub(crate) async fn load_project_roots(s: Server) -> Result<Vec<PathBuf>, String> {
    api::db(s, |db| {
        let mut st = db.prepare("SELECT path FROM projects WHERE name!='__assistant__'")?;
        let rows = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.into_iter().map(PathBuf::from).collect())
    })
    .await
    .map_err(|e| e.1)
}

async fn check_paths_with(s: Server, md: String, user_home: PathBuf, places: Places) {
    let now = notifications::now_ms();
    let paths: Vec<String> = telegram_path_candidates(&md)
        .into_iter()
        .filter(|p| !cache_is_fresh(p, now))
        .collect();
    if paths.is_empty() {
        return;
    }
    let Some(base) = link_base(&s).await else {
        return;
    };
    let Ok(project_roots) = load_project_roots(s.clone()).await else {
        // Fail closed before priming or caching anything: an empty project list would drop
        // home-application-state protection when `$HOME` is registered as a project.
        return;
    };
    let scope = Arc::new(CheckScope::with_home(&s, project_roots, user_home, places));
    for path in paths {
        let sc = scope.clone();
        let candidate = path.clone();
        let ok = tokio::time::timeout(
            Duration::from_millis(DISK_DEADLINE_MS),
            tokio::task::spawn_blocking(move || sc.allows(&candidate)),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false);
        let link = ok.then(|| file_browser_link(&base, &path));
        cache_set(path, link, now);
    }
}

async fn check_paths(s: Server, md: String) {
    let user_home = crate::platform::user_home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let places = Places::live(&s.home);
    check_paths_with(s, md, user_home, places).await;
}

/// Checks every absolute path in `md` and caches which ones may become `/files?path=` links.
/// Never fails and never keeps a sender waiting past [`PRIME_BUDGET_MS`]: any slow check
/// finishes in the background and populates the cache for later messages.
pub async fn prime_telegram_path_links(s: &Server, md: String) {
    if telegram_path_candidates(&md).is_empty() {
        return;
    }
    let handle = tokio::spawn(check_paths(s.clone(), md));
    let _ = tokio::time::timeout(Duration::from_millis(PRIME_BUDGET_MS), handle).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_location_splits_valid_and_rejects_impossible_lines() {
        assert_eq!(
            split_source_location("/a/b.ts:120"),
            Some(("/a/b.ts".into(), Some(SourceLine { start: 120, end: None })))
        );
        assert_eq!(
            split_source_location("/a/b.ts:120:5"),
            Some(("/a/b.ts".into(), Some(SourceLine { start: 120, end: None })))
        );
        assert_eq!(
            split_source_location("/a/b.ts:120-140"),
            Some(("/a/b.ts".into(), Some(SourceLine { start: 120, end: Some(140) })))
        );
        assert_eq!(
            split_source_location("/a/b.ts#L12-L20"),
            Some(("/a/b.ts".into(), Some(SourceLine { start: 12, end: Some(20) })))
        );
        assert_eq!(
            split_source_location("C:/src/app.ts:42"),
            Some(("C:/src/app.ts".into(), Some(SourceLine { start: 42, end: None })))
        );
        assert_eq!(split_source_location("/a/b.ts:0"), None);
        assert_eq!(split_source_location("/a/b.ts:20-10"), None);
    }

    #[test]
    fn path_detection_matches_ts_prose_and_inline_code_rules() {
        // URLs, dates, ratios, and/or are ignored.
        assert!(find_paths_in_text("see https://example.com/a/b and/or 1/2 on 20/11/2026 (16/9)").is_empty());
        assert!(!looks_like_local_path("/usr", false));
        assert!(looks_like_local_path("/usr", true));
        assert!(looks_like_local_path("/notes.txt", false));
        assert!(looks_like_local_path("C:\\Users\\a\\doc.txt", false));
        assert!(looks_like_local_path("~/notes/todo.md", false));
        assert!(!looks_like_local_path("\\\\server\\share\\file.txt", true));
        assert!(!looks_like_local_path("//server/share/file.txt", true));

        let md = "Open `/tmp/my folder/file.txt:12` or (/var/log/app.log), skip src/app.ts and `rel/file.ts`.";
        assert_eq!(
            telegram_path_candidates(md),
            vec!["/tmp/my folder/file.txt".to_owned(), "/var/log/app.log".to_owned()]
        );

        // Capped at 40 unique absolute paths.
        let many: String = (0..55).map(|i| format!("/tmp/p{i}/a.txt")).collect::<Vec<_>>().join(" ");
        assert_eq!(telegram_path_candidates(&many).len(), MAX_PATHS_PER_MESSAGE);
    }

    #[test]
    fn cache_enforces_ttl_and_max_entries() {
        let mut cache = Cache::default();
        for i in 0..(MAX_CACHE_ENTRIES + 10) {
            cache.set(format!("/p/{i}"), Some(format!("http://localhost:8303/files?path={i}")), 1000);
        }
        assert_eq!(cache.len(), MAX_CACHE_ENTRIES);
        assert!(cache.get_fresh("/p/0", 1000).is_none(), "oldest entries evicted");
        assert!(cache.get_fresh(&format!("/p/{}", MAX_CACHE_ENTRIES + 9), 1000).is_some());
        assert!(
            cache.get_fresh(&format!("/p/{}", MAX_CACHE_ENTRIES + 9), 1000 + PATH_LINK_TTL_MS).is_none(),
            "expired after TTL"
        );
    }

    #[tokio::test]
    async fn prime_links_existing_files_and_folders_and_refuses_missing_private_and_escaped_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-home");
        let work = dir.path().join("work");
        let sub = work.join("sub");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("report 1.txt");
        std::fs::write(&file, "hello").unwrap();
        let missing = work.join("does-not-exist.txt");
        let secret_in_ppm = home.join("secret.txt");
        std::fs::write(&secret_in_ppm, "top-secret").unwrap();

        let s = crate::test_server(&home);
        let file_s = file.to_string_lossy().into_owned();
        let sub_s = sub.to_string_lossy().into_owned();
        let missing_s = missing.to_string_lossy().into_owned();
        let ppm_s = secret_in_ppm.to_string_lossy().into_owned();

        #[cfg(unix)]
        let link_to_ppm_s = {
            let link = work.join("sneaky.txt");
            std::os::unix::fs::symlink(&secret_in_ppm, &link).unwrap();
            link.to_string_lossy().into_owned()
        };
        #[cfg(not(unix))]
        let link_to_ppm_s = String::new();

        let md = format!(
            "Read `{file_s}:10` and folder {sub_s}, not {missing_s}, not {ppm_s}, not {link_to_ppm_s}, not /net/host/x."
        );
        prime_telegram_path_links(&s, md).await;

        let base = link_base(&s).await.unwrap();
        assert_eq!(telegram_path_link(&file_s), Some(file_browser_link(&base, &file_s)));
        assert_eq!(telegram_path_link(&sub_s), Some(file_browser_link(&base, &sub_s)));
        assert_eq!(telegram_path_link(&missing_s), None);
        assert_eq!(telegram_path_link(&ppm_s), None);
        if !link_to_ppm_s.is_empty() {
            assert_eq!(telegram_path_link(&link_to_ppm_s), None, "symlink into PPM_HOME must not be linked");
        }
        assert_eq!(telegram_path_link("/net/host/x"), None);
    }

    #[tokio::test]
    async fn project_lookup_error_fails_closed_without_caching_and_recovers_after_success() {
        let dir = tempfile::tempdir().unwrap();
        let ppm_home = dir.path().join("ppm-home");
        let fake_home = dir.path().join("user-home");
        let dot_dir = fake_home.join(".appstate");
        let docs_dir = fake_home.join("docs");
        std::fs::create_dir_all(&ppm_home).unwrap();
        std::fs::create_dir_all(&dot_dir).unwrap();
        std::fs::create_dir_all(&docs_dir).unwrap();
        let dot_file = dot_dir.join("session-token.txt");
        let normal_file = docs_dir.join("readme.md");
        std::fs::write(&dot_file, "app-state-secret").unwrap();
        std::fs::write(&normal_file, "hello").unwrap();

        let s = crate::test_server(&ppm_home);
        let fake_home_s = fake_home.to_string_lossy().into_owned();
        let dot_s = dot_file.to_string_lossy().into_owned();
        let normal_s = normal_file.to_string_lossy().into_owned();
        let md = format!("Check `{dot_s}` and `{normal_s}`.");
        let places = Places {
            home: fake_home.clone(),
            ppm_dir: ppm_home.clone(),
            backups: vec![fake_home.join(".ppm-backups")],
            env: Default::default(),
        };

        // Register fake_home as a project so fake_home/.appstate/* is protected home application state.
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            db.execute(
                "INSERT INTO projects(name, path, sort_order) VALUES ('home-proj', ?1, 0)",
                [&fake_home_s],
            )
            .unwrap();
        }

        // 1. Query failure (`projects` table unavailable) with a cold cache: fail closed, cache nothing.
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            db.execute_batch("ALTER TABLE projects RENAME TO projects_bak").unwrap();
        }
        let now = notifications::now_ms();
        assert!(!cache_is_fresh(&dot_s, now));
        assert!(!cache_is_fresh(&normal_s, now));
        check_paths_with(s.clone(), md.clone(), fake_home.clone(), places.clone()).await;
        let after_query_err = notifications::now_ms();
        assert_eq!(telegram_path_link(&dot_s), None, "query error must not link home application state");
        assert_eq!(telegram_path_link(&normal_s), None, "query error must not prime links");
        assert!(!cache_is_fresh(&dot_s, after_query_err), "query error must leave cache cold");
        assert!(!cache_is_fresh(&normal_s, after_query_err), "query error must leave cache cold");

        // 2. Row decode failure (non-TEXT blob in `projects.path`) with a cold cache: fail closed, cache nothing.
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            db.execute_batch(
                "ALTER TABLE projects_bak RENAME TO projects; \
                 INSERT INTO projects(name, path, sort_order) VALUES ('corrupt', X'deadbeef', 1);",
            )
            .unwrap();
        }
        check_paths_with(s.clone(), md.clone(), fake_home.clone(), places.clone()).await;
        let after_decode_err = notifications::now_ms();
        assert_eq!(telegram_path_link(&dot_s), None, "decode error must not link home application state");
        assert_eq!(telegram_path_link(&normal_s), None, "decode error must not prime links");
        assert!(!cache_is_fresh(&dot_s, after_decode_err), "decode error must leave cache cold");
        assert!(!cache_is_fresh(&normal_s, after_decode_err), "decode error must leave cache cold");

        // 3. Recovery once the lookup succeeds: normal file links right away; home app state stays refused.
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            db.execute("DELETE FROM projects WHERE name='corrupt'", []).unwrap();
        }
        check_paths_with(s.clone(), md, fake_home, places).await;
        let base = link_base(&s).await.unwrap();
        assert_eq!(
            telegram_path_link(&dot_s),
            None,
            "home application state stays refused when home is a registered project"
        );
        assert_eq!(
            telegram_path_link(&normal_s),
            Some(file_browser_link(&base, &normal_s)),
            "valid file recovers and links immediately after project lookup succeeds"
        );
    }
}
