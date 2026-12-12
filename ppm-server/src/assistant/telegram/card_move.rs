//! "⬇️ Bring the card down here" on the pinned desk moves the card to the bottom of the chat
//! (`assistant-telegram-card-move.ts`). A bot cannot scroll the user's view and a private chat has no
//! link to a message, so instead of sending the user up to the card, the card comes down to where
//! they are.
//!
//! The order is the whole point, one queue task for each step so a rate limit retries only its own:
//!
//! 1. **Send** the card again as it stands now (its text and its live buttons, the same codes, so
//!    either copy answers the same card). Nothing else changes until Telegram has the new message. A
//!    refused send, or one that may or may not have arrived, leaves the old message as it was.
//! 2. **Re-key** (`moved`): everything PPM keeps about the card now names the new message (the card's
//!    own record, its database refs, its reminder, the desk), and a reply to the old message is routed
//!    to the new one. The card's files follow it here.
//! 3. **Retire** the old message: deleted; or, when Telegram refuses (over 48 hours old), rewritten to
//!    say the card moved down, with no buttons left on it (`retired` says which).
//!
//! The desk holds one move per card at a time, so a double tap moves it once.
use super::{
    client::{Client, SendOptions},
    send_queue::{button_url_invalid, outcome_of, Outcome, SendQueue, Task},
};
use crate::notifications::escape_html;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// The popup after a press that moved the card.
pub const CARD_MOVED_TOAST: &str = "Đã chuyển thẻ xuống cuối chat";
/// The popup for a card that was answered (or withdrawn) before it could move.
pub const CARD_DONE_TOAST: &str = "Thẻ này đã xong.";
/// The popup when Telegram would not take the new copy: the card stays where it was.
pub const CARD_MOVE_FAILED_TOAST: &str = "Không chuyển được thẻ, thử lại sau.";
/// The popup when the move is still waiting in the chat's queue (a rate limit) as the popup is due.
pub const CARD_MOVING_TOAST: &str = "Đang chuyển thẻ xuống cuối chat…";
/// What the old message says when Telegram will not delete it.
pub const CARD_MOVED_DOWN_HTML: &str = "⬇️ <i>Thẻ đã chuyển xuống dưới.</i>";
/// What a copy says when the card was answered while it was on its way and Telegram kept it anyway.
const CARD_COPY_DONE_HTML: &str = "✅ <i>Thẻ này đã xong.</i>";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardMoveResult {
    Moved,
    Failed,
    Ended,
}

impl CardMoveResult {
    pub fn toast(self) -> &'static str {
        match self {
            CardMoveResult::Moved => CARD_MOVED_TOAST,
            CardMoveResult::Ended => CARD_DONE_TOAST,
            CardMoveResult::Failed => CARD_MOVE_FAILED_TOAST,
        }
    }
}

pub struct MovableCard {
    /// For the log.
    pub key: String,
    /// The card's message now.
    pub message_id: i64,
    pub still_waiting: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Its text and buttons (rows) as they stand when the new copy is sent; None once there is nothing to show.
    pub view: Arc<dyn Fn() -> Option<(String, Vec<Value>)> + Send + Sync>,
}

#[derive(Clone)]
pub struct CardMoveHooks {
    /// The new message is there: name it wherever the old one was named. Runs before the old one goes.
    pub moved: Arc<dyn Fn(i64, i64) + Send + Sync>,
    /// The old message was deleted (true), or left saying the card moved down (false).
    pub retired: Arc<dyn Fn(i64, bool) + Send + Sync>,
}

/// The result of a move once it is known; cloned by every press waiting on it.
pub type MoveWatch = watch::Receiver<Option<CardMoveResult>>;

/// Waits for the move's result; a move whose task vanished without a word counts as failed.
pub async fn move_result(mut rx: MoveWatch) -> CardMoveResult {
    match rx.wait_for(Option::is_some).await {
        Ok(v) => v.unwrap_or(CardMoveResult::Failed),
        Err(_) => CardMoveResult::Failed,
    }
}

fn settle_fn(tx: Arc<watch::Sender<Option<CardMoveResult>>>) -> Arc<dyn Fn(CardMoveResult) + Send + Sync> {
    Arc::new(move |r| {
        tx.send_if_modified(|v| {
            if v.is_some() {
                return false;
            }
            *v = Some(r);
            true
        });
    })
}

fn markup(rows: &[Value]) -> Option<Value> {
    (!rows.is_empty()).then(|| json!({ "inline_keyboard": rows }))
}

