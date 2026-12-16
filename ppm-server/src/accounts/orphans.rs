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
    if provider == "claude" {
        gone.add(Kind::Usage, db.execute("DELETE FROM managed_usage WHERE account_id=?1", [id])?);
        gone.add(Kind::Parked, db.execute("DELETE FROM settings WHERE key=?1", [format!("claude_limit_until/{id}")])?);
    }
    if (provider == "claude" || provider == "codex") && has_table(db, "claude_limit_snapshots")? {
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
    rules.push((Kind::Usage, "managed_usage", format!("account_id NOT IN ({})", live_ids("claude"))));
    if has_table(db, "claude_limit_snapshots")? {
        for provider in ["claude", "codex"] {
            rules.push((
                Kind::Snapshots,
                "claude_limit_snapshots",
                format!("provider='{provider}' AND account_id IS NOT NULL AND account_id<>'' AND account_id NOT IN ({})", live_ids(provider)),
            ));
        }
    }
    // "claude_limit_until/" is 19 characters.
    rules.push((
        Kind::Parked,
        "settings",
        format!("key LIKE 'claude_limit_until/%' AND substr(key,20) NOT IN ({})", live_ids("claude")),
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

/// Remove them, all or none.
pub(crate) fn sweep_orphans(db: &Connection) -> rusqlite::Result<Forgotten> {
    let tx = db.unchecked_transaction()?;
    let mut gone = Forgotten::default();
    for (kind, table, cond) in orphan_rules(&tx)? {
        gone.add(kind, tx.execute(&format!("DELETE FROM {table} WHERE {cond}"), [])?);
    }
    tx.commit()?;
    Ok(gone)
}

/// The one-time sweep, at start: with nothing to remove it touches nothing and writes no snapshot; otherwise it takes a
/// verified snapshot first and removes nothing when that fails.
pub(crate) fn sweep_orphans_at_start(db: &Connection, db_path: &Path) -> Result<Forgotten, String> {
    let found = count_orphans(db).map_err(|e| e.to_string())?;
    if found.total() == 0 {
        return Ok(found);
    }
    let mut opts = BackupOptions::for_path(db_path);
    opts.source_db = Some(db);
    let snapshot = backup_db_sync(BackupReason::Manual, opts).map_err(|e| format!("no snapshot, nothing removed: {e}"))?;
    let gone = sweep_orphans(db).map_err(|e| e.to_string())?;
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
}
