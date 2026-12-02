//! A round trip to the user's device for an AI tool (`createDeviceBroker` of the pinned `tab-open-broker.ts`), and the
//! PPM Assistant's screen requests built on it (`assistant-ui-tools.ts`).
//!
//! Only a browser can open a tab or say what it shows, so a call hands a request to the one device chatting in the session
//! (`requesting_device::deliver`, strict) and waits for its answer. A pending request is bound to its session: an answer
//! from any other session is refused, so a device cannot settle a call it was never asked about. A session is known by the
//! id it goes by now (`canonical`), because Codex renames a new chat to its thread id during the first turn, after the
//! call's token was issued under the old one. Every entry leaves the map on its own timer, answered or not, and a session is
//! held to a few calls at once and a few dozen a minute: an agent talked into calling in a loop stops there.
use crate::mcp_http::text_result;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::{oneshot, watch};

/// The longest delay a JS timer holds (2^31 − 1 ms); the pinned broker never waits longer than this either.
const MAX_TIMER_MS: u64 = 2_147_483_647;
const MINUTE_MS: i64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    NoDevice,
    Timeout,
    Busy,
    RateLimited,
    Withdrawn,
}
impl Reason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NoDevice => "no-device",
            Self::Timeout => "timeout",
            Self::Busy => "busy",
            Self::RateLimited => "rate-limited",
            Self::Withdrawn => "withdrawn",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outcome {
    /// The device's answer, as it came (`{type, requestId, ok, data | error}`).
    Answered(Value),
    Failed { reason: Reason, message: String },
}

/// What a failed call tells the agent, worded for what the broker carries.
pub(crate) struct Messages {
    pub no_device: &'static str,
    pub busy: &'static str,
    pub rate_limited: fn(usize) -> String,
    pub timeout: fn(u64) -> String,
    pub withdrawn: &'static str,
}

pub(crate) type Delivery = Arc<dyn Fn(&str, &Value) -> usize + Send + Sync>;
pub(crate) type Canonical = Arc<dyn Fn(&str) -> String + Send + Sync>;
pub(crate) type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
/// Flips to true when the caller stops waiting (the MCP call was closed).
pub(crate) type Abort = watch::Receiver<bool>;

pub(crate) struct Config {
    pub messages: Messages,
    pub max_pending: usize,
    pub max_in_flight_per_session: usize,
    pub per_minute: usize,
    /// The wire request for one call.
    pub build: fn(&str, &Value) -> Value,
    /// Prefix of the warning logged when a delivery panics.
    pub log_tag: &'static str,
}

struct Pending {
    session: String,
    end: oneshot::Sender<Outcome>,
}
#[derive(Default)]
struct Inner {
    pending: HashMap<String, Pending>,
    recent: HashMap<String, Vec<i64>>,
}

pub(crate) struct DeviceBroker {
    cfg: Config,
    inner: Mutex<Inner>,
    delivery: Mutex<Option<Delivery>>,
    canonical: Mutex<Canonical>,
    now: Clock,
}

fn system_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// JS `Math.round(ms / 1000)`.
fn rounded_seconds(ms: u64) -> u64 {
    (ms as f64 / 1000.0 + 0.5).floor() as u64
}

