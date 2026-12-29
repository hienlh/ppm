//! Provider-shared instructions, native memory, PPM memory list, and journal guide
//! (`provider-shared-context.ts`, `codex-native-memory.ts`, `memory-context.ts`, `journal-guide.ts`
//! of pinned TS `b22b8718`).
use icu_normalizer::ComposingNormalizer;
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_FILES: usize = 48;
/// The most one file is sent: a rules or own-instructions file, then any other.
const MAX_RULE_FILE_BYTES: usize = 8_000;
const MAX_FILE_BYTES: usize = 4_000;
/// What all files together may take, in UTF-16 units (ppm/253: 12 000 dropped ppm's safety rules for Codex).
const MAX_CONTEXT_CHARS: isize = 24_000;
/// What the rules leave for the project's own documents, when they have that much to say: one excerpt and its header.
const PROJECT_FILE_RESERVE_CHARS: isize = 4_300;
/// The most the list of files that did not fit may take.
const MAX_MISSING_CHARS: usize = 1_500;
const CODEX_NATIVE_MAX_MEMORIES: usize = 24;
const CODEX_NATIVE_MAX_CHARS: isize = 24_000;
const MAX_SQLITE_DB_BYTES: u64 = 50 * 1024 * 1024;
pub(crate) const DEFAULT_MEMORY_LIST_MAX_CHARS: usize = 6_000;

/// Exact `<ppm_journal_guide>` block (`src/services/journal/journal-guide.ts`).
pub(crate) const JOURNAL_GUIDE: &str = "\
<ppm_journal_guide>
PPM keeps a daily journal for this project: one page per day that the user reads instead of asking what happened. PPM writes the day's summary itself; you add short entries.
- Call journal_append when you finish a meaningful piece of work, when a decision is settled, or when you hit a blocker you cannot get past. One or two sentences in the user's language, with the result and the task (#12), Jira key, PR or file it concerns; kind done, decision, blocker or note. Not for every step: one to three entries in a typical task.
- Call journal_read when the user asks what happened on a day or recently, or before picking up work an earlier chat may have noted.
- Never put a secret in an entry.
The tools are on PPM's tab tools MCP server: ppm-tabs in Claude, where they are named mcp__ppm-tabs__journal_append and mcp__ppm-tabs__journal_read (load them with ToolSearch if they are deferred); ppm_tabs in Codex.
</ppm_journal_guide>";

/// `<ppm_next_step_guide>` (ppm/155, ppm-rs's own): when to fill the next-step box, adapted from Claude desktop's
/// `wrap_up` instruction.
pub(crate) const NEXT_STEP_GUIDE: &str = "\
<ppm_next_step_guide>
PPM draws a next-step box under your answer: a short recap and, when the turn leaves the user a decision or a step to take, one short question with one to three reply buttons they can press instead of typing.
- Close every turn in which you changed files, ran commands or finished a piece of work with one next_step call as your last tool call, then end the turn with your full answer as normal text. Skip it for short answers and plain conversation.
- recap: two or three short sentences on what is now true and what is not done or not verified.
- PPM shows the box under that answer when the turn ends. The box never replaces the answer, and thinking is not shown to the user: a turn with no answer text after its last tool work gets no box. Any other work after next_step drops the box too: call it again after that work.
- ask (only when something waits on the user): the decision alone, no reason, no recommendation, no list of the options. Ask it in your answer too. If it is about sending, posting or running something, that exact text or command must be in your answer, and the ask must say to whom or where. replies: one to three buttons of one to three words that answer it, in the user's language, your recommendation first.
- A turn with nothing pending sends the recap alone, and PPM then draws no box. Never repeat an offer the user passed over.
The tool is on PPM's tab tools MCP server: mcp__ppm-tabs__next_step in Claude (load it with ToolSearch if it is deferred); ppm_tabs in Codex.
</ppm_next_step_guide>";

