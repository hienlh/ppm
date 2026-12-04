//! A MySQL or MariaDB database's structure from `information_schema`, the `SHOW CREATE` of one object, and the paged
//! read behind `/data`. Ported from the pinned `analyser-mysql.ts`, `object-sql-mysql.ts` and `mysql.service.ts`.
use super::rows::{my_qualify, my_quote_ident, my_read, my_string_literal as my_literal_default, Table};
use mysql_async::{Conn, Value as MyValue};
use serde_json::{json, Map, Value};

type R<T> = Result<T, mysql_async::Error>;
type Obj = Map<String, Value>;

pub(crate) const SYSTEM_SCHEMAS: [&str; 4] = ["information_schema", "mysql", "performance_schema", "sys"];

pub(crate) struct Info {
    pub mariadb: bool,
    pub version: [u64; 3],
    pub database: Option<String>,
}

fn text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}
fn nullable(v: Option<&Value>) -> Value {
    let t = text(v);
    if t.is_empty() { Value::Null } else { Value::String(t) }
}
fn num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}
fn p(s: &str) -> MyValue {
    MyValue::Bytes(s.as_bytes().to_vec())
}
fn opt_p(s: Option<&str>) -> MyValue {
    s.map(p).unwrap_or(MyValue::NULL)
}

fn at_least(info: &Info, major: u64, minor: u64, patch: u64) -> bool {
    let [a, b, c] = info.version;
    if a != major { a > major } else if b != minor { b > minor } else { c >= patch }
}

pub(crate) fn parse_version(text: &str) -> (bool, [u64; 3]) {
    let mariadb = text.to_lowercase().contains("mariadb");
    let stripped = text.strip_prefix("5.5.5-").unwrap_or(text);
    let mut out = [0u64; 3];
    for (i, piece) in stripped.split(|c: char| !c.is_ascii_digit()).take(3).enumerate() {
        out[i] = piece.parse().unwrap_or(0);
    }
    (mariadb, out)
}

pub(crate) async fn info(conn: &mut Conn) -> R<Info> {
    let t = my_read(conn, "SELECT VERSION() AS version, @@SESSION.sql_mode AS sql_mode, DATABASE() AS db", vec![]).await?;
    let row = t.objects().into_iter().next().unwrap_or_default();
    let (mariadb, version) = parse_version(&text(row.get("version")));
    Ok(Info { mariadb, version, database: row.get("db").filter(|v| !v.is_null()).map(|v| text(Some(v))) })
}

fn scope(info: &Info, column: &str) -> (String, Vec<MyValue>) {
    match &info.database {
        Some(db) => (format!("{column} = ?"), vec![p(db)]),
        None => (format!("{column} NOT IN ({})", SYSTEM_SCHEMAS.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(", ")), vec![]),
    }
}

fn fk_action(v: Option<&Value>) -> String {
    let t = text(v).to_uppercase();
    match t.as_str() {
        "NO ACTION" | "RESTRICT" | "CASCADE" | "SET NULL" | "SET DEFAULT" => t,
        _ => "NO ACTION".into(),
    }
}

const FOREIGN_KEYS: &str = "
  SELECT k.CONSTRAINT_NAME AS fk_name, k.TABLE_SCHEMA AS db, k.TABLE_NAME AS tbl, k.COLUMN_NAME AS col,
         k.REFERENCED_TABLE_SCHEMA AS ref_db, k.REFERENCED_TABLE_NAME AS ref_tbl, k.REFERENCED_COLUMN_NAME AS ref_col,
         r.UPDATE_RULE AS on_update, r.DELETE_RULE AS on_delete
  FROM information_schema.KEY_COLUMN_USAGE k
  JOIN information_schema.REFERENTIAL_CONSTRAINTS r
    ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND r.TABLE_NAME = k.TABLE_NAME
  WHERE k.REFERENCED_TABLE_NAME IS NOT NULL";
