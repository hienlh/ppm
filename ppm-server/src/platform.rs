//! Cross-platform OS primitives (filesystem descriptors, no-follow opens, directory-relative ops,
//! file identity/hardlink counts, and owner-private directory/file creation).
//!
//! Platform behavior:
//! - **Linux**: `/proc/self/fd` descriptor paths, `rustix::fs::{openat, mkdirat, unlinkat, renameat, statat, Dir}`.
//! - **macOS**: `fcntl(F_GETPATH)` (`rustix::fs::getpath`) for descriptor paths, `rustix::fs::{openat, mkdirat, unlinkat, renameat, statat, Dir}`.
//! - **Other Unix**: `rustix::fs::{openat, mkdirat, unlinkat, renameat, statat, Dir}` (descriptor path lookup returns `Unsupported`).
//! - **Windows**: directory-handle-relative `NtCreateFile` (`OBJECT_ATTRIBUTES.RootDirectory`) and
//!   `NtSetInformationFile` (`FileDispositionInformationEx`/`FileRenameInformationEx` with `RootDirectory`),
//!   `GetFileInformationByHandleEx(FileFullDirectory[Restart]Info)` for handle-relative enumeration,
//!   `FILE_OPEN_REPARSE_POINT` + `FILE_ATTRIBUTE_REPARSE_POINT` refusal for no-follow opens,
//!   `GetFinalPathNameByHandleW` for descriptor paths, `GetFileInformationByHandle` for
//!   `(volume_serial, file_index)` and `nlink`, and protected owner-only SDDL security descriptors
//!   passed directly in `OBJECT_ATTRIBUTES.SecurityDescriptor` for private (`0700`/`0600`) creates.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

/// Fills `dst` with cryptographically secure random bytes from the OS CSPRNG
/// (`BCryptGenRandom` on Windows, `getrandom` on Linux, `SecRandomCopyBytes` on macOS).
pub(crate) fn fill_random_bytes(dst: &mut [u8]) -> io::Result<()> {
    use ring::rand::{SecureRandom, SystemRandom};
    SystemRandom::new()
        .fill(dst)
        .map_err(|_| io::Error::other("OS random source unavailable"))
}

#[cfg(windows)]
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
#[cfg(windows)]
const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
#[cfg(windows)]
const FILE_SHARE_ALL: u32 = 0x0000_0001 | 0x0000_0002 | 0x0000_0004;

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    /// Shared FFI declaration for `kernel32!K32GetPerformanceInfo`
    /// (single canonical signature across `metrics`, `assistant::system_tools`, and `supervisor::watchdog`).
    pub(crate) fn K32GetPerformanceInfo(info: *mut core::ffi::c_void, cb: u32) -> i32;
}

/// Entry kind returned by handle-relative directory inspection/enumeration without following symlinks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DirEntryKind {
    Dir,
    File,
    Symlink,
    #[allow(dead_code)]
    Other,
}

/// True when a single path segment names a Windows reserved DOS device (`CON`, `PRN`, `AUX`,
/// `NUL`, `COM1`..=`COM9`, `COM¹`..=`COM³`, `LPT1`..=`LPT9`, `LPT¹`..=`LPT³`),
/// case-insensitively, including with any extension (`CON.txt`, `COM¹.txt`), spaces before `.`/`:`
/// (`CON .txt`), NTFS alternate data stream (`CON:stream`), or trailing dots/spaces (`NUL. `).
pub(crate) fn is_windows_reserved_device_name(component: &str) -> bool {
    let trimmed = component.trim_end_matches([' ', '.']);
    let stem = trimmed
        .split(['.', ':'])
        .next()
        .unwrap_or("")
        .trim_end_matches(' ');
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "COM\u{00B9}"
            | "COM\u{00B2}"
            | "COM\u{00B3}"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
            | "LPT\u{00B9}"
            | "LPT\u{00B2}"
            | "LPT\u{00B3}"
    )
}

/// True when any component after a Windows root would change meaning under ordinary Win32 path
/// parsing if `\\?\` were stripped (`.`/`..`, trailing dot/space such as `repo.`, or a reserved
/// DOS device name).
fn has_win32_verbatim_only_component(tail: &str) -> bool {
    tail.split(['\\', '/']).any(|seg| {
        !seg.is_empty()
            && (seg == "."
                || seg == ".."
                || seg.ends_with(['.', ' '])
                || is_windows_reserved_device_name(seg))
    })
}

/// Converts recognized Windows extended-length prefixes to ordinary Win32 paths when the ordinary
/// Win32 spelling has identical semantics:
/// - `\\?\UNC\<server>\<share>...` (ASCII case-insensitive `UNC\`) -> `\\<server>\<share>...`
/// - `\\?\<drive>:\...` or `\\?\<drive>:/...` (ASCII drive letter) -> `<drive>:\...` or `<drive>:/...`
///
/// Unrecognized namespaces (`\\?\Volume{GUID}\...`, `\\?\GLOBALROOT\...`, bare `\\?\C:`), paths
/// with verbatim-only components (trailing dot/space such as `repo.`, `.`/`..`, reserved DOS
/// device names), and Unix paths are preserved unchanged so paths never become relative or collide
/// with distinct ordinary Win32 paths.
pub(crate) fn strip_windows_verbatim(raw: &str) -> String {
    let Some(after) = raw.strip_prefix(r"\\?\") else {
        return raw.to_owned();
    };
    let bytes = after.as_bytes();
    if bytes.len() > 4 && bytes[..4].eq_ignore_ascii_case(br"unc\") {
        // Safe: bytes[..4] are ASCII (`unc\`), so byte index 4 is always a UTF-8 char boundary.
        let rest = &after[4..];
        if !has_win32_verbatim_only_component(rest) {
            return format!(r"\\{rest}");
        }
        return raw.to_owned();
    }
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        if !has_win32_verbatim_only_component(&after[3..]) {
            return after.to_owned();
        }
        return raw.to_owned();
    }
    raw.to_owned()
}

/// Strips a Windows extended-length prefix from a `Path` (e.g. from `std::fs::canonicalize`).
pub(crate) fn strip_windows_verbatim_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let stripped = strip_windows_verbatim(&raw);
    if stripped == raw {
        path.to_path_buf()
    } else {
        PathBuf::from(stripped)
    }
}

/// Case-insensitive, component-wise containment check for Windows paths.
/// Rejects prefix collisions (`C:\proj` vs `C:\proj2`), `..` segments, and UNC/drive cross-matches,
/// while preserving verbatim trailing-dot/space distinctions (`\\?\C:\proj\repo.` vs `C:\proj\repo`).
#[cfg(any(windows, test))]
pub(crate) fn windows_path_starts_with(real: &str, root: &str) -> bool {
    let has_parent = |s: &str| s.split(['\\', '/']).any(|seg| seg == "..");
    if real.is_empty() || root.is_empty() || has_parent(real) || has_parent(root) {
        return false;
    }
    crate::storage::platform_win::win_path_starts_with_str(real, root)
}

/// Checks whether `path` is equal to or strictly beneath `root`.
pub(crate) fn path_starts_with_root(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        windows_path_starts_with(&path.to_string_lossy(), &root.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        path.starts_with(root)
    }
}

/// Validates a single plain directory/file entry name (no separators, no `.` or `..`, no NUL).
pub(crate) fn is_single_normal_component(name: &str) -> bool {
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

/// Pure helper for `claude_config_dir()` (testable without mutating process env).
pub(crate) fn resolve_claude_config_dir(
    claude_config_dir: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    userprofile: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(dir) = claude_config_dir.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    home.filter(|v| !v.is_empty())
        .or_else(|| userprofile.filter(|v| !v.is_empty()))
        .map(|h| PathBuf::from(h).join(".claude"))
}

/// Claude Code's config folder (`CLAUDE_CONFIG_DIR`, else `<HOME or USERPROFILE>/.claude`),
/// matching TS `claudeConfigDir()` (`os.homedir()`).
pub(crate) fn claude_config_dir() -> Option<PathBuf> {
    let cfg = std::env::var_os("CLAUDE_CONFIG_DIR");
    let home = std::env::var_os("HOME");
    let userprofile = std::env::var_os("USERPROFILE");
    resolve_claude_config_dir(cfg.as_deref(), home.as_deref(), userprofile.as_deref())
}

/// Gives the process a `HOME` on Windows when it has none. Only shells such as Git Bash set it, so
/// a PPM started through WMI or the task scheduler had none, and every reader that takes `HOME`
/// alone (`~/.claude` teams, definitions, effort, Codex rollouts…) failed: `/api/teams` answered
/// 500 and the web stayed blank. Runs first thing in `main`, before any thread exists, so
/// `set_var` races nothing; children (supervisor → server → CLIs) inherit the value.
pub(crate) fn ensure_home_env() {
    #[cfg(windows)]
    if let Some(home) = home_from_userprofile(
        std::env::var_os("HOME"),
        std::env::var_os("USERPROFILE"),
    ) {
        std::env::set_var("HOME", home);
    }
}

/// The `HOME` to set: `USERPROFILE` when `HOME` is unset or empty, else nothing.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn home_from_userprofile(
    home: Option<std::ffi::OsString>,
    userprofile: Option<std::ffi::OsString>,
) -> Option<std::ffi::OsString> {
    if home.as_ref().is_some_and(|h| !h.is_empty()) {
        return None;
    }
    userprofile.filter(|u| !u.is_empty())
}

/// Returns the user's home directory (`HOME`, falling back to `USERPROFILE` on Windows).
pub(crate) fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| {
            #[cfg(windows)]
            {
                std::env::var_os("USERPROFILE").filter(|v| !v.is_empty())
            }
            #[cfg(not(windows))]
            {
                None
            }
        })
        .map(PathBuf::from)
}

/// Returns true if metadata describes a symlink or (on Windows) any reparse point (junction/mount).
pub(crate) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Returns true when an I/O error indicates a symlink loop/reparse refusal or non-directory component.
pub(crate) fn is_eloop_or_notdir(err: &io::Error) -> bool {
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
            || err.raw_os_error() == Some(rustix::io::Errno::NOTDIR.raw_os_error())
    }
    #[cfg(not(unix))]
    {
        matches!(
            err.kind(),
            io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory
        )
    }
}

/// Resolves the canonical filesystem path of an already-opened file or directory handle.
pub(crate) fn fd_real_path(file: &File) -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let real = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        if real.to_string_lossy().ends_with(" (deleted)") {
            return Err(io::Error::new(io::ErrorKind::NotFound, "descriptor unlinked"));
        }
        Ok(real)
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        use std::os::unix::fs::MetadataExt;
        if file.metadata()?.nlink() == 0 {
            return Err(io::Error::new(io::ErrorKind::NotFound, "descriptor unlinked"));
        }
        let cstr = rustix::fs::getpath(file).map_err(io::Error::from)?;
        Ok(PathBuf::from(OsString::from_vec(cstr.into_bytes())))
    }
    #[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
    {
        let _ = file;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "fd_real_path unsupported on this Unix target",
        ))
    }
    #[cfg(windows)]
    {
        windows_final_path_from_handle(file)
    }
}

/// Returns a filesystem path suitable for operating on/beneath an already-opened handle:
/// `/proc/self/fd/{fd}` on Linux (stays pinned to the open descriptor across renames),
/// `fcntl(F_GETPATH)` on macOS, and `GetFinalPathNameByHandleW` on Windows.
pub(crate) fn fd_access_path(file: &File) -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        Ok(PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd())))
    }
    #[cfg(not(target_os = "linux"))]
    {
        fd_real_path(file)
    }
}

/// Opens an existing directory handle for read-only inspection or relative operations.
pub(crate) fn open_dir_readonly(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags};
        let fd = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        Ok(File::from(fd))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        if !dir.metadata()?.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotADirectory, "not a directory"));
        }
        Ok(dir)
    }
}

/// Opens an existing directory without following a symlink or Windows reparse point at the final component.
pub(crate) fn open_dir_nofollow(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags};
        let fd = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        Ok(File::from(fd))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        let dir = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = dir.metadata()?;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "directory is a reparse point",
            ));
        }
        if !meta.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotADirectory, "not a directory"));
        }
        Ok(dir)
    }
}

/// Opens an existing regular file for reading without following symlinks/reparse points and without blocking on FIFOs.
pub(crate) fn open_regular_nofollow(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .read(true)
            .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
            .open(path)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        let f = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_ALL)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = f.metadata()?;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "file is a reparse point",
            ));
        }
        Ok(f)
    }
}

/// Opens a file with non-blocking semantics on Unix (`O_NONBLOCK`) to avoid hanging on FIFOs.
pub(crate) fn open_nonblock(path: &Path, read: bool, write: bool) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(read).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    opts.open(path)
}

/// Inspects a direct child entry beneath `parent` without following symlinks/reparse points.
pub(crate) fn entry_kind_at(parent: &File, name: &str) -> io::Result<DirEntryKind> {
    if !is_single_normal_component(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid entry name"));
    }
    #[cfg(unix)]
    {
        use rustix::fs::{AtFlags, FileType, RawMode};
        let st = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(io::Error::from)?;
        Ok(match FileType::from_raw_mode(st.st_mode as RawMode) {
            FileType::Directory => DirEntryKind::Dir,
            FileType::RegularFile => DirEntryKind::File,
            FileType::Symlink => DirEntryKind::Symlink,
            _ => DirEntryKind::Other,
        })
    }
    #[cfg(windows)]
    {
        let f = windows_nt_create_relative(
            parent,
            name,
            NT_FILE_READ_ATTRIBUTES | NT_SYNCHRONIZE,
            0,
            NT_FILE_OPEN,
            NT_FILE_OPEN_REPARSE_POINT | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null_mut(),
        )?;
        let attrs = windows_file_info(&f)?.file_attributes;
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            Ok(DirEntryKind::Symlink)
        } else if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            Ok(DirEntryKind::Dir)
        } else {
            Ok(DirEntryKind::File)
        }
    }
}

/// Opens a direct child directory beneath `parent` without following symlinks/reparse points.
/// Always operates relative to `parent`'s kernel directory handle (never resolves parent path).
pub(crate) fn openat_dir_nofollow(parent: &File, name: &str) -> io::Result<File> {
    if !is_single_normal_component(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid directory name"));
    }
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags};
        let fd = rustix::fs::openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        Ok(File::from(fd))
    }
    #[cfg(windows)]
    {
        let dir = windows_nt_create_relative(
            parent,
            name,
            NT_FILE_LIST_DIRECTORY
                | NT_FILE_TRAVERSE
                | NT_FILE_READ_ATTRIBUTES
                | NT_READ_CONTROL
                | NT_SYNCHRONIZE,
            FILE_ATTRIBUTE_NORMAL,
            NT_FILE_OPEN,
            NT_FILE_DIRECTORY_FILE | NT_FILE_OPEN_REPARSE_POINT | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null_mut(),
        )?;
        let attrs = windows_file_info(&dir)?.file_attributes;
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "directory is a reparse point",
            ));
        }
        if (attrs & FILE_ATTRIBUTE_DIRECTORY) == 0 {
            return Err(io::Error::new(io::ErrorKind::NotADirectory, "not a directory"));
        }
        Ok(dir)
    }
}

