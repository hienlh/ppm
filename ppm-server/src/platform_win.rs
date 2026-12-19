//! Cross-platform filesystem, owner-only ACL, reparse-point, and file-identity helpers.
//!
//! - On Unix (`#[cfg(unix)]`), preserves exact existing POSIX semantics (`0o700`/`0o600`/`0o755`,
//!   `O_NOFOLLOW | O_NONBLOCK`, `(dev, ino, nlink)` via `MetadataExt`).
//! - On Windows (`#[cfg(windows)]`), implements Win32 equivalents with zero extra crates:
//!   - Protected owner-only DACL (`D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)` for dirs,
//!     `D:P(A;;FA;;;{sid})(A;;FA;;;SY)` for files) applied atomically at `CreateDirectoryW` /
//!     `CreateFileW` time or tightened on an opened non-reparse handle via `SetSecurityInfo`.
//!   - Symlink / junction rejection via `FILE_FLAG_OPEN_REPARSE_POINT` + `FILE_ATTRIBUTE_REPARSE_POINT`.
//!   - Real NTFS `(volume_serial, file_index, nlink)` via `GetFileInformationByHandle`.
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

#[cfg(unix)]
pub(crate) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

#[cfg(windows)]
pub(crate) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(unix)]
pub(crate) fn create_private_dir_all(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

#[cfg(unix)]
pub(crate) fn open_private_create_new(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(unix)]
pub(crate) fn open_private_truncate(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    match open_private_create_new(path) {
        Ok(f) => return Ok(f),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let file = fs::OpenOptions::new()
        .write(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to truncate a non-regular or hard-linked file",
        ));
    }
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.set_len(0)?;
    Ok(file)
}

#[cfg(unix)]
pub(crate) fn set_owner_only_permissions(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() && !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to change permissions on non-regular file",
        ));
    }
    if meta.is_file() && meta.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to change permissions on hard-linked file",
        ));
    }
    let mode = if meta.is_dir() { 0o700 } else { 0o600 };
    file.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(unix)]
pub(crate) fn set_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(unix)]
pub(crate) fn open_regular_nofollow(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    opts.custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32);
    opts.open(path)
}

pub(crate) struct FileStat {
    pub(crate) dev: u64,
    pub(crate) ino: u64,
    pub(crate) nlink: u64,
    pub(crate) is_file: bool,
    pub(crate) is_reparse: bool,
}

#[cfg(unix)]
pub(crate) fn file_stat_nofollow(path: &Path) -> io::Result<FileStat> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(path)?;
    Ok(FileStat {
        dev: m.dev(),
        ino: m.ino(),
        nlink: m.nlink(),
        is_file: m.is_file(),
        is_reparse: m.file_type().is_symlink(),
    })
}

#[cfg(unix)]
pub(crate) fn file_stat_follow(path: &Path) -> io::Result<FileStat> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(path)?;
    Ok(FileStat {
        dev: m.dev(),
        ino: m.ino(),
        nlink: m.nlink(),
        is_file: m.is_file(),
        is_reparse: m.file_type().is_symlink(),
    })
}

#[cfg(unix)]
pub(crate) fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;
    file.read_at(buf, offset)
}

#[cfg(windows)]
pub(crate) fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_read(buf, offset)
}

pub(crate) fn mtime_ms_f64(meta: &fs::Metadata) -> f64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mtime() as f64 * 1000.0 + meta.mtime_nsec() as f64 / 1e6
    }
    #[cfg(not(unix))]
    {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0.0, |d| {
                d.as_secs() as f64 * 1000.0 + d.subsec_nanos() as f64 / 1e6
            })
    }
}

pub(crate) fn mtime_ms_i64(meta: &fs::Metadata) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mtime() * 1000 + meta.mtime_nsec() / 1_000_000
    }
    #[cfg(not(unix))]
    {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| {
                d.as_secs() as i64 * 1000 + (d.subsec_nanos() / 1_000_000) as i64
            })
    }
}

pub(crate) fn mtime_ns_i128(meta: &fs::Metadata) -> i128 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec())
    }
    #[cfg(not(unix))]
    {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i128)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WinVolume {
    Disk(u8),
    Unc(String, String),
    Device(String),
    CurrentDriveRoot,
    Relative,
}

#[derive(Debug, Clone)]
struct WinPath {
    volume: WinVolume,
    rooted: bool,
    raw_components: Vec<String>,
    folded_components: Vec<String>,
}

fn collect_win_segments<'a>(
    segments: impl Iterator<Item = &'a str>,
    is_verbatim: bool,
    rooted: bool,
) -> (Vec<String>, Vec<String>) {
    let mut raw_components = Vec::new();
    let mut folded_components = Vec::new();
    for seg in segments {
        if seg.is_empty() {
            continue;
        }
        if !is_verbatim {
            if seg == "." {
                continue;
            }
            if seg == ".." {
                if raw_components.last().is_some_and(|c: &String| c != "..") {
                    raw_components.pop();
                    folded_components.pop();
                } else if !rooted {
                    raw_components.push("..".to_owned());
                    folded_components.push("..".to_owned());
                }
                continue;
            }
            let cleaned = seg.trim_end_matches(['.', ' ']);
            if cleaned.is_empty() {
                continue;
            }
            raw_components.push(cleaned.to_owned());
            folded_components.push(cleaned.to_lowercase());
        } else {
            raw_components.push(seg.to_owned());
            folded_components.push(seg.to_lowercase());
        }
    }
    (raw_components, folded_components)
}

