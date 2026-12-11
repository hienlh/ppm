//! Whose a chat is, for the chat alerts (TS `child-chat-target.ts`): its project, whether that project's manager handed
//! it work, and the open task it works on. Read from the database each time, on the checker's tick — never from a
//! lifecycle listener.
use super::chat_alerts::ChatTarget;
use super::findings::FindingTask;
use super::runner::manager_session_for;
use crate::basic::sessions::live_id;
use rusqlite::{Connection, OptionalExtension};

/// How far up the chain of creators a chat is followed looking for its manager.
const MAX_ANCESTRY: usize = 32;

/// The chat that created this one (`parentOf`), by the id it goes by now.
fn parent_of(db: &Connection, id: &str) -> Option<String> {
    let sql = format!("SELECT parent FROM chat_spawns WHERE child IN {} LIMIT 1", crate::basic::sessions::ALIASES_OF_P1);
    let parent: Option<String> = db.query_row(&sql, [id], |r| r.get(0)).optional().ok().flatten();
    parent.map(|p| live_id(db, &p))
}

/// Whether `ancestor` created this chat, directly or through chats it created.
fn descends_from(db: &Connection, id: &str, ancestor: &str) -> bool {
    let mut at = Some(id.to_owned());
    for _ in 0..MAX_ANCESTRY {
        at = at.and_then(|a| parent_of(db, &a));
        match &at {
            Some(a) if a == ancestor => return true,
            Some(_) => {}
            None => return false,
        }
    }
    false
}

/// Every id the chat went by (`sessionIdAliases`).
fn aliases(db: &Connection, id: &str) -> Vec<String> {
    let live = live_id(db, id);
    crate::assistant::card_store::session_aliases(db, &[id, &live]).unwrap_or_else(|_| vec![id.to_owned(), live])
}

/// The newest open task of the project this chat works on (under any id it went by), or `None`.
fn open_task_worked_by(db: &Connection, key: &str, id: &str) -> Option<FindingTask> {
    let ids = aliases(db, id);
    let marks = vec!["?"; ids.len()].join(", ");
    let sql = format!(
        "SELECT t.id, t.number, t.title, t.project_key FROM tasks t LEFT JOIN task_statuses s ON s.id = t.status_id
         WHERE t.project_key = ? AND t.deleted_at IS NULL AND t.working_session_id IN ({marks})
           AND (s.base_group IS NULL OR s.base_group <> 'closed')
         ORDER BY t.number DESC LIMIT 1"
    );
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&key];
    args.extend(ids.iter().map(|i| i as &dyn rusqlite::ToSql));
    db.query_row(&sql, args.as_slice(), |r| Ok(FindingTask { id: r.get(0)?, number: r.get(1)?, title: r.get(2)?, project_key: r.get(3)? }))
        .optional()
        .ok()
        .flatten()
}

fn is_assistant(db: &Connection, id: &str) -> bool {
    crate::collab::is_assistant_session(db, id).unwrap_or(false)
}

fn is_design(db: &Connection, id: &str) -> bool {
    db.query_row("SELECT 1 FROM session_designs WHERE session_id = ?", [id], |_| Ok(())).optional().ok().flatten().is_some()
}

/// The chat's project folder and title, as PPM records them.
fn project_and_title(db: &Connection, id: &str) -> Option<(String, Option<String>)> {
    let info = crate::tasks::store::session_info(db, id)?;
    (!info.project_path.is_empty()).then(|| (info.project_path, Some(info.title).filter(|t| !t.is_empty())))
}

/// Whether another chat handed this one work: it opened it, or the chat works on an open task. Never for a PPM Assistant
/// session, a Design chat or the project's manager chat.
pub(crate) fn works_for_another_chat(db: &Connection, raw: &str) -> bool {
    let id = live_id(db, raw);
    if is_assistant(db, &id) || is_design(db, &id) {
        return false;
    }
    let Some((path, _)) = project_and_title(db, &id) else { return false };
    let key = crate::chat::remembered_approvals::project_key(&path);
    if manager_session_for(db, &key).as_deref() == Some(id.as_str()) {
        return false;
    }
    parent_of(db, &id).is_some() || open_task_worked_by(db, &key, &id).is_some()
}

pub(crate) fn live_chat_target(db: &Connection, raw: &str) -> Option<ChatTarget> {
    let id = live_id(db, raw);
    if is_assistant(db, &id) {
        return None;
    }
    let (path, chat_title) = project_and_title(db, &id)?;
    let key = crate::chat::remembered_approvals::project_key(&path);
    let manager = manager_session_for(db, &key);
    let task = open_task_worked_by(db, &key, &id);
    // A Design chat lives in its design's tab and takes no nudges; the manager's own chat is not its child.
    let managed = manager.as_deref().is_some_and(|m| m != id && !is_design(db, &id) && (task.is_some() || descends_from(db, &id, m)));
    let project_name = crate::tasks::wake::project_name_of(db, &key).unwrap_or_else(|_| {
        std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone())
    });
    Some(ChatTarget { project_key: key, project_name, managed, task, chat_title })
}
