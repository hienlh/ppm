//! "⬇️ Bring the card down here" on the pinned desk moves the card to the bottom of the chat
//! (`assistant-telegram-card-move.ts`). A bot cannot scroll the user's view and a private chat has no link to a message,
//! so instead of sending the user up to the card, the card comes down to where they are.
//!
//! The order is the whole point, one queue task for each step so a rate limit retries only its own:
//!
//! 1. **Send** the card again as it stands now (its text and its live buttons, the same codes, so either copy answers
//!    the same card). Nothing else changes until Telegram has the new message. A refused send, or one that may or may
//!    not have arrived, leaves the old message as it was.
//! 2. **Re-key** (`moved`): everything PPM keeps about the card now names the new message (the card's own record, its
//!    database refs, its reminder, the desk), and a reply to the old message is routed to the new one. The card's
//!    files follow it here.
//! 3. **Retire** the old message: deleted; or, when Telegram refuses (over 48 hours old), rewritten to say the card
//!    moved down, with no buttons left on it (`retired` says which).
//!
//! The desk holds one move per card at a time, so a double tap moves it once.
use super::{
    client::SendOptions,
    ports::BoxFut,
    send_queue::{button_url_invalid, outcome_of, Outcome, SendQueue, Task},
};
use crate::notifications::escape_html;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use tokio::sync::oneshot;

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
pub enum MoveResult {
    Moved,
    Failed,
    Ended,
}

pub type StillWaiting = Arc<dyn Fn() -> bool + Send + Sync>;
pub type CardView = Arc<dyn Fn() -> Option<(String, Vec<Value>)> + Send + Sync>;
/// The new message is there: name it wherever the old one was named. Runs before the old one goes; an error keeps
/// the old message (both carry the same live buttons).
pub type MovedHook = Arc<dyn Fn(i64, i64) -> Result<(), String> + Send + Sync>;
/// The old message was deleted (true), or left saying the card moved down (false).
pub type RetiredHook = Arc<dyn Fn(i64, bool) + Send + Sync>;

pub struct MovableCard {
    /// For the log.
    pub key: String,
    /// The card's message now.
    pub message_id: i64,
    pub still_waiting: StillWaiting,
    /// Its text and buttons as they stand when the new copy is sent.
    pub view: CardView,
}

#[derive(Clone)]
pub struct MoveHooks {
    pub moved: MovedHook,
    pub retired: RetiredHook,
}

/// A deletion Telegram refused because the message is already gone: the caller wanted it gone.
fn already_gone(description: &str) -> bool {
    description.to_ascii_lowercase().contains("message to delete not found")
}

fn without_links(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .map(|r| Value::Array(r.as_array().map(|b| b.iter().filter(|x| x.get("url").is_none()).cloned().collect()).unwrap_or_default()))
        .filter(|r| r.as_array().is_some_and(|a| !a.is_empty()))
        .collect()
}

fn markup(rows: &[Value]) -> Option<Value> {
    (!rows.is_empty()).then(|| json!({"inline_keyboard": rows}))
}

type Settle = Arc<Mutex<Option<oneshot::Sender<MoveResult>>>>;

fn settle(slot: &Settle, r: MoveResult) {
    if let Some(tx) = slot.lock().unwrap().take() {
        let _ = tx.send(r);
    }
}

