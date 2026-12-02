//! Whether a folder the service reads secrets from or writes them to is one only administrators
//! made and only administrators can change: no reparse point on the way (a junction or link would
//! send the read or write elsewhere), owned by SYSTEM, Administrators or TrustedInstaller (a folder
//! a user created first could carry their own ACL), and nobody else allowed to write into it.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows::Win32::Security::{GetAce, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
/// SYSTEM, Administrators, TrustedInstaller.
pub const TRUSTED_SIDS: [&str; 3] = ["S-1-5-18", "S-1-5-32-544", "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"];
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const INHERIT_ONLY_ACE: u8 = 0x08;
/// Rights that change a folder or what is in it: write data, append, write extended attributes,
/// delete children, write attributes, delete, change permissions, take ownership, generic write and
/// generic all.
const WRITE_RIGHTS: u32 = 0x2 | 0x4 | 0x10 | 0x40 | 0x100 | 0x1_0000 | 0x4_0000 | 0x8_0000 | 0x4000_0000 | 0x1000_0000;

pub fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

unsafe fn sid_string(sid: PSID) -> Option<String> {
    let mut text = PWSTR::null();
    ConvertSidToStringSidW(sid, &mut text).ok()?;
    let s = text.to_string().ok();
    let _ = LocalFree(Some(HLOCAL(text.0.cast())));
    s
}

/// The string SID of whoever owns `path`.
pub fn owner_of(path: &Path) -> Result<String, String> {
    let w = wide(path);
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let err = unsafe { GetNamedSecurityInfoW(PCWSTR(w.as_ptr()), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, &mut sd) };
    if err.0 != 0 {
        return Err(format!("reading the owner of {}: error {}", path.display(), err.0));
    }
    let s = unsafe { sid_string(owner) }.ok_or_else(|| "owner SID".to_string());
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    s
}

/// Every existing part of `path` from its root: none a reparse point, and the folders under
/// `trusted_from` owned by a trusted account (when `check_owner`).
pub fn check_path(path: &Path, trusted_from: &Path, check_owner: bool) -> Result<(), String> {
    let mut at = PathBuf::new();
    for part in path.components() {
        at.push(part);
        let Ok(meta) = std::fs::symlink_metadata(&at) else { continue };
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(format!("{} is a link or junction; refusing to go through it", at.display()));
        }
        if check_owner && at.starts_with(trusted_from) && meta.is_dir() {
            let owner = owner_of(&at)?;
            if !TRUSTED_SIDS.contains(&owner.as_str()) {
                return Err(format!("{} is owned by {owner}, not by SYSTEM or Administrators", at.display()));
            }
        }
    }
    Ok(())
}

/// The accounts other than SYSTEM, Administrators and TrustedInstaller that `dir`'s own DACL lets
/// change it (rules that only pass down to what is created inside are not counted). An empty list
/// is the answer wanted.
pub fn outside_writers(dir: &Path) -> Result<Vec<String>, String> {
    let w = wide(dir);
    let mut acl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let err = unsafe { GetNamedSecurityInfoW(PCWSTR(w.as_ptr()), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(&mut acl), None, &mut sd) };
    if err.0 != 0 {
        return Err(format!("reading the permissions of {}: error {}", dir.display(), err.0));
    }
    let mut found = Vec::new();
    let result = unsafe {
        if acl.is_null() {
            // No DACL at all means everyone may do anything.
            found.push("everyone (no DACL)".to_string());
            Ok(())
        } else {
            let count = (*acl).AceCount as u32;
            let mut out = Ok(());
            for i in 0..count {
                let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
                if GetAce(acl, i, &mut ace).is_err() || ace.is_null() {
                    out = Err(format!("reading rule {i} of {}", dir.display()));
                    break;
                }
                let header = &*(ace as *const ACE_HEADER);
                if header.AceType != ACCESS_ALLOWED_ACE_TYPE || header.AceFlags & INHERIT_ONLY_ACE != 0 {
                    continue;
                }
                let allowed = &*(ace as *const ACCESS_ALLOWED_ACE);
                if allowed.Mask & WRITE_RIGHTS == 0 {
                    continue;
                }
                let sid = sid_string(PSID(&allowed.SidStart as *const u32 as *mut core::ffi::c_void)).unwrap_or_else(|| "an unreadable SID".into());
                if !TRUSTED_SIDS.contains(&sid.as_str()) {
                    found.push(sid);
                }
            }
            out
        }
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    result.map(|_| found)
}

/// The service's data folder can be trusted with passkeys, the static key and the launcher's state:
/// no link anywhere on its path, owned by a trusted account, and nobody else may change it.
pub fn check_data_dir(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("{} does not exist", dir.display()));
    }
    check_path(dir, dir, true)?;
    let others = outside_writers(dir)?;
    if !others.is_empty() {
        return Err(format!("{} may be changed by {}", dir.display(), others.join(", ")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// System32 is owned by TrustedInstaller and only trusted accounts may change it.
    #[test]
    fn system32_is_a_trusted_folder() {
        let windir = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let sys = windir.join("System32");
        assert_eq!(check_data_dir(&sys), Ok(()));
    }

    /// A folder this test made is owned by the user running it, who may also change it: refused.
    #[test]
    fn a_folder_a_user_made_is_not() {
        let mut n = [0u8; 8];
        getrandom::getrandom(&mut n).unwrap();
        let hex: String = n.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("ppm-console-host-trust-{hex}"));
        std::fs::create_dir_all(&dir).unwrap();
        let e = check_data_dir(&dir).unwrap_err();
        assert!(e.contains("owned by") || e.contains("may be changed"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(check_data_dir(&dir).unwrap_err().contains("does not exist"));
    }
}
