//! Reading a result set from either engine as JSON values the way the pinned server's drivers hand them over
//! (postgres.js with raw date/time text, mysql2 with `dateStrings`, `bigNumberStrings`, `jsonStrings`).
//!
//! PostgreSQL: every value is read as the text the server prints (simple protocol) and converted by its type: `bool`,
//! `int2/int4/oid/float4/float8` become numbers, `int8`/`numeric`/dates/everything else stay text, `json`/`jsonb` are
//! parsed, `bytea` is a Node Buffer's JSON, arrays are parsed with their NULLs kept.
//! MySQL: integers up to 32 bits and floats are numbers; BIGINT and DECIMAL are text; BIT is a number; binary string
//! types are `{ $binary, size }`; date/time values are text.
use mysql_async::{consts::ColumnFlags, consts::ColumnType, prelude::Queryable, Column, Value as MyValue};
use serde_json::{json, Map, Value};
use tokio_postgres::types::{Kind, Type};

/// Binary values are sent up to this many bytes; the grid shows a size and a preview.
pub(crate) const BINARY_PREVIEW_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct Col {
    pub name: String,
    /// The type as a result column is named (`bigint`, `character varying`, `varchar`, `int unsigned`…).
    pub type_name: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Table {
    pub cols: Vec<Col>,
    pub rows: Vec<Vec<Value>>,
}

impl Table {
    /// Rows as objects keyed by the query's own aliases.
    pub(crate) fn objects(&self) -> Vec<Map<String, Value>> {
        self.rows
            .iter()
            .map(|row| self.cols.iter().zip(row).map(|(c, v)| (c.name.clone(), v.clone())).collect())
            .collect()
    }
}

fn number_from_f64(f: f64) -> Value {
    if !f.is_finite() {
        return Value::Null;
    }
    if f.fract() == 0.0 && f.abs() < 9.0e15 {
        return json!(f as i64);
    }
    serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null)
}

/// A Node `Buffer` as JSON, which is what postgres.js hands over for `bytea`.
fn buffer_json(bytes: &[u8]) -> Value {
    json!({"type": "Buffer", "data": bytes})
}

/// A binary value as the grid receives it.
pub(crate) fn binary_value(bytes: &[u8]) -> Value {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let truncated = bytes.len() > BINARY_PREVIEW_BYTES;
    let shown = if truncated { &bytes[..BINARY_PREVIEW_BYTES] } else { bytes };
    let mut v = json!({"$binary": STANDARD.encode(shown), "size": bytes.len()});
    if truncated {
        v["truncated"] = json!(true);
    }
    v
}

pub(crate) fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    let hex = text.strip_prefix("\\x")?;
    if hex.len() % 2 != 0 {
        return None;
    }
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect()
}

// ------------------------------------------------------------------------------------------------ PostgreSQL

/// An array as PostgreSQL prints it — `{1,NULL,"a b"}`, nested, and `[0:1]={…}` when its bounds are not the default.
fn parse_pg_array(text: &str, delimiter: char, element: &dyn Fn(&str) -> Value) -> Option<Value> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = if text.starts_with('[') { chars.iter().position(|c| *c == '=')? + 1 } else { 0 };
    fn list(chars: &[char], i: &mut usize, delimiter: char, element: &dyn Fn(&str) -> Value) -> Option<Value> {
        if chars.get(*i) != Some(&'{') {
            return None;
        }
        *i += 1;
        let mut items = Vec::new();
        if chars.get(*i) == Some(&'}') {
            *i += 1;
            return Some(Value::Array(items));
        }
        loop {
            match chars.get(*i)? {
                '{' => items.push(list(chars, i, delimiter, element)?),
                '"' => {
                    let mut value = String::new();
                    *i += 1;
                    while *chars.get(*i)? != '"' {
                        if chars[*i] == '\\' {
                            *i += 1;
                        }
                        value.push(*chars.get(*i)?);
                        *i += 1;
                    }
                    *i += 1;
                    items.push(element(&value));
                }
                _ => {
                    let start = *i;
                    while *i < chars.len() && chars[*i] != delimiter && chars[*i] != '}' {
                        *i += 1;
                    }
                    let raw: String = chars[start..*i].iter().collect();
                    items.push(if raw.eq_ignore_ascii_case("null") { Value::Null } else { element(&raw) });
                }
            }
            match chars.get(*i)? {
                c if *c == delimiter => *i += 1,
                '}' => {
                    *i += 1;
                    return Some(Value::Array(items));
                }
                _ => return None,
            }
        }
    }
    let v = list(&chars, &mut i, delimiter, element)?;
    (i == chars.len()).then_some(v)
}

