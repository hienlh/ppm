use super::{objects::Plan, Dialect};
use serde_json::{json, Value};
use std::collections::HashSet;

fn optional<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v[k].as_str().map(str::trim).filter(|s| !s.is_empty())
}

pub(super) fn columns(m: &Value) -> &[Value] {
    m["columns"].as_array().map(Vec::as_slice).unwrap_or(&[])
}

fn typed(v: &Value, field: &str, strings: &[&str], bools: &[&str]) -> Result<(), String> {
    for k in strings {
        if !v[k].is_null() && !v[k].is_string() {
            return Err(format!("{field}.{k} must be a string"));
        }
    }
    for k in bools {
        if v.get(k).is_some_and(|x| !x.is_boolean()) {
            return Err(format!("{field}.{k} must be true or false"));
        }
    }
    Ok(())
}

pub(super) fn validate(m: &Value, path: &str) -> Result<(), String> {
    if !m.is_object() {
        return Err(format!("{path} must be an object"));
    }
    typed(
        m,
        path,
        &["schema", "comment", "engine"],
        &["withoutRowid", "strict"],
    )?;
    if m["name"].as_str().is_none() {
        return Err(format!("{path}.name must be a string"));
    }
    let cols = m["columns"]
        .as_array()
        .ok_or_else(|| format!("{path}.columns must be an array"))?;
    let mut ids = HashSet::new();
    for (i, c) in cols.iter().enumerate() {
        let p = format!("{path}.columns[{i}]");
        if !c.is_object() {
            return Err(format!("{p} must be an object"));
        }
        if !c["identity"].is_null() && !matches!(c["identity"].as_str(), Some("always" | "default"))
        {
            return Err(format!(
                "{p}.identity must be \"always\", \"default\" or null"
            ));
        }
        for k in ["id", "name", "type"] {
            let s = c[k]
                .as_str()
                .ok_or_else(|| format!("{p}.{k} must be a string"))?;
            if k == "id" && s.trim().is_empty() {
                return Err(format!("{p}.id is required"));
            }
        }
        if !ids.insert(c["id"].as_str().unwrap()) {
            return Err(format!(
                "{path} has two items with the id {}",
                c["id"].as_str().unwrap()
            ));
        }
        for k in [
            "notNull",
            "autoIncrement",
            "unsigned",
            "zerofill",
            "computedStored",
            "sqliteAutoincrement",
        ] {
            if c.get(k).is_some_and(|x| !x.is_boolean()) {
                return Err(format!("{p}.{k} must be true or false"));
            }
        }
        for k in [
            "defaultValue",
            "computedExpression",
            "comment",
            "collation",
            "onUpdate",
        ] {
            if !c[k].is_null() && !c[k].is_string() {
                return Err(format!("{p}.{k} must be a string"));
            }
        }
    }
    for k in ["primaryKey", "indexes", "uniques", "foreignKeys", "checks"] {
        if m[k].is_null() {
            continue;
        }
        let items = if k == "primaryKey" {
            std::slice::from_ref(&m[k])
        } else {
            m[k].as_array()
                .ok_or_else(|| format!("{path}.{k} must be an array"))?
                .as_slice()
        };
        for (i, v) in items.iter().enumerate() {
            let p = if k == "primaryKey" {
                format!("{path}.{k}")
            } else {
                format!("{path}.{k}[{i}]")
            };
            if !v.is_object() {
                return Err(format!("{p} must be an object"));
            }
            typed(v, &p, &["name"], &[])?;
            if k == "checks" {
                if !v["expression"].is_string() {
                    return Err(format!("{p}.expression must be a string"));
                }
                continue;
            }
            let id = v["id"]
                .as_str()
                .ok_or_else(|| format!("{p}.id must be a string"))?;
            if id.trim().is_empty() {
                return Err(format!("{p}.id is required"));
            }
            if !ids.insert(id) {
                return Err(format!("{path} has two items with the id {id}"));
            }
            let parts = v["columns"]
                .as_array()
                .ok_or_else(|| format!("{p}.columns must be an array"))?;
            for (j, part) in parts.iter().enumerate() {
                let key = format!("{p}.columns[{j}]");
                if k != "indexes" {
                    if !part.is_string() {
                        return Err(format!("{key} must be a string"));
                    }
                    continue;
                }
                if !part.is_object() {
                    return Err(format!("{key} must be an object"));
                }
                typed(
                    part,
                    &key,
                    &["columnId", "expression", "opclass"],
                    &["descending"],
                )?;
                if part["columnId"].is_null() && part["expression"].is_null() {
                    return Err(format!("{key} must be a column or an expression"));
                }
                if part.get("nulls").is_some()
                    && !matches!(part["nulls"].as_str(), Some("first" | "last"))
                {
                    return Err(format!("{key}.nulls must be \"first\" or \"last\""));
                }
                if part.get("length").is_some() && part["length"].as_u64().unwrap_or(0) == 0 {
                    return Err(format!("{key}.length must be a positive whole number"));
                }
            }
            if k == "indexes" {
                typed(v, &p, &["where", "method"], &["unique"])?
            }
            if k == "foreignKeys" {
                typed(v, &p, &["refSchema"], &[])?;
                if !v["refTable"].is_string() {
                    return Err(format!("{p}.refTable must be a string"));
                }
                let refs = v["refColumns"]
                    .as_array()
                    .ok_or_else(|| format!("{p}.refColumns must be an array"))?;
                if let Some(j) = refs.iter().position(|s| !s.is_string()) {
                    return Err(format!("{p}.refColumns[{j}] must be a string"));
                }
                for op in ["onUpdate", "onDelete"] {
                    if !v[op].is_null()
                        && !matches!(
                            v[op].as_str(),
                            Some("NO ACTION" | "RESTRICT" | "CASCADE" | "SET NULL" | "SET DEFAULT")
                        )
                    {
                        return Err(format!("{p}.{op} must be a foreign key action"));
                    }
                }
            }
        }
    }
    Ok(())
}