/// Opens a direct child regular file beneath `parent` without following symlinks/reparse points.
/// Always operates relative to `parent`'s kernel directory handle (never resolves parent path).
pub(crate) fn openat_file_nofollow(parent: &File, name: &str) -> io::Result<File> {
    if !is_single_normal_component(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"));
    }
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags};
        let fd = rustix::fs::openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        Ok(File::from(fd))
    }
    #[cfg(windows)]
    {
        let file = windows_nt_create_relative(
            parent,
            name,
            NT_FILE_READ_DATA
                | NT_FILE_READ_ATTRIBUTES
                | NT_FILE_READ_EA
                | NT_READ_CONTROL
                | NT_SYNCHRONIZE,
            FILE_ATTRIBUTE_NORMAL,
            NT_FILE_OPEN,
            NT_FILE_NON_DIRECTORY_FILE
                | NT_FILE_OPEN_REPARSE_POINT
                | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null_mut(),
        )?;
        let attrs = windows_file_info(&file)?.file_attributes;
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "file is a reparse point",
            ));
        }
        if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, "is a directory"));
        }
        Ok(file)
    }
}

/// Creates a direct child directory beneath `parent` with the given Unix mode (or a protected
/// owner-only DACL on Windows when group/other bits are 0, e.g. `0o700`).
/// Always operates relative to `parent`'s kernel directory handle (never resolves parent path).
pub(crate) fn mkdirat_mode(parent: &File, name: &str, unix_mode: u32) -> io::Result<()> {
    if !is_single_normal_component(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid directory name"));
    }
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, RawMode};
        rustix::fs::mkdirat(parent, name, Mode::from_raw_mode(unix_mode as RawMode))
            .map_err(io::Error::from)
    }
    #[cfg(windows)]
    {
        let sd = if (unix_mode & 0o077) == 0 {
            Some(windows_private_security_descriptor(true)?)
        } else {
            None
        };
        let sd_ptr = sd.as_ref().map_or(std::ptr::null_mut(), |g| g.0);
        let dir = windows_nt_create_relative(
            parent,
            name,
            NT_FILE_LIST_DIRECTORY | NT_FILE_TRAVERSE | NT_SYNCHRONIZE,
            FILE_ATTRIBUTE_DIRECTORY,
            NT_FILE_CREATE,
            NT_FILE_DIRECTORY_FILE | NT_FILE_OPEN_REPARSE_POINT | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            sd_ptr,
        )?;
        drop(dir);
        Ok(())
    }
}

/// Atomically creates a new file beneath `parent` (`O_CREAT | O_EXCL`), failing with `AlreadyExists` if present.
/// Always operates relative to `parent`'s kernel directory handle (never resolves parent path), and sets a
/// protected owner-only DACL at creation time on Windows when group/other bits are 0 (e.g. `0o600`).
pub(crate) fn create_new_file_at(parent: &File, name: &str, unix_mode: u32) -> io::Result<File> {
    if !is_single_normal_component(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"));
    }
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, RawMode};
        let fd = rustix::fs::openat(
            parent,
            name,
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::from_raw_mode(unix_mode as RawMode),
        )
        .map_err(io::Error::from)?;
        Ok(File::from(fd))
    }
    #[cfg(windows)]
    {
        let sd = if (unix_mode & 0o077) == 0 {
            Some(windows_private_security_descriptor(false)?)
        } else {
            None
        };
        let sd_ptr = sd.as_ref().map_or(std::ptr::null_mut(), |g| g.0);
        windows_nt_create_relative(
            parent,
            name,
            NT_FILE_WRITE_DATA
                | NT_FILE_APPEND_DATA
                | NT_FILE_WRITE_ATTRIBUTES
                | NT_FILE_WRITE_EA
                | NT_FILE_READ_ATTRIBUTES
                | NT_READ_CONTROL
                | NT_SYNCHRONIZE,
            FILE_ATTRIBUTE_NORMAL,
            NT_FILE_CREATE,
            NT_FILE_NON_DIRECTORY_FILE
                | NT_FILE_OPEN_REPARSE_POINT
                | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            sd_ptr,
        )
    }
}

/// Removes a direct child file or symlink/reparse point beneath `parent`.
/// Always operates relative to `parent`'s kernel directory handle (never resolves parent path).
pub(crate) fn unlinkat_file(parent: &File, name: &str) -> io::Result<()> {
    if !is_single_normal_component(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"));
    }
    #[cfg(unix)]
    {
        rustix::fs::unlinkat(parent, name, rustix::fs::AtFlags::empty()).map_err(io::Error::from)
    }
    #[cfg(windows)]
    {
        let entry = windows_nt_create_relative(
            parent,
            name,
            NT_DELETE | NT_FILE_READ_ATTRIBUTES | NT_SYNCHRONIZE,
            0,
            NT_FILE_OPEN,
            NT_FILE_OPEN_REPARSE_POINT | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null_mut(),
        )?;
        let attrs = windows_file_info(&entry)?.file_attributes;
        if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 && (attrs & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "refusing to unlink directory as file",
            ));
        }
        windows_delete_open_handle(&entry)
    }
}

/// Removes an empty direct child directory beneath `parent` (refuses symlinks/reparse points).
/// Always operates relative to `parent`'s kernel directory handle (never resolves parent path).
pub(crate) fn unlinkat_dir(parent: &File, name: &str) -> io::Result<()> {
    if !is_single_normal_component(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid directory name"));
    }
    #[cfg(unix)]
    {
        rustix::fs::unlinkat(parent, name, rustix::fs::AtFlags::REMOVEDIR).map_err(io::Error::from)
    }
    #[cfg(windows)]
    {
        let entry = windows_nt_create_relative(
            parent,
            name,
            NT_DELETE | NT_FILE_READ_ATTRIBUTES | NT_SYNCHRONIZE,
            0,
            NT_FILE_OPEN,
            NT_FILE_DIRECTORY_FILE | NT_FILE_OPEN_REPARSE_POINT | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null_mut(),
        )?;
        let attrs = windows_file_info(&entry)?.file_attributes;
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "refusing to remove reparse point as directory",
            ));
        }
        windows_delete_open_handle(&entry)
    }
}

/// Lists direct child entries of an opened directory handle with symlink-safe kinds.
/// Always operates directly on `dir`'s kernel handle (never resolves `dir`'s path).
pub(crate) fn read_dir_entries_at(dir: &File) -> io::Result<Vec<(String, DirEntryKind)>> {
    #[cfg(unix)]
    {
        use rustix::fs::{AtFlags, Dir, FileType, RawMode};
        let mut iter = Dir::read_from(dir).map_err(io::Error::from)?;
        let mut out = Vec::new();
        while let Some(res) = iter.read() {
            let entry = res.map_err(io::Error::from)?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if name == "." || name == ".." {
                continue;
            }
            let mut ft = entry.file_type();
            if ft == FileType::Unknown {
                if let Ok(st) = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                    ft = FileType::from_raw_mode(st.st_mode as RawMode);
                }
            }
            let kind = match ft {
                FileType::Directory => DirEntryKind::Dir,
                FileType::RegularFile => DirEntryKind::File,
                FileType::Symlink => DirEntryKind::Symlink,
                _ => DirEntryKind::Other,
            };
            out.push((name.to_owned(), kind));
        }
        Ok(out)
    }
    #[cfg(windows)]
    {
        windows_read_dir_entries_handle(dir)
    }
}

/// Lists direct child subdirectory names of an opened directory handle, skipping symlinks/reparse points.
pub(crate) fn read_dir_names_of_dirs(dir: &File) -> io::Result<Vec<String>> {
    Ok(read_dir_entries_at(dir)?
        .into_iter()
        .filter_map(|(name, kind)| (kind == DirEntryKind::Dir).then_some(name))
        .collect())
}

/// Atomically writes `bytes` to a sibling temp file inside `parent` and renames it over `name`,
/// strictly relative to `parent`'s kernel handle on Linux, macOS, and Windows.
///
/// - When `preserve_existing_mode` is true, `name` must already exist as a non-symlink file and its
///   permissions are copied to the replacement file before rename.
/// - Otherwise `unix_mode` (default `0o644`) is applied (owner-only DACL on Windows when `(m & 0o077) == 0`).
pub(crate) fn atomic_replace_file_at(
    parent: &File,
    name: &str,
    bytes: &[u8],
    unix_mode: Option<u32>,
    preserve_existing_mode: bool,
) -> io::Result<()> {
    if !is_single_normal_component(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"));
    }
    let preserved = if preserve_existing_mode {
        let existing = openat_file_nofollow(parent, name)?;
        let meta = existing.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
        }
        Some(meta.permissions())
    } else {
        None
    };
    let create_mode = unix_mode.unwrap_or(0o644);
    let tmp_name = format!(".ppm-tmp-{}", uuid::Uuid::new_v4().simple());

    #[cfg(unix)]
    {
        let mut tmp = create_new_file_at(parent, &tmp_name, create_mode)?;
        let res = (|| -> io::Result<()> {
            if let Some(perms) = preserved {
                tmp.set_permissions(perms)?;
            } else if let Some(mode) = unix_mode {
                set_file_mode(&tmp, mode)?;
            }
            tmp.write_all(bytes)?;
            drop(tmp);
            rustix::fs::renameat(parent, &tmp_name, parent, name).map_err(io::Error::from)
        })();
        if res.is_err() {
            let _ = unlinkat_file(parent, &tmp_name);
        }
        res
    }
    #[cfg(windows)]
    {
        let sd = if (create_mode & 0o077) == 0 {
            Some(windows_private_security_descriptor(false)?)
        } else {
            None
        };
        let sd_ptr = sd.as_ref().map_or(std::ptr::null_mut(), |g| g.0);
        let mut tmp = windows_nt_create_relative(
            parent,
            &tmp_name,
            NT_FILE_WRITE_DATA
                | NT_FILE_APPEND_DATA
                | NT_FILE_WRITE_ATTRIBUTES
                | NT_FILE_WRITE_EA
                | NT_FILE_READ_ATTRIBUTES
                | NT_DELETE
                | NT_READ_CONTROL
                | NT_SYNCHRONIZE,
            FILE_ATTRIBUTE_NORMAL,
            NT_FILE_CREATE,
            NT_FILE_NON_DIRECTORY_FILE
                | NT_FILE_OPEN_REPARSE_POINT
                | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            sd_ptr,
        )?;
        let res = (|| -> io::Result<()> {
            tmp.write_all(bytes)?;
            if let Some(perms) = preserved {
                tmp.set_permissions(perms)?;
            } else if let Some(mode) = unix_mode {
                set_file_mode(&tmp, mode)?;
            }
            windows_rename_relative(&tmp, parent, name, true)
        })();
        if res.is_err() {
            let _ = windows_delete_open_handle(&tmp);
        }
        res
    }
}

/// Recursively removes a directory beneath `parent` strictly relative to directory handles,
/// unlinking symlinks/reparse points without ever traversing into them.
pub(crate) fn remove_dir_all_at(parent: &File, name: &str) -> io::Result<()> {
    let sub = openat_dir_nofollow(parent, name)?;
    for (child, kind) in read_dir_entries_at(&sub)? {
        if kind == DirEntryKind::Dir {
            remove_dir_all_at(&sub, &child)?;
        } else {
            unlinkat_file(&sub, &child)?;
        }
    }
    drop(sub);
    unlinkat_dir(parent, name)
}

/// Reads the target of a direct child symlink beneath `parent`.
pub(crate) fn read_link_at(parent: &File, name: &str) -> io::Result<PathBuf> {
    if !is_single_normal_component(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid symlink name"));
    }
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let cstr = rustix::fs::readlinkat(parent, name, Vec::new()).map_err(io::Error::from)?;
        Ok(PathBuf::from(OsString::from_vec(cstr.into_bytes())))
    }
    #[cfg(windows)]
    {
        let dir = fd_access_path(parent)?;
        fs::read_link(dir.join(name))
    }
}

/// Atomically replaces `name` beneath `parent` with a symbolic link pointing to `target`.
pub(crate) fn replace_symlink_at(parent: &File, name: &str, target: &str) -> io::Result<()> {
    if !is_single_normal_component(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid symlink name"));
    }
    let tmp_name = format!(".ppm-lnk-{}", uuid::Uuid::new_v4().simple());
    #[cfg(unix)]
    {
        rustix::fs::symlinkat(target, parent, &tmp_name).map_err(io::Error::from)?;
        if let Err(e) = rustix::fs::renameat(parent, &tmp_name, parent, name).map_err(io::Error::from) {
            let _ = unlinkat_file(parent, &tmp_name);
            return Err(e);
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        let dir = fd_access_path(parent)?;
        let tmp = dir.join(&tmp_name);
        create_symlink(target, &tmp)?;
        if let Err(e) = fs::rename(&tmp, dir.join(name)) {
            let _ = fs::remove_file(&tmp).or_else(|_| fs::remove_dir(&tmp));
            return Err(e);
        }
        Ok(())
    }
}

/// Returns the hardlink count (`nlink`) of an opened file handle.
pub(crate) fn file_nlink(file: &File) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(file.metadata()?.nlink())
    }
    #[cfg(windows)]
    {
        Ok(windows_file_info(file)?.number_of_links as u64)
    }
}

/// Returns a stable `(device_or_volume, inode_or_file_index)` identity pair for an opened file handle.
pub(crate) fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata()?;
        Ok((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        let info = windows_file_info(file)?;
        let index = ((info.file_index_high as u64) << 32) | (info.file_index_low as u64);
        Ok((info.volume_serial_number as u64, index))
    }
}

/// Reads the `(device, inode)` identity of a regular file at `path` without following symlinks/reparse points.
pub(crate) fn path_identity_nofollow(path: &Path) -> io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = fs::symlink_metadata(path)?;
        if m.file_type().is_symlink() || !m.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
        }
        Ok((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        let f = open_regular_nofollow(path)?;
        if !f.metadata()?.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
        }
        file_identity(&f)
    }
}

/// Returns Unix-style permission bits (`0o777`) for git discard snapshots.
pub(crate) fn file_mode(meta: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        if meta.permissions().readonly() {
            0o444
        } else {
            0o644
        }
    }
}

/// Applies Unix-style permission bits (`0o777`) to an opened file (on Windows, toggles readonly).
pub(crate) fn set_file_mode(file: &File, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let mut perms = file.metadata()?.permissions();
        perms.set_readonly((mode & 0o222) == 0);
        file.set_permissions(perms)
    }
}

