//! The ledger (ppm/154 phase D5): every change to what PPM learned, with what stood before and after, each with an
//! Undo of its own. No model call and no tokens.
//!
//! - A row is written when a lesson is kept (`saved`: memory written, skill file changed, rules change approved) and when
//!   one leaves force (`removed`, or `archived` when it went for being unused). `by` is `person`, or `auto` for PPM's
//!   own lanes (auto-save, auto-archive).
//! - Undo applies only to a lesson's newest change that is not undone yet: undoing a save removes the lesson, undoing a
//!   removal brings it back (a memory unarchived, a skill line written again; a rules line comes back as a proposal,
//!   because a rules line is only ever added through its card).
//! - Unused for 30 days: a memory never read, a skill lesson whose skill was never loaded, by any run in its project in
//!   30 days (`run_outcomes.in_force_json`'s `inPlay`). Counted from the later of its adoption and the day this ledger
//!   first ran (`tracked_since`), since runs before that never recorded skills. Offered for archive on the daily card;
//!   archived without asking only with `auto_archive` on (off by default), never on the first start after an update.

use super::items;
use crate::{api, Server};
use axum::http::StatusCode;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub(crate) const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// A lesson nobody used for this long is offered for archive.
pub(crate) const UNUSED_DAYS: i64 = 30;
/// Changes kept per project; the oldest go first.
const KEEP_ROWS: i64 = 2000;

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

fn text(v: &Value) -> Option<String> {
    (!v.is_null()).then(|| v.to_string())
}

/// Records one change. `place` is the lesson's target (`memory`, `skill`, `agent_rules`, `project_rules`).
pub(crate) fn record(
    db: &Connection, item_id: &str, project: &str, place: &str, by: &str, action: &str, before: Value, after: Value,
) -> rusqlite::Result<i64> {
    db.execute(
        "INSERT INTO learn_ledger(item_id,project,at,by,action,place,before_json,after_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![item_id, project, now_ms(), by, action, place, text(&before), text(&after)],
    )?;
    let id = db.last_insert_rowid();
    db.execute(
        "DELETE FROM learn_ledger WHERE project=?1 AND id NOT IN (SELECT id FROM learn_ledger WHERE project=?1 ORDER BY id DESC LIMIT ?2)",
        params![project, KEEP_ROWS],
    )?;
    Ok(id)
}

/// The files a skill save of this lesson changed, as its newest `saved` / `restored` row kept them (an empty list for
/// a row from before PPM kept them).
pub(crate) fn saved_edits(db: &Connection, item_id: &str) -> rusqlite::Result<Value> {
    let edits: Option<String> = db
        .query_row(
            "SELECT json_extract(after_json,'$.edits') FROM learn_ledger WHERE item_id=?1 AND action IN ('saved','restored')
             AND json_extract(after_json,'$.edits') IS NOT NULL ORDER BY id DESC LIMIT 1",
            [item_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(edits.and_then(|e| serde_json::from_str(&e).ok()).unwrap_or_else(|| json!([])))
}

/// What a lesson is when it leaves force, for a `removed` / `archived` row's `before`.
pub(crate) fn snapshot(item: &Value) -> Value {
    json!({"lesson": item["lesson"], "ref": item["adoptedRef"], "skill": item["skill"], "patchOld": item["patchOld"]})
}

const COLUMNS: &str = "l.id, l.item_id, l.project, l.at, l.by, l.action, l.place, l.before_json, l.after_json, l.undone_at,
    (SELECT max(id) FROM learn_ledger n WHERE n.item_id=l.item_id AND n.undone_at IS NULL) AS newest,
    (SELECT cue FROM learn_items i WHERE i.id=l.item_id)";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    // A skill save keeps the whole files it changed (`edits`, for Undo); the browser is never sent them.
    let parse = |s: Option<String>| {
        let mut v = s.and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.remove("edits");
        }
        v
    };
    let id: i64 = r.get(0)?;
    let undone: Option<i64> = r.get(9)?;
    let newest: Option<i64> = r.get(10)?;
    let action: String = r.get(5)?;
    Ok(json!({
        "id": id, "itemId": r.get::<_, String>(1)?, "project": r.get::<_, String>(2)?, "at": r.get::<_, i64>(3)?,
        "by": r.get::<_, String>(4)?, "action": action, "place": r.get::<_, String>(6)?,
        "before": parse(r.get(7)?), "after": parse(r.get(8)?), "undoneAt": undone, "cue": r.get::<_, Option<String>>(11)?,
        "canUndo": undone.is_none() && newest == Some(id) && matches!(action.as_str(), "saved" | "removed" | "archived"),
    }))
}

