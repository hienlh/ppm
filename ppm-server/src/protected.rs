//! Credential identities are collected with metadata calls. Never read credential contents.
use std::{
    collections::HashSet,
    fs, io,
    os::unix::fs::MetadataExt,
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
impl From<&fs::Metadata> for Identity {
    fn from(m: &fs::Metadata) -> Self {
        Self {
            device: m.dev(),
            inode: m.ino(),
            birth: m.created().ok(),
        }
    }
}
#[derive(Default)]
struct Known {
    current: HashSet<(u64, u64)>,
    previous: HashSet<Identity>,
}
pub struct Protected {
    files: Vec<PathBuf>,
    trees: Vec<PathBuf>,
    known: RwLock<Known>,
}
impl Protected {
    pub fn new(data: &Path, home: &Path) -> io::Result<Self> {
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
        let guard = Self {
            files,
            trees: vec![
                data.join("secrets"),
                data.join("vault-files"),
                data.join("backups"),
                home.join(".ppm-rs-backups"),
            ],
            known: Default::default(),
        };
        guard.refresh()?;
        Ok(guard)
    }
    pub fn refresh(&self) -> io::Result<()> {
        let mut ids = HashSet::new();
        for path in &self.files {
            match fs::metadata(path) {
                Ok(m) => {
                    ids.insert(Identity::from(&m));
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
            ids.insert(Identity::from(&m));
            if m.is_dir() {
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
}