fn parse_win_path(raw: &str) -> WinPath {
    let is_sep = |b: u8| b == b'\\' || b == b'/';
    let bytes = raw.as_bytes();
    let mut is_verbatim = false;
    let (volume, rooted, tail) = if bytes.len() >= 4
        && is_sep(bytes[0])
        && is_sep(bytes[1])
        && (bytes[2] == b'?' || bytes[2] == b'.')
        && is_sep(bytes[3])
    {
        is_verbatim = bytes[2] == b'?';
        let rest = &raw[4..];
        let rb = rest.as_bytes();
        if rb
            .get(..3)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"UNC"))
            && rb.get(3).copied().is_some_and(is_sep)
        {
            let after_unc = &rest[4..];
            let mut parts = after_unc.split(['\\', '/']).filter(|s| !s.is_empty());
            match (parts.next(), parts.next()) {
                (Some(srv), Some(share)) => {
                    let (raw_components, folded_components) =
                        collect_win_segments(parts, is_verbatim, true);
                    return WinPath {
                        volume: WinVolume::Unc(srv.to_lowercase(), share.to_lowercase()),
                        rooted: true,
                        raw_components,
                        folded_components,
                    };
                }
                _ => (
                    WinVolume::Device(format!("unc:{}", after_unc.to_lowercase())),
                    true,
                    "",
                ),
            }
        } else if rb.len() >= 2
            && rb[0].is_ascii_alphabetic()
            && rb[1] == b':'
            && (rb.len() == 2 || is_sep(rb[2]))
        {
            let drive = rb[0].to_ascii_uppercase();
            if rb.len() > 2 {
                (WinVolume::Disk(drive), true, &rest[3..])
            } else {
                (WinVolume::Disk(drive), false, "")
            }
        } else if let Some(idx) = rest.find(['\\', '/']) {
            (
                WinVolume::Device(rest[..idx].to_lowercase()),
                true,
                &rest[idx + 1..],
            )
        } else {
            (WinVolume::Device(rest.to_lowercase()), false, "")
        }
    } else if bytes.len() >= 2 && is_sep(bytes[0]) && is_sep(bytes[1]) {
        let after = &raw[2..];
        let mut parts = after.split(['\\', '/']).filter(|s| !s.is_empty());
        match (parts.next(), parts.next()) {
            (Some(srv), Some(share)) => {
                let (raw_components, folded_components) =
                    collect_win_segments(parts, false, true);
                return WinPath {
                    volume: WinVolume::Unc(srv.to_lowercase(), share.to_lowercase()),
                    rooted: true,
                    raw_components,
                    folded_components,
                };
            }
            _ => (WinVolume::CurrentDriveRoot, true, after),
        }
    } else if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = bytes[0].to_ascii_uppercase();
        if bytes.len() > 2 && is_sep(bytes[2]) {
            (WinVolume::Disk(drive), true, &raw[3..])
        } else {
            (WinVolume::Disk(drive), false, &raw[2..])
        }
    } else if bytes.first().copied().is_some_and(is_sep) {
        (WinVolume::CurrentDriveRoot, true, &raw[1..])
    } else {
        (WinVolume::Relative, false, raw)
    };

    let (raw_components, folded_components) =
        collect_win_segments(tail.split(['\\', '/']), is_verbatim, rooted);
    WinPath {
        volume,
        rooted,
        raw_components,
        folded_components,
    }
}

pub(crate) fn win_path_starts_with_str(path: &str, root: &str) -> bool {
    let p = parse_win_path(path);
    let r = parse_win_path(root);
    p.volume == r.volume
        && p.rooted == r.rooted
        && p.folded_components.starts_with(&r.folded_components)
}

pub(crate) fn win_path_strip_prefix_str(path: &str, root: &str) -> Option<Vec<String>> {
    let p = parse_win_path(path);
    let r = parse_win_path(root);
    if p.volume == r.volume
        && p.rooted == r.rooted
        && p.folded_components.starts_with(&r.folded_components)
    {
        Some(p.raw_components[r.folded_components.len()..].to_vec())
    } else {
        None
    }
}

pub(crate) fn path_starts_with(path: &Path, root: &Path) -> bool {
    #[cfg(unix)]
    {
        path.starts_with(root)
    }
    #[cfg(windows)]
    {
        win_path_starts_with_str(&path.to_string_lossy(), &root.to_string_lossy())
    }
}

pub(crate) fn path_strip_prefix_components(path: &Path, root: &Path) -> Option<Vec<String>> {
    #[cfg(unix)]
    {
        path.strip_prefix(root).ok().map(|rel| {
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect()
        })
    }
    #[cfg(windows)]
    {
        win_path_strip_prefix_str(&path.to_string_lossy(), &root.to_string_lossy())
    }
}

pub(crate) fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
    }
    #[cfg(not(unix))]
    {
        fs::metadata(path).is_ok_and(|m| m.is_file())
    }
}

pub(crate) fn parse_pathext(raw: Option<&str>) -> Vec<String> {
    const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";
    let src = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_PATHEXT);
    let exts: Vec<String> = src
        .split(';')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(|e| {
            if e.starts_with('.') {
                e.to_owned()
            } else {
                format!(".{e}")
            }
        })
        .collect();
    if exts.is_empty() {
        DEFAULT_PATHEXT.split(';').map(str::to_owned).collect()
    } else {
        exts
    }
}

