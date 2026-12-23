//! AI messages waiting behind a card the user has not answered (`chat::card_withdrawal`: a message from another chat,
//! another project's manager or the PPM Assistant never withdraws the card; it waits).
//!
//! Such a message lives only in the target chat's queue in memory (the CLI's input, or PPM's queue), for as long as the
//! card waits: up to 30 minutes for a database change, 60 for a session tool's card, 10 for a vault unlock. A PPM restart
//! before the card ends drops it. So:
//! - each one is noted here when it is sent (sender, target, the card, the start of its text);
//! - `session_status` shows the card a chat waits on and who waits behind it;
//! - a graceful shutdown (an install, `ppm restart`, a console stop) writes the ones still waiting to
//!   `<ppm dir>/.messages-behind-cards.json`, and the next start tells each sender once, as a PPM note, that its message
//!   was lost and should be sent again if it is still needed.
//!
//! A crash (a kill, a power cut, a panic) writes nothing: those messages are lost without a note.

use crate::Server;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// The file a graceful shutdown leaves for the next start.
pub(crate) const SHUTDOWN_FILE: &str = ".messages-behind-cards.json";
/// Notes kept in memory; the oldest go first. A note whose card has ended is dropped on the next note.
const MAX_NOTED: usize = 500;
/// How much of a message's text is kept: enough for its sender to recognise it.
const TEXT_START_CHARS: usize = 160;

/// One AI message waiting behind a card.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Waiting {
    pub sender_id: String,
    pub sender_project: String,
    pub sender_provider: String,
    pub sender_title: String,
    /// The ids the target chat goes by (its id and the one it was created with).
    pub target_ids: Vec<String>,
    pub target_project: String,
    pub target_title: String,
    /// The card it waits behind: its request id, `approval` or `question`, and a title that never quotes what it asks.
    pub card_request_id: String,
    pub card_kind: String,
    pub card_title: String,
    pub text_start: String,
    pub at: i64,
}

/// The card a chat stands on: request id, kind, title.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HoldingCard {
    pub request_id: String,
    pub kind: &'static str,
    pub title: String,
}

/// The card that holds the chat `ids` names: one of PPM's own it waits on, else the provider's card in front of it.
pub(crate) fn holding_card(s: &Server, ids: &[&str]) -> Option<HoldingCard> {
    if let Some(card) = super::card_withdrawal::pending_cards(s, ids).into_iter().next() {
        return Some(HoldingCard { title: super::card_withdrawal::card_title(card.tool).into(), request_id: card.request_id, kind: "approval" });
    }
    ids.iter().find_map(|id| s.chats.live_card_since(id)).map(|(card, _)| {
        let question = card["isQuestion"] == true;
        HoldingCard {
            request_id: card["requestId"].as_str().unwrap_or_default().to_owned(),
            kind: if question { "question" } else { "approval" },
            title: if question { "A question".into() } else { card["tool"].as_str().filter(|t| !t.is_empty()).unwrap_or("An approval").to_owned() },
        }
    })
}

/// Whether the card `w` waits behind still waits.
fn card_waits(s: &Server, w: &Waiting) -> bool {
    let ids: Vec<&str> = w.target_ids.iter().map(String::as_str).collect();
    holding_card(s, &ids).is_some_and(|c| c.request_id == w.card_request_id)
}

/// The start of a message's text, on one line, for its sender to recognise it.
pub(crate) fn text_start(text: &str) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut start: String = one.chars().take(TEXT_START_CHARS).collect();
    if one.chars().count() > TEXT_START_CHARS {
        start.push('…');
    }
    start
}

/// The server's notes of AI messages waiting behind cards.
#[derive(Clone, Default)]
pub(crate) struct MessagesBehindCards(Arc<Mutex<Vec<Waiting>>>);

impl MessagesBehindCards {
    /// Notes a message just sent that waits behind a card; notes whose card has ended go first.
    pub(crate) fn note(&self, s: &Server, w: Waiting) {
        let mut kept: Vec<Waiting> = std::mem::take(&mut *self.0.lock().unwrap());
        kept.retain(|old| card_waits(s, old));
        kept.push(w);
        let over = kept.len().saturating_sub(MAX_NOTED);
        kept.drain(..over);
        // Put back beside anything noted meanwhile.
        self.0.lock().unwrap().extend(kept);
    }

