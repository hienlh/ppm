//! The chat a manager's report card opens for the user (TS `card-open-chat.ts` + `pickCardOpenChat`, a5728d4ff): the
//! chat the report named (`aboutChat`), else the chat working on the report's task (`aboutTask`). Worked out each time a
//! card is read, never stored, so a task handed to another chat since opens that chat and a renamed chat shows its new
//! title. Only a chat of the card's own project counts: a session id stored on a card is never a way into another
//! project.
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

/// The report kinds whose card offers the chat doing the work.
pub(crate) const OPEN_CHAT_CARD_KINDS: [&str; 4] = ["needs_decision", "urgent", "done", "failed"];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatRef {
    pub session_id: String,
    pub provider_id: String,
    pub title: String,
    pub task_ref: Option<String>,
}

/// `pickCardOpenChat`: the named chat before the task's working chat, neither when it is the manager itself.
pub(crate) fn pick(kind: &str, manager: Option<&str>, named: Option<ChatRef>, task_chat: Option<ChatRef>) -> Option<Value> {
    if !OPEN_CHAT_CARD_KINDS.contains(&kind) {
        return None;
    }
    let shape = |c: ChatRef, via: &str| {
        let mut v = json!({"sessionId": c.session_id, "providerId": c.provider_id, "title": c.title, "via": via});
        if let Some(r) = c.task_ref {
            v["taskRef"] = json!(r);
        }
        v
    };
    if let Some(n) = named.filter(|n| Some(n.session_id.as_str()) != manager) {
        return Some(shape(n, "chat"));
    }
    task_chat.filter(|t| Some(t.session_id.as_str()) != manager).map(|t| shape(t, "task"))
}

/// The chat as PPM knows it now (the id it goes by, its project's path, provider and title); none when PPM has no
/// record of it.
fn session(db: &Connection, id: &str) -> Option<(ChatRef, String)> {
    let id = super::hub_tools::resolve_migrated_in_db(db, id);
    let info = crate::tasks::store::session_info(db, &id)?;
    let title = super::open_for_user::display_title(db, &id).unwrap_or_else(|| "Chat".into());
    Some((ChatRef { session_id: id, provider_id: info.provider_id, title, task_ref: None }, info.project_path))
}

/// The chat `raw` names, under the id it goes by now, when it is a chat of the project at `project_key`
/// (`reportEnv.projectChat`): what a report's `chat` keeps as `aboutChat`.
pub(crate) fn project_chat(db: &Connection, project_key: &str, raw: &str) -> Option<String> {
    let (chat, path) = session(db, raw)?;
    (path == project_key).then_some(chat.session_id)
}

/// `resolveCardOpenChat` for a rendered card (`projectKey`, `sessionId`, `kind`, `payload`).
pub(crate) fn resolve(db: &Connection, card: &Value) -> Option<Value> {
    let project = card["projectKey"].as_str().filter(|p| !p.is_empty())?;
    let kind = card["kind"].as_str().unwrap_or("");
    if !OPEN_CHAT_CARD_KINDS.contains(&kind) {
        return None;
    }
    let chat_of = |id: Option<&str>| -> Option<ChatRef> {
        let (chat, path) = session(db, id.filter(|i| !i.is_empty())?)?;
        (path == project).then_some(chat)
    };
    // The manager under the id it goes by now, so a renamed manager is still recognised as itself.
    let manager = card["sessionId"].as_str().map(|id| session(db, id).map(|(c, _)| c.session_id).unwrap_or_else(|| id.to_owned()));
    let named = chat_of(card["payload"]["aboutChat"]["sessionId"].as_str());
    let about = &card["payload"]["aboutTask"];
    let task_chat = about["taskId"].as_str().and_then(|task_id| {
        let (task_project, working): (String, Option<String>) = db
            .query_row("SELECT project_key, working_session_id FROM tasks WHERE id=?1 AND deleted_at IS NULL", [task_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten()?;
        if task_project != project {
            return None;
        }
        chat_of(working.as_deref()).map(|c| ChatRef { task_ref: about["ref"].as_str().map(str::to_owned), ..c })
    });
    pick(kind, manager.as_deref(), named, task_chat)
}

/// Puts `openChat` on a rendered card when it has one; a failed read leaves the card without it.
pub(crate) fn attach(db: &Connection, card: &mut Value) {
    if let Some(chat) = resolve(db, card) {
        card["openChat"] = chat;
    }
}

#[cfg(test)]
#[path = "card_open_chat_tests.rs"]
mod tests;