pub(super) fn definition(d: Dialect, c: &Value, inline: bool) -> String {
    let mysql = !d.postgres && !d.sqlite;
    let auto = c["autoIncrement"] == true;
    let ty = c["type"].as_str().unwrap_or("").trim();
    let mut parts = vec![d.quote_ident(c["name"].as_str().unwrap_or(""))];
    let declared = if inline {
        "INTEGER"
    } else if d.postgres && auto {
        match ty.to_lowercase().as_str() {
            "bigint" | "int8" | "bigserial" => "bigserial",
            "smallint" | "int2" | "smallserial" => "smallserial",
            _ => "serial",
        }
    } else {
        ty
    };
    if !declared.is_empty() {
        parts.push(declared.into())
    }
    if mysql {
        if c["unsigned"] == true {
            parts.push("unsigned".into())
        }
        if c["zerofill"] == true {
            parts.push("zerofill".into())
        }
    }
    if !d.sqlite {
        if let Some(col) = optional(c, "collation") {
            parts.push(format!("COLLATE {col}"))
        }
    }
    let computed = optional(c, "computedExpression").map(|expr| {
        format!(
            "GENERATED ALWAYS AS ({expr}) {}",
            if d.postgres || c["computedStored"] == true {
                "STORED"
            } else {
                "VIRTUAL"
            }
        )
    });
    if !d.sqlite {
        parts.extend(computed.clone())
    }
    if inline {
        parts.push("PRIMARY KEY AUTOINCREMENT".into())
    } else if c["notNull"] == true || auto {
        parts.push("NOT NULL".into())
    } else if mysql && computed.is_none() {
        parts.push("NULL".into())
    }
    if computed.is_none() && (!auto || d.sqlite) {
        if let Some(v) = optional(c, "defaultValue") {
            parts.push(format!("DEFAULT {v}"))
        }
    }
    if d.sqlite {
        if let Some(v) = optional(c, "collation") {
            parts.push(format!("COLLATE {v}"))
        }
        parts.extend(computed);
    } else if mysql {
        if let Some(v) = optional(c, "onUpdate") {
            parts.push(format!("ON UPDATE {v}"))
        }
        if auto {
            parts.push("AUTO_INCREMENT".into())
        }
        if let Some(v) = optional(c, "comment") {
            parts.push(format!(
                "COMMENT '{}'",
                v.replace('\\', "\\\\").replace('\'', "''")
            ))
        }
    }
    parts.join(" ")
}

