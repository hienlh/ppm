use super::super::grid::Dialect;
use serde_json::Value;

#[derive(Default)]
pub(super) struct Plan {
    pub statements: Vec<String>,
    pub warnings: Vec<String>,
    pub rebuild: Option<String>,
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or("")
}

pub(super) fn table_command(
    dialect: Dialect,
    live: &Value,
    kind: &str,
    new_name: &str,
) -> Result<Plan, String> {
    let table = text(live, "name");
    let schema = live["schema"].as_str();
    let qualified = dialect.qualify(table, schema);
    let mut plan = Plan {
        statements: Vec::new(),
        warnings: Vec::new(),
        rebuild: None,
    };
    let mut children = Vec::new();
    for fk in live["references"].as_array().into_iter().flatten() {
        let child = text(fk, "table");
        let child_schema = fk["schema"].as_str();
        if child == table && child_schema == schema {
            continue;
        }
        match kind {
            "drop-table" if dialect.sqlite => {
                if !children.contains(&child) {
                    children.push(child);
                }
            }
            "drop-table" => {
                let Some(name) = fk["name"].as_str().filter(|n| !n.is_empty()) else {
                    continue;
                };
                let operation = if dialect.postgres {
                    "DROP CONSTRAINT"
                } else {
                    "DROP FOREIGN KEY"
                };
                let relation = dialect.qualify(child, child_schema);
                plan.statements.push(format!(
                    "ALTER TABLE {relation} {operation} {}",
                    dialect.quote_ident(name)
                ));
                let label = child_schema
                    .filter(|s| !s.is_empty())
                    .map_or_else(|| child.into(), |s| format!("{s}.{child}"));
                plan.warnings.push(format!(
                    "Drops the foreign key {name} of {label}, which points at {table}"
                ));
            }
            "truncate-table" if dialect.sqlite => {
                let columns = fk["columns"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                let msg=match text(fk,"onDelete"){
                    "CASCADE"=>format!("Also deletes the rows of {child} that point at {table} (its foreign key on {columns} is ON DELETE CASCADE)"),
                    "SET NULL"=>format!("Sets {child}.{columns} to NULL where it points at {table} (ON DELETE SET NULL)"),
                    "SET DEFAULT"=>format!("Sets {child}.{columns} to its default where it points at {table} (ON DELETE SET DEFAULT)"),
                    _=>continue,
                };
                plan.warnings.push(msg);
            }
            _ => {}
        }
    }
    let sql = match kind {
        "drop-table" if !children.is_empty() => {
            let (verb, pronoun) = if children.len() == 1 {
                ("has a foreign key", "it")
            } else {
                ("have foreign keys", "them")
            };
            let names = children.join(", ");
            return Err(format!("{names} {verb} onto {table}: remove {pronoun} in the Structure tab first, or drop {names}"));
        }
        "drop-table" => format!("DROP TABLE {qualified}"),
        "truncate-table" if dialect.sqlite => format!("DELETE FROM {qualified}"),
        "truncate-table" => format!("TRUNCATE TABLE {qualified}"),
        "rename-table" if dialect.postgres || dialect.sqlite => format!(
            "ALTER TABLE {qualified} RENAME TO {}",
            dialect.quote_ident(new_name)
        ),
        "rename-table" => format!(
            "RENAME TABLE {qualified} TO {}",
            dialect.qualify(new_name, schema)
        ),
        _ => return Err("change.kind is not a structure change PPM knows".into()),
    };
    plan.statements.push(sql);
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn foreign_keys_are_removed_before_server_drops_but_block_sqlite_drops() {
        let table = json!({"schema":"app","name":"parent","references":[
            {"schema":"app","table":"parent","name":"self"},
            {"schema":"other","table":"child","name":"fk_parent","columns":["p"],"onDelete":"CASCADE"}
        ]});
        let pg = Dialect {
            postgres: true,
            sqlite: false,
        };
        let mysql = Dialect {
            postgres: false,
            sqlite: false,
        };
        let sqlite = Dialect {
            postgres: false,
            sqlite: true,
        };
        assert_eq!(
            table_command(pg, &table, "drop-table", "")
                .unwrap()
                .statements,
            [
                "ALTER TABLE \"other\".\"child\" DROP CONSTRAINT \"fk_parent\"",
                "DROP TABLE \"app\".\"parent\""
            ]
        );
        assert_eq!(
            table_command(mysql, &table, "drop-table", "")
                .unwrap()
                .statements,
            [
                "ALTER TABLE `other`.`child` DROP FOREIGN KEY `fk_parent`",
                "DROP TABLE `app`.`parent`"
            ]
        );
        assert_eq!(table_command(sqlite,&table,"drop-table","").err().unwrap(),"child has a foreign key onto parent: remove it in the Structure tab first, or drop child");
        assert_eq!(table_command(sqlite,&table,"truncate-table","").unwrap().warnings,["Also deletes the rows of child that point at parent (its foreign key on p is ON DELETE CASCADE)"]);
    }
}
