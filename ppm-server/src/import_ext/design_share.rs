//! Family 10: Design Share Links (`design_share_links`) and `<home>/design-share.key` (32-byte
//! HMAC secret so existing share URLs keep verifying).
//!
//! `design_share_links` is created lazily in Rust (and drops TS-only `project_key`), so
//! `design_share::links::schema(tx)` is called before copying rows. (`share_host` is handled by
//! core `settings_config`.)

use super::{copy_private_file, copy_table};
use crate::storage::Result;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, Mac};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path};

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

pub(crate) fn compute_code_hash(key: &[u8; 32], id: &str, code_version: i64) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC-SHA256 accepts 32-byte key");
    mac.update(format!("{id}.{code_version}").as_bytes());
    let token = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

/// Validates before publish that when active (non-revoked, non-expired) design share links exist,
/// `<work_home>/design-share.key` is a regular 32-byte non-symlink file and every active link's
/// `code_hash` verifies against it (matching `design_share::links::resolve`).
///
/// Missing `design-share.key` is allowed when zero active links exist (empty or only
/// expired/revoked links). Failure messages name only the family and count.
pub(crate) fn validate_companions(tx: &Connection, work_home: &Path) -> Result<()> {
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let mut stmt = tx.prepare(
        "SELECT id, code_version, code_hash
         FROM design_share_links
         WHERE revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?1)",
    )?;
    let active: Vec<(String, i64, String)> = stmt
        .query_map([now_ms], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if active.is_empty() {
        return Ok(());
    }

    let key_path = work_home.join("design-share.key");
    let meta = match std::fs::symlink_metadata(&key_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "design_share: {} active link{} require staged design-share.key (missing)",
                active.len(),
                if active.len() == 1 { "" } else { "s" }
            )
            .into());
        }
        Err(_) => {
            return Err(format!(
                "design_share: {} active link{} cannot read staged design-share.key",
                active.len(),
                if active.len() == 1 { "" } else { "s" }
            )
            .into());
        }
    };
    if crate::storage::platform_win::is_symlink_or_reparse(&meta)
        || !meta.is_file()
        || meta.len() != 32
    {
        return Err(format!(
            "design_share: {} active link{} have invalid staged design-share.key",
            active.len(),
            if active.len() == 1 { "" } else { "s" }
        )
        .into());
    }
    let file = crate::platform::open_regular_nofollow(&key_path).map_err(|_| {
        format!(
            "design_share: {} active link{} cannot open staged design-share.key",
            active.len(),
            if active.len() == 1 { "" } else { "s" }
        )
    })?;
    let mut key = [0u8; 32];
    file.take(32).read_exact(&mut key).map_err(|_| {
        format!(
            "design_share: {} active link{} have unreadable staged design-share.key",
            active.len(),
            if active.len() == 1 { "" } else { "s" }
        )
    })?;

    let mismatched = active
        .iter()
        .filter(|(id, version, hash)| compute_code_hash(&key, id, *version) != *hash)
        .count();
    if mismatched > 0 {
        return Err(format!(
            "design_share: {mismatched} active link{} failed verification against staged design-share.key",
            if mismatched == 1 { "" } else { "s" }
        )
        .into());
    }
    Ok(())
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
