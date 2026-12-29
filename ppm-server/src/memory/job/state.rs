//! What the job remembers, in its own database (`memory/job.db`) rather than PPM's: it holds text taken from chats, so
//! only the owner may read it, and it needs no migration of the shared schema.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// How long a proposal the person dealt with is kept.
const KEEP_MS: i64 = 30 * 86_400_000;

/// Behind a lock so a run can be handed between threads; never held across an await.
pub(crate) struct State(Mutex<Connection>);

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Proposal {
    pub id: i64,
    pub session: String,
    pub turn: String,
    pub project: String,
    pub project_path: String,
    pub name: String,
    pub description: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub body: String,
    /// The person's own words the entry rests on.
    pub quote: Option<String>,
    /// A commit, tag or file PPM found.
    pub evidence: Option<String>,
    /// Why it should be read with care; never saved by itself when set.
    pub warnings: Vec<String>,
    /// `proposed`, `blocked`, `saving`, `saved`, `dismissed` or `undone`.
    pub status: String,
    pub memory_id: Option<String>,
    #[serde(skip)]
    pub revision: Option<String>,
    pub created: i64,
}

const COLUMNS: &str = "id,session,turn,project,project_path,name,description,ty,body,quote,evidence,warnings,status,memory_id,revision,created";

fn err(e: impl std::fmt::Display) -> String {
    format!("memory job state: {e}")
}

pub(crate) fn open(home: &Path) -> Result<State, String> {
    let dir = home.join("memory");
    std::fs::create_dir_all(&dir).map_err(err)?;
    let path = dir.join("job.db");
    let db = Connection::open(&path).map_err(err)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(err)?;
    }
    db.busy_timeout(Duration::from_secs(5)).map_err(err)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS done(session TEXT NOT NULL, turn TEXT NOT NULL, outcome TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY(session,turn));
         CREATE TABLE IF NOT EXISTS failed(session TEXT NOT NULL, turn TEXT NOT NULL, days INTEGER NOT NULL, last_day TEXT NOT NULL, PRIMARY KEY(session,turn));
         CREATE TABLE IF NOT EXISTS spend(day TEXT PRIMARY KEY, usd REAL NOT NULL);
         CREATE TABLE IF NOT EXISTS proposals(id INTEGER PRIMARY KEY AUTOINCREMENT, session TEXT NOT NULL, turn TEXT NOT NULL, project TEXT NOT NULL,
           project_path TEXT NOT NULL, name TEXT NOT NULL, description TEXT NOT NULL, ty TEXT NOT NULL, body TEXT NOT NULL, quote TEXT, evidence TEXT,
           warnings TEXT NOT NULL, status TEXT NOT NULL, memory_id TEXT, revision TEXT, created INTEGER NOT NULL, day TEXT NOT NULL, decided INTEGER,
           UNIQUE(session,turn,body));",
    )
    .map_err(err)?;
    Ok(State(Mutex::new(db)))
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Proposal> {
    Ok(Proposal {
        id: r.get(0)?,
        session: r.get(1)?,
        turn: r.get(2)?,
        project: r.get(3)?,
        project_path: r.get(4)?,
        name: r.get(5)?,
        description: r.get(6)?,
        ty: r.get(7)?,
        body: r.get(8)?,
        quote: r.get(9)?,
        evidence: r.get(10)?,
        warnings: serde_json::from_str(&r.get::<_, String>(11)?).unwrap_or_default(),
        status: r.get(12)?,
        memory_id: r.get(13)?,
        revision: r.get(14)?,
        created: r.get(15)?,
    })
}

