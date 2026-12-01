//! What a SQLite database holds, read from its pragmas and `sqlite_schema` (the pinned `analyser-sqlite.ts` and the table
//! reads of `sqlite.service.ts`).
use rusqlite::{Connection, OptionalExtension};

/// Names that reach the implicit rowid, in the order SQLite documents them.
pub(super) const ROWID_ALIASES: [&str; 3] = ["rowid", "_rowid_", "oid"];

pub(super) struct Described {
    pub columns: Vec<(String, String)>,
    pub row_key: Vec<String>,
    /// The rowid alias selected beside the columns, for a table without a primary key.
    pub rowid: Option<String>,
    /// Every name a key may use for the rowid: the aliases the table does not use for a column of its own.
    pub rowid_aliases: Vec<String>,
}

/// `describeTable`: a table's visible columns, its primary key in key order, and the rowid alias that addresses a row of a
/// table without one. `None` when there is no table or view by that name (the name is matched without regard to case).
pub(super) fn describe_table(db: &Connection, table: &str) -> rusqlite::Result<Option<Described>> {
    let info: Option<(String, i64)> = db
        .query_row("SELECT type, wr FROM pragma_table_list WHERE schema = 'main' AND name = ?1 COLLATE NOCASE", [table], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((kind, wr)) = info else { return Ok(None) };
    let mut stmt = db.prepare("SELECT name, type, pk, hidden FROM pragma_table_xinfo(?1) ORDER BY cid")?;
    let rows: Vec<(String, String, i64, i64)> = stmt
        .query_map([table], |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default(), r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let visible: Vec<_> = rows.into_iter().filter(|r| r.3 != 1).collect();
    let mut pk: Vec<(i64, String)> = visible.iter().filter(|r| r.2 > 0).map(|r| (r.2, r.0.clone())).collect();
    pk.sort_by_key(|(n, _)| *n);
    let names: Vec<String> = visible.iter().map(|r| r.0.to_lowercase()).collect();
    let aliases: Vec<&str> = if kind != "view" && wr != 1 { ROWID_ALIASES.iter().copied().filter(|a| !names.iter().any(|n| n == a)).collect() } else { Vec::new() };
    let rowid = if pk.is_empty() { aliases.first().map(|a| a.to_string()) } else { None };
    let row_key = if !pk.is_empty() { pk.into_iter().map(|(_, n)| n).collect() } else { rowid.iter().cloned().collect() };
    Ok(Some(Described { columns: visible.into_iter().map(|r| (r.0, r.1)).collect(), row_key, rowid, rowid_aliases: aliases.into_iter().map(String::from).collect() }))
}

fn fk_action(v: Option<String>) -> String {
    let up = v.unwrap_or_default().to_uppercase();
    if ["NO ACTION", "RESTRICT", "CASCADE", "SET NULL", "SET DEFAULT"].contains(&up.as_str()) { up } else { "NO ACTION".into() }
}

/// `sqliteListForeignKeys`: every foreign key of every table, a key written `REFERENCES parent` with no column list resolved to
/// the parent's primary key, and the parent spelled the way its table is.
pub(super) fn list_foreign_keys(db: &Connection) -> rusqlite::Result<Vec<serde_json::Value>> {
    use serde_json::json;
    let mut stmt = db.prepare(
        "SELECT m.name AS \"table\", f.id, f.seq, f.\"from\", f.\"to\", f.\"table\" AS parent, f.on_update, f.on_delete \
         FROM sqlite_schema m, pragma_foreign_key_list(m.name) f WHERE m.type = 'table' ORDER BY m.name, f.id, f.seq",
    )?;
    struct Row {
        table: String,
        id: i64,
        seq: i64,
        from: String,
        to: Option<String>,
        parent: String,
        on_update: Option<String>,
        on_delete: Option<String>,
    }
    let rows: Vec<Row> = stmt
        .query_map([], |r| Ok(Row { table: r.get(0)?, id: r.get(1)?, seq: r.get(2)?, from: r.get(3)?, to: r.get(4)?, parent: r.get(5)?, on_update: r.get(6)?, on_delete: r.get(7)? }))?
        .collect::<Result<_, _>>()?;
    let mut order: Vec<(String, i64)> = Vec::new();
    let mut groups: std::collections::HashMap<(String, i64), Vec<Row>> = std::collections::HashMap::new();
    for r in rows {
        let key = (r.table.clone(), r.id);
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(r);
    }
    let tables: std::collections::HashMap<String, String> = db
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table'")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|n| (n.to_lowercase(), n))
        .collect();
    let mut parent_pk: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    let mut out = Vec::new();
    for key in order {
        let mut list = groups.remove(&key).unwrap_or_default();
        list.sort_by_key(|r| r.seq);
        let first = &list[0];
        let implicit = list.iter().any(|r| r.to.is_none());
        let ref_columns: Vec<String> = if implicit {
            let lower = first.parent.to_lowercase();
            if !parent_pk.contains_key(&lower) {
                let cols = db
                    .prepare("SELECT name, pk FROM pragma_table_info(?1) WHERE pk > 0 ORDER BY pk")?
                    .query_map([&first.parent], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                parent_pk.insert(lower.clone(), cols);
            }
            parent_pk[&lower].clone()
        } else {
            list.iter().filter_map(|r| r.to.clone()).collect()
        };
        out.push(json!({
            "name": null, "schema": null, "table": first.table, "columns": list.iter().map(|r| r.from.clone()).collect::<Vec<_>>(),
            "refSchema": null, "refTable": tables.get(&first.parent.to_lowercase()).cloned().unwrap_or_else(|| first.parent.clone()),
            "refColumns": ref_columns, "onDelete": fk_action(first.on_delete.clone()), "onUpdate": fk_action(first.on_update.clone()),
        }));
    }
    Ok(out)
}

// ---- the CREATE statement's text: what no pragma reports ---------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Word,
    Quoted,
    Str,
    Punct,
}

#[derive(Clone)]
struct Token {
    kind: Kind,
    text: String,
    start: usize,
    end: usize,
}

fn js_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// Splits DDL into tokens, skipping whitespace and comments: only as much of SQLite's grammar as finding parentheses and
/// keywords needs. Positions are in characters of `sql`.
fn tokenize(sql: &[char]) -> Vec<Token> {
    let text = |a: usize, b: usize| sql[a..b].iter().collect::<String>();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < sql.len() {
        let c = sql[i];
        if js_space(c) {
            i += 1;
            continue;
        }
        if c == '-' && sql.get(i + 1) == Some(&'-') {
            i = sql[i..].iter().position(|x| *x == '\n').map_or(sql.len(), |n| i + n + 1);
            continue;
        }
        if c == '/' && sql.get(i + 1) == Some(&'*') {
            i = (i + 2..sql.len().saturating_sub(1)).find(|&j| sql[j] == '*' && sql[j + 1] == '/').map_or(sql.len(), |j| j + 2);
            continue;
        }
        if matches!(c, '\'' | '"' | '`' | '[') {
            let closer = if c == '[' { ']' } else { c };
            let mut j = i + 1;
            while j < sql.len() {
                if sql[j] == closer {
                    if closer != ']' && sql.get(j + 1) == Some(&closer) {
                        j += 2;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            let end = (j + 1).min(sql.len());
            tokens.push(Token { kind: if c == '\'' { Kind::Str } else { Kind::Quoted }, text: text(i, end), start: i, end });
            i = j + 1;
            continue;
        }
        let word = |x: char| x.is_ascii_alphanumeric() || x == '_' || x == '$' || x as u32 >= 0x80;
        if word(c) {
            let mut j = i;
            while j < sql.len() && word(sql[j]) {
                j += 1;
            }
            tokens.push(Token { kind: Kind::Word, text: text(i, j), start: i, end: j });
            i = j;
            continue;
        }
        tokens.push(Token { kind: Kind::Punct, text: c.to_string(), start: i, end: i + 1 });
        i += 1;
    }
    tokens
}

fn closing_paren(tokens: &[Token], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (k, t) in tokens.iter().enumerate().skip(open) {
        if t.text == "(" {
            depth += 1;
        } else if t.text == ")" {
            depth -= 1;
            if depth == 0 {
                return Some(k);
            }
        }
    }
    None
}

fn is_word(t: Option<&Token>, word: &str) -> bool {
    t.is_some_and(|t| t.kind == Kind::Word && t.text.to_uppercase() == word)
}

fn unquote(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(q @ ('"' | '`')) => {
            let inner: String = text.chars().skip(1).take(text.chars().count().saturating_sub(2)).collect();
            inner.replace(&format!("{q}{q}"), &q.to_string())
        }
        Some('[') => text.chars().skip(1).take(text.chars().count().saturating_sub(2)).collect(),
        _ => text.to_string(),
    }
}

fn slice(sql: &[char], a: usize, b: usize) -> String {
    sql[a.min(sql.len())..b.min(sql.len()).max(a.min(sql.len()))].iter().collect()
}

/// A `CREATE TABLE` body's entries, columns and table constraints, as token ranges split at the top-level commas.
fn table_body_entries(tokens: &[Token]) -> Vec<(usize, usize)> {
    let Some(open) = tokens.iter().position(|t| t.text == "(") else { return vec![] };
    let Some(close) = closing_paren(tokens, open) else { return vec![] };
    let mut entries = Vec::new();
    let mut from = open + 1;
    let mut depth = 0i32;
    for k in open + 1..close {
        match tokens[k].text.as_str() {
            "(" => depth += 1,
            ")" => depth -= 1,
            "," if depth == 0 => {
                entries.push((from, k));
                from = k + 1;
            }
            _ => {}
        }
    }
    entries.push((from, close));
    entries
}

/// The column entries of a table body: the ones that do not open with a table constraint's word.
fn column_entries(tokens: &[Token]) -> Vec<(usize, usize)> {
    table_body_entries(tokens)
        .into_iter()
        .filter(|(start, _)| {
            tokens.get(*start).is_some_and(|name| name.kind != Kind::Punct && !(name.kind == Kind::Word && ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"].contains(&name.text.to_uppercase().as_str())))
        })
        .collect()
}

/// Every `CHECK (…)` in a `CREATE TABLE`; a column constraint says which column declares it.
fn extract_checks(create: &str) -> Vec<serde_json::Value> {
    use serde_json::json;
    let sql: Vec<char> = create.chars().collect();
    let tokens = tokenize(&sql);
    let columns = column_entries(&tokens);
    let mut checks = Vec::new();
    let mut k = 0;
    while k < tokens.len() {
        if !is_word(tokens.get(k), "CHECK") || tokens.get(k + 1).map(|t| t.text.as_str()) != Some("(") {
            k += 1;
            continue;
        }
        let Some(close) = closing_paren(&tokens, k + 1) else { break };
        let named = if k >= 2 && is_word(tokens.get(k - 2), "CONSTRAINT") { tokens.get(k - 1) } else { None };
        let entry = columns.iter().find(|(start, end)| *start < k && k < *end);
        let mut check = json!({"name": named.map(|t| unquote(&t.text)), "expression": slice(&sql, tokens[k + 1].end, tokens[close].start).trim()});
        if let Some((start, _)) = entry {
            check["column"] = json!(unquote(&tokens[*start].text));
        }
        checks.push(check);
        k = close + 1;
    }
    checks
}

/// The expression of every generated column, by lowercased column name.
fn extract_generated(create: &str) -> std::collections::HashMap<String, String> {
    let sql: Vec<char> = create.chars().collect();
    let tokens = tokenize(&sql);
    let mut found = std::collections::HashMap::new();
    for (start, end) in column_entries(&tokens) {
        let mut level = 0i32;
        for k in start + 1..end {
            let t = &tokens[k];
            if t.text == "(" {
                level += 1;
            } else if t.text == ")" {
                level -= 1;
            } else if level == 0 && is_word(Some(t), "AS") && tokens.get(k + 1).map(|n| n.text.as_str()) == Some("(") {
                if let Some(expr_end) = closing_paren(&tokens, k + 1) {
                    found.insert(unquote(&tokens[start].text).to_lowercase(), slice(&sql, tokens[k + 1].end, tokens[expr_end].start).trim().to_string());
                }
                break;
            }
        }
    }
    found
}

/// What only the text says about each column, by lowercased name: its collation and whether its key is AUTOINCREMENT.
fn extract_column_text(create: &str) -> std::collections::HashMap<String, (Option<String>, bool)> {
    let sql: Vec<char> = create.chars().collect();
    let tokens = tokenize(&sql);
    let mut found = std::collections::HashMap::new();
    for (start, end) in column_entries(&tokens) {
        let mut info: (Option<String>, bool) = (None, false);
        let mut level = 0i32;
        for k in start + 1..end {
            let t = &tokens[k];
            if t.text == "(" {
                level += 1;
            } else if t.text == ")" {
                level -= 1;
            } else if level != 0 {
                continue;
            } else if is_word(Some(t), "COLLATE") && k + 1 < end {
                info.0 = Some(tokens[k + 1].text.clone());
            } else if is_word(Some(t), "AUTOINCREMENT") {
                info.1 = true;
            }
        }
        found.insert(unquote(&tokens[start].text).to_lowercase(), info);
    }
    found
}

/// The key list and `WHERE` of a `CREATE INDEX`: expression entries are only in the text.
fn parse_create_index(create: &str) -> Option<(Vec<String>, Option<String>)> {
    let sql: Vec<char> = create.chars().collect();
    let tokens = tokenize(&sql);
    let on = tokens.iter().position(|t| is_word(Some(t), "ON"))?;
    let open = tokens.iter().enumerate().position(|(k, t)| k > on && t.text == "(")?;
    let close = closing_paren(&tokens, open)?;
    let mut columns = Vec::new();
    let mut from = tokens[open].end;
    let mut depth = 0i32;
    for k in open + 1..close {
        let t = &tokens[k];
        if t.text == "(" {
            depth += 1;
        } else if t.text == ")" {
            depth -= 1;
        } else if t.text == "," && depth == 0 {
            columns.push(slice(&sql, from, t.start).trim().to_string());
            from = t.end;
        }
    }
    columns.push(slice(&sql, from, tokens[close].start).trim().to_string());
    let filter = if is_word(tokens.get(close + 1), "WHERE") {
        let rest = slice(&sql, tokens[close + 1].end, sql.len()).trim().to_string();
        let rest = regex::Regex::new(r";\s*$").unwrap().replace(&rest, "").into_owned();
        Some(rest)
    } else {
        None
    };
    Some((columns, filter))
}

/// An expression key part as written in `CREATE INDEX`, less the `ASC`/`DESC` the pragma already reports.
fn strip_direction(part: Option<&String>) -> Option<String> {
    part.map(|p| regex::Regex::new(r"(?i)\s+(ASC|DESC)\s*$").unwrap().replace(p, "").trim().to_string())
}

// ---- what the tree and the structure panel read ------------------------------------------------------------------------------

use serde_json::{json, Value};

/// `sqliteListObjects`.
pub(super) fn list_objects(db: &Connection) -> rusqlite::Result<Value> {
    let mut stmt = db.prepare(
        "SELECT type, name, tbl_name FROM sqlite_schema WHERE type IN ('table', 'view', 'trigger') AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
    )?;
    let objects: Vec<Value> = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|(kind, name, table)| if kind == "trigger" { json!({"schema": null, "name": name, "kind": "trigger", "table": table}) } else { json!({"schema": null, "name": name, "kind": kind}) })
        .collect();
    Ok(json!({"schemas": [], "objects": objects}))
}

/// `sqliteListColumns`.
pub(super) fn list_columns(db: &Connection) -> rusqlite::Result<Value> {
    let mut stmt = db.prepare(
        "SELECT m.name AS tbl, p.name AS name, p.type AS type FROM sqlite_schema m JOIN pragma_table_xinfo(m.name) p \
         WHERE m.type IN ('table', 'view') AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\' AND p.hidden <> 1 ORDER BY m.name, p.cid",
    )?;
    let rows = stmt
        .query_map([], |r| Ok(json!({"schema": null, "table": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "type": r.get::<_, Option<String>>(2)?.unwrap_or_default()})))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Value::Array(rows))
}

fn rowid_alias(db: &Connection, table: &str) -> rusqlite::Result<Option<String>> {
    let key: Option<String> = db.query_row("SELECT name FROM pragma_table_info(?1) WHERE pk > 0", [table], |r| r.get(0)).optional()?;
    let Some(key) = key else { return Ok(None) };
    let has_pk_index: Option<i64> = db.query_row("SELECT 1 FROM pragma_index_list(?1) WHERE origin = 'pk'", [table], |r| r.get(0)).optional()?;
    Ok(if has_pk_index.is_some() { None } else { Some(key) })
}

/// The foreign keys of `list_foreign_keys` that `keep` selects: a table's own (`references` false) or those pointing at it.
fn foreign_keys_for(all: &[Value], table: &str, incoming: bool) -> Vec<Value> {
    all.iter()
        .filter(|fk| {
            if incoming {
                fk["refTable"].as_str().is_some_and(|t| t.to_lowercase() == table.to_lowercase())
            } else {
                fk["table"].as_str() == Some(table)
            }
        })
        .cloned()
        .collect()
}

/// `sqliteGetStructure`: one table or view in full, or `None`.
pub(super) fn get_structure(db: &Connection, table: &str) -> rusqlite::Result<Option<Value>> {
    let obj: Option<(String, String, Option<String>)> = db
        .query_row("SELECT type, name, sql FROM sqlite_schema WHERE type IN ('table', 'view') AND name = ?1 COLLATE NOCASE", [table], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((obj_type, name, create)) = obj else { return Ok(None) };
    struct Col {
        name: String,
        ty: String,
        notnull: i64,
        default: Option<String>,
        pk: i64,
        hidden: i64,
    }
    let cols: Vec<Col> = db
        .prepare("SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo(?1) ORDER BY cid")?
        .query_map([&name], |r| Ok(Col { name: r.get(0)?, ty: r.get::<_, Option<String>>(1)?.unwrap_or_default(), notnull: r.get(2)?, default: r.get(3)?, pk: r.get(4)?, hidden: r.get(5)? }))?
        .collect::<Result<_, _>>()?;
    let visible: Vec<&Col> = cols.iter().filter(|c| c.hidden != 1).collect();
    let info: Option<(i64, i64)> = db.query_row("SELECT wr, strict FROM pragma_table_list WHERE schema = 'main' AND name = ?1", [&name], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let without_rowid = info.is_some_and(|i| i.0 == 1);
    let strict = info.is_some_and(|i| i.1 == 1);
    let is_view = obj_type == "view";
    let mut pk: Vec<(i64, String)> = visible.iter().filter(|c| c.pk > 0).map(|c| (c.pk, c.name.clone())).collect();
    pk.sort_by_key(|(n, _)| *n);
    let pk_cols: Vec<String> = pk.into_iter().map(|(_, n)| n).collect();

    struct Ix {
        name: String,
        unique: i64,
        origin: String,
    }
    let index_list: Vec<Ix> = if is_view {
        vec![]
    } else {
        db.prepare("SELECT name, \"unique\", origin, partial FROM pragma_index_list(?1)")?
            .query_map([&name], |r| Ok(Ix { name: r.get(0)?, unique: r.get(1)?, origin: r.get(2)? }))?
            .collect::<Result<_, _>>()?
    };
    let mut indexes: Vec<Value> = Vec::new();
    for ix in &index_list {
        let keys: Vec<(i64, Option<String>, i64)> = db
            .prepare("SELECT cid, name, \"desc\" FROM pragma_index_xinfo(?1) WHERE key = 1 ORDER BY seqno")?
            .query_map([&ix.name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        let ddl: Option<Option<String>> = db.query_row("SELECT sql FROM sqlite_schema WHERE type = 'index' AND name = ?1", [&ix.name], |r| r.get(0)).optional()?;
        let parsed = ddl.flatten().and_then(|sql| parse_create_index(&sql));
        let columns: Vec<String> = keys
            .iter()
            .enumerate()
            .map(|(n, (cid, kname, _))| {
                kname.clone().or_else(|| if *cid == -2 { strip_direction(parsed.as_ref().and_then(|p| p.0.get(n))) } else { None }).unwrap_or_else(|| if *cid == -1 { "rowid".into() } else { "<expression>".into() })
            })
            .collect();
        indexes.push(json!({
            "name": ix.name, "columns": columns,
            "keys": keys.iter().enumerate().map(|(n, (_, kname, desc))| json!({"column": kname, "expression": if kname.is_none() { json!(columns[n]) } else { Value::Null }, "descending": *desc == 1})).collect::<Vec<_>>(),
            "unique": ix.unique == 1, "primary": ix.origin == "pk", "where": parsed.as_ref().and_then(|p| p.1.clone()), "method": null,
        }));
    }
    let alias = if is_view { None } else { rowid_alias(db, &name)? };
    let shadowed: Vec<String> = visible.iter().map(|c| c.name.to_lowercase()).collect();
    let rowid = if !is_view && !without_rowid && pk_cols.is_empty() { ROWID_ALIASES.iter().find(|a| !shadowed.iter().any(|s| s == *a)).map(|a| a.to_string()) } else { None };
    let generated = create.as_ref().filter(|_| !is_view && visible.iter().any(|c| c.hidden == 2 || c.hidden == 3)).map(|sql| extract_generated(sql));
    let column_text = create.as_ref().filter(|_| !is_view).map(|sql| extract_column_text(sql));
    let (outgoing, incoming) = if is_view {
        (vec![], vec![])
    } else {
        let all = list_foreign_keys(db)?;
        (foreign_keys_for(&all, &name, false), foreign_keys_for(&all, &name, true))
    };
    let columns_json: Vec<Value> = visible
        .iter()
        .map(|c| {
            let is_alias = alias.as_deref() == Some(c.name.as_str());
            let text = column_text.as_ref().and_then(|m| m.get(&c.name.to_lowercase()));
            let gen = c.hidden == 2 || c.hidden == 3;
            let mut v = json!({
                "name": c.name, "type": c.ty, "nullable": c.notnull == 0 && !is_alias, "defaultValue": c.default, "comment": null,
                "autoIncrement": is_alias, "generated": gen,
                "computedExpression": if gen { generated.as_ref().and_then(|m| m.get(&c.name.to_lowercase())).map_or(Value::Null, |e| json!(e)) } else { Value::Null },
                "collation": text.and_then(|t| t.0.clone()),
            });
            if gen {
                v["computedStored"] = json!(c.hidden == 3);
            }
            if is_alias && text.is_some_and(|t| t.1) {
                v["sqliteAutoincrement"] = json!(true);
            }
            v
        })
        .collect();
    let uniques: Vec<Value> = indexes
        .iter()
        .filter(|ix| index_list.iter().find(|l| Some(l.name.as_str()) == ix["name"].as_str()).is_some_and(|l| l.origin == "u"))
        .map(|ix| json!({"name": null, "columns": ix["columns"]}))
        .collect();
    let mut out = json!({
        "schema": null, "name": name, "kind": if is_view { "view" } else { "table" }, "columns": columns_json,
        "primaryKey": if pk_cols.is_empty() { Value::Null } else { json!({"name": null, "columns": pk_cols}) },
        "foreignKeys": outgoing, "references": incoming, "indexes": indexes, "uniques": uniques,
        "checks": if is_view { vec![] } else { create.as_deref().map(extract_checks).unwrap_or_default() },
        "comment": null,
        "rowKey": if !pk_cols.is_empty() { json!(pk_cols) } else if let Some(r) = &rowid { json!([r]) } else { json!([]) },
        "rowKeyIsRowid": pk_cols.is_empty() && rowid.is_some(),
    });
    if !is_view {
        out["withoutRowid"] = json!(without_rowid);
        out["strict"] = json!(strict);
    }
    Ok(Some(out))
}

/// `sqliteObjectSql`: the CREATE text of a table, view or trigger as SQLite stored it, a table's indexes after it.
pub(super) fn object_sql(db: &Connection, kind: &str, name: &str) -> rusqlite::Result<Option<String>> {
    if !["table", "view", "trigger"].contains(&kind) {
        return Ok(None);
    }
    let row: Option<(String, Option<String>)> = db.query_row("SELECT name, sql FROM sqlite_schema WHERE type = ?1 AND name = ?2 COLLATE NOCASE", [kind, name], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((real, Some(sql))) = row else { return Ok(None) };
    let mut out = vec![format!("{sql};")];
    if kind == "table" {
        let indexes: Vec<String> = db
            .prepare("SELECT sql FROM sqlite_schema WHERE type = 'index' AND tbl_name = ?1 AND sql IS NOT NULL ORDER BY name")?
            .query_map([&real], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        out.extend(indexes.into_iter().map(|s| format!("{s};")));
    }
    Ok(Some(out.join("\n")))
}
