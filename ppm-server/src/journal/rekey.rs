//! A project's journal when its key moves to another spelling of its folder (`project_key::rekey`, Windows only).
use super::sections;
use rusqlite::{params, Transaction};
use serde_json::json;

/// Two pages of one day become one, section by section, the older text first. Its history gets the body of each as it
/// was, so either can be brought back whole.
pub(crate) fn rekey_project(tx: &Transaction<'_>, old: &str, new: &str, now: i64) -> Result<(), crate::api::Failure> {
    let both: Vec<(String, String, String, i64)> = tx
        .prepare("SELECT o.day,o.body,n.body,max(o.revision,n.revision) FROM journal_pages o JOIN journal_pages n ON n.day=o.day AND n.project=?2 WHERE o.project=?1")?
        .query_map([old, new], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    // The page's history names one of its three kinds of author; this one is PPM itself.
    let actor = json!({"kind":"daily_job","label":"PPM (joined two pages of this day)"}).to_string();
    for (day, older, newer, revision) in both {
        for (step, previous) in [(1, &newer), (2, &older)] {
            tx.execute(
                "INSERT INTO journal_history(project,day,previous,revision,at,actor,kind) VALUES(?,?,?,?,?,?,'edit')",
                params![new, day, previous, revision + step, now, actor],
            )?;
        }
        tx.execute(
            "UPDATE journal_pages SET body=?,revision=?,updated=?,actor=? WHERE project=? AND day=?",
            params![sections::join_pages(&older, &newer), revision + 2, now, actor, new, day],
        )?;
        tx.execute("DELETE FROM journal_pages WHERE project=? AND day=?", [old, &day])?;
    }
    for table in ["journal_pages", "journal_history"] {
        tx.execute(&format!("UPDATE {table} SET project=?2 WHERE project=?1"), [old, new])?;
    }
    Ok(())
}
