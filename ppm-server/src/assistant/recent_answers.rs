//! Read-only, metadata-only answer history for attention. No card body or tool arguments.
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub(crate) fn hours(args: &Value) -> Result<i64, String> {
    match args.get("answeredHours") {
        None => Ok(24),
        Some(v) => v.as_i64().filter(|h| (1..=168).contains(h))
            .ok_or_else(|| "answeredHours must be an integer from 1 to 168.".into()),
    }
}

pub(crate) fn list(db: &Connection, now: i64, hours: i64, project: Option<&str>) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare(&crate::chat::remembered_approvals::key_join(
        "SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key
         WHERE c.status IN ('answered','resolved','dismissed') AND json_extract(c.answer_json,'$.by')='user'
         AND json_extract(c.answer_json,'$.at')>=?1 AND json_extract(c.answer_json,'$.at')<=?2
         AND (?3 IS NULL OR coalesce(p.name,json_extract(c.payload_json,'$.projectName'))=?3)
         ORDER BY json_extract(c.answer_json,'$.at') DESC,c.id LIMIT 21"))?;
    let cards = stmt.query_map(params![now - hours * 3_600_000, now, project], super::cards::render)?;
    cards.map(|row| row.map(|c| json!({
        "cardId":c["id"], "kind":c["kind"], "project":c["projectName"],
        "outcome":super::card_notes::listener::outcome(&c),
        "answeredAt":c["answer"]["at"],
    }))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metadata_history_filters_time_project_and_user_without_exposing_text() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute_batch("CREATE TABLE projects(path TEXT,name TEXT); INSERT INTO projects VALUES('/p','p'),('/q','q');").unwrap();
        for (id,kind,status,by,project,at) in [
            ("r","rules_change","answered","user","/p",10_000_000),
            ("q","question","answered","user","/p",10_000_001),
            ("a","approval","answered","user","/q",10_000_002),
            ("auto","rules_change","resolved","ppm","/p",10_000_003),
            ("old","approval","answered","user","/p",1),
        ] {
            db.execute("INSERT INTO assistant_cards(id,kind,status,project_key,title,body,answer_json,created_at,updated_at)
                VALUES(?1,?2,?3,?4,'private title','private body',?5,1,1)",
                params![id,kind,status,project,json!({"by":by,"at":at,"note":"Change approved"}).to_string()]).unwrap();
        }
        let rows = list(&db, 10_000_010, 1, Some("p")).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["cardId"], "q");
        assert_eq!(rows[1]["outcome"], "approved");
        assert!(!serde_json::to_string(&rows).unwrap().contains("private"));
        assert_eq!(list(&db,10_000_010,1,None).unwrap().len(),3);
    }
    #[test]
    fn bounded_hours() {
        assert_eq!(hours(&json!({})).unwrap(), 24);
        assert_eq!(hours(&json!({"answeredHours":6})).unwrap(), 6);
        for value in [json!(0), json!(169), json!(1.5), json!("6")] {
            assert!(hours(&json!({"answeredHours":value})).is_err());
        }
    }
}