const FK_ORDER: &str = "ORDER BY k.TABLE_SCHEMA, k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION";

/// One row per key column, folded into one key per constraint in column order.
fn fold_foreign_keys(rows: &[Obj]) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut keys: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for r in rows {
        let id = format!("{}\u{0}{}\u{0}{}", text(r.get("db")), text(r.get("tbl")), text(r.get("fk_name")));
        let fk = keys.entry(id.clone()).or_insert_with(|| {
            order.push(id.clone());
            json!({
                "name": text(r.get("fk_name")), "schema": text(r.get("db")), "table": text(r.get("tbl")), "columns": [],
                "refSchema": text(r.get("ref_db")), "refTable": text(r.get("ref_tbl")), "refColumns": [],
                "onDelete": fk_action(r.get("on_delete")), "onUpdate": fk_action(r.get("on_update")),
            })
        });
        fk["columns"].as_array_mut().unwrap().push(json!(text(r.get("col"))));
        fk["refColumns"].as_array_mut().unwrap().push(json!(text(r.get("ref_col"))));
    }
    order.into_iter().map(|id| keys.remove(&id).unwrap()).collect()
}

pub(crate) async fn list_databases(conn: &mut Conn) -> R<Vec<String>> {
    let t = my_read(conn, "SHOW DATABASES", vec![]).await?;
    Ok(t.rows.iter().map(|r| text(r.first())).filter(|d| !d.is_empty() && !SYSTEM_SCHEMAS.contains(&d.as_str())).collect())
}

pub(crate) async fn list_foreign_keys(conn: &mut Conn) -> R<Vec<Value>> {
    let system = SYSTEM_SCHEMAS.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(", ");
    let t = my_read(conn, &format!("{FOREIGN_KEYS} AND k.TABLE_SCHEMA NOT IN ({system}) {FK_ORDER}"), vec![]).await?;
    Ok(fold_foreign_keys(&t.objects()))
}

fn table_kind(kind: &str) -> &'static str {
    match kind.to_uppercase().as_str() {
        "VIEW" | "SYSTEM VIEW" => "view",
        "SEQUENCE" => "sequence",
        _ => "table",
    }
}

pub(crate) async fn list_objects(conn: &mut Conn, info: &Info) -> R<Value> {
    let (tw, tp) = scope(info, "TABLE_SCHEMA");
    let (rw, rp) = scope(info, "ROUTINE_SCHEMA");
    let (gw, gp) = scope(info, "TRIGGER_SCHEMA");
    let (sw, sp) = scope(info, "SCHEMA_NAME");
    let schemas: Vec<Value> = match &info.database {
        Some(db) => vec![json!(db)],
        None => my_read(conn, &format!("SELECT SCHEMA_NAME AS db FROM information_schema.SCHEMATA WHERE {sw} ORDER BY 1"), sp).await?.rows.iter().map(|r| json!(text(r.first()))).collect(),
    };
    let relations = my_read(conn, &format!("SELECT TABLE_SCHEMA AS db, TABLE_NAME AS name, TABLE_TYPE AS kind, TABLE_ROWS AS row_estimate FROM information_schema.TABLES WHERE {tw} ORDER BY 1, 2"), tp).await?;
    let routines = my_read(conn, &format!("SELECT ROUTINE_SCHEMA AS db, ROUTINE_NAME AS name, ROUTINE_TYPE AS kind FROM information_schema.ROUTINES WHERE {rw} ORDER BY 1, 2"), rp).await?;
    let triggers = my_read(conn, &format!("SELECT TRIGGER_SCHEMA AS db, TRIGGER_NAME AS name, EVENT_OBJECT_TABLE AS tbl FROM information_schema.TRIGGERS WHERE {gw} ORDER BY 1, 3, 2"), gp).await?;
    let mut objects = Vec::new();
    for r in relations.objects() {
        let kind = table_kind(&text(r.get("kind")));
        let mut o = json!({"schema": text(r.get("db")), "name": text(r.get("name")), "kind": kind});
        if let (true, Some(n)) = (kind == "table", num(r.get("row_estimate"))) {
            if n >= 0.0 {
                o["rowEstimate"] = json!(n as i64);
            }
        }
        objects.push(o);
    }
    for r in routines.objects() {
        let kind = if text(r.get("kind")).eq_ignore_ascii_case("procedure") { "procedure" } else { "function" };
        objects.push(json!({"schema": text(r.get("db")), "name": text(r.get("name")), "kind": kind}));
    }
    for r in triggers.objects() {
        objects.push(json!({"schema": text(r.get("db")), "name": text(r.get("name")), "kind": "trigger", "table": text(r.get("tbl"))}));
    }
    Ok(json!({"schemas": schemas, "objects": objects}))
}

