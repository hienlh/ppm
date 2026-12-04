//! `ppm db add | edit | remove | test | duplicate | import` (`db-cmd-connections.ts`,
//! `db-cmd-connections-manage.ts`, `db-cmd-connections-request.ts`): the connection routes, called
//! through the running PPM that holds the database, or in this process (after the direct-write
//! notice) when none does. None of them ever sends `readonly`: a connection made here is read-only,
//! and only the user makes one writable, in PPM.

use crate::cli::{
    client::{in_ai_chat, note_direct_write, CliClient, ClientError},
    direct,
    slice_c::project_ctx::{fail, path_resolve, C_GREEN, C_RED, C_RESET, C_YELLOW},
    slice_d::{ask_on_terminal, can_ask_on_terminal, js_field, js_value_string, cmdr::Matches},
};
use serde_json::{json, Map, Value};
use std::{fs, path::Path, time::Duration};

const DB_TYPES: [&str; 4] = ["postgres", "mysql", "mariadb", "sqlite"];
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// `/api/db<sub>` on the server, or on the database routes here when no server holds the database.
/// A test writes nothing, so it carries no direct-write notice.
pub(super) async fn db_request(
    client: &mut CliClient,
    method: &str,
    sub: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    let path = format!("/db{sub}");
    let payload = (method != "GET")
        .then(|| serde_json::to_vec(&body.unwrap_or_else(|| json!({}))).unwrap_or_else(|_| b"{}".to_vec()));
    let content_type = payload.as_ref().map(|_| "application/json");
    match client
        .request_raw(method, &path, content_type, payload.as_deref(), REQUEST_TIMEOUT)
        .await
    {
        Ok(v) => Ok(v),
        Err(ClientError::ServerDown(_)) => {
            if method != "GET" && !sub.ends_with("/test") {
                note_direct_write(&client.context().db_path).map_err(|e| e.to_string())?;
            }
            direct::oneshot_api(client.context(), method, &path, content_type, payload)
                .await
                .map_err(|e| e.to_string())
        }
        Err(other) => Err(other.to_string()),
    }
}

/// `dbRequest`, ending in `fail(...)` as the commands' own `catch (e) { fail(e.message) }` does.
async fn request_or_fail(client: &mut CliClient, method: &str, sub: &str, body: Option<Value>) -> Value {
    db_request(client, method, sub, body).await.unwrap_or_else(|e| fail(&e))
}

/// The saved connection `nameOrId` names, from the list the server (or the routes here) give.
pub(super) async fn find_connection(client: &mut CliClient, name_or_id: &str) -> Result<Option<Value>, String> {
    let list = db_request(client, "GET", "/connections", None).await?;
    let list = list.as_array().map(Vec::as_slice).unwrap_or_default();
    let trimmed = crate::basic::appearance::js_trim(name_or_id);
    if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        // `Number(trimmed)`: past 2^53 the id is the rounded value, which names nothing.
        if let Ok(by_id) = trimmed.parse::<f64>() {
            if let Some(found) = list.iter().find(|c| c["id"].as_f64() == Some(by_id)) {
                return Ok(Some(found.clone()));
            }
        }
    }
    Ok(list.iter().find(|c| c["name"].as_str() == Some(trimmed)).cloned())
}

/// The connection `nameOrId` names; `Err` when the list cannot be read. The command fails, as the
/// reference's `fail()` does, when there is none and when it runs in an AI chat and the user made
/// the connection unavailable to one.
async fn connection(client: &mut CliClient, name_or_id: &str) -> Result<Value, String> {
    let Some(conn) = find_connection(client, name_or_id).await? else {
        fail(&format!("Connection not found: {name_or_id}"))
    };
    if conn["ai_access"].as_i64() == Some(0) && in_ai_chat() {
        fail(&format!(
            "Connection \"{}\" is not available to the AI chat: \"Available to the AI chat\" is off in its settings in PPM. Ask the user to run this command themselves, or to turn that setting on.",
            js_field(&conn, "name")
        ));
    }
    Ok(conn)
}

async fn connection_or_fail(client: &mut CliClient, name_or_id: &str) -> Value {
    connection(client, name_or_id).await.unwrap_or_else(|e| fail(&e))
}

/// `PASSWORD_MODES[value] ?? fail(...)`: a name `Object.prototype` has too (`constructor`,
/// `toString`…) finds a function there, which the request body then leaves out.
const INHERITED_NAMES: [&str; 9] = [
    "constructor", "hasOwnProperty", "isPrototypeOf", "propertyIsEnumerable", "toLocaleString",
    "toString", "valueOf", "__defineGetter__", "__lookupGetter__",
];

