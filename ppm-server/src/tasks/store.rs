//! Direct, in-process PPM Tasks store operations for the Telegram bridge and task-ref forwarding.
//! Reuses the same SQL, validation, history, and wake logic as the HTTP routes in `tasks/`.
use super::{detail, history, list, wake, write};
use crate::{
    assistant::{
        forward_blocks::{validate_task_ref, TaskReference},
        telegram::card_format::{js_space, Detail},
    },
    Server,
};
use rusqlite::{named_params, params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::OnceLock;
use tokio::sync::broadcast;

/// Emitted whenever a task is created in the store, so listeners (such as the Telegram bridge's
/// created-task card sender) can react without polling SQLite.
#[derive(Clone, Debug)]
pub struct TaskCreatedEvent {
    pub task_id: String,
    pub history_id: Option<i64>,
    pub actor_kind: String,
    pub actor_session_id: Option<String>,
    pub via: String,
    pub unattended: bool,
}

static TASK_CREATED_TX: OnceLock<broadcast::Sender<TaskCreatedEvent>> = OnceLock::new();

fn task_created_channel() -> &'static broadcast::Sender<TaskCreatedEvent> {
    TASK_CREATED_TX.get_or_init(|| broadcast::channel(256).0)
}

pub fn subscribe_task_created() -> broadcast::Receiver<TaskCreatedEvent> {
    task_created_channel().subscribe()
}

