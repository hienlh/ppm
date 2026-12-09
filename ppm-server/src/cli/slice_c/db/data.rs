//! `ppm db list | tables | schema | data | query | run` (`76b70b9d1:src/cli/commands/db-cmd.ts`):
//! the commands that read the saved connections in this process and open the databases themselves.
//! Inside an AI chat the data commands are handed to the `db_query` / `db_execute` tools, and a
//! connection the user made unavailable to a chat is neither listed nor opened.

use crate::{
    basic::appearance::{js_trim, utf16_len},
    cli::{
        client::{in_ai_chat, CliClient},
        slice_c::project_ctx::{fail, path_resolve, C_CYAN, C_DIM, C_GREEN, C_RED, C_RESET, C_YELLOW},
        slice_d::{
            ask_on_terminal, can_ask_on_terminal, cmdr::Matches, format_table, js_number_string, js_value_string,
        },
    },
    database::cli_access::{self as access, Audit, Conn, QueryFailure, QueryResult, Sqlite, Target},
};
use serde_json::{json, Map, Value};
use std::time::Instant;

const C_BOLD: &str = "\x1b[1m";
const WRITE_HINT: &str = "  To allow writes, toggle the readonly switch in the PPM web UI.";

/// `printTable` of `db-cmd.ts`: the cli-table box with the header row in bold.
fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    let lines = format_table(headers, rows);
    for (i, line) in lines.iter().enumerate() {
        if i == 1 {
            let inner = &line[1..line.len() - 1];
            println!("|{C_BOLD}{inner}{C_RESET}|");
        } else {
            println!("{line}");
        }
    }
}

/// The first `n` UTF-16 code units of `s`, as `String.prototype.slice(0, n)` cuts.
fn slice_units(s: &str, n: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&units)
}

/// `JSON.stringify(v, null, 2)`: serde's layout, with a double written as JavaScript writes it (`100000000000000000000`
/// where serde says `1e20`, `1e+21` where it says `1e21`).
pub(super) fn pretty_json(v: &Value) -> String {
    fn write(out: &mut String, v: &Value, depth: usize) {
        let pad = |out: &mut String, depth: usize| out.push_str(&"  ".repeat(depth));
        match v {
            Value::Number(n) if n.is_f64() => out.push_str(&js_number_string(n.as_f64().unwrap_or(f64::NAN))),
            Value::Array(items) if !items.is_empty() => {
                out.push_str("[\n");
                for (i, item) in items.iter().enumerate() {
                    pad(out, depth + 1);
                    write(out, item, depth + 1);
                    out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
                }
                pad(out, depth);
                out.push(']');
            }
            Value::Object(map) if !map.is_empty() => {
                out.push_str("{\n");
                for (i, (key, item)) in map.iter().enumerate() {
                    pad(out, depth + 1);
                    out.push_str(&serde_json::to_string(key).unwrap_or_default());
                    out.push_str(": ");
                    write(out, item, depth + 1);
                    out.push_str(if i + 1 < map.len() { ",\n" } else { "\n" });
                }
                pad(out, depth);
                out.push('}');
            }
            other => out.push_str(&serde_json::to_string(other).unwrap_or_default()),
        }
    }
    let mut out = String::new();
    write(&mut out, v, 0);
    out
}

/// `String(v)` of a result cell. `blobs` says the cell came from SQLite, where an object can only be a BLOB (a
/// `Uint8Array`, written as an object keyed by index): its bytes print joined by commas, an empty one as "".
fn cell_text(v: &Value, blobs: bool, buffer: bool) -> String {
    // A Node `Buffer` (PostgreSQL `bytea`) is printed as the text its bytes decode to. Only the column's type says so:
    // JSON that merely looks like one is an ordinary object.
    if let (true, Some("Buffer"), Some(data)) = (buffer, v["type"].as_str(), v["data"].as_array()) {
        let bytes: Vec<u8> = data.iter().filter_map(|b| b.as_u64().map(|b| b as u8)).collect();
        return String::from_utf8_lossy(&bytes).into_owned();
    }
    if let (true, Value::Object(o)) = (blobs, v) {
        let bytes: Option<Vec<String>> = (0..o.len())
            .map(|i| o.get(&i.to_string()).and_then(Value::as_u64).filter(|b| *b <= 255).map(|b| b.to_string()))
            .collect();
        if let Some(bytes) = bytes {
            return bytes.join(",");
        }
    }
    js_value_string(v)
}

