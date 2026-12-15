//! Where the user last spoke to each chat from, and how a request reaches that device (`user-device-registry.ts`,
//! `open-for-user-broker.ts`, the `user_open` half of `ws/global.ts`).
//!
//! - [`Registry`]: a PPM browser tab (by its per-tab id, the one chat sockets carry as `?clientId=`) or a Telegram chat,
//!   written when the user's own words or answers reach a chat, read by `open_for_user`, which opens a tab only on that
//!   device. Good for [`USER_DEVICE_FRESH_MS`]; memory only, so a restart forgets it and the next answer writes it again.
//! - [`Tabs`]: the `/ws/global` sockets that named their tab, so a request goes to one tab rather than to every screen.
//! - [`Broker`]: one `user_open` on its way to a tab, settled by the first `user_open_result` naming it from that same
//!   tab, or given up after [`OPEN_FOR_USER_TIMEOUT`].
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        LazyLock, Mutex,
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

/// How long after the user last answered or wrote to a chat the device they used still counts as theirs.
pub(crate) const USER_DEVICE_FRESH_MS: i64 = 15 * 60_000;
/// How long the device has to say it opened the tab.
pub(crate) const OPEN_FOR_USER_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SESSIONS: usize = 500;

pub(crate) const USER_OPEN_EVENT: &str = "user_open";
pub(crate) const USER_OPEN_RESULT_EVENT: &str = "user_open_result";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UserDevice {
    Browser { client_id: String, at: i64 },
    Telegram { chat_id: String, at: i64 },
}

impl UserDevice {
    pub(crate) fn at(&self) -> i64 {
        match self {
            Self::Browser { at, .. } | Self::Telegram { at, .. } => *at,
        }
    }
}

/// A tab's id when it is a well-formed one (`chatClientIdFrom`); `None` for anything else.
pub(crate) fn client_id_from(raw: Option<&str>) -> Option<String> {
    raw.filter(|r| (8..=64).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .map(str::to_owned)
}

/// The device a card answer came from: the PPM tab, or the Telegram chat; `None` when it names neither (an older PPM
/// tab sends no id, and is then not a device `open_for_user` can reach).
pub(crate) fn device_of_actor(telegram: bool, client_id: Option<&str>, telegram_chat: Option<&str>, at: i64) -> Option<UserDevice> {
    if telegram {
        return telegram_chat.filter(|c| !c.is_empty()).map(|c| UserDevice::Telegram { chat_id: c.into(), at });
    }
    client_id_from(client_id).map(|client_id| UserDevice::Browser { client_id, at })
}

pub(crate) struct Registry {
    devices: Mutex<Vec<(String, UserDevice)>>,
    fresh_ms: i64,
}

impl Registry {
    pub(crate) fn new(fresh_ms: i64) -> Self {
        Self { devices: Mutex::default(), fresh_ms }
    }

    pub(crate) fn note(&self, session: &str, device: UserDevice) {
        let mut all = self.devices.lock().unwrap();
        all.retain(|(s, _)| s != session);
        all.push((session.to_owned(), device));
        // The oldest entries go first: a long-lived server must not keep every chat ever answered.
        let over = all.len().saturating_sub(MAX_SESSIONS);
        all.drain(..over);
    }

    pub(crate) fn forget(&self, session: &str) {
        self.devices.lock().unwrap().retain(|(s, _)| s != session);
    }

    /// The user answered or wrote from somewhere: that device, or no device at all when it cannot be reached (an older
    /// tab must not leave an earlier device standing in for it).
    pub(crate) fn note_or_forget(&self, session: &str, device: Option<UserDevice>) {
        match device {
            Some(d) => self.note(session, d),
            None => self.forget(session),
        }
    }

    /// The device the user spoke from, while it is still recent.
    pub(crate) fn current(&self, session: &str, now: i64) -> Option<UserDevice> {
        let all = self.devices.lock().unwrap();
        let (_, device) = all.iter().find(|(s, _)| s == session)?;
        (now - device.at() <= self.fresh_ms).then(|| device.clone())
    }
}

pub(crate) static DEVICES: LazyLock<Registry> = LazyLock::new(|| Registry::new(USER_DEVICE_FRESH_MS));

/// The `/ws/global` sockets that named their browser tab.
#[derive(Default)]
pub(crate) struct Tabs {
    next: AtomicU64,
    open: Mutex<Vec<(u64, String, Option<String>, mpsc::UnboundedSender<String>)>>,
}

/// Holds a socket's place in [`Tabs`]; dropped with the socket.
pub(crate) struct TabSlot(u64);

impl Drop for TabSlot {
    fn drop(&mut self) {
        TABS.open.lock().unwrap().retain(|(id, ..)| *id != self.0);
    }
}

impl Tabs {
    /// A socket of tab `client_id`, authenticated with `token`: what it is sent arrives on the receiver.
    pub(crate) fn register(&self, client_id: String, token: Option<String>) -> (TabSlot, mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.open.lock().unwrap().push((id, client_id, token, tx));
        (TabSlot(id), rx)
    }

    /// Whether a tab with this id has a `/ws/global` socket open right now.
    pub(crate) fn is_live(&self, client_id: &str) -> bool {
        self.open.lock().unwrap().iter().any(|(_, id, _, tx)| id == client_id && !tx.is_closed())
    }

    /// Sends to one socket of the tab with this id (the last one it opened) whose token `valid` still accepts; how many
    /// it went to. Never a broadcast: the request names a chat or a file of the user's.
    pub(crate) fn send(&self, client_id: &str, payload: &Value, valid: impl Fn(Option<&str>) -> bool) -> usize {
        let text = payload.to_string();
        let open = self.open.lock().unwrap();
        for (_, id, token, tx) in open.iter().rev() {
            if id == client_id && valid(token.as_deref()) && tx.send(text.clone()).is_ok() {
                return 1;
            }
        }
        0
    }
}

pub(crate) static TABS: LazyLock<Tabs> = LazyLock::new(Tabs::default);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OpenOutcome {
    Opened,
    Failed(String),
    NoDevice,
    Timeout,
}

/// A tab's answer: its request id, whether it opened, and why not. `None` for anything malformed.
pub(crate) fn parse_result(raw: &Value) -> Option<(String, bool, Option<String>)> {
    if raw["type"] != USER_OPEN_RESULT_EVENT {
        return None;
    }
    let id = raw["requestId"].as_str().filter(|r| (8..=64).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))?;
    let ok = raw["ok"].as_bool()?;
    let error = raw["error"].as_str().filter(|e| !e.is_empty()).map(|e| e.chars().take(300).collect());
    Some((id.to_owned(), ok, error))
}

