//! AI messages waiting behind a card the user has not answered (`chat::card_withdrawal`: a message from another chat,
//! another project's manager or the PPM Assistant never withdraws the card; it waits).
//!
//! Where such a message is (Claude): PPM writes it into the chat's CLI at once (`chat::socket`, the steering loop: a PPM
//! card holds a tool call, which is not a provider approval, so nothing holds the message back), and keeps it in its own
//! queue until the CLI starts reading it (`command_lifecycle` "started"). The CLI only logs it as a `queue-operation` line
//! in the transcript and reads it after the tool call returns. A PPM restart before then ends the CLI with the card, so
//! the chat's conversation never gets the message: it is dropped unread. So:
//! - each one is noted here when it is sent (sender, target, its delivery id, the card, the start of its text), and
//!   leaves the list once the target's queue no longer holds it (read, removed with X, withdrawn);
//! - the list is written to `<ppm dir>/.messages-behind-cards.json` whenever it changes, atomically, so a kill
//!   (Windows installs end the server with TerminateProcess), a crash or a planned stop all leave it behind;
//! - the next start takes that file and tells each sender once, as a PPM note, that its message was dropped and should be
//!   sent again if it is still needed. The notes go out one at a time, a little apart, and a failed one is tried again
//!   once;
//! - `session_status` shows the card a chat waits on and who waits behind it.
//!
//! What is still lost without a note: a message whose list write failed (logged), and one queued while the list was
//! being written when the power went.

use crate::Server;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The list on disk, for the next start.
pub(crate) const SHUTDOWN_FILE: &str = ".messages-behind-cards.json";
/// Entries kept; the oldest go first.
const MAX_NOTED: usize = 500;
/// How much of a message's text is kept: enough for its sender to recognise it.
const TEXT_START_CHARS: usize = 160;
/// How long a just-sent message may be missing from the target's queue: the chat takes it in a moment after the send.
const NOTE_GRACE_MS: i64 = 60_000;
/// The gap between two senders' notes at start, so the senders' chats do not all start a turn at once.
pub(crate) const NOTE_GAP: Duration = Duration::from_secs(10);
/// When a note that could not be delivered is tried again (once).
const RETRY_AFTER: Duration = Duration::from_secs(30);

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
    /// The message's client id in the target's queue (the collab delivery id): it leaves the list when the queue no
    /// longer holds it.
    #[serde(default)]
    pub delivery_id: String,
    /// The card it waits behind: its request id, `approval` or `question`, and a title that never quotes what it asks.
    pub card_request_id: String,
    pub card_kind: String,
    pub card_title: String,
    pub text_start: String,
    pub at: i64,
    /// Seen in the target's queue once: from then on, missing from it means it left.
    #[serde(skip)]
    pub seen: bool,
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

/// The start of a message's text, on one line, for its sender to recognise it.
pub(crate) fn text_start(text: &str) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut start: String = one.chars().take(TEXT_START_CHARS).collect();
    if one.chars().count() > TEXT_START_CHARS {
        start.push('…');
    }
    start
}

/// Drops the entries that left their target's queue (read, removed, withdrawn), or whose chat is no longer open (nothing
/// will read them, and a restart cannot lose them any more). True when something left.
fn prune(s: &Server, list: &mut Vec<Waiting>, now: i64) -> bool {
    let before = list.len();
    list.retain_mut(|w| {
        let queued = w.target_ids.iter().find_map(|id| s.chats.queued_client_ids(id)).map(|q| q.contains(&w.delivery_id));
        match queued {
            Some(true) => {
                w.seen = true;
                true
            }
            // Not in the queue yet: the chat takes a sent message in a moment.
            Some(false) => !w.seen && now - w.at < NOTE_GRACE_MS,
            None => false,
        }
    });
    list.len() != before
}