/// `formatRows`: `(no rows)`, or a table cut at `limit` rows with long cells cut at 60 characters.
fn format_rows(columns: &[String], rows: &[Map<String, Value>], limit: Option<i64>, blobs: bool, buffers: &[String]) {
    if rows.is_empty() {
        return println!("{C_DIM}(no rows){C_RESET}");
    }
    // `rows.slice(0, limit)`: NaN is 0, a negative limit leaves out that many from the end.
    let shown = match limit {
        None => 0,
        Some(n) if n >= 0 => (n as usize).min(rows.len()),
        Some(n) => rows.len().saturating_sub(n.unsigned_abs() as usize),
    };
    let body: Vec<Vec<String>> = rows[..shown]
        .iter()
        .map(|row| {
            columns
                .iter()
                .map(|c| match row.get(c) {
                    None | Some(Value::Null) => format!("{C_DIM}NULL{C_RESET}"),
                    Some(v) => {
                        let s = cell_text(v, blobs, buffers.contains(c));
                        if utf16_len(&s) > 60 {
                            format!("{}...", slice_units(&s, 57))
                        } else {
                            s
                        }
                    }
                })
                .collect()
        })
        .collect();
    let headers: Vec<&str> = columns.iter().map(String::as_str).collect();
    print_table(&headers, &body);
    if let Some(n) = limit.filter(|n| (rows.len() as i64) > *n) {
        println!("{C_DIM}... and {} more rows{C_RESET}", rows.len() as i64 - n);
    }
}

/// `parseInt(text, 10)`: the digits it starts with as a JavaScript number (a double), or NaN (`None`).
fn parse_int(text: &str) -> Option<f64> {
    let t = js_trim(text);
    let (negative, digits) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let end = digits.bytes().take_while(u8::is_ascii_digit).count();
    if end == 0 {
        return None;
    }
    let n: f64 = digits[..end].parse().ok()?;
    Some(if negative { -n } else { n })
}

/// A double used as a count or a `slice` bound: whole, and clamped to what an `i64` holds.
fn clamp_i64(n: f64) -> i64 {
    n as i64
}

pub(super) fn load_or_fail(client: &CliClient) -> Vec<Conn> {
    let ctx = client.context();
    access::load(&ctx.home, &ctx.db_file).unwrap_or_else(|e| fail(&e))
}

/// `resolveConnection`, and the message for a name that is none.
pub(super) fn find<'a>(list: &'a [Conn], name_or_id: &str) -> &'a Conn {
    access::resolve(list, name_or_id).unwrap_or_else(|| {
        eprintln!("{C_RED}Connection not found:{C_RESET} {name_or_id}");
        std::process::exit(1);
    })
}

/// `hiddenFromAi`.
pub(super) fn hidden_from_ai(conn: &Conn) -> bool {
    !conn.ai_access && in_ai_chat()
}

pub(super) fn hidden_from_ai_message(conn: &Conn) -> String {
    format!(
        "Connection \"{}\" is not available to the AI chat: \"Available to the AI chat\" is off in its settings in PPM. Ask the user to run this command themselves, or to turn that setting on.",
        conn.name
    )
}

/// `handedToToolInAiChat`: why `ppm db <command>` will not run here, or `None` when it may.
fn handed_to_tool(client: &CliClient, command: &str) -> Option<String> {
    if !in_ai_chat() {
        return None;
    }
    let tool = if command == "run" { "db_execute" } else { "db_query" };
    let ctx = client.context();
    Some(if access::ai_tool_on(&ctx.home, &ctx.db_file, tool) {
        format!("ppm db {command} does not run inside an AI chat: use the {tool} tool, which the user can see and switch off.")
    } else {
        format!(
            "ppm db {command} does not run inside an AI chat, and the user has turned {tool} off in Settings → Tools, so this chat cannot reach the database. Ask the user to run it themselves, or to turn that tool back on."
        )
    })
}

