//! SQLite CRUD for `jira_config`, `jira_watchers`, and `jira_watch_results`, plus token encryption.
use super::client::JiraCredentials;
use crate::api::Failure;
use crate::schedules::secrets;
use axum::http::StatusCode;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;

pub const JIRA_NO_TOKEN_MESSAGE: &str =
    "This Jira config has no API token: enter the API token again";

#[derive(Clone, Debug)]
pub struct JiraConfigRow {
    pub id: i64,
    pub project_id: i64,
    pub base_url: String,
    pub email: String,
    pub api_token_encrypted: String,
    pub created_at: String,
}

impl JiraConfigRow {
    pub fn to_api(&self) -> Value {
        json!({
            "id": self.id,
            "projectId": self.project_id,
            "baseUrl": self.base_url,
            "email": self.email,
            "hasToken": !self.api_token_encrypted.is_empty(),
            "createdAt": self.created_at,
        })
    }
}

#[derive(Clone, Debug)]
pub struct JiraWatcherRow {
    pub id: i64,
    pub jira_config_id: i64,
    pub name: String,
    pub jql: String,
    pub prompt_template: Option<String>,
    pub enabled: bool,
    pub mode: String,
    pub interval_ms: i64,
    pub last_polled_at: Option<String>,
    pub created_at: String,
}

impl JiraWatcherRow {
    pub fn to_api(&self) -> Value {
        json!({
            "id": self.id,
            "jiraConfigId": self.jira_config_id,
            "name": self.name,
            "jql": self.jql,
            "promptTemplate": self.prompt_template,
            "enabled": self.enabled,
            "mode": self.mode,
            "intervalMs": self.interval_ms,
            "lastPolledAt": self.last_polled_at,
            "createdAt": self.created_at,
        })
    }
}

#[derive(Clone, Debug)]
pub struct JiraWatchResultRow {
    pub id: i64,
    pub watcher_id: Option<i64>,
    pub issue_key: String,
    pub issue_summary: Option<String>,
    pub issue_updated: Option<String>,
    pub session_id: Option<String>,
    pub status: String,
    pub ai_summary: Option<String>,
    pub source: String,
    pub read_at: Option<String>,
    pub triggered_by: String,
    pub created_at: String,
}

impl JiraWatchResultRow {
    pub fn to_api(&self) -> Value {
        json!({
            "id": self.id,
            "watcherId": self.watcher_id,
            "issueKey": self.issue_key,
            "issueSummary": self.issue_summary,
            "issueUpdated": self.issue_updated,
            "sessionId": self.session_id,
            "status": self.status,
            "aiSummary": self.ai_summary,
            "source": self.source,
            "readAt": self.read_at,
            "triggeredBy": self.triggered_by,
            "createdAt": self.created_at,
        })
    }
}

fn map_config(r: &rusqlite::Row<'_>) -> rusqlite::Result<JiraConfigRow> {
    Ok(JiraConfigRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        base_url: r.get(2)?,
        email: r.get(3)?,
        api_token_encrypted: r.get(4)?,
        created_at: r.get(5)?,
    })
}

fn map_watcher(r: &rusqlite::Row<'_>) -> rusqlite::Result<JiraWatcherRow> {
    Ok(JiraWatcherRow {
        id: r.get(0)?,
        jira_config_id: r.get(1)?,
        name: r.get(2)?,
        jql: r.get(3)?,
        prompt_template: r.get(4)?,
        enabled: r.get::<_, i64>(5)? == 1,
        mode: r.get(6)?,
        interval_ms: r.get(7)?,
        last_polled_at: r.get(8)?,
        created_at: r.get(9)?,
    })
}