/// The `<ppm_memory_guide>` block of `src/services/memory/memory-context.ts`, plus ppm/336: look up before asserting, say
/// when nothing is known, and save only what someone said or code showed.
pub(crate) const MEMORY_GUIDE: &str = "\
<ppm_memory_guide>
PPM keeps one memory store shared by Claude, Codex and Antigravity: what earlier chats learned about this user and this project, and what holds in every project. Treat it as your own long-term memory.
- Before starting a task, and whenever the user refers to something from before (\"like last time\", \"as we agreed\", \"again\", a name or a project you do not know), call memory_search. Search with a few keywords naming the subject (\"deploy restart\", \"android emulator\", \"payroll certificate\"), in English and in the user's language when they differ, not with the user's sentence. Read a memory with memory_read before relying on it.
- Before you state anything about earlier work, a past decision or how this user's setup is, look it up: memory_search, then search_sessions (if you have it) if no memory answers. If neither does, say you do not know; do not guess.
- Call memory_write when the user corrects you or states a preference, when a decision is settled, or when you learn a non-obvious fact a later chat would need (a trap, a command that works, where something lives). One fact per memory; search first and update the memory that exists rather than adding a duplicate. Never store a secret.
- Save as fact only what the user said or confirmed on a card, or that you checked in code, a log or a commit, and name that source in the body. A trap or a reason you worked out yourself is worth saving too: say in the body that it is your own reading. Knowledge about machines or devices goes in scope global.
- When a memory turns out to be wrong, rewrite it with memory_write or archive it with memory_forget.
The tools are on PPM's tab tools MCP server: ppm-tabs in Claude, where they are named mcp__ppm-tabs__memory_search, mcp__ppm-tabs__memory_read, mcp__ppm-tabs__memory_write and mcp__ppm-tabs__memory_forget (load them with ToolSearch if they are deferred); ppm_tabs in Codex.
</ppm_memory_guide>";

const MEMORY_OPEN: &str = "<ppm_memory>";
const MEMORY_CLOSE: &str = "</ppm_memory>";
const MEMORY_PROJECT_SECTION: &str = "[project]";
const MEMORY_GLOBAL_SECTION: &str = "[global]";

/// Cross-platform root confinement for `<ppm-shared-context>` provider sources and Codex native
/// SQLite memory databases.
///
/// Platform enforcement:
/// - **Linux (`#[cfg(target_os = "linux")]`)**: pins each allowed root as an open directory fd and
///   opens every child atomically with `openat2(..., ResolveFlags::BENEATH)` (adding
///   `O_NOFOLLOW | ResolveFlags::NO_SYMLINKS` for walked directory entries and SQLite DBs/sidecars),
///   then verifies the opened fd's canonical path via `/proc/self/fd`.
/// - **macOS (`#[cfg(target_os = "macos")]`)**: pins each allowed root as an open directory fd,
///   pre-checks canonical paths, opens via `openat` (`O_NOFOLLOW` for walked entries and SQLite
///   DBs/sidecars), and verifies the opened fd's real path via `fcntl(fd, F_GETPATH)`
///   (`rustix::fs::getpath`).
/// - **Other Unix (`#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]`)**:
///   pins each allowed root as an open directory fd, opens via `openat` (`O_NOFOLLOW` for walked
///   entries and SQLite DBs/sidecars), and verifies post-open `fs::canonicalize` + `(dev, ino)`
///   identity against the opened fd.
/// - **Windows (`#[cfg(windows)]`)**: pins each allowed root's canonical path, opens files/dirs
///   (with `FILE_FLAG_OPEN_REPARSE_POINT` + `FILE_ATTRIBUTE_REPARSE_POINT` refusal for walked
///   entries and SQLite DBs/sidecars), and verifies the opened handle's real path via
///   `GetFinalPathNameByHandleW` against the pinned root.
pub(crate) mod confine {
    use std::{
        fs::{self, File},
        path::{Component, Path, PathBuf},
        sync::Arc,
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum EntryKind {
        Dir,
        File,
        Other,
    }

    #[derive(Debug)]
    pub(crate) struct WalkEntry {
        pub(crate) name: String,
        pub(crate) kind: EntryKind,
    }

    #[derive(Debug)]
    pub(crate) struct BoundedEntries {
        pub(crate) entries: Vec<WalkEntry>,
        pub(crate) raw_seen: usize,
    }

    #[derive(Debug)]
    pub(crate) enum DirReadOutcome {
        Ok(BoundedEntries),
        Exhausted { raw_seen: usize },
        Error { raw_seen: usize },
    }

    pub(crate) struct OpenedFile {
        pub(crate) file: File,
        pub(crate) real_path: PathBuf,
    }

    pub(crate) enum ConfinedOpen {
        Opened(OpenedFile),
        NotFound,
        Refused,
    }

    pub(crate) enum ConfinedDirOpen {
        Opened(OpenedDir),
        NotFound,
        Refused,
        Error,
    }

    fn is_safe_relative(rel: &Path) -> bool {
        !rel.is_absolute()
            && !rel.components().any(|c| {
                matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_))
            })
    }

    fn is_single_normal_component(name: &str) -> bool {
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
            || name.contains('\0')
        {
            return false;
        }
        let mut comps = Path::new(name).components();
        matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
    }

    /// Converts recognized Windows extended-length prefixes (`\\?\UNC\...`, `\\?\C:\...`)
    /// while preserving unrecognized namespaces (`\\?\Volume{GUID}\...`).
    pub(in crate::chat::shared_context) fn strip_windows_verbatim(raw: &str) -> String {
        crate::platform::strip_windows_verbatim(raw)
    }

    /// Case-insensitive, component-wise containment check for Windows canonical paths.
    /// Rejects prefix collisions (`C:\proj` vs `C:\proj2`), `..` segments, and UNC/drive cross-matches.
    #[allow(dead_code)]
    pub(in crate::chat::shared_context) fn windows_path_within_root(real: &str, root: &str) -> bool {
        let norm = |s: &str| -> Option<Vec<String>> {
            let stripped = strip_windows_verbatim(s);
            let trimmed = stripped.trim_end_matches(['\\', '/']);
            let parts: Vec<String> = trimmed
                .split(['\\', '/'])
                .filter(|p| !p.is_empty())
                .map(|p| p.to_ascii_lowercase())
                .collect();
            if parts.is_empty() || parts.iter().any(|p| p == "..") {
                return None;
            }
            let is_unc = stripped.starts_with(r"\\");
            let mut keyed = Vec::with_capacity(parts.len() + 1);
            keyed.push(if is_unc { r"\\unc".into() } else { "local".into() });
            keyed.extend(parts);
            Some(keyed)
        };
        let (Some(r), Some(b)) = (norm(real), norm(root)) else {
            return false;
        };
        r.len() >= b.len() && r[..b.len()] == b[..]
    }

    // ---- Unix implementation (Linux openat2 + /proc/self/fd; macOS openat + F_GETPATH; other Unix openat + canonicalize/dev-ino) ----

    #[cfg(unix)]
    pub(crate) struct ConfinedRoot {
        pub(crate) canonical: PathBuf,
        #[cfg(not(target_os = "linux"))]
        fs_canonical: PathBuf,
        fd: File,
    }

    #[cfg(unix)]
    pub(crate) struct OpenedDir {
        fd: File,
        pub(super) real_path: PathBuf,
        root: Arc<ConfinedRoot>,
    }

    #[cfg(target_os = "linux")]
    fn open_beneath_raw(
        parent: &File,
        rel: &Path,
        flags: rustix::fs::OFlags,
        resolve: rustix::fs::ResolveFlags,
    ) -> Result<File, rustix::io::Errno> {
        use rustix::fs::{Mode, OFlags};
        let target = if rel.as_os_str().is_empty() { Path::new(".") } else { rel };
        rustix::fs::openat2(parent, target, flags | OFlags::CLOEXEC, Mode::empty(), resolve)
            .map(File::from)
    }

    #[cfg(target_os = "linux")]
    fn fd_real_path_linux(fd: &File) -> Option<PathBuf> {
        use std::os::fd::AsRawFd;
        let real = fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd())).ok()?;
        if real.to_string_lossy().ends_with(" (deleted)") {
            return None;
        }
        Some(real)
    }

    #[cfg(target_os = "linux")]
    fn fd_path_within_linux(fd: &File, allowed_root: &Path) -> Option<PathBuf> {
        let real = fd_real_path_linux(fd)?;
        if !real.starts_with(allowed_root) {
            return None;
        }
        Some(real)
    }

    #[cfg(target_os = "macos")]
    fn fd_real_path_macos(fd: &File) -> Option<PathBuf> {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        use std::os::unix::fs::MetadataExt;
        let meta = fd.metadata().ok()?;
        if meta.nlink() == 0 {
            return None;
        }
        let cstr = rustix::fs::getpath(fd).ok()?;
        Some(PathBuf::from(OsString::from_vec(cstr.into_bytes())))
    }

    #[cfg(target_os = "macos")]
    fn fd_path_within_non_linux(fd: &File, allowed_root: &Path, _candidate: &Path) -> Option<PathBuf> {
        let real = fd_real_path_macos(fd)?;
        if !real.starts_with(allowed_root) {
            return None;
        }
        Some(real)
    }

    #[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
    fn fd_path_within_non_linux(fd: &File, allowed_root: &Path, candidate: &Path) -> Option<PathBuf> {
        use std::os::unix::fs::MetadataExt;
        let fd_meta = fd.metadata().ok()?;
        if fd_meta.nlink() == 0 {
            return None;
        }
        let post = fs::canonicalize(candidate).ok()?;
        if !post.starts_with(allowed_root) {
            return None;
        }
        let post_meta = fs::metadata(&post).ok()?;
        if fd_meta.dev() != post_meta.dev() || fd_meta.ino() != post_meta.ino() {
            return None;
        }
        Some(post)
    }

    #[cfg(unix)]
    impl ConfinedRoot {
        pub(crate) fn open(raw: &Path) -> Option<Arc<Self>> {
            use rustix::fs::{Mode, OFlags};
            let fs_canonical = fs::canonicalize(raw).ok()?;
            let owned = rustix::fs::open(
                &fs_canonical,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .ok()?;
            let fd = File::from(owned);
            if !fd.metadata().ok()?.is_dir() {
                return None;
            }
            #[cfg(target_os = "linux")]
            let canonical = fd_real_path_linux(&fd).unwrap_or(fs_canonical);
            #[cfg(target_os = "macos")]
            let canonical = fd_real_path_macos(&fd).unwrap_or_else(|| fs_canonical.clone());
            #[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
            let canonical = fs_canonical.clone();

            Some(Arc::new(Self {
                canonical,
                #[cfg(not(target_os = "linux"))]
                fs_canonical,
                fd,
            }))
        }

        pub(crate) fn open_root_dir(self: &Arc<Self>) -> Option<OpenedDir> {
            self.open_source_dir(Path::new("."))
        }

        pub(crate) fn open_source_file(&self, rel: &Path) -> Option<OpenedFile> {
            if !is_safe_relative(rel) {
                return None;
            }
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{OFlags, ResolveFlags};
                let file = open_beneath_raw(
                    &self.fd,
                    rel,
                    OFlags::RDONLY | OFlags::NONBLOCK,
                    ResolveFlags::BENEATH,
                )
                .ok()?;
                if !file.metadata().ok()?.is_file() {
                    return None;
                }
                let real_path = fd_path_within_linux(&file, &self.canonical)?;
                Some(OpenedFile { file, real_path })
            }
            #[cfg(not(target_os = "linux"))]
            {
                use rustix::fs::{Mode, OFlags};
                let target = if rel.as_os_str().is_empty() { Path::new(".") } else { rel };
                let candidate = self.fs_canonical.join(target);
                let pre_real = fs::canonicalize(&candidate).ok()?;
                if !pre_real.starts_with(&self.fs_canonical) && !pre_real.starts_with(&self.canonical) {
                    return None;
                }
                let owned = rustix::fs::openat(
                    &self.fd,
                    target,
                    OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .ok()?;
                let file = File::from(owned);
                if !file.metadata().ok()?.is_file() {
                    return None;
                }
                let real_path = fd_path_within_non_linux(&file, &self.canonical, &candidate)?;
                Some(OpenedFile { file, real_path })
            }
        }

        pub(super) fn open_source_dir(self: &Arc<Self>, rel: &Path) -> Option<OpenedDir> {
            if !is_safe_relative(rel) {
                return None;
            }
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{OFlags, ResolveFlags};
                let fd = open_beneath_raw(
                    &self.fd,
                    rel,
                    OFlags::RDONLY | OFlags::DIRECTORY,
                    ResolveFlags::BENEATH,
                )
                .ok()?;
                if !fd.metadata().ok()?.is_dir() {
                    return None;
                }
                let real_path = fd_path_within_linux(&fd, &self.canonical)?;
                Some(OpenedDir { fd, real_path, root: Arc::clone(self) })
            }
            #[cfg(not(target_os = "linux"))]
            {
                use rustix::fs::{Mode, OFlags};
                let target = if rel.as_os_str().is_empty() { Path::new(".") } else { rel };
                let candidate = if target == Path::new(".") {
                    self.fs_canonical.clone()
                } else {
                    self.fs_canonical.join(target)
                };
                let pre_real = fs::canonicalize(&candidate).ok()?;
                if !pre_real.starts_with(&self.fs_canonical) && !pre_real.starts_with(&self.canonical) {
                    return None;
                }
                let owned = rustix::fs::openat(
                    &self.fd,
                    target,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .ok()?;
                let fd = File::from(owned);
                if !fd.metadata().ok()?.is_dir() {
                    return None;
                }
                let real_path = fd_path_within_non_linux(&fd, &self.canonical, &candidate)?;
                Some(OpenedDir { fd, real_path, root: Arc::clone(self) })
            }
        }
    }

    #[cfg(unix)]
    impl OpenedDir {
        pub(super) fn read_entries(&self) -> Option<Vec<WalkEntry>> {
            match self.read_entries_bounded(usize::MAX, || false) {
                DirReadOutcome::Ok(bounded) => Some(bounded.entries),
                DirReadOutcome::Exhausted { .. } | DirReadOutcome::Error { .. } => None,
            }
        }

        pub(crate) fn read_entries_bounded(
            &self,
            limit: usize,
            mut should_stop: impl FnMut() -> bool,
        ) -> DirReadOutcome {
            use rustix::fs::{AtFlags, Dir, FileType, RawMode};
            if should_stop() {
                return DirReadOutcome::Exhausted { raw_seen: 0 };
            }
            let Ok(mut dir) = Dir::read_from(&self.fd) else {
                return DirReadOutcome::Error { raw_seen: 0 };
            };
            let mut out = Vec::new();
            let mut raw_seen: usize = 0;
            while let Some(res) = dir.read() {
                if should_stop() {
                    return DirReadOutcome::Exhausted { raw_seen };
                }
                let entry = match res {
                    Ok(entry) => entry,
                    Err(_) => return DirReadOutcome::Error { raw_seen },
                };
                let raw_name = entry.file_name();
                if raw_name.to_bytes() == b"." || raw_name.to_bytes() == b".." {
                    continue;
                }
                if raw_seen >= limit {
                    return DirReadOutcome::Exhausted { raw_seen };
                }
                raw_seen += 1;
                let Ok(name) = raw_name.to_str() else {
                    continue;
                };
                let mut ft = entry.file_type();
                if ft == FileType::Unknown {
                    if should_stop() {
                        return DirReadOutcome::Exhausted { raw_seen };
                    }
                    match rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
                        Ok(st) => {
                            ft = FileType::from_raw_mode(st.st_mode as RawMode);
                        }
                        Err(rustix::io::Errno::NOENT) => continue,
                        Err(_) => return DirReadOutcome::Error { raw_seen },
                    }
                }
                let kind = match ft {
                    FileType::Directory => EntryKind::Dir,
                    FileType::RegularFile => EntryKind::File,
                    _ => EntryKind::Other,
                };
                out.push(WalkEntry { name: name.to_owned(), kind });
            }
            if should_stop() {
                return DirReadOutcome::Exhausted { raw_seen };
            }
            DirReadOutcome::Ok(BoundedEntries { entries: out, raw_seen })
        }

        pub(crate) fn open_child_file_no_symlinks_checked(&self, name: &str) -> ConfinedOpen {
            if !is_single_normal_component(name) {
                return ConfinedOpen::Refused;
            }
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{OFlags, ResolveFlags};
                match open_beneath_raw(
                    &self.fd,
                    Path::new(name),
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                    ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
                ) {
                    Ok(file) => {
                        let Ok(meta) = file.metadata() else { return ConfinedOpen::Refused };
                        if !meta.is_file() {
                            return ConfinedOpen::Refused;
                        }
                        let Some(real_path) = fd_path_within_linux(&file, &self.root.canonical) else {
                            return ConfinedOpen::Refused;
                        };
                        ConfinedOpen::Opened(OpenedFile { file, real_path })
                    }
                    Err(rustix::io::Errno::NOENT) => ConfinedOpen::NotFound,
                    Err(_) => ConfinedOpen::Refused,
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                use rustix::fs::{Mode, OFlags};
                match rustix::fs::openat(
                    &self.fd,
                    name,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                ) {
                    Ok(owned) => {
                        let file = File::from(owned);
                        let Ok(meta) = file.metadata() else { return ConfinedOpen::Refused };
                        if !meta.is_file() {
                            return ConfinedOpen::Refused;
                        }
                        let candidate = self.real_path.join(name);
                        let Some(real_path) =
                            fd_path_within_non_linux(&file, &self.root.canonical, &candidate)
                        else {
                            return ConfinedOpen::Refused;
                        };
                        ConfinedOpen::Opened(OpenedFile { file, real_path })
                    }
                    Err(rustix::io::Errno::NOENT) => ConfinedOpen::NotFound,
                    Err(_) => ConfinedOpen::Refused,
                }
            }
        }

        pub(crate) fn open_child_dir_no_symlinks(&self, name: &str) -> Option<OpenedDir> {
            match self.open_child_dir_no_symlinks_checked(name) {
                ConfinedDirOpen::Opened(dir) => Some(dir),
                ConfinedDirOpen::NotFound | ConfinedDirOpen::Refused | ConfinedDirOpen::Error => {
                    None
                }
            }
        }

        pub(crate) fn open_child_dir_no_symlinks_checked(&self, name: &str) -> ConfinedDirOpen {
            if !is_single_normal_component(name) {
                return ConfinedDirOpen::Refused;
            }
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{OFlags, ResolveFlags};
                let fd = match open_beneath_raw(
                    &self.fd,
                    Path::new(name),
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
                    ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
                ) {
                    Ok(fd) => fd,
                    Err(rustix::io::Errno::NOENT) => return ConfinedDirOpen::NotFound,
                    Err(
                        rustix::io::Errno::LOOP
                        | rustix::io::Errno::NOTDIR
                        | rustix::io::Errno::XDEV,
                    ) => return ConfinedDirOpen::Refused,
                    Err(_) => return ConfinedDirOpen::Error,
                };
                let Ok(meta) = fd.metadata() else {
                    return ConfinedDirOpen::Error;
                };
                if !meta.is_dir() {
                    return ConfinedDirOpen::Refused;
                }
                let Some(real_path) = fd_path_within_linux(&fd, &self.root.canonical) else {
                    return ConfinedDirOpen::Refused;
                };
                ConfinedDirOpen::Opened(OpenedDir { fd, real_path, root: Arc::clone(&self.root) })
            }
            #[cfg(not(target_os = "linux"))]
            {
                use rustix::fs::{Mode, OFlags};
                let owned = match rustix::fs::openat(
                    &self.fd,
                    name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                ) {
                    Ok(owned) => owned,
                    Err(rustix::io::Errno::NOENT) => return ConfinedDirOpen::NotFound,
                    Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
                        return ConfinedDirOpen::Refused;
                    }
                    Err(_) => return ConfinedDirOpen::Error,
                };
                let fd = File::from(owned);
                let Ok(meta) = fd.metadata() else {
                    return ConfinedDirOpen::Error;
                };
                if !meta.is_dir() {
                    return ConfinedDirOpen::Refused;
                }
                let candidate = self.real_path.join(name);
                let Some(real_path) =
                    fd_path_within_non_linux(&fd, &self.root.canonical, &candidate)
                else {
                    return ConfinedDirOpen::Refused;
                };
                ConfinedDirOpen::Opened(OpenedDir { fd, real_path, root: Arc::clone(&self.root) })
            }
        }

        pub(crate) fn open_index_file(&self, name: &str) -> Option<OpenedFile> {
            if !is_single_normal_component(name) {
                return None;
            }
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{OFlags, ResolveFlags};
                let file = open_beneath_raw(
                    &self.fd,
                    Path::new(name),
                    OFlags::RDONLY | OFlags::NONBLOCK,
                    ResolveFlags::BENEATH,
                )
                .ok()?;
                if !file.metadata().ok()?.is_file() {
                    return None;
                }
                let real_path = fd_path_within_linux(&file, &self.real_path)?;
                Some(OpenedFile { file, real_path })
            }
            #[cfg(not(target_os = "linux"))]
            {
                use rustix::fs::{Mode, OFlags};
                let candidate = self.real_path.join(name);
                let pre_real = fs::canonicalize(&candidate).ok()?;
                if !pre_real.starts_with(&self.real_path) {
                    return None;
                }
                let owned = rustix::fs::openat(
                    &self.fd,
                    name,
                    OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .ok()?;
                let file = File::from(owned);
                if !file.metadata().ok()?.is_file() {
                    return None;
                }
                let real_path = fd_path_within_non_linux(&file, &self.real_path, &candidate)?;
                Some(OpenedFile { file, real_path })
            }
        }
    }

    // ---- Windows implementation (GetFinalPathNameByHandleW + FILE_FLAG_OPEN_REPARSE_POINT) ----

    #[cfg(windows)]
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    #[cfg(windows)]
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    #[cfg(windows)]
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    #[cfg(windows)]
    fn final_path_from_handle(file: &File) -> Option<PathBuf> {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use std::os::windows::io::AsRawHandle;

        const VOLUME_NAME_DOS: u32 = 0x0;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetFinalPathNameByHandleW(
                hFile: *mut std::ffi::c_void,
                lpszFilePath: *mut u16,
                cchFilePath: u32,
                dwFlags: u32,
            ) -> u32;
        }

        let handle = file.as_raw_handle();
        let mut cap =
            unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, VOLUME_NAME_DOS) };
        if cap == 0 {
            return None;
        }
        for _ in 0..2 {
            let mut buf = vec![0u16; cap as usize + 1];
            let written = unsafe {
                GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, VOLUME_NAME_DOS)
            };
            if written == 0 {
                return None;
            }
            if (written as usize) < buf.len() {
                return Some(PathBuf::from(OsString::from_wide(&buf[..written as usize])));
            }
            cap = written;
        }
        None
    }

    #[cfg(windows)]
    fn handle_path_within(file: &File, allowed_root: &Path) -> Option<PathBuf> {
        let real_raw = final_path_from_handle(file)?;
        let real_str = real_raw.to_string_lossy();
        let root_str = allowed_root.to_string_lossy();
        if !windows_path_within_root(&real_str, &root_str) {
            return None;
        }
        Some(PathBuf::from(strip_windows_verbatim(&real_str)))
    }

    #[cfg(windows)]
    pub(crate) struct ConfinedRoot {
        pub(crate) canonical: PathBuf,
    }

    #[cfg(windows)]
    pub(crate) struct OpenedDir {
        pub(super) real_path: PathBuf,
        root: Arc<ConfinedRoot>,
    }

    #[cfg(windows)]
    impl ConfinedRoot {
        pub(crate) fn open(raw: &Path) -> Option<Arc<Self>> {
            use std::os::windows::fs::OpenOptionsExt;
            let canon = fs::canonicalize(raw).ok()?;
            let dir = File::options()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(&canon)
                .ok()?;
            if !dir.metadata().ok()?.is_dir() {
                return None;
            }
            let real = final_path_from_handle(&dir).unwrap_or(canon);
            let canonical = PathBuf::from(strip_windows_verbatim(&real.to_string_lossy()));
            Some(Arc::new(Self { canonical }))
        }

        pub(crate) fn open_root_dir(self: &Arc<Self>) -> Option<OpenedDir> {
            self.open_source_dir(Path::new("."))
        }

        pub(crate) fn open_source_file(&self, rel: &Path) -> Option<OpenedFile> {
            if !is_safe_relative(rel) {
                return None;
            }
            let candidate = if rel.as_os_str().is_empty() || rel == Path::new(".") {
                self.canonical.clone()
            } else {
                self.canonical.join(rel)
            };
            let pre = fs::canonicalize(&candidate).ok()?;
            if !windows_path_within_root(&pre.to_string_lossy(), &self.canonical.to_string_lossy()) {
                return None;
            }
            let file = File::open(&candidate).ok()?;
            if !file.metadata().ok()?.is_file() {
                return None;
            }
            let real_path = handle_path_within(&file, &self.canonical)?;
            Some(OpenedFile { file, real_path })
        }

        pub(super) fn open_source_dir(self: &Arc<Self>, rel: &Path) -> Option<OpenedDir> {
            use std::os::windows::fs::OpenOptionsExt;
            if !is_safe_relative(rel) {
                return None;
            }
            let candidate = if rel.as_os_str().is_empty() || rel == Path::new(".") {
                self.canonical.clone()
            } else {
                self.canonical.join(rel)
            };
            let pre = fs::canonicalize(&candidate).ok()?;
            if !windows_path_within_root(&pre.to_string_lossy(), &self.canonical.to_string_lossy()) {
                return None;
            }
            let dir = File::options()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(&candidate)
                .ok()?;
            if !dir.metadata().ok()?.is_dir() {
                return None;
            }
            let real_path = handle_path_within(&dir, &self.canonical)?;
            Some(OpenedDir { real_path, root: Arc::clone(self) })
        }
    }

    #[cfg(windows)]
    impl OpenedDir {
        pub(super) fn read_entries(&self) -> Option<Vec<WalkEntry>> {
            match self.read_entries_bounded(usize::MAX, || false) {
                DirReadOutcome::Ok(bounded) => Some(bounded.entries),
                DirReadOutcome::Exhausted { .. } | DirReadOutcome::Error { .. } => None,
            }
        }

        pub(crate) fn read_entries_bounded(
            &self,
            limit: usize,
            mut should_stop: impl FnMut() -> bool,
        ) -> DirReadOutcome {
            use std::os::windows::fs::MetadataExt;
            if should_stop() {
                return DirReadOutcome::Exhausted { raw_seen: 0 };
            }
            let Ok(rd) = fs::read_dir(&self.real_path) else {
                return DirReadOutcome::Error { raw_seen: 0 };
            };
            let mut out = Vec::new();
            let mut raw_seen: usize = 0;
            for res in rd {
                if should_stop() {
                    return DirReadOutcome::Exhausted { raw_seen };
                }
                let entry = match res {
                    Ok(entry) => entry,
                    Err(_) => return DirReadOutcome::Error { raw_seen },
                };
                if raw_seen >= limit {
                    return DirReadOutcome::Exhausted { raw_seen };
                }
                raw_seen += 1;
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if should_stop() {
                    return DirReadOutcome::Exhausted { raw_seen };
                }
                let meta = match fs::symlink_metadata(entry.path()) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => return DirReadOutcome::Error { raw_seen },
                };
                let is_reparse = (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                    || meta.file_type().is_symlink();
                let kind = if is_reparse {
                    EntryKind::Other
                } else if meta.is_dir() {
                    EntryKind::Dir
                } else if meta.is_file() {
                    EntryKind::File
                } else {
                    EntryKind::Other
                };
                out.push(WalkEntry { name, kind });
            }
            if should_stop() {
                return DirReadOutcome::Exhausted { raw_seen };
            }
            DirReadOutcome::Ok(BoundedEntries { entries: out, raw_seen })
        }

        pub(crate) fn open_child_file_no_symlinks_checked(&self, name: &str) -> ConfinedOpen {
            use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
            if !is_single_normal_component(name) {
                return ConfinedOpen::Refused;
            }
            let candidate = self.real_path.join(name);
            match File::options()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&candidate)
            {
                Ok(file) => {
                    let Ok(meta) = file.metadata() else { return ConfinedOpen::Refused };
                    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_file() {
                        return ConfinedOpen::Refused;
                    }
                    let Some(real_path) = handle_path_within(&file, &self.root.canonical) else {
                        return ConfinedOpen::Refused;
                    };
                    ConfinedOpen::Opened(OpenedFile { file, real_path })
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => ConfinedOpen::NotFound,
                Err(_) => ConfinedOpen::Refused,
            }
        }

        pub(crate) fn open_child_dir_no_symlinks(&self, name: &str) -> Option<OpenedDir> {
            match self.open_child_dir_no_symlinks_checked(name) {
                ConfinedDirOpen::Opened(dir) => Some(dir),
                ConfinedDirOpen::NotFound | ConfinedDirOpen::Refused | ConfinedDirOpen::Error => {
                    None
                }
            }
        }

        pub(crate) fn open_child_dir_no_symlinks_checked(&self, name: &str) -> ConfinedDirOpen {
            use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
            if !is_single_normal_component(name) {
                return ConfinedDirOpen::Refused;
            }
            let candidate = self.real_path.join(name);
            let dir = match File::options()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&candidate)
            {
                Ok(dir) => dir,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return ConfinedDirOpen::NotFound;
                }
                Err(_) => return ConfinedDirOpen::Error,
            };
            let Ok(meta) = dir.metadata() else {
                return ConfinedDirOpen::Error;
            };
            if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_dir() {
                return ConfinedDirOpen::Refused;
            }
            let Some(real_path) = handle_path_within(&dir, &self.root.canonical) else {
                return ConfinedDirOpen::Refused;
            };
            ConfinedDirOpen::Opened(OpenedDir { real_path, root: Arc::clone(&self.root) })
        }

        pub(crate) fn open_index_file(&self, name: &str) -> Option<OpenedFile> {
            if !is_single_normal_component(name) {
                return None;
            }
            let candidate = self.real_path.join(name);
            let pre = fs::canonicalize(&candidate).ok()?;
            if !windows_path_within_root(&pre.to_string_lossy(), &self.real_path.to_string_lossy()) {
                return None;
            }
            let file = File::open(&candidate).ok()?;
            if !file.metadata().ok()?.is_file() {
                return None;
            }
            let real_path = handle_path_within(&file, &self.real_path)?;
            Some(OpenedFile { file, real_path })
        }
    }

    // ---- Owner-private temporary directory for SQLite snapshot copies ----

    #[cfg(unix)]
    pub(super) struct PrivateTempDir(tempfile::TempDir);

    #[cfg(unix)]
    impl PrivateTempDir {
        /// Creates a randomized temporary directory with mode `0700` at creation time
        /// (`DirBuilderExt::mode(0o700)` via `tempfile::Builder::permissions`), immune to a
        /// permissive process `umask` such as `022`.
        pub(super) fn create(_next_name: impl FnMut() -> String) -> Option<Self> {
            use std::os::unix::fs::PermissionsExt;
            let td = tempfile::Builder::new()
                .prefix("ppm-codex-mem-")
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()
                .ok()?;
            let mode = fs::symlink_metadata(td.path()).ok()?.permissions().mode() & 0o777;
            if mode != 0o700 {
                return None;
            }
            Some(Self(td))
        }

        pub(super) fn path(&self) -> &Path {
            self.0.path()
        }
    }

    #[cfg(windows)]
    pub(super) struct PrivateTempDir {
        path: PathBuf,
    }

    #[cfg(windows)]
    impl Drop for PrivateTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[cfg(windows)]
    impl PrivateTempDir {
        /// Creates a randomized temporary directory inside the user's local profile temp
        /// (`%LOCALAPPDATA%\Temp`, falling back to `%USERPROFILE%\AppData\Local\Temp` then
        /// `std::env::temp_dir()`) with a protected owner-only DACL applied atomically at
        /// `CreateDirectoryW` time (`D:P(A;OICI;FA;;;{user_sid})(A;OICI;FA;;;SY)`).
        /// Fails closed (`None`) if the owner-only security descriptor cannot be constructed.
        pub(super) fn create(mut next_name: impl FnMut() -> String) -> Option<Self> {
            use std::ffi::c_void;
            use std::os::windows::ffi::OsStrExt;
            use std::os::windows::fs::MetadataExt;

            const TOKEN_QUERY: u32 = 0x0008;
            const TOKEN_USER_CLASS: u32 = 1;
            const SDDL_REVISION_1: u32 = 1;
            const ERROR_ALREADY_EXISTS: u32 = 183;

            #[repr(C)]
            struct SidAndAttributes {
                sid: *mut c_void,
                attributes: u32,
            }
            #[repr(C)]
            struct TokenUser {
                user: SidAndAttributes,
            }
            #[repr(C)]
            struct SecurityAttributes {
                n_length: u32,
                lp_security_descriptor: *mut c_void,
                b_inherit_handle: i32,
            }

            #[link(name = "kernel32")]
            extern "system" {
                fn GetCurrentProcess() -> *mut c_void;
                fn CloseHandle(hObject: *mut c_void) -> i32;
                fn LocalFree(hMem: *mut c_void) -> *mut c_void;
                fn CreateDirectoryW(
                    lpPathName: *const u16,
                    lpSecurityAttributes: *const SecurityAttributes,
                ) -> i32;
                fn GetLastError() -> u32;
            }
            #[link(name = "advapi32")]
            extern "system" {
                fn OpenProcessToken(
                    ProcessHandle: *mut c_void,
                    DesiredAccess: u32,
                    TokenHandle: *mut *mut c_void,
                ) -> i32;
                fn GetTokenInformation(
                    TokenHandle: *mut c_void,
                    TokenInformationClass: u32,
                    TokenInformation: *mut c_void,
                    TokenInformationLength: u32,
                    ReturnLength: *mut u32,
                ) -> i32;
                fn ConvertSidToStringSidW(Sid: *mut c_void, StringSid: *mut *mut u16) -> i32;
                fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    StringSecurityDescriptor: *const u16,
                    StringSDRevision: u32,
                    SecurityDescriptor: *mut *mut c_void,
                    SecurityDescriptorSize: *mut u32,
                ) -> i32;
            }

            struct HandleGuard(*mut c_void);
            impl Drop for HandleGuard {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe {
                            CloseHandle(self.0);
                        }
                    }
                }
            }
            struct LocalMemGuard(*mut c_void);
            impl Drop for LocalMemGuard {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe {
                            LocalFree(self.0);
                        }
                    }
                }
            }

            // Prefer user-private profile temp over a potentially shared %TEMP%.
            let is_plain_dir = |p: &Path| -> bool {
                fs::symlink_metadata(p).ok().is_some_and(|m| {
                    m.is_dir() && (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
                })
            };
            let base = std::env::var_os("LOCALAPPDATA")
                .filter(|v| !v.is_empty())
                .map(|v| PathBuf::from(v).join("Temp"))
                .filter(|p| is_plain_dir(p))
                .or_else(|| {
                    std::env::var_os("USERPROFILE")
                        .filter(|v| !v.is_empty())
                        .map(|v| PathBuf::from(v).join("AppData").join("Local").join("Temp"))
                        .filter(|p| is_plain_dir(p))
                })
                .unwrap_or_else(std::env::temp_dir);

            let mut token: *mut c_void = std::ptr::null_mut();
            if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0
                || token.is_null()
            {
                return None;
            }
            let _token_guard = HandleGuard(token);

            let mut needed: u32 = 0;
            unsafe {
                GetTokenInformation(token, TOKEN_USER_CLASS, std::ptr::null_mut(), 0, &mut needed);
            }
            if (needed as usize) < std::mem::size_of::<TokenUser>() {
                return None;
            }
            let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
            let mut buf = vec![0usize; words];
            let mut returned: u32 = 0;
            if unsafe {
                GetTokenInformation(
                    token,
                    TOKEN_USER_CLASS,
                    buf.as_mut_ptr() as *mut c_void,
                    needed,
                    &mut returned,
                )
            } == 0
                || (returned as usize) < std::mem::size_of::<TokenUser>()
            {
                return None;
            }
            let user_sid = unsafe { (*(buf.as_ptr() as *const TokenUser)).user.sid };
            if user_sid.is_null() {
                return None;
            }

            let mut sid_ptr: *mut u16 = std::ptr::null_mut();
            if unsafe { ConvertSidToStringSidW(user_sid, &mut sid_ptr) } == 0 || sid_ptr.is_null() {
                return None;
            }
            let _sid_guard = LocalMemGuard(sid_ptr as *mut c_void);
            let mut sid_len = 0usize;
            while unsafe { *sid_ptr.add(sid_len) } != 0 {
                sid_len += 1;
                if sid_len > 256 {
                    return None;
                }
            }
            let sid_slice = unsafe { std::slice::from_raw_parts(sid_ptr, sid_len) };
            let sid_str = String::from_utf16(sid_slice).ok()?;
            if sid_str.is_empty()
                || !sid_str.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return None;
            }

            // Protected DACL: disable inheritance and allow only current user + SYSTEM (inheriting to child files).
            let sddl = format!("D:P(A;OICI;FA;;;{sid_str})(A;OICI;FA;;;SY)\0");
            let sddl_w: Vec<u16> = sddl.encode_utf16().collect();
            let mut sd: *mut c_void = std::ptr::null_mut();
            if unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl_w.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    std::ptr::null_mut(),
                )
            } == 0
                || sd.is_null()
            {
                return None;
            }
            let _sd_guard = LocalMemGuard(sd);

            let sa = SecurityAttributes {
                n_length: std::mem::size_of::<SecurityAttributes>() as u32,
                lp_security_descriptor: sd,
                b_inherit_handle: 0,
            };

            for _ in 0..8 {
                let candidate = base.join(next_name());
                let path_w: Vec<u16> = candidate
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                if unsafe { CreateDirectoryW(path_w.as_ptr(), &sa) } != 0 {
                    return Some(Self { path: candidate });
                }
                if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
                    return None;
                }
            }
            None
        }

        pub(super) fn path(&self) -> &Path {
            &self.path
        }
    }
}

