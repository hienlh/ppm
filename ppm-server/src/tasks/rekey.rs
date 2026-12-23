//! A project's task list when its key moves to another spelling of its folder (`project_key::rekey`, Windows only).
//!
//! An install upgraded from TypeScript PPM can hold two lists for one project: the user's own, and one PPM started from
//! number 1 with the default statuses when a manager was set again. They become one. The older list keeps its numbers,
//! which are written down in chats, Jira and Slack; a task of the newer one whose number is taken gets the next free one.
use super::*;
use crate::project_key::{old_name, rewrite, update_json};
use rusqlite::{params, Transaction};
use std::collections::HashMap;

type R<T> = Result<T, api::Failure>;

pub(crate) fn rekey_project(tx: &Transaction<'_>, old: &str, new: &str, now: i64, notes: &mut Vec<String>) -> R<()> {
    // Rows of the newer list that a row of the older one stands for: `(id that goes, id that stays)`.
    let mut same = join_statuses(tx, old, new, notes)?;
    same.extend(join_members(tx, old, new)?);
    if !same.is_empty() {
        for (gone, kept) in &same {
            for column in ["status_id", "assignee_member_id", "waiting_on_member_id"] {
                tx.execute(&format!("UPDATE tasks SET {column}=?2 WHERE {column}=?1 AND project_key=?3"), [gone.as_str(), kept, new])?;
            }
        }
        update_json(tx, "task_history", "changes_json", "project_key=?1", new, |v| rewrite(v, &|s| same.get(s).cloned()))?;
    }
    tx.execute("DELETE FROM task_field_defs WHERE project_key=?2 AND key IN (SELECT key FROM task_field_defs WHERE project_key=?1)", [old, new])?;
    // One cached state per link: the one read last.
    for (key, other) in [(old, new), (new, old)] {
        tx.execute(
            "DELETE FROM task_link_state WHERE project_key=?1 AND EXISTS(SELECT 1 FROM task_link_state n WHERE n.project_key=?2
               AND n.kind=task_link_state.kind AND n.ref=task_link_state.ref AND coalesce(n.checked_at,0)>=coalesce(task_link_state.checked_at,0))",
            [key, other],
        )?;
    }
    join_settings(tx, old, new)?;
    renumber(tx, old, new, now, notes)?;
    for table in ["task_statuses", "task_members", "task_field_defs", "task_link_state", "task_history", "tasks"] {
        tx.execute(&format!("UPDATE {table} SET project_key=?2 WHERE project_key=?1"), [old, new])?;
    }
    Ok(())
}

/// On if either list was, news marks at the later of the two (nothing told twice), numbers past everything either gave out.
fn join_settings(tx: &Transaction<'_>, old: &str, new: &str) -> R<()> {
    if tx.prepare("SELECT 1 FROM task_projects WHERE project_key=?")?.exists([new])? {
        tx.execute(
            "UPDATE task_projects SET enabled=max(task_projects.enabled,o.enabled),
               enabled_changed_at=CASE WHEN o.enabled>=task_projects.enabled THEN o.enabled_changed_at ELSE task_projects.enabled_changed_at END,
               enabled_by=CASE WHEN o.enabled>=task_projects.enabled THEN o.enabled_by ELSE task_projects.enabled_by END,
               next_number=max(task_projects.next_number,o.next_number),
               manager_news_history_id=max(task_projects.manager_news_history_id,o.manager_news_history_id),
               manager_news_at=max(task_projects.manager_news_at,o.manager_news_at),
               check_interval_min=CASE WHEN task_projects.check_interval_min=30 THEN o.check_interval_min ELSE task_projects.check_interval_min END
              FROM task_projects o WHERE o.project_key=?1 AND task_projects.project_key=?2",
            [old, new],
        )?;
        tx.execute("DELETE FROM task_projects WHERE project_key=?", [old])?;
    } else {
        tx.execute("UPDATE task_projects SET project_key=?2,project_path=?2 WHERE project_key=?1", [old, new])?;
    }
    tx.execute(
        "UPDATE task_projects SET next_number=max(next_number,1+(SELECT coalesce(max(number),0) FROM tasks WHERE project_key IN (?1,?2))) WHERE project_key=?2",
        [old, new],
    )?;
    Ok(())
}