/// Moves the card to the bottom of the chat; resolves once the new copy is there (or will not be).
pub fn move_card_to_bottom(queue: &SendQueue, chat_id: &str, card: MovableCard, hooks: MoveHooks) -> BoxFut<MoveResult> {
    let (tx, rx) = oneshot::channel();
    let slot: Settle = Arc::new(Mutex::new(Some(tx)));
    let attempts = Arc::new(Mutex::new(0u32));
    let card = Arc::new(card);
    let (q, chat) = (queue.clone(), chat_id.to_owned());
    let run_slot = slot.clone();
    let run = Arc::new(move |client: Arc<super::client::Client>| {
        let (slot, attempts, card, q, chat, hooks) = (run_slot.clone(), attempts.clone(), card.clone(), q.clone(), chat.clone(), hooks.clone());
        let fut: BoxFut<Outcome> = Box::pin(async move {
            if !(card.still_waiting)() {
                settle(&slot, MoveResult::Ended);
                return Outcome::Done;
            }
            let n = {
                let mut a = attempts.lock().unwrap();
                *a += 1;
                *a
            };
            let Some((html, rows)) = (card.view)() else {
                log_warn!("telegram", "card {} in chat {chat}: it cannot be shown, so it was not moved; the old message stays", card.key);
                settle(&slot, MoveResult::Failed);
                return Outcome::Done;
            };
            let base = SendOptions { reply_markup: markup(&rows), reply_to: None, silent: true };
            let mut res = client.send_message(&chat, &html, &base).await;
            if let Err(f) = &res {
                if f.error_code == Some(400) && button_url_invalid(&f.description) {
                    // A link Telegram will not take as a button goes in the text, as the card's first send did.
                    let links: String = rows
                        .iter()
                        .filter_map(Value::as_array)
                        .flatten()
                        .filter_map(|b| Some((b["text"].as_str().unwrap_or(""), b.get("url")?.as_str()?)))
                        .map(|(t, u)| format!("\n\n{}: {}", escape_html(t), escape_html(u)))
                        .collect();
                    let again = SendOptions { reply_markup: markup(&without_links(&rows)), ..base.clone() };
                    res = client.send_message(&chat, &format!("{html}{links}"), &again).await;
                }
            }
            let sent = match res {
                Ok(v) => v,
                Err(f) => {
                    // It may have arrived with only the answer lost: not sent again, the old copy still works.
                    if f.maybe_sent {
                        log_warn!(
                            "telegram",
                            "card {} in chat {chat}: Telegram did not answer the moved copy ({}); the old message stays",
                            card.key,
                            f.description
                        );
                        settle(&slot, MoveResult::Failed);
                        return Outcome::Done;
                    }
                    let outcome = outcome_of(&Err(f), n);
                    if let Outcome::Failed(why) = &outcome {
                        log_warn!("telegram", "card {} in chat {chat}: not moved ({why}); the old message stays", card.key);
                        settle(&slot, MoveResult::Failed);
                    }
                    return outcome;
                }
            };
            let Some(new_id) = sent["message_id"].as_i64() else {
                settle(&slot, MoveResult::Failed);
                return Outcome::Done;
            };
            let old_id = card.message_id;
            // Answered while the copy was on its way: the old message is the one its end is written on (queued behind
            // this task), so the copy goes and the old message stays.
            if !(card.still_waiting)() {
                let del = client.delete_message(&chat, new_id).await;
                // Not deleted: no record names the copy, so it is told it is done here and keeps no buttons.
                if del.as_ref().is_err_and(|f| !already_gone(&f.description)) {
                    let _ = client.edit_message_text(&chat, new_id, CARD_COPY_DONE_HTML, None, true).await;
                }
                settle(&slot, MoveResult::Ended);
                return Outcome::Done;
            }
            // Queued first, so the old message goes before anything the re-keying queues (the card's files following
            // it); it runs only after this task, and only if the re-keying worked.
            let rekeyed = Arc::new(AtomicBool::new(false));
            q.enqueue(&chat, retire_old(&chat, &card.key, old_id, hooks.retired.clone(), rekeyed.clone()));
            match (hooks.moved)(old_id, new_id) {
                Ok(()) => rekeyed.store(true, Ordering::SeqCst),
                // Both messages carry the same live buttons, so the card still answers from either.
                Err(e) => log_warn!(
                    "telegram",
                    "card {} in chat {chat}: copied to {new_id}, but its records still name {old_id}, which is kept: {e}",
                    card.key
                ),
            }
            log_info!("telegram", "card {} in chat {chat}: moved from message {old_id} to {new_id}", card.key);
            settle(&slot, MoveResult::Moved);
            Outcome::Done
        });
        fut
    });
    let dropped_slot = slot.clone();
    queue.enqueue(
        chat_id,
        Task {
            key: None,
            final_: true,
            label: "card move".into(),
            run,
            on_dropped: Some(Arc::new(move |_| settle(&dropped_slot, MoveResult::Failed))),
        },
    );
    // A queue that never runs the task (stopped) drops it, and with it the sender: that is a failed move.
    Box::pin(async move { rx.await.unwrap_or(MoveResult::Failed) })
}

/// TS `safely`: a hook that panics is logged, never lets the move's task die with the old message half retired.
fn safely(key: &str, hook: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(hook)).is_err() {
        log_warn!("telegram", "card {key}: the hook after retiring its old message panicked");
    }
}

