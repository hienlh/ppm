//! One viewer's input, in the order it was sent, handled one message at a time by a task of its
//! own, so the socket's reader never waits on Chrome.
//!
//! Chrome answers `Input.dispatchMouseEvent` for a wheel or a mouse move only after the renderer
//! has handled it, about one vsync (16.9 ms measured). A trackpad or a 120 Hz screen sends wheels
//! and moves faster than that. When the reader awaited each message, those piled up in front of the
//! viewer's `frame.ack`s, the pacer held Chrome for want of acks, and a 120 Hz scroll fell to 2 fps
//! with seconds of lag (ppm/90). So the reader hands input here and keeps reading, and while one
//! message waits on Chrome the next wheels are summed and the next mouse moves keep only the last
//! position. A wheel or move merges only within the run of wheels and moves at the tail, so nothing
//! ever moves past a click or a key; within that run each wheel carries its own position, so a
//! scroll and a hover at once still make at most one of each.

use std::collections::VecDeque;
use std::sync::Mutex;

use tokio::sync::Notify;

use super::protocol::ClientMessage;

/// The protocol's own bound on a wheel delta (`protocol.rs`), kept for a sum of them.
const WHEEL_LIMIT: f64 = 10_000.0;
/// Input a viewer may have waiting. Wheels and moves merge, so only clicks, keys and text can pile
/// up, and only while Chrome does not answer (a stuck renderer waits 30 s per call); past this the
/// socket is closed rather than replaying minutes of input late. The viewer reconnects.
pub const MAX_PENDING: usize = 1024;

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
    /// False when the queue no longer takes input: closed (its worker ended) or full. The reader
    /// then closes the socket.
    pub fn push(&self, msg: ClientMessage) -> bool {
        {
            let mut g = self.state.lock().unwrap();
            if g.closed {
                return false;
            }
            if merge_into_tail_run(&mut g.items, &msg) {
                return true;
            }
            if g.items.len() >= MAX_PENDING {
                return false;
            }
            g.items.push_back(msg);
        }
        self.ready.notify_one();
        true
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

/// Closes the queue when dropped: held by the worker, so a worker that ends for any reason (a panic
/// included) stops taking input instead of leaving the reader pushing into a queue nobody reads.
pub struct CloseOnDrop(pub std::sync::Arc<InputQueue>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn is_wheel_or_move(m: &ClientMessage) -> bool {
    matches!(m, ClientMessage::Wheel { .. } | ClientMessage::Pointer { down: None, .. })
}

/// Folds a wheel or move into one of its kind within the run of wheels and moves at the tail.
fn merge_into_tail_run(items: &mut VecDeque<ClientMessage>, next: &ClientMessage) -> bool {
    if !is_wheel_or_move(next) {
        return false;
    }
    for item in items.iter_mut().rev() {
        if !is_wheel_or_move(item) {
            return false;
        }
        if merge_into(item, next) {
            return true;
        }
    }
    false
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
            // The two wheels around move0.4 are one run of wheels and moves: they merge.
            ["move0.2", "clicktrue", "move0.3", "clickfalse", "wheel20", "move0.4", "text", "wheel10"]
        );
    }

    #[test]
    fn a_scroll_and_a_hover_at_once_keep_one_of_each() {
        let q = InputQueue::default();
        for i in 0..20 {
            q.push(wheel(0.5, 10.0));
            q.push(mv(i as f64 / 100.0));
        }
        match q.pending().as_slice() {
            [ClientMessage::Wheel { dy, .. }, ClientMessage::Pointer { x_frac, down: None, .. }] => {
                assert_eq!(*dy, 200.0);
                assert!((*x_frac - 0.19).abs() < 1e-9);
            }
            other => panic!("one wheel and one move expected, got {other:?}"),
        }
    }

    #[test]
    fn a_full_queue_refuses_input_but_still_merges() {
        let q = InputQueue::default();
        for _ in 0..MAX_PENDING {
            assert!(q.push(ClientMessage::Text { text: "a".into() }));
        }
        assert!(!q.push(ClientMessage::Text { text: "b".into() }));
        assert!(!q.push(wheel(0.5, 1.0)), "no wheel run at the tail to merge into");
        let q = InputQueue::default();
        for _ in 0..MAX_PENDING - 1 {
            q.push(ClientMessage::Text { text: "a".into() });
        }
        assert!(q.push(wheel(0.5, 1.0)));
        assert!(q.push(wheel(0.5, 1.0)), "merged, so it fits");
        assert!(!q.push(mv(0.5)));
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
        assert!(!q.push(click(true)), "a closed queue refuses input");
        assert!(q.pending().is_empty());
    }

    #[tokio::test]
    async fn a_worker_that_panics_closes_its_queue() {
        let q = Arc::new(InputQueue::default());
        let q2 = q.clone();
        let worker = tokio::spawn(async move {
            let _closer = CloseOnDrop(q2.clone());
            let _ = q2.next().await;
            panic!("handler failed");
        });
        assert!(q.push(click(true)));
        assert!(worker.await.unwrap_err().is_panic());
        assert!(!q.push(click(false)), "the reader sees the worker is gone");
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
