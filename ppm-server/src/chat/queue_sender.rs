//! Who sent a queued message, as the chat's queue shows it (`from` on a `queue_state` entry). Read from the flags the
//! server put on the message, never from its words: a browser's frame loses every such flag on the way in
//! (`socket::strip_server_fields`) and gains only `_fromUserSocket`.
//!
//! - `user`: the person typed it, in a PPM tab or in Telegram to the PPM Assistant.
//! - `ppm`: PPM itself sent it: a schedule, a note, a deferred card's outcome, a watch report, a REST or extension turn,
//!   a script's or an internal turn.
//! - `ai`: another chat or the PPM Assistant sent it (send_to_session, the Assistant's deliveries). This is also what a
//!   message with none of the marks above is, as `TurnOrigin::of_message` reads it.
//!
//! Only a `user` message is taken back into the composer to edit. One PPM or another chat sent, taken out and never sent
//! again, would be gone with neither its sender nor the chat knowing.

use serde_json::Value;

pub(crate) const USER: &str = "user";
pub(crate) const PPM: &str = "ppm";
pub(crate) const AI: &str = "ai";

pub(crate) fn queued_from(msg: &Value) -> &'static str {
    // A script's loopback chat comes in as a socket message with an origin of its own.
    let script = msg["_traceOrigin"].is_string();
    if (msg["_fromUserSocket"] == true && !script) || msg["_fromTelegram"] == true {
        USER
    } else if script
        || msg["origin"] == "schedule"
        || msg["_systemTurn"] == true
        || msg["_watchTurn"] == true
        || msg["_extension"].is_string()
        || crate::assistant::full_mode::internal_origin(msg).is_some()
    {
        PPM
    } else {
        AI
    }
}

/// Removed with X, a message another chat or the PPM Assistant sent: the chat that sent it (`_queuedBy`, set by the
/// server on that message alone) and the start of its words. None for any other message.
pub(crate) fn removal_notice(msg: &Value, entry: &Value) -> Option<(String, String)> {
    if entry["from"] != AI {
        return None;
    }
    let sender = msg["_queuedBy"].as_str().filter(|s| !s.is_empty())?;
    Some((sender.to_owned(), recognisable(msg["content"].as_str().unwrap_or(""))))
}

const START_CHARS: usize = 200;

/// The message's own words, before PPM's blocks, on one line and cut to 200 characters.
fn recognisable(content: &str) -> String {
    let words = content.split("<ppm-").next().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
    if words.chars().count() > START_CHARS {
        format!("{}…", words.chars().take(START_CHARS).collect::<String>())
    } else {
        words
    }
}

/// What the sending chat reads. A note from PPM (a system turn), not the user's words, and it asks for no resend, so a
/// chat that was told does not put the same message back.
pub(crate) fn removed_note(target_title: &str, start: &str) -> String {
    format!(
        "[PPM] The user removed your message to \"{target_title}\" from that chat's queue before it was read, so it was not \
         delivered. It began: \"{start}\". This note is from PPM, not the user's words. Do not send that message again \
         unless the user asks for it."
    )
}

/// Tells `sender` its message to `target` was removed unread: a system note behind any turn it runs, whether it is a
/// project's chat or the PPM Assistant's. It withdraws no card and is itself PPM's own message, so removing it tells
/// no one.
pub(crate) async fn tell_sender(s: crate::Server, sender: String, target: String, start: String) {
    use rusqlite::OptionalExtension;
    let (who, about) = (sender.clone(), target.clone());
    let found = crate::api::db(s.clone(), move |db| {
        let assistant = db.query_row("SELECT 1 FROM assistant_sessions WHERE id=?1", [&who], |_| Ok(())).optional()?.is_some();
        let project = if assistant {
            Some(crate::assistant::sessions::PROJECT.to_owned())
        } else {
            db.query_row("SELECT project FROM chat_sessions WHERE id=?1", [&who], |r| r.get::<_, Option<String>>(0)).optional()?.flatten()
        };
        let provider = crate::basic::sessions::row_provider(db, &who);
        let title: Option<String> = db
            .query_row("SELECT coalesce(t.title,c.title) FROM chat_sessions c LEFT JOIN session_titles t ON t.session_id=c.id WHERE c.id=?1", [&about], |r| r.get(0))
            .optional()?;
        Ok((project, provider, title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "another chat".into())))
    })
    .await;
    let (project, provider, title) = match found {
        Ok((Some(project), provider, title)) => (project, provider, title),
        Ok((None, ..)) => {
            log_warn!("chat", "session={target} could not tell {sender} its queued message was removed: no such chat");
            return;
        }
        Err(e) => {
            log_warn!("chat", "session={target} could not tell {sender} its queued message was removed: {}", e.1);
            return;
        }
    };
    let note = removed_note(&title, &start);
    match crate::chat::socket::deliver_system_note(s, project, sender.clone(), provider.into(), note).await {
        Ok(_) => log_info!("chat", "session={target} told {sender} its queued message was removed unread"),
        Err(e) => log_warn!("chat", "session={target} could not tell {sender} its queued message was removed: {}", e.1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_an_ai_message_that_names_its_sender_is_reported() {
        let msg = json!({"content": "Build is green, go on.\n\n<ppm-from-session-v1>\nheader\n{}\n</ppm-from-session-v1>", "_queuedBy": "ql"});
        assert_eq!(removal_notice(&msg, &json!({"from": "ai"})), Some(("ql".into(), "Build is green, go on.".into())));
        assert_eq!(removal_notice(&msg, &json!({"from": "user"})), None, "a person's message reports to no one");
        assert_eq!(removal_notice(&msg, &json!({"from": "ppm"})), None, "nor does PPM's own: a note about a note would loop");
        assert_eq!(removal_notice(&json!({"content": "x"}), &json!({"from": "ai"})), None, "no sender known, no one to tell");
    }

    #[test]
    fn the_note_quotes_the_start_of_the_words_on_one_line() {
        let long = format!("first  line\nsecond {}", "x".repeat(300));
        let start = recognisable(&long);
        assert!(start.starts_with("first line second x"), "{start}");
        assert_eq!(start.chars().count(), START_CHARS + 1, "200 characters and an ellipsis");
        let note = removed_note("Worker", "Build is green");
        assert!(note.starts_with("[PPM] The user removed your message to \"Worker\""), "{note}");
        assert!(note.contains("It began: \"Build is green\"") && note.contains("Do not send that message again"), "{note}");
    }
}
