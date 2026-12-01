//! Which Telegram bot the Assistant talks through and which chats may use it (`telegram-bots.ts`,
//! `clawbot_paired_chats`). The bot is the `ppmbot_telegram` settings row; notifications have their own
//! (`telegram`) and their own chat list, so a chat connected for alerts can never command the Assistant.
//! Names are PPMBot's, kept so an imported install does not have to reconnect. A fresh Rust home starts
//! with no bot: the TS split of a shared bot (`ensureSplit`) has nothing to split.
use crate::notifications::{read, write};
use rusqlite::Connection;
use serde_json::{json, Value};

const BOT_ROW: &str = "ppmbot_telegram";

/// The digits before the colon. A token reissued by @BotFather keeps them; another bot's does not.
pub fn bot_id_of(token: &str) -> Option<&str> {
    let (id, _) = token.split_once(':')?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

pub fn same_bot(a: &str, b: &str) -> bool {
    bot_id_of(a).is_some() && bot_id_of(a) == bot_id_of(b)
}

/// `{bot_token, bot_username?}`; an empty token means none yet.
pub fn bot(db: &Connection) -> Value {
    let v = read(db, BOT_ROW).unwrap_or(Value::Null);
    match (v["bot_token"].as_str(), v["bot_username"].as_str()) {
        (Some(t), Some(u)) => json!({"bot_token":t,"bot_username":u}),
        (Some(t), None) => json!({"bot_token":t}),
        _ => json!({"bot_token":""}),
    }
}

pub fn token(db: &Connection) -> String {
    bot(db)["bot_token"].as_str().unwrap_or("").to_owned()
}

pub fn save_bot(db: &Connection, bot: &Value) -> rusqlite::Result<()> {
    write(db, BOT_ROW, bot)
}

/// The notification bot's token, to tell whether the two still name one bot.
pub fn notify_token(db: &Connection) -> String {
    read(db, "telegram").and_then(|v| v["bot_token"].as_str().map(str::to_owned)).unwrap_or_default()
}

/// Approve a chat in one step: the one-time connect link is its own proof of ownership.
pub fn upsert_approved_pairing(db: &Connection, chat_id: &str, user_id: &str, name: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO clawbot_paired_chats(telegram_chat_id,telegram_user_id,display_name,pairing_code,status,approved_at)
         VALUES(?1,?2,?3,NULL,'approved',unixepoch())
         ON CONFLICT(telegram_chat_id) DO UPDATE SET telegram_user_id=excluded.telegram_user_id,display_name=excluded.display_name,
           pairing_code=NULL,status='approved',approved_at=unixepoch()",
        rusqlite::params![chat_id, user_id, name],
    )
    .map(|_| ())
}

pub fn revoke_pairing(db: &Connection, chat_id: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE clawbot_paired_chats SET status='revoked' WHERE telegram_chat_id=?", [chat_id]).map(|_| ())
}

/// Every chat not revoked, as the stored rows, newest first.
pub fn list_paired(db: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare("SELECT id,telegram_chat_id,telegram_user_id,display_name,pairing_code,status,created_at,approved_at FROM clawbot_paired_chats WHERE status != 'revoked' ORDER BY created_at DESC, id")?;
    let rows = stmt
        .query_map([], |r| {
            Ok(json!({
                "id":r.get::<_,i64>(0)?,"telegram_chat_id":r.get::<_,String>(1)?,"telegram_user_id":r.get::<_,Option<String>>(2)?,
                "display_name":r.get::<_,Option<String>>(3)?,"pairing_code":r.get::<_,Option<String>>(4)?,"status":r.get::<_,String>(5)?,
                "created_at":r.get::<_,i64>(6)?,"approved_at":r.get::<_,Option<i64>>(7)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reissued_token_is_the_same_bot_another_bots_is_not() {
        assert!(same_bot("123:AAA", "123:BBB"));
        assert!(!same_bot("123:AAA", "124:AAA"));
        assert!(!same_bot("x:AAA", "x:AAA"));
        assert!(!same_bot("", ""));
    }
    #[test]
    fn pairing_is_upserted_and_revoking_hides_it() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);").unwrap();
        db.execute_batch(include_str!("../schema.sql")).unwrap();
        upsert_approved_pairing(&db, "5", "5", "Ann").unwrap();
        upsert_approved_pairing(&db, "5", "5", "Ann B").unwrap();
        let rows = list_paired(&db).unwrap();
        assert_eq!((rows.len(), rows[0]["display_name"].as_str(), rows[0]["status"].as_str()), (1, Some("Ann B"), Some("approved")));
        revoke_pairing(&db, "5").unwrap();
        assert!(list_paired(&db).unwrap().is_empty());
        upsert_approved_pairing(&db, "5", "5", "Ann").unwrap();
        assert_eq!(list_paired(&db).unwrap().len(), 1, "connecting again approves a revoked chat");
    }
    #[test]
    fn the_bot_row_defaults_to_no_token() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);").unwrap();
        assert_eq!(bot(&db), json!({"bot_token":""}));
        save_bot(&db, &json!({"bot_token":"1:x","bot_username":"b"})).unwrap();
        assert_eq!(token(&db), "1:x");
    }
}
