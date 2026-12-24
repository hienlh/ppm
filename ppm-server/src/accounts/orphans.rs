//! What an account leaves behind in the database, and the one-time sweep of what deleted accounts already left (ppm/184).
//!
//! A chat is bound to an account (`managed_session_accounts`) and each Claude account has stored readings
//! (`managed_usage`, `claude_limit_snapshots`). Deleting an account used to remove only its row, so a chat bound to it kept
//! answering the frozen reading of an account that no longer exists. `forget_account` is what every way of deleting an
//! account calls inside the same transaction as the delete; `sweep_orphans_at_start` removes what earlier deletes left,
//! after a verified snapshot of the database, and does nothing once there is nothing left. Turn history (`turn_usage`,
//! `proxy_requests`) names accounts too, and is a record of what happened: it is never touched.
use rusqlite::{params, Connection};
use std::path::Path;

use crate::database::backup::{backup_db_sync, BackupOptions, BackupReason};

/// How many rows went, by kind.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Forgotten {
    pub bindings: usize,
    pub usage: usize,
    pub snapshots: usize,
    pub parked: usize,
}

impl Forgotten {
    pub(crate) fn total(&self) -> usize {
        self.bindings + self.usage + self.snapshots + self.parked
    }
    fn add(&mut self, kind: Kind, n: usize) {
        match kind {
            Kind::Bindings => self.bindings += n,
            Kind::Usage => self.usage += n,
            Kind::Snapshots => self.snapshots += n,
            Kind::Parked => self.parked += n,
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Bindings,
    Usage,
    Snapshots,
    Parked,
}

/// The accounts a provider has, as a sub-select over the ids.
fn live_ids(provider: &str) -> &'static str {
    match provider {
        "claude" => "SELECT id FROM managed_accounts WHERE provider='claude'",
        "codex" => "SELECT id FROM managed_accounts WHERE provider='codex'",
        _ => "SELECT id FROM antigravity_accounts",
    }
}

/// Bind a chat to an account only while that account still exists, in the one statement that writes the binding: a read
/// followed by a separate INSERT could write the binding back after the account was deleted. `false` when the account is
/// gone (nothing written). A Claude or Codex chat's id is the one its Codex thread maps to, if it has one.
pub(crate) fn bind_if_account_exists(db: &Connection, session: &str, provider: &str, account: &str) -> rusqlite::Result<bool> {
    let changed = if provider == "antigravity" {
        db.execute(
            "INSERT OR REPLACE INTO managed_session_accounts(session,provider,account) SELECT ?1,'antigravity',?2
             WHERE EXISTS (SELECT 1 FROM antigravity_accounts WHERE id=?2)",
            params![session, account],
        )?
    } else {
        db.execute(
            "INSERT OR REPLACE INTO managed_session_accounts(session,provider,account)
             SELECT COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?1),?1),?2,?3
             WHERE EXISTS (SELECT 1 FROM managed_accounts WHERE provider=?2 AND id=?3)",
            params![session, provider, account],
        )?
    };
    Ok(changed > 0)
}

/// Some of these tables are created when they are first used (`claude_limit_snapshots`, `antigravity_accounts`): on a
/// machine that never used them there is nothing to remove from them, and a missing table must not stop a delete.
fn has_table(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)", [name], |r| r.get(0))
}

/// Remove an account's chat bindings and stored readings. Run it in the transaction that deletes the account itself, so a
/// failure leaves both or neither.
pub(crate) fn forget_account(db: &Connection, provider: &str, id: &str) -> rusqlite::Result<Forgotten> {
    let mut gone = Forgotten::default();
    gone.add(Kind::Bindings, db.execute("DELETE FROM managed_session_accounts WHERE provider=?1 AND account=?2", params![provider, id])?);
    if provider == "claude" { // provider-lint: allow(the account store's own provider key, passed by each account's delete route; not a session's provider)
        gone.add(Kind::Usage, db.execute("DELETE FROM managed_usage WHERE account_id=?1", [id])?);
        gone.add(Kind::Parked, db.execute("DELETE FROM settings WHERE key=?1", [format!("claude_limit_until/{id}")])?);
    }
    if (provider == "claude" || provider == "codex") && has_table(db, "claude_limit_snapshots")? { // provider-lint: allow(the account store's own provider key, passed by each account's delete route; not a session's provider)
        gone.add(Kind::Snapshots, db.execute("DELETE FROM claude_limit_snapshots WHERE provider=?1 AND account_id=?2", params![provider, id])?);
    }
    Ok(gone)
}

