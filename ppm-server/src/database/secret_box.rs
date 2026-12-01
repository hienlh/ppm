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
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(crate) const KEY_FILE: &str = "db-connections.key";
const PREFIX: &str = "ppmrs1:";
const CONTEXT: &[u8] = b"ppm-rs saved database connection v1";

pub(crate) fn key_path(data: &Path) -> PathBuf {
    data.join("secrets").join(KEY_FILE)
}

fn euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn refuse(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn private_dir(dir: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(refuse("The secrets folder is not a folder"));
    }
    if meta.uid() != euid() || meta.mode() & 0o077 != 0 {
        return Err(refuse("The secrets folder must be private to this user"));
    }
    Ok(())
}

fn read_key(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(refuse("The database key is not a regular file"));
    }
    if meta.uid() != euid() {
        return Err(refuse("The database key belongs to another user"));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(refuse("The database key is readable by other users"));
    }
    if meta.nlink() != 1 {
        return Err(refuse("The database key has another hard link"));
    }
    if meta.len() != 32 {
        return Err(refuse("The database key has the wrong length"));
    }
    let mut key = [0u8; 32];
    file.read_exact(&mut key)?;
    Ok(key)
}

/// Gives `tmp` the name `path` only if nothing has it. An existing key is not an error: the first complete key wins.
#[cfg(target_os = "linux")]
fn publish(tmp: &Path, path: &Path) -> io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    match renameat_with(CWD, tmp, CWD, path, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(e) if e == rustix::io::Errno::EXIST => Ok(()),
        Err(e) if e == rustix::io::Errno::INVAL || e == rustix::io::Errno::NOSYS || e == rustix::io::Errno::OPNOTSUPP => {
            Err(io::Error::new(io::ErrorKind::Unsupported, "This filesystem cannot publish the database key atomically (rename without replacing)"))
        }
        Err(e) => Err(e.into()),
    }
}

/// Other Unixes: a hard link also fails when the name exists, but the live name has two links until the temp one is removed.
#[cfg(not(target_os = "linux"))]
fn publish(tmp: &Path, path: &Path) -> io::Result<()> {
    match fs::hard_link(tmp, path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

fn create_key(dir: &Path, path: &Path) -> io::Result<()> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| io::Error::other("no random bytes"))?;
    let mut tmp_name = [0u8; 8];
    SystemRandom::new()
        .fill(&mut tmp_name)
        .map_err(|_| io::Error::other("no random bytes"))?;
    let tmp = dir.join(format!(
        ".db-key-{}.tmp",
        tmp_name.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&tmp)?;
    let written = file.write_all(&bytes).and_then(|_| file.sync_all());
    drop(file);
    let published = written.and_then(|_| publish(&tmp, path));
    // On success the temp name is gone already (it was renamed); after a lost race or a failure it is removed here.
    let _ = fs::remove_file(&tmp);
    published?;
    File::open(dir).and_then(|d| d.sync_all())
}

/// Loads the key, creating it on first use. `guard` is refreshed after a creation so the new file is protected.
pub(crate) fn load_key(data: &Path, guard: &Protected) -> io::Result<[u8; 32]> {
    let path = key_path(data);
    let dir = path.parent().expect("key has a folder");
    match read_key(&path) {
        Ok(key) => return Ok(key),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        Err(_) => (),
    }
    private_dir(dir)?;
    create_key(dir, &path)?;
    guard.refresh()?;
    read_key(&path)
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
    use std::{os::unix::fs::PermissionsExt, sync::Arc, thread};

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
        let meta = fs::metadata(key_path(&data)).unwrap();
        assert_eq!((meta.len(), meta.mode() & 0o777, meta.nlink()), (32, 0o600, 1));
        let leftovers = fs::read_dir(data.join("secrets"))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name() != KEY_FILE)
            .count();
        assert_eq!(leftovers, 0);
        assert_eq!(fs::metadata(data.join("secrets")).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn readers_never_see_a_half_published_key_and_the_live_name_has_one_link() {
        let (_t, data, _home, guard) = setup();
        let path = key_path(&data);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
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
            assert_eq!(fs::metadata(&path).unwrap().nlink(), 1);
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(readers.into_iter().map(|h| h.join().unwrap()).sum::<u32>() > 0);
    }

    #[test]
    fn a_leftover_temp_file_does_not_block_the_key() {
        let (_t, data, _home, guard) = setup();
        let dir = data.join("secrets");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(dir.join(".db-key-deadbeef.tmp"), [9u8; 32]).unwrap();
        assert!(load_key(&data, &guard).is_ok());
        assert_eq!(fs::metadata(key_path(&data)).unwrap().nlink(), 1);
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
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(load_key(&data, &guard).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(load_key(&data, &guard).is_ok());
        let alias = t.path().join("alias");
        fs::hard_link(&path, &alias).unwrap();
        assert!(load_key(&data, &guard).is_err());
        fs::remove_file(&alias).unwrap();
        fs::write(&path, [0u8; 31]).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(load_key(&data, &guard).is_err());
        fs::remove_file(&path).unwrap();
        let target = t.path().join("target");
        fs::write(&target, [3u8; 32]).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(load_key(&data, &guard).is_err());
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(load_key(&data, &guard).is_err());
    }

    #[test]
    fn refuses_a_secrets_folder_open_to_others() {
        let (_t, data, _home, guard) = setup();
        fs::create_dir(data.join("secrets")).unwrap();
        fs::set_permissions(data.join("secrets"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(load_key(&data, &guard).is_err());
        assert!(!key_path(&data).exists());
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
