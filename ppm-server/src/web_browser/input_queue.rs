//! One viewer's input, in the order it was sent, handled one message at a time by a task of its
//! own, so the socket's reader never waits on Chrome.
//!
//! Chrome answers `Input.dispatchMouseEvent` for a wheel or a mouse move only after the renderer
//! has handled it, about one vsync (16.9 ms measured). A trackpad or a 120 Hz screen sends wheels
//! and moves faster than that. When the reader awaited each message, those piled up in front of the
//! viewer's `frame.ack`s, the pacer held Chrome for want of acks, and a 120 Hz scroll fell to 2 fps
//! with seconds of lag (ppm/90). So the reader hands input here and keeps reading, and while one
//! message waits on Chrome the next wheels are summed and the next mouse moves keep only the last
//! position. Only a message at the tail is merged into, so nothing ever moves past a click or a key.

use std::collections::VecDeque;
use std::sync::Mutex;

use tokio::sync::Notify;

use super::protocol::ClientMessage;

/// The protocol's own bound on a wheel delta (`protocol.rs`), kept for a sum of them.
const WHEEL_LIMIT: f64 = 10_000.0;

#[derive(Default)]
pub struct InputQueue {
    state: Mutex<QueueState>,
    ready: Notify,
}

#[derive(Default)]
struct QueueState {
    items: VecDeque<ClientMessage>,
    closed: bool,
}

/// Messages the reader handles itself, at once: they never wait on Chrome, and an ack held behind
/// input is what stalled the stream.
pub fn handled_by_reader(msg: &ClientMessage) -> bool {
    matches!(msg, ClientMessage::FrameAck { .. } | ClientMessage::Visibility { .. })
}

impl InputQueue {
    pub fn push(&self, msg: ClientMessage) {
        {
            let mut g = self.state.lock().unwrap();
            if g.closed {
                return;
            }
            if let Some(last) = g.items.back_mut() {
                if merge_into(last, &msg) {
                    return;
                }
            }
            g.items.push_back(msg);
        }
        self.ready.notify_one();
    }

    /// Drops what has not been handled and ends `next`; the message being handled finishes.
    pub fn close(&self) {
        {
            let mut g = self.state.lock().unwrap();
            g.closed = true;
            g.items.clear();
        }
        self.ready.notify_one();
    }

    pub async fn next(&self) -> Option<ClientMessage> {
        loop {
            {
                let mut g = self.state.lock().unwrap();
                if g.closed {
                    return None;
                }
                if let Some(m) = g.items.pop_front() {
                    return Some(m);
                }
            }
            self.ready.notified().await;
        }
    }

    #[cfg(test)]
    fn pending(&self) -> Vec<ClientMessage> {
        self.state.lock().unwrap().items.iter().cloned().collect()
    }
}

