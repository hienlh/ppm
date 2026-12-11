//! Family 1: Schedules (`schedules`, `schedule_runs`, `schedule_chats`, `schedule_ai_turns`,
//! `schedule_runtime`) plus `<home>/account.key` for `schedules.secrets_enc`.
//!
//! `schedule_runtime.pid` and `schedule_runtime.token` are intentionally omitted (left `NULL`)
//! during import so `schedules::script::guard::reconcile_leftovers` will never signal a running
//! TypeScript child process during pre-cutover verification or block startup after cutover.

use super::copy_table;
use crate::storage::Result;
use rusqlite::Connection;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub schedules: usize,
    pub runs: usize,
    pub chats: usize,
    pub ai_turns: usize,
    pub runtime: usize,
}

const SCHEDULES_COLS: &[&str] = &[
    "id",
    "name",
    "cron_expr",
    "provider_id",
    "project_path",
    "prompt",
    "permission_mode",
    "max_turns",
    "timeout_ms",
    "enabled",
    "session_id",
    "last_run_at",
    "next_fire_at",
    "created_at",
    "updated_at",
    "kind",
    "mode",
    "description",
    "script",
    "inputs_json",
    "input_values_json",
    "secrets_enc",
    "state_json",
    "target_session_id",
    "timezone",
    "recurring",
    "pending_since",
    "paused_reason",
    "task_id",
    "attention_dismissed",
    "created_by_session_id",
];

const RUNS_COLS: &[&str] = &[
    "id",
    "schedule_id",
    "session_id",
    "rotated_to_session_id",
    "status",
    "output_truncated",
    "context_window_pct",
    "cost_usd",
    "error",
    "started_at",
    "ended_at",
    "turn_id",
];

const CHATS_COLS: &[&str] = &[
    "schedule_id",
    "key",
    "session_id",
    "title",
    "created_at",
    "last_used_at",
];

const AI_TURNS_COLS: &[&str] = &[
    "id",
    "schedule_id",
    "key",
    "session_id",
    "status",
    "text",
    "cost_usd",
    "error",
    "timed_out",
    "started_at",
    "finished_at",
    "collected",
];

/// `pid` and `token` are intentionally omitted so they remain `NULL` on import.
const RUNTIME_COLS: &[&str] = &[
    "schedule_id",
    "started_at",
    "restarts",
    "last_exit_at",
    "last_error",
];

pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    let schedules = copy_table(src, tx, "schedules", SCHEDULES_COLS)?;
    let runs = copy_table(src, tx, "schedule_runs", RUNS_COLS)?;
    let chats = copy_table(src, tx, "schedule_chats", CHATS_COLS)?;
    let ai_turns = copy_table(src, tx, "schedule_ai_turns", AI_TURNS_COLS)?;
    let runtime = copy_table(src, tx, "schedule_runtime", RUNTIME_COLS)?;
    Ok(Counts {
        schedules,
        runs,
        chats,
        ai_turns,
        runtime,
    })
}

/// Validates before publish that every imported schedule with a non-empty `secrets_enc` blob
/// authenticates against `<work_home>/account.key` (opened strictly read-only) and decrypts to
/// a JSON object.
///
/// Missing `account.key` is allowed when zero schedules have encrypted secrets. Failure messages
/// report only the family and count — never key bytes, ciphertexts, plaintext secrets, or names.
pub(crate) fn validate_companions(tx: &Connection, work_home: &std::path::Path) -> Result<()> {
    let mut stmt = tx.prepare(
        "SELECT secrets_enc FROM schedules WHERE secrets_enc IS NOT NULL AND secrets_enc <> ''",
    )?;
    let blobs: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if blobs.is_empty() {
        return Ok(());
    }

    let key_path = work_home.join("account.key");
    match std::fs::symlink_metadata(&key_path) {
        Ok(m) if !crate::storage::platform_win::is_symlink_or_reparse(&m) && m.is_file() => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "schedules: {} schedule{} with encrypted secrets require staged account.key (missing)",
                blobs.len(),
                if blobs.len() == 1 { "" } else { "s" }
            )
            .into());
        }
        _ => {
            return Err(format!(
                "schedules: {} schedule{} with encrypted secrets have invalid staged account.key",
                blobs.len(),
                if blobs.len() == 1 { "" } else { "s" }
            )
            .into());
        }
    }

    let mut failed = 0usize;
    for enc in &blobs {
        let ok = crate::import::decrypt_with_readonly_key(work_home, enc)
            .ok()
            .is_some_and(|plain| {
                serde_json::from_str::<serde_json::Value>(&plain)
                    .ok()
                    .is_some_and(|v| v.is_object())
            });
        if !ok {
            failed += 1;
        }
    }
    if failed > 0 {
        return Err(format!(
            "schedules: {failed} schedule secret blob{} failed authentication against staged account.key",
            if failed == 1 { "" } else { "s" }
        )
        .into());
    }
    Ok(())
}

