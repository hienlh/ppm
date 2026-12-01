//! The second half of proving that a query the Assistant wants to run only reads: what it reaches that its text does not
//! show (`assistant-sql-reach-check.ts`, `-mysql.ts`, `-postgres.ts`). `safety` has already passed the text; this asks the
//! database's catalog about the views, policies and same-named functions behind it, on the connection's read-only path,
//! and never plans or runs the query itself. Any doubt (a catalog that cannot be read, an answer in a shape not expected,
//! too many names) is "not proven", so the user is asked; it never means "run anyway".
//!
//! SQLite needs no catalog: a view there can only call SQLite's own functions, and the file is opened read-only.
//!
//! Known difference: a catalog answer that is not valid JSON names serde_json's wording in the refusal, where TS names
//! `JSON.parse`'s. Both refuse.
use super::{
    names::{hex_json, mentions_name, name_candidates, operator_uses, row_use, uses_operator, OperatorUse},
    safety::{deparsed_postgres_safety, pattern, Safety},
};
use crate::database::sqlsplit::{split_sql_statements, sql_code, Dialect, LexOptions};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::{Arc, OnceLock},
    time::Duration,
};

/// One catalog read on the connection: its rows, or why it could not be read.
pub(crate) type CatalogReader = Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<Vec<Value>>, String>> + Send>> + Send + Sync>;

/// How long PPM waits for the catalog before asking the user instead. The server stops the read at 5 s.
const CATALOG_DEADLINE: Duration = Duration::from_secs(10);

// ---- MySQL --------------------------------------------------------------------------------------------------------

/// The catalog query: rows of [kind, schema, name], kind being "view" or "function".
pub(crate) fn mysql_reach_sql(names: &[String]) -> String {
    let named = if names.is_empty() {
        String::new()
    } else {
        let hexed: Vec<String> = names
            .iter()
            .map(|n| {
                let hex: String = n.bytes().map(|b| format!("{b:02x}")).collect();
                format!("CONVERT(X'{hex}' USING utf8mb4) COLLATE utf8mb4_general_ci")
            })
            .collect();
        format!(" OR CONVERT(TABLE_SCHEMA USING utf8mb4) COLLATE utf8mb4_general_ci IN ({})", hexed.join(", "))
    };
    format!(
        "SELECT /*+ MAX_EXECUTION_TIME(5000) */ 'view' AS kind, TABLE_SCHEMA AS db, TABLE_NAME AS name\nFROM information_schema.VIEWS WHERE TABLE_SCHEMA = DATABASE(){named}\nUNION ALL\nSELECT 'function', ROUTINE_SCHEMA, ROUTINE_NAME\nFROM information_schema.ROUTINES WHERE ROUTINE_TYPE = 'FUNCTION' AND ROUTINE_SCHEMA = DATABASE()"
    )
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase() || a.to_uppercase() == b.to_uppercase()
}

/// Whether a query whose words are `names` and which calls the safe-listed functions `called` stays proven given the
/// catalog's `rows`; a row in a shape it does not expect is an error.
pub(crate) fn mysql_reach_verdict(names: &[String], called: &HashSet<String>, rows: &[Vec<Value>]) -> Result<Safety, String> {
    for row in rows {
        let text = |i: usize| row.get(i).and_then(Value::as_str);
        let (Some(kind), Some(db), Some(name)) = (text(0), text(1), text(2)) else {
            return Err("information_schema answered in an unexpected shape".into());
        };
        if kind == "view" && names.iter().any(|n| same_name(n, name)) {
            return Ok(Safety::Unproven(format!("it may read the view {db}.{name}, and a view can call stored functions PPM does not check")));
        }
        if kind == "function" && called.iter().any(|n| same_name(n, name)) {
            return Ok(Safety::Unproven(format!("it calls {}(), and the current database has a stored function of that name", name.to_lowercase())));
        }
    }
    Ok(Safety::Proven)
}

// ---- PostgreSQL ---------------------------------------------------------------------------------------------------

