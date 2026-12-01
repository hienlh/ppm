use super::{failed, model, ApplyError, Dialect, Failure, Plan};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

const SQLITE: Dialect = Dialect {
    sqlite: true,
    postgres: false,
};
fn q(name: &str) -> String {
    SQLITE.quote_ident(name)
}
fn name(v: &Value) -> &str {
    v["name"].as_str().unwrap_or("")
}

pub(super) fn reason(base: &Value, current: &Value) -> Option<String> {
    let base = model::canonical(base);
    let current = model::canonical(current);
    for c in model::columns(&current) {
        if let Some(old) = model::columns(&base).iter().find(|x| x["id"] == c["id"]) {
            let mut was = old.clone();
            was["name"] = c["name"].clone();
            if was != *c {
                return Some(format!(
                    "SQLite cannot change the column {} in place",
                    name(c)
                ));
            }
        }
    }
    for (key, what) in [
        ("primaryKey", "a primary key"),
        ("uniques", "a unique constraint"),
        ("foreignKeys", "a foreign key"),
    ] {
        if base[key] != current[key] {
            return Some(format!("SQLite cannot change {what} in place"));
        }
    }
    for c in model::columns(&current)
        .iter()
        .filter(|c| !model::columns(&base).iter().any(|old| old["id"] == c["id"]))
    {
        let n = name(c);
        let def = c["defaultValue"].as_str().unwrap_or("").trim();
        let why = if c["autoIncrement"] == true {
            format!("{n} is autoincrement")
        } else if c["notNull"] == true && def.is_empty() && c["computedExpression"].is_null() {
            format!("{n} is NOT NULL with no default")
        } else if def.starts_with('(')
            || matches!(
                def.to_ascii_lowercase().as_str(),
                "current_date" | "current_time" | "current_timestamp"
            )
        {
            format!("{n}'s default is not a constant")
        } else if c["computedStored"] == true {
            format!("{n} is a stored computed column")
        } else {
            continue;
        };
        return Some(format!("SQLite cannot add this column in place: {why}"));
    }
    None
}