/// Deletes the old message; when Telegram refuses, it says the card moved down and keeps no buttons.
fn retire_old(chat_id: &str, key: &str, old_id: i64, retired: RetiredHook, rekeyed: Arc<AtomicBool>) -> Task {
    // (attempts, delete refused)
    let state = Arc::new(Mutex::new((0u32, false)));
    let (chat, key) = (chat_id.to_owned(), key.to_owned());
    let run = Arc::new(move |client: Arc<super::client::Client>| {
        let (state, chat, key, retired, rekeyed) = (state.clone(), chat.clone(), key.clone(), retired.clone(), rekeyed.clone());
        let fut: BoxFut<Outcome> = Box::pin(async move {
            // The records still name the old message: it stays, and so does everything it shows.
            if !rekeyed.load(Ordering::SeqCst) {
                return Outcome::Done;
            }
            let (mut n, refused) = {
                let mut s = state.lock().unwrap();
                s.0 += 1;
                *s
            };
            if !refused {
                let del = client.delete_message(&chat, old_id).await;
                match &del {
                    Ok(_) => {
                        safely(&key, || retired(old_id, true));
                        return Outcome::Done;
                    }
                    Err(f) if already_gone(&f.description) => {
                        safely(&key, || retired(old_id, true));
                        return Outcome::Done;
                    }
                    Err(f) => {
                        let outcome = outcome_of(&Err(f.clone()), n);
                        if matches!(outcome, Outcome::Retry { .. }) {
                            return outcome;
                        }
                        let why = match &outcome {
                            Outcome::Failed(w) => w.clone(),
                            _ => f.description.clone(),
                        };
                        log_info!("telegram", "card {key} in chat {chat}: old message {old_id} not deleted ({why}); it says the card moved down");
                        *state.lock().unwrap() = (1, true);
                        n = 1;
                    }
                }
            }
            // An edit with no keyboard takes the buttons off as well.
            let edit = client.edit_message_text(&chat, old_id, CARD_MOVED_DOWN_HTML, None, true).await;
            let outcome = outcome_of(&edit.map(|_| ()), n);
            match &outcome {
                Outcome::Retry { .. } => return outcome,
                Outcome::Failed(why) => {
                    log_warn!("telegram", "card {key} in chat {chat}: old message {old_id} could not be rewritten either ({why})")
                }
                Outcome::Done => {}
            }
            safely(&key, || retired(old_id, false));
            Outcome::Done
        });
        fut
    });
    Task { key: None, final_: true, label: "card move: old message".into(), run, on_dropped: None }
}

#[cfg(test)]
mod tests {
    use super::super::client::fake::{client, refused, Fake};
    use super::super::send_queue::Options;
    use super::*;
    use std::time::Duration;