    /// The messages still waiting behind the card they were sent behind.
    pub(crate) fn still_waiting(&self, s: &Server) -> Vec<Waiting> {
        let all = self.0.lock().unwrap().clone();
        all.into_iter().filter(|w| card_waits(s, w)).collect()
    }

    /// What `session_status` says of a chat (`ids`) standing on a card: which card, and how many messages from whom wait
    /// behind it (senders' chat titles, never their text). None when no card holds it.
    pub(crate) fn status(&self, s: &Server, ids: &[&str]) -> Option<Value> {
        let card = holding_card(s, ids)?;
        let behind: Vec<Waiting> = self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|w| w.card_request_id == card.request_id && w.target_ids.iter().any(|t| ids.contains(&t.as_str())))
            .cloned()
            .collect();
        let mut from: Vec<String> = Vec::new();
        for w in &behind {
            if !from.contains(&w.sender_title) {
                from.push(w.sender_title.clone());
            }
        }
        let mut out = json!({"kind": card.kind, "title": card.title, "messagesWaiting": behind.len()});
        if !from.is_empty() {
            out["from"] = json!(from);
        }
        Some(out)
    }
}

/// A graceful shutdown: writes the messages still waiting behind a card, for the next start to tell their senders.
pub(crate) fn record_on_shutdown(s: &Server) {
    let waiting = s.card_withdrawals.behind.still_waiting(s);
    let path = s.home.join(SHUTDOWN_FILE);
    if waiting.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let body = json!({"version": 1, "at": crate::notifications::now_ms(), "messages": waiting});
    match std::fs::write(&path, body.to_string()) {
        Ok(()) => plog!(Info, "chat", "", "{} AI message(s) waiting behind a card recorded at shutdown", waiting.len()),
        Err(e) => plog!(Warn, "chat", "", "the AI messages waiting behind a card could not be recorded at shutdown: {e}"),
    }
}

/// The note one sender gets after a restart, for its messages that were lost (all from that sender).
pub(crate) fn lost_note(lost: &[Waiting], restarted_at: i64) -> String {
    let when = crate::assistant::chat_tools::iso_ms(restarted_at);
    let lines: Vec<String> = lost
        .iter()
        .map(|w| format!("- to the chat \"{}\" (project {}), behind {} the user had not answered. It began: \"{}\"", w.target_title, w.target_project, w.card_title.to_lowercase(), w.text_start))
        .collect();
    let one = lost.len() == 1;
    format!(
        "[PPM] PPM restarted at {when} while {} you sent waited behind a card in another chat, so {} never read:\n{}\nIf {} still needed, send {} again.",
        if one { "a message" } else { "messages" },
        if one { "that chat" } else { "those chats" },
        lines.join("\n"),
        if one { "it is" } else { "they are" },
        if one { "it" } else { "them" },
    )
}

/// The senders to tell and what: the file's messages grouped by sender, in the order they were sent.
pub(crate) fn notes_from_file(text: &str) -> Vec<(Waiting, String)> {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return Vec::new() };
    let at = v["at"].as_i64().unwrap_or_default();
    let messages: Vec<Waiting> = v["messages"].as_array().map(|a| a.iter().filter_map(|m| serde_json::from_value(m.clone()).ok()).collect()).unwrap_or_default();
    let mut senders: Vec<String> = Vec::new();
    for m in &messages {
        if !senders.contains(&m.sender_id) {
            senders.push(m.sender_id.clone());
        }
    }
    senders
        .into_iter()
        .map(|sender| {
            let lost: Vec<Waiting> = messages.iter().filter(|m| m.sender_id == sender).cloned().collect();
            (lost[0].clone(), lost_note(&lost, at))
        })
        .collect()
}