/// `assertAvailable` + `assertNotHandedToTool`.
fn assert_usable(client: &CliClient, conn: &Conn, command: &str) {
    if hidden_from_ai(conn) {
        fail(&hidden_from_ai_message(conn));
    }
    if let Some(message) = handed_to_tool(client, command) {
        fail(&message);
    }
}

/// The server config a command connects with. A connection that asks for its password asks for it
/// here: this process never sees a login the PPM server holds, and with no terminal it cannot.
fn open_config(conn: &Conn) -> Result<access::ServerConfig, String> {
    let Target::Server(cfg) = conn.target.as_ref().map_err(Clone::clone)? else {
        return Err(format!("Connection \"{}\" is a SQLite file", conn.name));
    };
    if !access::asks_for_password(cfg) {
        return Ok(cfg.clone());
    }
    if !can_ask_on_terminal() {
        return Err(format!(
            "Connection \"{}\" asks for its password each time it is opened, and this command has no terminal to ask on. Run it in a terminal, or open the connection in PPM. An AI chat cannot use this connection.",
            conn.name
        ));
    }
    let mut user: Option<String> = None;
    if access::asks_for_user(cfg) {
        let Some(typed) = ask_on_terminal(&format!("User for {}: ", conn.name), false) else {
            return Err("Cancelled".to_owned());
        };
        user = Some(js_trim(&typed).to_owned());
    }
    let who = access::login_name(cfg, user.as_deref(), &conn.kind);
    let Some(password) = ask_on_terminal(&format!("Password for {who} on {}: ", conn.name), true) else {
        return Err("Cancelled".to_owned());
    };
    access::with_login(cfg, user.as_deref().filter(|u| !u.is_empty()), &password)
}

fn sqlite_path(conn: &Conn) -> Result<&str, String> {
    match conn.target.as_ref().map_err(Clone::clone)? {
        Target::File(path) => Ok(path),
        Target::Server(_) => Err(format!("Connection \"{}\" is not a SQLite file", conn.name)),
    }
}

fn open_sqlite(client: &CliClient, conn: &Conn, readonly: bool) -> Result<Sqlite, String> {
    let ctx = client.context();
    Sqlite::open(&ctx.home, &ctx.db_file, sqlite_path(conn)?, readonly)
}

// ---- list ---------------------------------------------------------------------------------------------------------

pub(super) async fn list(client: &mut CliClient, m: &Matches) {
    let json_out = m.flag("--json");
    let saved = load_or_fail(client);
    let conns: Vec<&Conn> = saved.iter().filter(|c| !in_ai_chat() || c.ai_access).collect();
    let hidden = saved.len() - conns.len();
    let hidden_note = if hidden == 0 {
        String::new()
    } else {
        format!("{hidden} saved connection{} not available to the AI chat.", if hidden == 1 { " is" } else { "s are" })
    };
    if conns.is_empty() {
        if json_out {
            println!("[]");
            if !hidden_note.is_empty() {
                eprintln!("{hidden_note}");
            }
            return;
        }
        if hidden_note.is_empty() {
            println!("{C_YELLOW}No connections saved.{C_RESET} Run: ppm db add");
        } else {
            println!("{C_YELLOW}{hidden_note}{C_RESET}");
        }
        return;
    }
    // `parseConfig` of each connection, which fails the command when one cannot be read.
    let targets: Vec<Option<(bool, String)>> = conns.iter().map(|c| c.shown_target().unwrap_or_else(|e| fail(&e))).collect();
    if json_out {
        let data: Vec<Value> = conns
            .iter()
            .zip(&targets)
            .map(|(c, t)| {
                let connection = t.as_ref().map_or(Value::Null, |(is_url, text)| {
                    json!(if *is_url { access::url_redact(text) } else { text.clone() })
                });
                json!({
                    "id": c.id, "name": c.name, "type": c.kind,
                    "group": c.group, "readonly": c.readonly, "connection": connection,
                })
            })
            .collect();
        println!("{}", pretty_json(&Value::Array(data)));
        if !hidden_note.is_empty() {
            eprintln!("{hidden_note}");
        }
        return;
    }
    let rows: Vec<Vec<String>> = conns
        .iter()
        .zip(&targets)
        .map(|(c, t)| {
            let target = t.as_ref().map_or_else(
                || "-".to_owned(),
                |(is_url, text)| if *is_url { access::url_redact(text) } else { text.clone() },
            );
            let display = if utf16_len(&target) > 70 { format!("{}...", slice_units(&target, 67)) } else { target };
            let ro = if c.readonly { format!("{C_YELLOW}RO{C_RESET}") } else { format!("{C_GREEN}RW{C_RESET}") };
            vec![c.id.to_string(), c.name.clone(), c.kind.clone(), c.group.clone().unwrap_or_else(|| "-".into()), ro, display]
        })
        .collect();
    print_table(&["ID", "Name", "Type", "Group", "RO", "Connection"], &rows);
    if !hidden_note.is_empty() {
        println!("{C_DIM}{hidden_note}{C_RESET}");
    }
}