pub(crate) struct Broker {
    pending: Mutex<HashMap<String, (String, oneshot::Sender<OpenOutcome>)>>,
    timeout: Duration,
}

impl Broker {
    pub(crate) fn new(timeout: Duration) -> Self {
        Self { pending: Mutex::default(), timeout }
    }

    /// Sends `request` (a `user_open` without its id) to the tab through `send`, and waits for that tab's answer.
    pub(crate) async fn open(&self, client_id: &str, mut request: Value, send: impl FnOnce(&Value) -> usize) -> OpenOutcome {
        let request_id = uuid::Uuid::new_v4().to_string();
        request["requestId"] = json!(request_id);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(request_id.clone(), (client_id.to_owned(), tx));
        if send(&request) == 0 {
            self.pending.lock().unwrap().remove(&request_id);
            return OpenOutcome::NoDevice;
        }
        let outcome = tokio::time::timeout(self.timeout, rx).await;
        self.pending.lock().unwrap().remove(&request_id);
        match outcome {
            Ok(Ok(o)) => o,
            _ => OpenOutcome::Timeout,
        }
    }

    /// A tab's answer; true when it settled a request that very tab was sent.
    pub(crate) fn settle(&self, client_id: Option<&str>, result: &Value) -> bool {
        let Some((id, ok, error)) = parse_result(result) else { return false };
        let mut pending = self.pending.lock().unwrap();
        match pending.get(&id) {
            Some((tab, _)) if Some(tab.as_str()) == client_id => {}
            _ => return false,
        }
        let (_, tx) = pending.remove(&id).unwrap();
        let outcome = if ok { OpenOutcome::Opened } else { OpenOutcome::Failed(error.unwrap_or_else(|| "The tab could not be opened.".into())) };
        tx.send(outcome).is_ok()
    }

    #[cfg(test)]
    fn pending_count(&self) -> usize {
        self.pending.lock().unwrap().len()
    }
}

