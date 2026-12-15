//! Overnight's tables and their reads and writes (ppm/162 design §10). Synchronous, on a `Connection`, so every rule
//! is tested on an in-memory database.
//!
//! Settings live in a table of their own, not in `project_settings`: that row is patched through
//! `/api/projects/{project}/settings`, a route the PPM Assistant's in-process route calls can reach, and the autonomy
//! level must only ever be raised by a person.

use super::settings::{apply, Actor, Autonomy, LevelSet, Settings};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

/// One statement per call: rusqlite reports only a batch's last error.
pub(crate) fn ensure_schema(db: &Connection) -> rusqlite::Result<()> {
    for sql in [
        "CREATE TABLE IF NOT EXISTS overnight_settings(
           project TEXT PRIMARY KEY,
           settings TEXT NOT NULL,
           updated_at INTEGER NOT NULL,
           updated_by TEXT NOT NULL)",
        "CREATE TABLE IF NOT EXISTS overnight_nights(
           id TEXT PRIMARY KEY,
           project TEXT NOT NULL,
           night TEXT NOT NULL,
           state TEXT NOT NULL CHECK (state IN ('planning','proposed','awaiting','armed','running','done','skipped','stopped')),
           autonomy TEXT NOT NULL,
           starts_at INTEGER NOT NULL,
           wake_at INTEGER NOT NULL,
           plan_card TEXT,
           report_card TEXT,
           budget TEXT NOT NULL DEFAULT '{}',
           approved_by TEXT,
           approved_at INTEGER,
           created_at INTEGER NOT NULL,
           ended_at INTEGER,
           end_reason TEXT,
           UNIQUE(project, night))",
        "CREATE TABLE IF NOT EXISTS overnight_items(
           id TEXT PRIMARY KEY,
           night_id TEXT NOT NULL REFERENCES overnight_nights(id) ON DELETE CASCADE,
           position INTEGER NOT NULL,
           slug TEXT NOT NULL,
           kind TEXT NOT NULL,
           title TEXT NOT NULL,
           why TEXT NOT NULL,
           brief TEXT NOT NULL,
           task_id TEXT,
           base_sha TEXT,
           branch TEXT,
           worktree TEXT,
           session_id TEXT,
           account_id TEXT,
           state TEXT NOT NULL CHECK (state IN ('pending','running','done','needs_you','failed','stopped')),
           runs INTEGER NOT NULL DEFAULT 0,
           result TEXT)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_overnight_items_session ON overnight_items(session_id) WHERE session_id IS NOT NULL",
        "CREATE INDEX IF NOT EXISTS idx_overnight_items_night ON overnight_items(night_id, position)",
        "CREATE TABLE IF NOT EXISTS overnight_events(
           id INTEGER PRIMARY KEY AUTOINCREMENT,
           night_id TEXT NOT NULL,
           item_id TEXT,
           at INTEGER NOT NULL,
           kind TEXT NOT NULL,
           detail TEXT NOT NULL)",
        "CREATE INDEX IF NOT EXISTS idx_overnight_events_night ON overnight_events(night_id, id)",
    ] {
        db.execute(sql, [])?;
    }
    Ok(())
}

pub(crate) fn load_settings(db: &Connection, project: &str) -> rusqlite::Result<Settings> {
    let raw: Option<String> =
        db.query_row("SELECT settings FROM overnight_settings WHERE project=?1", [project], |r| r.get(0)).optional()?;
    // A row that does not parse reads as the defaults: Off, never something more.
    Ok(raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or_default())
}

/// Saves `new` for `project` if `actor` may make that change; answers the stored settings or why not.
pub(crate) fn save_settings(
    db: &Connection,
    project: &str,
    new: Settings,
    actor: Actor,
    confirmed: bool,
    by: &str,
    via: Option<&str>,
    now: i64,
) -> rusqlite::Result<Result<Settings, String>> {
    let old = load_settings(db, project)?;
    let mut next = match apply(&old, new, actor, confirmed) {
        Ok(n) => n,
        Err(e) => return Ok(Err(e)),
    };
    next.level_set = if next.autonomy != old.autonomy { Some(LevelSet { by: by.to_owned(), at: now, via: via.map(str::to_owned) }) } else { old.level_set.clone() };
    db.execute(
        "INSERT INTO overnight_settings(project,settings,updated_at,updated_by) VALUES(?1,?2,?3,?4)
         ON CONFLICT(project) DO UPDATE SET settings=excluded.settings,updated_at=excluded.updated_at,updated_by=excluded.updated_by",
        params![project, serde_json::to_string(&next).unwrap_or_default(), now, by],
    )?;
    Ok(Ok(next))
}

