//! Saved database connections & MCP servers importer:
//! - TS `connections` (config encrypted with `account.key` or plaintext JSON) ->
//!   - `sqlite`: Rust `saved_sqlite` (+ sealed extra config in `saved_sqlite_imports` if needed)
//!   - `postgres`/`mysql`/`mariadb`: Rust `saved_servers` (config re-sealed with
//!     `database::secret_box` using `<dest-home>/secrets/db-connections.key`)
//! - TS `connection_table_cache` -> Rust `saved_server_tables`
//! - Syncs `sqlite_sequence` for `saved_sqlite` so future file IDs never collide
//!   with imported server IDs.
//! - TS `mcp_servers` -> Rust `mcp_servers`
//!
//! Never prints connection strings, passwords, or secrets.
use super::{column_exists, table_exists, ImportCtx, ImportReport};
use crate::{database::secret_box, protected::Protected, storage::Result};
use rusqlite::params;
use serde_json::Value;
use std::collections::HashSet;

fn decrypt_ts_connection_config(ctx: &ImportCtx<'_>, raw: &str, name: &str) -> Result<String> {
    if let Ok(plain) = super::decrypt_with_readonly_key(ctx.work_home, raw) {
        return Ok(plain);
    }
    if let Some(sh) = ctx.source_home {
        if let Ok(plain) = super::decrypt_with_readonly_key(sh, raw) {
            return Ok(plain);
        }
    }
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && serde_json::from_str::<Value>(trimmed).is_ok() {
        return Ok(trimmed.to_string());
    }
    Err(format!(
        "cannot decrypt connection '{name}': ensure --source-home points to the directory containing account.key"
    )
    .into())
}

fn load_dest_db_key(dest_home: &std::path::Path) -> Result<[u8; 32]> {
    let user_home = crate::platform::user_home_dir().ok_or("HOME required")?;
    let guard = Protected::new(dest_home, &user_home)?;
    let key = secret_box::load_key(dest_home, &guard)?;
    Ok(key)
}

