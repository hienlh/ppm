//! The chat a manager's report card opens for the user (`card-open-chat.ts`): the chat the report named (`aboutChat`),
//! else the chat working on the report's task (`aboutTask`), as [`pick`] decides. Worked out every time a card is read,
//! so a task handed to another chat since the card was filed opens that chat, and a renamed chat shows its new title.
//! Only a chat of the card's own project counts: a session id stored on a card is never a way into another project.
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

/// A chat as PPM knows it now, under the id it goes by now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatInfo {
    pub(crate) session_id: String,
    pub(crate) project_key: String,
    pub(crate) provider_id: String,
    pub(crate) title: String,
}

/// What the resolver reads; the live database by default, swapped in tests.
pub(crate) trait Env {
    /// The chat as PPM knows it now, or `None` when PPM has no record of it.
    fn session(&self, id: &str) -> Option<ChatInfo>;
    /// A task's project and working chat; `None` for a task that is gone.
    fn task(&self, id: &str) -> Option<(String, Option<String>)>;
}

/// The report kinds whose card offers the chat doing the work.
const OPEN_CHAT_CARD_KINDS: [&str; 4] = ["needs_decision", "urgent", "done", "failed"];

/// Which chat a card opens: the named chat before the task's working chat. Neither counts when it is the manager chat
/// itself, which the card already opens. `via` says which one it was.
pub(crate) fn pick(kind: &str, manager: Option<&str>, named: Option<Value>, task_chat: Option<Value>) -> Option<Value> {
    if !OPEN_CHAT_CARD_KINDS.contains(&kind) {
        return None;
    }
    let other = |chat: &Value| manager != chat["sessionId"].as_str();
    if let Some(mut chat) = named.filter(other) {
        chat["via"] = json!("chat");
        return Some(chat);
    }
    if let Some(mut chat) = task_chat.filter(other) {
        chat["via"] = json!("task");
        return Some(chat);
    }
    None
}

/// The card's `openChat`, or `None` when it names no chat other than the manager's own.
pub(crate) fn resolve(env: &dyn Env, card: &Value) -> Option<Value> {
    let project = card["projectKey"].as_str().filter(|p| !p.is_empty())?;
    let key = crate::chat::remembered_approvals::project_key(project);
    let chat_of = |id: Option<&str>| -> Option<Value> {
        let found = env.session(id.filter(|i| !i.is_empty())?)?;
        (crate::chat::remembered_approvals::project_key(&found.project_key) == key)
            .then(|| json!({"sessionId":found.session_id,"providerId":found.provider_id,"title":found.title}))
    };
    // A renamed manager is still recognised as itself.
    let manager = card["sessionId"].as_str().map(|id| env.session(id).map_or_else(|| id.to_owned(), |s| s.session_id));
    let payload = &card["payload"];
    let named = chat_of(payload["aboutChat"]["sessionId"].as_str());
    let task_chat = payload["aboutTask"]["taskId"].as_str().and_then(|task| {
        let (task_project, working) = env.task(task)?;
        if crate::chat::remembered_approvals::project_key(&task_project) != key {
            return None;
        }
        let mut chat = chat_of(working.as_deref())?;
        if let Some(r) = payload["aboutTask"]["ref"].as_str() {
            chat["taskRef"] = json!(r);
        }
        Some(chat)
    });
    pick(card["kind"].as_str().unwrap_or(""), manager.as_deref(), named, task_chat)
}

/// The live database.
pub(crate) struct DbEnv<'a>(pub(crate) &'a Connection);