/// On start: each sender whose message the last graceful shutdown dropped is told once. The file is removed first, so a
/// second start never tells them again.
pub(crate) async fn tell_senders_after_restart(s: Server) {
    let path = s.home.join(SHUTDOWN_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let _ = std::fs::remove_file(&path);
    for (sender, note) in notes_from_file(&text) {
        match super::socket::deliver_system_note(s.clone(), sender.sender_project.clone(), sender.sender_id.clone(), sender.sender_provider.clone(), note).await {
            Ok(_) => plog!(Info, "chat", "", "session={} told its message(s) behind a card were lost in the restart", sender.sender_id),
            Err(e) => plog!(Warn, "chat", "", "session={} could not be told its message(s) were lost in the restart: {}", sender.sender_id, e.1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(sender: &str, target: &str, card: &str, text: &str) -> Waiting {
        Waiting {
            sender_id: sender.into(),
            sender_project: "proj".into(),
            sender_provider: "claude".into(),
            sender_title: format!("Chat {sender}"),
            target_ids: vec![target.into()],
            target_project: "proj".into(),
            target_title: "QL Nxsys".into(),
            card_request_id: card.into(),
            card_kind: "approval".into(),
            card_title: "A database change".into(),
            text_start: text_start(text),
            at: 1,
        }
    }

    #[test]
    fn the_start_of_a_message_is_one_line_and_capped() {
        assert_eq!(text_start("deploy is\nblocked,   use branch X"), "deploy is blocked, use branch X");
        let long = "x".repeat(400);
        let start = text_start(&long);
        assert_eq!(start.chars().count(), TEXT_START_CHARS + 1);
        assert!(start.ends_with('…'));
    }

    /// A graceful shutdown keeps only the messages still behind a waiting card; status says which card and who waits.
    #[tokio::test]
    async fn only_messages_still_behind_a_waiting_card_are_kept_and_shown() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let _chat = s.chats.insert_test_handle(&s, "proj", proj.clone(), "target-1", "thinking");
        let _db = s.db_approvals.register_for_test("db-1", "target-1", json!({"sql": "UPDATE t SET x=1"}));
        let behind = &s.card_withdrawals.behind;
        assert_eq!(holding_card(&s, &["target-1"]), Some(HoldingCard { request_id: "db-1".into(), kind: "approval", title: "A database change".into() }));
        behind.note(&s, waiting("sender-a", "target-1", "db-1", "status?"));
        behind.note(&s, waiting("sender-b", "target-1", "db-1", "deploy is blocked"));
        behind.note(&s, waiting("sender-a", "target-1", "db-1", "and again"));
        // A message behind a card that has already ended is not kept.
        behind.note(&s, waiting("sender-c", "target-1", "db-gone", "old"));
        assert_eq!(behind.still_waiting(&s).len(), 3);
        assert_eq!(
            behind.status(&s, &["target-1"]).unwrap(),
            json!({"kind": "approval", "title": "A database change", "messagesWaiting": 3, "from": ["Chat sender-a", "Chat sender-b"]})
        );
        assert!(behind.status(&s, &["nobody"]).is_none());

        // Recorded at shutdown; the next start reads one note per sender, in order.
        record_on_shutdown(&s);
        let text = std::fs::read_to_string(s.home.join(SHUTDOWN_FILE)).unwrap();
        assert!(!text.contains("UPDATE t SET"), "never the card's content");
        let notes = notes_from_file(&text);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].0.sender_id, "sender-a");
        assert!(notes[0].1.contains("\"status?\"") && notes[0].1.contains("\"and again\""), "{}", notes[0].1);
        assert!(notes[0].1.contains("send them again"), "{}", notes[0].1);
        assert!(notes[1].1.contains("\"deploy is blocked\"") && notes[1].1.contains("send it again"), "{}", notes[1].1);
        assert!(notes[1].1.contains("QL Nxsys") && notes[1].1.contains("a database change"), "{}", notes[1].1);

        // The card answered: nothing waits any more, and a shutdown leaves no file.
        assert!(s.card_withdrawals.withdraw_for_message(&s, &["target-1"], super::super::card_withdrawal::By::User, false).withdrawn == vec!["db-1".to_owned()]);
        assert!(behind.still_waiting(&s).is_empty());
        assert!(behind.status(&s, &["target-1"]).is_none());
        record_on_shutdown(&s);
        assert!(!s.home.join(SHUTDOWN_FILE).exists());
    }

    #[test]
    fn a_missing_or_broken_file_tells_nobody() {
        assert!(notes_from_file("").is_empty());
        assert!(notes_from_file("{\"version\":1,\"messages\":[{\"senderId\":1}]}").is_empty());
    }
}
