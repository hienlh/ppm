use crate::{api, Server};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::get,
    Router,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

/// Where a chat tab with no session keeps its draft, as the reference's `src/shared/new-chat-draft.ts`:
/// `__new__:<tabId>` per tab, plain `__new__` only for a caller naming no tab (and rows from
/// before per-tab drafts).
pub(crate) const NEW_CHAT_DRAFT_ID: &str = "__new__";
pub(crate) const NEW_CHAT_DRAFT_PREFIX: &str = "__new__:";
/// How long a new chat tab's draft outlives its tab in every saved layout (`NEW_TAB_DRAFT_GRACE_DAYS`).
pub(crate) const NEW_TAB_DRAFT_GRACE_DAYS: u32 = 7;

pub(crate) fn new_chat_draft_id(tab_id: Option<&str>) -> String {
    match tab_id.filter(|t| !t.is_empty()) {
        Some(tab) => format!("{NEW_CHAT_DRAFT_PREFIX}{tab}"),
        None => NEW_CHAT_DRAFT_ID.to_owned(),
    }
}

/// The row `git-commit` drafts have in the reference's `chat_drafts`: commit messages, not chat drafts, with no chat.
pub(crate) const COMMIT_DRAFT_SESSION_ID: &str = "git-commit";

/// The reference's `draftService.deleteOrphaned`, which runs once after a bulk delete of old chats (its only caller,
/// `DELETE /chat/sessions?olderThanDays=`; not at start, not on a timer): deletes every draft whose `session_id` is no
/// chat's id, except
/// - `git-commit` rows (commit messages, which have no chat), and
/// - a new chat tab's draft (`__new__:<tabId>`, which has no chat yet) while its tab is in a saved layout or it was
///   written in the last `NEW_TAB_DRAFT_GRACE_DAYS` (a tab in a floating window is saved only in its browser, so the
///   age is what keeps that draft). The project-wide `__new__` row from before per-tab drafts has no tab: it goes.
///
/// "A chat's id" is what the reference's `session_metadata.session_id` holds, which has a row for every id a chat
/// went by: here the row id (`chat_sessions`), the id its provider gave it later (Codex thread, Antigravity ACP
/// session, Cursor CLI session) and the PPM Assistant's own sessions (`assistant_sessions`). The provider ids are
/// nullable, and one NULL in a `NOT IN` list would make it match nothing, so each is filtered.
pub(crate) fn delete_orphaned(db: &rusqlite::Connection) -> rusqlite::Result<usize> {
    db.execute(
        "DELETE FROM chat_drafts
         WHERE session_id <> ?1
           AND session_id NOT IN (
             SELECT id FROM chat_sessions
             UNION SELECT thread_id FROM codex_sessions WHERE thread_id IS NOT NULL
             UNION SELECT acp_id FROM antigravity_sessions WHERE acp_id IS NOT NULL
             UNION SELECT cli_id FROM cursor_sessions WHERE cli_id IS NOT NULL
             UNION SELECT id FROM assistant_sessions)
           AND NOT (
             substr(session_id,1,length(?2))=?2
             AND (
               updated_at > datetime('now',?3)
               OR EXISTS(SELECT 1 FROM workspace w WHERE instr(w.layout,json_quote(substr(chat_drafts.session_id,length(?2)+1)))>0)))",
        params![COMMIT_DRAFT_SESSION_ID, NEW_CHAT_DRAFT_PREFIX, format!("-{NEW_TAB_DRAFT_GRACE_DAYS} days")],
    )
}