fn map_result(r: &rusqlite::Row<'_>) -> rusqlite::Result<JiraWatchResultRow> {
    Ok(JiraWatchResultRow {
        id: r.get(0)?,
        watcher_id: r.get(1)?,
        issue_key: r.get(2)?,
        issue_summary: r.get(3)?,
        issue_updated: r.get(4)?,
        session_id: r.get(5)?,
        status: r.get(6)?,
        ai_summary: r.get(7)?,
        source: r.get(8)?,
        read_at: r.get(9)?,
        triggered_by: r.get::<_, Option<String>>(10)?.unwrap_or_else(|| "auto".into()),
        created_at: r.get(11)?,
    })
}

pub fn list_projects_with_ids(db: &Connection) -> Result<Vec<Value>, Failure> {
    let mut st = db.prepare(
        "SELECT rowid, path, name, color, sort_order FROM projects ORDER BY sort_order, rowid",
    )?;
    let rows = st
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "path": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?,
                "color": r.get::<_, Option<String>>(3)?,
                "sort_order": r.get::<_, i64>(4)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get_config_by_project_id(
    db: &Connection,
    project_id: i64,
) -> Result<Option<JiraConfigRow>, Failure> {
    Ok(db
        .query_row(
            "SELECT id, project_id, base_url, email, api_token_encrypted, created_at FROM jira_config WHERE project_id = ?1",
            [project_id],
            map_config,
        )
        .optional()?)
}

pub fn get_config_by_id(db: &Connection, id: i64) -> Result<Option<JiraConfigRow>, Failure> {
    Ok(db
        .query_row(
            "SELECT id, project_id, base_url, email, api_token_encrypted, created_at FROM jira_config WHERE id = ?1",
            [id],
            map_config,
        )
        .optional()?)
}

pub fn get_all_configs(db: &Connection) -> Result<Vec<JiraConfigRow>, Failure> {
    let mut st = db.prepare(
        "SELECT id, project_id, base_url, email, api_token_encrypted, created_at FROM jira_config ORDER BY id",
    )?;
    let rows = st
        .query_map([], map_config)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn credentials_problem(db: &Connection, config_id: i64) -> String {
    match get_config_by_id(db, config_id) {
        Ok(Some(row)) => {
            if row.api_token_encrypted.is_empty() {
                JIRA_NO_TOKEN_MESSAGE.to_string()
            } else {
                "Failed to decrypt the API token".to_string()
            }
        }
        _ => "Invalid config".to_string(),
    }
}

pub enum TokenAction<'a> {
    Replace(&'a str),
    Clear,
    Keep,
}

pub fn upsert_config(
    db: &Connection,
    home: &Path,
    project_id: i64,
    base_url: &str,
    email: &str,
    action: TokenAction<'_>,
) -> Result<JiraConfigRow, Failure> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE rowid = ?1)",
        [project_id],
        |r| r.get(0),
    )?;
    if !exists {
        return Err(Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "FOREIGN KEY constraint failed".into(),
        ));
    }
    match action {
        TokenAction::Clear => {
            db.execute(
                "UPDATE jira_config SET base_url = ?1, email = ?2, api_token_encrypted = '' WHERE project_id = ?3",
                params![base_url, email, project_id],
            )?;
        }
        TokenAction::Replace(plain) => {
            let encrypted = secrets::encrypt(home, plain).map_err(|e| {
                Failure(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to encrypt token: {e}"),
                )
            })?;
            db.execute(
                "INSERT INTO jira_config (project_id, base_url, email, api_token_encrypted)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(project_id) DO UPDATE SET
                   base_url = excluded.base_url,
                   email = excluded.email,
                   api_token_encrypted = excluded.api_token_encrypted",
                params![project_id, base_url, email, encrypted],
            )?;
        }
        TokenAction::Keep => {
            db.execute(
                "UPDATE jira_config SET base_url = ?1, email = ?2 WHERE project_id = ?3",
                params![base_url, email, project_id],
            )?;
        }
    }
    get_config_by_project_id(db, project_id)?
        .ok_or_else(|| Failure(StatusCode::INTERNAL_SERVER_ERROR, "Config missing after upsert".into()))
}

