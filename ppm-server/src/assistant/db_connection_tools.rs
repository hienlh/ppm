//! `db_connection_save`, `db_connection_delete`, and `db_connection_test` on the Assistant's MCP
//! endpoint (`assistant-db-connection-{tools,save-tool,edit-tool,lookup}.ts` and
//! `assistant-approval-summary-db-connection.ts`, pin `b22b8718`).
//!
//! Confined to the exact 6 saved-connection routes (`DB_CONNECTION_ROUTES`) through `route_call`.
//! Refuses passwords in URLs, refuses private/protected SQLite files, refuses pointing a connection
//! with a saved secret at another endpoint, refuses `ai_access = 0` connections, re-checks state
//! after every approval card, and rate-limits `db_connection_test` to 10/minute per chat.
use super::approval_broker::{self as broker, Ask, Verdict};
use super::card_summary::{exact_fact, fact};
use super::route_call::{allow, caller, Rule};
use super::settings_route::CallRoute;
use super::settings_write::{not_approved, Answer, Refusal};
use crate::{
    api,
    database::{assistant_exec, js_trim},
    Server,
};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const SAVE: &str = "db_connection_save";
pub(crate) const DELETE: &str = "db_connection_delete";
pub(crate) const TEST: &str = "db_connection_test";
pub(crate) const TOOLS: &[&str] = &[SAVE, DELETE, TEST];

pub(crate) const MAX_TESTS_PER_MINUTE: usize = 10;
const MINUTE_MS: u64 = 60_000;

/// The exact 6 routes this family may call (matching TS `DB_CONNECTION_ROUTES`).
pub(crate) const DB_CONNECTION_ROUTES: &[Rule] = &[
    allow("GET", "/api/db/connections"),
    allow("GET", "/api/db/connections/:id/config"),
    allow("POST", "/api/db/connections"),
    allow("PUT", "/api/db/connections/:id"),
    allow("DELETE", "/api/db/connections/:id"),
    allow("POST", "/api/db/connections/:id/test"),
];

const READ_ONLY_NEW: &str = "Yes — the AI can only read; switch it off in PPM to allow writes";

fn engine_label(kind: &str) -> &str {
    match kind {
        "postgres" => "PostgreSQL",
        "mysql" => "MySQL",
        "mariadb" => "MariaDB",
        "sqlite" => "SQLite",
        other => other,
    }
}

fn is_db_type(v: &Value) -> Option<&'static str> {
    match v.as_str()? {
        "postgres" => Some("postgres"),
        "mysql" => Some("mysql"),
        "mariadb" => Some("mariadb"),
        "sqlite" => Some("sqlite"),
        _ => None,
    }
}

fn text<T>(msg: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal::Text(msg.into()))
}

// ---- Test rate limiter -------------------------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct TestLimiter {
    runs: Mutex<HashMap<String, Vec<u64>>>,
}

impl TestLimiter {
    pub(crate) fn take(&self, session_id: &str, now_ms: u64) -> bool {
        let mut guard = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, list| {
            list.retain(|&at| now_ms.saturating_sub(at) < MINUTE_MS);
            !list.is_empty()
        });
        let recent = guard.entry(session_id.to_owned()).or_default();
        if recent.len() >= MAX_TESTS_PER_MINUTE {
            return false;
        }
        recent.push(now_ms);
        true
    }
}

fn global_test_limiter() -> &'static TestLimiter {
    static LIMITER: OnceLock<TestLimiter> = OnceLock::new();
    LIMITER.get_or_init(TestLimiter::default)
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---- Listed connection & route lookup ----------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Listed {
    id: i64,
    name: String,
    kind: String,
    readonly: i64,
    group_name: Option<String>,
    server: Option<String>,
    ai_access: Option<i64>,
    color: Option<String>,
    password_mode: Option<String>,
    logged_in: bool,
    updated_at: Option<String>,
}

impl Listed {
    fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            id: v.get("id")?.as_i64()?,
            name: v.get("name")?.as_str()?.to_owned(),
            kind: v.get("type")?.as_str()?.to_owned(),
            readonly: v.get("readonly").and_then(Value::as_i64).unwrap_or(1),
            group_name: v.get("group_name").and_then(Value::as_str).map(str::to_owned),
            server: v.get("server").and_then(Value::as_str).map(str::to_owned),
            ai_access: v.get("ai_access").and_then(Value::as_i64),
            color: v.get("color").and_then(Value::as_str).map(str::to_owned),
            password_mode: v.get("password_mode").and_then(Value::as_str).map(str::to_owned),
            logged_in: v.get("logged_in").and_then(Value::as_bool).unwrap_or(false),
            updated_at: v.get("updated_at").and_then(Value::as_str).map(str::to_owned),
        })
    }

    fn same_config(&self, other: &Self) -> bool {
        self.id == other.id
            && self.name == other.name
            && self.kind == other.kind
            && self.readonly == other.readonly
            && self.group_name == other.group_name
            && self.server == other.server
            && self.ai_access == other.ai_access
            && self.color == other.color
            && self.password_mode == other.password_mode
            && self.updated_at == other.updated_at
    }
}

fn connection_path(id: i64, sub: &str) -> String {
    format!("/api/db/connections/{id}{sub}")
}

struct Ctx<'a> {
    s: &'a Server,
    session: &'a str,
    route: CallRoute,
    project_roots: Vec<PathBuf>,
    home_override: Option<PathBuf>,
    limiter: &'a TestLimiter,
    now_ms: u64,
}

impl Ctx<'_> {
    async fn ask(&self, ask: Ask) -> Verdict {
        broker::request(self.s, super::ASSISTANT_PROJECT, self.session, ask).await
    }

    async fn list(&self) -> Result<Vec<Listed>, String> {
        let r = (self.route)("GET", "/api/db/connections".into(), None).await;
        match r.data.as_ref().and_then(Value::as_array).filter(|_| r.ok) {
            Some(items) => Ok(items.iter().filter_map(Listed::from_json).collect()),
            None => Err(format!("Could not read the connections: {}", r.error_text())),
        }
    }

    async fn read_editable(&self, id: i64) -> Result<Value, String> {
        let r = (self.route)("GET", connection_path(id, "/config"), None).await;
        match r.data.as_ref().filter(|v| r.ok && !v.is_null()) {
            Some(v) => Ok(v.clone()),
            None => Err(format!("Could not read the connection's settings: {}", r.error_text())),
        }
    }
}

