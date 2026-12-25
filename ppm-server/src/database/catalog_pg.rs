//! A PostgreSQL database's structure from `pg_catalog`, the CREATE statement of one object, and the paged read behind
//! `/data`. Ported statement for statement from the pinned `analyser-postgres.ts`, `object-sql-postgres.ts` and
//! `postgres.service.ts`, so the catalog is asked the same questions and answers the same shapes.
use super::rows::{pg_ident_path, pg_literal, pg_quote_ident, pg_read, Table};
use serde_json::{json, Map, Value};
use tokio_postgres::Client;

type R<T> = Result<T, tokio_postgres::Error>;
type Obj = Map<String, Value>;

/// Postgres' own schemas, and the per-session ones it creates for temporary and TOAST tables.
const USER_SCHEMA: &str = r"n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg\_toast%' AND n.nspname NOT LIKE 'pg\_temp\_%'";

fn str_of(o: &Obj, k: &str) -> String {
    o.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}
fn opt_str(o: &Obj, k: &str) -> Value {
    o.get(k).cloned().filter(|v| !v.is_null()).unwrap_or(Value::Null)
}
fn fk_action(code: Option<&Value>) -> &'static str {
    match code.and_then(Value::as_str).unwrap_or("") {
        "r" => "RESTRICT",
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        _ => "NO ACTION",
    }
}

/// Column names of a key, in key order, as a `text[]`.
fn key_columns(attnums: &str, rel: &str) -> String {
    format!(
        "ARRAY(SELECT a.attname::text FROM unnest({attnums}) WITH ORDINALITY AS k(attnum, ord)
    JOIN pg_catalog.pg_attribute a ON a.attrelid = {rel} AND a.attnum = k.attnum ORDER BY k.ord)"
    )
}

fn top_level_constraint(version: i64) -> &'static str {
    if version >= 110000 { "AND con.conparentid = 0" } else { "" }
}

pub(crate) async fn version(c: &Client) -> R<i64> {
    let t = pg_read(c, "SELECT current_setting('server_version_num')::int AS v").await?;
    Ok(t.rows.first().and_then(|r| r[0].as_i64()).unwrap_or(0))
}

pub(crate) async fn list_databases(c: &Client) -> R<Vec<String>> {
    let t = pg_read(c, "SELECT datname FROM pg_catalog.pg_database WHERE NOT datistemplate AND datallowconn ORDER BY datname").await?;
    Ok(t.rows.iter().map(|r| r[0].as_str().unwrap_or("").to_string()).collect())
}

pub(crate) async fn list_objects(c: &Client, version: i64) -> R<Value> {
    let routine_kind = if version >= 110000 { "CASE p.prokind WHEN 'p' THEN 'procedure' ELSE 'function' END" } else { "'function'" };
    let routine_filter = if version >= 110000 { "p.prokind IN ('f', 'p')" } else { "NOT p.proisagg AND NOT p.proiswindow" };
    let schemas = pg_read(c, &format!("SELECT n.nspname AS name FROM pg_catalog.pg_namespace n WHERE {USER_SCHEMA} ORDER BY 1")).await?;
    let relations = pg_read(
        c,
        &format!(
            "SELECT n.nspname AS schema, c.relname AS name, c.relkind AS kind, c.reltuples::float8 AS estimate
      FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
      WHERE c.relkind IN ('r', 'p', 'f', 'v', 'm', 'S') AND {USER_SCHEMA}
      ORDER BY 1, 2"
        ),
    )
    .await?;
    let routines = pg_read(
        c,
        &format!(
            "SELECT n.nspname AS schema, p.proname AS name, {routine_kind} AS kind,
             pg_catalog.pg_get_function_identity_arguments(p.oid) AS args
      FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
      WHERE {routine_filter} AND {USER_SCHEMA}
      ORDER BY 1, 2, 4"
        ),
    )
    .await?;
    let triggers = pg_read(
        c,
        &format!(
            "SELECT n.nspname AS schema, t.tgname AS name, c.relname AS table
      FROM pg_catalog.pg_trigger t
      JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid
      JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
      WHERE NOT t.tgisinternal AND {USER_SCHEMA}
      ORDER BY 1, 3, 2"
        ),
    )
    .await?;

    let mut objects = Vec::new();
    for r in relations.objects() {
        let kind = match str_of(&r, "kind").as_str() {
            "v" => "view",
            "m" => "matview",
            "S" => "sequence",
            _ => "table",
        };
        let mut o = json!({"schema": str_of(&r, "schema"), "name": str_of(&r, "name"), "kind": kind});
        let estimate = r.get("estimate").and_then(Value::as_f64).unwrap_or(f64::NAN);
        if (kind == "table" || kind == "matview") && estimate.is_finite() && estimate >= 0.0 {
            o["rowEstimate"] = json!(estimate.round() as i64);
        }
        objects.push(o);
    }
    for r in routines.objects() {
        objects.push(json!({"schema": str_of(&r, "schema"), "name": str_of(&r, "name"), "kind": str_of(&r, "kind"), "args": str_of(&r, "args")}));
    }
    for r in triggers.objects() {
        objects.push(json!({"schema": str_of(&r, "schema"), "name": str_of(&r, "name"), "kind": "trigger", "table": str_of(&r, "table")}));
    }
    Ok(json!({"schemas": schemas.rows.iter().map(|r| r[0].clone()).collect::<Vec<_>>(), "objects": objects}))
}