/// The newest changes first; a project's alone when one is named.
pub(crate) fn list(db: &Connection, project: Option<&str>, since: Option<i64>, limit: i64) -> rusqlite::Result<Vec<Value>> {
    let mut st = db.prepare(&format!(
        "SELECT {COLUMNS} FROM learn_ledger l WHERE (?1 IS NULL OR l.project=?1) AND l.at>=coalesce(?2,0) ORDER BY l.id DESC LIMIT ?3"
    ))?;
    let rows = st.query_map(params![project, since, limit], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn get(db: &Connection, id: i64) -> rusqlite::Result<Option<Value>> {
    db.query_row(&format!("SELECT {COLUMNS} FROM learn_ledger l WHERE l.id=?1"), [id], row).optional()
}

/// Undo one change: refused unless it is its lesson's newest change and not undone yet.
pub(crate) async fn undo(s: &Server, id: i64) -> Result<Value, api::Failure> {
    let entry = api::db(s.clone(), move |db| get(db, id)?.ok_or_else(|| api::Failure(StatusCode::NOT_FOUND, "No such change".into()))).await?;
    if entry["undoneAt"].is_i64() {
        return Err(api::Failure(StatusCode::CONFLICT, "This change was already undone".into()));
    }
    if entry["canUndo"] != true {
        return Err(api::Failure(StatusCode::CONFLICT, "A later change to this lesson came after it. Undo that one first.".into()));
    }
    let item = entry["itemId"].as_str().unwrap_or("").to_owned();
    let out = match entry["action"].as_str() {
        Some("saved") => super::adopt::retire_by(s, &item, "undone", "person").await?,
        _ => super::adopt::bring_back(s, &item).await?,
    };
    api::db(s.clone(), move |db| Ok(db.execute("UPDATE learn_ledger SET undone_at=?2 WHERE id=?1 AND undone_at IS NULL", params![id, now_ms()])?)).await?;
    Ok(json!({"item": out}))
}

/// When PPM first kept a ledger on this database: runs before it never recorded which skills they loaded.
pub(crate) fn tracked_since(db: &Connection, now: i64) -> rusqlite::Result<i64> {
    let state = crate::basic::settings_store::get(db, "learn_state")?.filter(Value::is_object).unwrap_or_else(|| json!({}));
    if let Some(at) = state["trackedSince"].as_i64() {
        return Ok(at);
    }
    let mut state = state;
    state["trackedSince"] = json!(now);
    crate::basic::settings_store::put(db, "learn_state", &state)?;
    Ok(now)
}

/// The running build: its version and when its binary was written, so a release switch to a new build is seen even
/// when the version number did not move.
pub(crate) fn build_id() -> String {
    let written = std::env::current_exe()
        .and_then(std::fs::metadata)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    format!("{}+{written}", crate::ops::upgrade::VERSION)
}

/// True on the first archive pass after the build changed (and records the new build): that pass archives nothing,
/// so an update that changed how use is counted cannot empty the store at once.
pub(crate) fn first_pass_after_update(db: &Connection, build: &str) -> rusqlite::Result<bool> {
    let mut state = crate::basic::settings_store::get(db, "learn_state")?.filter(Value::is_object).unwrap_or_else(|| json!({}));
    if state["build"] == build {
        return Ok(false);
    }
    state["build"] = json!(build);
    crate::basic::settings_store::put(db, "learn_state", &state)?;
    Ok(true)
}

/// Lessons in force that no run used for [`UNUSED_DAYS`]: memories and skill lessons only (a rules line applies to every
/// run, so "unused" means nothing there), never a locked one.
pub(crate) fn unused(db: &Connection, now: i64) -> rusqlite::Result<Vec<Value>> {
    let since = tracked_since(db, now)?;
    let cutoff = now - UNUSED_DAYS * DAY_MS;
    let mut out = Vec::new();
    for it in items::list(db, None, &["adopted"], 10_000)? {
        if it["locked"] == true || !matches!(it["target"].as_str(), Some("memory" | "skill")) {
            continue;
        }
        if it["decidedAt"].as_i64().unwrap_or(now).max(since) > cutoff {
            continue;
        }
        let used: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM run_outcomes o WHERE o.project=?1 AND o.ended_at>=?2
               AND EXISTS(SELECT 1 FROM json_each(coalesce(o.in_force_json,'{}'),'$.inPlay') j WHERE j.value=?3))",
            params![it["project"].as_str().unwrap_or(""), cutoff, it["id"].as_str().unwrap_or("")],
            |r| r.get(0),
        )?;
        if !used {
            out.push(it);
        }
    }
    Ok(out)
}