/// Projects with Overnight switched on.
pub(crate) fn enabled_projects(db: &Connection) -> rusqlite::Result<Vec<(String, Settings)>> {
    let mut st = db.prepare("SELECT project,settings FROM overnight_settings ORDER BY project")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (p, raw) = row?;
        if let Ok(s) = serde_json::from_str::<Settings>(&raw) {
            if s.enabled {
                out.push((p, s));
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Night {
    pub id: String,
    pub project: String,
    pub night: String,
    pub state: String,
    pub autonomy: Autonomy,
    pub starts_at: i64,
    pub wake_at: i64,
    pub plan_card: Option<String>,
    pub report_card: Option<String>,
    pub budget: Value,
    pub approved_by: Option<String>,
    pub created_at: i64,
    pub ended_at: Option<i64>,
    pub end_reason: Option<String>,
}

const NIGHT_COLS: &str =
    "id,project,night,state,autonomy,starts_at,wake_at,plan_card,report_card,budget,approved_by,created_at,ended_at,end_reason";

fn night_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Night> {
    let autonomy: String = r.get(4)?;
    let budget: String = r.get(9)?;
    Ok(Night {
        id: r.get(0)?,
        project: r.get(1)?,
        night: r.get(2)?,
        state: r.get(3)?,
        autonomy: serde_json::from_value(json!(autonomy)).unwrap_or_default(),
        starts_at: r.get(5)?,
        wake_at: r.get(6)?,
        plan_card: r.get(7)?,
        report_card: r.get(8)?,
        budget: serde_json::from_str(&budget).unwrap_or(json!({})),
        approved_by: r.get(10)?,
        created_at: r.get(11)?,
        ended_at: r.get(12)?,
        end_reason: r.get(13)?,
    })
}

pub(crate) fn night_of(db: &Connection, project: &str, night: &str) -> rusqlite::Result<Option<Night>> {
    db.query_row(
        &format!("SELECT {NIGHT_COLS} FROM overnight_nights WHERE project=?1 AND night=?2"),
        [project, night],
        night_row,
    )
    .optional()
}

pub(crate) fn night_by_id(db: &Connection, id: &str) -> rusqlite::Result<Option<Night>> {
    db.query_row(&format!("SELECT {NIGHT_COLS} FROM overnight_nights WHERE id=?1"), [id], night_row).optional()
}

pub(crate) fn nights(db: &Connection, project: Option<&str>, limit: u32) -> rusqlite::Result<Vec<Night>> {
    let mut st = db.prepare(&format!(
        "SELECT {NIGHT_COLS} FROM overnight_nights WHERE ?1 IS NULL OR project=?1 ORDER BY night DESC, created_at DESC LIMIT ?2"
    ))?;
    let rows = st.query_map(params![project, limit], night_row)?;
    rows.collect()
}

/// Nights that are not over: the controller's work list and `/api/overnight/status`.
pub(crate) fn open_nights(db: &Connection) -> rusqlite::Result<Vec<Night>> {
    let mut st = db.prepare(&format!(
        "SELECT {NIGHT_COLS} FROM overnight_nights WHERE state IN ('planning','proposed','awaiting','armed','running') ORDER BY starts_at"
    ))?;
    let rows = st.query_map([], night_row)?;
    rows.collect()
}

pub(crate) fn insert_night(
    db: &Connection,
    project: &str,
    night: &str,
    autonomy: Autonomy,
    starts_at: i64,
    wake_at: i64,
    now: i64,
) -> rusqlite::Result<Night> {
    let id = uuid::Uuid::new_v4().to_string();
    db.execute(
        "INSERT INTO overnight_nights(id,project,night,state,autonomy,starts_at,wake_at,created_at) VALUES(?1,?2,?3,'planning',?4,?5,?6,?7)",
        params![id, project, night, autonomy.key(), starts_at, wake_at, now],
    )?;
    add_event(db, &id, None, now, "planning", &json!({ "autonomy": autonomy.key() }))?;
    Ok(night_by_id(db, &id)?.expect("just inserted"))
}

/// Moves a night from one of `from` to `to`; false when it was in none of them (someone else moved it first).
pub(crate) fn move_night(db: &Connection, id: &str, from: &[&str], to: &str) -> rusqlite::Result<bool> {
    let list = from.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",");
    Ok(db.execute(&format!("UPDATE overnight_nights SET state=?2 WHERE id=?1 AND state IN ({list})"), params![id, to])? == 1)
}

pub(crate) fn end_night(db: &Connection, id: &str, state: &str, reason: &str, now: i64) -> rusqlite::Result<bool> {
    let changed = db.execute(
        "UPDATE overnight_nights SET state=?2,end_reason=?3,ended_at=?4 WHERE id=?1 AND state NOT IN ('done','skipped','stopped')",
        params![id, state, reason, now],
    )? == 1;
    if changed {
        add_event(db, id, None, now, state, &json!({ "reason": reason }))?;
    }
    Ok(changed)
}

pub(crate) fn set_night_field(db: &Connection, id: &str, field: &str, value: &dyn rusqlite::ToSql) -> rusqlite::Result<()> {
    debug_assert!(matches!(field, "plan_card" | "report_card" | "budget" | "approved_by" | "approved_at" | "autonomy"));
    db.execute(&format!("UPDATE overnight_nights SET {field}=?2 WHERE id=?1"), params![id, value])?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Item {
    pub id: String,
    pub night_id: String,
    pub position: i64,
    pub slug: String,
    pub kind: String,
    pub title: String,
    pub why: String,
    pub brief: String,
    pub task_id: Option<String>,
    pub base_sha: Option<String>,
    pub branch: Option<String>,
    pub worktree: Option<String>,
    pub session_id: Option<String>,
    pub account_id: Option<String>,
    pub state: String,
    pub runs: i64,
    pub result: Value,
}

const ITEM_COLS: &str =
    "id,night_id,position,slug,kind,title,why,brief,task_id,base_sha,branch,worktree,session_id,account_id,state,runs,result";

fn item_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    let result: Option<String> = r.get(16)?;
    Ok(Item {
        id: r.get(0)?,
        night_id: r.get(1)?,
        position: r.get(2)?,
        slug: r.get(3)?,
        kind: r.get(4)?,
        title: r.get(5)?,
        why: r.get(6)?,
        brief: r.get(7)?,
        task_id: r.get(8)?,
        base_sha: r.get(9)?,
        branch: r.get(10)?,
        worktree: r.get(11)?,
        session_id: r.get(12)?,
        account_id: r.get(13)?,
        state: r.get(14)?,
        runs: r.get(15)?,
        result: result.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null),
    })
}

pub(crate) fn items(db: &Connection, night_id: &str) -> rusqlite::Result<Vec<Item>> {
    let mut st = db.prepare(&format!("SELECT {ITEM_COLS} FROM overnight_items WHERE night_id=?1 ORDER BY position"))?;
    let rows = st.query_map([night_id], item_row)?;
    rows.collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NewItem {
    pub slug: String,
    pub kind: String,
    pub title: String,
    pub why: String,
    pub brief: String,
    pub task_id: Option<String>,
}

/// Replaces a night's items (a new proposal replaces the last one; only before the night runs).
pub(crate) fn replace_items(db: &Connection, night_id: &str, new: &[NewItem]) -> rusqlite::Result<Vec<Item>> {
    db.execute("DELETE FROM overnight_items WHERE night_id=?1", [night_id])?;
    for (i, it) in new.iter().enumerate() {
        db.execute(
            "INSERT INTO overnight_items(id,night_id,position,slug,kind,title,why,brief,task_id,state) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'pending')",
            params![uuid::Uuid::new_v4().to_string(), night_id, i as i64, it.slug, it.kind, it.title, it.why, it.brief, it.task_id],
        )?;
    }
    items(db, night_id)
}

pub(crate) fn update_item(db: &Connection, item: &Item) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE overnight_items SET base_sha=?2,branch=?3,worktree=?4,session_id=?5,account_id=?6,state=?7,runs=?8,result=?9 WHERE id=?1",
        params![
            item.id,
            item.base_sha,
            item.branch,
            item.worktree,
            item.session_id,
            item.account_id,
            item.state,
            item.runs,
            if item.result.is_null() { None } else { Some(item.result.to_string()) }
        ],
    )?;
    Ok(())
}

