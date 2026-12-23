//! Which rows a project's key is on, and how each kind moves from an old spelling to the project's own.
use super::{old_name, rewrite, update_json, Report, R};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::Value;

/// `(table, column, which of its rows)`.
pub(super) type Keyed = (&'static str, &'static str, &'static str);

pub(super) const PROJECT_ROWS: &[Keyed] = &[
    ("manager_chats", "project_key", "1"),
    ("manager_project_settings", "project_key", "1"),
    ("manager_approvals", "project_key", "1"),
    ("assistant_cards", "project_key", "1"),
    ("org_departments", "project_key", "1"),
    ("org_members", "project_key", "1"),
    ("org_rules", "scope_id", "scope_kind='project'"),
    ("org_rules_history", "scope_id", "scope_kind='project'"),
    ("task_projects", "project_key", "1"),
    ("task_statuses", "project_key", "1"),
    ("task_members", "project_key", "1"),
    ("task_field_defs", "project_key", "1"),
    ("tasks", "project_key", "1"),
    ("task_link_state", "project_key", "1"),
    ("task_history", "project_key", "1"),
    ("journal_pages", "project", "1"),
    ("journal_history", "project", "1"),
];

pub(super) const APPROVAL_ROWS: &[Keyed] = &[
    ("approval_rules", "project_key", "1"),
    ("approval_rules_removed", "project_key", "1"),
    ("approval_pattern_tallies", "project_key", "1"),
];

/// Settings rows whose JSON is keyed by project: who was told about manager-only rules, today's digest, and how often PPM
/// woke each manager. Left behind, the first start after the move would tell, ask or wake once more.
const SETTINGS_BY_PROJECT: &str = "key IN ('agent_org','assistant_digest_state','ppm_tasks_wake_budget_state') AND instr(value,?1)>0";

pub(super) fn move_project(tx: &Transaction<'_>, old: &str, new: &str, now: i64, report: &mut Report) -> R<()> {
    let notes = &mut report.notes;
    let rules = crate::org::carried_project_rules(tx, old, new)?;
    crate::assistant::managers::rekey_project(tx, old, new, notes)?;
    if crate::org::rekey_project_rules(tx, old, new, rules, now)? {
        report.new_rules.push(new.to_owned());
    }
    move_departments(tx, old, new, notes)?;
    crate::tasks::rekey_project(tx, old, new, now, notes)?;
    crate::journal::rekey_project(tx, old, new, now)?;
    for table in ["manager_approvals", "assistant_cards", "org_members"] {
        tx.execute(&format!("UPDATE {table} SET project_key=?2 WHERE project_key=?1"), [old, new])?;
    }
    let named = |v: &mut Value| rename_project_fields(v, old, new);
    update_json(tx, "assistant_cards", "payload_json", "?1 IS NOT NULL", old, named)?;
    update_json(tx, "task_history", "changes_json", "project_key=?1 AND task_id IS NULL", new, named)?;
    // The text as JSON holds it (`\` doubled), without its quotes.
    let quoted = Value::from(old).to_string();
    update_json(tx, "settings", "value", SETTINGS_BY_PROJECT, quoted.trim_matches('"'), |v| {
        rewrite(v, &|s| {
            // A budget counts under `ppm-tasks:<key>`, and under `ppm-tasks:<key> <manager>` for one manager.
            let (sender, key) = s.strip_prefix("ppm-tasks:").map_or(("", s), |key| ("ppm-tasks:", key));
            let after = key.strip_prefix(old).filter(|after| after.is_empty() || (!sender.is_empty() && after.starts_with(' ')))?;
            Some(format!("{sender}{new}{after}"))
        })
    })
}

/// The fields that name a project by its key inside a card's payload or a history row. Only those: a task's own text may
/// hold the same path, and changing it in the history alone would make that change impossible to undo.
fn rename_project_fields(value: &mut Value, old: &str, new: &str) {
    match value {
        Value::Array(list) => list.iter_mut().for_each(|v| rename_project_fields(v, old, new)),
        Value::Object(map) => {
            let project_scope = map.get("kind").is_some_and(|k| k == "project");
            for (key, v) in map.iter_mut() {
                let names_it = matches!(key.as_str(), "projectKey" | "projectPath") || (project_scope && key == "id");
                if names_it && *v == old {
                    *v = new.into();
                } else {
                    rename_project_fields(v, old, new);
                }
            }
        }
        _ => {}
    }
}

/// Two departments of one name cannot both be active: the older one keeps its people under "<name> (old)".
fn move_departments(tx: &Transaction<'_>, old: &str, new: &str, notes: &mut Vec<String>) -> R<()> {
    let active = |key: &str| -> rusqlite::Result<Vec<(String, String)>> {
        tx.prepare("SELECT id,name FROM org_departments WHERE project_key=? AND archived_at IS NULL")?.query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    };
    let (was, is) = (active(old)?, active(new)?);
    let mut taken: Vec<String> = was.iter().chain(&is).map(|(_, name)| name.clone()).collect();
    for (id, name) in &was {
        if is.iter().any(|(_, n)| n.to_lowercase() == name.to_lowercase()) {
            let renamed = old_name(name, &taken);
            tx.execute("UPDATE org_departments SET name=? WHERE id=?", [&renamed, id])?;
            notes.push(format!("{new}: the older department \"{name}\" is now \"{renamed}\""));
            taken.push(renamed);
        }
    }
    tx.execute("UPDATE org_departments SET project_key=?2 WHERE project_key=?1", [old, new])?;
    Ok(())
}

/// One rule per project, kind and pattern: the uses of both spellings are one count. A rule the user removed under the
/// project's own key after the old one was made stays removed, or an approval they took back would answer cards again.
pub(super) fn move_approvals(tx: &Transaction<'_>, old: &str, new: &str, notes: &mut Vec<String>) -> R<()> {
    let rules: Vec<(String, String, String)> = tx
        .prepare("SELECT id,kind,pattern FROM approval_rules WHERE project_key=?")?
        .query_map([old], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, kind, pattern) in rules {
        let same: Option<String> = tx
            .query_row("SELECT id FROM approval_rules WHERE project_key=? AND kind=? AND pattern=?", params![new, kind, pattern], |r| r.get(0))
            .optional()?;
        let taken_back = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM approval_rules_removed x JOIN approval_rules r ON r.id=?1
              WHERE x.project_key=?2 AND x.kind=r.kind AND x.pattern=r.pattern AND x.removed_at>=r.created_at)",
            [&id, new],
            |r| r.get::<_, bool>(0),
        )?;
        if let Some(same) = same {
            tx.execute(
                "UPDATE approval_rules SET (use_count,last_used_at,created_at)=
                   (SELECT approval_rules.use_count+o.use_count,nullif(max(coalesce(approval_rules.last_used_at,0),coalesce(o.last_used_at,0)),0),min(approval_rules.created_at,o.created_at)
                      FROM approval_rules o WHERE o.id=?1) WHERE id=?2",
                [&id, &same],
            )?;
        } else if taken_back {
            notes.push(format!("{new}: a remembered approval removed since was not brought back"));
        } else {
            tx.execute("UPDATE approval_rules SET project_key=? WHERE id=?", [new, &id])?;
            continue;
        }
        tx.execute("DELETE FROM approval_rules WHERE id=?", [&id])?;
    }
    tx.execute("UPDATE approval_rules_removed SET project_key=?2 WHERE project_key=?1", [old, new])?;
    tx.execute(
        "INSERT INTO approval_pattern_tallies(project_key,kind,pattern,approvals,last_at)
         SELECT ?2,kind,pattern,approvals,last_at FROM approval_pattern_tallies WHERE project_key=?1
         ON CONFLICT(project_key,kind,pattern) DO UPDATE SET approvals=approvals+excluded.approvals,last_at=max(last_at,excluded.last_at)",
        [old, new],
    )?;
    tx.execute("DELETE FROM approval_pattern_tallies WHERE project_key=?", [old])?;
    Ok(())
}
