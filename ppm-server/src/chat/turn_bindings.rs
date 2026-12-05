//! TS `waitForTurnBinding` (`src/server/ws/chat-inject.ts:113`): the moment a delivered message's turn is named by the
//! provider. For Claude that is the CLI's prompt hook, which Rust records when the turn's `init` arrives
//! (`socket.rs`, where `trace_turn_started` is written); [`bound`] is called there.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::oneshot;

/// Bindings already seen, for a waiter that registers late (TS `recentBindings`).
const RECENT: usize = 256;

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

/// The turn opened by the message `client_message_id` has been named.
pub(crate) fn bound(client_message_id: &str) {
    let waiters = with(|b| {
        b.recent.push_back(client_message_id.to_owned());
        if b.recent.len() > RECENT {
            b.recent.pop_front();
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
        let waiting = tokio::spawn(async { wait("tb-later", Duration::from_secs(5)).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        bound("tb-later");
        assert!(waiting.await.unwrap());
        bound("tb-earlier");
        assert!(wait("tb-earlier", Duration::from_millis(10)).await);
    }

    #[tokio::test]
    async fn no_binding_within_the_timeout_is_false_and_leaves_no_waiter() {
        assert!(!wait("tb-never", Duration::from_millis(30)).await);
        assert!(with(|b| !b.waiters.contains_key("tb-never")));
    }
}