pub fn emit_task_created(event: TaskCreatedEvent) {
    let _ = task_created_channel().send(event);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskProjectInfo {
    pub project_key: String,
    pub project_path: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskStatusInfo {
    pub id: String,
    pub name: String,
    pub base_group: String,
    pub closed_as: Option<String>,
    pub position: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerChatInfo {
    pub session_id: String,
    pub provider_id: String,
    pub telegram_detail: Detail,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub project_name: String,
    pub project_path: String,
    pub title: String,
    pub provider_id: String,
}

#[derive(Debug)]
pub enum TelegramUpdateOutcome {
    Updated { task: Value },
    Stale { current_revision: i64 },
    Gone,
    Error(String),
}

pub fn open_db(s: &Server) -> Result<Connection, String> {
    crate::storage::open_known(&s.home, Some(s.db_id)).map_err(|e| e.to_string())
}

pub fn project_name_for_key(db: &Connection, project_key: &str) -> String {
    if let Ok(Some(name)) = db
        .query_row("SELECT name FROM projects WHERE path=?", [project_key], |r| r.get::<_, String>(0))
        .optional()
    {
        if !name.is_empty() {
            return name;
        }
    }
    let path = db
        .query_row("SELECT project_path FROM task_projects WHERE project_key=?", [project_key], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .ok()
        .flatten()
        .unwrap_or_else(|| project_key.to_owned());
    std::path::Path::new(&path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&path)
        .to_owned()
}

/// Every project with PPM Tasks switched on, sorted alphabetically by display name (case-insensitive).
pub fn enabled_projects(db: &Connection) -> Vec<TaskProjectInfo> {
    let Ok(mut stmt) = db.prepare(
        "SELECT tp.project_key, tp.project_path, p.name
         FROM task_projects tp
         LEFT JOIN projects p ON p.path = tp.project_key
         WHERE tp.enabled = 1",
    ) else {
        return Vec::new();
    };
    let mut out: Vec<TaskProjectInfo> = stmt
        .query_map([], |r| {
            let key: String = r.get(0)?;
            let path: String = r.get(1)?;
            let registered: Option<String> = r.get(2)?;
            let name = registered
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| {
                    std::path::Path::new(&path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&path)
                        .to_owned()
                });
            Ok(TaskProjectInfo { project_key: key, project_path: path, name })
        })
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
    out
}

/// The Telegram detail setting for a project (`manager_chats` first, then `manager_project_settings`),
/// or `None` when the project has no saved setting or when reading fails (callers fail closed to `Detail::Title`).
pub fn project_telegram_detail(db: &Connection, project_key: &str) -> Option<Detail> {
    // Only fall back to `manager_project_settings` when `manager_chats` genuinely has no row (`Ok(None)`).
    // Any primary query or decode error fails closed so an older saved `full` setting is never leaked
    // (matches TS `manager-chats-db.ts::projectTelegramDetail`).
    let primary = match db
        .query_row(
            "SELECT telegram_detail FROM manager_chats WHERE project_key=?",
            [project_key],
            |r| r.get::<_, String>(0),
        )
        .optional()
    {
        Ok(row) => row,
        Err(_) => return None,
    };
    let raw = match primary {
        Some(v) => Some(v),
        None => match db
            .query_row(
                "SELECT telegram_detail FROM manager_project_settings WHERE project_key=?",
                [project_key],
                |r| r.get::<_, String>(0),
            )
            .optional()
        {
            Ok(row) => row,
            Err(_) => return None,
        },
    };
    match raw.as_deref() {
        Some("full") => Some(Detail::Full),
        Some("title") => Some(Detail::Title),
        _ => None,
    }
}

/// Telegram detail for `/tasks`, created-task cards, and task followups: title-only when unset
/// (safe side for work whose details must not reach a phone, matching TS `taskDetail`).
pub fn task_detail(db: &Connection, project_key: &str) -> Detail {
    project_telegram_detail(db, project_key).unwrap_or(Detail::Title)
}

/// Open, non-snoozed task IDs across all enabled projects (or one `project_key`), in what-to-do-first order.
pub fn list_open_ids(db: &Connection, project_key: Option<&str>, today: &str, limit: usize) -> Vec<String> {
    let scope = match project_key {
        Some(key) => {
            match db
                .query_row("SELECT name FROM projects WHERE path=?", [key], |r| r.get::<_, String>(0))
                .optional()
                .ok()
                .flatten()
            {
                Some(name) => name,
                None => return Vec::new(),
            }
        }
        None => "all".to_owned(),
    };
    let Ok(mut stmt) = db.prepare(include_str!("list.sql")) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(
        named_params! {
            ":today": today,
            ":deleted": false,
            ":parent": Option::<String>::None,
            ":id": Option::<String>::None,
            ":project": scope,
            ":closed": false,
            ":groups": "[]",
            ":types": "[]",
            ":person": "",
            ":tag": "",
            ":session": "",
            ":text": "",
            ":snoozed": false,
        },
        |r| r.get::<_, String>(0),
    ) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for raw in rows.flatten() {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if let Some(key) = project_key {
                if v["projectKey"].as_str() != Some(key) {
                    continue;
                }
            }
            if let Some(id) = v["id"].as_str() {
                ids.push(id.to_owned());
                if ids.len() >= limit {
                    break;
                }
            }
        }
    }
    ids
}

/// Count of open, currently-snoozed tasks in enabled projects (or one `project_key`).
pub fn count_snoozed(db: &Connection, project_key: Option<&str>, today: &str) -> usize {
    let sql = "WITH visible AS (
          SELECT t.project_key,
            ((t.snoozed_until IS NOT NULL OR t.snooze_until_change)
              AND (t.snoozed_until IS NULL OR t.snoozed_until > ?1)
              AND NOT (t.snooze_until_change AND EXISTS (
                SELECT 1 FROM task_links l JOIN task_link_state s ON s.kind=l.kind AND s.ref=l.ref
                WHERE l.task_id=t.id AND l.kind IN ('pr','jira') AND s.project_key=t.project_key
                AND s.snooze_changed_at > coalesce(t.snoozed_at,0)))) AS snoozed
          FROM tasks t
          JOIN task_projects tp ON tp.project_key=t.project_key AND tp.enabled=1
          LEFT JOIN task_statuses st ON st.id=t.status_id
          WHERE t.deleted_at IS NULL AND coalesce(st.base_group,'') <> 'closed'
            AND (?2 IS NULL OR t.project_key = ?2)
        ) SELECT count(*) FROM visible WHERE snoozed";
    db.query_row(sql, params![today, project_key], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as usize
}

/// Reads one non-deleted task whose project has Tasks switched on, decorated for display.
pub fn showable_task(db: &Connection, chats: &crate::chat::socket::Chats, id: &str, today: &str) -> Option<Value> {
    list::one_at(db, chats, id, today).ok().flatten()
}

/// Open, non-deleted child tasks of `parent_id`, in list order.
pub fn open_children(db: &Connection, chats: &crate::chat::socket::Chats, parent_id: &str, today: &str) -> Vec<Value> {
    list::related_at(db, chats, None, Some(parent_id), false, today)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t["baseGroup"] != "closed")
        .collect()
}

pub fn list_statuses(db: &Connection, project_key: &str) -> Vec<TaskStatusInfo> {
    let Ok(mut stmt) = db.prepare(
        "SELECT id, name, base_group, closed_as, position FROM task_statuses WHERE project_key=? ORDER BY position, name",
    ) else {
        return Vec::new();
    };
    stmt.query_map([project_key], |r| {
        Ok(TaskStatusInfo {
            id: r.get(0)?,
            name: r.get(1)?,
            base_group: r.get(2)?,
            closed_as: r.get(3)?,
            position: r.get(4)?,
        })
    })
    .ok()
    .into_iter()
    .flatten()
    .flatten()
    .collect()
}

pub fn member_name(db: &Connection, project_key: &str, member_id: &str) -> Option<String> {
    db.query_row(
        "SELECT name FROM task_members WHERE project_key=? AND id=?",
        params![project_key, member_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
}

pub fn manager_chat(db: &Connection, project_key: &str) -> Option<ManagerChatInfo> {
    db.query_row(
        "SELECT session_id, provider_id, telegram_detail FROM manager_chats WHERE project_key=?",
        [project_key],
        |r| {
            let detail = match r.get::<_, String>(2)?.as_str() {
                "title" => Detail::Title,
                _ => Detail::Full,
            };
            Ok(ManagerChatInfo { session_id: r.get(0)?, provider_id: r.get(1)?, telegram_detail: detail })
        },
    )
    .optional()
    .ok()
    .flatten()
}

pub fn session_info(db: &Connection, session_id: &str) -> Option<SessionInfo> {
    let row = db
        .query_row(
            "SELECT s.project, coalesce(p.path, ''),
                    coalesce(nullif((SELECT title FROM session_titles WHERE session_id=s.id),''), s.title),
                    CASE WHEN c.id IS NULL THEN 'claude' ELSE 'codex' END
             FROM chat_sessions s
             LEFT JOIN projects p ON p.name = s.project
             LEFT JOIN codex_sessions c ON c.id = s.id
             WHERE s.id = ?1 OR c.thread_id = ?1
             LIMIT 1",
            [session_id],
            |r| {
                Ok(SessionInfo {
                    project_name: r.get(0)?,
                    project_path: r.get(1)?,
                    title: r.get(2)?,
                    provider_id: r.get(3)?,
                })
            },
        )
        .optional()
        .ok()
        .flatten()?;
    Some(row)
}

pub fn link_states_and_jira(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    task: &Value,
) -> (Vec<Value>, Option<String>) {
    let states = detail::link_states(db, chats, task).unwrap_or_default();
    let project = task["project"].as_str().unwrap_or_default();
    let site = detail::jira_site(db, project).ok().flatten();
    (states, site)
}

pub fn pending_news_contains(db: &Connection, project_key: &str, history_id: i64, now: i64) -> bool {
    wake::has_pending_history(db, project_key, history_id, now)
}

pub fn project_path_for_key(db: &Connection, project_key: &str) -> String {
    db.query_row("SELECT project_path FROM task_projects WHERE project_key=?", [project_key], |r| {
        r.get::<_, String>(0)
    })
    .optional()
    .ok()
    .flatten()
    .unwrap_or_else(|| project_key.to_owned())
}

/// Applies a user patch initiated from Telegram, checking `expected_revision` and recording `via = 'telegram'`.
pub fn update_from_telegram(
    s: &Server,
    id: &str,
    patch: &Value,
    expected_revision: i64,
    reason: Option<&str>,
    today: &str,
    now: i64,
) -> TelegramUpdateOutcome {
    let mut db = match open_db(s) {
        Ok(db) => db,
        Err(e) => return TelegramUpdateOutcome::Error(e),
    };
    let tx = match db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) {
        Ok(tx) => tx,
        Err(e) => return TelegramUpdateOutcome::Error(e.to_string()),
    };
    let Some(current) = showable_task(&tx, &s.chats, id, today) else {
        return TelegramUpdateOutcome::Gone;
    };
    let current_rev = current["revision"].as_i64().unwrap_or(0);
    if current_rev != expected_revision {
        return TelegramUpdateOutcome::Stale { current_revision: current_rev };
    }
    let actor = write::WriteActor::telegram_user(reason);
    let history_id = match write::patch_row_with(&tx, &s.chats, id, patch, &current, &actor, now) {
        Ok(hid) => hid,
        Err(e) => return TelegramUpdateOutcome::Error(e.1),
    };
    let updated = match showable_task(&tx, &s.chats, id, today) {
        Some(t) => t,
        None => current,
    };
    if let Err(e) = tx.commit() {
        return TelegramUpdateOutcome::Error(e.to_string());
    }
    if history_id.is_some() {
        let _ = s.events.send(
            json!({"type":"tasks:changed","project":updated["project"],"taskIds":[id]}).to_string(),
        );
    }
    TelegramUpdateOutcome::Updated { task: updated }
}

/// Soft-deletes a task from Telegram (Undo on a Created Task Card), recording `via = 'telegram'`.
pub fn soft_delete_from_telegram(
    s: &Server,
    id: &str,
    expected_revision: i64,
    reason: Option<&str>,
    today: &str,
    now: i64,
) -> TelegramUpdateOutcome {
    let mut db = match open_db(s) {
        Ok(db) => db,
        Err(e) => return TelegramUpdateOutcome::Error(e),
    };
    let tx = match db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) {
        Ok(tx) => tx,
        Err(e) => return TelegramUpdateOutcome::Error(e.to_string()),
    };
    let Some(current) = showable_task(&tx, &s.chats, id, today) else {
        return TelegramUpdateOutcome::Gone;
    };
    let current_rev = current["revision"].as_i64().unwrap_or(0);
    if current_rev != expected_revision {
        return TelegramUpdateOutcome::Stale { current_revision: current_rev };
    }
    let key = current["projectKey"].as_str().unwrap_or_default().to_owned();
    let actor = write::WriteActor::telegram_user(reason);
    let values = vec![("deletedAt".into(), json!(now))];
    let _history_id = match write::apply_revision_with(&tx, &key, id, &values, &current, now, Some("deleted"), &actor) {
        Ok(hid) => hid,
        Err(e) => return TelegramUpdateOutcome::Error(e.1),
    };
    let deleted = list::related_at(&tx, &s.chats, Some(id), None, true, today)
        .ok()
        .and_then(|mut v| v.pop())
        .unwrap_or(current);
    if let Err(e) = tx.commit() {
        return TelegramUpdateOutcome::Error(e.to_string());
    }
    let _ = s.events.send(
        json!({"type":"tasks:changed","project":deleted["project"],"taskIds":[id]}).to_string(),
    );
    TelegramUpdateOutcome::Updated { task: deleted }
}

/// Undoes one AI task history row from Telegram (`via = 'telegram'`).
pub fn undo_from_telegram(s: &Server, history_id: i64, now: i64) -> Result<Value, String> {
    let mut db = open_db(s)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let (task, _) = match history::undo_in_tx(&tx, &s.chats, history_id, "telegram", now) {
        Ok(Ok(v)) => v,
        Ok(Err((_, _, msg))) => return Err(msg),
        Err(e) => return Err(e.1),
    };
    let id = task["id"].as_str().unwrap_or_default().to_owned();
    tx.commit().map_err(|e| e.to_string())?;
    let _ = s
        .events
        .send(json!({"type":"tasks:changed","project":task["project"],"taskIds":[id]}).to_string());
    Ok(task)
}

fn one_line_ref(text: &str, max: usize, fallback: &str) -> String {
    let neutral = crate::schedules::neutralize_ppm_tags(text);
    let mut folded = String::new();
    let mut in_run = false;
    for c in neutral.chars() {
        if js_space(c) || c <= '\u{1f}' || c == '\u{7f}' {
            if !in_run {
                folded.push(' ');
            }
            in_run = true;
        } else {
            folded.push(c);
            in_run = false;
        }
    }
    let clipped: String = folded.trim_matches(js_space).chars().take(max).collect();
    let trimmed = clipped.trim_matches(js_space);
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Resolves one task id into a validated `TaskReference` (TS `services/ppm-tasks/task-chat-ref.ts`).
pub fn resolve_task_ref(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    task_id: &str,
    project_path: Option<&str>,
    any_project: bool,
    link_base: &str,
    today: &str,
) -> Result<TaskReference, String> {
    let exists_row: Option<(String, Option<i64>)> = db
        .query_row("SELECT project_key, deleted_at FROM tasks WHERE id=?", [task_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()
        .map_err(|e| e.to_string())?;
    let Some((project_key, deleted_at)) = exists_row else {
        return Err("That task no longer exists".into());
    };
    if deleted_at.is_some() {
        return Err("That task no longer exists".into());
    }
    let enabled: bool = db
        .query_row("SELECT coalesce((SELECT enabled FROM task_projects WHERE project_key=?),0)", [&project_key], |r| {
            r.get(0)
        })
        .unwrap_or(false);
    if !enabled {
        return Err("Tasks are switched off for that task's project".into());
    }
    if !any_project {
        let Some(scope_path) = project_path else {
            return Err("That task belongs to another project than this chat".into());
        };
        if scope_path != project_key {
            return Err("That task belongs to another project than this chat".into());
        }
    }
    let Some(task) = showable_task(db, chats, task_id, today) else {
        return Err("That task no longer exists".into());
    };
    let project_name = project_name_for_key(db, &project_key);
    let status_id = task["statusId"].as_str().unwrap_or_default();
    let status = list_statuses(db, &project_key)
        .into_iter()
        .find(|s| s.id == status_id)
        .map(|s| s.name)
        .unwrap_or_else(|| "Unknown status".into());
    let number = task["number"].as_i64().unwrap_or(0);
    let encoded_project = crate::notifications::format::encode_component(&project_name);
    let link = format!("{}/project/{encoded_project}/task/{task_id}", link_base.trim_end_matches('/'));
    let raw_ref = if project_name.is_empty() {
        format!("#{number}")
    } else {
        format!("{project_name}/{number}")
    };
    let candidate = TaskReference {
        task_id: task_id.to_owned(),
        reference: one_line_ref(&raw_ref, 212, &format!("#{number}")),
        number,
        project_name: one_line_ref(&project_name, 200, "project"),
        title: one_line_ref(task["title"].as_str().unwrap_or(""), 300, "(untitled)"),
        status: one_line_ref(&status, 80, "Unknown status"),
        urgency: task["effectiveUrgency"].as_str().unwrap_or("later").to_owned(),
        due: task["dueDate"].as_str().map(str::to_owned),
        link,
    };
    validate_task_ref(candidate).ok_or_else(|| "That task cannot be referenced".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_telegram_detail_falls_back_only_when_primary_row_is_genuinely_absent() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute(
            "INSERT INTO manager_project_settings(project_key,telegram_detail) VALUES('/p/alpha','full')",
            [],
        )
        .unwrap();

        // Genuinely absent manager_chats row -> reads saved manager_project_settings value.
        assert_eq!(project_telegram_detail(&db, "/p/alpha"), Some(Detail::Full));
        assert_eq!(task_detail(&db, "/p/alpha"), Detail::Full);

        // Present manager_chats row wins over older saved full setting.
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,telegram_detail) VALUES('/p/alpha','/p/alpha','m1','claude','user',1,'title')",
            [],
        )
        .unwrap();
        assert_eq!(project_telegram_detail(&db, "/p/alpha"), Some(Detail::Title));
        assert_eq!(task_detail(&db, "/p/alpha"), Detail::Title);
    }

    #[test]
    fn project_telegram_detail_fails_closed_on_primary_query_error_with_saved_full() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute(
            "INSERT INTO manager_project_settings(project_key,telegram_detail) VALUES('/p/alpha','full')",
            [],
        )
        .unwrap();
        // Corrupt / drop the primary table so the manager_chats query errors.
        db.execute("DROP TABLE manager_chats", []).unwrap();

        assert_eq!(project_telegram_detail(&db, "/p/alpha"), None);
        assert_eq!(task_detail(&db, "/p/alpha"), Detail::Title);
    }

    #[test]
    fn project_telegram_detail_fails_closed_on_primary_decode_error_with_saved_full() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE manager_chats (project_key TEXT PRIMARY KEY, telegram_detail BLOB);
             CREATE TABLE manager_project_settings (project_key TEXT PRIMARY KEY, telegram_detail TEXT);
             INSERT INTO manager_project_settings(project_key, telegram_detail) VALUES('/p/alpha', 'full');
             INSERT INTO manager_chats(project_key, telegram_detail) VALUES('/p/alpha', X'DEADBEEF');",
        )
        .unwrap();

        // Decoding BLOB as String returns an InvalidColumnType error -> must fail closed, never fall back to 'full'.
        assert_eq!(project_telegram_detail(&db, "/p/alpha"), None);
        assert_eq!(task_detail(&db, "/p/alpha"), Detail::Title);
    }
}
