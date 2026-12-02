//! Cross-platform OS primitives (filesystem descriptors, no-follow opens, directory-relative ops,
//! file identity/hardlink counts, and owner-private directory creation).
//!
//! Platform behavior:
//! - **Linux**: `/proc/self/fd` descriptor paths, `rustix::fs::{openat, mkdirat, unlinkat, Dir}`.
//! - **macOS**: `fcntl(F_GETPATH)` (`rustix::fs::getpath`) for descriptor paths, `rustix::fs::{openat, mkdirat, unlinkat, Dir}`.
//! - **Other Unix**: `rustix::fs::{openat, mkdirat, unlinkat, Dir}` (descriptor path lookup returns `Unsupported`).
//! - **Windows**: `GetFinalPathNameByHandleW` for descriptor paths, `FILE_FLAG_BACKUP_SEMANTICS` for directory handles,
//!   `FILE_FLAG_OPEN_REPARSE_POINT` + `FILE_ATTRIBUTE_REPARSE_POINT` refusal for no-follow opens,
//!   `GetFileInformationByHandle` for `(volume_serial, file_index)` and `nlink`, and protected owner-only DACLs
//!   (`CreateDirectoryW` + SDDL) for `0700` directories.

use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Component, Path, PathBuf},
};

#[cfg(windows)]
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

/// Strips a Windows extended-length prefix (`\\?\UNC\server\share` -> `\\server\share`,
/// `\\?\C:\foo` -> `C:\foo`). No-op on Unix paths.
pub(crate) fn strip_windows_verbatim(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        raw.to_owned()
    }
}

/// Case-insensitive, component-wise containment check for Windows paths.
/// Rejects prefix collisions (`C:\proj` vs `C:\proj2`), `..` segments, and UNC/drive cross-matches.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn windows_path_starts_with(real: &str, root: &str) -> bool {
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

/// Opens a direct child directory beneath `parent` without following symlinks/reparse points.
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
        let parent_real = fd_real_path(parent)?;
        let child = open_dir_nofollow(&parent_real.join(name))?;
        let child_real = fd_real_path(&child)?;
        if !path_starts_with_root(&child_real, &parent_real) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "directory escapes parent",
            ));
        }
        Ok(child)
    }
}

/// Opens a direct child regular file beneath `parent` without following symlinks/reparse points.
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
        let parent_real = fd_real_path(parent)?;
        let child = open_regular_nofollow(&parent_real.join(name))?;
        let child_real = fd_real_path(&child)?;
        if !path_starts_with_root(&child_real, &parent_real) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file escapes parent",
            ));
        }
        Ok(child)
    }
}

/// Creates a direct child directory beneath `parent` with the given Unix mode (or a protected
/// owner-only DACL on Windows when `unix_mode == 0o700`).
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
        let parent_real = fd_real_path(parent)?;
        let target = parent_real.join(name);
        if unix_mode == 0o700 {
            windows_create_private_dir(&target)
        } else {
            fs::create_dir(&target)
        }
    }
}

/// Atomically creates a new file beneath `parent` (`O_CREAT | O_EXCL`), failing with `AlreadyExists` if present.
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
        let _ = unix_mode;
        let parent_real = fd_real_path(parent)?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(parent_real.join(name))
    }
}

/// Removes a direct child file beneath `parent`.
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
        let parent_real = fd_real_path(parent)?;
        fs::remove_file(parent_real.join(name))
    }
}

/// Removes an empty direct child directory beneath `parent`.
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
        let parent_real = fd_real_path(parent)?;
        fs::remove_dir(parent_real.join(name))
    }
}

/// Lists direct child subdirectory names of an opened directory handle, skipping symlinks/reparse points.
pub(crate) fn read_dir_names_of_dirs(dir: &File) -> io::Result<Vec<String>> {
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
            if ft == FileType::Directory {
                out.push(name.to_owned());
            }
        }
        Ok(out)
    }
    #[cfg(windows)]
    {
        let real = fd_real_path(dir)?;
        let mut out = Vec::new();
        for entry in fs::read_dir(&real)? {
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            if !is_symlink_or_reparse(&meta) && meta.is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    out.push(name.to_owned());
                }
            }
        }
        Ok(out)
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
        Ok(windows_file_info(file)?.n_number_of_links as u64)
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
        let index = ((info.n_file_index_high as u64) << 32) | (info.n_file_index_low as u64);
        Ok((info.dw_volume_serial_number as u64, index))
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

/// Creates a symbolic link at `link` pointing to `target`.
pub(crate) fn create_symlink(target: &str, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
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
}

// ---- Windows Win32 FFI helpers ----

#[cfg(windows)]
#[repr(C)]
struct ByHandleFileInformation {
    dw_file_attributes: u32,
    ft_creation_time: [u32; 2],
    ft_last_access_time: [u32; 2],
    ft_last_write_time: [u32; 2],
    dw_volume_serial_number: u32,
    n_file_size_high: u32,
    n_file_size_low: u32,
    n_number_of_links: u32,
    n_file_index_high: u32,
    n_file_index_low: u32,
}

#[cfg(windows)]
fn windows_file_info(file: &File) -> io::Result<ByHandleFileInformation> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            hFile: *mut c_void,
            lpFileInformation: *mut ByHandleFileInformation,
        ) -> i32;
    }

    let mut info = ByHandleFileInformation {
        dw_file_attributes: 0,
        ft_creation_time: [0; 2],
        ft_last_access_time: [0; 2],
        ft_last_write_time: [0; 2],
        dw_volume_serial_number: 0,
        n_file_size_high: 0,
        n_file_size_low: 0,
        n_number_of_links: 0,
        n_file_index_high: 0,
        n_file_index_low: 0,
    };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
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
fn windows_create_private_dir(path: &Path) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER_CLASS: u32 = 1;
    const SDDL_REVISION_1: u32 = 1;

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
        return Err(io::Error::last_os_error());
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
        return Err(io::Error::other("missing process user SID"));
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
            return Err(io::Error::other("SID string too long"));
        }
    }
    let sid_slice = unsafe { std::slice::from_raw_parts(sid_ptr, sid_len) };
    let sid_str = String::from_utf16(sid_slice).map_err(|_| io::Error::other("invalid SID UTF-16"))?;
    if sid_str.is_empty() || !sid_str.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(io::Error::other("unexpected SID format"));
    }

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
        return Err(io::Error::last_os_error());
    }
    let _sd_guard = LocalMemGuard(sd);

    let sa = SecurityAttributes {
        n_length: std::mem::size_of::<SecurityAttributes>() as u32,
        lp_security_descriptor: sd,
        b_inherit_handle: 0,
    };
    let path_w: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    if unsafe { CreateDirectoryW(path_w.as_ptr(), &sa) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_path_prefix_and_component_checks_block_escapes() {
        assert_eq!(strip_windows_verbatim(r"\\?\C:\repo\a.txt"), r"C:\repo\a.txt");
        assert_eq!(strip_windows_verbatim(r"\\?\UNC\srv\share\a"), r"\\srv\share\a");
        assert!(windows_path_starts_with(r"\\?\C:\Repo\Sub\a.txt", r"c:\repo"));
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
}
