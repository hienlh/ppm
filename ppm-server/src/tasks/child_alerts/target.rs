//! Whose a chat is, for the chat alerts: its project, whether that project's manager handed it work, and the open task
//! it works on. Read from the database each time, on the runner's tick — never from a lifecycle listener. Also whether
//! any other chat handed a chat work, for the delegated chat's context entry.
use super::{alerts::ChatTarget, findings::FindingTask};
use crate::{
    basic::sessions::{live_id, ALIASES_OF_P1},
    chat::remembered_approvals::project_key,
};
use rusqlite::{Connection, OptionalExtension};

/// How far up the chain of creators a chat is followed looking for its manager.
const MAX_ANCESTRY: usize = 32;

/// `sql` with `ALIASES` replaced by every id the chat `?1` went by.
fn aliased(sql: &str) -> String {
    sql.replace("ALIASES", ALIASES_OF_P1)
}

fn exists(db: &Connection, sql: &str, session: &str) -> bool {
    db.query_row(&aliased(sql), [session], |r| r.get(0)).unwrap_or(false)
}

fn is_assistant(db: &Connection, session: &str) -> bool {
    exists(db, "SELECT EXISTS(SELECT 1 FROM assistant_sessions WHERE id IN ALIASES)", session)
}

fn is_design(db: &Connection, session: &str) -> bool {
    exists(db, "SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id IN ALIASES)", session)
}

fn project_path_of(db: &Connection, session: &str) -> Option<String> {
    db.query_row(&aliased("SELECT p.path FROM chat_sessions s JOIN projects p ON p.name=s.project WHERE s.id IN ALIASES LIMIT 1"), [session], |r| r.get(0))
        .optional()
        .ok()
        .flatten()
}

fn title_of(db: &Connection, session: &str) -> Option<String> {
    let named: Option<String> = db
        .query_row(&aliased("SELECT title FROM session_titles WHERE session_id IN ALIASES ORDER BY session_id=?1 DESC LIMIT 1"), [session], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    named.filter(|t| !t.is_empty()).or_else(|| {
        db.query_row(&aliased("SELECT title FROM chat_sessions WHERE id IN ALIASES LIMIT 1"), [session], |r| r.get::<_, String>(0))
            .optional()
            .ok()
            .flatten()
            .filter(|t| !t.is_empty())
    })
}

/// The project's manager chat, by the id it goes by now.
fn manager_of(db: &Connection, key: &str) -> Option<String> {
    let id: Option<String> = db.query_row("SELECT session_id FROM manager_chats WHERE project_key=?1", [key], |r| r.get(0)).optional().ok().flatten();
    id.map(|id| live_id(db, &id))
}

/// The chat that created this one, by the id it goes by now.
fn parent_of(db: &Connection, session: &str) -> Option<String> {
    let parent: Option<String> =
        db.query_row(&aliased("SELECT parent FROM chat_spawns WHERE child IN ALIASES LIMIT 1"), [session], |r| r.get(0)).optional().ok().flatten();
    parent.map(|p| live_id(db, &p))
}

/// Whether `ancestor` created this chat, directly or through chats it created.
fn descends_from(db: &Connection, session: &str, ancestor: &str) -> bool {
    let mut at = session.to_owned();
    for _ in 0..MAX_ANCESTRY {
        match parent_of(db, &at) {
            Some(parent) if parent == ancestor => return true,
            Some(parent) => at = parent,
            None => return false,
        }
    }
    false
}

/// The newest open task of the project this chat works on (under any id it went by).
fn open_task_worked_by(db: &Connection, key: &str, session: &str) -> Option<FindingTask> {
    db.query_row(
        &aliased(
            "SELECT t.id, t.number, t.title, t.project_key FROM tasks t LEFT JOIN task_statuses s ON s.id = t.status_id
             WHERE t.project_key = ?2 AND t.deleted_at IS NULL AND t.working_session_id IN ALIASES
               AND (s.base_group IS NULL OR s.base_group <> 'closed')
             ORDER BY t.number DESC LIMIT 1",
        ),
        rusqlite::params![session, key],
        |r| Ok(FindingTask { id: r.get(0)?, number: r.get(1)?, title: r.get(2)?, project_key: r.get(3)? }),
    )
    .optional()
    .ok()
    .flatten()
}

fn project_name_for_path(db: &Connection, path: &str) -> String {
    let named: Option<String> = db.query_row("SELECT name FROM projects WHERE path=?1 ORDER BY sort_order LIMIT 1", [path], |r| r.get(0)).optional().ok().flatten();
    named.filter(|n| !n.is_empty()).unwrap_or_else(|| {
        std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| path.to_owned())
    })
}

