//! Cleanups that usually find nothing to do, run without taking the database's write lock when they find nothing.
//!
//! An UPDATE or DELETE takes the write lock as soon as it starts, before it knows whether any row matches, and holds
//! it while it scans. A cleanup that scans a large table (every schedule run of 30 days, after a reboot with a cold
//! disk) then makes every other writer in PPM wait for nothing: on 19/12 one held it 9.7 s at start-up. Asking first
//! with a SELECT only reads, and readers never block writers in WAL.
use rusqlite::Connection;

/// Whether `select` (a SELECT, any columns) finds at least one row.
pub(crate) fn any_row(db: &Connection, select: &str) -> rusqlite::Result<bool> {
    db.query_row(&format!("SELECT EXISTS({select})"), [], |r| r.get(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cleanup_that_finds_nothing_never_asks_for_the_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE runs(status TEXT); INSERT INTO runs VALUES('done');").unwrap();
        let holder = Connection::open(&path).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        db.busy_timeout(std::time::Duration::ZERO).unwrap();
        // Asked while another connection holds the write lock: the answer comes at once.
        assert!(!any_row(&db, "SELECT 1 FROM runs WHERE status='running'").unwrap());
        assert!(any_row(&db, "SELECT 1 FROM runs WHERE status='done'").unwrap());
        // The unguarded UPDATE would have needed the lock even though it changes nothing.
        assert!(db.execute("UPDATE runs SET status='x' WHERE status='running'", []).is_err());
        holder.execute_batch("COMMIT").unwrap();
    }
}