/// A value as the Query tab and the grid receive it (`toJsonValue`): `bytea` is a `$binary` preview, not a Node `Buffer`.
pub(crate) fn pg_scalar_grid(ty: &Type, text: &str) -> Value {
    if ty.oid() == 17 {
        if let Some(bytes) = hex_bytes(text) {
            return binary_value(&bytes);
        }
    }
    pg_scalar(ty, text)
}

/// One non-NULL value of a PostgreSQL column, from the text the server printed.
pub(crate) fn pg_scalar(ty: &Type, text: &str) -> Value {
    match ty.oid() {
        16 => Value::Bool(text == "t"),
        17 => hex_bytes(text).map(|b| buffer_json(&b)).unwrap_or_else(|| Value::String(text.into())),
        21 | 23 | 26 => text.parse::<i64>().map(|n| json!(n)).unwrap_or_else(|_| Value::String(text.into())),
        700 | 701 => number_from_f64(match text {
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            t => t.parse().unwrap_or(f64::NAN),
        }),
        114 | 3802 => serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.into())),
        _ => match ty.kind() {
            Kind::Array(inner) => {
                let delimiter = if ty.oid() == 1020 { ';' } else { ',' };
                parse_pg_array(text, delimiter, &|t| pg_scalar(inner, t)).unwrap_or_else(|| Value::String(text.into()))
            }
            _ => Value::String(text.into()),
        },
    }
}

/// The name `format_type` prints for the types a result column is most often of.
pub(crate) fn pg_type_name(ty: &Type) -> String {
    let named = match ty.oid() {
        16 => "boolean",
        17 => "bytea",
        18 => "\"char\"",
        19 => "name",
        20 => "bigint",
        21 => "smallint",
        23 => "integer",
        25 => "text",
        26 => "oid",
        114 => "json",
        142 => "xml",
        650 => "cidr",
        700 => "real",
        701 => "double precision",
        790 => "money",
        829 => "macaddr",
        869 => "inet",
        1042 => "character",
        1043 => "character varying",
        1082 => "date",
        1083 => "time without time zone",
        1114 => "timestamp without time zone",
        1184 => "timestamp with time zone",
        1186 => "interval",
        1266 => "time with time zone",
        1560 => "bit",
        1562 => "bit varying",
        1700 => "numeric",
        2950 => "uuid",
        3802 => "jsonb",
        1000 => "boolean[]",
        1005 => "smallint[]",
        1007 => "integer[]",
        1016 => "bigint[]",
        1009 => "text[]",
        1015 => "character varying[]",
        1021 => "real[]",
        1022 => "double precision[]",
        1231 => "numeric[]",
        199 => "json[]",
        3807 => "jsonb[]",
        2951 => "uuid[]",
        1182 => "date[]",
        1115 => "timestamp without time zone[]",
        1185 => "timestamp with time zone[]",
        _ => return ty.name().to_string(),
    };
    named.to_string()
}

/// Runs one statement on the simple protocol and converts every value by its column's type.
/// The statement is prepared first only to learn the column types, so the same errors come back either way.
pub(crate) async fn pg_read(client: &tokio_postgres::Client, sql: &str) -> Result<Table, tokio_postgres::Error> {
    pg_read_with(client, sql, pg_scalar).await
}

