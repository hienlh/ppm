//! The tunnel door's files under `ProgramData\PPM Console Host\tunnel\` (security design D19.2):
//! `tunnel.json` (what the core reads), `config.yml` and `credentials.json` (what cloudflared
//! reads). Written only on an administrator's `set-tunnel` through the admin pipe.
//!
//! - The folder and every file are created with their DACL in the same call (SYSTEM and
//!   Administrators full control, the tunnel service's SID read-only), owned by Administrators, so
//!   there is no moment in which another account can open them.
//! - Before any write, no part of the path may be a reparse point (a junction or link would send
//!   the write elsewhere) and the folders must be owned by SYSTEM, Administrators or
//!   TrustedInstaller (a folder a user created first could hold their own ACL).
//! - A file is written next to its final name and renamed over it: a crash never leaves half a
//!   credentials file. Nothing written here is ever logged.

use crate::tunnel_config::{check_credentials, config_yml, service_sid, TunnelSettings, TUNNEL_SERVICE_NAME};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HLOCAL};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT};
use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{CreateDirectoryW, CreateFileW, WriteFile, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE, FILE_SHARE_NONE};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
pub const SETTINGS_FILE: &str = "tunnel.json";
pub const CONFIG_FILE: &str = "config.yml";
pub const CREDENTIALS_FILE: &str = "credentials.json";
/// Owners a folder on the path may have: SYSTEM, Administrators, TrustedInstaller.
const TRUSTED_OWNERS: [&str; 3] = ["S-1-5-18", "S-1-5-32-544", "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"];

/// SDDL for the folder (inherited by what is created in it) or for one file. `owner_admins` is off
/// only for tests run as a normal user, who may not hand ownership to Administrators and is given
/// owner rights instead so the test can read back what it wrote.
fn sddl(folder: bool, owner_admins: bool) -> String {
    let sid = service_sid(TUNNEL_SERVICE_NAME);
    let inherit = if folder { "OICI" } else { "" };
    let (owner, test_owner) = if owner_admins { ("O:BA", String::new()) } else { ("", format!("(A;{inherit};FA;;;OW)")) };
    format!("{owner}D:P(A;{inherit};FA;;;SY)(A;{inherit};FA;;;BA)(A;{inherit};FR;;;{sid}){test_owner}")
}

/// Runs `f` with security attributes built from `sddl`, freeing the descriptor afterwards.
fn with_attributes<T>(sddl: &str, f: impl FnOnce(&SECURITY_ATTRIBUTES) -> Result<T, String>) -> Result<T, String> {
    let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(wide.as_ptr()), SDDL_REVISION_1, &mut sd, None) }.map_err(|e| format!("security descriptor: {e}"))?;
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
    let out = f(&sa);
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    out
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide_vec()
}

trait EncodeWideVec {
    fn encode_wide_vec(&self) -> Vec<u16>;
}

impl EncodeWideVec for std::ffi::OsStr {
    fn encode_wide_vec(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(std::iter::once(0)).collect()
    }
}

/// The string SID of whoever owns `path`.
fn owner_of(path: &Path) -> Result<String, String> {
    let w = wide(path);
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let err = unsafe { GetNamedSecurityInfoW(PCWSTR(w.as_ptr()), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, &mut sd) };
    if err.0 != 0 {
        return Err(format!("reading the owner of {}: error {}", path.display(), err.0));
    }
    let mut text = PWSTR::null();
    let r = unsafe { ConvertSidToStringSidW(owner, &mut text) };
    let s = if r.is_ok() { unsafe { text.to_string() }.map_err(|e| e.to_string()) } else { Err("owner SID".into()) };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    s
}

/// Every existing part of `path` from its root: none a reparse point, and the folders under
/// `trusted_from` owned by a trusted account (when `check_owner`).
fn check_path(path: &Path, trusted_from: &Path, check_owner: bool) -> Result<(), String> {
    let mut at = PathBuf::new();
    for part in path.components() {
        at.push(part);
        let Ok(meta) = std::fs::symlink_metadata(&at) else { continue };
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(format!("{} is a link or junction; refusing to write through it", at.display()));
        }
        if check_owner && at.starts_with(trusted_from) && meta.is_dir() {
            let owner = owner_of(&at)?;
            if !TRUSTED_OWNERS.contains(&owner.as_str()) {
                return Err(format!("{} is owned by {owner}, not by SYSTEM or Administrators", at.display()));
            }
        }
    }
    Ok(())
}

/// Where the files go and how they are protected.
pub struct TunnelFiles {
    pub dir: PathBuf,
    /// The product folder: it and everything below it must be owned by a trusted account.
    pub product_dir: PathBuf,
    /// Off only in tests, which run as a normal user.
    pub hardened: bool,
}

impl TunnelFiles {
    pub fn installed(paths: &crate::config::InstallPaths) -> Self {
        TunnelFiles { dir: paths.dir.join("tunnel"), product_dir: paths.dir.clone(), hardened: true }
    }

    fn ensure_dir(&self) -> Result<(), String> {
        check_path(&self.dir, &self.product_dir, self.hardened)?;
        if self.dir.is_dir() {
            return Ok(());
        }
        with_attributes(&sddl(true, self.hardened), |sa| unsafe { CreateDirectoryW(PCWSTR(wide(&self.dir).as_ptr()), Some(sa)) }.map_err(|e| format!("creating {}: {e}", self.dir.display())))?;
        check_path(&self.dir, &self.product_dir, self.hardened)
    }

