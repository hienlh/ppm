//! The data grid's request and the SQL built from it (the pinned `grid-query-builder.ts`, `db-grid.ts`, the PostgreSQL and
//! MySQL dialects and `db-column-kind.ts`). Every value is bound; the only text that reaches a statement is a column's
//! quoted name — after it matched a column the table really has — and the SQL of a `rawSql` condition the user typed on
//! purpose. The display form binds values as literals instead of placeholders, from the same code.
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

pub(crate) const GRID_MAX_LIMIT: i64 = 10_000;
pub(crate) const GRID_DEFAULT_LIMIT: i64 = 100;
pub(crate) const FILTER_MAX_IN_VALUES: usize = 5_000;
pub(crate) const FILTER_MAX_RAW_SQL: usize = 4_000;
pub(crate) const GRID_VALUES_LIMIT: usize = 100;
pub(crate) const GRID_VALUES_MAX_SEARCH: usize = 1_000;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A request the grid sent that cannot be turned into SQL (HTTP 400).
#[derive(Debug)]
pub(crate) struct GridRequestError(pub String);
type R<T> = Result<T, GridRequestError>;
fn fail<T>(message: impl Into<String>) -> R<T> {
    Err(GridRequestError(message.into()))
}

/// How JavaScript prints a number.
pub(crate) fn js_number(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    js_f64(n.as_f64().unwrap_or(f64::NAN))
}
pub(crate) fn js_f64(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if f == 0.0 {
        return "0".into();
    }
    let a = f.abs();
    if a >= 1e21 || a < 1e-6 {
        let s = format!("{f:e}");
        let (mantissa, exp) = s.split_once('e').unwrap();
        let exp: i32 = exp.parse().unwrap();
        return format!("{mantissa}e{}{}", if exp < 0 { "-" } else { "+" }, exp.abs());
    }
    format!("{f}")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Op {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    Contains,
    NotContains,
    StartsWith,
    NotStartsWith,
    EndsWith,
    NotEndsWith,
    IsNull,
    NotNull,
    IsEmpty,
    NotEmpty,
    In,
    DateRange,
    IsTrue,
    IsFalse,
    RawSql,
}

fn op_of(name: &str) -> Option<Op> {
    use Op::*;
    Some(match name {
        "eq" => Eq,
        "ne" => Ne,
        "gt" => Gt,
        "ge" => Ge,
        "lt" => Lt,
        "le" => Le,
        "contains" => Contains,
        "notContains" => NotContains,
        "startsWith" => StartsWith,
        "notStartsWith" => NotStartsWith,
        "endsWith" => EndsWith,
        "notEndsWith" => NotEndsWith,
        "isNull" => IsNull,
        "notNull" => NotNull,
        "isEmpty" => IsEmpty,
        "notEmpty" => NotEmpty,
        "in" => In,
        "dateRange" => DateRange,
        "isTrue" => IsTrue,
        "isFalse" => IsFalse,
        "rawSql" => RawSql,
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub(crate) struct Cond {
    pub op: Op,
    pub value: Value,
    pub values: Vec<Value>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub offset: Option<String>,
    pub sql: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Group {
    pub column: String,
    pub any_of: Vec<Vec<Cond>>,
}

#[derive(Clone, Debug)]
pub(crate) struct Sort {
    pub column: String,
    pub desc: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Scope {
    pub table: String,
    pub schema: Option<String>,
    pub filters: Vec<Group>,
    pub any_column: Vec<Group>,
}

#[derive(Clone, Debug)]
pub(crate) struct PageRequest {
    pub scope: Scope,
    pub sort: Vec<Sort>,
    pub offset: i64,
    pub limit: i64,
    pub exact: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ValuesRequest {
    pub scope: Scope,
    pub column: String,
    pub search: String,
}

fn is_scalar(v: &Value) -> bool {
    matches!(v, Value::Null | Value::String(_) | Value::Number(_) | Value::Bool(_))
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn wall_clock() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}( \d{2}:\d{2}(:\d{2}(\.\d{1,6})?)?)?$").unwrap())
}
fn utc_offset() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^(Z|[+-]\d{2}:\d{2})$").unwrap())
}

/// `stripSqlNoise` of the pinned `sql-statement-guard.ts`: comments dropped, every literal replaced by a space.
pub(crate) fn strip_sql_noise(sql: &str) -> String {
    let s: Vec<char> = sql.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        let next = s.get(i + 1).copied();
        if c == '-' && next == Some('-') {
            i = s[i..].iter().position(|&x| x == '\n').map_or(s.len(), |p| p + i);
        } else if c == '/' && next == Some('*') {
            let mut j = i + 2;
            let mut end = None;
            while j + 1 < s.len() {
                if s[j] == '*' && s[j + 1] == '/' {
                    end = Some(j);
                    break;
                }
                j += 1;
            }
            i = end.map_or(s.len(), |e| e + 2);
            out.push(' ');
        } else if matches!(c, '\'' | '"' | '`' | '[') {
            let closer = if c == '[' { ']' } else { c };
            i += 1;
            while i < s.len() {
                if s[i] == closer {
                    if s.get(i + 1) == Some(&closer) && closer != ']' {
                        i += 2;
                    } else {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            i += 1;
            out.push(' ');
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

impl Cond {
    /// The condition as the pinned parser returns it: only the fields its operator reads (the audit log's params).
    fn to_json(&self) -> Value {
        let name = [
            (Op::Eq, "eq"), (Op::Ne, "ne"), (Op::Gt, "gt"), (Op::Ge, "ge"), (Op::Lt, "lt"), (Op::Le, "le"), (Op::Contains, "contains"),
            (Op::NotContains, "notContains"), (Op::StartsWith, "startsWith"), (Op::NotStartsWith, "notStartsWith"), (Op::EndsWith, "endsWith"),
            (Op::NotEndsWith, "notEndsWith"), (Op::IsNull, "isNull"), (Op::NotNull, "notNull"), (Op::IsEmpty, "isEmpty"), (Op::NotEmpty, "notEmpty"),
            (Op::In, "in"), (Op::DateRange, "dateRange"), (Op::IsTrue, "isTrue"), (Op::IsFalse, "isFalse"), (Op::RawSql, "rawSql"),
        ]
        .iter()
        .find(|(o, _)| *o == self.op)
        .map(|(_, n)| *n)
        .unwrap_or("");
        let mut m = serde_json::Map::new();
        m.insert("op".into(), json!(name));
        match self.op {
            Op::Eq | Op::Ne | Op::Gt | Op::Ge | Op::Lt | Op::Le | Op::Contains | Op::NotContains | Op::StartsWith | Op::NotStartsWith | Op::EndsWith | Op::NotEndsWith => {
                m.insert("value".into(), self.value.clone());
            }
            Op::In => {
                m.insert("values".into(), Value::Array(self.values.clone()));
            }
            Op::DateRange => {
                for (k, v) in [("from", &self.from), ("to", &self.to), ("offset", &self.offset)] {
                    if let Some(v) = v {
                        m.insert(k.into(), json!(v));
                    }
                }
            }
            Op::RawSql => {
                m.insert("sql".into(), json!(self.sql));
            }
            _ => {}
        }
        Value::Object(m)
    }
}

impl Group {
    pub(crate) fn to_json(&self) -> Value {
        json!({"column": self.column, "anyOf": self.any_of.iter().map(|g| g.iter().map(Cond::to_json).collect::<Vec<_>>()).collect::<Vec<_>>()})
    }
}

fn parse_condition(raw: &Value, column: &str) -> R<Cond> {
    let op = raw.as_object().and_then(|o| o.get("op")).and_then(Value::as_str).and_then(op_of);
    let Some(op) = op else {
        return fail(format!("Unknown filter operator on column \"{column}\""));
    };
    let name = raw["op"].as_str().unwrap_or("");
    let mut c = Cond { op, value: Value::Null, values: vec![], from: None, to: None, offset: None, sql: None };
    match op {
        Op::Eq | Op::Ne | Op::Gt | Op::Ge | Op::Lt | Op::Le => {
            match raw.get("value") {
                Some(v) if is_scalar(v) => c.value = v.clone(),
                _ => return fail(format!("Filter \"{name}\" on \"{column}\" needs a value")),
            }
        }
        Op::Contains | Op::NotContains | Op::StartsWith | Op::NotStartsWith | Op::EndsWith | Op::NotEndsWith => match raw.get("value") {
            Some(Value::String(s)) => c.value = Value::String(s.clone()),
            Some(Value::Number(n)) => c.value = Value::String(js_number(n)),
            _ => return fail(format!("Filter \"{name}\" on \"{column}\" needs text")),
        },
        Op::In => {
            let values = raw.get("values").and_then(Value::as_array).filter(|v| !v.is_empty());
            let Some(values) = values else {
                return fail(format!("Filter \"in\" on \"{column}\" needs at least one value"));
            };
            if values.len() > FILTER_MAX_IN_VALUES {
                return fail(format!("Filter \"in\" on \"{column}\" has more than {FILTER_MAX_IN_VALUES} values"));
            }
            if !values.iter().all(is_scalar) {
                return fail(format!("Filter \"in\" on \"{column}\" has a value that is not text, a number or a boolean"));
            }
            c.values = values.clone();
        }
        Op::DateRange => {
            let (from, to, offset) = (raw.get("from"), raw.get("to"), raw.get("offset"));
            if from.is_none() && to.is_none() {
                return fail(format!("Filter \"dateRange\" on \"{column}\" needs a start or an end"));
            }
            for (name, v) in [("from", from), ("to", to)] {
                if let Some(v) = v {
                    if !v.as_str().is_some_and(|s| wall_clock().is_match(s)) {
                        return fail(format!("Filter \"dateRange\" on \"{column}\": {name} must look like 2024-02-15 or 2024-02-15 10:00:00"));
                    }
                }
            }
            if let Some(o) = offset {
                if !o.as_str().is_some_and(|s| utc_offset().is_match(s)) {
                    return fail(format!("Filter \"dateRange\" on \"{column}\": offset must look like +07:00"));
                }
            }
            c.from = from.and_then(Value::as_str).map(str::to_string);
            c.to = to.and_then(Value::as_str).map(str::to_string);
            c.offset = offset.and_then(Value::as_str).map(str::to_string);
        }
        Op::RawSql => {
            let sql = raw.get("sql").and_then(Value::as_str).filter(|s| !super::sqlsplit::js_trim(s).is_empty());
            let Some(sql) = sql else {
                return fail(format!("SQL condition on \"{column}\" is empty"));
            };
            if utf16_len(sql) > FILTER_MAX_RAW_SQL {
                return fail(format!("SQL condition on \"{column}\" is longer than {FILTER_MAX_RAW_SQL} characters"));
            }
            // The condition lands inside one SELECT; a `;` would try to start a second statement.
            if strip_sql_noise(sql).contains(';') {
                return fail(format!("SQL condition on \"{column}\" may not contain \";\""));
            }
            c.sql = Some(sql.to_string());
        }
        _ => {}
    }
    Ok(c)
}

fn parse_group(raw: &Value) -> R<Group> {
    let column = raw.as_object().and_then(|o| o.get("column")).and_then(Value::as_str).filter(|c| !c.is_empty());
    let Some(column) = column else {
        return fail("Every filter needs a column");
    };
    let any_of = raw.get("anyOf").and_then(Value::as_array).filter(|a| !a.is_empty());
    let Some(any_of) = any_of else {
        return fail(format!("Filter on \"{column}\" has no conditions"));
    };
    let mut groups = Vec::new();
    for group in any_of {
        let Some(list) = group.as_array().filter(|g| !g.is_empty()) else {
            return fail(format!("Filter on \"{column}\" has an empty condition group"));
        };
        groups.push(list.iter().map(|c| parse_condition(c, column)).collect::<R<Vec<_>>>()?);
    }
    Ok(Group { column: column.to_string(), any_of: groups })
}

fn parse_sort(raw: &Value) -> R<Sort> {
    let column = raw.as_object().and_then(|o| o.get("column")).and_then(Value::as_str).filter(|c| !c.is_empty());
    let Some(column) = column else {
        return fail("Every sort needs a column");
    };
    let dir = raw.get("dir").and_then(Value::as_str).map(str::to_uppercase).unwrap_or_else(|| "ASC".into());
    match dir.as_str() {
        "ASC" => Ok(Sort { column: column.to_string(), desc: false }),
        "DESC" => Ok(Sort { column: column.to_string(), desc: true }),
        _ => fail("Sort direction must be ASC or DESC"),
    }
}

/// Every condition of these groups that is SQL the user wrote.
pub(crate) fn raw_sql_conditions(groups: &[Group]) -> Vec<String> {
    groups.iter().flat_map(|g| g.any_of.iter().flatten()).filter(|c| c.op == Op::RawSql).map(|c| c.sql.clone().unwrap_or_default()).collect()
}

fn parse_scope(body: &Value, default_schema: Option<&str>) -> R<Scope> {
    let Some(object) = body.as_object() else {
        return fail("Request body must be an object");
    };
    let table = match object.get("table") {
        Some(Value::String(t)) if !t.is_empty() => t.clone(),
        _ => return fail("table is required"),
    };
    match object.get("schema") {
        None | Some(Value::Null) | Some(Value::String(_)) => {}
        _ => return fail("schema must be text"),
    }
    for (key, label) in [("filters", "filters must be a list"), ("anyColumn", "anyColumn must be a list")] {
        if object.get(key).is_some_and(|v| !v.is_array()) {
            return fail(label);
        }
    }
    let any_column = object.get("anyColumn").and_then(Value::as_array).map(|a| a.iter().map(parse_group).collect::<R<Vec<_>>>()).transpose()?.unwrap_or_default();
    // `$$` names one column; across all of them it means nothing.
    if !raw_sql_conditions(&any_column).is_empty() {
        return fail("An SQL condition only works in one column's own filter");
    }
    let schema = match object.get("schema").and_then(Value::as_str) {
        Some(s) if !s.is_empty() => Some(s.to_string()),
        _ => default_schema.map(str::to_string),
    };
    let filters = object.get("filters").and_then(Value::as_array).map(|a| a.iter().map(parse_group).collect::<R<Vec<_>>>()).transpose()?.unwrap_or_default();
    Ok(Scope { table, schema, filters, any_column })
}

/// An integer within range, `fallback` when absent.
fn int_in_range(raw: Option<&Value>, name: &str, fallback: i64, min: i64, max: i64) -> R<i64> {
    match raw {
        None | Some(Value::Null) => Ok(fallback),
        Some(Value::Number(n)) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.fract() != 0.0 || !f.is_finite() {
                return fail(format!("{name} must be an integer"));
            }
            if f < min as f64 || f > max as f64 {
                return fail(format!("{name} must be between {min} and {max}"));
            }
            Ok(f as i64)
        }
        Some(_) => fail(format!("{name} must be an integer")),
    }
}

fn parse_sorts(body: &Value) -> R<Vec<Sort>> {
    match body.get("sort") {
        None => Ok(vec![]),
        Some(Value::Array(a)) => a.iter().map(parse_sort).collect(),
        Some(_) => fail("sort must be a list"),
    }
}

/// `parseGridRequest` (`exact` is read by `parseGridCountRequest`).
pub(crate) fn parse_page(body: &Value, default_schema: Option<&str>, counting: bool) -> R<PageRequest> {
    let scope = parse_scope(body, default_schema)?;
    let sort = parse_sorts(body)?;
    let offset = int_in_range(body.get("offset"), "offset", 0, 0, MAX_SAFE_INTEGER as i64)?;
    let limit = int_in_range(body.get("limit"), "limit", GRID_DEFAULT_LIMIT, 1, GRID_MAX_LIMIT)?;
    let mut exact = false;
    if counting {
        match body.get("exact") {
            None => {}
            Some(Value::Bool(b)) => exact = *b,
            Some(_) => return fail("exact must be true or false"),
        }
    }
    Ok(PageRequest { scope, sort, offset, limit, exact })
}

pub(crate) const GRID_EXPORT_MAX_COLUMNS: usize = 4_096;

#[derive(Clone, Debug)]
pub(crate) struct ExportRequest {
    pub scope: Scope,
    pub sort: Vec<Sort>,
    pub columns: Vec<String>,
    pub format: String,
}

/// `parseGridExportRequest`; the format is checked against `is_format`, which the export module owns.
pub(crate) fn parse_export(body: &Value, default_schema: Option<&str>, is_format: impl Fn(&str) -> bool) -> R<ExportRequest> {
    let scope = parse_scope(body, default_schema)?;
    if body.get("sort").is_some_and(|v| !v.is_array()) {
        return fail("sort must be a list");
    }
    let format = match body.get("format") {
        Some(Value::String(f)) if is_format(f) => f.clone(),
        _ => return fail("format is not one Export writes"),
    };
    let listed = match body.get("columns") {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => return fail("columns must list at least one column"),
    };
    if listed.len() > GRID_EXPORT_MAX_COLUMNS {
        return fail(format!("columns may list at most {GRID_EXPORT_MAX_COLUMNS} columns"));
    }
    let mut columns = Vec::new();
    for c in listed {
        match c {
            Value::String(name) if !name.is_empty() => columns.push(name.clone()),
            _ => return fail("Every column must be a name"),
        }
    }
    if columns.iter().collect::<std::collections::HashSet<_>>().len() != columns.len() {
        return fail("A column is listed twice");
    }
    Ok(ExportRequest { scope, sort: parse_sorts(body)?, columns, format })
}

pub(crate) fn parse_values(body: &Value, default_schema: Option<&str>) -> R<ValuesRequest> {
    let scope = parse_scope(body, default_schema)?;
    let column = match body.get("column") {
        Some(Value::String(c)) if !c.is_empty() => c.clone(),
        _ => return fail("column is required"),
    };
    let search = match body.get("search") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return fail("search must be text"),
    };
    if utf16_len(&search) > GRID_VALUES_MAX_SEARCH {
        return fail(format!("search may hold at most {GRID_VALUES_MAX_SEARCH} characters"));
    }
    Ok(ValuesRequest { scope, column, search })
}

// ---- column kinds ----------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Text,
    Number,
    Boolean,
    Date,
    Datetime,
    Datetimetz,
    Time,
    Binary,
    Json,
    Other,
}

pub(crate) fn classify_postgres(ty: &str) -> Kind {
    let t = ty.to_lowercase();
    if t.ends_with("[]") {
        return Kind::Other;
    }
    static TEXT: OnceLock<Regex> = OnceLock::new();
    static NUM: OnceLock<Regex> = OnceLock::new();
    static TZ: OnceLock<Regex> = OnceLock::new();
    let text = TEXT.get_or_init(|| Regex::new(r"^(character varying|varchar|character|char|bpchar|text|name|citext)(?-u:\b)").unwrap());
    let num = NUM.get_or_init(|| Regex::new(r"^(smallint|integer|bigint|int[248]?|numeric|decimal|real|double precision|float[48]?|money|oid|smallserial|serial|bigserial)(?-u:\b)").unwrap());
    let tz = TZ.get_or_init(|| Regex::new(r"^timestamp(\(\d+\))? with time zone$").unwrap());
    if text.is_match(&t) {
        Kind::Text
    } else if num.is_match(&t) {
        Kind::Number
    } else if t == "boolean" || t == "bool" {
        Kind::Boolean
    } else if t == "date" {
        Kind::Date
    } else if tz.is_match(&t) || t == "timestamptz" {
        Kind::Datetimetz
    } else if t.starts_with("timestamp") {
        Kind::Datetime
    } else if t.starts_with("time") {
        Kind::Time
    } else if t == "bytea" {
        Kind::Binary
    } else if t == "json" || t == "jsonb" {
        Kind::Json
    } else {
        Kind::Other
    }
}

/// `classifySqliteType`: SQLite itself only has affinities, but the declared name says more about what a column holds.
pub(crate) fn classify_sqlite(ty: &str) -> Kind {
    let t = ty.to_uppercase();
    if t.contains("BOOL") {
        Kind::Boolean
    } else if t == "DATE" {
        Kind::Date
    } else if t.contains("DATETIME") || t.contains("TIMESTAMP") {
        Kind::Datetime
    } else if t == "TIME" {
        Kind::Time
    } else if t.contains("JSON") {
        Kind::Json
    } else if t.contains("INT") {
        Kind::Number
    } else if t.contains("CHAR") || t.contains("CLOB") || t.contains("TEXT") {
        Kind::Text
    } else if t.is_empty() {
        Kind::Other
    } else if t.contains("BLOB") {
        Kind::Binary
    } else if ["REAL", "FLOA", "DOUB", "NUM", "DEC"].iter().any(|k| t.contains(k)) {
        Kind::Number
    } else {
        Kind::Other
    }
}

pub(crate) fn classify_mysql(ty: &str) -> Kind {
    let t = super::sqlsplit::js_trim(&ty.to_lowercase()).to_string();
    static BOOL: OnceLock<Regex> = OnceLock::new();
    static NUM: OnceLock<Regex> = OnceLock::new();
    static TEXT: OnceLock<Regex> = OnceLock::new();
    static DT: OnceLock<Regex> = OnceLock::new();
    static TIME: OnceLock<Regex> = OnceLock::new();
    static BIN: OnceLock<Regex> = OnceLock::new();
    let b = BOOL.get_or_init(|| Regex::new(r"^(tinyint\(1\)|bool|boolean|bit\(1\))(\s|$)").unwrap());
    let n = NUM.get_or_init(|| Regex::new(r"^(tinyint|smallint|mediumint|int|integer|bigint|decimal|numeric|dec|fixed|float|double|real|bit|year)(?-u:\b)").unwrap());
    let x = TEXT.get_or_init(|| Regex::new(r"^(char|varchar|tinytext|text|mediumtext|longtext|enum|set|national)(?-u:\b)").unwrap());
    let d = DT.get_or_init(|| Regex::new(r"^(datetime|timestamp)(?-u:\b)").unwrap());
    let tm = TIME.get_or_init(|| Regex::new(r"^time(?-u:\b)").unwrap());
    let bn = BIN.get_or_init(|| Regex::new(r"^(binary|varbinary|tinyblob|blob|mediumblob|longblob)(?-u:\b)").unwrap());
    if b.is_match(&t) {
        Kind::Boolean
    } else if n.is_match(&t) {
        Kind::Number
    } else if x.is_match(&t) {
        Kind::Text
    } else if t == "date" {
        Kind::Date
    } else if d.is_match(&t) {
        Kind::Datetime
    } else if tm.is_match(&t) {
        Kind::Time
    } else if bn.is_match(&t) {
        Kind::Binary
    } else if t == "json" {
        Kind::Json
    } else {
        Kind::Other
    }
}

#[derive(Clone, Debug)]
pub(crate) struct GridColumn {
    pub name: String,
    pub ty: String,
    pub kind: Kind,
}

// ---- SQL -------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Dialect {
    pub postgres: bool,
    /// SQLite: double-quoted names, no schema, `LIKE` for case-insensitive, booleans as 1 and 0.
    pub sqlite: bool,
}

fn escape_like(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn like_pattern(text: &str, shape: &str) -> String {
    let e = escape_like(text);
    match shape {
        "startsWith" => format!("{e}%"),
        "endsWith" => format!("%{e}"),
        _ => format!("%{e}%"),
    }
}

impl Dialect {
    pub(crate) fn quote_ident(&self, name: &str) -> String {
        if self.postgres || self.sqlite {
            format!("\"{}\"", name.replace('"', "\"\""))
        } else {
            format!("`{}`", name.replace('`', "``"))
        }
    }
    pub(crate) fn qualify(&self, table: &str, schema: Option<&str>) -> String {
        if self.sqlite {
            self.quote_ident(table)
        } else if self.postgres {
            format!("{}.{}", self.quote_ident(schema.filter(|s| !s.is_empty()).unwrap_or("public")), self.quote_ident(table))
        } else {
            match schema.filter(|s| !s.is_empty()) {
                Some(s) => format!("{}.{}", self.quote_ident(s), self.quote_ident(table)),
                None => self.quote_ident(table),
            }
        }
    }
    fn as_text(&self, col_sql: &str, col: &GridColumn) -> String {
        if self.sqlite {
            // SQLite converts any value to text for LIKE and TRIM on its own.
            col_sql.to_string()
        } else if self.postgres {
            if col.kind == Kind::Text { col_sql.to_string() } else { format!("CAST({col_sql} AS TEXT)") }
        } else if col.kind == Kind::Text {
            col_sql.to_string()
        } else {
            format!("CAST({col_sql} AS CHAR)")
        }
    }
    fn like_insensitive(&self, col_sql: &str, pattern: &str, col: &GridColumn) -> String {
        if self.sqlite {
            // LIKE ignores case for ASCII letters only, as the pinned bun:sqlite does without ICU.
            format!("{col_sql} LIKE {pattern} ESCAPE '\\'")
        } else if self.postgres {
            format!("{} ILIKE {pattern} ESCAPE E'\\\\'", self.as_text(col_sql, col))
        } else {
            format!("{} LIKE {pattern} ESCAPE CHAR(92)", self.as_text(col_sql, col))
        }
    }
    fn is_true(&self, c: &str) -> String {
        if self.sqlite { format!("{c} = 1") } else if self.postgres { format!("{c} = TRUE") } else { format!("{c} <> 0") }
    }
    fn is_false(&self, c: &str) -> String {
        if self.sqlite { format!("{c} = 0") } else if self.postgres { format!("{c} = FALSE") } else { format!("{c} = 0") }
    }
    /// The left side of a date range: SQLite keeps dates as text in several shapes, so it puts them in one sortable form
    /// (strftime, not datetime(), which drops the milliseconds).
    fn date_operand(&self, c: &str) -> String {
        if self.sqlite { format!("strftime('%Y-%m-%d %H:%M:%f', {c})") } else { c.to_string() }
    }
    fn date_bound(&self, wall: &str, offset: Option<&str>, col: &GridColumn) -> String {
        if self.postgres && col.kind == Kind::Datetimetz {
            if let Some(o) = offset {
                return format!("{wall}{o}");
            }
        }
        wall.to_string()
    }
    pub(crate) fn limit_offset(&self, limit: &str, offset: &str) -> String {
        format!("LIMIT {limit} OFFSET {offset}")
    }
    /// A value as SQL text for a person to read (`literal` of each dialect).
    pub(crate) fn literal(&self, v: &Value) -> String {
        match v {
            Value::Null => "NULL".into(),
            Value::Bool(b) => if self.sqlite { if *b { "1" } else { "0" } } else if *b { "TRUE" } else { "FALSE" }.into(),
            Value::Number(n) => {
                let s = js_number(n);
                match n.as_f64() {
                    Some(f) if !f.is_finite() => format!("'{s}'"),
                    _ => s,
                }
            }
            Value::String(s) => {
                if self.postgres || self.sqlite {
                    format!("'{}'", s.replace('\'', "''"))
                } else {
                    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
                }
            }
            other => format!("'{}'", other.to_string().replace('\'', "''")),
        }
    }
}

/// Where a built statement's values go: `$n` / `?` and a list, a literal, or a literal chosen by the parameter's type.
pub(crate) trait Bind {
    fn bind(&mut self, v: &Value) -> String;
}

pub(crate) struct Params {
    pub d: Dialect,
    pub values: Vec<Value>,
}
impl Bind for Params {
    fn bind(&mut self, v: &Value) -> String {
        self.values.push(v.clone());
        if self.d.postgres { format!("${}", self.values.len()) } else { "?".into() }
    }
}

pub(crate) struct Literals(pub Dialect);
impl Bind for Literals {
    fn bind(&mut self, v: &Value) -> String {
        self.0.literal(v)
    }
}

fn render_condition(d: Dialect, col: &GridColumn, cond: &Cond, bind: &mut dyn Bind) -> String {
    let c = d.quote_ident(&col.name);
    let text = || cond.value.as_str().map(str::to_string).unwrap_or_else(|| if cond.value.is_null() { String::new() } else { cond.value.to_string() });
    let like = |shape: &str, bind: &mut dyn Bind| d.like_insensitive(&c, &bind.bind(&Value::String(like_pattern(&text(), shape))), col);
    match cond.op {
        Op::Eq => if cond.value.is_null() { format!("{c} IS NULL") } else { format!("{c} = {}", bind.bind(&cond.value)) },
        Op::Ne => if cond.value.is_null() { format!("{c} IS NOT NULL") } else { format!("{c} <> {}", bind.bind(&cond.value)) },
        Op::Gt => format!("{c} > {}", bind.bind(&cond.value)),
        Op::Ge => format!("{c} >= {}", bind.bind(&cond.value)),
        Op::Lt => format!("{c} < {}", bind.bind(&cond.value)),
        Op::Le => format!("{c} <= {}", bind.bind(&cond.value)),
        Op::Contains => like("contains", bind),
        Op::NotContains => format!("NOT ({})", like("contains", bind)),
        Op::StartsWith => like("startsWith", bind),
        Op::NotStartsWith => format!("NOT ({})", like("startsWith", bind)),
        Op::EndsWith => like("endsWith", bind),
        Op::NotEndsWith => format!("NOT ({})", like("endsWith", bind)),
        Op::IsNull => format!("{c} IS NULL"),
        Op::NotNull => format!("{c} IS NOT NULL"),
        Op::IsEmpty => format!("({c} IS NULL OR TRIM({}) = '')", d.as_text(&c, col)),
        Op::NotEmpty => format!("({c} IS NOT NULL AND TRIM({}) <> '')", d.as_text(&c, col)),
        Op::IsTrue => d.is_true(&c),
        Op::IsFalse => d.is_false(&c),
        Op::In => {
            let present: Vec<&Value> = cond.values.iter().filter(|v| !v.is_null()).collect();
            let mut parts = Vec::new();
            if !present.is_empty() {
                let binds: Vec<String> = present.iter().map(|v| bind.bind(v)).collect();
                parts.push(format!("{c} IN ({})", binds.join(", ")));
            }
            if present.len() < cond.values.len() {
                parts.push(format!("{c} IS NULL"));
            }
            if parts.len() == 1 { parts.remove(0) } else { format!("({})", parts.join(" OR ")) }
        }
        Op::DateRange => {
            let operand = d.date_operand(&c);
            let mut parts = Vec::new();
            if let Some(from) = &cond.from {
                parts.push(format!("{operand} >= {}", bind.bind(&Value::String(d.date_bound(from, cond.offset.as_deref(), col)))));
            }
            if let Some(to) = &cond.to {
                parts.push(format!("{operand} < {}", bind.bind(&Value::String(d.date_bound(to, cond.offset.as_deref(), col)))));
            }
            if parts.len() == 1 { parts.remove(0) } else { format!("({})", parts.join(" AND ")) }
        }
        // Newlines keep a trailing `--` comment from swallowing the closing parenthesis.
        Op::RawSql => format!("(\n{}\n)", cond.sql.clone().unwrap_or_default().replace("$$", &c)),
    }
}

fn render_group(d: Dialect, col: &GridColumn, group: &Group, bind: &mut dyn Bind) -> String {
    let ors: Vec<String> = group
        .any_of
        .iter()
        .map(|ands| {
            let mut parts: Vec<String> = ands.iter().map(|c| render_condition(d, col, c, bind)).collect();
            if parts.len() == 1 { parts.remove(0) } else { format!("({})", parts.join(" AND ")) }
        })
        .collect();
    if ors.len() == 1 { ors.into_iter().next().unwrap() } else { format!("({})", ors.join(" OR ")) }
}

fn find<'a>(columns: &'a [GridColumn], name: &str) -> R<&'a GridColumn> {
    columns.iter().find(|c| c.name == name).map_or_else(|| fail(format!("Unknown column \"{name}\"")), Ok)
}

fn render_where(d: Dialect, columns: &[GridColumn], scope: &Scope, bind: &mut dyn Bind) -> R<String> {
    let mut parts = Vec::new();
    for g in &scope.filters {
        parts.push(render_group(d, find(columns, &g.column)?, g, bind));
    }
    if !scope.any_column.is_empty() {
        let mut ors = Vec::new();
        for g in &scope.any_column {
            ors.push(render_group(d, find(columns, &g.column)?, g, bind));
        }
        parts.push(if ors.len() == 1 { ors.remove(0) } else { format!("({})", ors.join("\nOR ")) });
    }
    Ok(if parts.is_empty() { String::new() } else { format!("WHERE {}", parts.join("\nAND ")) })
}

fn render_order_by(d: Dialect, columns: &[GridColumn], sort: &[Sort]) -> R<String> {
    let mut seen = std::collections::HashSet::new();
    let mut parts = Vec::new();
    for s in sort {
        let col = find(columns, &s.column)?;
        if !seen.insert(col.name.clone()) {
            continue;
        }
        parts.push(format!("{} {}", d.quote_ident(&col.name), if s.desc { "DESC" } else { "ASC" }));
    }
    Ok(if parts.is_empty() { String::new() } else { format!("ORDER BY {}", parts.join(", ")) })
}

fn assemble(parts: &[String]) -> String {
    parts.iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join("\n")
}

pub(crate) struct Built {
    pub sql: String,
    pub display_sql: String,
    /// Rebuilds the statement over another binder (the same calls, in the same order).
    pub rebuild: Box<dyn Fn(&mut dyn Bind) -> R<String> + Send + Sync>,
    pub params: Vec<Value>,
}

/// The page SELECT. `fetch_limit` is one more than the page, to learn whether another exists.
pub(crate) fn build_select(d: Dialect, columns: &[GridColumn], req: &PageRequest, fetch_limit: i64, rowid: Option<&str>) -> R<Built> {
    if columns.is_empty() {
        return fail(format!("Table \"{}\" has no columns", req.scope.table));
    }
    // A SQLite table without a primary key is addressed by its rowid, selected last: filters and sort cannot name it.
    let select = format!("SELECT {}", columns.iter().map(|c| c.name.as_str()).chain(rowid).map(|n| d.quote_ident(n)).collect::<Vec<_>>().join(", "));
    let from = format!("FROM {}", d.qualify(&req.scope.table, req.scope.schema.as_deref()));
    let order = render_order_by(d, columns, &req.sort)?;
    let (cols, scope, offset) = (columns.to_vec(), req.scope.clone(), req.offset);
    let (s2, f2, o2) = (select.clone(), from.clone(), order.clone());
    let rebuild = move |bind: &mut dyn Bind| -> R<String> {
        let wh = render_where(d, &cols, &scope, bind)?;
        let limit = bind.bind(&json!(fetch_limit));
        let off = bind.bind(&json!(offset));
        Ok(assemble(&[s2.clone(), f2.clone(), wh, o2.clone(), d.limit_offset(&limit, &off)]))
    };
    let mut p = Params { d, values: vec![] };
    let sql = rebuild(&mut p)?;
    let display_where = render_where(d, columns, &req.scope, &mut Literals(d))?;
    Ok(Built { sql, display_sql: assemble(&[select, from, display_where, order]), rebuild: Box::new(rebuild), params: p.values })
}

/// What Export reads: the grid's SELECT without its paging, of the columns it shows in its order.
pub(crate) fn build_export_select(d: Dialect, columns: &[GridColumn], req: &ExportRequest) -> R<(Built, Vec<GridColumn>)> {
    let chosen: Vec<GridColumn> = req.columns.iter().map(|name| find(columns, name).cloned()).collect::<R<_>>()?;
    let select = format!("SELECT {}", chosen.iter().map(|c| d.quote_ident(&c.name)).collect::<Vec<_>>().join(", "));
    let from = format!("FROM {}", d.qualify(&req.scope.table, req.scope.schema.as_deref()));
    let (cols, scope) = (columns.to_vec(), req.scope.clone());
    let order = render_order_by(d, columns, &req.sort)?;
    let (s2, f2, o2) = (select.clone(), from.clone(), order.clone());
    let rebuild = move |bind: &mut dyn Bind| -> R<String> {
        let wh = render_where(d, &cols, &scope, bind)?;
        Ok(assemble(&[s2.clone(), f2.clone(), wh, o2.clone()]))
    };
    let mut p = Params { d, values: vec![] };
    let sql = rebuild(&mut p)?;
    let display_where = render_where(d, columns, &req.scope, &mut Literals(d))?;
    Ok((Built { sql, display_sql: assemble(&[select, from, display_where, order]), rebuild: Box::new(rebuild), params: p.values }, chosen))
}

/// COUNT(*) over the same filters: sort and paging do not change a count.
pub(crate) fn build_count(d: Dialect, columns: &[GridColumn], req: &PageRequest) -> R<Built> {
    let from = format!("FROM {}", d.qualify(&req.scope.table, req.scope.schema.as_deref()));
    let (cols, scope) = (columns.to_vec(), req.scope.clone());
    let f2 = from.clone();
    let rebuild = move |bind: &mut dyn Bind| -> R<String> {
        let wh = render_where(d, &cols, &scope, bind)?;
        Ok(assemble(&["SELECT COUNT(*) AS count".to_string(), f2.clone(), wh]))
    };
    let mut p = Params { d, values: vec![] };
    let sql = rebuild(&mut p)?;
    Ok(Built { sql: sql.clone(), display_sql: sql, rebuild: Box::new(rebuild), params: p.values })
}

/// The distinct values of one column under the request's filters, sorted, for "Choose value".
pub(crate) fn build_distinct_values(d: Dialect, columns: &[GridColumn], req: &ValuesRequest, fetch_limit: i64) -> R<Built> {
    let column = d.quote_ident(&find(columns, &req.column)?.name);
    let mut scope = req.scope.clone();
    if !req.search.is_empty() {
        let search = Cond { op: Op::Contains, value: Value::String(req.search.clone()), values: vec![], from: None, to: None, offset: None, sql: None };
        scope.filters.push(Group { column: req.column.clone(), any_of: vec![vec![search]] });
    }
    let head = format!("SELECT DISTINCT {column}");
    let from = format!("FROM {}", d.qualify(&req.scope.table, req.scope.schema.as_deref()));
    let order = format!("ORDER BY {column}");
    let (cols, sc) = (columns.to_vec(), scope.clone());
    let (h2, f2, o2) = (head.clone(), from.clone(), order.clone());
    let rebuild = move |bind: &mut dyn Bind| -> R<String> {
        let wh = render_where(d, &cols, &sc, bind)?;
        // Built in reading order, so the paging placeholders come after the filters'.
        let limit = bind.bind(&json!(fetch_limit));
        let off = bind.bind(&json!(0));
        Ok(assemble(&[h2.clone(), f2.clone(), wh, o2.clone(), d.limit_offset(&limit, &off)]))
    };
    let mut p = Params { d, values: vec![] };
    let sql = rebuild(&mut p)?;
    let display_where = render_where(d, columns, &scope, &mut Literals(d))?;
    Ok(Built { sql, display_sql: assemble(&[head, from, display_where, order]), rebuild: Box::new(rebuild), params: p.values })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols() -> Vec<GridColumn> {
        vec![
            GridColumn { name: "id".into(), ty: "bigint".into(), kind: Kind::Number },
            GridColumn { name: "title".into(), ty: "text".into(), kind: Kind::Text },
            GridColumn { name: "published".into(), ty: "timestamp with time zone".into(), kind: Kind::Datetimetz },
        ]
    }

    #[test]
    fn javascript_number_text() {
        assert_eq!(js_f64(1e21), "1e+21");
        assert_eq!(js_f64(1e-7), "1e-7");
        assert_eq!(js_f64(1.5), "1.5");
        assert_eq!(js_f64(-0.0), "0");
        assert_eq!(js_f64(100.0), "100");
    }

    #[test]
    fn a_page_is_built_with_placeholders_and_a_display_form() {
        let body = json!({"table": "books", "limit": 2, "offset": 2, "sort": [{"column": "id", "dir": "desc"}],
            "filters": [{"column": "title", "anyOf": [[{"op": "contains", "value": "a_b"}], [{"op": "isNull"}]]}]});
        let req = parse_page(&body, Some("public"), false).unwrap();
        let built = build_select(Dialect { postgres: true, sqlite: false }, &cols(), &req, 3, None).unwrap();
        assert_eq!(built.sql, "SELECT \"id\", \"title\", \"published\"\nFROM \"public\".\"books\"\nWHERE (\"title\" ILIKE $1 ESCAPE E'\\\\' OR \"title\" IS NULL)\nORDER BY \"id\" DESC\nLIMIT $2 OFFSET $3");
        assert_eq!(built.params, vec![json!("%a\\_b%"), json!(3), json!(2)]);
        assert!(built.display_sql.contains("ILIKE '%a\\_b%'"));
        let my = build_select(Dialect { postgres: false, sqlite: false }, &cols(), &req, 3, None).unwrap();
        assert!(my.sql.contains("`title` LIKE ? ESCAPE CHAR(92)") && my.sql.ends_with("LIMIT ? OFFSET ?"));
    }

    #[test]
    fn bad_requests_say_why() {
        let e = |b: Value| parse_page(&b, None, false).unwrap_err().0;
        assert_eq!(e(json!({"table": ""})), "table is required");
        assert_eq!(e(json!({"table": "t", "limit": 1000000})), "limit must be between 1 and 10000");
        assert_eq!(e(json!({"table": "t", "filters": [{"column": "a", "anyOf": [[{"op": "nope"}]]}]})), "Unknown filter operator on column \"a\"");
        assert_eq!(e(json!({"table": "t", "filters": [{"column": "a", "anyOf": [[{"op": "rawSql", "sql": "1; 2"}]]}]})), "SQL condition on \"a\" may not contain \";\"");
        assert_eq!(e(json!({"table": "t", "anyColumn": [{"column": "*", "anyOf": [[{"op": "rawSql", "sql": "$$ > 1"}]]}]})), "An SQL condition only works in one column's own filter");
    }

    #[test]
    fn column_kinds() {
        assert_eq!(classify_postgres("timestamp(3) with time zone"), Kind::Datetimetz);
        assert_eq!(classify_postgres("integer[]"), Kind::Other);
        assert_eq!(classify_mysql("tinyint(1)"), Kind::Boolean);
        assert_eq!(classify_mysql("int unsigned"), Kind::Number);
    }
}