/// A chat by any id it has gone by: its id now, its project's folder, its provider and the title the app shows.
pub(crate) fn session_info(db: &Connection, id: &str) -> Option<ChatInfo> {
    let (orig, now, path, codex, chosen, title): (String, String, String, bool, Option<String>, String) = db
        .query_row(
            "SELECT s.id, coalesce(c.thread_id, s.id), p.path, c.id IS NOT NULL, t.title, s.title
               FROM chat_sessions s
               JOIN projects p ON p.name = s.project
               LEFT JOIN codex_sessions c ON c.id = s.id
               LEFT JOIN session_titles t ON t.session_id = coalesce(c.thread_id, s.id)
              WHERE (s.id = ?1 OR c.thread_id = ?1) AND s.id NOT IN (SELECT id FROM internal_chats)
              LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()
        .ok()
        .flatten()?;
    let provider = if codex { "codex" } else { crate::basic::sessions::row_provider(db, &orig) };
    let title = chosen.filter(|t| !t.is_empty()).or_else(|| Some(title).filter(|t| !t.is_empty())).unwrap_or_else(|| "Chat".into());
    Some(ChatInfo { session_id: now, project_key: path, provider_id: provider.into(), title })
}

impl Env for DbEnv<'_> {
    fn session(&self, id: &str) -> Option<ChatInfo> {
        session_info(self.0, id)
    }
    fn task(&self, id: &str) -> Option<(String, Option<String>)> {
        self.0
            .query_row(
                "SELECT project_key, working_session_id FROM tasks WHERE id = ?1 AND deleted_at IS NULL",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten()
    }
}

/// Puts `openChat` on a card read for a screen; a failed read leaves the card without it rather than unreadable.
pub(crate) fn attach(db: &Connection, card: &mut Value) {
    if let Some(chat) = resolve(&DbEnv(db), card) {
        card["openChat"] = chat;
    }
}

/// The chat `raw` names, under the id it goes by now, when it is a chat of this project and not the manager itself; kept
/// on a report so its card can open that chat (`projectChat` in `manager-report-env.ts`).
pub(crate) fn about_chat(db: &Connection, project_key: &str, manager: &str, raw: &str) -> Option<String> {
    let found = session_info(db, raw.trim())?;
    let same = crate::chat::remembered_approvals::project_key(&found.project_key)
        == crate::chat::remembered_approvals::project_key(project_key);
    (same && found.session_id != manager).then_some(found.session_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Fake {
        sessions: HashMap<&'static str, ChatInfo>,
        tasks: HashMap<&'static str, (String, Option<String>)>,
    }

    fn info(id: &str, project: &str, provider: &str, title: &str) -> ChatInfo {
        ChatInfo { session_id: id.into(), project_key: project.into(), provider_id: provider.into(), title: title.into() }
    }

    fn env() -> Fake {
        let sessions = HashMap::from([
            ("manager", info("manager", "/p1", "claude", "ppm · manager")),
            ("worker", info("worker", "/p1", "codex", "Fix the login")),
            ("named", info("named", "/p1", "claude", "Review PR 12")),
            ("other", info("other", "/p2", "claude", "Someone else's chat")),
            // A Codex chat renamed during its first turn: found under the id it goes by now.
            ("old-id", info("worker", "/p1", "codex", "Fix the login")),
        ]);
        let task = |p: &str, w: Option<&str>| (p.to_owned(), w.map(str::to_owned));
        let tasks = HashMap::from([
            ("t1", task("/p1", Some("worker"))),
            ("t2", task("/p1", None)),
            ("t3", task("/p1", Some("manager"))),
            ("t4", task("/p2", Some("other"))),
            ("t5", task("/p1", Some("old-id"))),
        ]);
        Fake { sessions, tasks }
    }

    impl Env for Fake {
        fn session(&self, id: &str) -> Option<ChatInfo> {
            self.sessions.get(id).cloned()
        }
        fn task(&self, id: &str) -> Option<(String, Option<String>)> {
            self.tasks.get(id).cloned()
        }
    }

    fn row(payload: Value, kind: &str) -> Value {
        json!({"kind": kind, "sessionId": "manager", "projectKey": "/p1", "payload": payload})
    }
    fn decision(payload: Value) -> Value {
        row(payload, "needs_decision")
    }

    #[test]
    fn opens_the_chat_working_on_the_cards_task_under_its_provider() {
        let got = resolve(&env(), &decision(json!({"aboutTask":{"taskId":"t1","ref":"ppm/12"}})));
        assert_eq!(got, Some(json!({"sessionId":"worker","providerId":"codex","title":"Fix the login","via":"task","taskRef":"ppm/12"})));
    }

    #[test]
    fn opens_the_named_chat_before_the_tasks_chat() {
        let got = resolve(&env(), &decision(json!({"aboutChat":{"sessionId":"named"},"aboutTask":{"taskId":"t1","ref":"ppm/12"}})));
        assert_eq!(got, Some(json!({"sessionId":"named","providerId":"claude","title":"Review PR 12","via":"chat"})));
    }

    #[test]
    fn falls_back_to_the_tasks_chat_when_the_named_one_is_gone_or_of_another_project() {
        for named in ["gone", "other"] {
            let got = resolve(&env(), &decision(json!({"aboutChat":{"sessionId":named},"aboutTask":{"taskId":"t1","ref":"ppm/12"}})));
            assert_eq!(got.unwrap()["sessionId"], "worker");
        }
    }

    #[test]
    fn has_no_chat_for_a_card_naming_neither_only_the_manager_or_a_task_with_no_chat() {
        let e = env();
        assert_eq!(resolve(&e, &decision(json!({}))), None);
        assert_eq!(resolve(&e, &decision(json!({"aboutChat":{"sessionId":"manager"}}))), None);
        assert_eq!(resolve(&e, &decision(json!({"aboutTask":{"taskId":"t2","ref":"ppm/2"}}))), None);
        assert_eq!(resolve(&e, &decision(json!({"aboutTask":{"taskId":"t3","ref":"ppm/3"}}))), None);
        assert_eq!(resolve(&e, &decision(json!({"aboutTask":{"taskId":"gone","ref":"ppm/9"}}))), None);
    }

    #[test]
    fn never_opens_a_chat_of_another_project_even_through_its_task() {
        let e = env();
        assert_eq!(resolve(&e, &decision(json!({"aboutTask":{"taskId":"t4","ref":"x/4"}}))), None);
        let mut no_project = decision(json!({"aboutTask":{"taskId":"t1","ref":"ppm/12"}}));
        no_project["projectKey"] = Value::Null;
        assert_eq!(resolve(&e, &no_project), None);
    }

    #[test]
    fn follows_a_renamed_chat_to_the_id_it_goes_by_now() {
        let got = resolve(&env(), &decision(json!({"aboutTask":{"taskId":"t5","ref":"ppm/5"}})));
        assert_eq!(got.unwrap()["sessionId"], "worker");
    }

    #[test]
    fn is_offered_on_every_report_kind_and_no_other_card() {
        let payload = json!({"aboutTask":{"taskId":"t1","ref":"ppm/12"}});
        for kind in ["needs_decision", "urgent", "done", "failed"] {
            assert!(resolve(&env(), &row(payload.clone(), kind)).is_some(), "{kind}");
        }
        for kind in ["approval", "question", "digest", "rules_note", "budget"] {
            assert!(resolve(&env(), &row(payload.clone(), kind)).is_none(), "{kind}");
        }
    }

    #[test]
    fn pick_prefers_the_named_chat_and_drops_the_managers_own() {
        let a = || Some(json!({"sessionId":"a","providerId":"claude","title":"A"}));
        let b = || Some(json!({"sessionId":"b","providerId":"claude","title":"B"}));
        assert_eq!(pick("urgent", Some("m"), a(), b()).unwrap()["sessionId"], "a");
        assert_eq!(pick("urgent", Some("a"), a(), b()).unwrap()["sessionId"], "b");
        assert_eq!(pick("urgent", Some("a"), a(), a()), None);
        assert_eq!(pick("done", Some("m"), None, None), None);
    }
}