// ---- tables / schema / data ---------------------------------------------------------------------------------------

pub(super) async fn tables(client: &mut CliClient, m: &Matches) {
    let json_out = m.flag("--json");
    let list = load_or_fail(client);
    let conn = find(&list, m.arg(0).unwrap_or_default());
    assert_usable(client, conn, "tables");
    if conn.target.is_err() {
        fail(conn.target.as_ref().err().unwrap());
    }
    if conn.kind != "sqlite" {
        let cfg = open_config(conn).unwrap_or_else(|e| fail(&e));
        let tables = access::server_tables(&cfg, conn.readonly).await.unwrap_or_else(|e| fail(&e));
        if tables.is_empty() {
            if json_out {
                return println!("[]");
            }
            return println!("{C_DIM}No tables found.{C_RESET}");
        }
        if json_out {
            // PostgreSQL's service builds `{name, schema, rowCount}`, MySQL's `{schema, name, rowCount}`.
            let data: Vec<Value> = tables
                .iter()
                .map(|t| {
                    if conn.kind == "postgres" {
                        json!({ "name": t.name, "schema": t.schema, "rowCount": t.row_count })
                    } else {
                        json!({ "schema": t.schema, "name": t.name, "rowCount": t.row_count })
                    }
                })
                .collect();
            return println!("{}", pretty_json(&Value::Array(data)));
        }
        let rows: Vec<Vec<String>> = tables.iter().map(|t| vec![t.schema.clone(), t.name.clone(), t.row_count.to_string()]).collect();
        print_table(&["Schema", "Table", "Rows (est.)"], &rows);
    } else {
        let tables = open_sqlite(client, conn, false).and_then(|db| db.tables()).unwrap_or_else(|e| fail(&e));
        if tables.is_empty() {
            if json_out {
                return println!("[]");
            }
            return println!("{C_DIM}No tables found.{C_RESET}");
        }
        if json_out {
            let data: Vec<Value> = tables.iter().map(|(name, n)| json!({ "name": name, "rowCount": n })).collect();
            return println!("{}", pretty_json(&Value::Array(data)));
        }
        let rows: Vec<Vec<String>> = tables.iter().map(|(name, n)| vec![name.clone(), n.to_string()]).collect();
        print_table(&["Table", "Rows"], &rows);
    }
}

fn text_of(v: &Value, key: &str) -> String {
    match &v[key] {
        Value::Null => String::new(),
        other => js_value_string(other),
    }
}

