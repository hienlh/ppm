pub(crate) mod child_check;
mod config;
mod decide;
mod detail;
mod history;
mod input;
mod lifecycle;
pub(crate) mod list;
pub(crate) mod mcp_create;
mod mcp_format;
mod member_name;
mod mcp_scope;
pub(crate) mod mcp_tools;
pub(crate) mod store;
pub(crate) mod unattended_card;
pub(crate) mod wake;
pub(crate) mod wake_budget;
pub(crate) mod write;
use crate::{api, Server};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

pub(crate) fn manager_assigned(db: &Connection, key: &str, now: i64) -> Result<(), api::Failure> {
    db.execute("INSERT OR IGNORE INTO task_projects(project_key,project_path) VALUES(?1,?1)", [key])?;
    config::seed(db,key)?;
    db.execute("UPDATE task_projects SET manager_news_history_id=(SELECT coalesce(max(id),0) FROM task_history),
        manager_news_at=?2,enabled=1,enabled_by=CASE WHEN enabled=0 THEN 'manager_assign' ELSE enabled_by END,
        enabled_changed_at=CASE WHEN enabled=0 THEN ?2 ELSE enabled_changed_at END WHERE project_key=?1",
        rusqlite::params![key,now])?;
    Ok(())
}

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/tasks", get(list::list).post(write::create))
        .route("/api/tasks/{id}", get(detail::read).patch(write::patch))
        .route(
            "/api/tasks/{id}/close",
            axum::routing::post(lifecycle::close),
        )
        .route(
            "/api/tasks/{id}/reopen",
            axum::routing::post(lifecycle::reopen),
        )
        .route(
            "/api/tasks/{id}/start-chat",
            axum::routing::post(write::start_chat),
        )
        .route("/api/tasks/link-states", get(detail::links))
        .route(
            "/api/tasks/notify-manager",
            axum::routing::post(wake::notify_manager),
        )
        .route("/api/tasks/{id}/history", get(history::read))
        .route(
            "/api/tasks/history/{id}/undo",
            axum::routing::post(history::undo),
        )
        .route(
            "/api/tasks/{id}/links",
            axum::routing::post(write::add_link),
        )
        .route(
            "/api/tasks/{id}/links/{link}",
            axum::routing::delete(write::remove_link),
        )
        .route(
            "/api/tasks/{id}/reorder",
            axum::routing::post(write::reorder),
        )
        .route(
            "/api/tasks/{id}/decide",
            axum::routing::post(decide::decide),
        )
        .route("/api/tasks/projects", get(projects))
        .route(
            "/api/tasks/projects/{name}/settings",
            get(settings).put(config::save),
        )
}

fn summary(db: &Connection, name: &str, key: &str) -> rusqlite::Result<Value> {
    let has_manager: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)",
        [key],
        |r| r.get(0),
    )?;
    let enabled = db
        .query_row(
            "SELECT enabled FROM task_projects WHERE project_key=?",
            [key],
            |r| r.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);
    let (open, now, snoozed) = db.query_row(
        "WITH visible AS (
          SELECT t.urgency, t.due_date,
            ((t.snoozed_until IS NOT NULL OR t.snooze_until_change)
              AND (t.snoozed_until IS NULL OR t.snoozed_until > ?2)
              AND NOT (t.snooze_until_change AND EXISTS (
                SELECT 1 FROM task_links l JOIN task_link_state s ON s.kind=l.kind AND s.ref=l.ref
                WHERE l.task_id=t.id AND l.kind IN ('pr','jira') AND s.project_key=t.project_key
                AND s.snooze_changed_at > coalesce(t.snoozed_at,0)))) AS snoozed
          FROM tasks t LEFT JOIN task_statuses st ON st.id=t.status_id
          WHERE ?3 AND t.project_key=?1 AND t.deleted_at IS NULL AND coalesce(st.base_group,'') <> 'closed'
        ) SELECT count(*) FILTER (WHERE NOT snoozed),
          count(*) FILTER (WHERE NOT snoozed AND (urgency='now' OR due_date<=?2)),
          count(*) FILTER (WHERE snoozed) FROM visible",
        rusqlite::params![key,jiff::Zoned::now().date().to_string(),enabled],
        |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?)),
    )?;
    Ok(
        json!({"name":name,"projectKey":key,"enabled":enabled,"hasManager":has_manager,"open":open,"now":now,"snoozed":snoozed}),
    )
}