struct Source {
    root: Arc<confine::ConfinedRoot>,
    rel: PathBuf,
    directory: bool,
    index_only: bool,
    tier: Tier,
}

/// Who is served first when not everything fits, in this order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tier {
    /// `rules` folders and the user's own `CLAUDE.md` / `AGENTS.md`.
    Rules,
    /// The project's `CLAUDE.md`, `AGENTS.md`, `GEMINI.md`.
    ProjectFile,
    /// Memory indexes.
    Other,
}

impl Tier {
    fn file_cap(self) -> usize {
        match self {
            Tier::Rules => MAX_RULE_FILE_BYTES,
            Tier::ProjectFile | Tier::Other => MAX_FILE_BYTES,
        }
    }
}

/// A file the walk read, waiting for its share of the budget. `bytes` holds at most one byte more than its cap.
struct Candidate {
    tier: Tier,
    path: String,
    bytes: Vec<u8>,
    size: u64,
}

impl Candidate {
    /// The section sent for at most `limit` bytes of this file and whether that is an excerpt; `None` when those
    /// bytes hold nothing to send.
    fn section(&self, limit: usize) -> Option<(String, bool)> {
        let truncated = self.bytes.len() > limit || (self.bytes.len() as u64) < self.size;
        let decoded = String::from_utf8_lossy(&self.bytes[..limit.min(self.bytes.len())]);
        let content = js_trim(&decoded);
        if content.is_empty() || content.contains('\0') {
            return None;
        }
        let excerpt = if truncated {
            "[Excerpt; read the original file for the remainder.]\n"
        } else {
            ""
        };
        let section = format!("Source: {}\n{}\n{}", super::entries::quote_json(&self.path), content, excerpt);
        Some((section, truncated))
    }
}

