use super::*;
use rusqlite::OptionalExtension;
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub days: i64,
    pub mb: i64,
}

pub(super) fn limits(db: &Connection) -> Result<Limits, Failure> {
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE key='query_audit'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let config: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
    Ok(Limits {
        days: config["retention_days"].as_i64().unwrap_or(30),
        mb: config["max_size_mb"].as_i64().unwrap_or(500),
    })
}

fn size(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
        [],
        |r| r.get(0),
    )
}

fn vacuum(db: &Connection) -> rusqlite::Result<()> {
    // SQLite steps this pragma once per freed page.
    let mut stmt = db.prepare("PRAGMA incremental_vacuum")?;
    let mut rows = stmt.query([])?;
    while rows.next()?.is_some() {}
    Ok(())
}

fn prune(db: &Connection, limit: Limits) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM query_log WHERE created_at < datetime('now', ?)",
        [format!("-{} days", limit.days.max(1))],
    )?;
    vacuum(db)?;
    let cap = limit.mb.max(1).saturating_mul(1024 * 1024);
    for _ in 0..40 {
        let bytes = size(db)?;
        if bytes <= cap {
            break;
        }
        let count: i64 = db.query_row("SELECT COUNT(*) FROM query_log", [], |r| r.get(0))?;
        if count == 0 {
            break;
        }
        let excess = (bytes - cap) as f64;
        let average = (bytes as f64 / count as f64).max(1.0);
        let batch = ((excess / average).ceil() as i64 + 1).min(500).min(count);
        let removed = db.execute("DELETE FROM query_log WHERE id IN (SELECT id FROM query_log ORDER BY created_at,id LIMIT ?)", [batch])?;
        if removed == 0 {
            break;
        }
        vacuum(db)?;
    }
    Ok(())
}

pub(crate) async fn schedule(s: Server) {
    loop {
        let home = s.home.clone();
        let result = api::db(s.clone(), move |db| {
            if home.join("query-audit.db").exists() {
                prune(&audit::open(&home)?, limits(db)?)?;
            }
            Ok(())
        })
        .await;
        if let Err(error) = result {
            log_error!("query-audit", "cleanup failed: {}", error.1);
        }
        tokio::time::sleep(Duration::from_secs(86400)).await;
    }
}

fn stats(home: &Path, limit: Limits) -> Reply {
    let (bytes, count) = if home.join("query-audit.db").exists() {
        let db = audit::open(home)?;
        (
            size(&db)?,
            db.query_row("SELECT count(*) FROM query_log", [], |r| r.get::<_, i64>(0))?,
        )
    } else {
        (0, 0)
    };
    Ok(api::ok(
        json!({"retention_days":limit.days,"max_size_mb":limit.mb,"size_bytes":bytes,"entry_count":count}),
    ))
}

/// The query log's retention routes, mounted by the database router and by the settings tools' in-process router alike.
pub(crate) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/settings/query-audit", axum::routing::get(self::get).put(update))
        .route("/api/settings/query-audit/logs", axum::routing::delete(clear))
}

pub(super) async fn get(State(s): State<Server>) -> Reply {
    let home = s.home.clone();
    api::db(s, move |db| stats(&home, limits(db)?)).await
}

pub(super) async fn update(State(s): State<Server>, body: axum::body::Bytes) -> Reply {
    let patch = crate::body::parse_or_failure(&body, axum::http::StatusCode::BAD_REQUEST)?;
    let home = s.home.clone();
    api::db(s, move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current = limits(&tx)?;
        let field = |name: &str, min: i64, default| {
            let value = &patch[name];
            if value.is_null() { return Ok(default); }
            value.as_f64().filter(|n| n.fract()==0.0 && *n >= min as f64)
                .map(|n| n as i64).ok_or_else(|| bad(format!("{name} must be a whole number of at least {min}")))
        };
        let days = field("retention_days", 1, current.days)?;
        let mb = field("max_size_mb", 10, current.mb)?;
        let cfg = json!({"retention_days":days,"max_size_mb":mb});
        tx.execute("INSERT INTO settings(key,value) VALUES('query_audit',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[cfg.to_string()])?;
        tx.commit()?;
        stats(&home, Limits { days, mb })
    }).await
}

pub(super) async fn clear(State(s): State<Server>) -> Reply {
    let home = s.home.clone();
    api::db(s, move |_| {
        let count = if home.join("query-audit.db").exists() {
            let db = audit::open(&home)?;
            let count = db.execute("DELETE FROM query_log", [])?;
            vacuum(&db)?;
            count
        } else {
            0
        };
        Ok(api::ok(json!({"deleted":count})))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_removes_expired_rows_then_only_enough_old_rows_to_fit() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "PRAGMA auto_vacuum=INCREMENTAL;
            CREATE TABLE query_log(id INTEGER PRIMARY KEY,created_at TEXT,payload BLOB);
            INSERT INTO query_log VALUES(1,datetime('now','-31 days'),NULL);
            WITH RECURSIVE n(i) AS (VALUES(2) UNION ALL SELECT i+1 FROM n WHERE i<120)
            INSERT INTO query_log SELECT i,datetime('now'),zeroblob(16384) FROM n",
        )
        .unwrap();
        prune(&db, Limits { days: 30, mb: 5 }).unwrap();
        assert_eq!(
            db.query_row("SELECT min(id) FROM query_log", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        prune(&db, Limits { days: 30, mb: 1 }).unwrap();
        let (first, last, count): (i64, i64, i64) = db
            .query_row("SELECT min(id),max(id),count(*) FROM query_log", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert!(size(&db).unwrap() <= 1024 * 1024);
        assert!(first > 2);
        assert_eq!(last, 120);
        assert_eq!(count, last - first + 1);
    }
}
