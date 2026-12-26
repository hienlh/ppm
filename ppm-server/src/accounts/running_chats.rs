//! `GET /api/accounts/running-chats`: which chats have a turn running now, and on which account.
//!
//! Settings → Accounts draws a "3 chats" chip on each account from this, and the Assistant reads the
//! same list through its catalog. A chat counts as running exactly when `GET /api/chat/sessions/running`
//! lists it (a live handle whose phase is not idle), so the chip never disagrees with the chat list.
//! The account comes from the chat's binding (`managed_session_accounts`); a chat with no binding (a
//! provider without managed accounts, or Codex on its ambient login) is left out.
use crate::{api, Server};
use axum::extract::State;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

/// One running chat, as the live chat list names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Running {
    pub session_id: String,
    pub project: String,
}

/// The chats running now, from the live chat handles.
fn running_now(s: &Server) -> Vec<Running> {
    s.chats
        .running(None)
        .into_iter()
        .filter_map(|v| {
            Some(Running {
                session_id: v["sessionId"].as_str()?.to_owned(),
                project: v["projectName"].as_str().unwrap_or("").to_owned(),
            })
        })
        .collect()
}

/// The accounts a session is bound to, per provider. The live chat list names a chat by the id its
/// provider gave it once it has one (a Codex thread id, an Antigravity ACP session id, a Cursor CLI id),
/// while the binding is keyed by PPM's own session id: every alias of the id is looked up.
pub(crate) fn bindings(db: &Connection, session: &str) -> rusqlite::Result<Vec<(String, String)>> {
    let sql = format!(
        "SELECT provider, account FROM managed_session_accounts WHERE session IN {} AND account <> '' ORDER BY provider",
        crate::basic::sessions::ALIASES_OF_P1
    );
    let mut stmt = db.prepare_cached(&sql)?;
    let rows = stmt.query_map(params![session], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    rows.collect()
}

/// Builds the answer: one item per running chat and account. When the chat's recorded provider is
/// known, only that provider's binding counts (a chat moved from Claude to Codex keeps its old Claude
/// binding, but it no longer runs there).
pub(crate) fn items(
    running: &[Running],
    binding_of: impl Fn(&str) -> Vec<(String, String)>,
    meta: impl Fn(&str) -> (Option<String>, Option<String>),
) -> Vec<Value> {
    let mut out = Vec::new();
    for chat in running {
        let (title, provider) = meta(&chat.session_id);
        for (p, account) in binding_of(&chat.session_id) {
            if provider.as_deref().is_some_and(|known| known != p) {
                continue;
            }
            out.push(json!({
                "provider": p,
                "accountId": account,
                "sessionId": chat.session_id,
                "project": chat.project,
                "title": title,
            }));
        }
    }
    out
}

/// The sessions bound to one account.
fn bound_to(db: &Connection, provider: &str, account: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = db.prepare_cached("SELECT session FROM managed_session_accounts WHERE provider = ?1 AND account = ?2 ORDER BY session")?;
    let rows = stmt.query_map(params![provider, account], |r| r.get::<_, String>(0))?;
    rows.collect()
}

/// One line for the Assistant: the chats running on this account now, or that none is. The catalog reads only the
/// database, so "running" is a turn in flight in this PPM's own process (`session_trace`), the same turns the live
/// chat list shows; `running` is passed in so tests need no live turn. As in `items`, a chat whose recorded provider
/// is another one (it moved) does not count here.
pub(crate) fn running_on_text(db: &Connection, provider: &str, account: &str, running: impl Fn(&str) -> bool) -> String {
    let bound: Vec<String> = bound_to(db, provider, account).unwrap_or_default().into_iter().filter(|s| running(s)).collect();
    let meta = crate::basic::chat_status::load_metadata(db, &bound).unwrap_or_default();
    let ids: Vec<String> = bound
        .into_iter()
        .filter(|id| meta.get(id).and_then(|m| m.provider_id.as_deref()).is_none_or(|p| p == provider))
        .collect();
    if ids.is_empty() {
        return "No chat is running on this account now.".into();
    }
    let names: Vec<String> = ids
        .iter()
        .map(|id| {
            let m = meta.get(id);
            let title = m.and_then(|m| m.title.clone()).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| id.clone());
            match m.and_then(|m| m.project_name.clone()) {
                Some(p) => format!("{title} ({p}, chat {id})"),
                None => format!("{title} (chat {id})"),
            }
        })
        .collect();
    format!("{} running now: {}.", if ids.len() == 1 { "1 chat".to_owned() } else { format!("{} chats", ids.len()) }, names.join("; "))
}