/// (kind, table, condition) of every row that names an account that no longer exists. An empty account id is the machine's
/// own login (Codex), not a deleted account.
fn orphan_rules(db: &Connection) -> rusqlite::Result<Vec<(Kind, &'static str, String)>> {
    let mut rules = Vec::new();
    // Without the table that lists an Antigravity account, none can be told from a deleted one: leave those bindings.
    let agy_listed = has_table(db, "antigravity_accounts")?;
    for provider in ["claude", "codex", "antigravity"] {
        if provider == "antigravity" && !agy_listed {
            continue;
        }
        rules.push((
            Kind::Bindings,
            "managed_session_accounts",
            format!("provider='{provider}' AND account<>'' AND account NOT IN ({})", live_ids(provider)),
        ));
    }
    rules.push((Kind::Usage, "managed_usage", format!("account_id<>'' AND account_id NOT IN ({})", live_ids("claude"))));
    if has_table(db, "claude_limit_snapshots")? {
        for provider in ["claude", "codex"] {
            rules.push((
                Kind::Snapshots,
                "claude_limit_snapshots",
                format!("provider='{provider}' AND account_id IS NOT NULL AND account_id<>'' AND account_id NOT IN ({})", live_ids(provider)),
            ));
        }
    }
    // GLOB, not LIKE: LIKE ignores case and reads `_` as any character, so it would also take other keys that merely look like
    // this one. "claude_limit_until/" is 19 characters, and `?*` wants at least one more.
    rules.push((
        Kind::Parked,
        "settings",
        format!("key GLOB 'claude_limit_until/?*' AND substr(key,20) NOT IN ({})", live_ids("claude")),
    ));
    Ok(rules)
}

/// What the sweep would remove, without removing it.
pub(crate) fn count_orphans(db: &Connection) -> rusqlite::Result<Forgotten> {
    let mut n = Forgotten::default();
    for (kind, table, cond) in orphan_rules(db)? {
        let count: i64 = db.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE {cond}"), [], |r| r.get(0))?;
        n.add(kind, count as usize);
    }
    Ok(n)
}

fn delete_orphans(db: &Connection) -> rusqlite::Result<Forgotten> {
    let mut gone = Forgotten::default();
    for (kind, table, cond) in orphan_rules(db)? {
        gone.add(kind, db.execute(&format!("DELETE FROM {table} WHERE {cond}"), [])?);
    }
    Ok(gone)
}

/// Run `work` inside a write transaction taken up front (`BEGIN IMMEDIATE`): all of it or none.
fn in_write_transaction<T>(db: &Connection, work: impl FnOnce() -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    // The guard rolls back on every early return, a failed COMMIT included: a connection left inside its transaction
    // would keep the write lock for as long as it lives (the server holds this one for its whole life).
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    let v = work()?;
    tx.commit()?;
    Ok(v)
}

/// Remove them, all or none.
pub(crate) fn sweep_orphans(db: &Connection) -> rusqlite::Result<Forgotten> {
    in_write_transaction(db, || delete_orphans(db))
}

/// SQLite's counter of commits by OTHER connections: it differs between two reads of one connection exactly when another
/// writer committed in between.
fn data_version(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("PRAGMA data_version", [], |r| r.get(0))
}

/// The one-time sweep, at start: with nothing to remove it touches nothing and writes no snapshot; otherwise it takes a
/// verified snapshot first and removes nothing when that fails. What is removed must be what the snapshot holds: the
/// write lock is taken before the removal and, if another connection committed since the snapshot began, this start
/// leaves the rows alone (the next start looks again).
pub(crate) fn sweep_orphans_at_start(db: &Connection, db_path: &Path) -> Result<Forgotten, String> {
    sweep_between(db, db_path, || {})
}

