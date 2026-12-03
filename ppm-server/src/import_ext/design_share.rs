//! Family 10: Design Share Links (`design_share_links`) and `<home>/design-share.key` (32-byte
//! HMAC secret so existing share URLs keep verifying).
//!
//! `design_share_links` is created lazily in Rust (and drops TS-only `project_key`), so
//! `design_share::links::schema(tx)` is called before copying rows. (`share_host` is handled by
//! core `settings_config`.)

use super::{copy_private_file, copy_table};
use crate::storage::Result;
use rusqlite::Connection;
use std::path::Path;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub links: usize,
}

/// Rust `design_share_links` has 11 columns; TS-only `project_key` is omitted cleanly.
const LINKS_COLS: &[&str] = &[
    "id",
    "code_hash",
    "code_version",
    "project_path",
    "slug",
    "snapshot_id",
    "label",
    "created_at",
    "updated_at",
    "expires_at",
    "revoked_at",
];

pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    crate::design_share::links::schema(tx).map_err(|e| e.1)?;
    let links = copy_table(src, tx, "design_share_links", LINKS_COLS)?;
    Ok(Counts { links })
}

pub(crate) fn stage_files(src_home: &Path, stage_root: &Path) -> Result<bool> {
    copy_private_file(
        &src_home.join("design-share.key"),
        &stage_root.join("design-share.key"),
        32,
        |bytes| {
            if bytes.len() != 32 {
                return Err("design-share.key must be exactly 32 bytes".into());
            }
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    #[test]
    fn imports_design_share_links_dropping_project_key_and_copies_32_byte_key() {
        let src_dir = tempfile::tempdir().unwrap();
        let dst_dir = tempfile::tempdir().unwrap();
        let key_bytes = [0x42u8; 32];
        std::fs::write(src_dir.path().join("design-share.key"), key_bytes).unwrap();

        let src = Connection::open_in_memory().unwrap();
        src.execute_batch(
            "CREATE TABLE design_share_links (
               id TEXT PRIMARY KEY, code_hash TEXT NOT NULL UNIQUE,
               code_version INTEGER NOT NULL DEFAULT 1, project_path TEXT NOT NULL,
               project_key TEXT NOT NULL, slug TEXT NOT NULL, snapshot_id TEXT NOT NULL,
               label TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL,
               updated_at INTEGER NOT NULL, expires_at INTEGER, revoked_at INTEGER
             );",
        )
        .unwrap();
        src.execute(
            "INSERT INTO design_share_links VALUES('ef72413a733f','deadbeef',1,'/proj','/proj','my-slug','20261110-170028-fa98','Review',1000,1000,2000,NULL)",
            [],
        )
        .unwrap();

        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        let counts = import_db(&src, &tx).unwrap();
        tx.commit().unwrap();
        let copied = stage_files(src_dir.path(), dst_dir.path()).unwrap();

        assert_eq!(counts, Counts { links: 1 });
        assert!(copied);
        assert_eq!(
            std::fs::read(dst_dir.path().join("design-share.key")).unwrap(),
            key_bytes
        );

        let row = crate::design_share::links::row_by_id(&dst, "ef72413a733f")
            .unwrap()
            .unwrap();
        assert_eq!(row.code_hash, "deadbeef");
        assert_eq!(row.project_path, "/proj");
        assert_eq!(row.snapshot_id, "20261110-170028-fa98");
    }

    #[test]
    fn rejects_invalid_length_design_share_key() {
        let src_dir = tempfile::tempdir().unwrap();
        let dst_dir = tempfile::tempdir().unwrap();
        std::fs::write(src_dir.path().join("design-share.key"), b"too-short").unwrap();
        assert!(stage_files(src_dir.path(), dst_dir.path()).is_err());
        assert!(!dst_dir.path().join("design-share.key").exists());
    }
}
