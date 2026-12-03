//! Family 7: Clawbot (`clawbot_paired_chats`, `clawbot_memories`) plus settings keys
//! `clawbot` and `ppmbot_telegram` (`ppmbot_migrated` is a TS-only one-time migration marker).
//!
//! `ppmbot_telegram` holds the Assistant Telegram bot token and is copied directly via SQL
//! bindings without logging or inspection.

use super::{copy_config_keys, copy_table, table_columns, table_exists};
use crate::storage::Result;
use rusqlite::{params, Connection};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub paired_chats: usize,
    pub memories: usize,
    pub settings: usize,
}

const PAIRED_CHATS_COLS: &[&str] = &[
    "id",
    "telegram_chat_id",
    "telegram_user_id",
    "display_name",
    "pairing_code",
    "status",
    "created_at",
    "approved_at",
];

/// Pass 1 omits `superseded_by` (self-referencing FK); pass 2 backfills it once every row exists.
const MEMORIES_BASE_COLS: &[&str] = &[
    "id",
    "project",
    "content",
    "category",
    "importance",
    "created_at",
    "updated_at",
    "session_id",
];

const CLAWBOT_CONFIG_KEYS: &[&str] = &["clawbot", "ppmbot_telegram"];

fn import_memories(src: &Connection, tx: &Connection) -> Result<usize> {
    let count = copy_table(src, tx, "clawbot_memories", MEMORIES_BASE_COLS)?;
    if count > 0 && table_exists(src, "clawbot_memories")? {
        let cols = table_columns(src, "clawbot_memories")?;
        if cols.contains("superseded_by") {
            let mut select = src.prepare(
                "SELECT id, superseded_by FROM clawbot_memories WHERE superseded_by IS NOT NULL",
            )?;
            let mut update = tx.prepare(
                "UPDATE clawbot_memories SET superseded_by=?1 WHERE id=?2",
            )?;
            let mut rows = select.query([])?;
            while let Some(r) = rows.next()? {
                let id: i64 = r.get(0)?;
                let superseded_by: i64 = r.get(1)?;
                update.execute(params![superseded_by, id])?;
            }
        }
    }
    Ok(count)
}

pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    let paired_chats = copy_table(src, tx, "clawbot_paired_chats", PAIRED_CHATS_COLS)?;
    let memories = import_memories(src, tx)?;
    let settings = copy_config_keys(src, tx, CLAWBOT_CONFIG_KEYS)?;
    Ok(Counts {
        paired_chats,
        memories,
        settings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    #[test]
    fn imports_clawbot_paired_chats_self_fk_memories_and_settings() {
        let src = Connection::open_in_memory().unwrap();
        src.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
        src.execute_batch("CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);")
            .unwrap();

        src.execute(
            "INSERT INTO clawbot_paired_chats VALUES(1,'5014775809','5014775809','Alice',NULL,'approved',1000,1001)",
            [],
        )
        .unwrap();
        // Forward-referencing superseded_by (id=1 superseded by id=2) tests two-pass self-FK copy.
        src.execute("PRAGMA foreign_keys=OFF", []).unwrap();
        src.execute(
            "INSERT INTO clawbot_memories VALUES(1,'ppm','old fact','fact',1.0,1000,1000,NULL,2)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO clawbot_memories VALUES(2,'ppm','new fact','fact',1.0,1001,1001,NULL,NULL)",
            [],
        )
        .unwrap();
        src.execute("PRAGMA foreign_keys=ON", []).unwrap();
        src.execute(
            "INSERT INTO config VALUES('clawbot','{\"enabled\":true,\"debounce_ms\":1500}')",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO config VALUES('ppmbot_telegram','{\"bot_token\":\"123456:fake\",\"bot_username\":\"testbot\"}')",
            [],
        )
        .unwrap();
        src.execute("INSERT INTO config VALUES('ppmbot_migrated','true')", [])
            .unwrap();

        let dst_dir = tempfile::tempdir().unwrap();
        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        let counts = import_db(&src, &tx).unwrap();
        tx.commit().unwrap();

        assert_eq!(
            counts,
            Counts {
                paired_chats: 1,
                memories: 2,
                settings: 2,
            }
        );

        let sup: Option<i64> = dst
            .query_row("SELECT superseded_by FROM clawbot_memories WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sup, Some(2));
    }
}