impl State {
    pub(super) fn db(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(crate) fn get(&self, key: &str) -> Result<Option<String>, String> {
        self.db().query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0)).optional().map_err(err)
    }
    pub(crate) fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.db().execute("INSERT INTO meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [key, value]).map(drop).map_err(err)
    }
    pub(crate) fn is_done(&self, session: &str, turn: &str) -> Result<bool, String> {
        self.db().query_row("SELECT EXISTS(SELECT 1 FROM done WHERE session=?1 AND turn=?2)", [session, turn], |r| r.get(0)).map_err(err)
    }
    pub(crate) fn mark(&self, session: &str, turn: &str, outcome: &str, at: i64) -> Result<(), String> {
        self.db().execute("INSERT OR IGNORE INTO done(session,turn,outcome,at) VALUES(?1,?2,?3,?4)", params![session, turn, outcome, at]).map(drop).map_err(err)
    }
    /// Counts one more day on which this turn's answer could not be used, and says how many there were.
    pub(crate) fn failed(&self, session: &str, turn: &str, day: &str) -> Result<i64, String> {
        self.db()
            .execute(
                "INSERT INTO failed(session,turn,days,last_day) VALUES(?1,?2,1,?3)
                 ON CONFLICT(session,turn) DO UPDATE SET days=days+(last_day<>excluded.last_day), last_day=excluded.last_day",
                [session, turn, day],
            )
            .map_err(err)?;
        self.db().query_row("SELECT days FROM failed WHERE session=?1 AND turn=?2", [session, turn], |r| r.get(0)).map_err(err)
    }
    pub(crate) fn spent_on(&self, day: &str) -> Result<f64, String> {
        self.db().query_row("SELECT coalesce((SELECT usd FROM spend WHERE day=?1),0.0)", [day], |r| r.get(0)).map_err(err)
    }
    pub(crate) fn spend(&self, day: &str, usd: f64) -> Result<(), String> {
        self.db().execute("INSERT INTO spend(day,usd) VALUES(?1,?2) ON CONFLICT(day) DO UPDATE SET usd=usd+excluded.usd", params![day, usd]).map(drop).map_err(err)
    }
    /// New entries today, whatever became of them.
    pub(crate) fn entries_on(&self, day: &str) -> Result<i64, String> {
        self.db().query_row("SELECT count(*) FROM proposals WHERE day=?1", [day], |r| r.get(0)).map_err(err)
    }
    pub(crate) fn proposal(&self, id: i64) -> Result<Option<Proposal>, String> {
        self.db().query_row(&format!("SELECT {COLUMNS} FROM proposals WHERE id=?1"), [id], row).optional().map_err(err)
    }
    /// The newest first.
    pub(crate) fn proposals(&self, status: Option<&str>, limit: i64) -> Result<Vec<Proposal>, String> {
        let db = self.db();
        let mut stmt = db.prepare(&format!("SELECT {COLUMNS} FROM proposals WHERE ?1 IS NULL OR status=?1 ORDER BY id DESC LIMIT ?2")).map_err(err)?;
        let rows = stmt.query_map(params![status, limit], row).map_err(err)?.collect::<Result<_, _>>().map_err(err);
        rows
    }
    /// Confirmed by the person's own words and nothing to warn about.
    pub(crate) fn auto_saveable(&self, id: i64) -> Result<bool, String> {
        Ok(self.proposal(id)?.is_some_and(|p| p.status == "proposed" && p.quote.is_some() && p.warnings.is_empty()))
    }
    /// Moves a proposal on, only from the status it is expected to have.
    pub(crate) fn step(&self, id: i64, from: &str, to: &str, at: i64) -> Result<bool, String> {
        self.db().execute("UPDATE proposals SET status=?3, decided=?4 WHERE id=?1 AND status=?2", params![id, from, to, at]).map(|n| n == 1).map_err(err)
    }
    pub(crate) fn saved_as(&self, id: i64, memory_id: &str, revision: &str, at: i64) -> Result<(), String> {
        self.db().execute("UPDATE proposals SET status='saved', memory_id=?2, revision=?3, decided=?4 WHERE id=?1", params![id, memory_id, revision, at]).map(drop).map_err(err)
    }
    pub(crate) fn forget_old(&self, now: i64) -> Result<(), String> {
        self.db().execute("DELETE FROM proposals WHERE status NOT IN ('proposed','saving') AND decided<?1", [now - KEEP_MS]).map(drop).map_err(err)
    }
}