pub(super) async fn pg_read_with(client: &tokio_postgres::Client, sql: &str, decode: fn(&Type, &str) -> Value) -> Result<Table, tokio_postgres::Error> {
    use tokio_postgres::SimpleQueryMessage;
    let statement = client.prepare(sql).await?;
    let types: Vec<Type> = statement.columns().iter().map(|c| c.type_().clone()).collect();
    let cols = statement.columns().iter().map(|c| Col { name: c.name().to_string(), type_name: pg_type_name(c.type_()) }).collect();
    let mut rows = Vec::new();
    for message in client.simple_query(sql).await? {
        if let SimpleQueryMessage::Row(row) = message {
            rows.push(types.iter().enumerate().map(|(i, ty)| row.get(i).map(|t| decode(ty, t)).unwrap_or(Value::Null)).collect());
        }
    }
    Ok(Table { cols, rows })
}

/// A PostgreSQL string literal that reads the same whatever `standard_conforming_strings` says.
pub(crate) fn pg_literal(text: &str) -> String {
    if text.contains('\\') {
        format!("E'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
    } else {
        format!("'{}'", text.replace('\'', "''"))
    }
}

/// An identifier written the way postgres.js writes `sql("schema.table")`: quoted, with every dot starting a new part.
pub(crate) fn pg_ident_path(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\"").replace('.', "\".\""))
}

pub(crate) fn pg_quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

// ------------------------------------------------------------------------------------------------------ MySQL

/// mysql2 prints a fraction only when the server sent one: a whole second has none, whatever the column's precision.
fn fmt_micros(micros: u32, decimals: u8) -> String {
    if decimals == 0 || micros == 0 {
        return String::new();
    }
    let full = format!("{micros:06}");
    format!(".{}", &full[..(decimals as usize).min(6)])
}

fn shortest_f32(f: f32) -> Value {
    format!("{f}").parse::<f64>().map(number_from_f64).unwrap_or(Value::Null)
}