pub(crate) async fn list_columns(conn: &mut Conn, info: &Info) -> R<Value> {
    let (w, params) = scope(info, "TABLE_SCHEMA");
    let t = my_read(
        conn,
        &format!("SELECT TABLE_SCHEMA AS db, TABLE_NAME AS tbl, COLUMN_NAME AS name, COLUMN_TYPE AS type FROM information_schema.COLUMNS WHERE {w} ORDER BY 1, 2, ORDINAL_POSITION"),
        params,
    )
    .await?;
    Ok(Value::Array(t.objects().iter().map(|r| json!({"schema": text(r.get("db")), "table": text(r.get("tbl")), "name": text(r.get("name")), "type": text(r.get("type"))})).collect()))
}

const NUMERIC_DATA_TYPES: [&str; 12] = ["tinyint", "smallint", "mediumint", "int", "integer", "bigint", "decimal", "numeric", "float", "double", "real", "bit"];

fn is_current_timestamp(v: &str) -> bool {
    let l = v.to_lowercase();
    ["current_timestamp", "now", "localtime", "localtimestamp"].iter().any(|n| {
        l.strip_prefix(n).is_some_and(|rest| rest.is_empty() || (rest.starts_with('(') && rest.ends_with(')') && rest[1..rest.len() - 1].chars().all(|c| c.is_ascii_digit())))
    })
}

fn column_default_sql(info: &Info, raw: Option<&Value>, extra: &str, data_type: &str) -> Value {
    let Some(raw) = raw.filter(|v| !v.is_null()) else { return Value::Null };
    let value = text(Some(raw));
    if info.mariadb {
        return if value.eq_ignore_ascii_case("null") { Value::Null } else { Value::String(value) };
    }
    if extra.to_uppercase().contains("DEFAULT_GENERATED") {
        return Value::String(if is_current_timestamp(&value) { value } else { format!("({value})") });
    }
    let lower = value.to_lowercase();
    let bit_literal = lower.len() >= 3 && lower.starts_with("b'") && lower.ends_with('\'') && lower[2..lower.len() - 1].chars().all(|c| c == '0' || c == '1');
    if NUMERIC_DATA_TYPES.contains(&data_type.to_lowercase().as_str()) || bit_literal {
        return Value::String(value);
    }
    Value::String(my_literal_default(&value))
}

fn is_generated(extra: &str) -> bool {
    let u = extra.to_uppercase();
    u.contains("VIRTUAL GENERATED") || u.contains("STORED GENERATED") || matches!(u.trim(), "VIRTUAL" | "PERSISTENT")
}
fn is_stored(extra: &str) -> bool {
    let u = extra.to_uppercase();
    u.contains("STORED GENERATED") || u.trim() == "PERSISTENT"
}
fn on_update_of(extra: &str) -> Value {
    let lower = extra.to_lowercase();
    match lower.find("on update") {
        Some(i) => {
            let rest = extra[i + "on update".len()..].trim_start();
            let word: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
            if word.is_empty() { Value::Null } else { json!(word) }
        }
        None => Value::Null,
    }
}