/// Folds `next` into `last` when both are wheels (deltas summed, latest position) or both are
/// mouse moves (latest wins). Anything else stays its own message.
fn merge_into(last: &mut ClientMessage, next: &ClientMessage) -> bool {
    match (last, next) {
        (
            ClientMessage::Wheel { x_frac, y_frac, dx, dy },
            ClientMessage::Wheel { x_frac: nx, y_frac: ny, dx: ndx, dy: ndy },
        ) => {
            *x_frac = *nx;
            *y_frac = *ny;
            *dx = (*dx + ndx).clamp(-WHEEL_LIMIT, WHEEL_LIMIT);
            *dy = (*dy + ndy).clamp(-WHEEL_LIMIT, WHEEL_LIMIT);
            true
        }
        (last @ ClientMessage::Pointer { down: None, .. }, ClientMessage::Pointer { down: None, .. }) => {
            *last = next.clone();
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    fn wheel(x: f64, dy: f64) -> ClientMessage {
        ClientMessage::Wheel { x_frac: x, y_frac: 0.5, dx: 0.0, dy }
    }
    fn mv(x: f64) -> ClientMessage {
        ClientMessage::Pointer { x_frac: x, y_frac: 0.5, button: "none".into(), down: None, click_count: None }
    }
    fn click(down: bool) -> ClientMessage {
        ClientMessage::Pointer { x_frac: 0.5, y_frac: 0.5, button: "left".into(), down: Some(down), click_count: Some(1) }
    }

    #[test]
    fn wheels_waiting_together_are_summed_at_the_latest_position() {
        let q = InputQueue::default();
        for i in 0..10 {
            q.push(wheel(0.1 * i as f64, 40.0));
        }
        match q.pending().as_slice() {
            [ClientMessage::Wheel { x_frac, dy, .. }] => {
                assert_eq!(*dy, 400.0);
                assert!((*x_frac - 0.9).abs() < 1e-9);
            }
            other => panic!("one summed wheel expected, got {other:?}"),
        }
    }

    #[test]
    fn a_summed_wheel_keeps_the_protocol_bound() {
        let q = InputQueue::default();
        for _ in 0..5 {
            q.push(wheel(0.5, -9_000.0));
        }
        assert!(matches!(q.pending().as_slice(), [ClientMessage::Wheel { dy, .. }] if *dy == -WHEEL_LIMIT));
    }

    #[test]
    fn mouse_moves_waiting_together_keep_only_the_last() {
        let q = InputQueue::default();
        for i in 0..50 {
            q.push(mv(i as f64 / 100.0));
        }
        assert!(matches!(q.pending().as_slice(), [ClientMessage::Pointer { x_frac, down: None, .. }] if (*x_frac - 0.49).abs() < 1e-9));
    }

    #[test]
    fn nothing_is_merged_across_a_click_a_key_or_another_kind() {
        let q = InputQueue::default();
        q.push(mv(0.1));
        q.push(mv(0.2));
        q.push(click(true));
        q.push(mv(0.3));
        q.push(click(false));
        q.push(wheel(0.5, 10.0));
        q.push(mv(0.4));
        q.push(wheel(0.5, 10.0));
        q.push(ClientMessage::Text { text: "a".into() });
        q.push(wheel(0.5, 10.0));
        let kinds: Vec<String> = q
            .pending()
            .iter()
            .map(|m| match m {
                ClientMessage::Pointer { down: None, x_frac, .. } => format!("move{x_frac}"),
                ClientMessage::Pointer { down: Some(d), .. } => format!("click{d}"),
                ClientMessage::Wheel { dy, .. } => format!("wheel{dy}"),
                ClientMessage::Text { .. } => "text".into(),
                _ => "other".into(),
            })
            .collect();
        assert_eq!(
            kinds,
            ["move0.2", "clicktrue", "move0.3", "clickfalse", "wheel10", "move0.4", "wheel10", "text", "wheel10"]
        );
    }

    #[test]
    fn only_acks_and_visibility_skip_the_queue() {
        assert!(handled_by_reader(&ClientMessage::FrameAck { seq: 1 }));
        assert!(handled_by_reader(&ClientMessage::Visibility { visible: true }));
        assert!(!handled_by_reader(&wheel(0.5, 1.0)));
        assert!(!handled_by_reader(&mv(0.5)));
        assert!(!handled_by_reader(&ClientMessage::Takeover));
    }

    #[tokio::test]
    async fn next_waits_for_a_push_and_close_ends_it_dropping_the_rest() {
        let q = Arc::new(InputQueue::default());
        let q2 = q.clone();
        let waiter = tokio::spawn(async move { q2.next().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        q.push(wheel(0.5, 1.0));
        let got = tokio::time::timeout(Duration::from_secs(1), waiter).await.unwrap().unwrap();
        assert!(matches!(got, Some(ClientMessage::Wheel { .. })));

        q.push(click(true));
        q.push(click(false));
        q.close();
        assert!(q.next().await.is_none());
        q.push(click(true));
        assert!(q.pending().is_empty());
    }

    #[tokio::test]
    async fn a_merge_while_the_worker_is_busy_is_seen_by_its_next_pop() {
        let q = InputQueue::default();
        q.push(wheel(0.5, 10.0));
        let first = q.next().await; // the worker took one; it is now "waiting on Chrome"
        assert!(matches!(first, Some(ClientMessage::Wheel { dy, .. }) if dy == 10.0));
        q.push(wheel(0.5, 20.0));
        q.push(wheel(0.5, 30.0));
        assert!(matches!(q.next().await, Some(ClientMessage::Wheel { dy, .. }) if dy == 50.0));
    }
}