pub(super) fn create(d: Dialect, m: &Value) -> Result<Plan, String> {
    let name = m["name"].as_str().unwrap_or("");
    if name.trim().is_empty() {
        return Err("Table name is required".into());
    }
    let relation = d.qualify(name, m["schema"].as_str());
    if columns(m).is_empty() {
        return Err("A table needs at least one column".into());
    }
    let mut names = HashSet::new();
    let pk = m["primaryKey"]["columns"].as_array();
    let mut defs = Vec::new();
    let mut after = Vec::new();
    let mysql = !d.postgres && !d.sqlite;
    let ident = |id: &Value| {
        columns(m)
            .iter()
            .find(|c| c["id"] == *id)
            .and_then(|c| c["name"].as_str())
            .ok_or("Choose a column for every row")
    };
    let keys = |ids: &Value| -> Result<Vec<&str>, &str> {
        ids.as_array()
            .ok_or("Choose a column for every row")?
            .iter()
            .map(ident)
            .collect()
    };
    let quoted = |names: &[&str]| {
        names
            .iter()
            .map(|n| d.quote_ident(n))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut used = HashSet::new();
    let mut constraint_name = |given: Option<&str>, base: String| {
        let base = given.unwrap_or(&base).to_owned();
        let mut n = base.clone();
        for i in 1.. {
            if used.insert(if d.postgres {
                n.clone()
            } else {
                n.to_lowercase()
            }) {
                break;
            }
            n = format!("{base}_{i}");
        }
        d.quote_ident(&n)
    };
    let check = |v: &Value| {
        let prefix = optional(v, "name")
            .map(|n| format!("CONSTRAINT {} ", d.quote_ident(n)))
            .unwrap_or_default();
        format!("{prefix}CHECK ({})", v["expression"].as_str().unwrap_or(""))
    };
    let lit = |s: &str| {
        format!(
            "'{}'",
            if mysql {
                s.replace('\\', "\\\\")
            } else {
                s.into()
            }
            .replace('\'', "''")
        )
    };
    let mut inline_pk = false;
    for c in columns(m) {
        let n = c["name"].as_str().unwrap_or("").trim();
        if n.is_empty() {
            return Err("Column name is required".into());
        }
        if !names.insert(if d.postgres {
            n.into()
        } else {
            n.to_lowercase()
        }) {
            return Err(format!("There is already a column named {n}"));
        }
        if optional(c, "type").is_none() {
            return Err("Data type is required".into());
        }
        let inline = d.sqlite
            && c["autoIncrement"] == true
            && pk.is_some_and(|k| k.as_slice() == [c["id"].clone()]);
        inline_pk |= inline;
        let mut def = definition(d, c, inline);
        if d.sqlite {
            for ck in m["checks"].as_array().into_iter().flatten().filter(|ck| {
                ck["column"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(n))
            }) {
                def.push(' ');
                def.push_str(&check(ck));
            }
        }
        defs.push(def);
    }
    if let Some(pk) = pk.filter(|_| !inline_pk) {
        let keys = pk
            .iter()
            .map(|id| {
                columns(m)
                    .iter()
                    .find(|c| &c["id"] == id)
                    .and_then(|c| c["name"].as_str())
                    .map(|n| d.quote_ident(n))
                    .ok_or("Choose a column for every row")
            })
            .collect::<Result<Vec<_>, _>>()?;
        let prefix = if d.postgres {
            format!(
                "CONSTRAINT {} ",
                constraint_name(optional(&m["primaryKey"], "name"), format!("PK_{name}"))
            )
        } else {
            String::new()
        };
        defs.push(format!("{prefix}PRIMARY KEY ({})", keys.join(", ")));
    }
    for u in m["uniques"].as_array().into_iter().flatten() {
        let names = keys(&u["columns"])?;
        let own = optional(u, "name");
        let prefix = if d.sqlite && own.is_none() {
            String::new()
        } else {
            format!(
                "CONSTRAINT {} ",
                constraint_name(own, format!("UQ_{name}_{}", names.join("_")))
            )
        };
        defs.push(format!("{prefix}UNIQUE ({})", quoted(&names)));
    }
    if d.postgres {
        if let Some(v) = optional(m, "comment") {
            after.push(format!("COMMENT ON TABLE {relation} IS {}", lit(v)))
        }
        for c in columns(m) {
            if let Some(v) = optional(c, "comment") {
                after.push(format!(
                    "COMMENT ON COLUMN {relation}.{} IS {}",
                    d.quote_ident(c["name"].as_str().unwrap()),
                    lit(v)
                ))
            }
        }
    }
    for ix in m["indexes"].as_array().into_iter().flatten() {
        let mut key_names = Vec::new();
        let mut parts = Vec::new();
        for k in ix["columns"].as_array().into_iter().flatten() {
            let mut expr = if k["columnId"].is_null() {
                key_names.push("expr");
                format!(
                    "({})",
                    k["expression"]
                        .as_str()
                        .ok_or("An index needs an expression")?
                )
            } else {
                let n = ident(&k["columnId"])?;
                key_names.push(n);
                d.quote_ident(n)
            };
            if mysql {
                if let Some(len) = k["length"].as_u64() {
                    expr += &format!("({len})")
                }
            }
            if d.postgres {
                if let Some(op) = optional(k, "opclass") {
                    expr += &format!(" {op}")
                }
            }
            if k["descending"] == true {
                expr += " DESC"
            }
            if d.postgres {
                if let Some(nulls) = optional(k, "nulls") {
                    if !matches!(nulls, "first" | "last") {
                        return Err("Invalid NULL ordering".into());
                    }
                    expr += &format!(" NULLS {}", nulls.to_uppercase())
                }
            }
            parts.push(expr);
        }
        let key = constraint_name(
            optional(ix, "name"),
            format!("IX_{name}_{}", key_names.join("_")),
        );
        let method = optional(ix, "method");
        if method.is_some_and(|s| !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')) {
            return Err("Invalid index method".into());
        }
        let kind = match method {
            Some("fulltext") if mysql => "FULLTEXT ",
            Some("spatial") if mysql => "SPATIAL ",
            _ if ix["unique"] == true => "UNIQUE ",
            _ => "",
        };
        let mut stmt = format!("CREATE {kind}INDEX {key} ON {relation}");
        if d.postgres {
            if let Some(method) = method {
                stmt += &format!(" USING {method}")
            }
        }
        stmt += &format!(" ({})", parts.join(", "));
        if mysql {
            if let Some(method) = method.filter(|s| !matches!(*s, "fulltext" | "spatial")) {
                stmt += &format!(" USING {}", method.to_uppercase())
            }
        } else if let Some(w) = optional(ix, "where") {
            stmt += &format!(" WHERE {w}")
        }
        after.push(stmt);
    }
    for fk in m["foreignKeys"].as_array().into_iter().flatten() {
        let names = keys(&fk["columns"])?;
        let own = optional(fk, "name");
        let mut clause = if d.sqlite && own.is_none() {
            String::new()
        } else {
            format!(
                "CONSTRAINT {} ",
                constraint_name(own, format!("FK_{name}_{}", names.join("_")))
            )
        };
        let refs = fk["refColumns"]
            .as_array()
            .ok_or("Choose a referenced column")?
            .iter()
            .map(|v| v.as_str().ok_or("Choose a referenced column"))
            .collect::<Result<Vec<_>, _>>()?;
        let parent = d.qualify(
            fk["refTable"].as_str().ok_or("Choose a referenced table")?,
            fk["refSchema"].as_str().or(m["schema"].as_str()),
        );
        clause += &format!(
            "FOREIGN KEY ({}) REFERENCES {parent} ({})",
            quoted(&names),
            quoted(&refs)
        );
        for (field, sql) in [("onUpdate", "UPDATE"), ("onDelete", "DELETE")] {
            if let Some(act) = optional(fk, field).filter(|a| *a != "NO ACTION") {
                if !matches!(act, "CASCADE" | "RESTRICT" | "SET NULL" | "SET DEFAULT") {
                    return Err("Invalid foreign key action".into());
                }
                clause += &format!(" ON {sql} {act}");
            }
        }
        if d.sqlite {
            defs.push(clause)
        } else {
            after.push(format!("ALTER TABLE {relation} ADD {clause}"))
        }
    }
    if d.sqlite {
        defs.extend(
            m["checks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|ck| ck.get("column").is_none())
                .map(check),
        )
    }
    let mut sql = format!("CREATE TABLE {relation} (\n  {}\n)", defs.join(",\n  "));
    if d.sqlite {
        let opts = [("withoutRowid", "WITHOUT ROWID"), ("strict", "STRICT")]
            .into_iter()
            .filter(|(k, _)| m[*k] == true)
            .map(|(_, s)| s)
            .collect::<Vec<_>>();
        if !opts.is_empty() {
            sql.push(' ');
            sql.push_str(&opts.join(", "));
        }
    } else if !d.postgres {
        if let Some(engine) = optional(m, "engine") {
            if !engine
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(format!("Invalid MySQL engine {engine}"));
            }
            sql.push_str(&format!(" ENGINE={engine}"));
        }
        if let Some(v) = optional(m, "comment") {
            sql += &format!(" COMMENT={}", lit(v))
        }
    }
    after.insert(0, sql);
    Ok(Plan {
        statements: after,
        ..Plan::default()
    })
}

pub(super) fn backup(d: Dialect, live: &Value, new: &str) -> Result<Plan, String> {
    let mut model = live.clone();
    for k in ["checks", "indexes", "uniques", "foreignKeys"] {
        model[k] = json!([])
    }
    model["name"] = json!(new);
    for c in model["columns"].as_array_mut().into_iter().flatten() {
        c["id"] = c["name"].clone();
        c["notNull"] = json!(c["nullable"] == false);
        if c["autoIncrement"] == true {
            c["defaultValue"] = Value::Null;
        }
        c["autoIncrement"] = json!(false);
    }
    if model["primaryKey"].is_object() {
        model["primaryKey"]["name"] = Value::Null
    }
    let mut plan = create(d, &model)?;
    let schema = live["schema"].as_str();
    let names = columns(live)
        .iter()
        .filter(|c| optional(c, "computedExpression").is_none())
        .filter_map(|c| c["name"].as_str())
        .map(|s| d.quote_ident(s))
        .collect::<Vec<_>>()
        .join(", ");
    plan.statements.push(format!(
        "INSERT INTO {} ({names}) SELECT {names} FROM {}",
        d.qualify(new, schema),
        d.qualify(live["name"].as_str().unwrap_or(""), schema)
    ));
    Ok(plan)
}

pub(super) fn canonical(m: &Value) -> Value {
    let mut result = json!({});
    for k in ["name", "schema", "comment", "engine", "primaryKey"] {
        result[k] = m[k].clone()
    }
    for k in ["withoutRowid", "strict"] {
        result[k] = json!(m[k] == true)
    }
    for k in ["indexes", "uniques", "foreignKeys", "checks"] {
        result[k] = m.get(k).cloned().unwrap_or_else(|| json!([]))
    }
    result["columns"] = json!(columns(m)
        .iter()
        .map(|c| {
            let mut col = json!({});
            for k in [
                "id",
                "name",
                "type",
                "defaultValue",
                "computedExpression",
                "comment",
                "collation",
                "onUpdate",
                "identity",
            ] {
                col[k] = c[k].clone()
            }
            for k in [
                "notNull",
                "autoIncrement",
                "unsigned",
                "zerofill",
                "computedStored",
                "sqliteAutoincrement",
            ] {
                col[k] = json!(c[k] == true)
            }
            col
        })
        .collect::<Vec<_>>());
    result
}

pub(super) fn from_live(live: &Value, d: Dialect) -> Value {
    let mut m = live.clone();
    let id = |v: &Value| json!(format!("c:{}", v.as_str().unwrap_or("")));
    let ids = |v: &Value| {
        json!(v
            .as_array()
            .into_iter()
            .flatten()
            .map(id)
            .collect::<Vec<_>>())
    };
    for c in m["columns"].as_array_mut().into_iter().flatten() {
        c["id"] = id(&c["name"]);
        c["notNull"] = json!(c["nullable"] == false);
        if c["generated"] != true {
            c["computedExpression"] = Value::Null
        }
        if !d.postgres && !d.sqlite {
            let mut t = c["type"].as_str().unwrap_or("").trim().to_owned();
            while let Some((ty, flag)) = t.rsplit_once(' ') {
                let flag = flag.to_ascii_lowercase();
                if flag != "unsigned" && flag != "zerofill" {
                    break;
                }
                c[&flag] = json!(true);
                t = ty.trim_end().into();
            }
            c["type"] = json!(t);
        }
    }
    if m["primaryKey"].is_object() {
        m["primaryKey"]["id"] = json!("pk");
        m["primaryKey"]["columns"] = ids(&m["primaryKey"]["columns"])
    }
    m["indexes"]=json!(live["indexes"].as_array().into_iter().flatten().filter(|ix|ix["primary"]!=true&&!live["uniques"].as_array().into_iter().flatten().any(|u|if u["name"].is_null(){ix["unique"]==true&&ix["columns"]==u["columns"]}else{u["name"]==ix["name"]})).map(|ix|{
        let parts=ix["keys"].as_array().into_iter().flatten().map(|k|{
            let known=columns(live).iter().any(|c|c["name"]==k["column"]);
            let mut part=json!({"columnId":if known{id(&k["column"])}else{Value::Null},"expression":if known{Value::Null}else{k.get("expression").filter(|v|!v.is_null()).unwrap_or(&k["column"]).clone()},"descending":k["descending"]==true});
            for key in ["opclass","nulls","length"]{if !k[key].is_null(){part[key]=k[key].clone()}}
            part
        }).collect::<Vec<_>>();
        json!({"id":format!("ix:{}",ix["name"].as_str().unwrap_or("")),"name":ix["name"],"columns":parts,"unique":ix["unique"],"method":ix["method"].as_str().filter(|s|*s!="btree"),"where":ix["where"]})
    }).collect::<Vec<_>>());
    for (k, prefix) in [("uniques", "uq"), ("foreignKeys", "fk")] {
        m[k]=json!(live[k].as_array().into_iter().flatten().enumerate().map(|(i,v)|{
            let mut x=json!({"id":v["name"].as_str().map_or_else(||format!("{prefix}#{i}"),|s|format!("{prefix}:{s}")),"name":v["name"],"columns":ids(&v["columns"])});
            if k=="foreignKeys"{for field in ["refSchema","refTable","refColumns","onUpdate","onDelete"]{x[field]=v[field].clone()}}
            x
        }).collect::<Vec<_>>());
    }
    canonical(&m)
}

pub(super) fn column_change(base: &Value, old: &str, new: Option<&str>) -> Value {
    let mut m = base.clone();
    let id = json!(format!("c:{old}"));
    let self_fk = |fk: &Value| {
        fk["refTable"] == base["name"]
            && (fk["refSchema"].is_null() || fk["refSchema"] == base["schema"])
    };
    if let Some(n) = new {
        for c in m["columns"].as_array_mut().unwrap() {
            if c["id"] == id {
                c["name"] = json!(n)
            }
        }
        for fk in m["foreignKeys"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .filter(|fk| self_fk(fk))
        {
            for col in fk["refColumns"].as_array_mut().into_iter().flatten() {
                if col.as_str() == Some(old) {
                    *col = json!(n)
                }
            }
        }
        return m;
    }
    m["columns"]
        .as_array_mut()
        .unwrap()
        .retain(|c| c["id"] != id);
    if let Some(keys) = m["primaryKey"]
        .get_mut("columns")
        .and_then(Value::as_array_mut)
    {
        keys.retain(|v| v != &id);
        if keys.is_empty() {
            m["primaryKey"] = Value::Null
        }
    }
    for k in ["indexes", "uniques", "foreignKeys"] {
        if let Some(keys) = m[k].as_array_mut() {
            keys.retain_mut(|v| {
                if k == "foreignKeys" {
                    let own = self_fk(v);
                    let mut at = 0;
                    let keep = v["columns"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            c != &id && (!own || v["refColumns"][i].as_str() != Some(old))
                        })
                        .collect::<Vec<_>>();
                    v["refColumns"].as_array_mut().unwrap().retain(|_| {
                        at += 1;
                        keep[at - 1]
                    });
                    at = 0;
                    v["columns"].as_array_mut().unwrap().retain(|_| {
                        at += 1;
                        keep[at - 1]
                    });
                } else {
                    v["columns"].as_array_mut().unwrap().retain(|c| {
                        if k == "indexes" {
                            c["columnId"] != id
                        } else {
                            c != &id
                        }
                    })
                }
                !v["columns"].as_array().unwrap().is_empty()
            })
        }
    }
    m
}

pub(super) fn renames(base: &Value, current: &Value, caseless: bool) -> Vec<(String, String)> {
    let key = |s: &str| {
        if caseless {
            s.to_lowercase()
        } else {
            s.to_owned()
        }
    };
    let mut pending = columns(current)
        .iter()
        .filter_map(|n| {
            let old = columns(base)
                .iter()
                .find(|v| v["id"] == n["id"] && v["name"] != n["name"])?;
            Some((
                old["name"].as_str()?.to_owned(),
                n["name"].as_str()?.to_owned(),
            ))
        })
        .collect::<Vec<_>>();
    let mut used = columns(base)
        .iter()
        .chain(columns(current))
        .filter_map(|c| c["name"].as_str())
        .map(key)
        .collect::<HashSet<_>>();
    let mut moves = Vec::new();
    let mut counter = 0;
    while !pending.is_empty() {
        let free = pending.iter().enumerate().position(|(i, (_, to))| {
            !pending
                .iter()
                .enumerate()
                .any(|(j, (from, _))| i != j && key(from) == key(to))
        });
        if let Some(i) = free {
            moves.push(pending.remove(i));
            continue;
        }
        let parked = loop {
            counter += 1;
            let n = format!("__ppm_rename_{counter}");
            if used.insert(key(&n)) {
                break n;
            }
        };
        moves.push((std::mem::replace(&mut pending[0].0, parked.clone()), parked));
    }
    moves
}

pub(super) fn alter(
    d: Dialect,
    base: &Value,
    current: &Value,
    live: &Value,
) -> Result<Plan, String> {
    if current["schema"] != base["schema"] || current["name"] != base["name"] {
        return Err(
            "The table editor does not rename a table; use Rename table in the tree".into(),
        );
    }
    create(d, current)?;
    let base = canonical(base);
    let current = canonical(current);
    let table = d.qualify(base["name"].as_str().unwrap(), base["schema"].as_str());
    let mut statements = Vec::new();
    let mysql = !d.sqlite && !d.postgres;
    let mut warnings = Vec::new();
    let removed = |c: &Value| !columns(&current).iter().any(|n| n["id"] == c["id"]);
    for fk in live["references"].as_array().into_iter().flatten() {
        if d.sqlite || (fk["table"] == base["name"] && fk["schema"] == base["schema"]) {
            continue;
        }
        if !fk["refColumns"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|n| columns(&base).iter().any(|c| c["name"] == *n && removed(c)))
        {
            continue;
        }
        let Some(name) = optional(fk, "name") else {
            continue;
        };
        let child = fk["table"].as_str().unwrap_or("");
        statements.push(format!(
            "ALTER TABLE {} DROP {} {}",
            d.qualify(child, fk["schema"].as_str()),
            if mysql { "FOREIGN KEY" } else { "CONSTRAINT" },
            d.quote_ident(name)
        ));
        warnings.push(format!(
            "Drops the foreign key {name} of {}{child}, which points at a column this removes",
            optional(fk, "schema")
                .map(|s| format!("{s}."))
                .unwrap_or_default()
        ));
    }
    for k in ["foreignKeys", "uniques", "indexes"] {
        for obj in base[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|o| !current[k].as_array().into_iter().flatten().any(|n| n == *o))
        {
            let Some(n) = optional(obj, "name") else {
                continue;
            };
            let name = d.quote_ident(n);
            statements.push(match (k, mysql, d.sqlite) {
                ("foreignKeys", true, _) => format!("ALTER TABLE {table} DROP FOREIGN KEY {name}"),
                ("indexes" | "uniques", true, _) => format!("DROP INDEX {name} ON {table}"),
                ("indexes", _, true) => format!("DROP INDEX {name}"),
                ("indexes", _, _) => {
                    format!("DROP INDEX {}", d.qualify(n, base["schema"].as_str()))
                }
                _ => format!("ALTER TABLE {table} DROP CONSTRAINT {name}"),
            });
        }
    }
    let pk_changed = base["primaryKey"] != current["primaryKey"];
    let swap = mysql
        && pk_changed
        && current["primaryKey"].is_object()
        && columns(&current).iter().any(|c| {
            c["autoIncrement"] == true
                && base["primaryKey"]["columns"]
                    .as_array()
                    .is_some_and(|ids| ids.contains(&c["id"]))
        });
    if pk_changed && base["primaryKey"].is_object() && !swap {
        if mysql {
            statements.push(format!("ALTER TABLE {table} DROP PRIMARY KEY"))
        } else if let Some(n) = optional(&base["primaryKey"], "name") {
            statements.push(format!(
                "ALTER TABLE {table} DROP CONSTRAINT {}",
                d.quote_ident(n)
            ))
        }
    }
    for c in columns(&base) {
        if !columns(&current).iter().any(|n| n["id"] == c["id"]) {
            statements.push(format!(
                "ALTER TABLE {table} DROP COLUMN {}",
                d.quote_ident(c["name"].as_str().unwrap())
            ));
        }
    }
    for (old, new) in renames(&base, &current, !d.postgres) {
        statements.push(format!(
            "ALTER TABLE {table} RENAME COLUMN {} TO {}",
            d.quote_ident(&old),
            d.quote_ident(&new)
        ))
    }
    for c in columns(&current) {
        let Some(old) = columns(&base).iter().find(|v| v["id"] == c["id"]) else {
            continue;
        };
        let mut previous = old.clone();
        previous["name"] = c["name"].clone();
        if previous == *c {
            continue;
        }
        let name = d.quote_ident(c["name"].as_str().unwrap());
        if d.sqlite {
            return Err(format!(
                "SQLite cannot change the column {} in place",
                c["name"].as_str().unwrap()
            ));
        }
        let prefix = format!("ALTER TABLE {table} ALTER COLUMN {name}");
        let enabling = c["autoIncrement"] == true && old["autoIncrement"] != true;
        let disabling = c["autoIncrement"] != true && old["autoIncrement"] == true;
        let default = optional(c, "defaultValue").filter(|_| {
            !enabling
                && !(disabling
                    && old["identity"].is_null()
                    && old["defaultValue"] == c["defaultValue"])
        });
        if d.postgres {
            if optional(old, "computedExpression") != optional(c, "computedExpression") {
                if optional(old, "computedExpression").is_none() {
                    return Err(format!("Postgres cannot make the existing column {} a computed one; add a new column instead",c["name"].as_str().unwrap()));
                }
                statements.push(if let Some(expr) = optional(c, "computedExpression") {
                    format!("{prefix} SET EXPRESSION AS ({expr})")
                } else {
                    format!("{prefix} DROP EXPRESSION")
                });
            }
            if old["type"] != c["type"] {
                statements.push(format!(
                    "{prefix} TYPE {}{}",
                    c["type"].as_str().unwrap().trim(),
                    optional(c, "collation")
                        .map(|s| format!(" COLLATE {s}"))
                        .unwrap_or_default()
                ))
            }
            if disabling && !old["identity"].is_null() {
                statements.push(format!("{prefix} DROP IDENTITY"))
            }
            if optional(c, "computedExpression").is_none()
                && optional(old, "defaultValue") != default
            {
                statements.push(if let Some(v) = default {
                    format!("{prefix} SET DEFAULT {v}")
                } else {
                    format!("{prefix} DROP DEFAULT")
                });
            }
        }
        let not_null = c["notNull"] == true || c["autoIncrement"] == true;
        if not_null && old["notNull"] != true {
            if let Some(v) = default {
                statements.push(format!(
                    "UPDATE {table} SET {name} = {v} WHERE {name} IS NULL"
                ))
            }
        }
        if !d.postgres {
            statements.push(format!(
                "ALTER TABLE {table} CHANGE COLUMN {name} {}",
                definition(d, c, false)
            ))
        } else if (old["notNull"] == true) != not_null {
            statements.push(format!(
                "{prefix} {} NOT NULL",
                if not_null { "SET" } else { "DROP" }
            ))
        }
        if d.postgres {
            if enabling {
                statements.push(format!("{prefix} ADD GENERATED BY DEFAULT AS IDENTITY"));
                let seq = format!(
                    "pg_get_serial_sequence('{}', '{}')",
                    table.replace('\'', "''"),
                    c["name"].as_str().unwrap().replace('\'', "''")
                );
                statements.push(format!("SELECT setval({seq}, COALESCE((SELECT max({name}) FROM {table}), 0) + 1, false)"));
            }
            if optional(old, "comment") != optional(c, "comment") {
                let value = optional(c, "comment")
                    .map(|s| format!("'{}'", s.replace('\'', "''")))
                    .unwrap_or_else(|| "NULL".into());
                statements.push(format!("COMMENT ON COLUMN {table}.{name} IS {value}"));
            }
        }
    }
    for c in columns(&current) {
        if !columns(&base).iter().any(|v| v["id"] == c["id"]) {
            statements.push(format!(
                "ALTER TABLE {table} ADD COLUMN {}",
                definition(d, c, false)
            ));
            if !d.sqlite
                && c["notNull"] == true
                && optional(c, "defaultValue").is_none()
                && c["autoIncrement"] != true
                && optional(c, "computedExpression").is_none()
            {
                let column = c["name"].as_str().unwrap();
                let relation = current["name"].as_str().unwrap();
                warnings.push(if mysql{format!("{column} is NOT NULL with no default, so the rows {relation} already has get the type's zero value")}else{format!("{column} is NOT NULL with no default, so adding it fails if {relation} has rows")});
            }
        }
    }
    let list = |obj: &Value| {
        obj["columns"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| {
                columns(&current)
                    .iter()
                    .find(|c| c["id"] == *id)?
                    .get("name")?
                    .as_str()
            })
            .collect::<Vec<_>>()
    };
    if pk_changed && current["primaryKey"].is_object() {
        let pk = &current["primaryKey"];
        let cols = list(pk)
            .iter()
            .map(|n| d.quote_ident(n))
            .collect::<Vec<_>>()
            .join(", ");
        let constraint = if d.postgres {
            let default = format!("PK_{}", current["name"].as_str().unwrap());
            format!(
                "CONSTRAINT {} ",
                d.quote_ident(optional(pk, "name").unwrap_or(&default))
            )
        } else {
            String::new()
        };
        statements.push(format!(
            "ALTER TABLE {table} {}ADD {constraint}PRIMARY KEY ({cols})",
            if swap { "DROP PRIMARY KEY, " } else { "" }
        ));
    }
    for k in ["uniques", "indexes", "foreignKeys"] {
        for obj in current[k].as_array().into_iter().flatten().filter(|o| {
            !base[k]
                .as_array()
                .into_iter()
                .flatten()
                .any(|old| old == *o)
        }) {
            if k == "uniques" {
                let cols = list(obj);
                let default = format!(
                    "UQ_{}_{}",
                    current["name"].as_str().unwrap(),
                    cols.join("_")
                );
                statements.push(format!(
                    "ALTER TABLE {table} ADD CONSTRAINT {} UNIQUE ({})",
                    d.quote_ident(optional(obj, "name").unwrap_or(&default)),
                    cols.iter()
                        .map(|n| d.quote_ident(n))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            } else {
                let mut m = current.clone();
                for set in ["indexes", "foreignKeys"] {
                    m[set] = if set == k { json!([obj]) } else { json!([]) }
                }
                if let Some(statement) = create(d, &m)?.statements.pop() {
                    statements.push(statement)
                }
            }
        }
    }
    if mysql && current["engine"] != base["engine"] {
        if let Some(e) = optional(&current, "engine") {
            statements.push(format!("ALTER TABLE {table} ENGINE={e}"))
        }
    }
    if !d.sqlite && current["comment"] != base["comment"] {
        let c = optional(&current, "comment").map(|s| format!("'{}'", s.replace('\'', "''")));
        statements.push(if mysql {
            format!(
                "ALTER TABLE {table} COMMENT={}",
                c.as_deref().unwrap_or("''")
            )
        } else {
            format!(
                "COMMENT ON TABLE {table} IS {}",
                c.as_deref().unwrap_or("NULL")
            )
        });
    }
    Ok(Plan {
        statements,
        warnings,
        ..Plan::default()
    })
}