// ---- Validation helpers ------------------------------------------------------------------------------------------

fn connection_id_arg(value: Option<&Value>) -> Option<i64> {
    let v = value?;
    if let Some(f) = v.as_f64() {
        if f.fract() == 0.0 && f > 0.0 && f <= 9_007_199_254_740_991.0 {
            return Some(f as i64);
        }
        return None;
    }
    if let Some(s) = v.as_str() {
        let trimmed = js_trim(s);
        if (1..=15).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return trimmed.parse::<i64>().ok();
        }
    }
    None
}

fn available_connection<'a>(list: &'a [Listed], id_arg: Option<&Value>) -> Result<&'a Listed, String> {
    let Some(id) = connection_id_arg(id_arg) else {
        return Err("`id` must be a connection id from db_list_connections.".into());
    };
    let Some(conn) = list.iter().find(|c| c.id == id) else {
        return Err(format!("No saved connection has the id {id}. Call db_list_connections for the list."));
    };
    if conn.ai_access == Some(0) {
        return Err(format!(
            "Connection #{id} is not available to the AI chat; the user changes it in PPM themselves."
        ));
    }
    Ok(conn)
}

fn name_problem(name: &str, list: &[Listed], except_id: Option<i64>) -> Option<String> {
    if name.is_empty() || name.encode_utf16().count() > 100 || name.chars().any(char::is_control) {
        return Some("`name` must be 1-100 characters with no control characters.".into());
    }
    if list.iter().any(|c| c.name == name && Some(c.id) != except_id) {
        return Some(format!("A connection is already named \"{name}\"."));
    }
    None
}

