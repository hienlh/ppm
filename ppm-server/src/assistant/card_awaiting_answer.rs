//! The cards the user answered in words and whose answer the manager still owes: the "Answered, waiting for the manager"
//! section of Waiting on you. A typed reply takes its card out of the waiting list at once and the answer comes as a new
//! card; until it comes, this is where the user sees what they asked, when, and whether the manager was reminded or is
//! blocked. A reply leaves the list as soon as any card answers it (the manager's own or the one PPM files for it), when
//! the user closes it, or when its card was withdrawn. These cards are not counted as waiting on the user.
use rusqlite::Connection;
use serde_json::Value;

/// The most cards the section lists.
pub const AWAITING_MAX: usize = 50;

/// The answered cards with a reply no card has answered yet, the oldest reply first, each with its reply requests.
pub fn list_awaiting(db: &Connection) -> rusqlite::Result<Vec<Value>> {
    let sql = format!(
        "{} WHERE c.status!='open'
           AND NOT (c.status='dismissed' AND json_extract(c.answer_json,'$.withdrawn') IS NOT NULL)
           AND c.id IN (
             SELECT r.card_id FROM assistant_card_replies r
             WHERE r.state IN ('pending','blocked') AND r.result_card IS NULL
               AND NOT EXISTS (SELECT 1 FROM assistant_cards a WHERE json_extract(a.payload_json,'$.replyTo.replyId')=r.id))
         ORDER BY (SELECT MIN(r.created_at) FROM assistant_card_replies r WHERE r.card_id=c.id AND r.state IN ('pending','blocked')),c.rowid
         LIMIT {AWAITING_MAX}",
        crate::chat::remembered_approvals::key_join("SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key")
    );
    let mut stmt = db.prepare(&sql)?;
    let mut cards = stmt.query_map([], super::cards::render)?.collect::<rusqlite::Result<Vec<_>>>()?;
    for card in &mut cards {
        super::card_reply_requests::attach(db, card)?;
    }
    Ok(cards)
}

#[cfg(test)]
#[path = "card_awaiting_answer_tests.rs"]
mod tests;