async fn projects(State(s): State<Server>) -> api::Reply {
    api::db(s, |db| {
        let mut q = db.prepare("SELECT name,path FROM projects ORDER BY sort_order,rowid")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut data = Vec::new();
        for row in rows {
            let (name, key) = row?;
            data.push(summary(db, &name, &key)?);
        }
        Ok(api::ok(json!(data)))
    })
    .await
}

fn config_rows(db: &Connection, sql: &str, key: &str) -> Result<Vec<Value>, api::Failure> {
    let mut query = db.prepare(sql)?;
    let rows = query.query_map([key], |r| r.get::<_, String>(0))?;
    rows.map(|s| Ok(serde_json::from_str(&s?)?)).collect()
}

async fn settings(
    State(s): State<Server>,
    Path(name): Path<String>,
) -> Result<(StatusCode, Json<Value>), api::Failure> {
    api::db(s,move |db| {
        let Some(key)=db.query_row("SELECT path FROM projects WHERE name=?",[&name],|r| r.get::<_,String>(0)).optional()? else {
            return Ok((StatusCode::NOT_FOUND,Json(json!({"ok":false,"code":"project_not_found","error":format!("No PPM project named {name}")}))));
        };
        Ok((StatusCode::OK,api::ok(settings_of(db,&name,&key)?)))
    }).await
}

fn settings_of(db: &Connection, name: &str, key: &str) -> Result<Value, api::Failure> {
    let mut project = summary(db, name, key)?;
    let (by, interval) = db
        .query_row(
            "SELECT enabled_by,check_interval_min FROM task_projects WHERE project_key=?",
            [key],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
        .unwrap_or((None, 30));
    project["enabledBy"] = json!(by);
    project["checkIntervalMin"] = json!(interval);
    let statuses = config_rows(db, STATUSES, key)?;
    let members = config_rows(db, MEMBERS, key)?;
    let fields = config_rows(db, FIELDS, key)?;
    Ok(json!({"project":project,"statuses":statuses,"members":members,"fieldDefs":fields}))
}

const STATUSES: &str = "SELECT json_object('id',id,'projectKey',project_key,'name',name,'baseGroup',base_group,'closedAs',closed_as,'position',position) FROM task_statuses WHERE project_key=? ORDER BY position,name";

const MEMBERS: &str = "SELECT json_object('id',id,'projectKey',project_key,'name',name,'jiraAccountId',jira_account_id,'githubLogin',github_login,'slackUserId',slack_user_id,'position',position,'archivedAt',archived_at) FROM task_members WHERE project_key=? ORDER BY position,name";

const FIELDS: &str = "SELECT json_object('projectKey',project_key,'key',key,'label',label,'type',type,'options',json(CASE WHEN json_valid(options_json) THEN options_json END),'position',position) FROM task_field_defs WHERE project_key=? ORDER BY position,key";

/// Chat session resolved through the same provider alias folding (`codex_sessions.thread_id`,
/// `antigravity_sessions.acp_id`, `cursor_sessions.cli_id`) as the rest of `ppm-server`.
pub(super) struct ChatSessionInfo {
    pub row_id: String,
    pub live_id: String,
    pub project: Option<String>,
    pub project_path: Option<String>,
    pub title: Option<String>,
    pub provider_id: String,
    pub is_design: bool,
}

pub(super) fn resolve_chat_session(
    db: &Connection,
    id: &str,
) -> rusqlite::Result<Option<ChatSessionInfo>> {
    db.query_row(
        "SELECT s.id,
                coalesce(c.thread_id, ag.acp_id, cur.cli_id, s.id),
                s.project,
                p.path,
                coalesce(
                    nullif((SELECT title FROM session_titles WHERE session_id = coalesce(c.thread_id, ag.acp_id, cur.cli_id, s.id)), ''),
                    nullif((SELECT title FROM session_titles WHERE session_id = s.id), ''),
                    nullif(s.title, '')
                ),
                CASE
                    WHEN c.id IS NOT NULL THEN 'codex'
                    WHEN ag.id IS NOT NULL THEN 'antigravity'
                    WHEN cur.id IS NOT NULL THEN 'cursor'
                    WHEN o.provider IS NOT NULL AND o.provider <> '' THEN o.provider
                    ELSE 'claude'
                END,
                EXISTS(
                    SELECT 1 FROM session_designs d
                    WHERE d.session_id = s.id
                       OR d.session_id = coalesce(c.thread_id, ag.acp_id, cur.cli_id, s.id)
                )
         FROM chat_sessions s
         LEFT JOIN projects p ON p.name = s.project
         LEFT JOIN codex_sessions c ON c.id = s.id
         LEFT JOIN antigravity_sessions ag ON ag.id = s.id
         LEFT JOIN cursor_sessions cur ON cur.id = s.id
         LEFT JOIN other_chat_providers o ON o.id = s.id
         WHERE s.id = ?1 OR c.thread_id = ?1 OR ag.acp_id = ?1 OR cur.cli_id = ?1
         LIMIT 1",
        [id],
        |r| {
            Ok(ChatSessionInfo {
                row_id: r.get(0)?,
                live_id: r.get(1)?,
                project: r.get(2)?,
                project_path: r.get(3)?,
                title: r.get(4)?,
                provider_id: r.get(5)?,
                is_design: r.get(6)?,
            })
        },
    )
    .optional()
}

pub(super) fn session_phase(
    chats: &crate::chat::socket::Chats,
    project: &str,
    row_id: &str,
    live_id: &str,
) -> Value {
    let phase = chats.phase(project, live_id);
    if phase["running"] == true || phase["phase"] == "waiting_approval" || row_id == live_id {
        return phase;
    }
    chats.phase(project, row_id)
}

pub(super) fn session_state_label(phase: &Value) -> &'static str {
    if phase["phase"] == "waiting_approval" {
        "waiting_card"
    } else if phase["running"] == true {
        "running"
    } else {
        "idle"
    }
}

