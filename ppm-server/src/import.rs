use crate::storage::{self, Result};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use std::{fs, path::Path};

fn select(v: &Value, keys: &[&str]) -> Value {
    let mut out = json!({});
    for key in keys {
        if let Some(x) = v.get(key) {
            if x.is_string() || x.is_boolean() || x.is_number() {
                out[key] = x.clone();
            }
        }
    }
    out
}

fn strings(v: &Value) -> Value {
    Value::Array(
        v.as_array()
            .into_iter()
            .flatten()
            .filter(|x| x.is_string())
            .cloned()
            .collect(),
    )
}

fn filters(v: &Value) -> Value {
    let mut out = select(v, &["useIgnoreFiles"]);
    for k in ["filesExclude", "searchExclude"] {
        if v[k].is_array() {
            out[k] = strings(&v[k]);
        }
    }
    out
}

fn panel(v: &Value) -> Value {
    let mut p = select(v, &["id", "activeTabId"]);
    if p.get("activeTabId").is_none() {
        p["activeTabId"] = Value::Null;
    }
    p["tabHistory"] = strings(&v["tabHistory"]);
    p["tabs"] = Value::Array(
        v["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| {
                let mut tab = select(
                    t,
                    &["id", "type", "title", "projectId", "closable", "pinned"],
                );
                tab["metadata"] = select(
                    &t["metadata"],
                    &["filePath", "path", "sessionId", "projectName", "language"],
                );
                tab
            })
            .collect(),
    );
    p
}

fn layout(v: &Value) -> Value {
    let mut out = select(v, &["focusedPanelId"]);
    out["grid"] = Value::Array(
        v["grid"]
            .as_array()
            .into_iter()
            .flatten()
            .map(strings)
            .collect(),
    );
    out["panels"] = json!({});
    if let Some(panels) = v["panels"].as_object() {
        for (id, p) in panels {
            out["panels"][id] = panel(p);
        }
    }
    if v["dock"].is_object() {
        out["dock"] = select(&v["dock"], &["visible", "height"]);
    }
    if v["dockPanel"].is_object() {
        out["dockPanel"] = panel(&v["dockPanel"]);
    }
    out
}

pub(crate) fn config(key: &str, v: Value) -> Value {
    match key {
        "files.exclude" | "files.searchExclude" => strings(&v),
        "files.useIgnoreFiles" => json!(v.as_bool().unwrap_or(true)),
        "theme" => select(&v, &["style", "mode", "customThemeId"]),
        "ui_prefs" => {
            let mut out = select(
                &v,
                &[
                    "wordWrap",
                    "inlineBlame",
                    "gutterChanges",
                    "diffSideBySide",
                    "designWindows",
                    "tabWrap",
                    "sidebarCollapsed",
                    "remoteDesktopStatsVisible",
                    "remoteDesktopWarningDismissed",
                    "keepScreenAwake",
                    "sidebarWidth",
                    "gitStatusViewMode",
                    "chatHistoryViewMode",
                    "editorTabStyle",
                    "sidebarActiveTab",
                    "jiraEnabled",
                    "explorerSkin",
                    "projectSortMode",
                ],
            );
            for k in ["sidebarTabOrder", "mcpSignInDismissed"] {
                if v[k].is_array() {
                    out[k] = strings(&v[k]);
                }
            }
            if let Some(recent) = v["recentOpen"].as_object() {
                out["recentOpen"] = Value::Object(
                    recent
                        .iter()
                        .filter(|(_, v)| v.is_number())
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                );
            }
            out
        }
        "notifications" => {
            let mut out = select(&v, &["delay_seconds", "telegram", "ntfy"]);
            out["events"] = select(
                &v["events"],
                &[
                    "done",
                    "approval_request",
                    "question",
                    "collab_approval",
                    "schedule",
                    "schedule_created",
                    "jira",
                    "design_review",
                    "spec_review",
                    "extension",
                    "memory",
                ],
            );
            out
        }
        "ai" => {
            let mut out = select(
                &v,
                &[
                    "default_provider",
                    "new_chat_provider_mode",
                    "share_provider_context",
                    "tab_tools",
                    "hide_builtin_cron",
                    "resume_recovery",
                    "leftover_processes_idle_minutes",
                    "memory_warn_free_gb",
                    "memory_block_free_gb",
                    "idle_cli_release_minutes",
                ],
            );
            for id in ["claude", "codex", "cursor", "antigravity"] {
                if v["providers"][id].is_object() {
                    out["providers"][id] = select(
                        &v["providers"][id],
                        &[
                            "type",
                            "model",
                            "permission_mode",
                            "effort",
                            "max_turns",
                            "max_budget_usd",
                            "thinking_budget_tokens",
                            "agent_teams",
                            "context_1m",
                            "inherit_claude_mcp",
                        ],
                    );
                }
            }
            out
        }
        _ => Value::Null,
    }
}