pub(super) async fn schema(client: &mut CliClient, m: &Matches) {
    let json_out = m.flag("--json");
    let table = m.arg(1).unwrap_or_default();
    let list = load_or_fail(client);
    let conn = find(&list, m.arg(0).unwrap_or_default());
    assert_usable(client, conn, "schema");
    if let Err(e) = &conn.target {
        fail(e);
    }
    if conn.kind != "sqlite" {
        let cfg = open_config(conn).unwrap_or_else(|e| fail(&e));
        // `schemaOption`: the one asked for, else PostgreSQL's `public`, else the connection's own database.
        let schema = m.value("--schema").map(str::to_owned);
        let cols = access::server_schema(&cfg, conn.readonly, table, schema.as_deref()).await.unwrap_or_else(|e| fail(&e));
        if json_out {
            return println!("{}", pretty_json(&cols));
        }
        let rows: Vec<Vec<String>> = cols
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .map(|c| {
                vec![
                    text_of(c, "name"),
                    text_of(c, "type"),
                    if c["nullable"] == true { "YES" } else { "NO" }.to_owned(),
                    if c["pk"] == true { "PK" } else { "" }.to_owned(),
                    text_of(c, "defaultValue"),
                ]
            })
            .collect();
        print_table(&["Column", "Type", "Nullable", "PK", "Default"], &rows);
    } else {
        let cols = open_sqlite(client, conn, false).and_then(|db| db.table_schema(table)).unwrap_or_else(|e| fail(&e));
        if json_out {
            return println!("{}", pretty_json(&Value::Array(cols)));
        }
        let rows: Vec<Vec<String>> = cols
            .iter()
            .map(|c| {
                vec![
                    text_of(c, "name"),
                    text_of(c, "type"),
                    if c["notnull"].as_i64().unwrap_or(0) != 0 { "YES" } else { "NO" }.to_owned(),
                    if c["pk"].as_i64().unwrap_or(0) != 0 { "PK" } else { "" }.to_owned(),
                    text_of(c, "dflt_value"),
                ]
            })
            .collect();
        print_table(&["Column", "Type", "Not Null", "PK", "Default"], &rows);
    }
}

pub(super) async fn data(client: &mut CliClient, m: &Matches) {
    let json_out = m.flag("--json");
    let table = m.arg(1).unwrap_or_default();
    let list = load_or_fail(client);
    let conn = find(&list, m.arg(0).unwrap_or_default());
    assert_usable(client, conn, "data");
    if let Err(e) = &conn.target {
        fail(e);
    }
    let page = parse_int(m.value("--page").unwrap_or("1"));
    let limit = parse_int(m.value("--limit").unwrap_or("50"));
    let order = m.value("--order");
    let desc = m.flag("--desc");
    let (result, buffers) = if conn.kind != "sqlite" {
        let cfg = open_config(conn).unwrap_or_else(|e| fail(&e));
        let schema = m.value("--schema").map(str::to_owned);
        // NaN goes to the server as the text "NaN" / a double NaN, and the server's refusal is the answer.
        let (page, limit) = (page.unwrap_or(f64::NAN), limit.unwrap_or(f64::NAN));
        access::server_data(&cfg, conn.readonly, table, schema.as_deref(), page, limit, order, desc)
            .await
            .unwrap_or_else(|e| fail(&e))
    } else {
        let data = open_sqlite(client, conn, false)
            .and_then(|db| db.table_data(table, page, limit, order, desc))
            .unwrap_or_else(|e| fail(&e));
        (data, Vec::new())
    };
    if json_out {
        return println!("{}", pretty_json(&result));
    }
    println!("{C_CYAN}{table}{C_RESET} — page {}, {} total rows\n", js_value_string(&result["page"]), js_value_string(&result["total"]));
    let columns: Vec<String> = result["columns"].as_array().map(Vec::as_slice).unwrap_or_default().iter().map(js_value_string).collect();
    let rows: Vec<Map<String, Value>> =
        result["rows"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(|r| r.as_object().cloned()).collect();
    format_rows(&columns, &rows, limit.map(clamp_i64), conn.kind == "sqlite", &buffers);
}

// ---- query / run --------------------------------------------------------------------------------------------------

/// One audited run: what `logCliQuery` is given besides the outcome.
struct Logged<'a> {
    client: &'a CliClient,
    conn: &'a Conn,
    operation: &'a str,
    sql: &'a str,
    params: Option<Value>,
    started: Instant,
}