pub(crate) async fn get_structure(conn: &mut Conn, info: &Info, schema: Option<&str>, table: &str) -> R<Option<Value>> {
    let rel = my_read(
        conn,
        "SELECT TABLE_SCHEMA AS db, TABLE_TYPE AS kind, TABLE_COMMENT AS comment_text, ENGINE AS engine, TABLE_COLLATION AS collation_name FROM information_schema.TABLES WHERE TABLE_SCHEMA = COALESCE(?, DATABASE()) AND TABLE_NAME = ?",
        vec![opt_p(schema), p(table)],
    )
    .await?;
    let Some(rel) = rel.objects().into_iter().next() else { return Ok(None) };
    let db = text(rel.get("db"));
    let is_view = table_kind(&text(rel.get("kind"))) == "view";
    let expression = if !info.mariadb && at_least(info, 8, 0, 13) { ", EXPRESSION AS expr" } else { "" };
    let has_generation = if info.mariadb { at_least(info, 10, 2, 0) } else { at_least(info, 5, 7, 6) };
    let generation = if has_generation { "GENERATION_EXPRESSION" } else { "NULL" };
    let args = || vec![p(&db), p(table)];

    let columns = my_read(
        conn,
        &format!("SELECT COLUMN_NAME AS name, COLUMN_TYPE AS col_type, DATA_TYPE AS data_type, IS_NULLABLE AS nullable, COLUMN_DEFAULT AS default_value, COLUMN_COMMENT AS comment_text, EXTRA AS extra, {generation} AS generation, COLLATION_NAME AS collation_name FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION"),
        args(),
    )
    .await?;
    let index_rows = my_read(
        conn,
        &format!("SELECT INDEX_NAME AS name, NON_UNIQUE AS non_unique, COLUMN_NAME AS col, SUB_PART AS sub_part, INDEX_TYPE AS method, COLLATION AS direction{expression} FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY INDEX_NAME, SEQ_IN_INDEX"),
        args(),
    )
    .await?;
    let key_rows = my_read(
        conn,
        "SELECT tc.CONSTRAINT_NAME AS name, tc.CONSTRAINT_TYPE AS kind, k.COLUMN_NAME AS col FROM information_schema.TABLE_CONSTRAINTS tc JOIN information_schema.KEY_COLUMN_USAGE k ON k.CONSTRAINT_SCHEMA = tc.CONSTRAINT_SCHEMA AND k.CONSTRAINT_NAME = tc.CONSTRAINT_NAME AND k.TABLE_SCHEMA = tc.TABLE_SCHEMA AND k.TABLE_NAME = tc.TABLE_NAME WHERE tc.TABLE_SCHEMA = ? AND tc.TABLE_NAME = ? AND tc.CONSTRAINT_TYPE IN ('PRIMARY KEY', 'UNIQUE') ORDER BY tc.CONSTRAINT_NAME, k.ORDINAL_POSITION",
        args(),
    )
    .await?;
    let foreign_keys = my_read(conn, &format!("{FOREIGN_KEYS} AND k.TABLE_SCHEMA = ? AND k.TABLE_NAME = ? {FK_ORDER}"), args()).await?;
    let references = my_read(conn, &format!("{FOREIGN_KEYS} AND k.REFERENCED_TABLE_SCHEMA = ? AND k.REFERENCED_TABLE_NAME = ? {FK_ORDER}"), args()).await?;
    let checks = read_checks(conn, info, &db, table).await;

    // Indexes, in the order the server listed them.
    let mut index_order: Vec<String> = Vec::new();
    let mut indexes: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for r in index_rows.objects() {
        let name = text(r.get("name"));
        let index = indexes.entry(name.clone()).or_insert_with(|| {
            index_order.push(name.clone());
            json!({
                "name": name, "columns": [], "keys": [], "unique": num(r.get("non_unique")) == Some(0.0), "primary": name == "PRIMARY",
                "where": null, "method": nullable(r.get("method")).as_str().map(|m| json!(m.to_lowercase())).unwrap_or(Value::Null),
            })
        });
        let no_col = r.get("col").is_none_or(Value::is_null);
        let col = if no_col { format!("({})", text(r.get("expr"))) } else { text(r.get("col")) };
        let sub = num(r.get("sub_part"));
        index["columns"].as_array_mut().unwrap().push(json!(match sub { Some(n) => format!("{col}({})", n as i64), None => col }));
        let mut key = json!({
            "column": if no_col { Value::Null } else { json!(text(r.get("col"))) },
            "expression": if no_col { json!(text(r.get("expr"))) } else { Value::Null },
            "descending": text(r.get("direction")) == "D",
        });
        if let Some(n) = sub {
            key["length"] = json!(n as i64);
        }
        index["keys"].as_array_mut().unwrap().push(key);
    }
    let indexes: Vec<Value> = index_order.into_iter().map(|n| indexes.remove(&n).unwrap()).collect();

    let key_rows = key_rows.objects();
    let pk_columns: Vec<Value> = key_rows.iter().filter(|r| text(r.get("kind")) == "PRIMARY KEY").map(|r| json!(text(r.get("col")))).collect();
    let mut unique_order: Vec<String> = Vec::new();
    let mut uniques: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for r in key_rows.iter().filter(|r| text(r.get("kind")) == "UNIQUE") {
        let name = text(r.get("name"));
        let u = uniques.entry(name.clone()).or_insert_with(|| {
            unique_order.push(name.clone());
            json!({"name": name, "columns": []})
        });
        u["columns"].as_array_mut().unwrap().push(json!(text(r.get("col"))));
    }
    let uniques: Vec<Value> = unique_order.into_iter().map(|n| uniques.remove(&n).unwrap()).collect();
    let primary_key = if pk_columns.is_empty() { Value::Null } else { json!({"name": "PRIMARY", "columns": pk_columns}) };
    let table_collation = nullable(rel.get("collation_name"));

    let columns: Vec<Value> = columns
        .objects()
        .iter()
        .map(|c| {
            let extra = text(c.get("extra"));
            let generated = is_generated(&extra);
            let collation = nullable(c.get("collation_name"));
            let mut col = json!({
                "name": text(c.get("name")), "type": text(c.get("col_type")), "nullable": text(c.get("nullable")) == "YES",
                "defaultValue": if generated { Value::Null } else { column_default_sql(info, c.get("default_value"), &extra, &text(c.get("data_type"))) },
                "comment": nullable(c.get("comment_text")), "autoIncrement": extra.to_lowercase().contains("auto_increment"),
                "generated": generated, "computedExpression": if generated { nullable(c.get("generation")) } else { Value::Null },
                "collation": if collation != table_collation { collation } else { Value::Null },
                "onUpdate": on_update_of(&extra),
            });
            if generated {
                col["computedStored"] = json!(is_stored(&extra));
            }
            col
        })
        .collect();
    let row_key = primary_key.get("columns").cloned().unwrap_or(json!([]));
    Ok(Some(json!({
        "schema": db, "name": table, "kind": if is_view { "view" } else { "table" }, "columns": columns, "primaryKey": primary_key,
        "foreignKeys": fold_foreign_keys(&foreign_keys.objects()), "references": fold_foreign_keys(&references.objects()),
        "indexes": indexes, "uniques": uniques, "checks": checks,
        "comment": if is_view { Value::Null } else { nullable(rel.get("comment_text")) },
        "engine": if is_view { Value::Null } else { nullable(rel.get("engine")) },
        "rowKey": row_key, "rowKeyIsRowid": false,
    })))
}