fn sweep_between(db: &Connection, db_path: &Path, after_snapshot: impl FnOnce()) -> Result<Forgotten, String> {
    let found = count_orphans(db).map_err(|e| e.to_string())?;
    if found.total() == 0 {
        return Ok(Forgotten::default());
    }
    let version = data_version(db).map_err(|e| e.to_string())?;
    let mut opts = BackupOptions::for_path(db_path);
    opts.source_db = Some(db);
    let snapshot = backup_db_sync(BackupReason::Manual, opts).map_err(|e| format!("no snapshot, nothing removed: {e}"))?;
    after_snapshot();
    let gone = in_write_transaction(db, || {
        if data_version(db)? != version {
            return Ok(None);
        }
        delete_orphans(db).map(Some)
    })
    .map_err(|e| e.to_string())?;
    let Some(gone) = gone else {
        log_warn!("accounts", "Another connection wrote while the snapshot was taken; leftover rows of deleted accounts left for the next start (snapshot {})", snapshot.path.display());
        return Ok(Forgotten::default());
    };
    log_info!(
        "accounts",
        "Removed what deleted accounts left behind: {} chat bindings, {} usage readings, {} limit snapshots, {} parked marks (snapshot {})",
        gone.bindings, gone.usage, gone.snapshots, gone.parked, snapshot.path.display()
    );
    Ok(gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE managed_accounts(provider TEXT NOT NULL, id TEXT NOT NULL, metadata TEXT NOT NULL, credentials TEXT NOT NULL, PRIMARY KEY(provider,id));
             CREATE TABLE antigravity_accounts(id TEXT PRIMARY KEY);
             CREATE TABLE managed_usage(id INTEGER PRIMARY KEY, account_id TEXT NOT NULL, usage TEXT NOT NULL);
             CREATE TABLE managed_session_accounts(session TEXT NOT NULL,provider TEXT NOT NULL,account TEXT NOT NULL,PRIMARY KEY(session,provider));
             CREATE TABLE claude_limit_snapshots(id INTEGER PRIMARY KEY, provider TEXT NOT NULL, account_id TEXT);
             CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
             CREATE TABLE turn_usage(id INTEGER PRIMARY KEY, account_id TEXT);
             INSERT INTO managed_accounts VALUES ('claude','live','{}',''),('codex','cx','{}','');
             INSERT INTO antigravity_accounts VALUES ('agy');",
        )
        .unwrap();
        db
    }

    /// Rows for a live account and for `dead`, in every table the sweep reads, plus things it must leave alone.
    fn seed(db: &Connection, dead: &str) {
        for who in ["live", dead] {
            db.execute("INSERT INTO managed_session_accounts VALUES (?1,'claude',?2)", params![format!("s-{who}"), who]).unwrap();
            db.execute("INSERT INTO managed_usage(account_id,usage) VALUES (?1,'{}'),(?1,'{}')", [who]).unwrap();
            db.execute("INSERT INTO claude_limit_snapshots(provider,account_id) VALUES ('claude',?1)", [who]).unwrap();
            db.execute("INSERT INTO settings VALUES (?1,'1')", [format!("claude_limit_until/{who}")]).unwrap();
            db.execute("INSERT INTO turn_usage(account_id) VALUES (?1)", [who]).unwrap();
        }
        // Codex: one live binding and snapshot, one dead of each; the machine's own login (empty id) is no deleted account.
        db.execute_batch(
            "INSERT INTO managed_session_accounts VALUES ('c-live','codex','cx'),('c-dead','codex','cx-gone'),('c-own','codex','');
             INSERT INTO claude_limit_snapshots(provider,account_id) VALUES ('codex','cx'),('codex','cx-gone'),('codex',''),('codex',NULL);
             INSERT INTO managed_session_accounts VALUES ('a-live','antigravity','agy'),('a-dead','antigravity','agy-gone');
             INSERT INTO claude_limit_snapshots(provider,account_id) VALUES ('antigravity','default');",
        )
        .unwrap();
    }

    fn count(db: &Connection, sql: &str) -> i64 {
        db.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn forgetting_an_account_removes_what_names_it_and_nothing_else() {
        let db = db();
        seed(&db, "dead");
        let tx = db.unchecked_transaction().unwrap();
        let gone = forget_account(&tx, "claude", "dead").unwrap();
        tx.commit().unwrap();
        assert_eq!(gone, Forgotten { bindings: 1, usage: 2, snapshots: 1, parked: 1 });
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts WHERE account='dead'"), 0);
        // The live account's rows, and the history of what ran, stay.
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts WHERE account='live'"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_usage WHERE account_id='live'"), 2);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM claude_limit_snapshots WHERE account_id='live'"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM settings WHERE key='claude_limit_until/live'"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM turn_usage"), 2);
        // Codex and Antigravity: the account's chat bindings (and a Codex account's snapshots).
        forget_account(&db, "codex", "cx-gone").unwrap();
        forget_account(&db, "antigravity", "agy-gone").unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts WHERE provider<>'claude'"), 3);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM claude_limit_snapshots WHERE provider='codex'"), 3);
    }

    #[test]
    fn the_sweep_removes_what_deleted_accounts_left_and_then_does_nothing() {
        let db = db();
        seed(&db, "dead");
        let before = count_orphans(&db).unwrap();
        // dead claude (1 binding, 2 usage, 1 snapshot, 1 parked) + dead codex (1 binding, 1 snapshot) + dead agy (1 binding)
        assert_eq!(before, Forgotten { bindings: 3, usage: 2, snapshots: 2, parked: 1 });
        assert_eq!(sweep_orphans(&db).unwrap(), before);
        assert_eq!(count_orphans(&db).unwrap(), Forgotten::default());
        assert_eq!(sweep_orphans(&db).unwrap(), Forgotten::default(), "a second run removes nothing");
        // Live accounts, the machine's own Codex login, Antigravity's default and the turn history are untouched.
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts"), 4);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_usage"), 2);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM claude_limit_snapshots"), 5);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM settings"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM turn_usage"), 2);
    }

    #[test]
    fn the_start_sweep_snapshots_first_and_a_clean_database_gets_no_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ppm-rs.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE managed_accounts(provider TEXT NOT NULL, id TEXT NOT NULL, metadata TEXT NOT NULL, credentials TEXT NOT NULL, PRIMARY KEY(provider,id));
             CREATE TABLE antigravity_accounts(id TEXT PRIMARY KEY);
             CREATE TABLE managed_usage(id INTEGER PRIMARY KEY, account_id TEXT NOT NULL, usage TEXT NOT NULL);
             CREATE TABLE managed_session_accounts(session TEXT NOT NULL,provider TEXT NOT NULL,account TEXT NOT NULL,PRIMARY KEY(session,provider));
             CREATE TABLE claude_limit_snapshots(id INTEGER PRIMARY KEY, provider TEXT NOT NULL, account_id TEXT);
             CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
             INSERT INTO managed_accounts VALUES ('claude','live','{}','');
             INSERT INTO managed_session_accounts VALUES ('s1','claude','live'),('s2','claude','dead');",
        )
        .unwrap();
        let backups = || {
            std::fs::read_dir(tmp.path().join("backups"))
                .map(|d| d.filter_map(Result::ok).filter(|e| e.path().extension().is_some_and(|x| x == "db")).count())
                .unwrap_or(0)
        };
        let gone = sweep_orphans_at_start(&db, &path).unwrap();
        assert_eq!((gone.bindings, backups()), (1, 1), "one snapshot, taken before the removal");
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts"), 1);
        // The second start finds nothing: no removal and no new snapshot.
        assert_eq!(sweep_orphans_at_start(&db, &path).unwrap(), Forgotten::default());
        assert_eq!(backups(), 1);
    }

    /// Every way of deleting an account, through its own route: the account, its chats' bindings and its stored readings go,
    /// a live account's stay.
    #[tokio::test]
    async fn deleting_an_account_through_its_route_removes_its_bindings_and_readings() {
        use axum::{body::Body, http::{Request, StatusCode}};
        use tower::ServiceExt;
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let agy = "0f0f0f0f-0000-4000-8000-000000000001";
        let agy_home = tmp.path().join("antigravity-accounts").join(agy).to_string_lossy().into_owned();
        crate::api::db(s.clone(), move |db| {
            crate::antigravity::usage::ensure_snapshots_table(db)?;
            crate::antigravity::accounts(db)?; // creates antigravity_accounts, as its first use does
            db.execute_batch(
                "INSERT INTO managed_accounts VALUES ('claude','keep','{\"id\":\"keep\"}',''),('claude','gone','{\"id\":\"gone\"}',''),
                    ('codex','cx-keep','{\"id\":\"cx-keep\"}',''),('codex','cx-gone','{\"id\":\"cx-gone\",\"home\":\"/nowhere\"}','');
                 INSERT INTO managed_session_accounts VALUES ('s1','claude','keep'),('s2','claude','gone'),('s3','codex','cx-keep'),('s4','codex','cx-gone'),
                    ('s5','antigravity','0f0f0f0f-0000-4000-8000-000000000001'),('s6','antigravity','other');
                 INSERT INTO managed_usage(account_id,usage) VALUES ('keep','{}'),('gone','{}'),('gone','{}');
                 INSERT INTO claude_limit_snapshots(provider,account_id) VALUES ('claude','keep'),('claude','gone'),('codex','cx-keep'),('codex','cx-gone');
                 INSERT INTO settings VALUES ('claude_limit_until/gone','1'),('claude_limit_until/keep','1');",
            )?;
            db.execute("INSERT INTO antigravity_accounts(id,home) VALUES (?1,?2)", rusqlite::params![agy, agy_home])?;
            Ok(())
        })
        .await
        .unwrap();
        let app = crate::accounts::routes().merge(crate::antigravity::routes());
        for path in ["/api/accounts/gone", "/api/codex-accounts/cx-gone", &format!("/api/antigravity-accounts/{agy}")] {
            let resp = app.clone().with_state(s.clone()).oneshot(Request::delete(path).body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{path}");
        }
        let left = crate::api::db(s.clone(), |db| {
            let rows = |sql: &str| -> Vec<String> {
                let mut q = db.prepare(sql).unwrap();
                q.query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect()
            };
            Ok((
                rows("SELECT session FROM managed_session_accounts ORDER BY session"),
                rows("SELECT account_id FROM managed_usage"),
                rows("SELECT provider || ':' || account_id FROM claude_limit_snapshots ORDER BY 1"),
                rows("SELECT key FROM settings WHERE key LIKE 'claude_limit_until/%'"),
                rows("SELECT provider || ':' || id FROM managed_accounts ORDER BY 1"),
            ))
        })
        .await
        .unwrap();
        assert_eq!(left.0, ["s1", "s3", "s6"], "s6 names another Antigravity account that was never in the table: that is the sweep's, not the delete's");
        assert_eq!(left.1, ["keep"]);
        assert_eq!(left.2, ["claude:keep", "codex:cx-keep"]);
        assert_eq!(left.3, ["claude_limit_until/keep"]);
        assert_eq!(left.4, ["claude:keep", "codex:cx-keep"]);
    }

    /// A machine that never read a Codex or Antigravity quota has no `claude_limit_snapshots` and no `antigravity_accounts`:
    /// deleting an account and the sweep must still work, and Antigravity bindings (which cannot be told from deleted ones
    /// without that table) are left alone.
    #[test]
    fn tables_that_do_not_exist_yet_are_skipped() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE managed_accounts(provider TEXT NOT NULL, id TEXT NOT NULL, metadata TEXT NOT NULL, credentials TEXT NOT NULL, PRIMARY KEY(provider,id));
             CREATE TABLE managed_usage(id INTEGER PRIMARY KEY, account_id TEXT NOT NULL, usage TEXT NOT NULL);
             CREATE TABLE managed_session_accounts(session TEXT NOT NULL,provider TEXT NOT NULL,account TEXT NOT NULL,PRIMARY KEY(session,provider));
             CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
             INSERT INTO managed_session_accounts VALUES ('s1','claude','gone'),('s2','antigravity','agy'),('s3','codex','cx-gone');",
        )
        .unwrap();
        assert_eq!(forget_account(&db, "codex", "cx-gone").unwrap().bindings, 1);
        assert_eq!(sweep_orphans(&db).unwrap().bindings, 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts WHERE provider='antigravity'"), 1);
    }

    const START_SCHEMA: &str =
        "CREATE TABLE managed_accounts(provider TEXT NOT NULL, id TEXT NOT NULL, metadata TEXT NOT NULL, credentials TEXT NOT NULL, PRIMARY KEY(provider,id));
         CREATE TABLE antigravity_accounts(id TEXT PRIMARY KEY);
         CREATE TABLE managed_usage(id INTEGER PRIMARY KEY, account_id TEXT NOT NULL, usage TEXT NOT NULL);
         CREATE TABLE managed_session_accounts(session TEXT NOT NULL,provider TEXT NOT NULL,account TEXT NOT NULL,PRIMARY KEY(session,provider));
         CREATE TABLE claude_limit_snapshots(id INTEGER PRIMARY KEY, provider TEXT NOT NULL, account_id TEXT);
         CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO managed_accounts VALUES ('claude','live','{}','');
         INSERT INTO managed_session_accounts VALUES ('s1','claude','live'),('s2','claude','dead');";

    fn file_db(dir: &Path) -> (Connection, std::path::PathBuf) {
        let path = dir.join("ppm-rs.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(START_SCHEMA).unwrap();
        (db, path)
    }

    fn snapshots_in(dir: &Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(dir.join("backups"))
            .map(|d| d.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "db")).collect())
            .unwrap_or_default()
    }

    /// The snapshot holds the rows as they were before the removal.
    #[test]
    fn the_snapshot_holds_the_rows_the_sweep_then_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, path) = file_db(tmp.path());
        sweep_orphans_at_start(&db, &path).unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts WHERE account='dead'"), 0);
        let shots = snapshots_in(tmp.path());
        assert_eq!(shots.len(), 1);
        let shot = Connection::open_with_flags(&shots[0], rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(count(&shot, "SELECT COUNT(*) FROM managed_session_accounts WHERE account='dead'"), 1);
        assert_eq!(count(&shot, "SELECT COUNT(*) FROM managed_session_accounts"), 2);
    }

    /// Nothing is removed that the snapshot does not hold: a row another connection commits between the snapshot and the
    /// removal makes this start leave everything alone, and the next start takes a snapshot that has it.
    #[test]
    fn a_write_by_another_connection_after_the_snapshot_cancels_this_removal() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, path) = file_db(tmp.path());
        let other = Connection::open(&path).unwrap();
        let gone = sweep_between(&db, &path, || {
            other.execute("INSERT INTO managed_session_accounts VALUES ('late','claude','dead2')", []).unwrap();
        })
        .unwrap();
        assert_eq!(gone, Forgotten::default());
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts"), 3, "the old orphan and the late one both stay");
        // The next start: a snapshot that holds both, then the removal.
        let gone = sweep_orphans_at_start(&db, &path).unwrap();
        assert_eq!(gone.bindings, 2);
        // Snapshot names have one-second resolution and read_dir has no order, so do not pick "the newest": some snapshot
        // must hold both rows (the first one, taken before the late write, holds only one of them).
        let holds_both = snapshots_in(tmp.path()).iter().any(|p| {
            let shot = Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            count(&shot, "SELECT COUNT(*) FROM managed_session_accounts WHERE account IN ('dead','dead2')") == 2
        });
        assert!(holds_both, "the second start's snapshot must hold the late row too");
    }

    /// A COMMIT that fails (a deferred foreign key checked only there) must not leave the connection inside its
    /// transaction holding the write lock.
    #[test]
    fn a_commit_that_fails_rolls_back_and_frees_the_write_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, path) = file_db(tmp.path());
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE parent(id INTEGER PRIMARY KEY);
             CREATE TABLE child(id INTEGER PRIMARY KEY, p INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);
             INSERT INTO parent VALUES (1); INSERT INTO child VALUES (1,1);",
        )
        .unwrap();
        let failed = in_write_transaction(&db, || {
            db.execute("INSERT INTO child VALUES (3, 98)", []).map(|_| ())
        });
        assert!(failed.is_err(), "COMMIT must fail on the dangling reference");
        assert!(db.is_autocommit(), "the connection must not be left inside its transaction");
        assert_eq!(count(&db, "SELECT COUNT(*) FROM child WHERE id=3"), 0, "the failed write is rolled back");
        assert_eq!(count(&db, "SELECT COUNT(*) FROM child WHERE id=1"), 1, "earlier data stays");
        let other = Connection::open(&path).unwrap();
        other.execute_batch("PRAGMA busy_timeout=0; BEGIN IMMEDIATE; COMMIT").expect("another connection can take the write lock");
    }

    #[test]
    fn a_snapshot_that_cannot_be_taken_removes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, path) = file_db(tmp.path());
        // A file where the snapshot folder should be.
        std::fs::write(tmp.path().join("backups"), "not a folder").unwrap();
        let err = sweep_orphans_at_start(&db, &path).unwrap_err();
        assert!(err.contains("nothing removed"), "{err}");
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts WHERE account='dead'"), 1);
    }

    /// LIKE would take these (case-insensitive, `_` = any character, and an empty suffix); GLOB does not.
    #[test]
    fn only_the_exact_parked_keys_of_deleted_accounts_go() {
        let db = db();
        db.execute_batch(
            "INSERT INTO settings VALUES ('claude_limit_until/live','1'),('claude_limit_until/gone','1'),
               ('claudeXlimitYuntil/custom','1'),('CLAUDE_LIMIT_UNTIL/test','1'),('claude_limit_until/','1'),('claude_limit_until','1');",
        )
        .unwrap();
        assert_eq!(count_orphans(&db).unwrap().parked, 1);
        sweep_orphans(&db).unwrap();
        let keys: Vec<String> = {
            let mut q = db.prepare("SELECT key FROM settings ORDER BY key").unwrap();
            q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        assert_eq!(keys, ["CLAUDE_LIMIT_UNTIL/test", "claudeXlimitYuntil/custom", "claude_limit_until", "claude_limit_until/", "claude_limit_until/live"]);
    }

    #[test]
    fn a_usage_reading_with_no_account_id_is_not_a_deleted_account() {
        let db = db();
        db.execute_batch("INSERT INTO managed_usage(account_id,usage) VALUES ('','{}'),('gone','{}'),('live','{}')").unwrap();
        assert_eq!(sweep_orphans(&db).unwrap().usage, 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_usage WHERE account_id=''"), 1);
    }

    /// A chat is bound to an account only while the account exists, in one statement.
    #[test]
    fn a_binding_is_never_written_for_an_account_that_is_gone() {
        let db = db();
        db.execute_batch("CREATE TABLE codex_sessions(id TEXT, thread_id TEXT); INSERT INTO antigravity_accounts VALUES ('agy-live');").unwrap();
        assert!(bind_if_account_exists(&db, "chat", "claude", "live").unwrap());
        assert!(!bind_if_account_exists(&db, "chat", "claude", "gone").unwrap());
        assert!(!bind_if_account_exists(&db, "chat", "codex", "live").unwrap(), "the id is looked up under its own provider");
        assert!(bind_if_account_exists(&db, "chat", "antigravity", "agy-live").unwrap());
        assert!(!bind_if_account_exists(&db, "chat", "antigravity", "agy-gone").unwrap());
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts WHERE session='chat'"), 2);
        // A Codex chat's binding is kept under the chat's own id, not its thread's.
        db.execute_batch("INSERT INTO codex_sessions VALUES ('chat-id','thread-1');").unwrap();
        assert!(bind_if_account_exists(&db, "thread-1", "codex", "cx").unwrap());
        assert_eq!(count(&db, "SELECT COUNT(*) FROM managed_session_accounts WHERE session='chat-id' AND provider='codex'"), 1);
    }

    /// The Codex login folder goes only once the delete has gone through.
    #[tokio::test]
    async fn a_codex_delete_that_fails_keeps_the_account_its_bindings_and_its_login_folder() {
        use axum::{body::Body, http::{Request, StatusCode}};
        use tower::ServiceExt;
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let dir = tmp.path().join("codex-accounts").join("cx1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("auth.json"), "marker").unwrap();
        let meta = format!("{{\"id\":\"cx1\",\"home\":{}}}", serde_json::to_string(&dir.to_string_lossy()).unwrap());
        crate::api::db(s.clone(), move |db| {
            db.execute("INSERT INTO managed_accounts VALUES ('codex','cx1',?1,'')", [meta])?;
            db.execute_batch(
                "INSERT INTO managed_session_accounts VALUES ('s1','codex','cx1');
                 CREATE TRIGGER no_unbinding BEFORE DELETE ON managed_session_accounts BEGIN SELECT RAISE(ABORT,'blocked'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let app = crate::accounts::routes();
        let resp = app.clone().with_state(s.clone()).oneshot(Request::delete("/api/codex-accounts/cx1").body(Body::empty()).unwrap()).await.unwrap();
        assert_ne!(resp.status(), StatusCode::OK);
        assert!(dir.join("auth.json").exists(), "the login folder is still there");
        let left = crate::api::db(s.clone(), |db| {
            Ok((
                db.query_row("SELECT COUNT(*) FROM managed_accounts WHERE id='cx1'", [], |r| r.get::<_, i64>(0))?,
                db.query_row("SELECT COUNT(*) FROM managed_session_accounts WHERE account='cx1'", [], |r| r.get::<_, i64>(0))?,
                db.execute("DROP TRIGGER no_unbinding", [])?,
            ))
        })
        .await
        .unwrap();
        assert_eq!((left.0, left.1), (1, 1));
        // With the block gone the same request deletes the account and then its folder.
        let resp = app.with_state(s.clone()).oneshot(Request::delete("/api/codex-accounts/cx1").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(!dir.exists());
    }
}