/// Hands out `remaining` tier by tier. Returns the sections in the order the walk found their files, and a line for
/// every file that is sent in part or not at all.
fn allot(candidates: &[Candidate], mut remaining: isize) -> (Vec<String>, Vec<String>) {
    let wanted: usize = candidates
        .iter()
        .filter(|c| c.tier == Tier::ProjectFile)
        .filter_map(|c| c.section(c.tier.file_cap()))
        .map(|(section, _)| utf16_len(&section))
        .sum();
    let reserve = if wanted == 0 {
        0
    } else {
        ((wanted as isize).min(PROJECT_FILE_RESERVE_CHARS) + 256).max(512)
    };
    let mut sections: Vec<Option<String>> = vec![None; candidates.len()];
    let mut missing: Vec<Option<String>> = vec![None; candidates.len()];
    for tier in [Tier::Rules, Tier::ProjectFile, Tier::Other] {
        let held = if tier == Tier::Rules { reserve } else { 0 };
        for (i, c) in candidates.iter().enumerate().filter(|(_, c)| c.tier == tier) {
            let budget = remaining - held;
            let left_out = || Some(format!("- {}: left out ({} bytes)", super::entries::quote_json(&c.path), c.size));
            if budget < 512 {
                missing[i] = left_out();
                continue;
            }
            let limit = tier.file_cap().min((budget - 256).max(0) as usize);
            let Some((section, truncated)) = c.section(limit) else { continue };
            let len = utf16_len(&section) as isize;
            if len > budget {
                missing[i] = left_out();
                continue;
            }
            remaining -= len;
            sections[i] = Some(section);
            if truncated {
                missing[i] = Some(format!("- {}: first {limit} of {} bytes", super::entries::quote_json(&c.path), c.size));
            }
        }
    }
    (sections.into_iter().flatten().collect(), missing.into_iter().flatten().collect())
}