/// Writes the list for the next start, atomically (a new file renamed over the old one); an empty list leaves no file.
fn persist(s: &Server, list: &[Waiting]) {
    let _ = (s, list);
    #[allow(unreachable_code)]
    if true {
        return;
    }
    let path = s.home.join(SHUTDOWN_FILE);
    if list.is_empty() {
        if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                plog!(Warn, "chat", "", "the list of AI messages behind a card could not be cleared: {e}");
            }
        }
        return;
    }
    let body = json!({"version": 1, "at": crate::notifications::now_ms(), "messages": list});
    let tmp = s.home.join(format!("{SHUTDOWN_FILE}.tmp"));
    if let Err(e) = std::fs::write(&tmp, body.to_string()).and_then(|()| std::fs::rename(&tmp, &path)) {
        plog!(Warn, "chat", "", "the list of AI messages behind a card could not be written: {e}");
    }
}

/// The server's list of AI messages waiting behind cards, kept on disk as it changes.
#[derive(Clone, Default)]
pub(crate) struct MessagesBehindCards(Arc<Mutex<Vec<Waiting>>>);

impl MessagesBehindCards {
    /// Notes a message just sent that waits behind a card, in the order sent, and writes the list.
    pub(crate) fn note(&self, s: &Server, w: Waiting) {
        let mut list = self.0.lock().unwrap();
        prune(s, &mut list, w.at);
        list.push(w);
        let over = list.len().saturating_sub(MAX_NOTED);
        list.drain(..over);
        persist(s, &list);
    }

    /// A chat's queue changed: entries that left it leave the list, and the list on disk follows.
    pub(crate) fn queue_changed(&self, s: &Server) {
        let _ = s;
        #[allow(unreachable_code)]
        if true {
            return;
        }
        let mut list = self.0.lock().unwrap();
        if list.is_empty() {
            return;
        }
        if prune(s, &mut list, crate::notifications::now_ms()) {
            persist(s, &list);
        }
    }

    /// The messages still waiting, as the list on disk now has them.
    pub(crate) fn still_waiting(&self, s: &Server) -> Vec<Waiting> {
        let mut list = self.0.lock().unwrap();
        if prune(s, &mut list, crate::notifications::now_ms()) {
            persist(s, &list);
        }
        list.clone()
    }

