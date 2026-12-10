//! Where a script schedule's files live: `<home>/schedule-runs/<db name>/<schedule id>/`
//! (`script-files.ts`). The script is written as a module file the child imports, named by its
//! content so a run never picks up an edit made while it starts.
//!
//! `<db name>` is the database file's name without `.db` (`ppm-rs`, `ppm-rs.dev`, `ppm.dev` under `PPM_RS_HOME`), as
//! in TS, because two databases in one folder number their schedules on their own. In `~/.ppm` it is never PPM 0.27's
//! `ppm/`, and nothing is carried over from there on an upgrade: the folder holds only the script file, written again
//! from the database at every start, and a script's `ctx.state` lives in the database (`schedules.state_json`).
use crate::storage::platform_win;
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::{Path, PathBuf}};

pub fn run_dir(home: &Path, id: i64) -> PathBuf {
    let db = crate::storage::db_path(home).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
    run_dir_for(home, db.as_deref().unwrap_or("ppm-rs.db"), id)
}

fn run_dir_for(home: &Path, db_file: &str, id: i64) -> PathBuf {
    home.join("schedule-runs").join(db_file.strip_suffix(".db").unwrap_or(db_file)).join(id.to_string())
}

fn is_script_file(name: &str) -> bool {
    name.strip_prefix("script-").and_then(|n| n.strip_suffix(".mjs")).is_some_and(|h| h.len() == 12 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// Older versions are removed; only one child runs per schedule, and it has imported its file
/// before an edit can restart it.
pub fn write_script(home: &Path, id: i64, source: &str) -> std::io::Result<PathBuf> {
    let dir = run_dir(home, id);
    platform_win::create_private_dir_all(&dir)?;
    let digest = Sha256::digest(source.as_bytes());
    let hex: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    let name = format!("script-{hex}.mjs");
    let file = dir.join(&name);
    if !file.exists() {
        let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
        let wrote = platform_win::open_private_create_new(&tmp)
            .and_then(|mut f| f.write_all(source.as_bytes()));
        if let Err(e) = wrote {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = fs::rename(&tmp, &file) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    }
    for entry in fs::read_dir(&dir)?.flatten() {
        let old = entry.file_name().to_string_lossy().into_owned();
        if old != name && is_script_file(&old) {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(file)
}

pub fn remove_run_dir(home: &Path, id: i64) {
    let _ = fs::remove_dir_all(run_dir(home, id));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_database_has_its_own_run_folders_and_none_is_ppm_0_27s() {
        let home = Path::new("/h");
        assert_eq!(run_dir_for(home, "ppm-rs.db", 3), home.join("schedule-runs/ppm-rs/3"));
        assert_eq!(run_dir_for(home, "ppm-rs.dev.db", 3), home.join("schedule-runs/ppm-rs.dev/3"));
        assert_eq!(run_dir_for(home, "ppm.dev.db", 3), home.join("schedule-runs/ppm.dev/3"), "PPM_RS_HOME's profile name");
        assert_eq!(run_dir(home, 3), home.join("schedule-runs/ppm-rs/3"), "the default database under test");
    }

    #[test]
    fn a_script_is_named_by_content_and_old_ones_go() {
        let home = tempfile::tempdir().unwrap();
        let a = write_script(home.path(), 7, "export default 1").unwrap();
        let b = write_script(home.path(), 7, "export default 2").unwrap();
        assert_ne!(a, b);
        assert!(!a.exists() && b.exists());
        assert_eq!(fs::read_to_string(&b).unwrap(), "export default 2");
        remove_run_dir(home.path(), 7);
        assert!(!b.exists());
    }
}
