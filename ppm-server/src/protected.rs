//! Credential identities are collected with metadata calls. Never read credential contents.
use crate::storage::platform_win;
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::RwLock,
    time::SystemTime,
};

#[derive(Clone, Copy, Hash, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Identity {
    device: u64,
    inode: u64,
    birth: Option<SystemTime>,
}
#[cfg(unix)]
impl From<&fs::Metadata> for Identity {
    fn from(m: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: m.dev(),
            inode: m.ino(),
            birth: m.created().ok(),
        }
    }
}
#[cfg(windows)]
fn win_meta_sig(m: &fs::Metadata) -> Option<(u64, u64, u64)> {
    use std::os::windows::fs::MetadataExt;
    let ct = m.creation_time();
    let wt = m.last_write_time();
    if ct == 0 && wt == 0 {
        return None;
    }
    Some((ct, wt, m.file_size()))
}
#[derive(Default)]
struct Known {
    current: HashSet<(u64, u64)>,
    previous: HashSet<Identity>,
    #[cfg(windows)]
    win_meta: HashSet<(u64, u64, u64)>,
}
pub struct Protected {
    files: Vec<PathBuf>,
    trees: Vec<PathBuf>,
    known: RwLock<Known>,
}
impl Protected {
    pub fn new(data: &Path, home: &Path) -> io::Result<Self> {
        let active_db = crate::storage::db_path(data).unwrap_or_else(|_| data.join("ppm-rs.db"));
        Self::new_for_db(data, home, &active_db)
    }
    pub fn new_for_db(data: &Path, home: &Path, active_db: &Path) -> io::Result<Self> {
        let mut files = vec![home.join(".ppm/ppm.db"), home.join(".cloudflared/cert.pem")];
        files.extend(
            [
                "ppm-rs.db",
                "ppm-rs.db-wal",
                "ppm-rs.db-shm",
                "ppm-rs.db-journal",
                "query-audit.db",
                "design-share.key",
                "query-audit.db-shm",
                "query-audit.db-wal",
                "query-audit.db-journal",
                "secrets",
            ]
            .map(|n| data.join(n)),
        );
        for sidecar in [
            active_db.to_path_buf(),
            PathBuf::from(format!("{}-wal", active_db.display())),
            PathBuf::from(format!("{}-shm", active_db.display())),
            PathBuf::from(format!("{}-journal", active_db.display())),
        ] {
            if !files.contains(&sidecar) {
                files.push(sidecar);
            }
        }
        let mut trees = vec![
            data.join("secrets"),
            data.join("vault-files"),
            data.join("backups"),
            home.join(".ppm-rs-backups"),
        ];
        for extra in [
            crate::database::backup::vault_files_dir_for(active_db),
            crate::database::backup::backups_dir_with_user_home(data, Some(home)),
        ] {
            if !trees.contains(&extra) {
                trees.push(extra);
            }
        }
        let guard = Self {
            files,
            trees,
            known: Default::default(),
        };
        guard.refresh()?;
        Ok(guard)
    }
    pub fn refresh(&self) -> io::Result<()> {
        let mut ids = HashSet::new();
        #[cfg(windows)]
        let mut win_sigs = HashSet::new();
        for path in &self.files {
            match fs::metadata(path) {
                Ok(m) => {
                    #[cfg(unix)]
                    ids.insert(Identity::from(&m));
                    #[cfg(windows)]
                    {
                        if let Ok((device, inode, _)) = platform_win::file_identity_path(path, true) {
                            ids.insert(Identity { device, inode, birth: m.created().ok() });
                        }
                        if let Some(sig) = win_meta_sig(&m) {
                            win_sigs.insert(sig);
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        let mut pending = self.trees.clone();
        while let Some(path) = pending.pop() {
            let m = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            #[cfg(unix)]
            ids.insert(Identity::from(&m));
            #[cfg(windows)]
            {
                if let Ok((device, inode, _)) = platform_win::file_identity_path(&path, false) {
                    ids.insert(Identity { device, inode, birth: m.created().ok() });
                }
                if let Some(sig) = win_meta_sig(&m) {
                    win_sigs.insert(sig);
                }
            }
            if m.is_dir() && !platform_win::is_symlink_or_reparse(&m) {
                for entry in fs::read_dir(path)? {
                    pending.push(entry?.path());
                }
            }
        }
        // A credential rotated out of place can still exist under another name.
        let mut known = self
            .known
            .write()
            .map_err(|_| io::Error::other("credential registry unavailable"))?;
        known.current = ids.iter().map(|id| (id.device, id.inode)).collect();
        known.previous.extend(ids);
        #[cfg(windows)]
        known.win_meta.extend(win_sigs);
        Ok(())
    }
    pub(crate) fn snapshot(&self) -> io::Result<Vec<Identity>> {
        let known = self
            .known
            .read()
            .map_err(|_| io::Error::other("credential registry unavailable"))?;
        Ok(known.previous.iter().copied().collect())
    }
    pub(crate) fn remember(&self, ids: Vec<Identity>) -> io::Result<()> {
        self.known
            .write()
            .map_err(|_| io::Error::other("credential registry unavailable"))?
            .previous
            .extend(ids);
        Ok(())
    }
    pub fn refuses(&self, m: &fs::Metadata) -> io::Result<bool> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if m.is_file() && m.nlink() > 1 {
                self.refresh()?;
            }
            let known = self
                .known
                .read()
                .map_err(|_| io::Error::other("credential registry unavailable"))?;
            Ok(known.current.contains(&(m.dev(), m.ino()))
                || known.previous.contains(&Identity::from(m)))
        }
        #[cfg(windows)]
        {
            let known = self
                .known
                .read()
                .map_err(|_| io::Error::other("credential registry unavailable"))?;
            Ok(win_meta_sig(m).is_some_and(|sig| known.win_meta.contains(&sig)))
        }
    }
    pub fn refuses_file(&self, file: &fs::File) -> io::Result<bool> {
        let meta = file.metadata()?;
        let (dev, ino, nlink) = platform_win::file_identity_handle(file)?;
        if meta.is_file() && nlink > 1 {
            self.refresh()?;
        }
        let known = self
            .known
            .read()
            .map_err(|_| io::Error::other("credential registry unavailable"))?;
        let id = Identity {
            device: dev,
            inode: ino,
            birth: meta.created().ok(),
        };
        Ok(known.current.contains(&(dev, ino)) || known.previous.contains(&id))
    }
    #[allow(dead_code)]
    pub fn refuses_path(&self, path: &Path) -> io::Result<bool> {
        let meta = fs::metadata(path)?;
        let (dev, ino, nlink) = platform_win::file_identity_path(path, true)?;
        if meta.is_file() && nlink > 1 {
            self.refresh()?;
        }
        let known = self
            .known
            .read()
            .map_err(|_| io::Error::other("credential registry unavailable"))?;
        let id = Identity {
            device: dev,
            inode: ino,
            birth: meta.created().ok(),
        };
        Ok(known.current.contains(&(dev, ino)) || known.previous.contains(&id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn records_all_private_roots_at_startup_and_after_rotation() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = temp.path().join("data");
        let files = [
            data.join("ppm-rs.db"),
            data.join("secrets/token"),
            data.join("backups/one/db"),
            home.join(".ppm-rs-backups/two/db"),
            home.join(".cloudflared/cert.pem"),
            home.join(".ppm/ppm.db"),
        ];
        for path in &files {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"fixture").unwrap();
        }
        let set = Protected::new(&data, &home).unwrap();
        for (i, file) in files.iter().enumerate() {
            let alias = temp.path().join(format!("alias-{i}"));
            fs::hard_link(file, &alias).unwrap();
            assert!(set.refuses(&fs::metadata(&alias).unwrap()).unwrap());
            let replacement = file.with_extension("new");
            fs::write(&replacement, b"replacement fixture").unwrap();
            fs::rename(&replacement, file).unwrap();
            set.refresh().unwrap();
            assert!(set.refuses(&fs::metadata(file).unwrap()).unwrap());
            assert!(set.refuses(&fs::metadata(alias).unwrap()).unwrap());
        }
    }

    #[test]
    fn protects_active_profile_db_sidecars_vault_and_resolved_backups_dir() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = home.join(".ppm-rs");
        let active_db = data.join("ppm.dev.db");
        let files = [
            active_db.clone(),
            PathBuf::from(format!("{}-wal", active_db.display())),
            PathBuf::from(format!("{}-shm", active_db.display())),
            PathBuf::from(format!("{}-journal", active_db.display())),
            data.join("vault-files.dev/0123456789abcdef0123456789abcdef.bin"),
            home.join(".ppm-backups/ppm.dev-20261203T100000Z-hourly.db"),
        ];
        for path in &files {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"dev-secret-sentinel").unwrap();
        }
        let set = Protected::new_for_db(&data, &home, &active_db).unwrap();
        for (i, file) in files.iter().enumerate() {
            let alias = temp.path().join(format!("dev-alias-{i}"));
            fs::hard_link(file, &alias).unwrap();
            assert!(
                set.refuses(&fs::metadata(&alias).unwrap()).unwrap(),
                "expected protected refusal for {}",
                file.display()
            );
        }
    }
}