/// Creates a symbolic link at `link` pointing to `target` (used on Windows by `replace_symlink_at`).
#[cfg(windows)]
pub(crate) fn create_symlink(target: &str, link: &Path) -> io::Result<()> {
    let resolved = link
        .parent()
        .map(|p| p.join(target))
        .unwrap_or_else(|| PathBuf::from(target));
    if fs::metadata(&resolved).is_ok_and(|m| m.is_dir()) {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

/// Checked positive OS process ID (`1..=i32::MAX`), safe across Unix and Windows without wrapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ProcessId(std::num::NonZeroI32);

impl ProcessId {
    pub(crate) fn from_raw(raw: i32) -> Option<Self> {
        if raw <= 0 {
            None
        } else {
            std::num::NonZeroI32::new(raw).map(Self)
        }
    }

    pub(crate) fn from_u32(raw: u32) -> Option<Self> {
        i32::try_from(raw).ok().and_then(Self::from_raw)
    }

    pub(crate) fn from_i64(raw: i64) -> Option<Self> {
        i32::try_from(raw).ok().and_then(Self::from_raw)
    }

    pub(crate) fn as_raw_nonzero(self) -> std::num::NonZeroI32 {
        self.0
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn as_i32(self) -> i32 {
        self.0.get()
    }

    pub(crate) fn as_u32(self) -> u32 {
        self.0.get() as u32
    }
}

/// Returns true if `pid` is currently running and owned/queryable by this user (Unix `kill(pid, 0) == 0`;
/// Windows `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `GetExitCodeProcess == STILL_ACTIVE`).
pub(crate) fn pid_is_alive(pid: ProcessId) -> bool {
    #[cfg(unix)]
    {
        rustix::process::Pid::from_raw(pid.as_i32())
            .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
    }
    #[cfg(windows)]
    {
        windows_pid_status(pid.as_u32()) == WindowsPidStatus::Alive
    }
}

/// Returns true if `pid` exists (even if owned by another user: Unix `EPERM`, Windows `ERROR_ACCESS_DENIED`).
pub(crate) fn pid_exists(pid: ProcessId) -> bool {
    #[cfg(unix)]
    {
        let Some(p) = rustix::process::Pid::from_raw(pid.as_i32()) else {
            return false;
        };
        match rustix::process::test_kill_process(p) {
            Ok(()) => true,
            Err(e) => e != rustix::io::Errno::SRCH,
        }
    }
    #[cfg(windows)]
    {
        matches!(
            windows_pid_status(pid.as_u32()),
            WindowsPidStatus::Alive | WindowsPidStatus::AccessDenied
        )
    }
}

/// Requests graceful termination of `pid` (Unix `SIGTERM`; Windows `TerminateProcess`).
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn terminate_pid(pid: ProcessId) -> io::Result<()> {
    #[cfg(unix)]
    {
        let p = rustix::process::Pid::from_raw(pid.as_i32())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid PID"))?;
        rustix::process::kill_process(p, rustix::process::Signal::TERM).map_err(io::Error::from)
    }
    #[cfg(windows)]
    {
        windows_terminate_pid(pid.as_u32())
    }
}

/// Force-kills `pid` (Unix `SIGKILL`; Windows `TerminateProcess`).
pub(crate) fn kill_pid(pid: ProcessId) -> io::Result<()> {
    #[cfg(unix)]
    {
        let p = rustix::process::Pid::from_raw(pid.as_i32())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid PID"))?;
        rustix::process::kill_process(p, rustix::process::Signal::KILL).map_err(io::Error::from)
    }
    #[cfg(windows)]
    {
        windows_terminate_pid(pid.as_u32())
    }
}

/// Stable per-process birth identity used to detect PID reuse before sending signals.
/// - Linux: `(starttime_ticks, 0)` from `/proc/<pid>/stat` (field 22).
/// - macOS: `(pbi_start_tvsec, pbi_start_tvusec)` from `proc_pidinfo(PROC_PIDTBSDINFO)`.
/// - Other Unix: SHA-256 digest of `ps -o lstart=` (UTC).
/// - Windows: `(creation_time_100ns, 0)` from `GetProcessTimes` on the owned process handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ProcessBirth {
    primary: u64,
    secondary: u64,
}

impl ProcessBirth {
    pub(crate) fn encode(self) -> String {
        format!("{}:{}", self.primary, self.secondary)
    }

    pub(crate) fn decode(s: &str) -> Option<Self> {
        let (a, b) = s.split_once(':')?;
        Some(Self {
            primary: a.parse().ok()?,
            secondary: b.parse().ok()?,
        })
    }
}

/// Process handle pinned to a single process instance so command-line inspection, liveness checks,
/// termination, and kill escalation never target an unrelated replacement process after PID reuse.
///
/// - **Windows:** Holds one owned `HANDLE` opened once with
///   `PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE`; every query, wait, and
///   `TerminateProcess` operates exclusively on that handle (never a fresh `OpenProcess` by PID).
/// - **Linux:** Captures `/proc/<pid>/stat` `starttime` and opens a `pidfd` while verifying the
///   same `starttime` across `pidfd_open`; verifies birth identity before signals and signals via
///   `pidfd_send_signal` when available.
/// - **macOS / other Unix:** Captures microsecond `proc_pidinfo(PROC_PIDTBSDINFO)` birth time
///   (or `ps -o lstart=` on other Unix) and re-verifies birth identity after reading cmdline and
///   before every liveness check or signal.
pub(crate) struct PinnedProcess {
    #[cfg(unix)]
    pid: ProcessId,
    birth: ProcessBirth,
    #[cfg(target_os = "linux")]
    pidfd: Option<std::os::fd::OwnedFd>,
    #[cfg(windows)]
    handle: WindowsOwnedHandle,
}

impl PinnedProcess {
    /// Pins an existing live process by `pid`. Returns `None` if the process does not exist,
    /// has already exited (or is a zombie), cannot be opened with termination rights, or changed
    /// identity while opening.
    pub(crate) fn open(pid: ProcessId) -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            let raw_pid = rustix::process::Pid::from_raw(pid.as_i32())?;
            let birth1 = linux_process_birth_alive(pid)?;
            let pidfd =
                rustix::process::pidfd_open(raw_pid, rustix::process::PidfdFlags::empty()).ok();
            let birth2 = linux_process_birth_alive(pid)?;
            if birth1 != birth2 {
                return None;
            }
            Some(Self {
                pid,
                birth: birth1,
                pidfd,
            })
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            let birth = unix_non_linux_process_birth_alive(pid)?;
            Some(Self { pid, birth })
        }
        #[cfg(windows)]
        {
            const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
            const PROCESS_TERMINATE: u32 = 0x0001;
            const SYNCHRONIZE: u32 = 0x0010_0000;

            let handle = windows_open_process(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE,
                pid.as_u32(),
            )
            .ok()?;
            if !windows_handle_is_alive(handle.0) {
                return None;
            }
            let birth = windows_process_birth_handle(handle.0)?;
            Some(Self { birth, handle })
        }
    }

    pub(crate) fn birth(&self) -> ProcessBirth {
        self.birth
    }

    /// Reads the command-line argument vector of the pinned process, preserving exact argument
    /// boundaries (including paths containing spaces). Returns `None` if it exited or changed identity.
    pub(crate) fn cmdline_args(&self) -> Option<Vec<String>> {
        #[cfg(target_os = "linux")]
        {
            if !self.matches_birth_alive() {
                return None;
            }
            let bytes = fs::read(format!("/proc/{}/cmdline", self.pid.as_u32())).ok()?;
            if !self.matches_birth_alive() || bytes.is_empty() {
                return None;
            }
            let trimmed = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
            let args: Vec<String> = trimmed
                .split(|&b| b == 0)
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect();
            (!args.is_empty()).then_some(args)
        }
        #[cfg(target_os = "macos")]
        {
            if !self.matches_birth_alive() {
                return None;
            }
            let args = macos_process_cmdline_args(self.pid)?;
            if !self.matches_birth_alive() {
                return None;
            }
            Some(args)
        }
        #[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
        {
            // No exact NUL-separated argv source is available on other Unix targets without
            // fabricating token boundaries from `ps -o command=`. Fail closed so callers like
            // orphan cleanup never signal a process based on ambiguous argv.
            let _ = self.matches_birth_alive();
            None
        }
        #[cfg(windows)]
        {
            if !self.is_alive() {
                return None;
            }
            let raw = windows_process_cmdline_handle(self.handle.0)?;
            let args = parse_windows_cmdline(&raw);
            (!args.is_empty()).then_some(args)
        }
    }

    /// Returns true only if the exact pinned process instance is still running.
    pub(crate) fn is_alive(&self) -> bool {
        #[cfg(unix)]
        {
            self.matches_birth_alive() && pid_is_alive(self.pid)
        }
        #[cfg(windows)]
        {
            windows_handle_is_alive(self.handle.0)
                && windows_process_birth_handle(self.handle.0) == Some(self.birth)
        }
    }

    /// Requests graceful termination of the exact pinned process (`SIGTERM` on Unix;
    /// `TerminateProcess` through the owned handle on Windows). Refuses with `NotFound` if the
    /// process exited or its birth identity changed.
    pub(crate) fn terminate(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.send_unix_signal(rustix::process::Signal::TERM)
        }
        #[cfg(windows)]
        {
            if !self.is_alive() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "process exited or identity changed",
                ));
            }
            windows_terminate_handle(self.handle.0)
        }
    }

    /// Force-kills the exact pinned process (`SIGKILL` on Unix; `TerminateProcess` through the
    /// owned handle on Windows). Refuses with `NotFound` if the process exited or its birth
    /// identity changed.
    pub(crate) fn kill(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.send_unix_signal(rustix::process::Signal::KILL)
        }
        #[cfg(windows)]
        {
            if !self.is_alive() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "process exited or identity changed",
                ));
            }
            windows_terminate_handle(self.handle.0)
        }
    }

    #[cfg(unix)]
    fn matches_birth_alive(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            linux_process_birth_alive(self.pid) == Some(self.birth)
        }
        #[cfg(not(target_os = "linux"))]
        {
            unix_non_linux_process_birth_alive(self.pid) == Some(self.birth)
        }
    }

    #[cfg(unix)]
    fn send_unix_signal(&self, sig: rustix::process::Signal) -> io::Result<()> {
        if !self.matches_birth_alive() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "process exited or identity changed",
            ));
        }
        #[cfg(target_os = "linux")]
        if let Some(ref pidfd) = self.pidfd {
            return rustix::process::pidfd_send_signal(pidfd, sig).map_err(io::Error::from);
        }
        let raw = rustix::process::Pid::from_raw(self.pid.as_i32())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid PID"))?;
        rustix::process::kill_process(raw, sig).map_err(io::Error::from)
    }

    /// Test-only helper that simulates PID reuse by altering the recorded birth identity
    /// (and clearing `pidfd` on Linux so the birth-identity guard is exercised directly).
    #[cfg(test)]
    pub(crate) fn alter_birth_for_test(&mut self) {
        self.birth = ProcessBirth {
            primary: self.birth.primary.wrapping_add(1),
            secondary: self.birth.secondary.wrapping_add(1),
        };
        #[cfg(target_os = "linux")]
        {
            self.pidfd = None;
        }
    }
}

#[cfg(target_os = "linux")]
fn parse_linux_proc_stat(raw: &str) -> Option<(char, u64)> {
    let rparen = raw.rfind(')')?;
    let rest = raw.get(rparen + 1..)?.trim_start();
    let mut parts = rest.split_whitespace();
    let state = parts.next()?.chars().next()?;
    // After ')': field 3 (state) was consumed; field 22 (starttime) is the 19th remaining token (index 18).
    let starttime: u64 = parts.nth(18)?.parse().ok()?;
    Some((state, starttime))
}

#[cfg(target_os = "linux")]
fn linux_process_birth_alive(pid: ProcessId) -> Option<ProcessBirth> {
    let raw = fs::read_to_string(format!("/proc/{}/stat", pid.as_u32())).ok()?;
    let (state, starttime) = parse_linux_proc_stat(&raw)?;
    if matches!(state, 'Z' | 'X') {
        return None;
    }
    Some(ProcessBirth {
        primary: starttime,
        secondary: 0,
    })
}

#[cfg(target_os = "macos")]
fn unix_non_linux_process_birth_alive(pid: ProcessId) -> Option<ProcessBirth> {
    use std::ffi::c_void;

    const PROC_PIDTBSDINFO: i32 = 3;
    const SZOMB: u32 = 5;

    #[repr(C)]
    struct ProcBsdInfo {
        pbi_flags: u32,
        pbi_status: u32,
        pbi_xstatus: u32,
        pbi_pid: u32,
        pbi_ppid: u32,
        pbi_uid: u32,
        pbi_gid: u32,
        pbi_ruid: u32,
        pbi_rgid: u32,
        pbi_svuid: u32,
        pbi_svgid: u32,
        rfu_1: u32,
        pbi_comm: [u8; 16],
        pbi_name: [u8; 32],
        pbi_nfiles: u32,
        pbi_pgid: u32,
        pbi_pjobc: u32,
        e_tdev: u32,
        e_tpgid: u32,
        pbi_nice: i32,
        pbi_start_tvsec: u64,
        pbi_start_tvusec: u64,
    }
    const _: () = assert!(std::mem::size_of::<ProcBsdInfo>() == 136);

    extern "C" {
        fn proc_pidinfo(
            pid: i32,
            flavor: i32,
            arg: u64,
            buffer: *mut c_void,
            buffersize: i32,
        ) -> i32;
    }

    let mut info: ProcBsdInfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<ProcBsdInfo>() as i32;
    let rc = unsafe {
        proc_pidinfo(
            pid.as_i32(),
            PROC_PIDTBSDINFO,
            0,
            &mut info as *mut ProcBsdInfo as *mut c_void,
            size,
        )
    };
    if rc != size || info.pbi_pid != pid.as_u32() || info.pbi_status == SZOMB {
        return None;
    }
    Some(ProcessBirth {
        primary: info.pbi_start_tvsec,
        secondary: info.pbi_start_tvusec,
    })
}

#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
fn unix_non_linux_process_birth_alive(pid: ProcessId) -> Option<ProcessBirth> {
    use sha2::{Digest, Sha256};

    let out = std::process::Command::new("ps")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-p", &pid.as_u32().to_string(), "-o", "stat=,lstart="])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let mut parts = line.splitn(2, char::is_whitespace);
    let stat = parts.next()?.trim();
    let lstart = parts.next()?.trim();
    if stat.is_empty() || stat.starts_with('Z') || lstart.is_empty() {
        return None;
    }
    let digest = Sha256::digest(lstart.as_bytes());
    let primary = u64::from_le_bytes(digest[0..8].try_into().ok()?);
    let secondary = u64::from_le_bytes(digest[8..16].try_into().ok()?);
    Some(ProcessBirth { primary, secondary })
}

