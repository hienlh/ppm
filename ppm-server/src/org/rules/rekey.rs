//! A project's own rules when its key moves to another spelling of its folder (`project_key::rekey`, Windows only).
//!
//! They are kept in up to three places at once (`org_rules`, the manager's row, the settings kept without a manager), and
//! an upgraded install may hold a set under each key. One set is chosen, once, and written to every place, so no two of
//! them can disagree; the text of the others goes into the rules history.
use super::*;

pub(crate) struct CarriedRules {
    chosen: guard::StoredRules,
    dropped: Vec<String>,
    /// Both keys held rules or a manager: every place gets `chosen`. Otherwise the rows only change key.
    joined: bool,
    from_old: bool,
    /// A held proposal's hash covers the layer's id, so it changes with the key: `(as stored, for the new key)`.
    hashes: Vec<(String, String)>,
}

/// Every place the project's rules are in under `key`, the one PPM reads first in front (`review::read_project_rules_any`).
fn places(tx: &Connection, key: &str) -> Result<Vec<guard::StoredRules>, Failure> {
    let org = propose::read_org_rules_row(tx, "project", key)?;
    let manager = review::read_manager_columns(tx, "manager_chats", key)?;
    let kept = review::read_manager_columns(tx, "manager_project_settings", key)?;
    let order = if enabled(tx)? { [org, manager, kept] } else { [manager, org, kept] };
    Ok(order.into_iter().flatten().collect())
}

fn in_force(rules: &guard::StoredRules) -> Option<&str> {
    rules.accepted.as_deref().or(rules.approved.as_deref())
}

/// Reads and chooses, before any row moves.
pub(crate) fn carried_project_rules(tx: &Connection, old: &str, new: &str) -> Result<CarriedRules, Failure> {
    let (was, is) = (places(tx, old)?, places(tx, new)?);
    let first = |of: &[guard::StoredRules]| of.iter().find(|r| in_force(r).is_some()).or_else(|| of.iter().find(|r| r.proposed.is_some())).cloned();
    // A manager set after the upgrade starts on the template, with the user's own rules only proposed to it: that is no
    // choice of theirs. Rules somebody wrote or approved under the new key are.
    let decided = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM org_rules_history WHERE scope_kind='project' AND scope_id=? AND change IN ('user_edit','ai_added','approved','reverted'))",
        [new],
        |r| r.get::<_, bool>(0),
    )?;
    let (chosen, from_old) = match (first(&was), first(&is)) {
        (Some(o), Some(n)) if in_force(&o).is_some() && !(decided && in_force(&n).is_some()) => (o, true),
        (_, Some(n)) => (n, false),
        (o, None) => (o.unwrap_or_default(), true),
    };
    let mut dropped: Vec<String> = Vec::new();
    for rules in was.iter().chain(&is) {
        for text in [in_force(rules), rules.proposed.as_deref()].into_iter().flatten() {
            let kept = [&chosen.approved, &chosen.accepted, &chosen.proposed].into_iter().any(|c| c.as_deref() == Some(text));
            if !kept && !text.trim().is_empty() && !dropped.iter().any(|d| d == text) {
                dropped.push(text.to_owned());
            }
        }
    }
    let hashes = was
        .iter()
        .filter_map(|r| {
            let (hash, next) = (r.pending_hash.as_deref()?, r.proposed.as_deref()?);
            let base = in_force(r).unwrap_or("");
            // One that did not match before says the rules changed since: it must go on saying so.
            (hash == propose::proposal_hash("project", old, base, next)).then(|| (hash.to_owned(), propose::proposal_hash("project", new, base, next)))
        })
        .collect();
    Ok(CarriedRules { chosen, dropped, joined: !was.is_empty() && !is.is_empty(), from_old, hashes })
}

