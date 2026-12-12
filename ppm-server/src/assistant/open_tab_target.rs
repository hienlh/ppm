//! Turns `ui_open_tab`'s `kind` and `target` into what the device opens, checked against what PPM has registered
//! (`assistant-open-tab-target.ts`): a chat proven to be the project's, a connection the user left available to the AI, a
//! file the editor's own read rules allow. The device gets only these normalised fields, never the agent's raw input.
//!
//! Everything that reads PPM's state goes through [`Env`], so the rules are tested without a server and the production
//! environment (`ui_env.rs`) is one small adapter.
//!
//! Known difference: a chat is the project's when PPM recorded it under that project (the rule `send_to_session` applies),
//! where the pinned build looks for its transcript in the provider's folder for the project. The refusal wording is the same.
use super::{project_scope::Listed, telegram::ports::BoxFut};
use crate::database::assistant_proof::{
    safety::Safety,
    table::table_read_proof,
    CatalogReader,
};
use serde_json::{json, Map, Value};

pub(crate) const ASSISTANT_TAB_KINDS: [&str; 6] = ["chat", "terminal", "database", "file", "git", "settings"];
const MAX_NAME_UNITS: usize = 200;
const MAX_LINE: f64 = 10_000_000.0;

pub(crate) use crate::database::assistant_proof::connections::AiConnection;

/// What PPM recorded about a chat session.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SessionFacts {
    /// The id that owns the chat now, after any provider rename.
    pub id: String,
    pub provider: Option<String>,
    pub project: String,
    pub assistant: bool,
    pub design_slug: Option<String>,
    pub title: Option<String>,
}

pub(crate) trait Env: Send + Sync {
    /// The chat `session_id` names (or its renamed id); `None` when PPM knows none.
    fn session(&self, session_id: &str) -> BoxFut<Option<SessionFacts>>;
    /// The saved connection `reference` (an id or a name) names, when the user left it available to the AI; otherwise why not.
    fn ai_connection(&self, reference: &Value) -> BoxFut<Result<AiConnection, String>>;
    /// The file `path` names for a tab: relative to the project, or absolute outside it (`None` for its project name).
    fn file(&self, project: &Listed, path: &Value) -> BoxFut<Result<(String, Option<String>), String>>;
    /// The catalog reader on the database the tab will open.
    fn catalog(&self, connection: &AiConnection, database: Option<&str>) -> CatalogReader;
    /// The first load of this table is the Assistant's doing, to be audited as the agent's (`TableOpens::note`).
    fn note_table_open(&self, connection: i64, database: Option<String>, schema: Option<String>, table: String);
}

/// JS string length (UTF-16 units).
fn units(s: &str) -> usize {
    s.encode_utf16().count()
}
fn cut(s: &str, max: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(max).collect::<Vec<_>>())
}
fn absent(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null))
}

/// An optional short name (a table, a schema, a database); `Err` when malformed.
fn optional_name(value: Option<&Value>) -> Result<Option<String>, ()> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) if units(s) <= MAX_NAME_UNITS && !s.contains(['\0', '\r', '\n']) => Ok(Some(s.clone())),
        Some(_) => Err(()),
    }
}

