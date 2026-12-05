//! TS `waitForTurnBinding` (`src/server/ws/chat-inject.ts:95-131`): the moment a delivered message's turn is named by the
//! provider. For Claude that is the CLI's prompt hook, which Rust records when the turn's `init` arrives
//! (`socket.rs`, where `trace_turn_started` is written); [`bound`] is called there.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::oneshot;

/// Ids of the messages the server's own door sent (TS `CLIENT_ID_PREFIX`): only theirs are remembered and answered.
pub(crate) const CLIENT_ID_PREFIX: &str = "session-";
/// Bindings already seen, for a waiter that registers late (TS `MAX_REMEMBERED_BINDINGS`, `recentBindings`).
const MAX_REMEMBERED: usize = 500;

#[derive(Default)]
struct Bindings {
    recent: VecDeque<String>,
    waiters: HashMap<String, Vec<oneshot::Sender<()>>>,
}

static BINDINGS: Mutex<Option<Bindings>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Bindings) -> T) -> T {
    let mut guard = BINDINGS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(guard.get_or_insert_with(Bindings::default))
}

/// The turn opened by the message `client_message_id` has been named. As TS's `onTurnBinding` listener, only an id
/// the server's door sent (`session-…`) is remembered or answered; a remembered id keeps its first place, as a
/// `Map.set` of a key already there does, and the oldest goes past 500.
pub(crate) fn bound(client_message_id: &str) {
    if !client_message_id.starts_with(CLIENT_ID_PREFIX) {
        return;
    }
    let waiters = with(|b| {
        if !b.recent.iter().any(|c| c == client_message_id) {
            b.recent.push_back(client_message_id.to_owned());
            if b.recent.len() > MAX_REMEMBERED {
                b.recent.pop_front();
            }
        }
        b.waiters.remove(client_message_id).unwrap_or_default()
    });
    for w in waiters {
        let _ = w.send(());
    }
}

/// True once the message's turn is named; false when it is not within `timeout` (a turn still queued behind a card).
pub(crate) async fn wait(client_message_id: &str, timeout: Duration) -> bool {
    let rx = with(|b| {
        if b.recent.iter().any(|c| c == client_message_id) {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        b.waiters.entry(client_message_id.to_owned()).or_default().push(tx);
        Some(rx)
    });
    let Some(rx) = rx else { return true };
    let named = matches!(tokio::time::timeout(timeout, rx).await, Ok(Ok(())));
    if !named {
        with(|b| {
            if let Some(list) = b.waiters.get_mut(client_message_id) {
                list.retain(|w| !w.is_closed());
                if list.is_empty() {
                    b.waiters.remove(client_message_id);
                }
            }
        });
    }
    named
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_waiter_hears_the_binding_whether_it_came_first_or_after() {
        let waiting = tokio::spawn(async { wait("session-tb-later", Duration::from_secs(5)).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        bound("session-tb-later");
        assert!(waiting.await.unwrap());
        bound("session-tb-earlier");
        assert!(wait("session-tb-earlier", Duration::from_millis(10)).await);
    }

    #[tokio::test]
    async fn no_binding_within_the_timeout_is_false_and_leaves_no_waiter() {
        assert!(!wait("session-tb-never", Duration::from_millis(30)).await);
        assert!(with(|b| !b.waiters.contains_key("session-tb-never")));
    }

    #[tokio::test]
    async fn only_the_door_s_own_ids_are_remembered_or_answered() {
        // A browser's id (no `session-` prefix) neither wakes a waiter nor is kept for a late one, as in TS.
        let waiting = tokio::spawn(async { wait("tb-browser", Duration::from_millis(200)).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        bound("tb-browser");
        assert!(!waiting.await.unwrap());
        assert!(with(|b| !b.recent.iter().any(|c| c == "tb-browser")));
    }

    #[test]
    fn at_most_500_are_remembered_oldest_first_and_a_repeat_keeps_its_place() {
        bound("session-tb-cap-0");
        bound("session-tb-cap-1");
        bound("session-tb-cap-0");
        for i in 2..=MAX_REMEMBERED {
            bound(&format!("session-tb-cap-{i}"));
        }
        with(|b| {
            assert!(b.recent.len() <= MAX_REMEMBERED);
            assert!(!b.recent.iter().any(|c| c == "session-tb-cap-0"), "the first id is the oldest, a repeat did not move it");
            assert!(b.recent.iter().any(|c| c == &format!("session-tb-cap-{MAX_REMEMBERED}")));
        });
    }
}
