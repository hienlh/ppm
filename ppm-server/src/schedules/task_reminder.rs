//! Task reminders: session schedules a task owns through `schedules.task_id`. The task page makes
//! them (`POST /api/tasks/:id/reminders`, `task-reminders.service.ts`), the AI's schedule tool links
//! one with its `task` argument (`task-reminder-link.ts`), and closing or deleting the task deletes
//! them (`task-reminder-cleanup.ts`).
use super::{answer, announce, fail, refused, session, session_failure, store, view, Out, Reply};
use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, Request, State},
    http::StatusCode,
    middleware::Next,
    response::Response,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

const NOTE_MAX: usize = 500;
/// 364 days: the cron has no year, so anything later would fire early.
const MAX_AHEAD_MS: i64 = 364 * 24 * 60 * 60_000;

struct Task {
    id: String,
    number: i64,
    title: String,
    project_key: String,
    working_session_id: Option<String>,
    deleted: bool,
    closed: bool,
    enabled: bool,
}

fn get_task(db: &Connection, id: &str) -> rusqlite::Result<Option<Task>> {
    db.query_row(
        "SELECT t.id,t.number,t.title,t.project_key,t.working_session_id,t.deleted_at IS NOT NULL,s.base_group='closed',coalesce(p.enabled,0)
         FROM tasks t JOIN task_statuses s ON s.id=t.status_id LEFT JOIN task_projects p ON p.project_key=t.project_key WHERE t.id=?",
        [id],
        |r| {
            Ok(Task {
                id: r.get(0)?,
                number: r.get(1)?,
                title: r.get(2)?,
                project_key: r.get(3)?,
                working_session_id: r.get(4)?,
                deleted: r.get(5)?,
                closed: r.get(6)?,
                enabled: r.get(7)?,
            })
        },
    )
    .optional()
}

/// `taskProjectName`: the registered project the task store key belongs to, else its folder's name.
pub(crate) fn project_name(db: &Connection, key: &str) -> String {
    let path: String = db
        .query_row("SELECT project_path FROM task_projects WHERE project_key=?", [key], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
        .unwrap_or_else(|| key.to_owned());
    let wanted = view::folder_key(&path);
    let named: Option<String> = db
        .prepare("SELECT name,path FROM projects")
        .and_then(|mut st| st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>())
        .ok()
        .and_then(|rows| rows.into_iter().find(|(_, p)| view::folder_key(p) == wanted).map(|(n, _)| n));
    named.unwrap_or_else(|| std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
}

/// `parseTaskRef`: `ppm/12`, `#12` or `12`.
fn parse_ref(input: &str) -> Option<(Option<&str>, i64)> {
    let text = input.trim();
    let (project, rest) = match text.rfind('/') {
        Some(i) => (Some(&text[..i]), &text[i + 1..]),
        None => (None, text),
    };
    if let Some(p) = project {
        if !(1..=100).contains(&p.len()) || !p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')) {
            return None;
        }
    }
    let digits = rest.strip_prefix('#').unwrap_or(rest);
    if !(1..=9).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number: i64 = digits.parse().ok()?;
    (number >= 1).then_some((project, number))
}

/// `resolveLinkableTask`: the open task of the chat's own project that `reference` names, as its id.
pub fn resolve_linkable(db: &Connection, reference: &Value, target_project_path: &str) -> rusqlite::Result<Result<String, String>> {
    let Some(text) = reference.as_str().map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(Err("task must be a task reference such as ppm/12".into()));
    };
    let key = view::folder_key(target_project_path);
    let gone = || Err(format!("No task {text} in this chat's project"));
    let id = match parse_ref(text) {
        Some((project, number)) => {
            let keys: Vec<String> = db
                .prepare("SELECT project_key FROM tasks WHERE number=?")?
                .query_map([number], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let Some(raw) = keys.into_iter().find(|k| view::folder_key(k) == key) else { return Ok(gone()) };
            if project.is_some_and(|p| project_name(db, &raw).to_lowercase() != p.to_lowercase()) {
                return Ok(gone());
            }
            let id: Option<String> = db.query_row("SELECT id FROM tasks WHERE project_key=? AND number=?", rusqlite::params![raw, number], |r| r.get(0)).optional()?;
            let Some(id) = id else { return Ok(gone()) };
            id
        }
        None => text.to_owned(),
    };
    let Some(task) = get_task(db, &id)?.filter(|t| !t.deleted && view::folder_key(&t.project_key) == key) else { return Ok(gone()) };
    if task.closed {
        return Ok(Err(format!("Task {text} is closed: it needs no reminder")));
    }
    Ok(Ok(task.id))
}

/// `taskLinkOf`: the task a reminder belongs to, for the Schedules window; null when it has none or the task is gone.
pub fn link_of(db: &Connection, task_id: Option<&str>) -> Value {
    let Some(task) = task_id.and_then(|id| get_task(db, id).ok().flatten()) else { return Value::Null };
    let project = project_name(db, &task.project_key);
    json!({"id":task.id,"ref":format!("{project}/{}", task.number),"title":task.title,"project":project,"closed":task.closed||task.deleted})
}

/// Deletes the reminders of every task that is closed, deleted or gone; the ids of the schedules removed.
pub fn drop_finished(db: &Connection) -> rusqlite::Result<Vec<i64>> {
    const FINISHED: &str = "FROM schedules WHERE task_id IS NOT NULL AND NOT EXISTS (
           SELECT 1 FROM tasks t JOIN task_statuses s ON s.id=t.status_id WHERE t.id=schedules.task_id AND t.deleted_at IS NULL AND s.base_group<>'closed')";
    // Asked by a read first: a DELETE takes the database's write lock even when it deletes nothing, and this runs after
    // every task write and schedule change.
    if !crate::storage::write_guard::any_row(db, &format!("SELECT 1 {FINISHED}"))? {
        return Ok(Vec::new());
    }
    db.prepare(&format!("DELETE {FINISHED} RETURNING id"))?.query_map([], |r| r.get::<_, i64>(0))?.collect()
}