impl DeviceBroker {
    pub(crate) fn new(cfg: Config) -> Self {
        Self { cfg, inner: Mutex::default(), delivery: Mutex::new(None), canonical: Mutex::new(Arc::new(|s| s.to_owned())), now: Arc::new(system_ms) }
    }
    pub(crate) fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }
    /// The chat engine registers how to reach a session's device and how to follow a session its provider renamed.
    pub(crate) fn set_delivery(&self, deliver: Option<Delivery>, canonical: Option<Canonical>) {
        *self.delivery.lock().unwrap() = deliver;
        *self.canonical.lock().unwrap() = canonical.unwrap_or_else(|| Arc::new(|s| s.to_owned()));
    }
    fn canon(&self, session: &str) -> String {
        let f = self.canonical.lock().unwrap().clone();
        f(session)
    }
    /// Locks the broker with every session name it holds already resolved by `canon`. `canon` reads the chats, so it is never
    /// called under this lock (`chat::socket`'s lock order): names are resolved with the lock released, and a name that
    /// appeared meanwhile sends it round once more.
    fn lock_resolved(&self) -> (std::sync::MutexGuard<'_, Inner>, HashMap<String, String>) {
        let mut names: HashMap<String, String> = HashMap::new();
        loop {
            let missing: Vec<String> = {
                let inner = self.inner.lock().unwrap();
                let missing: Vec<String> = inner
                    .pending
                    .values()
                    .map(|p| &p.session)
                    .chain(inner.recent.keys())
                    .filter(|n| !names.contains_key(n.as_str()))
                    .cloned()
                    .collect();
                if missing.is_empty() {
                    return (inner, names);
                }
                missing
            };
            for name in missing {
                let canonical = self.canon(&name);
                names.insert(name, canonical);
            }
        }
    }

    fn failed(&self, reason: Reason, message: String) -> Outcome {
        Outcome::Failed { reason, message }
    }

    /// Calls waiting on `session` (already canonical), including any asked under its old name.
    fn in_flight(&self, inner: &Inner, names: &HashMap<String, String>, session: &str) -> usize {
        inner.pending.values().filter(|p| names.get(&p.session).is_some_and(|c| c == session)).count()
    }

    /// Records a call in the session's last-minute window; false when the window is full.
    fn admit(&self, inner: &mut Inner, names: &HashMap<String, String>, session: &str) -> bool {
        let now = (self.now)();
        let cutoff = now - MINUTE_MS;
        let mut times: Vec<i64> = inner.recent.get(session).map(|t| t.iter().copied().filter(|t| *t > cutoff).collect()).unwrap_or_default();
        // Calls made before a rename were counted under the old name; they still count.
        let older: Vec<String> = inner.recent.keys().filter(|k| k.as_str() != session && names.get(*k).is_some_and(|c| c == session)).cloned().collect();
        for key in older {
            if let Some(earlier) = inner.recent.remove(&key) {
                times.extend(earlier.into_iter().filter(|t| *t > cutoff));
            }
        }
        if times.len() >= self.cfg.per_minute {
            inner.recent.insert(session.to_owned(), times);
            return false;
        }
        times.push(now);
        inner.recent.insert(session.to_owned(), times);
        true
    }

    /// Hands `body` (`{op, args}`) to the session's device and waits up to `wait` for its answer (`None`: until it is
    /// answered, withdrawn or cancelled). An aborted `abort` (the caller stopped waiting) withdraws the call.
    pub(crate) async fn request(&self, asked: &str, body: &Value, wait: Option<Duration>, mut abort: Option<Abort>) -> Outcome {
        let session = self.canon(asked);
        let withdrawn = || self.failed(Reason::Withdrawn, self.cfg.messages.withdrawn.to_owned());
        if abort.as_ref().is_some_and(|a| *a.borrow()) {
            return withdrawn();
        }
        let (id, rx) = {
            let (mut inner, names) = self.lock_resolved();
            if inner.pending.len() >= self.cfg.max_pending || self.in_flight(&inner, &names, &session) >= self.cfg.max_in_flight_per_session {
                return self.failed(Reason::Busy, self.cfg.messages.busy.to_owned());
            }
            if !self.admit(&mut inner, &names, &session) {
                return self.failed(Reason::RateLimited, (self.cfg.messages.rate_limited)(self.cfg.per_minute));
            }
            use base64::Engine;
            let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&uuid::Uuid::new_v4().as_bytes()[..12]);
            let (end, rx) = oneshot::channel();
            inner.pending.insert(id.clone(), Pending { session: session.clone(), end });
            (id, rx)
        };
        let request = (self.cfg.build)(&id, body);
        let deliver = self.delivery.lock().unwrap().clone();
        let reached = deliver
            .and_then(|d| catch_unwind(AssertUnwindSafe(|| d(&session, &request))).map_err(|_| eprintln!("[{}] delivery failed for session={session}", self.cfg.log_tag)).ok())
            .unwrap_or(0);
        if reached == 0 {
            // A delivery that answered at once has already taken the entry; its answer is waiting in `rx`.
            if self.inner.lock().unwrap().pending.remove(&id).is_some() {
                return self.failed(Reason::NoDevice, self.cfg.messages.no_device.to_owned());
            }
        }
        let timer = async {
            match wait {
                Some(w) => tokio::time::sleep(w.min(Duration::from_millis(MAX_TIMER_MS))).await,
                None => std::future::pending().await,
            }
        };
        let aborted = async {
            match abort.as_mut() {
                Some(a) => {
                    if a.wait_for(|v| *v).await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
                None => std::future::pending().await,
            }
        };
        let mut rx = rx;
        tokio::select! {
            answer = &mut rx => answer.unwrap_or_else(|_| withdrawn()),
            _ = timer => self.end_waiting(&id, &mut rx, Reason::Timeout, (self.cfg.messages.timeout)(rounded_seconds(wait.map_or(0, |w| w.as_millis() as u64)))),
            _ = aborted => self.end_waiting(&id, &mut rx, Reason::Withdrawn, self.cfg.messages.withdrawn.to_owned()),
        }
    }

    /// The timer or the abort won: end the call, unless an answer settled it in the same instant.
    fn end_waiting(&self, id: &str, rx: &mut oneshot::Receiver<Outcome>, reason: Reason, message: String) -> Outcome {
        if self.inner.lock().unwrap().pending.remove(id).is_some() {
            return self.failed(reason, message);
        }
        rx.try_recv().unwrap_or_else(|_| self.failed(reason, message))
    }

    /// Settles a pending call with a device's answer; false when none is pending for this session.
    pub(crate) fn settle(&self, session: &str, result: &Value) -> bool {
        let Some(request_id) = result["requestId"].as_str() else { return false };
        let session = self.canon(session);
        let (mut inner, names) = self.lock_resolved();
        let Some(entry) = inner.pending.get(request_id) else { return false };
        if names.get(&entry.session) != Some(&session) {
            return false;
        }
        let entry = inner.pending.remove(request_id).unwrap();
        let _ = entry.end.send(Outcome::Answered(result.clone()));
        true
    }

    /// Whether a call with this id is still waiting.
    pub(crate) fn owns(&self, request_id: &str) -> bool {
        self.inner.lock().unwrap().pending.contains_key(request_id)
    }

    /// Ends a waiting call without an answer, whichever session it is for; false when none is waiting.
    pub(crate) fn cancel(&self, request_id: &str, reason: Reason, message: &str) -> bool {
        let Some(entry) = self.inner.lock().unwrap().pending.remove(request_id) else { return false };
        let _ = entry.end.send(Outcome::Failed { reason, message: message.to_owned() });
        true
    }

    /// The ids of the calls waiting on a session.
    pub(crate) fn pending_for(&self, session: &str) -> Vec<String> {
        let id = self.canon(session);
        let (inner, names) = self.lock_resolved();
        let mut ids: Vec<String> =
            inner.pending.iter().filter(|(_, p)| names.get(&p.session) == Some(&id)).map(|(k, _)| k.clone()).collect();
        ids.sort();
        ids
    }

    /// Drops a session's rate window, under every name it went by.
    pub(crate) fn forget(&self, session: &str) {
        let id = self.canon(session);
        let (mut inner, names) = self.lock_resolved();
        let keys: Vec<String> =
            inner.recent.keys().filter(|k| k.as_str() == session || names.get(*k) == Some(&id)).cloned().collect();
        for key in keys {
            inner.recent.remove(&key);
        }
    }

    pub(crate) fn pending_count(&self) -> usize {
        self.inner.lock().unwrap().pending.len()
    }
}