fn text_of(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub(crate) fn is_binary_string(c: &Column) -> bool {
    c.character_set() == 63
}

/// One value of a MySQL column as the pinned driver gives it, after `toJsonValue`.
pub(crate) fn my_value(v: MyValue, c: &Column) -> Value {
    use ColumnType::*;
    let ty = c.column_type();
    match v {
        MyValue::NULL => Value::Null,
        MyValue::Int(n) => {
            if ty == MYSQL_TYPE_LONGLONG {
                Value::String(n.to_string())
            } else {
                json!(n)
            }
        }
        MyValue::UInt(n) => {
            if ty == MYSQL_TYPE_LONGLONG {
                Value::String(n.to_string())
            } else {
                json!(n)
            }
        }
        MyValue::Float(f) => shortest_f32(f),
        MyValue::Double(f) => number_from_f64(f),
        MyValue::Date(y, mo, d, h, mi, s, us) => {
            if ty == MYSQL_TYPE_DATE || ty == MYSQL_TYPE_NEWDATE {
                Value::String(format!("{y:04}-{mo:02}-{d:02}"))
            } else {
                Value::String(format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}{}", fmt_micros(us, c.decimals())))
            }
        }
        MyValue::Time(neg, days, h, mi, s, us) => {
            let hours = days * 24 + h as u32;
            Value::String(format!("{}{hours:02}:{mi:02}:{s:02}{}", if neg { "-" } else { "" }, fmt_micros(us, c.decimals())))
        }
        MyValue::Bytes(bytes) => match ty {
            MYSQL_TYPE_BIT => {
                let n = bytes.iter().fold(0u64, |acc, b| (acc << 8) | *b as u64);
                if n <= 9_007_199_254_740_991 { json!(n) } else { Value::String(n.to_string()) }
            }
            MYSQL_TYPE_JSON | MYSQL_TYPE_NEWDECIMAL | MYSQL_TYPE_DECIMAL => Value::String(text_of(&bytes)),
            // The text protocol sends every value as text; the type says what it was.
            MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_INT24 | MYSQL_TYPE_YEAR => {
                text_of(&bytes).parse::<i64>().map(|n| json!(n)).unwrap_or_else(|_| Value::String(text_of(&bytes)))
            }
            MYSQL_TYPE_LONGLONG => Value::String(text_of(&bytes)),
            MYSQL_TYPE_FLOAT => text_of(&bytes).parse::<f32>().map(shortest_f32).unwrap_or(Value::Null),
            MYSQL_TYPE_DOUBLE => text_of(&bytes).parse::<f64>().map(number_from_f64).unwrap_or(Value::Null),
            // dateStrings: the server's own text, a binary character set notwithstanding.
            MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE | MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 | MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 | MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => {
                Value::String(text_of(&bytes))
            }
            MYSQL_TYPE_GEOMETRY => binary_value(&bytes),
            _ if is_binary_string(c) => binary_value(&bytes),
            _ => Value::String(text_of(&bytes)),
        },
    }
}

/// A result column's type as the server would print it, from the protocol's type code and flags.
pub(crate) fn my_type_name(c: &Column) -> String {
    use ColumnType::*;
    let flags = c.flags();
    let ty = c.column_type();
    let binary = is_binary_string(c);
    if flags.contains(ColumnFlags::ENUM_FLAG) {
        return "enum".into();
    }
    if flags.contains(ColumnFlags::SET_FLAG) {
        return "set".into();
    }
    let base = match ty {
        MYSQL_TYPE_TINY_BLOB => if binary { "tinyblob" } else { "tinytext" },
        MYSQL_TYPE_MEDIUM_BLOB => if binary { "mediumblob" } else { "mediumtext" },
        MYSQL_TYPE_LONG_BLOB => if binary { "longblob" } else { "longtext" },
        MYSQL_TYPE_BLOB => if binary { "blob" } else { "text" },
        MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING => if binary { "varbinary" } else { "varchar" },
        MYSQL_TYPE_STRING => if binary { "binary" } else { "char" },
        MYSQL_TYPE_TINY if c.column_length() == 1 => return "tinyint(1)".into(),
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => "decimal",
        MYSQL_TYPE_TINY => "tinyint",
        MYSQL_TYPE_SHORT => "smallint",
        MYSQL_TYPE_LONG => "int",
        MYSQL_TYPE_FLOAT => "float",
        MYSQL_TYPE_DOUBLE => "double",
        MYSQL_TYPE_NULL => "null",
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => "timestamp",
        MYSQL_TYPE_LONGLONG => "bigint",
        MYSQL_TYPE_INT24 => "mediumint",
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => "date",
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => "time",
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => "datetime",
        MYSQL_TYPE_YEAR => "year",
        MYSQL_TYPE_BIT => "bit",
        MYSQL_TYPE_JSON => "json",
        MYSQL_TYPE_GEOMETRY => "geometry",
        other => return format!("type {}", other as u8),
    };
    let numeric = matches!(ty, MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL | MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE | MYSQL_TYPE_LONGLONG | MYSQL_TYPE_INT24);
    if numeric && flags.contains(ColumnFlags::UNSIGNED_FLAG) {
        format!("{base} unsigned")
    } else {
        base.to_string()
    }
}

/// Runs one statement and converts every value. With parameters it is prepared (binary protocol); without, it is
/// sent as a plain query, which every server accepts (`SHOW CREATE TRIGGER` cannot always be prepared).
pub(crate) async fn my_read(conn: &mut mysql_async::Conn, sql: &str, params: Vec<MyValue>) -> Result<Table, mysql_async::Error> {
    let (cols, raw): (std::sync::Arc<[Column]>, Vec<mysql_async::Row>) = if params.is_empty() {
        let mut result = conn.query_iter(sql).await?;
        let cols = result.columns().unwrap_or_else(|| std::sync::Arc::from(Vec::new()));
        let rows = result.collect::<mysql_async::Row>().await?;
        (cols, rows)
    } else {
        let mut result = conn.exec_iter(sql, mysql_async::Params::Positional(params)).await?;
        let cols = result.columns().unwrap_or_else(|| std::sync::Arc::from(Vec::new()));
        let rows = result.collect::<mysql_async::Row>().await?;
        (cols, rows)
    };
    let rows = raw
        .into_iter()
        .map(|row| row.unwrap().into_iter().enumerate().map(|(i, v)| my_value(v, &cols[i])).collect())
        .collect();
    Ok(Table { cols: cols.iter().map(|c| Col { name: c.name_str().into_owned(), type_name: my_type_name(c) }).collect(), rows })
}

pub(crate) fn my_quote_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// `schema.table`, or just the table when no database is named.
pub(crate) fn my_qualify(table: &str, schema: Option<&str>) -> String {
    match schema {
        Some(s) if !s.is_empty() => format!("{}.{}", my_quote_ident(s), my_quote_ident(table)),
        _ => my_quote_ident(table),
    }
}

/// A string written out for MySQL, which reads a backslash in a literal as an escape.
pub(crate) fn my_string_literal(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arr(text: &str, ty: &Type) -> Value {
        pg_scalar(ty, text)
    }

    #[test]
    fn postgres_scalars_follow_the_drivers_types() {
        assert_eq!(pg_scalar(&Type::BOOL, "t"), json!(true));
        assert_eq!(pg_scalar(&Type::INT8, "9007199254740993"), json!("9007199254740993"));
        assert_eq!(pg_scalar(&Type::INT4, "-7"), json!(-7));
        assert_eq!(pg_scalar(&Type::FLOAT8, "1e-07"), json!(1e-7));
        assert_eq!(pg_scalar(&Type::FLOAT8, "NaN"), Value::Null);
        assert_eq!(pg_scalar(&Type::NUMERIC, "12.50"), json!("12.50"));
        assert_eq!(pg_scalar(&Type::JSONB, "{\"k\": [1, 2]}"), json!({"k": [1, 2]}));
        assert_eq!(pg_scalar(&Type::BYTEA, "\\xff00ab"), json!({"type": "Buffer", "data": [255, 0, 171]}));
        assert_eq!(pg_scalar(&Type::TIMESTAMPTZ, "2020-01-02 03:04:05.678+00"), json!("2020-01-02 03:04:05.678+00"));
    }

    #[test]
    fn postgres_arrays_keep_nulls_and_quoted_text() {
        assert_eq!(arr("{math,poetry}", &Type::TEXT_ARRAY), json!(["math", "poetry"]));
        assert_eq!(arr("{a,NULL,\"NULL\",\"b c\",\"q\\\"x\"}", &Type::TEXT_ARRAY), json!(["a", null, "NULL", "b c", "q\"x"]));
        assert_eq!(arr("{{1,2},{3,NULL}}", &Type::INT4_ARRAY), json!([[1, 2], [3, null]]));
        assert_eq!(arr("{}", &Type::INT4_ARRAY), json!([]));
        assert_eq!(arr("[0:1]={5,6}", &Type::INT4_ARRAY), json!([5, 6]));
        assert_eq!(arr("{t,f,NULL}", &Type::BOOL_ARRAY), json!([true, false, null]));
    }

    #[test]
    fn identifiers_are_written_like_postgresjs() {
        assert_eq!(pg_ident_path("public.books"), "\"public\".\"books\"");
        assert_eq!(pg_ident_path("books\"; select 1; --"), "\"books\"\"; select 1; --\"");
        assert_eq!(pg_quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(pg_literal("a'b"), "'a''b'");
        assert_eq!(pg_literal("a\\b"), "E'a\\\\b'");
        assert_eq!(my_qualify("t", Some("d")), "`d`.`t`");
        assert_eq!(my_qualify("t", None), "`t`");
    }

    #[test]
    fn binary_values_are_previewed() {
        assert_eq!(binary_value(&[255, 0, 171]), json!({"$binary": "/wCr", "size": 3}));
        let big = vec![0u8; BINARY_PREVIEW_BYTES + 1];
        assert_eq!(binary_value(&big)["truncated"], json!(true));
    }

    #[test]
    fn floats_print_the_shortest_text() {
        assert_eq!(shortest_f32(1.1), json!(1.1));
        assert_eq!(number_from_f64(4.25), json!(4.25));
        assert_eq!(number_from_f64(3.0), json!(3));
        assert_eq!(number_from_f64(f64::INFINITY), Value::Null);
    }
}
