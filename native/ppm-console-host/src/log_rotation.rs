//! Rotation for the service's log: once `service.log` passes its size cap it becomes
//! `service.log.1`, the older copies move down one, and the oldest falls off. A real install runs
//! for months; starting the file over (what the test build did) would throw away exactly the history
//! that explains a bad night.

use std::path::{Path, PathBuf};

/// One file's size cap.
pub const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
/// Older copies kept next to the live file: at most `(KEEP + 1) * MAX_FILE_BYTES` on disk.
pub const KEEP: u32 = 4;

fn numbered(dir: &Path, base: &str, n: u32) -> PathBuf {
    dir.join(format!("{base}.{n}"))
}

/// Shift `base` → `base.1` → … → `base.keep`, dropping what was in `base.keep`. Missing files are
/// skipped; the first error stops the shift (the live file is then appended to, never lost).
pub fn rotate(dir: &Path, base: &str, keep: u32) -> std::io::Result<()> {
    if keep == 0 {
        return std::fs::remove_file(dir.join(base));
    }
    let oldest = numbered(dir, base, keep);
    if oldest.exists() {
        std::fs::remove_file(&oldest)?;
    }
    for n in (1..keep).rev() {
        let from = numbered(dir, base, n);
        if from.exists() {
            std::fs::rename(&from, numbered(dir, base, n + 1))?;
        }
    }
    let live = dir.join(base);
    if live.exists() {
        std::fs::rename(&live, numbered(dir, base, 1))?;
    }
    Ok(())
}

pub fn needs_rotation(len: u64) -> bool {
    len > MAX_FILE_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ppm-ch-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read(dir: &Path, name: &str) -> Option<String> {
        std::fs::read_to_string(dir.join(name)).ok()
    }

    #[test]
    fn copies_move_down_and_the_oldest_falls_off() {
        let dir = scratch("shift");
        for gen in 0..6 {
            std::fs::write(dir.join("service.log"), format!("gen{gen}")).unwrap();
            rotate(&dir, "service.log", 3).unwrap();
        }
        assert_eq!(read(&dir, "service.log"), None, "the live file starts fresh after a rotation");
        assert_eq!(read(&dir, "service.log.1").as_deref(), Some("gen5"));
        assert_eq!(read(&dir, "service.log.2").as_deref(), Some("gen4"));
        assert_eq!(read(&dir, "service.log.3").as_deref(), Some("gen3"));
        assert_eq!(read(&dir, "service.log.4"), None, "never more than `keep` copies");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotating_with_nothing_there_is_harmless() {
        let dir = scratch("empty");
        rotate(&dir, "service.log", KEEP).unwrap();
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_cap_is_exclusive() {
        assert!(!needs_rotation(MAX_FILE_BYTES));
        assert!(needs_rotation(MAX_FILE_BYTES + 1));
    }
}