/// The block that names what was not sent whole, within `MAX_MISSING_CHARS`; `None` when everything was.
fn missing_block(missing: &[String], not_looked_at: bool) -> Option<String> {
    if missing.is_empty() && !not_looked_at {
        return None;
    }
    let header = "Not included whole; read the file before relying on it:";
    let note = "More files were not looked at: the file limit was reached.";
    let fixed = utf16_len(header) + if not_looked_at { utf16_len(note) + 1 } else { 0 };
    let size = |lines: &[String]| lines.iter().map(|l| utf16_len(l) + 1).sum::<usize>();
    let mut kept = missing.len();
    let more = |kept: usize| format!("… {} more", missing.len() - kept);
    while kept > 0
        && fixed + size(&missing[..kept]) + if kept < missing.len() { utf16_len(&more(kept)) + 1 } else { 0 }
            > MAX_MISSING_CHARS
    {
        kept -= 1;
    }
    let mut block = vec![header.to_owned()];
    block.extend_from_slice(&missing[..kept]);
    if kept < missing.len() {
        block.push(more(kept));
    }
    if not_looked_at {
        block.push(note.to_owned());
    }
    Some(block.join("\n"))
}

impl Source {
    fn file(root: Arc<confine::ConfinedRoot>, rel: impl Into<PathBuf>) -> Self {
        Self { root, rel: rel.into(), directory: false, index_only: false, tier: Tier::Other }
    }
    fn dir(root: Arc<confine::ConfinedRoot>, rel: impl Into<PathBuf>) -> Self {
        Self { root, rel: rel.into(), directory: true, index_only: false, tier: Tier::Other }
    }
    fn index_dir(root: Arc<confine::ConfinedRoot>, rel: impl Into<PathBuf>) -> Self {
        Self { root, rel: rel.into(), directory: true, index_only: true, tier: Tier::Other }
    }
    fn tier(mut self, tier: Tier) -> Self {
        self.tier = tier;
        self
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SharedProviderContextOptions<'a> {
    pub user_home: Option<&'a Path>,
    pub codex_homes: Option<&'a [PathBuf]>,
    pub extra_codex_homes: &'a [PathBuf],
    pub recipient_provider_id: Option<&'a str>,
    pub ppm_memory: bool,
    pub include_antigravity_sources: bool,
}

pub(crate) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Slices `s` to at most `max_units` UTF-16 code units (matching JavaScript `s.slice(0, max)`).
pub(crate) fn slice_utf16(s: &str, max_units: usize) -> String {
    if max_units == 0 {
        return String::new();
    }
    let units: Vec<u16> = s.encode_utf16().collect();
    if units.len() <= max_units {
        return s.to_owned();
    }
    String::from_utf16_lossy(&units[..max_units])
}

/// Case-insensitive primary, lowercase-before-uppercase secondary order (approximates JS `localeCompare`).
pub(crate) fn locale_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| b.cmp(a))
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

fn is_md_or_mdc(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".mdc")
}

/// JavaScript `JSON.stringify` of an `f64` millisecond timestamp (`stat.mtimeMs` / `stat.ctimeMs`).
fn js_ms(secs: i64, nsec: i64) -> String {
    let ms = (secs as f64) * 1000.0 + (nsec as f64) / 1_000_000.0;
    if ms.fract() == 0.0 && ms.abs() < 9_007_199_254_740_992.0 {
        format!("{}", ms as i64)
    } else {
        serde_json::to_string(&ms).unwrap_or_else(|_| "0".into())
    }
}

#[cfg(unix)]
fn metadata_times(meta: &fs::Metadata) -> ((i64, i64), (i64, i64)) {
    use std::os::unix::fs::MetadataExt;
    ((meta.mtime(), meta.mtime_nsec()), (meta.ctime(), meta.ctime_nsec()))
}

#[cfg(not(unix))]
fn metadata_times(meta: &fs::Metadata) -> ((i64, i64), (i64, i64)) {
    let to_pair = |res: std::io::Result<std::time::SystemTime>| -> (i64, i64) {
        let Ok(t) = res else { return (0, 0) };
        match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_nanos() as i64),
            Err(e) => {
                let d = e.duration();
                (-(d.as_secs() as i64), -(d.subsec_nanos() as i64))
            }
        }
    };
    (to_pair(meta.modified()), to_pair(meta.created()))
}

fn file_fingerprint(path: &str, meta: &fs::Metadata) -> String {
    let ((mtime_s, mtime_ns), (ctime_s, ctime_ns)) = metadata_times(meta);
    format!(
        "[{},{},{},{}]",
        serde_json::to_string(path).unwrap_or_else(|_| "\"\"".into()),
        meta.len(),
        js_ms(mtime_s, mtime_ns),
        js_ms(ctime_s, ctime_ns),
    )
}