pub(crate) fn find_file_with_pathext(
    base: &Path,
    pathext: Option<&str>,
    require_exec: bool,
) -> Option<PathBuf> {
    let check = |p: &Path| {
        if require_exec {
            is_executable(p)
        } else {
            fs::metadata(p).is_ok_and(|m| m.is_file())
        }
    };
    if base.extension().is_some() {
        return check(base).then(|| base.to_path_buf());
    }
    let Some(name) = base.file_name().and_then(|n| n.to_str()) else {
        return check(base).then(|| base.to_path_buf());
    };
    let parent = base.parent().unwrap_or_else(|| Path::new(""));
    for ext in parse_pathext(pathext) {
        let lower = ext.to_ascii_lowercase();
        let candidate_lower = parent.join(format!("{name}{lower}"));
        if check(&candidate_lower) {
            return Some(candidate_lower);
        }
        if lower != ext {
            let candidate = parent.join(format!("{name}{ext}"));
            if check(&candidate) {
                return Some(candidate);
            }
        }
    }
    check(base).then(|| base.to_path_buf())
}

pub(crate) fn which_in_path(program: &str, search_path: Option<&OsStr>) -> Option<PathBuf> {
    let path_var = search_path
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"))?;
    #[cfg(unix)]
    {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(program);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
        None
    }
    #[cfg(windows)]
    {
        let pathext = std::env::var("PATHEXT").ok();
        for dir in std::env::split_paths(&path_var) {
            if let Some(found) =
                find_file_with_pathext(&dir.join(program), pathext.as_deref(), true)
            {
                return Some(found);
            }
        }
        None
    }
}

/// Ensure a socket handle cannot be inherited by Windows child processes.
///
/// Both `std` and `mio` create sockets with `WSA_FLAG_NO_HANDLE_INHERIT`, so listener and
/// outgoing sockets start non-inheritable. However, `std::net::TcpListener::accept` (and
/// `mio`'s Windows accept, which delegates to it) calls raw Winsock `accept()` without
/// calling `SetHandleInformation(HANDLE_FLAG_INHERIT, 0)`, and `std::process::Command`
/// spawns with `bInheritHandles = TRUE` without `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`.
/// Clearing `HANDLE_FLAG_INHERIT` on accepted sockets guarantees they never leak into
/// spawned child processes even when `accept()` returns an inheritable handle.
#[cfg(windows)]
pub(crate) fn clear_socket_inherit<S: std::os::windows::io::AsRawSocket>(socket: &S) -> bool {
    use std::ffi::c_void;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    #[link(name = "kernel32")]
    extern "system" {
        fn SetHandleInformation(h_object: *mut c_void, dw_mask: u32, dw_flags: u32) -> i32;
    }
    let raw = socket.as_raw_socket() as usize as *mut c_void;
    unsafe { SetHandleInformation(raw, HANDLE_FLAG_INHERIT, 0) != 0 }
}