#[cfg(test)]
mod alias_tests {
    use super::*;
    use rusqlite::params;

    #[test]
    fn resolves_migrated_codex_antigravity_cursor_working_sessions_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        let chats = crate::chat::socket::Chats::default();

        db.execute(
            "INSERT INTO projects(name,path,sort_order,image,filters) VALUES('alpha','/proj/alpha',0,NULL,'{}')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO task_projects(project_key,project_path,enabled,enabled_by) VALUES('/proj/alpha','/proj/alpha',1,'user')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO task_statuses(id,project_key,name,base_group) VALUES('st-open','/proj/alpha','To do','not_started')",
            [],
        )
        .unwrap();

        // Migrated Codex session: row_id = orig-codex, live_id = thread-codex.
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES('orig-codex','alpha','Fallback Codex','2026-12-03T00:00:00Z')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO codex_sessions(id,thread_id) VALUES('orig-codex','thread-codex')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO session_titles(session_id,title) VALUES('thread-codex','Codex Migrated')",
            [],
        )
        .unwrap();

        // Migrated Antigravity session: row_id = orig-ag, live_id = acp-ag.
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES('orig-ag','alpha','Fallback AG','2026-12-03T00:00:00Z')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO other_chat_providers(id,provider) VALUES('orig-ag','antigravity')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO antigravity_sessions(id,acp_id) VALUES('orig-ag','acp-ag')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO session_titles(session_id,title) VALUES('acp-ag','Antigravity Migrated')",
            [],
        )
        .unwrap();

        // Migrated Cursor session: row_id = orig-cur, live_id = cli-cur.
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES('orig-cur','alpha','Cursor Migrated','2026-12-03T00:00:00Z')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO other_chat_providers(id,provider) VALUES('orig-cur','cursor')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO cursor_sessions(id,cli_id) VALUES('orig-cur','cli-cur')",
            [],
        )
        .unwrap();

        // Tasks referencing live IDs AND pre-migration orig IDs.
        let ins = "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,working_session_id,handed_off_at,created_at,updated_at) VALUES(?1,'/proj/alpha',?2,?3,'st-open','today','must',?4,1000,1000,1000)";
        db.execute(ins, params!["t-codex-live", 1, "Codex live", "thread-codex"]).unwrap();
        db.execute(ins, params!["t-ag-live", 2, "AG live", "acp-ag"]).unwrap();
        db.execute(ins, params!["t-codex-orig", 3, "Codex orig", "orig-codex"]).unwrap();
        db.execute(ins, params!["t-ag-orig", 4, "AG orig", "orig-ag"]).unwrap();
        db.execute(ins, params!["t-cur-live", 5, "Cursor live", "cli-cur"]).unwrap();

        // Child check stored under pre-migration orig-ag matches task referencing acp-ag.
        db.execute(
            "INSERT INTO task_child_checks(task_id,session_id,state,checked_at,last_progress_at) VALUES('t-ag-live','orig-ag','running',2000,1500)",
            [],
        )
        .unwrap();

        // Session links pointing at migrated IDs.
        db.execute(
            "INSERT INTO task_links(task_id,kind,ref,label,position,added_at) VALUES('t-ag-live','session','acp-ag',NULL,0,1000)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO task_links(task_id,kind,ref,label,position,added_at) VALUES('t-ag-live','session','orig-codex',NULL,1,1001)",
            [],
        )
        .unwrap();

        let t_codex = list::one_at(&db, &chats, "t-codex-live", "2026-12-03").unwrap().unwrap();
        assert_eq!(t_codex["workingSessionId"], "thread-codex");
        assert_eq!(
            t_codex["workingSession"],
            json!({"kind":"session","session":{"sessionId":"thread-codex","title":"Codex Migrated","providerId":"codex","state":"idle","check":null}})
        );

        let t_codex_orig = list::one_at(&db, &chats, "t-codex-orig", "2026-12-03").unwrap().unwrap();
        assert_eq!(t_codex_orig["workingSessionId"], "thread-codex");
        assert_eq!(t_codex_orig["workingSession"]["session"]["sessionId"], "thread-codex");
        assert_eq!(t_codex_orig["workingSession"]["session"]["providerId"], "codex");
        assert_eq!(t_codex_orig["workingSession"]["session"]["title"], "Codex Migrated");

        let t_ag = list::one_at(&db, &chats, "t-ag-live", "2026-12-03").unwrap().unwrap();
        assert_eq!(t_ag["workingSessionId"], "acp-ag");
        assert_eq!(
            t_ag["workingSession"],
            json!({"kind":"session","session":{"sessionId":"acp-ag","title":"Antigravity Migrated","providerId":"antigravity","state":"idle","check":{"state":"running","since":1500,"lastProgressAt":1500}}})
        );

        let t_ag_orig = list::one_at(&db, &chats, "t-ag-orig", "2026-12-03").unwrap().unwrap();
        assert_eq!(t_ag_orig["workingSessionId"], "acp-ag");
        assert_eq!(t_ag_orig["workingSession"]["session"]["providerId"], "antigravity");
        assert_eq!(t_ag_orig["workingSession"]["session"]["title"], "Antigravity Migrated");

        let t_cur = list::one_at(&db, &chats, "t-cur-live", "2026-12-03").unwrap().unwrap();
        assert_eq!(t_cur["workingSession"]["session"]["providerId"], "cursor");
        assert_eq!(t_cur["workingSession"]["session"]["title"], "Cursor Migrated");
        assert_eq!(t_cur["workingSession"]["session"]["state"], "idle");

        // Link states resolve both migrated Antigravity and Codex aliases.
        let links = detail::link_states(&db, &chats, &t_ag).unwrap();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0]["state"]["sessionId"], "acp-ag");
        assert_eq!(links[0]["state"]["providerId"], "antigravity");
        assert_eq!(links[0]["state"]["title"], "Antigravity Migrated");
        assert_eq!(links[0]["state"]["state"], "idle");
        assert_eq!(links[1]["state"]["sessionId"], "thread-codex");
        assert_eq!(links[1]["state"]["providerId"], "codex");
        assert_eq!(links[1]["state"]["title"], "Codex Migrated");
        assert_eq!(links[1]["state"]["state"], "idle");

        // A row the reference wrote: its times may carry a fraction (a subagent file's mtime) and read as whole ms.
        db.execute("UPDATE task_child_checks SET checked_at=2000.75,last_progress_at=1500.5 WHERE task_id='t-ag-live'", []).unwrap();
        let t_ag_ts = list::one_at(&db, &chats, "t-ag-live", "2026-12-03").unwrap().unwrap();
        assert_eq!(t_ag_ts["workingSession"]["session"]["check"], json!({"state":"running","since":1500,"lastProgressAt":1500}));

        // input::normalize accepts orig or live aliases and canonicalizes to live_id.
        let norm_ag = input::normalize(
            &db,
            "/proj/alpha",
            &json!({"workingSessionId": "orig-ag"}),
            &t_codex,
            3000,
        )
        .unwrap();
        assert_eq!(norm_ag[0], ("workingSessionId".into(), json!("acp-ag")));
        let norm_codex = input::normalize(
            &db,
            "/proj/alpha",
            &json!({"workingSessionId": "thread-codex"}),
            &t_ag,
            3000,
        )
        .unwrap();
        assert_eq!(norm_codex[0], ("workingSessionId".into(), json!("thread-codex")));

        // store::session_info resolves migrated Antigravity session.
        let info = store::session_info(&db, "acp-ag").unwrap();
        assert_eq!(info.provider_id, "antigravity");
        assert_eq!(info.title, "Antigravity Migrated");
    }
}