/// CHECK constraints, which older servers (MySQL before 8.0.16) do not list at all.
async fn read_checks(conn: &mut Conn, info: &Info, db: &str, table: &str) -> Vec<Value> {
    let sql = if info.mariadb {
        "SELECT CONSTRAINT_NAME AS name, CHECK_CLAUSE AS clause FROM information_schema.CHECK_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = ? AND TABLE_NAME = ? ORDER BY 1"
    } else {
        "SELECT cc.CONSTRAINT_NAME AS name, cc.CHECK_CLAUSE AS clause FROM information_schema.TABLE_CONSTRAINTS tc JOIN information_schema.CHECK_CONSTRAINTS cc ON cc.CONSTRAINT_SCHEMA = tc.CONSTRAINT_SCHEMA AND cc.CONSTRAINT_NAME = tc.CONSTRAINT_NAME WHERE tc.TABLE_SCHEMA = ? AND tc.TABLE_NAME = ? AND tc.CONSTRAINT_TYPE = 'CHECK' ORDER BY 1"
    };
    match my_read(conn, sql, vec![p(db), p(table)]).await {
        Ok(t) => t.objects().iter().map(|r| json!({"name": text(r.get("name")), "expression": text(r.get("clause"))})).collect(),
        Err(_) => vec![],
    }
}

