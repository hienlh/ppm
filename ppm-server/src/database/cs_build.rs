//! A changeset turned into the statements that apply it, for PostgreSQL or MySQL (the pinned `changeset.ts` and the two dialects'
//! write half). Statements come out in DBGate's order — the ticked cascade deletes, then inserts, updates, deletes — each with
//! its parameters and a written-out copy for the Save dialog and the audit log. An UPDATE or DELETE addresses its row by key and
//! must hit exactly one row.
use super::{
    grid::{js_number, Dialect, GridColumn, Kind},
    ovalue::{OMap, OValue},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Number, Value};
use std::collections::{HashMap, HashSet};

pub(crate) const CHANGESET_MAX_OPERATIONS: usize = 10_000;
const CASCADE_KEYS_PER_STATEMENT: usize = 500;
const MAX_CASCADE_PATHS: usize = 200;
const MAX_CASCADE_DEPTH: usize = 10;

/// A changeset that cannot be turned into SQL (HTTP 400).
#[derive(Debug)]
pub(crate) struct RequestError(pub String);
type R<T> = Result<T, RequestError>;
fn fail<T>(m: impl Into<String>) -> R<T> {
    Err(RequestError(m.into()))
}

#[derive(Clone, Debug)]
pub(crate) struct TableRef {
    pub schema: Option<String>,
    pub table: String,
}
impl TableRef {
    pub(crate) fn json(&self) -> Value {
        json!({"schema": self.schema, "table": self.table})
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Update {
    pub key: OMap,
    pub set: OMap,
    pub original: Option<OMap>,
}

#[derive(Clone, Debug)]
pub(crate) struct ValidChangeset {
    pub table: String,
    pub schema: Option<String>,
    pub inserts: Vec<OMap>,
    pub updates: Vec<Update>,
    pub deletes: Vec<OMap>,
    pub cascade: Vec<TableRef>,
}

pub(crate) struct CsTable {
    pub schema: Option<String>,
    pub name: String,
    pub columns: Vec<GridColumn>,
    /// Names that reach SQLite's rowid; a key may use one in place of a column.
    pub rowid_aliases: Vec<String>,
}

fn record(v: Option<&OValue>) -> Option<&OMap> {
    v.and_then(OValue::object)
}

fn parse_key(raw: Option<&OValue>, what: &str) -> R<OMap> {
    match record(raw) {
        Some(m) if !m.is_empty() => Ok(m.clone()),
        _ => fail(format!("{what} needs a key")),
    }
}

/// `parseChangeset`: the shape of a request body; column names are checked against the table later.
pub(crate) fn parse_changeset(body: &OValue, default_schema: Option<&str>) -> R<ValidChangeset> {
    let Some(body) = body.object() else {
        return fail("Request body must be an object");
    };
    let table = match body.get("table") {
        Some(OValue::String(t)) if !t.is_empty() => t.clone(),
        _ => return fail("table is required"),
    };
    match body.get("schema") {
        None | Some(OValue::Null) | Some(OValue::String(_)) => {}
        _ => return fail("schema must be text"),
    }
    let list = |name: &str| -> R<Vec<OValue>> {
        match body.get(name) {
            None | Some(OValue::Null) => Ok(vec![]),
            Some(OValue::Array(a)) => Ok(a.clone()),
            Some(_) => fail(format!("{name} must be a list")),
        }
    };
    let mut inserts = Vec::new();
    for (i, row) in list("inserts")?.iter().enumerate() {
        match row.object() {
            Some(m) => inserts.push(m.clone()),
            None => return fail(format!("Insert {} must be an object of column values", i + 1)),
        }
    }
    let mut updates = Vec::new();
    for (i, u) in list("updates")?.iter().enumerate() {
        let n = i + 1;
        let Some(o) = u.object() else {
            return fail(format!("Update {n} must be an object"));
        };
        let set = match record(o.get("set")) {
            Some(s) if !s.is_empty() => s.clone(),
            _ => return fail(format!("Update {n} sets no column")),
        };
        let original = match o.get("original") {
            None => None,
            Some(v) => match v.object() {
                Some(m) => Some(m.clone()),
                None => return fail(format!("Update {n}: original must be an object")),
            },
        };
        updates.push(Update { key: parse_key(o.get("key"), &format!("Update {n}"))?, set, original });
    }
    let mut deletes = Vec::new();
    for (i, d) in list("deletes")?.iter().enumerate() {
        let n = i + 1;
        let Some(o) = d.object() else {
            return fail(format!("Delete {n} must be an object"));
        };
        deletes.push(parse_key(o.get("key"), &format!("Delete {n}"))?);
    }
    if inserts.len() + updates.len() + deletes.len() > CHANGESET_MAX_OPERATIONS {
        return fail(format!("A changeset may hold at most {CHANGESET_MAX_OPERATIONS} changes; save in smaller batches"));
    }
    let schema = match body.get("schema") {
        Some(OValue::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => default_schema.map(str::to_string),
    };
    let mut cascade = Vec::new();
    for raw in list("cascade")? {
        let (Some(o), true) = (raw.object(), raw.object().is_some_and(|o| matches!(o.get("table"), Some(OValue::String(t)) if !t.is_empty()))) else {
            return fail("Every cascade entry needs a table");
        };
        let table = o.get("table").and_then(OValue::str).unwrap_or("").to_string();
        let own = match o.get("schema") {
            Some(OValue::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => schema.clone(),
        };
        cascade.push(TableRef { schema: own, table });
    }
    Ok(ValidChangeset { table, schema, inserts, updates, deletes, cascade })
}

// ---- parameters ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Param {
    Null,
    Bool(bool),
    Num(Number),
    Str(String),
    Bytes(Vec<u8>),
    /// An array or object that was not written as JSON text.
    Other(OValue),
}

fn truthy(v: &OValue) -> bool {
    match v {
        OValue::Null => false,
        OValue::Bool(b) => *b,
        OValue::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        OValue::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// A JSON value from the browser as the driver should receive it: bytes come back from their `$binary` marker, and anything
/// written to a JSON column that is not already text is its JSON text.
fn param_value(col: &GridColumn, raw: &OValue) -> R<Param> {
    if raw.is_null() {
        return Ok(Param::Null);
    }
    if let Some(m) = raw.object() {
        if let (Some(OValue::String(data)), Some(OValue::Number(_))) = (m.get("$binary"), m.get("size")) {
            if m.get("truncated").is_some_and(truthy) {
                return fail(format!("\"{}\" holds a value that was only partly loaded, so it cannot be used to find or write the row", col.name));
            }
            return Ok(Param::Bytes(STANDARD.decode(data).unwrap_or_default()));
        }
    }
    if col.kind == Kind::Json && !matches!(raw, OValue::String(_)) {
        return Ok(Param::Str(raw.stringify()));
    }
    Ok(match raw {
        OValue::Null => Param::Null,
        OValue::Bool(b) => Param::Bool(*b),
        OValue::Number(n) => Param::Num(n.clone()),
        OValue::String(s) => Param::Str(s.clone()),
        other => Param::Other(other.clone()),
    })
}

/// Whether a value read back from the grid still compares equal to what the database holds. JSON, binary, arrays and floats do
/// not round-trip through the browser byte for byte, so comparing them would refuse saves nobody raced.
fn comparable(col: &GridColumn, raw: &OValue) -> bool {
    if matches!(raw, OValue::Array(_) | OValue::Object(_)) {
        return false;
    }
    if col.kind == Kind::Number {
        let t = col.ty.to_lowercase();
        return !(t.starts_with("real") || t.starts_with("double") || t.starts_with("float"));
    }
    matches!(col.kind, Kind::Text | Kind::Boolean | Kind::Date | Kind::Datetime | Kind::Datetimetz | Kind::Time)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn ansi_literal(d: Dialect, p: &Param) -> String {
    match p {
        Param::Null => "NULL".into(),
        Param::Bool(b) => if d.sqlite { if *b { "1" } else { "0" } } else if *b { "TRUE" } else { "FALSE" }.into(),
        Param::Bytes(b) => if d.postgres { format!("'\\x{}'", hex(b)) } else { format!("X'{}'", hex(b)) },
        Param::Num(n) => {
            let s = js_number(n);
            if n.as_f64().is_some_and(f64::is_finite) { s } else { format!("'{s}'") }
        }
        Param::Str(s) => format!("'{}'", s.replace('\'', "''")),
        Param::Other(v) => format!("'{}'", v.stringify().replace('\'', "''")),
    }
}

/// One element of an array in the text Postgres reads it from.
fn array_element_text(v: &OValue) -> String {
    match v {
        OValue::Object(_) | OValue::Array(_) => v.stringify(),
        other => other.js_text(),
    }
}

/// A Postgres array's own text form, `{"1","2"}`: each element quoted, NULL bare.
pub(crate) fn pg_array_text(items: &[OValue]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|item| match item {
            OValue::Null => "NULL".to_string(),
            OValue::Array(a) => pg_array_text(a),
            other => format!("\"{}\"", array_element_text(other).replace('\\', "\\\\").replace('"', "\\\"")),
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

fn mysql_string_literal(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
}

/// A value written out for a person to read (never executed).
fn literal(d: Dialect, p: &Param, kind: Kind) -> String {
    if d.postgres {
        if let (Param::Other(OValue::Array(a)), true) = (p, kind != Kind::Json) {
            return format!("'{}'", pg_array_text(a).replace('\'', "''"));
        }
        return ansi_literal(d, p);
    }
    if d.sqlite {
        return ansi_literal(d, p);
    }
    match p {
        Param::Str(s) => mysql_string_literal(s),
        Param::Other(v) => mysql_string_literal(&v.stringify()),
        other => ansi_literal(d, other),
    }
}

fn null_safe_equals(d: Dialect, left: &str, right: &str) -> String {
    if d.sqlite {
        format!("{left} IS {right}")
    } else if d.postgres {
        format!("{left} IS NOT DISTINCT FROM {right}")
    } else {
        format!("{left} <=> {right}")
    }
}

/// The placeholder turned into the column's type where the driver would otherwise send the wrong thing (PostgreSQL only).
fn bind_as(d: Dialect, placeholder: &str, col: &GridColumn, p: &Param) -> String {
    if !d.postgres {
        return placeholder.to_string();
    }
    let text = matches!(p, Param::Str(_) | Param::Num(_));
    let cast = col.kind == Kind::Json || (col.kind == Kind::Boolean && text) || (col.kind == Kind::Binary && text);
    if cast { format!("CAST({placeholder}::text AS {})", col.ty) } else { placeholder.to_string() }
}

// ---- statements ------------------------------------------------------------------------------------------------

const OPEN: char = '\u{1}';
const CLOSE: char = '\u{2}';

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StmtKind {
    Insert,
    Update,
    Delete,
    Cascade,
    /// Save cell to file's read; never part of a changeset.
    Select,
}

#[derive(Clone, Debug)]
pub(crate) struct Stmt {
    /// With a marker where each parameter goes; `render` writes the dialect's own.
    marked: String,
    pub params: Vec<Param>,
    pub display: String,
    pub kind: StmtKind,
    pub expect_one: bool,
}

impl Stmt {
    /// The statement with every parameter written by `f(index)` (1-based).
    pub(crate) fn render(&self, mut f: impl FnMut(usize) -> String) -> String {
        let mut out = String::new();
        let mut chars = self.marked.chars();
        while let Some(c) = chars.next() {
            if c == OPEN {
                let digits: String = chars.by_ref().take_while(|c| *c != CLOSE).collect();
                out.push_str(&f(digits.parse().unwrap_or(0)));
            } else {
                out.push(c);
            }
        }
        out
    }
    /// `$1`, `$2`… for PostgreSQL, `?` for MySQL.
    pub(crate) fn sql(&self, d: Dialect) -> String {
        self.render(|n| if d.postgres { format!("${n}") } else { "?".to_string() })
    }
}

struct Frag {
    exec: String,
    display: String,
}
fn join(parts: Vec<Frag>, sep: &str) -> Frag {
    Frag { exec: parts.iter().map(|p| p.exec.as_str()).collect::<Vec<_>>().join(sep), display: parts.iter().map(|p| p.display.as_str()).collect::<Vec<_>>().join(sep) }
}

struct Writer {
    d: Dialect,
    params: Vec<Param>,
}
impl Writer {
    /// A value bound for execution, and the same value written out for display.
    fn value(&mut self, col: &GridColumn, raw: &OValue) -> R<Frag> {
        let p = param_value(col, raw)?;
        let display = literal(self.d, &p, col.kind);
        self.params.push(p.clone());
        let placeholder = format!("{OPEN}{}{CLOSE}", self.params.len());
        Ok(Frag { exec: bind_as(self.d, &placeholder, col, &p), display })
    }
}

pub(crate) struct Builder<'a> {
    d: Dialect,
    table: &'a CsTable,
}

impl<'a> Builder<'a> {
    fn target(&self) -> String {
        self.d.qualify(&self.table.name, self.table.schema.as_deref())
    }
    fn column(&self, name: &str) -> R<&'a GridColumn> {
        self.table.columns.iter().find(|c| c.name == name).map_or_else(|| fail(format!("Table \"{}\" has no column \"{name}\"", self.table.name)), Ok)
    }
    /// A key column: a column of the table, or (SQLite) one of the names that reach its rowid.
    fn key_column(&self, name: &str) -> R<std::borrow::Cow<'a, GridColumn>> {
        if !self.table.columns.iter().any(|c| c.name == name) && self.table.rowid_aliases.iter().any(|a| *a == name.to_lowercase()) {
            return Ok(std::borrow::Cow::Owned(GridColumn { name: name.to_string(), ty: "INTEGER".into(), kind: Kind::Number }));
        }
        self.column(name).map(std::borrow::Cow::Borrowed)
    }
    fn key_condition(&self, w: &mut Writer, key: &OMap) -> R<Frag> {
        let mut parts = Vec::new();
        for (name, raw) in &key.0 {
            let col = self.key_column(name)?;
            let col = &*col;
            let c = self.d.quote_ident(&col.name);
            if raw.is_null() {
                parts.push(Frag { exec: format!("{c} IS NULL"), display: format!("{c} IS NULL") });
                continue;
            }
            let v = w.value(col, raw)?;
            parts.push(Frag { exec: format!("{c} = {}", v.exec), display: format!("{c} = {}", v.display) });
        }
        Ok(join(parts, " AND "))
    }

    fn insert(&self, values: &OMap) -> R<Stmt> {
        let mut w = Writer { d: self.d, params: vec![] };
        if values.is_empty() {
            let sql = if self.d.postgres || self.d.sqlite { format!("INSERT INTO {} DEFAULT VALUES", self.target()) } else { format!("INSERT INTO {} () VALUES ()", self.target()) };
            return Ok(Stmt { marked: sql.clone(), params: vec![], display: sql, kind: StmtKind::Insert, expect_one: false });
        }
        let cols = values.0.iter().map(|(n, _)| self.column(n)).collect::<R<Vec<_>>>()?;
        let mut vals = Vec::new();
        for (col, (_, raw)) in cols.iter().zip(&values.0) {
            vals.push(w.value(col, raw)?);
        }
        let vals = join(vals, ", ");
        let head = format!("INSERT INTO {} ({}) VALUES ", self.target(), cols.iter().map(|c| self.d.quote_ident(&c.name)).collect::<Vec<_>>().join(", "));
        Ok(Stmt { marked: format!("{head}({})", vals.exec), params: w.params, display: format!("{head}({})", vals.display), kind: StmtKind::Insert, expect_one: false })
    }

    fn update(&self, u: &Update) -> R<Stmt> {
        let mut w = Writer { d: self.d, params: vec![] };
        let mut sets = Vec::new();
        for (name, raw) in &u.set.0 {
            let col = self.column(name)?;
            let v = w.value(col, raw)?;
            let c = self.d.quote_ident(&col.name);
            sets.push(Frag { exec: format!("{c} = {}", v.exec), display: format!("{c} = {}", v.display) });
        }
        let sets = join(sets, ", ");
        let mut conditions = vec![self.key_condition(&mut w, &u.key)?];
        if let Some(original) = &u.original {
            for (name, raw) in &original.0 {
                // Only the columns being changed are checked: a concurrent edit to another column is not lost by this one.
                if !u.set.contains(name) {
                    continue;
                }
                let col = self.column(name)?;
                if !comparable(col, raw) {
                    continue;
                }
                let v = w.value(col, raw)?;
                let c = self.d.quote_ident(&col.name);
                conditions.push(Frag { exec: null_safe_equals(self.d, &c, &v.exec), display: null_safe_equals(self.d, &c, &v.display) });
            }
        }
        let wh = join(conditions, " AND ");
        let head = format!("UPDATE {} SET ", self.target());
        Ok(Stmt { marked: format!("{head}{} WHERE {}", sets.exec, wh.exec), params: w.params, display: format!("{head}{} WHERE {}", sets.display, wh.display), kind: StmtKind::Update, expect_one: true })
    }

    fn delete(&self, key: &OMap) -> R<Stmt> {
        let mut w = Writer { d: self.d, params: vec![] };
        let wh = self.key_condition(&mut w, key)?;
        let head = format!("DELETE FROM {} WHERE ", self.target());
        Ok(Stmt { marked: format!("{head}{}", wh.exec), params: w.params, display: format!("{head}{}", wh.display), kind: StmtKind::Delete, expect_one: true })
    }

    /// DELETE the rows of the path's last table that lead, key by key, to one of `keys` in this table.
    fn cascade(&self, path: &[Fk], keys: &[&OMap]) -> R<Stmt> {
        let mut w = Writer { d: self.d, params: vec![] };
        let tuple = |names: &[String]| {
            let quoted: Vec<String> = names.iter().map(|n| self.d.quote_ident(n)).collect();
            if quoted.len() == 1 { quoted[0].clone() } else { format!("({})", quoted.join(", ")) }
        };
        let mut rows = Vec::new();
        for k in keys {
            let c = self.key_condition(&mut w, k)?;
            rows.push(if keys.len() == 1 { c } else { Frag { exec: format!("({})", c.exec), display: format!("({})", c.display) } });
        }
        let rows = join(rows, " OR ");
        let cols = |names: &[String]| names.iter().map(|n| self.d.quote_ident(n)).collect::<Vec<_>>().join(", ");
        let mut inner = Frag {
            exec: format!("SELECT {} FROM {} WHERE {}", cols(&path[0].ref_columns), self.target(), rows.exec),
            display: format!("SELECT {} FROM {} WHERE {}", cols(&path[0].ref_columns), self.target(), rows.display),
        };
        for i in 1..path.len() {
            let via = &path[i - 1];
            let next = &path[i];
            let from = format!("SELECT {} FROM {} WHERE {} IN ", cols(&next.ref_columns), self.d.qualify(&via.table, via.schema.as_deref()), tuple(&via.columns));
            inner = Frag { exec: format!("{from}({})", inner.exec), display: format!("{from}({})", inner.display) };
        }
        let last = &path[path.len() - 1];
        let head = format!("DELETE FROM {} WHERE {} IN ", self.d.qualify(&last.table, last.schema.as_deref()), tuple(&last.columns));
        Ok(Stmt { marked: format!("{head}({})", inner.exec), params: w.params, display: format!("{head}({})", inner.display), kind: StmtKind::Cascade, expect_one: false })
    }
}

// ---- cascade discovery -----------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct Fk {
    pub schema: Option<String>,
    pub table: String,
    pub columns: Vec<String>,
    pub ref_schema: Option<String>,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    pub on_delete: String,
}

impl Fk {
    pub(crate) fn from_json(v: &Value) -> Fk {
        let text = |k: &str| v[k].as_str().map(str::to_string);
        let list = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        Fk {
            schema: text("schema"),
            table: text("table").unwrap_or_default(),
            columns: list("columns"),
            ref_schema: text("refSchema"),
            ref_table: text("refTable").unwrap_or_default(),
            ref_columns: list("refColumns"),
            on_delete: text("onDelete").unwrap_or_default(),
        }
    }
}

fn table_key(schema: Option<&str>, table: &str) -> String {
    format!("{}\u{0}{}", schema.unwrap_or(""), table)
}

type Path = Vec<Fk>;

/// Every chain of foreign keys that ends at `table`, walked outwards from it. A table already on a chain is not entered again.
fn find_cascade_paths(all: &[Fk], table: &TableRef) -> Vec<Path> {
    let mut incoming: HashMap<String, Vec<&Fk>> = HashMap::new();
    for fk in all {
        incoming.entry(table_key(fk.ref_schema.as_deref(), &fk.ref_table)).or_default().push(fk);
    }
    fn walk(incoming: &HashMap<String, Vec<&Fk>>, at: (&Option<String>, &str), chain: &[Fk], on_chain: &HashSet<String>, paths: &mut Vec<Path>) {
        let Some(list) = incoming.get(&table_key(at.0.as_deref(), at.1)) else { return };
        for fk in list {
            if paths.len() >= MAX_CASCADE_PATHS {
                return;
            }
            let child = table_key(fk.schema.as_deref(), &fk.table);
            if on_chain.contains(&child) {
                continue;
            }
            let mut next = chain.to_vec();
            next.push((*fk).clone());
            paths.push(next.clone());
            if next.len() < MAX_CASCADE_DEPTH {
                let mut seen = on_chain.clone();
                seen.insert(child);
                walk(incoming, (&fk.schema, &fk.table), &next, &seen, paths);
            }
        }
    }
    let mut paths = Vec::new();
    let mut start = HashSet::new();
    start.insert(table_key(table.schema.as_deref(), &table.table));
    walk(&incoming, (&table.schema, &table.table), &[], &start, &mut paths);
    paths
}

struct Group {
    target: TableRef,
    paths: Vec<Path>,
}

/// Group paths by the table they delete from, deepest first: a child's rows must go before its parent's.
fn group_cascade_paths(paths: Vec<Path>) -> R<Vec<Group>> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Group> = HashMap::new();
    for p in paths {
        let last = p.last().unwrap();
        let k = table_key(last.schema.as_deref(), &last.table);
        let entry = groups.entry(k.clone()).or_insert_with(|| {
            order.push(k.clone());
            Group { target: TableRef { schema: last.schema.clone(), table: last.table.clone() }, paths: vec![] }
        });
        entry.paths.push(p);
    }
    let mut out: Vec<Group> = order.into_iter().filter_map(|k| groups.remove(&k)).collect();
    let depth = |g: &Group| g.paths.iter().map(Vec::len).max().unwrap_or(0);
    let collator = icu_collator::Collator::try_new(Default::default(), Default::default())
        .map_err(|e| RequestError(e.to_string()))?;
    out.sort_by(|a, b| {
        depth(b)
            .cmp(&depth(a))
            .then_with(|| collator.compare(a.target.schema.as_deref().unwrap_or(""), b.target.schema.as_deref().unwrap_or("")))
            .then_with(|| collator.compare(&a.target.table, &b.target.table))
    });
    Ok(out)
}

// ---- the whole changeset ---------------------------------------------------------------------------------------

pub(crate) struct Built {
    pub statements: Vec<Stmt>,
    /// Tables that point at deleted rows, with what ticking each would add. Empty without deletes.
    pub references: Vec<Value>,
}

fn key_id(key: &OMap) -> String {
    let mut names: Vec<&String> = key.0.iter().map(|(k, _)| k).collect();
    names.sort();
    format!("[{}]", names.iter().map(|k| format!("[{},{}]", Value::String((*k).clone()), key.get(k).unwrap().stringify())).collect::<Vec<_>>().join(","))
}

/// Two updates to one row become one (a later value wins, the first original stays).
fn merge_updates(updates: &[Update]) -> Vec<Update> {
    let mut order: Vec<String> = Vec::new();
    let mut by_key: HashMap<String, Update> = HashMap::new();
    for u in updates {
        let id = key_id(&u.key);
        match by_key.get_mut(&id) {
            None => {
                order.push(id.clone());
                by_key.insert(id, Update { key: u.key.clone(), set: u.set.clone(), original: Some(u.original.clone().unwrap_or_default()) });
            }
            Some(prev) => {
                for (k, v) in &u.set.0 {
                    prev.set.set(k, v.clone());
                }
                let original = prev.original.as_mut().unwrap();
                for (k, v) in u.original.iter().flat_map(|o| o.0.iter()) {
                    if !original.contains(k) {
                        original.set(k, v.clone());
                    }
                }
            }
        }
    }
    order.into_iter().filter_map(|k| by_key.remove(&k)).collect()
}

fn unique_deletes(deletes: &[OMap]) -> Vec<&OMap> {
    let mut seen = HashSet::new();
    deletes.iter().filter(|d| seen.insert(key_id(d))).collect()
}

/// Build every statement of a changeset. `foreign_keys` is only needed when rows are deleted.
/// The value `column` holds in the row `key` names, read whole. It asks for two rows, so a key naming more than one row is found out.
pub(crate) fn select_cell(d: Dialect, table: &CsTable, column: &str, key: &OMap) -> R<Stmt> {
    let b = Builder { d, table };
    let mut w = Writer { d, params: vec![] };
    let head = format!("SELECT {} FROM {} WHERE ", d.quote_ident(&b.column(column)?.name), b.target());
    let wh = b.key_condition(&mut w, key)?;
    Ok(Stmt { marked: format!("{head}{} LIMIT 2", wh.exec), params: w.params, display: format!("{head}{} LIMIT 2", wh.display), kind: StmtKind::Select, expect_one: false })
}

pub(crate) fn build_changeset(d: Dialect, table: &CsTable, cs: &ValidChangeset, foreign_keys: &[Fk]) -> R<Built> {
    let b = Builder { d, table };
    let deletes = unique_deletes(&cs.deletes);
    let groups = if deletes.is_empty() { vec![] } else { group_cascade_paths(find_cascade_paths(foreign_keys, &TableRef { schema: table.schema.clone(), table: table.name.clone() }))? };
    let cascade_statements = |g: &Group| -> R<Vec<Stmt>> {
        let mut out = Vec::new();
        for p in &g.paths {
            for keys in deletes.chunks(CASCADE_KEYS_PER_STATEMENT) {
                out.push(b.cascade(p, keys)?);
            }
        }
        Ok(out)
    };
    let mut references = Vec::new();
    for g in &groups {
        let paths: Vec<Vec<String>> = g
            .paths
            .iter()
            .map(|p| {
                let mut chain = vec![g.target.table.clone()];
                chain.extend(p[..p.len() - 1].iter().rev().map(|fk| fk.table.clone()));
                chain.push(table.name.clone());
                chain
            })
            .collect();
        let cascades_in_db = g.paths.iter().all(|p| p.iter().all(|fk| fk.on_delete == "CASCADE"));
        let script = cascade_statements(g)?.iter().map(|s| format!("{};", s.display)).collect::<Vec<_>>().join("\n");
        references.push(json!({"schema": g.target.schema, "table": g.target.table, "paths": paths, "cascadesInDb": cascades_in_db, "script": script}));
    }
    let ticked: HashSet<String> = cs.cascade.iter().map(|r| table_key(r.schema.as_deref(), &r.table)).collect();
    if let Some(unknown) = cs.cascade.iter().find(|r| !groups.iter().any(|g| table_key(g.target.schema.as_deref(), &g.target.table) == table_key(r.schema.as_deref(), &r.table))) {
        return fail(format!("\"{}\" does not point at the rows being deleted", unknown.table));
    }
    let mut statements = Vec::new();
    for g in groups.iter().filter(|g| ticked.contains(&table_key(g.target.schema.as_deref(), &g.target.table))) {
        statements.extend(cascade_statements(g)?);
    }
    for row in &cs.inserts {
        statements.push(b.insert(row)?);
    }
    for u in merge_updates(&cs.updates) {
        statements.push(b.update(&u)?);
    }
    for key in deletes {
        statements.push(b.delete(key)?);
    }
    Ok(Built { statements, references })
}

/// The display script: one statement per line, as the Save dialog shows it.
pub(crate) fn script(statements: &[Stmt]) -> String {
    statements.iter().map(|s| format!("{};", s.display)).collect::<Vec<_>>().join("\n")
}

/// The audit log's word for a changeset: its one kind of change, or `script` for a mix.
pub(crate) fn operation(cs: &ValidChangeset) -> &'static str {
    let kinds: Vec<&str> = [("insert", !cs.inserts.is_empty()), ("update", !cs.updates.is_empty()), ("delete", !cs.deletes.is_empty())].into_iter().filter(|(_, any)| *any).map(|(k, _)| k).collect();
    if kinds.len() == 1 { kinds[0] } else { "script" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equally_deep_cascade_tables_follow_locale_order() {
        let paths = ["Zulu", "équipe", "Equipe", "equipe", "ábaco", "amber"]
            .into_iter().map(|table| vec![Fk::from_json(&json!({"table": table}))]).collect();
        let tables: Vec<_> = group_cascade_paths(paths).unwrap().into_iter().map(|g| g.target.table).collect();
        assert_eq!(tables, ["ábaco", "amber", "equipe", "Equipe", "équipe", "Zulu"]);
    }

    fn col(name: &str, ty: &str, kind: Kind) -> GridColumn {
        GridColumn { name: name.into(), ty: ty.into(), kind }
    }
    fn body(json: &str) -> OValue {
        serde_json::from_str(json).unwrap()
    }
    fn table() -> CsTable {
        CsTable { schema: Some("public".into()), name: "books".into(), columns: vec![col("id", "bigint", Kind::Number), col("title", "text", Kind::Text), col("meta", "jsonb", Kind::Json), col("ok", "boolean", Kind::Boolean)], rowid_aliases: vec![] }
    }

    #[test]
    fn columns_are_written_in_the_order_the_request_names_them() {
        let cs = parse_changeset(&body(r#"{"table":"books","inserts":[{"title":"x","id":5}],"updates":[{"key":{"id":1},"set":{"title":"b","ok":"true"},"original":{"title":"a"}}]}"#), Some("public")).unwrap();
        let built = build_changeset(Dialect { postgres: true, sqlite: false }, &table(), &cs, &[]).unwrap();
        assert_eq!(built.statements[0].display, "INSERT INTO \"public\".\"books\" (\"title\", \"id\") VALUES ('x', 5)");
        assert_eq!(built.statements[0].sql(Dialect { postgres: true, sqlite: false }), "INSERT INTO \"public\".\"books\" (\"title\", \"id\") VALUES ($1, $2)");
        assert_eq!(
            built.statements[1].sql(Dialect { postgres: true, sqlite: false }),
            "UPDATE \"public\".\"books\" SET \"title\" = $1, \"ok\" = CAST($2::text AS boolean) WHERE \"id\" = $3 AND \"title\" IS NOT DISTINCT FROM $4"
        );
    }

    #[test]
    fn bad_bodies_say_why() {
        let e = |b: &str| parse_changeset(&body(b), None).unwrap_err().0;
        assert_eq!(e(r#"{"inserts":[]}"#), "table is required");
        assert_eq!(e(r#"{"table":"t","updates":[{"key":{"id":1},"set":{}}]}"#), "Update 1 sets no column");
        assert_eq!(e(r#"{"table":"t","deletes":[{"key":{}}]}"#), "Delete 1 needs a key");
        assert_eq!(e(r#"{"table":"t","inserts":5}"#), "inserts must be a list");
    }
}