/// What the policy hook needs to know about a chat working for a night.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Binding {
    pub night: Night,
    pub item: Item,
    pub settings: Settings,
}

/// The night item a chat works on, while its night is not over. A chat of a finished night is an ordinary chat again
/// (the user may open it in the morning), so the hook leaves it alone.
pub(crate) fn binding(db: &Connection, session: &str) -> rusqlite::Result<Option<Binding>> {
    let item = db
        .query_row(&format!("SELECT {ITEM_COLS} FROM overnight_items WHERE session_id=?1"), [session], item_row)
        .optional()?;
    let Some(item) = item else { return Ok(None) };
    let Some(night) = night_by_id(db, &item.night_id)? else { return Ok(None) };
    if !matches!(night.state.as_str(), "armed" | "running") {
        return Ok(None);
    }
    let mut settings = load_settings(db, &night.project)?;
    // A night runs at the level it started with, or lower if the user lowered it since; never higher.
    settings.autonomy = settings.autonomy.min(night.autonomy);
    Ok(Some(Binding { night, item, settings }))
}

/// The worktree folder a chat of any night opens in, finished or not (its transcript lives under that folder).
pub(crate) fn session_folder(db: &Connection, session: &str) -> rusqlite::Result<Option<String>> {
    db.query_row("SELECT worktree FROM overnight_items WHERE session_id=?1 AND worktree IS NOT NULL", [session], |r| r.get(0))
        .optional()
}