/// Standalone helper for unit tests; in full `run_import`, `import/mod.rs` copies
/// `account.key` into the offline staging directory before publishing `<dest>`.
#[cfg(test)]
pub(crate) fn import_files(src_home: &std::path::Path, dst_home: &std::path::Path) -> Result<bool> {
    super::copy_private_file(
        &src_home.join("account.key"),
        &dst_home.join("account.key"),
        128,
        |bytes| {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| "account.key must be UTF-8 hex")?
                .trim();
            if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("account.key must be 64 hex characters".into());
            }
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{schedules::secrets, storage};
    use serde_json::json;

    #[test]
    fn imports_all_schedule_tables_clears_runtime_pids_and_copies_account_key() {
        let src_dir = tempfile::tempdir().unwrap();
        let dst_dir = tempfile::tempdir().unwrap();

        // Seal a schedule secret using src_dir/account.key (same AES-256-GCM format as TS).
        let sealed = secrets::seal(
            src_dir.path(),
            &json!({"ghToken": "ghp_secret_value_1234"}).as_object().unwrap().clone(),
        )
        .unwrap()
        .unwrap();

        let src = Connection::open_in_memory().unwrap();
        src.execute_batch("CREATE TABLE chat_sessions(id TEXT PRIMARY KEY);")
            .unwrap();
        src.execute_batch(include_str!("../schedules/schema.sql")).unwrap();
        src.execute(
            "INSERT INTO schedules(id,name,cron_expr,provider_id,project_path,prompt,enabled,kind,mode,secrets_enc,created_by_session_id)
             VALUES(11,'watch','*/5 * * * *','claude','/proj','',1,'script','always-on',?1,'sess-owner')",
            [&sealed],
        )
        .unwrap();
        src.execute(
            "INSERT INTO schedule_runs(id,schedule_id,status,cost_usd,started_at,ended_at)
             VALUES(42,11,'done',0.12,'2026-12-01 00:00:00','2026-12-01 00:00:05')",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO schedule_chats(schedule_id,key,session_id,title)
             VALUES(11,'main','sess-1','Main')",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO schedule_ai_turns(id,schedule_id,key,session_id,status,text,collected)
             VALUES(7,11,'main','sess-1','done','ok',1)",
            [],
        )
        .unwrap();
        src.execute(
            "INSERT INTO schedule_runtime(schedule_id,pid,token,started_at,restarts,last_exit_at,last_error)
             VALUES(11,99999,'live-ts-token','2026-12-03 05:00:00',2,'2026-12-02 01:00:00','prev err')",
            [],
        )
        .unwrap();

        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        let counts = import_db(&src, &tx).unwrap();
        tx.commit().unwrap();
        let copied_key = import_files(src_dir.path(), dst_dir.path()).unwrap();

        assert_eq!(
            counts,
            Counts {
                schedules: 1,
                runs: 1,
                chats: 1,
                ai_turns: 1,
                runtime: 1,
            }
        );
        assert!(copied_key);

        // Runtime pid/token must be NULL, while restarts and last_error survive.
        let (pid, token, restarts, last_error): (Option<i64>, Option<String>, i64, Option<String>) =
            dst.query_row(
                "SELECT pid, token, restarts, last_error FROM schedule_runtime WHERE schedule_id=11",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!((pid, token, restarts, last_error.as_deref()), (None, None, 2, Some("prev err")));

        // Imported secrets_enc decrypts cleanly with copied account.key.
        let enc: Option<String> = dst
            .query_row("SELECT secrets_enc FROM schedules WHERE id=11", [], |r| r.get(0))
            .unwrap();
        let map = secrets::read(dst_dir.path(), enc.as_deref()).unwrap();
        assert_eq!(map.get("ghToken").and_then(|v| v.as_str()), Some("ghp_secret_value_1234"));

        // Re-running import_files does not clobber existing account.key.
        assert!(!import_files(src_dir.path(), dst_dir.path()).unwrap());

        // Subsequent AUTOINCREMENT insert advances past preserved id=11.
        dst.execute(
            "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt) VALUES('next','0 9 * * *','claude','/proj','hi')",
            [],
        )
        .unwrap();
        assert!(dst.last_insert_rowid() > 11);
    }

    #[test]
    fn missing_schedule_tables_in_older_source_db_return_zero() {
        let src = Connection::open_in_memory().unwrap();
        let dst_dir = tempfile::tempdir().unwrap();
        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        assert_eq!(import_db(&src, &tx).unwrap(), Counts::default());
        tx.commit().unwrap();
    }
}