/// Makes this process's own stdin, stdout and stderr non-inheritable, before it starts a process meant to outlive it.
///
/// `std::process::Command` spawns with `bInheritHandles = TRUE`, so the child gets a copy of every inheritable handle,
/// whatever its own stdio was set to. A `ppm start` run with its output piped (a script, a CI step, an AI tool's shell)
/// holds that pipe's write end as its stdout; the supervisor inherited it, kept it open for its whole life, and the
/// caller waited for an end of file that never came. The child's own stdio is unaffected: `std` duplicates the handles
/// it is given into fresh inheritable copies.
#[cfg(windows)]
pub(crate) fn clear_std_handles_inherit() {
    use std::ffi::c_void;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    // STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE.
    const STD_HANDLES: [u32; 3] = [-10i32 as u32, -11i32 as u32, -12i32 as u32];
    #[link(name = "kernel32")]
    extern "system" {
        // `isize`, as `cli/lifecycle.rs` and `cli/slice_d/secret.rs` declare it: one symbol, one signature.
        fn GetStdHandle(n_std_handle: u32) -> isize;
        fn SetHandleInformation(h_object: *mut c_void, dw_mask: u32, dw_flags: u32) -> i32;
    }
    for which in STD_HANDLES {
        let h = unsafe { GetStdHandle(which) };
        // INVALID_HANDLE_VALUE (-1) or no handle at all (a detached process).
        if h != 0 && h != -1 {
            unsafe { SetHandleInformation(h as *mut c_void, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

pub(crate) fn mtime_ns_u128(meta: &fs::Metadata) -> u128 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.mtime() as u128) * 1_000_000_000 + (meta.mtime_nsec() as u128)
    }
    #[cfg(not(unix))]
    {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos())
    }
}

#[cfg(unix)]
#[allow(dead_code)]
pub(crate) fn file_identity_path(path: &Path, follow_symlinks: bool) -> io::Result<(u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = if follow_symlinks {
        fs::metadata(path)?
    } else {
        fs::symlink_metadata(path)?
    };
    Ok((m.dev(), m.ino(), m.nlink()))
}

#[cfg(unix)]
#[allow(dead_code)]
pub(crate) fn file_identity_handle(file: &File) -> io::Result<(u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok((m.dev(), m.ino(), m.nlink()))
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER_CLASS: u32 = 1;
    const SDDL_REVISION_1: u32 = 1;
    const ERROR_FILE_EXISTS: u32 = 80;
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const FILE_LIST_DIRECTORY: u32 = 0x0000_0001;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const READ_CONTROL: u32 = 0x0002_0000;
    const WRITE_DAC: u32 = 0x0004_0000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
    const FILE_TYPE_DISK: u32 = 0x0001;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const CREATE_NEW: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

    #[repr(C)]
    #[allow(dead_code)]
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
    #[repr(C)]
    #[allow(dead_code)]
    pub(crate) struct FileTime {
        pub(crate) low_date_time: u32,
        pub(crate) high_date_time: u32,
    }
    #[repr(C)]
    #[allow(dead_code)]
    pub(crate) struct ByHandleFileInformation {
        pub(crate) file_attributes: u32,
        pub(crate) creation_time: FileTime,
        pub(crate) last_access_time: FileTime,
        pub(crate) last_write_time: FileTime,
        pub(crate) volume_serial_number: u32,
        pub(crate) file_size_high: u32,
        pub(crate) file_size_low: u32,
        pub(crate) number_of_links: u32,
        pub(crate) file_index_high: u32,
        pub(crate) file_index_low: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(hObject: *mut c_void) -> i32;
        fn LocalFree(hMem: *mut c_void) -> *mut c_void;
        fn GetLastError() -> u32;
        fn CreateDirectoryW(
            lpPathName: *const u16,
            lpSecurityAttributes: *const SecurityAttributes,
        ) -> i32;
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *const SecurityAttributes,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: *mut c_void,
        ) -> *mut c_void;
        fn GetFileInformationByHandle(
            hFile: *mut c_void,
            lpFileInformation: *mut ByHandleFileInformation,
        ) -> i32;
        fn GetFileType(hFile: *mut c_void) -> u32;
        fn MoveFileExW(
            lpExistingFileName: *const u16,
            lpNewFileName: *const u16,
            dwFlags: u32,
        ) -> i32;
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
        fn GetSecurityDescriptorDacl(
            pSecurityDescriptor: *mut c_void,
            lpbDaclPresent: *mut i32,
            pDacl: *mut *mut c_void,
            lpbDaclDefaulted: *mut i32,
        ) -> i32;
        fn SetSecurityInfo(
            handle: *mut c_void,
            ObjectType: u32,
            SecurityInfo: u32,
            psidOwner: *mut c_void,
            psidGroup: *mut c_void,
            pDacl: *mut c_void,
            pSacl: *mut c_void,
        ) -> u32;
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
        fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
            SecurityDescriptor: *mut c_void,
            RequestedStringSDRevision: u32,
            SecurityInformation: u32,
            StringSecurityDescriptor: *mut *mut u16,
            StringSecurityDescriptorLen: *mut u32,
        ) -> i32;
    }

    struct HandleGuard(*mut c_void);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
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

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn current_user_sid() -> io::Result<String> {
        let mut token: *mut c_void = std::ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0
            || token.is_null()
        {
            return Err(io::Error::last_os_error());
        }
        let _token_guard = HandleGuard(token);

        let mut needed: u32 = 0;
        unsafe {
            GetTokenInformation(token, TOKEN_USER_CLASS, std::ptr::null_mut(), 0, &mut needed);
        }
        if (needed as usize) < std::mem::size_of::<TokenUser>() {
            return Err(io::Error::other("failed to size TokenUser"));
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
            return Err(io::Error::last_os_error());
        }
        let user_sid = unsafe { (*(buf.as_ptr() as *const TokenUser)).user.sid };
        if user_sid.is_null() {
            return Err(io::Error::other("null TokenUser SID"));
        }

        let mut sid_ptr: *mut u16 = std::ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(user_sid, &mut sid_ptr) } == 0 || sid_ptr.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _sid_guard = LocalMemGuard(sid_ptr as *mut c_void);
        let mut sid_len = 0usize;
        while unsafe { *sid_ptr.add(sid_len) } != 0 {
            sid_len += 1;
            if sid_len > 256 {
                return Err(io::Error::other("user SID too long"));
            }
        }
        let sid_slice = unsafe { std::slice::from_raw_parts(sid_ptr, sid_len) };
        let sid_str =
            String::from_utf16(sid_slice).map_err(|_| io::Error::other("invalid user SID"))?;
        if sid_str.is_empty()
            || !sid_str
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(io::Error::other("malformed user SID"));
        }
        Ok(sid_str)
    }

    fn owner_only_sd(inherit_children: bool) -> io::Result<LocalMemGuard> {
        let sid = current_user_sid()?;
        let sddl = if inherit_children {
            format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)\0")
        } else {
            format!("D:P(A;;FA;;;{sid})(A;;FA;;;SY)\0")
        };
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

    fn apply_owner_only_dacl(handle: *mut c_void, inherit_children: bool) -> io::Result<()> {
        let sd = owner_only_sd(inherit_children)?;
        let mut present: i32 = 0;
        let mut dacl: *mut c_void = std::ptr::null_mut();
        let mut defaulted: i32 = 0;
        if unsafe { GetSecurityDescriptorDacl(sd.0, &mut present, &mut dacl, &mut defaulted) } == 0
            || present == 0
            || dacl.is_null()
        {
            return Err(io::Error::other("failed to extract owner-only DACL"));
        }
        let status = unsafe {
            SetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(())
    }

    fn create_private_dir_missing(path: &Path, sa: &SecurityAttributes) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                create_private_dir_missing(parent, sa)?;
            }
        }
        let w = wide(path);
        if unsafe { CreateDirectoryW(w.as_ptr(), sa) } != 0 {
            return Ok(());
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_ALREADY_EXISTS {
            return Ok(());
        }
        Err(io::Error::from_raw_os_error(err as i32))
    }

    fn read_dacl_sddl_handle(handle: *mut c_void) -> io::Result<String> {
        let mut sd: *mut c_void = std::ptr::null_mut();
        let status = unsafe {
            GetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        if status != 0 || sd.is_null() {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let _sd_guard = LocalMemGuard(sd);
        let mut str_ptr: *mut u16 = std::ptr::null_mut();
        if unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut str_ptr,
                std::ptr::null_mut(),
            )
        } == 0
            || str_ptr.is_null()
        {
            return Err(io::Error::last_os_error());
        }
        let _str_guard = LocalMemGuard(str_ptr as *mut c_void);
        let mut len = 0usize;
        while unsafe { *str_ptr.add(len) } != 0 {
            len += 1;
            if len > 65536 {
                return Err(io::Error::other("SDDL string too long"));
            }
        }
        let slice = unsafe { std::slice::from_raw_parts(str_ptr, len) };
        String::from_utf16(slice).map_err(|_| io::Error::other("invalid SDDL UTF-16"))
    }

    pub(crate) fn create_private_dir_all(path: &Path) -> io::Result<()> {
        let sid = current_user_sid()?;
        let sd = owner_only_sd(true)?;
        let sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: sd.0,
            b_inherit_handle: 0,
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                create_private_dir_missing(parent, &sa)?;
            }
        }
        let w = wide(path);
        if unsafe { CreateDirectoryW(w.as_ptr(), &sa) } != 0 {
            return Ok(());
        }
        let err = unsafe { GetLastError() };
        if err != ERROR_ALREADY_EXISTS {
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        // `SetSecurityInfo` on a directory with `PROTECTED_DACL_SECURITY_INFORMATION` reads the
        // current DACL (`READ_CONTROL`) and propagates inheritable ACEs (`FILE_LIST_DIRECTORY |
        // SYNCHRONIZE`). Opening without them fails with `ERROR_ACCESS_DENIED` (5).
        let handle = unsafe {
            CreateFileW(
                w.as_ptr(),
                READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _guard = HandleGuard(handle);
        if unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "existing private directory path is not a disk directory",
            ));
        }
        let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
        if unsafe { GetFileInformationByHandle(handle, info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
        if (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            || (info.file_attributes & FILE_ATTRIBUTE_DIRECTORY) == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "existing private directory path is not a plain directory",
            ));
        }
        // If the directory already carries our protected owner+SYSTEM DACL (the common case for
        // a second CLI/search process or server restart), avoid re-running `SetSecurityInfo` so
        // Windows never walks or touches open SQLite WAL/SHM files inside it.
        if let Ok(existing_sddl) = read_dacl_sddl_handle(handle) {
            if super::dacl_sddl_is_owner_only(&existing_sddl, &sid, true) {
                return Ok(());
            }
        }
        apply_owner_only_dacl(handle, true)
    }

    pub(crate) fn open_private_create_new(path: &Path) -> io::Result<File> {
        let sd = owner_only_sd(false)?;
        let sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: sd.0,
            b_inherit_handle: 0,
        };
        let w = wide(path);
        let handle = unsafe {
            CreateFileW(
                w.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &sa,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    pub(crate) fn open_private_truncate(path: &Path) -> io::Result<File> {
        match open_private_create_new(path) {
            Ok(f) => return Ok(f),
            Err(e)
                if e.raw_os_error() == Some(ERROR_FILE_EXISTS as i32)
                    || e.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32)
                    || e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let w = wide(path);
        let handle = unsafe {
            CreateFileW(
                w.as_ptr(),
                GENERIC_WRITE | READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let file = unsafe { File::from_raw_handle(handle) };
        if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to truncate a non-disk file",
            ));
        }
        let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
        if (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            || (info.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0
            || info.number_of_links != 1
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to truncate a reparse point, directory, or hard-linked file",
            ));
        }
        apply_owner_only_dacl(file.as_raw_handle(), false)?;
        file.set_len(0)?;
        Ok(file)
    }

    pub(crate) fn set_owner_only_permissions(path: &Path) -> io::Result<()> {
        let w = wide(path);
        let handle = unsafe {
            CreateFileW(
                w.as_ptr(),
                READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _guard = HandleGuard(handle);
        if unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to change ACL on non-disk file",
            ));
        }
        let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
        if unsafe { GetFileInformationByHandle(handle, info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
        if (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to change ACL on reparse point",
            ));
        }
        let is_dir = (info.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        if !is_dir && info.number_of_links != 1 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to change ACL on hard-linked file",
            ));
        }
        apply_owner_only_dacl(handle, is_dir)
    }

    pub(crate) fn set_executable(_path: &Path) -> io::Result<()> {
        Ok(())
    }

    pub(crate) fn open_regular_nofollow(path: &Path) -> io::Result<File> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to open non-disk file",
            ));
        }
        let meta = file.metadata()?;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            || (meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to open reparse point or directory",
            ));
        }
        Ok(file)
    }

    pub(crate) fn file_info_by_handle(file: &File) -> io::Result<ByHandleFileInformation> {
        let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { info.assume_init() })
    }

    pub(crate) fn file_identity_handle(file: &File) -> io::Result<(u64, u64, u64)> {
        let info = file_info_by_handle(file)?;
        let dev = u64::from(info.volume_serial_number);
        let ino = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
        let nlink = u64::from(info.number_of_links);
        Ok((dev, ino, nlink))
    }

    fn file_stat_path(path: &Path, follow_symlinks: bool) -> io::Result<FileStat> {
        let w = wide(path);
        let flags = FILE_FLAG_BACKUP_SEMANTICS
            | if follow_symlinks {
                0
            } else {
                FILE_FLAG_OPEN_REPARSE_POINT
            };
        let handle = unsafe {
            CreateFileW(
                w.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                flags,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _guard = HandleGuard(handle);
        let file_type = unsafe { GetFileType(handle) };
        let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
        if unsafe { GetFileInformationByHandle(handle, info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
        let dev = u64::from(info.volume_serial_number);
        let ino = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
        let nlink = u64::from(info.number_of_links);
        let is_reparse = (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        let is_dir = (info.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        let is_file = !is_reparse && !is_dir && file_type == FILE_TYPE_DISK;
        Ok(FileStat {
            dev,
            ino,
            nlink,
            is_file,
            is_reparse,
        })
    }

    pub(crate) fn file_stat_nofollow(path: &Path) -> io::Result<FileStat> {
        file_stat_path(path, false)
    }

    pub(crate) fn file_stat_follow(path: &Path) -> io::Result<FileStat> {
        file_stat_path(path, true)
    }

    pub(crate) fn move_file_noreplace(from: &Path, to: &Path) -> io::Result<()> {
        let from_w = wide(from);
        let to_w = wide(to);
        if unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn file_identity_path(
        path: &Path,
        follow_symlinks: bool,
    ) -> io::Result<(u64, u64, u64)> {
        let st = file_stat_path(path, follow_symlinks)?;
        Ok((st.dev, st.ino, st.nlink))
    }

    #[cfg(test)]
    pub(super) fn read_dacl_sddl(path: &Path) -> io::Result<String> {
        let w = wide(path);
        let handle = unsafe {
            CreateFileW(
                w.as_ptr(),
                READ_CONTROL | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _guard = HandleGuard(handle);
        read_dacl_sddl_handle(handle)
    }
}

/// Returns true iff an SDDL DACL string is protected (`P`) and grants access exclusively to
/// `user_sid` (full access, with `OI`+`CI` when `inherit_children` is true) and optionally
/// LocalSystem (`SY` / `S-1-5-18`). Any other trustee, deny ACE, or unprotected DACL returns false.
#[cfg_attr(not(windows), allow(dead_code))]
fn dacl_sddl_is_owner_only(sddl: &str, user_sid: &str, inherit_children: bool) -> bool {
    let Some(rest) = sddl.strip_prefix("D:") else {
        return false;
    };
    let Some(first_ace) = rest.find('(') else {
        return false;
    };
    let dacl_flags = &rest[..first_ace];
    if !dacl_flags.contains('P') {
        return false;
    }
    let mut rem = &rest[first_ace..];
    let mut saw_user = false;
    let mut count = 0usize;
    while !rem.is_empty() {
        let Some(after_open) = rem.strip_prefix('(') else {
            return false;
        };
        let Some(close) = after_open.find(')') else {
            return false;
        };
        let ace = &after_open[..close];
        rem = &after_open[close + 1..];
        let mut parts = ace.split(';');
        let (
            Some(ace_type),
            Some(ace_flags),
            Some(rights),
            Some(obj_guid),
            Some(inh_guid),
            Some(trustee),
            None,
        ) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        )
        else {
            return false;
        };
        if ace_type != "A" || !obj_guid.is_empty() || !inh_guid.is_empty() {
            return false;
        }
        // Reject inherited ACEs (`ID`) and accept only owner or LocalSystem trustees.
        if ace_flags.contains("ID") {
            return false;
        }
        let is_user = trustee == user_sid;
        let is_system = trustee == "SY" || trustee == "S-1-5-18";
        if !is_user && !is_system {
            return false;
        }
        let full_access = rights == "FA" || rights.eq_ignore_ascii_case("0x1f01ff");
        if is_user {
            if !full_access {
                return false;
            }
            if inherit_children && !(ace_flags.contains("OI") && ace_flags.contains("CI")) {
                return false;
            }
            saw_user = true;
        }
        count += 1;
    }
    count > 0 && saw_user
}

#[cfg(windows)]
pub(crate) use win::{
    create_private_dir_all, file_identity_handle, file_identity_path, file_info_by_handle,
    file_stat_follow, file_stat_nofollow, move_file_noreplace, open_private_create_new,
    open_private_truncate, open_regular_nofollow, set_executable, set_owner_only_permissions,
    ByHandleFileInformation,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[cfg(unix)]
    fn read_perm_snapshot(path: &Path) -> String {
        use std::os::unix::fs::PermissionsExt;
        format!("{:o}", fs::metadata(path).unwrap().permissions().mode() & 0o777)
    }

    #[cfg(windows)]
    fn read_perm_snapshot(path: &Path) -> String {
        win::read_dacl_sddl(path).unwrap()
    }

    #[cfg(unix)]
    fn relax_permissions_for_test(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[cfg(windows)]
    fn relax_permissions_for_test(_path: &Path) {}

    #[test]
    fn open_private_truncate_refuses_hard_link_without_mutating_peer() {
        let dir = tempfile::tempdir().unwrap();
        let peer = dir.path().join("peer.txt");
        let alias = dir.path().join("alias.txt");
        fs::write(&peer, "keep-this-content").unwrap();
        relax_permissions_for_test(&peer);
        let before_perm = read_perm_snapshot(&peer);
        fs::hard_link(&peer, &alias).unwrap();

        let err = open_private_truncate(&alias).expect_err("hard-linked alias must be refused");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(&peer).unwrap(), "keep-this-content");
        assert_eq!(read_perm_snapshot(&peer), before_perm);
    }

    #[test]
    fn set_owner_only_permissions_refuses_hard_link_without_mutating_peer() {
        let dir = tempfile::tempdir().unwrap();
        let peer = dir.path().join("peer.txt");
        let alias = dir.path().join("alias.txt");
        fs::write(&peer, "keep-peer-acl").unwrap();
        relax_permissions_for_test(&peer);
        let before_perm = read_perm_snapshot(&peer);
        fs::hard_link(&peer, &alias).unwrap();

        let err = set_owner_only_permissions(&alias)
            .expect_err("hard-linked alias ACL mutation must be refused");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(&peer).unwrap(), "keep-peer-acl");
        assert_eq!(read_perm_snapshot(&peer), before_perm);
    }

    #[test]
    fn open_private_truncate_rewrites_single_link_file_and_tightens_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let solo = dir.path().join("solo.txt");
        fs::write(&solo, "old-content").unwrap();
        relax_permissions_for_test(&solo);

        let mut f = open_private_truncate(&solo).unwrap();
        f.write_all(b"fresh").unwrap();
        drop(f);

        assert_eq!(fs::read_to_string(&solo).unwrap(), "fresh");
        #[cfg(unix)]
        assert_eq!(read_perm_snapshot(&solo), "600");
        // A protected DACL: Windows writes its flags as `D:P(` or, with the auto-inherited flag it also keeps,
        // `D:PAI(`. What matters is `P` (no inherited entries) and no `ID` (inherited) ACE.
        #[cfg(windows)]
        {
            let sddl = read_perm_snapshot(&solo);
            let flags = sddl.strip_prefix("D:").and_then(|r| r.split('(').next()).unwrap_or_default();
            assert!(flags.contains('P'), "the DACL is protected: {sddl}");
            // Each ACE is `(type;flags;rights;…)`: none may carry the inherited flag `ID`.
            let inherited = sddl.split('(').skip(1).any(|ace| ace.split(';').nth(1).is_some_and(|f| f.contains("ID")));
            assert!(!inherited, "no inherited entry: {sddl}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn open_private_truncate_and_set_owner_only_refuse_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let link = dir.path().join("link.txt");
        fs::write(&target, "untouched").unwrap();
        relax_permissions_for_test(&target);
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(open_private_truncate(&link).is_err());
        assert!(set_owner_only_permissions(&link).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "untouched");
        assert_eq!(read_perm_snapshot(&target), "644");
    }

    #[test]
    fn win_path_starts_with_normalizes_verbatim_drives_unc_case_and_respects_siblings() {
        // Same protected root under verbatim drive, device drive, case variants, slashes, trailing dots.
        assert!(win_path_starts_with_str(
            r"\\?\C:\Users\Alice\.ppm\unregistered.db",
            r"C:\Users\Alice\.ppm"
        ));
        assert!(win_path_starts_with_str(
            r"c:/users/ALICE/.PPM/sub/unregistered.db",
            r"\\?\C:\Users\Alice\.ppm\"
        ));
        assert!(win_path_starts_with_str(
            r"\\.\c:\Users\Alice\.ppm\unregistered.db",
            r"C:\Users\Alice\.ppm"
        ));
        assert!(win_path_starts_with_str(
            r"C:\Users\Alice\.ppm.\unregistered.db",
            r"C:\Users\Alice\.ppm"
        ));
        assert!(win_path_starts_with_str(
            r"C:\Users\Alice\safe\..\.ppm\unregistered.db",
            r"C:\Users\Alice\.ppm"
        ));
        // Verbatim UNC vs standard UNC, case-insensitive server/share/components.
        assert!(win_path_starts_with_str(
            r"\\?\UNC\FileSrv\Share\.ppm\unregistered.db",
            r"\\filesrv\SHARE\.ppm"
        ));
        assert!(win_path_starts_with_str(
            r"\\FILESRV\share\.PPM\unregistered.db",
            r"\\?\UNC\filesrv\Share\.ppm\"
        ));
        // Similarly named siblings MUST remain allowed (component boundary).
        assert!(!win_path_starts_with_str(
            r"C:\Users\Alice\.ppm-sibling\app.db",
            r"C:\Users\Alice\.ppm"
        ));
        assert!(!win_path_starts_with_str(
            r"\\?\C:\Users\Alice\.ppm2\app.db",
            r"C:\Users\Alice\.ppm"
        ));
        assert!(!win_path_starts_with_str(
            r"\\?\UNC\FileSrv\Share\.ppm-other\app.db",
            r"\\filesrv\share\.ppm"
        ));
        // Different drive, different UNC share, or drive-relative vs rooted must not match.
        assert!(!win_path_starts_with_str(
            r"D:\Users\Alice\.ppm\app.db",
            r"C:\Users\Alice\.ppm"
        ));
        assert!(!win_path_starts_with_str(
            r"\\filesrv\other\.ppm\app.db",
            r"\\filesrv\share\.ppm"
        ));
        assert!(!win_path_starts_with_str(
            r"C:.ppm\app.db",
            r"C:\.ppm"
        ));
        // Strip prefix returns preserved tail components across verbatim/case differences.
        assert_eq!(
            win_path_strip_prefix_str(
                r"\\?\C:\Users\Alice\.ppm\codex-accounts\acct\generated_images\t\1.png",
                r"c:\users\alice\.ppm\codex-accounts"
            ),
            Some(vec![
                "acct".into(),
                "generated_images".into(),
                "t".into(),
                "1.png".into()
            ])
        );
    }

    #[test]
    fn parse_win_path_handles_non_ascii_device_namespace_without_panicking() {
        // Byte index 3 falls inside a multi-byte UTF-8 character in each of these device names:
        // "đề" (2+3 bytes), "a日" (1+3 bytes), and "éé" (2+2 bytes).
        let rooted = parse_win_path(r"\\?\đề\sub\app.db");
        assert_eq!(rooted.volume, WinVolume::Device("đề".to_owned()));
        assert!(rooted.rooted);
        assert_eq!(rooted.folded_components, vec!["sub", "app.db"]);

        let dev_mixed = parse_win_path(r"\\.\a日\Sub\File.db");
        assert_eq!(dev_mixed.volume, WinVolume::Device("a日".to_owned()));
        assert!(dev_mixed.rooted);
        assert_eq!(dev_mixed.folded_components, vec!["sub", "file.db"]);

        let bare_device = parse_win_path(r"\\?\éé");
        assert_eq!(bare_device.volume, WinVolume::Device("éé".to_owned()));
        assert!(!bare_device.rooted);
        assert!(bare_device.folded_components.is_empty());

        assert!(win_path_starts_with_str(
            r"\\?\ĐỀ\sub\app.db",
            r"\\?\đề\sub"
        ));
        assert!(!win_path_starts_with_str(
            r"\\?\đề\sub\app.db",
            r"\\?\UNC\server\share"
        ));
    }

    #[test]
    fn dacl_sddl_is_owner_only_accepts_protected_owner_and_system_only() {
        let user = "S-1-5-21-1000-2000-3000-1001";
        assert!(dacl_sddl_is_owner_only(
            &format!("D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)"),
            user,
            true
        ));
        assert!(dacl_sddl_is_owner_only(
            &format!("D:PAI(A;OICI;FA;;;{user})(A;OICI;FA;;;S-1-5-18)"),
            user,
            true
        ));
        assert!(dacl_sddl_is_owner_only(
            &format!("D:P(A;;0x1f01ff;;;{user})(A;;FA;;;SY)"),
            user,
            false
        ));
        // Unprotected DACL (missing P) must be tightened.
        assert!(!dacl_sddl_is_owner_only(
            &format!("D:(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)"),
            user,
            true
        ));
        // Extra trustee (Everyone / Builtin Users / Builtin Administrators) must be tightened.
        assert!(!dacl_sddl_is_owner_only(
            &format!("D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)(A;OICI;FR;;;WD)"),
            user,
            true
        ));
        assert!(!dacl_sddl_is_owner_only(
            &format!("D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;BA)"),
            user,
            true
        ));
        // Missing user SID or missing OI/CI on directory must be tightened.
        assert!(!dacl_sddl_is_owner_only("D:P(A;OICI;FA;;;SY)", user, true));
        assert!(!dacl_sddl_is_owner_only(
            &format!("D:P(A;;FA;;;{user})(A;OICI;FA;;;SY)"),
            user,
            true
        ));
        // Deny ACE or inherited ACE flag must be tightened.
        assert!(!dacl_sddl_is_owner_only(
            &format!("D:P(D;OICI;FA;;;WD)(A;OICI;FA;;;{user})"),
            user,
            true
        ));
        assert!(!dacl_sddl_is_owner_only(
            &format!("D:P(A;OICIID;FA;;;{user})(A;OICI;FA;;;SY)"),
            user,
            true
        ));
    }

    #[test]
    fn create_private_dir_all_succeeds_on_existing_dir_and_refuses_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-home");
        create_private_dir_all(&home).unwrap();
        // Calling a second time while a file lives inside must succeed (CLI / search host).
        let db = home.join("ppm-rs.db");
        fs::write(&db, b"sqlite-placeholder").unwrap();
        let _held = File::open(&db).unwrap();
        create_private_dir_all(&home).unwrap();
        // Calling on an existing regular file must still fail.
        assert!(create_private_dir_all(&db).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_sockets_are_non_inheritable_and_clear_socket_inherit_clears_flag() {
        use std::ffi::c_void;
        use std::net::{TcpListener, TcpStream};
        use std::os::windows::io::AsRawSocket;
        const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetHandleInformation(h_object: *mut c_void, lpdw_flags: *mut u32) -> i32;
            fn SetHandleInformation(h_object: *mut c_void, dw_mask: u32, dw_flags: u32) -> i32;
        }
        let is_inheritable = |raw: u64| -> Option<bool> {
            let mut flags: u32 = 0;
            let ok = unsafe { GetHandleInformation(raw as usize as *mut c_void, &mut flags) };
            (ok != 0).then_some((flags & HANDLE_FLAG_INHERIT) != 0)
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        assert_eq!(is_inheritable(listener.as_raw_socket()), Some(false));

        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        assert_eq!(is_inheritable(client.as_raw_socket()), Some(false));

        let (accepted, _) = listener.accept().unwrap();
        assert!(clear_socket_inherit(&accepted));
        assert_eq!(is_inheritable(accepted.as_raw_socket()), Some(false));

        // Prove clear_socket_inherit actively strips HANDLE_FLAG_INHERIT when set.
        let set_ok = unsafe {
            SetHandleInformation(
                accepted.as_raw_socket() as usize as *mut c_void,
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        };
        assert_ne!(set_ok, 0);
        assert_eq!(is_inheritable(accepted.as_raw_socket()), Some(true));
        assert!(clear_socket_inherit(&accepted));
        assert_eq!(is_inheritable(accepted.as_raw_socket()), Some(false));
    }

    #[cfg(unix)]
    #[test]
    fn unix_sockets_have_cloexec_on_listener_and_accepted_stream() {
        use std::net::{TcpListener, TcpStream};
        fn is_cloexec(s: &impl std::os::fd::AsFd) -> bool {
            rustix::io::fcntl_getfd(s)
                .map(|flags| flags.contains(rustix::io::FdFlags::CLOEXEC))
                .unwrap_or(false)
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        assert!(is_cloexec(&listener));
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        assert!(is_cloexec(&client));
        let (accepted, _) = listener.accept().unwrap();
        assert!(is_cloexec(&accepted));
    }
}