/// Moves the rows and writes what [`carried_project_rules`] chose, after the manager's own row moved. Answers whether the
/// project's live manager has other rules than it had, so `.ppm/manager.md` has to be written.
pub(crate) fn rekey_project_rules(tx: &rusqlite::Transaction<'_>, old: &str, new: &str, rules: CarriedRules, now: i64) -> Result<bool, Failure> {
    tx.execute("UPDATE org_rules_history SET scope_id=?2 WHERE scope_kind='project' AND scope_id=?1", [old, new])?;
    if propose::read_org_rules_row(tx, "project", new)?.is_some() {
        tx.execute("DELETE FROM org_rules WHERE scope_kind='project' AND scope_id=?", [old])?;
    } else {
        tx.execute("UPDATE org_rules SET scope_id=?2 WHERE scope_kind='project' AND scope_id=?1", [old, new])?;
    }
    let has_text = in_force(&rules.chosen).is_some() || rules.chosen.proposed.is_some();
    if rules.joined && has_text {
        let text = in_force(&rules.chosen).unwrap_or("");
        for line in rules.dropped.iter().map(String::as_str).chain([text]) {
            guard::write_project_rules_tx(tx, new, &rules.chosen, "imported", "ppm", line, now)?;
        }
    }
    for (was, is) in &rules.hashes {
        tx.execute("UPDATE org_rules SET pending_hash=?2 WHERE scope_kind='project' AND scope_id=?3 AND pending_hash=?1", [was, is, new])?;
        for table in ["manager_chats", "manager_project_settings"] {
            tx.execute(&format!("UPDATE {table} SET rules_pending_hash=?2 WHERE project_key=?3 AND rules_pending_hash=?1"), [was.as_str(), is, new])?;
        }
        tx.execute(
            "UPDATE assistant_cards SET payload_json=json_set(payload_json,'$.rulesHash',?2)
              WHERE status='open' AND kind='rules_change' AND json_valid(payload_json) AND json_extract(payload_json,'$.rulesHash')=?1",
            [was, is],
        )?;
    }
    let managed = review::read_manager_columns(tx, "manager_chats", new)?.is_some();
    Ok(managed && rules.joined && rules.from_old && has_text)
}

/// Puts the chosen rules in the project's `.ppm/manager.md`: it still holds the other set, which the next manager turn
/// would read as a change the manager made. A file edited since PPM last read it holds text no row has: that text goes into
/// the rules history first.
pub(crate) async fn write_joined_rules(s: &Server, project_key: String) {
    let key = project_key.clone();
    let file = match managed_file::read_rules_file(std::path::Path::new(&project_key)) {
        Ok(managed_file::FileRead::File(text) | managed_file::FileRead::TooLarge { text: Some(text) }) => Some(text),
        // Too large to keep, or not readable right now (an editor may hold it on Windows): never written over here. The
        // manager's next turn reads it again.
        Ok(managed_file::FileRead::TooLarge { text: None }) | Err(_) => return,
        _ => None,
    };
    let found = api::db(s.clone(), move |db| {
        if let Some(text) = file {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let rules = review::read_project_rules_any(&tx, &key)?.unwrap_or_default();
            let known = tx.prepare("SELECT 1 FROM org_rules_history WHERE scope_kind='project' AND scope_id=? AND text=?")?.exists([&key, &text])?;
            if !known && in_force(&rules) != Some(text.as_str()) && rules.proposed.as_deref() != Some(text.as_str()) {
                guard::write_project_rules_tx(&tx, &key, &rules, "imported", "ppm", &text, jiff::Timestamp::now().as_millisecond())?;
                log_warn!("projects", "{key}: .ppm/manager.md had been edited; that text is in the rules history");
            }
            tx.commit()?;
        }
        let row = db
            .query_row("SELECT m.session_id,p.name FROM manager_chats m JOIN projects p ON p.path=m.project_key WHERE m.project_key=?", [&key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(row)
    })
    .await;
    if let Ok(Some((session_id, project_name))) = found {
        guard::seed_manager_rules(s, guard::RulesTarget { project_path: project_key.clone(), project_key, project_name, session_id }).await;
    }
}