pub fn delete_config(db: &Connection, project_id: i64) -> Result<(bool, Vec<i64>), Failure> {
    let watcher_ids: Vec<i64> = {
        let mut st = db.prepare(
            "SELECT w.id FROM jira_watchers w JOIN jira_config c ON c.id = w.jira_config_id WHERE c.project_id = ?1",
        )?;
        let out = st
            .query_map([project_id], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out
    };
    let n = db.execute("DELETE FROM jira_config WHERE project_id = ?1", [project_id])?;
    Ok((n > 0, watcher_ids))
}

pub fn get_decrypted_credentials(
    db: &Connection,
    home: &Path,
    config_id: i64,
) -> Option<JiraCredentials> {
    let row = get_config_by_id(db, config_id).ok()??;
    if row.api_token_encrypted.is_empty() {
        return None;
    }
    let token = secrets::decrypt(home, &row.api_token_encrypted).ok()?;
    Some(JiraCredentials {
        base_url: row.base_url,
        email: row.email,
        token,
    })
}

pub fn create_watcher(
    db: &Connection,
    config_id: i64,
    name: &str,
    jql: &str,
    prompt_template: Option<&str>,
    interval_ms: i64,
    mode: &str,
) -> Result<JiraWatcherRow, Failure> {
    let row = db.query_row(
        "INSERT INTO jira_watchers (jira_config_id, name, jql, prompt_template, interval_ms, mode)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         RETURNING id, jira_config_id, name, jql, prompt_template, enabled, mode, interval_ms, last_polled_at, created_at",
        params![config_id, name, jql, prompt_template, interval_ms, mode],
        map_watcher,
    )?;
    Ok(row)
}

#[derive(Default)]
pub struct WatcherPatch {
    pub name: Option<String>,
    pub jql: Option<String>,
    pub prompt_template: Option<Option<String>>,
    pub interval_ms: Option<i64>,
    pub enabled: Option<bool>,
    pub mode: Option<String>,
}

pub fn update_watcher(
    db: &Connection,
    id: i64,
    patch: WatcherPatch,
) -> Result<Option<JiraWatcherRow>, Failure> {
    let mut sets: Vec<&str> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(v) = patch.name {
        sets.push("name = ?");
        vals.push(rusqlite::types::Value::Text(v));
    }
    if let Some(v) = patch.jql {
        sets.push("jql = ?");
        vals.push(rusqlite::types::Value::Text(v));
    }
    if let Some(v) = patch.prompt_template {
        sets.push("prompt_template = ?");
        vals.push(match v {
            Some(s) => rusqlite::types::Value::Text(s),
            None => rusqlite::types::Value::Null,
        });
    }
    if let Some(v) = patch.interval_ms {
        sets.push("interval_ms = ?");
        vals.push(rusqlite::types::Value::Integer(v));
    }
    if let Some(v) = patch.enabled {
        sets.push("enabled = ?");
        vals.push(rusqlite::types::Value::Integer(if v { 1 } else { 0 }));
    }
    if let Some(v) = patch.mode {
        sets.push("mode = ?");
        vals.push(rusqlite::types::Value::Text(v));
    }
    if !sets.is_empty() {
        vals.push(rusqlite::types::Value::Integer(id));
        let sql = format!("UPDATE jira_watchers SET {} WHERE id = ?", sets.join(", "));
        db.execute(&sql, rusqlite::params_from_iter(vals))?;
    }
    get_watcher_by_id(db, id)
}

pub fn delete_watcher(db: &Connection, id: i64) -> Result<bool, Failure> {
    let n = db.execute("DELETE FROM jira_watchers WHERE id = ?1", [id])?;
    Ok(n > 0)
}

pub fn get_watcher_by_id(db: &Connection, id: i64) -> Result<Option<JiraWatcherRow>, Failure> {
    Ok(db
        .query_row(
            "SELECT id, jira_config_id, name, jql, prompt_template, enabled, mode, interval_ms, last_polled_at, created_at FROM jira_watchers WHERE id = ?1",
            [id],
            map_watcher,
        )
        .optional()?)
}

pub fn get_watchers_by_config_id(
    db: &Connection,
    config_id: i64,
) -> Result<Vec<JiraWatcherRow>, Failure> {
    let mut st = db.prepare(
        "SELECT id, jira_config_id, name, jql, prompt_template, enabled, mode, interval_ms, last_polled_at, created_at FROM jira_watchers WHERE jira_config_id = ?1 ORDER BY id",
    )?;
    let rows = st
        .query_map([config_id], map_watcher)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get_all_enabled_watchers(db: &Connection) -> Result<Vec<JiraWatcherRow>, Failure> {
    let mut st = db.prepare(
        "SELECT id, jira_config_id, name, jql, prompt_template, enabled, mode, interval_ms, last_polled_at, created_at FROM jira_watchers WHERE enabled = 1",
    )?;
    let rows = st
        .query_map([], map_watcher)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn insert_result(
    db: &Connection,
    watcher_id: Option<i64>,
    issue_key: &str,
    issue_summary: Option<&str>,
    issue_updated: Option<&str>,
    source: &str,
    triggered_by: &str,
) -> Result<(bool, Option<i64>), Failure> {
    let res = db.query_row(
        "INSERT INTO jira_watch_results (watcher_id, issue_key, issue_summary, issue_updated, source, triggered_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
        params![watcher_id, issue_key, issue_summary, issue_updated, source, triggered_by],
        |r| r.get::<_, i64>(0),
    );
    match res {
        Ok(id) => Ok((true, Some(id))),
        Err(e) if e.to_string().contains("UNIQUE constraint") => {
            let resurrected = db
                .query_row(
                    "UPDATE jira_watch_results
                     SET deleted = 0, status = 'pending', session_id = NULL, ai_summary = NULL,
                         read_at = NULL, triggered_by = ?1, source = ?2, created_at = datetime('now')
                     WHERE watcher_id IS ?3 AND issue_key = ?4 AND issue_updated IS ?5 AND deleted = 1
                     RETURNING id",
                    params![triggered_by, source, watcher_id, issue_key, issue_updated],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?;
            if let Some(id) = resurrected {
                Ok((true, Some(id)))
            } else {
                Ok((false, None))
            }
        }
        Err(e) => Err(e.into()),
    }
}

pub fn update_result_status(
    db: &Connection,
    result_id: i64,
    status: &str,
    session_id: Option<&str>,
    ai_summary: Option<&str>,
) -> Result<(), Failure> {
    let mut sets = vec!["status = ?"];
    let mut vals: Vec<rusqlite::types::Value> = vec![rusqlite::types::Value::Text(status.into())];
    if let Some(sid) = session_id {
        sets.push("session_id = ?");
        vals.push(rusqlite::types::Value::Text(sid.into()));
    }
    if let Some(sum) = ai_summary {
        sets.push("ai_summary = ?");
        vals.push(rusqlite::types::Value::Text(sum.into()));
    }
    vals.push(rusqlite::types::Value::Integer(result_id));
    let sql = format!(
        "UPDATE jira_watch_results SET {} WHERE id = ?",
        sets.join(", ")
    );
    db.execute(&sql, rusqlite::params_from_iter(vals))?;
    Ok(())
}

pub fn get_results(
    db: &Connection,
    watcher_id: Option<i64>,
    status: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<Vec<JiraWatchResultRow>, Failure> {
    let mut clauses = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(wid) = watcher_id {
        clauses.push("watcher_id = ?");
        vals.push(rusqlite::types::Value::Integer(wid));
    }
    if let Some(st) = status {
        clauses.push("status = ?");
        vals.push(rusqlite::types::Value::Text(st.into()));
    }
    clauses.push("deleted = 0");
    let where_clause = format!("WHERE {}", clauses.join(" AND "));
    vals.push(rusqlite::types::Value::Integer(limit));
    vals.push(rusqlite::types::Value::Integer(offset));
    let sql = format!(
        "SELECT id, watcher_id, issue_key, issue_summary, issue_updated, session_id, status, ai_summary, source, read_at, triggered_by, created_at
         FROM jira_watch_results {where_clause} ORDER BY created_at DESC LIMIT ? OFFSET ?"
    );
    let mut st = db.prepare(&sql)?;
    let rows = st
        .query_map(rusqlite::params_from_iter(vals), map_result)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get_result_by_id(
    db: &Connection,
    id: i64,
) -> Result<Option<JiraWatchResultRow>, Failure> {
    Ok(db
        .query_row(
            "SELECT id, watcher_id, issue_key, issue_summary, issue_updated, session_id, status, ai_summary, source, read_at, triggered_by, created_at
             FROM jira_watch_results WHERE id = ?1",
            [id],
            map_result,
        )
        .optional()?)
}

pub fn soft_delete_result(db: &Connection, id: i64) -> Result<bool, Failure> {
    let n = db.execute("UPDATE jira_watch_results SET deleted = 1 WHERE id = ?1", [id])?;
    Ok(n > 0)
}

pub fn get_watcher_stats(db: &Connection) -> Result<Value, Failure> {
    let mut st = db.prepare(
        "SELECT status, COUNT(*) FROM jira_watch_results WHERE deleted = 0 GROUP BY status",
    )?;
    let mut pending = 0i64;
    let mut queued = 0i64;
    let mut running = 0i64;
    let mut done = 0i64;
    let mut failed = 0i64;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    for r in rows {
        let (k, c) = r?;
        match k.as_str() {
            "pending" => pending = c,
            "queued" => queued = c,
            "running" => running = c,
            "done" => done = c,
            "failed" => failed = c,
            _ => {}
        }
    }
    Ok(json!({
        "pending": pending,
        "queued": queued,
        "running": running,
        "done": done,
        "failed": failed,
    }))
}

pub fn mark_result_read(db: &Connection, id: i64) -> Result<bool, Failure> {
    let n = db.execute(
        "UPDATE jira_watch_results SET read_at = datetime('now') WHERE id = ?1 AND read_at IS NULL",
        [id],
    )?;
    Ok(n > 0)
}

pub fn get_unread_count(db: &Connection) -> Result<i64, Failure> {
    Ok(db.query_row(
        "SELECT COUNT(*) FROM jira_watch_results WHERE status = 'done' AND read_at IS NULL AND deleted = 0",
        [],
        |r| r.get(0),
    )?)
}

pub fn reset_zombie_results(db: &Connection) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE jira_watch_results SET status = 'failed', ai_summary = 'Server restarted during debug'
         WHERE status IN ('running', 'queued') AND deleted = 0",
        [],
    )
}

pub fn resolve_project_for_result(db: &Connection, result_id: i64) -> Option<(String, String)> {
    db.query_row(
        "SELECT p.path, p.name FROM jira_watch_results r
         JOIN jira_watchers w ON w.id = r.watcher_id
         JOIN jira_config c ON c.id = w.jira_config_id
         JOIN projects p ON p.rowid = c.project_id
         WHERE r.id = ?1",
        [result_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )
    .optional()
    .ok()
    .flatten()
}

pub fn resolve_watcher_for_result(db: &Connection, result_id: i64) -> Option<JiraWatcherRow> {
    db.query_row(
        "SELECT w.id, w.jira_config_id, w.name, w.jql, w.prompt_template, w.enabled, w.mode, w.interval_ms, w.last_polled_at, w.created_at
         FROM jira_watch_results r
         JOIN jira_watchers w ON w.id = r.watcher_id
         WHERE r.id = ?1",
        [result_id],
        map_watcher,
    )
    .optional()
    .ok()
    .flatten()
}
