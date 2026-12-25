//! Gives a private file or folder back to the user when an elevated PPM made it before the private descriptor named
//! its owner: the Administrators group (an elevated token's default owner) owned it, and the owner check guarding it
//! refused it for good.
//!
//! Only an object that is otherwise private is repaired: owned by `BUILTIN\Administrators` (which only an elevated
//! process can make an owner, so an ordinary user cannot plant one) and let in to no one but the user and SYSTEM.
//! Anything else is left as it is and still refused. The change is made on the opened handle, without following a
//! reparse point, so the object judged is the object changed.

use super::{
    windows_current_user_sid, windows_file_privacy_parts, WindowsOwner, WindowsPrivacyCheck, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_ALL,
};
use std::{
    ffi::c_void,
    fs::OpenOptions,
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
};

const SE_FILE_OBJECT: u32 = 1;
const OWNER_SECURITY_INFORMATION: u32 = 0x0000_0001;
const READ_CONTROL: u32 = 0x0002_0000;
const WRITE_OWNER: u32 = 0x0008_0000;

#[link(name = "advapi32")]
extern "system" {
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

/// Makes the user the owner of `path` (a file or folder) when it is owned by the Administrators group and otherwise
/// private. `Ok(true)` when it was changed, `Ok(false)` when it was left alone.
pub(crate) fn repair_admin_owned_private_path(path: &Path) -> io::Result<bool> {
    let handle = OpenOptions::new()
        .access_mode(READ_CONTROL | WRITE_OWNER)
        .share_mode(FILE_SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if handle.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok(false);
    }
    let (owner, dacl) = windows_file_privacy_parts(&handle)?;
    if owner != WindowsOwner::Administrators || dacl != WindowsPrivacyCheck::Private {
        return Ok(false);
    }
    let user = windows_current_user_sid()?;
    let rc = unsafe {
        SetSecurityInfo(
            handle.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            user.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    Ok(true)
}

/// Test helper: makes `sid` (e.g. `S-1-5-32-544`) the owner of `path`. Naming a group as owner needs an elevated
/// process, so callers skip when this fails.
#[cfg(test)]
pub(crate) fn test_set_path_owner_sid(path: &Path, sid: &str) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSidToSidW(StringSid: *const u16, Sid: *mut *mut c_void) -> i32;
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

    let sid_w: Vec<u16> = sid.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sid_ptr: *mut c_void = std::ptr::null_mut();
    if unsafe { ConvertStringSidToSidW(sid_w.as_ptr(), &mut sid_ptr) } == 0 || sid_ptr.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _sid_guard = super::LocalMemGuard(sid_ptr);
    let mut path_w: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let rc = unsafe {
        SetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            sid_ptr,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{check_file_privacy, open_dir_nofollow, test_set_path_dacl_sddl};

    const ADMINISTRATORS: &str = "S-1-5-32-544";

    fn privacy(dir: &Path) -> WindowsPrivacyCheck {
        check_file_privacy(&open_dir_nofollow(dir).unwrap()).unwrap()
    }

    /// The state an elevated run before the owner fix left behind: a private folder owned by Administrators. Needs an
    /// elevated test process (Windows Sandbox is one) to make that state; elsewhere it says so and passes.
    #[test]
    fn an_administrators_owned_private_folder_is_given_back_and_an_open_one_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        let private = tmp.path().join("secrets");
        let open = tmp.path().join("open");
        for (dir, extra) in [(&private, ""), (&open, "(A;OICI;FR;;;WD)")] {
            std::fs::create_dir(dir).unwrap();
            test_set_path_dacl_sddl(dir, true, extra).unwrap();
            if let Err(e) = test_set_path_owner_sid(dir, ADMINISTRATORS) {
                // Where the run must prove it (Windows Sandbox sets PPM_TEST_REQUIRE_ELEVATED), not being elevated fails.
                assert!(std::env::var_os("PPM_TEST_REQUIRE_ELEVATED").is_none(), "needs an elevated process: {e}");
                eprintln!("skipped: making Administrators the owner needs an elevated process ({e})");
                return;
            }
        }
        assert_eq!(privacy(&private), WindowsPrivacyCheck::NotOwnedByCurrentUser);
        assert!(repair_admin_owned_private_path(&private).unwrap());
        assert_eq!(privacy(&private), WindowsPrivacyCheck::Private);
        assert!(!repair_admin_owned_private_path(&private).unwrap(), "already the user's");

        assert!(!repair_admin_owned_private_path(&open).unwrap(), "a folder others may read is left alone");
        assert_eq!(privacy(&open), WindowsPrivacyCheck::NotOwnedByCurrentUser);
    }
}
