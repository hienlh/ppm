//! Seals saved-connection secrets (AES-256-GCM) under a random key kept in the protected `secrets/` folder.
//!
//! The key is published atomically: written whole to a private temp file, then moved to its final name with a single
//! no-replace rename (Linux `renameat2(RENAME_NOREPLACE)`), so the live name never has two links, a concurrent reader
//! sees either no key or a complete one, a crash leaves at most an unused private temp file, and two initialisers
//! agree on a single winner.
//! Every read re-checks the file: regular, not a symlink, owned by this user, no group/other bits, one link, 32 bytes.
use crate::protected::Protected;
use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::rand::{SecureRandom, SystemRandom};
#[cfg(any(unix, test))]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
};

pub(crate) const KEY_FILE: &str = "db-connections.key";
const PREFIX: &str = "ppmrs1:";
const CONTEXT: &[u8] = b"ppm-rs saved database connection v1";

pub(crate) fn key_path(data: &Path) -> PathBuf {
    data.join("secrets").join(KEY_FILE)
}

#[cfg(unix)]
fn euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn refuse(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

#[cfg(any(not(unix), test))]
fn validate_windows_dir_privacy(check: crate::platform::WindowsPrivacyCheck) -> io::Result<()> {
    match check {
        crate::platform::WindowsPrivacyCheck::Private => Ok(()),
        crate::platform::WindowsPrivacyCheck::NotOwnedByCurrentUser
        | crate::platform::WindowsPrivacyCheck::ReadableByOthers => {
            Err(refuse("The secrets folder must be private to this user"))
        }
    }
}

#[cfg(any(not(unix), test))]
fn validate_windows_key_privacy(check: crate::platform::WindowsPrivacyCheck) -> io::Result<()> {
    match check {
        crate::platform::WindowsPrivacyCheck::Private => Ok(()),
        crate::platform::WindowsPrivacyCheck::NotOwnedByCurrentUser => {
            Err(refuse("The database key belongs to another user"))
        }
        crate::platform::WindowsPrivacyCheck::ReadableByOthers => {
            Err(refuse("The database key is readable by other users"))
        }
    }
}

fn validate_dir_handle(dir_handle: &std::fs::File) -> io::Result<()> {
    #[cfg(unix)]
    {
        let meta = dir_handle.metadata()?;
        if !meta.is_dir() {
            return Err(refuse("The secrets folder is not a folder"));
        }
        if meta.uid() != euid() || meta.mode() & 0o077 != 0 {
            return Err(refuse("The secrets folder must be private to this user"));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        validate_windows_dir_privacy(crate::platform::check_file_privacy(dir_handle)?)
    }
}

/// Opens an existing `secrets/` directory without following symlinks/reparse points and validates
/// ownership and privacy on the retained handle. Propagates `NotFound` when the folder is absent.
fn open_existing_private_dir(dir: &Path) -> io::Result<std::fs::File> {
    let open = || match crate::platform::open_dir_nofollow(dir) {
        Ok(h) => Ok(h),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(e),
        Err(_) => Err(refuse("The secrets folder is not a folder")),
    };
    let dir_handle = open()?;
    #[cfg(not(unix))]
    {
        // A folder an elevated run made before PPM named the owner belongs to the Administrators group: give it back
        // to the user once (only when it is otherwise private), then judge it afresh.
        if crate::platform::check_file_privacy(&dir_handle)? == crate::platform::WindowsPrivacyCheck::NotOwnedByCurrentUser
            && crate::platform::repair_admin_owned_private_path(dir).unwrap_or(false)
        {
            drop(dir_handle);
            let reopened = open()?;
            validate_dir_handle(&reopened)?;
            return Ok(reopened);
        }
    }
    validate_dir_handle(&dir_handle)?;
    Ok(dir_handle)
}

/// Opens and validates `secrets/` first; creates it with private permissions/DACL only if absent,
/// then opens and validates the retained directory handle.
fn open_or_create_private_dir(dir: &Path) -> io::Result<std::fs::File> {
    match open_existing_private_dir(dir) {
        Ok(h) => return Ok(h),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        Err(_) => (),
    }
    #[cfg(unix)]
    {
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    #[cfg(not(unix))]
    {
        match crate::platform::create_dir_all_private_0700(dir) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(refuse("The secrets folder is not a folder"));
            }
            Err(e) => return Err(e),
        }
    }
    open_existing_private_dir(dir)
}

fn read_key_at(dir_handle: &std::fs::File, #[cfg_attr(unix, allow(unused_variables))] dir: &Path) -> io::Result<[u8; 32]> {
    let mut file = crate::platform::openat_file_nofollow(dir_handle, KEY_FILE)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(refuse("The database key is not a regular file"));
    }
    #[cfg(unix)]
    {
        if meta.uid() != euid() {
            return Err(refuse("The database key belongs to another user"));
        }
        if meta.mode() & 0o077 != 0 {
            return Err(refuse("The database key is readable by other users"));
        }
    }
    #[cfg(not(unix))]
    {
        // Validate both owner SID and DACL on the opened handle before reading any key bytes. A key an elevated run
        // left to the Administrators group is given back once (inside the private folder just validated), and the
        // same handle is judged again.
        let mut check = crate::platform::check_file_privacy(&file)?;
        if check == crate::platform::WindowsPrivacyCheck::NotOwnedByCurrentUser
            && crate::platform::repair_admin_owned_private_path(&dir.join(KEY_FILE)).unwrap_or(false)
        {
            check = crate::platform::check_file_privacy(&file)?;
        }
        validate_windows_key_privacy(check)?;
    }
    if crate::platform::file_nlink(&file)? != 1 {
        return Err(refuse("The database key has another hard link"));
    }
    if meta.len() != 32 {
        return Err(refuse("The database key has the wrong length"));
    }
    let mut key = [0u8; 32];
    file.read_exact(&mut key)?;
    Ok(key)
}