#[cfg(target_os = "macos")]
fn macos_process_cmdline_args(pid: ProcessId) -> Option<Vec<String>> {
    use std::ffi::c_void;

    const CTL_KERN: i32 = 1;
    const KERN_PROCARGS2: i32 = 49;

    extern "C" {
        fn sysctl(
            name: *const i32,
            namelen: u32,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *const c_void,
            newlen: usize,
        ) -> i32;
    }

    let mib = [CTL_KERN, KERN_PROCARGS2, pid.as_i32()];
    let mut len: usize = 0;
    if unsafe {
        sysctl(
            mib.as_ptr(),
            mib.len() as u32,
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null(),
            0,
        )
    } != 0
        || len < 4
        || len > 4 * 1024 * 1024
    {
        return None;
    }
    let mut buf = vec![0u8; len];
    if unsafe {
        sysctl(
            mib.as_ptr(),
            mib.len() as u32,
            buf.as_mut_ptr() as *mut c_void,
            &mut len,
            std::ptr::null(),
            0,
        )
    } != 0
    {
        return None;
    }
    buf.truncate(len);
    parse_macos_procargs2(&buf)
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_procargs2(buf: &[u8]) -> Option<Vec<String>> {
    if buf.len() < 4 {
        return None;
    }
    let argc = i32::from_ne_bytes(buf[..4].try_into().ok()?);
    if argc <= 0 || argc > 65_536 {
        return None;
    }
    let mut i = 4usize;
    while i < buf.len() && buf[i] != 0 {
        i += 1;
    }
    while i < buf.len() && buf[i] == 0 {
        i += 1;
    }
    let mut args = Vec::with_capacity(argc as usize);
    for _ in 0..argc {
        if i >= buf.len() {
            break;
        }
        let start = i;
        while i < buf.len() && buf[i] != 0 {
            i += 1;
        }
        args.push(String::from_utf8_lossy(&buf[start..i]).into_owned());
        if i < buf.len() {
            i += 1;
        }
    }
    (!args.is_empty()).then_some(args)
}

#[cfg(any(windows, test))]
fn parse_windows_cmdline(cmd: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut chars = cmd.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch == ' ' || ch == '\t' {
            chars.next();
            continue;
        }
        let mut arg = String::new();
        let mut in_quotes = false;
        while let Some(&c) = chars.peek() {
            if !in_quotes && (c == ' ' || c == '\t') {
                break;
            }
            if c == '\\' {
                let mut slashes = 0usize;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    slashes += 1;
                }
                if chars.peek() == Some(&'"') {
                    for _ in 0..(slashes / 2) {
                        arg.push('\\');
                    }
                    if slashes % 2 == 1 {
                        chars.next();
                        arg.push('"');
                    } else {
                        chars.next();
                        in_quotes = !in_quotes;
                    }
                } else {
                    for _ in 0..slashes {
                        arg.push('\\');
                    }
                }
            } else if c == '"' {
                chars.next();
                if in_quotes && chars.peek() == Some(&'"') {
                    chars.next();
                    arg.push('"');
                } else {
                    in_quotes = !in_quotes;
                }
            } else {
                chars.next();
                arg.push(c);
            }
        }
        args.push(arg);
    }
    args
}

/// Creates `path` and any missing parent directories with owner-only privacy (`0700` on Unix;
/// protected owner-only DACL at creation time on Windows).
pub(crate) fn create_dir_all_private_0700(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).recursive(true).create(path)
    }
    #[cfg(windows)]
    {
        windows_create_dir_all_private(path)
    }
}

/// Reads the `(device_or_volume, inode_or_file_index)` identity of `path` (following symlinks,
/// matching `std::fs::metadata` semantics on Unix and opening with `FILE_SHARE_ALL` on Windows).
pub(crate) fn file_identity_from_path(path: &Path) -> io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = fs::metadata(path)?;
        Ok((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let f = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        file_identity(&f)
    }
}

/// Returns the current Unix UID, or `None` on Windows.
pub(crate) fn current_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        Some(rustix::process::getuid().as_raw())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Returns true if the current process runs as root (Unix UID 0; always false on Windows).
pub(crate) fn is_root_user() -> bool {
    #[cfg(unix)]
    {
        rustix::process::getuid().is_root()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Returns the parent process ID, when available.
pub(crate) fn parent_pid() -> Option<i64> {
    #[cfg(unix)]
    {
        rustix::process::getppid().map(|p| p.as_raw_nonzero().get() as i64)
    }
    #[cfg(windows)]
    {
        windows_parent_pid()
    }
}

/// Returns `(total_mb, free_available_mb)` for the filesystem holding `path`.
pub(crate) fn disk_space_mb(path: &str) -> Option<(i64, i64)> {
    const MB_F64: f64 = 1024.0 * 1024.0;
    #[cfg(unix)]
    {
        let s = rustix::fs::statvfs(path).ok()?;
        let bsize = if s.f_frsize > 0 { s.f_frsize } else { s.f_bsize };
        let total_mb = ((s.f_blocks as f64 * bsize as f64) / MB_F64).round() as i64;
        let free_mb = ((s.f_bavail as f64 * bsize as f64) / MB_F64).round() as i64;
        Some((total_mb, free_mb))
    }
    #[cfg(windows)]
    {
        let (total_bytes, free_bytes) = windows_disk_space_bytes(path)?;
        let total_mb = (total_bytes as f64 / MB_F64).round() as i64;
        let free_mb = (free_bytes as f64 / MB_F64).round() as i64;
        Some((total_mb, free_mb))
    }
}

/// Returns true if `path` is owned by the current user (Unix `uid == geteuid()`;
/// Windows `GetNamedSecurityInfoW` owner SID matches the current process token user SID).
pub(crate) fn is_path_owned_by_current_user(path: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(fs::metadata(path)?.uid() == rustix::process::geteuid().as_raw())
    }
    #[cfg(windows)]
    {
        windows_path_owned_by_current_user(path)
    }
}

/// Principal classification of a Windows DACL ACE for handle privacy checks.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowsAcePrincipal {
    CurrentUser,
    LocalSystem,
    Other,
}

/// ACE type classification for Windows handle privacy checks.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowsAceKind {
    AccessAllowed,
    AccessDenied,
    Other,
}

/// Decoded ACE entry evaluated by [`evaluate_windows_dacl_privacy`].
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowsDaclAce {
    pub(crate) kind: WindowsAceKind,
    pub(crate) principal: WindowsAcePrincipal,
}

/// Result of checking a Windows file or directory handle's owner SID and DACL.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowsPrivacyCheck {
    Private,
    NotOwnedByCurrentUser,
    ReadableByOthers,
}

/// Evaluates whether a Windows security descriptor is private to the current user (and
/// `LOCAL_SYSTEM`):
/// - Owner SID must match the current user.
/// - A non-NULL DACL must be present (`SE_DACL_PRESENT` with non-null `PACL`; a NULL or absent
///   DACL grants full access to everyone and is refused).
/// - Every ACE must be `ACCESS_DENIED_ACE_TYPE`, or `ACCESS_ALLOWED_ACE_TYPE` granted solely to
///   `CurrentUser` or `LocalSystem`. Any allow ACE for another principal (e.g. Everyone, Users,
///   Authenticated Users, Administrators, another user) or any unrecognized/object/callback ACE
///   type fails closed as [`WindowsPrivacyCheck::ReadableByOthers`].
#[cfg(any(windows, test))]
pub(crate) fn evaluate_windows_dacl_privacy(
    owner_matches_current_user: bool,
    dacl_present: bool,
    dacl_is_null: bool,
    aces: &[WindowsDaclAce],
) -> WindowsPrivacyCheck {
    if !owner_matches_current_user {
        return WindowsPrivacyCheck::NotOwnedByCurrentUser;
    }
    if !dacl_present || dacl_is_null {
        return WindowsPrivacyCheck::ReadableByOthers;
    }
    for ace in aces {
        match ace.kind {
            WindowsAceKind::AccessDenied => {}
            WindowsAceKind::AccessAllowed => {
                if !matches!(
                    ace.principal,
                    WindowsAcePrincipal::CurrentUser | WindowsAcePrincipal::LocalSystem
                ) {
                    return WindowsPrivacyCheck::ReadableByOthers;
                }
            }
            WindowsAceKind::Other => return WindowsPrivacyCheck::ReadableByOthers,
        }
    }
    WindowsPrivacyCheck::Private
}

#[cfg(windows)]
#[path = "platform_admin_owner_repair.rs"]
mod admin_owner_repair;
#[cfg(windows)]
pub(crate) use admin_owner_repair::repair_admin_owned_private_path;
#[cfg(all(windows, test))]
pub(crate) use admin_owner_repair::test_set_path_owner_sid;

/// Inspects an already-opened `file` (or directory) handle's owner SID and DACL without any
/// pathname TOCTOU, refusing non-owner handles, NULL/missing DACLs, and any allow ACE for a
/// principal other than the current user or `LOCAL_SYSTEM`.
#[cfg(windows)]
pub(crate) fn check_file_privacy(file: &File) -> io::Result<WindowsPrivacyCheck> {
    windows_check_file_privacy(file)
}

/// Sends a named POSIX signal (`TERM`, `KILL`, `STOP`, `CONT`, `HUP`, `INT`, `USR1`, `USR2`).
/// On Windows, `TERM` and `KILL` terminate the target process and POSIX-only signals return `Unsupported`.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn send_named_signal(pid: ProcessId, sig_name: &str) -> io::Result<()> {
    #[cfg(unix)]
    {
        let raw = rustix::process::Pid::from_raw(pid.as_i32())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid PID"))?;
        let sig = match sig_name {
            "TERM" => rustix::process::Signal::TERM,
            "KILL" => rustix::process::Signal::KILL,
            "STOP" => rustix::process::Signal::STOP,
            "CONT" => rustix::process::Signal::CONT,
            "HUP" => rustix::process::Signal::HUP,
            "INT" => rustix::process::Signal::INT,
            "USR1" => rustix::process::Signal::USR1,
            "USR2" => rustix::process::Signal::USR2,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unsupported signal {sig_name}"),
                ));
            }
        };
        rustix::process::kill_process(raw, sig).map_err(io::Error::from)
    }
    #[cfg(windows)]
    {
        match sig_name {
            "TERM" | "KILL" => windows_terminate_pid(pid.as_u32()),
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("POSIX signal SIG{sig_name} is not supported on Windows"),
            )),
        }
    }
}

/// Sends `SIGUSR1` on Unix.
#[cfg(unix)]
pub(crate) fn signal_usr1(pid: ProcessId) -> io::Result<()> {
    send_named_signal(pid, "USR1")
}

/// Sends `SIGUSR2` on Unix.
#[cfg(unix)]
pub(crate) fn signal_usr2(pid: ProcessId) -> io::Result<()> {
    send_named_signal(pid, "USR2")
}

/// Opens `path` for append, creating it with owner-only permissions (`0600` on Unix;
/// protected owner-only DACL at creation time on Windows).
pub(crate) fn open_append_create_private_0600(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(path)
    }
    #[cfg(windows)]
    {
        windows_open_append_create_private(path)
    }
}

/// Atomically publishes `bytes` into `target_name` directly beneath the already-opened directory
/// handle `dir_handle` with owner-only privacy (`0600` / protected owner+SYSTEM DACL) ONLY if
/// `target_name` does not already exist (first winner wins).
///
/// - **Linux:** fd-relative `openat(O_CREAT | O_EXCL | O_NOFOLLOW, 0600)` + `sync_all` +
///   `renameat2(RENAME_NOREPLACE)` relative to `dir_handle` + `dir_handle.sync_all()`.
/// - **Other Unix:** fd-relative `openat(O_CREAT | O_EXCL | O_NOFOLLOW, 0600)` + `sync_all` +
///   `linkat` + `unlinkat` relative to `dir_handle` + `dir_handle.sync_all()`.
/// - **Windows:** handle-relative `NtCreateFile(RootDirectory = dir_handle, FILE_CREATE, private_sd)`
///   + `sync_all` + `NtSetInformationFile(FileRenameInformation, ReplaceIfExists=0, RootDirectory)`,
///   deleting the temp via its open handle on race or failure.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn map_posix_publish_noreplace_errno(e: rustix::io::Errno) -> io::Result<()> {
    use rustix::io::Errno;
    match e {
        Errno::EXIST => Ok(()),
        Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This filesystem cannot publish the database key atomically (rename without replacing)",
        )),
        // On Darwin ENOTSUP (45) is distinct from EOPNOTSUPP (102) and is what
        // renameatx_np(2) returns when the filesystem lacks RENAME_EXCL support.
        #[cfg(target_os = "macos")]
        Errno::NOTSUP => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This filesystem cannot publish the database key atomically (rename without replacing)",
        )),
        other => Err(other.into()),
    }
}

pub(crate) fn publish_noreplace_in_dir(
    dir_handle: &File,
    target_name: &str,
    bytes: &[u8],
) -> io::Result<()> {
    if !is_single_normal_component(target_name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid target file name",
        ));
    }
    let tmp_name = format!(".db-key-{}.tmp", &uuid::Uuid::new_v4().simple().to_string()[..16]);

    #[cfg(unix)]
    {
        use rustix::fs::{openat, unlinkat, AtFlags, Mode, OFlags};
        let fd = openat(
            dir_handle,
            &tmp_name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(io::Error::from)?;
        let mut file = File::from(fd);
        let written = file.write_all(bytes).and_then(|_| file.sync_all());
        drop(file);
        let published = written.and_then(|_| {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                use rustix::fs::{renameat_with, RenameFlags};
                match renameat_with(
                    dir_handle,
                    &tmp_name,
                    dir_handle,
                    target_name,
                    RenameFlags::NOREPLACE,
                ) {
                    Ok(()) => Ok(()),
                    Err(e) => map_posix_publish_noreplace_errno(e),
                }
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                use rustix::fs::linkat;
                match linkat(
                    dir_handle,
                    &tmp_name,
                    dir_handle,
                    target_name,
                    AtFlags::empty(),
                ) {
                    Ok(()) => Ok(()),
                    Err(e) if e == rustix::io::Errno::EXIST => Ok(()),
                    Err(e) => Err(e.into()),
                }
            }
        });
        let _ = unlinkat(dir_handle, &tmp_name, AtFlags::empty());
        published?;
        dir_handle.sync_all()
    }
    #[cfg(windows)]
    {
        let sd = windows_private_security_descriptor(false)?;
        let mut tmp = windows_nt_create_relative(
            dir_handle,
            &tmp_name,
            NT_FILE_WRITE_DATA
                | NT_FILE_APPEND_DATA
                | NT_FILE_WRITE_ATTRIBUTES
                | NT_FILE_WRITE_EA
                | NT_FILE_READ_ATTRIBUTES
                | NT_DELETE
                | NT_READ_CONTROL
                | NT_SYNCHRONIZE,
            FILE_ATTRIBUTE_NORMAL,
            NT_FILE_CREATE,
            NT_FILE_NON_DIRECTORY_FILE
                | NT_FILE_OPEN_REPARSE_POINT
                | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            sd.0,
        )?;
        let written = tmp.write_all(bytes).and_then(|_| tmp.sync_all());
        let published = written.and_then(|_| {
            match windows_rename_relative(&tmp, dir_handle, target_name, false) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
                Err(e) => Err(e),
            }
        });
        match published {
            Ok(true) => Ok(()),
            Ok(false) => {
                // Lost a race to another initializer: remove our unused temp file via its open handle.
                let _ = windows_delete_open_handle(&tmp);
                Ok(())
            }
            Err(e) => {
                let _ = windows_delete_open_handle(&tmp);
                Err(e)
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn publish_noreplace_at(dir: &Path, target_name: &str, bytes: &[u8]) -> io::Result<()> {
    let dir_handle = open_dir_nofollow(dir)?;
    publish_noreplace_in_dir(&dir_handle, target_name, bytes)
}

/// Applies a Unix mode (`0o755`, etc.) to `path`; on Windows clears readonly so staged files remain writable.
pub(crate) fn set_path_mode_unix_or_writable(path: &Path, unix_mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(unix_mode))
    }
    #[cfg(not(unix))]
    {
        let _ = unix_mode;
        let mut perms = fs::metadata(path)?.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            fs::set_permissions(path, perms)?;
        }
        Ok(())
    }
}

