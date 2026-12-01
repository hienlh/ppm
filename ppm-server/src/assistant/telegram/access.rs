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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A group or supergroup: refused whoever writes.
    NotPrivate,
    /// Never connected, or revoked.
    NotConnected,
    /// Connected before PPM recorded who connected it: has to be connected again.
    Reconnect,
    /// Someone other than the person who connected the chat.
    WrongUser,
}

impl Refusal {
    /// What a refused chat is told, once. Plain text that names nothing about this PPM.
    pub fn text(self) -> &'static str {
        match self {
            Self::NotPrivate => "PPM Assistant only answers in a private chat with the person who connected it.",
            Self::NotConnected => "This chat is not connected to PPM Assistant. In PPM, open <b>Settings → PPM Assistant → Telegram</b> and tap <b>Connect Telegram</b>.",
            Self::Reconnect => "This chat was connected by an older PPM. Please reconnect it from <b>Settings → PPM Assistant → Telegram</b>.",
            Self::WrongUser => "Only the person who connected this chat can use PPM Assistant here.",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::NotPrivate => "not-private",
            Self::NotConnected => "not-connected",
            Self::Reconnect => "reconnect",
            Self::WrongUser => "wrong-user",
        }
    }
}

/// Whether what arrived from `from` in `chat` may reach the Assistant: the chat is private, connected and not
/// revoked, and the person writing is the one who connected it.
pub fn check_access(db: &Connection, chat: &serde_json::Value, from: &serde_json::Value) -> rusqlite::Result<Result<(), Refusal>> {
    if !chat.is_object() {
        return Ok(Err(Refusal::NotConnected));
    }
    if chat["type"] != "private" {
        return Ok(Err(Refusal::NotPrivate));
    }
    let id = chat["id"].to_string();
    let Some(connected) = rows(db)?.into_iter().find(|c| c.chat_id == id) else { return Ok(Err(Refusal::NotConnected)) };
    if connected.user_id.is_empty() {
        return Ok(Err(Refusal::Reconnect));
    }
    Ok(match from["id"].as_i64() {
        Some(n) if n.to_string() == connected.user_id => Ok(()),
        _ => Err(Refusal::WrongUser),
    })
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

    #[test]
    fn access_needs_a_private_connected_chat_written_by_its_owner() {
        let db = db();
        pair(&db, "5", Some("5"), "approved", None, 1);
        pair(&db, "6", None, "approved", None, 2);
        let chat = |id: i64, kind: &str| serde_json::json!({"id":id,"type":kind});
        let from = |id: i64| serde_json::json!({"id":id});
        let check = |c, f| check_access(&db, &c, &f).unwrap();
        assert_eq!(check(chat(5, "private"), from(5)), Ok(()));
        assert_eq!(check(chat(5, "private"), from(9)), Err(Refusal::WrongUser));
        assert_eq!(check(chat(5, "group"), from(5)), Err(Refusal::NotPrivate));
        assert_eq!(check(chat(7, "private"), from(7)), Err(Refusal::NotConnected));
        assert_eq!(check(chat(6, "private"), from(6)), Err(Refusal::Reconnect));
        assert_eq!(check(serde_json::Value::Null, from(5)), Err(Refusal::NotConnected));
    }
}
