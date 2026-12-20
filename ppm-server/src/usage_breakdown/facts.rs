//! What PPM knows about each transcript's session: its project, its title and the managed account it ran under.
//!
//! Read-only lookups on the server's own tables. Token totals are never read from `turn_usage`; the transcripts are the
//! only source of counts here.
use super::{group::Row, scan::Scan};
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashMap;

/// Shown for a chat PPM has no managed account recorded for (the machine's own login, or a chat opened by another tool).
pub(crate) const NO_ACCOUNT: &str = "(not recorded)";

/// The label of a chat in a folder that is no registered project. The user's own view adds the folder's name after it; a caller
/// that may not see the chat gets exactly this, since a folder name can be a client's name.
pub(crate) const NO_PROJECT: &str = "(no project)";

#[derive(Default)]
struct Facts {
    project: Option<String>,
    title: Option<String>,
    account: Option<String>,
}

#[derive(Default)]
pub(crate) struct Lookup {
    by_session: HashMap<String, Facts>,
    /// Registered projects as (name, normalized path), to place a chat PPM has no row for by its working folder.
    projects: Vec<(String, String)>,
}

/// `\` to `/`, no trailing `/`, lower case: a Windows path compares the same however it was written.
fn norm(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

pub(crate) fn lookup(db: &Connection, ids: &[String]) -> Lookup {
    let mut out = Lookup::default();
    if let Ok(mut q) = db.prepare("SELECT name, path FROM projects") {
        if let Ok(rows) = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            out.projects = rows.flatten().map(|(n, p)| (n, norm(&p))).collect();
        }
    }
    let mut labels: HashMap<String, Option<String>> = HashMap::new();
    for id in ids {
        let mut f = Facts::default();
        let row: Option<(Option<String>, Option<String>)> = db
            .query_row(
                "SELECT s.project, coalesce(nullif((SELECT title FROM session_titles WHERE session_id = s.id), ''), s.title) FROM chat_sessions s WHERE s.id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        if let Some((project, title)) = row {
            f.project = project.filter(|p| !p.is_empty());
            f.title = title.filter(|t| !t.is_empty());
        }
        let account: Option<String> = db
            .query_row("SELECT account FROM managed_session_accounts WHERE provider = 'claude' AND session = ?1", [id], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        if let Some(account) = account {
            let label = labels.entry(account.clone()).or_insert_with(|| {
                crate::accounts::store::account(db, "claude", &account).ok().flatten().and_then(|v| v["label"].as_str().map(str::to_owned))
            });
            f.account = label.clone();
        }
        out.by_session.insert(id.clone(), f);
    }
    out
}

impl Lookup {
    fn project_of(&self, session: &str, cwd: Option<&str>) -> String {
        if let Some(p) = self.by_session.get(session).and_then(|f| f.project.as_deref()) {
            return if p == crate::assistant::ASSISTANT_PROJECT { "PPM Assistant".into() } else { p.to_owned() };
        }
        let Some(cwd) = cwd else { return "(unknown project)".into() };
        let c = norm(cwd);
        // The longest registered folder the working folder sits in.
        let hit = self.projects.iter().filter(|(_, p)| c == *p || c.starts_with(&format!("{p}/"))).max_by_key(|(_, p)| p.len());
        match hit {
            Some((name, _)) => name.clone(),
            None => format!("{NO_PROJECT} {}", c.rsplit('/').next().unwrap_or("")),
        }
    }
}

/// The project a chat belongs to, as PPM records it, for the tab tool's scope. `None` when PPM has no row for the chat.
pub(crate) fn project_of_chat(db: &Connection, session: &str) -> Option<String> {
    let id = crate::basic::sessions::row_of_provider_id(db, session).unwrap_or_else(|| session.to_owned());
    db.query_row("SELECT project FROM chat_sessions WHERE id = ?1", [&id], |r| r.get::<_, Option<String>>(0)).optional().ok().flatten().flatten()
}

/// One row per (session, model), with the project, title and account filled in. `scrub` takes secrets out of a title.
pub(crate) fn rows(scan: &Scan, lookup: &Lookup, scrub: &dyn Fn(&str) -> String) -> Vec<Row> {
    let mut rows = Vec::new();
    for s in &scan.sessions {
        let facts = lookup.by_session.get(&s.session_id);
        let project = lookup.project_of(&s.session_id, s.cwd.as_deref());
        let title = facts.and_then(|f| f.title.clone()).or_else(|| s.title.clone()).map(|t| scrub(&t));
        let account = facts.and_then(|f| f.account.clone()).unwrap_or_else(|| NO_ACCOUNT.into());
        for (model, used) in &s.per_model {
            rows.push(Row {
                session_id: s.session_id.clone(), project: project.clone(), title: title.clone(), account: account.clone(), model: model.clone(),
                tokens: used.tokens, cost: used.cost, messages: s.messages, hidden: false,
            });
        }
    }
    rows
}