/// Copies permissions from `src_meta` onto `dst` ensuring at least `min_unix_bits` on Unix;
/// on Windows clears readonly so staged web files/dirs remain writable during swaps and rollbacks.
pub(crate) fn stage_path_mode_with_min(
    src_meta: &fs::Metadata,
    dst: &Path,
    min_unix_bits: u32,
) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = (src_meta.permissions().mode() & 0o777) | min_unix_bits;
        fs::set_permissions(dst, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (src_meta, min_unix_bits);
        set_path_mode_unix_or_writable(dst, 0)
    }
}

/// Creates a single-instance, local-only, owner-private Windows Named Pipe server.
#[cfg(windows)]
pub(crate) fn create_private_named_pipe(
    name: &str,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use std::ffi::c_void;
    use tokio::net::windows::named_pipe::ServerOptions;

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    let sd = windows_private_security_descriptor(false)?;
    let mut sa = SecurityAttributes {
        n_length: std::mem::size_of::<SecurityAttributes>() as u32,
        lp_security_descriptor: sd.0,
        b_inherit_handle: 0,
    };
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                name,
                &mut sa as *mut SecurityAttributes as *mut c_void,
            )
    }
}

// ---- Windows Win32 / NT FFI helpers ----

#[cfg(windows)]
const NT_FILE_LIST_DIRECTORY: u32 = 0x0000_0001;
#[cfg(windows)]
const NT_FILE_READ_DATA: u32 = 0x0000_0001;
#[cfg(windows)]
const NT_FILE_WRITE_DATA: u32 = 0x0000_0002;
#[cfg(windows)]
const NT_FILE_APPEND_DATA: u32 = 0x0000_0004;
#[cfg(windows)]
const NT_FILE_READ_EA: u32 = 0x0000_0008;
#[cfg(windows)]
const NT_FILE_WRITE_EA: u32 = 0x0000_0010;
#[cfg(windows)]
const NT_FILE_TRAVERSE: u32 = 0x0000_0020;
#[cfg(windows)]
const NT_FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
#[cfg(windows)]
const NT_FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
#[cfg(windows)]
const NT_DELETE: u32 = 0x0001_0000;
#[cfg(windows)]
const NT_READ_CONTROL: u32 = 0x0002_0000;
#[cfg(windows)]
const NT_SYNCHRONIZE: u32 = 0x0010_0000;

#[cfg(windows)]
const NT_FILE_OPEN: u32 = 1;
#[cfg(windows)]
const NT_FILE_CREATE: u32 = 2;

#[cfg(windows)]
const NT_FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
#[cfg(windows)]
const NT_FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
#[cfg(windows)]
const NT_FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
#[cfg(windows)]
const NT_FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const NT_OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;

#[cfg(windows)]
const NT_FILE_RENAME_INFORMATION: u32 = 10;
#[cfg(windows)]
const NT_FILE_DISPOSITION_INFORMATION: u32 = 13;
#[cfg(windows)]
const NT_FILE_DISPOSITION_INFORMATION_EX: u32 = 64;
#[cfg(windows)]
const NT_FILE_RENAME_INFORMATION_EX: u32 = 65;

#[cfg(windows)]
const NT_FILE_DISPOSITION_DELETE: u32 = 0x0000_0001;
#[cfg(windows)]
const NT_FILE_DISPOSITION_POSIX_SEMANTICS: u32 = 0x0000_0002;
#[cfg(windows)]
const NT_FILE_RENAME_REPLACE_IF_EXISTS: u32 = 0x0000_0001;
#[cfg(windows)]
const NT_FILE_RENAME_POSIX_SEMANTICS: u32 = 0x0000_0002;

#[cfg(windows)]
const NT_STATUS_INVALID_INFO_CLASS: i32 = 0xC000_0003u32 as i32;
#[cfg(windows)]
const NT_STATUS_INVALID_PARAMETER: i32 = 0xC000_000Du32 as i32;
#[cfg(windows)]
const NT_STATUS_FILE_IS_A_DIRECTORY: i32 = 0xC000_00BAu32 as i32;
#[cfg(windows)]
const NT_STATUS_NOT_SUPPORTED: i32 = 0xC000_00BBu32 as i32;

#[cfg(windows)]
#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

#[cfg(windows)]
#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: *mut std::ffi::c_void,
    object_name: *mut UnicodeString,
    attributes: u32,
    security_descriptor: *mut std::ffi::c_void,
    security_quality_of_service: *mut std::ffi::c_void,
}

#[cfg(windows)]
#[repr(C)]
struct IoStatusBlock {
    status_or_pointer: usize,
    information: usize,
}

#[cfg(windows)]
#[repr(C)]
struct FileRenameInfo {
    flags: u32,
    root_directory: *mut std::ffi::c_void,
    file_name_length: u32,
    file_name: [u16; 1],
}

#[cfg(windows)]
#[repr(C)]
struct FileFullDirInfo {
    next_entry_offset: u32,
    file_index: u32,
    creation_time: i64,
    last_access_time: i64,
    last_write_time: i64,
    change_time: i64,
    end_of_file: i64,
    allocation_size: i64,
    file_attributes: u32,
    file_name_length: u32,
    ea_size: u32,
    file_name: [u16; 1],
}

#[cfg(windows)]
struct LocalMemGuard(*mut std::ffi::c_void);
#[cfg(windows)]
impl Drop for LocalMemGuard {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn LocalFree(hMem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        }
        if !self.0.is_null() {
            unsafe {
                LocalFree(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn windows_ntstatus_to_io_error(status: i32) -> io::Result<()> {
    if status >= 0 {
        return Ok(());
    }
    if status == NT_STATUS_FILE_IS_A_DIRECTORY {
        return Err(io::Error::new(io::ErrorKind::IsADirectory, "is a directory"));
    }
    const ERROR_MR_MID_NOT_FOUND: u32 = 317;
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlNtStatusToDosError(status: i32) -> u32;
    }
    let dos = unsafe { RtlNtStatusToDosError(status) };
    if dos == 0 || dos == ERROR_MR_MID_NOT_FOUND {
        Err(io::Error::other(format!("NTSTATUS 0x{:08x}", status as u32)))
    } else {
        Err(io::Error::from_raw_os_error(dos as i32))
    }
}

#[cfg(windows)]
fn windows_nt_create_relative(
    parent: &File,
    name: &str,
    desired_access: u32,
    file_attributes: u32,
    create_disposition: u32,
    create_options: u32,
    security_descriptor: *mut std::ffi::c_void,
) -> io::Result<File> {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    if !is_single_normal_component(name) || name.contains(':') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Windows filename component",
        ));
    }
    let name_w: Vec<u16> = name.encode_utf16().collect();
    let byte_len = name_w
        .len()
        .checked_mul(2)
        .and_then(|n| u16::try_from(n).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "filename too long"))?;
    if byte_len == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty filename"));
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtCreateFile(
            file_handle: *mut *mut c_void,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
            io_status_block: *mut IoStatusBlock,
            allocation_size: *mut i64,
            file_attributes: u32,
            share_access: u32,
            create_disposition: u32,
            create_options: u32,
            ea_buffer: *mut c_void,
            ea_length: u32,
        ) -> i32;
    }

    let mut uname = UnicodeString {
        length: byte_len,
        maximum_length: byte_len,
        buffer: name_w.as_ptr() as *mut u16,
    };
    let mut oa = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: parent.as_raw_handle(),
        object_name: &mut uname,
        attributes: NT_OBJ_CASE_INSENSITIVE,
        security_descriptor,
        security_quality_of_service: std::ptr::null_mut(),
    };
    let mut iosb = IoStatusBlock {
        status_or_pointer: 0,
        information: 0,
    };
    let mut handle: *mut c_void = std::ptr::null_mut();
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            desired_access,
            &mut oa,
            &mut iosb,
            std::ptr::null_mut(),
            file_attributes,
            FILE_SHARE_ALL,
            create_disposition,
            create_options,
            std::ptr::null_mut(),
            0,
        )
    };
    drop(name_w);
    windows_ntstatus_to_io_error(status)?;
    if handle.is_null() || handle == (-1isize as *mut c_void) {
        return Err(io::Error::other("NtCreateFile returned invalid handle"));
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

#[cfg(windows)]
fn windows_delete_open_handle(file: &File) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "ntdll")]
    extern "system" {
        fn NtSetInformationFile(
            file_handle: *mut c_void,
            io_status_block: *mut IoStatusBlock,
            file_information: *mut c_void,
            length: u32,
            file_information_class: u32,
        ) -> i32;
    }

    let mut iosb = IoStatusBlock {
        status_or_pointer: 0,
        information: 0,
    };
    let mut flags: u32 = NT_FILE_DISPOSITION_DELETE | NT_FILE_DISPOSITION_POSIX_SEMANTICS;
    let mut status = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut iosb,
            &mut flags as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
            NT_FILE_DISPOSITION_INFORMATION_EX,
        )
    };
    if matches!(
        status,
        NT_STATUS_INVALID_INFO_CLASS | NT_STATUS_NOT_SUPPORTED | NT_STATUS_INVALID_PARAMETER
    ) {
        let mut del: u8 = 1;
        status = unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut iosb,
                &mut del as *mut u8 as *mut c_void,
                std::mem::size_of::<u8>() as u32,
                NT_FILE_DISPOSITION_INFORMATION,
            )
        };
    }
    windows_ntstatus_to_io_error(status)
}

#[cfg(windows)]
fn windows_rename_relative(
    file: &File,
    parent: &File,
    target_name: &str,
    replace_if_exists: bool,
) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    if !is_single_normal_component(target_name) || target_name.contains(':') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Windows target name",
        ));
    }
    let name_w: Vec<u16> = target_name.encode_utf16().collect();
    let name_bytes = name_w
        .len()
        .checked_mul(2)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target name too long"))?;
    if name_bytes == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty target name"));
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtSetInformationFile(
            file_handle: *mut c_void,
            io_status_block: *mut IoStatusBlock,
            file_information: *mut c_void,
            length: u32,
            file_information_class: u32,
        ) -> i32;
    }

    let name_offset = std::mem::offset_of!(FileRenameInfo, file_name);
    let total_bytes = (name_offset + name_bytes as usize).max(std::mem::size_of::<FileRenameInfo>());
    let total_u32 = u32::try_from(total_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "rename info too large"))?;
    let words = total_bytes.div_ceil(std::mem::size_of::<usize>());
    let mut buf = vec![0usize; words];
    let base = buf.as_mut_ptr() as *mut u8;

    let write_header = |flags: u32, base_ptr: *mut u8| unsafe {
        let info = base_ptr as *mut FileRenameInfo;
        std::ptr::addr_of_mut!((*info).flags).write(flags);
        std::ptr::addr_of_mut!((*info).root_directory).write(parent.as_raw_handle());
        std::ptr::addr_of_mut!((*info).file_name_length).write(name_bytes);
        let dst = base_ptr.add(name_offset);
        std::ptr::copy_nonoverlapping(name_w.as_ptr() as *const u8, dst, name_bytes as usize);
    };

    let mut iosb = IoStatusBlock {
        status_or_pointer: 0,
        information: 0,
    };
    let ex_flags = if replace_if_exists {
        NT_FILE_RENAME_REPLACE_IF_EXISTS | NT_FILE_RENAME_POSIX_SEMANTICS
    } else {
        NT_FILE_RENAME_POSIX_SEMANTICS
    };
    write_header(ex_flags, base);
    let mut status = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut iosb,
            base as *mut c_void,
            total_u32,
            NT_FILE_RENAME_INFORMATION_EX,
        )
    };
    if matches!(
        status,
        NT_STATUS_INVALID_INFO_CLASS | NT_STATUS_NOT_SUPPORTED | NT_STATUS_INVALID_PARAMETER
    ) {
        write_header(u32::from(replace_if_exists), base);
        status = unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut iosb,
                base as *mut c_void,
                total_u32,
                NT_FILE_RENAME_INFORMATION,
            )
        };
    }
    windows_ntstatus_to_io_error(status)
}

#[cfg(windows)]
fn windows_read_dir_entries_handle(dir: &File) -> io::Result<Vec<(String, DirEntryKind)>> {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;

    const FILE_FULL_DIRECTORY_INFO_CLASS: u32 = 14;
    const FILE_FULL_DIRECTORY_RESTART_INFO_CLASS: u32 = 15;
    const ERROR_NO_MORE_FILES: i32 = 18;
    const ERROR_HANDLE_EOF: i32 = 38;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandleEx(
            hFile: *mut c_void,
            file_information_class: u32,
            lp_file_information: *mut c_void,
            dw_buffer_size: u32,
        ) -> i32;
    }

    let mut buf = vec![0u64; 2048];
    let buf_bytes = buf.len() * std::mem::size_of::<u64>();
    let name_offset = std::mem::offset_of!(FileFullDirInfo, file_name);
    let mut out = Vec::new();
    let mut first = true;

    loop {
        let class = if first {
            FILE_FULL_DIRECTORY_RESTART_INFO_CLASS
        } else {
            FILE_FULL_DIRECTORY_INFO_CLASS
        };
        first = false;
        let ok = unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle(),
                class,
                buf.as_mut_ptr() as *mut c_void,
                buf_bytes as u32,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if matches!(err.raw_os_error(), Some(ERROR_NO_MORE_FILES) | Some(ERROR_HANDLE_EOF)) {
                break;
            }
            return Err(err);
        }

        let raw = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, buf_bytes) };
        let mut offset = 0usize;
        loop {
            if offset + name_offset > raw.len() {
                break;
            }
            let entry = unsafe { &*(raw.as_ptr().add(offset) as *const FileFullDirInfo) };
            let next_delta = entry.next_entry_offset as usize;
            let attrs = entry.file_attributes;
            let name_len = entry.file_name_length as usize;
            let name_start = offset + name_offset;
            let name_end = name_start.saturating_add(name_len);
            if name_end <= raw.len() && name_len % 2 == 0 {
                let mut units = Vec::with_capacity(name_len / 2);
                for chunk in raw[name_start..name_end].chunks_exact(2) {
                    units.push(u16::from_ne_bytes([chunk[0], chunk[1]]));
                }
                if let Some(name) = OsString::from_wide(&units).to_str() {
                    if name != "." && name != ".." {
                        let kind = if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                            DirEntryKind::Symlink
                        } else if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                            DirEntryKind::Dir
                        } else {
                            DirEntryKind::File
                        };
                        out.push((name.to_owned(), kind));
                    }
                }
            }
            if next_delta == 0 {
                break;
            }
            match offset.checked_add(next_delta) {
                Some(next) if next < raw.len() => offset = next,
                _ => break,
            }
        }
    }
    Ok(out)
}