// ---- The PPM Assistant's screen requests -------------------------------------------------------------------------------

pub(crate) const MAX_PENDING_ASSISTANT_UI: usize = 64;
pub(crate) const MAX_ASSISTANT_UI_IN_FLIGHT_PER_SESSION: usize = 4;
pub(crate) const MAX_ASSISTANT_UI_PER_MINUTE: usize = 60;
/// How long `ui_get_state` waits for the device: reading the stores takes milliseconds.
pub(crate) const UI_GET_STATE_WAIT: Duration = Duration::from_millis(8_000);
/// How long a navigation waits for the device: it is a store update, milliseconds.
pub(crate) const UI_NAV_WAIT: Duration = Duration::from_millis(8_000);

pub(crate) const ASSISTANT_UI_NO_DEVICE_MESSAGE: &str = "No device is chatting in this Assistant session right now (the one that sent the latest message has closed or locked the page). Nothing was read or changed. Ask the user to open the Assistant session on their device and send a message, then try again.";

fn ui_config() -> Config {
    Config {
        messages: Messages {
            no_device: ASSISTANT_UI_NO_DEVICE_MESSAGE,
            busy: "Too many screen requests are already waiting for this session; wait for them, then call again.",
            rate_limited: |per_minute| format!("The screen was asked {per_minute} times in the last minute; wait before asking again."),
            timeout: |seconds| format!("The user's device did not answer within {seconds} s."),
            withdrawn: "The call was withdrawn.",
        },
        max_pending: MAX_PENDING_ASSISTANT_UI,
        max_in_flight_per_session: MAX_ASSISTANT_UI_IN_FLIGHT_PER_SESSION,
        per_minute: MAX_ASSISTANT_UI_PER_MINUTE,
        build: |request_id, body| json!({"type": "assistant_ui", "requestId": request_id, "op": body["op"], "args": body["args"]}),
        log_tag: "assistant-ui",
    }
}