    /// Creates `name` fresh with its DACL, writes it, and renames it over the old one.
    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let target = self.dir.join(name);
        let temp = self.dir.join(format!("{name}.new"));
        check_path(&target, &self.product_dir, self.hardened)?;
        let _ = std::fs::remove_file(&temp);
        with_attributes(&sddl(false, self.hardened), |sa| unsafe {
            // CREATE_NEW and no reparse following: a planted file or link at the temporary name fails here.
            let h = CreateFileW(PCWSTR(wide(&temp).as_ptr()), FILE_GENERIC_WRITE.0, FILE_SHARE_NONE, Some(sa), CREATE_NEW, FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT, None)
                .map_err(|e| format!("creating {name}: {e}"))?;
            let mut written = 0u32;
            let r = WriteFile(h, Some(bytes), Some(&mut written), None);
            let _ = CloseHandle(h);
            r.map_err(|e| format!("writing {name}: {e}"))?;
            if written as usize != bytes.len() {
                return Err(format!("writing {name}: short write"));
            }
            Ok(())
        })?;
        std::fs::rename(&temp, &target).map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("putting {name} in place: {e}")
        })
    }

    /// Checks everything, then writes the credentials, cloudflared's config and the settings.
    pub fn save(&self, s: &TunnelSettings, credentials: &[u8]) -> Result<(), String> {
        s.check()?;
        check_credentials(credentials, &s.tunnel_id)?;
        self.ensure_dir()?;
        let creds_path = self.dir.join(CREDENTIALS_FILE);
        self.write(CREDENTIALS_FILE, credentials)?;
        self.write(CONFIG_FILE, config_yml(s, &creds_path.to_string_lossy()).as_bytes())?;
        self.write(SETTINGS_FILE, serde_json::to_string_pretty(s).map_err(|e| e.to_string())?.as_bytes())
    }

    /// The saved settings, if any and still valid. A folder that fails the path checks counts as
    /// no tunnel at all: the door stays closed rather than open on files someone else placed.
    pub fn load(&self) -> Result<Option<TunnelSettings>, String> {
        let file = self.dir.join(SETTINGS_FILE);
        if !file.exists() {
            return Ok(None);
        }
        check_path(&file, &self.product_dir, self.hardened)?;
        let text = std::fs::read_to_string(&file).map_err(|e| format!("reading {SETTINGS_FILE}: {e}"))?;
        let s: TunnelSettings = serde_json::from_str(&text).map_err(|e| format!("{SETTINGS_FILE}: {e}"))?;
        s.check()?;
        Ok(Some(s))
    }

    /// Removes the folder and everything in it (`clear-tunnel`).
    pub fn clear(&self) -> Result<(), String> {
        if !self.dir.exists() {
            return Ok(());
        }
        check_path(&self.dir, &self.product_dir, self.hardened)?;
        std::fs::remove_dir_all(&self.dir).map_err(|e| format!("removing {}: {e}", self.dir.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> TunnelFiles {
        let mut n = [0u8; 8];
        getrandom::getrandom(&mut n).unwrap();
        let hex: String = n.iter().map(|b| format!("{b:02x}")).collect();
        let product = std::env::temp_dir().join(format!("ppm-console-host-tunnel-test-{hex}"));
        std::fs::create_dir_all(&product).unwrap();
        TunnelFiles { dir: product.join("tunnel"), product_dir: product, hardened: false }
    }

    fn settings() -> TunnelSettings {
        TunnelSettings { hostname: "console.example.com".into(), tunnel_id: "0f2b6a8e-3c4d-4e5f-8a9b-0c1d2e3f4a5b".into(), ppm_origins: vec!["https://ppm.example.com".into()], full: false }
    }

    fn credentials() -> Vec<u8> {
        format!(r#"{{"AccountTag":"acct","TunnelSecret":"{}","TunnelID":"0f2b6a8e-3c4d-4e5f-8a9b-0c1d2e3f4a5b"}}"#, "s".repeat(44)).into_bytes()
    }

    #[test]
    fn settings_are_saved_loaded_and_cleared() {
        let f = scratch();
        assert_eq!(f.load(), Ok(None));
        f.save(&settings(), &credentials()).unwrap();
        assert_eq!(f.load(), Ok(Some(settings())));
        let yml = std::fs::read_to_string(f.dir.join(CONFIG_FILE)).unwrap();
        assert!(yml.contains("hostname: console.example.com") && yml.contains(CREDENTIALS_FILE));
        assert_eq!(std::fs::read(f.dir.join(CREDENTIALS_FILE)).unwrap(), credentials());
        // A second save replaces the files in place.
        let mut full = settings();
        full.full = true;
        f.save(&full, &credentials()).unwrap();
        assert!(f.load().unwrap().unwrap().full);
        assert!(!f.dir.join(format!("{CONFIG_FILE}.new")).exists(), "no temporary file left");
        f.clear().unwrap();
        assert!(!f.dir.exists());
        let _ = std::fs::remove_dir_all(&f.product_dir);
    }

    #[test]
    fn nothing_is_written_for_bad_settings_or_another_tunnels_credentials() {
        let f = scratch();
        let mut bad = settings();
        bad.hostname = "x.trycloudflare.com".into();
        assert!(f.save(&bad, &credentials()).is_err());
        let other = String::from_utf8(credentials()).unwrap().replace("0f2b6a8e", "11111111");
        assert!(f.save(&settings(), other.as_bytes()).is_err());
        assert!(!f.dir.exists(), "checks come before the folder is made");
        let _ = std::fs::remove_dir_all(&f.product_dir);
    }

    #[test]
    fn the_folder_sddl_gives_the_tunnel_service_read_only() {
        let s = sddl(true, true);
        assert!(s.starts_with("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;S-1-5-80-"), "{s}");
        assert!(!sddl(false, true).contains("OICI"));
    }
}
