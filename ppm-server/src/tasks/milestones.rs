//! Times a task carries: its due time (`dueAt`) and up to ten milestones, each a wall-clock moment in a time zone.
//!
//! Each future time gets one one-off session schedule bound to the task, which wakes the chat working on it (else the
//! project's manager chat) at that moment: `schedules::task_milestones` creates it from these rows. A promise such as
//! "the card comes at 19:00" then has something behind it. Rows live in `task_milestones` (`kind` `due` or
//! `milestone`); a task write replaces the list, keeping a row (and its schedule) whose label and time did not change.
//!
//! `warnings` names every time in the next 24 hours that no enabled schedule wakes a chat for in the hour before it:
//! the time was never scheduled (the chat had no room), its schedule was deleted or paused, or no chat can take one.
use crate::schedules::{edit, task_reminder, view};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub(crate) const MAX_MILESTONES: usize = 10;
const LABEL_MAX: usize = 80;
/// How far ahead a time without a wake-up is warned about.
pub(crate) const WARN_AHEAD_MS: i64 = 24 * 3_600_000;
/// A schedule firing this long before a time (or at it) counts as waking a chat for it.
pub(crate) const WAKE_LEAD_MS: i64 = 3_600_000;
pub(crate) const DUE_LABEL: &str = "Due";

/// One time as stored and as the task JSON carries it (`atMs` derived from `at` in `timezone`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Moment {
    pub label: String,
    pub at: String,
    pub timezone: String,
    pub at_ms: i64,
}

impl Moment {
    fn to_json(&self, due: bool) -> Value {
        if due {
            json!({"at":self.at,"timezone":self.timezone,"atMs":self.at_ms})
        } else {
            json!({"label":self.label,"at":self.at,"timezone":self.timezone,"atMs":self.at_ms})
        }
    }
    fn same(&self, other: &Moment) -> bool {
        self.label == other.label && self.at == other.at && self.timezone == other.timezone
    }
}

/// `at` + `timezone` checked: `at` is `YYYY-MM-DDTHH:MM`, the zone an IANA zone, and the moment exists on its clock.
fn moment(label: &str, at: &Value, zone: &Value, what: &str) -> Result<Moment, String> {
    let zone_name = edit::canonical_zone(Some(zone)).ok_or_else(|| format!("{what}: timezone must be an IANA time zone such as Europe/London"))?;
    let parts = task_reminder::parse_moment(at).ok_or_else(|| format!("{what}: at must be a date and time like 2026-12-12T19:00"))?;
    let tz = jiff::tz::TimeZone::get(&zone_name).map_err(|e| format!("{what}: {e}"))?;
    let epoch = task_reminder::moment_to_epoch(parts, &tz).ok_or_else(|| format!("{what}: that time does not exist in {zone_name}"))?;
    let at_text = at.as_str().unwrap_or("").trim().to_owned();
    if task_reminder::moment_text(epoch, &tz) != at_text {
        return Err(format!("{what}: that time does not exist in {zone_name}"));
    }
    Ok(Moment { label: label.to_owned(), at: at_text, timezone: zone_name, at_ms: epoch.timestamp_millis() })
}

/// A `dueAt` body value: `null`, or `{ at, timezone }`; answers the canonical JSON (with `atMs`).
pub(crate) fn normalize_due(v: &Value) -> Result<Value, String> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    if !v.is_object() {
        return Err("dueAt must be { at, timezone } or null".into());
    }
    Ok(moment(DUE_LABEL, &v["at"], &v["timezone"], "dueAt")?.to_json(true))
}

/// The local date of a canonical `dueAt` (`2026-12-12`), which a due time also sets as the task's due date.
pub(crate) fn due_date_of(due: &Value) -> Option<String> {
    due["at"].as_str().and_then(|a| a.get(..10)).map(str::to_owned)
}

