//! Whether the first page a table tab loads only reads (`tableReadProof` of `assistant-open-tab-target.ts`).
//!
//! The grid runs `SELECT … FROM <table>` as soon as the tab shows, and "table" there is any relation the catalog lists: a
//! view, a materialized view or a foreign table runs its own code on that read, on a read-only connection too (a view over
//! `pg_terminate_backend` closes another session). So the same proof `db_query` gives an unasked read is given to
//! `SELECT * FROM <table>`; what it cannot prove is refused, and the agent can put that read to the user with `db_query`,
//! which asks.
use super::{
    reach::{assistant_sql_reach_safety, CatalogReader},
    safety::{assistant_sql_safety, Safety},
};
use crate::database::{grid::Dialect as GridDialect, sqlsplit::Dialect};
use std::collections::HashSet;

/// The engine a saved connection's `type` names: MariaDB reads as MySQL.
pub(crate) fn dialect_of(kind: &str) -> (Dialect, GridDialect) {
    match kind {
        "postgres" => (Dialect::Postgres, GridDialect { postgres: true, sqlite: false }),
        "sqlite" => (Dialect::Sqlite, GridDialect { postgres: false, sqlite: true }),
        _ => (Dialect::Mysql, GridDialect { postgres: false, sqlite: false }),
    }
}

/// The statement the grid would run for the first page; the proof is given to this text.
pub(crate) fn first_page_sql(kind: &str, table: &str, schema: Option<&str>) -> String {
    let (_, grid) = dialect_of(kind);
    format!("SELECT * FROM {}", grid.qualify(table, schema))
}

/// `read` is the catalog reader on the database the tab will open.
pub(crate) async fn table_read_proof(kind: &str, table: &str, schema: Option<&str>, read: &CatalogReader) -> Safety {
    let (dialect, _) = dialect_of(kind);
    let sql = first_page_sql(kind, table, schema);
    let mut called = HashSet::new();
    let text = assistant_sql_safety(&sql, dialect, Some(&mut called));
    if !text.is_proven() {
        return text;
    }
    assistant_sql_reach_safety(&sql, dialect, &called, read).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    fn empty_catalog() -> (CatalogReader, Arc<Mutex<usize>>) {
        let reads = Arc::new(Mutex::new(0));
        let n = reads.clone();
        let rows = vec![vec![Value::String(json!({"views": null, "policies": null, "generated": null, "domains": null, "shadowed": null, "types": null, "columns": null, "operators": null}).to_string())]];
        (Arc::new(move |_| {
            *n.lock().unwrap() += 1;
            let rows = rows.clone();
            Box::pin(async move { Ok(rows) })
        }), reads)
    }

    #[test]
    fn the_first_page_is_read_the_way_each_engine_quotes_it() {
        assert_eq!(first_page_sql("postgres", "books", Some("sales")), r#"SELECT * FROM "sales"."books""#);
        assert_eq!(first_page_sql("postgres", "books", None), r#"SELECT * FROM "public"."books""#);
        assert_eq!(first_page_sql("mysql", "bo`oks", Some("shop")), "SELECT * FROM `shop`.`bo``oks`");
        assert_eq!(first_page_sql("mariadb", "books", None), "SELECT * FROM `books`");
        assert_eq!(first_page_sql("sqlite", "books", Some("ignored")), r#"SELECT * FROM "books""#);
    }

    #[tokio::test]
    async fn sqlite_is_proven_without_a_catalog_and_the_others_ask_it_once() {
        let (read, reads) = empty_catalog();
        assert_eq!(table_read_proof("sqlite", "books", None, &read).await, Safety::Proven);
        assert_eq!(*reads.lock().unwrap(), 0);
        assert_eq!(table_read_proof("postgres", "books", Some("public"), &read).await, Safety::Proven);
        // The empty answer in MySQL's shape: no view and no function.
        let none: CatalogReader = Arc::new(|_| Box::pin(async { Ok(vec![]) }));
        assert_eq!(table_read_proof("mysql", "books", None, &none).await, Safety::Proven);
        // A view of that name is refused with the reason the agent is told.
        let view: CatalogReader = Arc::new(|_| Box::pin(async { Ok(vec![vec![json!("view"), json!("shop"), json!("books")]]) }));
        assert_eq!(
            table_read_proof("mysql", "books", Some("shop"), &view).await,
            Safety::Unproven("it may read the view shop.books, and a view can call stored functions PPM does not check".into())
        );
    }
}
