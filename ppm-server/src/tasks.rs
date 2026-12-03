mod config;
mod decide;
mod detail;
mod history;
mod input;
mod lifecycle;
pub(crate) mod list;
pub(crate) mod mcp_create;
mod mcp_format;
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