/// `Some(Some(mode))` for a mode, `Some(None)` for a value that is truthy and sends nothing.
fn password_mode_option(value: Option<&str>) -> Option<Option<&'static str>> {
    let value = value?;
    match value {
        "save" => Some(Some("save")),
        "ask" => Some(Some("askPassword")),
        "ask-user" => Some(Some("askUser")),
        v if INHERITED_NAMES.contains(&v) || v == "__defineSetter__" || v == "__lookupSetter__" => Some(None),
        _ => fail("--password-mode must be save, ask or ask-user"),
    }
}

fn ai_option(value: Option<&str>) -> Option<bool> {
    let value = value?;
    if value != "on" && value != "off" {
        fail("--ai must be on or off");
    }
    if value == "on" && in_ai_chat() {
        fail("An AI chat does not make a connection available to the AI chat: that is the user's choice, in PPM or at their own terminal.");
    }
    Some(value == "on")
}

/// From an AI chat, a URL holding a password is refused before any request.
fn refuse_password_from_ai_chat(url: &str) {
    if in_ai_chat() && crate::database::cli_access::url_has_password(url) {
        fail("The URL holds a password, and an AI chat does not handle passwords. Add the connection with `--password-mode ask` (PPM asks for it when it opens), or without the password and let the user enter it in PPM.");
    }
}

/// The file's absolute path; from an AI chat, refused where logins and keys are kept.
fn sqlite_file_option(client: &CliClient, file: &str) -> String {
    let abs = path_resolve(file).to_string_lossy().into_owned();
    let ctx = client.context();
    if let Some(refusal) = crate::database::cli_access::sqlite_path_refusal(&ctx.home, &ctx.db_file, &abs, in_ai_chat()) {
        fail(&refusal);
    }
    abs
}

/// A colour as the routes take it; "" or "none" clears it on an edit.
fn color_option(value: &str, clearable: bool) -> Value {
    if clearable && (value.is_empty() || value == "none") {
        Value::Null
    } else {
        json!(value)
    }
}

pub(super) async fn add(client: &mut CliClient, m: &Matches) {
    let kind = m.value("--type").unwrap_or_default();
    if !DB_TYPES.contains(&kind) {
        fail(&format!("--type must be one of: {}", DB_TYPES.join(", ")));
    }
    let password_mode = password_mode_option(m.value("--password-mode"));
    let ai_access = ai_option(m.value("--ai"));
    let connection_config = if kind == "sqlite" {
        let Some(file) = m.value("--file").filter(|f| !f.is_empty()) else { fail("SQLite requires --file") };
        if password_mode.is_some() {
            fail("A SQLite file has no password: leave --password-mode out");
        }
        json!({ "type": kind, "path": sqlite_file_option(client, file) })
    } else {
        let Some(url) = m.value("--connection-string").filter(|u| !u.is_empty()) else {
            fail(&format!("{kind} requires --connection-string"))
        };
        refuse_password_from_ai_chat(url);
        let mut config = json!({ "type": kind, "connectionString": url });
        if let Some(Some(mode)) = password_mode {
            config["passwordMode"] = json!(mode);
        }
        config
    };
    let mut body = json!({ "type": kind, "name": m.value("--name").unwrap_or_default(), "connectionConfig": connection_config });
    if let Some(group) = m.value("--group").filter(|g| !g.is_empty()) {
        body["groupName"] = json!(group);
    }
    if let Some(color) = m.value("--color").filter(|c| !c.is_empty()) {
        body["color"] = json!(color);
    }
    if let Some(ai) = ai_access {
        body["aiAccess"] = json!(ai);
    }
    let conn = request_or_fail(client, "POST", "/connections", Some(body)).await;
    println!(
        "{C_GREEN}Added connection:{C_RESET} {} ({}) #{} — read-only; make it writable in PPM",
        js_field(&conn, "name"),
        js_field(&conn, "type"),
        js_field(&conn, "id")
    );
    note_missing_driver(client, kind).await;
}

/// After `add`: the driver a server connection needs, when it is not installed yet.
async fn note_missing_driver(client: &mut CliClient, kind: &str) {
    if kind != "mysql" && kind != "mariadb" {
        return;
    }
    let drivers = request_or_fail(client, "GET", "/drivers", None).await;
    let Some(driver) = drivers
        .as_array()
        .and_then(|list| list.iter().find(|d| d["engines"].as_array().is_some_and(|e| e.iter().any(|x| x == kind))))
    else {
        return;
    };
    if driver["state"] != "installed" {
        println!(
            "{C_YELLOW}The {} driver is not installed yet.{C_RESET} Run: ppm db driver install {}",
            js_field(driver, "displayName"),
            js_field(driver, "id")
        );
    }
}

