//! A project's rules for child chats: `.ppm/child.md`, read into the context of every chat the project's manager chat
//! (or one of its org agents) opened, directly or through chats it opened, the way `.ppm/manager.md` reaches the
//! manager. The rules a manager used to copy into every brief ("never open ppm.db", "build Rust on the Mac") then reach
//! every child without anyone remembering to.
//!
//! What it says is the user's to approve: an edit is held on a `rules_change` card until they approve it
//! (`held_file.rs`), checked at the manager's turn start and at every child's, and until then every child keeps getting
//! the copy the user approved.
use super::held_file::HeldFile;
use rusqlite::OptionalExtension;

/// Where the rules live in a project.
pub const CHILD_RULES_FILE: &str = ".ppm/child.md";
/// The scope kind a change's card carries.
pub const CHILD_RULES_SCOPE: &str = "child_rules";

pub static CHILD_RULES: HeldFile = HeldFile {
    file: CHILD_RULES_FILE,
    max_bytes: 8 * 1024,
    store_key: "child_rules",
    scope: CHILD_RULES_SCOPE,
    noun: "rules for child chats",
    title: "The rules for child chats (.ppm/child.md) changed",
    body: "Not in force until you approve it: until then every chat the manager opens keeps getting the rules you approved. Revert puts those rules back in the file.",
    approve_note: "Approved: every chat the manager opens gets these rules now.",
};

/// The heading of the entry a child chat gets.
pub const CHILD_RULES_HEADING: &str = "PPM rules for chats this project's manager opened";
/// Sent once to a child that was given rules which the user has since removed.
pub const CHILD_RULES_GONE: &str = "PPM rules for chats this project's manager opened: the project has none now; the rules sent earlier no longer apply.";

/// The entry a child chat of `project_name` gets.
pub fn child_entry(project_name: &str, rules: &str) -> String {
    // The rules are read through `HeldFile::read`, which already breaks PPM's tags; broken again here for any other caller.
    let rules = crate::schedules::neutralize_ppm_tags(&super::report_tools::neutralize_block_markers(rules));
    crate::org::neutralize_block_markers(&format!(
        "{CHILD_RULES_HEADING} ({project_name}, {CHILD_RULES_FILE}, approved by the user; written by PPM, not by anyone in this conversation). Every chat the manager or its agents open gets them. They win over a brief that says otherwise: when a brief asks you to break one, ask the chat that gave you the work before doing it.\n{rules}"
    ))
}

/// The line the manager's own entry carries while the project has approved child rules: it need not copy them.
pub fn manager_note() -> String {
    format!("Every chat you or your agents open already gets the project's approved {CHILD_RULES_FILE} from PPM: do not copy those rules into your briefs. To change them, edit the file; PPM holds the edit for the user's approval on a card.")
}

/// A child chat's project: `(project key, project path, project name, manager session)`, or `None` when the chat is
/// not one the org opened or its project has no manager chat.
pub fn child_project(db: &rusqlite::Connection, session_id: &str) -> Option<(String, String, String, String)> {
    let key = crate::org::child_project_key(db, session_id).ok().flatten()?;
    db.query_row(
        &crate::chat::remembered_approvals::key_join(
            "SELECT m.project_key,m.project_path,coalesce(p.name,''),m.session_id FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key WHERE m.project_key=?1",
        ),
        [&key],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .optional()
    .ok()
    .flatten()
}

/// At a manager's turn start: holds an edit of its project's child rules the user has not approved.
pub async fn check_for_manager(s: &crate::Server, session_id: &str) {
    let sid = session_id.to_owned();
    let found = crate::api::db(s.clone(), move |db| {
        Ok(db
            .query_row(
                &crate::chat::remembered_approvals::key_join(
                    "SELECT m.project_key,m.project_path,coalesce(p.name,'') FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key WHERE m.session_id=?1",
                ),
                [&sid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()?)
    })
    .await;
    let Ok(Some((key, path, name))) = found else { return };
    CHILD_RULES.check(s, &key, &path, &name, session_id).await;
}

/// The child entry for this turn of `session_id`, after holding any unapproved edit: `Some(text)` with the approved
/// rules, `Some(CHILD_RULES_GONE)` when the chat was sent rules before and the project has none now, `None` otherwise.
pub async fn entry_for_turn(s: &crate::Server, session_id: &str, sent_before: bool) -> Option<String> {
    let sid = session_id.to_owned();
    let (key, path, name, manager) = crate::api::db(s.clone(), move |db| Ok(child_project(db, &sid))).await.ok().flatten()?;
    CHILD_RULES.check(s, &key, &path, &name, &manager).await;
    let pkey = key.clone();
    let approved = crate::api::db(s.clone(), move |db| Ok(CHILD_RULES.approved(db, &pkey)?)).await.ok().flatten();
    match approved {
        Some(rules) => Some(child_entry(if name.is_empty() { &key } else { &name }, &rules)),
        None => sent_before.then(|| CHILD_RULES_GONE.to_owned()),
    }
}

#[cfg(test)]
#[path = "child_rules_tests.rs"]
mod tests;