pub(crate) fn add_event(db: &Connection, night_id: &str, item_id: Option<&str>, at: i64, kind: &str, detail: &Value) -> rusqlite::Result<i64> {
    db.execute(
        "INSERT INTO overnight_events(night_id,item_id,at,kind,detail) VALUES(?1,?2,?3,?4,?5)",
        params![night_id, item_id, at, kind, detail.to_string()],
    )?;
    Ok(db.last_insert_rowid())
}

pub(crate) fn events(db: &Connection, night_id: &str, kinds: Option<&[&str]>) -> rusqlite::Result<Vec<Value>> {
    let mut st = db.prepare("SELECT id,item_id,at,kind,detail FROM overnight_events WHERE night_id=?1 ORDER BY id")?;
    let rows = st.query_map([night_id], |r| {
        let detail: String = r.get(4)?;
        Ok(json!({
            "id": r.get::<_, i64>(0)?,
            "itemId": r.get::<_, Option<String>>(1)?,
            "at": r.get::<_, i64>(2)?,
            "kind": r.get::<_, String>(3)?,
            "detail": serde_json::from_str::<Value>(&detail).unwrap_or(Value::Null),
        }))
    })?;
    let all: Vec<Value> = rows.collect::<rusqlite::Result<_>>()?;
    Ok(match kinds {
        Some(k) => all.into_iter().filter(|e| e["kind"].as_str().is_some_and(|x| k.contains(&x))).collect(),
        None => all,
    })
}

/// Marks a "Waiting for you" entry as handled.
pub(crate) fn dismiss_waiting(db: &Connection, event_id: i64, how: &str) -> rusqlite::Result<bool> {
    Ok(db.execute(
        "UPDATE overnight_events SET detail=json_set(detail,'$.handled',?2) WHERE id=?1 AND kind='deferred'",
        params![event_id, how],
    )? == 1)
}