/// A `milestones` body value: a list of `{ label, at, timezone }`, at most ten; answers it canonical and sorted.
pub(crate) fn normalize_milestones(v: &Value) -> Result<Value, String> {
    let items = if v.is_null() { &[][..] } else { v.as_array().map(Vec::as_slice).ok_or("milestones must be a list")? };
    if items.len() > MAX_MILESTONES {
        return Err(format!("A task holds at most {MAX_MILESTONES} milestones"));
    }
    let mut out: Vec<Moment> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let what = format!("milestone {}", i + 1);
        let label = item["label"].as_str().map(str::trim).unwrap_or("");
        if label.is_empty() || label.encode_utf16().count() > LABEL_MAX {
            return Err(format!("{what}: label must be 1 to {LABEL_MAX} characters"));
        }
        let m = moment(label, &item["at"], &item["timezone"], &what)?;
        if !out.iter().any(|o| o.same(&m)) {
            out.push(m);
        }
    }
    out.sort_by(|a, b| a.at_ms.cmp(&b.at_ms).then_with(|| a.label.cmp(&b.label)));
    Ok(Value::Array(out.iter().map(|m| m.to_json(false)).collect()))
}

/// A `dueAt` or `milestones` value with what the server adds (`id`, `atMs`, `scheduleId`) dropped: what a write is
/// compared by, so writing the same times again changes nothing and records no history.
pub(crate) fn comparable(v: &Value, due: bool) -> Value {
    if due {
        return if v.is_object() { json!({"at":v["at"],"timezone":v["timezone"]}) } else { Value::Null };
    }
    let rows = v.as_array().map(Vec::as_slice).unwrap_or(&[]);
    Value::Array(rows.iter().map(|m| json!({"label":m["label"],"at":m["at"],"timezone":m["timezone"]})).collect())
}

fn moments_of(v: &Value, due: bool) -> Vec<Moment> {
    let rows: Vec<&Value> = if due { if v.is_null() { vec![] } else { vec![v] } } else { v.as_array().map(|a| a.iter().collect()).unwrap_or_default() };
    rows.into_iter()
        .filter_map(|m| {
            // Undo writes back the stored JSON, which already holds `atMs`; anything else is worked out again.
            let label = if due { DUE_LABEL.to_owned() } else { m["label"].as_str()?.to_owned() };
            let at_ms = m["atMs"].as_i64().or_else(|| moment(&label, &m["at"], &m["timezone"], "").ok().map(|x| x.at_ms))?;
            Some(Moment { label, at: m["at"].as_str()?.to_owned(), timezone: m["timezone"].as_str()?.to_owned(), at_ms })
        })
        .collect()
}