#[cfg(test)]
fn read_key(path: &Path) -> io::Result<[u8; 32]> {
    let dir = path.parent().expect("key has a folder");
    let dir_handle = open_existing_private_dir(dir)?;
    read_key_at(&dir_handle, dir)
}

fn create_key_at(dir_handle: &std::fs::File) -> io::Result<()> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| io::Error::other("no random bytes"))?;
    crate::platform::publish_noreplace_in_dir(dir_handle, KEY_FILE, &bytes)
}

/// Loads the key, creating it on first use. `guard` is refreshed after a creation so the new file is protected.
pub(crate) fn load_key(data: &Path, guard: &Protected) -> io::Result<[u8; 32]> {
    let path = key_path(data);
    let dir = path.parent().expect("key has a folder");
    // Validate and retain the secrets directory handle before any existing-key lookup so a
    // widened parent DACL/mode or swapped symlink/reparse-point parent is always rejected.
    let dir_handle = open_or_create_private_dir(dir)?;
    match read_key_at(&dir_handle, dir) {
        Ok(key) => return Ok(key),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        Err(_) => (),
    }
    create_key_at(&dir_handle)?;
    guard.refresh()?;
    read_key_at(&dir_handle, dir)
}

pub(crate) fn seal(key: &[u8; 32], plain: &str) -> io::Result<String> {
    let mut nonce = [0u8; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| io::Error::other("no random bytes"))?;
    let cipher = Aes256Gcm::new(key.into());
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload { msg: plain.as_bytes(), aad: CONTEXT },
        )
        .map_err(|_| io::Error::other("sealing failed"))?;
    let mut out = nonce.to_vec();
    out.extend(sealed);
    Ok(format!("{PREFIX}{}", STANDARD.encode(out)))
}

#[cfg(test)]
pub(crate) fn is_sealed(text: &str) -> bool {
    text.starts_with(PREFIX)
}

