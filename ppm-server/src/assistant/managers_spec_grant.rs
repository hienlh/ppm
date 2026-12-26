//! Letting a project's manager chat approve specs. One writer for both ways the user allows it: the card the manager
//! chat shows (`specs/manager_actions.rs`) and the switch in Settings → PPM Assistant → Manager chats
//! (`POST /api/assistant/managers/{project}/spec-approvals`, ppm/269). Turning it off stays the PATCH.
use super::*;
use axum::http::{header, HeaderMap};

pub(crate) const GRANTED_ON_CARD: &str = "Allowed by the user on the card";
pub(crate) const GRANTED_IN_SETTINGS: &str = "Allowed by the user in Settings";

const NOT_FROM_AI: &str = "An AI chat cannot let a manager chat approve specs; the user turns it on in Settings";
const NOT_FROM_PPM: &str = "Only PPM's own page can turn this on";

/// Grants inside the caller's transaction. `false` when it was already granted: then nothing is written.
pub(crate) fn grant(
    db: &Connection,
    key: &str,
    session_id: &str,
    project_name: &str,
    reason: &str,
) -> rusqlite::Result<bool> {
    let changed = db.execute(
        "UPDATE manager_chats SET approves = 1 WHERE project_key = ?1 AND coalesce(approves, 0) = 0",
        [key],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    db.execute(
        "INSERT INTO manager_approvals
         (project_key, manager_session_id, spec_slug, action, phase, task_id, detail, summary, reason, at)
         VALUES (?1, ?2, '', 'grant', NULL, NULL, NULL, ?3, ?4, ?5)",
        params![
            key,
            session_id,
            format!("Allowed the manager chat to manage specs in {project_name}"),
            reason,
            jiff::Timestamp::now().as_millisecond()
        ],
    )?;
    Ok(true)
}

/// What every open page is told after a grant.
pub(crate) fn announce_grant(s: &Server, project_name: &str, managers: Vec<Value>) {
    super::announce(s, project_name, managers);
    let _ = s.events.send(
        json!({"type":"assistant:manager_spec_actions_changed","projectName":project_name}).to_string(),
    );
}

/// When and where the grant now in force was given: the newest grant or revoke row, only when it is a grant.
/// The second value is `None` for a reason this server does not write (imported data).
pub(super) fn granted_since(
    db: &Connection,
    key: &str,
) -> rusqlite::Result<Option<(i64, Option<&'static str>)>> {
    let newest = db
        .query_row(
            "SELECT action, reason, at FROM manager_approvals
             WHERE project_key = ?1 AND action IN ('grant', 'revoke') ORDER BY at DESC, id DESC LIMIT 1",
            [key],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
        )
        .optional()?;
    Ok(newest.filter(|(action, _, _)| action == "grant").map(|(_, reason, at)| {
        let by = match reason.as_str() {
            GRANTED_ON_CARD => Some("card"),
            GRANTED_IN_SETTINGS => Some("settings"),
            _ => None,
        };
        (at, by)
    }))
}

/// Why this request is not the user pressing the switch on PPM's own page, or `None`. Headers are not proof: a shell
/// holding the PPM token can forge them, which is why the path is also a hard limit for every chat's shell.
fn refused_caller(headers: &HeaderMap, ext: &axum::http::Extensions) -> Option<&'static str> {
    let value = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if crate::chat_cli_token::from_ai_chat(headers, ext) {
        return Some(NOT_FROM_AI);
    }
    let has_origin = value(header::ORIGIN.as_str()).is_some_and(|o| !o.is_empty());
    let other_site = value("sec-fetch-site").is_some_and(|v| v != "same-origin");
    if !has_origin || other_site || crate::ops::console_host::cross_origin(headers).is_some() {
        return Some(NOT_FROM_PPM);
    }
    None
}

pub(crate) async fn turn_on(
    State(s): State<Server>,
    Path(project): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Reply {
    if let Some(why) = refused_caller(&headers, &ext) {
        return Err(Failure(StatusCode::FORBIDDEN, why.to_owned()));
    }
    let s_db = s.clone();
    let name = project.clone();
    let managers = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let key = super::project_path(&tx, &name)?;
        let session: String = tx
            .query_row("SELECT session_id FROM manager_chats WHERE project_key = ?1", [&key], |r| r.get(0))
            .optional()?
            .ok_or_else(|| super::missing("That project has no manager chat".to_owned()))?;
        if !grant(&tx, &key, &session, &name, GRANTED_IN_SETTINGS)? {
            return Ok(None);
        }
        let managers = super::summaries(&tx, &s_db)?;
        tx.commit()?;
        Ok(Some(managers))
    })
    .await?;
    if let Some(managers) = managers {
        announce_grant(&s, &project, managers);
    }
    Ok(api::ok(json!({"updated": true})))
}

#[cfg(test)]
#[path = "managers_spec_grant_tests.rs"]
mod tests;