/// The daily archive pass, after the effects job: with `auto_archive` on, each unused lesson is archived (by `auto`,
/// with Undo in the ledger), except on the first pass after an update. Answers how many were archived.
pub(crate) async fn archive_pass(s: &Server) -> Result<usize, api::Failure> {
    let build = build_id();
    let now = now_ms();
    let due = api::db(s.clone(), move |db| {
        let first = first_pass_after_update(db, &build)?;
        let cfg = super::settings::read(db);
        if first || !cfg.auto_archive {
            return Ok(Vec::new());
        }
        Ok(unused(db, now)?)
    })
    .await?;
    let mut n = 0;
    for it in due {
        match super::adopt::retire_by(s, it["id"].as_str().unwrap_or(""), "unused", "auto").await {
            Ok(_) => n += 1,
            Err(e) => log_warn!("learn", "auto-archive of {} failed: {}", it["id"].as_str().unwrap_or(""), e.1),
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed() -> (tempfile::TempDir, crate::storage::Db) {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        (tmp, db)
    }

    fn adopted(db: &Connection, target: super::super::reflect::Target, cue: &str, decided: i64) -> String {
        let lesson = super::super::reflect::Lesson { cue: cue.into(), lesson: "Take the lock.".into(), evidence: "e".into(), confidence: "high".into(), target };
        let id = items::insert(db, &items::NewItem {
            project: "alpha", scope_kind: "project", scope_id: "alpha", lesson: &lesson, status: "adopted", lint: &[],
            source_session: "chat-1", source_turns: &[], cost_usd: None, now: decided,
        })
        .unwrap();
        db.execute("UPDATE learn_items SET decided_at=?2 WHERE id=?1", params![id, decided]).unwrap();
        id
    }

    #[test]
    fn only_the_newest_change_of_a_lesson_can_be_undone() {
        let (_tmp, db) = seed();
        let a = record(&db, "li-1", "alpha", "memory", "person", "saved", Value::Null, json!({"memory": "m-1"})).unwrap();
        let rows = list(&db, Some("alpha"), None, 10).unwrap();
        assert_eq!(rows[0]["canUndo"], true);
        assert_eq!(rows[0]["after"]["memory"], "m-1");
        assert_eq!(rows[0]["before"], Value::Null);
        let b = record(&db, "li-1", "alpha", "memory", "person", "removed", json!({"lesson": "x"}), Value::Null).unwrap();
        let rows = list(&db, Some("alpha"), None, 10).unwrap();
        assert_eq!((rows[0]["id"].as_i64(), rows[0]["canUndo"].as_bool()), (Some(b), Some(true)));
        assert_eq!((rows[1]["id"].as_i64(), rows[1]["canUndo"].as_bool()), (Some(a), Some(false)), "an older change waits for the newer one");
        db.execute("UPDATE learn_ledger SET undone_at=1 WHERE id=?1", [b]).unwrap();
        let rows = list(&db, Some("alpha"), None, 10).unwrap();
        assert_eq!(rows[0]["canUndo"], false, "undone once");
        assert_eq!(rows[1]["canUndo"], true, "then the one before it");
        assert!(list(&db, Some("beta"), None, 10).unwrap().is_empty());
    }

    #[test]
    fn unused_counts_thirty_days_from_adoption_or_tracking_and_skips_rules_and_locked() {
        let (_tmp, db) = seed();
        let now = 100 * DAY_MS;
        crate::basic::settings_store::put(&db, "learn_state", &json!({"trackedSince": 0})).unwrap();
        use super::super::reflect::Target;
        let old_mem = adopted(&db, Target::Memory, "a", 10 * DAY_MS);
        let read_mem = adopted(&db, Target::Memory, "b", 10 * DAY_MS);
        let new_mem = adopted(&db, Target::Memory, "c", 80 * DAY_MS);
        let rules = adopted(&db, Target::ProjectRules, "d", 10 * DAY_MS);
        let locked = adopted(&db, Target::Memory, "e", 10 * DAY_MS);
        items::set_locked(&db, &locked, true).unwrap();
        let in_force = json!({"items": [read_mem], "inPlay": [read_mem]}).to_string();
        db.execute(
            "INSERT INTO run_outcomes(session_id,project,provider_id,turn_id,origin,started_at,ended_at,grade,end_kind,corrected,in_force_json)
             VALUES('s','alpha','claude','t','ws',?1,?1,'clean','done',0,?2)",
            params![90 * DAY_MS, in_force],
        )
        .unwrap();
        let ids: Vec<String> = unused(&db, now).unwrap().iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect();
        assert_eq!(ids, vec![old_mem.clone()]);
        assert!(!ids.contains(&new_mem) && !ids.contains(&rules) && !ids.contains(&locked));
        // A ledger that began 20 days ago has not watched long enough to call anything unused.
        crate::basic::settings_store::put(&db, "learn_state", &json!({"trackedSince": 80 * DAY_MS})).unwrap();
        assert!(unused(&db, now).unwrap().is_empty());
    }

    #[test]
    fn the_first_pass_after_an_update_is_told_so_once() {
        let (_tmp, db) = seed();
        assert!(first_pass_after_update(&db, "0.1.0+1").unwrap());
        assert!(!first_pass_after_update(&db, "0.1.0+1").unwrap());
        assert!(first_pass_after_update(&db, "0.1.0+2").unwrap(), "a new binary of the same version counts");
        assert_eq!(tracked_since(&db, 5).unwrap(), 5);
        assert_eq!(tracked_since(&db, 9).unwrap(), 5, "set once");
        assert!(crate::basic::settings_store::get(&db, "learn_state").unwrap().unwrap()["build"] == "0.1.0+2", "both kept in one row");
    }
}