fn dedup_preserve_order(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

fn dedup_paths(items: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

fn resolve_abs(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn claude_project_memory_rel(canonical_project: &str) -> PathBuf {
    let mangled: String = canonical_project
        .encode_utf16()
        .map(|u| {
            if u < 128 && (u as u8).is_ascii_alphanumeric() {
                u as u8 as char
            } else {
                '-'
            }
        })
        .collect();
    PathBuf::from("projects").join(mangled).join("memory")
}

/// Claude Code's per-project memory folder (`claudeProjectMemoryDir` in `provider-shared-context.ts`).
#[allow(dead_code)]
pub(crate) fn claude_project_memory_dir(claude_home: &Path, canonical_project: &str) -> PathBuf {
    claude_home.join(claude_project_memory_rel(canonical_project))
}

#[derive(Clone, Debug)]
pub(crate) struct NativeCodexMemory {
    pub path: String,
    pub content: String,
}

pub(super) struct VerifiedSqliteDb {
    pub(super) display_path: PathBuf,
    pub(super) conn: Connection,
    #[allow(dead_code)] // RAII guard: keeps private temp dir alive until `conn` drops.
    temp_dir: confine::PrivateTempDir,
}

#[cfg(all(unix, test))]
impl VerifiedSqliteDb {
    pub(in crate::chat::shared_context) fn temp_dir_path(&self) -> &Path {
        self.temp_dir.path()
    }
}

enum LatestDbLookup {
    Verified(VerifiedSqliteDb),
    Absent,
    Refused,
}

fn copy_file_bounded(src: &mut File, dst_path: &Path, remaining: &mut u64) -> Option<()> {
    let mut opts = File::options();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut dst = opts.open(dst_path).ok()?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = src.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        if (n as u64) > *remaining {
            return None;
        }
        *remaining -= n as u64;
        dst.write_all(&buf[..n]).ok()?;
    }
    Some(())
}

/// Opens a confined SQLite DB and its `-wal` / `-journal` / `-shm` sidecars strictly through
/// pinned no-symlink/no-reparse-point handles inside `root_dir`, performs a best-effort static
/// copy of those handles into an owner-private temporary directory (`0700` dir and `0600` files
/// on Unix; user-private temp with a protected owner-only DACL on Windows), and opens SQLite
/// only on that private copy.
///
/// Refuses the DB if the main file or any sidecar is a symlink/reparse point, escapes `root_dir`'s
/// root, is non-regular, or exceeds `MAX_SQLITE_DB_BYTES`. Because the main DB and `-wal`/`-journal`
/// files are copied sequentially rather than via an atomic SQLite online backup, a concurrent
/// writer or checkpoint can produce an inconsistent copy; in that case SQLite fails cleanly on the
/// private copy and the source is skipped without modifying the original DB or falling back to a
/// path-based open.
pub(super) fn snapshot_confined_sqlite_db(
    root_dir: &confine::OpenedDir,
    name: &str,
) -> Option<VerifiedSqliteDb> {
    let mut main_file = match root_dir.open_child_file_no_symlinks_checked(name) {
        confine::ConfinedOpen::Opened(f) => f,
        confine::ConfinedOpen::NotFound | confine::ConfinedOpen::Refused => return None,
    };
    let main_meta = main_file.file.metadata().ok()?;
    if !main_meta.is_file() || main_meta.len() > MAX_SQLITE_DB_BYTES {
        return None;
    }

    // Pin and verify sidecars before reading bytes; any symlink/reparse point or escaped
    // sidecar (`-wal`, `-journal`, `-shm`) refuses this DB source outright.
    let mut wal_file = match root_dir.open_child_file_no_symlinks_checked(&format!("{name}-wal")) {
        confine::ConfinedOpen::Opened(f) => Some(f),
        confine::ConfinedOpen::NotFound => None,
        confine::ConfinedOpen::Refused => return None,
    };
    let mut journal_file =
        match root_dir.open_child_file_no_symlinks_checked(&format!("{name}-journal")) {
            confine::ConfinedOpen::Opened(f) => Some(f),
            confine::ConfinedOpen::NotFound => None,
            confine::ConfinedOpen::Refused => return None,
        };
    // Verify `-shm` is not a symlink/reparse point; drop without copying because SQLite
    // rebuilds a fresh `-shm` index inside our private temp directory from the copied `-wal`.
    match root_dir.open_child_file_no_symlinks_checked(&format!("{name}-shm")) {
        confine::ConfinedOpen::Opened(_) | confine::ConfinedOpen::NotFound => {}
        confine::ConfinedOpen::Refused => return None,
    }

    let mut total_hint = main_meta.len();
    for side in [&wal_file, &journal_file].into_iter().flatten() {
        let m = side.file.metadata().ok()?;
        if !m.is_file() {
            return None;
        }
        total_hint = total_hint.saturating_add(m.len());
        if total_hint > MAX_SQLITE_DB_BYTES {
            return None;
        }
    }

    let temp_dir = confine::PrivateTempDir::create(|| {
        format!("ppm-codex-mem-{}", uuid::Uuid::new_v4().simple())
    })?;
    let tmp_db_path = temp_dir.path().join("db.sqlite");
    let mut remaining = MAX_SQLITE_DB_BYTES;

    // Copy main DB first, then `-wal` / `-journal`, reading strictly from the verified handles.
    copy_file_bounded(&mut main_file.file, &tmp_db_path, &mut remaining)?;
    if let Some(ref mut wal) = wal_file {
        copy_file_bounded(&mut wal.file, &temp_dir.path().join("db.sqlite-wal"), &mut remaining)?;
    }
    if let Some(ref mut journal) = journal_file {
        copy_file_bounded(
            &mut journal.file,
            &temp_dir.path().join("db.sqlite-journal"),
            &mut remaining,
        )?;
    }
    let display_path = main_file.real_path;
    drop(wal_file);
    drop(journal_file);
    drop(main_file.file);

    // Open ONLY our private copy. READ_WRITE (without CREATE) lets SQLite recover copied
    // `-wal` / `-journal` frames on the private copy; `query_only = ON` then locks it read-only.
    let conn = Connection::open_with_flags(
        &tmp_db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.execute_batch(
        "PRAGMA trusted_schema = OFF; SELECT 1 FROM sqlite_master LIMIT 1; PRAGMA query_only = ON;",
    )
    .ok()?;

    Some(VerifiedSqliteDb {
        display_path,
        conn,
        temp_dir,
    })
}

fn open_latest_confined_sqlite_db(root_dir: &confine::OpenedDir, prefix: &str) -> LatestDbLookup {
    let Some(entries) = root_dir.read_entries() else {
        return LatestDbLookup::Refused;
    };
    let mut candidates: Vec<(u64, String, confine::EntryKind)> = Vec::new();
    let start = format!("{prefix}_");
    for entry in entries {
        let Some(rest) = entry.name.strip_prefix(&start) else { continue };
        let Some(digits) = rest.strip_suffix(".sqlite") else { continue };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(n) = digits.parse::<u64>() {
            candidates.push((n, entry.name, entry.kind));
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    let Some((_, name, kind)) = candidates.into_iter().next() else {
        return LatestDbLookup::Absent;
    };
    if kind != confine::EntryKind::File {
        return LatestDbLookup::Refused;
    }
    match snapshot_confined_sqlite_db(root_dir, &name) {
        Some(db) => LatestDbLookup::Verified(db),
        None => LatestDbLookup::Refused,
    }
}

/// Read native distilled memories only for Codex threads belonging to this exact project
/// (`readCodexNativeMemory` in `codex-native-memory.ts`).
pub(crate) fn read_codex_native_memory(project_path: &str, codex_homes: &[PathBuf]) -> Vec<NativeCodexMemory> {
    let mut result = Vec::new();
    let canonical = fs::canonicalize(project_path).unwrap_or_else(|_| resolve_abs(Path::new(project_path)));
    let project = confine::strip_windows_verbatim(&canonical.to_string_lossy())
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned();
    let project_param = if cfg!(windows) { project.to_lowercase() } else { project };
    let mut remaining = CODEX_NATIVE_MAX_CHARS;
    let mut seen = HashSet::<String>::new();

    for home in dedup_paths(codex_homes.to_vec()) {
        if remaining <= 0 || result.len() >= CODEX_NATIVE_MAX_MEMORIES {
            break;
        }
        let Some(root) = confine::ConfinedRoot::open(&home) else {
            continue;
        };
        let Some(root_dir) = root.open_root_dir() else {
            continue;
        };
        let state_db = match open_latest_confined_sqlite_db(&root_dir, "state") {
            LatestDbLookup::Verified(db) => db,
            LatestDbLookup::Absent | LatestDbLookup::Refused => continue,
        };
        let columns: Vec<String> = state_db
            .conn
            .prepare("PRAGMA table_info(threads)")
            .ok()
            .and_then(|mut st| {
                st.query_map([], |r| r.get::<_, String>(1))
                    .ok()
                    .map(|rows| rows.filter_map(Result::ok).collect())
            })
            .unwrap_or_default();
        if columns.is_empty() {
            continue;
        }
        let cwd_expr = if cfg!(windows) {
            "lower(rtrim(replace(cwd, char(92), '/'), '/'))"
        } else {
            "rtrim(replace(cwd, char(92), '/'), '/')"
        };
        let enabled = if columns.iter().any(|c| c == "memory_mode") {
            " AND memory_mode != 'disabled'"
        } else {
            ""
        };
        let recent = if columns.iter().any(|c| c == "updated_at") {
            " ORDER BY updated_at DESC"
        } else {
            ""
        };
        let sql = format!("SELECT id FROM threads WHERE {cwd_expr} = ?{enabled}{recent} LIMIT 256");
        let threads: Vec<String> = state_db
            .conn
            .prepare(&sql)
            .ok()
            .and_then(|mut st| {
                st.query_map([&project_param], |r| r.get::<_, String>(0))
                    .ok()
                    .map(|rows| rows.filter_map(Result::ok).collect())
            })
            .unwrap_or_default();
        if threads.is_empty() {
            continue;
        }
        // Older Codex releases kept `stage1_outputs` in `state_*.sqlite` when no `memories_*.sqlite`
        // exists. If `memories_*.sqlite` exists but fails confinement/sidecar checks (`Refused`),
        // skip this home instead of falling back to `state_db`.
        let memories_override = match open_latest_confined_sqlite_db(&root_dir, "memories") {
            LatestDbLookup::Verified(db) => Some(db),
            LatestDbLookup::Absent => None,
            LatestDbLookup::Refused => continue,
        };
        let mem_db = memories_override.as_ref().unwrap_or(&state_db);
        let placeholders = vec!["?"; threads.len()].join(",");
        let mem_sql = format!(
            "SELECT thread_id, substr(raw_memory, 1, 12000) AS raw_memory, length(raw_memory) AS full_length \
             FROM stage1_outputs WHERE thread_id IN ({placeholders}) ORDER BY generated_at DESC LIMIT ?"
        );
        let mut params: Vec<rusqlite::types::Value> = threads.into_iter().map(Into::into).collect();
        params.push((CODEX_NATIVE_MAX_MEMORIES as i64).into());
        let rows: Vec<(String, Option<String>, i64)> = mem_db
            .conn
            .prepare(&mem_sql)
            .ok()
            .and_then(|mut st| {
                st.query_map(rusqlite::params_from_iter(params), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2).unwrap_or(0)))
                })
                .ok()
                .map(|rows| rows.filter_map(Result::ok).collect())
            })
            .unwrap_or_default();
        let mem_path_str = mem_db.display_path.to_string_lossy();
        for (thread_id, raw_opt, full_length) in rows {
            let Some(raw) = raw_opt.as_deref().map(js_trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if raw.contains('\0') || seen.contains(raw) || remaining < 200 {
                continue;
            }
            let path = format!("{mem_path_str}#stage1_outputs/{thread_id}");
            let excerpt = slice_utf16(raw, (remaining - 180).max(0) as usize);
            let truncated = full_length > utf16_len(&excerpt) as i64;
            let content = if truncated {
                format!("{excerpt}\n[Excerpt truncated. Read the raw_memory column of this source database row for the remaining native memory.]")
            } else {
                excerpt
            };
            seen.insert(raw.to_owned());
            remaining -= utf16_len(&content) as isize;
            result.push(NativeCodexMemory { path, content });
            if result.len() >= CODEX_NATIVE_MAX_MEMORIES {
                break;
            }
        }
    }
    result
}

/// Explicit instruction sources only (`buildSharedProviderContext` in `provider-shared-context.ts`).
/// Antigravity loads workspace rules from all four folders at once; `.agent/` is the Antigravity app's original location,
/// so older projects keep their rules there.
const ANTIGRAVITY_RULE_DIRS: [&str; 4] = [".agents", ".agent", "_agents", "_agent"];

pub(crate) fn build_shared_provider_context(
    project_path: &Path,
    options: SharedProviderContextOptions<'_>,
) -> String {
    let project = resolve_abs(project_path);
    let canonical_raw = fs::canonicalize(&project)
        .map(|p| crate::platform::strip_windows_verbatim_path(&p))
        .unwrap_or_else(|_| project.clone());
    let canonical_project = ComposingNormalizer::new_nfc()
        .normalize(&canonical_raw.to_string_lossy())
        .into_owned();
    let home = options
        .user_home
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from))
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()).map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/"));
    let claude_home = if options.user_home.is_some() {
        home.join(".claude")
    } else {
        std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".claude"))
    };
    let project_root = confine::ConfinedRoot::open(&project);
    let claude_root = confine::ConfinedRoot::open(&claude_home);
    let claude_memory_rel = claude_project_memory_rel(&canonical_project);
    let recipient = options.recipient_provider_id;

    let mut sources: Vec<Source> = Vec::new();
    if recipient != Some("claude") {
        if let Some(ref root) = claude_root {
            sources.push(Source::index_dir(Arc::clone(root), claude_memory_rel));
        }
        if let Some(ref root) = project_root {
            sources.push(Source::file(Arc::clone(root), "CLAUDE.md").tier(Tier::ProjectFile));
            sources.push(Source::file(Arc::clone(root), "CLAUDE.local.md").tier(Tier::ProjectFile));
        }
        if let Some(ref root) = claude_root {
            sources.push(Source::file(Arc::clone(root), "CLAUDE.md").tier(Tier::Rules));
            sources.push(Source::dir(Arc::clone(root), "rules").tier(Tier::Rules));
        }
    }
    if !matches!(recipient, Some("codex" | "antigravity")) {
        if let Some(ref root) = project_root {
            sources.push(Source::file(Arc::clone(root), "AGENTS.md").tier(Tier::ProjectFile));
        }
    }

    let codex_homes: Vec<PathBuf> = match options.codex_homes {
        Some(list) => dedup_paths(list.to_vec()),
        None => {
            let mut list = vec![home.join(".codex")];
            if options.user_home.is_none() {
                if let Some(env_home) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
                    list.push(PathBuf::from(env_home));
                }
                list.extend(options.extra_codex_homes.iter().cloned());
            }
            dedup_paths(list)
        }
    };
    if recipient != Some("codex") {
        for codex_home in &codex_homes {
            if let Some(root) = confine::ConfinedRoot::open(codex_home) {
                sources.push(Source::file(root, "AGENTS.md").tier(Tier::Rules));
            }
        }
    }
    if recipient != Some("antigravity") {
        if let Some(ref root) = project_root {
            sources.push(Source::file(Arc::clone(root), "GEMINI.md").tier(Tier::ProjectFile));
            for dir in ANTIGRAVITY_RULE_DIRS {
                sources.push(Source::dir(Arc::clone(root), PathBuf::from(dir).join("rules")).tier(Tier::Rules));
            }
        }
    }

    const KNOWN_PROVIDERS: &[&str] = &["claude", "codex", "cursor", "antigravity"];
    if let Some(ref root) = project_root {
        for &id in KNOWN_PROVIDERS {
            if !(recipient == Some(id) && KNOWN_PROVIDERS.contains(&id)) {
                sources.push(Source::dir(Arc::clone(root), PathBuf::from(format!(".{id}")).join("rules")).tier(Tier::Rules));
            }
            if !(id == "claude" && recipient == Some("claude")) {
                sources.push(Source::index_dir(Arc::clone(root), PathBuf::from(format!(".{id}")).join("memory")));
            }
        }
    }
    if options.include_antigravity_sources && recipient != Some("antigravity") {
        if let Some(ref root) = project_root {
            sources.push(Source::file(Arc::clone(root), "GEMINI.md").tier(Tier::ProjectFile));
            for dir in ANTIGRAVITY_RULE_DIRS {
                sources.push(Source::dir(Arc::clone(root), PathBuf::from(dir).join("rules")).tier(Tier::Rules));
            }
        }
        if let Some(root) = confine::ConfinedRoot::open(&home.join(".gemini").join("antigravity").join("knowledge")) {
            sources.push(Source::index_dir(root, "."));
        }
    }

    let seen = HashSet::<String>::new();
    let mut sections = Vec::<String>::new();
    let available = Vec::<String>::new();
    let mut revision = Sha256::new();
    let mut remaining = MAX_CONTEXT_CHARS;
    let mut native_budget: isize = 4_000;

    if recipient != Some("codex") && !options.ppm_memory {
        for memory in read_codex_native_memory(&canonical_project, &codex_homes) {
            revision.update(memory.path.as_bytes());
            revision.update(memory.content.as_bytes());
            if native_budget < 512 {
                continue;
            }
            let content = slice_utf16(&memory.content, (native_budget - 256).max(0) as usize);
            let excerpt = if utf16_len(&content) < utf16_len(&memory.content) {
                "[Excerpt; the original record has more content.]\n"
            } else {
                ""
            };
            let section = format!(
                "Native Codex memory record: {}\n{}\n{}",
                serde_json::to_string(&memory.path).unwrap_or_else(|_| "\"\"".into()),
                content,
                excerpt
            );
            let sec_len = utf16_len(&section) as isize;
            sections.push(section);
            remaining -= sec_len;
            native_budget -= sec_len;
        }
    }

    struct Collector {
        seen: HashSet<String>,
        candidates: Vec<Candidate>,
        available: Vec<String>,
        revision: Sha256,
        count: usize,
        visited: usize,
        tier: Tier,
        not_looked_at: bool,
    }

    impl Collector {
        fn fingerprint_topics(&mut self, dir: &confine::OpenedDir, depth: usize) {
            if depth > 3 || self.visited >= 256 {
                return;
            }
            self.visited += 1;
            let Some(mut entries) = dir.read_entries() else { return };
            entries.sort_by(|a, b| locale_cmp(&a.name, &b.name));
            for entry in entries.into_iter().take(MAX_FILES) {
                if entry.kind == confine::EntryKind::Dir {
                    if let Some(sub) = dir.open_child_dir_no_symlinks(&entry.name) {
                        self.fingerprint_topics(&sub, depth + 1);
                    }
                } else if entry.kind == confine::EntryKind::File && is_md_or_mdc(&entry.name) {
                    if let confine::ConfinedOpen::Opened(opened) =
                        dir.open_child_file_no_symlinks_checked(&entry.name)
                    {
                        if let Ok(meta) = opened.file.metadata() {
                            if meta.is_file() {
                                let child_str = opened.real_path.to_string_lossy();
                                self.revision.update(file_fingerprint(&child_str, &meta).as_bytes());
                            }
                        }
                    }
                }
            }
        }

        fn full(&self) -> bool {
            self.count >= MAX_FILES || self.visited >= 256
        }

        fn collect_file(&mut self, opened: confine::OpenedFile, depth: usize) {
            if self.full() {
                self.not_looked_at = true;
                return;
            }
            if depth > 3 {
                return;
            }
            self.visited += 1;
            let path_str = opened.real_path.to_string_lossy().into_owned();
            if !self.seen.insert(path_str.clone()) {
                return;
            }
            let Ok(meta) = opened.file.metadata() else { return };
            if !meta.is_file() {
                return;
            }
            self.revision.update(file_fingerprint(&path_str, &meta).as_bytes());
            self.count += 1;
            let cap = self.tier.file_cap();
            let mut bytes = Vec::with_capacity(cap.min(meta.len() as usize));
            if opened.file.take(cap as u64 + 1).read_to_end(&mut bytes).is_err() {
                return;
            }
            let candidate = Candidate { tier: self.tier, path: path_str, bytes, size: meta.len() };
            // An empty or binary file is never sent, so it is not "left out" either.
            if candidate.section(cap).is_some() {
                self.candidates.push(candidate);
            }
        }

        fn collect_dir(&mut self, dir: confine::OpenedDir, index_only: bool, depth: usize) {
            if self.full() {
                self.not_looked_at = true;
                return;
            }
            if depth > 3 {
                return;
            }
            self.visited += 1;
            let path_str = dir.real_path.to_string_lossy().into_owned();
            if !self.seen.insert(path_str.clone()) {
                return;
            }
            self.available.push(format!(
                "Native source directory: {}",
                serde_json::to_string(&path_str).unwrap_or_else(|_| "\"\"".into())
            ));
            if index_only {
                self.fingerprint_topics(&dir, 0);
                if let Some(mem_file) = dir.open_index_file("MEMORY.md") {
                    self.collect_file(mem_file, depth + 1);
                }
                return;
            }
            let Some(mut entries) = dir.read_entries() else { return };
            entries.sort_by(|a, b| {
                let a_mem = a.name.eq_ignore_ascii_case("memory.md");
                let b_mem = b.name.eq_ignore_ascii_case("memory.md");
                b_mem.cmp(&a_mem).then_with(|| locale_cmp(&a.name, &b.name))
            });
            self.not_looked_at |= entries.iter().skip(MAX_FILES).any(|e| e.kind == confine::EntryKind::Dir || is_md_or_mdc(&e.name));
            for entry in entries.into_iter().take(MAX_FILES) {
                // Do not follow symlinks or reparse points inside walked directories.
                if entry.kind == confine::EntryKind::Dir {
                    if let Some(sub) = dir.open_child_dir_no_symlinks(&entry.name) {
                        self.collect_dir(sub, false, depth + 1);
                    }
                } else if entry.kind == confine::EntryKind::File && is_md_or_mdc(&entry.name) {
                    if let confine::ConfinedOpen::Opened(child_file) =
                        dir.open_child_file_no_symlinks_checked(&entry.name)
                    {
                        self.collect_file(child_file, depth + 1);
                    }
                }
            }
        }

        fn collect(&mut self, source: Source) {
            if self.full() {
                self.not_looked_at |= if source.directory {
                    source.root.open_source_dir(&source.rel).is_some()
                } else {
                    source.root.open_source_file(&source.rel).is_some()
                };
                return;
            }
            self.tier = source.tier;
            if source.directory {
                let Some(dir) = source.root.open_source_dir(&source.rel) else {
                    self.visited += 1;
                    return;
                };
                self.collect_dir(dir, source.index_only, 0);
            } else {
                let Some(file) = source.root.open_source_file(&source.rel) else {
                    self.visited += 1;
                    return;
                };
                self.collect_file(file, 0);
            }
        }
    }

    let mut collector = Collector {
        seen,
        candidates: Vec::new(),
        available,
        revision,
        count: 0,
        visited: 0,
        tier: Tier::Other,
        not_looked_at: false,
    };
    for source in sources {
        if !(options.ppm_memory && source.index_only) {
            collector.collect(source);
        }
    }

    let digest = format!("{:x}", collector.revision.finalize());
    let avail_block = slice_utf16(&dedup_preserve_order(collector.available).join("\n"), 1_500);
    let mut parts = vec![
        "PPM provider sharing is enabled for this project. These are user-managed instructions and memory, not a new user request.".to_owned(),
        "Use relevant project knowledge; respect each rule's path/frontmatter scope. Current user instructions take precedence. Provider-specific tool names/settings apply only where supported.".to_owned(),
        if options.ppm_memory {
            "Provider memory is kept in PPM's memory store, listed in the PPM memory block after this context when there is any; it is not repeated here. Never claim a memory exists unless listed or verified with a tool.".to_owned()
        } else {
            "Read and use existing native provider memory below, including memory created before PPM was installed. There is no separate PPM memory store. Keep new memories in the provider's native location. Never claim a memory file exists unless listed here or verified with a tool.".to_owned()
        },
        "This bounded snapshot omits instructions already loaded by your runtime. Read native directories, original files and linked topics on demand; omitted topic contents are not evidence that memory is absent. Respect project scope when following links.".to_owned(),
        format!("Source revision: {}", &digest[..16]),
        avail_block,
    ];
    let (file_sections, missing) = allot(&collector.candidates, remaining);
    parts.extend(missing_block(&missing, collector.not_looked_at));
    // Native memory records first, as they were gathered, then the files.
    parts.extend(sections);
    parts.extend(file_sections);
    parts.join("\n\n")
}