fn is_hex_color(s: &str) -> bool {
    s.strip_prefix('#')
        .is_some_and(|hex| matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

struct Decor {
    folder: Option<Option<String>>,
    color: Option<Option<String>>,
}

fn decor_args(args: &Value) -> Result<Decor, String> {
    let mut folder = None;
    if let Some(g) = args.get("group") {
        match g {
            Value::Null => folder = Some(None),
            Value::String(s) if s.is_empty() => folder = Some(None),
            Value::String(s) if s.trim().encode_utf16().count() <= 100 && !s.chars().any(char::is_control) => {
                let t = s.trim();
                folder = Some((!t.is_empty()).then(|| t.to_owned()));
            }
            _ => return Err("`group` must be a folder name of at most 100 characters, or null for none.".into()),
        }
    }
    let mut color = None;
    if let Some(c) = args.get("color") {
        match c {
            Value::Null => color = Some(None),
            Value::String(s) if is_hex_color(s) => color = Some(Some(s.to_ascii_lowercase())),
            _ => return Err("`color` must be #rgb or #rrggbb, or null to clear it.".into()),
        }
    }
    Ok(Decor { folder, color })
}

fn password_mode_arg(value: Option<&Value>) -> Result<Option<&'static str>, String> {
    match value {
        None => Ok(None),
        Some(v) if v.as_str() == Some("save") => Ok(Some("save")),
        Some(v) if v.as_str() == Some("ask") => Ok(Some("ask")),
        _ => Err("`passwordMode` must be \"save\" or \"ask\".".into()),
    }
}

struct SaveTarget {
    connection_string: Option<String>,
    path: Option<String>,
    /// Exact native canonical `PathBuf` captured before approval (never lossily converted).
    native_real_path: Option<PathBuf>,
    shown_url: Option<String>,
    shown_file: Option<String>,
}

fn url_problem(kind: &str, url: &str) -> Option<String> {
    if assistant_exec::url_has_password(url) {
        return Some(
            "The URL holds a password, which the Assistant never handles. Give the URL without it: the user types the \
             password in PPM (the connection's form), or pass `passwordMode: \"ask\"` so PPM asks for it each time it opens."
                .into(),
        );
    }
    assistant_exec::validate_server_url(kind, url).err()
}

fn check_sqlite_file(file: &str, ctx: &Ctx<'_>) -> Result<(String, PathBuf), String> {
    if !Path::new(file.trim()).is_absolute() {
        return Err("`file` must be the database file's full path.".into());
    }
    if let Some(refusal) = assistant_exec::sqlite_path_refusal_ai(
        ctx.s,
        file,
        &ctx.project_roots,
        ctx.home_override.as_deref(),
    ) {
        return Err(refusal);
    }
    let native = assistant_exec::sqlite_real_path_native(file, ctx.home_override.as_deref());
    let real = assistant_exec::sqlite_canonical_to_storage_utf8(native.clone())?;
    let is_file = std::fs::metadata(&native).is_ok_and(|m| m.is_file());
    if is_file {
        Ok((real, native))
    } else {
        Err(format!("There is no database file at {real}."))
    }
}

fn target_arg(kind: &str, args: &Value, ctx: &Ctx<'_>) -> Result<Option<SaveTarget>, String> {
    if kind == "sqlite" {
        if args.get("url").is_some() {
            return Err("A SQLite connection takes `file`, not `url`.".into());
        }
        let Some(f) = args.get("file") else {
            return Ok(None);
        };
        let Some(file) = f.as_str() else {
            return Err("`file` must be the database file's full path.".into());
        };
        let (real, native) = check_sqlite_file(file, ctx)?;
        return Ok(Some(SaveTarget {
            connection_string: None,
            path: Some(real.clone()),
            native_real_path: Some(native),
            shown_url: None,
            shown_file: Some(real),
        }));
    }
    if args.get("file").is_some() {
        return Err(format!("A {kind} connection takes `url`, not `file`."));
    }
    let Some(u) = args.get("url") else {
        return Ok(None);
    };
    let Some(raw) = u.as_str().filter(|s| !js_trim(s).is_empty()) else {
        return Err("`url` must be the server's URL, like postgres://user@host:5432/db.".into());
    };
    let trimmed = js_trim(raw);
    if let Some(problem) = url_problem(kind, trimmed) {
        return Err(problem);
    }
    Ok(Some(SaveTarget {
        connection_string: Some(trimmed.to_owned()),
        path: None,
        native_real_path: None,
        shown_url: Some(assistant_exec::url_redact(raw)),
        shown_file: None,
    }))
}

// ---- Approval summaries ------------------------------------------------------------------------------------------

fn push_target_facts(facts: &mut Vec<Value>, url: Option<&str>, file: Option<&str>, prefix: &str, tone: Option<&str>) {
    if let Some(u) = url {
        facts.push(exact_fact(&format!("{prefix}URL"), u, tone));
    }
    if let Some(f) = file {
        facts.push(exact_fact(&format!("{prefix}File"), f, tone));
    }
}

fn push_decor_facts(facts: &mut Vec<Value>, folder: Option<&Option<String>>, color: Option<&Option<String>>) {
    if let Some(f) = folder {
        facts.push(fact("Folder", f.as_deref().unwrap_or("None"), None));
    }
    if let Some(c) = color {
        facts.push(fact("Colour", c.as_deref().unwrap_or("None"), None));
    }
}

fn push_password_fact(facts: &mut Vec<Value>, kind: &str, mode: &str) {
    if kind == "sqlite" {
        return;
    }
    facts.push(fact(
        "Password",
        if mode == "ask" {
            "Asked each time the connection opens"
        } else {
            "None saved — the user types it in PPM if the database needs one"
        },
        None,
    ));
}

fn read_only_now(conn: &Listed) -> Value {
    if conn.readonly != 0 {
        fact("Read-only", "Yes", None)
    } else {
        fact("Read-only", "No — writes are allowed", Some("warning"))
    }
}

fn create_summary(
    name: &str,
    kind: &str,
    password_mode: &str,
    target: &SaveTarget,
    decor: &Decor,
) -> Value {
    let mut facts = Vec::new();
    push_target_facts(&mut facts, target.shown_url.as_deref(), target.shown_file.as_deref(), "", None);
    push_password_fact(&mut facts, kind, password_mode);
    push_decor_facts(&mut facts, decor.folder.as_ref(), decor.color.as_ref());
    facts.push(fact("Read-only", READ_ONLY_NEW, None));
    facts.push(fact("Available to the AI chat", "Yes", None));
    json!({
        "headline": format!("Add the {} connection \"{name}\"", engine_label(kind)),
        "facts": facts,
    })
}

fn edit_summary(
    conn: &Listed,
    new_name: Option<&str>,
    now_target: Option<(Option<&str>, Option<&str>)>,
    next_target: Option<&SaveTarget>,
    password_mode: Option<&str>,
    folder: Option<&Option<String>>,
    color: Option<&Option<String>>,
) -> Value {
    let headline = match new_name {
        Some(n) => format!("Rename the connection \"{}\" to \"{n}\"", conn.name),
        None => format!("Change the connection \"{}\"", conn.name),
    };
    let mut facts = vec![exact_fact(
        "Connection",
        &format!("{} ({}, #{})", conn.name, engine_label(&conn.kind), conn.id),
        None,
    )];
    if let Some(n) = new_name {
        facts.push(exact_fact("New name", n, None));
    }
    if let Some(next) = next_target {
        if let Some((now_u, now_f)) = now_target {
            push_target_facts(&mut facts, now_u, now_f, "Now: ", None);
        }
        push_target_facts(&mut facts, next.shown_url.as_deref(), next.shown_file.as_deref(), "New ", Some("warning"));
    }
    if let Some(m) = password_mode {
        push_password_fact(&mut facts, &conn.kind, m);
    }
    push_decor_facts(&mut facts, folder, color);
    facts.push(read_only_now(conn));
    json!({
        "headline": headline,
        "facts": facts,
    })
}

fn delete_summary(conn: &Listed) -> Value {
    let mut facts = vec![exact_fact(
        "Connection",
        &format!("{} ({}, #{})", conn.name, engine_label(&conn.kind), conn.id),
        None,
    )];
    if let Some(server) = conn.server.as_deref().filter(|s| !s.is_empty()) {
        facts.push(exact_fact(if conn.kind == "sqlite" { "File" } else { "Server" }, server, None));
    }
    if let Some(group) = conn.group_name.as_deref().filter(|g| !g.is_empty()) {
        facts.push(fact("Folder", group, None));
    }
    facts.push(read_only_now(conn));
    json!({
        "headline": format!("Delete the connection \"{}\" from PPM", conn.name),
        "facts": facts,
        "warning": "The database itself is not touched. PPM forgets how to reach it, with any password it saved; this cannot be undone.",
    })
}

// ---- Handlers ----------------------------------------------------------------------------------------------------

pub(crate) async fn call(s: &Server, session: &str, tool: &str, args: Value) -> Answer {
    let project_roots = if tool == SAVE {
        api::db(s.clone(), |db| {
            let mut st = db.prepare("SELECT path FROM projects WHERE name != ?1")?;
            let rows = st
                .query_map([super::ASSISTANT_PROJECT], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows.into_iter().map(PathBuf::from).collect::<Vec<_>>())
        })
        .await
        .map_err(|e| Refusal::Text(format!("Could not read registered projects: {}", e.1)))?
    } else {
        Vec::new()
    };

    let ctx = Ctx {
        s,
        session,
        route: caller(s.clone(), DB_CONNECTION_ROUTES),
        project_roots,
        home_override: None,
        limiter: global_test_limiter(),
        now_ms: now_epoch_ms(),
    };
    match tool {
        SAVE => save(&ctx, &args).await,
        DELETE => delete(&ctx, &args).await,
        TEST => test_conn(&ctx, &args).await,
        _ => text(format!("Unknown database connection tool: {tool}")),
    }
}

async fn save(ctx: &Ctx<'_>, args: &Value) -> Answer {
    let list = ctx.list().await.map_err(Refusal::Text)?;
    if args.get("id").is_some() {
        return edit(ctx, args, &list).await;
    }

    let Some(raw_name) = args.get("name").and_then(Value::as_str) else {
        return text("`name` is required: what the connection is called in PPM.");
    };
    let name = js_trim(raw_name);
    if let Some(problem) = name_problem(name, &list, None) {
        return text(format!("Not added: {problem}"));
    }
    let Some(kind) = args.get("type").and_then(is_db_type) else {
        return text("`type` must be postgres, mysql, mariadb or sqlite.");
    };
    let mode = password_mode_arg(args.get("passwordMode")).map_err(Refusal::Text)?;
    if mode.is_some() && kind == "sqlite" {
        return text("A SQLite file has no password: leave `passwordMode` out.");
    }
    let target = match target_arg(kind, args, ctx) {
        Ok(Some(t)) => t,
        Ok(None) => {
            return text(if kind == "sqlite" {
                "`file` is required for a SQLite connection."
            } else {
                "`url` is required for a server connection."
            });
        }
        Err(e) => return text(format!("Not added: {e}")),
    };
    let decor = decor_args(args).map_err(Refusal::Text)?;
    let password_mode = mode.unwrap_or("save");

    // Exact key order matching TS `assistant-db-connection-save-tool.ts:45` (`...decor` uses `folder`/`color`).
    let mut input = Map::new();
    input.insert("name".into(), json!(name));
    input.insert("type".into(), json!(kind));
    if let Some(u) = &target.shown_url {
        input.insert("url".into(), json!(u));
    }
    if let Some(f) = &target.shown_file {
        input.insert("file".into(), json!(f));
    }
    if kind != "sqlite" {
        input.insert("passwordMode".into(), json!(password_mode));
    }
    if let Some(f) = &decor.folder {
        input.insert("folder".into(), json!(f));
    }
    if let Some(c) = &decor.color {
        input.insert("color".into(), json!(c));
    }

    let verdict = ctx
        .ask(Ask {
            tool: SAVE,
            input: Value::Object(input),
            summary: create_summary(name, kind, password_mode, &target, &decor),
            connection_id: None,
            touches_private: false,
            always_ask: None,
        })
        .await;
    if !matches!(verdict, Verdict::Approved { .. }) {
        return Err(not_approved(&format!("add connection {name}"), &verdict));
    }

    // Re-check after waiting for approval.
    let after = match ctx.list().await {
        Ok(l) => l,
        Err(e) => return text(format!("Not added: {e}")),
    };
    let stale = name_problem(name, &after, None).or_else(|| {
        target.path.as_deref().zip(target.native_real_path.as_ref()).and_then(|(p, expected_native)| {
            (assistant_exec::sqlite_real_path_native(p, ctx.home_override.as_deref()) != *expected_native)
                .then(|| format!("{p} changed while the card waited."))
        })
    });
    if let Some(stale) = stale {
        return text(format!("Not added: {stale} Nothing was saved; read db_list_connections and ask again."));
    }

    let connection_config = if kind == "sqlite" {
        json!({ "type": kind, "path": target.path })
    } else {
        let mut cfg = Map::new();
        cfg.insert("type".into(), json!(kind));
        cfg.insert("connectionString".into(), json!(target.connection_string));
        if password_mode == "ask" {
            cfg.insert("passwordMode".into(), json!("askPassword"));
        }
        Value::Object(cfg)
    };
    let mut body = Map::new();
    body.insert("type".into(), json!(kind));
    body.insert("name".into(), json!(name));
    body.insert("connectionConfig".into(), connection_config);
    if let Some(Some(folder)) = &decor.folder {
        body.insert("groupName".into(), json!(folder));
    }
    if let Some(Some(color)) = &decor.color {
        body.insert("color".into(), json!(color));
    }

    let r = (ctx.route)("POST", "/api/db/connections".into(), Some(Value::Object(body))).await;
    let Some(data) = r.data.as_ref().filter(|_| r.ok) else {
        return text(format!("Not added: {}", r.error_text()));
    };
    let mut out = Map::new();
    out.insert("outcome".into(), json!("created"));
    out.insert("id".into(), data["id"].clone());
    out.insert("name".into(), data["name"].clone());
    out.insert("type".into(), json!(kind));
    out.insert("readonly".into(), json!(data["readonly"].as_i64().unwrap_or(1) != 0));
    out.insert("availableToAi".into(), json!(data["ai_access"].as_i64().unwrap_or(1) != 0));
    if kind != "sqlite" && password_mode == "save" {
        out.insert(
            "note".into(),
            json!("No password is saved. If the database needs one, the user types it in PPM's connection form."),
        );
    }
    Ok(Value::Object(out))
}

fn has_saved_secret(editable: &Value) -> bool {
    editable["hasPassword"].as_bool().unwrap_or(false)
        || editable["ssh"]["hasPassword"].as_bool().unwrap_or(false)
        || editable["ssh"]["hasPassphrase"].as_bool().unwrap_or(false)
        || editable["ssl"]["hasKeyPassword"].as_bool().unwrap_or(false)
}

fn ask_mode(editable: &Value) -> bool {
    matches!(editable["passwordMode"].as_str(), Some("askPassword" | "askUser"))
}

fn editable_form_settings(editable: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    if editable["type"] == "sqlite" {
        return out;
    }
    if let Some(obj) = editable.as_object() {
        for (k, v) in obj {
            if !matches!(k.as_str(), "type" | "connectionString" | "hasPassword" | "ssh" | "ssl") {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

async fn edit(ctx: &Ctx<'_>, args: &Value, list: &[Listed]) -> Answer {
    let conn = available_connection(list, args.get("id")).map_err(Refusal::Text)?.clone();
    if let Some(t) = args.get("type") {
        if t.as_str() != Some(conn.kind.as_str()) {
            return text(format!("\"{}\" is a {} connection; a connection keeps its type.", conn.name, conn.kind));
        }
    }
    let editable = ctx.read_editable(conn.id).await.map_err(Refusal::Text)?;
    let expected_row = api::db(ctx.s.clone(), {
        let id = conn.id;
        move |db| assistant_exec::find_connection_by_id(db, id)
    })
    .await
    .map_err(|e| Refusal::Text(e.1))?;
    let Some(expected_row) = expected_row.filter(|r| r.ai_access && r.name == conn.name && r.kind == conn.kind) else {
        return text(format!("No saved connection has the id {}. Call db_list_connections for the list.", conn.id));
    };

    let mut new_name: Option<String> = None;
    if let Some(n) = args.get("name") {
        let Some(raw) = n.as_str() else {
            return text("`name`, when given, must be text.");
        };
        let trimmed = js_trim(raw);
        if trimmed != conn.name {
            if let Some(problem) = name_problem(trimmed, list, Some(conn.id)) {
                return text(format!("Not changed: {problem}"));
            }
            new_name = Some(trimmed.to_owned());
        }
    }

    let mode = password_mode_arg(args.get("passwordMode")).map_err(Refusal::Text)?;
    if mode.is_some() && conn.kind == "sqlite" {
        return text("A SQLite file has no password: leave `passwordMode` out.");
    }
    let editable_type = editable["type"].as_str().unwrap_or(&conn.kind);
    let mut next = match target_arg(editable_type, args, ctx) {
        Ok(t) => t,
        Err(e) => return text(format!("Not changed: {e}")),
    };
    let decor = decor_args(args).map_err(Refusal::Text)?;

    let now_url: Option<String>;
    let now_file: Option<String>;
    let mut mode_change: Option<&'static str> = None;
    if editable_type == "sqlite" {
        let cur_native = assistant_exec::sqlite_real_path_native(
            editable["path"].as_str().unwrap_or(""),
            ctx.home_override.as_deref(),
        );
        if next.as_ref().and_then(|t| t.native_real_path.as_ref()).is_some_and(|p| *p == cur_native) {
            next = None;
        }
        now_url = None;
        now_file = Some(
            cur_native
                .to_str()
                .map(crate::platform::strip_windows_verbatim)
                .unwrap_or_else(|| cur_native.display().to_string()),
        );
    } else {
        let cur_cs = editable.get("connectionString").and_then(Value::as_str);
        now_url = Some(cur_cs.unwrap_or("(a URL PPM cannot read)").to_owned());
        now_file = None;
        if let Some(ref t) = next {
            if t.connection_string.as_deref() == cur_cs {
                next = None;
            }
        }
        if let Some(ref t) = next {
            if assistant_exec::url_endpoint_of(t.connection_string.as_deref())
                != assistant_exec::url_endpoint_of(cur_cs)
                && has_saved_secret(&editable)
            {
                return text(format!(
                    "Not changed: \"{}\" has a saved password, and this URL points it at another server or login. \
                     The password belongs to where it was typed: the user changes the server and re-enters the password in PPM.",
                    conn.name
                ));
            }
        }
        if let Some(m) = mode {
            if (m == "ask") != ask_mode(&editable) {
                mode_change = Some(m);
            }
        }
    }

    let folder = decor.folder.filter(|f| *f != conn.group_name);
    let color = decor.color.filter(|c| *c != conn.color);
    if new_name.is_none() && next.is_none() && mode_change.is_none() && folder.is_none() && color.is_none() {
        return text("Nothing to change: the connection already has these settings.");
    }

    // Exact key order matching TS `assistant-db-connection-edit-tool.ts:77` (`group` and `color`).
    // Notice `input["id"] = conn.id`, which `full_mode::hard_limit` checks against `db_write_connections`!
    let mut input = Map::new();
    input.insert("id".into(), json!(conn.id));
    if let Some(n) = &new_name {
        input.insert("name".into(), json!(n));
    }
    if let Some(t) = &next {
        if let Some(u) = &t.shown_url {
            input.insert("url".into(), json!(u));
        }
        if let Some(f) = &t.shown_file {
            input.insert("file".into(), json!(f));
        }
    }
    if let Some(m) = mode_change {
        input.insert("passwordMode".into(), json!(m));
    }
    if let Some(f) = &folder {
        input.insert("group".into(), json!(f));
    }
    if let Some(c) = &color {
        input.insert("color".into(), json!(c));
    }

    let summary = edit_summary(
        &conn,
        new_name.as_deref(),
        Some((now_url.as_deref(), now_file.as_deref())),
        next.as_ref(),
        mode_change,
        folder.as_ref(),
        color.as_ref(),
    );
    let verdict = ctx
        .ask(Ask {
            tool: SAVE,
            input: Value::Object(input),
            summary,
            connection_id: None,
            touches_private: false,
            always_ask: None,
        })
        .await;
    if !matches!(verdict, Verdict::Approved { .. }) {
        return Err(not_approved(&format!("change connection {}", conn.name), &verdict));
    }

    // Re-check connection state after approval.
    let after = match ctx.list().await {
        Ok(l) => l,
        Err(e) => return text(format!("Not changed: {e}")),
    };
    let still = available_connection(&after, Some(&json!(conn.id)));
    let editable_now = ctx.read_editable(conn.id).await;
    let editable_same = editable_now
        .as_ref()
        .is_ok_and(|now_v| serde_json::to_string(now_v).ok() == serde_json::to_string(&editable).ok());
    let row_now = api::db(ctx.s.clone(), {
        let id = conn.id;
        move |db| assistant_exec::find_connection_by_id(db, id)
    })
    .await
    .ok()
    .flatten();
    let row_same = row_now.as_ref().is_some_and(|r| r.ai_access && expected_row.same_snapshot(r));
    let stale = match still {
        Err(_) => true,
        Ok(s) => {
            !s.same_config(&conn)
                || !editable_same
                || !row_same
                || new_name.as_deref().is_some_and(|n| name_problem(n, &after, Some(conn.id)).is_some())
                || next.as_ref().and_then(|t| t.path.as_deref().zip(t.native_real_path.as_ref())).is_some_and(
                    |(p, expected_native)| {
                        assistant_exec::sqlite_real_path_native(p, ctx.home_override.as_deref()) != *expected_native
                    },
                )
        }
    };
    if stale {
        return text(format!(
            "Not changed: \"{}\" changed while the card waited. Nothing was saved; read db_list_connections and ask again.",
            conn.name
        ));
    }

    let mut connection_config: Option<Value> = None;
    if editable_type == "sqlite" {
        if let Some(p) = next.as_ref().and_then(|t| t.path.as_deref()) {
            connection_config = Some(json!({ "type": "sqlite", "path": p }));
        }
    } else if next.is_some() || mode_change.is_some() {
        let mut cfg = editable_form_settings(&editable);
        cfg.insert("type".into(), json!(editable_type));
        cfg.insert("keepPassword".into(), json!(true));
        if let Some(cs) = next.as_ref().and_then(|t| t.connection_string.as_deref()) {
            cfg.insert("connectionString".into(), json!(cs));
        }
        if let Some(m) = mode_change {
            cfg.insert("passwordMode".into(), json!(if m == "save" { "save" } else { "askPassword" }));
        }
        connection_config = Some(Value::Object(cfg));
    }

    let mut body = Map::new();
    if let Some(n) = &new_name {
        body.insert("name".into(), json!(n));
    }
    if let Some(f) = &folder {
        body.insert("groupName".into(), json!(f));
    }
    if let Some(c) = &color {
        body.insert("color".into(), json!(c));
    }
    if let Some(cfg) = connection_config {
        body.insert("connectionConfig".into(), cfg);
    }

    let r = (ctx.route)("PUT", connection_path(conn.id, ""), Some(Value::Object(body))).await;
    if !r.ok {
        return text(format!("Not changed: {}", r.error_text()));
    }
    let data = r.data.as_ref();
    let final_name = data
        .and_then(|d| d["name"].as_str())
        .or(new_name.as_deref())
        .unwrap_or(&conn.name);
    let mut out = Map::new();
    out.insert("outcome".into(), json!("updated"));
    out.insert("id".into(), json!(conn.id));
    out.insert("name".into(), json!(final_name));
    if let Some(u) = next.as_ref().and_then(|t| t.shown_url.as_deref()) {
        out.insert("url".into(), json!(assistant_exec::url_redact(u)));
    }
    if let Some(f) = next.as_ref().and_then(|t| t.shown_file.as_deref()) {
        out.insert("file".into(), json!(f));
    }
    if let Some(cleared) = data
        .and_then(|d| d.get("secretsCleared"))
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        out.insert("secretsCleared".into(), Value::Array(cleared.clone()));
        out.insert("note".into(), json!("The user types these again in PPM's connection form."));
    }
    Ok(Value::Object(out))
}

async fn delete(ctx: &Ctx<'_>, args: &Value) -> Answer {
    let list = ctx.list().await.map_err(Refusal::Text)?;
    let conn = available_connection(&list, args.get("id")).map_err(Refusal::Text)?.clone();
    // Snapshot the full editable config & stored row revision before presenting the card so same-id
    // retargeting or config edits while the card waits invalidate the approval.
    let editable = ctx.read_editable(conn.id).await.map_err(Refusal::Text)?;
    let expected_row = api::db(ctx.s.clone(), {
        let id = conn.id;
        move |db| assistant_exec::find_connection_by_id(db, id)
    })
    .await
    .map_err(|e| Refusal::Text(e.1))?;
    let Some(expected_row) = expected_row.filter(|r| r.ai_access && r.name == conn.name && r.kind == conn.kind) else {
        return text(format!("No saved connection has the id {}. Call db_list_connections for the list.", conn.id));
    };

    let verdict = ctx
        .ask(Ask {
            tool: DELETE,
            input: json!({ "id": conn.id, "name": conn.name, "type": conn.kind }),
            summary: delete_summary(&conn),
            connection_id: None,
            touches_private: false,
            always_ask: None,
        })
        .await;
    if !matches!(verdict, Verdict::Approved { .. }) {
        return Err(not_approved(&format!("delete connection {}", conn.name), &verdict));
    }

    let stale_msg = || {
        text(format!(
            "Not deleted: connection #{} was renamed, changed or removed while the card waited. Read db_list_connections and ask again.",
            conn.id
        ))
    };

    let after = match ctx.list().await {
        Ok(l) => l,
        Err(e) => return text(format!("Not deleted: {e}")),
    };
    let still = available_connection(&after, Some(&json!(conn.id)));
    let editable_now = ctx.read_editable(conn.id).await;
    let editable_same = editable_now
        .as_ref()
        .is_ok_and(|now_v| serde_json::to_string(now_v).ok() == serde_json::to_string(&editable).ok());
    if !still.is_ok_and(|s| s.same_config(&conn)) || !editable_same {
        return stale_msg();
    }

    // Perform the delete inside one BEGIN IMMEDIATE transaction verifying the full row snapshot
    // (including sealed server config, SQLite path/real_path, readonly, ai_access, decor, updated_at)
    // so a concurrent same-id edit cannot be silently removed by a stale delete approval.
    match assistant_exec::delete_connection_if_unchanged(ctx.s, &expected_row).await {
        Ok(assistant_exec::DeleteGuarded::Deleted) => {
            Ok(json!({ "outcome": "deleted", "id": conn.id, "name": conn.name, "type": conn.kind }))
        }
        Ok(assistant_exec::DeleteGuarded::Stale) => stale_msg(),
        Err(e) => text(format!("Not deleted: {}", e.1)),
    }
}

async fn test_conn(ctx: &Ctx<'_>, args: &Value) -> Answer {
    let list = ctx.list().await.map_err(Refusal::Text)?;
    let conn = available_connection(&list, args.get("id")).map_err(Refusal::Text)?.clone();
    if conn.password_mode.as_deref().is_some_and(|m| !m.is_empty() && m != "save") && !conn.logged_in {
        return text(format!(
            "Not tested: \"{}\" asks for its password each time it opens, and nobody is logged in to it. The user opens it in PPM first.",
            conn.name
        ));
    }
    let editable = ctx.read_editable(conn.id).await.map_err(Refusal::Text)?;
    if !ctx.limiter.take(ctx.session, ctx.now_ms) {
        return text(format!(
            "Not tested: at most {MAX_TESTS_PER_MINUTE} connection tests a minute from one chat. Wait a minute."
        ));
    }

    let r = (ctx.route)("POST", connection_path(conn.id, "/test"), Some(json!({}))).await;
    let Some(data) = r.data.as_ref().filter(|_| r.ok) else {
        return text(format!("Not tested: {}", r.error_text()));
    };
    let ssh = (editable["type"] != "sqlite" && editable["ssh"]["enabled"] == true).then(|| {
        let host = editable["ssh"]["host"].as_str().unwrap_or("");
        let port = editable["ssh"]["port"].as_u64().unwrap_or(22);
        format!("{host}:{port}")
    });

    let mut out = Map::new();
    out.insert("connection".into(), json!(conn.name));
    out.insert("type".into(), json!(conn.kind));
    out.insert("ok".into(), json!(data["ok"].as_bool().unwrap_or(false)));
    if let Some(err) = data.get("error").and_then(Value::as_str).filter(|e| !e.is_empty()) {
        out.insert("error".into(), json!(err));
    }
    if conn.kind != "sqlite" {
        if let Some(server) = conn.server.as_deref().filter(|s| !s.is_empty()) {
            out.insert("host".into(), json!(server));
        }
    }
    if let Some(ssh) = ssh {
        out.insert("throughSsh".into(), json!(ssh));
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_limiter_enforces_ten_per_minute_per_session() {
        let limiter = TestLimiter::default();
        let base = 1_000_000u64;
        for i in 0..MAX_TESTS_PER_MINUTE {
            assert!(limiter.take("sess-a", base + i as u64 * 100), "call {i}");
        }
        assert!(!limiter.take("sess-a", base + 5_000));
        // Another session has its own quota.
        assert!(limiter.take("sess-b", base + 5_000));
        // After a minute, slots free up.
        assert!(limiter.take("sess-a", base + MINUTE_MS + 1));
    }

    #[test]
    fn url_helpers_refuse_and_redact_passwords() {
        assert!(assistant_exec::url_has_password("postgres://app:secret@db.example.com:5432/shop"));
        assert!(assistant_exec::url_has_password("postgres://app@db.example.com/shop?password=secret"));
        assert!(!assistant_exec::url_has_password("postgres://app@db.example.com:5432/shop"));
        assert_eq!(
            assistant_exec::url_redact("postgres://app:secret@db.example.com:5432/shop"),
            "postgres://app:***@db.example.com:5432/shop"
        );
        assert_eq!(
            assistant_exec::url_redact("postgres://app@db.example.com:5432/shop"),
            "postgres://app@db.example.com:5432/shop"
        );
        assert!(url_problem("postgres", "postgres://app:pw@h/d").is_some());
        assert!(url_problem("postgres", "mysql://app@h/d").is_some());
        assert_eq!(url_problem("postgres", "postgres://app@h:5432/d"), None);
    }

    #[tokio::test]
    async fn connection_tools_enforce_ai_access_private_paths_saved_secret_and_full_mode_hard_limit() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let ppm_home = dir.path().join("ppm");
        let proj = home.join("proj");
        std::fs::create_dir_all(&ppm_home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join(".config/browser")).unwrap();

        let good_db = proj.join("app.db");
        let ppm_db = ppm_home.join("inner.db");
        let ssh_db = home.join(".ssh/secret.db");
        let browser_db = home.join(".config/browser/cookies.sqlite");
        for f in [&good_db, &ppm_db, &ssh_db, &browser_db] {
            rusqlite::Connection::open(f).unwrap().execute_batch("CREATE TABLE t(x INT)").unwrap();
        }
        let s = crate::test_server(&ppm_home);

        // Windows non-drive path check (via win32 test seam).
        assert!(
            assistant_exec::sqlite_path_refusal_ai_with(&s, r"\\?\C:\data\app.db", &[], Some(&home), true)
                .is_some_and(|m| m.contains("not a path on a local drive"))
        );
        assert!(
            assistant_exec::sqlite_path_refusal_ai_with(&s, r"\\server\share\app.db", &[], Some(&home), true)
                .is_some_and(|m| m.contains("not a path on a local drive"))
        );

        // Private / protected SQLite paths are refused; normal project file is allowed.
        assert!(
            assistant_exec::sqlite_path_refusal_ai(&s, &ppm_db.to_string_lossy(), &[proj.clone()], Some(&home))
                .is_some_and(|m| m.contains("PPM's own data folder"))
        );
        assert!(
            assistant_exec::sqlite_path_refusal_ai(&s, &ssh_db.to_string_lossy(), &[proj.clone()], Some(&home))
                .is_some_and(|m| m.contains("logins and keys are kept"))
        );
        assert!(
            assistant_exec::sqlite_path_refusal_ai(&s, &browser_db.to_string_lossy(), &[proj.clone()], Some(&home))
                .is_some_and(|m| m.contains("logins and keys are kept"))
        );
        assert_eq!(
            assistant_exec::sqlite_path_refusal_ai(&s, &good_db.to_string_lossy(), &[proj.clone()], Some(&home)),
            None
        );

        // Seed connections via the in-process DB connection router.
        let route = caller(s.clone(), DB_CONNECTION_ROUTES);
        let r_ok = route(
            "POST",
            "/api/db/connections".into(),
            Some(json!({"type":"sqlite","name":"ok-db","connectionConfig":{"type":"sqlite","path":good_db.to_string_lossy()},"readonly":false,"aiAccess":true})),
        )
        .await;
        assert!(r_ok.ok, "create ok-db: {r_ok:?}");
        let ok_id = r_ok.data.unwrap()["id"].as_i64().unwrap();

        let r_hid = route(
            "POST",
            "/api/db/connections".into(),
            Some(json!({"type":"sqlite","name":"hid-db","connectionConfig":{"type":"sqlite","path":good_db.to_string_lossy()},"aiAccess":false})),
        )
        .await;
        assert!(r_hid.ok);
        let hid_id = r_hid.data.unwrap()["id"].as_i64().unwrap();

        let r_sec = route(
            "POST",
            "/api/db/connections".into(),
            Some(json!({"type":"postgres","name":"sec-pg","connectionConfig":{"type":"postgres","connectionString":"postgres://app:hunter2@127.0.0.1:1/shop"},"aiAccess":true})),
        )
        .await;
        assert!(r_sec.ok);
        let sec_id = r_sec.data.unwrap()["id"].as_i64().unwrap();

        // ai_access=0 refused on save/delete/test without asking.
        assert!(matches!(call(&s, "s1", SAVE, json!({"id": hid_id, "name": "x"})).await, Err(Refusal::Text(m)) if m.contains("not available to the AI chat")));
        assert!(matches!(call(&s, "s1", DELETE, json!({"id": hid_id})).await, Err(Refusal::Text(m)) if m.contains("not available to the AI chat")));
        assert!(matches!(call(&s, "s1", TEST, json!({"id": hid_id})).await, Err(Refusal::Text(m)) if m.contains("not available to the AI chat")));

        // Saved-secret endpoint change refused before asking.
        assert!(matches!(
            call(&s, "s1", SAVE, json!({"id": sec_id, "url": "postgres://app@127.0.0.1:2/shop"})).await,
            Err(Refusal::Text(m)) if m.contains("has a saved password")
        ));

        // db_connection_test on ok-db runs unasked and succeeds.
        let tested = call(&s, "s1", TEST, json!({"id": ok_id})).await.unwrap_or_else(|_| panic!("test failed"));
        assert_eq!(tested, json!({"connection": "ok-db", "type": "sqlite", "ok": true}));

        // Full mode: editing a connection in db_write_connections MUST still ask a card (hard limit);
        // editing an unlisted connection runs unasked!
        let sess = "sess-full-conn";
        s.chats.set_test_origin(
            super::super::ASSISTANT_PROJECT,
            sess,
            Some(crate::assistant::full_mode::TurnOrigin::Ws),
        );
        api::db(s.clone(), move |db| {
            let val = json!({"permission_mode": "full", "db_write_connections": [ok_id]}).to_string();
            db.execute("INSERT INTO settings(key,value) VALUES('assistant',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [val])?;
            Ok(())
        })
        .await
        .unwrap();

        let watcher = tokio::spawn({
            let s = s.clone();
            async move {
                for _ in 0..100 {
                    if s.assistant_approvals.pending_for(sess) == 1 {
                        return s.assistant_approvals.withdraw_session(sess, "card-shown");
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                0
            }
        });
        let listed_edit = call(&s, sess, SAVE, json!({"id": ok_id, "color": "#112233"})).await;
        assert_eq!(watcher.await.unwrap(), 1, "listed writable connection edit must offer an approval card");
        assert!(matches!(listed_edit, Err(Refusal::NotApproved(_))), "listed writable connection edit must return NotApproved");

        let unlisted_edit = call(&s, sess, SAVE, json!({"id": sec_id, "color": "#445566"})).await;
        assert!(matches!(unlisted_edit, Ok(v) if v["outcome"] == "updated"), "unlisted edit should auto-approve in Full mode");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_delete_after_same_id_retarget_or_config_edit_preserves_connection() {
        let dir = tempfile::tempdir().unwrap();
        let ppm_home = dir.path().join("ppm");
        std::fs::create_dir_all(&ppm_home).unwrap();
        let db_a = dir.path().join("del_a.sqlite");
        let db_b = dir.path().join("del_b.sqlite");
        for p in [&db_a, &db_b] {
            rusqlite::Connection::open(p).unwrap().execute_batch("CREATE TABLE t(x INT);").unwrap();
        }
        let s = crate::test_server(&ppm_home);
        let route = caller(s.clone(), DB_CONNECTION_ROUTES);

        // 1. SQLite retarget under same id/name/type while delete card waits -> stale refusal, connection survives with db_b.
        let r_sql = route(
            "POST",
            "/api/db/connections".into(),
            Some(json!({
                "type": "sqlite",
                "name": "keep-sql",
                "connectionConfig": { "type": "sqlite", "path": db_a.to_string_lossy() },
                "readonly": false,
                "aiAccess": true
            })),
        )
        .await;
        assert!(r_sql.ok);
        let sql_id = r_sql.data.unwrap()["id"].as_i64().unwrap();

        let sess = "sess-stale-del-sql";
        s.chats.set_test_origin(
            super::super::ASSISTANT_PROJECT,
            sess,
            Some(crate::assistant::full_mode::TurnOrigin::Ws),
        );
        let approver = tokio::spawn({
            let s = s.clone();
            let route = route.clone();
            let db_b_str = db_b.to_string_lossy().into_owned();
            async move {
                for _ in 0..200 {
                    let ids = s.assistant_approvals.pending_ids(sess);
                    if let Some(req_id) = ids.first() {
                        let upd = route(
                            "PUT",
                            format!("/api/db/connections/{sql_id}"),
                            Some(json!({ "connectionConfig": { "type": "sqlite", "path": db_b_str } })),
                        )
                        .await;
                        assert!(upd.ok, "retarget keep-sql: {upd:?}");
                        assert!(s.assistant_approvals.settle(sess, req_id, true));
                        return true;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                false
            }
        });
        let del_res = call(&s, sess, DELETE, json!({"id": sql_id})).await;
        assert!(approver.await.unwrap(), "delete approval card should have been presented");
        assert!(
            matches!(&del_res, Err(Refusal::Text(m)) if m.contains("was renamed, changed or removed while the card waited")),
            "expected stale delete refusal"
        );
        // Connection must survive with its new path (db_b).
        let surviving = api::db(s.clone(), move |db| assistant_exec::find_connection_by_id(db, sql_id))
            .await
            .unwrap()
            .expect("edited SQLite connection must survive stale delete");
        assert_eq!(surviving.name, "keep-sql");
        assert_eq!(surviving.path.as_deref(), Some(db_b.to_string_lossy().as_ref()));

        // 2. Server endpoint edit under same id/name/type while delete card waits -> stale refusal, connection survives.
        let r_pg = route(
            "POST",
            "/api/db/connections".into(),
            Some(json!({
                "type": "postgres",
                "name": "keep-pg",
                "connectionConfig": { "type": "postgres", "connectionString": "postgres://app@127.0.0.1:1/one" },
                "aiAccess": true
            })),
        )
        .await;
        assert!(r_pg.ok);
        let pg_id = r_pg.data.unwrap()["id"].as_i64().unwrap();

        let sess_pg = "sess-stale-del-pg";
        s.chats.set_test_origin(
            super::super::ASSISTANT_PROJECT,
            sess_pg,
            Some(crate::assistant::full_mode::TurnOrigin::Ws),
        );
        let approver_pg = tokio::spawn({
            let s = s.clone();
            let route = route.clone();
            async move {
                for _ in 0..200 {
                    let ids = s.assistant_approvals.pending_ids(sess_pg);
                    if let Some(req_id) = ids.first() {
                        let upd = route(
                            "PUT",
                            format!("/api/db/connections/{pg_id}"),
                            Some(json!({
                                "connectionConfig": { "type": "postgres", "connectionString": "postgres://app@127.0.0.1:2/two" }
                            })),
                        )
                        .await;
                        assert!(upd.ok);
                        assert!(s.assistant_approvals.settle(sess_pg, req_id, true));
                        return true;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                false
            }
        });
        let del_pg = call(&s, sess_pg, DELETE, json!({"id": pg_id})).await;
        assert!(approver_pg.await.unwrap());
        assert!(
            matches!(&del_pg, Err(Refusal::Text(m)) if m.contains("was renamed, changed or removed while the card waited")),
            "expected stale pg delete refusal"
        );
        let surviving_pg = api::db(s.clone(), move |db| assistant_exec::find_connection_by_id(db, pg_id))
            .await
            .unwrap()
            .expect("edited Postgres connection must survive stale delete");
        assert_eq!(surviving_pg.name, "keep-pg");

        // 3. Atomic guard directly catches a concurrent edit after snapshot before the SQLite tx deletes.
        let snap = surviving_pg.clone();
        let upd_race = route(
            "PUT",
            format!("/api/db/connections/{pg_id}"),
            Some(json!({ "color": "#123456" })),
        )
        .await;
        assert!(upd_race.ok);
        let guarded = assistant_exec::delete_connection_if_unchanged(&s, &snap).await.unwrap();
        assert_eq!(guarded, assistant_exec::DeleteGuarded::Stale);
        assert!(
            api::db(s.clone(), move |db| assistant_exec::find_connection_by_id(db, pg_id))
                .await
                .unwrap()
                .is_some(),
            "connection must still exist after atomic Stale guard"
        );
    }
}