fn renumber(tx: &Transaction<'_>, old: &str, new: &str, now: i64, notes: &mut Vec<String>) -> R<()> {
    let taken: Vec<(String, i64)> = tx
        .prepare("SELECT id,number FROM tasks WHERE project_key=?2 AND number IN (SELECT number FROM tasks WHERE project_key=?1) ORDER BY number")?
        .query_map([old, new], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if taken.is_empty() {
        return Ok(());
    }
    tx.execute("INSERT OR IGNORE INTO task_projects(project_key,project_path) VALUES(?1,?1)", [new])?;
    let actor = write::WriteActor {
        kind: "ppm",
        session_id: None,
        label: "PPM",
        via: "ppm",
        unattended: false,
        reason: Some("PPM kept two task lists for this project after an upgrade and joined them; an older task already has this number."),
    };
    for (id, number) in taken {
        let next = write::next_number(tx, new)?;
        tx.execute("UPDATE tasks SET number=?,revision=revision+1 WHERE id=?", params![next, id])?;
        write::record_with(tx, &id, new, "updated", &[json!({"field":"number","before":number,"after":next})], now, &actor)?;
        notes.push(format!("{new}: task #{number} of the list started after the upgrade is now #{next}"));
    }
    Ok(())
}

/// Two statuses of one name are one when they mean the same; otherwise the older gets another name, because a task that
/// changed status by itself would open or close.
fn join_statuses(tx: &Transaction<'_>, old: &str, new: &str, notes: &mut Vec<String>) -> R<HashMap<String, String>> {
    type Status = (String, String, String, Option<String>);
    let read = |key: &str| -> rusqlite::Result<Vec<Status>> {
        tx.prepare("SELECT id,name,base_group,closed_as FROM task_statuses WHERE project_key=? ORDER BY position")?
            .query_map([key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect()
    };
    let (was, is) = (read(old)?, read(new)?);
    let mut taken: Vec<String> = was.iter().chain(&is).map(|s| s.1.clone()).collect();
    let mut same = HashMap::new();
    for (id, name, group, closed) in &is {
        let Some(older) = was.iter().find(|s| s.1.to_lowercase() == name.to_lowercase()) else {
            // After the older list's own, in the order they were in.
            tx.execute("UPDATE task_statuses SET position=position+? WHERE id=?", params![was.len() as i64, id])?;
            continue;
        };
        if (&older.2, &older.3) == (group, closed) {
            tx.execute("DELETE FROM task_statuses WHERE id=?", [id])?;
            same.insert(id.clone(), older.0.clone());
        } else {
            let renamed = old_name(&older.1, &taken);
            tx.execute("UPDATE task_statuses SET name=? WHERE id=?", [&renamed, &older.0])?;
            notes.push(format!("{new}: the older task status \"{}\" is now \"{renamed}\"", older.1));
            taken.push(renamed);
        }
    }
    Ok(same)
}

/// Two members of one name are one person only while no Jira, GitHub or Slack id says otherwise; the one that stays takes
/// the ids it lacks.
fn join_members(tx: &Transaction<'_>, old: &str, new: &str) -> R<HashMap<String, String>> {
    type Member = (String, String, [Option<String>; 3], Option<i64>);
    let read = |key: &str| -> rusqlite::Result<Vec<Member>> {
        tx.prepare("SELECT id,name,jira_account_id,github_login,slack_user_id,archived_at FROM task_members WHERE project_key=? ORDER BY position")?
            .query_map([key], |r| Ok((r.get(0)?, r.get(1)?, [r.get(2)?, r.get(3)?, r.get(4)?], r.get(5)?)))?
            .collect()
    };
    let (mut was, is) = (read(old)?, read(new)?);
    let mut same = HashMap::new();
    for (id, name, ids, archived) in is {
        let fits = |m: &&mut Member| m.1.to_lowercase() == name.to_lowercase() && m.2.iter().zip(&ids).all(|(a, b)| a.is_none() || b.is_none() || a == b);
        let Some(older) = was.iter_mut().find(fits) else { continue };
        for (have, more) in older.2.iter_mut().zip(ids) {
            *have = have.take().or(more);
        }
        older.3 = older.3.and(archived);
        let [jira, github, slack] = &older.2;
        tx.execute("UPDATE task_members SET jira_account_id=?,github_login=?,slack_user_id=?,archived_at=? WHERE id=?", params![jira, github, slack, older.3, older.0])?;
        tx.execute("DELETE FROM task_members WHERE id=?", [&id])?;
        same.insert(id, older.0.clone());
    }
    Ok(same)
}