#[cfg(windows)]
fn windows_file_info(
    file: &File,
) -> io::Result<crate::storage::platform_win::ByHandleFileInformation> {
    crate::storage::platform_win::file_info_by_handle(file)
}

#[cfg(windows)]
fn windows_final_path_from_handle(file: &File) -> io::Result<PathBuf> {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;

    const VOLUME_NAME_DOS: u32 = 0x0;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFinalPathNameByHandleW(
            hFile: *mut c_void,
            lpszFilePath: *mut u16,
            cchFilePath: u32,
            dwFlags: u32,
        ) -> u32;
    }

    let handle = file.as_raw_handle();
    let mut cap =
        unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, VOLUME_NAME_DOS) };
    if cap == 0 {
        return Err(io::Error::last_os_error());
    }
    for _ in 0..2 {
        let mut buf = vec![0u16; cap as usize + 1];
        let written = unsafe {
            GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, VOLUME_NAME_DOS)
        };
        if written == 0 {
            return Err(io::Error::last_os_error());
        }
        if (written as usize) < buf.len() {
            let raw = OsString::from_wide(&buf[..written as usize]);
            return Ok(PathBuf::from(strip_windows_verbatim(&raw.to_string_lossy())));
        }
        cap = written;
    }
    Err(io::Error::other("final path changed during query"))
}

#[cfg(windows)]
struct WindowsCurrentUserSid {
    buf: Vec<usize>,
    sid_offset: usize,
}

#[cfg(windows)]
impl WindowsCurrentUserSid {
    fn as_ptr(&self) -> *mut std::ffi::c_void {
        unsafe { (self.buf.as_ptr() as *const u8).add(self.sid_offset) as *mut std::ffi::c_void }
    }
}

#[cfg(windows)]
fn windows_current_user_sid() -> io::Result<WindowsCurrentUserSid> {
    use std::ffi::c_void;

    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER_CLASS: u32 = 1;

    #[repr(C)]
    struct SidAndAttributes {
        sid: *mut c_void,
        attributes: u32,
    }
    #[repr(C)]
    struct TokenUser {
        user: SidAndAttributes,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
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
    }

    let mut token: *mut c_void = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0
        || token.is_null()
    {
        return Err(io::Error::last_os_error());
    }
    let _token_guard = WindowsOwnedHandle(token);

    let mut needed: u32 = 0;
    unsafe {
        GetTokenInformation(token, TOKEN_USER_CLASS, std::ptr::null_mut(), 0, &mut needed);
    }
    if (needed as usize) < std::mem::size_of::<TokenUser>() {
        return Err(io::Error::last_os_error());
    }
    let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
    let mut buf = vec![0usize; words];
    let buf_bytes = words * std::mem::size_of::<usize>();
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
        return Err(io::Error::last_os_error());
    }
    let user_sid = unsafe { (*(buf.as_ptr() as *const TokenUser)).user.sid };
    if user_sid.is_null() {
        return Err(io::Error::other("missing process user SID"));
    }
    let base = buf.as_ptr() as usize;
    let sid_addr = user_sid as usize;
    let sid_offset = sid_addr
        .checked_sub(base)
        .filter(|&off| off < buf_bytes)
        .ok_or_else(|| io::Error::other("user SID out of token buffer bounds"))?;
    Ok(WindowsCurrentUserSid { buf, sid_offset })
}

#[cfg(windows)]
fn windows_current_user_sid_string() -> io::Result<String> {
    use std::ffi::c_void;

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertSidToStringSidW(Sid: *mut c_void, StringSid: *mut *mut u16) -> i32;
    }

    let current_sid = windows_current_user_sid()?;
    let mut sid_ptr: *mut u16 = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(current_sid.as_ptr(), &mut sid_ptr) } == 0
        || sid_ptr.is_null()
    {
        return Err(io::Error::last_os_error());
    }
    let _sid_guard = LocalMemGuard(sid_ptr as *mut c_void);
    let mut sid_len = 0usize;
    while unsafe { *sid_ptr.add(sid_len) } != 0 {
        sid_len += 1;
        if sid_len > 256 {
            return Err(io::Error::other("SID string too long"));
        }
    }
    let sid_slice = unsafe { std::slice::from_raw_parts(sid_ptr, sid_len) };
    let sid_str = String::from_utf16(sid_slice).map_err(|_| io::Error::other("invalid SID UTF-16"))?;
    if sid_str.is_empty() || !sid_str.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(io::Error::other("unexpected SID format"));
    }
    Ok(sid_str)
}

#[cfg(windows)]
fn windows_private_security_descriptor(for_dir: bool) -> io::Result<LocalMemGuard> {
    use std::ffi::c_void;

    const SDDL_REVISION_1: u32 = 1;

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            StringSecurityDescriptor: *const u16,
            StringSDRevision: u32,
            SecurityDescriptor: *mut *mut c_void,
            SecurityDescriptorSize: *mut u32,
        ) -> i32;
    }

    let sid_str = windows_current_user_sid_string()?;
    let inherit = if for_dir { "OICI" } else { "" };
    // The owner is named too: without it an elevated process makes the Administrators group the owner (its token's
    // default), and the owner check that guards these paths then refuses them for good.
    let sddl = format!("O:{sid_str}D:P(A;{inherit};FA;;;{sid_str})(A;{inherit};FA;;;SY)\0");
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
        return Err(io::Error::last_os_error());
    }
    Ok(LocalMemGuard(sd))
}

#[cfg(windows)]
fn windows_path_owned_by_current_user(path: &Path) -> io::Result<bool> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    const SE_FILE_OBJECT: u32 = 1;
    const OWNER_SECURITY_INFORMATION: u32 = 1;

    #[link(name = "advapi32")]
    extern "system" {
        fn GetNamedSecurityInfoW(
            pObjectName: *const u16,
            ObjectType: u32,
            SecurityInfo: u32,
            ppsidOwner: *mut *mut c_void,
            ppsidGroup: *mut *mut c_void,
            ppDacl: *mut *mut c_void,
            ppSacl: *mut *mut c_void,
            ppSecurityDescriptor: *mut *mut c_void,
        ) -> u32;
        fn EqualSid(pSid1: *mut c_void, pSid2: *mut c_void) -> i32;
    }

    let current = windows_current_user_sid()?;
    let path_w: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut owner_sid: *mut c_void = std::ptr::null_mut();
    let mut sd: *mut c_void = std::ptr::null_mut();
    let rc = unsafe {
        GetNamedSecurityInfoW(
            path_w.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner_sid,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    let _sd_guard = LocalMemGuard(sd);
    if owner_sid.is_null() {
        return Ok(false);
    }
    Ok(unsafe { EqualSid(owner_sid, current.as_ptr()) != 0 })
}

#[cfg(windows)]
fn windows_check_file_privacy(file: &File) -> io::Result<WindowsPrivacyCheck> {
    let (owner, dacl) = windows_file_privacy_parts(file)?;
    Ok(if owner == WindowsOwner::CurrentUser { dacl } else { WindowsPrivacyCheck::NotOwnedByCurrentUser })
}

/// Who owns a file or folder, as the privacy checks tell owners apart.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowsOwner {
    CurrentUser,
    /// `BUILTIN\Administrators`: an elevated process's default owner.
    Administrators,
    Other,
}

/// The owner of `file`, and its DACL judged as if the owner were the current user.
#[cfg(windows)]
fn windows_file_privacy_parts(file: &File) -> io::Result<(WindowsOwner, WindowsPrivacyCheck)> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    const SE_FILE_OBJECT: u32 = 1;
    const OWNER_SECURITY_INFORMATION: u32 = 0x0000_0001;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const SE_DACL_PRESENT: u16 = 0x0004;
    const ACL_SIZE_INFORMATION_CLASS: u32 = 2;
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    const ACCESS_DENIED_ACE_TYPE: u8 = 1;

    #[repr(C)]
    #[derive(Default)]
    struct AclSizeInformation {
        ace_count: u32,
        acl_bytes_in_use: u32,
        acl_bytes_free: u32,
    }

    #[repr(C)]
    struct AceHeader {
        ace_type: u8,
        _ace_flags: u8,
        ace_size: u16,
    }

    #[repr(C)]
    struct AccessAllowedAce {
        _header: AceHeader,
        _mask: u32,
        sid_start: u32,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn GetSecurityInfo(
            handle: *mut c_void,
            ObjectType: u32,
            SecurityInfo: u32,
            ppsidOwner: *mut *mut c_void,
            ppsidGroup: *mut *mut c_void,
            ppDacl: *mut *mut c_void,
            ppSacl: *mut *mut c_void,
            ppSecurityDescriptor: *mut *mut c_void,
        ) -> u32;
        fn GetSecurityDescriptorControl(
            pSecurityDescriptor: *mut c_void,
            pControl: *mut u16,
            lpdwRevision: *mut u32,
        ) -> i32;
        fn GetAclInformation(
            pAcl: *mut c_void,
            pAclInformation: *mut c_void,
            nAclInformationLength: u32,
            dwAclInformationClass: u32,
        ) -> i32;
        fn GetAce(pAcl: *mut c_void, dwAceIndex: u32, pAce: *mut *mut c_void) -> i32;
        fn ConvertStringSidToSidW(StringSid: *const u16, Sid: *mut *mut c_void) -> i32;
        fn IsValidSid(pSid: *mut c_void) -> i32;
        fn EqualSid(pSid1: *mut c_void, pSid2: *mut c_void) -> i32;
    }

    let current = windows_current_user_sid()?;
    let system_sid_w: Vec<u16> = "S-1-5-18\0".encode_utf16().collect();
    let mut system_sid: *mut c_void = std::ptr::null_mut();
    if unsafe { ConvertStringSidToSidW(system_sid_w.as_ptr(), &mut system_sid) } == 0
        || system_sid.is_null()
    {
        return Err(io::Error::last_os_error());
    }
    let _system_guard = LocalMemGuard(system_sid);
    let admins_sid_w: Vec<u16> = "S-1-5-32-544\0".encode_utf16().collect();
    let mut admins_sid: *mut c_void = std::ptr::null_mut();
    if unsafe { ConvertStringSidToSidW(admins_sid_w.as_ptr(), &mut admins_sid) } == 0
        || admins_sid.is_null()
    {
        return Err(io::Error::last_os_error());
    }
    let _admins_guard = LocalMemGuard(admins_sid);

    let mut owner_sid: *mut c_void = std::ptr::null_mut();
    let mut dacl: *mut c_void = std::ptr::null_mut();
    let mut sd: *mut c_void = std::ptr::null_mut();
    let rc = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner_sid,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    let _sd_guard = LocalMemGuard(sd);

    let owner_valid = !owner_sid.is_null() && unsafe { IsValidSid(owner_sid) != 0 };
    let owner = if owner_valid && unsafe { EqualSid(owner_sid, current.as_ptr()) != 0 } {
        WindowsOwner::CurrentUser
    } else if owner_valid && unsafe { EqualSid(owner_sid, admins_sid) != 0 } {
        WindowsOwner::Administrators
    } else {
        WindowsOwner::Other
    };

    let mut control: u16 = 0;
    let mut revision: u32 = 0;
    if unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let dacl_present = (control & SE_DACL_PRESENT) != 0;
    let dacl_is_null = dacl.is_null();

    let mut aces = Vec::new();
    if dacl_present && !dacl_is_null {
        let mut size_info = AclSizeInformation::default();
        if unsafe {
            GetAclInformation(
                dacl,
                &mut size_info as *mut AclSizeInformation as *mut c_void,
                std::mem::size_of::<AclSizeInformation>() as u32,
                ACL_SIZE_INFORMATION_CLASS,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        aces.reserve(size_info.ace_count as usize);
        for idx in 0..size_info.ace_count {
            let mut ace_ptr: *mut c_void = std::ptr::null_mut();
            if unsafe { GetAce(dacl, idx, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
                return Err(io::Error::last_os_error());
            }
            let hdr = unsafe { &*(ace_ptr as *const AceHeader) };
            let entry = match hdr.ace_type {
                ACCESS_DENIED_ACE_TYPE => WindowsDaclAce {
                    kind: WindowsAceKind::AccessDenied,
                    principal: WindowsAcePrincipal::Other,
                },
                ACCESS_ALLOWED_ACE_TYPE => {
                    if (hdr.ace_size as usize) < std::mem::size_of::<AccessAllowedAce>() {
                        WindowsDaclAce {
                            kind: WindowsAceKind::Other,
                            principal: WindowsAcePrincipal::Other,
                        }
                    } else {
                        let ace = unsafe { &*(ace_ptr as *const AccessAllowedAce) };
                        let ace_sid = (&ace.sid_start as *const u32) as *mut c_void;
                        if unsafe { IsValidSid(ace_sid) == 0 } {
                            WindowsDaclAce {
                                kind: WindowsAceKind::Other,
                                principal: WindowsAcePrincipal::Other,
                            }
                        } else {
                            let principal = if unsafe { EqualSid(ace_sid, current.as_ptr()) != 0 } {
                                WindowsAcePrincipal::CurrentUser
                            } else if unsafe { EqualSid(ace_sid, system_sid) != 0 } {
                                WindowsAcePrincipal::LocalSystem
                            } else {
                                WindowsAcePrincipal::Other
                            };
                            WindowsDaclAce {
                                kind: WindowsAceKind::AccessAllowed,
                                principal,
                            }
                        }
                    }
                }
                _ => WindowsDaclAce {
                    kind: WindowsAceKind::Other,
                    principal: WindowsAcePrincipal::Other,
                },
            };
            aces.push(entry);
        }
    }

    Ok((owner, evaluate_windows_dacl_privacy(true, dacl_present, dacl_is_null, &aces)))
}

/// Test helper: sets a protected owner+SYSTEM DACL plus optional `extra_aces` SDDL fragment
/// (e.g. `"(A;;FR;;;WD)"`) on `path`.
#[cfg(all(windows, test))]
pub(crate) fn test_set_path_dacl_sddl(
    path: &Path,
    for_dir: bool,
    extra_aces: &str,
) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    const SDDL_REVISION_1: u32 = 1;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            StringSecurityDescriptor: *const u16,
            StringSDRevision: u32,
            SecurityDescriptor: *mut *mut c_void,
            SecurityDescriptorSize: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            pSecurityDescriptor: *mut c_void,
            lpbDaclPresent: *mut i32,
            pDacl: *mut *mut c_void,
            lpbDaclDefaulted: *mut i32,
        ) -> i32;
        fn SetNamedSecurityInfoW(
            pObjectName: *mut u16,
            ObjectType: u32,
            SecurityInfo: u32,
            psidOwner: *mut c_void,
            psidGroup: *mut c_void,
            pDacl: *mut c_void,
            pSacl: *mut c_void,
        ) -> u32;
    }

    let sid_str = windows_current_user_sid_string()?;
    let inherit = if for_dir { "OICI" } else { "" };
    let sddl = format!("D:P(A;{inherit};FA;;;{sid_str})(A;{inherit};FA;;;SY){extra_aces}\0");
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
        return Err(io::Error::last_os_error());
    }
    let _sd_guard = LocalMemGuard(sd);

    let mut dacl_present: i32 = 0;
    let mut dacl: *mut c_void = std::ptr::null_mut();
    let mut dacl_defaulted: i32 = 0;
    if unsafe {
        GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted)
    } == 0
        || dacl_present == 0
    {
        return Err(io::Error::last_os_error());
    }

    let mut path_w: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let rc = unsafe {
        SetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null_mut(),
        )
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    Ok(())
}