pub(crate) async fn list_columns(c: &Client) -> R<Value> {
    let t = pg_read(
        c,
        &format!(
            "SELECT n.nspname AS schema, c.relname AS table, a.attname AS name, pg_catalog.format_type(a.atttypid, a.atttypmod) AS type
    FROM pg_catalog.pg_attribute a
    JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE a.attnum > 0 AND NOT a.attisdropped AND c.relkind IN ('r', 'p', 'f', 'v', 'm') AND {USER_SCHEMA}
    ORDER BY 1, 2, a.attnum"
        ),
    )
    .await?;
    Ok(Value::Array(t.objects().into_iter().map(Value::Object).collect()))
}

fn foreign_key(r: &Obj, schema: &str, table: &str) -> Value {
    json!({
        "name": str_of(r, "name"), "schema": schema, "table": table,
        "columns": r.get("columns").cloned().unwrap_or(json!([])),
        "refSchema": str_of(r, "ref_schema"), "refTable": str_of(r, "ref_table"),
        "refColumns": r.get("ref_columns").cloned().unwrap_or(json!([])),
        "onDelete": fk_action(r.get("on_delete")), "onUpdate": fk_action(r.get("on_update")),
    })
}

fn foreign_keys_query(version: i64, filter: &str) -> String {
    format!(
        "SELECT con.conname AS name, n.nspname AS schema, c.relname AS table, {} AS columns,
           fn.nspname AS ref_schema, fc.relname AS ref_table, {} AS ref_columns,
           con.confdeltype AS on_delete, con.confupdtype AS on_update
    FROM pg_catalog.pg_constraint con
    JOIN pg_catalog.pg_class c ON c.oid = con.conrelid
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    JOIN pg_catalog.pg_class fc ON fc.oid = con.confrelid
    JOIN pg_catalog.pg_namespace fn ON fn.oid = fc.relnamespace
    WHERE con.contype = 'f' {} {filter}
    ORDER BY n.nspname, c.relname, con.conname",
        key_columns("con.conkey", "con.conrelid"),
        key_columns("con.confkey", "con.confrelid"),
        top_level_constraint(version)
    )
}

pub(crate) async fn list_foreign_keys(c: &Client, version: i64) -> R<Vec<Value>> {
    let t = pg_read(c, &foreign_keys_query(version, &format!("AND {USER_SCHEMA}"))).await?;
    Ok(t.objects().iter().map(|r| foreign_key(r, &str_of(r, "schema"), &str_of(r, "table"))).collect())
}