pub(crate) fn open(key: &[u8; 32], sealed: &str) -> io::Result<String> {
    let bytes = STANDARD
        .decode(sealed.strip_prefix(PREFIX).ok_or_else(|| refuse("Not a sealed value"))?)
        .map_err(|_| refuse("Sealed value is damaged"))?;
    if bytes.len() < 12 + 16 {
        return Err(refuse("Sealed value is damaged"));
    }
    let (nonce, body) = bytes.split_at(12);
    let plain = Aes256Gcm::new(key.into())
        .decrypt(Nonce::from_slice(nonce), Payload { msg: body, aad: CONTEXT })
        .map_err(|_| refuse("Sealed value does not open with this key"))?;
    String::from_utf8(plain).map_err(|_| refuse("Sealed value is not text"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::{sync::Arc, thread};

    fn path_nlink(path: &Path) -> u64 {
        let f = crate::platform::open_regular_nofollow(path).unwrap();
        crate::platform::file_nlink(&f).unwrap()
    }

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, Arc<Protected>) {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let home = temp.path().join("home");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&home).unwrap();
        let guard = Arc::new(Protected::new(&data, &home).unwrap());
        (temp, data, home, guard)
    }

    #[test]
    fn concurrent_first_use_agrees_on_one_complete_key() {
        let (_t, data, _home, guard) = setup();
        let keys: Vec<[u8; 32]> = (0..16)
            .map(|_| {
                let (d, g) = (data.clone(), guard.clone());
                thread::spawn(move || load_key(&d, &g).unwrap())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect();
        assert!(keys.iter().all(|k| *k == keys[0]));
        let path = key_path(&data);
        let meta = fs::metadata(&path).unwrap();
        assert_eq!((meta.len(), path_nlink(&path)), (32, 1));
        #[cfg(unix)]
        assert_eq!(meta.mode() & 0o777, 0o600);
        let leftovers = fs::read_dir(data.join("secrets"))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name() != KEY_FILE)
            .count();
        assert_eq!(leftovers, 0);
        #[cfg(unix)]
        assert_eq!(fs::metadata(data.join("secrets")).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn readers_never_see_a_half_published_key_and_the_live_name_has_one_link() {
        let (_t, data, _home, guard) = setup();
        let path = key_path(&data);
        crate::platform::create_dir_all_private_0700(path.parent().unwrap()).unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let (p, stop) = (path.clone(), stop.clone());
                thread::spawn(move || {
                    let mut seen = 0u32;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        match read_key(&p) {
                            Ok(_) => seen += 1,
                            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                            Err(e) => panic!("a reader was refused during publication: {e}"),
                        }
                    }
                    seen
                })
            })
            .collect();
        for round in 0..200 {
            // Moved away, not deleted: a reader holding the old key open would otherwise see a link count of 0.
            let _ = fs::rename(&path, data.join(format!("old-{round}")));
            let writers: Vec<_> = (0..4)
                .map(|_| {
                    let (d, g) = (data.clone(), guard.clone());
                    thread::spawn(move || load_key(&d, &g).unwrap())
                })
                .collect();
            let keys: Vec<_> = writers.into_iter().map(|h| h.join().unwrap()).collect();
            assert!(keys.iter().all(|k| *k == keys[0]), "round {round}");
            assert_eq!(path_nlink(&path), 1);
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(readers.into_iter().map(|h| h.join().unwrap()).sum::<u32>() > 0);
    }

    #[test]
    fn a_leftover_temp_file_does_not_block_the_key() {
        let (_t, data, _home, guard) = setup();
        let dir = data.join("secrets");
        crate::platform::create_dir_all_private_0700(&dir).unwrap();
        fs::write(dir.join(".db-key-deadbeef.tmp"), [9u8; 32]).unwrap();
        assert!(load_key(&data, &guard).is_ok());
        assert_eq!(path_nlink(&key_path(&data)), 1);
    }

    #[test]
    fn the_key_and_its_aliases_are_protected() {
        let (t, data, _home, guard) = setup();
        load_key(&data, &guard).unwrap();
        let path = key_path(&data);
        assert!(guard.refuses(&fs::metadata(&path).unwrap()).unwrap());
        let alias = t.path().join("alias");
        fs::hard_link(&path, &alias).unwrap();
        assert!(guard.refuses(&fs::metadata(&alias).unwrap()).unwrap());
        // A backup copy dropped into the secrets folder is covered by the folder.
        let backup = data.join("secrets/db-connections.key.bak");
        fs::write(&backup, [1u8; 32]).unwrap();
        guard.refresh().unwrap();
        assert!(guard.refuses(&fs::metadata(&backup).unwrap()).unwrap());
    }

    #[test]
    fn refuses_a_key_that_is_not_a_private_regular_file_of_32_bytes() {
        let (t, data, _home, guard) = setup();
        let path = key_path(&data);
        load_key(&data, &guard).unwrap();
        #[cfg(unix)]
        {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            assert!(load_key(&data, &guard).is_err());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(load_key(&data, &guard).is_ok());
        }
        #[cfg(windows)]
        {
            // Extra readable principal (Everyone / Users) on an existing user-owned 32-byte key must be refused.
            crate::platform::test_set_path_dacl_sddl(&path, false, "(A;;FR;;;WD)").unwrap();
            let err = load_key(&data, &guard).unwrap_err();
            assert!(err.to_string().contains("readable by other users"), "{err}");
            crate::platform::test_set_path_dacl_sddl(&path, false, "(A;;FR;;;BU)").unwrap();
            assert!(load_key(&data, &guard).is_err());
            // Restoring owner+SYSTEM only must be accepted again.
            crate::platform::test_set_path_dacl_sddl(&path, false, "").unwrap();
            assert!(load_key(&data, &guard).is_ok());
        }
        let alias = t.path().join("alias");
        fs::hard_link(&path, &alias).unwrap();
        assert!(load_key(&data, &guard).is_err());
        fs::remove_file(&alias).unwrap();
        fs::write(&path, [0u8; 31]).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(load_key(&data, &guard).is_err());
        fs::remove_file(&path).unwrap();
        #[cfg(unix)]
        {
            let target = t.path().join("target");
            fs::write(&target, [3u8; 32]).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert!(load_key(&data, &guard).is_err());
            fs::remove_file(&path).unwrap();
        }
        fs::create_dir(&path).unwrap();
        assert!(load_key(&data, &guard).is_err());
    }

    #[test]
    fn refuses_a_secrets_folder_open_to_others() {
        let (_t, data, _home, guard) = setup();
        let dir = data.join("secrets");
        fs::create_dir(&dir).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        #[cfg(windows)]
        crate::platform::test_set_path_dacl_sddl(&dir, true, "(A;OICI;FR;;;WD)").unwrap();
        assert!(load_key(&data, &guard).is_err());
        assert!(!key_path(&data).exists());
    }

    #[test]
    fn refuses_pre_existing_valid_private_key_when_parent_folder_dacl_or_kind_changes() {
        let (_t, data, _home, guard) = setup();
        let dir = data.join("secrets");
        let path = key_path(&data);
        let expected = load_key(&data, &guard).unwrap();

        // Change ONLY the parent folder permissions/DACL while leaving the key itself valid & private.
        #[cfg(unix)]
        {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
            let err = load_key(&data, &guard).unwrap_err();
            assert!(err.to_string().contains("private to this user"), "{err}");
            assert!(read_key(&path).is_err());

            fs::set_permissions(&dir, fs::Permissions::from_mode(0o770)).unwrap();
            assert!(load_key(&data, &guard).is_err());

            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(load_key(&data, &guard).unwrap(), expected);

            // Replacing the parent folder with a symlink to a valid private folder must also be refused.
            let real_dir = data.join("real-secrets");
            fs::rename(&dir, &real_dir).unwrap();
            std::os::unix::fs::symlink(&real_dir, &dir).unwrap();
            let err = load_key(&data, &guard).unwrap_err();
            assert!(err.to_string().contains("not a folder"), "{err}");
            assert!(read_key(&path).is_err());
        }
        #[cfg(windows)]
        {
            // Non-inheriting extra read or child-replace rights on ONLY the parent directory must
            // refuse loading the pre-existing valid private key inside it.
            crate::platform::test_set_path_dacl_sddl(&dir, true, "(A;;FR;;;WD)").unwrap();
            let err = load_key(&data, &guard).unwrap_err();
            assert!(err.to_string().contains("private to this user"), "{err}");
            assert!(read_key(&path).is_err());

            // Extra write/delete-child rights on ONLY the parent directory (Users full access on dir).
            crate::platform::test_set_path_dacl_sddl(&dir, true, "(A;;FA;;;BU)").unwrap();
            assert!(load_key(&data, &guard).is_err());
            assert!(read_key(&path).is_err());

            // Restoring protected owner+SYSTEM only allows loading the unchanged key again.
            crate::platform::test_set_path_dacl_sddl(&dir, true, "").unwrap();
            assert_eq!(load_key(&data, &guard).unwrap(), expected);
        }
    }

    /// A secrets folder and key an elevated run made before PPM named the owner belong to the Administrators group;
    /// they still load, given back to the user. Making that state needs an elevated test process (Windows Sandbox is
    /// one); elsewhere it says so and passes.
    #[cfg(windows)]
    #[test]
    fn a_secrets_folder_and_key_an_elevated_run_left_to_administrators_still_load() {
        let (_t, data, _home, guard) = setup();
        let expected = load_key(&data, &guard).unwrap();
        let dir = data.join("secrets");
        for p in [dir.clone(), dir.join(KEY_FILE)] {
            if let Err(e) = crate::platform::test_set_path_owner_sid(&p, "S-1-5-32-544") {
                // Where the run must prove it (Windows Sandbox sets PPM_TEST_REQUIRE_ELEVATED), not being elevated fails.
                assert!(std::env::var_os("PPM_TEST_REQUIRE_ELEVATED").is_none(), "needs an elevated process: {e}");
                eprintln!("skipped: making Administrators the owner needs an elevated process ({e})");
                return;
            }
        }
        assert_eq!(load_key(&data, &guard).unwrap(), expected);
        assert!(crate::platform::is_path_owned_by_current_user(&dir).unwrap());
        assert!(crate::platform::is_path_owned_by_current_user(&dir.join(KEY_FILE)).unwrap());
    }

    #[test]
    fn windows_key_and_dir_privacy_accept_owner_plus_system_and_refuse_extra_readable_principal() {
        use crate::platform::{
            evaluate_windows_dacl_privacy, WindowsAceKind, WindowsAcePrincipal, WindowsDaclAce,
        };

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
        let ok = evaluate_windows_dacl_privacy(true, true, false, &owner_and_system);
        assert!(validate_windows_key_privacy(ok).is_ok());
        assert!(validate_windows_dir_privacy(ok).is_ok());

        let with_extra_reader = [
            owner_and_system[0],
            owner_and_system[1],
            WindowsDaclAce {
                kind: WindowsAceKind::AccessAllowed,
                principal: WindowsAcePrincipal::Other,
            },
        ];
        let leaked = evaluate_windows_dacl_privacy(true, true, false, &with_extra_reader);
        let key_err = validate_windows_key_privacy(leaked).unwrap_err();
        assert!(key_err.to_string().contains("readable by other users"), "{key_err}");
        let dir_err = validate_windows_dir_privacy(leaked).unwrap_err();
        assert!(dir_err.to_string().contains("private to this user"), "{dir_err}");

        let wrong_owner = evaluate_windows_dacl_privacy(false, true, false, &owner_and_system);
        let owner_err = validate_windows_key_privacy(wrong_owner).unwrap_err();
        assert!(owner_err.to_string().contains("another user"), "{owner_err}");

        let null_dacl = evaluate_windows_dacl_privacy(true, true, true, &[]);
        assert!(validate_windows_key_privacy(null_dacl).is_err());
        assert!(validate_windows_dir_privacy(null_dacl).is_err());
    }

    #[test]
    fn seals_and_opens_and_rejects_tampering_and_other_keys() {
        let key = [7u8; 32];
        let sealed = seal(&key, "p@ss/word:1").unwrap();
        assert!(is_sealed(&sealed) && !sealed.contains("p@ss"));
        assert_ne!(sealed, seal(&key, "p@ss/word:1").unwrap());
        assert_eq!(open(&key, &sealed).unwrap(), "p@ss/word:1");
        assert!(open(&[8u8; 32], &sealed).is_err());
        let mut raw = STANDARD.decode(&sealed[PREFIX.len()..]).unwrap();
        *raw.last_mut().unwrap() ^= 1;
        assert!(open(&key, &format!("{PREFIX}{}", STANDARD.encode(raw))).is_err());
        assert!(open(&key, "plain").is_err());
    }
}
