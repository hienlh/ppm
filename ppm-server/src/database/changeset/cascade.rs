use super::*;
use std::collections::{BTreeMap, HashSet};

struct Edge {
    child: String,
    parent: String,
    from: Vec<String>,
    to: Vec<String>,
    cascades: bool,
}

fn catalog(db: &Connection) -> Result<Vec<Edge>, Failure> {
    let mut stmt = db.prepare(
        r#"SELECT m.name,f.id,f."from",COALESCE(f."to",pk.name),p.name,f.on_delete
        FROM sqlite_schema m JOIN pragma_foreign_key_list(m.name) f
        JOIN sqlite_schema p ON p.type='table' AND p.name=f."table" COLLATE NOCASE
        LEFT JOIN pragma_table_info(p.name) pk ON pk.pk=f.seq+1
        WHERE m.type='table' ORDER BY m.name,f.id,f.seq"#,
    )?;
    let mut cursor = stmt.query([])?;
    let mut groups = BTreeMap::<(String, i64), Edge>::new();
    while let Some(r) = cursor.next()? {
        let child: String = r.get(0)?;
        let parent = r.get(4)?;
        let on_delete: String = r.get(5)?;
        let edge = groups
            .entry((child.clone(), r.get(1)?))
            .or_insert_with(|| Edge {
                child,
                parent,
                from: vec![],
                to: vec![],
                cascades: on_delete == "CASCADE",
            });
        edge.from.push(r.get(2)?);
        edge.to.push(r.get(3)?);
    }
    Ok(groups.into_values().collect())
}

fn discover(
    edges: &[Edge],
    parent: &str,
    path: &mut Vec<usize>,
    seen: &mut HashSet<String>,
    out: &mut Vec<Vec<usize>>,
) {
    for (i, edge) in edges.iter().enumerate().filter(|(_, e)| e.parent == parent) {
        if out.len() >= 200 {
            return;
        }
        if !seen.insert(edge.child.clone()) {
            continue;
        }
        path.push(i);
        out.push(path.clone());
        if path.len() < 10 {
            discover(edges, &edge.child, path, seen, out);
        }
        path.pop();
        seen.remove(&edge.child);
    }
}

fn columns(names: &[String]) -> String {
    names
        .iter()
        .map(|s| quote(s))
        .collect::<Vec<_>>()
        .join(", ")
}

fn statement(root: &str, edges: &[Edge], path: &[usize], keys: &[&Change]) -> Change {
    let mut params = vec![];
    let prefix = format!("DELETE FROM {} WHERE ", quote(root));
    let conditions = keys
        .iter()
        .map(|change| {
            let sql = change
                .sql
                .strip_prefix(&prefix)
                .expect("delete generated for this table");
            params.extend_from_slice(&change.params);
            if keys.len() > 1 {
                format!("({sql})")
            } else {
                sql.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" OR ");
    let first = &edges[path[0]];
    let mut subquery = format!(
        "SELECT {} FROM {} WHERE {conditions}",
        columns(&first.to),
        quote(root)
    );
    for (i, &index) in path.iter().enumerate() {
        let edge = &edges[index];
        let mut tuple = columns(&edge.from);
        if edge.from.len() > 1 {
            tuple = format!("({tuple})");
        }
        let filter = format!("FROM {} WHERE {tuple} IN ({subquery})", quote(&edge.child));
        subquery = if let Some(next) = path.get(i + 1) {
            format!("SELECT {} {filter}", columns(&edges[*next].to))
        } else {
            format!("DELETE {filter}")
        };
    }
    Change {
        sql: subquery,
        params,
        kind: "cascaded",
    }
}

pub(super) fn prepare(
    db: &Connection,
    body: &Value,
    mut normal: Vec<Change>,
) -> Result<(Vec<Change>, Vec<Value>), Failure> {
    let root = body["table"].as_str().unwrap_or_default();
    let selected = list(body, "cascade")?;
    let deletes: Vec<_> = normal.iter().filter(|c| c.kind == "deleted").collect();
    let mut paths = vec![];
    let edges = if deletes.is_empty() {
        vec![]
    } else {
        catalog(db)?
    };
    discover(
        &edges,
        root,
        &mut vec![],
        &mut HashSet::from([root.to_owned()]),
        &mut paths,
    );
    let mut groups = BTreeMap::<&str, Vec<Vec<usize>>>::new();
    for path in paths {
        groups
            .entry(&edges[*path.last().unwrap()].child)
            .or_default()
            .push(path);
    }
    let mut picked = HashSet::new();
    for r in selected {
        let table = r["table"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("Every cascade entry needs a table"))?;
        if !groups.contains_key(table) || r["schema"].as_str().is_some_and(|s| !s.is_empty()) {
            return Err(bad(format!(
                "\"{table}\" does not point at the rows being deleted"
            )));
        }
        picked.insert(table);
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups
        .sort_by_key(|(_, paths)| std::cmp::Reverse(paths.iter().map(Vec::len).max().unwrap_or(0)));
    let mut changes = vec![];
    let mut refs = vec![];
    for (child, paths) in groups {
        let mut scripts = vec![];
        let mut chains = vec![];
        let mut cascades = true;
        for path in paths {
            let mut chain: Vec<_> = path
                .iter()
                .rev()
                .map(|&i| edges[i].child.as_str())
                .collect();
            chain.push(root);
            chains.push(chain);
            cascades &= path.iter().all(|&i| edges[i].cascades);
            for keys in deletes.chunks(500) {
                let c = statement(root, &edges, &path, keys);
                scripts.push(format!("{};", display(db, &c)?));
                if picked.contains(child) {
                    changes.push(c);
                }
            }
        }
        refs.push(json!({"schema":null,"table":child,"paths":chains,"cascadesInDb":cascades,"script":scripts.join("\n")}));
    }
    changes.append(&mut normal);
    Ok((changes, refs))
}