/// The older column list behind `/schema`.
pub(crate) async fn table_schema(conn: &mut Conn, table: &str, schema: Option<&str>) -> R<Value> {
    let cols = my_read(
        conn,
        "SELECT COLUMN_NAME AS name, COLUMN_TYPE AS col_type, IS_NULLABLE AS nullable, COLUMN_DEFAULT AS default_value, COLUMN_KEY AS col_key, EXTRA AS extra FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = COALESCE(?, DATABASE()) AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION",
        vec![opt_p(schema), p(table)],
    )
    .await?;
    let fks = my_read(conn, &format!("{FOREIGN_KEYS} AND k.TABLE_SCHEMA = COALESCE(?, DATABASE()) AND k.TABLE_NAME = ? {FK_ORDER}"), vec![opt_p(schema), p(table)]).await?;
    let mut fk_by: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for r in fks.objects() {
        fk_by.insert(text(r.get("col")), json!({"table": text(r.get("ref_tbl")), "column": text(r.get("ref_col"))}));
    }
    Ok(Value::Array(
        cols.objects()
            .iter()
            .map(|c| {
                let name = text(c.get("name"));
                json!({
                    "name": name, "type": text(c.get("col_type")), "nullable": text(c.get("nullable")) == "YES", "pk": text(c.get("col_key")) == "PRI",
                    "defaultValue": c.get("default_value").filter(|v| !v.is_null()).map(|v| json!(text(Some(v)))).unwrap_or(Value::Null),
                    "autoIncrement": text(c.get("extra")).to_lowercase().contains("auto_increment"),
                    "fk": fk_by.get(&name).cloned().unwrap_or(Value::Null),
                })
            })
            .collect(),
    ))
}

/// The paged read behind `/data`.
pub(crate) async fn table_data(conn: &mut Conn, table: &str, schema: Option<&str>, page: i64, limit: i64, order_by: Option<&str>, desc: bool) -> R<Value> {
    let offset = ((page - 1) * limit).max(0);
    page_core(conn, table, schema, order_by, desc, MyValue::Int(limit), MyValue::Int(offset), json!(page), json!(limit)).await
}

/// `table_data` for `ppm db data`, whose page and limit are JavaScript doubles: `Math.max(0, (page - 1) * limit)` on
/// doubles (NaN stays NaN). mysql2's `execute` sends a non-negative whole number up to 2^53 - 1 as an integer and any
/// other number as a DOUBLE, which the server refuses for LIMIT and OFFSET ("Incorrect arguments to mysqld_stmt_execute").
pub(crate) async fn table_data_js(conn: &mut Conn, table: &str, schema: Option<&str>, page: f64, limit: f64, order_by: Option<&str>, desc: bool) -> R<Value> {
    let offset = (page - 1.0) * limit;
    let offset = if offset.is_nan() || offset > 0.0 { offset } else { 0.0 };
    let bind = |n: f64| if n.fract() == 0.0 && (0.0..=9007199254740991.0).contains(&n) { MyValue::UInt(n as u64) } else { MyValue::Double(n) };
    let echo = super::cli_access::number;
    page_core(conn, table, schema, order_by, desc, bind(limit), bind(offset), echo(page), echo(limit)).await
}

