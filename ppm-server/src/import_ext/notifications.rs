//! Family 9: Notifications (`notification_feed`) plus config rows (`notifications`, `ntfy`,
//! `fcm`, `telegram`, `telegram_notify_chats`, `web_push_subscriptions`, `web_push_vapid`).
//!
//! `notification_feed` is created lazily in Rust, so `notifications::feed::ensure(tx)` is called
//! before copying rows. Secret values (bot tokens, ntfy tokens, FCM service account, VAPID private
//! key, push subscriptions) move directly via SQL bindings and are never logged.

use super::{copy_config_keys, copy_table};
use crate::storage::Result;
use rusqlite::Connection;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub feed: usize,
    pub settings: usize,
}

const FEED_COLS: &[&str] = &[
    "id",
    "kind",
    "project",
    "session_id",
    "schedule_id",
    "title",
    "body",
    "created_at",
    "read_at",
];

const NOTIFICATION_CONFIG_KEYS: &[&str] = &[
    "notifications",
    "ntfy",
    "fcm",
    "telegram",
    "telegram_notify_chats",
    "web_push_subscriptions",
    "web_push_vapid",
];

pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<Counts> {
    crate::notifications::feed::ensure(tx)?;
    let feed = copy_table(src, tx, "notification_feed", FEED_COLS)?;
    let settings = copy_config_keys(src, tx, NOTIFICATION_CONFIG_KEYS)?;
    Ok(Counts { feed, settings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    #[test]
    fn ensures_lazy_feed_table_and_imports_feed_and_channel_settings() {
        let src = Connection::open_in_memory().unwrap();
        crate::notifications::feed::ensure(&src).unwrap();
        src.execute_batch("CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);")
            .unwrap();

        src.execute(
            "INSERT INTO notification_feed VALUES(500,'done','ppm','s-1',NULL,'Task done','All green',1796200000000,NULL)",
            [],
        )
        .unwrap();
        for (k, v) in [
            ("notifications", r#"{"delay_seconds":30,"telegram":true,"ntfy":false,"events":{"done":true}}"#),
            ("ntfy", r#"{"server":"https://ntfy.example","topic":"ppm-test","token":"tk_fake"}"#),
            ("telegram", r#"{"bot_token":"123456:fake","bot_username":"alertbot"}"#),
            ("telegram_notify_chats", r#"[{"chatId":"501","userId":"501","name":"Thang","connectedAt":1000}]"#),
            ("web_push_subscriptions", r#"[{"id":"sub-1","endpoint":"https://push.example/1","p256dh":"a","auth":"b"}]"#),
            ("web_push_vapid", r#"{"publicKey":"pub","privateJwk":{"kty":"EC"}}"#),
            ("fcm", r#"{"googleServices":{"project_info":{"project_id":"p1"}},"serviceAccount":{"type":"service_account","project_id":"p1","client_email":"a@b","private_key":"k"}}"#),
        ] {
            src.execute("INSERT INTO config VALUES(?1,?2)", rusqlite::params![k, v])
                .unwrap();
        }

        let dst_dir = tempfile::tempdir().unwrap();
        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        let counts = import_db(&src, &tx).unwrap();
        tx.commit().unwrap();

        assert_eq!(counts, Counts { feed: 1, settings: 7 });

        let listed = crate::notifications::feed::list(&dst, Some(10.0), None).unwrap();
        assert_eq!(listed["rows"].as_array().unwrap().len(), 1);
        assert_eq!(listed["rows"][0]["id"], 500);
        assert_eq!(listed["rows"][0]["read"], false);
        assert_eq!(listed["hasMore"], false);
    }
}