/// Whether another chat handed this one work: it opened it, or the chat works on an open task. Never for a PPM
/// Assistant session, a Design chat or the project's manager chat.
pub(crate) fn works_for_another_chat(db: &Connection, raw: &str) -> bool {
    let session = live_id(db, raw);
    if is_assistant(db, &session) || is_design(db, &session) {
        return false;
    }
    let Some(path) = project_path_of(db, &session) else { return false };
    let key = project_key(&path);
    if manager_of(db, &key).as_deref() == Some(session.as_str()) {
        return false;
    }
    parent_of(db, &session).is_some() || open_task_worked_by(db, &key, &session).is_some()
}

/// The task of the project this chat works on that is In progress (`active`), as `ppm/371`.
fn active_task_ref(db: &Connection, key: &str, session: &str, project_name: &str) -> Option<String> {
    let number: Option<i64> = db
        .query_row(
            &aliased(
                "SELECT t.number FROM tasks t JOIN task_statuses s ON s.id = t.status_id
                 WHERE t.project_key = ?2 AND t.deleted_at IS NULL AND t.working_session_id IN ALIASES AND s.base_group = 'active'
                 ORDER BY t.number DESC LIMIT 1",
            ),
            rusqlite::params![session, key],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    number.map(|n| crate::assistant::telegram::tasks_deck::format_task_ref(n, project_name))
}

/// Whether an enabled session schedule will start a turn of this chat within the hour (one whose next run cannot be
/// read counts too: PPM would rather not wake a chat that may be woken anyway).
fn has_session_schedule(db: &Connection, session: &str) -> bool {
    exists(
        db,
        "SELECT EXISTS(SELECT 1 FROM schedules WHERE kind='session' AND enabled=1 AND session_id IN ALIASES
           AND coalesce(julianday(next_fire_at) <= julianday('now', '+60 minutes'), 1))",
        session,
    )
}

/// What PPM's own wakes read about a chat from the database (ppm/371): its project, its In-progress task, who opened
/// it, the project's manager, whether it is never woken (an Assistant or Design chat), and a session schedule that will
/// wake it (`waker`). What the live server knows (a running turn, a card, background work, a memory wait) is added by
/// the caller.
pub(crate) fn wake_facts(db: &Connection, raw: &str) -> Option<super::stall_wakes::ChatFacts> {
    let session = live_id(db, raw);
    if is_assistant(db, &session) {
        return Some(super::stall_wakes::ChatFacts { excluded: true, ..Default::default() });
    }
    let path = project_path_of(db, &session)?;
    let key = project_key(&path);
    let project_name = project_name_for_path(db, &path);
    Some(super::stall_wakes::ChatFacts {
        active_task: active_task_ref(db, &key, &session, &project_name),
        parent: parent_of(db, &session),
        manager: manager_of(db, &key),
        excluded: is_design(db, &session),
        waker: has_session_schedule(db, &session).then_some("schedule"),
        title: title_of(db, &session),
        project_name,
        project_key: key,
    })
}

pub(crate) fn live_chat_target(db: &Connection, raw: &str) -> Option<ChatTarget> {
    let session = live_id(db, raw);
    if is_assistant(db, &session) {
        return None;
    }
    let path = project_path_of(db, &session)?;
    let key = project_key(&path);
    let manager = manager_of(db, &key);
    let task = open_task_worked_by(db, &key, &session);
    // A Design chat lives in its design's tab and takes no nudges; the manager's own chat is not its child.
    let managed = manager.as_deref().is_some_and(|m| m != session && !is_design(db, &session) && (task.is_some() || descends_from(db, &session, m)));
    Some(ChatTarget { project_name: project_name_for_path(db, &path), project_key: key, managed, task, chat_title: title_of(db, &session) })
}