/// `/^[A-Za-z0-9_-]{8,64}$/`
fn valid_session_id(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

async fn chat_target(env: &dyn Env, project: &Listed, t: &Map<String, Value>) -> Result<Value, String> {
    let provider = t.get("providerId");
    // provider-lint: allow(TS assistant-open-tab-target.ts:21 PROVIDERS = ["claude","codex"]: the Assistant's chat target names only those two)
    let named = |v: &Value| matches!(v.as_str(), Some("claude" | "codex"));
    if matches!(t.get("sessionId"), None | Some(Value::Null)) || t.get("sessionId") == Some(&json!("")) {
        if provider.is_some_and(|p| !named(p)) {
            return Err("`target.providerId` must be \"claude\" or \"codex\".".into());
        }
        let provider = provider.filter(|p| !p.is_null() && p.as_str() != Some(""));
        return Ok(match provider {
            Some(p) => json!({"kind": "chat", "providerId": p}),
            None => json!({"kind": "chat"}),
        });
    }
    // `resolveAssistantSessionTarget`
    let Some(session_id) = t["sessionId"].as_str().filter(|s| valid_session_id(s)) else {
        return Err("`sessionId` is not a valid session id; take one from chat_list_sessions or chat_search.".into());
    };
    if !absent(provider) && !provider.is_some_and(named) {
        return Err("`providerId` must be \"claude\" or \"codex\".".into());
    }
    let not_owned = || format!("Session {session_id} is not a chat of project \"{}\".", project.name);
    let facts = env.session(session_id).await;
    if facts.as_ref().is_some_and(|f| f.assistant) {
        return Err("That is a PPM Assistant chat, not one of the project's chats.".into());
    }
    let Some(facts) = facts.filter(|f| f.project == project.name) else { return Err(not_owned()) };
    // TS `resolveAssistantSessionTarget` tries only claude and codex, so a chat recorded on any other provider
    // (Antigravity, Cursor) is not found under either: it is "not a chat of the project", never a Claude chat.
    let recorded = facts.provider.as_deref();
    let provider_id = match provider.and_then(Value::as_str) {
        Some(p) if recorded.is_some_and(|r| r != p) => return Err(not_owned()),
        Some(p) => p.to_owned(),
        None => match recorded {
            Some(r) if r == "claude" || r == "codex" => r.to_owned(),
            Some(_) => return Err(not_owned()),
            None => "claude".to_owned(),
        },
    };
    if let Some(design) = &facts.design_slug {
        return Err(format!("That chat belongs to the design \"{}\" and opens with it; ask the user to open the design.", cut(design, 100)));
    }
    let mut out = json!({"kind": "chat", "sessionId": facts.id, "providerId": provider_id});
    if let Some(title) = facts.title.as_deref().map(|t| cut(t, 100)).filter(|t| !t.is_empty()) {
        out["title"] = json!(title);
    }
    Ok(out)
}

async fn database_target(env: &dyn Env, t: &Map<String, Value>) -> Result<Value, String> {
    let conn = env.ai_connection(t.get("connectionId").unwrap_or(&Value::Null)).await?;
    let (table, schema, database) = (optional_name(t.get("table")), optional_name(t.get("schema")), optional_name(t.get("database")));
    let (Ok(table), Ok(schema), Ok(database)) = (table, schema, database) else {
        return Err(format!("`target.table`, `schema` and `database` must be names of at most {MAX_NAME_UNITS} characters."));
    };
    if let Some(table) = &table {
        let reader = env.catalog(&conn, database.as_deref());
        if let Safety::Unproven(reason) = table_read_proof(&conn.kind, table, schema.as_deref(), &reader).await {
            return Err(format!(
                "Not opened: a table tab reads \"{table}\" as soon as it shows, and PPM cannot prove that read has no other effect ({reason}). Read it with db_query, which asks the user first, or ask the user to open it themselves."
            ));
        }
        env.note_table_open(conn.id, database.clone(), schema.clone(), table.clone());
    }
    let mut out = json!({"kind": "database", "connectionId": conn.id, "connectionName": conn.name, "dbType": conn.kind});
    if let Some(color) = conn.color.as_deref().filter(|c| !c.is_empty()) {
        out["color"] = json!(color);
    }
    for (key, value) in [("database", database), ("schema", schema), ("table", table)] {
        if let Some(v) = value {
            out[key] = json!(v);
        }
    }
    Ok(out)
}

async fn file_target(env: &dyn Env, project: &Listed, t: &Map<String, Value>) -> Result<Value, String> {
    let mut line = None;
    if !absent(t.get("line")) {
        let n = t["line"].as_f64().filter(|n| n.fract() == 0.0 && (1.0..=MAX_LINE).contains(n));
        match n {
            Some(n) => line = Some(n as i64),
            None => return Err("`target.line` must be a line number from 1.".into()),
        }
    }
    let (file_path, project_name) = env.file(project, t.get("path").unwrap_or(&Value::Null)).await.map_err(|e| e.replacen("`path`", "`target.path`", 1))?;
    let mut out = json!({"kind": "file", "filePath": file_path, "projectName": project_name});
    if let Some(line) = line {
        out["line"] = json!(line);
    }
    Ok(out)
}

pub(crate) async fn resolve_open_tab_target(env: &dyn Env, project: &Listed, kind: &Value, raw_target: &Value) -> Result<Value, String> {
    let Some(kind) = kind.as_str().filter(|k| ASSISTANT_TAB_KINDS.contains(k)) else {
        return Err(format!("`kind` must be one of: {}.", ASSISTANT_TAB_KINDS.join(", ")));
    };
    if !raw_target.is_null() && !raw_target.is_object() {
        return Err("`target` must be an object.".into());
    }
    let empty = Map::new();
    let t = raw_target.as_object().unwrap_or(&empty);
    match kind {
        "chat" => chat_target(env, project, t).await,
        "terminal" => Ok(json!({"kind": "terminal"})),
        "database" => database_target(env, t).await,
        "file" => file_target(env, project, t).await,
        "git" => match t.get("view").filter(|v| !v.is_null()).unwrap_or(&json!("review")).as_str() {
            Some(view @ ("review" | "log")) => Ok(json!({"kind": "git", "view": view})),
            _ => Err("`target.view` must be \"review\" or \"log\".".into()),
        },
        _ => match t.get("section") {
            None | Some(Value::Null) => Ok(json!({"kind": "settings"})),
            Some(Value::String(s)) if s.is_empty() => Ok(json!({"kind": "settings"})),
            Some(Value::String(s)) if section_id(s) => match t.get("field").filter(|v| !v.is_null()) {
                None => Ok(json!({"kind": "settings", "section": s})),
                Some(Value::String(f)) if field_id(f) => Ok(json!({"kind": "settings", "section": s, "field": f})),
                Some(_) => Err("`target.field` is not a Settings field key.".into()),
            },
            Some(_) => Err("`target.section` is not a Settings section id.".into()),
        },
    }
}

/// A field key a refusal names (`settings_link`): `/^[a-z][a-z0-9_.-]{0,79}$/`, as the device checks it.
pub(crate) fn field_id(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=80).contains(&b.len()) && b[0].is_ascii_lowercase() && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-'))
}