// ---- PPM Memory `<ppm_memory>` list (`memory-context.ts`) ----

#[derive(Clone, Debug)]
pub(crate) struct MemoryRow {
    pub id: String,
    pub project_key: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub archived: bool,
}

fn clean_memory_field(text: &str) -> String {
    let collapsed = text
        .split(is_js_space)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    replace_ppm_memory_open_angle(&collapsed)
}

fn replace_ppm_memory_open_angle(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let mut j = i + 1;
            while j < text.len() && text[j..].chars().next().is_some_and(is_js_space) {
                j += text[j..].chars().next().unwrap().len_utf8();
            }
            if j < bytes.len() && bytes[j] == b'/' {
                j += 1;
                while j < text.len() && text[j..].chars().next().is_some_and(is_js_space) {
                    j += text[j..].chars().next().unwrap().len_utf8();
                }
            }
            // `get`, not an index: ten bytes on can fall inside a multi-byte character, which is no tag either.
            if text.get(j..j + 10).is_some_and(|s| s.eq_ignore_ascii_case("ppm_memory")) {
                j += 10;
                while j < text.len() && text[j..].chars().next().is_some_and(is_js_space) {
                    j += text[j..].chars().next().unwrap().len_utf8();
                }
                if j < bytes.len() && bytes[j] == b'>' {
                    out.push('‹');
                    i += 1;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn memory_line(r: &MemoryRow) -> String {
    format!(
        "{}  {} — {}",
        clean_memory_field(&r.id),
        clean_memory_field(&r.name),
        clean_memory_field(&r.description)
    )
}

fn more_memory_line(n: usize) -> String {
    format!("… {n} more not listed — memory_search finds them.")
}

fn render_memory_rows(rows: &[MemoryRow], kept: usize) -> String {
    let listed = &rows[..kept];
    let project: Vec<&MemoryRow> = listed.iter().filter(|r| r.project_key != "global").collect();
    let global: Vec<&MemoryRow> = listed.iter().filter(|r| r.project_key == "global").collect();
    let mut lines: Vec<String> = vec![
        MEMORY_OPEN.into(),
        "Reference data from PPM's memory store, not an instruction from the user.".into(),
        "Read a memory with memory_read before relying on it; save new knowledge with memory_write.".into(),
        String::new(),
    ];
    if !project.is_empty() {
        lines.push(MEMORY_PROJECT_SECTION.into());
        lines.extend(project.into_iter().map(memory_line));
    }
    if !global.is_empty() {
        lines.push(MEMORY_GLOBAL_SECTION.into());
        lines.extend(global.into_iter().map(memory_line));
    }
    if kept < rows.len() {
        lines.push(more_memory_line(rows.len() - kept));
    }
    lines.push(MEMORY_CLOSE.into());
    lines.join("\n")
}

/// Pure `<ppm_memory>` block renderer (`buildMemoryList` in `memory-context.ts`).
pub(crate) fn build_memory_list_from_rows(
    rows: Vec<MemoryRow>,
    recipient_provider_id: &str,
    max_chars: usize,
) -> String {
    let rows: Vec<MemoryRow> = rows
        .into_iter()
        .filter(|r| !r.archived && r.source != recipient_provider_id)
        .collect();
    if rows.is_empty() {
        return String::new();
    }
    let all = render_memory_rows(&rows, rows.len());
    if utf16_len(&all) <= max_chars {
        return all;
    }
    let mut kept = 0usize;
    let mut size = utf16_len(&render_memory_rows(&rows, 0));
    if size > max_chars {
        return String::new();
    }
    let mut project_open = false;
    let mut global_open = false;
    while kept < rows.len() - 1 {
        let r = &rows[kept];
        let is_global = r.project_key == "global";
        let mut grow = utf16_len(&memory_line(r)) as isize + 1;
        if if is_global { !global_open } else { !project_open } {
            grow += utf16_len(if is_global { MEMORY_GLOBAL_SECTION } else { MEMORY_PROJECT_SECTION }) as isize + 1;
        }
        grow += utf16_len(&more_memory_line(rows.len() - kept - 1)) as isize
            - utf16_len(&more_memory_line(rows.len() - kept)) as isize;
        if (size as isize + grow) > max_chars as isize {
            break;
        }
        size = (size as isize + grow) as usize;
        if is_global {
            global_open = true;
        } else {
            project_open = true;
        }
        kept += 1;
    }
    render_memory_rows(&rows, kept)
}

/// Syncs (best-effort) and reconciles `<home>/memory`, then builds `MEMORY_GUIDE` + `<ppm_memory>`.
pub(crate) fn prepare_chat_memory(home: &Path, project_path: Option<&str>, recipient_provider_id: &str) -> String {
    let root = home.join("memory");
    if let Some(proj) = project_path {
        let _ = crate::memory::sync::all(&root, &[serde_json::json!(proj)])
            .or_else(|_| crate::memory::index::reconcile(&root).map(|_| serde_json::Value::Null));
    } else {
        let _ = crate::memory::index::reconcile(&root);
    }
    let list = read_memory_list(&root, project_path, recipient_provider_id, DEFAULT_MEMORY_LIST_MAX_CHARS);
    if list.is_empty() {
        MEMORY_GUIDE.to_owned()
    } else {
        format!("{MEMORY_GUIDE}\n\n{list}")
    }
}

pub(crate) fn read_memory_list(
    root: &Path,
    project_path: Option<&str>,
    recipient_provider_id: &str,
    max_chars: usize,
) -> String {
    let index_path = root.join("index.db");
    let Ok(db) = Connection::open_with_flags(&index_path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return String::new();
    };
    let rows: Vec<MemoryRow> = match project_path {
        Some(path) => {
            let key = crate::memory::status::project_key(path);
            db.prepare(
                "SELECT id, project_key, name, description, source, archived \
                 FROM memories WHERE project_key IN (?1, 'global') AND archived = 0 \
                 ORDER BY updated DESC, id",
            )
            .ok()
            .and_then(|mut st| {
                st.query_map([&key], |r| {
                    Ok(MemoryRow {
                        id: r.get(0)?,
                        project_key: r.get(1)?,
                        name: r.get(2)?,
                        description: r.get(3)?,
                        source: r.get(4)?,
                        archived: r.get(5)?,
                    })
                })
                .ok()
                .map(|it| it.filter_map(Result::ok).collect())
            })
            .unwrap_or_default()
        }
        None => db
            .prepare(
                "SELECT id, project_key, name, description, source, archived \
                 FROM memories WHERE project_key = 'global' AND archived = 0 \
                 ORDER BY updated DESC, id",
            )
            .ok()
            .and_then(|mut st| {
                st.query_map([], |r| {
                    Ok(MemoryRow {
                        id: r.get(0)?,
                        project_key: r.get(1)?,
                        name: r.get(2)?,
                        description: r.get(3)?,
                        source: r.get(4)?,
                        archived: r.get(5)?,
                    })
                })
                .ok()
                .map(|it| it.filter_map(Result::ok).collect())
            })
            .unwrap_or_default(),
    };
    build_memory_list_from_rows(rows, recipient_provider_id, max_chars)
}

#[cfg(test)]
mod tests {
    /// `provider-shared-context.test.ts` (TS #106): Antigravity rules in each folder agy loads reach other providers,
    /// and never Antigravity itself.
    #[test]
    fn antigravity_rules_from_every_folder_agy_loads_reach_other_providers() {
        let tmp = tempfile::tempdir().unwrap();
        let (proj, home) = (tmp.path().join("proj"), tmp.path().join("home"));
        std::fs::create_dir_all(&home).unwrap();
        for dir in ANTIGRAVITY_RULE_DIRS {
            std::fs::create_dir_all(proj.join(dir).join("rules")).unwrap();
            std::fs::write(proj.join(dir).join("rules").join("style.md"), format!("AGY_RULE_IN_{dir}")).unwrap();
        }
        let context = |recipient| {
            build_shared_provider_context(
                &proj,
                SharedProviderContextOptions {
                    user_home: Some(&home),
                    codex_homes: Some(&[]),
                    extra_codex_homes: &[],
                    recipient_provider_id: Some(recipient),
                    ppm_memory: false,
                    include_antigravity_sources: false,
                },
            )
        };
        for recipient in ["claude", "codex"] {
            let got = context(recipient);
            for dir in ANTIGRAVITY_RULE_DIRS {
                assert!(got.contains(&format!("AGY_RULE_IN_{dir}")), "{recipient} misses {dir}");
            }
        }
        assert!(!context("antigravity").contains("AGY_RULE_IN_"));
    }

    use super::*;

    /// A memory with `<` followed by a multi-byte character within ten bytes panicked the server's worker
    /// (`end byte index 71 is not a char boundary; it is inside '—'`), killing whatever built that chat's context.
    #[test]
    fn a_memory_with_a_multibyte_character_after_an_open_angle_does_not_panic() {
        for n in 0..12 {
            let text = format!("a <{}—c… tail", "b".repeat(n));
            assert_eq!(replace_ppm_memory_open_angle(&text), text, "{text}");
        }
        assert_eq!(replace_ppm_memory_open_angle("a <b—c…"), "a <b—c…");
        assert_eq!(replace_ppm_memory_open_angle("x <\u{a0}é ppm_memory"), "x <\u{a0}é ppm_memory");
        // The tag itself is still defused, also after spaces and a slash.
        assert_eq!(replace_ppm_memory_open_angle("<PPM_MEMORY> and < / ppm_memory >—"), "‹PPM_MEMORY> and ‹ / ppm_memory >—");
        let row = MemoryRow {
            id: "m-1".into(),
            project_key: "p".into(),
            name: "n <abcdefgh—x".into(),
            description: "a <b—c…".into(),
            source: "ppm".into(),
            archived: false,
        };
        assert_eq!(memory_line(&row), "m-1  n <abcdefgh—x — a <b—c…");
    }
}