/// A broker of the Assistant's screen requests with the production limits.
pub(crate) fn assistant_ui_broker_new() -> DeviceBroker {
    DeviceBroker::new(ui_config())
}

/// The process's one Assistant screen broker; the chat engine registers its delivery with `set_delivery`.
pub(crate) fn assistant_ui_broker() -> &'static DeviceBroker {
    static BROKER: LazyLock<DeviceBroker> = LazyLock::new(assistant_ui_broker_new);
    &BROKER
}

/// A broker of the Assistant's screen requests with its own limits, for tests.
#[cfg(test)]
pub(crate) fn assistant_ui_broker_with(max_in_flight: usize, per_minute: usize) -> DeviceBroker {
    let mut cfg = ui_config();
    cfg.max_in_flight_per_session = max_in_flight;
    cfg.per_minute = per_minute;
    DeviceBroker::new(cfg)
}

// ---- The AI's tab tools (`createTabOpenBroker`) ------------------------------------------------------------------------

pub(crate) const MAX_PENDING_TAB_OPENS: usize = 64;
pub(crate) const MAX_TAB_OPENS_IN_FLIGHT_PER_SESSION: usize = 4;
pub(crate) const MAX_TAB_OPENS_PER_MINUTE: usize = 20;

fn tab_open_config() -> Config {
    Config {
        messages: Messages {
            no_device: "No PPM window has this chat open, so nothing was shown.",
            busy: "Too many tabs are already being opened for this chat; wait for them, then call again.",
            rate_limited: |per_minute| format!("Tabs were opened {per_minute} times in the last minute; wait before opening more."),
            timeout: |seconds| format!("The user's device did not confirm within {seconds} s; the tab may or may not have opened."),
            withdrawn: "The call was withdrawn.",
        },
        max_pending: MAX_PENDING_TAB_OPENS,
        max_in_flight_per_session: MAX_TAB_OPENS_IN_FLIGHT_PER_SESSION,
        per_minute: MAX_TAB_OPENS_PER_MINUTE,
        build: |request_id, body| {
            let mut request = json!({"type": "tab_open", "requestId": request_id});
            if let (Some(out), Some(ask)) = (request.as_object_mut(), body.as_object()) {
                out.extend(ask.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
            request
        },
        log_tag: "tab-tools",
    }
}

/// A broker of the tab tools' requests with the production limits.
pub(crate) fn tab_open_broker_new() -> DeviceBroker {
    DeviceBroker::new(tab_open_config())
}

/// The process's one tab-tools broker; the chat engine registers its delivery with `set_delivery`.
pub(crate) fn tab_open_broker() -> &'static DeviceBroker {
    static BROKER: LazyLock<DeviceBroker> = LazyLock::new(tab_open_broker_new);
    &BROKER
}

/// A tool's error text (`errorResult`).
pub(crate) fn error_result(message: &str) -> Value {
    text_result(message, true)
}

/// The device's answer to `{op, args}`, or the error result to return instead: no device chatting, the device busy or
/// silent, or the device refusing (`failure` names what it could not do). `args` of a tool's own making only.
pub(crate) async fn ask_device(broker: &DeviceBroker, session: &str, op: &str, args: Value, wait: Duration, failure: &str, abort: Option<Abort>) -> Result<Value, Value> {
    match broker.request(session, &json!({"op": op, "args": args}), Some(wait), abort).await {
        Outcome::Failed { reason, message } => Err(error_result(&format!("{}: {}", reason.as_str(), message))),
        Outcome::Answered(result) if result["ok"] != true => {
            Err(error_result(&format!("The device could not {failure}: {}", result["error"].as_str().unwrap_or(""))))
        }
        Outcome::Answered(result) => Ok(result["data"].clone()),
    }
}

/// Largest `data` a device may answer with, as JSON characters.
pub(crate) const MAX_ASSISTANT_UI_DATA_CHARS: usize = 256 * 1024;
const MAX_ASSISTANT_UI_ERROR_CHARS: usize = 500;

/// A device's `assistant_ui_result`, validated (`parseAssistantUiResult`); `None` for anything that is not one.
pub(crate) fn parse_assistant_ui_result(raw: &Value) -> Option<Value> {
    let r = raw.as_object()?;
    if r.get("type")? != "assistant_ui_result" {
        return None;
    }
    let id = r.get("requestId")?.as_str()?;
    // `/^[A-Za-z0-9_-]{16}$/`
    if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return None;
    }
    if r.get("ok") == Some(&Value::Bool(false)) {
        let error = match r.get("error").and_then(Value::as_str) {
            Some(e) if !crate::database::js_trim(e).is_empty() => e.encode_utf16().take(MAX_ASSISTANT_UI_ERROR_CHARS).collect::<Vec<u16>>(),
            _ => "The device could not do this.".encode_utf16().collect(),
        };
        return Some(json!({"type": "assistant_ui_result", "requestId": id, "ok": false, "error": String::from_utf16_lossy(&error)}));
    }
    let data = r.get("data")?;
    if r.get("ok") != Some(&Value::Bool(true)) || serde_json::to_string(data).ok()?.encode_utf16().count() > MAX_ASSISTANT_UI_DATA_CHARS {
        return None;
    }
    Some(json!({"type": "assistant_ui_result", "requestId": id, "ok": true, "data": data}))
}