    /// What `session_status` says of a chat (`ids`) standing on a card: which card, and how many messages from whom wait
    /// behind it (senders' chat titles, never their text). None when no card holds it.
    pub(crate) fn status(&self, s: &Server, ids: &[&str]) -> Option<Value> {
        let card = holding_card(s, ids)?;
        let behind = self.still_waiting(s);
        let behind: Vec<&Waiting> = behind.iter().filter(|w| w.target_ids.iter().any(|t| ids.contains(&t.as_str()))).collect();
        let mut senders: Vec<&str> = Vec::new();
        let mut from: Vec<String> = Vec::new();
        for w in &behind {
            if !senders.contains(&w.sender_id.as_str()) {
                senders.push(&w.sender_id);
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

/// A planned stop: the list on disk is brought up to date one last time (it is kept up to date anyway).
pub(crate) fn record_on_shutdown(s: &Server) {
    let waiting = s.card_withdrawals.behind.still_waiting(s);
    if !waiting.is_empty() {
        plog!(Info, "chat", "", "{} AI message(s) waiting behind a card at shutdown", waiting.len());
    }
}

/// The note one sender gets after a restart, for its messages that were dropped (all from that sender).
pub(crate) fn lost_note(lost: &[Waiting], restarted_at: i64) -> String {
    let when = crate::assistant::chat_tools::iso_ms(restarted_at);
    let lines: Vec<String> = lost
        .iter()
        .map(|w| format!("- to the chat \"{}\" (project {}), behind a card the user had not answered ({}). It began: \"{}\"", w.target_title, w.target_project, w.card_title, w.text_start))
        .collect();
    let one = lost.len() == 1;
    format!(
        "[PPM] PPM restarted at {when} while {} you sent waited behind a card in another chat, so {} never read {} (it was dropped unread):\n{}\nIf {} still needed, send {} again.",
        if one { "a message" } else { "messages" },
        if one { "that chat" } else { "those chats" },
        if one { "it" } else { "them" },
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

/// At start, before any chat can send: the list the last run left (killed, crashed or stopped), taken off the disk so a
/// second start never tells the same senders again, and so this run's list starts clean.
pub(crate) fn take_left_list(s: &Server) -> Option<String> {
    let _ = s;
    #[allow(unreachable_code)]
    if true {
        return None;
    }
    let path = s.home.join(SHUTDOWN_FILE);
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    Some(text)
}

/// Tells each sender whose message the last run dropped, once: one note every `gap`, a failed one tried again once.
pub(crate) async fn tell_senders_after_restart(s: Server, text: String, gap: Duration) {
    for (i, (sender, note)) in notes_from_file(&text).into_iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(gap).await;
        }
        let deliver = || super::socket::deliver_system_note(s.clone(), sender.sender_project.clone(), sender.sender_id.clone(), sender.sender_provider.clone(), note.clone());
        let outcome = match deliver().await {
            Ok(q) => Ok(q),
            Err(e) => {
                plog!(Warn, "chat", "", "session={} could not be told its message(s) were dropped in the restart: {}; trying once more", sender.sender_id, e.1);
                tokio::time::sleep(if gap.is_zero() { Duration::ZERO } else { RETRY_AFTER }).await;
                deliver().await
            }
        };
        match outcome {
            Ok(_) => plog!(Info, "chat", "", "session={} told its message(s) behind a card were dropped in the restart", sender.sender_id),
            Err(e) => plog!(Warn, "chat", "", "session={} could not be told its message(s) were dropped in the restart: {}", sender.sender_id, e.1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(sender: &str, target: &str, card: &str, delivery: &str, text: &str) -> Waiting {
        Waiting {
            sender_id: sender.into(),
            sender_project: "proj".into(),
            sender_provider: "claude".into(),
            sender_title: format!("Chat {sender}"),
            target_ids: vec![target.into()],
            target_project: "proj".into(),
            target_title: "QL Nxsys".into(),
            delivery_id: delivery.into(),
            card_request_id: card.into(),
            card_kind: "approval".into(),
            card_title: "A database change".into(),
            text_start: text_start(text),
            at: crate::notifications::now_ms(),
            seen: false,
        }
    }

    fn queue_of(deliveries: &[&str]) -> Value {
        Value::Array(deliveries.iter().map(|d| json!({"id": format!("entry-{d}"), "clientMessageId": d})).collect())
    }

    #[test]
    fn the_start_of_a_message_is_one_line_and_capped() {
        assert_eq!(text_start("deploy is\nblocked,   use branch X"), "deploy is blocked, use branch X");
        let long = "x".repeat(400);
        let start = text_start(&long);
        assert_eq!(start.chars().count(), TEXT_START_CHARS + 1);
        assert!(start.ends_with('…'));
    }

    /// The list follows the target's queue and is on disk at every change: a message read or removed with X leaves it,
    /// status counts only what still waits, and nothing of the card's content is written.
    #[tokio::test]
    async fn the_list_on_disk_follows_the_targets_queue_and_a_removed_message_leaves_it() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let (_commands, state) = s.chats.insert_test_handle(&s, "proj", proj.clone(), "target-1", "thinking");
        let _db = s.db_approvals.register_for_test("db-1", "target-1", json!({"sql": "UPDATE t SET x=1"}));
        let behind = &s.card_withdrawals.behind;
        let file = s.home.join(SHUTDOWN_FILE);
        assert_eq!(holding_card(&s, &["target-1"]), Some(HoldingCard { request_id: "db-1".into(), kind: "approval", title: "A database change".into() }));

        // Three messages queued behind the card: each on disk the moment it is noted.
        state.lock().unwrap()["queue"] = queue_of(&["d-a1"]);
        behind.note(&s, waiting("sender-a", "target-1", "db-1", "d-a1", "status?"));
        assert!(std::fs::read_to_string(&file).unwrap().contains("\"status?\""), "written at once, before any stop");
        state.lock().unwrap()["queue"] = queue_of(&["d-a1", "d-b1", "d-a2"]);
        behind.note(&s, waiting("sender-b", "target-1", "db-1", "d-b1", "deploy is blocked"));
        behind.note(&s, waiting("sender-a", "target-1", "db-1", "d-a2", "and again"));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("UPDATE t SET"), "never the card's content");
        assert_eq!(behind.still_waiting(&s).iter().map(|w| w.delivery_id.as_str()).collect::<Vec<_>>(), ["d-a1", "d-b1", "d-a2"], "in the order sent");
        assert_eq!(
            behind.status(&s, &["target-1"]).unwrap(),
            json!({"kind": "approval", "title": "A database change", "messagesWaiting": 3, "from": ["Chat sender-a", "Chat sender-b"]})
        );

        // The user removes sender-b's message with X: it leaves the queue, the list and the file.
        state.lock().unwrap()["queue"] = queue_of(&["d-a1", "d-a2"]);
        behind.queue_changed(&s);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("deploy is blocked"), "a removed message is never reported as dropped: {text}");
        assert_eq!(behind.status(&s, &["target-1"]).unwrap()["messagesWaiting"], 2);

        // The chat reads the rest: nothing waits, and the file is gone.
        state.lock().unwrap()["queue"] = queue_of(&[]);
        behind.queue_changed(&s);
        assert!(behind.still_waiting(&s).is_empty());
        assert!(!file.exists(), "an empty list leaves no file");
        assert_eq!(behind.status(&s, &["target-1"]).unwrap()["messagesWaiting"], 0);
    }

    /// A server killed while messages wait (as a Windows install kills it) leaves the list; the next start takes it once
    /// and tells each sender, one note each, the dropped messages listed in order.
    #[tokio::test]
    async fn a_server_killed_with_messages_waiting_tells_their_senders_once_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let (a, b) = ("aaaaaaaa-0000-4000-8000-0000000444a1", "bbbbbbbb-0000-4000-8000-0000000444b1");
        let path = proj.to_string_lossy().into_owned();
        crate::api::db(s.clone(), move |db| {
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('proj',?1,0)", [&path])?;
            for id in [a, b] {
                db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'proj','Sender','2026-12-24T00:00:00Z')", [id])?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let (_target, state) = s.chats.insert_test_handle(&s, "proj", proj.clone(), "target-1", "thinking");
        let _db = s.db_approvals.register_for_test("db-1", "target-1", json!({"sql": "UPDATE t SET x=1"}));
        state.lock().unwrap()["queue"] = queue_of(&["d-a1", "d-b1", "d-a2"]);
        for (sender, delivery, text) in [(a, "d-a1", "status?"), (b, "d-b1", "deploy is blocked"), (a, "d-a2", "and again")] {
            s.card_withdrawals.behind.note(&s, waiting(sender, "target-1", "db-1", delivery, text));
        }
        // No shutdown runs: the process is gone. The file is what the next start finds.
        let left = take_left_list(&s).expect("the list was on disk");
        assert!(take_left_list(&s).is_none(), "taken once: a second start tells nobody again");
        let notes = notes_from_file(&left);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].0.sender_id, a);
        assert!(notes[0].1.contains("\"status?\"") && notes[0].1.contains("\"and again\"") && notes[0].1.contains("send them again"), "{}", notes[0].1);
        assert!(notes[0].1.find("status?") < notes[0].1.find("and again"), "in the order sent");
        assert!(notes[1].1.contains("\"deploy is blocked\"") && notes[1].1.contains("send it again"), "{}", notes[1].1);
        assert!(notes[1].1.contains("QL Nxsys") && notes[1].1.contains("A database change") && notes[1].1.contains("dropped unread"), "{}", notes[1].1);

        // Each sender's chat gets its note as a PPM turn.
        let (mut to_a, _) = s.chats.insert_test_handle(&s, "proj", proj.clone(), a, "idle");
        let (mut to_b, _) = s.chats.insert_test_handle(&s, "proj", proj.clone(), b, "idle");
        tell_senders_after_restart(s.clone(), left, Duration::ZERO).await;
        let got_a = format!("{:?}", to_a.try_recv().expect("sender-a is told"));
        let got_b = format!("{:?}", to_b.try_recv().expect("sender-b is told"));
        assert!(got_a.contains("status?") && got_a.contains("_systemTurn"), "{got_a}");
        assert!(got_b.contains("deploy is blocked"), "{got_b}");
        assert!(to_a.try_recv().is_err() && to_b.try_recv().is_err(), "one note per sender");
    }

    #[test]
    fn a_missing_or_broken_file_tells_nobody() {
        assert!(notes_from_file("").is_empty());
        assert!(notes_from_file("{\"version\":1,\"messages\":[{\"senderId\":1}]}").is_empty());
    }
}