/// Writes the task's `dueAt` (`due = true`) or its milestones: rows that did not change keep their id and schedule,
/// the rest are replaced. A replaced row's schedule is removed by the reconciler (`schedules.milestone_id`).
pub(crate) fn write(db: &Connection, task_id: &str, v: &Value, due: bool, now: i64) -> rusqlite::Result<()> {
    let kind = if due { "due" } else { "milestone" };
    let wanted = moments_of(v, due);
    let existing: Vec<(String, Moment)> = db
        .prepare("SELECT id,label,at_local,timezone,at_ms FROM task_milestones WHERE task_id=?1 AND kind=?2")?
        .query_map(params![task_id, kind], |r| {
            Ok((r.get(0)?, Moment { label: r.get(1)?, at: r.get(2)?, timezone: r.get(3)?, at_ms: r.get(4)? }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (id, m) in &existing {
        if !wanted.iter().any(|w| w.same(m)) {
            db.execute("DELETE FROM task_milestones WHERE id=?", [id])?;
        }
    }
    for w in &wanted {
        if !existing.iter().any(|(_, m)| m.same(w)) {
            db.execute(
                "INSERT INTO task_milestones(id,task_id,kind,label,at_local,timezone,at_ms,created_at) VALUES(?,?,?,?,?,?,?,?)",
                params![uuid::Uuid::new_v4().to_string(), task_id, kind, w.label, w.at, w.timezone, w.at_ms, now],
            )?;
        }
    }
    Ok(())
}

/// The zone a tool call's times are read in when it names none: the PPM host's own.
fn host_zone() -> String {
    jiff::tz::TimeZone::system().iana_name().unwrap_or("UTC").to_owned()
}

/// `ppm_task_create`/`ppm_task_update`'s `due_at`, `timezone` and `milestones` as task body fields (`dueAt`,
/// `milestones`); left to the body check to refuse a bad time.
pub(crate) fn mcp_body_fields(a: &serde_json::Map<String, Value>) -> Vec<(String, Value)> {
    let zone = a.get("timezone").and_then(Value::as_str).filter(|z| !z.trim().is_empty()).map(str::to_owned).unwrap_or_else(host_zone);
    let mut out = Vec::new();
    if let Some(at) = a.get("due_at") {
        out.push(("dueAt".to_owned(), if at.is_null() { Value::Null } else { json!({"at":at,"timezone":zone}) }));
    }
    if let Some(list) = a.get("milestones") {
        let list = match list.as_array() {
            Some(items) => Value::Array(
                items
                    .iter()
                    .map(|m| {
                        let mut m = m.clone();
                        if m.is_object() && m["timezone"].as_str().is_none_or(|z| z.trim().is_empty()) {
                            m["timezone"] = json!(zone);
                        }
                        m
                    })
                    .collect(),
            ),
            None => list.clone(),
        };
        out.push(("milestones".to_owned(), list));
    }
    out
}

fn fire_ms(next_fire_at: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(next_fire_at).ok().map(|d| d.timestamp_millis())
}

/// Every chat id a schedule that wakes the task may name: the working chat's and the manager chat's, with aliases.
fn waking_chats(db: &Connection, working: Option<&str>, project_key: &str) -> rusqlite::Result<Vec<String>> {
    let manager: Option<String> = db.query_row("SELECT session_id FROM manager_chats WHERE project_key=?", [project_key], |r| r.get(0)).optional()?;
    let mut ids = Vec::new();
    for chat in working.into_iter().map(str::to_owned).chain(manager) {
        ids.extend(view::chat_ids(db, &chat)?);
    }
    Ok(ids)
}

/// The times in `(now, now + 24 h]` of an open task that no enabled schedule wakes a chat for in the hour before.
pub(crate) fn warnings(db: &Connection, task_id: &str, now: i64) -> rusqlite::Result<Vec<Value>> {
    let task: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT t.project_key,t.working_session_id FROM tasks t JOIN task_statuses s ON s.id=t.status_id
             WHERE t.id=? AND t.deleted_at IS NULL AND s.base_group<>'closed'",
            [task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((project_key, working)) = task else { return Ok(vec![]) };
    let soon: Vec<Moment> = db
        .prepare("SELECT label,at_local,timezone,at_ms FROM task_milestones WHERE task_id=?1 AND at_ms>?2 AND at_ms<=?3 ORDER BY at_ms")?
        .query_map(params![task_id, now, now + WARN_AHEAD_MS], |r| {
            Ok(Moment { label: r.get(0)?, at: r.get(1)?, timezone: r.get(2)?, at_ms: r.get(3)? })
        })?
        .collect::<rusqlite::Result<_>>()?;
    if soon.is_empty() {
        return Ok(vec![]);
    }
    let chats = waking_chats(db, working.as_deref(), &project_key)?;
    let mut fires: Vec<i64> = Vec::new();
    let mut stmt = db.prepare(
        "SELECT next_fire_at,task_id,target_session_id FROM schedules
         WHERE enabled=1 AND paused_reason IS NULL AND next_fire_at IS NOT NULL AND (task_id=?1 OR target_session_id IS NOT NULL)",
    )?;
    let rows = stmt.query_map([task_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?)))?;
    for row in rows {
        let (next, bound, target) = row?;
        let wakes = bound.as_deref() == Some(task_id) || target.is_some_and(|t| chats.contains(&t));
        if let (true, Some(ms)) = (wakes, fire_ms(&next)) {
            fires.push(ms);
        }
    }
    Ok(soon
        .into_iter()
        .filter(|m| !fires.iter().any(|f| *f <= m.at_ms && *f >= m.at_ms - WAKE_LEAD_MS))
        .map(|m| {
            let time = m.at.get(11..).unwrap_or(&m.at);
            let message = format!("Nothing wakes a chat before \"{}\" at {time} ({}, {}): no schedule fires in the hour before it.", m.label, m.timezone, &m.at[..10.min(m.at.len())]);
            json!({"label":m.label,"at":m.at,"timezone":m.timezone,"atMs":m.at_ms,"message":message})
        })
        .collect())
}

/// One line per unwoken time of the project's open tasks, for the manager's PPM Tasks news.
pub(crate) fn project_warning_lines(db: &Connection, project_key: &str, project_name: &str, now: i64) -> rusqlite::Result<Vec<String>> {
    let tasks: Vec<(String, i64, String)> = db
        .prepare(
            "SELECT DISTINCT t.id,t.number,t.title FROM tasks t JOIN task_milestones m ON m.task_id=t.id
             WHERE t.project_key=?1 AND t.deleted_at IS NULL AND m.at_ms>?2 AND m.at_ms<=?3 ORDER BY t.number",
        )?
        .query_map(params![project_key, now, now + WARN_AHEAD_MS], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut lines = Vec::new();
    for (id, number, title) in tasks {
        for w in warnings(db, &id, now)? {
            let at = w["at"].as_str().unwrap_or("");
            lines.push(format!(
                "- WARNING {project_name}/{number} \"{title}\": nothing will wake a chat before \"{}\" at {} {} ({}). Create a session schedule with session_schedule_create (task {project_name}/{number}) for that time, or tell the user.",
                w["label"].as_str().unwrap_or(""),
                at.get(11..).unwrap_or(at),
                w["timezone"].as_str().unwrap_or(""),
                at.get(..10).unwrap_or(at),
            ));
        }
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_due_time_is_checked_and_made_canonical() {
        let due = normalize_due(&json!({"at":"2026-12-12T19:00","timezone":"europe/london"})).unwrap();
        assert_eq!(due["timezone"], "Europe/London");
        assert_eq!(due["atMs"], json!(1_797_102_000_000i64), "19:00 GMT on 12/12/2026");
        assert_eq!(due_date_of(&due).as_deref(), Some("2026-12-12"));
        assert_eq!(normalize_due(&Value::Null).unwrap(), Value::Null);
        assert!(normalize_due(&json!({"at":"2026-12-12 19:00","timezone":"Europe/London"})).is_err());
        assert!(normalize_due(&json!({"at":"2026-12-12T19:00","timezone":"Mars/Base"})).is_err());
        assert!(normalize_due(&json!("2026-12-12T19:00")).is_err());
        assert!(normalize_due(&json!({"at":"2026-03-29T01:30","timezone":"Europe/London"})).is_err(), "a time the clock skips");
    }

    #[test]
    fn milestones_are_checked_sorted_and_deduplicated() {
        let list = normalize_milestones(&json!([
            {"label":"F2 fence","at":"2026-12-12T19:05","timezone":"Europe/London"},
            {"label":"F0b","at":"2026-12-12T19:00","timezone":"Europe/London"},
            {"label":"F0b","at":"2026-12-12T19:00","timezone":"Europe/London"},
        ]))
        .unwrap();
        let labels: Vec<&str> = list.as_array().unwrap().iter().map(|m| m["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["F0b", "F2 fence"]);
        assert!(normalize_milestones(&json!([{"label":"","at":"2026-12-12T19:00","timezone":"UTC"}])).is_err());
        assert!(normalize_milestones(&json!([{"label":"x".repeat(81),"at":"2026-12-12T19:00","timezone":"UTC"}])).is_err());
        let eleven: Vec<Value> = (0..11).map(|i| json!({"label":format!("m{i}"),"at":"2026-12-12T19:00","timezone":"UTC"})).collect();
        assert!(normalize_milestones(&Value::Array(eleven)).is_err());
        assert_eq!(normalize_milestones(&Value::Null).unwrap(), json!([]));
    }

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute_batch(include_str!("../schedules/schema.sql")).unwrap();
        db.execute_batch(
            "ALTER TABLE schedules ADD COLUMN milestone_id TEXT;
             CREATE TABLE codex_sessions(id TEXT PRIMARY KEY, thread_id TEXT);
             INSERT INTO task_statuses(id,project_key,name,base_group) VALUES('open','/p','To do','not_started'),('done','/p','Done','closed');
             INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,working_session_id,created_at,updated_at)
               VALUES('t1','/p',7,'DR window','open','now','must','work',0,0);
             INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES('/p','/p','mgr','claude','user',0);",
        )
        .unwrap();
        db
    }

    #[test]
    fn a_write_keeps_unchanged_rows_and_replaces_the_rest() {
        let db = scratch();
        let list = normalize_milestones(&json!([
            {"label":"F0b","at":"2026-12-12T19:00","timezone":"UTC"},
            {"label":"F2","at":"2026-12-12T19:05","timezone":"UTC"},
        ]))
        .unwrap();
        write(&db, "t1", &list, false, 1).unwrap();
        let id_f0b: String = db.query_row("SELECT id FROM task_milestones WHERE label='F0b'", [], |r| r.get(0)).unwrap();
        let moved = normalize_milestones(&json!([
            {"label":"F0b","at":"2026-12-12T19:00","timezone":"UTC"},
            {"label":"F2","at":"2026-12-12T19:30","timezone":"UTC"},
        ]))
        .unwrap();
        write(&db, "t1", &moved, false, 2).unwrap();
        let still: String = db.query_row("SELECT id FROM task_milestones WHERE label='F0b'", [], |r| r.get(0)).unwrap();
        assert_eq!(still, id_f0b, "an unchanged milestone keeps its row");
        let f2: String = db.query_row("SELECT at_local FROM task_milestones WHERE label='F2'", [], |r| r.get(0)).unwrap();
        assert_eq!(f2, "2026-12-12T19:30");
        write(&db, "t1", &normalize_due(&json!({"at":"2026-12-12T20:00","timezone":"UTC"})).unwrap(), true, 3).unwrap();
        write(&db, "t1", &json!([]), false, 4).unwrap();
        let kinds: Vec<String> = db.prepare("SELECT kind FROM task_milestones").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(kinds, ["due"], "clearing the milestones leaves the due time");
        write(&db, "t1", &Value::Null, true, 5).unwrap();
        assert_eq!(db.query_row("SELECT count(*) FROM task_milestones", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn a_time_with_no_schedule_in_the_hour_before_it_is_warned_about() {
        let db = scratch();
        let at = 1_797_102_000_000i64; // 19:00 GMT, 12/12/2026
        let now = at - 100 * 60_000; // 17:20
        db.execute(
            "INSERT INTO task_milestones(id,task_id,kind,label,at_local,timezone,at_ms,created_at) VALUES('m1','t1','milestone','F0b','2026-12-12T19:00','Europe/London',?,0)",
            [at],
        )
        .unwrap();
        let w = warnings(&db, "t1", now).unwrap();
        assert_eq!(w.len(), 1, "nothing scheduled: warned");
        assert!(w[0]["message"].as_str().unwrap().contains("\"F0b\" at 19:00"), "{}", w[0]["message"]);
        let lines = project_warning_lines(&db, "/p", "nxsys", now).unwrap();
        assert!(lines[0].contains("nxsys/7") && lines[0].contains("session_schedule_create"), "{}", lines[0]);

        let add = |target: &str, task: Option<&str>, fire: &str, enabled: i64| {
            db.execute(
                "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,target_session_id,task_id,next_fire_at,enabled) VALUES('s','0 0 1 1 *','claude','/p','p','session',?,?,?,?)",
                params![target, task, fire, enabled],
            )
            .unwrap();
        };
        add("other", None, "2026-12-12T18:55:00.000Z", 1);
        assert_eq!(warnings(&db, "t1", now).unwrap().len(), 1, "a schedule for an unrelated chat does not count");
        add("mgr", None, "2026-12-12T17:30:00.000Z", 1);
        assert_eq!(warnings(&db, "t1", now).unwrap().len(), 1, "a wake-up long before the time does not count");
        add("mgr", None, "2026-12-12T18:50:00.000Z", 0);
        assert_eq!(warnings(&db, "t1", now).unwrap().len(), 1, "a disabled schedule does not count");
        add("mgr", None, "2026-12-12T18:50:00.000Z", 1);
        assert!(warnings(&db, "t1", now).unwrap().is_empty(), "the manager is woken ten minutes before");
        db.execute("DELETE FROM schedules", []).unwrap();
        add("x", Some("t1"), "2026-12-12T19:00:00.000Z", 1);
        assert!(warnings(&db, "t1", now).unwrap().is_empty(), "a schedule bound to the task at the time counts");
        db.execute("DELETE FROM schedules", []).unwrap();
        assert!(warnings(&db, "t1", at - WARN_AHEAD_MS - 60_000).unwrap().is_empty(), "more than a day ahead: not yet");
        db.execute("UPDATE tasks SET status_id='done' WHERE id='t1'", []).unwrap();
        assert!(warnings(&db, "t1", now).unwrap().is_empty(), "a closed task warns about nothing");
    }
}
