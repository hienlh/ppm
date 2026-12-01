//! What `resolve_open_tab_target` reads of PPM, answered from the live server (`Env`): the chats and connections in
//! `ppm.db`, the editor's read rules for a file, the catalog of a saved server, and the mark that makes the first load of a
//! table the Assistant opened audit as the agent's doing.
use super::{
    open_tab_target::{AiConnection, Env, SessionFacts},
    project_scope::Listed,
    tab_target::{resolve_file, Rules},
    telegram::ports::BoxFut,
};
use crate::{api, database::assistant_proof::{connections::find_ai_connection, CatalogReader}, Server};
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

pub(crate) struct LiveEnv {
    pub(crate) s: Server,
}

/// The chat `id` names: its row, whichever of its two ids was given, and whether it is one of the Assistant's own.
fn session_facts(db: &Connection, id: &str) -> rusqlite::Result<Option<SessionFacts>> {
    let row = db
        .query_row(
            "SELECT s.id, coalesce(c.thread_id, s.id), s.project, c.id IS NOT NULL, t.title FROM chat_sessions s \
             LEFT JOIN codex_sessions c ON c.id = s.id LEFT JOIN session_titles t ON t.session_id = coalesce(c.thread_id, s.id) \
             WHERE s.id = ?1 OR c.thread_id = ?1",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, bool>(3)?, r.get::<_, Option<String>>(4)?)),
        )
        .optional()?;
    let assistant = |key: &str| -> rusqlite::Result<bool> {
        db.query_row("SELECT EXISTS(SELECT 1 FROM assistant_sessions WHERE id = ?1 OR id IN (SELECT id FROM codex_sessions WHERE thread_id = ?1))", [key], |r| r.get(0))
    };
    let Some((original, current, project, codex, title)) = row else {
        // An Assistant chat PPM keeps outside the project tables is still refused by name.
        return Ok(assistant(id)?.then(|| SessionFacts { id: id.to_owned(), provider: None, project: super::ASSISTANT_PROJECT.to_owned(), assistant: true, design_slug: None, title: None }));
    };
    let design_slug = db
        .query_row("SELECT design_slug FROM session_designs WHERE session_id IN (?1, ?2) LIMIT 1", [&original, &current], |r| r.get::<_, String>(0))
        .optional()?;
    let project = project.unwrap_or_default();
    Ok(Some(SessionFacts {
        assistant: project == super::ASSISTANT_PROJECT || assistant(&original)?,
        id: current,
        provider: Some(if codex { "codex" } else { "claude" }.into()),
        project,
        design_slug,
        title,
    }))
}

impl Env for LiveEnv {
    fn session(&self, session_id: &str) -> BoxFut<Option<SessionFacts>> {
        let (s, id) = (self.s.clone(), session_id.to_owned());
        Box::pin(async move { api::db(s, move |db| Ok(session_facts(db, &id)?)).await.ok().flatten() })
    }
    fn ai_connection(&self, reference: &Value) -> BoxFut<Result<AiConnection, String>> {
        let (s, reference) = (self.s.clone(), reference.clone());
        Box::pin(async move {
            match api::db(s, move |db| Ok(find_ai_connection(db, &reference))).await {
                Ok(found) => found,
                Err(_) => Err("PPM could not read its saved connections.".into()),
            }
        })
    }
    fn file(&self, project: &Listed, path: &Value) -> BoxFut<Result<(String, Option<String>), String>> {
        let (s, project, path) = (self.s.clone(), project.clone(), path.clone());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
                let rules = Rules::new(&s.home, &home, Some(s.protected.clone()));
                resolve_file(&rules, &home, &project, &path)
            })
            .await
            .unwrap_or_else(|_| Err("`path` could not be read.".into()))
        })
    }
    fn catalog(&self, connection: &AiConnection, database: Option<&str>) -> CatalogReader {
        crate::database::mcp::catalog_reader(self.s.clone(), connection.id, connection.name.clone(), database.map(str::to_owned))
    }
    fn note_table_open(&self, connection: i64, database: Option<String>, schema: Option<String>, table: String) {
        self.s.table_opens.note(connection, database, schema, table);
    }
}