    fn queue(fake: &Arc<Fake>) -> SendQueue {
        SendQueue::new(Arc::new(client(fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO })
    }

    fn card(waiting: Arc<AtomicBool>, rows: Vec<Value>) -> MovableCard {
        MovableCard {
            key: "card:a".into(),
            message_id: 7,
            still_waiting: Arc::new(move || waiting.load(Ordering::SeqCst)),
            view: Arc::new(move || Some(("<b>Card</b>".into(), rows.clone()))),
        }
    }

    type Log = Arc<Mutex<Vec<String>>>;

    fn hooks(log: &Log, fail: bool) -> MoveHooks {
        let (a, b) = (log.clone(), log.clone());
        MoveHooks {
            moved: Arc::new(move |o, n| {
                a.lock().unwrap().push(format!("moved {o}->{n}"));
                if fail { Err("db".into()) } else { Ok(()) }
            }),
            retired: Arc::new(move |o, d| b.lock().unwrap().push(format!("retired {o} {d}"))),
        }
    }

    fn methods(fake: &Fake) -> Vec<String> {
        fake.calls.lock().unwrap().iter().map(|(m, _)| m.clone()).collect()
    }

    #[tokio::test]
    async fn sends_the_copy_silently_rekeys_then_deletes_the_old_message() {
        let fake = Fake::new();
        let q = queue(&fake);
        let log: Log = Arc::default();
        let rows = vec![json!([{"text":"OK","callback_data":"x"}])];
        let r = move_card_to_bottom(&q, "5", card(Arc::new(AtomicBool::new(true)), rows), hooks(&log, false)).await;
        assert_eq!(r, MoveResult::Moved);
        q.when_idle().await;
        let sent = fake.sent("sendMessage");
        assert_eq!(sent[0]["text"], "<b>Card</b>");
        assert_eq!(sent[0]["disable_notification"], true);
        assert_eq!(sent[0]["reply_markup"]["inline_keyboard"][0][0]["callback_data"], "x");
        assert_eq!(fake.sent("deleteMessage")[0]["message_id"], 7);
        assert_eq!(*log.lock().unwrap(), vec!["moved 7->101".to_string(), "retired 7 true".into()]);
    }

    #[tokio::test]
    async fn an_old_message_telegram_will_not_delete_says_the_card_moved_down_with_no_buttons() {
        let fake = Fake::new();
        fake.script("deleteMessage", refused(400, "Bad Request: message can't be deleted for everyone"));
        let q = queue(&fake);
        let log: Log = Arc::default();
        assert_eq!(move_card_to_bottom(&q, "5", card(Arc::new(AtomicBool::new(true)), vec![]), hooks(&log, false)).await, MoveResult::Moved);
        q.when_idle().await;
        let edit = &fake.sent("editMessageText")[0];
        assert_eq!(edit["message_id"], 7);
        assert_eq!(edit["text"], CARD_MOVED_DOWN_HTML);
        assert!(edit.get("reply_markup").is_none(), "no keyboard: the buttons go too");
        assert_eq!(log.lock().unwrap().last().unwrap(), "retired 7 false");
    }

    #[tokio::test]
    async fn a_maybe_sent_copy_or_a_refusal_leaves_the_old_message() {
        let fake = Fake::new();
        fake.script(
            "sendMessage",
            Err(super::super::client::Failure { error_code: None, description: "timeout".into(), retry_after: None, maybe_sent: true }),
        );
        let q = queue(&fake);
        let log: Log = Arc::default();
        assert_eq!(move_card_to_bottom(&q, "5", card(Arc::new(AtomicBool::new(true)), vec![]), hooks(&log, false)).await, MoveResult::Failed);
        fake.script("sendMessage", refused(403, "Forbidden: bot was blocked by the user"));
        assert_eq!(move_card_to_bottom(&q, "5", card(Arc::new(AtomicBool::new(true)), vec![]), hooks(&log, false)).await, MoveResult::Failed);
        q.when_idle().await;
        assert!(fake.sent("deleteMessage").is_empty() && fake.sent("editMessageText").is_empty());
        assert!(log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_card_answered_before_or_while_moving_ends_and_its_copy_goes() {
        let fake = Fake::new();
        let q = queue(&fake);
        let log: Log = Arc::default();
        assert_eq!(move_card_to_bottom(&q, "5", card(Arc::new(AtomicBool::new(false)), vec![]), hooks(&log, false)).await, MoveResult::Ended);
        assert!(fake.sent("sendMessage").is_empty());
        // Answered while the copy was on its way: the view reads the flag and turns it off as it is drawn.
        let waiting = Arc::new(AtomicBool::new(true));
        let mut c = card(waiting.clone(), vec![]);
        c.view = Arc::new(move || {
            waiting.store(false, Ordering::SeqCst);
            Some(("<b>Card</b>".into(), vec![]))
        });
        fake.script("deleteMessage", refused(400, "Bad Request: message can't be deleted"));
        assert_eq!(move_card_to_bottom(&q, "5", c, hooks(&log, false)).await, MoveResult::Ended);
        q.when_idle().await;
        let copy = fake.sent("sendMessage")[0].clone();
        assert_eq!(fake.sent("deleteMessage")[0]["message_id"], 101);
        assert_eq!(fake.sent("editMessageText")[0]["text"], CARD_COPY_DONE_HTML);
        assert!(copy.is_object());
        assert!(log.lock().unwrap().is_empty(), "nothing re-keyed");
    }

    #[tokio::test]
    async fn records_that_cannot_follow_keep_the_old_message() {
        let fake = Fake::new();
        let q = queue(&fake);
        let log: Log = Arc::default();
        assert_eq!(move_card_to_bottom(&q, "5", card(Arc::new(AtomicBool::new(true)), vec![]), hooks(&log, true)).await, MoveResult::Moved);
        q.when_idle().await;
        assert!(fake.sent("deleteMessage").is_empty() && fake.sent("editMessageText").is_empty());
        assert_eq!(*log.lock().unwrap(), vec!["moved 7->101".to_string()]);
    }

    #[tokio::test]
    async fn a_refused_link_button_goes_in_the_text() {
        let fake = Fake::new();
        fake.script("sendMessage", refused(400, "Bad Request: BUTTON_URL_INVALID"));
        let q = queue(&fake);
        let rows = vec![json!([{"text":"Open","url":"http://x"}, {"text":"OK","callback_data":"x"}])];
        let log: Log = Arc::default();
        assert_eq!(move_card_to_bottom(&q, "5", card(Arc::new(AtomicBool::new(true)), rows), hooks(&log, false)).await, MoveResult::Moved);
        let again = &fake.sent("sendMessage")[1];
        assert_eq!(again["text"], "<b>Card</b>\n\nOpen: http://x");
        assert_eq!(again["reply_markup"]["inline_keyboard"], json!([[{"text":"OK","callback_data":"x"}]]));
        assert_eq!(methods(&fake)[..2], ["sendMessage".to_string(), "sendMessage".into()]);
    }
}