fn without_links(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter_map(|r| {
            let kept: Vec<Value> = r.as_array()?.iter().filter(|b| b.get("url").is_none_or(Value::is_null)).cloned().collect();
            (!kept.is_empty()).then_some(Value::Array(kept))
        })
        .collect()
}

/// A link Telegram will not take as a button goes in the text, as the card's first send did.
fn links_text(rows: &[Value]) -> String {
    rows.iter()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|b| Some(format!("\n\n{}: {}", escape_html(b["text"].as_str()?), escape_html(b["url"].as_str()?))))
        .collect()
}

/// "message to delete not found": already gone, which is what the caller wanted.
fn deleted(res: &super::client::Reply) -> bool {
    match res {
        Ok(_) => true,
        Err(f) => f.description.to_ascii_lowercase().contains("message to delete not found"),
    }
}

/// An edit with an empty keyboard takes the buttons off as well.
fn no_buttons() -> Value {
    json!({ "inline_keyboard": [] })
}

/// Moves the card to the bottom of the chat; the watch says once the new copy is there (or will not be).
pub fn move_card_to_bottom(queue: &SendQueue, chat_id: &str, card: MovableCard, hooks: CardMoveHooks) -> MoveWatch {
    let (tx, rx) = watch::channel(None);
    let settle = settle_fn(Arc::new(tx));
    let attempts = Arc::new(Mutex::new(0u32));
    let (chat, queue_r, card) = (chat_id.to_owned(), queue.clone(), Arc::new(card));
    let settle_drop = settle.clone();
    let run = Arc::new(move |client: Arc<Client>| {
        let (chat, queue, card, hooks, settle, attempts) = (chat.clone(), queue_r.clone(), card.clone(), hooks.clone(), settle.clone(), attempts.clone());
        Box::pin(async move {
            let view = if (card.still_waiting)() { (card.view)() } else { None };
            let Some((html, rows)) = view else {
                settle(CardMoveResult::Ended);
                return Outcome::Done;
            };
            let n = {
                let mut a = attempts.lock().unwrap();
                *a += 1;
                *a
            };
            let opts = SendOptions { reply_markup: markup(&rows), reply_to: None, silent: true };
            let mut res = client.send_message(&chat, &html, &opts).await;
            if let Err(f) = &res {
                if f.error_code == Some(400) && button_url_invalid(&f.description) {
                    let again = SendOptions { reply_markup: markup(&without_links(&rows)), ..opts.clone() };
                    res = client.send_message(&chat, &format!("{html}{}", links_text(&rows)), &again).await;
                }
            }
            let sent = match res {
                Ok(sent) => sent,
                Err(f) if f.maybe_sent => {
                    // It may have arrived with only the answer lost: not sent again, the old copy still works.
                    log_warn!("telegram", "card {} in chat {chat}: Telegram did not answer the moved copy ({}); the old message stays", card.key, f.description);
                    settle(CardMoveResult::Failed);
                    return Outcome::Done;
                }
                Err(f) => {
                    let outcome = outcome_of(&Err(f), n);
                    if let Outcome::Failed(why) = &outcome {
                        log_warn!("telegram", "card {} in chat {chat}: not moved ({why}); the old message stays", card.key);
                        settle(CardMoveResult::Failed);
                    }
                    return outcome;
                }
            };
            let Some(new_id) = sent["message_id"].as_i64() else {
                settle(CardMoveResult::Failed);
                return Outcome::Done;
            };
            let old_id = card.message_id;
            // Answered while the copy was on its way: the old message is the one its end is written on
            // (queued behind this task), so the copy goes and the old message stays.
            if !(card.still_waiting)() {
                if !deleted(&client.delete_message(&chat, new_id).await) {
                    // Not deleted: no record names the copy, so it is told it is done here and keeps no buttons.
                    let _ = client.edit_message_text(&chat, new_id, CARD_COPY_DONE_HTML, Some(&no_buttons()), true).await;
                }
                settle(CardMoveResult::Ended);
                return Outcome::Done;
            }
            // Queued first, so the old message goes before anything the re-keying queues (the card's
            // files following it); it runs only after this task.
            queue.enqueue(&chat, retire_old(&chat, &card.key, old_id, hooks.retired.clone()));
            (hooks.moved)(old_id, new_id);
            log_info!("telegram", "card {} in chat {chat}: moved from message {old_id} to {new_id}", card.key);
            settle(CardMoveResult::Moved);
            Outcome::Done
        }) as super::ports::BoxFut<Outcome>
    });
    queue.enqueue(
        chat_id,
        Task { key: None, final_: true, label: "card move".into(), run, on_dropped: Some(Arc::new(move |_| settle_drop(CardMoveResult::Failed))) },
    );
    rx
}

