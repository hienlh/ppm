use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;

pub(crate) fn existing(db: &Connection, date: &str) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT id FROM assistant_cards WHERE kind='digest' AND status='open'
         AND json_extract(CASE WHEN json_valid(payload_json) THEN payload_json END,'$.date')=?
         ORDER BY created_at DESC,rowid DESC LIMIT 1",
        [date],
        |row| row.get(0),
    ).optional()
}

pub(crate) fn create(db: &mut Connection, card: &Value, at: i64) -> crate::storage::Result<(String, bool)> {
    let date = card["payload"]["date"].as_str().ok_or("Digest date missing")?;
    let title = card["title"].as_str().ok_or("Digest title missing")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(id) = existing(&tx, date)? {
        return Ok((id, false));
    }
    let id = uuid::Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO assistant_cards(id,kind,title,payload_json,status,wake,created_at,updated_at)
         VALUES(?1,'digest',?2,?3,'open','pending',?4,?4)",
        params![id, title, card["payload"].to_string(), at],
    )?;
    tx.commit()?;
    Ok((id, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resumes_after_card_commit_before_digest_state_save() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        let payload = json!({"date":"2026-12-01","projects":[]});
        let card = json!({"kind":"digest","title":"Morning digest","payload":payload,"wake":true});
        let (first, created_first) = create(&mut db, &card, 1).unwrap();
        assert!(created_first);
        assert_eq!(existing(&db, "2026-12-01").unwrap(), Some(first.clone()));
        assert_eq!(create(&mut db, &card, 2).unwrap(), (first, false));
        let (count, wake, text): (i64, String, String) = db.query_row(
            "SELECT count(*),wake,payload_json FROM assistant_cards", [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap();
        assert_eq!(count, 1);
        assert_eq!(wake, "pending");
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), payload);
    }
}