impl Logged<'_> {
    fn audit(&self) -> Audit<'_> {
        Audit { home: &self.client.context().home, conn: self.conn, operation: self.operation, sql: self.sql, params: self.params.clone() }
    }

    fn log(&self, status: &str, error: Option<&str>) {
        access::log_query(&self.audit(), status, error, None, None, self.started.elapsed().as_millis());
    }

    /// Audit as blocked, say why, and stop.
    fn refuse(&self, message: &str, hint: bool) -> ! {
        self.log("blocked", Some(message));
        eprintln!("{C_RED}Error:{C_RESET} {message}");
        if hint {
            eprintln!("{WRITE_HINT}");
        }
        std::process::exit(1);
    }

    /// The checks both commands make before touching the database.
    fn guard(&self, command: &str, readonly_message: &str, dialect: crate::database::cli_access::SqlDialect) {
        if hidden_from_ai(self.conn) {
            self.refuse(&hidden_from_ai_message(self.conn), false);
        }
        // After the line above, so a connection this chat may not use is told that, which is the
        // more specific answer; this one is for the connections it may.
        if let Some(message) = handed_to_tool(self.client, command) {
            self.refuse(&message, false);
        }
        if self.conn.readonly && !access::is_read_only(self.sql, dialect) {
            self.refuse(readonly_message, true);
        }
    }

    /// A run that failed: a refused write is blocked, any other failure an error.
    fn failed(&self, failure: &QueryFailure) -> ! {
        match failure {
            QueryFailure::Readonly(r) => self.refuse(&r.0, true),
            QueryFailure::Plain(message) => {
                self.log("error", Some(message));
                fail(message)
            }
        }
    }
}

fn dialect_of(conn: &Conn) -> crate::database::cli_access::SqlDialect {
    access::dialect_name(&conn.kind)
}

pub(super) async fn query(client: &mut CliClient, m: &Matches) {
    let json_out = m.flag("--json");
    let sql = m.arg(1).unwrap_or_default();
    let list = load_or_fail(client);
    let conn = find(&list, m.arg(0).unwrap_or_default());
    if let Err(e) = &conn.target {
        fail(e);
    }
    let run = Logged { client, conn, operation: access::detect_operation(sql), sql, params: None, started: Instant::now() };
    run.guard(
        "query",
        &format!("Connection \"{}\" is readonly — only SELECT queries allowed.", conn.name),
        dialect_of(conn),
    );
    let result: Result<QueryResult, QueryFailure> = if conn.kind != "sqlite" {
        match open_config(conn) {
            Ok(cfg) => access::server_query(&cfg, conn.readonly, sql).await,
            Err(e) => Err(QueryFailure::Plain(e)),
        }
    } else {
        match open_sqlite(client, conn, conn.readonly) {
            Ok(db) => db.execute_query(sql),
            Err(e) => Err(QueryFailure::Plain(e)),
        }
    };
    let result = result.unwrap_or_else(|f| run.failed(&f));
    let count = if result.select { result.rows.len() as i64 } else { result.rows_affected };
    access::log_query(
        &run.audit(),
        "ok",
        None,
        Some((&result.columns, &result.rows)),
        Some(count.max(0) as u64),
        run.started.elapsed().as_millis(),
    );
    if json_out {
        return println!("{}", pretty_json(&result.json()));
    }
    if result.select {
        format_rows(&result.columns, &result.rows, Some(50), conn.kind == "sqlite", &result.buffers);
    } else {
        println!("{C_GREEN}OK{C_RESET} — {} row(s) affected", result.rows_affected);
    }
}

