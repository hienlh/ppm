//! Who the Assistant may talk to on Telegram (`assistant-telegram-access.ts`): a connected chat is
//! reachable only when it is private, which a send can check without an update in hand because a
//! private chat's id is its user's id. The same check gates every send, not only what arrives.
use rusqlite::Connection;

pub struct Chat {
    pub chat_id: String,
    pub user_id: String,
    pub name: String,
}

fn rows(db: &Connection) -> rusqlite::Result<Vec<Chat>> {
    let mut stmt = db.prepare(
        "SELECT telegram_chat_id, telegram_user_id, display_name FROM clawbot_paired_chats WHERE status='approved' ORDER BY created_at DESC, id",
    )?;
    let all = stmt
        .query_map([], |r| {
            let id: String = r.get(0)?;
            let name: Option<String> = r.get(2)?;
            Ok(Chat {
                user_id: r.get::<_, Option<String>>(1)?.unwrap_or_default().trim().to_owned(),
                name: name.filter(|n| !n.is_empty()).unwrap_or_else(|| format!("Chat {id}")),
                chat_id: id,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(all)
}

/// An empty user id never matches: it would equal another empty value, not a person.
fn reachable(c: &Chat) -> bool {
    !c.user_id.is_empty() && c.user_id.bytes().all(|b| b.is_ascii_digit()) && c.chat_id == c.user_id
}

/// Every connected chat the bridge may write to, newest first.
pub fn reachable_chats(db: &Connection) -> rusqlite::Result<Vec<Chat>> {
    Ok(rows(db)?.into_iter().filter(reachable).collect())
}

/// Whether a message, reply or card may be sent to this chat now. Checked before every send.
pub fn can_send_to(db: &Connection, chat_id: &str) -> rusqlite::Result<bool> {
    Ok(rows(db)?.iter().any(|c| c.chat_id == chat_id && reachable(c)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../schema.sql")).unwrap();
        db
    }
    fn pair(db: &Connection, chat: &str, user: Option<&str>, status: &str, name: Option<&str>, at: i64) {
        db.execute(
            "INSERT INTO clawbot_paired_chats(telegram_chat_id,telegram_user_id,display_name,status,created_at) VALUES(?,?,?,?,?)",
            rusqlite::params![chat, user, name, status, at],
        )
        .unwrap();
    }

    #[test]
    fn only_an_approved_private_chat_whose_id_is_its_users_is_reachable() {
        let db = db();
        pair(&db, "10", Some("10"), "approved", Some("Ann"), 1);
        pair(&db, "11", Some("12"), "approved", None, 2);
        pair(&db, "13", None, "approved", None, 3);
        pair(&db, "14", Some("14"), "pending", None, 4);
        pair(&db, "-100", Some("-100"), "approved", None, 5);
        let ids: Vec<_> = reachable_chats(&db).unwrap().into_iter().map(|c| c.chat_id).collect();
        assert_eq!(ids, ["10"]);
        assert!(can_send_to(&db, "10").unwrap());
        for no in ["11", "13", "14", "-100", "99"] {
            assert!(!can_send_to(&db, no).unwrap(), "{no}");
        }
    }
    #[test]
    fn newest_first_with_a_default_name() {
        let db = db();
        pair(&db, "1", Some("1"), "approved", Some("Old"), 1);
        pair(&db, "2", Some("2"), "approved", Some(""), 2);
        let chats = reachable_chats(&db).unwrap();
        assert_eq!((chats[0].name.as_str(), chats[1].name.as_str()), ("Chat 2", "Old"));
    }
}
