//! The project's side of Smart approvals, read on every call (settings change while a chat runs):
//! its folder, how strict its judge is, and what counts as production there. An unregistered folder
//! or unreadable settings give the defaults, which only ever ask more.
//! Exact port of `src/services/smart-approval/smart-approval-context.ts` (TS `76b70b9d1`).

use super::{
    classifier::{smart_facts, SmartContext, SmartFacts},
    hard_limits::ProductionMarkers,
    project_settings::{project_approval_settings_of, ProjectApprovalSettings},
    smart_call::{claude_smart_call, SmartCall},
    types::HardLimitHit,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;

#[allow(dead_code)] // Called by the chat socket from P1 family 3.
pub(crate) fn project_approval_settings(
    db: &Connection,
    project_path: Option<&str>,
) -> ProjectApprovalSettings {
    let defaults = || project_approval_settings_of(&json!({}));
    let Some(path) = project_path.filter(|p| !p.is_empty()) else { return defaults() };
    let row: rusqlite::Result<Option<Option<String>>> = db
        .query_row(
            "SELECT ps.extra FROM projects p LEFT JOIN project_settings ps ON ps.name=p.name WHERE p.path=?1",
            [path],
            |r| r.get(0),
        )
        .optional();
    match row {
        Ok(Some(extra)) => {
            let settings = extra
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .unwrap_or_else(|| json!({}));
            project_approval_settings_of(&settings)
        }
        _ => defaults(),
    }
}

/// `smartFacts(call, smartContextFor(projectPath, cwd))` with the server's own PPM folder.
pub(crate) fn smart_facts_for(
    call: &SmartCall,
    settings: &ProjectApprovalSettings,
    project_path: Option<&str>,
    cwd: Option<&str>,
    ppm_dir: Option<&Path>,
) -> SmartFacts {
    let production = ProductionMarkers {
        keywords: settings.production_keywords.clone(),
        hosts: settings.production_hosts.clone(),
    };
    let project_root = project_path.filter(|p| !p.is_empty());
    let cwd = cwd.filter(|c| !c.is_empty()).or(project_root);
    smart_facts(
        call,
        &SmartContext {
            project_root,
            cwd,
            production: Some(&production),
            home: None,
            ppm_dir,
            env: None,
        },
    )
}

/// The hard limits a Claude tool call hits in this project: what the Bypass hook asks about.
#[allow(dead_code)] // Called by the chat socket from P1 family 3.
pub(crate) fn claude_hard_limits(
    db: &Connection,
    tool: &str,
    input: &Value,
    project_path: Option<&str>,
    cwd: Option<&str>,
    ppm_dir: Option<&Path>,
) -> Vec<HardLimitHit> {
    let settings = project_approval_settings(db, project_path);
    let call = claude_smart_call(tool, input, cwd);
    smart_facts_for(&call, &settings, project_path, cwd, ppm_dir).hard_limits
}