#[allow(clippy::too_many_arguments)]
async fn page_core(conn: &mut Conn, table: &str, schema: Option<&str>, order_by: Option<&str>, desc: bool, limit: MyValue, offset: MyValue, page: Value, shown_limit: Value) -> R<Value> {
    let target = my_qualify(table, schema);
    let order = order_by.map(|o| format!(" ORDER BY {} {}", my_quote_ident(o), if desc { "DESC" } else { "ASC" })).unwrap_or_default();
    let count = my_read(conn, &format!("SELECT COUNT(*) AS count FROM {target}"), vec![]).await?;
    let total = num(count.rows.first().and_then(|r| r.first())).unwrap_or(0.0) as i64;
    let data: Table = my_read(conn, &format!("SELECT * FROM {target}{order} LIMIT ? OFFSET ?"), vec![limit, offset]).await?;
    let (keys, rows) = keyed(&data);
    Ok(json!({"columns": keys, "rows": rows, "total": total, "page": page, "limit": shown_limit}))
}

/// Rows as objects keyed by the column names; a repeated name gets a suffix so no value is dropped.
pub(crate) fn keyed(t: &Table) -> (Vec<String>, Vec<Value>) {
    let mut keys: Vec<String> = Vec::new();
    for c in &t.cols {
        let mut key = c.name.clone();
        let mut n = 2;
        while keys.contains(&key) {
            key = format!("{} ({n})", c.name);
            n += 1;
        }
        keys.push(key);
    }
    let rows = t.rows.iter().map(|row| Value::Object(keys.iter().cloned().zip(row.iter().cloned()).collect())).collect();
    (keys, rows)
}

// ---------------------------------------------------------------------------------------------- object SQL

pub(crate) async fn object_sql(conn: &mut Conn, database: Option<&str>, schema: Option<&str>, kind: &str, name: &str) -> R<Result<Option<String>, ()>> {
    let (what, column) = match kind {
        "table" => ("TABLE", "Create Table"),
        "view" => ("VIEW", "Create View"),
        "function" => ("FUNCTION", "Create Function"),
        "procedure" => ("PROCEDURE", "Create Procedure"),
        "trigger" => ("TRIGGER", "SQL Original Statement"),
        "sequence" => ("SEQUENCE", "Create Table"),
        _ => return Ok(Ok(None)),
    };
    let schema = schema.or(database);
    let target = match schema {
        Some(s) if !s.is_empty() => my_qualify(name, Some(s)),
        _ => my_quote_ident(name),
    };
    let rows = match my_read(conn, &format!("SHOW CREATE {what} {target}"), vec![]).await {
        Ok(t) => t,
        Err(mysql_async::Error::Server(e)) if matches!(e.code, 1146 | 1305 | 1360 | 1049) => return Ok(Ok(None)),
        Err(e) => return Err(e),
    };
    let Some(row) = rows.objects().into_iter().next() else { return Ok(Ok(None)) };
    let Some(statement) = row.get(column).or_else(|| row.get("Create View")).filter(|v| !v.is_null()) else {
        return Ok(Err(()));
    };
    let raw = text(Some(statement));
    let statement = raw.trim_end_matches(|c: char| c.is_whitespace() || c == ';');
    let routine = matches!(kind, "function" | "procedure" | "trigger");
    Ok(Ok(Some(if routine && statement.contains(';') { format!("DELIMITER ;;\n{statement};;\nDELIMITER ;") } else { format!("{statement};") })))
}
