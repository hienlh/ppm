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
    fs::{self, File},
    io,
    path::Path,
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
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const WRITE_DAC: u32 = 0x0004_0000;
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
    struct FileTime {
        low_date_time: u32,
        high_date_time: u32,
    }
    #[repr(C)]
    #[allow(dead_code)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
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
    }
    #[cfg(test)]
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

    pub(crate) fn create_private_dir_all(path: &Path) -> io::Result<()> {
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
        let handle = unsafe {
            CreateFileW(
                w.as_ptr(),
                WRITE_DAC | FILE_READ_ATTRIBUTES,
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
                GENERIC_WRITE | WRITE_DAC | FILE_READ_ATTRIBUTES,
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
                WRITE_DAC | FILE_READ_ATTRIBUTES,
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

    pub(crate) fn file_identity_handle(file: &File) -> io::Result<(u64, u64, u64)> {
        let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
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

    pub(crate) fn file_identity_path(
        path: &Path,
        follow_symlinks: bool,
    ) -> io::Result<(u64, u64, u64)> {
        let st = file_stat_path(path, follow_symlinks)?;
        Ok((st.dev, st.ino, st.nlink))
    }

    #[cfg(test)]
    pub(super) fn read_dacl_sddl(path: &Path) -> io::Result<String> {
        const READ_CONTROL: u32 = 0x0002_0000;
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
}

#[cfg(windows)]
pub(crate) use win::{
    create_private_dir_all, file_identity_handle, file_identity_path, file_stat_nofollow,
    open_private_create_new, open_private_truncate, open_regular_nofollow, set_executable,
    set_owner_only_permissions,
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
        #[cfg(windows)]
        assert!(read_perm_snapshot(&solo).starts_with("D:P("));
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
}