/// Deletes the old message; when Telegram refuses, it says the card moved down and keeps no buttons.
fn retire_old(chat_id: &str, key: &str, old_id: i64, retired: Arc<dyn Fn(i64, bool) + Send + Sync>) -> Task {
    // (attempts, delete refused)
    let state = Arc::new(Mutex::new((0u32, false)));
    let (chat, key) = (chat_id.to_owned(), key.to_owned());
    let run = Arc::new(move |client: Arc<Client>| {
        let (chat, key, state, retired) = (chat.clone(), key.clone(), state.clone(), retired.clone());
        Box::pin(async move {
            let (n, refused) = {
                let mut st = state.lock().unwrap();
                st.0 += 1;
                (st.0, st.1)
            };
            let mut n = n;
            if !refused {
                let del = client.delete_message(&chat, old_id).await;
                if deleted(&del) {
                    retired(old_id, true);
                    return Outcome::Done;
                }
                let why = del.err().map(|f| {
                    let outcome = outcome_of(&Err(f.clone()), n);
                    (outcome, f.description)
                });
                if let Some((outcome, desc)) = why {
                    if matches!(outcome, Outcome::Retry { .. }) {
                        return outcome;
                    }
                    log_info!("telegram", "card {key} in chat {chat}: old message {old_id} not deleted ({desc}); it says the card moved down");
                }
                let mut st = state.lock().unwrap();
                st.1 = true;
                st.0 = 1;
                n = 1;
            }
            match client.edit_message_text(&chat, old_id, CARD_MOVED_DOWN_HTML, Some(&no_buttons()), true).await {
                Ok(_) => {}
                Err(f) => match outcome_of(&Err(f), n) {
                    retry @ Outcome::Retry { .. } => return retry,
                    Outcome::Failed(why) => log_warn!("telegram", "card {key} in chat {chat}: old message {old_id} could not be rewritten either ({why})"),
                    Outcome::Done => {}
                },
            }
            retired(old_id, false);
            Outcome::Done
        }) as super::ports::BoxFut<Outcome>
    });
    Task { key: None, final_: true, label: "card move: old message".into(), run, on_dropped: None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::{
        client::{
            fake::{client, Fake},
            Failure,
        },
        send_queue::Options,
    };
    use std::time::Duration;

    fn queue(fake: &Arc<Fake>) -> SendQueue {
        SendQueue::new(Arc::new(client(fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO })
    }

    fn refused(code: i64, desc: &str) -> Result<Value, Failure> {
        Err(Failure { error_code: Some(code), description: desc.into(), retry_after: None, maybe_sent: false })
    }

    struct Seen {
        moved: Arc<Mutex<Vec<(i64, i64)>>>,
        retired: Arc<Mutex<Vec<(i64, bool)>>>,
    }

    fn hooks() -> (CardMoveHooks, Seen) {
        let (moved, retired) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
        let (m, r) = (moved.clone(), retired.clone());
        (
            CardMoveHooks {
                moved: Arc::new(move |a, b| m.lock().unwrap().push((a, b))),
                retired: Arc::new(move |a, d| r.lock().unwrap().push((a, d))),
            },
            Seen { moved, retired },
        )
    }

    fn card(waiting: Arc<Mutex<bool>>) -> MovableCard {
        MovableCard {
            key: "mcard:c1".into(),
            message_id: 7,
            still_waiting: Arc::new(move || *waiting.lock().unwrap()),
            view: Arc::new(|| Some(("<b>Card</b>".into(), vec![json!([{"text": "OK", "callback_data": "x1"}])]))),
        }
    }

    async fn settled_calls(_fake: &Arc<Fake>, q: &SendQueue) {
        tokio::time::timeout(Duration::from_secs(5), q.when_idle()).await.expect("the chat's queue never went idle");
    }

    #[tokio::test]
    async fn sends_the_card_again_with_its_buttons_rekeys_then_deletes_the_old_message() {
        let fake = Fake::new();
        let q = queue(&fake);
        let (h, seen) = hooks();
        let rx = move_card_to_bottom(&q, "5", card(Arc::new(Mutex::new(true))), h);
        assert_eq!(move_result(rx).await, CardMoveResult::Moved);
        settled_calls(&fake, &q).await;
        let sent = fake.sent("sendMessage");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["text"], "<b>Card</b>");
        assert_eq!(sent[0]["reply_markup"]["inline_keyboard"][0][0]["callback_data"], "x1", "the same live code");
        assert_eq!(sent[0]["disable_notification"], true);
        let new_id = 101;
        assert_eq!(*seen.moved.lock().unwrap(), vec![(7, new_id)]);
        assert_eq!(fake.sent("deleteMessage")[0]["message_id"], 7);
        assert_eq!(*seen.retired.lock().unwrap(), vec![(7, true)]);
    }

    #[tokio::test]
    async fn an_old_message_telegram_will_not_delete_says_the_card_moved_down_with_no_buttons() {
        let fake = Fake::new();
        fake.script("deleteMessage", refused(400, "Bad Request: message can't be deleted for everyone"));
        let q = queue(&fake);
        let (h, seen) = hooks();
        assert_eq!(move_result(move_card_to_bottom(&q, "5", card(Arc::new(Mutex::new(true))), h)).await, CardMoveResult::Moved);
        settled_calls(&fake, &q).await;
        let edits = fake.sent("editMessageText");
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0]["message_id"], 7);
        assert_eq!(edits[0]["text"], CARD_MOVED_DOWN_HTML);
        assert_eq!(edits[0]["reply_markup"]["inline_keyboard"], json!([]));
        assert_eq!(*seen.retired.lock().unwrap(), vec![(7, false)]);
    }

    #[tokio::test]
    async fn a_refused_send_leaves_the_old_message_and_every_record_as_they_were() {
        let fake = Fake::new();
        fake.script("sendMessage", refused(400, "Bad Request: chat not found"));
        let q = queue(&fake);
        let (h, seen) = hooks();
        assert_eq!(move_result(move_card_to_bottom(&q, "5", card(Arc::new(Mutex::new(true))), h)).await, CardMoveResult::Failed);
        settled_calls(&fake, &q).await;
        assert!(seen.moved.lock().unwrap().is_empty());
        assert!(fake.sent("deleteMessage").is_empty());
        assert!(fake.sent("editMessageText").is_empty());
    }

    #[tokio::test]
    async fn a_send_that_may_have_arrived_is_not_repeated_and_moves_nothing() {
        let fake = Fake::new();
        fake.script("sendMessage", Err(Failure { error_code: None, description: "timeout".into(), retry_after: None, maybe_sent: true }));
        let q = queue(&fake);
        let (h, seen) = hooks();
        assert_eq!(move_result(move_card_to_bottom(&q, "5", card(Arc::new(Mutex::new(true))), h)).await, CardMoveResult::Failed);
        settled_calls(&fake, &q).await;
        assert_eq!(fake.sent("sendMessage").len(), 1);
        assert!(seen.moved.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_card_answered_before_the_move_runs_is_not_sent_again() {
        let fake = Fake::new();
        let q = queue(&fake);
        let (h, seen) = hooks();
        assert_eq!(move_result(move_card_to_bottom(&q, "5", card(Arc::new(Mutex::new(false))), h)).await, CardMoveResult::Ended);
        assert!(fake.sent("sendMessage").is_empty());
        assert!(seen.moved.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_link_button_telegram_refuses_goes_in_the_text() {
        let fake = Fake::new();
        fake.script("sendMessage", refused(400, "Bad Request: BUTTON_URL_INVALID"));
        let q = queue(&fake);
        let (h, _) = hooks();
        let c = MovableCard {
            key: "k".into(),
            message_id: 7,
            still_waiting: Arc::new(|| true),
            view: Arc::new(|| Some(("Card".into(), vec![json!([{"text": "OK", "callback_data": "x1"}]), json!([{"text": "Open in PPM", "url": "http://10.0.0.2/x"}])]))),
        };
        assert_eq!(move_result(move_card_to_bottom(&q, "5", c, h)).await, CardMoveResult::Moved);
        let sent = fake.sent("sendMessage");
        assert_eq!(sent[1]["text"], "Card\n\nOpen in PPM: http://10.0.0.2/x");
        assert_eq!(sent[1]["reply_markup"]["inline_keyboard"], json!([[{"text": "OK", "callback_data": "x1"}]]));
    }
}