/// Drops a session's rate window in every broker (`forgetSessionInDeviceBrokers`), e.g. when the session is deleted.
pub(crate) fn forget_session(session: &str) {
    assistant_ui_broker().forget(session);
    tab_open_broker().forget(session);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    type Sent = Arc<Mutex<Vec<(String, Value)>>>;
    struct Rig {
        broker: Arc<DeviceBroker>,
        sent: Sent,
        clock: Arc<AtomicI64>,
    }
    fn rig(reach: usize, max_in_flight: usize, per_minute: usize, canonical: Option<Canonical>) -> Rig {
        let clock = Arc::new(AtomicI64::new(0));
        let c = clock.clone();
        let broker = Arc::new(assistant_ui_broker_with(max_in_flight, per_minute).with_clock(Arc::new(move || c.load(Ordering::SeqCst))));
        let sent: Sent = Default::default();
        let log = sent.clone();
        broker.set_delivery(Some(Arc::new(move |s, r| {
            log.lock().unwrap().push((s.to_owned(), r.clone()));
            reach
        })), canonical);
        Rig { broker, sent, clock }
    }
    const GET_STATE: fn() -> Value = || json!({"op": "get_state", "args": {}});
    fn call(r: &Rig, session: &'static str, wait: Duration) -> tokio::task::JoinHandle<Outcome> {
        let b = r.broker.clone();
        tokio::spawn(async move { b.request(session, &GET_STATE(), Some(wait), None).await })
    }
    async fn sent_at_least(r: &Rig, n: usize) {
        for _ in 0..200 {
            if r.sent.lock().unwrap().len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("the request was never delivered");
    }
    fn request_id(r: &Rig, i: usize) -> String {
        r.sent.lock().unwrap()[i].1["requestId"].as_str().unwrap().to_owned()
    }
    fn answer(id: &str) -> Value {
        json!({"type": "assistant_ui_result", "requestId": id, "ok": true, "data": {"fine": true}})
    }
    const LONG: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn answers_no_device_at_once_in_the_assistants_words() {
        let r = rig(0, 4, 60, None);
        let out = r.broker.request("s1", &GET_STATE(), Some(LONG), None).await;
        assert_eq!(out, Outcome::Failed { reason: Reason::NoDevice, message: ASSISTANT_UI_NO_DEVICE_MESSAGE.into() });
        assert_eq!(r.broker.pending_count(), 0);
    }

    #[tokio::test]
    async fn sends_assistant_ui_and_settles_with_the_first_answer_from_the_same_session_only() {
        let r = rig(1, 4, 60, None);
        let pending = call(&r, "s1", LONG);
        sent_at_least(&r, 1).await;
        let request = r.sent.lock().unwrap()[0].1.clone();
        assert_eq!(request["type"], "assistant_ui");
        assert_eq!(request["op"], "get_state");
        assert_eq!(request["args"], json!({}));
        let id = request_id(&r, 0);
        assert!(id.len() == 16 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert!(!r.broker.settle("s2", &answer(&id)), "another session cannot settle it");
        assert!(!r.broker.settle("s1", &answer("unknown-request-id")));
        assert!(r.broker.settle("s1", &answer(&id)));
        assert!(!r.broker.settle("s1", &answer(&id)), "settled once");
        assert_eq!(pending.await.unwrap(), Outcome::Answered(answer(&id)));
    }

    #[tokio::test]
    async fn follows_a_session_its_provider_renamed() {
        let renamed: Canonical = Arc::new(|s| if s == "ppm-id" { "thread-id".into() } else { s.to_owned() });
        let r = rig(1, 4, 60, Some(renamed));
        let pending = call(&r, "ppm-id", LONG);
        sent_at_least(&r, 1).await;
        assert_eq!(r.sent.lock().unwrap()[0].0, "thread-id");
        let id = request_id(&r, 0);
        assert!(!r.broker.settle("another-thread", &answer(&id)));
        assert!(r.broker.settle("thread-id", &answer(&id)));
        assert!(matches!(pending.await.unwrap(), Outcome::Answered(_)));
    }

    #[tokio::test]
    async fn gives_up_after_the_wait_and_says_how_long() {
        let r = rig(1, 4, 60, None);
        let out = r.broker.request("s1", &GET_STATE(), Some(Duration::from_millis(20)), None).await;
        assert_eq!(out, Outcome::Failed { reason: Reason::Timeout, message: "The user's device did not answer within 0 s.".into() });
        assert_eq!(r.broker.pending_count(), 0);
        let out = r.broker.request("s1", &GET_STATE(), Some(Duration::from_millis(1500)), None).await;
        assert_eq!(out, Outcome::Failed { reason: Reason::Timeout, message: "The user's device did not answer within 2 s.".into() });
    }

    #[tokio::test]
    async fn holds_a_session_to_a_few_calls_at_once_without_counting_the_refused_ones() {
        let r = rig(1, 2, 3, None);
        let first = call(&r, "s1", LONG);
        call(&r, "s1", LONG);
        sent_at_least(&r, 2).await;
        let out = r.broker.request("s1", &GET_STATE(), Some(LONG), None).await;
        assert!(matches!(out, Outcome::Failed { reason: Reason::Busy, .. }));
        call(&r, "s2", LONG);
        sent_at_least(&r, 3).await;
        assert!(r.broker.settle("s1", &answer(&request_id(&r, 0))));
        first.await.unwrap();
        call(&r, "s1", LONG);
        sent_at_least(&r, 4).await;
        let ids = r.sent.lock().unwrap().iter().map(|(s, q)| (s.clone(), q["requestId"].as_str().unwrap().to_owned())).collect::<Vec<_>>();
        for (s, id) in ids {
            r.broker.settle(&s, &answer(&id));
        }
    }

    #[tokio::test]
    async fn allows_a_few_dozen_calls_a_minute_per_session() {
        let r = rig(1, 4, 2, None);
        for i in 0..2 {
            let pending = call(&r, "s1", LONG);
            sent_at_least(&r, i + 1).await;
            assert!(r.broker.settle("s1", &answer(&request_id(&r, i))));
            pending.await.unwrap();
        }
        let out = r.broker.request("s1", &GET_STATE(), Some(LONG), None).await;
        assert_eq!(out, Outcome::Failed { reason: Reason::RateLimited, message: "The screen was asked 2 times in the last minute; wait before asking again.".into() });
        r.clock.fetch_add(61_000, Ordering::SeqCst);
        let later = call(&r, "s1", LONG);
        sent_at_least(&r, 3).await;
        assert!(r.broker.settle("s1", &answer(&request_id(&r, 2))));
        assert!(matches!(later.await.unwrap(), Outcome::Answered(_)));
    }

    #[tokio::test]
    async fn a_delivery_that_panics_reaches_no_device() {
        let b = assistant_ui_broker_new();
        b.set_delivery(Some(Arc::new(|_, _| panic!("socket closed"))), None);
        let out = b.request("s1", &GET_STATE(), Some(LONG), None).await;
        assert!(matches!(out, Outcome::Failed { reason: Reason::NoDevice, .. }));
        assert_eq!(b.pending_count(), 0);
    }

    #[tokio::test]
    async fn an_aborted_call_is_withdrawn_and_a_call_already_aborted_costs_nothing() {
        let r = rig(1, 1, 1, None);
        let (stop, abort) = watch::channel(false);
        let b = r.broker.clone();
        let pending = tokio::spawn(async move { b.request("s1", &GET_STATE(), None, Some(abort)).await });
        sent_at_least(&r, 1).await;
        stop.send(true).unwrap();
        assert_eq!(pending.await.unwrap(), Outcome::Failed { reason: Reason::Withdrawn, message: "The call was withdrawn.".into() });
        assert_eq!(r.broker.pending_count(), 0);
        // Already aborted: nothing is delivered and no slot or window entry is used (limits above are 1 and 1).
        let (_keep, aborted) = watch::channel(true);
        let out = r.broker.request("s1", &GET_STATE(), None, Some(aborted)).await;
        assert!(matches!(out, Outcome::Failed { reason: Reason::Withdrawn, .. }));
        assert_eq!(r.sent.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_unbounded_wait_ends_only_by_answer_or_cancel() {
        let r = rig(1, 4, 60, None);
        let b = r.broker.clone();
        let pending = tokio::spawn(async move { b.request("s1", &GET_STATE(), None, None).await });
        sent_at_least(&r, 1).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        let id = request_id(&r, 0);
        assert!(r.broker.owns(&id));
        assert_eq!(r.broker.pending_for("s1"), vec![id.clone()]);
        assert!(r.broker.cancel(&id, Reason::Withdrawn, "the session ended"));
        assert!(!r.broker.cancel(&id, Reason::Withdrawn, "again"));
        assert_eq!(pending.await.unwrap(), Outcome::Failed { reason: Reason::Withdrawn, message: "the session ended".into() });
    }

    #[tokio::test]
    async fn counts_a_call_asked_under_the_old_name_against_the_renamed_sessions_limit() {
        let renamed = Arc::new(Mutex::new(false));
        let flag = renamed.clone();
        let canonical: Canonical = Arc::new(move |s| if s == "ppm-id" && *flag.lock().unwrap() { "thread-id".into() } else { s.to_owned() });
        let r = rig(1, 1, 60, Some(canonical));
        let first = call(&r, "ppm-id", LONG);
        sent_at_least(&r, 1).await;
        *renamed.lock().unwrap() = true;
        let out = r.broker.request("thread-id", &GET_STATE(), Some(LONG), None).await;
        assert!(matches!(out, Outcome::Failed { reason: Reason::Busy, .. }));
        assert!(r.broker.settle("thread-id", &answer(&request_id(&r, 0))));
        assert!(matches!(first.await.unwrap(), Outcome::Answered(_)));
    }

    #[tokio::test]
    async fn forgets_a_session_under_every_name_it_went_by() {
        let renamed = Arc::new(Mutex::new(false));
        let flag = renamed.clone();
        let canonical: Canonical = Arc::new(move |s| if s == "ppm-id" && *flag.lock().unwrap() { "thread-id".into() } else { s.to_owned() });
        let r = rig(0, 4, 1, Some(canonical));
        // Nothing is reached, so each call ends at once, but it still counts in the session's window.
        r.broker.request("ppm-id", &GET_STATE(), Some(LONG), None).await;
        *renamed.lock().unwrap() = true;
        let out = r.broker.request("thread-id", &GET_STATE(), Some(LONG), None).await;
        assert!(matches!(out, Outcome::Failed { reason: Reason::RateLimited, .. }));
        r.broker.forget("thread-id");
        let out = r.broker.request("thread-id", &GET_STATE(), Some(LONG), None).await;
        assert!(matches!(out, Outcome::Failed { reason: Reason::NoDevice, .. }));
    }

    #[tokio::test]
    async fn ask_device_words_each_failure_for_the_agent() {
        let r = rig(0, 4, 60, None);
        let text = |v: &Value| (v["isError"].clone(), v["content"][0]["text"].as_str().unwrap().to_owned());
        let err = ask_device(&r.broker, "s1", "get_state", json!({}), LONG, "read its screen", None).await.unwrap_err();
        assert_eq!(text(&err), (json!(true), format!("no-device: {ASSISTANT_UI_NO_DEVICE_MESSAGE}")));

        let r = rig(1, 4, 60, None);
        let b = r.broker.clone();
        let refused = tokio::spawn(async move { ask_device(&b, "s1", "open_tab", json!({"x": 1}), LONG, "open the tab", None).await });
        sent_at_least(&r, 1).await;
        let id = request_id(&r, 0);
        r.broker.settle("s1", &json!({"type": "assistant_ui_result", "requestId": id, "ok": false, "error": "no such panel"}));
        assert_eq!(text(&refused.await.unwrap().unwrap_err()), (json!(true), "The device could not open the tab: no such panel".into()));

        let b = r.broker.clone();
        let fine = tokio::spawn(async move { ask_device(&b, "s1", "get_state", json!({}), LONG, "read its screen", None).await });
        sent_at_least(&r, 2).await;
        r.broker.settle("s1", &answer(&request_id(&r, 1)));
        assert_eq!(fine.await.unwrap().unwrap(), json!({"fine": true}));
    }

    #[test]
    fn a_device_answer_is_validated_before_it_settles_anything() {
        let id = "AbCdEfGhIjKlMnOp";
        let ok = json!({"type": "assistant_ui_result", "requestId": id, "ok": true, "data": {"a": 1}, "extra": "dropped"});
        assert_eq!(parse_assistant_ui_result(&ok), Some(json!({"type": "assistant_ui_result", "requestId": id, "ok": true, "data": {"a": 1}})));
        for bad in [
            json!(null),
            json!([]),
            json!({"type": "tab_open_result", "requestId": id, "ok": true, "data": 1}),
            json!({"type": "assistant_ui_result", "requestId": "short", "ok": true, "data": 1}),
            json!({"type": "assistant_ui_result", "requestId": "AbCdEfGhIjKlMnO!", "ok": true, "data": 1}),
            json!({"type": "assistant_ui_result", "requestId": id, "ok": true}),
            json!({"type": "assistant_ui_result", "requestId": id, "ok": "yes", "data": 1}),
            json!({"type": "assistant_ui_result", "requestId": id, "ok": true, "data": "x".repeat(MAX_ASSISTANT_UI_DATA_CHARS)}),
        ] {
            assert_eq!(parse_assistant_ui_result(&bad), None, "{bad}");
        }
        let fail = |error: Value| parse_assistant_ui_result(&json!({"type": "assistant_ui_result", "requestId": id, "ok": false, "error": error})).unwrap()["error"].clone();
        assert_eq!(fail(json!("   ")), "The device could not do this.");
        assert_eq!(fail(json!(7)), "The device could not do this.");
        assert_eq!(fail(json!("e".repeat(900))).as_str().unwrap().len(), 500);
    }
}