#[cfg(windows)]
fn windows_parent_pid() -> Option<i64> {
    use std::ffi::c_void;

    const PROCESS_BASIC_INFORMATION_CLASS: u32 = 0;

    #[repr(C)]
    struct ProcessBasicInformation {
        exit_status: i32,
        peb_base_address: *mut c_void,
        affinity_mask: usize,
        base_priority: i32,
        unique_process_id: usize,
        inherited_from_unique_process_id: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(
            process_handle: *mut c_void,
            process_information_class: u32,
            process_information: *mut c_void,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    let mut info: ProcessBasicInformation = unsafe { std::mem::zeroed() };
    let mut returned: u32 = 0;
    let status = unsafe {
        NtQueryInformationProcess(
            GetCurrentProcess(),
            PROCESS_BASIC_INFORMATION_CLASS,
            &mut info as *mut ProcessBasicInformation as *mut c_void,
            std::mem::size_of::<ProcessBasicInformation>() as u32,
            &mut returned,
        )
    };
    if status < 0 || info.inherited_from_unique_process_id == 0 {
        return None;
    }
    i64::try_from(info.inherited_from_unique_process_id).ok()
}

#[cfg(windows)]
fn windows_disk_space_bytes(path: &str) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            lpDirectoryName: *const u16,
            lpFreeBytesAvailableToCaller: *mut u64,
            lpTotalNumberOfBytes: *mut u64,
            lpTotalNumberOfFreeBytes: *mut u64,
        ) -> i32;
    }

    let path_w: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_avail: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut total_free: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            path_w.as_ptr(),
            &mut free_avail,
            &mut total_bytes,
            &mut total_free,
        )
    };
    (ok != 0).then_some((total_bytes, free_avail))
}

#[cfg(windows)]
fn windows_open_append_create_private(path: &Path) -> io::Result<File> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;

    const FILE_APPEND_DATA: u32 = 0x0004;
    const OPEN_ALWAYS: u32 = 4;
    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *const SecurityAttributes,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: *mut c_void,
        ) -> *mut c_void;
    }

    let sd = windows_private_security_descriptor(false)?;
    let sa = SecurityAttributes {
        n_length: std::mem::size_of::<SecurityAttributes>() as u32,
        lp_security_descriptor: sd.0,
        b_inherit_handle: 0,
    };
    let path_w: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe {
        CreateFileW(
            path_w.as_ptr(),
            FILE_APPEND_DATA | NT_SYNCHRONIZE,
            FILE_SHARE_ALL,
            &sa,
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum WindowsPidStatus {
    Alive,
    AccessDenied,
    Gone,
}

#[cfg(windows)]
fn windows_pid_status(pid: u32) -> WindowsPidStatus {
    use std::ffi::c_void;

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    const ERROR_ACCESS_DENIED: i32 = 5;

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> *mut c_void;
        fn GetExitCodeProcess(hProcess: *mut c_void, lpExitCode: *mut u32) -> i32;
        fn CloseHandle(hObject: *mut c_void) -> i32;
    }

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return if io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED) {
            WindowsPidStatus::AccessDenied
        } else {
            WindowsPidStatus::Gone
        };
    }
    let mut code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
    unsafe {
        CloseHandle(handle);
    }
    if ok != 0 && code == STILL_ACTIVE {
        WindowsPidStatus::Alive
    } else {
        WindowsPidStatus::Gone
    }
}

#[cfg(windows)]
struct WindowsOwnedHandle(*mut std::ffi::c_void);

// SAFETY: Win32 kernel process handles are thread-safe OS objects.
#[cfg(windows)]
unsafe impl Send for WindowsOwnedHandle {}
#[cfg(windows)]
unsafe impl Sync for WindowsOwnedHandle {}

#[cfg(windows)]
impl Drop for WindowsOwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            #[link(name = "kernel32")]
            extern "system" {
                fn CloseHandle(hObject: *mut std::ffi::c_void) -> i32;
            }
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn windows_open_process(desired_access: u32, pid: u32) -> io::Result<WindowsOwnedHandle> {
    use std::ffi::c_void;

    const ERROR_INVALID_PARAMETER: i32 = 87;

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> *mut c_void;
    }

    let handle = unsafe { OpenProcess(desired_access, 0, pid) };
    if handle.is_null() {
        let err = io::Error::last_os_error();
        return if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
            Err(io::Error::new(io::ErrorKind::NotFound, "process not found"))
        } else {
            Err(err)
        };
    }
    Ok(WindowsOwnedHandle(handle))
}

#[cfg(windows)]
fn windows_handle_is_alive(handle: *mut std::ffi::c_void) -> bool {
    use std::ffi::c_void;

    const WAIT_TIMEOUT: u32 = 0x0000_0102;

    #[link(name = "kernel32")]
    extern "system" {
        fn WaitForSingleObject(hHandle: *mut c_void, dwMilliseconds: u32) -> u32;
    }

    unsafe { WaitForSingleObject(handle, 0) == WAIT_TIMEOUT }
}

#[cfg(windows)]
fn windows_process_birth_handle(handle: *mut std::ffi::c_void) -> Option<ProcessBirth> {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetProcessTimes(
            hProcess: *mut c_void,
            lpCreationTime: *mut FileTime,
            lpExitTime: *mut FileTime,
            lpKernelTime: *mut FileTime,
            lpUserTime: *mut FileTime,
        ) -> i32;
    }

    let mut creation = FileTime::default();
    let mut exit = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    let ticks = ((creation.dw_high_date_time as u64) << 32) | (creation.dw_low_date_time as u64);
    Some(ProcessBirth {
        primary: ticks,
        secondary: 0,
    })
}