/// `editableFormSettings`: what the form set beside the URL, as an edit sends it back so changing
/// the URL does not reset the rest. The URL, the flags and the SSH and SSL tabs are left out.
fn editable_form_settings(config: &Value) -> Map<String, Value> {
    if config["type"] == "sqlite" {
        return Map::new();
    }
    let mut out = config.as_object().cloned().unwrap_or_default();
    for key in ["type", "connectionString", "hasPassword", "ssh", "ssl"] {
        out.shift_remove(key);
    }
    out
}

pub(super) async fn edit(client: &mut CliClient, m: &Matches) {
    let conn = connection_or_fail(client, m.arg(0).unwrap_or_default()).await;
    let password_mode = password_mode_option(m.value("--password-mode"));
    let ai_access = ai_option(m.value("--ai"));
    let kind = js_field(&conn, "type");
    let url = m.value("--connection-string").filter(|u| !u.is_empty());
    let mut connection_config: Option<Value> = None;
    if kind == "sqlite" {
        if url.is_some() || password_mode.is_some() {
            fail("A SQLite connection takes --file only");
        }
        if let Some(file) = m.value("--file").filter(|f| !f.is_empty()) {
            connection_config = Some(json!({ "type": "sqlite", "path": sqlite_file_option(client, file) }));
        }
    } else {
        if m.value("--file").is_some_and(|f| !f.is_empty()) {
            fail(&format!("A {kind} connection takes --connection-string, not --file"));
        }
        if let Some(url) = url {
            refuse_password_from_ai_chat(url);
        }
        if url.is_some() || password_mode.is_some() {
            let id = js_field(&conn, "id");
            let editable = request_or_fail(client, "GET", &format!("/connections/{id}/config"), None).await;
            let mut config = editable_form_settings(&editable);
            config.insert("type".into(), json!(kind));
            config.insert("keepPassword".into(), json!(true));
            if let Some(url) = url {
                config.insert("connectionString".into(), json!(url));
            }
            if let Some(Some(mode)) = password_mode {
                config.insert("passwordMode".into(), json!(mode));
            }
            connection_config = Some(Value::Object(config));
        }
    }
    let mut body = Map::new();
    if let Some(name) = m.value("--name") {
        body.insert("name".into(), json!(name));
    }
    if let Some(group) = m.value("--group") {
        body.insert("groupName".into(), if group.is_empty() { Value::Null } else { json!(group) });
    }
    if let Some(color) = m.value("--color") {
        body.insert("color".into(), color_option(color, true));
    }
    if let Some(ai) = ai_access {
        body.insert("aiAccess".into(), json!(ai));
    }
    if let Some(config) = connection_config {
        body.insert("connectionConfig".into(), config);
    }
    if body.is_empty() {
        fail("Nothing to change: give --name, --connection-string, --file, --group, --color, --password-mode or --ai");
    }
    let id = js_field(&conn, "id");
    let updated = request_or_fail(client, "PUT", &format!("/connections/{id}"), Some(Value::Object(body))).await;
    println!("{C_GREEN}Updated connection:{C_RESET} {} #{}", js_field(&updated, "name"), js_field(&updated, "id"));
    if let Some(cleared) = updated["secretsCleared"].as_array().filter(|c| !c.is_empty()) {
        let names: Vec<String> = cleared.iter().map(js_value_string).collect();
        let (verb, pronoun) = if cleared.len() == 1 { ("was", "it") } else { ("were", "them") };
        println!(
            "{C_YELLOW}It now points somewhere else, so its saved {} {verb} dropped.{C_RESET} Enter {pronoun} again in PPM.",
            names.join(", ")
        );
    }
}

pub(super) async fn remove(client: &mut CliClient, m: &Matches) {
    let conn = connection_or_fail(client, m.arg(0).unwrap_or_default()).await;
    request_or_fail(client, "DELETE", &format!("/connections/{}", js_field(&conn, "id")), None).await;
    println!("{C_GREEN}Removed connection:{C_RESET} {}", js_field(&conn, "name"));
}

/// A login typed at this terminal for a connection that asks for one; `None` with no terminal.
fn login_here(conn: &Value) -> Option<Value> {
    if !can_ask_on_terminal() {
        return None;
    }
    let name = js_field(conn, "name");
    let mut user: Option<String> = None;
    if conn["password_mode"] == "askUser" {
        let Some(typed) = ask_on_terminal(&format!("User for {name}: "), false) else { fail("Cancelled") };
        user = Some(crate::basic::appearance::js_trim(&typed).to_owned());
    }
    let Some(password) = ask_on_terminal(&format!("Password for {name}: "), true) else { fail("Cancelled") };
    let mut login = Map::new();
    if let Some(user) = user {
        login.insert("user".into(), json!(user));
    }
    login.insert("password".into(), json!(password));
    Some(Value::Object(login))
}