fn index_keys(raw: Option<&Value>, method: Option<&str>) -> Vec<Value> {
    let ordered = method.is_none() || method == Some("btree");
    raw.and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .map(|r| {
                    let option = r.get("option").and_then(Value::as_i64).unwrap_or(0);
                    let descending = ordered && option & 1 != 0;
                    let nulls_first = option & 2 != 0;
                    let expression = r.get("expression").filter(|v| !v.is_null()).cloned();
                    let column = if expression.is_some() { Value::Null } else { r.get("column").cloned().unwrap_or(Value::Null) };
                    let mut key = json!({"column": column, "expression": expression.unwrap_or(Value::Null), "descending": descending});
                    if ordered && nulls_first != descending {
                        key["nulls"] = json!(if nulls_first { "first" } else { "last" });
                    }
                    if let Some(op) = r.get("opclass").filter(|v| !v.is_null()) {
                        key["opclass"] = op.clone();
                    }
                    key
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) async fn get_structure(c: &Client, version: i64, schema: &str, table: &str) -> R<Option<Value>> {
    let rel = pg_read(
        c,
        &format!(
            "SELECT c.oid, c.relkind AS kind, pg_catalog.obj_description(c.oid, 'pg_class') AS comment
    FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = {} AND c.relname = {} AND c.relkind IN ('r', 'p', 'f', 'v', 'm')",
            pg_literal(schema),
            pg_literal(table)
        ),
    )
    .await?;
    let Some(rel) = rel.objects().into_iter().next() else { return Ok(None) };
    let oid = rel.get("oid").and_then(Value::as_i64).unwrap_or(0);
    let identity = if version >= 100000 { "a.attidentity" } else { "''" };
    let generated = if version >= 120000 { "a.attgenerated" } else { "''" };
    let key_atts = if version >= 110000 { "i.indnkeyatts" } else { "i.indnatts" };

    let columns = pg_read(
        c,
        &format!(
            "SELECT a.attname AS name, pg_catalog.format_type(a.atttypid, a.atttypmod) AS type, NOT a.attnotnull AS nullable,
             pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS default_value, pg_catalog.col_description(a.attrelid, a.attnum) AS comment,
             {identity} AS identity, {generated} AS generated,
             CASE WHEN a.attcollation <> 0 AND a.attcollation <> t.typcollation THEN
               CASE WHEN cn.nspname = 'pg_catalog' THEN quote_ident(co.collname) ELSE quote_ident(cn.nspname) || '.' || quote_ident(co.collname) END
             END AS collation
      FROM pg_catalog.pg_attribute a
      JOIN pg_catalog.pg_type t ON t.oid = a.atttypid
      LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
      LEFT JOIN pg_catalog.pg_collation co ON co.oid = a.attcollation
      LEFT JOIN pg_catalog.pg_namespace cn ON cn.oid = co.collnamespace
      WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped
      ORDER BY a.attnum"
        ),
    )
    .await?;
    let constraints = pg_read(
        c,
        &format!(
            "SELECT con.conname AS name, con.contype AS type, {} AS columns,
             CASE WHEN con.contype = 'c' THEN pg_catalog.pg_get_expr(con.conbin, con.conrelid, true) END AS expression,
             fn.nspname AS ref_schema, fc.relname AS ref_table, {} AS ref_columns,
             con.confdeltype AS on_delete, con.confupdtype AS on_update
      FROM pg_catalog.pg_constraint con
      LEFT JOIN pg_catalog.pg_class fc ON fc.oid = con.confrelid
      LEFT JOIN pg_catalog.pg_namespace fn ON fn.oid = fc.relnamespace
      WHERE con.conrelid = {oid} AND con.contype IN ('p', 'u', 'f', 'c') {}
      ORDER BY con.conname",
            key_columns("con.conkey", "con.conrelid"),
            key_columns("con.confkey", "con.confrelid"),
            top_level_constraint(version)
        ),
    )
    .await?;
    let references = pg_read(c, &foreign_keys_query(version, &format!("AND con.confrelid = {oid}"))).await?;
    let indexes = pg_read(
        c,
        &format!(
            "SELECT ic.relname AS name, i.indisunique AS unique, i.indisprimary AS primary, am.amname AS method,
             pg_catalog.pg_get_expr(i.indpred, i.indrelid, true) AS predicate,
             (SELECT json_agg(json_build_object(
                'column', a.attname,
                'expression', CASE WHEN i.indkey[k.n - 1] = 0 THEN pg_catalog.pg_get_indexdef(i.indexrelid, k.n, true) END,
                'option', i.indoption[k.n - 1],
                'opclass', CASE WHEN NOT opc.opcdefault THEN opc.opcname END) ORDER BY k.n)
              FROM generate_series(1, {key_atts}) AS k(n)
              LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = i.indkey[k.n - 1] AND i.indkey[k.n - 1] <> 0
              LEFT JOIN pg_catalog.pg_opclass opc ON opc.oid = i.indclass[k.n - 1]) AS keys
      FROM pg_catalog.pg_index i
      JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid
      JOIN pg_catalog.pg_am am ON am.oid = ic.relam
      WHERE i.indrelid = {oid}
      ORDER BY ic.relname"
        ),
    )
    .await?;

    let constraints = constraints.objects();
    let of_type = |t: &str| constraints.iter().filter(|c| c.get("type").and_then(Value::as_str) == Some(t)).cloned().collect::<Vec<_>>();
    let primary_key = of_type("p").first().map(|pk| json!({"name": str_of(pk, "name"), "columns": pk.get("columns").cloned().unwrap_or(json!([]))}));
    let uniques: Vec<Value> = of_type("u").iter().map(|c| json!({"name": str_of(c, "name"), "columns": c.get("columns").cloned().unwrap_or(json!([]))})).collect();
    let checks: Vec<Value> = of_type("c").iter().map(|c| json!({"name": str_of(c, "name"), "expression": opt_str(c, "expression")})).collect();
    let foreign_keys: Vec<Value> = of_type("f").iter().map(|c| foreign_key(c, schema, table)).collect();
    let kind = match str_of(&rel, "kind").as_str() {
        "f" => "foreign",
        "v" => "view",
        "m" => "matview",
        _ => "table",
    };
    let columns: Vec<Value> = columns
        .objects()
        .iter()
        .map(|c| {
            let gen = str_of(c, "generated");
            let ident = str_of(c, "identity");
            let default_raw = opt_str(c, "default_value");
            let default_value = if gen.is_empty() { default_raw.clone() } else { Value::Null };
            let auto = ident == "a" || ident == "d" || default_value.as_str().is_some_and(|d| crate::ascii_prefix::starts_with_ignore_ascii_case(d, "nextval("));
            let mut col = json!({
                "name": str_of(c, "name"), "type": str_of(c, "type"), "nullable": c.get("nullable") == Some(&json!(true)),
                "defaultValue": default_value, "comment": opt_str(c, "comment"), "autoIncrement": auto,
                "generated": !gen.is_empty(), "computedExpression": if gen.is_empty() { Value::Null } else { default_raw },
                "collation": opt_str(c, "collation"),
                "identity": match ident.as_str() { "a" => json!("always"), "d" => json!("default"), _ => Value::Null },
            });
            if !gen.is_empty() {
                col["computedStored"] = json!(gen == "s");
            }
            col
        })
        .collect();
    let indexes: Vec<Value> = indexes
        .objects()
        .iter()
        .map(|i| {
            let method = i.get("method").and_then(Value::as_str);
            let keys = index_keys(i.get("keys"), method);
            let names: Vec<Value> = keys
                .iter()
                .map(|k| {
                    json!(k.get("column").and_then(Value::as_str).or_else(|| k.get("expression").and_then(Value::as_str)).unwrap_or(""))
                })
                .collect();
            json!({
                "name": str_of(i, "name"), "columns": names, "keys": keys, "unique": i.get("unique") == Some(&json!(true)),
                "primary": i.get("primary") == Some(&json!(true)), "where": opt_str(i, "predicate"), "method": opt_str(i, "method"),
            })
        })
        .collect();
    let row_key = primary_key.as_ref().and_then(|p| p.get("columns").cloned()).unwrap_or(json!([]));
    Ok(Some(json!({
        "schema": schema, "name": table, "kind": kind, "columns": columns, "primaryKey": primary_key,
        "foreignKeys": foreign_keys,
        "references": references.objects().iter().map(|r| foreign_key(r, &str_of(r, "schema"), &str_of(r, "table"))).collect::<Vec<_>>(),
        "indexes": indexes, "uniques": uniques, "checks": checks, "comment": opt_str(&rel, "comment"),
        "rowKey": row_key, "rowKeyIsRowid": false,
    })))
}

/// The older column list behind `/schema` and `ppm db schema`.
pub(crate) async fn table_schema(c: &Client, table: &str, schema: &str) -> R<Value> {
    let (s, t) = (pg_literal(schema), pg_literal(table));
    let cols = pg_read(
        c,
        &format!(
            "SELECT c.column_name as name, c.data_type as type,
               c.is_nullable = 'YES' as nullable, c.column_default as default_value,
               EXISTS (
                 SELECT 1 FROM information_schema.key_column_usage kcu
                 JOIN information_schema.table_constraints tc
                   ON tc.constraint_schema = kcu.constraint_schema AND tc.constraint_name = kcu.constraint_name
                 WHERE tc.constraint_type = 'PRIMARY KEY'
                   AND kcu.table_schema = c.table_schema AND kcu.table_name = c.table_name
                   AND kcu.column_name = c.column_name
               ) as pk,
               c.is_identity = 'YES' OR COALESCE(c.column_default LIKE 'nextval(%', false) as auto_increment
        FROM information_schema.columns c
        WHERE c.table_schema = {s} AND c.table_name = {t}
        ORDER BY c.ordinal_position"
        ),
    )
    .await?;
    let fks = pg_read(
        c,
        &format!(
            "SELECT kcu.column_name as from_col, ccu.table_name as ref_table, ccu.column_name as ref_col
        FROM information_schema.table_constraints tc
        JOIN information_schema.key_column_usage kcu
          ON tc.constraint_name = kcu.constraint_name AND tc.constraint_schema = kcu.constraint_schema
        JOIN information_schema.constraint_column_usage ccu
          ON tc.constraint_name = ccu.constraint_name AND tc.constraint_schema = ccu.constraint_schema
        WHERE tc.constraint_type = 'FOREIGN KEY'
          AND tc.table_schema = {s} AND tc.table_name = {t}"
        ),
    )
    .await?;
    let mut fk_map: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for r in fks.objects() {
        fk_map.insert(str_of(&r, "from_col"), json!({"table": str_of(&r, "ref_table"), "column": str_of(&r, "ref_col")}));
    }
    Ok(Value::Array(
        cols.objects()
            .iter()
            .map(|c| {
                let name = str_of(c, "name");
                json!({
                    "name": name, "type": str_of(c, "type"), "nullable": c.get("nullable") == Some(&json!(true)),
                    "pk": c.get("pk") == Some(&json!(true)), "defaultValue": opt_str(c, "default_value"),
                    "autoIncrement": c.get("auto_increment") == Some(&json!(true)),
                    "fk": fk_map.get(&name).cloned().unwrap_or(Value::Null),
                })
            })
            .collect(),
    ))
}

/// The paged read behind `/data`: no `toJsonValue`, so a `bytea` is a Buffer's JSON and a `bigint` text.
pub(crate) async fn table_data(c: &Client, table: &str, schema: &str, page: i64, limit: i64, order_by: Option<&str>, desc: bool) -> R<Value> {
    table_page(c, table, schema, page, limit, order_by, desc, super::rows::pg_scalar).await.map(|(page, _)| page)
}

pub(crate) async fn table_page(c: &Client, table: &str, schema: &str, page: i64, limit: i64, order_by: Option<&str>, desc: bool, decode: fn(&tokio_postgres::types::Type, &str) -> Value) -> R<(Value, Vec<super::rows::Col>)> {
    let offset = (page - 1) * limit;
    page_core(c, table, schema, order_by, desc, decode, limit.to_string(), offset.to_string(), json!(page), json!(limit)).await
}

/// `table_page` for `ppm db data`, whose page and limit are JavaScript doubles: the offset is `(page - 1) * limit` on
/// doubles, and each reaches the server as the text JavaScript writes (postgres.js sends a number as text of an
/// unspecified type, which the server reads as a bigint), so a value outside 64 bits is the server's refusal to give.
pub(crate) async fn table_page_js(c: &Client, table: &str, schema: &str, page: f64, limit: f64, order_by: Option<&str>, desc: bool, decode: fn(&tokio_postgres::types::Type, &str) -> Value) -> R<(Value, Vec<super::rows::Col>)> {
    let offset = (page - 1.0) * limit;
    let bigint = |n: f64| format!("'{}'::bigint", crate::cli::slice_d::js_number_string(n));
    let echo = super::cli_access::number;
    page_core(c, table, schema, order_by, desc, decode, bigint(limit), bigint(offset), echo(page), echo(limit)).await
}

#[allow(clippy::too_many_arguments)]
async fn page_core(c: &Client, table: &str, schema: &str, order_by: Option<&str>, desc: bool, decode: fn(&tokio_postgres::types::Type, &str) -> Value, limit_sql: String, offset_sql: String, page: Value, limit: Value) -> R<(Value, Vec<super::rows::Col>)> {
    let full = pg_ident_path(&format!("{schema}.{table}"));
    let count = pg_read(c, &format!("SELECT COUNT(*)::int as cnt FROM {full}")).await?;
    let total = count.rows.first().and_then(|r| r[0].as_i64()).unwrap_or(0);
    let order = order_by.map(|o| format!(" ORDER BY {} {}", pg_ident_path(o), if desc { "DESC" } else { "ASC" })).unwrap_or_default();
    let data: Table = super::rows::pg_read_with(c, &format!("SELECT * FROM {full}{order} LIMIT {limit_sql} OFFSET {offset_sql}"), decode).await?;
    // postgres.js reads the column names from the first row: with none there are none.
    let columns: Vec<Value> = if data.rows.is_empty() { vec![] } else { unique_keys(&data) };
    let rows: Vec<Value> = data.objects().into_iter().map(Value::Object).collect();
    Ok((json!({"columns": columns, "rows": rows, "total": total, "page": page, "limit": limit}), data.cols))
}

fn unique_keys(t: &Table) -> Vec<Value> {
    let mut seen = Vec::new();
    for c in &t.cols {
        if !seen.contains(&c.name) {
            seen.push(c.name.clone());
        }
    }
    seen.into_iter().map(Value::String).collect()
}

// ---------------------------------------------------------------------------------------------- object SQL

fn qualified(schema: &str, name: &str) -> String {
    format!("{}.{}", pg_quote_ident(schema), pg_quote_ident(name))
}

async fn column_comments(c: &Client, oid: i64, target: &str) -> R<Vec<String>> {
    let t = pg_read(
        c,
        &format!(
            "SELECT a.attname AS name, pg_catalog.quote_literal(pg_catalog.col_description(a.attrelid, a.attnum)) AS comment
    FROM pg_catalog.pg_attribute a
    WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped AND pg_catalog.col_description(a.attrelid, a.attnum) IS NOT NULL
    ORDER BY a.attnum"
        ),
    )
    .await?;
    Ok(t.objects().iter().map(|r| format!("COMMENT ON COLUMN {target}.{} IS {};", pg_quote_ident(&str_of(r, "name")), str_of(r, "comment"))).collect())
}

async fn index_statements(c: &Client, oid: i64, attached_only: bool) -> R<Vec<String>> {
    let t = pg_read(
        c,
        &format!(
            "SELECT pg_catalog.pg_get_indexdef(i.indexrelid) AS def
    FROM pg_catalog.pg_index i
    JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid
    WHERE i.indrelid = {oid}
      AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint con
                      WHERE con.conindid = i.indexrelid AND con.conrelid = i.indrelid AND con.contype IN ('p', 'u', 'x'))
      {}
    ORDER BY ic.relname",
            if attached_only { "AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_inherits ih WHERE ih.inhrelid = i.indexrelid)" } else { "" }
        ),
    )
    .await?;
    Ok(t.objects().iter().map(|r| format!("{};", str_of(r, "def"))).collect())
}

fn column_line(c: &Obj) -> String {
    let ty = str_of(c, "type");
    let expr = c.get("expr").and_then(Value::as_str);
    let serial = match (c.get("owns_sequence") == Some(&json!(true)), expr) {
        (true, Some(e)) if crate::ascii_prefix::starts_with_ignore_ascii_case(e, "nextval(") => match ty.as_str() {
            "integer" => Some("serial"),
            "bigint" => Some("bigserial"),
            "smallint" => Some("smallserial"),
            _ => None,
        },
        _ => None,
    };
    let mut line = format!("{} {}", pg_quote_ident(&str_of(c, "name")), serial.unwrap_or(&ty));
    if c.get("not_null") == Some(&json!(true)) {
        line += " NOT NULL";
    }
    let ident = str_of(c, "identity");
    let gen = str_of(c, "generated");
    if ident == "a" {
        line += " GENERATED ALWAYS AS IDENTITY";
    } else if ident == "d" {
        line += " GENERATED BY DEFAULT AS IDENTITY";
    } else if !gen.is_empty() && expr.is_some() {
        line += &format!(" GENERATED ALWAYS AS ({}) {}", expr.unwrap(), if gen == "v" { "VIRTUAL" } else { "STORED" });
    } else if let (Some(e), None) = (expr, serial) {
        line += &format!(" DEFAULT {e}");
    }
    line
}

fn text_array(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
}

async fn table_sql(c: &Client, version: i64, schema: &str, name: &str) -> R<Option<String>> {
    let partitions = version >= 100000;
    let rel = pg_read(
        c,
        &format!(
            "SELECT c.oid, c.relkind AS kind, c.relpersistence AS persistence, c.reloptions AS options,
           {} AS is_partition,
           {} AS bound,
           {} AS partition_key,
           pg_catalog.quote_literal(pg_catalog.obj_description(c.oid, 'pg_class')) AS comment
    FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = {} AND c.relname = {} AND c.relkind IN ('r', 'p', 'f')",
            if partitions { "c.relispartition" } else { "false" },
            if partitions { "pg_catalog.pg_get_expr(c.relpartbound, c.oid)" } else { "NULL::text" },
            if partitions { "CASE WHEN c.relkind = 'p' THEN pg_catalog.pg_get_partkeydef(c.oid) END" } else { "NULL::text" },
            pg_literal(schema),
            pg_literal(name)
        ),
    )
    .await?;
    let Some(rel) = rel.objects().into_iter().next() else { return Ok(None) };
    let oid = rel.get("oid").and_then(Value::as_i64).unwrap_or(0);
    let target = qualified(schema, name);
    let identity = if version >= 100000 { "a.attidentity" } else { "''" };
    let generated = if version >= 120000 { "a.attgenerated" } else { "''" };
    let top = top_level_constraint(version);
    let parents = pg_read(
        c,
        &format!(
            "SELECT pn.nspname AS schema, pc.relname AS name
      FROM pg_catalog.pg_inherits ih
      JOIN pg_catalog.pg_class pc ON pc.oid = ih.inhparent
      JOIN pg_catalog.pg_namespace pn ON pn.oid = pc.relnamespace
      WHERE ih.inhrelid = {oid} ORDER BY ih.inhseqno"
        ),
    )
    .await?
    .objects();
    let columns = pg_read(
        c,
        &format!(
            "SELECT a.attname AS name, pg_catalog.format_type(a.atttypid, a.atttypmod) AS type, a.attnotnull AS not_null,
             pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS expr, {identity} AS identity, {generated} AS generated,
             a.attislocal AS local,
             EXISTS (SELECT 1 FROM pg_catalog.pg_depend dep JOIN pg_catalog.pg_class s ON s.oid = dep.objid AND s.relkind = 'S'
                     WHERE dep.classid = 'pg_catalog.pg_class'::regclass AND dep.refclassid = 'pg_catalog.pg_class'::regclass
                       AND dep.refobjid = a.attrelid AND dep.refobjsubid = a.attnum AND dep.deptype = 'a') AS owns_sequence
      FROM pg_catalog.pg_attribute a
      LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
      WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped
      ORDER BY a.attnum"
        ),
    )
    .await?
    .objects();
    let constraints = pg_read(
        c,
        &format!(
            "SELECT con.conname AS name, con.contype AS type, con.conislocal AS local, pg_catalog.pg_get_constraintdef(con.oid, true) AS def
      FROM pg_catalog.pg_constraint con
      WHERE con.conrelid = {oid} AND con.contype IN ('p', 'u', 'f', 'c', 'x') {top}
      ORDER BY con.conname"
        ),
    )
    .await?
    .objects();
    let order = "pufcx";
    let mut local: Vec<&Obj> = constraints.iter().filter(|c| c.get("local") == Some(&json!(true))).collect();
    local.sort_by_key(|c| order.find(str_of(c, "type").as_str()).unwrap_or(usize::MAX));
    let constraint_line = |c: &Obj| format!("CONSTRAINT {} {}", pg_quote_ident(&str_of(c, "name")), str_of(c, "def"));

    let mut out: Vec<String> = Vec::new();
    let is_partition = rel.get("is_partition") == Some(&json!(true));
    if is_partition && !parents.is_empty() {
        let parent = qualified(&str_of(&parents[0], "schema"), &str_of(&parents[0], "name"));
        out.push(format!("CREATE TABLE {target} PARTITION OF {parent}\n  {};", str_of(&rel, "bound")));
        for c in &local {
            out.push(format!("ALTER TABLE {target} ADD {};", constraint_line(c)));
        }
    } else {
        let mut lines: Vec<String> = Vec::new();
        for c in &columns {
            if c.get("local") == Some(&json!(false)) {
                continue;
            }
            lines.push(column_line(c));
        }
        for c in &local {
            lines.push(constraint_line(c));
        }
        let unlogged = if str_of(&rel, "persistence") == "u" { "UNLOGGED " } else { "" };
        let foreign = if str_of(&rel, "kind") == "f" { "FOREIGN " } else { "" };
        let body = lines.iter().map(|l| format!("  {l}")).collect::<Vec<_>>().join(",\n");
        let mut statement = format!("CREATE {unlogged}{foreign}TABLE {target} (\n{body}\n)");
        if !parents.is_empty() {
            statement += &format!("\nINHERITS ({})", parents.iter().map(|p| qualified(&str_of(p, "schema"), &str_of(p, "name"))).collect::<Vec<_>>().join(", "));
        }
        if let Some(key) = rel.get("partition_key").and_then(Value::as_str).filter(|k| !k.is_empty()) {
            statement += &format!("\nPARTITION BY {key}");
        }
        let options = text_array(rel.get("options"));
        if !options.is_empty() {
            statement += &format!("\nWITH ({})", options.join(", "));
        }
        if str_of(&rel, "kind") == "f" {
            statement += &foreign_table_clause(c, oid).await?;
        }
        out.push(format!("{statement};"));
    }
    out.extend(index_statements(c, oid, is_partition).await?);
    if let Some(comment) = rel.get("comment").and_then(Value::as_str).filter(|c| !c.is_empty()) {
        out.push(format!("COMMENT ON {} {target} IS {comment};", if str_of(&rel, "kind") == "f" { "FOREIGN TABLE" } else { "TABLE" }));
    }
    out.extend(column_comments(c, oid, &target).await?);
    Ok(Some(out.join("\n")))
}

async fn foreign_table_clause(c: &Client, oid: i64) -> R<String> {
    let t = pg_read(
        c,
        &format!(
            "SELECT s.srvname AS server, ft.ftoptions AS options
    FROM pg_catalog.pg_foreign_table ft JOIN pg_catalog.pg_foreign_server s ON s.oid = ft.ftserver
    WHERE ft.ftrelid = {oid}"
        ),
    )
    .await?;
    let Some(row) = t.objects().into_iter().next() else { return Ok(String::new()) };
    let mut clause = format!("\nSERVER {}", pg_quote_ident(&str_of(&row, "server")));
    let options = text_array(row.get("options"));
    if !options.is_empty() {
        let mut pairs = Vec::new();
        for o in options {
            let eq = o.find('=').unwrap_or(0);
            let lit = pg_read(c, &format!("SELECT pg_catalog.quote_literal({}::text) AS v", pg_literal(&o[eq + 1..]))).await?;
            pairs.push(format!("{} {}", pg_quote_ident(&o[..eq]), lit.rows[0][0].as_str().unwrap_or("")));
        }
        clause += &format!("\nOPTIONS ({})", pairs.join(", "));
    }
    Ok(clause)
}

async fn view_sql(c: &Client, schema: &str, name: &str, kind: &str) -> R<Option<String>> {
    let rel = pg_read(
        c,
        &format!(
            "SELECT c.oid, pg_catalog.pg_get_viewdef(c.oid, true) AS def, c.reloptions AS options,
           pg_catalog.quote_literal(pg_catalog.obj_description(c.oid, 'pg_class')) AS comment
    FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = {} AND c.relname = {} AND c.relkind = {}",
            pg_literal(schema),
            pg_literal(name),
            pg_literal(if kind == "view" { "v" } else { "m" })
        ),
    )
    .await?;
    let Some(rel) = rel.objects().into_iter().next() else { return Ok(None) };
    let oid = rel.get("oid").and_then(Value::as_i64).unwrap_or(0);
    let target = qualified(schema, name);
    let def = str_of(&rel, "def");
    let body = def.trim().trim_end_matches(';');
    let options = text_array(rel.get("options"));
    let with = if options.is_empty() { String::new() } else { format!(" WITH ({})", options.join(", ")) };
    let mut out = vec![if kind == "view" { format!("CREATE OR REPLACE VIEW {target}{with} AS\n{body};") } else { format!("CREATE MATERIALIZED VIEW {target}{with} AS\n{body};") }];
    if kind == "matview" {
        out.extend(index_statements(c, oid, false).await?);
    }
    if let Some(comment) = rel.get("comment").and_then(Value::as_str).filter(|c| !c.is_empty()) {
        out.push(format!("COMMENT ON {} {target} IS {comment};", if kind == "view" { "VIEW" } else { "MATERIALIZED VIEW" }));
    }
    out.extend(column_comments(c, oid, &target).await?);
    Ok(Some(out.join("\n")))
}

async fn routine_sql(c: &Client, version: i64, schema: &str, name: &str, kind: &str, args: Option<&str>) -> R<Option<String>> {
    let kind_filter = if version >= 110000 { format!("AND p.prokind = '{}'", if kind == "procedure" { "p" } else { "f" }) } else { String::new() };
    let rows = pg_read(
        c,
        &format!(
            "SELECT p.oid, pg_catalog.pg_get_function_identity_arguments(p.oid) AS args,
           pg_catalog.quote_literal(pg_catalog.obj_description(p.oid, 'pg_proc')) AS comment
    FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
    WHERE n.nspname = {} AND p.proname = {} {kind_filter}
    ORDER BY 2",
            pg_literal(schema),
            pg_literal(name)
        ),
    )
    .await?
    .objects();
    let routine = match args {
        None => rows.first(),
        Some(a) => rows.iter().find(|r| r.get("args").and_then(Value::as_str) == Some(a)),
    };
    let Some(routine) = routine else { return Ok(None) };
    let oid = routine.get("oid").and_then(Value::as_i64).unwrap_or(0);
    let def = pg_read(c, &format!("SELECT pg_catalog.pg_get_functiondef({oid}) AS def")).await?;
    let mut out = vec![format!("{};", def.rows.first().and_then(|r| r[0].as_str()).unwrap_or("").trim_end())];
    if let Some(comment) = routine.get("comment").and_then(Value::as_str).filter(|c| !c.is_empty()) {
        out.push(format!("COMMENT ON {} {}({}) IS {comment};", if kind == "procedure" { "PROCEDURE" } else { "FUNCTION" }, qualified(schema, name), str_of(routine, "args")));
    }
    Ok(Some(out.join("\n")))
}

async fn trigger_sql(c: &Client, schema: &str, name: &str, table: Option<&str>) -> R<Option<String>> {
    let table_filter = table.map(|t| format!("AND c.relname = {}", pg_literal(t))).unwrap_or_default();
    let t = pg_read(
        c,
        &format!(
            "SELECT pg_catalog.pg_get_triggerdef(t.oid, true) AS def, c.relname AS table,
           pg_catalog.quote_literal(pg_catalog.obj_description(t.oid, 'pg_trigger')) AS comment
    FROM pg_catalog.pg_trigger t
    JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = {} AND t.tgname = {} AND NOT t.tgisinternal {table_filter}
    ORDER BY c.relname LIMIT 1",
            pg_literal(schema),
            pg_literal(name)
        ),
    )
    .await?;
    let Some(row) = t.objects().into_iter().next() else { return Ok(None) };
    let mut out = vec![format!("{};", str_of(&row, "def"))];
    if let Some(comment) = row.get("comment").and_then(Value::as_str).filter(|c| !c.is_empty()) {
        out.push(format!("COMMENT ON TRIGGER {} ON {} IS {comment};", pg_quote_ident(name), qualified(schema, &str_of(&row, "table"))));
    }
    Ok(Some(out.join("\n")))
}

async fn sequence_sql(c: &Client, version: i64, schema: &str, name: &str) -> R<Option<String>> {
    let rel = pg_read(
        c,
        &format!(
            "SELECT c.oid, pg_catalog.quote_literal(pg_catalog.obj_description(c.oid, 'pg_class')) AS comment
    FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = {} AND c.relname = {} AND c.relkind = 'S'",
            pg_literal(schema),
            pg_literal(name)
        ),
    )
    .await?;
    let Some(rel) = rel.objects().into_iter().next() else { return Ok(None) };
    let oid = rel.get("oid").and_then(Value::as_i64).unwrap_or(0);
    let target = qualified(schema, name);
    let seq = if version >= 100000 {
        pg_read(
            c,
            &format!(
                "SELECT pg_catalog.format_type(seqtypid, NULL) AS type, seqstart AS start, seqincrement AS increment,
               seqmin AS min, seqmax AS max, seqcache AS cache, seqcycle AS cycle
        FROM pg_catalog.pg_sequence WHERE seqrelid = {oid}"
            ),
        )
        .await?
    } else {
        pg_read(c, &format!("SELECT NULL::text AS type, start_value AS start, increment_by AS increment, min_value AS min, max_value AS max, cache_value AS cache, is_cycled AS cycle FROM {target}")).await?
    };
    let Some(s) = seq.objects().into_iter().next() else { return Ok(None) };
    let text = |k: &str| s.get(k).map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    if let Some(ty) = s.get("type").and_then(Value::as_str).filter(|t| !t.is_empty()) {
        lines.push(format!("AS {ty}"));
    }
    lines.push(format!("INCREMENT BY {}", text("increment")));
    lines.push(format!("MINVALUE {}", text("min")));
    lines.push(format!("MAXVALUE {}", text("max")));
    lines.push(format!("START WITH {}", text("start")));
    lines.push(format!("CACHE {}", text("cache")));
    if s.get("cycle") == Some(&json!(true)) {
        lines.push("CYCLE".into());
    }
    let mut out = vec![format!("CREATE SEQUENCE {target}\n{};", lines.iter().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n"))];
    if let Some(comment) = rel.get("comment").and_then(Value::as_str).filter(|c| !c.is_empty()) {
        out.push(format!("COMMENT ON SEQUENCE {target} IS {comment};"));
    }
    Ok(Some(out.join("\n")))
}

pub(crate) struct ObjectRef<'a> {
    pub schema: &'a str,
    pub name: &'a str,
    pub kind: &'a str,
    pub args: Option<&'a str>,
    pub table: Option<&'a str>,
}

pub(crate) async fn object_sql(c: &Client, version: i64, o: &ObjectRef<'_>) -> R<Option<String>> {
    match o.kind {
        "table" => table_sql(c, version, o.schema, o.name).await,
        "view" | "matview" => view_sql(c, o.schema, o.name, o.kind).await,
        "function" | "procedure" => routine_sql(c, version, o.schema, o.name, o.kind, o.args).await,
        "trigger" => trigger_sql(c, o.schema, o.name, o.table).await,
        "sequence" => sequence_sql(c, version, o.schema, o.name).await,
        _ => Ok(None),
    }
}