/// `/^[a-z][a-z-]{0,39}$/`
fn section_id(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=40).contains(&b.len()) && b[0].is_ascii_lowercase() && b[1..].iter().all(|c| c.is_ascii_lowercase() || *c == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A scripted PPM: the sessions, connections and files it knows, the catalog it answers and the opens it was told of.
    #[derive(Default)]
    struct Fake {
        sessions: Vec<SessionFacts>,
        connections: Vec<(AiConnection, bool)>,
        files: Vec<(String, String, Option<String>)>,
        catalog_rows: Mutex<Option<Result<Vec<Vec<Value>>, String>>>,
        noted: Mutex<Vec<(i64, Option<String>, Option<String>, String)>>,
        asked: Arc<Mutex<Vec<String>>>,
    }
    impl Env for Fake {
        fn session(&self, id: &str) -> BoxFut<Option<SessionFacts>> {
            let found = self.sessions.iter().find(|s| s.id == id).cloned();
            Box::pin(async move { found })
        }
        fn ai_connection(&self, reference: &Value) -> BoxFut<Result<AiConnection, String>> {
            let found = self.connections.iter().find(|(c, _)| reference.as_i64() == Some(c.id) || reference.as_str() == Some(&c.name)).cloned();
            Box::pin(async move {
                match found {
                    None => Err("No saved connection has that id or name. Call db_list_connections for the list.".into()),
                    Some((c, false)) => Err(format!("Connection \"{}\" is not available to the AI: \"Available to the AI chat\" is off in its settings in PPM. Ask the user to do this themselves, or to turn that setting on.", c.name)),
                    Some((c, true)) => Ok(c),
                }
            })
        }
        fn file(&self, _: &Listed, path: &Value) -> BoxFut<Result<(String, Option<String>), String>> {
            let found = self.files.iter().find(|(p, _, _)| path.as_str() == Some(p)).cloned();
            Box::pin(async move { found.map(|(_, f, p)| (f, p)).ok_or_else(|| "There is no file at that path. `path` was not found.".to_owned()) })
        }
        fn catalog(&self, _: &AiConnection, _: Option<&str>) -> CatalogReader {
            let rows = self.catalog_rows.lock().unwrap().clone().unwrap_or(Ok(vec![]));
            let asked = self.asked.clone();
            Arc::new(move |sql| {
                asked.lock().unwrap().push(sql);
                let rows = rows.clone();
                Box::pin(async move { rows })
            })
        }
        fn note_table_open(&self, connection: i64, database: Option<String>, schema: Option<String>, table: String) {
            self.noted.lock().unwrap().push((connection, database, schema, table));
        }
    }

    fn project() -> Listed {
        Listed { name: "demo".into(), path: "/work/demo".into() }
    }
    fn session(id: &str, project: &str) -> SessionFacts {
        SessionFacts { id: id.into(), provider: Some("codex".into()), project: project.into(), assistant: false, design_slug: None, title: Some("Fix the bug".into()) }
    }
    fn conn(kind: &str) -> AiConnection {
        AiConnection { id: 7, name: "shop".into(), kind: kind.into(), color: Some("#fa0".into()) }
    }
    async fn open(env: &Fake, kind: Value, target: Value) -> Result<Value, String> {
        resolve_open_tab_target(env, &project(), &kind, &target).await
    }

    #[tokio::test]
    async fn the_kind_and_the_target_shape_are_checked_first() {
        let env = Fake::default();
        assert_eq!(open(&env, json!("window"), json!({})).await.unwrap_err(), "`kind` must be one of: chat, terminal, database, file, git, settings.");
        assert_eq!(open(&env, json!(null), json!({})).await.unwrap_err(), "`kind` must be one of: chat, terminal, database, file, git, settings.");
        assert_eq!(open(&env, json!("terminal"), json!([1])).await.unwrap_err(), "`target` must be an object.");
        assert_eq!(open(&env, json!("terminal"), json!("x")).await.unwrap_err(), "`target` must be an object.");
        assert_eq!(open(&env, json!("terminal"), Value::Null).await.unwrap(), json!({"kind": "terminal"}));
    }

    /// ppm/70: a chat recorded on Antigravity or Cursor is not found under claude or codex (TS tries only those two), so it
    /// is "not a chat of the project", not a Claude chat.
    #[tokio::test]
    async fn an_antigravity_or_cursor_chat_is_not_opened_as_a_claude_chat() {
        let mut env = Fake::default();
        env.sessions = vec![
            SessionFacts { provider: Some("antigravity".into()), ..session("agychat001", "demo") },
            SessionFacts { provider: Some("cursor".into()), ..session("curchat001", "demo") },
        ];
        for id in ["agychat001", "curchat001"] {
            let not_owned = format!("Session {id} is not a chat of project \"demo\".");
            assert_eq!(open(&env, json!("chat"), json!({"sessionId": id})).await.unwrap_err(), not_owned);
            assert_eq!(open(&env, json!("chat"), json!({"sessionId": id, "providerId": "claude"})).await.unwrap_err(), not_owned);
        }
    }

    #[tokio::test]
    async fn git_and_settings_targets_are_closed_sets() {
        let env = Fake::default();
        assert_eq!(open(&env, json!("git"), json!({})).await.unwrap(), json!({"kind": "git", "view": "review"}));
        assert_eq!(open(&env, json!("git"), json!({"view": null})).await.unwrap(), json!({"kind": "git", "view": "review"}));
        assert_eq!(open(&env, json!("git"), json!({"view": "log"})).await.unwrap(), json!({"kind": "git", "view": "log"}));
        assert_eq!(open(&env, json!("git"), json!({"view": "blame"})).await.unwrap_err(), "`target.view` must be \"review\" or \"log\".");
        assert_eq!(open(&env, json!("settings"), json!({})).await.unwrap(), json!({"kind": "settings"}));
        assert_eq!(open(&env, json!("settings"), json!({"section": ""})).await.unwrap(), json!({"kind": "settings"}));
        assert_eq!(open(&env, json!("settings"), json!({"section": "ai-provider"})).await.unwrap(), json!({"kind": "settings", "section": "ai-provider"}));
        assert_eq!(
            open(&env, json!("settings"), json!({"section": "general", "field": "auth.password"})).await.unwrap(),
            json!({"kind": "settings", "section": "general", "field": "auth.password"})
        );
        assert!(open(&env, json!("settings"), json!({"section": "general", "field": "Auth\"x"})).await.is_err());
        for bad in [json!("AI"), json!("1ab"), json!("a_b"), json!("a".repeat(41)), json!(5)] {
            assert_eq!(open(&env, json!("settings"), json!({"section": bad})).await.unwrap_err(), "`target.section` is not a Settings section id.");
        }
    }

    #[tokio::test]
    async fn a_chat_is_opened_only_when_it_is_the_projects_and_not_an_assistant_or_design_chat() {
        let mut env = Fake::default();
        env.sessions = vec![
            session("abcdefgh1", "demo"),
            session("otherproj1", "elsewhere"),
            SessionFacts { assistant: true, ..session("assistant1", "__assistant__") },
            SessionFacts { design_slug: Some("landing".into()), ..session("designchat1", "demo") },
            SessionFacts { title: Some("é".repeat(150)), ..session("longtitle1", "demo") },
        ];
        assert_eq!(open(&env, json!("chat"), json!({})).await.unwrap(), json!({"kind": "chat"}));
        assert_eq!(open(&env, json!("chat"), json!({"providerId": "claude"})).await.unwrap(), json!({"kind": "chat", "providerId": "claude"}));
        assert_eq!(open(&env, json!("chat"), json!({"providerId": "gemini"})).await.unwrap_err(), "`target.providerId` must be \"claude\" or \"codex\".");
        assert_eq!(open(&env, json!("chat"), json!({"providerId": null})).await.unwrap_err(), "`target.providerId` must be \"claude\" or \"codex\".");
        assert_eq!(
            open(&env, json!("chat"), json!({"sessionId": "abcdefgh1"})).await.unwrap(),
            json!({"kind": "chat", "sessionId": "abcdefgh1", "providerId": "codex", "title": "Fix the bug"})
        );
        assert_eq!(open(&env, json!("chat"), json!({"sessionId": "abcdefgh1", "providerId": "codex"})).await.unwrap()["providerId"], "codex");
        assert_eq!(open(&env, json!("chat"), json!({"sessionId": "abcdefgh1", "providerId": "claude"})).await.unwrap_err(), "Session abcdefgh1 is not a chat of project \"demo\".");
        assert_eq!(open(&env, json!("chat"), json!({"sessionId": "short"})).await.unwrap_err(), "`sessionId` is not a valid session id; take one from chat_list_sessions or chat_search.");
        assert_eq!(open(&env, json!("chat"), json!({"sessionId": 5})).await.unwrap_err(), "`sessionId` is not a valid session id; take one from chat_list_sessions or chat_search.");
        assert_eq!(open(&env, json!("chat"), json!({"sessionId": "otherproj1"})).await.unwrap_err(), "Session otherproj1 is not a chat of project \"demo\".");
        assert_eq!(open(&env, json!("chat"), json!({"sessionId": "nosuchchat1"})).await.unwrap_err(), "Session nosuchchat1 is not a chat of project \"demo\".");
        assert_eq!(open(&env, json!("chat"), json!({"sessionId": "assistant1"})).await.unwrap_err(), "That is a PPM Assistant chat, not one of the project's chats.");
        assert_eq!(open(&env, json!("chat"), json!({"sessionId": "designchat1"})).await.unwrap_err(), "That chat belongs to the design \"landing\" and opens with it; ask the user to open the design.");
        assert_eq!(open(&env, json!("chat"), json!({"sessionId": "longtitle1"})).await.unwrap()["title"].as_str().unwrap().chars().count(), 100);
    }

    #[tokio::test]
    async fn a_file_names_its_line_and_the_resolvers_refusals_name_target_path() {
        let mut env = Fake::default();
        env.files = vec![("src/a.rs".into(), "src/a.rs".into(), Some("demo".into())), ("/etc/hosts".into(), "/etc/hosts".into(), None)];
        assert_eq!(open(&env, json!("file"), json!({"path": "src/a.rs", "line": 12})).await.unwrap(), json!({"kind": "file", "filePath": "src/a.rs", "projectName": "demo", "line": 12}));
        assert_eq!(open(&env, json!("file"), json!({"path": "/etc/hosts"})).await.unwrap(), json!({"kind": "file", "filePath": "/etc/hosts", "projectName": null}));
        assert_eq!(open(&env, json!("file"), json!({"path": "src/a.rs", "line": 12.0})).await.unwrap()["line"], 12);
        for bad in [json!(0), json!(-3), json!(1.5), json!(10_000_001), json!("7")] {
            assert_eq!(open(&env, json!("file"), json!({"path": "src/a.rs", "line": bad})).await.unwrap_err(), "`target.line` must be a line number from 1.");
        }
        assert_eq!(open(&env, json!("file"), json!({"path": "missing"})).await.unwrap_err(), "There is no file at that path. `target.path` was not found.");
    }

    #[tokio::test]
    async fn a_database_tab_names_only_normalised_fields_and_a_table_open_is_proven_then_noted() {
        let mut env = Fake::default();
        env.connections = vec![(conn("sqlite"), true), (AiConnection { id: 8, name: "hidden".into(), ..conn("sqlite") }, false), (AiConnection { id: 9, name: "pg".into(), kind: "postgres".into(), color: None }, true)];
        assert_eq!(
            open(&env, json!("database"), json!({"connectionId": 7, "table": "books", "schema": "ignored", "path": "x"})).await.unwrap(),
            json!({"kind": "database", "connectionId": 7, "connectionName": "shop", "dbType": "sqlite", "color": "#fa0", "schema": "ignored", "table": "books"})
        );
        assert_eq!(env.noted.lock().unwrap().as_slice(), [(7, None, Some("ignored".to_owned()), "books".to_owned())]);
        // A new Query tab on a connection reads nothing, so nothing is noted.
        env.noted.lock().unwrap().clear();
        assert_eq!(open(&env, json!("database"), json!({"connectionId": "shop"})).await.unwrap(), json!({"kind": "database", "connectionId": 7, "connectionName": "shop", "dbType": "sqlite", "color": "#fa0"}));
        assert!(env.noted.lock().unwrap().is_empty());
        assert_eq!(open(&env, json!("database"), json!({"connectionId": 99})).await.unwrap_err(), "No saved connection has that id or name. Call db_list_connections for the list.");
        assert_eq!(open(&env, json!("database"), json!({})).await.unwrap_err(), "No saved connection has that id or name. Call db_list_connections for the list.");
        assert!(open(&env, json!("database"), json!({"connectionId": 8, "table": "t"})).await.unwrap_err().starts_with("Connection \"hidden\" is not available to the AI"));
        for bad in [json!({"connectionId": 7, "table": "a\nb"}), json!({"connectionId": 7, "schema": "x".repeat(201)}), json!({"connectionId": 7, "database": 5}), json!({"connectionId": 7, "table": "a\0"})] {
            assert_eq!(open(&env, json!("database"), bad).await.unwrap_err(), "`target.table`, `schema` and `database` must be names of at most 200 characters.");
        }
        assert!(env.noted.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_table_whose_read_cannot_be_proven_is_refused_and_never_noted() {
        let mut env = Fake::default();
        env.connections = vec![(AiConnection { id: 9, name: "pg".into(), kind: "postgres".into(), color: None }, true)];
        *env.catalog_rows.lock().unwrap() = Some(Ok(vec![vec![Value::String(json!({
            "views": [["public", "books", "SELECT pg_terminate_backend(1) AS x"]], "policies": null, "generated": null, "domains": null,
            "shadowed": null, "types": null, "columns": null, "operators": null,
        }).to_string())]]));
        assert_eq!(
            open(&env, json!("database"), json!({"connectionId": 9, "table": "books", "schema": "public"})).await.unwrap_err(),
            "Not opened: a table tab reads \"books\" as soon as it shows, and PPM cannot prove that read has no other effect (it reads the view public.books, whose definition calls pg_terminate_backend(), which is not on PPM's list of functions known to only read). Read it with db_query, which asks the user first, or ask the user to open it themselves."
        );
        assert!(env.noted.lock().unwrap().is_empty());
        // The same table with a plain definition is opened, and the load is marked for the audit.
        *env.catalog_rows.lock().unwrap() = Some(Ok(vec![vec![Value::String(json!({
            "views": null, "policies": null, "generated": null, "domains": null, "shadowed": null, "types": null, "columns": null, "operators": null,
        }).to_string())]]));
        let ok = open(&env, json!("database"), json!({"connectionId": 9, "table": "books", "database": "sales"})).await.unwrap();
        assert_eq!(ok["database"], "sales");
        assert_eq!(env.noted.lock().unwrap().as_slice(), [(9, Some("sales".to_owned()), None, "books".to_owned())]);
        // A catalog that cannot be read is no proof.
        *env.catalog_rows.lock().unwrap() = Some(Err("connection refused".into()));
        assert!(open(&env, json!("database"), json!({"connectionId": 9, "table": "books"})).await.unwrap_err().contains("(PPM could not read the catalog to check what it reaches (connection refused))"));
    }
}