pub(super) fn plan(
    db: &mut Connection,
    base: &Value,
    current: &Value,
    reason: String,
) -> Result<Plan, Failure> {
    let table = name(current);
    if table != name(base) || base["schema"] != current["schema"] {
        return Err(crate::api::bad(
            "The table editor does not rename a table; use Rename table in the tree",
        ));
    }
    let existing = db
        .prepare("SELECT lower(name) FROM sqlite_schema")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let mut temp = format!("new_{table}");
    for n in 2.. {
        if !existing.contains(&temp.to_lowercase()) {
            break;
        }
        temp = format!("new_{table}_{n}")
    }
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.savepoint()?;
    let mut out = Vec::new();
    out.push("PRAGMA foreign_keys = OFF".into());
    for (old, new) in model::renames(base, current, true) {
        let sql = format!(
            "ALTER TABLE {} RENAME COLUMN {} TO {}",
            q(table),
            q(&old),
            q(&new)
        );
        tx.execute(&sql, [])?;
        out.push(sql);
    }
    let mut m = current.clone();
    if let Some(schema) = crate::database::sqlite_catalog::get_structure(&tx, table)? {
        m["checks"] = schema["checks"].clone();
        for c in m["columns"].as_array_mut().into_iter().flatten() {
            if !c["computedExpression"].is_null()
                && model::columns(base).iter().any(|old| {
                    old["id"] == c["id"] && old["computedExpression"] == c["computedExpression"]
                })
            {
                if let Some(col) = model::columns(&schema)
                    .iter()
                    .find(|col| col["name"] == c["name"] && !col["computedExpression"].is_null())
                {
                    c["computedExpression"] = col["computedExpression"].clone();
                }
            }
        }
    }
    m["name"] = json!(temp);
    let mut create = model::create(SQLITE, &m).map_err(crate::api::bad)?;
    out.push(create.statements.remove(0));
    let mut dest = Vec::new();
    let mut src = Vec::new();
    let pk = current["primaryKey"]["columns"].as_array();
    let mut copied_rowid = false;
    for c in model::columns(current) {
        let Some(old) = model::columns(base).iter().find(|x| x["id"] == c["id"]) else {
            continue;
        };
        if c["computedExpression"]
            .as_str()
            .is_some_and(|e| !e.trim().is_empty())
        {
            continue;
        }
        let n = q(name(c));
        dest.push(n.clone());
        src.push(
            match c["defaultValue"]
                .as_str()
                .filter(|_| c["notNull"] == true && old["notNull"] != true)
            {
                Some(v) => format!("COALESCE({n}, {v})"),
                None => n,
            },
        );
        copied_rowid |= pk.is_some_and(|p| p.len() == 1 && p[0] == c["id"])
            && c["type"]
                .as_str()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("integer"));
    }
    if !copied_rowid && base["withoutRowid"] != true && current["withoutRowid"] != true {
        if let Some(alias) = ["rowid", "_rowid_", "oid"].into_iter().find(|a| {
            !model::columns(base)
                .iter()
                .chain(model::columns(current))
                .any(|c| name(c).eq_ignore_ascii_case(a))
        }) {
            dest.insert(0, alias.into());
            src.insert(0, alias.into());
        }
    }
    let mut warnings = vec![reason];
    if dest.is_empty() {
        warnings.push(format!(
            "No column of {table} is kept, so neither are its rows"
        ))
    } else {
        out.push(format!(
            "INSERT INTO {} ({}) SELECT {} FROM {}",
            q(&temp),
            dest.join(", "),
            src.join(", "),
            q(table)
        ))
    }
    if existing.contains("sqlite_sequence")
        && model::columns(current)
            .iter()
            .any(|c| c["autoIncrement"] == true)
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_sequence WHERE name=?)",
            [table],
            |r| r.get::<_, bool>(0),
        )?
    {
        let t = table.replace('\'', "''");
        let tmp = temp.replace('\'', "''");
        out.push(format!("UPDATE \"sqlite_sequence\" SET \"seq\" = max(\"seq\", (SELECT \"seq\" FROM \"sqlite_sequence\" WHERE \"name\" = '{t}')) WHERE \"name\" = '{tmp}'"));
        out.push(format!("INSERT INTO \"sqlite_sequence\" (\"name\", \"seq\") SELECT '{tmp}', \"seq\" FROM \"sqlite_sequence\" WHERE \"name\" = '{t}' AND NOT EXISTS (SELECT 1 FROM \"sqlite_sequence\" WHERE \"name\" = '{tmp}')"));
    }
    out.extend([
        format!("DROP TABLE {}", q(table)),
        "PRAGMA legacy_alter_table = ON".into(),
        format!("ALTER TABLE {} RENAME TO {}", q(&temp), q(table)),
        "PRAGMA legacy_alter_table = OFF".into(),
    ]);
    let catalog=tx.prepare("SELECT name,sql FROM sqlite_schema WHERE tbl_name=? COLLATE NOCASE AND type='index' AND sql IS NOT NULL")?.query_map([table],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<BTreeMap<_,_>>>()?;
    let generated = model::create(SQLITE, current).map_err(crate::api::bad)?;
    for (ix, sql) in current["indexes"]
        .as_array()
        .into_iter()
        .flatten()
        .zip(generated.statements.into_iter().skip(1))
    {
        let preserved = base["indexes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|x| *x == ix)
            .and_then(|x| catalog.get(name(x)));
        out.push(preserved.cloned().unwrap_or(sql));
    }
    out.extend(tx.prepare("SELECT sql FROM sqlite_schema WHERE tbl_name=? COLLATE NOCASE AND type='trigger' ORDER BY rowid")?.query_map([table],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?);
    out.push(format!("-- PPM compiles every view and trigger, which the rebuild can leave naming what {table} no longer has"));
    out.extend([
        "PRAGMA foreign_key_check".into(),
        "PRAGMA foreign_keys = ON".into(),
    ]);
    // Dropping the savepoint rolls back the temporary column renames.
    Ok(Plan {
        statements: out,
        warnings,
        rebuild: Some(table.into()),
    })
}

fn problems(db: &Connection) -> rusqlite::Result<BTreeMap<String, String>> {
    let mut failures = BTreeMap::new();
    let mut check = |sql: String, label: String| {
        if let Err(e) = db.prepare(&sql) {
            failures.insert(
                sql,
                format!("{label} would no longer work: {}", Failure::from(e).1),
            );
        }
    };
    let mut objects = db.prepare(
        "SELECT DISTINCT type,tbl_name FROM sqlite_schema WHERE type IN ('trigger','view')",
    )?;
    for pair in objects.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (ty, table) = pair?;
        let n = q(&table);
        if ty == "view" {
            check(
                format!("SELECT * FROM {n} LIMIT 0"),
                format!("The view {table}"),
            );
            continue;
        }
        let label = format!("A trigger on {table}");
        check(format!("INSERT INTO {n} DEFAULT VALUES"), label.clone());
        check(format!("DELETE FROM {n}"), label.clone());
        let cols = db
            .prepare("SELECT name FROM pragma_table_xinfo(?) WHERE hidden=0")?
            .query_map([&table], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !cols.is_empty() {
            let assignments = cols
                .iter()
                .map(|c| format!("{0} = {0}", q(c)))
                .collect::<Vec<_>>()
                .join(", ");
            check(format!("UPDATE {n} SET {assignments}"), label)
        }
    }
    Ok(failures)
}

fn orphans(db: &Connection) -> rusqlite::Result<BTreeMap<(String, String), usize>> {
    let mut counts = BTreeMap::new();
    for key in db
        .prepare("PRAGMA foreign_key_check")?
        .query_map([], |r| Ok((r.get(0)?, r.get(2)?)))?
    {
        *counts.entry(key?).or_insert(0) += 1
    }
    Ok(counts)
}

pub(super) fn apply(db: &mut Connection, table: &str, sql: &[String]) -> Result<(), ApplyError> {
    let fail = |e: rusqlite::Error| ApplyError::from(Failure::from(e));
    let foreign = sql
        .first()
        .is_some_and(|s| s == "PRAGMA foreign_keys = OFF");
    if foreign {
        db.pragma_update(None, "foreign_keys", false)
            .map_err(fail)?;
    }
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(fail)?;
    let baseline = problems(&tx).map_err(fail)?;
    let old_orphans = orphans(&tx).map_err(fail)?;
    for (i, s) in sql.iter().enumerate() {
        if s == "PRAGMA foreign_keys = OFF" || s == "PRAGMA foreign_keys = ON" {
            continue;
        }
        let problem = if s.starts_with("-- PPM compiles") {
            problems(&tx)
                .map_err(fail)?
                .into_iter()
                .find(|(k, v)| baseline.get(k) != Some(v))
                .map(|(_, v)| v)
        } else if s == "PRAGMA foreign_key_check" {
            let mut extra = Vec::new();
            for ((child, parent), n) in orphans(&tx).map_err(fail)? {
                let n = n.saturating_sub(
                    *old_orphans
                        .get(&(child.clone(), parent.clone()))
                        .unwrap_or(&0),
                );
                if n > 0 {
                    extra.push(format!(
                        "{n} {} of {child} would point at no row of {parent}",
                        if n == 1 { "row" } else { "rows" }
                    ))
                }
            }
            (!extra.is_empty()).then(|| {
                format!(
                    "Rebuilding {table} breaks foreign keys: {}",
                    extra.join("; ")
                )
            })
        } else {
            tx.execute(s, []).err().map(|e| Failure::from(e).1)
        };
        if let Some(message) = problem {
            return Err(failed(sql, Some(i), message, false, false));
        }
    }
    tx.commit()
        .map_err(|e| failed(sql, None, Failure::from(e).1, false, false))?;
    if foreign {
        db.pragma_update(None, "foreign_keys", true).map_err(fail)?;
    }
    Ok(())
}