pub fn newest(backup_dir: &Path, home: &Path) -> Result<usize> {
    let mut newest = None;
    for entry in fs::read_dir(backup_dir)? {
        let e = entry?;
        if e.file_type()?.is_file() && e.path().extension().is_some_and(|x| x == "db") {
            let key = (e.metadata()?.modified()?, e.path());
            if newest.as_ref().is_none_or(|last| &key > last) {
                newest = Some(key);
            }
        }
    }
    let (_, path) = newest.ok_or("no database snapshots found")?;
    let temporary = tempfile::tempdir()?;
    let copy = temporary.path().join("snapshot.db");
    fs::copy(path, &copy)?;
    let source = Connection::open_with_flags(copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    source.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
    let mut dest = storage::open(home)?;
    let tx = dest.transaction()?;
    let existing: i64 = tx.query_row(
        "SELECT (SELECT count(*) FROM projects)+(SELECT count(*) FROM settings)",
        [],
        |r| r.get(0),
    )?;
    if existing != 0 {
        return Err("import requires an empty destination".into());
    }
    let mut stmt = source.prepare(
        "SELECT name,path,sort_order,image,settings FROM projects ORDER BY sort_order,id",
    )?;
    let mut rows = stmt.query([])?;
    let mut count = 0;
    while let Some(r) = rows.next()? {
        let raw = r
            .get::<_, Option<String>>(4)?
            .unwrap_or_else(|| "{}".into());
        let settings: Value = serde_json::from_str(&raw)?;
        let f = filters(&settings["files"]);
        let image = r.get::<_, Option<String>>(3)?.filter(|s| {
            s.strip_suffix(".webp")
                .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        });
        tx.execute(
            "INSERT INTO projects(name,path,sort_order,image,filters) VALUES(?1,?2,?3,?4,?5)",
            params![
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                image,
                f.to_string()
            ],
        )?;
        count += 1;
    }
    let mut stmt =
        source.prepare("SELECT project_name,layout_json,updated_at FROM workspace_state")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let v = layout(&serde_json::from_str(&r.get::<_, String>(1)?)?);
        tx.execute(
            "INSERT INTO workspace SELECT name,?2,?3 FROM projects WHERE name=?1",
            params![
                r.get::<_, String>(0)?,
                v.to_string(),
                r.get::<_, String>(2)?
            ],
        )?;
    }
    let mut stmt=source.prepare("SELECT key,value FROM config WHERE key IN ('theme','ui_prefs','ai','notifications','files.exclude','files.searchExclude','files.useIgnoreFiles')")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let key = r.get::<_, String>(0)?;
        let value = config(&key, serde_json::from_str(&r.get::<_, String>(1)?)?);
        tx.execute(
            "INSERT INTO settings VALUES(?1,?2)",
            params![key, value.to_string()],
        )?;
    }
    tx.commit()?;
    Ok(count)
}