pub fn routes() -> Router<Server> {
    Router::new().route(
        "/api/project/{name}/chat/drafts/{id}",
        get(load).put(save).delete(remove),
    )
}
pub(super) async fn load(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> api::Reply {
    let home = s.home.clone();
    api::db(s,move|db| {
        let path=api::chat_project_path(db,&home,&name)?;
        let draft=db.query_row("SELECT content,attachments,voice,updated_at FROM chat_drafts WHERE project_path=? AND session_id=?",[path,id],|r|{
            let voice=r.get::<_,Option<String>>(2)?.and_then(|v|serde_json::from_str::<Value>(&v).ok());
            Ok(json!({"content":r.get::<_,String>(0)?,"attachments":r.get::<_,String>(1)?,"voice":voice,"updatedAt":r.get::<_,String>(3)?}))
        }).optional()?;
        Ok(api::ok(json!(draft)))
    }).await
}
async fn save(
    State(s): State<Server>,
    Path((name, id)): Path<(String, String)>,
    req: axum::extract::Request,
) -> api::Reply {
    let home = s.home.clone();
    let path = api::db(s.clone(), move |db| api::chat_project_path(db, &home, &name)).await?;
    let body = crate::body::read(req).await?;
    // The project first, as the reference's middleware does; then Bun's own parse error, a 500.
    let input = crate::body::parse_reference(&body)
        .map_err(|m| api::Failure(StatusCode::INTERNAL_SERVER_ERROR, format!("JSON Parse error: {m}")))?;
    let failure = || {
        api::Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not encode chat draft".into(),
        )
    };
    let output = timeout(Duration::from_secs(5), async {
        let mut child = Command::new(crate::install_parts::bun_program())
            .arg("--no-install")
            .arg(crate::app_files::script("scripts/converters/draft.ts"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        // Drain stdout only after stdin closes: the converter reads the entire request first.
        child.stdin.take().unwrap().write_all(&body).await?;
        child.wait_with_output().await
    })
    .await
    .map_err(|_| failure())?
    .map_err(|_| failure())?;
    if !output.status.success() {
        return Err(failure());
    }
    let encoded: Value = serde_json::from_slice(&output.stdout)?;
    let content = encoded["content"].as_str().ok_or_else(failure)?.to_owned();
    let voice = encoded
        .get("voice")
        .filter(|v| !v.is_null())
        .map(ToString::to_string);
    api::db(s,move|db|{
        db.execute("INSERT INTO chat_drafts VALUES (?,?,?,?,?,datetime('now'))
         ON CONFLICT(project_path,session_id) DO UPDATE SET content=excluded.content,attachments=excluded.attachments,
         voice=CASE WHEN ?6 THEN excluded.voice ELSE chat_drafts.voice END,updated_at=excluded.updated_at",
         params![path,id,content,input["attachments"].as_str().unwrap_or("[]"),voice,input.get("voice").is_some()])?;
        Ok(api::ok(json!({"saved":true})))
    }).await
}
async fn remove(State(s): State<Server>, Path((name, id)): Path<(String, String)>) -> api::Reply {
    let home = s.home.clone();
    api::db(s, move |db| {
        let path = api::chat_project_path(db, &home, &name)?;
        db.execute(
            "DELETE FROM chat_drafts WHERE project_path=? AND session_id=?",
            [path, id],
        )?;
        Ok(api::ok(json!({"deleted":true})))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(db: &rusqlite::Connection, id: &str, age_days: u32) {
        db.execute(
            "INSERT INTO chat_drafts VALUES('/work/demo',?1,'text','[]',NULL,datetime('now',?2))",
            params![id, format!("-{age_days} days")],
        )
        .unwrap();
    }
    fn ids(db: &rusqlite::Connection) -> Vec<String> {
        let mut st = db.prepare("SELECT session_id FROM chat_drafts ORDER BY session_id").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn a_new_tab_draft_is_named_by_its_tab() {
        assert_eq!(new_chat_draft_id(Some("chat:default/abc")), "__new__:chat:default/abc");
        assert_eq!(new_chat_draft_id(Some("")), "__new__");
        assert_eq!(new_chat_draft_id(None), "__new__");
    }

    fn scratch() -> (tempfile::TempDir, crate::storage::Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo','/work/demo',0)", []).unwrap();
        (dir, db)
    }
    fn chat(db: &rusqlite::Connection, id: &str) {
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','t','2026-12-01T00:00:00Z')", [id]).unwrap();
    }

    #[test]
    fn orphaned_new_chat_drafts_go_and_live_tabs_keep_theirs() {
        let (_dir, db) = scratch();
        db.execute(
            "INSERT INTO workspace VALUES('demo',?1,'now')",
            [r#"{"panels":{"p1":{"tabs":[{"id":"chat:default/in-layout","type":"chat"},{"id":"chat:default/longer-id","type":"chat"}]}}}"#],
        )
        .unwrap();
        chat(&db, "session-1");
        draft(&db, "__new__", 0); // the project-wide row from before per-tab drafts
        draft(&db, "__new__:chat:default/in-layout", 30); // old, but its tab is open
        draft(&db, "__new__:chat:default/window", 0); // recent, in no saved layout (a floating window)
        draft(&db, "__new__:chat:default/longer", NEW_TAB_DRAFT_GRACE_DAYS + 1); // gone; a longer id does not keep it
        draft(&db, "session-1", 30); // a live conversation's draft is not this sweep's
        assert_eq!(delete_orphaned(&db).unwrap(), 2);
        assert_eq!(ids(&db), ["__new__:chat:default/in-layout", "__new__:chat:default/window", "session-1"]);
    }

    #[test]
    fn a_deleted_chats_draft_goes_and_a_live_chats_stays_whatever_its_age() {
        let (_dir, db) = scratch();
        chat(&db, "alive");
        draft(&db, "alive", 400);
        draft(&db, "deleted", 0); // no chat holds this id any more
        draft(&db, "deleted-old", 400);
        assert_eq!(delete_orphaned(&db).unwrap(), 2);
        assert_eq!(ids(&db), ["alive"]);
    }

    #[test]
    fn a_draft_is_kept_under_every_id_a_live_chat_goes_by() {
        let (_dir, db) = scratch();
        // A Codex chat: row id `cx-row`, the id its thread gave it `cx-thread`; the tab may hold either.
        chat(&db, "cx-row");
        db.execute("INSERT INTO codex_sessions VALUES('cx-row','cx-thread')", []).unwrap();
        chat(&db, "ag-row");
        db.execute("INSERT INTO antigravity_sessions VALUES('ag-row','ag-acp')", []).unwrap();
        chat(&db, "cu-row");
        db.execute("INSERT INTO cursor_sessions VALUES('cu-row','cu-cli')", []).unwrap();
        db.execute("INSERT INTO assistant_sessions(id,provider,title,created) VALUES('asst','claude','Desk','2026-12-01T00:00:00Z')", []).unwrap();
        for id in ["cx-row", "cx-thread", "ag-row", "ag-acp", "cu-row", "cu-cli", "asst", "gone-thread"] {
            draft(&db, id, 30);
        }
        assert_eq!(delete_orphaned(&db).unwrap(), 1);
        assert_eq!(ids(&db), ["ag-acp", "ag-row", "asst", "cu-cli", "cu-row", "cx-row", "cx-thread"]);
    }

    #[test]
    fn a_chat_with_no_provider_id_yet_does_not_stop_the_sweep() {
        // `thread_id` is nullable: one NULL in a `NOT IN` list would make the whole delete match nothing.
        let (_dir, db) = scratch();
        chat(&db, "cx-new");
        db.execute("INSERT INTO codex_sessions VALUES('cx-new',NULL)", []).unwrap();
        chat(&db, "ag-new");
        db.execute("INSERT INTO antigravity_sessions VALUES('ag-new',NULL)", []).unwrap();
        chat(&db, "cu-new");
        db.execute("INSERT INTO cursor_sessions VALUES('cu-new',NULL)", []).unwrap();
        draft(&db, "cx-new", 30);
        draft(&db, "deleted", 30);
        assert_eq!(delete_orphaned(&db).unwrap(), 1);
        assert_eq!(ids(&db), ["cx-new"]);
    }

    #[test]
    fn a_git_commit_draft_is_never_swept() {
        let (_dir, db) = scratch();
        db.execute("INSERT INTO chat_drafts VALUES('/repo/a','git-commit','fix: x','[]',NULL,datetime('now','-400 days'))", []).unwrap();
        db.execute("INSERT INTO chat_drafts VALUES('/repo/b','git-commit','feat: y','[]',NULL,datetime('now'))", []).unwrap();
        draft(&db, "deleted", 0);
        assert_eq!(delete_orphaned(&db).unwrap(), 1);
        assert_eq!(ids(&db), ["git-commit", "git-commit"]);
    }

    #[test]
    fn the_sweep_ignores_the_project_a_draft_names_and_is_idempotent() {
        let (_dir, db) = scratch();
        chat(&db, "alive");
        db.execute("INSERT INTO chat_drafts VALUES('/other/place','alive','x','[]',NULL,datetime('now','-90 days'))", []).unwrap();
        db.execute("INSERT INTO chat_drafts VALUES('/work/demo','deleted','x','[]',NULL,datetime('now'))", []).unwrap();
        assert_eq!(delete_orphaned(&db).unwrap(), 1);
        assert_eq!(delete_orphaned(&db).unwrap(), 0);
        assert_eq!(ids(&db), ["alive"]);
    }
}
