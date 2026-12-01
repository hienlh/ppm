//! The saved connection a tool of the PPM Assistant names, when the user left it available to the AI
//! (`findAiConnection` of `assistant-db-tools.ts`). Credentials are never read here: only what the device is told.
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

/// What the Assistant knows about a saved connection it may open.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AiConnection {
    pub id: i64,
    pub name: String,
    /// `sqlite`, `postgres`, `mysql` or `mariadb`.
    pub kind: String,
    pub color: Option<String>,
}

struct Found {
    conn: AiConnection,
    ai_access: i64,
}

/// One row of either table; a table that does not exist yet holds no connection.
fn lookup(db: &Connection, by_id: bool, key: &dyn rusqlite::ToSql) -> Option<Found> {
    let field = if by_id { "id" } else { "name" };
    let server = db
        .query_row(
            &format!("SELECT id,type,name,color,ai_access FROM saved_servers WHERE {field}=?1"),
            [key],
            |r| Ok(Found { conn: AiConnection { id: r.get(0)?, kind: r.get(1)?, name: r.get(2)?, color: r.get(3)? }, ai_access: r.get(4)? }),
        )
        .optional()
        .ok()
        .flatten();
    server.or_else(|| {
        db.query_row(
            &format!("SELECT id,name,color,ai_access FROM saved_sqlite WHERE {field}=?1"),
            [key],
            |r| Ok(Found { conn: AiConnection { id: r.get(0)?, kind: "sqlite".into(), name: r.get(1)?, color: r.get(2)? }, ai_access: r.get(3)? }),
        )
        .optional()
        .ok()
        .flatten()
    })
}

fn by_name(db: &Connection, name: &str) -> Option<Found> {
    lookup(db, false, &name)
}
fn by_id(db: &Connection, id: i64) -> Option<Found> {
    lookup(db, true, &id)
}

/// `Number.isInteger` of a JSON number.
fn integer(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0).then_some(n as i64)
}

fn find_connection(db: &Connection, reference: &Value) -> Option<Found> {
    if reference.is_number() {
        return by_id(db, integer(reference)?);
    }
    let trimmed = crate::database::js_trim(reference.as_str()?);
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        // A name made of digits is still a name when no connection has that id.
        return trimmed.parse::<i64>().ok().and_then(|id| by_id(db, id)).or_else(|| by_name(db, trimmed));
    }
    by_name(db, trimmed)
}

/// The saved connection `reference` names (its id or name), when the user left it available to the AI; otherwise why not,
/// worded for the agent.
pub(crate) fn find_ai_connection(db: &Connection, reference: &Value) -> Result<AiConnection, String> {
    let Some(found) = find_connection(db, reference) else {
        return Err("No saved connection has that id or name. Call db_list_connections for the list.".into());
    };
    if found.ai_access == 0 {
        return Err(format!(
            "Connection \"{}\" is not available to the AI: \"Available to the AI chat\" is off in its settings in PPM. Ask the user to do this themselves, or to turn that setting on.",
            found.conn.name
        ));
    }
    Ok(found.conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE saved_servers(id INTEGER PRIMARY KEY, type TEXT, name TEXT, color TEXT, ai_access INTEGER);
             CREATE TABLE saved_sqlite(id INTEGER PRIMARY KEY, name TEXT, color TEXT, ai_access INTEGER);
             INSERT INTO saved_servers VALUES (2,'postgres','shop','#f00',1),(3,'mysql','hidden',NULL,0),(4,'mariadb','7',NULL,1);
             INSERT INTO saved_sqlite VALUES (1,'notes.db',NULL,1),(7,'seven','#0f0',1);",
        )
        .unwrap();
        db
    }

    #[test]
    fn an_id_or_a_name_finds_the_connection_in_either_table() {
        let db = db();
        let shop = find_ai_connection(&db, &json!(2)).unwrap();
        assert_eq!((shop.id, shop.name.as_str(), shop.kind.as_str(), shop.color.as_deref()), (2, "shop", "postgres", Some("#f00")));
        assert_eq!(find_ai_connection(&db, &json!("shop")).unwrap().id, 2);
        assert_eq!(find_ai_connection(&db, &json!("  shop ")).unwrap().id, 2);
        assert_eq!(find_ai_connection(&db, &json!("2")).unwrap().id, 2);
        assert_eq!(find_ai_connection(&db, &json!(1)).unwrap().kind, "sqlite");
        assert_eq!(find_ai_connection(&db, &json!(2.0)).unwrap().id, 2);
        assert_eq!(find_ai_connection(&db, &json!("notes.db")).unwrap().id, 1);
    }

    #[test]
    fn a_digit_name_is_an_id_first_and_a_name_when_no_connection_has_that_id() {
        let db = db();
        assert_eq!(find_ai_connection(&db, &json!("7")).unwrap().name, "seven");
        assert_eq!(find_ai_connection(&db, &json!("04")).unwrap().name, "7");
        assert_eq!(find_ai_connection(&db, &json!(4)).unwrap().name, "7");
    }

    #[test]
    fn what_is_missing_or_left_off_is_refused_in_words() {
        let db = db();
        let missing = "No saved connection has that id or name. Call db_list_connections for the list.";
        for r in [json!(99), json!(1.5), json!("nope"), json!(""), json!("  "), json!(null), json!(true), json!(["shop"]), json!("Shop")] {
            assert_eq!(find_ai_connection(&db, &r).unwrap_err(), missing, "{r}");
        }
        assert_eq!(
            find_ai_connection(&db, &json!(3)).unwrap_err(),
            "Connection \"hidden\" is not available to the AI: \"Available to the AI chat\" is off in its settings in PPM. Ask the user to do this themselves, or to turn that setting on."
        );
        // No such tables at all (a fresh database): nothing is saved.
        let empty = Connection::open_in_memory().unwrap();
        assert_eq!(find_ai_connection(&empty, &json!("shop")).unwrap_err(), missing);
    }
}