pub(crate) async fn list(State(s): State<Server>) -> api::Reply {
    let running = running_now(&s);
    api::db(s, move |db| {
        let db: &Connection = db;
        let ids: Vec<String> = running.iter().map(|r| r.session_id.clone()).collect();
        // Titles and providers are a nicety: a metadata read that fails still lists the chats.
        let meta = crate::basic::chat_status::load_metadata(db, &ids).unwrap_or_default();
        let list = items(
            &running,
            |sid| bindings(db, sid).unwrap_or_default(),
            |sid| meta.get(sid).map(|m| (m.title.clone(), m.provider_id.clone())).unwrap_or((None, None)),
        );
        Ok(api::ok(json!({ "items": list })))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE managed_session_accounts(session TEXT NOT NULL,provider TEXT NOT NULL,account TEXT NOT NULL,PRIMARY KEY(session,provider));
             CREATE TABLE codex_sessions(id TEXT PRIMARY KEY, thread_id TEXT);
             CREATE TABLE antigravity_sessions(id TEXT PRIMARY KEY, acp_id TEXT);
             CREATE TABLE cursor_sessions(id TEXT PRIMARY KEY, cli_id TEXT);
             INSERT INTO managed_session_accounts VALUES ('s1','claude','work'),('s2','claude','work'),('s3','codex','biz'),
               ('moved','claude','old'),('moved','codex','biz'),('own','codex',''),('g1','antigravity','google');
             INSERT INTO codex_sessions VALUES ('s3','thread-3');
             INSERT INTO antigravity_sessions VALUES ('g1','acp-9');",
        )
        .unwrap();
        db
    }

    fn run(ids: &[&str]) -> Vec<Running> {
        ids.iter().map(|id| Running { session_id: (*id).into(), project: "ppm".into() }).collect()
    }

    #[test]
    fn running_chats_list_their_bound_account() {
        let db = db();
        let out = items(&run(&["s1", "s2", "thread-3"]), |s| bindings(&db, s).unwrap(), |_| (Some("t".into()), None));
        let pairs: Vec<(String, String)> = out.iter().map(|v| (v["sessionId"].as_str().unwrap().into(), v["accountId"].as_str().unwrap().into())).collect();
        assert_eq!(pairs, vec![("s1".into(), "work".into()), ("s2".into(), "work".into()), ("thread-3".into(), "biz".into())]);
        assert_eq!(out[0]["provider"], "claude");
        assert_eq!(out[0]["project"], "ppm");
        assert_eq!(out[0]["title"], "t");
    }

    #[test]
    fn an_antigravity_chat_listed_by_its_acp_id_finds_its_binding() {
        let db = db();
        let out = items(&run(&["acp-9"]), |s| bindings(&db, s).unwrap(), |_| (None, Some("antigravity".into())));
        assert_eq!(out.len(), 1);
        assert_eq!((out[0]["provider"].as_str(), out[0]["accountId"].as_str(), out[0]["sessionId"].as_str()), (Some("antigravity"), Some("google"), Some("acp-9")));
    }

    #[test]
    fn nothing_running_lists_nothing() {
        let db = db();
        assert!(items(&[], |s| bindings(&db, s).unwrap(), |_| (None, None)).is_empty());
    }

    #[test]
    fn a_chat_that_is_not_running_is_not_listed_even_when_bound() {
        let db = db();
        let out = items(&run(&["s1"]), |s| bindings(&db, s).unwrap(), |_| (None, None));
        assert_eq!(out.len(), 1, "s2 is bound to the same account but has no turn running");
    }

    #[test]
    fn a_chat_moved_to_another_provider_counts_only_where_it_runs_now() {
        let db = db();
        let out = items(&run(&["moved"]), |s| bindings(&db, s).unwrap(), |_| (None, Some("codex".into())));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["accountId"], "biz");
        // Provider unknown: every binding is listed rather than guessing.
        assert_eq!(items(&run(&["moved"]), |s| bindings(&db, s).unwrap(), |_| (None, None)).len(), 2);
    }

    #[test]
    fn an_ambient_login_or_unbound_chat_is_left_out() {
        let db = db();
        assert!(items(&run(&["own", "nobody"]), |s| bindings(&db, s).unwrap(), |_| (None, None)).is_empty());
    }

    #[test]
    fn the_assistant_line_names_only_running_chats_on_that_account() {
        let db = db();
        assert_eq!(running_on_text(&db, "claude", "work", |_| false), "No chat is running on this account now.");
        // Metadata tables are absent here: the line falls back to the chat id rather than failing.
        assert_eq!(running_on_text(&db, "claude", "work", |s| s == "s2"), "1 chat running now: s2 (chat s2).");
        assert_eq!(running_on_text(&db, "claude", "work", |_| true), "2 chats running now: s1 (chat s1); s2 (chat s2).");
        assert_eq!(running_on_text(&db, "codex", "work", |_| true), "No chat is running on this account now.", "another provider's account of the same id");
    }

    #[test]
    fn a_deleted_account_still_shows_its_running_chat() {
        // The binding outlives nothing here: orphans are cleaned elsewhere, and until then the chat is still running on it.
        let db = db();
        db.execute("INSERT INTO managed_session_accounts VALUES ('gone','claude','no-such-account')", []).unwrap();
        assert_eq!(items(&run(&["gone"]), |s| bindings(&db, s).unwrap(), |_| (None, None))[0]["accountId"], "no-such-account");
    }
}