/// A user operator's operand: absent, `Any` when a built-in type can reach it, or the types that can (by oid).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OperandTypes {
    None,
    Any,
    Types(Vec<String>),
}

/// An operator outside the system schemas whose function is not pure.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UserOperator {
    pub name: String,
    pub left: OperandTypes,
    pub right: OperandTypes,
    /// `pg_catalog` has the same operator for `text`, which untyped literals on every side resolve to instead.
    pub shielded: bool,
    /// In a default btree or hash operator class: ORDER BY, GROUP BY, DISTINCT and the like run it with no symbol written.
    pub implicit: bool,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct PostgresReach {
    pub views: Vec<[String; 3]>,
    pub policies: Vec<[String; 3]>,
    pub generated: Vec<[String; 3]>,
    pub domains: Vec<(String, Vec<String>)>,
    /// Functions outside the system schemas named like one of the query's words.
    pub shadowed: Vec<String>,
    /// `[oid, name, display, why]`; `why` is empty for a type that matters only as an operand of a user operator.
    pub types: Vec<[String; 4]>,
    /// The reached relations' columns of those types, and of composite types outside the system schemas: `(relation, column, type, composite)`.
    pub columns: Vec<(String, String, String, bool)>,
    pub operators: Vec<UserOperator>,
}

/// The catalog query for a query whose words are `names`; the last statement answers one row, one text column of JSON.
pub(crate) fn postgres_reach_sql(names: &[String]) -> String {
    POSTGRES_REACH_SQL.replace("@@NAMES@@", &hex_json(names))
}

fn strings(v: &Value) -> Option<Vec<String>> {
    v.as_array()?.iter().map(|x| x.as_str().map(str::to_owned)).collect()
}
fn tuple<const N: usize>(v: &Value) -> Option<[String; N]> {
    let items = strings(v)?;
    items.try_into().ok()
}
fn operand(v: &Value) -> Option<OperandTypes> {
    match v {
        Value::Null => Some(OperandTypes::None),
        Value::String(s) if s == "any" => Some(OperandTypes::Any),
        other => strings(other).map(OperandTypes::Types),
    }
}

/// The catalog query's answer, checked field by field; anything off is an error.
pub(crate) fn parse_postgres_reach(text: &Value) -> Result<PostgresReach, String> {
    let Some(text) = text.as_str() else { return Err("the catalog answered no text".into()) };
    let raw: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let list = |key: &str, ok: &dyn Fn(&Value) -> bool| -> Result<Vec<Value>, String> {
        let Some(value) = raw.get(key) else { return Err(format!("the catalog's answer has no {key}")) };
        let value = if value.is_null() { Vec::new() } else { value.as_array().cloned().ok_or_else(|| format!("the catalog's {key} were not in the expected shape"))? };
        if !value.iter().all(ok) {
            return Err(format!("the catalog's {key} were not in the expected shape"));
        }
        Ok(value)
    };
    let is_operator = |v: &Value| {
        v.as_array().is_some_and(|a| {
            a.len() == 6 && a[0].is_string() && a[1].is_string() && operand(&a[2]).is_some() && operand(&a[3]).is_some() && a[4].is_boolean() && a[5].is_boolean()
        })
    };
    let operators = list("operators", &is_operator)?;
    let triples = |key: &str| -> Result<Vec<[String; 3]>, String> { Ok(list(key, &|v| tuple::<3>(v).is_some())?.iter().map(|v| tuple::<3>(v).unwrap()).collect()) };
    let domains = list("domains", &|v| v.as_array().is_some_and(|a| a.len() == 2 && a[0].is_string() && strings(&a[1]).is_some()))?
        .iter()
        .map(|v| (v[0].as_str().unwrap().to_owned(), strings(&v[1]).unwrap()))
        .collect();
    let shadowed = list("shadowed", &|v| v.is_string())?.iter().map(|v| v.as_str().unwrap().to_owned()).collect();
    let types = list("types", &|v| tuple::<4>(v).is_some())?.iter().map(|v| tuple::<4>(v).unwrap()).collect();
    let columns = list("columns", &|v| v.as_array().is_some_and(|a| a.len() == 4 && tuple::<3>(&Value::Array(a[..3].to_vec())).is_some() && a[3].is_boolean()))?
        .iter()
        .map(|v| (v[0].as_str().unwrap().to_owned(), v[1].as_str().unwrap().to_owned(), v[2].as_str().unwrap().to_owned(), v[3].as_bool().unwrap()))
        .collect();
    Ok(PostgresReach {
        views: triples("views")?,
        policies: triples("policies")?,
        generated: triples("generated")?,
        domains,
        shadowed,
        types,
        columns,
        operators: operators
            .iter()
            .map(|o| UserOperator {
                name: o[0].as_str().unwrap().to_owned(),
                left: operand(&o[2]).unwrap(),
                right: operand(&o[3]).unwrap(),
                shielded: o[4].as_bool().unwrap(),
                implicit: o[5].as_bool().unwrap(),
            })
            .collect(),
    })
}