async fn test_connection(client: &mut CliClient, conn: &Value) -> Result<Value, String> {
    let id = js_field(conn, "id");
    let asks = !conn["password_mode"].is_null() && conn["password_mode"] != "save";
    if !asks || conn["logged_in"] == true {
        return db_request(client, "POST", &format!("/connections/{id}/test"), Some(json!({}))).await;
    }
    let Some(login) = login_here(conn) else {
        fail(&format!(
            "Connection \"{}\" asks for its password each time it is opened, and this command has no terminal to ask on. Run it in a terminal, or open the connection in PPM.",
            js_field(conn, "name")
        ))
    };
    let editable = db_request(client, "GET", &format!("/connections/{id}/config"), None).await?;
    let mut config = editable_form_settings(&editable);
    config.insert("type".into(), conn["type"].clone());
    config.insert("keepPassword".into(), json!(true));
    if editable["type"] != "sqlite" {
        if let Some(url) = editable["connectionString"].as_str().filter(|u| !u.is_empty()) {
            config.insert("connectionString".into(), json!(url));
        }
    }
    db_request(
        client,
        "POST",
        "/test",
        Some(json!({ "type": conn["type"], "connectionId": conn["id"], "connectionConfig": config, "login": login })),
    )
    .await
}

pub(super) async fn test(client: &mut CliClient, m: &Matches) {
    let outcome = async {
        let conn = connection(client, m.arg(0).unwrap_or_default()).await?;
        let result = test_connection(client, &conn).await?;
        if result["ok"] != true {
            let why = result["error"].as_str().filter(|e| !e.is_empty()).unwrap_or("unknown error");
            return Err(format!("Connection failed: {why}"));
        }
        let server = conn["server"].as_str().filter(|s| !s.is_empty()).map(|s| format!(" ({s})")).unwrap_or_default();
        Ok(format!("Connection successful: {}{server}", js_field(&conn, "name")))
    }
    .await;
    match outcome {
        Ok(line) => println!("{C_GREEN}✓{C_RESET} {line}"),
        Err(message) => {
            eprintln!("{C_RED}✗{C_RESET} {message}");
            std::process::exit(1);
        }
    }
}

pub(super) async fn duplicate(client: &mut CliClient, m: &Matches) {
    let conn = connection_or_fail(client, m.arg(0).unwrap_or_default()).await;
    let copy = request_or_fail(client, "POST", &format!("/connections/{}/duplicate", js_field(&conn, "id")), Some(json!({}))).await;
    println!("{C_GREEN}Copied connection:{C_RESET} {} #{}", js_field(&copy, "name"), js_field(&copy, "id"));
}

/// The connections of an export file: the file `GET /api/db/connections/export` answers, or its `data`.
fn exported_connections(parsed: &Value) -> Option<Vec<Value>> {
    if !parsed.is_object() {
        return None;
    }
    let direct = &parsed["connections"];
    let list = if direct.is_null() { &parsed["data"]["connections"] } else { direct };
    list.as_array().cloned()
}

pub(super) async fn import(client: &mut CliClient, m: &Matches) {
    // An export file carries every password and its own read-only flags: bringing one in is the user's to do.
    if in_ai_chat() {
        fail("An AI chat does not import connections: an export file sets passwords and read-only flags. Ask the user to run it.");
    }
    let abs = path_resolve(m.arg(0).unwrap_or_default());
    let shown = abs.to_string_lossy().into_owned();
    if !Path::new(&abs).exists() {
        fail(&format!("File not found: {shown}"));
    }
    let text = fs::read(&abs).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else { fail(&format!("{shown} is not JSON")) };
    let Some(connections) = exported_connections(&parsed) else {
        fail(&format!("{shown} is not a PPM connections export (no \"connections\" list)"))
    };
    let r = request_or_fail(client, "POST", "/connections/import", Some(json!({ "connections": connections }))).await;
    let skipped = r["skipped"].as_f64().filter(|n| *n != 0.0).map(|_| format!(", skipped {}", js_field(&r, "skipped"))).unwrap_or_default();
    println!("{C_GREEN}Imported{C_RESET} {} connection(s){skipped}", js_field(&r, "imported"));
    for line in r["errors"].as_array().map(Vec::as_slice).unwrap_or_default() {
        println!("  {C_YELLOW}{}{C_RESET}", js_value_string(line));
    }
}