/// Runs the cleanup and tells open windows when anything went.
pub async fn sweep(s: &Server) {
    match api::db(s.clone(), |db| Ok(drop_finished(db)?)).await {
        Ok(gone) if !gone.is_empty() => {
            plog!(Info, "scheduler", "", "deleted {} reminder(s) of finished task(s)", gone.len());
            announce(s);
            s.schedules.rearm();
        }
        Ok(_) => {}
        Err(e) => plog!(Warn, "scheduler", "", "could not delete reminders of finished tasks: {}", e.1),
    }
}

/// After any write to a task, a reminder of one that is now finished goes with it.
pub async fn after_task_write(State(s): State<Server>, req: Request, next: Next) -> Response {
    let hit = req.method() != axum::http::Method::GET && req.uri().path().starts_with("/api/tasks");
    let response = next.run(req).await;
    if hit && response.status().is_success() {
        sweep(&s).await;
    }
    response
}

/// `parseLocalMoment`: `2026-11-17T18:30` as its parts.
pub(crate) fn parse_moment(v: &Value) -> Option<(i32, u32, u32, u32, u32)> {
    let text = v.as_str()?.trim();
    let b = text.as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r.clone()).filter(|d| d.iter().all(u8::is_ascii_digit)).and_then(|_| text[r].parse::<u32>().ok());
    if b.len() != 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    let (year, month, day, hour, minute) = (digits(0..4)? as i32, digits(5..7)?, digits(8..10)?, digits(11..13)?, digits(14..16)?);
    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || day < 1 {
        return None;
    }
    chrono::NaiveDate::from_ymd_opt(year, month, day)?;
    Some((year, month, day, hour, minute))
}

/// `localMomentText`: `2026-11-17T18:30` as the clock in `zone` reads `at`.
pub(crate) fn moment_text(at: chrono::DateTime<chrono::Utc>, zone: &jiff::tz::TimeZone) -> String {
    let local = jiff::Timestamp::from_second(at.timestamp()).map(|t| t.to_zoned(zone.clone()).datetime());
    match local {
        Ok(d) => format!("{:04}-{:02}-{:02}T{:02}:{:02}", d.year(), d.month(), d.day(), d.hour(), d.minute()),
        Err(_) => String::new(),
    }
}

