//! Family 8: Vault (`vault_keys`, `vault_items`, `vault_attachments`) plus `<home>/vault-files`.
//!
//! All encrypted blobs (`salt`, `dek_nonce`, `wrapped_dek`, `ciphertext`, `nonce`, `meta_nonce`,
//! `meta_ciphertext`), plaintext public items, and encrypted attachment files are copied raw
//! without decrypting, parsing, or logging any values.

use super::{copy_dir_files, copy_table};
use crate::storage::Result;
use rusqlite::Connection;
use std::path::Path;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub keys: usize,
    pub items: usize,
    pub attachments: usize,
}

const VAULT_KEYS_COLS: &[&str] = &[
    "tier",
    "kdf",
    "kdf_params",
    "salt",
    "dek_nonce",
    "wrapped_dek",
    "created_at",
    "failed_attempts",
    "locked_until",
];

const VAULT_ITEMS_COLS: &[&str] = &[
    "id",
    "tier",
    "name",
    "kind",
    "value_plain",
    "ciphertext",
    "nonce",
    "created_at",
    "updated_at",
];

const VAULT_ATTACHMENTS_COLS: &[&str] = &[
    "id",
    "item_id",
    "tier",
    "label",
    "mime",
    "size",
    "file_id",
    "meta_nonce",
    "meta_ciphertext",
    "created_at",
    "updated_at",
];

pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    let keys = copy_table(src, tx, "vault_keys", VAULT_KEYS_COLS)?;
    let items = copy_table(src, tx, "vault_items", VAULT_ITEMS_COLS)?;
    let attachments = copy_table(src, tx, "vault_attachments", VAULT_ATTACHMENTS_COLS)?;
    Ok(Counts {
        keys,
        items,
        attachments,
    })
}

pub(crate) fn stage_files(src_home: &Path, stage_root: &Path) -> Result<Option<String>> {
    let src = crate::vault::files::vault_files_dir(src_home);
    if let Ok(meta) = std::fs::symlink_metadata(&src) {
        if !crate::storage::platform_win::is_symlink_or_reparse(&meta) && meta.is_dir() {
            let dst = crate::vault::files::vault_files_dir(stage_root);
            let _ = copy_dir_files(&src, &dst, true)?;
            return Ok(Some("vault-files".to_owned()));
        }
    }
    Ok(None)
}

/// Validates before publish that every imported `vault_attachments` row has a regular non-symlink
/// staged `<file_id>.bin` payload resolved via `crate::vault::files::vault_file_name`.
///
/// Missing `vault-files/` is allowed when zero attachment rows were imported. Error messages name
/// only the family and missing count (never file IDs, labels, or encrypted bytes).
pub(crate) fn validate_companions(tx: &Connection, work_home: &Path) -> Result<()> {
    let mut stmt = tx.prepare("SELECT file_id FROM vault_attachments")?;
    let file_ids: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if file_ids.is_empty() {
        return Ok(());
    }
    let dir = crate::vault::files::vault_files_dir(work_home);
    let dir_ok = std::fs::symlink_metadata(&dir).is_ok_and(|m| {
        !crate::storage::platform_win::is_symlink_or_reparse(&m) && m.is_dir()
    });
    let mut missing = 0usize;
    for fid in &file_ids {
        let valid_payload = dir_ok
            && crate::vault::files::vault_file_name(fid)
                .ok()
                .and_then(|name| std::fs::symlink_metadata(dir.join(name)).ok())
                .is_some_and(|m| {
                    !crate::storage::platform_win::is_symlink_or_reparse(&m) && m.is_file()
                });
        if !valid_payload {
            missing += 1;
        }
    }
    if missing > 0 {
        return Err(format!(
            "vault: {missing} attachment{} missing regular staged payload in vault-files",
            if missing == 1 { "" } else { "s" }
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
    fn copies_vault_keys_items_attachments_and_encrypted_files_verbatim() {
        let src_dir = tempfile::tempdir().unwrap();
        let dst_dir = tempfile::tempdir().unwrap();

        let src_vf = src_dir.path().join("vault-files");
        std::fs::create_dir_all(src_vf.join("retired")).unwrap();
        let fid = "0123456789abcdef0123456789abcdef";
        std::fs::write(src_vf.join(format!("{fid}.bin")), b"\x00\x01\xffraw-ciphertext").unwrap();
        std::fs::write(src_vf.join("retired/old.bin"), b"retired-ciphertext").unwrap();

        let src = Connection::open_in_memory().unwrap();
        src.execute_batch(include_str!("../vault/schema.sql")).unwrap();
        let salt: &[u8] = &[1, 2, 3, 4];
        let nonce: &[u8] = &[5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let dek: &[u8] = &[0xaa, 0xbb, 0xcc];
        let ct: &[u8] = &[0xde, 0xad, 0xbe, 0xef];
        src.execute(
            "INSERT INTO vault_keys VALUES('secure','argon2id','{\"m\":65536}',?1,?2,?3,1000,0,0)",
            rusqlite::params![salt, nonce, dek],
        )
        .unwrap();
        src.execute(
            "INSERT INTO vault_items VALUES('i-pub','public','Bucket','other','public-val',NULL,NULL,1000,1001)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO vault_items VALUES('i-sec','secure','Secret','other',NULL,?1,?2,1002,1003)",
            rusqlite::params![ct, nonce],
        )
        .unwrap();
        src.execute(
            "INSERT INTO vault_attachments VALUES('a-1','i-sec','secure','ID','image/png',16,?1,?2,?3,1004,1005)",
            rusqlite::params![fid, nonce, ct],
        )
        .unwrap();

        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        let counts = import_db(&src, &tx).unwrap();
        tx.commit().unwrap();
        let staged = stage_files(src_dir.path(), dst_dir.path()).unwrap();

        assert_eq!(
            counts,
            Counts {
                keys: 1,
                items: 2,
                attachments: 1,
            }
        );
        assert_eq!(staged.as_deref(), Some("vault-files"));

        let (got_ct, got_nonce): (Vec<u8>, Vec<u8>) = dst
            .query_row(
                "SELECT ciphertext, nonce FROM vault_items WHERE id='i-sec'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(got_ct, ct);
        assert_eq!(got_nonce, nonce);
        assert_eq!(
            std::fs::read(dst_dir.path().join(format!("vault-files/{fid}.bin"))).unwrap(),
            b"\x00\x01\xffraw-ciphertext"
        );
        assert_eq!(
            std::fs::read(dst_dir.path().join("vault-files/retired/old.bin")).unwrap(),
            b"retired-ciphertext"
        );
    }
}