pub(super) async fn run_file(client: &mut CliClient, m: &Matches) {
    let list = load_or_fail(client);
    let conn = find(&list, m.arg(0).unwrap_or_default());
    let abs = path_resolve(m.arg(1).unwrap_or_default());
    let shown = abs.to_string_lossy().into_owned();
    if !abs.is_file() {
        eprintln!("{C_RED}File not found:{C_RESET} {shown}");
        std::process::exit(1);
    }
    let sql = std::fs::read(&abs).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    if js_trim(&sql).is_empty() {
        eprintln!("{C_YELLOW}File is empty:{C_RESET} {shown}");
        return;
    }
    let run = Logged {
        client,
        conn,
        operation: "script",
        sql: &sql,
        params: Some(json!({ "file": shown })),
        started: Instant::now(),
    };
    run.guard("run", &format!("Connection \"{}\" is readonly — file contains write statements.", conn.name), dialect_of(conn));
    if let Err(e) = &conn.target {
        fail(e);
    }
    println!("{C_CYAN}Running{C_RESET} {shown} {C_DIM}on{C_RESET} {} ({})...\n", conn.name, conn.kind);
    if conn.kind != "sqlite" {
        let outcome = match open_config(conn) {
            Ok(cfg) => access::server_script(&cfg, conn.readonly, &sql).await,
            Err(e) => Err(QueryFailure::Plain(e)),
        };
        let (statements, ms) = outcome.unwrap_or_else(|f| run.failed(&f));
        // `row_count` means rows everywhere else: the statement count goes in the params.
        let logged = Logged { params: Some(json!({ "file": shown, "statementsRun": statements })), ..run };
        access::log_query(&logged.audit(), "ok", None, None, None, logged.started.elapsed().as_millis());
        println!("{C_GREEN}OK{C_RESET} — {statements} statement(s) executed ({ms}ms)");
    } else {
        let outcome = match open_sqlite(client, conn, conn.readonly) {
            Ok(db) => db.execute_script(&sql),
            Err(e) => Err(QueryFailure::Plain(e)),
        };
        let ms = outcome.unwrap_or_else(|f| run.failed(&f));
        run.log("ok", None);
        println!("{C_GREEN}OK{C_RESET} — script executed ({ms}ms)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_int_reads_the_leading_digits_or_gives_nan() {
        assert_eq!(parse_int("25"), Some(25.0));
        assert_eq!(parse_int(" -3x"), Some(-3.0));
        assert_eq!(parse_int("+7"), Some(7.0));
        assert_eq!(parse_int("abc"), None);
        assert_eq!(parse_int(""), None);
        assert_eq!(parse_int("1e3"), Some(1.0));
        // A double, as in JavaScript: 2^53 + 1 is 2^53, and a long digit string is not an error.
        assert_eq!(parse_int("9007199254740993"), Some(9007199254740992.0));
        assert_eq!(parse_int("4611686018427387905"), Some(4611686018427387904.0));
        assert_eq!(parse_int(&"9".repeat(400)), Some(f64::INFINITY));
    }

    #[test]
    fn a_blob_prints_its_bytes_and_other_objects_do_not() {
        assert_eq!(cell_text(&json!({"0": 1, "1": 2, "2": 255}), true, false), "1,2,255");
        assert_eq!(cell_text(&json!({}), true, false), "");
        assert_eq!(cell_text(&json!({"a": 1}), true, false), "[object Object]");
        // On a server an object is a JSON value, never bytes — even one keyed like a blob, or empty.
        assert_eq!(cell_text(&json!({"0": 1}), false, false), "[object Object]");
        assert_eq!(cell_text(&json!({}), false, false), "[object Object]");
        // A Buffer-shaped value is bytes only in a column the driver typed as bytes.
        assert_eq!(cell_text(&json!({"type": "Buffer", "data": [104, 105]}), false, true), "hi");
        assert_eq!(cell_text(&json!({"type": "Buffer", "data": [104, 105]}), false, false), "[object Object]");
        assert_eq!(cell_text(&json!(1.5), true, false), "1.5");
        assert_eq!(cell_text(&json!(true), true, false), "true");
    }

    #[test]
    fn pretty_json_writes_a_double_as_javascript_does() {
        let big = serde_json::Number::from_f64(1e20).unwrap();
        let v = json!({"a": [1, Value::Number(big), Value::Number(serde_json::Number::from_f64(1e21).unwrap()), 4.25], "b": {}, "c": [], "d": "x\n"});
        assert_eq!(
            pretty_json(&v),
            "{\n  \"a\": [\n    1,\n    100000000000000000000,\n    1e+21,\n    4.25\n  ],\n  \"b\": {},\n  \"c\": [],\n  \"d\": \"x\\n\"\n}"
        );
    }

    #[test]
    fn slices_count_utf16_units() {
        assert_eq!(slice_units("a😀b", 2), "a\u{fffd}");
        assert_eq!(slice_units("abc", 10), "abc");
    }
}