#[cfg(test)]
pub(crate) fn memory_db() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    ensure_schema(&db).unwrap();
    db
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_off_and_ai_cannot_raise() {
        let db = memory_db();
        assert_eq!(load_settings(&db, "nesku").unwrap(), Settings::default());
        let on = Settings { enabled: true, ..Settings::default() };
        assert!(save_settings(&db, "nesku", on.clone(), Actor::Ai, false, "ai", None, 1).unwrap().is_err());
        assert!(save_settings(&db, "nesku", on.clone(), Actor::Person, true, "user", None, 1).unwrap().is_ok());
        let yolo = Settings { autonomy: Autonomy::NoLimits, ..on.clone() };
        assert!(save_settings(&db, "nesku", yolo.clone(), Actor::Ai, false, "ai", None, 2).unwrap().is_err());
        assert_eq!(load_settings(&db, "nesku").unwrap().autonomy, Autonomy::Off);
        // Without the typed name, not even a request that looks like a person's raises it.
        assert!(save_settings(&db, "nesku", yolo.clone(), Actor::Person, false, "user", None, 3).unwrap().unwrap_err().contains("confirm"));
        assert!(save_settings(&db, "nesku", yolo.clone(), Actor::Person, true, "user", None, 3).unwrap().is_ok());
        // Who set the level and when is the server's record, whatever the request said.
        let saved = load_settings(&db, "nesku").unwrap();
        assert_eq!(saved.level_set, Some(LevelSet { by: "user".into(), at: 3, via: None }));
        let forged = Settings { level_set: Some(LevelSet { by: "ai".into(), at: 99, via: None }), weekly_cap: 10.0, ..saved.clone() };
        assert_eq!(save_settings(&db, "nesku", forged, Actor::Person, false, "user", None, 4).unwrap().unwrap().level_set, saved.level_set);
        assert_eq!(enabled_projects(&db).unwrap().len(), 1);
        // A corrupt row reads as Off.
        db.execute("UPDATE overnight_settings SET settings='not json'", []).unwrap();
        assert_eq!(load_settings(&db, "nesku").unwrap().autonomy, Autonomy::Off);
    }

    #[test]
    fn nights_items_bindings_and_events() {
        let db = memory_db();
        let n = insert_night(&db, "nesku", "2026-12-15", Autonomy::NoLimits, 10, 20, 1).unwrap();
        assert_eq!(n.state, "planning");
        assert!(night_of(&db, "nesku", "2026-12-15").unwrap().is_some());
        let items = replace_items(&db, &n.id, &[NewItem { slug: "fix".into(), kind: "fix".into(), title: "Fix".into(), why: "w".into(), brief: "b".into(), task_id: None }]).unwrap();
        let mut it = items[0].clone();
        it.session_id = Some("s1".into());
        it.worktree = Some("/w/fix".into());
        update_item(&db, &it).unwrap();
        // Not armed yet: no binding.
        assert_eq!(binding(&db, "s1").unwrap(), None);
        assert!(move_night(&db, &n.id, &["planning"], "running").unwrap());
        assert!(!move_night(&db, &n.id, &["planning"], "armed").unwrap());
        // The user lowered the level after the night started: the binding follows the lower one.
        save_settings(&db, "nesku", Settings { enabled: true, autonomy: Autonomy::ManagerDecides, ..Settings::default() }, Actor::Person, true, "u", None, 2).unwrap().unwrap();
        let b = binding(&db, "s1").unwrap().unwrap();
        assert_eq!(b.settings.autonomy, Autonomy::ManagerDecides);
        // Raised after it started: the night keeps its own lower level.
        let n2 = insert_night(&db, "other", "2026-12-15", Autonomy::Off, 10, 20, 1).unwrap();
        assert_eq!(n2.autonomy, Autonomy::Off);
        assert_eq!(session_folder(&db, "s1").unwrap().as_deref(), Some("/w/fix"));
        let ev = add_event(&db, &n.id, Some(&it.id), 5, "deferred", &json!({"category":"push"})).unwrap();
        assert!(dismiss_waiting(&db, ev, "dismissed").unwrap());
        let waiting = events(&db, &n.id, Some(&["deferred"])).unwrap();
        assert_eq!(waiting[0]["detail"]["handled"], "dismissed");
        assert!(end_night(&db, &n.id, "done", "wake", 30).unwrap());
        assert!(!end_night(&db, &n.id, "stopped", "again", 31).unwrap());
        assert_eq!(binding(&db, "s1").unwrap(), None);
        assert_eq!(open_nights(&db).unwrap().len(), 1);
    }
}