pub(crate) static BROKER: LazyLock<Broker> = LazyLock::new(|| Broker::new(OPEN_FOR_USER_TIMEOUT));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_answers_device_is_the_tab_or_the_telegram_chat_and_nothing_for_a_tab_with_no_id() {
        assert_eq!(device_of_actor(false, Some("tab-1234abcd"), None, 5), Some(UserDevice::Browser { client_id: "tab-1234abcd".into(), at: 5 }));
        assert_eq!(device_of_actor(true, None, Some("42"), 5), Some(UserDevice::Telegram { chat_id: "42".into(), at: 5 }));
        assert_eq!(device_of_actor(false, None, None, 5), None);
        assert_eq!(device_of_actor(false, Some("bad id!"), None, 5), None);
    }

    #[test]
    fn the_device_is_the_latest_one_while_recent_and_a_tab_with_no_id_clears_it() {
        let reg = Registry::new(USER_DEVICE_FRESH_MS);
        reg.note("s", UserDevice::Browser { client_id: "tab-user-123456".into(), at: 1 });
        assert_eq!(reg.current("s", 4), Some(UserDevice::Browser { client_id: "tab-user-123456".into(), at: 1 }));
        reg.note_or_forget("s", device_of_actor(false, Some("tab-other-12345"), None, 5));
        assert_eq!(reg.current("s", 6), Some(UserDevice::Browser { client_id: "tab-other-12345".into(), at: 5 }));
        reg.note_or_forget("s", device_of_actor(false, None, None, 7));
        assert_eq!(reg.current("s", 8), None);
        reg.note("s", UserDevice::Telegram { chat_id: "42".into(), at: 10 });
        assert_eq!(reg.current("s", 10 + USER_DEVICE_FRESH_MS + 1), None);
    }

    #[test]
    fn the_registry_keeps_at_most_its_cap_dropping_the_oldest() {
        let reg = Registry::new(USER_DEVICE_FRESH_MS);
        for i in 0..MAX_SESSIONS + 3 {
            reg.note(&format!("s{i}"), UserDevice::Telegram { chat_id: "1".into(), at: 0 });
        }
        assert_eq!(reg.current("s0", 0), None);
        assert!(reg.current(&format!("s{}", MAX_SESSIONS + 2), 0).is_some());
    }

    #[tokio::test]
    async fn a_request_is_settled_only_by_the_tab_it_was_sent_to_and_gives_up_with_no_tab() {
        let broker = std::sync::Arc::new(Broker::new(Duration::from_secs(5)));
        let sent = std::sync::Arc::new(Mutex::new(None::<Value>));
        let (b, s) = (broker.clone(), sent.clone());
        let pending = tokio::spawn(async move {
            b.open("tab-a1b2c3d4", json!({"type":"user_open","kind":"file","projectName":"demo","filePath":"a.ts"}), |req| {
                *s.lock().unwrap() = Some(req.clone());
                1
            })
            .await
        });
        let id = loop {
            if let Some(req) = sent.lock().unwrap().clone() {
                break req["requestId"].as_str().unwrap().to_owned();
            }
            tokio::task::yield_now().await;
        };
        let answer = json!({"type":"user_open_result","requestId":id,"ok":true});
        assert!(!broker.settle(Some("tab-other123"), &answer));
        assert!(broker.settle(Some("tab-a1b2c3d4"), &answer));
        assert_eq!(pending.await.unwrap(), OpenOutcome::Opened);
        let none = broker.open("tab-a1b2c3d4", json!({"type":"user_open"}), |_| 0).await;
        assert_eq!(none, OpenOutcome::NoDevice);
        assert_eq!(broker.pending_count(), 0);
    }

    #[test]
    fn a_tab_gets_requests_only_on_its_newest_socket_whose_token_still_holds() {
        let tabs = Tabs::default();
        let (_a, mut ra) = tabs.register("tab-a1b2c3d4".into(), Some("old".into()));
        let (_b, mut rb) = tabs.register("tab-a1b2c3d4".into(), Some("new".into()));
        assert_eq!(tabs.send("tab-a1b2c3d4", &json!({"x":1}), |t| t == Some("new")), 1);
        assert!(rb.try_recv().is_ok() && ra.try_recv().is_err());
        assert_eq!(tabs.send("tab-a1b2c3d4", &json!({"x":1}), |_| false), 0);
        assert_eq!(tabs.send("tab-nobody123", &json!({"x":1}), |_| true), 0);
    }

    #[test]
    fn a_malformed_answer_is_dropped() {
        assert!(parse_result(&json!({"type":"user_open_result","requestId":"short","ok":true})).is_none());
        assert!(parse_result(&json!({"type":"user_open_result","requestId":"abcdefgh-1234","ok":"yes"})).is_none());
        assert_eq!(
            parse_result(&json!({"type":"user_open_result","requestId":"abcdefgh-1234","ok":false,"error":"x"})),
            Some(("abcdefgh-1234".into(), false, Some("x".into())))
        );
    }
}