#[cfg(windows)]
fn windows_terminate_handle(handle: *mut std::ffi::c_void) -> io::Result<()> {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn TerminateProcess(hProcess: *mut c_void, uExitCode: u32) -> i32;
    }

    if unsafe { TerminateProcess(handle, 1) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn windows_terminate_pid(pid: u32) -> io::Result<()> {
    const PROCESS_TERMINATE: u32 = 0x0001;
    let handle = windows_open_process(PROCESS_TERMINATE, pid)?;
    windows_terminate_handle(handle.0)
}

#[cfg(windows)]
fn windows_process_cmdline_handle(handle: *mut std::ffi::c_void) -> Option<String> {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;

    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
    const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005u32 as i32;
    const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023u32 as i32;

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(
            process_handle: *mut c_void,
            process_information_class: u32,
            process_information: *mut c_void,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    let mut needed: u32 = 1024;
    for _ in 0..3 {
        let len = (needed as usize).max(std::mem::size_of::<UnicodeString>());
        if len > 1024 * 1024 {
            return None;
        }
        let words = len.div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        let buf_bytes = words * std::mem::size_of::<usize>();
        let mut returned: u32 = 0;
        let status = unsafe {
            NtQueryInformationProcess(
                handle,
                PROCESS_COMMAND_LINE_INFORMATION,
                buf.as_mut_ptr() as *mut c_void,
                buf_bytes as u32,
                &mut returned,
            )
        };
        if matches!(
            status,
            STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_OVERFLOW | STATUS_BUFFER_TOO_SMALL
        ) {
            if returned <= needed {
                return None;
            }
            needed = returned;
            continue;
        }
        if status < 0 {
            return None;
        }
        let uname = unsafe { &*(buf.as_ptr() as *const UnicodeString) };
        let byte_len = uname.length as usize;
        if byte_len == 0 || byte_len % 2 != 0 || uname.buffer.is_null() {
            return None;
        }
        let start = buf.as_ptr() as usize;
        let end = start + buf_bytes;
        let ptr = uname.buffer as usize;
        let ptr_end = ptr.checked_add(byte_len)?;
        if ptr < start || ptr_end > end {
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts(uname.buffer, byte_len / 2) };
        let cmd = OsString::from_wide(slice).to_string_lossy().into_owned();
        return (!cmd.is_empty()).then_some(cmd);
    }
    None
}

#[cfg(windows)]
fn windows_create_dir_all_private(path: &Path) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateDirectoryW(
            lpPathName: *const u16,
            lpSecurityAttributes: *const SecurityAttributes,
        ) -> i32;
    }

    if path.as_os_str().is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty path"));
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !is_symlink_or_reparse(&meta) && meta.is_dir() {
            return Ok(());
        }
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "path exists and is not a directory",
        ));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }
    let sd = windows_private_security_descriptor(true)?;
    let sa = SecurityAttributes {
        n_length: std::mem::size_of::<SecurityAttributes>() as u32,
        lp_security_descriptor: sd.0,
        b_inherit_handle: 0,
    };
    let path_w: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    if unsafe { CreateDirectoryW(path_w.as_ptr(), &sa) } == 0 {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::AlreadyExists {
            let meta = fs::symlink_metadata(path)?;
            if !is_symlink_or_reparse(&meta) && meta.is_dir() {
                return Ok(());
            }
        }
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_is_filled_from_userprofile_only_when_missing() {
        use std::ffi::OsString;
        let up = || Some(OsString::from(r"C:\Users\PC"));
        // A process started through WMI or the task scheduler: no HOME at all.
        assert_eq!(home_from_userprofile(None, up()), up());
        assert_eq!(home_from_userprofile(Some(OsString::new()), up()), up());
        // A HOME the user or Git Bash set is never replaced.
        assert_eq!(home_from_userprofile(Some(OsString::from("/c/Users/PC")), up()), None);
        // Nothing to fill it from: leave it unset rather than set it empty.
        assert_eq!(home_from_userprofile(None, None), None);
        assert_eq!(home_from_userprofile(None, Some(OsString::new())), None);
    }

    #[test]
    fn process_id_and_liveness_work_cross_platform() {
        assert!(ProcessId::from_raw(0).is_none());
        assert!(ProcessId::from_raw(-1).is_none());
        assert!(ProcessId::from_i64(i64::from(i32::MAX) + 1).is_none());
        let me = ProcessId::from_u32(std::process::id()).unwrap();
        assert_eq!(me.as_u32(), std::process::id());
        assert!(pid_is_alive(me));
        assert!(pid_exists(me));
        let pinned = PinnedProcess::open(me).unwrap();
        assert!(pinned.is_alive());
        assert_eq!(ProcessBirth::decode(&pinned.birth().encode()), Some(pinned.birth()));
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        assert!(pinned.cmdline_args().is_some_and(|a| !a.is_empty()));
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        assert!(pinned.cmdline_args().is_none());

        assert!(parent_pid().is_some_and(|p| p > 0));
        let tmp = tempfile::tempdir().unwrap();
        assert!(disk_space_mb(tmp.path().to_str().unwrap()).is_some_and(|(t, _)| t > 0));
        assert!(is_path_owned_by_current_user(tmp.path()).unwrap());
        let priv_dir = tmp.path().join("a/b/private");
        create_dir_all_private_0700(&priv_dir).unwrap();
        create_dir_all_private_0700(&priv_dir).unwrap();
        assert!(priv_dir.is_dir());
        let fpath = priv_dir.join("id.txt");
        {
            let mut f = open_append_create_private_0600(&fpath).unwrap();
            f.write_all(b"x").unwrap();
        }
        #[cfg(windows)]
        {
            let rf = open_regular_nofollow(&fpath).unwrap();
            assert_eq!(check_file_privacy(&rf).unwrap(), WindowsPrivacyCheck::Private);
        }
        assert_eq!(
            file_identity_from_path(&fpath).unwrap(),
            path_identity_nofollow(&fpath).unwrap()
        );
        publish_noreplace_at(&priv_dir, "secret.key", b"first-winner").unwrap();
        publish_noreplace_at(&priv_dir, "secret.key", b"second-loser").unwrap();
        assert_eq!(fs::read(priv_dir.join("secret.key")).unwrap(), b"first-winner");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn posix_publish_noreplace_errno_mapping_matches_semantics() {
        use rustix::io::Errno;
        assert!(map_posix_publish_noreplace_errno(Errno::EXIST).is_ok());
        for err in [Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP] {
            assert_eq!(
                map_posix_publish_noreplace_errno(err).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
        #[cfg(target_os = "macos")]
        assert_eq!(
            map_posix_publish_noreplace_errno(Errno::NOTSUP).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(
            map_posix_publish_noreplace_errno(Errno::ACCESS).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            map_posix_publish_noreplace_errno(Errno::NOENT).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn windows_dacl_privacy_policy_enforces_owner_and_system_only() {
        let owner_and_system = [
            WindowsDaclAce {
                kind: WindowsAceKind::AccessAllowed,
                principal: WindowsAcePrincipal::CurrentUser,
            },
            WindowsDaclAce {
                kind: WindowsAceKind::AccessAllowed,
                principal: WindowsAcePrincipal::LocalSystem,
            },
        ];
        assert_eq!(
            evaluate_windows_dacl_privacy(true, true, false, &owner_and_system),
            WindowsPrivacyCheck::Private
        );
        assert_eq!(
            evaluate_windows_dacl_privacy(true, true, false, &owner_and_system[..1]),
            WindowsPrivacyCheck::Private
        );

        // Extra readable principal (e.g. Everyone, Users, Authenticated Users, another user) must fail.
        let with_extra_reader = [
            owner_and_system[0],
            owner_and_system[1],
            WindowsDaclAce {
                kind: WindowsAceKind::AccessAllowed,
                principal: WindowsAcePrincipal::Other,
            },
        ];
        assert_eq!(
            evaluate_windows_dacl_privacy(true, true, false, &with_extra_reader),
            WindowsPrivacyCheck::ReadableByOthers
        );

        // Deny ACEs do not grant read access, while any non-(owner|SYSTEM) allow or unknown ACE fails closed.
        let with_deny = [
            owner_and_system[0],
            owner_and_system[1],
            WindowsDaclAce {
                kind: WindowsAceKind::AccessDenied,
                principal: WindowsAcePrincipal::Other,
            },
        ];
        assert_eq!(
            evaluate_windows_dacl_privacy(true, true, false, &with_deny),
            WindowsPrivacyCheck::Private
        );
        let with_unknown_ace = [
            owner_and_system[0],
            WindowsDaclAce {
                kind: WindowsAceKind::Other,
                principal: WindowsAcePrincipal::CurrentUser,
            },
        ];
        assert_eq!(
            evaluate_windows_dacl_privacy(true, true, false, &with_unknown_ace),
            WindowsPrivacyCheck::ReadableByOthers
        );

        // Absent or NULL DACL grants everyone full access and must be refused.
        assert_eq!(
            evaluate_windows_dacl_privacy(true, false, false, &owner_and_system),
            WindowsPrivacyCheck::ReadableByOthers
        );
        assert_eq!(
            evaluate_windows_dacl_privacy(true, true, true, &[]),
            WindowsPrivacyCheck::ReadableByOthers
        );

        // Wrong owner fails even if the DACL looks private.
        assert_eq!(
            evaluate_windows_dacl_privacy(false, true, false, &owner_and_system),
            WindowsPrivacyCheck::NotOwnedByCurrentUser
        );
    }

    #[test]
    fn cmdline_parsers_preserve_spaces_and_argument_boundaries() {
        let win = parse_windows_cmdline(
            r#""C:\Program Files\Chrome\chrome.exe" "--user-data-dir=C:\My Home\web-browser\profile" --user-data-dir="C:\Other Dir\profile" --no-first-run"#,
        );
        assert_eq!(
            win,
            vec![
                r"C:\Program Files\Chrome\chrome.exe",
                r"--user-data-dir=C:\My Home\web-browser\profile",
                r"--user-data-dir=C:\Other Dir\profile",
                "--no-first-run",
            ]
        );

        let mut mac_buf = Vec::new();
        mac_buf.extend_from_slice(&3i32.to_ne_bytes());
        mac_buf.extend_from_slice(b"/Applications/Chrome\0\0\0");
        mac_buf.extend_from_slice(b"/Applications/Chrome\0");
        mac_buf.extend_from_slice(b"--user-data-dir=/Users/me/My Home/web-browser/profile\0");
        mac_buf.extend_from_slice(b"--no-first-run\0");
        assert_eq!(
            parse_macos_procargs2(&mac_buf),
            Some(vec![
                "/Applications/Chrome".into(),
                "--user-data-dir=/Users/me/My Home/web-browser/profile".into(),
                "--no-first-run".into(),
            ])
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parse_linux_proc_stat_handles_parens_and_spaces() {
        let sample = "1234 (chrome (gpu) helper) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 20 0 1 0 9876543 1024 0";
        assert_eq!(parse_linux_proc_stat(sample), Some(('S', 9876543)));
    }

    #[test]
    fn pinned_process_changed_identity_sends_no_signal_to_replacement() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("signaled.marker");

        #[cfg(unix)]
        let mut replacement = Command::new("sh")
            .args([
                "-c",
                r#"trap 'kill $! 2>/dev/null; echo HIT > "$1"; exit 42' TERM; sleep 30 & echo READY; wait"#,
                "_",
                marker.to_str().unwrap(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let mut replacement = Command::new("cmd")
            .args(["/C", "echo READY & ping -n 30 127.0.0.1 >NUL"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let mut line = String::new();
        BufReader::new(replacement.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.contains("READY"), "unexpected handshake: {line:?}");

        let pid = ProcessId::from_u32(replacement.id()).unwrap();
        let mut mismatched = PinnedProcess::open(pid).unwrap();
        mismatched.alter_birth_for_test();

        assert!(mismatched.cmdline_args().is_none());
        assert!(!mismatched.is_alive());
        assert_eq!(mismatched.terminate().unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(mismatched.kill().unwrap_err().kind(), io::ErrorKind::NotFound);

        std::thread::sleep(std::time::Duration::from_millis(120));
        assert!(!marker.exists(), "replacement must not receive any signal");
        assert!(
            replacement.try_wait().unwrap().is_none(),
            "replacement must still be alive after changed-identity terminate/kill"
        );

        // Positive control: a matching PinnedProcess DOES deliver termination cleanly.
        let matching = PinnedProcess::open(pid).unwrap();
        assert!(matching.is_alive());
        matching.terminate().unwrap();
        let status = replacement.wait().unwrap();
        #[cfg(unix)]
        {
            assert_eq!(status.code(), Some(42));
            assert!(marker.exists(), "matching PinnedProcess must deliver SIGTERM");
        }
        #[cfg(windows)]
        {
            let _ = status;
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pinned_process_linux_pidfd_rejects_reaped_process() {
        use std::process::{Command, Stdio};

        let mut child = Command::new("sh")
            .args(["-c", "sleep 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = ProcessId::from_u32(child.id()).unwrap();
        let pinned = PinnedProcess::open(pid).unwrap();
        assert!(pinned.pidfd.is_some());
        assert!(pinned.is_alive());

        pinned.terminate().unwrap();
        let _ = child.wait().unwrap();

        assert!(!pinned.is_alive());
        assert!(pinned.cmdline_args().is_none());
        assert_eq!(pinned.terminate().unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(pinned.kill().unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn windows_path_prefix_and_component_checks_block_escapes() {
        assert_eq!(strip_windows_verbatim(r"\\?\C:\repo\a.txt"), r"C:\repo\a.txt");
        assert_eq!(strip_windows_verbatim(r"\\?\C:\"), r"C:\");
        // Non-ASCII character right at byte offset 3 (where naive `after[..4]` would slice inside `Đ`).
        assert_eq!(strip_windows_verbatim(r"\\?\C:\Đồ án\file.txt"), r"C:\Đồ án\file.txt");
        assert_eq!(strip_windows_verbatim(r"\\?\c:\đ"), r"c:\đ");
        assert_eq!(strip_windows_verbatim(r"\\?\UNC\srv\share\a"), r"\\srv\share\a");
        assert_eq!(strip_windows_verbatim(r"\\?\unc\srv\Đồ án"), r"\\srv\Đồ án");
        // Unrecognized verbatim namespaces and verbatim-only Win32 components stay intact so
        // paths never become relative or collide with distinct ordinary Win32 targets.
        let vol_root = r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\";
        let vol_repo = r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\repo";
        assert_eq!(strip_windows_verbatim(vol_root), vol_root);
        assert_eq!(strip_windows_verbatim(vol_repo), vol_repo);
        assert_eq!(strip_windows_verbatim(r"\\?\GLOBALROOT\Device\HarddiskVolume1\a"), r"\\?\GLOBALROOT\Device\HarddiskVolume1\a");
        assert_eq!(strip_windows_verbatim(r"\\?\C:\proj\repo."), r"\\?\C:\proj\repo.");
        assert_eq!(strip_windows_verbatim(r"\\?\C:\proj\repo "), r"\\?\C:\proj\repo ");
        assert_eq!(strip_windows_verbatim(r"\\?\C:\proj\CON"), r"\\?\C:\proj\CON");
        assert_eq!(strip_windows_verbatim(r"\\?\UNC\srv\share\repo."), r"\\?\UNC\srv\share\repo.");
        assert_eq!(strip_windows_verbatim(r"\\?\C:"), r"\\?\C:");
        assert_eq!(strip_windows_verbatim(r"\\?\UNC\"), r"\\?\UNC\");
        assert_eq!(strip_windows_verbatim("/tmp/proj"), "/tmp/proj");

        assert!(windows_path_starts_with(r"\\?\C:\Repo\Sub\a.txt", r"c:\repo"));
        assert!(windows_path_starts_with(r"\\?\C:\Đồ án\Sub\a.txt", r"C:\Đồ án"));
        assert!(windows_path_starts_with(r"\\?\C:\proj\repo.", r"C:\proj"));
        assert!(!windows_path_starts_with(r"\\?\C:\proj\repo.", r"\\?\C:\proj\repo"));
        assert!(!windows_path_starts_with(r"\\?\C:\proj\repo", r"\\?\C:\proj\repo."));
        assert!(windows_path_starts_with(vol_repo, vol_root));
        assert!(!windows_path_starts_with(vol_repo, r"\\srv\share"));
        assert!(!windows_path_starts_with(r"\\?\C:\Repo2\a.txt", r"C:\Repo"));
        assert!(!windows_path_starts_with(r"C:\Repo\..\Other", r"C:\Repo"));
        assert!(!windows_path_starts_with(r"\\?\UNC\srv\share\a", r"C:\srv\share"));

        assert!(is_single_normal_component("auth.json"));
        assert!(!is_single_normal_component(""));
        assert!(!is_single_normal_component("."));
        assert!(!is_single_normal_component(".."));
        assert!(!is_single_normal_component("a/b"));
        assert!(!is_single_normal_component(r"a\b"));
    }

    /// A private folder or file PPM creates is owned by the user, also when PPM runs elevated: an elevated token's
    /// default owner is the Administrators group, which the owner check (`is_path_owned_by_current_user`) then refused,
    /// for good, so saved connections and an import of a 0.27 home that had them failed.
    #[test]
    fn a_private_folder_and_file_are_owned_by_the_user() {
        let tmp = tempfile::tempdir().unwrap();
        let root = open_dir_readonly(tmp.path()).unwrap();
        mkdirat_mode(&root, "secrets", 0o700).unwrap();
        assert!(is_path_owned_by_current_user(&tmp.path().join("secrets")).unwrap(), "private folder");
        let secrets = openat_dir_nofollow(&root, "secrets").unwrap();
        drop(create_new_file_at(&secrets, "key", 0o600).unwrap());
        assert!(is_path_owned_by_current_user(&tmp.path().join("secrets").join("key")).unwrap(), "private file");
    }

    #[test]
    fn dir_handle_operations_work_cross_platform() {
        let tmp = tempfile::tempdir().unwrap();
        let root = open_dir_readonly(tmp.path()).unwrap();
        mkdirat_mode(&root, "alpha", 0o700).unwrap();
        assert_eq!(
            mkdirat_mode(&root, "alpha", 0o700).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let alpha = openat_dir_nofollow(&root, "alpha").unwrap();
        let mut f = create_new_file_at(&alpha, "note.txt", 0o600).unwrap();
        io::Write::write_all(&mut f, b"hello").unwrap();
        drop(f);
        assert_eq!(
            create_new_file_at(&alpha, "note.txt", 0o600).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let opened = openat_file_nofollow(&alpha, "note.txt").unwrap();
        assert_eq!(file_nlink(&opened).unwrap(), 1);
        assert_eq!(
            file_identity(&opened).unwrap(),
            path_identity_nofollow(&tmp.path().join("alpha/note.txt")).unwrap()
        );
        assert_eq!(read_dir_names_of_dirs(&root).unwrap(), vec!["alpha"]);
        let access = fd_access_path(&alpha).unwrap();
        assert!(access.join("note.txt").is_file());
        drop(opened);
        unlinkat_file(&alpha, "note.txt").unwrap();
        drop(alpha);
        unlinkat_dir(&root, "alpha").unwrap();
        assert!(read_dir_names_of_dirs(&root).unwrap().is_empty());
    }

    #[test]
    fn handle_relative_create_replace_and_rollback_ignore_parent_swap() {
        let tmp = tempfile::tempdir().unwrap();
        let orig_specs = tmp.path().join("specs");
        let moved_specs = tmp.path().join("specs_moved");
        fs::create_dir(&orig_specs).unwrap();

        let parent = open_dir_readonly(&orig_specs).unwrap();
        mkdirat_mode(&parent, "demo", 0o755).unwrap();
        let demo = openat_dir_nofollow(&parent, "demo").unwrap();
        let mut req = create_new_file_at(&demo, "requirements.md", 0o644).unwrap();
        req.write_all(b"original-req").unwrap();
        drop(req);

        // Swap the parent directory path while `parent` and `demo` handles stay open.
        fs::rename(&orig_specs, &moved_specs).unwrap();
        fs::create_dir_all(orig_specs.join("demo")).unwrap();
        fs::write(orig_specs.join("demo/requirements.md"), b"innocent-victim").unwrap();
        fs::write(orig_specs.join("demo/tasks.md"), b"innocent-tasks").unwrap();

        // Subsequent create + atomic replace through held handles must land in `specs_moved`, never `specs`.
        let mut design = create_new_file_at(&demo, "design.md", 0o644).unwrap();
        design.write_all(b"original-design").unwrap();
        drop(design);
        assert_eq!(
            fs::read(moved_specs.join("demo/design.md")).unwrap(),
            b"original-design"
        );
        assert!(!orig_specs.join("demo/design.md").exists());

        atomic_replace_file_at(&demo, "requirements.md", b"updated-req", None, true).unwrap();
        assert_eq!(
            fs::read(moved_specs.join("demo/requirements.md")).unwrap(),
            b"updated-req"
        );
        assert_eq!(
            fs::read(orig_specs.join("demo/requirements.md")).unwrap(),
            b"innocent-victim"
        );

        // Rollback via held handles must delete only inside `specs_moved` and leave replaced `specs/demo` intact.
        unlinkat_file(&demo, "requirements.md").unwrap();
        unlinkat_file(&demo, "design.md").unwrap();
        drop(demo);
        unlinkat_dir(&parent, "demo").unwrap();

        assert!(!moved_specs.join("demo").exists());
        assert_eq!(
            fs::read(orig_specs.join("demo/requirements.md")).unwrap(),
            b"innocent-victim"
        );
        assert_eq!(
            fs::read(orig_specs.join("demo/tasks.md")).unwrap(),
            b"innocent-tasks"
        );

        // mkdirat_mode + remove_dir_all_at via held parent handle also stay pinned to `specs_moved`.
        mkdirat_mode(&parent, "second", 0o700).unwrap();
        fs::create_dir_all(orig_specs.join("second")).unwrap();
        fs::write(orig_specs.join("second/keep.txt"), b"keep-me").unwrap();
        let second = openat_dir_nofollow(&parent, "second").unwrap();
        let mut inner = create_new_file_at(&second, "secret.json", 0o600).unwrap();
        inner.write_all(b"{}").unwrap();
        drop(inner);
        drop(second);
        assert!(moved_specs.join("second/secret.json").is_file());
        remove_dir_all_at(&parent, "second").unwrap();
        assert!(!moved_specs.join("second").exists());
        assert_eq!(
            fs::read(orig_specs.join("second/keep.txt")).unwrap(),
            b"keep-me"
        );
    }

    #[test]
    fn fill_random_bytes_returns_distinct_non_zero_buffers() {
        let mut a = [0u8; 16];
        let mut b = [0u8; 16];
        fill_random_bytes(&mut a).unwrap();
        fill_random_bytes(&mut b).unwrap();
        assert_ne!(a, [0u8; 16]);
        assert_ne!(b, [0u8; 16]);
        assert_ne!(a, b);
    }

    #[test]
    fn no_dev_urandom_in_server_source() {
        let needle = concat!("/dev/", "urandom");
        let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![src_root];
        let mut hits = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                    let text = fs::read_to_string(&path).unwrap();
                    for (idx, line) in text.lines().enumerate() {
                        if line.contains(needle) {
                            hits.push(format!("{}:{}: {}", path.display(), idx + 1, line.trim()));
                        }
                    }
                }
            }
        }
        assert!(
            hits.is_empty(),
            "Found hardcoded {needle} reads in ppm-server/src (use crate::platform::fill_random_bytes instead):\n{}",
            hits.join("\n")
        );
    }
}