pub(crate) fn run(ctx: &ImportCtx<'_>, report: &mut ImportReport) -> Result<()> {
    // 1. Saved database connections
    let mut imported_conn_ids: HashSet<i64> = HashSet::new();
    let mut max_conn_id = 0i64;

    if table_exists(ctx.source, "connections")? {
        let has_readonly = column_exists(ctx.source, "connections", "readonly")?;
        let has_ai_access = column_exists(ctx.source, "connections", "ai_access")?;
        let sql = format!(
            "SELECT id, type, name, connection_config, group_name, color, sort_order, created_at, updated_at, {}, {} FROM connections ORDER BY sort_order, id",
            if has_readonly { "readonly" } else { "1" },
            if has_ai_access { "ai_access" } else { "1" },
        );
        let mut stmt = ctx.source.prepare(&sql)?;
        let mut rows = stmt.query([])?;

        let mut db_key: Option<[u8; 32]> = None;
        let mut sqlite_count = 0usize;
        let mut server_count = 0usize;

        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let kind: String = r.get(1)?;
            let name: String = r.get(2)?;
            let raw_cfg: String = r.get(3)?;
            let group_name: Option<String> = r.get(4)?;
            let color: Option<String> = r.get(5)?;
            let sort_order: i64 = r.get::<_, Option<i64>>(6)?.unwrap_or(0);
            let created_at: String = r
                .get::<_, Option<String>>(7)?
                .unwrap_or_else(|| "1970-01-01 00:00:00".into());
            let updated_at: String = r
                .get::<_, Option<String>>(8)?
                .unwrap_or_else(|| created_at.clone());
            let readonly: i64 = r.get::<_, Option<i64>>(9)?.unwrap_or(1);
            let ai_access: i64 = r.get::<_, Option<i64>>(10)?.unwrap_or(1);

            let plain_json = decrypt_ts_connection_config(ctx, &raw_cfg, &name)?;
            let parsed: Value = serde_json::from_str(&plain_json)
                .map_err(|e| format!("invalid JSON in connection '{name}': {e}"))?;

            match kind.as_str() {
                "sqlite" => {
                    let path = parsed
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    ctx.tx.execute(
                        "INSERT INTO saved_sqlite(id, name, path, group_name, color, readonly, ai_access, sort_order, created_at, updated_at)
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![
                            id, name, path, group_name, color, readonly, ai_access, sort_order,
                            created_at, updated_at
                        ],
                    )?;
                    // Preserve any extra fields beyond `type`/`path` in `saved_sqlite_imports`.
                    let has_extra = parsed.as_object().is_some_and(|m| {
                        m.keys().any(|k| k != "type" && k != "path")
                    });
                    if has_extra {
                        let key = match db_key {
                            Some(k) => k,
                            None => {
                                let k = load_dest_db_key(ctx.work_home)?;
                                db_key = Some(k);
                                k
                            }
                        };
                        let sealed = secret_box::seal(&key, &plain_json)?;
                        ctx.tx.execute(
                            "INSERT OR REPLACE INTO saved_sqlite_imports(connection_id, config) VALUES(?1, ?2)",
                            params![id, sealed],
                        )?;
                    }
                    imported_conn_ids.insert(id);
                    max_conn_id = max_conn_id.max(id);
                    sqlite_count += 1;
                }
                "postgres" | "mysql" | "mariadb" => {
                    let key = match db_key {
                        Some(k) => k,
                        None => {
                            let k = load_dest_db_key(ctx.work_home)?;
                            db_key = Some(k);
                            k
                        }
                    };
                    let sealed = secret_box::seal(&key, &plain_json)?;
                    ctx.tx.execute(
                        "INSERT INTO saved_servers(id, type, name, config, group_name, color, readonly, ai_access, sort_order, created_at, updated_at)
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                        params![
                            id, kind, name, sealed, group_name, color, readonly, ai_access,
                            sort_order, created_at, updated_at
                        ],
                    )?;
                    imported_conn_ids.insert(id);
                    max_conn_id = max_conn_id.max(id);
                    server_count += 1;
                }
                other => {
                    report.warn(format!("skipped unsupported DB connection type '{other}' ({name})"));
                    report.add_skipped("unsupported_connections", 1);
                }
            }
        }

        if max_conn_id > 0 {
            if ctx
                .tx
                .execute(
                    "UPDATE sqlite_sequence SET seq=max(seq, ?1) WHERE name='saved_sqlite'",
                    [max_conn_id],
                )?
                == 0
            {
                ctx.tx.execute(
                    "INSERT INTO sqlite_sequence(name, seq) VALUES('saved_sqlite', ?1)",
                    [max_conn_id],
                )?;
            }
        }

        report.add_count("db_connections_sqlite", sqlite_count);
        report.add_count("db_connections_servers", server_count);
    }

    // 2. connection_table_cache -> saved_server_tables
    if table_exists(ctx.source, "connection_table_cache")? {
        let mut stmt = ctx.source.prepare(
            "SELECT connection_id, schema_name, table_name, row_count, cached_at FROM connection_table_cache",
        )?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        let mut orphan = 0usize;
        while let Some(r) = rows.next()? {
            let cid: i64 = r.get(0)?;
            if !imported_conn_ids.contains(&cid) {
                orphan += 1;
                continue;
            }
            let schema_name: String = r
                .get::<_, Option<String>>(1)?
                .unwrap_or_else(|| "public".into());
            let table_name: String = r.get(2)?;
            let row_count: i64 = r.get::<_, Option<i64>>(3)?.unwrap_or(0);
            let cached_at: String = r
                .get::<_, Option<String>>(4)?
                .unwrap_or_else(|| "1970-01-01 00:00:00".into());
            ctx.tx.execute(
                "INSERT OR REPLACE INTO saved_server_tables(connection_id, schema_name, table_name, row_count, cached_at)
                 VALUES(?1, ?2, ?3, ?4, ?5)",
                params![cid, schema_name, table_name, row_count, cached_at],
            )?;
            count += 1;
        }
        report.add_count("db_connection_table_cache", count);
        report.add_skipped("orphan_connection_table_cache", orphan);
    }

    // 3. mcp_servers
    if table_exists(ctx.source, "mcp_servers")? {
        let mut stmt = ctx.source.prepare(
            "SELECT name, transport, config, created_at, updated_at FROM mcp_servers ORDER BY name",
        )?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            let name: String = r.get(0)?;
            let transport: String = r.get(1)?;
            let config: String = r.get(2)?;
            let created_at: String = r
                .get::<_, Option<String>>(3)?
                .unwrap_or_else(|| "1970-01-01 00:00:00".into());
            let updated_at: String = r
                .get::<_, Option<String>>(4)?
                .unwrap_or_else(|| created_at.clone());
            ctx.tx.execute(
                "INSERT INTO mcp_servers(name, transport, config, created_at, updated_at)
                 VALUES(?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(name) DO UPDATE SET transport=excluded.transport, config=excluded.config, updated_at=excluded.updated_at",
                params![name, transport, config, created_at, updated_at],
            )?;
            count += 1;
        }
        report.add_count("mcp_servers", count);
    }

    Ok(())
}
