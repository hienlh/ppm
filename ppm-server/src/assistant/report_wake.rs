//! Durable delivery attempts, separate from the user's report-card decision.
use rusqlite::{params, Connection};

/// Returns whether another attempt remains. Exhaustion never claims successful delivery.
pub(crate) fn failed(db: &Connection, id: &str) -> rusqlite::Result<bool> {
    db.execute("UPDATE assistant_cards SET payload_json=json_set(coalesce(payload_json,'{}'),
        '$.wakeAttempts',coalesce(json_extract(payload_json,'$.wakeAttempts'),0)+1)
        WHERE id=?1 AND wake='pending'", [id])?;
    let attempts: i64 = db.query_row("SELECT coalesce(json_extract(payload_json,'$.wakeAttempts'),0)
        FROM assistant_cards WHERE id=?1", [id], |r| r.get(0))?;
    if attempts >= 3 {
        // `none` stops the legacy scheduler; the public delivery status is explicitly exhausted.
        db.execute("UPDATE assistant_cards SET wake='none',payload_json=json_set(coalesce(payload_json,'{}'),
            '$.wakeStatus','exhausted') WHERE id=?1 AND wake='pending'", params![id])?;
        return Ok(false);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn three_failures_remain_open_and_are_not_delivered() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE assistant_cards(id TEXT,wake TEXT,status TEXT,payload_json TEXT);
            INSERT INTO assistant_cards VALUES('a','pending','open','{}');").unwrap();
        assert!(failed(&db, "a").unwrap());
        assert!(failed(&db, "a").unwrap());
        assert!(!failed(&db, "a").unwrap());
        let row: (String,String,String,i64) = db.query_row("SELECT wake,status,json_extract(payload_json,'$.wakeStatus'),
            json_extract(payload_json,'$.wakeAttempts') FROM assistant_cards", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert_eq!(row, ("none".into(),"open".into(),"exhausted".into(),3));
    }
}