fn after(reason: &str) -> &str {
    reason.strip_prefix("it ").unwrap_or(reason)
}
fn unproven(reason: &str) -> String {
    after(reason).to_owned()
}

/// `pg_catalog.name`, bare or quoted: a name pinned to the system schema, which no user function answers to.
fn pg_catalog_qualified() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(&pattern(r#"(?:(?i-u:pg_catalog)|(?i-u:"pg_catalog"))[@]*\.[@]*(?:[A-Za-z_][A-Za-z0-9_$]*|"(?:[^"]|"")*")"#)).unwrap())
}

/// `text.replace(/(?<![\w$"])…/gi, " ")`
fn unpin_pg_catalog(text: &str) -> String {
    let re = pg_catalog_qualified();
    let mut out = String::new();
    let (mut at, mut copied) = (0, 0);
    while at <= text.len() {
        let Some(m) = re.find_at(text, at) else { break };
        let behind_ok = !text[..m.start()].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '"');
        if behind_ok {
            out.push_str(&text[copied..m.start()]);
            out.push(' ');
            copied = m.end();
            at = m.end().max(m.start() + 1);
        } else {
            at = m.start() + text[m.start()..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out.push_str(&text[copied..]);
    out
}

fn why(code: &str) -> &'static str {
    match code {
        "cast" => "which has a cast that runs a user function",
        _ => "whose input and output functions are outside pg_catalog",
    }
}

/// The types `texts` (the query, then the deparsed texts it reaches) may handle a value of, by oid: those of the reached
/// columns they may read — named, or read with every column of their relation — and those whose name they write. A reason
/// instead when one of them runs code from outside pg_catalog just by being read or named.
fn types_handled(texts: &[&str], reach: &PostgresReach) -> Result<HashSet<String>, String> {
    let types: HashMap<&str, &[String; 4]> = reach.types.iter().map(|t| (t[0].as_str(), t)).collect();
    let relations: HashSet<String> = reach.columns.iter().map(|c| c.0.clone()).collect();
    let mut all = false;
    let mut whole: HashSet<String> = HashSet::new();
    for text in texts {
        for statement in split_sql_statements(text, Dialect::Postgres, LexOptions::default()) {
            let used = row_use(&sql_code(&statement, Dialect::Postgres, LexOptions::default()), &relations);
            all |= used.all;
            whole.extend(used.whole);
        }
    }
    let mut used: HashSet<String> = HashSet::new();
    for (relation, column, oid, composite) in &reach.columns {
        if !all && !whole.contains(relation) && !mentions_name(texts, column) {
            continue;
        }
        if *composite {
            return Err(format!("it reads {relation}.{column}, of a composite type PPM does not look inside"));
        }
        let Some(ty) = types.get(oid.as_str()) else {
            return Err(format!("it reads {relation}.{column}, whose type the catalog did not describe"));
        };
        if !ty[3].is_empty() {
            return Err(format!("it reads {relation}.{column}, of type {}, {}", ty[2], why(&ty[3])));
        }
        used.insert(oid.clone());
    }
    for [oid, name, display, why_code] in &reach.types {
        if !mentions_name(texts, name) {
            continue;
        }
        if !why_code.is_empty() {
            return Err(format!("it names the type {display}, {}", why(why_code)));
        }
        used.insert(oid.clone());
    }
    Ok(used)
}

/// Why the query may run the user operator `op`, given the operator uses in its text and the types it handles.
fn operator_reason(op: &UserOperator, uses: &[OperatorUse], used: &HashSet<String>, display: &dyn Fn(&str) -> String) -> Option<String> {
    let sides: Vec<&OperandTypes> = [&op.left, &op.right].into_iter().filter(|s| **s != OperandTypes::None).collect();
    let typed = sides.iter().flat_map(|s| match s {
        OperandTypes::Types(t) => t.as_slice(),
        _ => &[],
    }).find(|oid| used.contains(*oid));
    let any_side = sides.iter().any(|s| **s == OperandTypes::Any);
    if op.implicit && (typed.is_some() || any_side) {
        return Some(match typed {
            Some(t) => format!("it may sort or compare {} values, which runs the operator {} defined outside pg_catalog", display(t), op.name),
            None => format!("this database sorts or compares a built-in type with the operator {}, defined outside pg_catalog", op.name),
        });
    }
    for u in uses {
        if !uses_operator(u, &op.name) {
            continue;
        }
        if let Some(t) = typed {
            return Some(format!("it may use the operator {} on {}, which this database defines outside pg_catalog", op.name, display(t)));
        }
        let left_ok = matches!(op.left, OperandTypes::None | OperandTypes::Any) || u.left_literal;
        let right_ok = matches!(op.right, OperandTypes::None | OperandTypes::Any) || u.right_literal;
        if !left_ok || !right_ok {
            continue;
        }
        // Untyped literals on every side resolve to pg_catalog's text operator when there is one.
        if !any_side && op.shielded {
            continue;
        }
        return Some(format!("it uses the operator {}, which this database also defines outside pg_catalog", op.name));
    }
    None
}

/// Whether `sql` — already proven by its own text, calling the safe-listed functions `called` — stays proven given what
/// the catalog says it reaches; when not, why.
pub(crate) fn postgres_reach_verdict(sql: &str, called: &HashSet<String>, reach: &PostgresReach) -> Safety {
    let no = |reason: String| Safety::Unproven(reason);
    for [schema, name, definition] in &reach.views {
        if let Safety::Unproven(r) = deparsed_postgres_safety(definition, None) {
            return no(format!("it reads the view {schema}.{name}, whose definition {}", unproven(&r)));
        }
    }
    for [table, policy, condition] in &reach.policies {
        if let Safety::Unproven(r) = deparsed_postgres_safety(&format!("SELECT {condition}"), None) {
            return no(format!("it reads {table}, whose row-level security policy {policy} {}", unproven(&r)));
        }
    }
    for [table, column, expression] in &reach.generated {
        if let Safety::Unproven(r) = deparsed_postgres_safety(&format!("SELECT {expression}"), None) {
            return no(format!("it reads {table}, whose generated column {column} {}", unproven(&r)));
        }
    }

    let mut texts: Vec<&str> = vec![sql];
    texts.extend(reach.views.iter().map(|v| v[2].as_str()));
    texts.extend(reach.policies.iter().map(|p| p[2].as_str()));
    texts.extend(reach.generated.iter().map(|g| g[2].as_str()));
    for (domain, checks) in &reach.domains {
        if !mentions_name(&texts, domain) {
            continue;
        }
        for check in checks {
            if let Safety::Unproven(r) = deparsed_postgres_safety(&format!("SELECT {check}"), None) {
                return no(format!("it may convert a value to the domain {domain}, whose check {}", unproven(&r)));
            }
        }
    }
    let handled = match types_handled(&texts, reach) {
        Ok(h) => h,
        Err(reason) => return no(reason),
    };

    // The query's own text runs under the session's search path, where a user function or operator can win over the
    // built-in it is named like, and where a name written as a row's column can be a call. Only a name pinned to
    // pg_catalog reaches nothing else.
    let unpinned = unpin_pg_catalog(sql);
    if let Some(shadow) = reach.shadowed.iter().find(|name| mentions_name(&[unpinned.as_str()], name)) {
        return no(if called.contains(&shadow.to_lowercase()) {
            format!("it calls {shadow}(), and this database also has a function named {shadow} outside pg_catalog that the call could reach")
        } else {
            format!("it names {shadow}, and this database has a function of that name outside pg_catalog, which Postgres runs for a row written as t.{shadow}")
        });
    }
    if !reach.operators.is_empty() {
        // The operators of a view, a policy or a generated column were resolved when it was created and come back
        // schema-qualified, so only the query's own text resolves one by name now.
        let uses: Vec<OperatorUse> = split_sql_statements(sql, Dialect::Postgres, LexOptions::default())
            .iter()
            .flat_map(|s| operator_uses(&sql_code(s, Dialect::Postgres, LexOptions::default())))
            .collect();
        let names: HashMap<&str, &str> = reach.types.iter().map(|t| (t[0].as_str(), t[2].as_str())).collect();
        let display = |oid: &str| names.get(oid).map_or("a value", |n| *n).to_owned();
        for op in &reach.operators {
            if let Some(reason) = operator_reason(op, &uses, &handled, &display) {
                return no(reason);
            }
        }
    }
    Safety::Proven
}

// ---- The check ----------------------------------------------------------------------------------------------------

async fn reach_safety(sql: &str, dialect: Dialect, called: &HashSet<String>, read: &CatalogReader) -> Result<Safety, String> {
    let postgres = dialect == Dialect::Postgres;
    let Some(names) = name_candidates(sql, postgres) else {
        return Ok(Safety::Unproven("it names too many things for PPM to check what they reach".into()));
    };
    let query = if postgres { postgres_reach_sql(&names) } else { mysql_reach_sql(&names) };
    let rows = tokio::time::timeout(CATALOG_DEADLINE, read(query)).await.map_err(|_| format!("no answer within {} s", CATALOG_DEADLINE.as_secs()))??;
    if postgres {
        let first = rows.first().and_then(|r| r.first()).cloned().unwrap_or(Value::Null);
        Ok(postgres_reach_verdict(sql, called, &parse_postgres_reach(&first)?))
    } else {
        mysql_reach_verdict(&names, called, &rows)
    }
}

/// Whether `sql`, already proven by its text to call only the safe-listed functions `called` (see `assistant_sql_safety`),
/// also reaches nothing beyond them on this database; when not, why.
pub(crate) async fn assistant_sql_reach_safety(sql: &str, dialect: Dialect, called: &HashSet<String>, read: &CatalogReader) -> Safety {
    if dialect == Dialect::Sqlite {
        return Safety::Proven;
    }
    match reach_safety(sql, dialect, called, read).await {
        Ok(verdict) => verdict,
        Err(message) => {
            let cut: Vec<u16> = message.encode_utf16().take(300).collect();
            Safety::Unproven(format!("PPM could not read the catalog to check what it reaches ({})", String::from_utf16_lossy(&cut)))
        }
    }
}

/// The pinned `postgresReachSql` template, the hex-encoded names standing at `@@NAMES@@`.
const POSTGRES_REACH_SQL: &str = include_str!("postgres-reach.sql");

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    /// A catalog that answers `rows` and remembers what it was asked.
    fn catalog(rows: Result<Vec<Vec<Value>>, String>) -> (CatalogReader, Arc<Mutex<Vec<String>>>) {
        let asked: Arc<Mutex<Vec<String>>> = Default::default();
        let log = asked.clone();
        (Arc::new(move |sql| {
            log.lock().unwrap().push(sql);
            let rows = rows.clone();
            Box::pin(async move { rows })
        }), asked)
    }
    fn reach(extra: Value) -> Vec<Vec<Value>> {
        let mut all = json!({"views": null, "policies": null, "generated": null, "domains": null, "shadowed": null, "types": null, "columns": null, "operators": null});
        for (k, v) in extra.as_object().unwrap() {
            all[k] = v.clone();
        }
        vec![vec![Value::String(all.to_string())]]
    }
    fn reason(s: Safety) -> String {
        match s {
            Safety::Unproven(r) => r,
            Safety::Proven => "proven".into(),
        }
    }
    const SQL: &str = r#"SELECT * FROM "public"."books""#;
    async fn pg(rows: Vec<Vec<Value>>, sql: &str) -> Safety {
        assistant_sql_reach_safety(sql, Dialect::Postgres, &HashSet::new(), &catalog(Ok(rows)).0).await
    }

    #[tokio::test]
    async fn sqlite_needs_no_catalog() {
        let (read, asked) = catalog(Err("never read".into()));
        assert_eq!(assistant_sql_reach_safety(SQL, Dialect::Sqlite, &HashSet::new(), &read).await, Safety::Proven);
        assert!(asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn postgres_asks_one_catalog_query_naming_every_word_and_proves_an_empty_answer() {
        let (read, asked) = catalog(Ok(reach(json!({}))));
        assert_eq!(assistant_sql_reach_safety(SQL, Dialect::Postgres, &HashSet::new(), &read).await, Safety::Proven);
        let sent = asked.lock().unwrap();
        assert_eq!(sent.len(), 1);
        let names: Vec<String> = ["SELECT", "select", "FROM", "from", "public", "books", "."].map(String::from).to_vec();
        assert!(sent[0].contains(&format!("decode('{}', 'hex')", hex_json(&names))));
        assert!(sent[0].starts_with("SELECT pg_catalog.set_config('search_path', 'pg_catalog', true)"));
        assert!(sent[0].ends_with(")::text AS reach"));
    }

    #[tokio::test]
    async fn a_view_that_calls_something_unlisted_is_refused_in_the_views_name() {
        let views = json!({"views": [["public", "books", " SELECT pg_terminate_backend(1) AS x"]]});
        assert_eq!(
            reason(pg(reach(views), SQL).await),
            "it reads the view public.books, whose definition calls pg_terminate_backend(), which is not on PPM's list of functions known to only read"
        );
        let ok = json!({"views": [["public", "books", " SELECT lower(title) AS t FROM base"]]});
        assert_eq!(pg(reach(ok), SQL).await, Safety::Proven);
    }

    #[tokio::test]
    async fn policies_generated_columns_and_domains_are_checked_like_the_query() {
        let policy = json!({"policies": [["books", "own", "pg_sleep(10) > 0"]]});
        assert!(reason(pg(reach(policy), SQL).await).starts_with("it reads books, whose row-level security policy own calls pg_sleep()"));
        let generated = json!({"generated": [["books", "slug", "other.f(title)"]]});
        assert_eq!(reason(pg(reach(generated), SQL).await), "it reads books, whose generated column slug calls other.f(), a function outside the known-safe list");
        let domain = json!({"domains": [["isbn", ["pg_sleep(1) IS NULL"]]]});
        assert_eq!(pg(reach(domain.clone()), SQL).await, Safety::Proven, "a domain the query never names is not reached");
        assert!(reason(pg(reach(domain), r#"SELECT * FROM "books" WHERE x::isbn IS NULL"#).await).starts_with("it may convert a value to the domain isbn, whose check calls pg_sleep()"));
    }

    #[tokio::test]
    async fn a_user_function_named_like_a_word_of_the_query_is_refused_unless_pinned_to_pg_catalog() {
        let shadow = json!({"shadowed": ["lower"]});
        let called: HashSet<String> = ["lower".to_string()].into();
        let read = catalog(Ok(reach(shadow.clone()))).0;
        let sql = "SELECT lower(title) FROM books";
        assert_eq!(reason(assistant_sql_reach_safety(sql, Dialect::Postgres, &called, &read).await), "it calls lower(), and this database also has a function named lower outside pg_catalog that the call could reach");
        assert_eq!(pg(reach(shadow.clone()), "SELECT pg_catalog.lower(title) FROM books").await, Safety::Proven);
        assert_eq!(pg(reach(shadow), "SELECT lower FROM books").await.is_proven(), false);
    }

    #[tokio::test]
    async fn a_column_whose_type_runs_extension_code_is_refused_only_when_read() {
        let types = json!({"types": [["16401", "citext", "citext", "io"]], "columns": [["books", "title", "16401", false]]});
        assert_eq!(
            reason(pg(reach(types.clone()), SQL).await),
            "it reads books.title, of type citext, whose input and output functions are outside pg_catalog"
        );
        assert_eq!(pg(reach(types.clone()), r#"SELECT id FROM "public"."books""#).await, Safety::Proven);
        assert_eq!(
            reason(pg(reach(json!({"types": [["16401", "citext", "citext", "io"]]})), "SELECT x::citext FROM t").await),
            "it names the type citext, whose input and output functions are outside pg_catalog"
        );
    }

    #[tokio::test]
    async fn a_user_operator_is_reached_by_its_symbol_unless_a_text_operator_shields_a_literal() {
        let any_op = json!({"operators": [["=", "b", "any", "any", false, false]]});
        assert_eq!(reason(pg(reach(any_op), "SELECT * FROM t WHERE a = 1").await), "it uses the operator =, which this database also defines outside pg_catalog");
        let shielded = json!({"operators": [["=", "b", ["16401"], ["16401"], true, false]]});
        assert_eq!(pg(reach(shielded), "SELECT * FROM t WHERE a = 'x'").await, Safety::Proven);
        let implicit = json!({"operators": [["<", "b", "any", "any", false, true]]});
        assert_eq!(reason(pg(reach(implicit), SQL).await), "this database sorts or compares a built-in type with the operator <, defined outside pg_catalog");
    }

    #[tokio::test]
    async fn mysql_refuses_a_view_by_name_and_a_stored_function_named_like_a_call() {
        let rows = |kind: &str, name: &str| vec![vec![json!(kind), json!("shop"), json!(name)]];
        let read = |r| catalog(Ok(r)).0;
        let my = |r, sql: &'static str, called: &[&str]| {
            let called: HashSet<String> = called.iter().map(|s| s.to_string()).collect();
            let read = read(r);
            async move { assistant_sql_reach_safety(sql, Dialect::Mysql, &called, &read).await }
        };
        assert_eq!(reason(my(rows("view", "Books"), "SELECT * FROM `shop`.`books`", &[]).await), "it may read the view shop.Books, and a view can call stored functions PPM does not check");
        assert_eq!(reason(my(rows("function", "INITCAP"), "SELECT initcap(t) FROM x", &["initcap"]).await), "it calls initcap(), and the current database has a stored function of that name");
        assert_eq!(my(rows("view", "other"), "SELECT * FROM books", &[]).await, Safety::Proven);
        assert_eq!(
            reason(my(vec![vec![json!("view"), json!(1), json!("x")]], "SELECT 1", &[]).await),
            "PPM could not read the catalog to check what it reaches (information_schema answered in an unexpected shape)"
        );
        let sent = catalog(Ok(vec![])).1;
        let _ = sent;
    }

    #[tokio::test]
    async fn a_catalog_that_cannot_be_read_or_answers_off_shape_is_never_a_proof() {
        let failing = catalog(Err("connection refused".into())).0;
        assert_eq!(reason(assistant_sql_reach_safety(SQL, Dialect::Postgres, &HashSet::new(), &failing).await), "PPM could not read the catalog to check what it reaches (connection refused)");
        assert_eq!(reason(pg(vec![], SQL).await), "PPM could not read the catalog to check what it reaches (the catalog answered no text)");
        assert_eq!(reason(pg(vec![vec![json!("{\"views\": []}")]], SQL).await), "PPM could not read the catalog to check what it reaches (the catalog's answer has no operators)");
        let bad = json!({"views": [["only", "two"]]});
        assert_eq!(reason(pg(reach(bad), SQL).await), "PPM could not read the catalog to check what it reaches (the catalog's views were not in the expected shape)");
        let many: String = (0..4_001).map(|i| format!("w{i} ")).collect();
        assert_eq!(reason(pg(reach(json!({})), &many).await), "it names too many things for PPM to check what they reach");
    }
}