/// `localMomentToEpoch`: two passes of "what does the zone read at my guess".
pub(crate) fn moment_to_epoch(m: (i32, u32, u32, u32, u32), zone: &jiff::tz::TimeZone) -> Option<chrono::DateTime<chrono::Utc>> {
    let wall = |(y, mo, d, h, mi): (i32, u32, u32, u32, u32)| chrono::NaiveDate::from_ymd_opt(y, mo, d).and_then(|d| d.and_hms_opt(h, mi, 0)).map(|t| t.and_utc().timestamp());
    let target = wall(m)?;
    let mut guess = target;
    for _ in 0..2 {
        let read = moment_text(chrono::DateTime::from_timestamp(guess, 0)?, zone);
        let read = parse_moment(&Value::String(read))?;
        guess += target - wall(read)?;
    }
    chrono::DateTime::from_timestamp(guess, 0)
}

fn name_of(task: &Task, project: &str) -> String {
    let name = format!("Remind: {project}/{} {}", task.number, task.title);
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.len() > 100 {
        format!("{}…", String::from_utf16_lossy(&units[..99]))
    } else {
        name
    }
}

fn prompt_of(task: &Task, project: &str, note: Option<&str>) -> String {
    let reference = format!("{project}/{}", task.number);
    let mut lines = vec![format!("Reminder for task {reference} \"{}\", set on the task page.", task.title)];
    if let Some(note) = note {
        lines.push(format!("Note: {note}"));
    }
    lines.push(format!("Look at where {reference} stands now (ppm_task_get) and tell the user what needs doing."));
    lines.join("\n")
}

/// `POST /api/tasks/:id/reminders`: `{ at: "2026-11-17T18:30", timezone: "Europe/London", note? }`.
pub async fn create(State(s): State<Server>, Path(id): Path<String>, bytes: Bytes) -> Reply {
    let live = s.schedules.live();
    let home = s.home.clone();
    let out = api::db(s.clone(), move |db| {
        let task = match get_task(db, &id)?.filter(|t| !t.deleted) {
            None => return Ok(code_fail(StatusCode::NOT_FOUND, "not_found", "Task not found")),
            Some(t) if !t.enabled => return Ok(code_fail(StatusCode::NOT_FOUND, "tasks_off", "Tasks are switched off for this project")),
            Some(t) => t,
        };
        let body = match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(o)) => o,
            _ => return Ok(fail(StatusCode::BAD_REQUEST, "The body must be a JSON object")),
        };
        let edit = |problems: Vec<String>| refused(super::edit::EditError { problems, status: 400 });
        if task.closed {
            return Ok(edit(vec!["This task is closed: it needs no reminder".into()]));
        }
        let mut problems: Vec<String> = Vec::new();
        let zone_problem = super::edit::zone_problem(body.get("timezone"));
        let zone_text = body.get("timezone").and_then(Value::as_str).filter(|z| !z.is_empty());
        if zone_problem.is_some() || zone_text.is_none() {
            problems.push(zone_problem.unwrap_or_else(|| "timezone is required".into()));
        }
        let at = parse_moment(body.get("at").unwrap_or(&Value::Null));
        if at.is_none() {
            problems.push("at must be a date and time like 2026-11-17T18:30".into());
        }
        let note = match body.get("note") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(n)) if super::definition::len16(n) <= NOTE_MAX => n.clone(),
            Some(_) => {
                problems.push(format!("note must be text of at most {NOTE_MAX} characters"));
                String::new()
            }
        };
        let (Some(at), Some(zone_text), true) = (at, zone_text, problems.is_empty()) else { return Ok(edit(problems)) };
        let zone_text = super::edit::canonical_zone(body.get("timezone")).unwrap_or_else(|| zone_text.to_owned());
        let zone_text = zone_text.as_str();
        let zone = jiff::tz::TimeZone::get(zone_text).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let cron = format!("{} {} {} {} *", at.4, at.3, at.2, at.1);
        let now = chrono::Utc::now();
        let Some(asked) = moment_to_epoch(at, &zone) else { return Ok(edit(vec!["That time does not exist on the clock of that time zone".into()])) };
        if asked <= now {
            return Ok(edit(vec!["That time has already passed".into()]));
        }
        if (asked - now).num_milliseconds() > MAX_AHEAD_MS {
            return Ok(edit(vec!["A reminder can be set at most a year ahead".into()]));
        }
        let next = super::cron::next_fire_at(&cron, Some(zone_text), now).ok().flatten().and_then(|n| chrono::DateTime::parse_from_rfc3339(&n).ok()).map(|d| d.with_timezone(&chrono::Utc));
        if next.map(|n| moment_text(n, &zone)) != Some(moment_text(asked, &zone)) {
            return Ok(edit(vec!["That time does not exist on the clock of that time zone".into()]));
        }
        let manager: Option<String> = db.query_row("SELECT session_id FROM manager_chats WHERE project_key=?", [&task.project_key], |r| r.get(0)).optional()?;
        let Some(target) = manager.clone().or(task.working_session_id.clone()) else {
            return Ok(edit(vec!["This project has no manager chat and nobody is working on the task, so there is no chat to remind".into()]));
        };
        let project = project_name(db, &task.project_key);
        let note = note.trim();
        let mut new = serde_json::Map::new();
        new.insert("target_session_id".into(), json!(target));
        new.insert("cron_expr".into(), json!(cron));
        new.insert("timezone".into(), json!(zone_text));
        new.insert("recurring".into(), json!(false));
        new.insert("name".into(), json!(name_of(&task, &project)));
        new.insert("prompt".into(), json!(prompt_of(&task, &project, Some(note).filter(|n| !n.is_empty()))));
        new.insert("task_id".into(), json!(task.id));
        Ok(match session::create(db, &new) {
            Ok(id) => {
                let row = store::get(db, id)?.unwrap();
                answer(StatusCode::CREATED, api::ok(view::overviews(db, &home, &live, vec![row])?.remove(0)).0)
            }
            Err(session::Error::Refused { code: "limit", .. }) => {
                let chat = if manager.as_deref() == Some(target.as_str()) { "The manager chat" } else { "The chat working on this task" };
                session_failure(session::Error::Refused { code: "limit", message: format!("{chat} already has {} schedules, the most a chat can hold. Delete one, then try again.", session::MAX_PER_CHAT) })
            }
            Err(e) => session_failure(e),
        })
    })
    .await?;
    if out.0.is_success() {
        announce(&s);
        s.schedules.rearm();
    }
    Ok(out)
}

fn code_fail(status: StatusCode, code: &str, message: &str) -> Out {
    (status, axum::Json(json!({"ok":false,"code":code,"error":message})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cleanup_that_finds_nothing_never_asks_for_the_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        let holder = Connection::open(dir.path().join("ppm-rs.db")).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (gone, waited) = crate::storage::busy_wait::with_limit(std::time::Duration::from_millis(200), || drop_finished(&db));
        holder.execute_batch("COMMIT").unwrap();
        assert_eq!(gone.unwrap(), Vec::<i64>::new());
        assert_eq!(waited, std::time::Duration::ZERO, "it did not wait for the lock");

        // A reminder whose task is gone is deleted, and named.
        db.execute(
            "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,task_id) VALUES('r','0 9 * * *','claude','/p','x','session','no-such-task')",
            [],
        )
        .unwrap();
        let id: i64 = db.query_row("SELECT id FROM schedules", [], |r| r.get(0)).unwrap();
        assert_eq!(drop_finished(&db).unwrap(), vec![id]);
        assert_eq!(drop_finished(&db).unwrap(), Vec::<i64>::new());
    }

    #[test]
    fn reads_task_references() {
        assert_eq!(parse_ref("ppm/12"), Some((Some("ppm"), 12)));
        assert_eq!(parse_ref(" #7 "), Some((None, 7)));
        assert_eq!(parse_ref("ppm/#7"), Some((Some("ppm"), 7)));
        assert_eq!(parse_ref("0"), None);
        assert_eq!(parse_ref("1234567890"), None);
        assert_eq!(parse_ref("a b/1"), None);
        assert_eq!(parse_ref("some-uuid-like-id"), None);
    }

    #[test]
    fn reads_moments_and_refuses_dates_that_do_not_exist() {
        assert_eq!(parse_moment(&json!("2026-11-17T18:30")), Some((2026, 11, 17, 18, 30)));
        assert_eq!(parse_moment(&json!("2026-02-30T10:00")), None);
        assert_eq!(parse_moment(&json!("2026-11-17 18:30")), None);
        assert_eq!(parse_moment(&json!(5)), None);
    }

    #[test]
    fn a_moment_in_a_zone_round_trips() {
        let zone = jiff::tz::TimeZone::get("Europe/London").unwrap();
        let at = moment_to_epoch((2026, 7, 1, 9, 15), &zone).unwrap();
        assert_eq!(moment_text(at, &zone), "2026-07-01T09:15");
        assert_eq!(at.to_rfc3339(), "2026-07-01T08:15:00+00:00");
    }
}
